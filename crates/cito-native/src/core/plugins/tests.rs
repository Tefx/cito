use super::daemon::{daemon_health_from_json, LOOPBACK_SECRET_FILE};
#[cfg(debug_assertions)]
use super::discovery::{package_root_for, DEV_CHECKOUT_ROOT};
use super::*;
use crate::core::config::{read_config_text, try_normalize_existing_config};
use crate::core::primitives::saved_hub_url;
use crate::support::{random_hex, random_uuid_v4};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[test]
fn daemon_compatibility_is_monotonic_within_a_major_release() {
    use super::daemon_version_satisfies;
    assert!(daemon_version_satisfies(Some("development"), "development"));
    for running in [
        "1.9.10",
        "1.10.0",
        "1.9.11-rc.1+build.01",
        "1.99999999999999999999.0",
    ] {
        assert!(
            daemon_version_satisfies(Some(running), "1.9.10"),
            "{running}"
        );
    }
    for running in [
        "0.99.0",
        "2.0.0",
        "1.9.9",
        "1.010.0",
        "1.10",
        "1.10.0.0",
        "1.10.0-beta..1",
        "1.10.0-01",
        "1.10.0+",
        "1.10.0+@",
    ] {
        assert!(
            !daemon_version_satisfies(Some(running), "1.9.10"),
            "{running}"
        );
    }
    assert!(!daemon_version_satisfies(None, "1.0.0"));
}

#[test]
fn hub_endpoint_identity_elides_trailing_but_not_internal_slashes() {
    for (spelling, canonical_path) in [
        ("/team", "/team"),
        ("/team/", "/team"),
        ("/team//", "/team"),
        ("/team/.", "/team"),
        ("/team//.", "/team//."),
        ("/team//./", "/team//."),
        ("/team//%2e", "/team//."),
        ("/team//sub/..", "/team//."),
        ("/team///", "/team"),
        ("/team-a", "/team-a"),
        ("/team-b", "/team-b"),
        ("/team//archive/", "/team//archive"),
    ] {
        let raw = format!("https://GW.example.com:443{spelling}");
        let canonical = format!("https://gw.example.com{canonical_path}");
        assert_eq!(validate_nats_url(&raw), Ok(raw.clone()));
        assert_eq!(canonical_hub_endpoint(&raw), Ok(canonical.clone()));
        assert_eq!(canonical_hub_endpoint(&canonical), Ok(canonical.clone()));
        for path in ["/v1/rpc", "/v1/events", "/health", "/.well-known/cito-hub"] {
            let released =
                url::Url::parse(&format!("{}{path}", raw.trim_end_matches('/'))).unwrap();
            assert_eq!(hub_endpoint_url(&raw, path).unwrap(), released);
            assert_eq!(hub_endpoint_url(&canonical, path).unwrap(), released);
        }
    }
    // The URL parser strips a terminal C0 control from a standalone base,
    // but not from the port once a request path has been appended.
    let legacy = "http://127.0.0.1:4291\u{1f}";
    assert_eq!(saved_hub_url(legacy), Ok(legacy));
    assert!(validate_nats_url(legacy)
        .unwrap_err()
        .starts_with(crate::core::primitives::UNRESOLVED_HUB_URL_ERROR));
    for local in ["local", "local://"] {
        assert_eq!(canonical_hub_endpoint(local).as_deref(), Ok("local://"));
        assert!(hub_endpoint_url(local, "/health").is_err());
    }
}

#[test]
fn url_override_binds_trust_to_the_selected_destination() {
    const TEST: &str = "core::plugins::tests::url_override_binds_trust_to_the_selected_destination";
    if env::var_os("TEST_OVERRIDE_WORKER").is_none() {
        for (key, url) in [
            ("CITO_HUB_URL", "http://GW.example.com:80/a/"),
            ("CITO_NATS_URL", "http://gw.example.com/b"),
            ("CITO_HUB_URL", "local://"),
        ] {
            let result = Command::new(env::current_exe().unwrap())
                .args(["--exact", TEST])
                .env_remove("CITO_HUB_URL")
                .env_remove("CITO_NATS_URL")
                .env(key, url)
                .env("TEST_OVERRIDE_WORKER", url)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stdout)
            );
        }
        return;
    }
    let url = env::var("TEST_OVERRIDE_WORKER").unwrap();
    let mut hub = json!({"url":"http://gw.example.com/a", "trust":"trusted", "authMode":"token", "token":"saved"});
    let before = hub.clone();
    apply_hub_url_override("work", "personal", &mut hub).unwrap();
    assert_eq!(hub, before);
    apply_hub_url_override("work", "work", &mut hub).unwrap();
    assert_eq!(hub["url"], validate_nats_url(&url).unwrap());
    let same = url.ends_with("/a/");
    assert_eq!(hub.get("token"), same.then_some(&before["token"]));
    let mut oidc = json!({"natsUrl":"http://gw.example.com/a", "authMode":"oidc","issuer":"https://id.example.com","clientId":"client","defaultSessionScope":"workspace","autoListen":true});
    apply_hub_url_override("work", "work", &mut oidc).unwrap();
    assert_eq!(oidc["authMode"], "oidc");
    assert_eq!(oidc["autoListen"], same);
    assert_eq!(
        crate::core::config::default_session_scope(&oidc),
        (url != "local://").then_some(if same { "workspace" } else { "self" })
    );
    assert_eq!(crate::core::config::OidcSettings::new(&oidc).is_ok(), same);
    assert_eq!(
        hub["trust"],
        if url.ends_with("/b") {
            "untrusted"
        } else {
            "trusted"
        }
    );
}

#[test]
fn setup_hint_keeps_only_detail_text() {
    let mut manifest = json!({"id":"sample","displayName":"Sample","command":["sample"]});
    for (hint, expected) in [
        (Value::Null, None),
        (json!(42), None),
        (json!(""), None),
        (json!(" \t "), None),
        (json!("Connected ·  \t"), None),
        (json!("Ready to listen"), Some("Ready to listen")),
        (
            json!("  Connected ·   Ready to listen  "),
            Some("Ready to listen"),
        ),
        (
            json!("Status: Connected · Ready"),
            Some("Status: Connected · Ready"),
        ),
    ] {
        manifest["postSetupHint"] = hint;
        for builtin in [false, true] {
            let plugin = parse_manifest(Path::new("sample"), builtin, &manifest).unwrap();
            assert_eq!(plugin.post_setup_hint.as_deref(), expected, "{manifest}");
        }
    }
}

