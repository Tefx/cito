use super::*;
use std::fs;
use std::process::Command;
struct Descendant(i32);
impl Drop for Descendant {
    fn drop(&mut self) {
        if self.0 > 0 {
            unsafe {
                libc::kill(self.0, libc::SIGKILL);
            }
        }
    }
}

#[test]
fn child_exit_is_not_masked_by_a_descendants_inherited_stdout() {
    let root = crate::core::hub::TestDirectory(std::env::temp_dir().join(format!(
        "cito-child-exit-{}",
        crate::support::random_uuid_v4()
    )));
    let dir = root.join("sample");
    fs::create_dir_all(&dir).unwrap();
    let script = dir.join("driver.py");
    fs::write(&script,"import subprocess,sys,pathlib\np=subprocess.Popen([sys.executable,'-c','import time;time.sleep(30)'])\npathlib.Path('descendant').write_text(str(p.pid))\n").unwrap();
    let plugin = test_descriptor(
        &dir,
        "sample",
        vec!["python3".into(), script.to_string_lossy().into_owned()],
        json!({}),
    );
    let (tx, rx) = mpsc::channel();
    let process = ChannelProcess::spawn(
        &plugin,
        Arc::new(move |frame| {
            tx.send(frame).unwrap();
            None
        }),
    )
    .unwrap();
    let exit = rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(exit["op"], "process_exit");
    assert_eq!(exit["error"], "Plugin subprocess exited");
    let pid = fs::read_to_string(dir.join("descendant"))
        .unwrap()
        .parse::<i32>()
        .unwrap();
    let mut cleanup = Descendant(pid);
    let exited = crate::support::child_exit_fd(pid as u32).unwrap();
    assert!(
        !process.alive(),
        "A descendant holding stdout must not keep the OS child alive"
    );
    process.shutdown();
    use std::os::fd::AsRawFd;
    assert!(crate::support::poll_until(
        &mut [libc::pollfd {
            fd: exited.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0
        }],
        Some(Instant::now() + Duration::from_secs(1))
    )
    .unwrap());
    cleanup.0 = 0;
    drop(cleanup);
}

#[test]
fn shutdown_of_exited_child_drains_complete_receipts_before_reaping() {
    let root = crate::core::hub::TestDirectory(std::env::temp_dir().join(format!(
        "cito-exit-receipts-{}",
        crate::support::random_uuid_v4()
    )));
    let dir = root.join("sample");
    fs::create_dir_all(&dir).unwrap();
    let script = dir.join("driver.py");
    fs::write(
        &script,
        r#"import json, sys
request = json.loads(sys.stdin.readline())
print(json.dumps({'op': 'health'}), flush=True)
print(json.dumps({'op': 'rpc_result', 'req_id': request['req_id'], 'ok': True}))
print(json.dumps({'op': 'delivered', 'delivery_id': 'fixture', 'ok': True}))
print(json.dumps({'op': 'delivered', 'delivery_id': 'truncated'}), end='')
"#,
    )
    .unwrap();
    let plugin = test_descriptor(
        &dir,
        "sample",
        vec!["python3".into(), script.to_string_lossy().into_owned()],
        json!({}),
    );
    let (tx, rx) = mpsc::channel();
    let (wake_tx, wake_rx) = mpsc::sync_channel::<Arc<crate::support::WakePipe>>(1);
    let wake_rx = Mutex::new(wake_rx);
    let process = ChannelProcess::spawn(
        &plugin,
        Arc::new(move |frame| {
            if frame["op"] == "health" {
                // Hold the reader at a real callback until shutdown has observed OS exit.
                let wake = wake_rx.lock().unwrap().recv().unwrap();
                assert!(crate::support::poll_until(
                    &mut [libc::pollfd {
                        fd: wake.read_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    }],
                    Some(Instant::now() + Duration::from_secs(2)),
                )
                .unwrap());
            } else {
                tx.send(frame).unwrap();
            }
            None
        }),
    )
    .unwrap();
    wake_tx.send(process.shutdown_wake.clone()).unwrap();
    let receipt = process.request_after_send(json!({"op":"test"}), || {
        let child = process.child.lock().unwrap();
        assert!(crate::support::wait_child_exit(&child, Duration::from_secs(2)).unwrap());
        drop(child);
        process.shutdown();
    });
    assert_eq!(receipt.unwrap()["ok"], true);
    let delivered = rx.try_recv().unwrap();
    assert_eq!(delivered["op"], "delivered");
    assert_eq!(delivered["delivery_id"], "fixture");
    assert_eq!(rx.try_recv().unwrap()["op"], "process_exit");
    assert!(rx.try_recv().is_err(), "Incomplete lines are not frames");
    assert!(!process.alive());
}

