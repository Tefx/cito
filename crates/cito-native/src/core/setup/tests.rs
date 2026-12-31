#[cfg(target_os = "macos")]
use super::launch_agent::escape_xml;
use super::*;
use super::{
    app_bundle::build_mac_app_bundle_from_root, publication::Candidate, removal::deferred_detach,
};
use crate::core::primitives::CITO_VERSION;
use crate::plugins::{staged_plugins_dir, LoadedPlugins};
use crate::support::random_hex;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const SAMPLE_DRIVER: &str =
    "#!/bin/sh\nread -r request\nprintf '{\"ok\":true,\"actions\":[]}\\n'\n";

fn fixture() -> (PathBuf, LoadedPlugins) {
    let root = env::temp_dir().join(format!("cito-setup-test-{}", random_hex(8)));
    let plugin_dir = root.join("plugins/sample");
    fs::create_dir_all(plugin_dir.join("bin")).unwrap();
    fs::write(plugin_dir.join("plugin.json"), r#"{"id":"sample","kind":"agent-harness","displayName":"Sample","command":["./bin/sample"]}"#).unwrap();
    fs::write(plugin_dir.join("bin/sample"), SAMPLE_DRIVER).unwrap();
    fs::set_permissions(
        plugin_dir.join("bin/sample"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let plugin = crate::plugins::load_plugins(&root)
        .find_by_id("sample")
        .unwrap()
        .clone();
    (
        root,
        LoadedPlugins {
            plugins: vec![plugin],
            rejected_ids: HashSet::new(),
        },
    )
}

#[test]
fn setup_status_projects_only_public_hub_settings() {
    let (root, plugins) = fixture();
    let config = root.join("config.json");
    fs::write(&config, json!({
        "hostHub":{"enabled":true,"port":0,"bind":"127.0.0.1","token":"private-host","future":{"secret":"private-extra"}},
        "hubs":{"work":{"url":"https://hub.example.com","authMode":"token","token":"private-user"}}
    }).to_string()).unwrap();
    let status = inspect_setup_json(&root, &config, &root, &plugins);
    assert_eq!(
        status["host_hub"],
        json!({"enabled":true,"port":0,"bind":"127.0.0.1","auth_mode":"token","trust":"untrusted"})
    );
    assert_eq!(
        status["hubs"]["work"],
        json!({"url":"https://hub.example.com","authMode":"token","enabled":true})
    );
    assert!(!status.to_string().contains("private-"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn setup_status_reports_inspection_errors_instead_of_false_absence() {
    let (root, plugins) = fixture();
    fs::write(plugins.plugins[0].plugin_dir.join("bin/sample"), "#!/bin/sh\nread -r request\nprintf '%s\\n' '{\"ok\":false,\"error_code\":\"PLUGIN_EXEC_FAILED\",\"message\":\"Inspection timed out (os error 60)\"}'\n").unwrap();
    let result = cli_child(&root, &root, &["--status"]);
    let output = String::from_utf8_lossy(&result.stdout);
    assert!(result.status.success(), "{:?}", result);
    assert!(
        output.contains("status=unknown, error=Inspection timed out"),
        "{output}"
    );
    assert!(
        !output.lines().any(|line| line.contains("harness sample")
            && line.contains("installed=false, configured=false")),
        "{output}"
    );
    assert!(!output.contains("os error"), "{output}");
    let plugin = &plugins.plugins[0];
    let driver = plugin.plugin_dir.join("bin/sample");
    for (key, value) in [
        ("installed", json!(0)),
        ("configured", json!("no")),
        ("paths", json!(null)),
        ("paths", json!(["settings", 2])),
    ] {
        let mut response = json!({"ok":true,"installed":true,"configured":false,"paths":[]});
        response[key] = value;
        fs::write(
            &driver,
            format!("#!/bin/sh\nread -r request\necho '{response}'\n"),
        )
        .unwrap();
        assert!(try_inspect_plugin_setup(plugin).unwrap_err().contains(key));
    }
    fs::write(&driver,"#!/bin/sh\nread -r request\necho '{\"ok\":true,\"actions\":[{\"target\":\"sample\",\"status\":\"warning\",\"path\":\"settings\",\"detail\":\"fixture\"}]}'\n").unwrap();
    assert!(
        remove_plugin_setup(plugin, &root, &root.join("config.json"), &root)
            .unwrap_err()
            .contains("status")
    );
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn shared_uninstall_restores_activity_after_a_driver_error_without_discarding_new_entries() {
    let (root, plugins) = fixture();
    let _cleanup = Candidate(root.clone());
    let endpoint = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    fs::write(
        root.join("config.json"),
        json!({"daemonPort":endpoint.local_addr().unwrap().port()}).to_string(),
    )
    .unwrap();
    drop(endpoint);
    let activity = root.join("activity/sample");
    fs::create_dir_all(&activity).unwrap();
    fs::write(activity.join("thread.json"), "original").unwrap();
    fs::write(
        plugins.plugins[0].plugin_dir.join("bin/sample"),
        r#"#!/bin/sh
read -r request
case "$request" in
    *'"dry_run":true'*) echo '{"ok":true,"actions":[]}' ;;
    *)
        mkdir -p "$CITO_STATE_DIR/activity/sample"
        echo 'new' > "$CITO_STATE_DIR/activity/sample/thread.json"
        echo 'also new' > "$CITO_STATE_DIR/activity/sample/notes.json"
        echo '{"ok":false,"error":"Configuration removal failed"}'
        ;;
esac
"#,
    )
    .unwrap();

    let result = cli_child(&root, &root, &["--uninstall", "--purge-data"]);
    let output = String::from_utf8_lossy(&result.stdout);
    assert!(result.status.success(), "{result:?}");
    assert!(output.contains("Configuration removal failed"), "{output}");
    assert!(output.contains("Preserved Activity entries"), "{output}");
    assert_eq!(fs::read(activity.join("thread.json")).unwrap(), b"original");
    assert_eq!(
        fs::read(activity.join("notes.json")).unwrap(),
        b"also new\n"
    );
    let saved = fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap())
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("activity.cito-preserved-")
        })
        .unwrap();
    assert_eq!(
        fs::read(saved.path().join("sample/thread.json")).unwrap(),
        b"new\n"
    );

    let retry = cli_child(&root, &root, &["--uninstall", "--purge-data"]);
    let output = String::from_utf8_lossy(&retry.stdout);
    assert!(retry.status.success(), "{retry:?}");
    assert!(output.contains(saved.path().to_str().unwrap()), "{output}");
    assert_eq!(fs::read(activity.join("thread.json")).unwrap(), b"original");
    assert_eq!(
        fs::read(saved.path().join("sample/thread.json")).unwrap(),
        b"new\n"
    );
}

#[test]
fn shared_activity_recovery_keeps_config_and_nonregular_collisions() {
    use std::os::unix::fs::symlink;

    let (root, plugins) = fixture();
    let _cleanup = Candidate(root.clone());
    let live = root.join("activity/sample");
    let saved = root.join("activity.cito-preserved-1234567890abcdef12345678/sample");
    for dir in [&live, &saved] {
        fs::create_dir_all(dir.join("nested")).unwrap();
    }
    let config_name = format!("{}.json", "a".repeat(64));
    // A config alias present only in the interrupted tree has to be restored
    // before computing keep, even when the config file itself collides.
    let config = live.join("settings.json");
    symlink(&config_name, saved.join("settings.json")).unwrap();
    fs::write(live.join(&config_name), b"live config").unwrap();
    fs::write(saved.join(&config_name), b"saved config").unwrap();
    let linked_name = format!("{}.wake.lock", "b".repeat(64));
    let external = root.join("personal");
    fs::write(&external, b"personal").unwrap();
    symlink(&external, live.join(&linked_name)).unwrap();
    symlink(&external, saved.join(&linked_name)).unwrap();
    let nested = Path::new("nested").join(&config_name);
    fs::write(live.join(&nested), b"live nested").unwrap();
    fs::write(saved.join(&nested), b"saved nested").unwrap();
    let actions = remove_plugin_setup(&plugins.plugins[0], &root, &config, &root).unwrap();
    assert!(actions
        .iter()
        .any(|action| action.status == "warning"
            && action.detail.contains("Preserved Activity entries")));
    assert_eq!(fs::read(config).unwrap(), b"live config");
    assert_eq!(fs::read(saved.join(config_name)).unwrap(), b"saved config");
    assert_eq!(fs::read_link(live.join(&linked_name)).unwrap(), external);
    assert_eq!(fs::read_link(saved.join(&linked_name)).unwrap(), external);
    assert_eq!(fs::read(external).unwrap(), b"personal");
    assert_eq!(fs::read(live.join(&nested)).unwrap(), b"live nested");
    assert_eq!(fs::read(saved.join(&nested)).unwrap(), b"saved nested");
}

#[test]
fn validated_plugin_and_shim_generations_preserve_working_files_on_failure() {
    let (root, mut plugins) = fixture();
    plugins.plugins[0].is_builtin = true;
    let second = root.join("plugins/second");
    fs::create_dir_all(second.join("bin")).unwrap();
    fs::copy(
        plugins.plugins[0].plugin_dir.join("bin/sample"),
        second.join("bin/second"),
    )
    .unwrap();
    fs::write(second.join("plugin.json"),r#"{"id":"second","kind":"agent-harness","displayName":"Second","command":["./bin/second"]}"#).unwrap();
    let mut descriptor = crate::plugins::load_plugins(&root)
        .find_by_id("second")
        .unwrap()
        .clone();
    descriptor.is_builtin = true;
    plugins.plugins.push(descriptor);
    let state = root.join("installed");
    ensure_cli_shims_native(&state, &plugins).unwrap();
    let staged = staged_plugins_dir(&state).join("sample");
    let previous = fs::read(staged.join("bin/sample")).unwrap();
    let shim = fs::read(state.join("bin/cito")).unwrap();
    fs::write(staged.join("obsolete"), "old generation").unwrap();
    let source = &plugins.plugins[0].plugin_dir;
    fs::write(source.join("bin/sample"), "#!/bin/sh\necho updated\n").unwrap();
    ensure_cli_shims_native(&state, &plugins).unwrap();
    assert!(!staged.join("obsolete").exists());
    assert_ne!(fs::read(staged.join("bin/sample")).unwrap(), previous);
    let valid = fs::read(staged.join("bin/sample")).unwrap();
    fs::write(
        source.join("bin/sample"),
        "#!/bin/sh\necho must-not-publish\n",
    )
    .unwrap();
    fs::remove_file(second.join("bin/second")).unwrap();
    assert!(ensure_cli_shims_native(&state, &plugins).is_err());
    assert_eq!(fs::read(staged.join("bin/sample")).unwrap(), valid);
    assert_eq!(fs::read(state.join("bin/cito")).unwrap(), shim);
    plugins.plugins.pop();
    fs::write(
        plugins.plugins[0].plugin_dir.join("plugin.json"),
        r#"{"id":"sample","kind":"agent-harness","displayName":"Sample","command":["sh"]}"#,
    )
    .unwrap();
    ensure_cli_shims_native(&state, &plugins).unwrap();
    assert!(fs::read_dir(state.join("runtime"))
        .unwrap()
        .flatten()
        .all(|entry| !entry.file_name().to_string_lossy().starts_with(".staging-")));
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn bin_plugin_is_staged_separately_from_the_cli_shims() {
    let (root, mut plugins) = fixture();
    let _cleanup = Candidate(root.clone());
    let dir = root.join("plugins/bin");
    fs::rename(root.join("plugins/sample"), &dir).unwrap();
    fs::write(
        dir.join("plugin.json"),
        json!({"id":"bin","displayName":"Tools","command":["./bin/sample"],"version":CITO_VERSION})
            .to_string(),
    )
    .unwrap();
    plugins.plugins[0] = crate::plugins::parse_manifest_dir(&dir, true).unwrap();
    ensure_cli_shims_native(&root, &plugins).unwrap();
    assert!(root.join("bin/cito").is_file());
    assert!(!root.join("bin/plugin.json").exists());
    assert!(root.join("runtime/plugins/bin/bin/sample").is_file());
    assert!(!root.join("runtime/plugins/bin/cito").exists());
}

#[test]
fn staging_replaces_dangling_plugin_and_shim_entries() {
    use std::os::unix::fs::symlink;

    let (root, mut plugins) = fixture();
    let _cleanup = Candidate(root.clone());
    let source = &plugins.plugins[0].plugin_dir;
    fs::write(
        source.join("plugin.json"),
        json!({"id":"sample","displayName":"Sample","command":["bin/sample"],"version":CITO_VERSION})
            .to_string(),
    )
    .unwrap();
    plugins.plugins[0] = crate::plugins::parse_manifest_dir(source, true).unwrap();
    let state = root.join("installed");
    let staged = staged_plugins_dir(&state).join("sample");
    let bin = state.join("bin");
    fs::create_dir_all(staged.parent().unwrap()).unwrap();
    fs::create_dir_all(&bin).unwrap();
    let missing_plugin = root.join("missing-plugin");
    let missing_shim = root.join("missing-shim");
    symlink(&missing_plugin, &staged).unwrap();
    symlink(&missing_shim, bin.join("cito")).unwrap();
    symlink(&missing_shim, bin.join("unmanaged-link")).unwrap();

    ensure_cli_shims_native(&state, &plugins).unwrap();
    assert!(fs::symlink_metadata(&staged).unwrap().is_dir());
    assert!(fs::symlink_metadata(bin.join("cito")).unwrap().is_file());
    assert_eq!(
        fs::read_link(bin.join("unmanaged-link")).unwrap(),
        missing_shim
    );
    assert!(!missing_plugin.exists());
    assert!(!missing_shim.exists());
    let installed = crate::plugins::parse_manifest_dir(&staged, true).unwrap();
    assert_eq!(
        crate::plugins::plugin_request(&installed, &json!({"plugin_dir":staged})).unwrap(),
        json!({"ok":true,"actions":[]})
    );
    assert!(fs::read_dir(state.join("runtime"))
        .unwrap()
        .all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".staging-")));
}

#[test]
fn agent_requests_require_a_single_response_within_the_stdout_limit() {
    let (root, plugins) = fixture();
    let _cleanup = Candidate(root.clone());
    let plugin = &plugins.plugins[0];
    let driver = plugin.plugin_dir.join("bin/sample");
    assert_eq!(
        crate::plugins::plugin_request(plugin, &json!({})).unwrap(),
        json!({"ok":true,"actions":[]})
    );
    for (tail, error) in [
        ("printf '%s\\n' '{}'", "more than one response line"),
        ("/usr/bin/head -c 1048576 /dev/zero", "Output exceeds limit"),
    ] {
        fs::write(&driver, format!("{SAMPLE_DRIVER}{tail}\n")).unwrap();
        let result = crate::plugins::plugin_request(plugin, &json!({})).unwrap_err();
        assert!(
            result.starts_with("PLUGIN_EXEC_FAILED: sample:"),
            "{result}"
        );
        assert!(result.contains(error), "{result}");
    }
}

#[test]
fn current_shims_preserve_bin_generation_until_repair_is_needed() {
    use std::os::unix::fs::MetadataExt;

    let (root, plugins) = fixture();
    let _cleanup = Candidate(root.clone());
    let bin = root.join("bin");
    ensure_cli_shims_native(&root, &plugins).unwrap();
    let resource = bin.join("user-resource");
    fs::write(&resource, b"keep me").unwrap();
    let generation = || fs::metadata(&bin).unwrap().ino();
    let first = generation();
    let resource_inode = fs::metadata(&resource).unwrap().ino();
    assert!(ensure_cli_shims_native(&root, &plugins).unwrap().is_empty());
    assert_eq!(generation(), first);
    assert_eq!(fs::metadata(&resource).unwrap().ino(), resource_inode);

    let shim = bin.join("cito-mcp");
    let expected = fs::read(&shim).unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o644)).unwrap();
    ensure_cli_shims_native(&root, &plugins).unwrap();
    assert_ne!(generation(), first);
    assert_eq!(fs::metadata(&shim).unwrap().mode() & 0o777, 0o755);
    assert_eq!(fs::read(&shim).unwrap(), expected);
    assert_eq!(fs::read(&resource).unwrap(), b"keep me");
}