#[test]
fn optional_manifest_metadata_and_class_admission() {
    let mut manifest = json!({"id":"sample", "displayName":"Sample", "command":["sample"]});
    let parse = |v: &Value| parse_manifest(Path::new("sample"), false, v);
    let plain = parse(&manifest).unwrap();
    assert_eq!(
        (plain.kind.as_str(), plain.tier.as_str()),
        ("agent-harness", "stable")
    );
    assert!(
        plain.reload_command.is_none()
            && plain.caller_env.is_empty()
            && plain.process_matchers.is_empty()
    );
    for (key, invalid) in [
        ("kind", json!(9)),
        ("tier", Value::Null),
        ("kind", json!("unsupported")),
        ("tier", json!("unsupported")),
        ("command", json!(["sample", "bad\0arg"])),
        ("callerEnv", json!("HINT")),
        ("callerEnv", json!(["HINT=value"])),
        ("reloadCommand", json!(42)),
        ("processMatchers", json!([{}])),
    ] {
        let mut bad = manifest.clone();
        bad[key] = invalid;
        assert!(parse(&bad).is_err(), "{bad}");
    }
    manifest["reloadCommand"] = json!("/refresh");
    manifest["callerEnv"] = json!(["SAMPLE_HINT"]);
    manifest["processMatchers"] = json!([{"scriptName":"cli.js","pathContains":"/sample/"},{"pathSuffix":"/Sample.app/Contents/MacOS/Sample"}]);
    let loaded = LoadedPlugins {
        plugins: vec![parse(&manifest).unwrap()],
        rejected_ids: Default::default(),
    };
    assert_eq!(
        loaded.plugins[0].reload_command.as_deref(),
        Some("/refresh")
    );
    assert_eq!(
        loaded.caller_env_keys().collect::<Vec<_>>(),
        ["SAMPLE_HINT"]
    );
    assert_eq!(
        loaded.filter_caller_env(&json!({"SAMPLE_HINT":" kept ","OTHER":"untrusted"})),
        json!({"SAMPLE_HINT":" kept "})
    );
    let entries: Vec<_> = loaded.process_matchers().collect();
    assert_eq!(entries[0].0, "sample");
    assert_eq!(
        entries[0].1.entry,
        EntryPredicate::ScriptName("cli.js".into())
    );
    assert_eq!(entries[0].1.path_contains.as_deref(), Some("/sample/"));
    assert_eq!(
        entries[1].1.entry,
        EntryPredicate::PathSuffix("/Sample.app/Contents/MacOS/Sample".into())
    );
}

#[test]
fn versioned_native_program_matcher_excludes_scripts_and_nested_tools() {
    let manifest =
        serde_json::from_str(include_str!("../../../../../plugins/claude/plugin.json")).unwrap();
    let plugin = parse_manifest(Path::new("claude"), true, &manifest).unwrap();
    let plugins = LoadedPlugins {
        plugins: vec![plugin],
        rejected_ids: Default::default(),
    };
    let binary = "/Users/alice/.local/share/claude/versions/2.1.358";
    let (owner, matcher) = crate::support::process_match_in(&plugins, binary).unwrap();
    assert_eq!(owner, "claude");
    assert_eq!(
        matcher.entry,
        EntryPredicate::ProgramDirSuffix("/claude/versions".into())
    );
    for command in [format!("{binary}/sub/tool"), format!("node {binary}")] {
        assert!(
            crate::support::process_match_in(&plugins, &command).is_none(),
            "{command}"
        );
    }
    for invalid in ["", " ", "/versions\n"] {
        assert!(ProcessMatcher::parse(&json!({"programDirSuffix":invalid})).is_err());
    }
}

#[test]
fn channel_keys_do_not_alias_secrets_pairing_metadata_or_environment() {
    let parse = |fields: Value| {
        parse_manifest(
            Path::new("sample"),
            false,
            &json!({
                "id":"sample", "displayName":"Sample", "command":["sample"], "kind":"human-channel", "fields":fields
            }),
        )
    };
    let secret = json!({"scope":"hub","key":"apiKey","type":"secret"});
    for collision in [
        json!({"scope":"user","key":"apiKey"}),
        json!({"scope":"hub","key":"apiKey"}),
        json!({"scope":"hub","key":"api_key"}),
        json!({"scope":"hub","key":"apikey"}),
        json!({"scope":"user","key":"_paired"}),
        json!({"scope":"user","key":"_external_user_id"}),
        json!({"key":"   "}),
        json!({}),
    ] {
        assert!(parse(json!([secret, collision])).is_err(), "{collision}");
    }
    assert!(parse(json!([secret,{"scope":"user","key":"destination"}])).is_ok());
}

#[test]
fn manifest_identity_references_must_name_fields_in_their_own_scope() {
    let manifest = json!({
        "id":"sample", "displayName":"Sample", "kind":"human-channel", "command":["sample"],
        "fields":[{"scope":"user","key":"destination"},{"scope":"hub","key":"credential"}],
        "pairing":{"privateIdentityField":"destination"},
        "serviceIdentity":{"field":"credential"}
    });
    let parse = |value: &Value| parse_manifest(Path::new("sample"), false, value);
    assert!(parse(&manifest).is_ok());
    for (section, key, wrong_scope) in [
        ("pairing", "privateIdentityField", "credential"),
        ("serviceIdentity", "field", "destination"),
    ] {
        for bad in [
            json!(wrong_scope),
            json!("missing"),
            json!(""),
            json!(42),
            Value::Null,
        ] {
            let mut invalid = manifest.clone();
            invalid[section][key] = bad;
            assert!(parse(&invalid)
                .unwrap_err()
                .contains(&format!("{section}.{key}")));
        }
    }
}

#[test]
fn manifest_channel_env_and_scope_share_strict_admission() {
    let manifest = json!({
        "id":"sample", "displayName":"Sample", "kind":"human-channel", "command":["sample"]
    });
    let parse = |value: &Value| parse_manifest(Path::new("sample"), false, value);
    assert!(parse(&manifest).unwrap().channel.hub_scoped);
    for (field, valid, invalid) in [
        (
            "channelEnv",
            json!("_CHANNEL_1"),
            vec![
                json!(""),
                json!("1CHANNEL"),
                json!("CHANNEL=1"),
                json!(" CHANNEL"),
                json!(42),
                Value::Null,
            ],
        ),
        (
            "scope",
            json!("user"),
            vec![json!("system"), json!(42), Value::Null],
        ),
    ] {
        let mut candidate = manifest.clone();
        candidate[field] = valid;
        let admitted = parse(&candidate).unwrap();
        if field == "scope" {
            assert!(!admitted.channel.hub_scoped);
        } else {
            assert_eq!(admitted.channel_env.as_deref(), Some("_CHANNEL_1"));
        }
        for bad in invalid {
            candidate[field] = bad;
            assert!(parse(&candidate).unwrap_err().contains(field));
        }
    }
}