#[test]
fn shutdown_after_reap_leaves_descendants_unsignaled_and_interrupts_idle_reader() {
    let root = crate::core::hub::TestDirectory(
        std::env::temp_dir().join(format!("cito-reaped-{}", crate::support::random_uuid_v4())),
    );
    let dir = root.join("sample");
    fs::create_dir_all(&dir).unwrap();
    let script = dir.join("driver.py");
    fs::write(&script,"import subprocess,sys,pathlib\np=subprocess.Popen([sys.executable,'-c','import time;time.sleep(30)'])\npathlib.Path('descendant').write_text(str(p.pid))\n").unwrap();
    let plugin = test_descriptor(
        &dir,
        "sample",
        vec!["python3".into(), script.to_string_lossy().into_owned()],
        json!({}),
    );
    let process = ChannelProcess::spawn(&plugin, Arc::new(|_| None)).unwrap();
    assert!(crate::support::wait_child_exit(
        &process.child.lock().unwrap(),
        Duration::from_secs(2)
    )
    .unwrap());
    let pid = fs::read_to_string(dir.join("descendant"))
        .unwrap()
        .parse::<i32>()
        .unwrap();
    let cleanup = Descendant(pid);
    let exited = crate::support::child_exit_fd(pid as u32).unwrap();
    // NOTE_EXIT (or ESRCH at registration) can precede waitpid(WNOHANG)
    // reporting the final status. Reap the observed exit before testing shutdown.
    process.child.lock().unwrap().wait().unwrap();
    let started = Instant::now();
    process.shutdown();
    assert!(started.elapsed() < Duration::from_millis(200));
    // A post-reap group SIGKILL would kill this still-live descendant.
    assert!(!crate::support::poll_until(
        &mut [libc::pollfd {
            fd: exited.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }],
        Some(Instant::now() + Duration::from_millis(100)),
    )
    .unwrap());
    drop(cleanup);
}
#[test]
fn channel_test_partial_stdin_write_is_unknown_and_replaces_the_worker() {
    let dir = crate::core::hub::TestDirectory(std::env::temp_dir().join(format!(
        "cito-partial-test-{}",
        crate::support::random_uuid_v4()
    )));
    let plugins = dir.join("plugins");
    let plugin = plugins.join("sample");
    fs::create_dir_all(&plugin).unwrap();
    let driver = plugin.join("driver.py");
    fs::write(
        &driver,
        r#"import json, os, pathlib, signal, sys
marker = pathlib.Path('partial-test')
if not marker.exists():
    pipe = sys.stdin.buffer.raw
    assert json.loads(pipe.readline())['op'] == 'configure'
    assert pipe.read(1) == b'{'
    marker.write_text(str(os.getpid()))
    os.close(0)
    signal.pause()
else:
    for line in sys.stdin:
        req = json.loads(line)
        if req['op'] == 'test':
            print(json.dumps(dict(op='rpc_result', req_id=req['req_id'], ok=True, pid=os.getpid())), flush=True)
        elif req['op'] == 'shutdown':
            break
"#,
    )
    .unwrap();
    let fields: Vec<_> = ["a", "b", "c"]
        .into_iter()
        .map(|key| json!({"key":key,"scope":"user","type":"string"}))
        .collect();
    fs::write(
        plugin.join("plugin.json"),
        json!({"id":"sample","kind":"human-channel","scope":"hub","displayName":"Sample",
            "command":["python3",driver],"fields":fields})
        .to_string(),
    )
    .unwrap();
    let hub = crate::core::hub::TestEngine(crate::hub::HubEngine::open(&dir).unwrap());
    hub.pause_worker();
    hub.set_plugin_roots(&[plugins]).unwrap();
    let alice = crate::core::identity::principal("alice");
    let test = |user_config| {
        hub.rpc(
            "human_channels_test",
            &json!({"plugin_id":"sample","user_config":user_config}),
            Some(&alice),
        )
    };
    let field = "x".repeat(64 * 1024);
    let partial = test(json!({"a":field,"b":field,"c":field}));
    let pid: u32 = fs::read_to_string(plugin.join("partial-test"))
        .unwrap()
        .parse()
        .unwrap();
    let partial = partial.unwrap();
    assert_eq!(partial["ok"], false);
    assert_eq!(partial["effect_unknown"], true);
    let replacement = test(json!({})).unwrap();
    assert_eq!(replacement["ok"], true);
    assert_ne!(replacement["pid"], pid);
    assert!(super::super::plugins::peek_plugin_exit(pid).is_err());
}