#[test]
fn generated_shims_replace_symlinks_without_mutating_active_targets() {
    use std::os::unix::fs::symlink;
    let (root, mut plugins) = fixture();
    plugins.plugins[0].is_builtin = true;
    let source = &plugins.plugins[0].plugin_dir;
    fs::write(source.join("resource"), "resource bytes").unwrap();
    symlink("resource", source.join("resource-link")).unwrap();
    let state = root.join("installed");
    fs::create_dir_all(state.join("bin/cito-mcp")).unwrap();
    let external = root.join("external-shim");
    fs::write(&external, "external bytes").unwrap();
    fs::set_permissions(&external, fs::Permissions::from_mode(0o640)).unwrap();
    symlink(&external, state.join("bin/cito")).unwrap();
    fs::write(state.join("relative-shim"), "relative bytes").unwrap();
    fs::set_permissions(
        state.join("relative-shim"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let snapshot = |path: &Path| {
        (
            fs::read(path).unwrap(),
            fs::metadata(path).unwrap().permissions().mode(),
        )
    };
    let before = snapshot(&external);
    // The second shim is a directory: fail after preparing the first shim.
    assert!(ensure_cli_shims_native(&state, &plugins).is_err());
    assert_eq!(snapshot(&external), before);
    assert_eq!(snapshot(&state.join("bin/cito")), before);
    assert_eq!(fs::read_link(state.join("bin/cito")).unwrap(), external);
    assert!(state.join("bin/cito-mcp").is_dir());
    fs::remove_dir(state.join("bin/cito-mcp")).unwrap();
    symlink("../relative-shim", state.join("bin/cito-mcp")).unwrap();
    symlink("../relative-shim", state.join("bin/resource-link")).unwrap();
    let relative_before = snapshot(&state.join("relative-shim"));
    ensure_cli_shims_native(&state, &plugins).unwrap();
    assert_eq!(snapshot(&external), before);
    assert_eq!(snapshot(&state.join("relative-shim")), relative_before);
    for name in ["cito", "cito-mcp"] {
        let path = state.join("bin").join(name);
        let metadata = fs::symlink_metadata(&path).unwrap();
        assert!(metadata.is_file());
        assert!(!metadata.file_type().is_symlink());
        assert_eq!(metadata.permissions().mode() & 0o777, 0o755);
        // The generated shim executes this test binary with a harmless listing flag.
        let output = Command::new(path).arg("--list").output().unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    assert_eq!(
        fs::read_link(state.join("bin/resource-link")).unwrap(),
        Path::new("../relative-shim")
    );
    assert_eq!(
        fs::read_link(staged_plugins_dir(&state).join("sample/resource-link")).unwrap(),
        Path::new("resource")
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn intact_plugin_requires_executable_local_commands() {
    let (root, mut plugins) = fixture();
    let plugin = &mut plugins.plugins[0];
    let dir = plugin.plugin_dir.clone();
    let binary = dir.join("bin/sample");
    for command in ["./bin/sample", "../sample/bin/sample"] {
        plugin.command[0] = command.into();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o100)).unwrap();
        assert!(is_staged_plugin_intact(&root, plugin));
        for mode in [0o644, 0o655] {
            fs::set_permissions(&binary, fs::Permissions::from_mode(mode)).unwrap();
            assert!(!is_staged_plugin_intact(&root, plugin), "mode {mode:o}");
        }
    }
    plugin.command[0] = "sh".into();
    assert!(is_staged_plugin_intact(&root, plugin));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn bundled_plugin_resolution_covers_distribution_layouts() {
    let (root, _) = fixture();
    fs::remove_file(root.join("plugins/sample/plugin.json")).unwrap();
    for (package, relative) in [
        (root.join("Cito.app/Contents"), "Resources/plugins/sample"),
        (root.join("prefix"), "share/cito/plugins/sample"),
        (root.clone(), "plugins/sample"),
    ] {
        let bundled = package.join(relative);
        fs::create_dir_all(&bundled).unwrap();
        // A directory left behind without its manifest is not a distribution.
        let source = || {
            super::super::plugins::distribution_plugin(&package, Some(&root), "sample")
                .map(|p| p.plugin_dir)
        };
        assert_ne!(source(), Some(bundled.clone()));
        fs::write(
            bundled.join("plugin.json"),
            r#"{"id":"sample","command":["sample"],"displayName":"Sample"}"#,
        )
        .unwrap();
        assert_eq!(source(), Some(bundled));
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
#[ignore = "isolated CLI subprocess invoked by setup regression tests"]
fn setup_cli_process_worker() {
    let args: Vec<String> =
        serde_json::from_str(&env::var("CITO_SETUP_TEST_ARGS").expect("worker arguments")).unwrap();
    if args == ["test-private-build-app"] {
        // SAFETY: umask has no pointer arguments; only this isolated worker inherits it.
        unsafe { libc::umask(0o077) };
        run_setup_cli(&["--build-app".into()]);
    } else if args == ["test-codesign-failure"] {
        env::set_var("CITO_CODESIGN_IDENTITY", " \t");
        env::set_var("APPLE_SIGNING_IDENTITY", "nonexistent-identity-cito-test");
        let root = PathBuf::from(env::var("HOME").unwrap());
        let plugins = crate::plugins::load_plugins(&root);
        let error = build_mac_app_bundle_native(None, &root, &plugins).unwrap_err();
        assert!(error.contains("codesign failed"), "{error}");
    } else if env::var("CITO_SETUP_TEST_LAUNCH_CONFIG").is_ok() {
        let root = PathBuf::from(env::var("HOME").unwrap());
        let plugins = crate::plugins::load_plugins(&root);
        use std::os::unix::fs::MetadataExt;
        let path = set_launch_at_login(true, &root.join("installed"), &root, &plugins).unwrap();
        let previous = fs::File::open(&path).unwrap();
        set_launch_at_login(true, &root.join("installed"), &root, &plugins).unwrap();
        let metadata = fs::metadata(&path).unwrap();
        assert_ne!(previous.metadata().unwrap().ino(), metadata.ino());
        assert_eq!(metadata.permissions().mode() & 0o777, 0o644);
    } else if env::var("CITO_SETUP_TEST_LOAD_CONFIG").is_ok() {
        let (config, _) = crate::plugins::load_native_config().unwrap();
        assert_eq!(
            config.config_path,
            PathBuf::from(env::var("HOME").unwrap()).join("custom/config.json")
        );
    } else {
        run_setup_cli(&args);
    }
}

fn cli_child(home_dir: &Path, state_dir: &Path, args: &[&str]) -> std::process::Output {
    fs::create_dir_all(home_dir.join("bundled")).unwrap();
    Command::new(env::current_exe().unwrap())
        .args([
            "--ignored",
            "setup_cli_process_worker",
            "--test-threads=1",
            "--nocapture",
        ])
        .env_clear()
        .env("PATH", env::var("PATH").unwrap())
        .env("HOME", home_dir)
        .env("CITO_STATE_DIR", state_dir)
        .env("CITO_CONFIG_PATH", state_dir.join("config.json"))
        .env("CITO_BUILTIN_PLUGINS_DIR", home_dir.join("bundled"))
        .env("CITO_DISABLE_UI", "1")
        .env("CITO_UI_HEADLESS", "1")
        .env("CITO_SETUP_TEST_ARGS", serde_json::to_string(args).unwrap())
        .output()
        .unwrap()
}

#[cfg(target_os = "macos")]
#[test]
fn app_bundle_permissions_are_public_under_private_umask() {
    let (root, _) = fixture();
    let bundled = root.join("bundled/sample");
    fs::create_dir_all(bundled.join("bin")).unwrap();
    fs::write(
        bundled.join("plugin.json"),
        r#"{"id":"sample","command":["./bin/hook"],"displayName":"Distribution"}"#,
    )
    .unwrap();
    fs::write(bundled.join("bin/source.rs"), "// Not a runtime resource").unwrap();
    fs::write(bundled.join("README.md"), "Development notes").unwrap();
    fs::write(bundled.join("package.json"), "{}").unwrap();
    fs::set_permissions(
        bundled.join("package.json"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    fs::write(bundled.join("bin/hook"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(bundled.join("bin/hook"), fs::Permissions::from_mode(0o700)).unwrap();
    let output = cli_child(&root, &root, &["test-private-build-app"]);
    assert!(output.status.success(), "{output:?}");
    let app = root.join("Applications/Cito.app");
    let shipped = app.join("Contents/Resources/plugins/sample");
    assert_eq!(
        crate::plugins::parse_manifest_dir(&shipped, true)
            .unwrap()
            .display_name,
        "Distribution"
    );
    // The state contains a same-ID override; a sibling from the package must still ship.
    let siblings = crate::plugins::load_plugins_readonly(&root);
    let sibling = siblings.plugins.iter().find(|p| p.is_builtin).unwrap();
    assert!(shipped
        .parent()
        .unwrap()
        .join(&sibling.id)
        .join("plugin.json")
        .is_file());
    assert!(!shipped.join("bin/source.rs").exists());
    assert!(!shipped.join("README.md").exists());
    for (path, mode) in [
        ("", 0o755),
        ("Contents", 0o755),
        ("Contents/Info.plist", 0o644),
        ("Contents/MacOS/Cito", 0o755),
        ("Contents/Helpers/cito-native", 0o755),
        ("Contents/Helpers/Cito.app/Contents/MacOS/cito-ui", 0o755),
        ("Contents/Helpers/Cito.app/Contents/Info.plist", 0o644),
        (
            "Contents/Helpers/Cito.app/Contents/Resources/AppIcon.icns",
            0o644,
        ),
        ("Contents/Resources/AppIcon.icns", 0o644),
        ("Contents/Resources/plugins/sample", 0o755),
        ("Contents/Resources/plugins/sample/package.json", 0o644),
        ("Contents/Resources/plugins/sample/bin/hook", 0o755),
        ("Contents/_CodeSignature/CodeResources", 0o644),
    ] {
        assert_eq!(
            fs::metadata(app.join(path)).unwrap().permissions().mode() & 0o7777,
            mode,
            "{path}"
        );
    }
    assert_eq!(
        fs::metadata(root.join("bin")).unwrap().permissions().mode() & 0o777,
        0o700
    );
    fs::remove_dir_all(root).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn unrelated_native_daemon_is_not_a_bundle_owner() {
    use std::io::Write;
    use std::process::Stdio;

    let (root, plugins) = fixture();
    let _cleanup = Candidate(root.clone());
    let app = root.join("CustomFake.app");
    build_mac_app_bundle_native(app.to_str(), &root, &plugins).unwrap();
    // Even the correct signed outer identifier cannot vouch for a substituted helper.
    let fake = app.join("Contents/Helpers/cito-native");
    fs::remove_file(&fake).unwrap();
    let mut compiler = Command::new("/usr/bin/cc")
        .args(["-x", "c", "-", "-o"])
        .arg(&fake)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(
        compiler.stdin.take().unwrap(),
        "#include <stdio.h>\nint main(void) {{ return getchar() != EOF; }}"
    )
    .unwrap();
    assert!(compiler.wait().unwrap().success());
    let mut child = Command::new(&fake)
        .arg("daemon")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    let executable = crate::support::process_executable_path(pid);
    let role = crate::support::process_command(pid);
    let rejected = crate::plugins::verify_daemon_process(pid as i32);
    assert!(child.wait().unwrap().success()); // EOF, not a signal.
    assert_eq!(executable, Some(fake.canonicalize().unwrap()));
    assert_eq!(role.unwrap().split('\0').nth(1), Some("daemon"));
    assert!(rejected.is_err());
}

#[cfg(target_os = "macos")]
#[test]
fn moved_bundle_daemon_remains_verifiable_through_rebuild() {
    use crate::plugins::verify_daemon_process;
    const TEST: &str = "core::setup::tests::moved_bundle_daemon_remains_verifiable_through_rebuild";
    if let Ok(pid) = env::var("TEST_BUNDLE_OWNER_PID") {
        let pid = pid.parse().unwrap();
        assert!(!crate::support::user_processes().unwrap().contains(&pid));
        verify_daemon_process(pid as i32).unwrap();
        return;
    }
    let (root, plugins) = fixture();
    let _cleanup = Candidate(root.clone());
    let (app, _) = build_mac_app_bundle_native(None, &root, &plugins).unwrap();
    let helper = app.join("Contents/Helpers/cito-native");
    let owner = |role: &[&str]| {
        use std::io::{BufRead, BufReader};
        let mut child = Command::new(&helper)
            .args(role)
            .args([
                "--ignored",
                "--exact",
                "core::plugins::tests::daemon_owner",
                "--nocapture",
            ])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // Wait for dyld to finish loading the helper before moving its bundle.
        let ready = BufReader::new(child.stdout.take().unwrap())
            .lines()
            .any(|line| line.unwrap().ends_with("ready"));
        assert!(ready, "helper exited: {:?}", child.wait());
        child
    };
    let mut other = owner(&[]);
    let rejected = verify_daemon_process(other.id() as i32);
    let _ = other.kill();
    other.wait().unwrap();
    assert!(rejected.is_err());

    let mut daemon = owner(&["daemon"]);
    let moved = root.join("Cito.app");
    let verify = || -> Result<_, String> {
        fs::rename(&app, &moved).map_err(|e| e.to_string())?;
        verify_daemon_process(daemon.id() as i32)?;
        let (_, _, _previous) = build_mac_app_bundle_from_root(
            moved.to_str(),
            &root,
            &plugins,
            &crate::plugins::resolve_package_root(),
        )?;
        // Like a daemon reparented to launchd, this sibling is outside discovery.
        Command::new(env::current_exe().unwrap())
            .args(["--exact", TEST])
            .env("TEST_BUNDLE_OWNER_PID", daemon.id().to_string())
            .env("CITO_PROCESS_DISCOVERY_ROOT_PID", daemon.id().to_string())
            .output()
            .map_err(|e| e.to_string())
    };
    let result = verify();
    let _ = daemon.kill();
    daemon.wait().unwrap();
    let output = result.unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
}

#[cfg(target_os = "macos")]
#[test]
fn app_bundle_rejects_invalid_signing_identity() {
    let (root, _) = fixture();
    let shim = root.join("bin/cito");
    fs::create_dir_all(shim.parent().unwrap()).unwrap();
    fs::write(&shim, "previous shim").unwrap();
    let result = cli_child(&root, &root, &["test-codesign-failure"]);
    assert_eq!(fs::read_to_string(shim).unwrap(), "previous shim");
    assert!(!root.join("Applications/Cito.app").exists());
    fs::remove_dir_all(root).unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn app_bundle_preview_rejects_unreadable_inputs_and_non_directory_destinations() {
    let (root, plugins) = fixture();
    fs::create_dir_all(root.join("bin")).unwrap();
    let ui = root.join("bin/cito-ui-darwin-arm64");
    fs::write(&ui, "#!/bin/sh\nexit 0\n").unwrap();
    for (mode, expected) in [(0o000, "os error 13"), (0o655, "executable by its owner")] {
        fs::set_permissions(&ui, fs::Permissions::from_mode(mode)).unwrap();
        let preview = app_bundle::bundle_inputs(None, &root, &root).err().unwrap();
        let error = build_mac_app_bundle_from_root(None, &root, &plugins, &root).unwrap_err();
        assert_eq!(error, preview);
        assert!(error.contains(expected), "{error}");
        assert!(!root.join("Applications").exists());
    }
    fs::set_permissions(&ui, fs::Permissions::from_mode(0o755)).unwrap();
    let icon = root.join("bin/AppIcon.icns");
    fs::write(&icon, "icon fixture").unwrap();
    fs::set_permissions(&icon, fs::Permissions::from_mode(0o000)).unwrap();
    let assert_rejected = |dest: Option<&str>, expected: &str| {
        let preview = app_bundle::bundle_inputs(dest, &root, &root).err().unwrap();
        let error = build_mac_app_bundle_from_root(dest, &root, &plugins, &root).unwrap_err();
        assert_eq!(error, preview);
        assert!(error.contains(expected), "{error}");
    };
    assert_rejected(None, "Cannot read");
    fs::set_permissions(&icon, fs::Permissions::from_mode(0o644)).unwrap();
    for name in ["occupied", "Occupied.app"] {
        let dest = root.join(name);
        fs::write(&dest, "keep").unwrap();
        assert_rejected(dest.to_str(), name);
        assert_eq!(fs::read_to_string(dest).unwrap(), "keep");
    }
    let dangling = root.join("dangling");
    std::os::unix::fs::symlink(root.join("absent"), &dangling).unwrap();
    assert_rejected(dangling.to_str(), "dangling");
    assert!(!root.join("Applications").exists());
    fs::remove_dir_all(root).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn app_bundle_rejects_plugin_copy_failure() {
    let (root, _) = fixture();
    let bundled = root.join("bundled/sample");
    fs::create_dir_all(&bundled).unwrap();
    fs::write(
        bundled.join("plugin.json"),
        r#"{"id":"sample","command":["sample"],"displayName":"Sample"}"#,
    )
    .unwrap();
    let unreadable = bundled.join("unreadable");
    fs::write(&unreadable, "plugin resource").unwrap();
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
    let result = cli_child(&root, &root, &["--build-app"]);
    assert!(!root.join("Applications/Cito.app").exists());
    assert_eq!(fs::read_dir(root.join("Applications")).unwrap().count(), 0);
    fs::remove_dir_all(root).unwrap();
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains("Permission denied"), "{error}");
    assert!(!error.contains("os error"), "{error}");
}

#[test]
fn cli_dry_run_guards_build_uninstall_and_disable() {
    let (root, _) = fixture();
    fs::create_dir_all(root.join("bin")).unwrap();
    fs::write(root.join("bin/sentinel"), "keep").unwrap();
    fs::write(
        root.join("config.json"),
        "{\"hubs\":{\"local\":{\"url\":\"local://\"}}}",
    )
    .unwrap();
    fs::create_dir_all(root.join("bundled")).unwrap();
    fn snapshot(path: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        let mut files = std::collections::BTreeMap::new();
        for entry in fs::read_dir(path).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files.insert(path.clone(), Vec::new());
                files.extend(snapshot(&path));
            } else {
                files.insert(path.clone(), fs::read(&path).unwrap());
            }
        }
        files
    }
    let before = snapshot(&root);
    let status = cli_child(
        &root,
        &root,
        &[
            "--json",
            "--dry-run",
            "--status",
            #[cfg(target_os = "macos")]
            "--build-app",
            #[cfg(target_os = "macos")]
            "unreachable.app",
        ],
    );
    assert!(status.status.success());
    let text = String::from_utf8(status.stdout).unwrap();
    assert!(text.contains("configExists") && !text.contains("unreachable.app"));
    for args in [
        #[cfg(target_os = "macos")]
        vec!["--dry-run", "--build-app"],
        vec!["--dry-run", "--uninstall", "--purge-data"],
        vec!["--dry-run", "--disable", "sample"],
    ] {
        let result = cli_child(&root, &root, &args);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(snapshot(&root), before);
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cli_rejects_conflicting_setup_operations_before_writes() {
    let (root, _) = fixture();
    let state = root.join("state");
    for args in [
        #[cfg(target_os = "macos")]
        &["--build-app", "--uninstall"][..],
        &["--dry-run", "--status", "--uninstall"][..],
        &["--login-item", "--no-login-item"],
        &["--no-share-hub", "--share-hub"],
        &["--enable=sample", "--disable=sample"],
        &["--remove-hub=work", "--enable-hub=work"],
        &[
            "--remove-hub=work",
            "--hub=work",
            "--url=http://127.0.0.1:1",
        ],
    ] {
        let output = cli_child(&root, &state, args);
        assert!(!output.status.success(), "{args:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("exclusive")
                || error.contains("separately")
                || error.contains("Conflicting"),
            "{args:?}: {error}"
        );
        assert!(!state.exists(), "{args:?}");
    }
    fs::remove_dir_all(root).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn cli_build_app_matches_dry_run_with_separate_home_and_state() {
    let (root, _) = fixture();
    let home = root.join("home");
    let state = root.join("state");
    let result_json = |args: &[&str]| -> Value {
        let output = cli_child(&home, &state, args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        // The isolated worker also prints the Rust test harness summary.
        serde_json::from_str(&stdout[stdout.find('{').unwrap()..=stdout.rfind('}').unwrap()])
            .unwrap()
    };
    for (destination, expected) in [
        (None, state.join("Applications/Cito.app")),
        (
            Some(root.join("directory").display().to_string()),
            root.join("directory/Cito.app"),
        ),
        (
            Some(root.join("Custom.app").display().to_string()),
            root.join("Custom.app"),
        ),
        (
            Some("~/directory".to_string()),
            home.join("directory/Cito.app"),
        ),
        (Some("~/Custom.app".to_string()), home.join("Custom.app")),
        (
            Some("~/Trailing.app/".to_string()),
            home.join("Trailing.app"),
        ),
    ] {
        let mut args = vec!["--json", "--build-app"];
        if let Some(dest) = destination.as_deref() {
            args.push(dest);
        }
        args.push("--dry-run");
        let preview = result_json(&args);
        assert_eq!(preview["actions"][0]["path"], json!(expected));
        assert!(!expected.exists(), "Dry-run must not create the bundle");
        assert!(!state.exists(), "Dry-run must not create local state");
        args.pop();
        let built = result_json(&args);
        assert_eq!(built["appPath"], preview["actions"][0]["path"]);
        assert!(expected.join("Contents/Info.plist").is_file());
        assert!(expected.join("Contents/Helpers/cito-native").is_file());
        fs::remove_dir_all(&state).unwrap();
    }
    assert!(!home.join("Applications/Cito.app").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cli_uninstall_covers_state_and_home_bundles_without_duplicate_actions() {
    for shared_home in [false, true] {
        for symlink in [false, true] {
            for purge in [false, true] {
                let (root, _) = fixture();
                let home = root.join("home");
                let state = if shared_home {
                    home.clone()
                } else {
                    root.join("state")
                };
                fs::create_dir_all(&state).unwrap();
                let external_config = root.join("settings/config.json");
                fs::create_dir_all(external_config.parent().unwrap()).unwrap();
                fs::write(&external_config, "{}").unwrap();
                let backup = external_config.with_file_name(format!(
                    "config.json.bak.{}",
                    crate::support::random_uuid_v4()
                ));
                let lock = external_config.with_file_name("config.json.lock");
                fs::write(&backup, "private backup").unwrap();
                fs::write(&lock, "").unwrap();
                std::os::unix::fs::symlink(&external_config, state.join("config.json")).unwrap();
                let outside = root.join("Applications/Cito.app");
                fs::create_dir_all(&outside).unwrap();
                fs::write(outside.join("sentinel"), "unrelated bundle").unwrap();
                let mut targets = vec![
                    state.join("Applications/Cito.app"),
                    home.join("Applications/Cito.app"),
                ];
                targets.dedup();
                for target in &targets {
                    fs::create_dir_all(target.parent().unwrap()).unwrap();
                    if symlink {
                        std::os::unix::fs::symlink(&outside, target).unwrap();
                    } else {
                        // Only macOS can establish ownership with a signed bundle.
                        #[cfg(not(target_os = "macos"))]
                        fs::create_dir(target).unwrap();
                        #[cfg(target_os = "macos")]
                        build_mac_app_bundle_native(
                            target.to_str(),
                            &state,
                            &LoadedPlugins {
                                plugins: vec![],
                                rejected_ids: Default::default(),
                            },
                        )
                        .unwrap();
                    }
                }
                let mut args = vec!["--json", "--uninstall"];
                if purge {
                    args.push("--purge-data");
                }
                let output = cli_child(&home, &state, &args);
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                let stdout = String::from_utf8(output.stdout).unwrap();
                let result: Value = serde_json::from_str(
                    &stdout[stdout.find('{').unwrap()..=stdout.rfind('}').unwrap()],
                )
                .unwrap();
                let actions = result["actions"].as_array().unwrap();
                assert_eq!(external_config.exists(), !purge);
                assert_eq!(backup.exists(), !purge);
                assert!(lock.exists(), "Keep the config writer inode");
                for target in &targets {
                    let removed = cfg!(target_os = "macos") && (symlink || purge);
                    assert_eq!(fs::symlink_metadata(target).is_err(), removed);
                    assert_eq!(
                        actions
                            .iter()
                            .filter(|a| a["path"] == json!(target))
                            .count(),
                        usize::from(removed)
                    );
                }
                assert_eq!(
                    fs::read_to_string(outside.join("sentinel")).unwrap(),
                    "unrelated bundle"
                );
                fs::remove_dir_all(root).unwrap();
            }
        }
    }
}

#[test]
fn setup_url_alone_uses_advertised_name_without_overwriting_other_profiles() {
    let (root, _) = fixture();
    let engine = crate::core::hub::HubEngine::open(&root.join("hub")).unwrap();
    let mut auth = crate::core::auth::HubAuth::new("none", None, None, None).unwrap();
    auth.advertise_name(Some("Acme-Cloud")).unwrap();
    let server = engine.start_server("127.0.0.1", 0, auth).unwrap();
    let url = format!("http://{}", server.address);
    let path = root.join("config.json");
    let initial = json!({"hubs":{"acme-cloud":{"url":"local://"}}});
    for (extra, name) in [
        (vec![], "Acme-Cloud-2"),
        (vec!["--hub", "Work Internal"], "Work-Internal"),
    ] {
        fs::write(&path, initial.to_string()).unwrap();
        let mut args = vec!["--url", &url, "--default"];
        args.extend(extra);
        let output = cli_child(&root, &root, &args);
        assert!(output.status.success(), "{output:?}");
        let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["default_hub"], name);
        assert_eq!(saved["hubs"][name]["url"], url);
        assert!(saved["hubs"][name].get("discovered_name").is_none());
        assert_eq!(saved["hubs"]["acme-cloud"]["url"], "local://");
    }
    let bytes = fs::read(&path).unwrap();
    let rejected = cli_child(
        &root,
        &root,
        &["--url", &url, "--auth", "token", "--token", "shared-key"],
    );
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("Choose No Auth."));
    assert_eq!(fs::read(&path).unwrap(), bytes);
    let before =
        json!({"hubs":{"acme-cloud":{"url":url,"authMode":"token","token":"saved-token"}}});
    fs::write(&path, before.to_string()).unwrap();
    let output = cli_child(&root, &root, &["--url", &url]);
    assert!(output.status.success(), "{output:?}");
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(saved["hubs"].get("Acme-Cloud").is_none());
    assert_eq!(saved["hubs"]["acme-cloud"]["authMode"], "token");
    assert_eq!(saved["hubs"]["acme-cloud"]["token"], "saved-token");

    // A server's advertised name cannot choose between two saved accounts.
    let mut ambiguous = saved;
    ambiguous["hubs"]["second"] = json!({"url":url,"user":"bob","authMode":"none"});
    fs::write(&path, ambiguous.to_string()).unwrap();
    let output = cli_child(&root, &root, &["--url", &url]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Specify a Hub name"));
    assert_eq!(fs::read_to_string(&path).unwrap(), ambiguous.to_string());
    let output = cli_child(&root, &root, &["--url", &url, "--user", "carol"]);
    assert!(output.status.success(), "{output:?}");
    let joined: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        joined["hubs"]["acme-cloud"],
        ambiguous["hubs"]["acme-cloud"]
    );
    let fresh = &joined["hubs"]["Acme-Cloud-2"];
    assert_eq!(fresh["user"], "carol");
    assert_eq!(fresh["authMode"], "none");
    assert!(fresh.get("token").is_none());
    server.shutdown();
    engine.shutdown();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn offline_metadata_edit_preserves_a_legacy_empty_token_without_discovery() {
    let (root, _) = fixture();
    let _cleanup = Candidate(root.clone());
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let path = root.join("config.json");
    fs::write(
        &path,
        json!({"hubs":{"work":{"url":url,"authMode":"token","token":""}}}).to_string(),
    )
    .unwrap();
    let output = cli_child(
        &root,
        &root,
        &[
            "--hub", "work", "--url", &url, "--user", "bob", "--trust", "trusted",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let work = &saved["hubs"]["work"];
    assert_eq!(work["authMode"], "token");
    assert_eq!(work["token"], "");
    assert_eq!(work["user"], "bob");
    assert_eq!(work["trust"], "trusted");
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn remote_default_changes_preserve_local_hub_opt_out() {
    let (root, _) = fixture();
    let path = root.join("config.json");
    fs::write(
        &path,
        r#"{"defaultHub":"personal","hubs":{"personal":{"url":"https://personal.example.com"}}}"#,
    )
    .unwrap();
    for (name, url, disable_local, expected) in [
        ("work", "https://work.example.com", false, true),
        ("personal", "https://personal.example.com", true, false),
        ("work", "https://work.example.com", false, false),
    ] {
        let mut args = vec!["--hub", name, "--url", url, "--auth", "none", "--default"];
        if disable_local {
            args.extend(["--disable-hub", "local"]);
        }
        let result = cli_child(&root, &root, &args);
        assert!(result.status.success(), "{result:?}");
        let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["default_hub"], name);
        assert_eq!(saved["hubs"]["local"]["url"], "local://");
        assert_eq!(saved["hubs"]["local"]["enabled"], expected);
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cli_rejects_disabling_or_removing_the_last_enabled_hub() {
    let (root, _) = fixture();
    let _cleanup = Candidate(root.clone());
    let path = root.join("config.json");
    let config = r#"{"hubs":{"local":{"url":"local://","disabled":true},"work":{"url":"https://work.example.com"}}}"#;
    fs::write(&path, config).unwrap();
    for args in [["--disable-hub", "work"], ["--remove-hub", "work"]] {
        let output = cli_child(&root, &root, &args);
        assert!(!output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("At least one Hub must remain enabled"),
            "{output:?}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), config);
    }
    let output = cli_child(
        &root,
        &root,
        &["--disable-hub", "work", "--enable-hub", "local"],
    );
    assert!(output.status.success(), "{output:?}");
    let saved: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(saved["default_hub"], "local");
    assert_eq!(saved["hubs"]["work"]["enabled"], false);
    assert_eq!(saved["hubs"]["local"]["enabled"], true);
}

#[test]
fn cli_share_updates_preserve_host_settings_and_aliases() {
    let (root, _) = fixture();
    for key in ["host_hub", "hostHub"] {
        let mut raw = json!({"hubs":{"local":{"url":"local://"}}});
        raw[key] = json!({"enabled":false,"port":4291,"token":"retained","bind":"127.0.0.1","auth_mode":"none","extension":{"value":7}});
        fs::write(root.join("config.json"), raw.to_string()).unwrap();
        for (args, enabled, port, trust) in [
            (vec!["--share-hub"], true, 4291, "untrusted"),
            (
                vec!["--share-port", "5301", "--share-trust", "trusted"],
                true,
                5301,
                "trusted",
            ),
            (vec!["--no-share-hub"], false, 5301, "trusted"),
        ] {
            let output = cli_child(&root, &root, &args);
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let config: Value =
                serde_json::from_str(&fs::read_to_string(root.join("config.json")).unwrap())
                    .unwrap();
            assert_eq!(
                config["host_hub"],
                json!({"enabled":enabled,"port":port,"token":"retained","bind":"127.0.0.1","auth_mode":"none","trust":trust,"extension":{"value":7}})
            );
            assert!(config.get("hostHub").is_none());
        }
    }
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn cli_updates_offline_remote_trust_by_name_and_canonical_url() {
    let (root, _) = fixture();
    let path = root.join("config.json");
    let _cleanup = Candidate(root.clone());
    for (saved_url, selector_url) in [
        (
            "https://hub.example.com/team",
            "https://HUB.example.com:443/team/",
        ),
        (
            "https://hub.example.com/team/ ",
            "https://HUB.example.com:443/team/%20",
        ),
    ] {
        let mut profile = json!({"url":saved_url,"enabled":false,"authMode":"token","token":"retained","user":"alice","trust":"untrusted"});
        fs::write(&path, json!({"hubs":{"work":profile}}).to_string()).unwrap();
        for (selector, target, trust) in [
            ("--hub", "work", "trusted"),
            ("--url", selector_url, "untrusted"),
        ] {
            let result = cli_child(&root, &root, &[selector, target, "--trust", trust]);
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            let config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            profile["trust"] = json!(trust);
            assert_eq!(config["hubs"]["work"], profile);
            assert_eq!(config["default_hub"], "local");
        }
    }

    let before =
        r#"{"hubs":{"work":{"url":"http://127.0.0.1:4291 ","enabled":false,"trust":"untrusted"}}}"#;
    fs::write(&path, before).unwrap();
    let result = cli_child(&root, &root, &["--hub", "work", "--trust", "trusted"]);
    assert!(!result.status.success(), "{result:?}");
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("invalid port number"),
        "{result:?}"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), before);
}

#[test]
fn cli_edits_oidc_session_defaults_without_changing_inbox_or_auto_listen() {
    let (root, _) = fixture();
    let _cleanup = Candidate(root.clone());
    let path = root.join("config.json");
    fs::write(&path, json!({"hubs":{
        "work":{"url":"https://hub.example.com/team","authMode":"oidc","issuer":"https://id.example.com","clientId":"client","enabled":false,"autoListen":true},
        "personal":{"url":"https://private.example.com","authMode":"token","token":"shared"},
        "open":{"url":"https://open.example.com","authMode":"none"}
    }}).to_string()).unwrap();
    let read = || serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap();
    for (alias, canonical) in [
        ("everyone", "workspace"),
        ("only-me", "self"),
        ("self", "self"),
        ("workspace", "workspace"),
    ] {
        let output = cli_child(
            &root,
            &root,
            &["--hub", "work", "--default-session-scope", alias],
        );
        assert!(output.status.success(), "{output:?}");
        let profile = &read()["hubs"]["work"];
        assert_eq!(profile["defaultSessionScope"], canonical);
        assert_eq!(profile["autoListen"], true);
        assert!(profile.get("default_session_scope").is_none());
        assert!(profile.get("human_scope").is_none());
    }
    let before = fs::read(&path).unwrap();
    for hub in ["personal", "open", "local"] {
        let output = cli_child(
            &root,
            &root,
            &["--hub", hub, "--default-session-scope=everyone"],
        );
        assert!(!output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("OIDC"),
            "{output:?}"
        );
        assert_eq!(fs::read(&path).unwrap(), before);
    }
    let run = |args: &[&str]| {
        let output = cli_child(&root, &root, args);
        assert!(output.status.success(), "{output:?}");
    };
    run(&[
        "--hub",
        "work",
        "--url",
        "https://HUB.example.com:443/team/",
    ]);
    assert_eq!(read()["hubs"]["work"]["defaultSessionScope"], "workspace");
    assert_eq!(read()["hubs"]["work"]["autoListen"], true);
    run(&["--hub", "work", "--no-auto-listen"]);
    assert_eq!(read()["hubs"]["work"]["autoListen"], false);
    let output = cli_child(
        &root,
        &root,
        &["--hub", "work", "--auto-listen", "--no-auto-listen"],
    );
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(read()["hubs"]["work"]["autoListen"], false);
    run(&["--hub", "work", "--auto-listen"]);
    assert_eq!(read()["hubs"]["work"]["autoListen"], true);
    run(&[
        "--hub",
        "work",
        "--url",
        "https://hub.example.com/other",
        "--auth",
        "oidc",
        "--issuer",
        "https://id.example.com",
        "--client-id",
        "client",
    ]);
    assert!(read()["hubs"]["work"].get("defaultSessionScope").is_none());
    assert_eq!(read()["hubs"]["work"]["autoListen"], false);
}

#[test]
fn setup_uses_discovery_auth_precedence_for_mixed_credentials() {
    let (root, _) = fixture();
    let _cleanup = Candidate(root.clone());
    for (name, url, expected) in [
        ("work", "http://127.0.0.1:1", "token"),
        ("local", "local://", "none"),
    ] {
        let result = cli_child(
            &root,
            &root,
            &[
                "--hub",
                name,
                "--url",
                url,
                "--token",
                "secret",
                "--issuer",
                "https://id.example.com",
            ],
        );
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let saved: Value =
            serde_json::from_slice(&fs::read(root.join("config.json")).unwrap()).unwrap();
        assert_eq!(saved["hubs"][name]["authMode"], expected);
    }
}

#[test]
fn cli_rejects_malformed_config_before_writes() {
    let (root, _) = fixture();
    fs::write(root.join("config.json"), "{broken").unwrap();
    let result = cli_child(&root, &root, &["--enable", "sample"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("Invalid JSON"));
    assert_eq!(
        fs::read_to_string(root.join("config.json")).unwrap(),
        "{broken"
    );
    assert!(!root.join("config.json.lock").exists());
    assert!(!root.join("bin").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cli_targets_requested_harness_and_hub_only_updates_skip_all_applies() {
    let (root, _) = fixture();
    let script = "#!/bin/sh\nIFS= read -r request\nprintf '%s\\n' \"$request\" >> calls.jsonl\nprintf '{\"ok\":true,\"installed\":true,\"configured\":true,\"paths\":[],\"actions\":[]}\\n'\n";
    fs::write(root.join("plugins/sample/bin/sample"), script).unwrap();
    fs::create_dir_all(root.join("plugins/other/bin")).unwrap();
    fs::write(
        root.join("plugins/other/plugin.json"),
        r#"{"id":"other","displayName":"Other","command":["./bin/other"]}"#,
    )
    .unwrap();
    fs::write(root.join("plugins/other/bin/other"), script).unwrap();
    fs::set_permissions(
        root.join("plugins/other/bin/other"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let apply_count = |id: &str| {
        fs::read_to_string(root.join("plugins").join(id).join("calls.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter(|line| serde_json::from_str::<Value>(line).unwrap()["op"] == "setup_apply")
            .count()
    };
    let result = cli_child(&root, &root, &["--enable", "sample"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!((apply_count("sample"), apply_count("other")), (1, 0));
    let result = cli_child(
        &root,
        &root,
        &[
            "--hub",
            "cloud",
            "--url",
            "http://127.0.0.1:1",
            "--auth",
            "NoNe",
        ],
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!((apply_count("sample"), apply_count("other")), (1, 0));
    let config: Value =
        serde_json::from_str(&fs::read_to_string(root.join("config.json")).unwrap()).unwrap();
    assert_eq!(config["hubs"]["cloud"]["authMode"], "none");
    assert!(String::from_utf8_lossy(&result.stderr).contains("Cito will retry automatically"));
    let result = cli_child(&root, &root, &[]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!((apply_count("sample"), apply_count("other")), (2, 1));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn tilde_config_path_is_expanded_by_setup_and_config_loader() {
    let (root, _) = fixture();
    fs::create_dir_all(root.join("custom")).unwrap();
    fs::write(
        root.join("custom/config.json"),
        r#"{"hubs":{"local":{"url":"local://"}}}"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("bundled")).unwrap();
    for loader in [false, true] {
        let mut cmd = Command::new(env::current_exe().unwrap());
        cmd.args([
            "--ignored",
            "setup_cli_process_worker",
            "--test-threads=1",
            "--nocapture",
        ])
        .env("HOME", &root)
        .env("CITO_STATE_DIR", &root)
        .env("CITO_CONFIG_PATH", "~/custom/config.json")
        .env("CITO_BUILTIN_PLUGINS_DIR", root.join("bundled"))
        .env_remove("CITO_PLUGIN_PATH")
        .env("CITO_SETUP_TEST_ARGS", "[\"--status\",\"--json\"]");
        if loader {
            cmd.env("CITO_SETUP_TEST_LOAD_CONFIG", "1");
        }
        let result = cmd.output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        if !loader {
            assert!(String::from_utf8_lossy(&result.stdout).contains(
                &root
                    .join("custom/config.json")
                    .to_string_lossy()
                    .to_string()
            ));
        }
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn shim_install_stages_only_builtins_and_preserves_external_sources() {
    let (root, mut plugins) = fixture();
    let external = plugins.plugins[0].clone();
    let builtin = crate::plugins::load_plugins(&root)
        .plugins
        .into_iter()
        .find(|p| p.is_builtin && p.command[0].starts_with("./"))
        .unwrap();
    plugins.plugins.push(builtin.clone());
    let installed = root.join("installed");
    ensure_cli_shims_native(&installed, &plugins).unwrap();
    let staged = staged_plugins_dir(&installed).join(&builtin.id);
    let binary = staged.join(&builtin.command[0]);
    assert!(binary.is_file());
    assert_eq!(
        fs::metadata(&binary).unwrap().permissions().mode() & 0o111,
        0o111
    );
    assert!(!installed.join("plugins").exists());
    assert!(is_staged_plugin_intact(&installed, &external));
    assert_eq!(
        fs::read(external.plugin_dir.join("bin/sample")).unwrap(),
        SAMPLE_DRIVER.as_bytes()
    );
    let mut names = fs::read_dir(installed.join("bin"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(names, vec!["cito", "cito-mcp"]);
    for name in names {
        assert!(!fs::read_to_string(installed.join("bin").join(name))
            .unwrap()
            .contains(&staged_plugins_dir(&installed).display().to_string()));
    }
    // Reinstalling a staged descriptor keeps the package as its repair source.
    let manifest = staged.join("plugin.json");
    let mut stale: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    stale["version"] = json!("0.0.0");
    fs::write(&manifest, stale.to_string()).unwrap();
    assert!(!is_staged_plugin_intact(&installed, &builtin));
    plugins.plugins[1] = crate::plugins::parse_manifest_dir(&staged, true).unwrap();
    ensure_cli_shims_native(&installed, &plugins).unwrap();
    assert!(is_staged_plugin_intact(&installed, &builtin));
    let original = fs::read(&binary).unwrap();
    let mut changed = original.clone();
    changed[0] ^= 1;
    fs::write(&binary, changed).unwrap();
    assert!(is_staged_plugin_intact(&installed, &builtin));
    ensure_single_plugin_staged(&installed, &builtin).unwrap();
    assert_eq!(fs::read(binary).unwrap(), original);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn setup_selection_only_applies_explicit_targets_or_bare_stable_defaults() {
    let (root, plugins) = fixture();
    let sample = &plugins.plugins[0];
    let empty = HashSet::new();
    assert!(!should_setup_harness(sample, &empty, false));
    assert!(should_setup_harness(sample, &empty, true));
    assert!(!should_setup_harness(
        sample,
        &HashSet::from(["other".to_string()]),
        false
    ));
    assert!(should_setup_harness(
        sample,
        &HashSet::from(["sample".to_string()]),
        false
    ));
    let mut experimental = sample.clone();
    experimental.tier = "experimental".to_string();
    assert!(!should_setup_harness(&experimental, &empty, true));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn credential_save_restricts_existing_external_config_mode() {
    let (root, _) = fixture();
    let path = root.join("external/config.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, r#"{"user":"alice"}"#).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let next = r#"{"user":"alice","token":"secret"}"#;
    let action = mutate_file("cito", &path, false, Some(0o600), |_| {
        Ok((
            "updated".into(),
            Some(next.into()),
            "Save credentials".into(),
        ))
    })
    .unwrap();
    assert_eq!(action.status, "updated");
    assert_eq!(fs::read_to_string(&path).unwrap(), next);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let backup = PathBuf::from(action.backup_path.unwrap());
    assert_eq!(fs::read_to_string(&backup).unwrap(), r#"{"user":"alice"}"#);
    assert_eq!(
        fs::metadata(backup).unwrap().permissions().mode() & 0o777,
        0o600
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn malformed_mutation_preserves_original_bytes_and_dry_run_creates_nothing() {
    let (root, _) = fixture();
    let path = root.join("config.json");
    fs::write(&path, "{broken").unwrap();
    assert!(mutate_file("cito", &path, false, None, |_| Ok((
        "updated".to_string(),
        Some("{}".to_string()),
        "Replace".to_string()
    )))
    .is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "{broken");
    assert!(!root.join("config.json.lock").exists());
    let absent = root.join("absent/config.json");
    let result = mutate_file("cito", &absent, true, None, |_| {
        Ok((
            "created".to_string(),
            Some("{}".to_string()),
            "Create".to_string(),
        ))
    })
    .unwrap();
    assert_eq!(result.status, "created");
    assert!(!absent.parent().unwrap().exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn uninstall_only_downgrades_explicit_daemon_detach_pending_receipts() {
    let receipt = json!({"ok":false,"error":"DETACH_PENDING: Hub unreachable"});
    assert_eq!(deferred_detach(400, &receipt), receipt["error"].as_str());
    assert_eq!(deferred_detach(503, &receipt), None);
    assert_eq!(
        deferred_detach(400, &json!({"error":receipt["error"]})),
        None
    );
    assert_eq!(
        deferred_detach(
            400,
            &json!({"ok":false,"error":"STATE_ERROR: DETACH_PENDING: database unavailable"})
        ),
        None
    );
}

#[test]
fn cli_pending_hub_removal_is_atomic_with_config_and_fences_stale_completion() {
    use crate::core::config::{with_config_lock, ConfigSnapshot};
    let (root, _) = fixture();
    let _cleanup = Candidate(root.clone());
    let config = root.join("config.json");
    // Valid for setup's profile editor but not for daemon startup.
    fs::write(
        &config,
        json!({"user":false,"hubs":{"local":{"url":"local://"},
        "work":{"url":"https://hub.example.com"}}})
        .to_string(),
    )
    .unwrap();
    let before = fs::read(&config).unwrap();
    let preview = cli_child(&root, &root, &["--remove-hub", "work", "--dry-run"]);
    assert!(preview.status.success(), "{preview:?}");
    assert_eq!(fs::read(&config).unwrap(), before);
    let failed = cli_child(&root, &root, &["--remove-hub", "work", "--json"]);
    assert!(!failed.status.success(), "{failed:?}");
    assert!(String::from_utf8_lossy(&failed.stderr).contains("Invalid user"));
    let snapshot = ConfigSnapshot::read(&config).unwrap();
    let committed = snapshot.raw_config().unwrap();
    assert!(committed["hubs"].get("work").is_none());
    let generation = committed[ConfigSnapshot::PENDING_HUB_REMOVALS]["work"]
        .as_str()
        .unwrap();
    assert_eq!(generation.len(), 32);
    assert!(generation.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let target = fs::canonicalize(&config).unwrap();
    with_config_lock(&target, || {
        snapshot.complete_hub_removal_locked(&config, &target, "work", "old generation")?;
        snapshot.check_current(&config)?;
        snapshot.complete_hub_removal_locked(&config, &target, "work", generation)
    })
    .unwrap();
    let cleared = ConfigSnapshot::read(&config).unwrap().raw_config().unwrap();
    assert!(cleared.get(ConfigSnapshot::PENDING_HUB_REMOVALS).is_none());
    assert_eq!(committed["hubs"], cleared["hubs"]);
}

#[test]
fn uninstall_uses_configured_port_unlistens_and_waits_before_removal() {
    // Keep process-global environment immutable while other unit tests run.
    if env::var_os("CITO_UNINSTALL_TEST_WORKER").is_none() {
        for mode in [
            "unset",
            "padded",
            "blank",
            "wrong-role",
            "shared-home",
            "shared-nested",
        ] {
            let output = Command::new(env::current_exe().unwrap())
                .args(["core::setup::tests::uninstall_uses_configured_port_unlistens_and_waits_before_removal", "--exact", "--nocapture"])
                .env("CITO_UNINSTALL_TEST_WORKER", mode)
                .env_remove("CITO_DAEMON_PORT")
                .output().unwrap();
            assert!(
                output.status.success(),
                "{mode}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        }
        return;
    }
    use std::io::{Read, Write};
    let (root, mut plugins) = fixture();
    let mode = env::var("CITO_UNINSTALL_TEST_WORKER").unwrap();
    let shared = mode.starts_with("shared-");
    let state = match mode.as_str() {
        "shared-home" => root.clone(),
        "shared-nested" => root.join("documents/profile"),
        _ => root.join(".cito"),
    };
    let user_dir = state.join("plugins/plugins");
    fs::create_dir_all(&user_dir).unwrap();
    let user_manifest =
        json!({"id":"plugins","kind":"human","displayName":"User plugin","command":["./driver"]})
            .to_string();
    fs::write(user_dir.join("plugin.json"), &user_manifest).unwrap();
    plugins
        .plugins
        .push(crate::plugins::parse_manifest_dir(&user_dir, false).unwrap());
    for sub in ["bin", "runtime/plugins", "plugins", "sockets", "sample"] {
        fs::create_dir_all(state.join(sub)).unwrap();
        fs::write(state.join(sub).join("sentinel"), "present until shutdown").unwrap();
    }
    fs::write(state.join("daemon.lock"), "lock").unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    match env::var("CITO_UNINSTALL_TEST_WORKER").unwrap().as_str() {
        "padded" => env::set_var("CITO_DAEMON_PORT", format!(" {port} ")),
        "blank" => env::set_var("CITO_DAEMON_PORT", " \t "),
        _ => {}
    }
    let config_path = root.join("config.json");
    fs::write(
        &config_path,
        json!({"daemonPort":port,"hubs":{"local":{"url":"local://"}}}).to_string(),
    )
    .unwrap();
    let forged = env::var("CITO_UNINSTALL_TEST_WORKER").as_deref() == Ok("wrong-role");
    let mut command = Command::new(env::current_exe().unwrap());
    if !forged {
        command.arg("daemon");
    }
    let mut child = command
        .args(["--exact", "--ignored", "core::plugins::tests::daemon_owner"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    let server_state = state.clone();
    let deferred = env::var("CITO_UNINSTALL_TEST_WORKER").as_deref() == Ok("padded");
    let server = std::thread::spawn(move || {
        let mut operations = Vec::new();
        for connection in listener.incoming().take(if forged {
            1
        } else if shared {
            2
        } else {
            3
        }) {
            let mut stream = connection.unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut byte = [0u8; 1];
            while !bytes.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).unwrap();
                bytes.push(byte[0]);
            }
            let headers = String::from_utf8(bytes).unwrap();
            assert!(server_state.join("bin/sentinel").exists());
            let mut status = "200 OK";
            let body = if headers.starts_with("GET /health ") {
                operations.push("health");
                json!({"ok":true,"pid":pid,"stateDir":server_state,"version":CITO_VERSION})
                    .to_string()
            } else {
                assert!(headers.starts_with("POST /control "));
                let length = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("Content-Length: "))
                    .unwrap()
                    .parse::<usize>()
                    .unwrap();
                let mut input = vec![0; length];
                stream.read_exact(&mut input).unwrap();
                assert_eq!(
                    serde_json::from_slice::<Value>(&input).unwrap()["op"],
                    "unlisten_all"
                );
                operations.push("unlisten_all");
                if deferred {
                    status = "400 Bad Request";
                    json!({"ok":false,"error":"DETACH_PENDING: work: Hub unreachable"}).to_string()
                } else {
                    json!({"ok":true}).to_string()
                }
            };
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        }
        operations
    });
    // Purge skips unlisten, but must still revalidate and wait for daemon exit.
    let result = uninstall_setup_native(&state, &config_path, &root, &plugins, shared);
    if forged {
        let alive = child.try_wait().unwrap().is_none();
        let _ = child.kill();
        child.wait().unwrap();
        assert!(alive);
        assert!(result.err().unwrap().contains("ownership"));
        assert_eq!(server.join().unwrap(), ["health"]);
        assert!(state.join("bin/sentinel").is_file());
        fs::remove_dir_all(root).unwrap();
        return;
    }
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let (_, actions) = result.unwrap();
    assert_eq!(
        actions
            .iter()
            .any(|action| action.status == "warning" && action.detail.contains("Hub unreachable")),
        deferred
    );
    let calls = server.join().unwrap();
    assert_eq!(
        calls,
        if shared {
            &(["health", "health"])[..]
        } else {
            &(["health", "unlisten_all", "health"])[..]
        }
    );
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(
        child.try_wait().unwrap().and_then(|s| s.signal()),
        Some(libc::SIGTERM)
    );
    assert!(!crate::support::alive(pid));
    assert!(state.join("runtime/staging.lock").exists());
    for sub in ["bin", "runtime/plugins", "sockets", "sample"] {
        if shared {
            assert_eq!(
                fs::read_to_string(state.join(sub).join("sentinel")).unwrap(),
                "present until shutdown"
            );
        } else {
            assert!(
                !state.join(sub).exists(),
                "{sub} should be removed on uninstall"
            );
        }
    }
    assert_eq!(
        fs::read_to_string(state.join("plugins/sentinel")).unwrap(),
        "present until shutdown"
    );
    assert_eq!(
        fs::read_to_string(user_dir.join("plugin.json")).unwrap(),
        user_manifest
    );
    assert!(
        state.join("daemon.lock").is_file(),
        "Keep the stable lock inode across cleanup"
    );
    fs::remove_dir_all(root).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn launch_agent_profiles_do_not_clobber_each_other_or_follow_links() {
    let (root, plugins) = fixture();
    let _cleanup = Candidate(root.clone());
    let first = root.join("personal");
    let second = root.join("work");
    let commit = |state: &Path, enabled| {
        commit_login_item(
            enabled,
            state,
            &state.join("config.json"),
            &root,
            &plugins,
            || Ok(()),
        )
    };
    let a = commit(&first, true).unwrap().1.unwrap().path;
    let contents = fs::read(&a).unwrap();
    let b = commit(&second, true).unwrap().1.unwrap().path;
    let other = fs::read(&b).unwrap();
    assert_ne!(a, b);
    let failed = commit_login_item(
        false,
        &first,
        &first.join("config.json"),
        &root,
        &plugins,
        || {
            assert_eq!(fs::read(&a).unwrap(), contents);
            assert_eq!(fs::read(&b).unwrap(), other);
            Err::<(), _>("failed".into())
        },
    );
    assert_eq!(failed.err().as_deref(), Some("failed"));
    assert_eq!(fs::read(&a).unwrap(), contents);
    assert!(commit(&first, false).unwrap().1.unwrap().changed);
    assert!(!a.exists());
    assert_eq!(fs::read(&b).unwrap(), other);
    assert!(commit(&second, false).unwrap().1.unwrap().changed);
    assert!(!b.exists());
    let sentinel = root.join("sentinel");
    fs::write(&sentinel, "untouched").unwrap();
    std::os::unix::fs::symlink(&sentinel, &a).unwrap();
    for enabled in [true, false] {
        let rejected = commit_login_item::<()>(
            enabled,
            &first,
            &first.join("config.json"),
            &root,
            &plugins,
            || panic!("symlink must be rejected before config commit"),
        );
        assert!(rejected.err().unwrap().contains("symlink"));
    }
    assert_eq!(fs::read_to_string(sentinel).unwrap(), "untouched");
}

#[cfg(target_os = "macos")]
#[test]
fn launch_agent_changes_only_after_successful_config_commit() {
    let (root, plugins) = fixture();
    let _cleanup = Candidate(root.clone());
    let state = root.join("state");
    let config = root.join("external.json");
    let plist = launch_agent_plist_path(&root);
    let ((), update) = commit_login_item(true, &state, &config, &root, &plugins, || {
        assert!(!plist.exists());
        fs::write(&config, b"{}").map_err(|e| e.to_string())
    })
    .unwrap();
    assert_eq!(update.unwrap().path, plist);
    let contents = fs::read(&plist).unwrap();
    let failed = commit_login_item(false, &state, &config, &root, &plugins, || {
        assert_eq!(fs::read(&plist).unwrap(), contents);
        Err::<(), _>("config commit failed".into())
    });
    assert_eq!(failed.err().as_deref(), Some("config commit failed"));
    assert_eq!(fs::read(&plist).unwrap(), contents);
    let ((), removal) = commit_login_item(false, &state, &config, &root, &plugins, || {
        assert_eq!(fs::read(&plist).unwrap(), contents);
        fs::write(&config, b"{\"launch_at_login\":false}").map_err(|e| e.to_string())
    })
    .unwrap();
    assert!(removal.unwrap().changed && !plist.exists());
}

#[test]
fn setup_systemd_user_unit_scopes_profiles_and_publishes_after_config() {
    use super::systemd::UserUnit;
    let (root, _) = fixture();
    let _cleanup = Candidate(root.clone());
    let root = fs::canonicalize(root).unwrap();
    let default = root.join(".cito");
    let default_unit = UserUnit::new(&default, &root, None).unwrap();
    assert_eq!(
        default_unit.path,
        root.join(".config/systemd/user/cito-daemon.service")
    );
    assert_eq!(
        UserUnit::new(&default, &root, Some(Path::new("relative")))
            .unwrap()
            .path,
        default_unit.path
    );
    let default_text = default_unit
        .render(&default.join("config.json"), None, None)
        .unwrap();
    assert!(default_text.contains(&format!(
        "\nExecStart={} daemon\n",
        default.join("bin/cito").display()
    )));
    assert!(default_text.contains(
        "\nEnvironment=CITO_DISABLE_UI=1\nRestart=no\n\n[Install]\nWantedBy=default.target\n"
    ));
    assert!(
        !default_text.contains("CITO_STATE_DIR")
            && !default_text.contains("CITO_CONFIG_PATH")
            && !default_text.contains("CITO_DAEMON_PORT")
            && !default_text.contains("CITO_PI_HOME")
    );

    let xdg = root.join("settings");
    let state = root.join("work %i");
    let alias = root.join("alias");
    std::os::unix::fs::symlink(&state, &alias).unwrap();
    let unit = UserUnit::new(&state, &root, Some(&xdg)).unwrap();
    assert_eq!(
        UserUnit::new(&alias, &root, Some(&xdg)).unwrap().path,
        unit.path
    );
    assert_ne!(
        UserUnit::new(&root.join("other"), &root, Some(&xdg))
            .unwrap()
            .path,
        unit.path
    );
    let stem = unit.path.file_stem().unwrap().to_str().unwrap();
    let hash = stem.strip_prefix("cito-daemon-").unwrap();
    assert_eq!(hash.len(), 64);
    assert!(hash.bytes().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(unit.path.parent().unwrap(), xdg.join("systemd/user"));
    let config = root.join("profile \"work\".json");
    let pi_home = root.join("agent %i");
    let rendered = unit.render(&config, Some(54321), Some(&pi_home)).unwrap();
    assert!(rendered.contains("agent %%i\"\n"));
    assert!(rendered.contains("Environment=\"CITO_PI_HOME="));
    assert!(rendered.contains("work %%i/bin/cito\" daemon\n"));
    assert!(rendered.contains("Environment=\"CITO_STATE_DIR="));
    assert!(rendered.contains("profile \\\"work\\\".json\"\n"));
    assert!(rendered.contains("\nEnvironment=CITO_DAEMON_PORT=54321\n"));

    let failed = unit.change_after(Some(&rendered), || Err::<(), _>("config failed".into()));
    assert_eq!(failed.err().as_deref(), Some("config failed"));
    assert!(!unit.path.exists() && !unit.link.is_symlink());
    let ((), result) = unit
        .change_after(Some(&rendered), || {
            assert!(!unit.path.exists() && !unit.link.is_symlink());
            fs::write(&config, b"{}").map_err(|e| e.to_string())
        })
        .unwrap();
    assert!(result.unwrap().changed && unit.enabled());
    assert_eq!(fs::read_to_string(&unit.link).unwrap(), rendered);
    assert_eq!(
        fs::read_link(&unit.link).unwrap(),
        Path::new("..").join(unit.path.file_name().unwrap())
    );
    let ((), result) = unit.change_after(Some(&rendered), || Ok(())).unwrap();
    assert!(!result.unwrap().changed);
    // The wants entry can outlive a missing unit; disable must still remove it.
    fs::remove_file(&unit.path).unwrap();
    assert!(!unit.enabled() && unit.link.is_symlink());
    let ((), result) = unit.change_after(None, || Ok(())).unwrap();
    assert!(result.unwrap().changed && !unit.link.is_symlink());
    fs::write(&unit.path, "foreign unit").unwrap();
    assert!(unit
        .change_after::<()>(Some(&rendered), || panic!("must preflight foreign units"))
        .is_err());
    assert_eq!(fs::read_to_string(&unit.path).unwrap(), "foreign unit");
}

#[test]
fn setup_systemd_user_bus_detects_runtime_socket() {
    use super::systemd::user_bus_available;
    let (root, _) = fixture();
    let _cleanup = Candidate(root.clone());
    assert!(!user_bus_available(Some(&root), None));
    let _socket = std::os::unix::net::UnixListener::bind(root.join("bus")).unwrap();
    assert!(user_bus_available(Some(&root), None));
}

#[test]
fn setup_systemd_linger_uses_effective_uid_independently_of_user_bus() {
    use super::systemd::refresh_advice;
    for (user_bus, reload_succeeds) in [(false, false), (true, false), (true, true)] {
        for (enabled, linger_output, linger_unconfirmed) in [
            (true, Some(&b"yes\n"[..]), false),
            (true, Some(&b"yes"[..]), false),
            (true, Some(&b"no\n"[..]), true),
            (true, Some(&b""[..]), true),
            (true, Some(&b"yes\nno\n"[..]), true),
            (true, None, true),
            (false, None, false),
        ] {
            let mut reloads = 0;
            let mut probes = 0;
            let mut loads = 0;
            let unit = Path::new("/example/cito-daemon.service");
            let notices: Vec<_> =
                refresh_advice(
                    enabled,
                    user_bus,
                    1234,
                    unit,
                    |program, args| match program {
                        "systemctl" if args.last() == Some(&"daemon-reload") => {
                            reloads += 1;
                            assert_eq!(args, ["--user", "--no-ask-password", "daemon-reload"]);
                            reload_succeeds.then(Vec::new)
                        }
                        "systemctl" => {
                            loads += 1;
                            assert_eq!(
                                args,
                                [
                                    "--user",
                                    "--no-ask-password",
                                    "show",
                                    "--property=LoadState",
                                    "--property=FragmentPath",
                                    "--",
                                    "cito-daemon.service"
                                ]
                            );
                            Some(
                                format!("LoadState=loaded\nFragmentPath={}\n", unit.display())
                                    .into_bytes(),
                            )
                        }
                        "loginctl" => {
                            probes += 1;
                            assert_eq!(
                                args,
                                [
                                    "--no-ask-password",
                                    "show-user",
                                    "1234",
                                    "--property=Linger",
                                    "--value",
                                ]
                            );
                            linger_output.map(<[u8]>::to_vec)
                        }
                        _ => panic!("unexpected program: {program}"),
                    },
                )
                .collect();
            assert_eq!(reloads, usize::from(user_bus));
            assert_eq!(probes, usize::from(enabled));
            assert_eq!(loads, usize::from(enabled && reload_succeeds));
            assert_eq!(
                notices.iter().any(|msg| msg.contains("not reloaded")),
                !reload_succeeds
            );
            assert_eq!(
                notices
                    .iter()
                    .any(|msg| msg.contains(r#"loginctl enable-linger "$USER""#)),
                linger_unconfirmed
            );
            assert_eq!(
                notices.len(),
                usize::from(!reload_succeeds) + usize::from(linger_unconfirmed)
            );
        }
    }
    let unit = Path::new("/example/cito-daemon.service");
    for response in [
        b"LoadState=not-found\nFragmentPath=\n".as_slice(),
        b"LoadState=loaded\nFragmentPath=/other/cito-daemon.service\n",
    ] {
        let notices: Vec<_> = refresh_advice(true, true, 1234, unit, |program, args| {
            match (program, args[2]) {
                ("systemctl", "daemon-reload") => Some(Vec::new()),
                ("systemctl", "show") => Some(response.to_vec()),
                ("loginctl", _) => Some(b"yes\n".to_vec()),
                _ => panic!("unexpected command"),
            }
        })
        .collect();
        assert_eq!(notices.len(), 1);
        assert!(notices[0].contains("did not load the published unit"));
    }
}

#[test]
fn staging_and_purge_protect_profile_identity_and_foreign_bundles() {
    let (root, mut plugins) = fixture();
    let _cleanup = Candidate(root.clone());
    let state = root.join("state");
    fs::create_dir(&state).unwrap();
    let profile = state.join("config.json");
    let app = state.join("Applications/Cito.app");
    fs::create_dir_all(&app).unwrap();
    fs::write(app.join("sentinel"), "foreign").unwrap();
    #[cfg(target_os = "macos")]
    assert!(build_mac_app_bundle_native(None, &state, &plugins).is_err());
    std::os::unix::fs::symlink(&state, state.join("runtime")).unwrap();
    assert!(uninstall_setup_native(&state, &profile, &root, &plugins, true).is_err());
    assert!(!state.join("relocate.lock").exists());
    fs::remove_file(state.join("runtime")).unwrap();
    let id = crate::plugins::ensure_host_id(&state).unwrap();
    plugins.plugins[0].id = "host-id".into();
    uninstall_setup_native(&state, &profile, &root, &plugins, false).unwrap();
    assert_eq!(fs::read_to_string(state.join("host-id")).unwrap(), id);
    uninstall_setup_native(&state, &profile, &root, &plugins, true).unwrap();
    assert_eq!(fs::read_to_string(app.join("sentinel")).unwrap(), "foreign");
}

#[cfg(target_os = "macos")]
#[test]
fn launch_agent_preserves_nondefault_config_path() {
    let (root, _) = fixture();
    let state = root.join("installed");
    let expected = root.join("custom/config.json");
    let output = Command::new(env::current_exe().unwrap())
        .args([
            "--ignored",
            "setup_cli_process_worker",
            "--test-threads=1",
            "--nocapture",
        ])
        .env("HOME", &root)
        .env("CITO_CONFIG_PATH", &expected)
        .env("CITO_DAEMON_PORT", " 54321 ")
        .env("CITO_PI_HOME", "~/pi & agent")
        .env("CITO_SETUP_TEST_LAUNCH_CONFIG", "1")
        .env("CITO_SETUP_TEST_ARGS", "[]")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let plist = launch_agent_plist_path(&root);
    let xml = fs::read_to_string(&plist).unwrap();
    let output = Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(plist)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let layout: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        layout["AssociatedBundleIdentifiers"],
        json!(["one.tefx.cito"])
    );
    assert_eq!(layout["KeepAlive"], false);
    assert_eq!(layout["RunAtLoad"], true);
    assert_eq!(layout["ProgramArguments"][0], "/bin/sh");
    assert_eq!(layout["ProgramArguments"][4], json!(state.join("bin/cito")));
    assert_eq!(layout["EnvironmentVariables"]["CITO_DAEMON_PORT"], "54321");
    assert_eq!(
        layout["EnvironmentVariables"]["CITO_PI_HOME"],
        json!(root.join("pi & agent"))
    );
    let expected = expected.to_string_lossy();
    assert!(xml.contains(&format!(
        "<key>CITO_CONFIG_PATH</key><string>{}</string>",
        escape_xml(&expected)
    )));
    assert!(xml.contains(&escape_xml(&state.join("bin/cito").to_string_lossy())));
    fs::remove_dir_all(root).unwrap();
}
