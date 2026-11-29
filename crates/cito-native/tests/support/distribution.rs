use super::support::*;
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(crate) fn bundled_manifests(plugins: &Path) -> Vec<(PathBuf, Value)> {
    let mut manifests: Vec<_> = fs::read_dir(plugins)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter_map(|dir| {
            let file = dir.join("plugin.json");
            file.is_file().then(|| (dir, read_json(file)))
        })
        .collect();
    manifests.sort_by(|(left, _), (right, _)| left.cmp(right));
    assert!(
        !manifests.is_empty(),
        "No bundled plugin manifests in {plugins:?}"
    );
    manifests
}

#[test]
fn website_clipboard_and_workflow_previews_preserve_dom_interactions() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let file = root().join("crates/cito-native/tests/support/site-clipboard.mjs");
    let (ok, out, err) = f.command("node", &[file.to_str().unwrap()], "");
    assert!(ok, "{out}\n{err}");
}
#[test]
fn release_linker_stages_production_binaries_but_never_libtest_harnesses() {
    let _lock = serial();
    let mut f = Fixture::new(json!({}));
    let package = f.dir.join("package");
    let bin = package.join("bin");
    let release = package.join("target/release");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(release.join("deps")).unwrap();
    let linker = bin.join("cito-linker");
    fs::copy(root().join("bin/cito-linker"), &linker).unwrap();
    let source = package.join("main.c");
    fs::write(
        &source,
        "#include <stdio.h>\nint main(void) { puts(\"production\"); return 0; }\n",
    )
    .unwrap();
    let object = package.join("main.o");
    let archive = package.join("libtest-fixture.rlib");
    for (program, args) in [
        (
            "/usr/bin/cc",
            vec![
                "-c",
                source.to_str().unwrap(),
                "-o",
                object.to_str().unwrap(),
            ],
        ),
        (
            "/usr/bin/ar",
            vec!["-crs", archive.to_str().unwrap(), object.to_str().unwrap()],
        ),
    ] {
        let (ok, out, err) = f.command(program, &args, "");
        assert!(ok, "{out}\n{err}");
    }
    let linked = release.join("deps/cito_native-fixture");
    let staged = bin.join("cito-native-darwin-arm64");
    let (ok, out, err) = f.command(
        linker.to_str().unwrap(),
        &[
            source.to_str().unwrap(),
            archive.to_str().unwrap(),
            "-o",
            linked.to_str().unwrap(),
        ],
        "",
    );
    assert!(ok, "{out}\n{err}");
    assert!(linked.is_file());
    assert!(
        !staged.exists(),
        "libtest invocation staged a production executable"
    );

    // An older canonical release must never replace the newly linked executable.
    let canonical = release.join("cito-native");
    fs::write(&canonical, "stale canonical release").unwrap();
    let (ok, out, err) = f.command(
        linker.to_str().unwrap(),
        &[source.to_str().unwrap(), "-o", linked.to_str().unwrap()],
        "",
    );
    assert!(ok, "{out}\n{err}");
    assert!(err.is_empty(), "re-signing emitted linker stderr: {err}");
    let (ok, out, err) = f.command(
        "/usr/bin/codesign",
        &["--display", "--verbose=4", linked.to_str().unwrap()],
        "",
    );
    assert!(ok, "{out}\n{err}");
    assert!(err.contains("Signature=adhoc"), "{err}");
    assert_eq!(
        f.command(staged.to_str().unwrap(), &[], ""),
        (true, "production\n".into(), String::new())
    );
    assert!(
        f.command(
            "/usr/bin/codesign",
            &["--verify", staged.to_str().unwrap()],
            ""
        )
        .0
    );
    fs::copy(&linked, &canonical).unwrap();
    let (ok, out, err) = f.command(
        linker.to_str().unwrap(),
        &[source.to_str().unwrap(), "-o", linked.to_str().unwrap()],
        "",
    );
    assert!(ok, "{out}\n{err}");
    assert!(err.is_empty(), "re-signing emitted linker stderr: {err}");
    assert_eq!(
        f.command(staged.to_str().unwrap(), &[], "").1,
        "production\n"
    );
    let production = fs::read(&staged).unwrap();
    fs::write(&source, "int main(void) { return 7; }\n").unwrap();
    let (ok, out, err) = f.command(
        linker.to_str().unwrap(),
        &[
            source.to_str().unwrap(),
            archive.to_str().unwrap(),
            "-o",
            linked.to_str().unwrap(),
        ],
        "",
    );
    assert!(ok, "{out}\n{err}");
    assert_eq!(
        fs::read(&staged).unwrap(),
        production,
        "libtest invocation overwrote staged production binary"
    );

    // Fat LTO absorbs libtest into an object, so its archive is absent from linker arguments.
    let rustc = std::path::Path::new(env!("CARGO")).with_file_name("rustc");
    let rust_source = package.join("harness.rs");
    fs::write(
        &rust_source,
        "#[test] fn passes() { assert_eq!(2 + 2, 4); }\n",
    )
    .unwrap();
    let (ok, out, err) = f.command(
        rustc.to_str().unwrap(),
        &[
            "--test",
            "-C",
            "lto=true",
            "-C",
            "opt-level=z",
            "-C",
            "strip=symbols",
            "-C",
            &format!("linker={}", linker.display()),
            rust_source.to_str().unwrap(),
            "-o",
            linked.to_str().unwrap(),
        ],
        "",
    );
    assert!(ok, "{out}\n{err}");
    let (ok, out, err) = f.command(linked.to_str().unwrap(), &["--list"], "");
    assert!(ok, "{out}\n{err}");
    assert!(out.contains("passes: test"));
    assert_eq!(
        fs::read(&staged).unwrap(),
        production,
        "LTO test harness overwrote staged production binary"
    );

    // Contaminate only the staged copy so the real signer rejects it after a successful link.
    let tools = f.dir.join("tools");
    script(
        &tools.join("cp"),
        "#!/bin/sh\nset -eu\n/bin/cp \"$@\"\n/usr/bin/xattr -w com.apple.ResourceFork fixture \"$2\"\n",
    );
    f.env.insert(
        "PATH".into(),
        format!("{}:{}", tools.display(), f.env["PATH"]),
    );
    let (ok, out, err) = f.command(
        linker.to_str().unwrap(),
        &[source.to_str().unwrap(), "-o", linked.to_str().unwrap()],
        "",
    );
    assert!(!ok, "signing failure was swallowed: {out}\n{err}");
    assert!(
        err.contains("resource fork, Finder information, or similar detritus not allowed"),
        "signing diagnostic was swallowed: {err}"
    );
    assert_eq!(
        fs::read(&staged).unwrap(),
        production,
        "failed signing replaced the staged production binary"
    );
    assert!(fs::read_dir(&bin).unwrap().all(|entry| !entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .contains(".tmp.")));
}
#[test]
fn debug_ui_build_reuses_fresh_output_and_release_always_rebuilds() {
    use std::{
        path::Path,
        time::{Duration, UNIX_EPOCH},
    };
    let _lock = serial();
    let mut f = Fixture::new(json!({}));
    let manifest = f.dir.join("crates/native");
    let src = f.dir.join("src/macos");
    let bin = f.dir.join("bin");
    let out_dir = f.dir.join("out");
    for dir in [&manifest, &src, &bin, &out_dir] {
        fs::create_dir_all(dir).unwrap();
    }
    let build = manifest.join("build.rs");
    fs::copy(root().join("crates/cito-native/build.rs"), &build).unwrap();
    let runner = f.dir.join("build-script");
    let rustc = Path::new(env!("CARGO")).with_file_name("rustc");
    let (ok, out, err) = f.command(
        rustc.to_str().unwrap(),
        &[
            "--edition=2021",
            build.to_str().unwrap(),
            "-o",
            runner.to_str().unwrap(),
        ],
        "",
    );
    assert!(ok, "{out} {err}");
    let main = src.join("main.swift");
    let peer = src.join("Peer.swift");
    let ui = bin.join("cito-ui-darwin-arm64");
    fs::write(&main, "print(message)\n").unwrap();
    fs::write(&peer, "let message = \"rebuilt\"\n").unwrap();
    let stamp = |path: &Path, secs| {
        fs::File::open(path)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(secs))
            .unwrap()
    };
    f.env.insert("TARGET".into(), "aarch64-apple-darwin".into());
    f.env
        .insert("CARGO_MANIFEST_DIR".into(), manifest.display().to_string());
    f.env
        .insert("OUT_DIR".into(), out_dir.display().to_string());
    for (profile, newer, rebuild) in [
        ("debug", None, false),
        ("debug", Some(&peer), true),
        ("debug", Some(&build), true),
        ("release", None, true),
    ] {
        f.env.insert("PROFILE".into(), profile.into());
        fs::write(&ui, "existing").unwrap();
        for path in [&ui, &main, &peer, &build] {
            stamp(path, 100);
        }
        if let Some(path) = newer {
            stamp(path, 101);
        }
        let (ok, out, err) = f.command(runner.to_str().unwrap(), &[], "");
        assert!(ok, "{out} {err}");
        if rebuild {
            let rebuilt = if profile == "release" {
                ui.clone()
            } else {
                out_dir.join("cito-ui")
            };
            if profile != "release" {
                assert!(out.contains(&format!(
                    "cargo:rustc-env=CITO_TEST_BUILT_UI={}",
                    rebuilt.display()
                )));
            }
            assert_eq!(
                f.command(rebuilt.to_str().unwrap(), &[], ""),
                (true, "rebuilt\n".into(), String::new())
            );
            if profile != "release" {
                fs::remove_file(rebuilt).unwrap();
            }
        }
        if profile != "release" {
            assert_eq!(fs::read(&ui).unwrap(), b"existing");
            assert_eq!(
                fs::metadata(&ui).unwrap().modified().unwrap(),
                UNIX_EPOCH + Duration::from_secs(100)
            );
        }
    }
}
#[test]
fn distribution_versions_native_manifests_cask_and_signed_ui() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let r = root();
    let producer = r.join("packaging/release.py");
    let producer = producer.to_str().unwrap();
    let (ok, out, err) = f.command("python3", &[producer, "check"], "");
    assert!(ok, "{out} {err}");
    assert_eq!(out.trim(), env!("CARGO_PKG_VERSION"));
    let cask = f.dir.join("cito.rb");
    let checksum = "a".repeat(64);
    let (ok, out, err) = f.command(
        "python3",
        &[
            producer,
            "render-cask",
            "--sha256",
            &checksum,
            "--output",
            cask.to_str().unwrap(),
        ],
        "",
    );
    assert!(ok, "{out} {err}");
    assert!(
        f.command("/usr/bin/ruby", &["-c", cask.to_str().unwrap()], "")
            .0
    );
    let v: Value = read_json(r.join("plugins/pi/package.json"));
    assert_eq!(v["private"], true);
    assert_eq!(v["type"], "module");
    assert_eq!(v["pi"]["extensions"], json!(["./cito-bridge.ts"]));
    assert!(v.get("dependencies").is_none());
    assert!(v.get("devDependencies").is_none());
    let ui = r.join("bin/cito-ui-darwin-arm64");
    let bytes = fs::read(&ui).unwrap();
    assert_eq!(&bytes[..4], &[0xcf, 0xfa, 0xed, 0xfe]);
    assert_eq!(&bytes[4..8], &[12, 0, 0, 1]);
    assert!(
        f.command("/usr/bin/codesign", &["--verify", ui.to_str().unwrap()], "")
            .0
    );
}
#[test]
fn repository_wrappers_dispatch_relocatably_and_test_runner_isolates_environment() {
    let _lock = serial();
    let mut f = Fixture::new(json!({}));
    let bin = f.dir.join("wrappers/bin");
    fs::create_dir_all(&bin).unwrap();
    for name in ["cito", "cito-daemon", "cito-hub", "cito-mcp"] {
        fs::copy(root().join("bin").join(name), bin.join(name)).unwrap();
    }
    script(
        &bin.join("cito-native-darwin-arm64"),
        "#!/bin/sh\nprintf '%s\\n' \"$CITO_BUILTIN_PLUGINS_DIR\" \"$CITO_ENDPOINT_PID\" \"$@\"\n",
    );
    f.env.remove("CITO_BUILTIN_PLUGINS_DIR");
    f.env.remove("CITO_ENDPOINT_PID");
    for (name, args, expected) in [
        ("cito", vec!["--version"], vec!["--version"]),
        ("cito-daemon", vec!["argument"], vec!["daemon", "argument"]),
        ("cito-hub", vec!["argument"], vec!["hub", "argument"]),
        ("cito-mcp", vec![], vec!["mcp-stdio"]),
        ("cito-mcp", vec!["--version"], vec!["--version"]),
    ] {
        let alias = f.dir.join("entry");
        std::os::unix::fs::symlink(bin.join(name), &alias).unwrap();
        let (ok, out, err) = f.command(alias.to_str().unwrap(), &args, "");
        assert!(ok, "{err}");
        let lines = out.lines().collect::<Vec<_>>();
        assert_eq!(
            lines[0],
            bin.canonicalize()
                .unwrap()
                .join("../plugins")
                .to_str()
                .unwrap()
        );
        assert!(lines[1].parse::<u32>().unwrap() > 0);
        assert_eq!(&lines[2..], expected.as_slice());
        fs::remove_file(alias).unwrap();
    }
    fs::remove_file(bin.join("cito-native-darwin-arm64")).unwrap();
    let (ok, _, err) = f.command(bin.join("cito").to_str().unwrap(), &[], "");
    assert!(!ok && err.contains("native binary is missing"));
    f.env
        .insert("CITO_WRAPPER_SENTINEL".into(), "must-not-leak".into());
    let (ok, out, err) = f.command(
        root().join("bin/cito-test-runner").to_str().unwrap(),
        &["/usr/bin/env"],
        "",
    );
    assert!(ok, "{err}");
    let env = out
        .lines()
        .filter_map(|l| l.split_once('='))
        .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(env["RUST_TEST_THREADS"], "2");
    assert!(!env.contains_key("CITO_WRAPPER_SENTINEL"));
    assert!(
        !std::path::Path::new(env["HOME"]).exists(),
        "Runner removes its isolated sandbox"
    );
    assert_eq!(env["CITO_UI_HEADLESS"], "1");
}
#[test]
fn relocatable_signed_app_and_installed_shims_work_without_node() {
    let _lock = serial();
    let mut f = Fixture::new(json!({}));
    f.env
        .insert("PATH".into(), "/usr/bin:/bin:/usr/sbin:/sbin".into());
    let (ok, out, err) = f.command(
        NATIVE,
        &["setup", "--enable", "claude", "--no-login-item", "--json"],
        "",
    );
    assert!(ok, "{out} {err}");
    f.env.insert("CITO_DISABLE_UI".into(), "0".into());
    let old_daemon = f.daemon(&[]);
    let (ok, out, err) = f.command(
        NATIVE,
        &[
            "setup",
            "--build-app",
            f.dir.join("Apps").to_str().unwrap(),
            "--json",
        ],
        "",
    );
    assert!(ok, "{out} {err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    let original = std::path::Path::new(v["appPath"].as_str().unwrap());
    assert!(f.exited(old_daemon));
    let check_generation = |f: &Fixture, app: &std::path::Path, old_pid: u32| {
        let (status, health) = http(f.port, "/health", None);
        assert_eq!(status, 200, "{health}");
        assert_eq!(health["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(health["stateDir"], json!(f.state));
        let pid = u32::try_from(health["pid"].as_u64().unwrap()).unwrap();
        assert_ne!(pid, old_pid);
        let helpers = app.join("Contents/Helpers").canonicalize().unwrap();
        let (ok, path, err) = f.command("/bin/ps", &["-p", &pid.to_string(), "-o", "comm="], "");
        assert!(ok, "{err}");
        assert_eq!(
            std::fs::canonicalize(path.trim()).unwrap(),
            helpers.join("cito-native")
        );
        wait(|| {
            let (_, children, _) = f.command(
                "/usr/bin/pgrep",
                &["-P", &pid.to_string(), "-x", "cito-ui"],
                "",
            );
            children.lines().any(|child| {
                let (_, path, _) = f.command("/bin/ps", &["-p", child, "-o", "comm="], "");
                std::fs::canonicalize(path.trim())
                    .is_ok_and(|path| path == helpers.join("Cito.app/Contents/MacOS/cito-ui"))
            })
        });
        pid
    };
    let original_pid = check_generation(&f, original, f.pid(old_daemon));
    let moved = f.dir.join("Relocated/Cito.app");
    fs::create_dir_all(moved.parent().unwrap()).unwrap();
    fs::rename(original, &moved).unwrap();
    f.env.remove("CITO_BUILTIN_PLUGINS_DIR");
    let app = moved.as_path();
    // The relocated bundle owns the plugin source. A package-only resource
    // must survive; retired destination files outside that source must not.
    let bundled = app.join("Contents/Resources/plugins/pi/packaged-only");
    fs::write(&bundled, "relocated source").unwrap();
    let obsolete = app.join("Contents/Resources/obsolete");
    fs::write(&obsolete, "retired bundle file").unwrap();
    let obsolete_plugin = f.state.join("runtime/plugins/pi/obsolete");
    fs::write(&obsolete_plugin, "retired staged file").unwrap();
    let (ok, out, err) = f.command(
        app.join("Contents/Helpers/cito-native").to_str().unwrap(),
        &["setup", "--build-app", app.to_str().unwrap(), "--json"],
        "",
    );
    assert!(ok, "In-place app rebuild failed: {out} {err}");
    let moved_pid = check_generation(&f, app, original_pid);
    let launcher = app.join("Contents/MacOS/Cito");
    for args in [&[][..], &["-psn_0_123"][..]] {
        let (ok, out, err) = f.command(launcher.to_str().unwrap(), args, "");
        assert!(ok, "App reopen failed: {out} {err}");
        assert_eq!(http(f.port, "/health", None).1["pid"], moved_pid);
    }
    assert!(!obsolete.exists());
    assert!(!obsolete_plugin.exists());
    assert_eq!(fs::read(&bundled).unwrap(), b"relocated source");
    assert_eq!(
        fs::read(f.state.join("runtime/plugins/pi/packaged-only")).unwrap(),
        b"relocated source"
    );
    assert!(!fs::read_dir(app.parent().unwrap())
        .unwrap()
        .any(|entry| entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".Cito-")));
    // Keep stdin open until the relocated helper processes its main-run-loop frames.
    let ui = app.join("Contents/Helpers/Cito.app/Contents");
    let (ok, plist, err) = f.command(
        "/usr/bin/plutil",
        &[
            "-convert",
            "json",
            "-o",
            "-",
            ui.join("Info.plist").to_str().unwrap(),
        ],
        "",
    );
    assert!(ok, "{err}");
    let plist: Value = serde_json::from_str(&plist).unwrap();
    assert_eq!(plist["CFBundleName"], "Cito");
    assert_eq!(plist["CFBundleDisplayName"], "Cito");
    assert_eq!(plist["CFBundleExecutable"], "cito-ui");
    assert_eq!(plist["CFBundlePackageType"], "APPL");
    assert_eq!(
        plist["CFBundleShortVersionString"],
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(plist["CFBundleIconFile"], "AppIcon");
    assert_eq!(
        fs::read(ui.join("Resources/AppIcon.icns")).unwrap(),
        fs::read(app.join("Contents/Resources/AppIcon.icns")).unwrap()
    );
    let helper = f.spawn(ui.join("MacOS/cito-ui").to_str().unwrap(), &[], &[]);
    f.send(helper,json!({"op":"state","hubs":[{"name":"local","status":"connected","auth_mode":"none","user":"alice"}],"listeners":[],"unread_count":0}));
    f.send(helper, json!({"op":"test_inspect_menu"}));
    wait(|| f.output(helper, true).contains("cito-ui: menu "));
    let inspected: Value = serde_json::from_str(
        f.output(helper, true)
            .lines()
            .find_map(|line| line.strip_prefix("cito-ui: menu "))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(inspected["count"], 0);
    assert!(inspected["items"]
        .as_array()
        .is_some_and(|items| !items.is_empty()));
    assert!(inspected["button_tooltip"]
        .as_str()
        .is_some_and(|text| !text.is_empty()));
    f.eof(helper);
    wait(|| f.exited(helper));
    for (source, manifest) in bundled_manifests(&root().join("plugins")) {
        for plugins in [
            app.join("Contents/Resources/plugins"),
            f.state.join("runtime/plugins"),
        ] {
            let dest = plugins.join(source.file_name().unwrap());
            assert_eq!(
                fs::read(dest.join("plugin.json")).unwrap(),
                fs::read(source.join("plugin.json")).unwrap()
            );
            let icon = source.join("icon.png");
            if icon.is_file() {
                assert_eq!(
                    fs::read(dest.join("icon.png")).unwrap(),
                    fs::read(icon).unwrap()
                );
            } else {
                assert!(!dest.join("icon.png").exists());
            }
            let command = dest.join(manifest["command"][0].as_str().unwrap());
            let (ok, out, err) = f.command(
                "/usr/bin/codesign",
                &["--verify", "--strict", command.to_str().unwrap()],
                "",
            );
            assert!(ok, "{command:?}: {out} {err}");
        }
    }
    // Cargo tests use debug executables. Release archive size is checked after release staging.
    assert!(v["bytes"].as_u64().unwrap() > 100_000);
    let cask_bin = f.dir.join("cask-bin");
    fs::create_dir_all(&cask_bin).unwrap();
    for name in ["cito", "cito-mcp"] {
        std::os::unix::fs::symlink(app.join("Contents/MacOS/Cito"), cask_bin.join(name)).unwrap();
    }
    for path in [
        app.join("Contents/MacOS/Cito"),
        f.state.join("bin/cito"),
        cask_bin.join("cito"),
        cask_bin.join("cito-mcp"),
    ] {
        let (ok, out, err) = f.command(path.to_str().unwrap(), &["--version"], "");
        assert!(ok, "{err}");
        assert_eq!(out, format!("cito v{}\n", env!("CARGO_PKG_VERSION")));
    }
    // A relative hop must retain the original command name for MCP dispatch.
    let relative = cask_bin.join("relative-target");
    std::os::unix::fs::symlink(app.join("Contents/MacOS/Cito"), &relative).unwrap();
    let initialize = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2024-11-05\",\"capabilities\":{},\"clientInfo\":{\"name\":\"cask-symlink\",\"version\":\"1.0\"}}}\n";
    let (ok, out, err) = f.command(cask_bin.join("cito-mcp").to_str().unwrap(), &[], initialize);
    assert!(ok, "{out} {err}");
    let response: Value = serde_json::from_str(out.lines().next().unwrap()).unwrap();
    assert_eq!(response["id"], 1);
    assert_eq!(
        response["result"]["serverInfo"]["version"],
        env!("CARGO_PKG_VERSION")
    );
    fs::remove_file(cask_bin.join("cito-mcp")).unwrap();
    std::os::unix::fs::symlink("relative-target", cask_bin.join("cito-mcp")).unwrap();
    let (ok, out, err) = f.command(cask_bin.join("cito-mcp").to_str().unwrap(), &[], initialize);
    assert!(ok, "{out} {err}");
    let response: Value = serde_json::from_str(out.lines().next().unwrap()).unwrap();
    assert_eq!(
        response["result"]["serverInfo"]["version"],
        env!("CARGO_PKG_VERSION")
    );
    assert!(
        f.command(
            "/usr/bin/codesign",
            &["--verify", "--deep", "--strict", app.to_str().unwrap()],
            ""
        )
        .0
    );
    assert_eq!(
        fs::read(app.join("Contents/Resources/AppIcon.icns")).unwrap(),
        fs::read(root().join("bin/AppIcon.icns")).unwrap()
    );
    let settings: Value = read_json(f.home.join(".claude/settings.json"));
    let command = settings["hooks"]["Stop"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    assert_eq!(
        std::path::Path::new(command),
        f.state.join("runtime/plugins/claude/bin/cito-claude-hook")
    );
    let (ok, out, err) = f.command(command, &[], "{\"hook_event_name\":\"Stop\"}\n");
    assert!(ok, "{err}");
    assert_eq!(out, "{}\n");
}
#[test]
fn website_links_resolve_under_pages_subpath_and_png_assets_decode() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let site = root().join("site");
    for page in [
        "index.html",
        "docs/guide.html",
        "docs/plugins.html",
        "docs/architecture.html",
    ] {
        let file = site.join(page);
        let html = fs::read_to_string(&file).unwrap();
        assert!(
            html.contains(&format!(
                "name=\"application-version\" content=\"{}\"",
                env!("CARGO_PKG_VERSION")
            )),
            "{page}"
        );
        for attr in ["href=\"", "src=\""] {
            for tail in html.split(attr).skip(1) {
                let reference = tail.split('"').next().unwrap();
                if reference.starts_with("http")
                    || reference.starts_with("mailto:")
                    || reference.starts_with('#')
                    || reference.starts_with("data:")
                {
                    continue;
                }
                assert!(!reference.starts_with('/'), "{page}: {reference}");
                let local = reference.split(['?', '#']).next().unwrap();
                let path = file.parent().unwrap().join(local);
                assert!(path.exists(), "Broken link {page}: {reference}");
                assert!(path
                    .canonicalize()
                    .unwrap()
                    .starts_with(site.canonicalize().unwrap()));
            }
        }
        assert!(html.contains("https://tefx.github.io/cito/assets/og-card.png"));
    }
    let architecture = fs::read_to_string(site.join("docs/architecture.html")).unwrap();
    assert!(architecture.contains("src=\"../assets/art/architecture-topology.svg\""));
    let diagram = fs::read_to_string(site.join("assets/art/architecture-topology.svg")).unwrap();
    for attribute in [
        "viewBox=\"0 0 960 420\"",
        "width=\"960\"",
        "height=\"420\"",
        "aria-labelledby=\"title desc\"",
    ] {
        assert!(
            diagram.contains(attribute),
            "Missing SVG image contract: {attribute}"
        );
    }
    let homepage = fs::read_to_string(site.join("index.html")).unwrap();
    let (_, grid_and_callout) = homepage.split_once("class=\"harness-grid\"").unwrap();
    let (grid, callout) = grid_and_callout
        .split_once("<aside class=\"harness-card channel-callout\"")
        .unwrap();
    assert_eq!(grid.matches("class=\"harness-card\"").count(), 4);
    assert!(callout
        .split_once("</aside>")
        .unwrap()
        .0
        .contains("Telegram &amp; Open NDJSON Plugin Protocol"));
    for app in ["Pi Coding Agent", "Codex", "Antigravity", "Claude Code"] {
        assert!(grid.contains(&format!(">{app}</h3>")), "Missing app: {app}");
        assert!(
            diagram.contains(&format!(">{app}</text>")),
            "Missing SVG node: {app}"
        );
    }
    for (path, width, height) in [
        ("apple-touch-icon.png", 180, 180),
        ("assets/og-card.png", 1200, 630),
        ("assets/screenshots/menu-dark.png", 760, 424),
        ("assets/screenshots/directory-dark.png", 1120, 880),
        ("assets/screenshots/activity-dark.png", 1120, 880),
        ("assets/screenshots/settings-apps-dark.png", 1040, 920),
        ("assets/screenshots/settings-channels-dark.png", 1040, 920),
        ("assets/screenshots/settings-hubs-dark.png", 1040, 920),
    ] {
        let bytes = fs::read(site.join(path)).unwrap();
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(u32::from_be_bytes(bytes[16..20].try_into().unwrap()), width);
        assert_eq!(
            u32::from_be_bytes(bytes[20..24].try_into().unwrap()),
            height
        );
        if path == "assets/og-card.png" {
            assert_eq!(bytes[25], 6, "Social card must be RGBA");
        }
        // Decode the pixel payload, not just the PNG metadata, through the native codec.
        let decoded = f.dir.join("decoded.bmp");
        let (ok, out, err) = f.command(
            "/usr/bin/sips",
            &[
                "-s",
                "format",
                "bmp",
                site.join(path).to_str().unwrap(),
                "--out",
                decoded.to_str().unwrap(),
            ],
            "",
        );
        assert!(ok, "{path}: {out}\n{err}");
        let bitmap = fs::read(&decoded).unwrap();
        assert_eq!(&bitmap[..2], b"BM", "{path}");
        assert_eq!(
            u32::from_le_bytes(bitmap[18..22].try_into().unwrap()),
            width
        );
        assert_eq!(
            i32::from_le_bytes(bitmap[22..26].try_into().unwrap()).unsigned_abs(),
            height
        );
        assert!(bitmap.len() >= (width * height * 3) as usize, "{path}");
        fs::remove_file(decoded).unwrap();
    }
    let css = fs::read_to_string(site.join("styles/main.css")).unwrap();
    for rule in [
        "@media (max-width: 640px)",
        ".nav-inner",
        ".nav-links",
        "@media (max-width: 56rem)",
        "@media (max-width: 52rem)",
        ".toc-mobile summary",
    ] {
        assert!(css.contains(rule), "Missing mobile layout rule: {rule}");
    }
    assert!(site.join(".nojekyll").exists());
    assert!(!site.join("CNAME").exists());
}
fn luminance(hex: &str) -> f64 {
    let channels: Vec<_> = (0..6)
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap() as f64 / 255.)
        .map(|v| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        })
        .collect();
    0.2126 * channels[0] + 0.7152 * channels[1] + 0.0722 * channels[2]
}
#[test]
fn brand_svg_self_backing_and_foreground_contrast_on_both_readme_themes() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let r = root();
    for path in [
        "site/assets/brand/cito-mark.svg",
        "site/assets/brand/cito-logo-dark.svg",
        "site/assets/brand/cito-logo-light.svg",
        "site/favicon.svg",
    ] {
        let svg = fs::read_to_string(r.join(path)).unwrap();
        let (ok, out, err) = f.command(
            "python3",
            &[
                "-c",
                r#"
import sys, xml.etree.ElementTree as ET
svg = ET.parse(sys.stdin).getroot()
for tag, attr in [('rect', 'fill'), ('circle', 'fill'), ('path', 'stroke')]:
    for element in svg.iter('{http://www.w3.org/2000/svg}' + tag):
        print(element.attrib[attr])
"#,
            ],
            &svg,
        );
        assert!(ok, "{path}: {err}");
        let colors: Vec<_> = out
            .lines()
            .map(|color| {
                let hex = color.strip_prefix('#').unwrap();
                assert_eq!(hex.len(), 6, "{path}: {color}");
                luminance(hex)
            })
            .collect();
        assert_eq!(
            colors.len(),
            4,
            "{path}: expected backing, dot and two arcs"
        );
        let backing = colors[0];
        for &fg in &colors[1..] {
            assert!(
                (fg.max(backing) + 0.05) / (fg.min(backing) + 0.05) > 4.5,
                "{path}: {out}"
            );
        }
        assert!(svg.contains("cx=\"8\" cy=\"9\" r=\"1.65\""));
        assert!(svg.contains("M 12.09 5.32 A 5.50 5.50 0 1 0 12.09 12.68"));
    }
    assert!(fs::read_to_string(r.join("README.md"))
        .unwrap()
        .contains("src=\"site/assets/brand/cito-logo-dark.svg\""));
}