#[test]
fn non_unicode_profile_paths_never_fall_back_to_defaults() {
    use std::os::unix::ffi::OsStrExt;
    if let Ok(key) = env::var("TEST_PATH_KEY") {
        assert!(load_native_config_only().unwrap_err().contains(&key));
        assert!(crate::support::admit_plugin_request(&json!({}))
            .unwrap_err()
            .contains(&key));
        return;
    }
    for key in [
        "CITO_STATE_DIR",
        "CITO_CONFIG_PATH",
        "CITO_SAMPLE_HOME",
        "CITO_SAMPLE_BIN",
        "CITO_PLUGIN_DIR",
    ] {
        let output = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "core::plugins::tests::non_unicode_profile_paths_never_fall_back_to_defaults",
            ])
            .env_clear()
            .env("HOME", env::temp_dir())
            .env("TEST_PATH_KEY", key)
            .env(key, std::ffi::OsStr::from_bytes(b"invalid\xff"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{key}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}

#[test]
fn builtin_cli_flags_cannot_be_claimed_by_plugin_manifests() {
    for id in [
        "hub",
        "team",
        "scope",
        "tag",
        "title",
        "all",
        "json",
        "harness",
        "session",
        "help",
        "version",
        "setup",
        "to",
        "message",
        "reply-to",
        "reply-to-encoded",
        "in-reply-to",
        "idempotency-key",
        "wake",
        "user",
        "host",
        "repo",
        "query",
        "limit",
        "unread",
        "peek",
        "no-ack",
        "ack-all",
        "ack",
        "ack-encoded",
        "ack-on-delivery",
        "keep-unread",
        "about",
        "fixture",
    ] {
        let manifest = serde_json::json!({"id":id,"kind":"agent","displayName":"Fixture","cliFlag":true,"command":["fixture"]});
        let plugin = super::parse_manifest(std::path::Path::new(id), false, &manifest).unwrap();
        assert_eq!(plugin.cli_flag, id == "fixture", "{id}");
    }
}
#[test]
fn oidc_urls_preserve_queries_and_issuer_identity() {
    for issuer in [
        "https://identity",
        "https://[::1]/tenant",
        "https://id.example.com/tenant@team/",
        "http://127.0.0.1:8400",
    ] {
        assert!(validate_oidc_url(issuer, true).is_ok());
        let raw = json!({"hubs":{"work":{"url":"https://hub.example.com","authMode":"oidc","issuer":issuer,"clientId":"example"}}}).to_string();
        let (_, hubs, _) = try_normalize_existing_config(Some(&raw)).unwrap();
        assert_eq!(hubs["work"]["issuer"], issuer);
    }
    for endpoint in [
        "https://id.example.com/authorize?tenant=work&prompt=login",
        "https://identity/keys?version=2",
    ] {
        assert!(validate_oidc_url(endpoint, false).is_ok());
        assert!(validate_oidc_url(endpoint, true).is_err());
    }
    for issuer in ["https://identity/tenant|user", "http://127.0.0.1/path|user"] {
        assert!(validate_oidc_url(issuer, false).is_ok());
        assert!(validate_oidc_url(issuer, true).is_err());
    }
    for bad in [
        "https://alice@id.example.com",
        "https://id.example.com/#keys",
        "http://id.example.com",
        "http://localhost:9000",
        "http://127.0.0.2:9000",
    ] {
        assert!(validate_oidc_url(bad, false).is_err());
        assert!(validate_oidc_url(bad, true).is_err());
    }
}

fn fixture(script: &str) -> (PathBuf, PluginDescriptor) {
    let root = PathBuf::from(env::var("HOME").expect("isolated HOME"))
        .join(format!("cito-plugin-test-{}", random_hex(8)));
    let dir = root.join("sample");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("plugin.json"),
        r#"{"id":"sample","displayName":"Sample","kind":"agent-harness","command":["./run.sh"]}"#,
    )
    .unwrap();
    fs::write(dir.join("run.sh"), format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    let descriptor = parse_manifest_dir(&dir, false).unwrap();
    (root, descriptor)
}

#[test]
fn plugin_command_scrubs_inherited_conversation_id() {
    const KEY: &str = "CITO_FIXTURE_CONVERSATION_ID";
    if env::var_os(KEY).is_some() {
        let (root, mut plugin) = fixture(
            r#"printf '%s|%s|%s' "${CITO_FIXTURE_CONVERSATION_ID-unset}" "${SAMPLE_HINT-unset}" "$CITO_FIXTURE_VALUE""#,
        );
        plugin.caller_env.push("SAMPLE_HINT".into());
        let output = plugin_command(&plugin).unwrap().output();
        fs::remove_dir_all(root).unwrap();
        let output = output.unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"unset|unset|preserved");
        return;
    }
    let output = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "core::plugins::tests::plugin_command_scrubs_inherited_conversation_id",
        ])
        .env(KEY, "inherited")
        .env("SAMPLE_HINT", "request-only")
        .env("CITO_FIXTURE_VALUE", "preserved")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
}

