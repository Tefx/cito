use super::*;
use std::path::PathBuf;

#[test]
fn claude_wake_distinguishes_session_switch_from_transient_socket_failure() {
    for (mode, uds) in [
        ("mismatch", false),
        ("lost_reply", false),
        ("unconfirmed_uds", false),
        ("rejected", false),
        ("DEADLINE_EXPIRED", false),
        ("DEADLINE_EXPIRED", true),
        ("INVALID_REQUEST", true),
        ("DELIVERY_FAILED", true),
        ("lost_reply", true),
    ] {
        let f = Fixture::new(json!({}));
        fs::create_dir_all(f.state.join("sockets")).unwrap();
        let pid = f.pid(spawn_hook_parent(&f, &[]));
        let path = f.state.join(format!("sockets/claude-pid-{pid}.sock"));
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            for op in ["identify", if uds { "deliver_uds" } else { "deliver" }] {
                wait_for_connection(&listener);
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut line = String::new();
                BufReader::new(&mut stream).read_line(&mut line).unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["op"], op);
                if op != "identify" {
                    assert!(request["deadline_ms"].is_u64());
                }
                let reply = if op == "identify" {
                    json!({"ok":true,"session_id":"session-a","uds":uds})
                } else if mode == "lost_reply" {
                    continue;
                } else if mode == "mismatch" {
                    json!({"ok":false,"error":"SESSION_MISMATCH"})
                } else if mode == "unconfirmed_uds" {
                    json!({"ok":true,"via":"uds"})
                } else if mode == "rejected" {
                    json!({"ok":false,"error":"UNAVAILABLE","message":"Try later"})
                } else {
                    json!({"ok":false,"error":mode})
                };
                writeln!(stream, "{reply}").unwrap();
            }
        });
        let mut request = json!({"op":"wake","endpoint_pid":pid,"session_id":"session-a","batch_id":"batch-a","text":"Wake content"});
        let reply = f.plugin(CLAUDE, request.clone());
        server.join().unwrap();
        assert_eq!(reply["ok"], true, "{reply}");
        let outcome = match mode {
            "mismatch" => "session_switched",
            "lost_reply" | "unconfirmed_uds" | "DELIVERY_FAILED" => "unknown",
            _ => "driver_unavailable",
        };
        assert_eq!(reply["outcome"], outcome, "{reply}");
        if outcome == "unknown" {
            assert_eq!(reply["insertion_unknown"], true, "{reply}");
            assert_eq!(reply["queue_written"], true, "{reply}");
            assert_eq!(reply["queue_confirmed"], false, "{reply}");
            // The old bridge is gone. Round-trip its daemon checkpoint into
            // a fresh plugin process, where a dead socket usually permits fallback.
            request["queue_written"] = reply["queue_written"].clone();
            request["queue_confirmed"] = reply["queue_confirmed"].clone();
            assert_eq!(f.plugin(CLAUDE, request), reply);
        } else {
            assert_ne!(reply["queue_written"], true, "{reply}");
        }
        assert!(!f.state.join("claude/wakes/session-a.jsonl").exists());
    }
}

#[test]
fn claude_uncertain_uds_submission_stays_unread_in_the_receiver() {
    use std::io::Read;

    let f = Fixture::new(json!({}));
    configure_claude(&f);
    let provider = f.dir.join("provider.sock");
    let listener = UnixListener::bind(&provider).unwrap();
    let owner = spawn_hook_parent(
        &f,
        &[
            ("CLAUDE_CODE_MESSAGING_SOCKET", provider.to_str().unwrap()),
            ("CLAUDE_CODE_MESSAGING_TOKEN", "test-token"),
        ],
    );
    let sid = "session-a";
    let cwd = fs::canonicalize(&f.dir).unwrap();
    assert_eq!(
        parent_hook(
            &f,
            owner,
            json!({"hook_event_name":"SessionStart","session_id":sid,"cwd":cwd})
        ),
        json!({})
    );
    f.daemon(&[]);
    let registered = f.tool(
        "cito_listen",
        json!({"about":"Review"}),
        json!({"expected_harness":"claude","endpoint_pid":f.pid(owner),"cwd":cwd}),
    );
    assert_eq!(registered["session_id"], sid, "{registered}");
    let sent = f.tool(
        "cito_send",
        json!({"to":registered["listener_id"],"message":"Uncertain submission"}),
        json!({}),
    );
    assert!(sent["signal_id"].is_string(), "{sent}");
    wait_for_connection(&listener);
    let (mut stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut frame = String::new();
    stream.read_to_string(&mut frame).unwrap();
    assert!(frame.contains("Uncertain submission"), "{frame}");
    // Claude's protocol confirms only by EOF. An unexpected reply arrives
    // after submission and cannot license a fallback queue write.
    stream.write_all(b"?").unwrap();
    drop(stream);
    let rows = || {
        f.rows("SELECT state,held_reason,queue_written,queue_confirmed,delivered_at_ms,acknowledged_at_ms FROM local_signals")
    };
    wait(|| {
        rows()
            .first()
            .is_some_and(|row| row["state"] == "STORED_PASSIVE")
    });
    assert_eq!(
        rows(),
        [
            json!({"state":"STORED_PASSIVE","held_reason":"wake_outcome_unknown","queue_written":1,"queue_confirmed":0,"delivered_at_ms":null,"acknowledged_at_ms":null})
        ]
    );
    assert!(!f.state.join("claude/wakes/session-a.jsonl").exists());
}

#[test]
fn claude_uds_wake_reads_fragmented_reply_when_sidecar_closes() {
    let f = Fixture::new(json!({}));
    let pid = f.pid(spawn_hook_parent(&f, &[]));
    fs::create_dir_all(f.state.join("sockets")).unwrap();
    let listener =
        UnixListener::bind(f.state.join(format!("sockets/claude-pid-{pid}.sock"))).unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, request) = bridge_request(&listener);
        assert_eq!(request["op"], "identify");
        stream
            .write_all(b"{\"ok\":true,\"session_id\":\"session-a\",\"uds\":true}\n")
            .unwrap();
        drop(stream);

        let (mut stream, request) = bridge_request(&listener);
        assert_eq!(request["op"], "deliver_uds");
        assert_eq!(request["batch_id"], "batch-a");
        assert!(request["deadline_ms"].is_u64());
        // Force multiple reads even if the kernel coalesces the writes.
        stream.write_all(&[b' '; 8192]).unwrap();
        stream
            .write_all(b"{\"ok\":true,\"delivered\":true,\"via\":\"uds\"}\n")
            .unwrap();
    });
    let reply = f.plugin(CLAUDE, json!({"op":"wake","endpoint_pid":pid,"session_id":"session-a","batch_id":"batch-a","text":"Wake content"}));
    server.join().unwrap();
    assert_eq!(reply["outcome"], "delivered", "{reply}");
    assert!(!f.state.join("claude/wakes/session-a.jsonl").exists());
}

#[test]
fn claude_desktop_wakes_over_uds_without_hook_replay() {
    let _discovery = discovery_serial();
    for args in [
        &["--output-format", "stream-json"][..],
        &["--args-from-env"],
    ] {
        assert_desktop_wakes_over_uds_without_hook_replay(args);
    }
}