#[test]
fn retained_stdout_prefix_counts_toward_the_frame_limit() {
    use std::io::Cursor;

    let mut line = vec![b' '; MAX_STDOUT_LINE_BYTES - 1];
    let mut end = Cursor::new(b"\nnext\n");
    assert_eq!(read_stdout_line(&mut end, &mut line).unwrap(), 1);
    assert_eq!(line.len(), MAX_STDOUT_LINE_BYTES);
    assert_eq!(end.position(), 1);

    line.truncate(MAX_STDOUT_LINE_BYTES - 1);
    let mut oversized = Cursor::new(b"    still writing\n");
    assert_eq!(
        read_stdout_line(&mut oversized, &mut line)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(
        oversized.position(),
        2,
        "Read at most one byte beyond the cap"
    );
}

#[test]
fn channel_inventory_uses_manifest_snapshot_until_plugin_roots_reload() {
    let root = crate::core::hub::TestDirectory(std::env::temp_dir().join(format!(
        "cito-channel-metadata-{}",
        crate::support::random_uuid_v4()
    )));
    let plugins = root.join("plugins");
    let dir = plugins.join("sample");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("plugin.json");
    let mut manifest = json!({
        "id":"sample","kind":"human-channel","displayName":"Sample",
        "command":["./driver"],"supportsOutboundOnly":true,
        "serviceActions":{"save":"Save Credentials","change":"Replace Credentials","clear":"Clear Credentials"},
        "pairing":{"privateIdentityField":"destination","privateIdentityLabelPrefix":"Room "},
        "fields":[{"key":"destination","scope":"user","type":"string","placeholder":"Enter a destination"}]
    });
    fs::write(&path, manifest.to_string()).unwrap();
    let hub = crate::hub::HubEngine::open(&root).unwrap();
    hub.set_plugin_roots(std::slice::from_ref(&plugins))
        .unwrap();
    let list = || {
        hub.rpc(
            "human_channels_list",
            &json!({}),
            Some(&json!({"principal_id":"none#alice","owner_user":"alice"})),
        )
        .unwrap()["channels"][0]
            .clone()
    };
    let configure = |user: &str| {
        hub.rpc("human_channels_configure", &json!({"plugin_id":"sample","enabled":false,"user_config":{"destination":"west:office"}}), Some(&crate::core::identity::principal(user)))
    };
    configure("alice").unwrap();
    assert!(configure("bob")
        .unwrap_err()
        .starts_with("DESTINATION_IN_USE:"));
    let channel = list();
    assert_eq!(channel["display_label"], "Room west:office");
    assert_eq!(channel["supports_outbound_only"], true);
    assert_eq!(channel["service_save_label"], "Save Credentials");
    assert_eq!(channel["service_change_label"], "Replace Credentials");
    assert_eq!(channel["service_clear_label"], "Clear Credentials");
    assert_eq!(channel["fields"][0]["placeholder"], "Enter a destination");

    manifest
        .as_object_mut()
        .unwrap()
        .remove("supportsOutboundOnly");
    manifest.as_object_mut().unwrap().remove("serviceActions");
    manifest["fields"][0]["placeholder"] = json!("New destination");
    let replacement = dir.join("plugin.json.next");
    fs::write(&replacement, manifest.to_string()).unwrap();
    fs::rename(replacement, path).unwrap();
    assert_eq!(list(), channel);
    hub.set_plugin_roots(&[plugins]).unwrap();
    let reloaded = list();
    assert_eq!(reloaded["supports_outbound_only"], false);
    assert!(reloaded.get("service_save_label").is_none());
    assert_eq!(reloaded["fields"][0]["placeholder"], "New destination");
    hub.shutdown();
}

#[test]
fn native_and_hub_manifests_share_validation_and_script_entrypoint_rules() {
    let root = std::env::temp_dir().join(format!(
        "cito-manifest-parity-{}",
        crate::support::random_uuid_v4()
    ));
    let roots = vec![(root.clone(), false)];
    let dir = root.join("sample");
    fs::create_dir_all(&dir).unwrap();
    let valid = json!({"id":"sample","kind":"human","displayName":"Sample","command":["./driver"]});
    for (field, invalid) in [
        ("setupGuide", json!("A step")),
        ("setupGuide", json!(["A step", "  "])),
        ("setupGuide", json!([1])),
        ("setupGuideUrl", json!("http://example.com/steps")),
        (
            "setupGuideUrl",
            json!("https://alice:private@example.com/steps"),
        ),
        ("setupGuideUrl", json!("https://@example.com/steps")),
        ("setupGuideUrl", json!("https:example.com")),
        ("setupGuideUrl", json!("https://[invalid")),
        ("inboundModeEnv", json!("9INVALID")),
        ("inboundModeEnv", json!("HAS SPACE")),
        ("fields", json!([{"outboundOnlyPlaceholder":false}])),
        ("pairing", json!({"outboundOnlyHelpText":"  "})),
        ("id", json!("different")),
        ("displayName", json!("x".repeat(65))),
        ("displayName", json!("Bad\n")),
        ("displayName", json!("Bad\u{0085}name")),
    ] {
        let mut manifest = valid.clone();
        manifest[field] = invalid;
        fs::write(dir.join("plugin.json"), manifest.to_string()).unwrap();
        assert!(super::super::plugins::parse_manifest_dir(&dir, false).is_err());
        assert!(discover(&roots, Some(&root)).unwrap().is_empty());
    }
    let mut script = valid.clone();
    for key in ["inboundModeEnv", "setupGuide", "setupGuideUrl"] {
        script[key] = Value::Null;
    }
    script.as_object_mut().unwrap().remove("command");
    fs::write(dir.join("index.js"), "process.exit(0)").unwrap();
    fs::write(dir.join("plugin.json"), script.to_string()).unwrap();
    assert!(super::super::plugins::parse_manifest_dir(&dir, true).is_err());
    let native = super::super::plugins::parse_manifest_dir(&dir, false).unwrap();
    let hub = discover(&roots, Some(&root)).unwrap();
    assert!(discover(&[(root.clone(), true)], Some(&root))
        .unwrap()
        .is_empty());
    assert_eq!(hub[0].command, native.command);
    script["scope"] = json!("user");
    fs::write(dir.join("plugin.json"), script.to_string()).unwrap();
    assert!(discover(&roots, Some(&root)).unwrap().is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn manifest_identity_fields_control_channel_config_in_their_declared_scopes() {
    let root = crate::core::hub::TestDirectory(std::env::temp_dir().join(format!(
        "cito-channel-identity-{}",
        crate::support::random_uuid_v4()
    )));
    let plugins = root.join("plugins");
    let dir = plugins.join("sample");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("plugin.json");
    let valid = json!({
        "id":"sample","kind":"human-channel","displayName":"Sample","command":["./driver"],
        "fields":[{"key":"destination","scope":"user","type":"string"},
                  {"key":"credential","scope":"hub","type":"secret"}],
        "pairing":{"privateIdentityField":"destination","privateIdentityLabelPrefix":"Room "},
        "serviceIdentity":{"field":"credential","separator":":"}
    });
    let hub = crate::core::hub::TestEngine(crate::hub::HubEngine::open(&root).unwrap());
    hub.pause_worker();
    let reload = |manifest: &Value| {
        fs::write(&path, manifest.to_string()).unwrap();
        hub.set_plugin_roots(std::slice::from_ref(&plugins))
            .unwrap();
    };
    let owner = crate::core::identity::principal("alice");
    let configure = |scope: &str, config: Value| {
        let mut request = json!({"plugin_id":"sample","enabled":false});
        request[scope] = config;
        hub.rpc("human_channels_configure", &request, Some(&owner))
    };
    let list = || {
        hub.rpc("human_channels_list", &json!({}), Some(&owner))
            .unwrap()
    };

    reload(&valid);
    configure("user_config", json!({"destination":"west"})).unwrap();
    configure("hub_config", json!({"credential":"account:secret"})).unwrap();
    let before = list();
    assert_eq!(before["channels"][0]["display_label"], "Room west");
    assert_eq!(before["channels"][0]["service_identity"], "account");
    for (scope, config, error) in [
        (
            "user_config",
            json!({"credential":"replacement"}),
            "unknown user field: credential",
        ),
        (
            "hub_config",
            json!({"destination":"east"}),
            "unknown hub field: destination",
        ),
    ] {
        assert!(configure(scope, config).unwrap_err().contains(error));
    }
    assert_eq!(list(), before);

    for (section, field, wrong_scope) in [
        ("pairing", "privateIdentityField", "credential"),
        ("serviceIdentity", "field", "destination"),
    ] {
        for bad in [json!("missing"), json!(wrong_scope), Value::Null] {
            let mut invalid = valid.clone();
            invalid[section][field] = bad;
            reload(&invalid);
            assert!(crate::plugins::parse_manifest_dir(&dir, false)
                .unwrap_err()
                .contains(&format!("{section}.{field}")));
            assert_eq!(list()["channels"], json!([]));
            assert!(configure("user_config", json!({"destination":"east"}))
                .unwrap_err()
                .contains("Unknown human channel plugin"));
        }
    }
    reload(&valid);
    assert_eq!(
        list(),
        before,
        "Rejected descriptors cannot change saved identity"
    );
}

#[test]
fn manifest_relative_commands_agree_with_native_exec_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let root = crate::core::hub::TestDirectory(std::env::temp_dir().join(format!(
        "cito-relative-command-{}",
        crate::support::random_uuid_v4()
    )));
    let plugins = root.join("plugins");
    let dir = plugins.join("sample");
    fs::create_dir_all(dir.join("bin")).unwrap();
    let helper = dir.join("bin/helper");
    fs::write(
        &helper,
        "#!/bin/sh\nread -r request\nprintf '%s\\n' '{\"ok\":true}'\n",
    )
    .unwrap();
    for command in ["bin/helper", "./bin/helper"] {
        fs::write(
            dir.join("plugin.json"),
            json!({
                "id":"sample","kind":"human-channel","displayName":"Sample","command":[command]
            })
            .to_string(),
        )
        .unwrap();
        let descriptors = discover(&[(plugins.clone(), false)], None).unwrap();
        let plugin = &descriptors[0];
        for mode in [0o755, 0o644, 0o650] {
            fs::set_permissions(&helper, fs::Permissions::from_mode(mode)).unwrap();
            let native_exec = Command::new(&helper).output().is_ok();
            assert_eq!(
                plugin.command_is_executable_in(&dir),
                native_exec,
                "{command} with mode {mode:o}"
            );
            let result = crate::plugins::plugin_request(plugin, &json!({}));
            assert_eq!(
                result.is_ok(),
                native_exec,
                "{command} with mode {mode:o}: {result:?}"
            );
            if native_exec {
                assert_eq!(
                    Path::new(
                        crate::plugins::plugin_command(plugin)
                            .unwrap()
                            .get_program()
                    ),
                    helper
                );
                assert_eq!(result.unwrap(), json!({"ok":true}));
            } else {
                assert!(result
                    .unwrap_err()
                    .starts_with("PLUGIN_EXEC_FAILED: sample:"));
                let error = ChannelProcess::spawn(plugin, Arc::new(|_| None))
                    .err()
                    .expect("a non-executable helper must not start a channel");
                assert!(error.starts_with("PLUGIN_EXEC_FAILED: sample:"), "{error}");
            }
        }
    }
}

#[test]
fn user_root_aliases_retire_staged_copies_without_retiring_builtin_roots() {
    let dir = std::env::temp_dir().join(format!(
        "cito-hub-root-alias-{}",
        crate::support::random_uuid_v4()
    ));
    let user = dir.join("state/plugins");
    let alias = dir.join("alias");
    fs::create_dir_all(&user).unwrap();
    std::os::unix::fs::symlink(&user, &alias).unwrap();
    let staged = user.join("telegram");
    let mut manifest: Value =
        serde_json::from_str(include_str!("../../../../plugins/telegram/plugin.json")).unwrap();
    manifest["version"] = json!("0.0.0");
    let write_staged = |value: &Value| {
        fs::create_dir_all(&staged).unwrap();
        fs::write(staged.join("plugin.json"), value.to_string()).unwrap();
    };
    for root in [alias.clone(), user.join("../plugins")] {
        write_staged(&manifest);
        assert!(discover(&[(root, false)], Some(&user)).unwrap().is_empty());
        assert!(!staged.exists());
    }
    write_staged(&manifest);
    let builtin = discover(&[(alias.clone(), true)], Some(&user)).unwrap();
    assert_eq!(builtin.len(), 1);
    assert_eq!(builtin[0].id, "telegram");
    assert!(
        staged.exists(),
        "A builtin fallback is never a user-staged copy"
    );
    for (field, value) in [
        ("command", json!(["./bin/cito-custom"])),
        ("displayName", json!("My channel")),
    ] {
        let mut custom = manifest.clone();
        custom[field] = value.clone();
        write_staged(&custom);
        let found = discover(&[(alias.clone(), false)], Some(&user)).unwrap();
        assert_eq!(found.len(), 1);
        assert!(!found[0].is_builtin);
        let observed = match field {
            "command" => json!(found[0].command),
            _ => json!(found[0].display_name),
        };
        assert_eq!(observed, value);
        assert!(staged.join("plugin.json").is_file());
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn hub_root_subdirectories_have_deterministic_validation_order() {
    let dir = std::env::temp_dir().join(format!(
        "cito-hub-discovery-order-{}",
        crate::support::random_uuid_v4()
    ));
    for name in ["z-invalid", "a-invalid"] {
        fs::create_dir_all(dir.join(name)).unwrap();
        fs::write(dir.join(name).join("plugin.json"), "{malformed").unwrap();
    }
    let valid = dir.join("sample");
    fs::create_dir_all(&valid).unwrap();
    fs::write(
        valid.join("plugin.json"),
        json!({"id":"sample","displayName":"Sample","kind":"human-channel","command":["./driver"]})
            .to_string(),
    )
    .unwrap();
    let found = discover(&[(dir.clone(), false)], None).unwrap();
    assert_eq!(
        found
            .iter()
            .map(|plugin| plugin.id.as_str())
            .collect::<Vec<_>>(),
        ["sample"]
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn packaged_channel_plugin_roots_resolve_and_preserve_override_order() {
    let dir = std::env::temp_dir().join(format!(
        "cito-plugin-roots-{}",
        crate::support::random_uuid_v4()
    ));
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());
    let app = dir.join("Cito.app/Contents");
    std::fs::create_dir_all(app.join("MacOS")).unwrap();
    for (root, id, display) in [
        (
            app.join("Resources/plugins"),
            "bundle-fixture",
            "App bundle",
        ),
        (dir.join("builtin"), "brew-fixture", "Package builtin"),
        (dir.join("extra"), "extra-fixture", "Extra"),
        (dir.join("data/plugins"), "data-fixture", "Data"),
        (
            app.join("Resources/plugins"),
            "override-fixture",
            "App override",
        ),
        (dir.join("builtin"), "override-fixture", "Builtin override"),
        (
            dir.join("data/runtime/plugins"),
            "override-fixture",
            "Runtime override",
        ),
        (dir.join("first"), "override-fixture", "First override"),
        (dir.join("second"), "override-fixture", "Second override"),
        (dir.join("extra"), "override-fixture", "Extra override"),
        (
            dir.join("data/plugins"),
            "override-fixture",
            "Data override",
        ),
    ] {
        let plugin = root.join(id);
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(
            plugin.join("plugin.json"),
            json!({"id":id,"kind":"human-channel","displayName":display,
                "tier":"experimental","command":["./bin/cito-plugin-fixture"]})
            .to_string(),
        )
        .unwrap();
    }
    let detached = dir.join("builtin/brew-fixture");
    fs::write(detached.join("plugin.json"), json!({"id":"brew-fixture","displayName":"Channel","kind":"human-channel","version":crate::plugins::CITO_VERSION,"command":["./driver"]}).to_string()).unwrap();
    fs::write(
        detached.join("driver"),
        "#!/bin/sh\nprintf '%s\\n' '{\"op\":\"ready\"}'\nread -r request\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(detached.join("driver"), fs::Permissions::from_mode(0o755)).unwrap();
    let fallback = dir.join("builtin/telegram");
    fs::create_dir_all(&fallback).unwrap();
    fs::write(fallback.join("plugin.json"), "{malformed").unwrap();
    let user = dir.join("data/plugins/telegram");
    fs::create_dir_all(&user).unwrap();
    fs::write(
        user.join("plugin.json"),
        json!({"id":"telegram","kind":"human","displayName":"User channel","command":["./driver"]})
            .to_string(),
    )
    .unwrap();
    let result = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "core::hub_plugins::tests::packaged_roots_worker",
            "--ignored",
            "--nocapture",
        ])
        .env("CITO_PLUGIN_ROOT_TEST", &dir)
        .env("CITO_BUILTIN_PLUGINS_DIR", dir.join("builtin"))
        .env("CITO_PLUGIN_DIR", dir.join("extra"))
        .env(
            "CITO_PLUGIN_PATH",
            format!(
                "{}:{}",
                dir.join("first").display(),
                dir.join("second").display()
            ),
        )
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{} {}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn runnable_packaged_channel_wins_over_staged_copy_in_native_and_hub() {
    use std::os::unix::fs::PermissionsExt;

    let root = crate::core::hub::TestDirectory(std::env::temp_dir().join(format!(
        "cito-packaged-precedence-{}",
        crate::support::random_uuid_v4()
    )));
    let contents = root.join("Cito.app/Contents");
    let worker = contents.join("MacOS/test-worker");
    fs::create_dir_all(worker.parent().unwrap()).unwrap();
    // Run our own test binary from a package layout, not from Cargo's debug profile.
    fs::copy(std::env::current_exe().unwrap(), &worker).unwrap();
    for (relative, label, version) in [
        (
            "Cito.app/Contents/Resources/plugins",
            "Packaged channel",
            "2.0.0",
        ),
        ("data/runtime/plugins", "Staged channel", "1.0.0"),
    ] {
        let plugin = root.join(relative).join("sample");
        fs::create_dir_all(&plugin).unwrap();
        fs::write(
            plugin.join("plugin.json"),
            json!({
                "id":"sample","kind":"human-channel","scope":"hub","command":["./driver"],
                "displayName":label,"version":version
            })
            .to_string(),
        )
        .unwrap();
        let driver = plugin.join("driver");
        fs::write(&driver, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&driver, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let result = Command::new(worker)
        .args([
            "--exact",
            "core::hub_plugins::tests::packaged_precedence_worker",
            "--ignored",
        ])
        .env_clear()
        .env("HOME", root.as_path())
        .env("CITO_PLUGIN_ROOT_TEST", root.as_path())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{} {}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
#[ignore = "isolated worker invoked from a package layout"]
fn packaged_precedence_worker() {
    let root = PathBuf::from(std::env::var("CITO_PLUGIN_ROOT_TEST").unwrap());
    let data = root.join("data");
    let packaged = root.join("Cito.app/Contents/Resources/plugins");
    let staged = data.join("runtime/plugins");
    let exe = std::env::current_exe().unwrap();
    let roots = crate::plugins::plugin_roots_for_executable(&data, Some(&exe));
    let position = |path: &Path| {
        roots
            .iter()
            .position(|(p, builtin)| *builtin && p == path)
            .unwrap()
    };
    assert!(position(&packaged) < position(&staged));
    for (plugin_root, label) in [(&packaged, "Packaged channel"), (&staged, "Staged channel")] {
        let registry = crate::plugins::load_plugins(&data);
        let sample = registry.find_by_id("sample").unwrap();
        assert_eq!(
            sample.plugin_dir.canonicalize().unwrap(),
            plugin_root.join("sample").canonicalize().unwrap()
        );
        let hub = crate::hub::HubEngine::open_with_channels(&data, "none", false).unwrap();
        let inventory = hub
            .rpc(
                "human_channels_list",
                &json!({}),
                Some(&crate::core::identity::principal("alice")),
            )
            .unwrap();
        hub.shutdown();
        let channel = inventory["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == "sample")
            .unwrap();
        assert_eq!(channel["display_name"], label);
        fs::remove_dir_all(plugin_root).unwrap();
    }
}

#[test]
#[ignore = "isolated environment worker invoked by the packaged roots test"]
fn packaged_roots_worker() {
    let dir = PathBuf::from(std::env::var("CITO_PLUGIN_ROOT_TEST").unwrap());
    let data = dir.join("data");
    let assert_plugin = |plugins: &[PluginDescriptor], id: &str, expected: PathBuf| {
        let plugin = plugins.iter().find(|p| p.id == id).unwrap();
        assert_eq!(
            plugin.plugin_dir.canonicalize().unwrap(),
            expected.canonicalize().unwrap()
        );
    };
    let plugins = discover(
        &super::super::plugins::plugin_roots_for_executable(
            &data,
            std::env::current_exe().ok().as_deref(),
        ),
        Some(&data.join("plugins")),
    )
    .unwrap();
    assert_plugin(&plugins, "brew-fixture", dir.join("builtin/brew-fixture"));
    let detached = plugins.iter().find(|p| p.id == "brew-fixture").unwrap();
    crate::setup::ensure_single_plugin_staged(&data, detached).unwrap();
    assert!(crate::setup::is_staged_plugin_intact(&data, detached));
    let (tx, rx) = mpsc::channel();
    let process = ChannelProcess::spawn(
        detached,
        Arc::new(move |event| {
            let _ = tx.send(event);
            None
        }),
    )
    .unwrap();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(2)).unwrap()["op"],
        "ready"
    );
    process.shutdown();
    assert_plugin(&plugins, "extra-fixture", dir.join("extra/extra-fixture"));
    assert_plugin(&plugins, "data-fixture", data.join("plugins/data-fixture"));

    // The app layout is data only: no copied executable or launched application.
    let exe = dir.join("Cito.app/Contents/MacOS/cito");
    let roots = super::super::plugins::plugin_roots_for_executable(&data, Some(&exe));
    let plugins = discover(&roots, Some(&data.join("plugins"))).unwrap();
    assert_plugin(
        &plugins,
        "bundle-fixture",
        dir.join("Cito.app/Contents/Resources/plugins/bundle-fixture"),
    );
    for relative in [
        "first",
        "second",
        "extra",
        "data/plugins",
        "builtin",
        "Cito.app/Contents/Resources/plugins",
    ] {
        let expected = dir.join(relative).join("override-fixture");
        let plugins = discover(&roots, Some(&data.join("plugins"))).unwrap();
        assert_plugin(&plugins, "override-fixture", expected.clone());
        assert_eq!(
            plugins
                .iter()
                .filter(|p| p.id == "override-fixture")
                .count(),
            1
        );
        fs::remove_dir_all(expected).unwrap();
    }
    assert!(discover(&roots, Some(&data.join("plugins")))
        .unwrap()
        .iter()
        .all(|plugin| plugin.id != "override-fixture"));
    let user = data.join("plugins/telegram");
    assert_plugin(
        &discover(&roots, Some(&data.join("plugins"))).unwrap(),
        "telegram",
        user.clone(),
    );
    let fallback = dir.join("builtin/telegram");
    fs::write(fallback.join("plugin.json"), json!({"id":"telegram","kind":"human-channel","scope":"hub","displayName":"Bundled channel","command":["./driver"]}).to_string()).unwrap();
    for (kind, scope) in [
        (json!("agent"), json!("hub")),
        (json!("human"), json!("user")),
        (json!("human"), json!(true)),
        (json!("human-channel"), Value::Null),
        (json!(true), json!("hub")),
    ] {
        fs::write(user.join("plugin.json"), json!({"id":"telegram","kind":kind,"scope":scope,"displayName":"Unsupported override","command":["./driver"]}).to_string()).unwrap();
        assert_plugin(
            &discover(&roots, Some(&data.join("plugins"))).unwrap(),
            "telegram",
            fallback.clone(),
        );
    }
    fs::remove_dir_all(user).unwrap();
    assert!(
        discover(&roots, Some(&data.join("plugins"))).is_ok(),
        "An unshadowed malformed manifest must not abort other channel discovery"
    );
}