#[cfg(debug_assertions)]
#[test]
fn aliased_debug_executable_uses_checkout_resources() {
    let (root, _) = fixture("/bin/cat");
    let alias = root.join("launcher");
    std::os::unix::fs::symlink(env::current_exe().unwrap(), &alias).unwrap();
    assert_eq!(package_root_for(Some(&alias)), Path::new(DEV_CHECKOUT_ROOT));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cellar_executable_uses_the_stable_distribution_path() {
    let root = env::temp_dir().join(format!("cito-cellar-{}", random_hex(8)));
    let keg = root.join("Cellar/cito/1.0.0");
    let stable = root.join("opt/cito");
    fs::create_dir_all(keg.join("share/cito/plugins/sample")).unwrap();
    fs::create_dir_all(stable.parent().unwrap()).unwrap();
    let launcher = keg.join("bin/cito");
    fs::create_dir_all(launcher.parent().unwrap()).unwrap();
    fs::write(&launcher, "#!/bin/sh\nexit 0\n").unwrap();
    assert_eq!(stable_path(&launcher), launcher);
    std::os::unix::fs::symlink(&keg, &stable).unwrap();
    assert_eq!(stable_path(&launcher), stable.join("bin/cito"));
    let relative = "share/cito/plugins/sample";
    fs::write(
        keg.join(relative).join("plugin.json"),
        r#"{"id":"sample","displayName":"Sample","command":["sample"]}"#,
    )
    .unwrap();
    let roots = plugin_roots_for_executable(&root.join("state"), Some(&keg.join("bin/cito")));
    let loaded = load_plugins_from_roots(&roots, None, false, |_| true);
    assert_eq!(
        loaded.find_by_id("sample").unwrap().plugin_dir,
        stable.join(relative)
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn external_priority_and_removal_preserve_builtin_fallback() {
    let root = env::temp_dir().join(format!("cito-plugin-priority-{}", random_hex(8)));
    let external: Vec<_> = ["first", "second", "user"]
        .iter()
        .map(|name| root.join(name))
        .collect();
    let builtin = root.join("bundled");
    let roots: Vec<_> = std::iter::once((builtin.clone(), true))
        .chain(external.iter().cloned().map(|root| (root, false)))
        .collect();
    for kind in ["agent-harness", "human-channel"] {
        for (dir, _) in &roots {
            let plugin = dir.join("sample");
            fs::create_dir_all(&plugin).unwrap();
            let name = dir.file_name().unwrap().to_str().unwrap();
            fs::write(
                plugin.join("plugin.json"),
                json!({"id":"sample","kind":kind,"tier":"stable",
            "displayName":name,"command":[format!("./{name}.sh")]})
                .to_string(),
            )
            .unwrap();
        }
        let run = builtin.join("sample/bundled.sh");
        fs::write(&run, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
        let selected = load_plugins_from_roots(&roots, None, false, |_| true);
        assert!(selected.find_by_id("sample").unwrap().is_builtin);
        assert!(external[0].join("sample/plugin.json").is_file());
        fs::remove_file(run).unwrap();
        for (index, name) in ["first", "second", "user", "bundled"]
            .into_iter()
            .enumerate()
        {
            let loaded = load_plugins_from_roots(&roots, None, false, |_| true);
            assert_eq!(loaded.plugins.len(), 1);
            let plugin = loaded.find_by_id("sample").unwrap();
            assert_eq!(plugin.display_name, name);
            assert_eq!(plugin.kind, kind);
            assert_eq!(plugin.command, [format!("./{name}.sh")]);
            assert_eq!(plugin.is_builtin, index == 3);
            assert!(loaded.rejected_ids.is_empty());
            if index < 3 {
                fs::remove_dir_all(external[index].join("sample")).unwrap();
            }
        }
        // Invalid high-priority copies do not reject a valid lower-priority descriptor.
        let invalid = external[0].join("sample");
        fs::create_dir_all(&invalid).unwrap();
        fs::write(invalid.join("plugin.json"), "{").unwrap();
        let loaded = load_plugins_from_roots(&roots, None, false, |_| true);
        assert!(loaded.find_by_id("sample").unwrap().is_builtin);
        assert!(!loaded.rejected_ids.contains("sample"));
        fs::remove_dir_all(builtin.join("sample")).unwrap();
        assert!(load_plugins_from_roots(&roots, None, false, |_| true)
            .rejected_ids
            .contains("sample"));
        fs::remove_dir_all(&root).unwrap();
    }
}

#[test]
fn hub_launch_uses_the_admitted_generation_and_its_argv() {
    let (root, _) = fixture("exit 1");
    let package = root.join("package");
    let dir = package.join("sample");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("plugin.json"), json!({"id":"sample","displayName":"Sample","kind":"human-channel","command":["/bin/echo", "selected channel"]}).to_string()).unwrap();
    let channels =
        crate::core::hub_plugins::discover(&[(root.clone(), true), (package, true)], None).unwrap();
    assert_eq!(channels.len(), 1);
    let output = plugin_command(&channels[0]).unwrap().output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"selected channel\n");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn upgrades_remove_only_unmodified_builtin_manifests() {
    let state = env::temp_dir().join(format!("cito-plugin-upgrade-{}", random_hex(8)));
    let root = state.join("plugins");
    let bundled = load_plugins_readonly(&state);
    let descriptor = bundled
        .agent_plugins()
        .into_iter()
        .find(|p| p.is_builtin)
        .unwrap();
    let id = &descriptor.id;
    let dir = root.join(id);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("plugin.json");
    let mut legacy = super::read_manifest(&descriptor.plugin_dir).unwrap();
    legacy["version"] = json!("0.0.0");
    let mut extended_command = descriptor.command.clone();
    extended_command.push("custom".into());
    for (field, value) in [
        ("command", json!(["./bin/cito-custom"])),
        ("command", json!(extended_command)),
        ("postSetupHint", json!("Custom hint")),
        ("extra", json!(true)),
    ] {
        let mut custom = legacy.clone();
        custom[field] = value;
        fs::write(&path, custom.to_string()).unwrap();
        let executable = dir.join(custom["command"][0].as_str().unwrap());
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::write(&executable, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let loaded = load_plugins(&state);
        let plugin = loaded.find_by_id(id).unwrap();
        assert!(!plugin.is_builtin);
        assert_eq!(plugin.plugin_dir, dir);
        assert_eq!(fs::read_to_string(&path).unwrap(), custom.to_string());
        fs::remove_file(executable).unwrap();
    }
    fs::write(&path, legacy.to_string()).unwrap();
    let command = dir.join(&descriptor.command[0]);
    fs::create_dir_all(command.parent().unwrap()).unwrap();
    fs::write(&command, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&command, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!load_plugins(&state).find_by_id(id).unwrap().is_builtin);
    assert!(command.is_file());
    fs::remove_file(&command).unwrap();
    if command.parent() != Some(&dir) {
        fs::remove_dir(command.parent().unwrap()).unwrap();
    }
    assert!(
        load_plugins_readonly(&state)
            .find_by_id(id)
            .unwrap()
            .is_builtin
    );
    assert!(path.is_file());
    assert!(load_plugins(&state).find_by_id(id).unwrap().is_builtin);
    assert!(!dir.exists());
    fs::remove_dir_all(state).unwrap();
}

#[test]
fn internal_companion_ignores_external_directory_and_manifest_ids() {
    let root = env::temp_dir().join(format!("cito-companion-priority-{}", random_hex(8)));
    let external = root.join("external");
    let builtin = root.join("bundled");
    for (dir, id, display) in [
        (external.join("human"), "human", "External companion"),
        (external.join("alias"), "human", "Aliased companion"),
        (builtin.join("human"), "human", "Bundled companion"),
    ] {
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("plugin.json"),
            json!({"id":id,"kind":"human",
            "displayName":display,"command":["./run.sh"]})
            .to_string(),
        )
        .unwrap();
    }
    let loaded = load_plugins_from_roots(
        &[(external.clone(), false), (builtin, true)],
        None,
        false,
        |_| true,
    );
    assert!(loaded.find_by_id("human").is_none());
    assert!(external.join("human/plugin.json").is_file());
    let state = root.join("state");
    for path in [
        state.join("plugins/human"),
        state.join("runtime/plugins/human"),
    ] {
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("orphan"), "no manifest").unwrap();
    }
    cleanup_retired_companion(&state).unwrap();
    assert!(!state.join("plugins/human").exists());
    assert!(!state.join("runtime/plugins/human").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn documented_subprocess_manifests_load() {
    let html = include_str!("../../../../../site/docs/plugins.html");
    let examples: Vec<_> = html
        .split("<code data-plugin-manifest>")
        .skip(1)
        .map(|part| serde_json::from_str::<Value>(part.split("</code>").next().unwrap()).unwrap())
        .collect();
    assert_eq!(examples.len(), 2);
    let root = env::temp_dir().join(format!("cito-doc-manifests-{}", random_hex(8)));
    for (example, (id, kind)) in examples.iter().zip([
        ("sample-agent", "agent-harness"),
        ("sample-chat", "human-channel"),
    ]) {
        let dir = root.join(id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("plugin.json"), example.to_string()).unwrap();
        let descriptor = parse_manifest_dir(&dir, false).unwrap();
        assert_eq!(descriptor.id, id);
        assert_eq!(descriptor.kind, kind);
        assert_eq!(descriptor.tier, "experimental");
        assert_eq!(descriptor.plugin_dir, dir);
        assert_eq!(descriptor.command, vec![format!("./bin/cito-plugin-{id}")]);
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn profile_files_reject_fifos_and_host_identity_is_stable() {
    let root = env::temp_dir().join(random_uuid_v4());
    let id = ensure_host_id(&root).unwrap();
    assert_eq!(ensure_host_id(&root).unwrap(), id);
    assert_eq!(
        fs::metadata(root.join("host-id"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    for name in ["plugin.json", "config.json"] {
        assert!(Command::new("/usr/bin/mkfifo")
            .arg(root.join(name))
            .status()
            .unwrap()
            .success());
    }
    assert!(read_manifest(&root).is_err());
    assert!(read_config_text(&root.join("config.json")).is_err());
    assert!(super::super::config::ConfigSnapshot::read(&root.join("config.json")).is_err());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn incomplete_descriptors_cannot_claim_cli_flags_or_launcher_environment() {
    let (root, _) = fixture("/bin/cat");
    let broken = root.join("plugins/unfinished");
    fs::create_dir_all(&broken).unwrap();
    fs::write(broken.join("plugin.json"),json!({"id":"unfinished","displayName":"Incomplete","cliFlag":true,"callerEnv":["HOME"],"command":["./absent"]}).to_string()).unwrap();
    let registry = load_plugins_readonly(&root);
    assert!(registry.find_by_id("unfinished").is_none());
    assert!(!registry.caller_env_keys().any(|key| key == "HOME"));
    assert!(registry
        .plugins
        .iter()
        .all(|p| p.launcher_env_keys.iter().all(|k| k != "HOME")));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn caller_hints_are_partitioned_at_the_plugin_request_boundary() {
    let (root, mut plugin) = fixture("/bin/cat");
    plugin.caller_env.push("SAMPLE_HINT".into());
    let request = json!({"op":"resolve_caller","env":{"SAMPLE_HINT":"kept","OTHER_HINT":"other"}});
    assert_eq!(
        plugin_request(&plugin, &request).unwrap()["env"],
        json!({"SAMPLE_HINT":"kept"})
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn ndjson_request_round_trip_and_relative_command() {
    let (root, plugin) = fixture("/bin/cat");
    let state_dir = root.join("state");
    assert_eq!(selected_plugin_dir(&state_dir, &plugin), plugin.plugin_dir);
    let mut builtin = plugin.clone();
    builtin.is_builtin = true;
    assert_eq!(
        selected_plugin_dir(&state_dir, &builtin),
        state_dir.join("runtime/plugins/sample")
    );
    for provided in [None, Some(Value::Null), Some(json!(root.join("explicit")))] {
        let mut request = json!({"op":"setup_inspect","payload":"line\\nquoted \"value\""});
        if let Some(value) = &provided {
            request["plugin_dir"] = value.clone();
        }
        let mut expected = request.clone();
        if provided.as_ref().is_none_or(Value::is_null) {
            expected["plugin_dir"] = json!(plugin.plugin_dir);
        }
        assert_eq!(plugin_request(&plugin, &request).unwrap(), expected);
        assert_eq!(
            request.get("plugin_dir"),
            provided.as_ref(),
            "Caller payload must not change"
        );
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn subprocess_failures_are_structured_and_timeout_kills_child() {
    // Consume the request before exiting so EPIPE cannot mask the reply under test.
    let reply = |script: &str| fixture(&format!("IFS= read -r request || exit 1\n{script}"));
    for script in [
        "printf 'invalid\\n'",
        "printf '{}\\n'; exit 4",
        "printf '{}\\n{}\\n'",
    ] {
        let (root, plugin) = reply(script);
        assert!(plugin_request(&plugin, &json!({"op":"probe"})).is_err());
        fs::remove_dir_all(root).unwrap();
    }
    let (root, plugin) = reply("printf '%06000d\\n' 1 >&2; exit 4");
    let error = plugin_request(&plugin, &json!({"op":"probe"})).unwrap_err();
    assert!(
        error.chars().count() < 600,
        "Subprocess stderr must stay bounded"
    );
    fs::remove_dir_all(root).unwrap();
    let (root, plugin) =
        reply("printf '{\"ok\":false,\"error_code\":\"OFFLINE\",\"message\":\"Retry\"}\\n'");
    let envelope = plugin_request(&plugin, &json!({"op":"probe"})).unwrap();
    assert_eq!(
        envelope["ok"], false,
        "MCP still owns negative envelope routing"
    );
    assert_eq!(envelope["error_code"], "OFFLINE");
    fs::remove_dir_all(root).unwrap();
    let (root, plugin) = fixture("echo $$ > child.pid; exec /bin/sleep 10");
    let started = Instant::now();
    let result = plugin_request_with_progress(
        &plugin,
        &json!({"op":"probe"}),
        Duration::from_millis(1000),
        |_| Ok(()),
    );
    assert!(result.unwrap_err().contains("timed out"));
    assert!(started.elapsed() < Duration::from_secs(3));
    let pid = fs::read_to_string(plugin.plugin_dir.join("child.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(!crate::support::alive(pid));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn progress_failure_aborts_and_reaps_plugin() {
    let (root, plugin) = fixture("echo $$ > child.pid; exec /bin/sleep 10");
    let pid_path = plugin.plugin_dir.join("child.pid");
    let result = plugin_request_with_progress(
        &plugin,
        &json!({"op":"wake"}),
        Duration::from_secs(3),
        |_| {
            if fs::read_to_string(&pid_path)
                .ok()
                .and_then(|s| s.trim().parse::<i32>().ok())
                .is_some()
            {
                Err("Wake lease renewal failed".to_string())
            } else {
                Ok(())
            }
        },
    );
    assert!(result.unwrap_err().contains("Wake lease renewal failed"));
    let pid = fs::read_to_string(pid_path)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(!crate::support::alive(pid));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn manifest_surfaces_is_optional_and_validated_in_characters() {
    let mut manifest = json!({"id":"sample","displayName":"Sample","command":["sample"]});
    let parse =
        |manifest: &Value| super::parse_manifest(std::path::Path::new("sample"), false, manifest);
    assert_eq!(parse(&manifest).unwrap().surfaces, None);
    manifest["surfaces"] = Value::Null;
    assert_eq!(parse(&manifest).unwrap().surfaces, None);
    let label = "é".repeat(120);
    manifest["surfaces"] = json!(format!("  {label}  "));
    assert_eq!(
        parse(&manifest).unwrap().surfaces.as_deref(),
        Some(label.as_str())
    );
    for invalid in [
        json!(42),
        json!(""),
        json!("  "),
        json!("CLI\nApp"),
        json!("CLI\t"),
        json!("é".repeat(121)),
    ] {
        manifest["surfaces"] = invalid;
        assert!(parse(&manifest).unwrap_err().contains("Invalid surfaces"));
    }
}

#[test]
fn manifest_auto_listen_is_optional_typed_and_independent_of_pid_binding() {
    let (root, plugin) = fixture("/bin/cat");
    assert_eq!(plugin.auto_listen.mode, AutoListenMode::Endpoint);
    assert_eq!(plugin.auto_listen.idle_timeout_ms, None);
    let path = plugin.plugin_dir.join("plugin.json");
    let mut value: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    value["pidBound"] = json!(false);
    value["autoListen"] =
        json!({"mode":"activity","recentWindowMs":900000,"idleTimeoutMs":3600000});
    fs::write(&path, value.to_string()).unwrap();
    let parsed = parse_manifest_dir(&plugin.plugin_dir, false).unwrap();
    assert!(!parsed.pid_bound);
    assert_eq!(parsed.auto_listen.mode, AutoListenMode::Activity);
    assert_eq!(parsed.auto_listen.idle_timeout_ms, Some(3_600_000));
    for invalid in [
        json!({"mode":"invalid"}),
        json!({"mode":false}),
        json!({"mode":null}),
        json!({"mode":1}),
        json!({"mode":[]}),
        json!({"mode":{}}),
        json!({"mode":"endpoint","idleTimeoutMs":-1}),
        json!("activity"),
    ] {
        value["autoListen"] = invalid;
        fs::write(&path, value.to_string()).unwrap();
        assert!(parse_manifest_dir(&plugin.plugin_dir, false).is_err());
    }
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn manifest_kind_aliases_and_script_fallback() {
    let (root, plugin) = fixture("/bin/cat");
    for (kind, expected) in [
        ("agent", "agent-harness"),
        ("agent-harness", "agent-harness"),
        ("human", "human-channel"),
        ("human-channel", "human-channel"),
    ] {
        fs::write(
            plugin.plugin_dir.join("plugin.json"),
            json!({"id":"sample","displayName":"Sample","kind":kind,"command":["./run.sh"]})
                .to_string(),
        )
        .unwrap();
        let parsed = parse_manifest_dir(&plugin.plugin_dir, false).unwrap();
        assert_eq!(parsed.kind, expected);
        let loaded = LoadedPlugins {
            plugins: vec![parsed],
            rejected_ids: HashSet::new(),
        };
        assert_eq!(
            loaded.agent_plugins().len(),
            usize::from(expected == "agent-harness")
        );
        assert_eq!(
            loaded.human_plugins().len(),
            usize::from(expected == "human-channel")
        );
    }
    fs::write(
        plugin.plugin_dir.join("plugin.json"),
        r#"{"id":"sample","displayName":"Sample"}"#,
    )
    .unwrap();
    assert!(parse_manifest_dir(&plugin.plugin_dir, false)
        .unwrap_err()
        .contains("PLUGIN_LOAD_ERROR"));
    fs::write(plugin.plugin_dir.join("index.ts"), "").unwrap();
    let fallback = parse_manifest_dir(&plugin.plugin_dir, false).unwrap();
    assert_eq!(fallback.command[0], "node");
    assert_eq!(fallback.command[1], "--experimental-strip-types");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn loopback_secret_is_private_rotated_and_profile_scoped() {
    let (root, _) = fixture("/bin/cat");
    let path = root.join(LOOPBACK_SECRET_FILE);
    assert_eq!(read_loopback_secret(&root).unwrap(), None);
    let first = publish_loopback_secret(&root).unwrap();
    assert_eq!(read_loopback_secret(&root).unwrap().unwrap(), first);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_ne!(publish_loopback_secret(&root.join("other")).unwrap(), first);
    let second = publish_loopback_secret(&root).unwrap();
    assert_ne!(first, second);
    assert_eq!(read_loopback_secret(&root).unwrap().unwrap(), second);
    fs::write(&path, "invalid").unwrap();
    assert!(read_loopback_secret(&root).is_err());
    publish_loopback_secret(&root).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(read_loopback_secret(&root).is_err());
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(root.join("other").join(LOOPBACK_SECRET_FILE), &path).unwrap();
    assert!(read_loopback_secret(&root).is_err());
    assert!(publish_loopback_secret(&root).is_err());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cli_and_mcp_send_only_the_current_profile_secret() {
    const TEST: &str = "core::plugins::tests::cli_and_mcp_send_only_the_current_profile_secret";
    if env::var_os("TEST_DAEMON_AUTH_WORKER").is_none() {
        let (root, _) = fixture("/bin/cat");
        let output = Command::new(env::current_exe().unwrap())
            .args(["--exact", TEST])
            .env("TEST_DAEMON_AUTH_WORKER", "1")
            .env("CITO_STATE_DIR", &root)
            .output()
            .unwrap();
        fs::remove_dir_all(root).unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        return;
    }
    let dir = state_dir_from_env().unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    for target in ["/mcp", "/control"] {
        let ambient = publish_loopback_secret(&dir).unwrap();
        let selected = dir.join("selected");
        let config = NativeConfig {
            state_dir: selected.clone(),
            config_path: selected.join("config.json"),
            home_dir: dir.clone(),
            daemon_port: port,
            user: "alice".into(),
            default_hub: "local".into(),
        };
        let secret = if target == "/mcp" {
            ambient
        } else {
            publish_loopback_secret(&selected).unwrap()
        };
        thread::scope(|scope| {
            let server = scope.spawn(|| {
                let mut peer = super::super::http_boundary::accept_test_client(&listener).unwrap();
                let mut input = std::io::BufReader::new(&peer);
                let head = super::super::http_boundary::read_head(&mut input, 16384).unwrap();
                assert_eq!(head.target, target);
                assert!(head.headers[LOOPBACK_AUTH_HEADER] == secret);
                input.read_exact(&mut vec![0; head.length]).unwrap();
                peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                    .unwrap();
            });
            let timeout = Duration::from_secs(3);
            let reply = if target == "/mcp" {
                http_post_mcp(port, "{}", timeout)
            } else {
                config.post_json(target, "{}", timeout)
            };
            server.join().unwrap();
            assert_eq!(reply.unwrap().status, 200);
        });
    }
}

#[test]
#[ignore = "owned process for daemon shutdown tests"]
fn daemon_owner() {
    println!("\nready");
    thread::park_timeout(Duration::from_secs(20));
}

#[test]
fn handover_preserves_current_and_stops_stale_or_legacy_daemons() {
    use std::net::TcpListener;
    for (version, wrong_profile) in [
        (Some(CITO_VERSION), false),
        (Some("0.0.0"), false),
        (None, false),
        #[cfg(target_os = "linux")]
        (Some("0.0.0"), true),
    ] {
        let (root, _) = fixture("/bin/cat");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let current_exe = env::current_exe().unwrap();
        #[cfg(target_os = "linux")]
        let current_exe = if version == Some("0.0.0") {
            let alternative = root.join("prefix/bin/cito-native");
            fs::create_dir_all(alternative.parent().unwrap()).unwrap();
            fs::copy(&current_exe, &alternative).unwrap();
            alternative
        } else {
            current_exe
        };
        let launch_profile = if wrong_profile {
            let other = root.join("other-profile");
            fs::create_dir(&other).unwrap();
            other
        } else {
            root.clone()
        };
        let mut child = Command::new(current_exe)
            .env("CITO_STATE_DIR", launch_profile)
            .args([
                "daemon",
                "--exact",
                "--ignored",
                "--nocapture",
                "core::plugins::tests::daemon_owner",
            ])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        // spawn() alone doesn't mean Linux /proc has published the new launch
        // environment. Wait for the owned executable to enter its fixture body.
        use std::io::BufRead;
        let stdout = std::io::BufReader::new(child.stdout.take().unwrap());
        if !stdout
            .lines()
            .map_while(Result::ok)
            .any(|line| line == "ready")
        {
            let _ = child.kill();
            let _ = child.wait();
            panic!("Daemon fixture did not reach readiness");
        }
        let pid = child.id();
        let config = NativeConfig {
            state_dir: root.clone(),
            config_path: root.join("config.json"),
            home_dir: root.clone(),
            daemon_port: port,
            user: "alice".into(),
            default_hub: "local".into(),
        };
        let state = root.clone();
        let version = version.map(str::to_owned);
        let expected_current = version.as_deref() == Some(CITO_VERSION);
        let requests = if expected_current { 1 } else { 2 };
        let server = thread::spawn(move || {
            for connection in listener.incoming().take(requests) {
                let mut stream = connection.unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut headers = Vec::new();
                let mut byte = [0u8; 1];
                while !headers.ends_with(b"\r\n\r\n") {
                    stream.read_exact(&mut byte).unwrap();
                    headers.push(byte[0]);
                }
                let mut response = json!({"ok":true,"pid":pid,"stateDir":state});
                if let Some(version) = &version {
                    response["version"] = json!(version);
                }
                let response = response.to_string();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    response.len(),
                    response
                )
                .unwrap();
            }
        });
        let result = if expected_current {
            handover_stale_daemon(&config)
                .map(|admitted| assert!(matches!(admitted, DaemonAdmission::Reuse)))
        } else {
            probe_daemon_health(&config)
                .ok_or_else(|| "Missing stale daemon health".to_owned())
                .and_then(|health| stop_daemon(&config, &health))
        };
        let still_alive = child.try_wait().unwrap().is_none();
        if result.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if wrong_profile {
            assert!(still_alive);
            assert!(result.unwrap_err().contains("state directory"));
            server.join().unwrap();
            fs::remove_dir_all(root).unwrap();
            continue;
        }
        result.unwrap_or_else(|error| panic!("{error} (compatible={expected_current})"));
        server.join().unwrap();
        if expected_current {
            assert!(child.try_wait().unwrap().is_none());
            child.kill().unwrap();
        }
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(
            child.wait().unwrap().signal(),
            Some(if expected_current {
                libc::SIGKILL
            } else {
                libc::SIGTERM
            })
        );
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "invoked as a detached relocation daemon by the admission test"]
fn relocation_daemon_admission_worker() {
    let config = load_native_config_only().unwrap();
    assert!(matches!(handover_stale_daemon(&config), Err(error)
        if error == "Another daemon started during application relocation"));
}

#[cfg(target_os = "macos")]
#[test]
fn detached_relocation_admission_does_not_stop_a_stale_owner() {
    use std::io::BufRead;
    use std::net::{TcpListener, TcpStream};

    let (root, _) = fixture("exit 0");
    fs::write(root.join("config.json"), "{}").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let exe = env::current_exe().unwrap();
    let mut peer = Command::new(&exe)
        .env("CITO_STATE_DIR", &root)
        .args([
            "daemon",
            "--exact",
            "--ignored",
            "--nocapture",
            "core::plugins::tests::daemon_owner",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let ready = std::io::BufReader::new(peer.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .any(|line| line == "ready");
    let body = json!({"pid":peer.id(),"ok":true,"stateDir":root,"version":"0.0.0"}).to_string();
    let server = thread::spawn(move || {
        let mut count = 0;
        for _ in 0..2 {
            use super::super::http_boundary::{accept_test_client, read_head};
            let mut stream = accept_test_client(&listener).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            // EOF from the test ends the observer when no revalidation occurs.
            if read_head(&mut std::io::BufReader::new(&stream), 16384).is_err() {
                break;
            }
            count += 1;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
        count
    });
    let output = Command::new(exe)
        // No relocation launcher is running. The detached child's marker
        // alone must be enough to refuse stale-owner takeover.
        .env(RELOCATION_START, super::daemon::RELOCATION_DAEMON)
        .env("CITO_STATE_DIR", &root)
        .env("CITO_CONFIG_PATH", root.join("config.json"))
        .env("CITO_DAEMON_PORT", addr.port().to_string())
        .args([
            "daemon",
            "--exact",
            "--ignored",
            "core::plugins::tests::relocation_daemon_admission_worker",
        ])
        .output();
    let _ = TcpStream::connect(addr);
    let peer_alive = peer.try_wait().unwrap().is_none();
    if peer_alive {
        peer.kill().unwrap();
    }
    peer.wait().unwrap();
    let health_calls = server.join().unwrap();
    fs::remove_dir_all(root).unwrap();
    let output = output.unwrap();
    assert!(ready);
    assert!(
        peer_alive && output.status.success(),
        "peer alive: {peer_alive}; health calls: {health_calls}; {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(
        health_calls, 1,
        "No stale-owner revalidation was authorized"
    );
}

#[test]
fn ensure_rechecks_a_late_incompatible_owner_before_reusing_the_winner() {
    use std::os::unix::process::ExitStatusExt;
    let (root, _) = fixture("exit 0");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let config = NativeConfig {
        state_dir: root.clone(),
        config_path: root.join("config.json"),
        home_dir: root.clone(),
        daemon_port: listener.local_addr().unwrap().port(),
        user: "alice".into(),
        default_hub: "local".into(),
    };
    let _owner = crate::support::FileLock::acquire(&root.join("daemon.lock")).unwrap();
    let start_owner = || {
        Command::new(env::current_exe().unwrap())
            .env("CITO_STATE_DIR", &root)
            .args([
                "daemon",
                "--exact",
                "--ignored",
                "core::plugins::tests::daemon_owner",
            ])
            .stdout(Stdio::null())
            .spawn()
            .unwrap()
    };
    let mut child = start_owner();
    let mut winner = start_owner();
    let winner_pid = winner.id();
    let pid = child.id();
    let state = root.clone();
    let server = thread::spawn(move || {
        for version in [None, Some("0.0.0"), Some("0.0.0"), Some(CITO_VERSION)] {
            let mut peer = super::super::http_boundary::accept_test_client(&listener).unwrap();
            super::super::http_boundary::read_head(&mut std::io::BufReader::new(&peer), 16384)
                .unwrap();
            let Some(version) = version else { continue };
            let body=json!({"ok":true,"stateDir":state,"pid":if version==CITO_VERSION {winner_pid} else {pid},"version":version}).to_string();
            write!(
                peer,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let result = ensure_daemon(&config);
    if child.try_wait().unwrap().is_none() {
        let _ = child.kill();
    }
    let signal = child.wait().unwrap().signal();
    let winner_alive = winner.try_wait().unwrap().is_none();
    let _ = winner.kill();
    winner.wait().unwrap();
    server.join().unwrap();
    fs::remove_dir_all(root).unwrap();
    result.unwrap();
    assert!(winner_alive);
    assert_eq!(signal, Some(libc::SIGTERM));
}

#[test]
fn forged_health_cannot_signal_an_unrelated_same_user_process() {
    let (root, _) = fixture("/bin/cat");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    // The role matches but the OS executable does not.
    fs::write(root.join("daemon"), "read line\n").unwrap();
    let mut child = Command::new("/bin/sh")
        .arg("daemon")
        .current_dir(&root)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id() as i32;
    let config = NativeConfig {
        state_dir: root.clone(),
        config_path: root.join("config.json"),
        home_dir: root.clone(),
        daemon_port: listener.local_addr().unwrap().port(),
        user: "alice".into(),
        default_hub: "local".into(),
    };
    let state = root.clone();
    let server = thread::spawn(move || {
        for version in [Some(CITO_VERSION), None, None] {
            let body = json!({"ok":true,"pid":pid,"stateDir":state,"version":version}).to_string();
            let mut peer = super::super::http_boundary::accept_test_client(&listener).unwrap();
            let head =
                super::super::http_boundary::read_head(&mut std::io::BufReader::new(&peer), 16384)
                    .unwrap();
            assert!(!head.headers.contains_key(LOOPBACK_AUTH_HEADER));
            write!(
                peer,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let reused = ensure_daemon(&config);
    let health = probe_daemon_health(&config).unwrap();
    let stopped = stop_daemon(&config, &health);
    let alive = child.try_wait().unwrap().is_none();
    let _ = child.kill();
    child.wait().unwrap();
    server.join().unwrap();
    fs::remove_dir_all(root).unwrap();
    assert!(reused.unwrap_err().contains("executable"));
    assert!(stopped.unwrap_err().contains("executable"));
    assert!(alive);
}

#[test]
fn http_response_deadline_applies_to_progressing_headers_and_body() {
    for (prefix, suffix) in [
        (
            "HTTP/1.1 200 OK\r\nX-Slow: ",
            "abcdefghi\r\nContent-Length: 0\r\n\r\n",
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\n",
            "abcdefghijkl",
        ),
        (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nc\r\n",
            "abcdefghijkl\r\n0\r\n\r\n",
        ),
    ] {
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let writer = thread::spawn(move || {
            let (mut server, _) = listener.accept().unwrap();
            server.write_all(prefix.as_bytes()).unwrap();
            for b in suffix.bytes() {
                if server.write_all(&[b]).is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
        });
        assert!(http_post_json(port, "/mcp", "{}", Duration::from_millis(45)).is_err());
        writer.join().unwrap();
    }
}
#[test]
fn http_response_bounds_and_malformed_framing_are_errors() {
    for (response, error) in [
        ("", "Connection closed by peer before HTTP response"),
        ("HTTP/1.1 200", "Invalid HTTP framing line"),
        ("HTTP/1.1 200 OK\r\n", "Invalid HTTP framing line"),
    ] {
        assert_eq!(
            read_http_response(&mut response.as_bytes())
                .err()
                .as_deref(),
            Some(error)
        );
    }
    for response in [
        "HTTP/1.1 200 OK\r\nContent-Length: 8388609\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Length: invalid\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nx",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nnope\r\n",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n800001\r\n",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nx",
    ] {
        assert!(
            read_http_response(&mut response.as_bytes()).is_err(),
            "{response}"
        );
    }
    let mut oversized_header = vec![b'x'; 8 * 1024 * 1024 + 1];
    assert!(read_http_response(&mut oversized_header.as_slice()).is_err());
    oversized_header.clear();
    let mut unframed = b"HTTP/1.1 200 OK\r\n\r\n".to_vec();
    unframed.resize(unframed.len() + 8 * 1024 * 1024 + 1, b'x');
    assert!(read_http_response(&mut unframed.as_slice()).is_err());
    let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n0\r\n\r\n";
    assert_eq!(
        read_http_response(&mut chunked.as_slice()).unwrap().body,
        "hi"
    );
    struct Broken;
    impl std::io::Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("body failed"))
        }
    }
    let mut reader = std::io::Read::chain(b"HTTP/1.1 200 OK\r\n\r\n".as_slice(), Broken);
    assert!(read_http_response(&mut reader).is_err());
}
#[test]
fn daemon_health_requires_matching_state_and_safe_pid() {
    let (root, _) = fixture("/bin/cat");
    let config = NativeConfig {
        state_dir: root.clone(),
        config_path: root.join("config.json"),
        home_dir: root.clone(),
        daemon_port: 4290,
        user: "alice".to_string(),
        default_hub: "local".to_string(),
    };
    for pid in [0i64, 1, -5, i32::MAX as i64 + 1, std::process::id() as i64] {
        assert!(
            daemon_health_from_json(&config, &json!({"ok":true,"pid":pid,"stateDir":root}))
                .is_none()
        );
    }
    assert!(daemon_health_from_json(
        &config,
        &json!({"ok":true,"pid":123,"stateDir":root.join("other")})
    )
    .is_none());
    let alias = root.join("alias");
    std::os::unix::fs::symlink(&root, &alias).unwrap();
    assert!(
        daemon_health_from_json(&config, &json!({"ok":true,"pid":123,"stateDir":alias})).is_some()
    );
    let health =
        daemon_health_from_json(&config, &json!({"ok":true,"pid":123,"stateDir":root})).unwrap();
    assert_eq!(health.pid, 123);
    assert!(health.version.is_none());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn effective_user_observes_edits_and_rejects_malformed_json() {
    let (root, _) = fixture("/bin/cat");
    let config = NativeConfig {
        state_dir: root.clone(),
        config_path: root.join("config.json"),
        home_dir: root.clone(),
        daemon_port: 4290,
        user: "alice".to_string(),
        default_hub: "local".to_string(),
    };
    let environment_user = env::var("CITO_USER")
        .ok()
        .filter(|value| !value.trim().is_empty());
    assert_eq!(
        config.effective_user("local").unwrap(),
        environment_user.as_deref().unwrap_or("alice")
    );
    fs::write(
        &config.config_path,
        r#"{"user":"carol","hubs":{"local":{}}}"#,
    )
    .unwrap();
    assert_eq!(
        config.effective_user("local").unwrap(),
        environment_user.as_deref().unwrap_or("carol")
    );
    fs::write(&config.config_path, r#"{"hubs":{"local":{"user":"bob"}}}"#).unwrap();
    assert_eq!(config.effective_user("local").unwrap(), "bob");
    fs::write(&config.config_path, "{").unwrap();
    assert!(config.effective_user("local").is_err());
    fs::remove_dir_all(root).unwrap();
}