fn assert_desktop_wakes_over_uds_without_hook_replay(args: &[&str]) {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;

    let f = Fixture::new(json!({}));
    let app = f.dir.join("claude.mjs");
    fs::write(
        &app,
        r#"import {spawnSync} from 'node:child_process';
import {createInterface} from 'node:readline';
console.log(JSON.stringify({ready:true,tty:!!process.stdin.isTTY}));
for await (const input of createInterface({input:process.stdin})) {
  const result=spawnSync(process.env.TEST_HOOK,[],{input,encoding:'utf8'});
  console.log(JSON.stringify({hook:JSON.parse(result.stdout),err:result.stderr}));
}
"#,
    )
    .unwrap();
    let messaging = f.dir.join("messaging.sock");
    let listener = UnixListener::bind(&messaging).unwrap();
    let token = "test-only-messaging-secret";
    let sid = "desktop-session";
    let cwd = f.dir.to_str().unwrap();
    let command: Vec<_> = std::iter::once(app.to_str().unwrap())
        .chain(args.iter().copied())
        .collect();
    let owner = f.spawn(
        "node",
        &command,
        &[
            ("TEST_HOOK", HOOK),
            ("CLAUDE_CODE_ENTRYPOINT", "claude-desktop"),
            ("CLAUDE_CODE_MESSAGING_SOCKET", messaging.to_str().unwrap()),
            ("CLAUDE_CODE_MESSAGING_TOKEN", token),
        ],
    );
    let pid = f.pid(owner);
    let hook = |event| {
        let before = f.frames(owner).len();
        f.send(
            owner,
            json!({"hook_event_name":event,"session_id":sid,"cwd":cwd}),
        );
        wait(|| f.frames(owner).len() > before);
        let result = &f.frames(owner)[before];
        assert_eq!(result["err"], "");
        result["hook"].clone()
    };
    wait(|| !f.frames(owner).is_empty());
    assert_eq!(f.frames(owner)[0]["tty"], false);
    assert_eq!(hook("SessionStart"), json!({}));
    let binding = f.state.join(format!("claude/endpoints/{pid}.json"));
    assert_eq!(
        fs::metadata(&binding)
            .unwrap_or_else(|err| panic!("SessionStart did not register {args:?}: {err}"))
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert!(read_json(&binding)["messaging_token"] == token);

    let verify = || {
        let sessions = f.plugin(CLAUDE, json!({"op":"discover_sessions"}));
        let rows = sessions["sessions"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{sessions}");
        assert_eq!(rows[0]["endpoint_pid"], pid);
        assert_eq!(rows[0]["session_id"], sid);
        let caller = f.plugin(
            CLAUDE,
            json!({"op":"resolve_caller","endpoint_pid":pid,"cwd":cwd,"require_open":true}),
        );
        assert_eq!(caller["caller"]["session_id"], sid, "{caller}");
        for public in [sessions, caller] {
            assert!(!public.to_string().contains("messaging_token"));
            assert!(!public.to_string().contains(token));
        }
        let status = f.plugin(
            CLAUDE,
            json!({"op":"probe","endpoint_pid":pid,"session_id":sid,"cwd":cwd}),
        );
        assert_eq!(status["status"], "alive", "{status}");
    };
    verify(); // Hook-bound discovery works before MCP starts.

    let sidecar = f.spawn(CLAUDE, &[], &[]);
    let mut env = json!(f.env);
    env["CLAUDE_CODE_ENTRYPOINT"] = json!("claude-desktop");
    env["CLAUDE_CODE_MESSAGING_SOCKET"] = json!(messaging);
    env["CLAUDE_CODE_MESSAGING_TOKEN"] = json!(token);
    f.send(
        sidecar,
        json!({"op":"stdio_sidecar","state_dir":f.state,"env":env,"endpoint_pid":pid,"cwd":cwd}),
    );
    wait(|| {
        assert!(!f.exited(sidecar), "{}", f.output(sidecar, true));
        f.frames_for(sidecar, "ready").next().is_some()
    });
    verify(); // The sidecar and hook record describe one endpoint.

    let queue = f.state.join("claude/wakes").join(format!("{sid}.jsonl"));
    let wake = |batch: &str, content: &str| {
        f.plugin(CLAUDE, json!({"op":"wake","endpoint_pid":pid,"session_id":sid,"cwd":cwd,"batch_id":batch,"text":content}))
    };
    // A live sidecar must report its provider socket rejection as a no-effect outcome.
    let parked_socket = f.dir.join("parked.sock");
    fs::rename(&messaging, &parked_socket).unwrap();
    fs::write(&messaging, "not a socket").unwrap();
    let rejected = wake("socket-type", "Not written");
    assert_eq!(rejected["outcome"], "driver_unavailable", "{rejected}");
    assert_ne!(rejected["queue_written"], true, "{rejected}");
    assert!(!f
        .state
        .join("claude/uds-receipts")
        .join(format!("{sid}.json"))
        .exists());
    assert!(!queue.exists());
    fs::remove_file(&messaging).unwrap();
    fs::rename(parked_socket, &messaging).unwrap();
    let server = |content: &'static str, clean: bool| {
        let listener = listener.try_clone().unwrap();
        std::thread::spawn(move || {
            wait_for_connection(&listener);
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut frame = String::new();
            stream.read_to_string(&mut frame).unwrap(); // Observe client's write half-close.
            assert!(frame.ends_with('\n'));
            let rows: Vec<Value> = frame
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(rows.len(), 2);
            assert!(rows[0] == json!({"type":"auth","token":token}));
            assert_eq!(
                rows[1],
                json!({"type":"user","session_id":sid,"message":{"role":"user","content":content}})
            );
            if !clean {
                stream.write_all(b"unexpected response").unwrap();
            }
            stream.shutdown(std::net::Shutdown::Write).unwrap();
        })
    };
    let receive = server("Hello\nfrom the sidecar", true);
    let reply = wake("sidecar-batch", "Hello\nfrom the sidecar");
    receive.join().unwrap();
    assert_eq!(reply["outcome"], "delivered", "{reply}");
    assert_eq!(hook("Stop"), json!({}), "Sidecar delivery must not replay");
    assert!(!f
        .output(sidecar, false)
        .contains("notifications/claude/channel"));
    assert!(!f.output(sidecar, true).contains(token));
    assert!(!queue.exists());

    let queued = f.plugin(
        CLAUDE,
        json!({"op":"wake","session_id":sid,"batch_id":"hook-batch","text":"Hello from the hook"}),
    );
    assert_eq!(queued["outcome"], "delivered_unconfirmed", "{queued}");
    assert_eq!(hook("Stop")["reason"], "Hello from the hook");
    assert_eq!(hook("Stop"), json!({}));
    // A standalone hook wake leaves one output-delivered marker.
    let row: Value = serde_json::from_str(&fs::read_to_string(&queue).unwrap()).unwrap();
    assert_eq!(row["output_delivered"], true);
    fs::remove_file(&queue).unwrap();

    let bridge_path = f.state.join(format!("sockets/claude-pid-{pid}.sock"));
    f.signal(sidecar, libc::SIGKILL);
    wait(|| f.exited(sidecar));
    assert!(
        bridge_path.exists(),
        "SIGKILL must leave the socket inode behind"
    );
    assert_eq!(
        wake("sidecar-batch", "must not be posted twice")["outcome"],
        "delivered"
    );
    let receive = server("Direct message", true);
    assert_eq!(
        wake("direct-batch", "Direct message")["outcome"],
        "delivered"
    );
    receive.join().unwrap();
    fs::remove_file(&bridge_path).unwrap();
    let bridge = UnixListener::bind(&bridge_path).unwrap();
    let dead_after_identify = std::thread::spawn(move || {
        let (mut stream, frame) = bridge_request(&bridge);
        assert_eq!(frame["op"], "identify");
        drop(bridge); // Leave a stale inode and refuse deliver_uds before publishing identify.
        writeln!(stream, "{}", json!({"ok":true,"session_id":sid,"uds":true})).unwrap();
    });
    let receive = server("Direct after identify", true);
    let reply = wake("dead-after-identify", "Direct after identify");
    dead_after_identify.join().unwrap();
    assert_eq!(reply["outcome"], "delivered", "{reply}");
    receive.join().unwrap();
    assert!(bridge_path.exists());
    assert_eq!(
        wake("dead-after-identify", "Do not replay")["outcome"],
        "delivered"
    );
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    listener.set_nonblocking(false).unwrap();
    assert!(!queue.exists());

    // A live connection that never answers identify does not license fallback.
    fs::remove_file(&bridge_path).unwrap();
    let bridge = UnixListener::bind(&bridge_path).unwrap();
    let (done, hold) = std::sync::mpsc::channel();
    let unresponsive = std::thread::spawn(move || {
        let (_connection, frame) = bridge_request(&bridge);
        assert_eq!(frame["op"], "identify");
        hold.recv_timeout(Duration::from_secs(8)).unwrap();
    });
    let reply = wake("timed-out", "Must not fall back");
    done.send(()).unwrap();
    unresponsive.join().unwrap();
    assert_eq!(reply["outcome"], "driver_unavailable", "{reply}");
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    listener.set_nonblocking(false).unwrap();
    assert!(!queue.exists());

    // ENOTSOCK (or connection refusal, depending on the OS) is also definitive.
    fs::remove_file(&bridge_path).unwrap();
    fs::write(&bridge_path, "not a socket").unwrap();
    let receive = server("Unconfirmed message", false);
    let uncertain = wake("unknown-batch", "Unconfirmed message");
    assert_eq!(uncertain["outcome"], "unknown");
    assert_eq!(uncertain["insertion_unknown"], true);
    receive.join().unwrap();
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    drop(listener); // The socket inode remains, but connect now returns ConnectionRefused.
    assert_eq!(
        wake("direct-batch", "still not reposted")["outcome"],
        "delivered"
    );
    assert_eq!(wake("unknown-batch", "must not fall back"), uncertain);
    assert!(!queue.exists());
    assert_eq!(hook("Stop"), json!({}));
    assert_eq!(
        wake("fallback-batch", "Legacy after refusal")["outcome"],
        "delivered_unconfirmed"
    );
    assert_eq!(hook("Stop")["reason"], "Legacy after refusal");
}

#[test]
fn noninteractive_claude_children_neither_publish_nor_consume_sessions() {
    use std::io::ErrorKind;

    let _discovery = discovery_serial();
    for args in [
        &["-p", "--output-format", "stream-json"][..],
        &["--bare"][..],
        &["--output-format", "stream-json"][..],
        &["--output-format=stream-json"][..],
        &["--args-from-env"][..],
        &["--args-from-env=CLAUDE_ARGS"][..],
    ] {
        let f = Fixture::new(json!({}));
        let prepared = spawn_hook_parent(&f, &[]);
        f.stop(prepared);
        let app = f.dir.join("claude.mjs");
        let mut command = vec![app.to_str().unwrap()];
        command.extend_from_slice(args);
        // Give every process a TTY so only the flags/provenance exclude it.
        let owner = spawn_interactive(&f, "node", &command, &[("TEST_HOOK", HOOK)]);
        wait(|| f.output(owner, false).contains("ready"));
        let pid = f.pid(owner);
        assert!(cito_native::support::process_has_tty(pid));
        let sid = "noninteractive-session";
        let binding = f.state.join(format!("claude/endpoints/{pid}.json"));
        let queue = f.state.join(format!("claude/wakes/{sid}.jsonl"));
        let queued = f.plugin(
            CLAUDE,
            json!({"op":"wake","session_id":sid,"batch_id":"existing","text":"Do not drain"}),
        );
        assert_eq!(queued["outcome"], "delivered_unconfirmed", "{queued}");
        let before = fs::read(&queue).unwrap();
        let input = json!({"hook_event_name":"UserPromptSubmit","session_id":sid,"cwd":"/repo"});
        let hook = hook_from_parent(&f, owner, input.clone(), "direct");
        assert_eq!(hook["err"], "", "{args:?}");
        assert_eq!(hook["out"], "{}\n", "{args:?}");
        assert!(!binding.exists(), "{args:?}");
        if args == ["--args-from-env"] {
            let debug_owner = spawn_interactive(
                &f,
                "node",
                &command,
                &[("TEST_HOOK", HOOK), ("CITO_DEBUG", "1")],
            );
            wait(|| f.output(debug_owner, false).contains("ready"));
            let debug_pid = f.pid(debug_owner);
            let hook = hook_from_parent(&f, debug_owner, input, "direct");
            let reason = "hosted argv without claude-desktop provenance";
            assert_eq!(hook["out"], "{}\n");
            assert_eq!(
                hook["err"],
                format!(
                    "cito-claude-hook: skipped pid={debug_pid} event=UserPromptSubmit: {reason}\n"
                )
            );
            assert!(!f
                .state
                .join(format!("claude/endpoints/{debug_pid}.json"))
                .exists());
            f.stop(debug_owner);

            let request = json!({"op":"stdio_sidecar","state_dir":f.state,"endpoint_pid":pid,"env":{"CITO_DEBUG":"1"}});
            let (ok, out, err) = f.command(CLAUDE, &[], &format!("{request}\n"));
            assert!(ok, "{err}");
            assert!(out.is_empty(), "{out}");
            assert_eq!(
                err,
                format!("cito-plugin-claude: skipped sidecar pid={pid}: {reason}\n")
            );
            assert!(!binding.exists());
            assert!(!f
                .state
                .join(format!("sockets/claude-pid-{pid}.sock"))
                .exists());
        }
        assert!(!f.state.join("claude/aliases").exists());
        assert_eq!(fs::read(&queue).unwrap(), before);
        fs::remove_file(&queue).unwrap();
        let discover = || f.plugin(CLAUDE, json!({"op":"discover_sessions"}));
        assert_eq!(discover()["sessions"], json!([]), "{args:?}");

        // An identity-matched record that predates this admission rule must not
        // revive the endpoint, even with a usable messaging socket and token.
        let messaging = f.dir.join("messaging.sock");
        let direct = UnixListener::bind(&messaging).unwrap();
        direct.set_nonblocking(true).unwrap();
        let identity = cito_native::support::process_identity(pid).unwrap();
        fs::create_dir_all(binding.parent().unwrap()).unwrap();
        fs::write(&binding,json!({"session_id":sid,"cwd":"/repo","source":"hook","start":identity["started_at"],"process_identity":identity,"messaging_socket":messaging,"messaging_token":"test-only-token"}).to_string()).unwrap();
        assert_eq!(discover()["sessions"], json!([]), "{args:?}");
        for (op, require_open, code) in [
            ("resolve_caller", false, "BINDING_REQUIRED"),
            ("verify", true, "SESSION_NOT_OPEN"),
        ] {
            let reply = f.plugin(CLAUDE, json!({"op":op,"require_open":require_open,"endpoint_pid":pid,"explicit_session_id":sid,"cwd":"/repo"}));
            assert_eq!(reply["error_code"], code, "{args:?}: {reply}");
        }
        let probe = f.plugin(
            CLAUDE,
            json!({"op":"probe","endpoint_pid":pid,"session_id":sid,"cwd":"/repo"}),
        );
        assert_eq!(probe["status"], "closed_definitive", "{args:?}: {probe}");
        let wake = || {
            f.plugin(CLAUDE, json!({"op":"wake","endpoint_pid":pid,"session_id":sid,"batch_id":"new","text":"Do not deliver"}))
        };
        assert_eq!(wake()["outcome"], "driver_unavailable", "{args:?}");
        assert_eq!(direct.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
        assert!(!queue.exists());

        let bridge_path = f.state.join(format!("sockets/claude-pid-{pid}.sock"));
        fs::create_dir_all(bridge_path.parent().unwrap()).unwrap();
        let sidecar = UnixListener::bind(&bridge_path).unwrap();
        sidecar.set_nonblocking(true).unwrap();
        assert_eq!(wake()["outcome"], "driver_unavailable", "{args:?}");
        assert_eq!(sidecar.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
        assert!(!queue.exists());
    }
}

#[test]
fn claude_desktop_native_files_require_setup_and_interactive_provenance() {
    let f = Fixture::new(json!({}));
    let app = f.dir.join("claude.mjs");
    fs::write(&app, "console.log('ready');process.stdin.resume();").unwrap();
    let sessions = f.home.join(".claude/sessions");
    fs::create_dir_all(&sessions).unwrap();
    let processes = [
        (
            &["--output-format", "stream-json"][..],
            "claude-desktop",
            false,
            true,
            true,
        ),
        (
            &["--output-format=stream-json"][..],
            "claude-desktop",
            false,
            true,
            true,
        ),
        (
            &["--args-from-env"][..],
            "claude-desktop",
            false,
            true,
            true,
        ),
        (
            &["--args-from-env=CLAUDE_ARGS"][..],
            "claude-desktop",
            false,
            true,
            true,
        ),
        (&[][..], "claude-desktop", false, true, true),
        (
            &["--args-from-env"][..],
            "claude-desktop",
            true,
            true,
            false,
        ),
        (
            &["--args-from-env"][..],
            "claude-desktop",
            false,
            false,
            false,
        ),
        (
            &["--args-from-env=CLAUDE_ARGS"][..],
            "cli",
            false,
            true,
            false,
        ),
        (
            &["-p", "--args-from-env"][..],
            "claude-desktop",
            false,
            true,
            false,
        ),
        (
            &["--bare", "--args-from-env"][..],
            "claude-desktop",
            false,
            true,
            false,
        ),
    ];
    let mut expected = Vec::new();
    for (i, (args, entrypoint, spare, pid_matches, admitted)) in processes.into_iter().enumerate() {
        let command: Vec<_> = std::iter::once(app.to_str().unwrap())
            .chain(args.iter().copied())
            .collect();
        let owner = f.spawn("node", &command, &[]);
        wait(|| f.output(owner, false).contains("ready"));
        let pid = f.pid(owner);
        assert!(!cito_native::support::process_has_tty(pid));
        let sid = format!("session-{i}");
        fs::write(sessions.join(format!("{pid}.json")), json!({"pid":if pid_matches {pid} else {1},"sessionId":sid,"cwd":f.dir,"entrypoint":entrypoint,"spare":spare}).to_string()).unwrap();
        if admitted {
            expected.push((pid, sid, args));
        }
    }
    let discover = || f.plugin(CLAUDE, json!({"op":"discover_sessions"}));
    assert_eq!(discover()["sessions"], json!([]));
    assert_eq!(f.plugin(CLAUDE, json!({"op":"setup_apply"}))["ok"], true);
    assert_eq!(
        f.plugin(CLAUDE, json!({"op":"setup_inspect"}))["configured"],
        true
    );
    let result = discover();
    let rows = result["sessions"].as_array().unwrap();
    for (pid, sid, args) in &expected {
        let row = rows
            .iter()
            .find(|row| row["endpoint_pid"] == *pid)
            .unwrap_or_else(|| panic!("Missing desktop session for {args:?}: {result}"));
        assert_eq!(row["session_id"], *sid);
        assert!(row["process_identity"].is_object());
    }
    assert_eq!(rows.len(), expected.len(), "{result}");
}

#[test]
fn claude_claimed_bg_spares_use_their_own_sessions_and_require_the_exact_wrapper() {
    let _discovery = discovery_serial();
    for (ancestor, leaf, claim, tty, reason) in [
        ("claude", "bg-spare", "valid", true, None),
        ("host", "bg-spare", "valid", true, None),
        (
            "claude",
            "bg-spare",
            "missing",
            true,
            Some("unclaimed Claude bg-spare process"),
        ),
        (
            "claude",
            "bg-spare",
            "spare",
            true,
            Some("unclaimed spare Claude process"),
        ),
        (
            "claude",
            "bg-spare",
            "no-job",
            true,
            Some("unclaimed Claude bg-spare process"),
        ),
        (
            "claude",
            "bg-spare",
            "valid",
            false,
            Some("no TTY and no claude-desktop provenance"),
        ),
        (
            "pi",
            "bg-spare",
            "valid",
            true,
            Some("descendant of an active agent harness"),
        ),
        (
            "claude",
            "ordinary",
            "missing",
            true,
            Some("descendant of an active agent harness"),
        ),
    ] {
        let f = Fixture::new(json!({}));
        let prepared = spawn_hook_parent(&f, &[]);
        f.stop(prepared);
        let cwd = fs::canonicalize(&f.dir).unwrap();
        let wrappers = f.dir.join("wrappers");
        fs::create_dir_all(&wrappers).unwrap();
        let script = r#"import {spawn} from 'node:child_process';
const [next, ...rest] = JSON.parse(process.env.TEST_STAGES);
const child = spawn(process.execPath, [next.file, ...next.args], {
  env: {...process.env, TEST_STAGES: JSON.stringify(rest)},
  stdio: [next.tty === false ? 'ignore' : 'inherit', 'inherit', 'inherit']
});
console.log(JSON.stringify({role:next.role,pid:child.pid}));
child.on('exit', code => process.exit(code ?? 1));
"#;
        let wrapper = wrappers.join("claude.mjs");
        fs::write(&wrapper, script).unwrap();
        let root = wrappers.join(format!("{ancestor}.mjs"));
        fs::write(&root, script).unwrap();
        let args = match (ancestor, leaf) {
            ("host", "bg-spare") => json!(["--bg-spare=fixture.claim.sock"]),
            (_, "bg-spare") => json!(["bg-spare", "--bg-spare", "fixture.claim.sock"]),
            _ => json!([]),
        };
        let endpoint =
            json!({"file":f.dir.join("claude.mjs"),"args":args,"role":"endpoint","tty":tty});
        let mut stages = vec![
            json!({"file":wrapper,"args":["daemon","run"],"role":"daemon"}),
            json!({"file":wrapper,"args":["bg-pty-host"],"role":"host"}),
            endpoint.clone(),
        ];
        if ancestor == "pi" {
            stages.insert(0, json!({"file":wrapper,"args":[],"role":"origin"}));
        }
        if leaf == "ordinary" {
            stages = vec![endpoint];
        }
        let tree = spawn_interactive(
            &f,
            "node",
            &[root.to_str().unwrap()],
            &[
                ("TEST_STAGES", &json!(stages).to_string()),
                ("TEST_HOOK", HOOK),
                ("CITO_DEBUG", "1"),
                ("CLAUDE_CODE_ENTRYPOINT", "cli"),
            ],
        );
        wait(|| f.output(tree, false).contains("ready"));
        let role_pid = |role| {
            f.frames(tree)
                .into_iter()
                .find(|frame| frame["role"] == role)
                .unwrap()["pid"]
                .as_u64()
                .unwrap() as u32
        };
        let pid = role_pid("endpoint");
        assert_eq!(cito_native::support::process_has_tty(pid), tty);
        if ancestor == "pi" {
            assert_eq!(
                cito_native::support::agent_harness(
                    &cito_native::support::process_command(f.pid(tree)).unwrap()
                ),
                Some("pi")
            );
        }
        if leaf == "bg-spare" {
            assert_eq!(
                cito_native::support::process_parent(pid),
                Some(role_pid("host"))
            );
            assert_eq!(
                cito_native::support::process_parent(role_pid("host")),
                Some(role_pid("daemon"))
            );
            assert_eq!(
                cito_native::support::process_parent(role_pid("daemon")),
                Some(if ancestor == "pi" {
                    role_pid("origin")
                } else {
                    f.pid(tree)
                })
            );
        }
        let sid = "a0617c97-1111-4111-8111-111111111111";
        if claim != "missing" {
            let dir = f.home.join(".claude/sessions");
            fs::create_dir_all(&dir).unwrap();
            let mut row = json!({"pid":pid,"sessionId":sid,"cwd":cwd,"entrypoint":"cli","kind":"bg","spare":claim=="spare"});
            if claim != "no-job" {
                row["jobId"] = json!("a0617c97");
            }
            fs::write(dir.join(format!("{pid}.json")), row.to_string()).unwrap();
        }
        let sidecar_request = |p| {
            let mut env = f.env.clone();
            env.insert("CITO_DEBUG".into(), "1".into());
            env.insert("CLAUDE_CODE_ENTRYPOINT".into(), "cli".into());
            env.insert(
                "CLAUDE_SESSION_ID".into(),
                "11111111-1111-4111-8111-111111111111".into(),
            );
            json!({"op":"stdio_sidecar","state_dir":f.state,"env":env,"endpoint_pid":p,"cwd":cwd})
        };
        let rejected = |p, reason| {
            let (ok, out, err) = f.command(CLAUDE, &[], &format!("{}\n", sidecar_request(p)));
            assert!(ok, "{err}");
            assert!(out.is_empty(), "{out}");
            assert_eq!(
                err,
                format!("cito-plugin-claude: skipped sidecar pid={p}: {reason}\n")
            );
            assert!(!f
                .state
                .join(format!("sockets/claude-pid-{p}.sock"))
                .exists());
        };
        if leaf == "bg-spare" {
            for internal in ["daemon", "host"] {
                rejected(role_pid(internal), "internal Claude daemon/host process");
            }
        }
        if let Some(reason) = reason {
            rejected(pid, reason);
            continue;
        }
        let discover = || f.plugin(CLAUDE, json!({"op":"discover_sessions"}));
        let unconfigured = discover();
        assert_eq!(unconfigured["sessions"], json!([]), "{unconfigured}");
        assert_eq!(f.plugin(CLAUDE, json!({"op":"setup_apply"}))["ok"], true);
        let assert_discovered = || {
            let found = discover();
            assert_eq!(found["sessions"].as_array().unwrap().len(), 1, "{found}");
            assert_eq!(found["sessions"][0]["session_id"], sid, "{found}");
            assert_eq!(found["sessions"][0]["endpoint_pid"], pid, "{found}");
        };
        assert_discovered();
        let sidecar = f.spawn(CLAUDE, &[], &[]);
        f.send(sidecar, sidecar_request(pid));
        wait(|| {
            assert!(!f.exited(sidecar), "{}", f.output(sidecar, true));
            f.frames_for(sidecar, "ready").next().is_some()
        });
        let bridge = f.state.join(format!("sockets/claude-pid-{pid}.sock"));
        assert_eq!(socket(&bridge, json!({"op":"identify"}))["session_id"], sid);
        let hook = |event| {
            let result = f.state.join(format!("hook-result-{pid}"));
            let _ = fs::remove_file(&result);
            cito_native::support::atomic_write(&f.state.join(format!("hook-request-{pid}")), json!({"mode":"direct","input":{"hook_event_name":event,"session_id":sid,"cwd":cwd}}).to_string().as_bytes()).unwrap();
            wait(|| result.exists());
            let result = read_json(result);
            assert_eq!(result["err"], "", "{result}");
            result["out"].as_str().unwrap().to_owned()
        };
        assert_eq!(hook("SessionStart"), "{}\n");
        assert_discovered();
        let caller = f.plugin(
            CLAUDE,
            json!({"op":"resolve_caller","require_open":true,"endpoint_pid":pid,"cwd":cwd}),
        );
        assert_eq!(caller["caller"]["session_id"], sid, "{caller}");
        let probe = f.plugin(
            CLAUDE,
            json!({"op":"probe","endpoint_pid":pid,"session_id":sid,"cwd":cwd}),
        );
        assert_eq!(probe["status"], "alive", "{probe}");
        let wake = f.plugin(CLAUDE, json!({"op":"wake","endpoint_pid":pid,"session_id":sid,"batch_id":"bg","text":"Wake the claimed job","wake":false}));
        assert_eq!(wake["outcome"], "delivered_unconfirmed", "{wake}");
        assert!(hook("UserPromptSubmit").contains("Wake the claimed job"));
    }
}

#[test]
fn claude_desktop_fresh_session_kind_vetoes_environment_provenance() {
    let mut f = Fixture::new(json!({}));
    f.env
        .insert("CLAUDE_CODE_ENTRYPOINT".into(), "claude-desktop".into());
    f.env.insert("CITO_DEBUG".into(), "1".into());
    let prepared = spawn_hook_parent(&f, &[]);
    f.stop(prepared);
    let app = f.dir.join("claude.mjs");
    let owner = f.spawn(
        "node",
        &[app.to_str().unwrap(), "--args-from-env"],
        &[("TEST_HOOK", HOOK)],
    );
    wait(|| f.output(owner, false).contains("ready"));
    let pid = f.pid(owner);
    let cwd = fs::canonicalize(&f.dir).unwrap();
    let sid = "desktop-session";
    let sessions = f.home.join(".claude/sessions");
    fs::create_dir_all(&sessions).unwrap();
    let row = json!({"pid":pid,"sessionId":sid,"cwd":cwd,"entrypoint":"claude-desktop"});
    let hook = || {
        hook_from_parent(
            &f,
            owner,
            json!({"hook_event_name":"SessionStart","session_id":sid,"cwd":cwd}),
            "direct",
        )
    };
    for (field, value, rejection) in [
        ("kind", json!("interactive"), None),
        ("unused", Value::Null, None),
        (
            "kind",
            json!("subagent"),
            Some("hosted argv without claude-desktop provenance"),
        ),
        (
            "kind",
            json!("bg"),
            Some("hosted argv without claude-desktop provenance"),
        ),
        (
            "kind",
            json!("print"),
            Some("hosted argv without claude-desktop provenance"),
        ),
        (
            "entrypoint",
            json!("cli"),
            Some("hosted argv without claude-desktop provenance"),
        ),
        ("spare", json!(true), Some("unclaimed spare Claude process")),
        (
            "parkedJobId",
            json!("a0617c97"),
            Some("session is parked (parkedJobId)"),
        ),
    ] {
        let mut row = row.clone();
        row[field] = value;
        fs::write(sessions.join(format!("{pid}.json")), row.to_string()).unwrap();
        let result = hook();
        let expected = rejection.map_or_else(String::new, |reason| {
            format!("cito-claude-hook: skipped pid={pid} event=SessionStart: {reason}\n")
        });
        assert_eq!(result["err"], expected, "{row}: {result}");
        assert_eq!(result["out"], "{}\n", "{result}");
        let discovered = f.plugin(CLAUDE, json!({"op":"discover_sessions"}));
        assert_eq!(
            discovered["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|session| session["endpoint_pid"] == pid),
            rejection.is_none(),
            "{row}: {discovered}"
        );
    }
}

#[test]
fn claude_parked_live_endpoint_does_not_deliver_and_restores_after_unpark() {
    use std::io::Read;

    let _discovery = discovery_serial();
    let f = Fixture::new(json!({"hubs":{"local":{"url":"local://","autoListen":true}}}));
    configure_claude(&f);
    let cwd = fs::canonicalize(&f.dir).unwrap();
    let native_socket = f.dir.join("claude.sock");
    let native = UnixListener::bind(&native_socket).unwrap();
    native.set_nonblocking(true).unwrap();
    let owner = spawn_hook_parent(
        &f,
        &[
            ("CITO_DEBUG", "1"),
            ("CLAUDE_CODE_ENTRYPOINT", "cli"),
            (
                "CLAUDE_CODE_MESSAGING_SOCKET",
                native_socket.to_str().unwrap(),
            ),
            ("CLAUDE_CODE_MESSAGING_TOKEN", "fixture-token"),
        ],
    );
    let pid = f.pid(owner);
    let sid = "11111111-1111-4111-8111-111111111111";
    let sessions = f.home.join(".claude/sessions");
    fs::create_dir_all(&sessions).unwrap();
    let path = sessions.join(format!("{pid}.json"));
    let row = json!({"pid":pid,"sessionId":sid,"cwd":cwd,"kind":"interactive","entrypoint":"cli","messagingSocketPath":native_socket});
    let publish = |row: &Value| {
        cito_native::support::atomic_write(&path, row.to_string().as_bytes()).unwrap()
    };
    publish(&row);
    let hook = |event| {
        hook_from_parent(
            &f,
            owner,
            json!({"hook_event_name":event,"session_id":sid,"cwd":cwd}),
            "direct",
        )
    };
    assert_eq!(hook("SessionStart")["err"], "");
    let (_, bridge) = cli_sidecar(&f, owner, &cwd);
    f.daemon(&[]);
    let meta = json!({"expected_harness":"claude","endpoint_pid":pid,"cwd":cwd});
    let registered = f.tool(
        "cito_listen",
        json!({"about":"Parking lifecycle"}),
        meta.clone(),
    );
    let discover = || f.plugin(CLAUDE, json!({"op":"discover_sessions"}));
    let probe = || {
        f.plugin(
            CLAUDE,
            json!({"op":"probe","endpoint_pid":pid,"session_id":sid,"cwd":cwd}),
        )
    };
    assert_eq!(discover()["sessions"][0]["session_id"], sid);
    assert_eq!(probe()["status"], "alive");

    let mut parked = row.clone();
    parked["parkedJobId"] = json!("a0617c97");
    publish(&parked);
    assert!(!f.exited(owner));
    assert!(cito_native::support::process_has_tty(pid));
    assert_eq!(discover()["sessions"], json!([]));
    assert_eq!(probe()["status"], "closed_definitive");
    assert_eq!(
        socket(&bridge, json!({"op":"identify"}))["error"],
        "SESSION_NOT_OPEN"
    );
    assert_eq!(
        socket(
            &bridge,
            json!({"op":"deliver_uds","session_id":sid,"batch_id":"racing-wake","content":"Do not deliver","deadline_ms":cito_native::support::now_ms()+5000})
        )["error"],
        "SESSION_NOT_OPEN"
    );
    let caller = f.plugin(
        CLAUDE,
        json!({"op":"resolve_caller","require_open":true,"endpoint_pid":pid,"cwd":cwd}),
    );
    assert_eq!(caller["error_code"], "SESSION_NOT_OPEN", "{caller}");
    let skipped = hook("UserPromptSubmit");
    assert_eq!(skipped["out"], "{}\n");
    assert_eq!(skipped["err"], format!("cito-claude-hook: skipped pid={pid} event=UserPromptSubmit: session is parked (parkedJobId)\n"));
    let wake = f.plugin(CLAUDE, json!({"op":"wake","endpoint_pid":pid,"session_id":sid,"batch_id":"parked","text":"Do not deliver"}));
    assert_eq!(wake["outcome"], "session_switched", "{wake}");
    assert_eq!(
        native.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(!f
        .state
        .join(format!("claude/uds-receipts/{sid}.json"))
        .exists());
    assert!(!f.state.join(format!("claude/wakes/{sid}.jsonl")).exists());
    let local = || {
        f.rows("SELECT status,retirement_reason,listen_mode FROM local_listeners WHERE harness='claude'")
    };
    wait(|| {
        local()
            == [
                json!({"status":"UNLISTENED","retirement_reason":"hard_exit","listen_mode":"manual"}),
            ]
    });

    drop(native);
    fs::remove_file(&native_socket).unwrap();
    publish(&row);
    assert_eq!(discover()["sessions"][0]["session_id"], sid);
    assert_eq!(probe()["status"], "alive");
    wait(|| {
        f.action_ok(json!({"op":"refresh_available"}));
        local() == [json!({"status":"ACTIVE","retirement_reason":null,"listen_mode":"manual"})]
    });
    assert_eq!(f.tool("cito_status", json!({}), meta)["registered"], true);
    let sent = f.tool(
        "cito_send",
        json!({"to":registered["listener_id"],"message":"After unpark"}),
        json!({}),
    );
    assert!(sent["signal_id"].is_string(), "{sent}");
    let queue = f.state.join(format!("claude/wakes/{sid}.jsonl"));
    wait(|| fs::read_to_string(&queue).is_ok_and(|text| text.contains("After unpark")));
    assert!(hook("UserPromptSubmit")["out"]
        .as_str()
        .unwrap()
        .contains("After unpark"));

    // Race a second park against an already submitted UDS write. An EOF
    // from the parked provider must not upgrade the in-flight receipt.
    let native = UnixListener::bind(&native_socket).unwrap();
    let worker = f.spawn(CLAUDE, &[], &[]);
    f.send(worker, json!({"op":"wake","state_dir":f.state,"env":f.env,"endpoint_pid":pid,"session_id":sid,"batch_id":"in-flight","text":"Park before EOF"}));
    wait_for_connection(&native);
    let (mut stream, _) = native.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut payload = String::new();
    stream.read_to_string(&mut payload).unwrap();
    assert!(payload.contains("Park before EOF"), "{payload}");
    publish(&parked);
    drop(stream);
    assert!(f.wait_for_exit(worker, Duration::from_secs(6)).success());
    let reply = f.frames(worker).remove(0);
    assert_eq!(reply["outcome"], "unknown", "{reply}");
    assert_eq!(reply["queue_written"], true, "{reply}");
    assert_eq!(reply["queue_confirmed"], false, "{reply}");
}

// Run hooks from their actual endpoint parent, including intermediary regressions.

#[test]
fn two_unhooked_claude_endpoints_never_adopt_a_shared_workspace_transcript() {
    let _discovery = discovery_serial();
    let f = Fixture::new(json!({}));
    let app = f.dir.join("claude.mjs");
    fs::write(&app, "console.log('ready');setInterval(()=>{},1000)").unwrap();
    let owners = [
        spawn_interactive(&f, "node", &[app.to_str().unwrap()], &[]),
        spawn_interactive(&f, "node", &[app.to_str().unwrap()], &[]),
    ];
    for owner in owners {
        wait(|| f.output(owner, false).contains("ready"));
    }
    let cwd = fs::canonicalize(&f.dir).unwrap();
    let slug: String = cwd
        .to_str()
        .unwrap()
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect();
    let transcripts = f.home.join(".claude/projects").join(slug);
    fs::create_dir_all(&transcripts).unwrap();
    let first = "11111111-1111-4111-8111-111111111111";
    fs::write(transcripts.join(format!("{first}.jsonl")), "{}\n").unwrap();
    let sidecars: Vec<_> = owners.iter().map(|owner| {
        let sidecar = f.spawn(CLAUDE, &[], &[]);
        f.send(sidecar, json!({"op":"stdio_sidecar","endpoint_pid":f.pid(*owner),"cwd":cwd,"state_dir":f.state,"env":f.env}));
        wait(|| {
            assert!(!f.exited(sidecar), "Sidecar rejected endpoint: {}", f.output(sidecar, true));
            f.frames_for(sidecar, "ready").next().is_some()
        });
        // The second owner is already live, even before its bridge is started.
        let pid = f.pid(*owner);
        let identity = socket(&f.state.join(format!("sockets/claude-pid-{pid}.sock")),json!({"op":"identify"}));
        assert_eq!(identity["session_id"], format!("claude-{pid}"));
        assert!(!f.state.join("claude/aliases").join(first).exists());
        sidecar
    }).collect();
    for transcript in [first, "22222222-2222-4222-8222-222222222222"] {
        fs::write(transcripts.join(format!("{transcript}.jsonl")), "{}\n").unwrap();
        for owner in owners {
            let pid = f.pid(owner);
            let fallback = format!("claude-{pid}");
            let identified = socket(
                &f.state.join(format!("sockets/claude-pid-{pid}.sock")),
                json!({"op":"identify"}),
            );
            assert_eq!(identified["session_id"], fallback, "{identified}");
            let resolved = f.plugin(
                CLAUDE,
                json!({"op":"resolve_caller","endpoint_pid":pid,"cwd":cwd}),
            );
            assert_eq!(resolved["caller"]["session_id"], fallback, "{resolved}");
            assert_eq!(
                f.plugin(
                    CLAUDE,
                    json!({"op":"probe","endpoint_pid":pid,"session_id":fallback,"cwd":cwd})
                )["status"],
                "alive"
            );
            let binding: Value = serde_json::from_slice(
                &fs::read(f.state.join(format!("claude/endpoints/{pid}.json"))).unwrap(),
            )
            .unwrap();
            assert_eq!(binding["session_id"], fallback);
            assert_eq!(binding["source"], "channel");
        }
        assert!(!f.state.join("claude/aliases").join(transcript).exists());
    }
    let sessions = f.plugin(CLAUDE, json!({"op":"discover_sessions"}));
    for owner in owners {
        assert!(
            sessions["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["endpoint_pid"] == f.pid(owner)
                    && row["session_id"] == format!("claude-{}", f.pid(owner))),
            "{sessions}"
        );
    }
    f.eof(sidecars[1]);
    wait(|| f.exited(sidecars[1]));
    f.stop(owners[1]);
    // Even the only remaining endpoint cannot claim the most recent file.
    let pid = f.pid(owners[0]);
    let identity = socket(
        &f.state.join(format!("sockets/claude-pid-{pid}.sock")),
        json!({"op":"identify"}),
    );
    assert_eq!(
        identity["session_id"],
        format!("claude-{pid}"),
        "{identity}"
    );
    f.eof(sidecars[0]);
    wait(|| f.exited(sidecars[0]));
}

#[test]
fn claude_open_resolution_requires_a_live_peer_and_matches_symlinked_hook_cwd() {
    let f = Fixture::new(json!({}));
    let cwd = fs::canonicalize(&f.dir).unwrap().join("project");
    let link = f.dir.join("linked-project");
    fs::create_dir(&cwd).unwrap();
    std::os::unix::fs::symlink(&cwd, &link).unwrap();
    let slug = cwd
        .to_str()
        .unwrap()
        .replace(|c: char| !c.is_ascii_alphanumeric(), "-");
    let transcript = f
        .home
        .join(".claude/projects")
        .join(slug)
        .join("session-a.jsonl");
    fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    fs::write(
        &transcript,
        concat!(
            "{\"type\":\"custom-title\",\"customTitle\":\"Complete\"}\n",
            "{\"type\":\"custom-title\",\"customTitle\":\"Pending\"}"
        ),
    )
    .unwrap();
    let owner = spawn_hook_parent(&f, &[]);
    let pid = f.pid(owner);
    assert_eq!(
        parent_hook(
            &f,
            owner,
            json!({"hook_event_name":"SessionStart","session_id":"session-a","cwd":cwd})
        ),
        json!({})
    );
    for op in ["resolve_caller", "verify"] {
        let resolve = |peer| {
            f.plugin(CLAUDE, json!({"op":op,"require_open":true,"http_transport":true,"http_client_pid":peer,"cwd":link,"explicit_session_id":"session-a","meta":{"expected_harness":"claude"}}))
        };
        for peer in [Value::Null, json!(std::process::id())] {
            let rejected = resolve(peer);
            assert_eq!(rejected["error_code"], "SESSION_NOT_OPEN", "{rejected}");
        }
        let open = resolve(json!(pid));
        assert_eq!(open["caller"]["endpoint_pid"], pid, "{open}");
        assert_eq!(open["caller"]["session_id"], "session-a", "{open}");
        assert_eq!(open["caller"]["title"], "Complete", "{open}");
    }
    let path = f.state.join(format!("sockets/claude-pid-{pid}.sock"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let bridge = UnixListener::bind(&path).unwrap();
    let request = json!({"op":"verify","require_open":true,"http_client_pid":pid,"cwd":link,"explicit_session_id":"session-a","state_dir":f.state,"env":f.env});
    let child = f.spawn(CLAUDE, &[], &[]);
    f.send(child, request);
    let (mut stream, request) = bridge_request(&bridge);
    assert_eq!(request["op"], "identify");
    f.stop(owner);
    writeln!(stream, "{}", json!({"ok":true,"session_id":"session-a"})).unwrap();
    drop(stream);
    assert!(f.wait_for_exit(child, Duration::from_secs(3)).success());
    let closed = f.frames(child).remove(0);
    assert_eq!(closed["error_code"], "SESSION_NOT_OPEN", "{closed}");
}

#[test]
fn claude_final_deliver_refuses_to_queue_after_bridge_disappears_and_hook_switches() {
    let f = Fixture::new(json!({}));
    let owner = spawn_hook_parent(&f, &[]);
    let pid = f.pid(owner);
    let path = f.state.join(format!("sockets/claude-pid-{pid}.sock"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let bridge = UnixListener::bind(&path).unwrap();
    let request = json!({"op":"wake","endpoint_pid":pid,"session_id":"session-a","batch_id":"stale","text":"Must not queue","state_dir":f.state,"env":f.env});
    let child = f.spawn(CLAUDE, &[], &[]);
    f.send(child, request);
    let (mut stream, request) = bridge_request(&bridge);
    assert_eq!(request["op"], "identify");
    let hook = parent_hook(
        &f,
        owner,
        json!({"hook_event_name":"SessionStart","session_id":"session-b","cwd":"/repo"}),
    );
    assert_eq!(hook, json!({}));
    fs::remove_file(&path).unwrap();
    writeln!(
        stream,
        "{}",
        json!({"ok":true,"session_id":"session-a","uds":false})
    )
    .unwrap();
    drop(stream);
    assert!(f.wait_for_exit(child, Duration::from_secs(3)).success());
    let reply = f.frames(child).remove(0);
    assert_eq!(reply["outcome"], "session_switched", "{reply}");
    assert!(!f.state.join("claude/wakes/session-a.jsonl").exists());
}

#[test]
fn claude_queue_writer_and_disconnect_contend_on_the_runtime_directory() {
    let f = Fixture::new(json!({}));
    let queue = f.state.join("claude/wakes/session-a.jsonl");
    let runtime = f.state.join("claude");
    fs::create_dir(&runtime).unwrap();
    let disconnect = fs::File::open(&runtime).unwrap();
    disconnect.lock().unwrap();
    let wake =
        json!({"op":"wake","session_id":"session-a","batch_id":"queued","text":"After disconnect"});
    let blocked = f.plugin(CLAUDE, wake.clone());
    assert_eq!(blocked["error_code"], "PLUGIN_EXEC_FAILED", "{blocked}");
    assert!(!queue.exists());
    fs::rename(&runtime, runtime.with_extension("retired")).unwrap();
    assert_eq!(f.plugin(CLAUDE, wake)["outcome"], "delivered_unconfirmed");
    assert!(queue.is_file());
    assert!(!runtime.with_extension("retired").join("wakes").exists());
    let removed = f.plugin(CLAUDE, json!({"op":"setup_remove"}));
    assert_eq!(removed["ok"], true, "{removed}");
    assert!(removed["warning"].is_null(), "{removed}");
    assert!(!queue.exists());
}

#[test]
fn claude_fallback_hook_handoff_and_descendant_session_fence() {
    use std::os::unix::fs::PermissionsExt;
    let _discovery = discovery_serial();
    let f = Fixture::new(json!({}));
    let ack_server = r#"import http.server,json,socketserver
class Handler(http.server.BaseHTTPRequestHandler):
 def log_message(self,*args): pass
 def do_POST(self):
  req=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
  print(json.dumps({'ack':req}),flush=True)
  raw=json.dumps({'result':{'content':[{'text':json.dumps({'ok':True,'acknowledged_count':1})}]}}).encode()
  self.send_response(200);self.send_header('Content-Length',str(len(raw)));self.end_headers();self.wfile.write(raw)
s=socketserver.TCPServer(('127.0.0.1',0),Handler)
print(json.dumps({'port':s.server_address[1]}),flush=True);s.serve_forever()
"#;
    let server = f.spawn("python3", &["-c", ack_server], &[]);
    wait(|| !f.frames(server).is_empty());
    let port = f.frames(server)[0]["port"].as_u64().unwrap().to_string();
    let owner = spawn_hook_parent(&f, &[("CITO_DAEMON_PORT", &port)]);
    let pid = f.pid(owner);
    let sidecar = f.spawn(CLAUDE, &[], &[]);
    f.send(sidecar,json!({"op":"stdio_sidecar","state_dir":f.state,"env":f.env,"endpoint_pid":pid,"cwd":"/repo"}));
    wait(|| f.frames_for(sidecar, "ready").next().is_some());
    let path = f.state.join(format!("sockets/claude-pid-{pid}.sock"));
    let fallback = format!("claude-{pid}");
    assert_eq!(
        socket(&path, json!({"op":"identify"}))["session_id"],
        fallback
    );
    assert_eq!(
        socket(
            &path,
            json!({"op":"deliver","session_id":fallback,"batch_id":"handoff","content":"Wake from fallback","wake":true,"deadline_ms":cito_native::support::now_ms()+10_000})
        )["ok"],
        true
    );
    let hook = |sid: &str, mode: &str| {
        hook_from_parent(
            &f,
            owner,
            json!({"hook_event_name":"SessionStart","session_id":sid,"cwd":"/repo"}),
            mode,
        )
    };
    let binding = f.state.join(format!("claude/endpoints/{pid}.json"));
    let session = || read_json(&binding)["session_id"].clone();
    for mode in ["helper", "deep", "nested-shell"] {
        let sid = format!("early-{mode}-session");
        let rejected = hook(&sid, mode);
        assert_eq!(rejected["out"], "{}\n", "{mode}: {rejected}");
        if mode == "deep" {
            assert_eq!(rejected["err"], "", "{mode}: {rejected}");
        } else {
            assert!(
                rejected["err"]
                    .as_str()
                    .unwrap()
                    .contains("SESSION_MISMATCH"),
                "{mode}: {rejected}"
            );
        }
        assert_eq!(session(), fallback);
        assert!(!f.state.join("claude/aliases").join(sid).exists());
    }
    let first = hook("real-session", "direct");
    assert!(
        first["out"]
            .as_str()
            .unwrap()
            .contains("Wake from fallback"),
        "{first}"
    );
    assert_eq!(first["err"], "");
    assert!(f
        .frames(server)
        .iter()
        .any(
            |row| row["ack"]["params"]["_meta"]["claudeSessionId"] == fallback
                && row["ack"]["params"]["arguments"]["ack_ids"] == json!(["handoff"])
        ));
    assert_eq!(session(), "real-session");
    assert_eq!(
        socket(&path, json!({"op":"identify"}))["session_id"],
        fallback
    );
    let probe = f.plugin(
        CLAUDE,
        json!({"op":"probe","endpoint_pid":pid,"session_id":fallback,"cwd":"/repo"}),
    );
    assert_eq!(probe["status"], "alive", "{probe}");
    let transcripts = f.home.join(".claude/projects/-repo");
    fs::create_dir_all(&transcripts).unwrap();
    fs::write(
        transcripts.join("real-session.jsonl"),
        b"{\"type\":\"custom-title\",\"customTitle\":\"Live title\"}\n",
    )
    .unwrap();
    let resolved = f.plugin(
        CLAUDE,
        json!({"op":"resolve_caller","endpoint_pid":pid,"cwd":"/repo","explicit_session_id":"real-session","meta":{"expected_session_id":fallback,"expected_harness":"claude"}}),
    );
    assert_eq!(resolved["caller"]["session_id"], fallback, "{resolved}");
    for (claim, accepted) in [("real-session", true), ("unrelated-session", false)] {
        let verified = f.plugin(
            CLAUDE,
            json!({"op":"verify","endpoint_pid":pid,"_meta":{"expected_session_id":claim}}),
        );
        assert_eq!(verified["ok"], accepted, "{verified}");
        if accepted {
            assert_eq!(verified["caller"]["session_id"], fallback);
        }
    }
    assert_eq!(resolved["caller"]["title"], "Live title", "{resolved}");
    assert_eq!(session(), "real-session");
    assert!(!f
        .state
        .join(format!("claude/wakes/{fallback}.jsonl"))
        .exists());
    for mode in ["helper", "deep", "nested-shell"] {
        let sid = format!("descendant-{mode}-session");
        let descendant = hook(&sid, mode);
        assert_eq!(descendant["out"], "{}\n", "{mode}: {descendant}");
        if mode == "deep" {
            assert_eq!(descendant["err"], "", "{mode}: {descendant}");
        } else {
            assert!(
                descendant["err"]
                    .as_str()
                    .unwrap()
                    .contains("SESSION_MISMATCH"),
                "{mode}: {descendant}"
            );
        }
        assert_eq!(session(), "real-session");
        assert!(!f.state.join("claude/aliases").join(sid).exists());
    }
    let endpoints = binding.parent().unwrap();
    let permissions = fs::metadata(endpoints).unwrap().permissions();
    fs::set_permissions(endpoints, fs::Permissions::from_mode(0o500)).unwrap();
    let failed = hook("failed-switch", "direct");
    fs::set_permissions(endpoints, permissions).unwrap();
    assert_ne!(failed["err"], "");
    assert_eq!(session(), "real-session");
    assert_eq!(
        fs::read_to_string(f.state.join("claude/aliases/real-session"))
            .unwrap()
            .trim_end(),
        fallback
    );
    let cleared = hook("cleared-session", "shell");
    assert_eq!(cleared["err"], "");
    assert_eq!(session(), "cleared-session");
    let stale = f.plugin(
        CLAUDE,
        json!({"op":"verify","endpoint_pid":pid,"meta":{"claudeSessionId":"real-session"}}),
    );
    assert_eq!(stale["error_code"], "INVALID_INPUT", "{stale}");
    let resumed = hook("resumed-session", "direct");
    assert_eq!(resumed["err"], "");
    assert_eq!(session(), "resumed-session");
    assert_eq!(hook("real-session", "direct")["err"], "");
    assert_eq!(
        socket(&path, json!({"op":"identify"}))["session_id"],
        "real-session"
    );
    f.eof(sidecar);
    wait(|| f.exited(sidecar));
    let resumed = f.plugin(
        CLAUDE,
        json!({"op":"probe","endpoint_pid":pid,"session_id":"real-session","cwd":"/repo"}),
    );
    assert_eq!(resumed["status"], "alive", "{resumed}");
}

#[test]
fn claude_endpoint_writers_reread_under_the_shared_lock() {
    use cito_native::support::{atomic_write, FileLock};
    use std::time::Duration;
    let f = Fixture::new(json!({}));
    let parent = spawn_hook_parent(&f, &[]);
    let pid = f.pid(parent);
    let binding = f.state.join(format!("claude/endpoints/{pid}.json"));
    let lock_path = binding.with_extension("lock");
    let result = f.state.join(format!("hook-result-{pid}"));
    let request = f.state.join(format!("hook-request-{pid}"));

    // A real parent hook must wait for the same lock as channel and discovery writers.
    let lock = FileLock::acquire(&lock_path).unwrap();
    atomic_write(&request, json!({"mode":"direct","input":{"hook_event_name":"SessionStart","session_id":"canonical-session","cwd":"/repo-b"}}).to_string().as_bytes()).unwrap();
    wait(|| !request.exists());
    std::thread::sleep(Duration::from_millis(100));
    assert!(!result.exists(), "Hook bypassed the endpoint lock");
    assert!(!binding.exists());
    drop(lock);
    wait(|| result.exists());
    let hook: Value = read_json(result);
    assert_eq!(hook["err"], "", "{hook}");
    let canonical = fs::read(&binding).unwrap();
    let canonical_value: Value = serde_json::from_slice(&canonical).unwrap();
    assert_eq!(canonical_value["source"], "hook");
    let dir = f.home.join(".claude/projects/-repo-b");
    fs::create_dir_all(&dir).unwrap();
    let title = b"\n{\"type\":\"custom-title\",\"customTitle\":\"Canonical title\"}\n";
    let mut bytes = "é".as_bytes().to_vec();
    bytes.resize(128 * 1024 + 1 - title.len(), b'x');
    bytes.extend_from_slice(title);
    fs::write(dir.join("canonical-session.jsonl"), bytes).unwrap();

    // Let an initial channel request see no binding, then publish the canonical
    // hook while owning the lock. The channel must re-read it after acquisition.
    let lock = FileLock::acquire(&lock_path).unwrap();
    fs::remove_file(&binding).unwrap();
    let sidecar = f.spawn(CLAUDE, &[], &[]);
    f.send(sidecar, json!({"op":"stdio_sidecar","state_dir":f.state,"env":f.env,"endpoint_pid":pid,"cwd":"/repo-a"}));
    wait(|| f.frames_for(sidecar, "ready").next().is_some());
    let socket_path = f.state.join(format!("sockets/claude-pid-{pid}.sock"));
    let client = f.spawn("python3", &["-c", r#"import socket,sys,json
s=socket.socket(socket.AF_UNIX);s.settimeout(.15);s.connect(sys.argv[1]);s.sendall(b'{"op":"identify"}\n')
try: print(json.dumps({'early':s.recv(4096).decode()}),flush=True)
except socket.timeout: print(json.dumps({'blocked':True}),flush=True)
s.settimeout(2);print(s.makefile().readline(),flush=True)
"#, socket_path.to_str().unwrap()], &[]);
    wait(|| !f.frames(client).is_empty());
    assert_eq!(
        f.frames(client)[0]["blocked"],
        true,
        "{}",
        f.output(client, false)
    );
    atomic_write(&binding, &canonical).unwrap();
    drop(lock);
    wait(|| f.frames(client).len() >= 2);
    wait(|| f.exited(client));
    assert!(
        f.frames(client).len() >= 2,
        "Client: {} / {}; sidecar: {} / {}",
        f.output(client, false),
        f.output(client, true),
        f.output(sidecar, false),
        f.output(sidecar, true)
    );
    assert_eq!(fs::read(&binding).unwrap(), canonical);
    assert_eq!(f.frames(client).last().unwrap()["cwd"], "/repo-b");
    assert_eq!(
        f.frames(client).last().unwrap()["session_name"],
        "Canonical title"
    );
    assert_eq!(
        f.frames(client).last().unwrap()["session_id"],
        "canonical-session"
    );
    assert_eq!(
        socket(&socket_path, json!({"op":"identify"}))["session_id"],
        "canonical-session"
    );
    assert_eq!(fs::read(&binding).unwrap(), canonical);
    f.eof(sidecar);
    wait(|| f.exited(sidecar));

    // A channel starting after the hook must also adopt the canonical identity,
    // without inventing a fallback alias because its working directory differs.
    let sidecar = f.spawn(CLAUDE, &[], &[]);
    f.send(sidecar, json!({"op":"stdio_sidecar","state_dir":f.state,"env":f.env,"endpoint_pid":pid,"cwd":"/repo-a"}));
    wait(|| f.frames_for(sidecar, "ready").next().is_some());
    assert_eq!(
        socket(&socket_path, json!({"op":"identify"}))["session_id"],
        "canonical-session"
    );
    assert_eq!(fs::read(&binding).unwrap(), canonical);
    assert_eq!(
        socket(&socket_path, json!({"op":"identify"}))["cwd"],
        "/repo-b"
    );
    assert!(!f.state.join("claude/aliases/canonical-session").exists());
    parent_hook(
        &f,
        parent,
        json!({"hook_event_name":"SessionStart","session_id":"adopted-session","cwd":"/repo-b"}),
    );
    let stamp = std::time::SystemTime::now() + Duration::from_secs(3600);
    let entry = fs::File::create(dir.join("adopted-session.jsonl")).unwrap();
    entry.set_modified(stamp).unwrap();
    fs::File::create(dir.join("12345678-1234-1234-1234-123456789abc.jsonl"))
        .unwrap()
        .set_modified(stamp + Duration::from_secs(3600))
        .unwrap();
    let adopted = socket(&socket_path, json!({"op":"identify"}));
    assert_eq!(adopted["session_id"], "adopted-session");
    assert_eq!(
        adopted["updated_at_ms"],
        entry
            .metadata()
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    );
    // Passive identification and discovery must not renew activity.
    std::thread::sleep(Duration::from_millis(5));
    let identified = socket(&socket_path, json!({"op":"identify"}));
    let discovered = f.plugin(CLAUDE, json!({"op":"discover_sessions","endpoint_pid":pid}));
    assert_eq!(discovered["sessions"].as_array().unwrap().len(), 1);
    for row in [&identified, &discovered["sessions"][0]] {
        assert_eq!(row["session_id"], "adopted-session");
        assert_eq!(row["updated_at_ms"], adopted["updated_at_ms"]);
    }
    f.eof(sidecar);
    wait(|| f.exited(sidecar));

    // A discovery response from the old session may arrive before a newer hook
    // commits. Hold discovery at the lock, then commit the hook before it reads.
    let mut stale = canonical_value.clone();
    stale["session_id"] = json!(format!("claude-{pid}"));
    stale["source"] = json!("channel");
    let lock = FileLock::acquire(&lock_path).unwrap();
    atomic_write(&binding, stale.to_string().as_bytes()).unwrap();
    let response = json!({"ok":true,"session_id":stale["session_id"],"cwd":"/repo","updated_at_ms":1,"session_name":"Stale title"});
    let serve_identify = || {
        let listener = UnixListener::bind(&socket_path).unwrap();
        let response = response.clone();
        std::thread::spawn(move || {
            wait_for_connection(&listener);
            let (mut stream, _) = listener.accept().unwrap();
            let timeout = Some(Duration::from_secs(5));
            stream.set_read_timeout(timeout).unwrap();
            stream.set_write_timeout(timeout).unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["op"], "identify");
            writeln!(stream, "{response}").unwrap();
        })
    };
    let server = serve_identify();
    let discovery = f.spawn(CLAUDE, &[], &[]);
    f.send(discovery, json!({"op":"discover_sessions","state_dir":f.state,"env":f.env,"endpoint_pid":pid,"cwd":"/repo"}));
    f.eof(discovery);
    server.join().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        !f.exited(discovery),
        "Discovery bypassed the endpoint lock: {}",
        f.output(discovery, false)
    );
    atomic_write(&binding, &canonical).unwrap();
    drop(lock);
    wait(|| f.exited(discovery));
    wait(|| !f.frames(discovery).is_empty());
    let fresh = &f.frames(discovery)[0]["sessions"][0];
    assert_eq!(fresh["session_id"], "canonical-session");
    assert_eq!(fresh["cwd"], "/repo-b");
    assert_eq!(fresh["title"], "Canonical title");
    assert_eq!(
        fresh["process_identity"],
        canonical_value["process_identity"]
    );
    assert_eq!(fs::read(&binding).unwrap(), canonical);

    // With no competing hook, the same refresh still updates metadata normally.
    atomic_write(&binding, stale.to_string().as_bytes()).unwrap();
    fs::remove_file(&socket_path).unwrap();
    let server = serve_identify();
    assert_eq!(
        f.plugin(CLAUDE, json!({"op":"discover_sessions","endpoint_pid":pid}))["ok"],
        true
    );
    let refreshed: Value = read_json(&binding);
    assert_eq!(refreshed["session_name"], "Stale title");
    assert_eq!(refreshed["updated_at_ms"], 1);
    server.join().unwrap();
}

#[test]
fn claude_cached_caller_adopts_the_new_binding_for_the_same_pid() {
    let f = Fixture::new(json!({}));
    let parent = spawn_hook_parent(&f, &[]);
    let pid = f.pid(parent);
    let bind = |sid| {
        assert_eq!(
            parent_hook(
                &f,
                parent,
                json!({"hook_event_name":"SessionStart","session_id":sid,"cwd":"/repo"})
            ),
            json!({})
        );
    };
    let resolve = |cached| {
        f.plugin(CLAUDE, json!({"op":"resolve_caller","endpoint_pid":pid,"require_open":false,"cwd":"/repo","cached_caller":cached}))
    };
    bind("session-a");
    let old = resolve(Value::Null);
    assert_eq!(old["caller"]["session_id"], "session-a", "{old}");
    bind("session-b");
    let new = resolve(old["caller"].clone());
    assert_eq!(new["caller"]["session_id"], "session-b", "{new}");
    assert_eq!(new["caller"]["endpoint_pid"], old["caller"]["endpoint_pid"]);
    assert_eq!(
        new["caller"]["process_identity"],
        old["caller"]["process_identity"]
    );
}

#[test]
fn claude_rejection_preserves_a_hook_committed_during_bridge_io() {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::mpsc;
    use std::time::Duration;
    for (op, replacement) in ["discover_sessions", "probe"]
        .into_iter()
        .flat_map(|op| [(op, "new-session"), (op, "old-session")])
    {
        let f = Fixture::new(json!({}));
        let parent = spawn_hook_parent(&f, &[]);
        let pid = f.pid(parent);
        parent_hook(
            &f,
            parent,
            json!({"hook_event_name":"SessionStart","session_id":"old-session","cwd":"/repo"}),
        );
        let binding = f.state.join(format!("claude/endpoints/{pid}.json"));
        let path = f.state.join(format!("sockets/claude-pid-{pid}.sock"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(&path).unwrap();
        let (received_tx, received_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let server = std::thread::spawn(move || {
            wait_for_connection(&listener);
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut line = String::new();
            BufReader::new(&mut stream).read_line(&mut line).unwrap();
            received_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            stream
                .write_all(b"{\"ok\":false,\"error\":\"SESSION_MISMATCH\"}\n")
                .unwrap();
        });
        let client = f.spawn(CLAUDE, &[], &[]);
        f.send(client, json!({"op":op,"state_dir":f.state,"env":f.env,"endpoint_pid":pid,"session_id":"old-session","cwd":"/repo"}));
        f.eof(client);
        received_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        parent_hook(
            &f,
            parent,
            json!({"hook_event_name":"SessionStart","session_id":replacement,"cwd":if replacement == "old-session" {"/repo"} else {"/repo-b"}}),
        );
        let canonical = fs::read(&binding).unwrap();
        release_tx.send(()).unwrap();
        wait(|| f.exited(client));
        f.stop(client);
        server.join().unwrap();
        let reply = &f.frames(client)[0];
        if op == "probe" {
            assert_eq!(reply["status"], "transient_error", "{reply}");
            assert!(reply["reason"]
                .as_str()
                .unwrap()
                .contains("SESSION_MISMATCH"));
        } else {
            assert_eq!(reply["sessions"], json!([]), "{reply}");
        }
        assert_eq!(fs::read(&binding).unwrap(), canonical, "{op}");
        let canonical: Value = serde_json::from_slice(&canonical).unwrap();
        assert_eq!(canonical["session_id"], replacement);
        assert_eq!(
            canonical["cwd"],
            if replacement == "old-session" {
                "/repo"
            } else {
                "/repo-b"
            }
        );
        assert_eq!(canonical["source"], "hook");
    }
}

fn configure_claude(f: &Fixture) {
    let plugin = f.state.join("plugins/claude");
    fs::create_dir_all(&plugin).unwrap();
    let mut manifest: Value =
        serde_json::from_slice(&fs::read(root().join("plugins/claude/plugin.json")).unwrap())
            .unwrap();
    manifest["command"] = json!([CLAUDE]);
    fs::write(plugin.join("plugin.json"), manifest.to_string()).unwrap();
    assert_eq!(
        f.plugin(CLAUDE, json!({"op":"setup_apply","plugin_dir":plugin}))["ok"],
        true
    );
}

fn cli_sidecar(f: &Fixture, owner: usize, cwd: &std::path::Path) -> (usize, PathBuf) {
    let pid = f.pid(owner);
    let sidecar = f.spawn(CLAUDE, &[], &[]);
    let mut env = f.env.clone();
    env.insert("CLAUDE_CODE_ENTRYPOINT".into(), "cli".into());
    f.send(
        sidecar,
        json!({"op":"stdio_sidecar","state_dir":f.state,"env":env,"endpoint_pid":pid,"cwd":cwd}),
    );
    wait(|| {
        assert!(!f.exited(sidecar), "{}", f.output(sidecar, true));
        f.frames_for(sidecar, "ready").next().is_some()
    });
    (
        sidecar,
        f.state.join(format!("sockets/claude-pid-{pid}.sock")),
    )
}

#[test]
fn claude_cli_resume_publishes_the_same_uuid_and_receives_queued_wakes() {
    let _discovery = discovery_serial();
    let f = Fixture::new(json!({"hubs":{"local":{"url":"local://","autoListen":true}}}));
    configure_claude(&f);
    let cwd = fs::canonicalize(&f.dir).unwrap();
    let sid = "11111111-1111-4111-8111-111111111111";
    let alias = f.state.join("claude/aliases").join(sid);
    let binding = |pid| f.state.join(format!("claude/endpoints/{pid}.json"));
    let hook = |owner, event| {
        parent_hook(
            &f,
            owner,
            json!({"hook_event_name":event,"session_id":sid,"cwd":cwd}),
        )
    };
    let first = spawn_hook_parent(&f, &[("CLAUDE_CODE_ENTRYPOINT", "cli")]);
    let (first_sidecar, socket1) = cli_sidecar(&f, first, &cwd);
    let p1 = f.pid(first);
    assert_eq!(read_json(binding(p1))["session_id"], format!("claude-{p1}"));
    assert_eq!(hook(first, "SessionStart"), json!({}));
    assert_eq!(
        socket(&socket1, json!({"op":"identify"}))["session_id"],
        sid
    );
    assert!(!alias.exists());
    f.daemon(&[]);
    let meta = |pid| json!({"expected_harness":"claude","endpoint_pid":pid,"cwd":cwd});
    let listened = f.tool("cito_listen", json!({"about":"Review"}), meta(p1));
    assert_eq!(listened["session_id"], sid, "{listened}");
    f.eof(first_sidecar);
    wait(|| f.exited(first_sidecar));
    assert_eq!(hook(first, "SessionEnd"), json!({}));
    assert!(!binding(p1).exists());
    f.stop(first);
    let queued = f.plugin(CLAUDE, json!({"op":"wake","session_id":sid,"batch_id":"while-closed","text":"Queued while closed","wake":false}));
    assert_eq!(queued["outcome"], "delivered_unconfirmed", "{queued}");

    let app = f.dir.join("claude.mjs");
    let resumed = spawn_ready_harness(
        &f,
        "node",
        &[app.to_str().unwrap(), "--resume", sid],
        &[("TEST_HOOK", HOOK), ("CLAUDE_CODE_ENTRYPOINT", "cli")],
    );
    let p2 = f.pid(resumed);
    assert_ne!(p1, p2);
    let (_, socket2) = cli_sidecar(&f, resumed, &cwd);
    // Even committed fallback work cannot take priority over a retained UUID.
    let delivered = socket(
        &socket2,
        json!({"op":"deliver","session_id":format!("claude-{p2}"),"batch_id":"fallback","content":"Fallback only","deadline_ms":cito_native::support::now_ms()+10_000}),
    );
    assert_eq!(delivered["ok"], true, "{delivered}");
    assert_eq!(
        hook(resumed, "SessionStart"),
        json!({"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"Queued while closed"}})
    );
    assert_eq!(
        socket(&socket2, json!({"op":"identify"}))["session_id"],
        sid
    );
    assert_eq!(read_json(binding(p2))["session_id"], sid);
    assert!(!alias.exists());
    wait(|| {
        f.action_ok(json!({"op":"refresh_available"}));
        f.rows("SELECT endpoint_pid,listen_mode FROM local_listeners WHERE harness='claude' AND status='ACTIVE'")
            == [json!({"endpoint_pid":p2,"listen_mode":"manual"})]
    });
    assert_eq!(
        f.tool("cito_status", json!({}), meta(p2))["registered"],
        true
    );
    let sent = f.tool(
        "cito_send",
        json!({"to":listened["listener_id"],"message":"Wake the resumed session"}),
        json!({}),
    );
    let queue = f.state.join(format!("claude/wakes/{sid}.jsonl"));
    wait(|| fs::read_to_string(&queue).is_ok_and(|text| text.contains("Wake the resumed session")));
    let output = hook(resumed, "UserPromptSubmit");
    assert!(
        output.to_string().contains("Wake the resumed session"),
        "{output}"
    );
    assert!(f
        .rows("SELECT signal_id FROM local_signals WHERE acknowledged_at_ms IS NOT NULL")
        .iter()
        .any(|row| row["signal_id"] == sent["signal_id"]));
    assert!(!alias.exists());
}

#[test]
fn claude_cli_auto_listen_retires_an_empty_fallback_but_keeps_a_manual_one() {
    let _discovery = discovery_serial();
    let f = Fixture::new(json!({"hubs":{"local":{"url":"local://","autoListen":true}}}));
    configure_claude(&f);
    f.daemon(&[]);
    let cwd = fs::canonicalize(&f.dir).unwrap();
    for (sid, manual) in [
        ("11111111-1111-4111-8111-111111111111", false),
        ("22222222-2222-4222-8222-222222222222", true),
    ] {
        let owner = spawn_hook_parent(&f, &[("CLAUDE_CODE_ENTRYPOINT", "cli")]);
        let p = f.pid(owner);
        let (sidecar, bridge) = cli_sidecar(&f, owner, &cwd);
        let fallback = format!("claude-{p}");
        let alias = f.state.join("claude/aliases").join(sid);
        let rows = || {
            f.rows(&format!("SELECT session_id,listen_mode,status FROM local_listeners WHERE harness='claude' AND endpoint_pid={p} ORDER BY session_id"))
        };
        wait(|| {
            f.action_ok(json!({"op":"refresh_available"}));
            rows() == [json!({"session_id":fallback,"status":"ACTIVE","listen_mode":"auto"})]
        });
        assert!(!f
            .state
            .join(format!("claude/wakes/{fallback}.jsonl"))
            .exists());
        assert!(f.rows("SELECT signal_id FROM local_signals").is_empty());
        if manual {
            let pinned = f.tool(
                "cito_listen",
                json!({"about":"Pinned fallback"}),
                json!({"expected_harness":"claude","endpoint_pid":p,"cwd":cwd}),
            );
            assert_eq!(pinned["listen_mode"], "manual", "{pinned}");
        }
        let hook = |event| {
            parent_hook(
                &f,
                owner,
                json!({"hook_event_name":event,"session_id":sid,"cwd":cwd}),
            )
        };
        assert_eq!(hook("SessionStart"), json!({}));
        assert_eq!(alias.exists(), manual);
        assert_eq!(
            socket(&bridge, json!({"op":"identify"}))["session_id"],
            if manual { fallback.as_str() } else { sid }
        );
        if manual {
            assert_eq!(
                rows(),
                [json!({"session_id":fallback,"status":"ACTIVE","listen_mode":"manual"})]
            );
        } else {
            wait(|| {
                f.action_ok(json!({"op":"refresh_available"}));
                rows()
                    == [
                        json!({"session_id":sid,"status":"ACTIVE","listen_mode":"auto"}),
                        json!({"session_id":fallback,"status":"UNLISTENED","listen_mode":"auto"}),
                    ]
            });
        }
        // Stop the bridge so no later discovery request can republish its fallback.
        f.eof(sidecar);
        wait(|| f.exited(sidecar));
        assert_eq!(hook("SessionEnd"), json!({}));
        assert!(!f.state.join(format!("claude/endpoints/{p}.json")).exists());
        assert!(!alias.exists());
        f.stop(owner);
    }
}

#[test]
fn claude_hook_only_http_ack_and_shell_cli_keep_transport_pids_out_of_identity() {
    let _discovery = discovery_serial();
    let mut f = Fixture::new(json!({}));
    f.env.insert("TEST_CITO".into(), NATIVE.into());
    configure_claude(&f);
    let cwd = fs::canonicalize(&f.dir).unwrap();
    let slug: String = cwd
        .to_str()
        .unwrap()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let transcripts = f.home.join(".claude/projects").join(slug);
    fs::create_dir_all(&transcripts).unwrap();
    fs::write(
        transcripts.join("11111111-1111-4111-8111-111111111111.jsonl"),
        "{}\n",
    )
    .unwrap();
    f.daemon(&[]);
    let shell = |command: &str| {
        let (ok, out, err) = f.command("/bin/sh", &["-c", command], "");
        assert!(ok, "{out}: {err}");
    };
    shell(
        r#""$TEST_CITO" listen --claude 11111111-1111-4111-8111-111111111111; status=$?; exit "$status""#,
    );
    let listener = f
        .rows("SELECT * FROM local_listeners WHERE harness='claude'")
        .remove(0);
    assert_eq!(
        listener["session_id"],
        "11111111-1111-4111-8111-111111111111"
    );
    assert!(listener["endpoint_pid"].is_null(), "{listener}");
    let sent = f.tool(
        "cito_send",
        json!({"to":listener["public_id"],"message":"Hook-only delivery"}),
        json!({}),
    );
    let id = sent["signal_id"].as_str().unwrap();
    let queue = f
        .state
        .join("claude/wakes/11111111-1111-4111-8111-111111111111.jsonl");
    let until = std::time::Instant::now() + std::time::Duration::from_secs(8);
    wait(|| {
        assert!(
            std::time::Instant::now() < until,
            "No hook queue: sent={sent}, signals={:?}, listeners={:?}",
            f.rows("SELECT * FROM local_signals"),
            f.rows("SELECT * FROM local_listeners")
        );
        fs::read_to_string(&queue).is_ok_and(|text| !text.is_empty())
    });
    // Observe the actual hook HTTP exchange without replacing the daemon ACK path.
    let proxy = f.spawn("python3", &["-c", r#"import http.server,http.client,json,socketserver,sys
class Proxy(http.server.BaseHTTPRequestHandler):
 def log_message(self,*args): pass
 def do_POST(self):
  body=self.rfile.read(int(self.headers['Content-Length']))
  conn=http.client.HTTPConnection('127.0.0.1',int(sys.argv[1]),timeout=2)
  header = sys.argv[2]
  conn.request('POST',self.path,body,{'Content-Type':'application/json',header:self.headers[header]})
  response=conn.getresponse();data=response.read();conn.close()
  print(json.dumps({'path':self.path,'request':json.loads(body),'status':response.status,'response':json.loads(data)}),flush=True)
  self.send_response(response.status);self.send_header('Content-Type','application/json');self.end_headers();self.wfile.write(data)
server=socketserver.TCPServer(('127.0.0.1',0),Proxy)
print(json.dumps({'port':server.server_address[1]}),flush=True);server.serve_forever()
"#, &f.port.to_string(), cito_native::plugins::LOOPBACK_AUTH_HEADER], &[]);
    wait(|| !f.frames(proxy).is_empty());
    let proxy_port = f.frames(proxy)[0]["port"].as_u64().unwrap().to_string();
    let parent = spawn_hook_parent(&f, &[("CITO_DAEMON_PORT", &proxy_port)]);
    let output = parent_hook(
        &f,
        parent,
        json!({"hook_event_name":"Stop","session_id":"11111111-1111-4111-8111-111111111111","cwd":"/repo"}),
    );
    assert_eq!(output["decision"], "block", "{output}");
    wait(|| f.frames(proxy).len() >= 2);
    let exchange = f.frames(proxy).remove(1);
    assert_eq!(exchange["path"], "/mcp", "{exchange}");
    assert_eq!(
        exchange["request"]["params"]["name"], "cito_inbox",
        "{exchange}"
    );
    assert_eq!(exchange["status"], 200, "{exchange}");
    let response = &exchange["response"];
    assert!(response.get("error").is_none(), "{exchange}");
    assert_ne!(response["result"]["isError"], true, "{exchange}");
    let ack: Value =
        serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(ack["ok"], true, "{exchange}");
    assert_eq!(ack["acknowledged_count"], 1, "{exchange}");
    assert!(
        output.to_string().contains("Hook-only delivery"),
        "{output}"
    );
    // The real HTTP ACK must commit now; a durable fallback alone cannot satisfy this.
    assert_eq!(
        f.rows(&format!(
            "SELECT * FROM local_signals WHERE signal_id='{id}' AND acknowledged_at_ms IS NOT NULL"
        ))
        .len(),
        1
    );
    assert!(!queue.exists());
    let sent = f.tool(
        "cito_send",
        json!({"to":listener["public_id"],"message":"Already read through the inbox"}),
        json!({}),
    );
    wait(|| queue.exists() && fs::read(&queue).is_ok_and(|bytes| bytes.ends_with(b"\n")));
    let ack = f.tool(
        "cito_inbox",
        json!({"ack_ids":[sent["signal_id"]],"ack_all":false}),
        json!({"claudeSessionId":"11111111-1111-4111-8111-111111111111","cwd":"/repo"}),
    );
    assert_eq!(ack["acknowledged_count"], 1, "{ack}");
    let output = parent_hook(
        &f,
        parent,
        json!({"hook_event_name":"Stop","session_id":"11111111-1111-4111-8111-111111111111","cwd":"/repo"}),
    );
    assert_eq!(output, json!({}), "An ACKed card cannot block Stop");
    assert!(!queue.exists());
    let caller = f.tool(
        "cito_status",
        json!({}),
        json!({"claudeSessionId":"11111111-1111-4111-8111-111111111111","cwd":"/repo"}),
    );
    assert_eq!(caller["ok"], true, "{caller}");
    shell(
        r#""$TEST_CITO" unlisten --claude 11111111-1111-4111-8111-111111111111; status=$?; exit "$status""#,
    );
    assert!(f
        .rows("SELECT * FROM local_listeners WHERE harness='claude' AND status='ACTIVE'")
        .is_empty());
}

#[test]
fn cross_harness_ancestor_rejects_hook_before_the_endpoint_lock() {
    use cito_native::support::FileLock;
    let f = Fixture::new(json!({}));
    // Prepare the normal hook-parent fixture, then launch it below another harness.
    let prepared = spawn_hook_parent(&f, &[]);
    f.stop(prepared);
    let app = f.dir.join("pi.mjs");
    fs::write(
        &app,
        r#"import {spawn} from 'node:child_process';
const child=spawn(process.execPath,[process.argv[2]],{stdio:['inherit','inherit','inherit']});
console.log(JSON.stringify({child:child.pid}));
process.on('SIGTERM',()=>{child.kill();process.exit()});
setInterval(()=>{},1000);
"#,
    )
    .unwrap();
    let parent = spawn_interactive(
        &f,
        "node",
        &[
            app.to_str().unwrap(),
            f.dir.join("claude.mjs").to_str().unwrap(),
        ],
        &[("TEST_HOOK", HOOK)],
    );
    wait(|| f.output(parent, false).contains("ready"));
    let pid = f
        .frames(parent)
        .into_iter()
        .find_map(|v| v["child"].as_u64())
        .unwrap();
    let binding = f.state.join(format!("claude/endpoints/{pid}.json"));
    let lock = FileLock::acquire(&binding.with_extension("lock")).unwrap();
    cito_native::support::atomic_write(&f.state.join(format!("hook-request-{pid}")), json!({"mode":"direct","input":{"hook_event_name":"SessionStart","session_id":"descendant-session","cwd":"/repo"}}).to_string().as_bytes()).unwrap();
    let result = f.state.join(format!("hook-result-{pid}"));
    wait(|| result.exists());
    let result: Value = read_json(result);
    assert_eq!(result, json!({"out":"{}\n","err":""}));
    assert!(!binding.exists());
    assert!(!f.state.join("claude/aliases").exists());
    drop(lock);
    f.stop(parent);
}

#[test]
fn claude_probe_rejection_supersedes_a_valid_cached_binding() {
    let f = Fixture::new(json!({}));
    let process = spawn_hook_parent(&f, &[]);
    let pid = f.pid(process);
    parent_hook(
        &f,
        process,
        json!({"hook_event_name":"SessionStart","session_id":"live-session","cwd":"/repo"}),
    );
    let binding = f.state.join(format!("claude/endpoints/{pid}.json"));
    assert!(binding.exists());
    let request =
        json!({"op":"probe","endpoint_pid":pid,"session_id":"live-session","cwd":"/repo"});
    // No bridge: prove the binding really is sufficient for the old fallback.
    assert_eq!(f.plugin(CLAUDE, request.clone())["status"], "alive");
    fs::create_dir_all(f.state.join("sockets")).unwrap();
    let listener =
        UnixListener::bind(f.state.join(format!("sockets/claude-pid-{pid}.sock"))).unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = bridge_request(&listener);
        writeln!(
            stream,
            "{}",
            json!({"ok":false,"error":"DELIVERY_FAILED","message":"Cannot persist bridge identity"})
        )
        .unwrap();
        let (mut stream, _) = bridge_request(&listener);
        writeln!(stream, "{}", json!({"ok":false,"message":"Session closed"})).unwrap();
    });
    let transient = f.plugin(CLAUDE, request.clone());
    assert_eq!(transient["status"], "transient_error", "{transient}");
    assert!(
        binding.exists(),
        "Transient bridge I/O failure erased the hook binding"
    );
    let rejected = f.plugin(CLAUDE, request);
    server.join().unwrap();
    assert_eq!(rejected["status"], "transient_error", "{rejected}");
    assert_eq!(rejected["reason"], "Session closed", "{rejected}");
    assert!(!binding.exists());
    let stale = f.plugin(
        CLAUDE,
        json!({"op":"probe","endpoint_pid":pid,"process_identity":{"started_at":"previous"}}),
    );
    assert_eq!(stale["status"], "closed_definitive", "{stale}");
}

fn socket(path: &std::path::Path, request: Value) -> Value {
    let mut stream = UnixStream::connect(path).unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    writeln!(stream, "{request}").unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

#[test]
fn claude_transcript_fallback_requires_uuid_separator_positions() {
    let _discovery = discovery_serial();
    let f = Fixture::new(json!({}));
    let project = f.home.join(".claude/projects/-example-workspace");
    fs::create_dir_all(&project).unwrap();
    let invalid = project.join(format!("{}.jsonl", "f".repeat(36)));
    fs::write(&invalid, "").unwrap();
    let request = json!({"op":"resolve_caller","cwd":"/example-workspace","cli_cmd":"listen","http_transport":true});
    assert_eq!(f.plugin(CLAUDE, request.clone())["ok"], false);
    let sid = "11111111-1111-1111-1111-111111111111";
    fs::rename(invalid, project.join(format!("{sid}.jsonl"))).unwrap();
    assert_eq!(f.plugin(CLAUDE, request)["caller"]["session_id"], sid);
}

#[test]
fn claude_cli_transcript_requires_a_selected_or_enclosing_harness() {
    let _discovery = discovery_serial();
    let mut f = Fixture::new(json!({}));
    let project = f.home.join(".claude/projects/-repo");
    fs::create_dir_all(&project).unwrap();
    let sid = "11111111-1111-4111-8111-111111111111";
    fs::write(project.join(format!("{sid}.jsonl")), "").unwrap();
    let neutral = spawn_named_cat(&f, "terminal");
    let req = json!({"op":"resolve_caller","cli_cmd":"send","cwd":"/repo",
        "meta":{"_stdio":{"endpoint_pid":f.pid(neutral)}}});
    let rejected = f.plugin(CLAUDE, req.clone());
    assert_eq!(rejected["error_code"], "BINDING_REQUIRED", "{rejected}");
    assert!(rejected["caller"].is_null());
    let mut selected = req.clone();
    selected["_meta"]["expected_harness"] = json!("claude");
    assert_eq!(f.plugin(CLAUDE, selected)["caller"]["session_id"], sid);
    f.env.insert("CLAUDE_SESSION_ID".into(), "explicit".into());
    assert_eq!(f.plugin(CLAUDE, req)["caller"]["session_id"], "explicit");
    f.env.remove("CLAUDE_SESSION_ID");
    let reply = resolve_from_shell(&f, CLAUDE, &["claude"], "/repo".as_ref());
    assert_eq!(reply["caller"]["session_id"], sid, "{reply}");
    assert!(reply["caller"]["endpoint_pid"].is_null());
}

#[test]
fn claude_hook_special_path_runs_as_one_shell_word_and_is_removed() {
    let f = Fixture::new(json!({}));
    let dir = f.dir.join("Alice's $(echo example) plugin");
    script(
        &dir.join("bin/cito-claude-hook"),
        "#!/bin/sh\nprintf '%s\\n' \"$CITO_STATE_DIR\" \"$CITO_CONFIG_PATH\"\n",
    );
    let call = |op| f.plugin(CLAUDE, json!({"op":op,"plugin_dir":dir}));
    assert_eq!(call("setup_apply")["ok"], true);
    let settings = f.home.join(".claude/settings.json");
    let read = || read_json(&settings);
    let configured = read();
    let cmd = configured["hooks"]["Stop"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    let shell = format!("unset CITO_STATE_DIR CITO_CONFIG_PATH; {cmd}");
    let (ok, out, err) = f.command("/bin/sh", &["-c", &shell], "");
    assert!(ok, "{err}");
    assert_eq!(
        out,
        format!("{}\n{}\n", f.state.display(), f.config.display())
    );
    assert_eq!(call("setup_inspect")["configured"], true);
    assert_eq!(call("setup_apply")["ok"], true);
    assert_eq!(read(), configured);
    assert_eq!(call("setup_remove")["ok"], true);
    assert!(read().get("hooks").is_none());
}

#[test]
fn claude_probe_resolves_hook_only_sessions_and_drain_read_failure_preserves_alias() {
    let _discovery = discovery_serial();
    let f = Fixture::new(json!({}));
    let endpoint = spawn_hook_parent(&f, &[]);
    let transcripts = f.home.join(".claude/projects/-repo");
    fs::create_dir_all(&transcripts).unwrap();
    let sid = "11111111-1111-1111-1111-111111111111";
    fs::write(
        transcripts.join(format!("{sid}.jsonl")),
        b"{\"type\":\"custom-title\",\"customTitle\":\"Hook transcript title\"}\n",
    )
    .unwrap();
    parent_hook(
        &f,
        endpoint,
        json!({"hook_event_name":"SessionStart","session_id":sid,"cwd":"/repo"}),
    );
    assert!(!f
        .state
        .join(format!("sockets/claude-pid-{}.sock", f.pid(endpoint)))
        .exists());
    for (expected, status) in [(sid, "alive"), ("old-session", "switched")] {
        let result = f.plugin(
            CLAUDE,
            json!({"op":"probe","session_id":expected,"cwd":"/repo","endpoint_pid":f.pid(endpoint)}),
        );
        assert_eq!(result["status"], status, "{result}");
    }
    let wakes = f.state.join("claude/wakes");
    fs::create_dir_all(&wakes).unwrap();
    fs::create_dir_all(f.state.join("claude/aliases")).unwrap();
    fs::write(f.state.join("claude/aliases").join(sid), b"claude-123").unwrap();
    let stale = f.plugin(CLAUDE, json!({"op":"probe","session_id":"claude-123","cwd":"/repo","endpoint_pid":f.pid(endpoint)}));
    assert_eq!(stale["current_session_id"], sid, "{stale}");
    let fallback = format!("claude-{}", f.pid(endpoint));
    fs::write(f.state.join("claude/aliases").join(sid), &fallback).unwrap();
    let aliased = f.plugin(
        CLAUDE,
        json!({"op":"probe","session_id":fallback,"cwd":"/repo","endpoint_pid":f.pid(endpoint)}),
    );
    assert_eq!(aliased["status"], "alive", "{aliased}");
    let mut request = json!({"op":"resolve_caller","require_open":false,"endpoint_pid":f.pid(endpoint),"cwd":"/repo","explicit_session_id":sid,"meta":{"expected_harness":"claude","expected_session_id":fallback}});
    let resolved = f.plugin(CLAUDE, request.clone());
    assert_eq!(resolved["caller"]["session_id"], fallback, "{resolved}");
    assert_eq!(resolved["caller"]["title"], "Hook transcript title");
    request["cached_caller"] = resolved["caller"].clone();
    // A fresh resolution would now observe a different title.
    fs::remove_file(transcripts.join(format!("{sid}.jsonl"))).unwrap();
    request["meta"] = json!({"expected_session_id":sid});
    assert_eq!(
        f.plugin(CLAUDE, request.clone())["caller"],
        resolved["caller"]
    );
    request["meta"]["expected_session_id"] = json!("different-session");
    assert_eq!(f.plugin(CLAUDE, request)["error_code"], "INVALID_INPUT");
    let alias = wakes.join(format!("{fallback}.jsonl"));
    fs::write(
        &alias,
        "{\"batch_id\":\"alias\",\"content\":\"keep alias\",\"tracked\":false}\n",
    )
    .unwrap();
    let broken = wakes.join(format!("{sid}.jsonl.draining-0"));
    fs::create_dir(&broken).unwrap();
    let failed = hook_from_parent(
        &f,
        endpoint,
        json!({"hook_event_name":"UserPromptSubmit","session_id":sid,"cwd":"/repo"}),
        "direct",
    );
    assert_eq!(
        serde_json::from_str::<Value>(failed["out"].as_str().unwrap()).unwrap(),
        json!({})
    );
    assert!(
        failed["err"]
            .as_str()
            .unwrap()
            .starts_with("cito-claude-hook:"),
        "{failed}"
    );
    assert!(alias.exists());
    assert!(broken.exists());
    fs::remove_dir(broken).unwrap();
    let result = parent_hook(
        &f,
        endpoint,
        json!({"hook_event_name":"UserPromptSubmit","session_id":sid,"cwd":"/repo"}),
    );
    assert_eq!(
        result["hookSpecificOutput"]["additionalContext"],
        "keep alias"
    );
    assert!(
        alias.exists(),
        "Unconfirmed ACK continuation keeps the durable entry"
    );
    let row: Value = serde_json::from_str(fs::read_to_string(&alias).unwrap().trim()).unwrap();
    assert_eq!(row["output_delivered"], true);
    assert_eq!(
        parent_hook(
            &f,
            endpoint,
            json!({"hook_event_name":"UserPromptSubmit","session_id":sid,"cwd":"/repo"})
        ),
        json!({})
    );
}
#[test]
fn claude_setup_preserves_foreign_hooks_and_installs_absolute_paths() {
    let f = Fixture::new(json!({}));
    let path = f.home.join(".claude/settings.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path,json!({"theme":"dark","hooks":{"Stop":[{"hooks":[{"type":"command","command":"/old/cito-claude-hook"},{"type":"command","command":"keep"}]}]},"mcpServers":{"cito":{"command":"/old/cito-mcp","env":{"CITO_CLAUDE_CHANNEL":"1"}}}}).to_string()).unwrap();
    let registration = f.home.join(".claude.json");
    let foreign = json!({"projects":{"/repo":{"mcpServers":{"other":{"command":"project-server"}}}},"mcpServers":{"other":{"command":"user-server"}}});
    fs::write(&registration, foreign.to_string()).unwrap();
    assert_eq!(f.plugin(CLAUDE, json!({"op":"setup_apply"}))["ok"], true);
    let v: Value = read_json(&path);
    assert!(
        v.get("mcpServers").is_none(),
        "Legacy registration must be removed"
    );
    let mut servers = read_json(&registration);
    assert_eq!(
        servers["mcpServers"]
            .as_object_mut()
            .unwrap()
            .remove("cito")
            .unwrap()["command"],
        json!(f.state.join("bin/cito-mcp"))
    );
    assert_eq!(servers, foreign);
    let hook = f.state.join("runtime/plugins/claude/bin/cito-claude-hook");
    let stop = v["hooks"]["Stop"].as_array().unwrap();
    assert_eq!(stop[0]["hooks"][0]["command"], "/old/cito-claude-hook");
    let command = stop[1]["hooks"][0]["command"].as_str().unwrap();
    assert!(command.starts_with("CITO_STATE_DIR="), "{command}");
    assert!(command.contains(" CITO_CONFIG_PATH="), "{command}");
    assert!(command.ends_with(hook.to_str().unwrap()), "{command}");
    assert_eq!(f.plugin(CLAUDE, json!({"op":"setup_remove"}))["ok"], true);
    let v: Value = read_json(path);
    assert_eq!(
        v,
        json!({"theme":"dark","hooks":{"Stop":[{"hooks":[{"type":"command","command":"/old/cito-claude-hook"},{"type":"command","command":"keep"}]}]}})
    );
    assert_eq!(read_json(&registration), foreign);
    let mut conflict = foreign;
    conflict["mcpServers"]["cito"] = json!({"command":"/opt/sample/cito-mcp"});
    fs::write(&registration, conflict.to_string()).unwrap();
    assert_eq!(
        f.plugin(CLAUDE, json!({"op":"setup_apply"}))["actions"][0]["status"],
        "conflict"
    );
    assert_eq!(f.plugin(CLAUDE, json!({"op":"setup_remove"}))["ok"], true);
    assert_eq!(read_json(registration), conflict);
}
#[test]
fn claude_flock_torn_lines_concurrent_drain_and_passive_stop() {
    let f = Fixture::new(json!({}));
    let queue = f.state.join("claude/wakes/session-a.jsonl");
    fs::create_dir_all(queue.parent().unwrap()).unwrap();
    fs::write(&queue, b"{\"batch_id\":\"torn\",\"content\":\"\xe2\x82").unwrap();
    // Bounded four-way concurrency exercises the file lock without creating a process storm.
    let parent = spawn_hook_parent(&f, &[]);
    let hook = |event| {
        parent_hook(
            &f,
            parent,
            json!({"hook_event_name":event,"session_id":"session-a","cwd":"/repo"}),
        )
    };
    let mut contexts = String::new();
    for chunk in 0..6 {
        let mut children = Vec::new();
        for i in chunk * 4..chunk * 4 + 4 {
            let p = f.spawn(CLAUDE, &[], &[]);
            f.send(p,json!({"op":"wake","state_dir":f.state,"env":f.env,"session_id":"session-a","batch_id":format!("b-{i}"),"text":format!("token-{i:03}"),"wake":false}));
            f.eof(p);
            children.push(p);
        }
        let result = hook("UserPromptSubmit");
        contexts.push_str(
            result["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap_or(""),
        );
        for p in children {
            wait(|| f.exited(p));
            f.stop(p);
        }
    }
    let result = hook("Stop");
    assert_eq!(
        result,
        json!({}),
        "Passive entries must be invisible on Stop"
    );
    let result = hook("UserPromptSubmit");
    contexts.push_str(
        result["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or(""),
    );
    for i in 0..24 {
        assert_eq!(
            contexts.matches(&format!("token-{i:03}")).count(),
            1,
            "{contexts}"
        );
    }
    f.plugin(CLAUDE,json!({"op":"wake","session_id":"session-a","batch_id":"passive","text":"next prompt","wake":false}));
    let mut request = json!({"op":"wake","session_id":"session-a","batch_id":"wake","text":"continue","wake":true});
    let queued = f.plugin(CLAUDE, request.clone());
    assert_eq!(queued["outcome"], "delivered_unconfirmed");
    assert_eq!(queued["queue_written"], true);
    assert_eq!(queued["queue_confirmed"], true);
    assert_eq!(
        hook("Stop"),
        json!({"decision":"block","reason":"continue"})
    );
    assert_eq!(
        hook("UserPromptSubmit")["hookSpecificOutput"]["additionalContext"],
        "next prompt"
    );
    request["queue_written"] = queued["queue_written"].clone();
    request["queue_confirmed"] = queued["queue_confirmed"].clone();
    assert_eq!(f.plugin(CLAUDE, request), queued);
    assert_eq!(hook("Stop"), json!({}));
    assert!(
        !f.state.join("state.sqlite").exists(),
        "Standalone delivery and ACK retries must not create a local database"
    );
}
#[test]
fn claude_offline_hook_retires_output_only_after_identity_bound_durable_ack() {
    let f = Fixture::new(json!({}));
    let local = cito_native::core::state::LocalState::open(&f.state).unwrap();
    local.db.execute("INSERT INTO local_listeners(hub,listener_id,principal_id,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status,hub_url,binding_generation) VALUES('work','c_offline','none#alice','alice','host','laptop','claude','session-a','/repo','Work','','workspace','ACTIVE','https://hub.example.com',1); INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,batch_id,queue_written,queue_confirmed,hub_url,principal_id) VALUES('work','offline-signal','c_offline',1,1,'bob','desktop','','Delivered exactly once','now',9999999999999,'DISPATCHED','offline-batch',1,1,'https://hub.example.com','none#alice')",&[]).unwrap();
    local.db.execute("CREATE TRIGGER reject_ack BEFORE INSERT ON pending_hub_acks BEGIN SELECT RAISE(ABORT, 'Injected ACK failure'); END", &[]).unwrap();
    assert_eq!(f.plugin(CLAUDE,json!({"op":"wake","session_id":"session-a","batch_id":"offline-batch","text":"Delivered exactly once","wake":false,"signals":[{"hub":"work"}]}))["outcome"], "delivered_unconfirmed");
    let queue = f.state.join("claude/wakes/session-a.jsonl");
    let original = fs::read_to_string(&queue).unwrap();
    assert_eq!(f.plugin(CLAUDE,json!({"op":"wake","session_id":"session-a","batch_id":"standalone","text":"Standalone context","wake":false}))["outcome"], "delivered_unconfirmed");
    let parent = spawn_hook_parent(&f, &[]);
    let hook = || {
        parent_hook(
            &f,
            parent,
            json!({"hook_event_name":"UserPromptSubmit","session_id":"session-a","cwd":"/repo"}),
        )
    };
    local
        .db
        .execute("PRAGMA journal_mode=DELETE; BEGIN EXCLUSIVE", &[])
        .unwrap();
    let during_lock = hook();
    local.db.execute("ROLLBACK", &[]).unwrap();
    assert_eq!(
        during_lock["hookSpecificOutput"]["additionalContext"],
        "Standalone context"
    );
    let after_lock = fs::read_to_string(&queue).unwrap();
    let (tracked, standalone) = after_lock.split_once('\n').unwrap();
    assert_eq!(tracked, original.trim_end_matches('\n'));
    let standalone: Value = serde_json::from_str(standalone).unwrap();
    assert_eq!(standalone["batch_id"], "standalone");
    assert_eq!(standalone["output_delivered"], true);

    let output = hook();
    assert_eq!(
        output["hookSpecificOutput"]["additionalContext"],
        "Delivered exactly once"
    );
    assert!(local
        .db
        .query("SELECT * FROM pending_hub_acks", &[])
        .unwrap()
        .is_empty());
    let marked = fs::read_to_string(&queue).unwrap();
    let tracked: Value = serde_json::from_str(marked.lines().next().unwrap()).unwrap();
    assert_eq!(tracked["batch_id"], "offline-batch");
    assert_eq!(tracked["output_delivered"], true);
    local.db.execute("DROP TRIGGER reject_ack", &[]).unwrap();
    assert_eq!(hook(), json!({}));
    let acks = local
        .db
        .query("SELECT * FROM pending_hub_acks", &[])
        .unwrap();
    assert_eq!(acks.len(), 1);
    assert_eq!(acks[0]["hub_url"], "https://hub.example.com");
    assert_eq!(acks[0]["principal_id"], "none#alice");
    assert_eq!(acks[0]["signal_id"], "offline-signal");
    assert_eq!(read_json(&queue), standalone);
    assert_eq!(hook(), json!({}));
}

#[test]
fn claude_hook_delivers_standalone_once_when_mixed_queue_database_is_invalid() {
    let f = Fixture::new(json!({}));
    let queue = f.state.join("claude/wakes/session-a.jsonl");
    assert_eq!(f.plugin(CLAUDE,json!({"op":"wake","session_id":"session-a","batch_id":"tracked","text":"Tracked context","signals":[{"hub":"work"}]}))["outcome"], "delivered_unconfirmed");
    let tracked = fs::read_to_string(&queue).unwrap();
    assert_eq!(f.plugin(CLAUDE,json!({"op":"wake","session_id":"session-a","batch_id":"standalone","text":"Standalone context"}))["outcome"], "delivered_unconfirmed");
    fs::write(f.state.join("state.sqlite"), [0; 512]).unwrap();

    let parent = spawn_hook_parent(&f, &[]);
    let hook = || {
        let result = hook_from_parent(
            &f,
            parent,
            json!({"hook_event_name":"UserPromptSubmit","session_id":"session-a","cwd":"/repo"}),
            "direct",
        );
        serde_json::from_str::<Value>(result["out"].as_str().unwrap()).unwrap()
    };
    assert_eq!(
        hook(),
        json!({"hookSpecificOutput":{"hookEventName":"UserPromptSubmit","additionalContext":"Standalone context"}})
    );
    assert!(fs::read_to_string(&queue).unwrap().starts_with(&tracked));
    assert_eq!(hook(), json!({}));
    assert!(fs::read_to_string(&queue).unwrap().starts_with(&tracked));
}

#[test]
fn claude_hook_context_only_shows_unread_current_membership() {
    let f = Fixture::new(json!({}));
    let local = cito_native::core::state::LocalState::open(&f.state).unwrap();
    local.db.execute("INSERT INTO local_listeners(hub,listener_id,principal_id,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status,hub_url,binding_generation) VALUES('work','c_hook','none#alice','alice','host','laptop','claude','session-a','/repo','Work','','workspace','ACTIVE','https://hub.example.com',1)", &[]).unwrap();
    let parent = spawn_hook_parent(&f, &[]);
    for (i, event) in ["SessionStart", "UserPromptSubmit"].into_iter().enumerate() {
        for (j, (reason, principal, generation, acknowledged)) in [
            ("already read", "none#alice", 1, json!(1)),
            ("different principal", "none#bob", 1, Value::Null),
            ("different generation", "none#alice", 2, Value::Null),
            ("new context", "none#alice", 1, Value::Null),
        ]
        .into_iter()
        .enumerate()
        {
            let batch = format!("batch-{i}-{j}");
            local.db.execute("INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,batch_id,queue_written,queue_confirmed,hub_url,principal_id,acknowledged_at_ms) VALUES('work',?,'c_hook',?,?,'bob','desktop','',?,'now',9999999999999,'DISPATCHED',?,1,1,'https://hub.example.com',?,?)", &[json!(batch),json!(4*i+j+1),json!(generation),json!(reason),json!(batch),json!(principal),acknowledged]).unwrap();
            assert_eq!(f.plugin(CLAUDE,json!({"op":"wake","session_id":"session-a","batch_id":batch,"text":reason,"wake":false,"signals":[{"hub":"work"}]}))["outcome"], "delivered_unconfirmed");
        }
        let output = parent_hook(
            &f,
            parent,
            json!({"hook_event_name":event,"session_id":"session-a","cwd":"/repo"}),
        );
        assert_eq!(
            output,
            json!({"hookSpecificOutput":{"hookEventName":event,"additionalContext":"new context"}})
        );
        assert!(!f.state.join("claude/wakes/session-a.jsonl").exists());
        let acked = local
            .db
            .query(
                "SELECT signal_id FROM pending_hub_acks ORDER BY signal_id",
                &[],
            )
            .unwrap();
        let expected: Vec<_> = (0..=i)
            .map(|n| json!({"signal_id":format!("batch-{n}-3")}))
            .collect();
        assert_eq!(acked, expected);
    }
}

// Submit without waiting so the test can service the hook's ACK connections.
fn submit_ack_hook(f: &Fixture, parent: usize) -> PathBuf {
    let pid = f.pid(parent);
    let result = f.state.join(format!("hook-result-{pid}"));
    let _ = fs::remove_file(&result);
    cito_native::support::atomic_write(
        &f.state.join(format!("hook-request-{pid}")),
        json!({"mode":"direct","input":{"hook_event_name":"UserPromptSubmit","session_id":"session-a","cwd":"/repo"}}).to_string().as_bytes(),
    )
    .unwrap();
    result
}

#[test]
fn claude_hook_routes_alias_and_session_acks_and_requires_confirmed_counts() {
    use std::net::TcpListener;
    let mut f = Fixture::new(json!({}));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    f.env.insert(
        "CITO_DAEMON_PORT".into(),
        listener.local_addr().unwrap().port().to_string(),
    );
    fs::create_dir_all(f.state.join("claude/aliases")).unwrap();
    fs::write(f.state.join("claude/aliases/session-a"), "claude-42\n").unwrap();
    for (sid, batch, text) in [
        ("claude-42", "alias-batch", "alias wake"),
        ("session-a", "sid-batch", "session wake"),
    ] {
        f.plugin(
            CLAUDE,
            json!({"op":"wake","session_id":sid,"batch_id":batch,"text":text,"wake":false,"signals":[{"signal_id":"first"},{"signal_id":"second"}]}),
        );
    }
    let parent = spawn_hook_parent(&f, &[]);
    for confirmed in [false, true] {
        let result = submit_ack_hook(&f, parent);
        for (sid, batch) in [("claude-42", "alias-batch"), ("session-a", "sid-batch")] {
            wait_for_connection(&listener);
            let (mut stream, _) = listener.accept().unwrap();
            let request: Value =
                serde_json::from_slice(&read_mock_request(&stream).unwrap().body).unwrap();
            assert_eq!(request["params"]["_meta"]["claudeSessionId"], sid);
            assert_eq!(request["params"]["arguments"]["ack_ids"], json!([batch]));
            let response = json!({"jsonrpc":"2.0","id":1,"result":{"isError":false,"content":[{"type":"text","text":json!({"ok":true,"acknowledged_count":if confirmed{2}else{1}}).to_string()}]}}).to_string();
            reply_mock_http(
                &mut stream,
                "200 OK",
                "application/json",
                response.as_bytes(),
            )
            .unwrap();
        }
        wait(|| result.exists());
        assert_eq!(read_json(result)["err"], "");
        for sid in ["claude-42", "session-a"] {
            let path = f.state.join(format!("claude/wakes/{sid}.jsonl"));
            assert_eq!(path.exists(), !confirmed);
            if !confirmed {
                assert!(fs::read_to_string(path)
                    .unwrap()
                    .contains("\"output_delivered\":true"));
            }
        }
    }
}
#[test]
fn claude_hook_ack_prefers_environment_daemon_port_over_config() {
    use std::{net::TcpListener, time::Duration};

    let mut f = Fixture::new(json!({}));
    let environment = TcpListener::bind("127.0.0.1:0").unwrap();
    let configured = TcpListener::bind("127.0.0.1:0").unwrap();
    environment.set_nonblocking(true).unwrap();
    configured.set_nonblocking(true).unwrap();
    f.env.insert(
        "CITO_DAEMON_PORT".into(),
        format!(" {} ", environment.local_addr().unwrap().port()),
    );
    fs::write(
        &f.config,
        json!({"daemonPort":configured.local_addr().unwrap().port()}).to_string(),
    )
    .unwrap();
    f.plugin(CLAUDE, json!({"op":"wake","session_id":"session-a","batch_id":"ack-port","text":"pending","wake":false}));
    let parent = spawn_hook_parent(&f, &[]);
    let result = submit_ack_hook(&f, parent);
    let mut connection = None;
    wait(|| match environment.accept() {
        Ok((stream, _)) => {
            connection = Some(stream);
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
            assert!(
                !result.exists(),
                "hook exited without acknowledging to CITO_DAEMON_PORT: {:?}",
                fs::read_to_string(&result)
            );
            false
        }
        Err(e) => panic!("environment listener: {e}"),
    });
    let mut stream = connection.unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let request = read_mock_request(&stream).unwrap();
    assert_eq!(request.line, "POST /mcp HTTP/1.1");
    let ack: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(
        ack,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"cito_inbox","arguments":{"ack_all":false,"ack_ids":["ack-port"]},"_meta":{"claudeSessionId":"session-a","cwd":"/repo"}}})
    );
    reply_mock_http(&mut stream, "200 OK", "application/json", b"{}").unwrap();
    wait(|| result.exists());
    let hook = read_json(result);
    assert_eq!(
        serde_json::from_str::<Value>(hook["out"].as_str().unwrap()).unwrap(),
        json!({"hookSpecificOutput":{"hookEventName":"UserPromptSubmit","additionalContext":"pending"}})
    );
    assert_eq!(hook["err"], "");
    assert!(matches!(configured.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
}
#[test]
fn claude_sidecar_socket_dedup_session_fencing_and_eof_cleanup() {
    let f = Fixture::new(json!({}));
    let endpoint_script = f.dir.join("claude.mjs");
    fs::write(
        &endpoint_script,
        "console.log('ready'); setInterval(()=>{},1000)",
    )
    .unwrap();
    let endpoint_process =
        spawn_ready_harness(&f, "node", &[endpoint_script.to_str().unwrap()], &[]);
    let endpoint = f.pid(endpoint_process);
    let path = f.state.join(format!("sockets/claude-pid-{endpoint}.sock"));
    let request =
        json!({"op":"stdio_sidecar","state_dir":f.state,"endpoint_pid":endpoint,"cwd":"/repo"});
    let (ok, stdout, stderr) = f.command(CLAUDE, &[], &request.to_string());
    assert!(ok, "{stderr}");
    let malformed: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(malformed["error_code"], "INVALID_INPUT", "{malformed}");
    assert!(!path.exists());
    let invalid = f.spawn(CLAUDE, &[], &[]);
    f.send(invalid,json!({"op":"stdio_sidecar","state_dir":f.state,"endpoint_pid":endpoint,"explicit_session_id":"bad/id","cwd":"/repo"}));
    wait(|| f.exited(invalid));
    f.stop(invalid);
    assert!(f
        .output(invalid, true)
        .contains("Invalid session identifier"));
    assert!(!path.exists());
    let p = f.spawn(CLAUDE, &[], &[]);
    let mut env = f.env.clone();
    env.insert("CLAUDE_SESSION_ID".into(), "session-a".into());
    f.send(p,json!({"op":"stdio_sidecar","state_dir":f.state,"env":env,"endpoint_pid":endpoint,"cwd":"/repo"}));
    wait(|| f.frames_for(p, "ready").next().is_some());
    assert_eq!(
        f.frames(p)[0]["capabilities_patch"]["experimental"]["claude/channel"],
        json!({})
    );
    let mut partial = UnixStream::connect(&path).unwrap();
    partial.write_all(b"{\"op\":").unwrap();
    assert_eq!(
        cito_native::support::socket_call(&path, &json!({"op":"identify"})).unwrap()["session_id"],
        "session-a",
        "An incomplete peer frame must not delay identify past its deadline"
    );
    drop(partial);

    let mut fragmented = UnixStream::connect(&path).unwrap();
    fragmented
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    fragmented
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    fragmented.write_all(&[b' '; 8192]).unwrap();
    fragmented
        .write_all(b"{\"op\":\"ping\",\"id\":1}\n")
        .unwrap();
    fragmented.shutdown(std::net::Shutdown::Write).unwrap();
    let mut response = String::new();
    BufReader::new(fragmented).read_line(&mut response).unwrap();
    assert!(response.ends_with('\n'));
    assert_eq!(
        serde_json::from_str::<Value>(&response).unwrap(),
        json!({"ok":true,"id":1})
    );

    for badge in [json!("◉ Cito · 2"), Value::Null] {
        let response = socket(
            &path,
            json!({"op":"status","session_id":"session-a","badge":badge}),
        );
        assert_eq!(response, json!({"ok":false,"error":"UNSUPPORTED"}));
    }
    assert!(!f.state.join("claude/badges").exists());
    let deadline = || cito_native::support::now_ms() + 10_000;
    let frame = json!({"op":"deliver","session_id":"session-a","batch_id":"batch","content":"literal <card>","wake":true,"signals":[{"signal_id":"a"},{"signal_id":"b"}],"deadline_ms":deadline()});
    let uds_path = f.dir.join("expired.sock");
    let uds = UnixListener::bind(&uds_path).unwrap();
    uds.set_nonblocking(true).unwrap();
    for op in ["deliver", "deliver_uds"] {
        let expired = json!({"op":op,"session_id":"session-a","batch_id":"expired","content":"Must not be delivered","messaging_socket":uds_path,"deadline_ms":cito_native::support::now_ms()});
        assert_eq!(socket(&path, expired)["error"], "DEADLINE_EXPIRED");
    }
    assert_eq!(
        uds.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(!f.state.join("claude/wakes/session-a.jsonl").exists());
    assert!(!f.state.join("claude/uds-receipts/session-a.json").exists());
    assert_eq!(socket(&path, frame.clone())["deduplicated"], false);
    assert_eq!(socket(&path, frame.clone())["deduplicated"], true);
    // A draining file still suppresses a retry after the sidecar restarts.
    let queue = f.state.join("claude/wakes/session-a.jsonl");
    let draining = queue.with_extension("jsonl.draining-prior");
    fs::rename(&queue, &draining).unwrap();
    f.eof(p);
    wait(|| f.exited(p));
    let p = f.spawn(CLAUDE, &[], &[]);
    f.send(p,json!({"op":"stdio_sidecar","state_dir":f.state,"env":env,"endpoint_pid":endpoint,"cwd":"/repo"}));
    wait(|| f.frames_for(p, "ready").next().is_some());
    let mut replay = frame;
    replay["deadline_ms"] = json!(deadline());
    assert_eq!(socket(&path, replay)["deduplicated"], true);
    assert!(!queue.exists());
    fs::rename(draining, queue).unwrap();
    let queued: Value = serde_json::from_str(
        fs::read_to_string(f.state.join("claude/wakes/session-a.jsonl"))
            .unwrap()
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(queued["expected_ack_count"], 2);
    let wake=f.plugin(CLAUDE,json!({"op":"wake","endpoint_pid":endpoint,"session_id":"session-a","batch_id":"host-batch","text":"Host batch","signals":[{"signal_id":"c"},{"signal_id":"d"},{"signal_id":"e"}]}));
    assert_eq!(wake["outcome"], "delivered_unconfirmed", "{wake}");
    let queued: Value = serde_json::from_str(
        fs::read_to_string(f.state.join("claude/wakes/session-a.jsonl"))
            .unwrap()
            .lines()
            .last()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(queued["expected_ack_count"], 3);
    assert_eq!(
        socket(
            &path,
            json!({"op":"deliver","session_id":"other","batch_id":"batch","content":"stale","wake":true})
        )["error"],
        "SESSION_MISMATCH"
    );
    assert_eq!(
        fs::read_to_string(f.state.join("claude/wakes/session-a.jsonl"))
            .unwrap()
            .lines()
            .count(),
        2
    );
    // Escapes put the serialized frame over 1 MiB, though the content alone fits.
    let content = "a".repeat(1_048_300) + &"\"".repeat(200);
    let deliver = |batch, text: &str| {
        socket(
            &path,
            json!({"op":"deliver","session_id":"session-a","batch_id":batch,"content":text,"deadline_ms":deadline()}),
        )
    };
    assert_eq!(deliver("large", &content)["delivered"], true);
    assert_eq!(deliver("sentinel", "after large wake")["delivered"], true);
    wait(|| {
        f.frames(p)
            .iter()
            .any(|v| v["params"]["meta"]["batch_id"] == "sentinel")
    });
    assert!(f
        .output(p, false)
        .lines()
        .all(|line| line.len() < 1_048_576));
    assert!(
        fs::read_to_string(f.state.join("claude/wakes/session-a.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .any(|v| v["batch_id"] == "large" && v["content"] == content)
    );
    f.eof(p);
    wait(|| f.exited(p));
    assert!(!path.exists());
    for signal in [libc::SIGINT, libc::SIGTERM] {
        let p = f.spawn(CLAUDE, &[], &[]);
        let mut env = f.env.clone();
        env.insert("CLAUDE_SESSION_ID".into(), "signal-session".into());
        f.send(p,json!({"op":"stdio_sidecar","state_dir":f.state,"env":env,"endpoint_pid":endpoint,"cwd":"/repo"}));
        wait(|| f.frames_for(p, "ready").next().is_some());
        let started = std::time::Instant::now();
        f.signal(p, signal);
        wait(|| f.exited(p));
        assert!(started.elapsed() < std::time::Duration::from_millis(250));
        assert!(!path.exists());
    }
}

#[test]
fn sidecar_notifications_require_initialized_and_framing_failure_leaves_mcp_alive() {
    let f = Fixture::new(json!({}));
    let driver = f.dir.join("sidecar");
    script(
        &driver,
        r#"#!/usr/bin/env python3
import json, os, pathlib, sys, time
root = pathlib.Path(os.environ['TMPDIR'])
assert json.loads(input())['op'] == 'stdio_sidecar'
def emit(frame):
    print(json.dumps(frame), flush=True)
def notice(method, label):
    emit({'jsonrpc': '2.0', 'method': method, 'params': {'label': label}})
emit({'op': 'ready', 'capabilities_patch': {'experimental': {'sample/events': {}}}})
notice('notifications/sample/event', 'before')
notice('notifications/message', 'before')
emit({'jsonrpc': '2.0', 'id': 'barrier', 'method': 'ping'})
end = time.monotonic() + 10
while not (root / 'send-after').exists() and time.monotonic() < end:
    time.sleep(0.01)
notice('notifications/sample/event', 'after')
sys.stdout.buffer.write(b'\xff\n')
sys.stdout.buffer.flush()
if sys.stdin.read() == '':
    (root / 'sidecar-settled').touch()
"#,
    );
    install_provider_command(&f, "claude", json!([driver]));
    let mcp = f.spawn(NATIVE, &["mcp-stdio"], &[("CITO_CLAUDE_CHANNEL", "1")]);
    let request = |id, method| {
        f.send(
            mcp,
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":{}}),
        )
    };
    request(1, "initialize");
    wait(|| f.frames(mcp).iter().any(|v| v["id"] == "barrier"));
    assert!(f
        .frames(mcp)
        .iter()
        .all(|v| v["params"]["label"] != "before"));
    wait(|| {
        f.frames(mcp).iter().any(|v| {
            v["id"] == 1 && v["result"]["capabilities"]["experimental"]["sample/events"].is_object()
        })
    });
    f.send(
        mcp,
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    );
    request(2, "tools/list");
    wait(|| {
        f.frames(mcp)
            .iter()
            .any(|v| v["id"] == 2 && v["result"]["tools"].is_array())
    });
    fs::write(f.dir.join("send-after"), []).unwrap();
    wait(|| f.dir.join("sidecar-settled").exists());
    wait(|| {
        f.frames(mcp)
            .iter()
            .any(|v| v["params"]["label"] == "after")
    });
    assert!(f.output(mcp, true).contains("sidecar framing"));
    request(3, "tools/list");
    wait(|| {
        f.frames(mcp)
            .iter()
            .any(|v| v["id"] == 3 && v["result"]["tools"].is_array())
    });
    f.eof(mcp);
    wait(|| f.exited(mcp));
}

#[test]
fn staging_repairs_secondary_executables_without_content_changes() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new(json!({}));
    let plugin =
        cito_native::plugins::parse_manifest_dir(&root().join("plugins/claude"), true).unwrap();
    let stage = || cito_native::setup::ensure_single_plugin_staged(&f.state, &plugin).unwrap();
    stage();
    let helper = f.state.join("runtime/plugins/claude/bin/cito-claude-hook");
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!cito_native::setup::is_staged_plugin_intact(
        &f.state, &plugin
    ));
    stage();
    assert_ne!(
        fs::metadata(helper).unwrap().permissions().mode() & 0o111,
        0
    );
    assert!(cito_native::setup::is_staged_plugin_intact(
        &f.state, &plugin
    ));
}

#[test]
fn empty_and_unbound_hooks_are_silent_and_malformed_input_preserves_queue() {
    let f = Fixture::new(json!({}));
    for input in ["", "{\"hook_event_name\":\"Stop\",\"cwd\":\"/repo\"}\n"] {
        let (ok, out, err) = f.command(HOOK, &[], input);
        assert!(ok);
        assert_eq!(out, "{}\n");
        assert_eq!(err, "");
    }
    f.plugin(CLAUDE, json!({"op":"wake","session_id":"session-a","batch_id":"preserve","text":"pending","wake":true}));
    let queue = f.state.join("claude/wakes/session-a.jsonl");
    let before = fs::read(&queue).unwrap();
    let (ok, out, err) = f.command(HOOK, &[], "not-json\n");
    assert!(ok);
    assert_eq!(out, "{}\n");
    assert!(err.starts_with("cito-claude-hook:"));
    assert_eq!(fs::read(queue).unwrap(), before);
}
