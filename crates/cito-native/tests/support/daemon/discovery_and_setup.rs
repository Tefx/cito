use super::*;
use cito_native::core::hub::{HubEngine, HubServer};

#[cfg(not(target_os = "macos"))]
#[test]
fn reopen_ui_fails_fast_when_headless_without_an_override() {
    use std::time::{Duration, Instant};

    let f = Fixture::new(json!({}));
    f.daemon(&[("CITO_DISABLE_UI", "0")]);
    let start = Instant::now();
    let (status, receipt) = f
        .daemon_client()
        .http("/control", &json!({"op":"reopen_ui"}));
    assert!(start.elapsed() < Duration::from_secs(2), "{receipt}");
    assert_eq!(status, 400, "{receipt}");
    assert_eq!(receipt["error"], "UNAVAILABLE: UI is not connected");
    assert_eq!(http(f.port, "/health", None).1["ok"], true);
}

#[cfg(target_os = "macos")]
#[test]
fn cold_reopen_waits_for_ui_without_blocking_health() {
    let f = Fixture::new(json!({}));
    let ui = f.dir.join("companion");
    // Exercise actual spawn failure before making the signed helper available.
    fs::write(&ui, "not executable").unwrap();
    f.daemon(&[
        ("CITO_DISABLE_UI", "0"),
        ("CITO_UI_BINARY", ui.to_str().unwrap()),
    ]);
    let daemon = f.daemon_client();
    let open = std::thread::spawn(move || daemon.http("/control", &json!({"op":"reopen_ui"})));
    let (status, health) = http(f.port, "/health", None);
    assert_eq!((status, &health["ok"]), (200, &json!(true)));
    assert!(!open.is_finished());
    // Pause the successfully exec'd child before it consumes stdin. An attached
    // mailbox must neither complete the reopen nor block a separate /health call.
    let gate = f.home.join("resume-ui");
    assert!(
        f.command("/usr/bin/mkfifo", &[gate.to_str().unwrap()], "")
            .0
    );
    let mut resume = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(gate)
        .unwrap();
    std::os::unix::fs::symlink(
        root().join("bin/cito-ui-darwin-arm64"),
        f.home.join("real-ui"),
    )
    .unwrap();
    let ready = f.dir.join("ready");
    script(&ready, "#!/bin/sh\n: > \"$HOME/attached\"\nread -r go < \"$HOME/resume-ui\"\nexec \"$HOME/real-ui\"\n");
    fs::rename(ready, ui).unwrap();
    wait(|| f.home.join("attached").exists());
    assert_eq!(http(f.port, "/health", None).1["ok"], true);
    assert!(!open.is_finished());
    std::io::Write::write_all(&mut resume, b"go\n").unwrap();
    assert_eq!(open.join().unwrap(), (200, json!({"ok":true})));
}

#[test]
fn cli_unknown_flag_diagnostics_never_echo_inline_values() {
    let f = Fixture::new(json!({}));
    let flag = "--misspelled-token=dummy-secret-val";
    for args in [
        &[flag][..],
        &["find", flag],
        &["setup", flag],
        &["hub", flag],
        &["hub", "healthcheck", flag],
    ] {
        let (ok, stdout, stderr) = f.command(NATIVE, args, "");
        assert!(!ok, "{args:?}");
        assert!(
            stderr
                .trim_end()
                .ends_with("Unknown flag: --misspelled-token"),
            "{stderr}"
        );
        assert!(!stdout.contains("dummy-secret-val"), "{stdout}");
        assert!(!stderr.contains("dummy-secret-val"), "{stderr}");
    }
}

#[test]
fn cli_setup_status_preserves_exit_status_with_a_broken_stdout_pipe() {
    let f = Fixture::new(json!({}));
    let run = |args: &[&str], code| {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader); // No reader exists even for the first write.
        let output = f
            .command_builder(NATIVE, args)
            .stdout(writer)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(code), "{args:?}: {stderr}");
        assert!(!stderr.contains("panicked"), "{stderr}");
    };
    run(&["setup", "--status", "--json"], 0);
    run(&["setup", "--status"], 0);
    fs::write(&f.config, "not JSON").unwrap();
    run(&["setup", "--status", "--json"], 1);
}

#[test]
fn cli_setup_sets_and_clears_host_name_and_both_status_commands_report_precedence() {
    let mut f = Fixture::new(json!({"hubs":{"local":{"url":"local://"}}}));
    f.env.remove("CITO_HOST_NAME");
    let daemon = f.daemon(&[]);
    let os_name = cito_native::core::identity::os_host_name();
    let os_effective = os_name.strip_suffix(".local").unwrap_or(&os_name);
    let saved = || fs::read_to_string(&f.config).unwrap();
    let read_status = |f: &Fixture, args: &[&str]| {
        let (ok, out, err) = f.command(NATIVE, args, "");
        assert!(ok, "{args:?}: {err}");
        out
    };
    let check_status = |f: &Fixture,
                        effective: &str,
                        configured: Option<&str>,
                        environment: Option<&str>| {
        let expected = json!({
            "effective": effective,
            "configured": configured,
            "os_default": os_name,
            "environment": environment,
        });
        for args in [
            &["status", "--hub", "local", "--json"][..],
            &["setup", "--status", "--json"],
        ] {
            let result: Value = serde_json::from_str(&read_status(f, args)).unwrap();
            assert_eq!(result["host_name"], expected, "{args:?}");
        }
        let expected_text = format!(
            "Host name: {effective}\n  Configured override: {}\n  OS default: {os_name}\n  CITO_HOST_NAME override: {}\n",
            configured.unwrap_or("(not set)"), environment.unwrap_or("(not set)"),
        );
        for args in [&["status"][..], &["setup", "--status"]] {
            let out = read_status(f, args);
            assert!(out.contains(&expected_text), "{args:?}: {out}");
        }
    };

    assert!(read_status(&f, &["setup", "--help"]).contains("--host-name <name>"));
    let before = saved();
    read_status(&f, &["setup", "--host-name", "work", "--dry-run"]);
    assert_eq!(saved(), before);
    let name = format!(" {} ", "é".repeat(62));
    read_status(&f, &["setup", "--host-name", &name]);
    let configured: Value = serde_json::from_str(&saved()).unwrap();
    assert_eq!(configured["host_name"], name);
    check_status(&f, &name, Some(name.as_str()), None);

    let before = saved();
    let oversized = "é".repeat(65);
    for invalid in [oversized.as_str(), "work\nlaptop"] {
        let (ok, _, err) = f.command(NATIVE, &["setup", "--host-name", invalid], "");
        assert!(!ok && err.contains("64 non-control characters"), "{err}");
        assert_eq!(saved(), before);
    }
    let (ok, _, err) = f.command(NATIVE, &["setup", "--status", "--host-name="], "");
    assert!(!ok && err.contains("Primary setup operations"), "{err}");
    assert_eq!(saved(), before);

    f.env.insert("CITO_HOST_NAME".into(), "personal".into());
    check_status(&f, "personal", Some(name.as_str()), Some("personal"));
    read_status(&f, &["setup", "--host-name", ""]);
    assert!(serde_json::from_str::<Value>(&saved())
        .unwrap()
        .get("host_name")
        .is_none());
    check_status(&f, "personal", None, Some("personal"));

    f.env.remove("CITO_HOST_NAME");
    read_status(&f, &["setup", "--host-name=  work  "]);
    assert_eq!(
        serde_json::from_str::<Value>(&saved()).unwrap()["host_name"],
        "  work  "
    );
    read_status(&f, &["setup", "--host-name="]);
    assert!(serde_json::from_str::<Value>(&saved())
        .unwrap()
        .get("host_name")
        .is_none());
    check_status(&f, os_effective, None, None);
    f.stop(daemon);
}

#[test]
fn cli_status_uses_daemon_auth_reason_and_lists_disabled_profiles() {
    let f = Fixture::new(json!({"default_hub":"work","hubs":{
        "local":{"url":"local://","enabled":false},
        "work":{"url":"http://127.0.0.1:1","authMode":"token"},
        "personal":{"url":"http://127.0.0.1:2","authMode":"oidc",
            "issuer":"http://127.0.0.1:2","clientId":"client"}
    }}));
    f.daemon(&[]);
    let (ok, out, err) = f.command(NATIVE, &["status"], "");
    assert!(ok, "{err}");
    let (_, sections) = out.split_once("HUMAN INBOXES\n").unwrap();
    let (inboxes, hubs) = sections.split_once("HUBS\n").unwrap();
    assert!(
        inboxes.contains("  work · Access token required"),
        "{inboxes}"
    );
    assert!(
        inboxes.contains("  personal · Sign-in required"),
        "{inboxes}"
    );
    assert!(inboxes.contains("  local · Disabled\n"), "{inboxes}");
    assert!(!inboxes.contains("[trust:"), "{inboxes}");
    for row in [
        "  local · Disabled [trust: trusted]\n",
        "  work · Access token required [trust: untrusted]",
        "  personal · Sign-in required [trust: untrusted]",
        "  Local Hub HTTP ingress [trust: untrusted]\n",
    ] {
        assert!(hubs.contains(row), "Missing {row:?} in {hubs}");
    }
    let (ok, out, err) = f.command(NATIVE, &["status", "--json"], "");
    assert!(ok, "{err}");
    let dto: Value = serde_json::from_str(&out).unwrap();
    assert!(dto.get("settings").is_none());
    assert!(
        dto["hubs"].as_array().unwrap().iter().any(|hub| {
            hub["name"] == "work" && hub["capabilities"]["auth_reason"] == "token_missing"
        }),
        "{dto}"
    );
    assert!(
        dto["hubs"].as_array().unwrap().iter().any(|hub| {
            hub["name"] == "local" && hub["enabled"] == false && hub["status"] == "disabled"
        }),
        "{dto}"
    );
    let (ok, out, err) = f.command(NATIVE, &["status", "--hub", "work"], "");
    assert!(ok, "{err}");
    assert!(
        out.contains("Check or replace the shared access token"),
        "{out}"
    );
    assert!(
        !out.contains("Sign-in required") && !out.contains("Disabled"),
        "{out}"
    );
    let (ok, _, err) = f.command(NATIVE, &["status", "--hub", "local"], "");
    assert!(
        !ok && err.contains("Unknown or disabled Hub: local"),
        "{err}"
    );
}

#[test]
fn setup_print_mcp_url_selects_a_hub_and_fails_closed() {
    use cito_native::core::{auth::HubAuth, hub::HubEngine};
    let f = Fixture::new(json!({}));
    let engine = HubEngine::open(&f.dir.join("remote")).unwrap();
    let mut auth = HubAuth::new("token", Some("fixture-token".into()), None, None).unwrap();
    auth.set_mcp_config(Some("https://hub.example.com/team"), None)
        .unwrap();
    let work = engine.start_server("127.0.0.1", 0, auth).unwrap();
    let issuer = "https://issuer.invalid";
    let auth = HubAuth::new("oidc", None, Some(issuer.into()), Some("client".into())).unwrap();
    let personal = engine.start_server("127.0.0.1", 0, auth).unwrap();
    let endpoint = |port| format!("http://127.0.0.1:{port}");
    let mut config = json!({"default_hub":"work","hubs":{
        "local":{"url":"local://"},
        "work":{"url":endpoint(work.port()),"authMode":"token","token":"fixture-token"},
        "off":{"url":endpoint(port()),"enabled":false},
        "personal":{"url":endpoint(personal.port()),"authMode":"oidc","issuer":issuer,"clientId":"client"}
    }});
    fs::write(&f.config, config.to_string()).unwrap();
    let command = |hub: Option<&str>| {
        let mut args = vec!["setup", "--print-mcp-url"];
        if let Some(hub) = hub {
            args.extend(["--hub", hub]);
        }
        f.command(NATIVE, &args, "")
    };
    for hub in [None, Some("work")] {
        let (ok, out, err) = command(hub);
        assert!(ok, "{err}");
        assert_eq!(out.trim(), "https://hub.example.com/team/mcp");
        assert!(err.is_empty(), "{err}");
    }
    work.shutdown();
    for (hub, message) in [
        ("work", "Hub is unreachable"),
        ("off", "Hub is disabled"),
        ("personal", "Hub does not advertise MCP support"),
        ("local", "Hub sharing is disabled"),
    ] {
        let (ok, out, err) = command(Some(hub));
        assert!(
            !ok && out.is_empty() && err.contains(message),
            "{hub}: {out} {err}"
        );
    }
    assert_eq!(fs::read_to_string(&f.config).unwrap(), config.to_string());

    let shared = port();
    config["default_hub"] = json!("local");
    config["host_hub"] =
        json!({"enabled":true,"bind":"0.0.0.0","port":shared,"token":"fixture-token"});
    fs::write(&f.config, config.to_string()).unwrap();
    // The advertised address need not be reachable from the CLI. The IPv4-only
    // listener cannot answer a second /health request on this IPv6 endpoint.
    f.daemon(&[("CITO_TAILSCALE_HOST", "::1")]);
    let host = &f.snapshot()["settings"]["host_hub"];
    assert_eq!(host["endpoint_url"], format!("http://[::1]:{shared}"));
    for (base, mcp) in [
        ("endpoint_url", "mcp_url"),
        ("tailscale_url", "tailscale_mcp_url"),
        ("lan_url", "lan_mcp_url"),
    ] {
        let expected =
            cito_native::plugins::hub_endpoint_url(host[base].as_str().unwrap(), "/mcp").unwrap();
        assert_eq!(host[mcp], expected.as_str());
        assert!(!expected.as_str().contains("fixture-token"));
    }
    let (ok, out, err) = command(None);
    assert!(ok, "{err}");
    assert_eq!(out.trim(), host["mcp_url"].as_str().unwrap());
    assert!(err.is_empty(), "{err}");
    personal.shutdown();
    engine.shutdown();
}

#[test]
fn cli_setup_url_rejects_online_misconfiguration_but_conserves_offline_and_metadata_edits() {
    let f = Fixture::new(json!({}));
    let host = Fixture::new(json!({}));
    host.daemon(&[]);
    let non_hub_url = format!("http://127.0.0.1:{}", host.port);
    let hub_port = port();
    let url = format!("http://127.0.0.1:{hub_port}");
    let (ok, out, err) = f.command(
        NATIVE,
        &[
            "setup",
            "--hub",
            "work",
            "--url",
            &url,
            "--auth",
            "token",
            "--token",
            "candidate-token",
            "--json",
        ],
        "",
    );
    assert!(ok, "{out} {err}");
    let receipt: Value = serde_json::from_str(&out).unwrap();
    assert!(
        receipt["warning"]
            .as_str()
            .unwrap()
            .contains("Hub saved, but it could not be reached"),
        "{receipt}"
    );
    let before = fs::read(&f.config).unwrap();
    let saved: Value = serde_json::from_slice(&before).unwrap();
    assert_eq!(saved["hubs"]["work"]["url"], url);
    assert_eq!(saved["hubs"]["work"]["token"], "candidate-token");
    assert_eq!(saved["hubs"]["work"]["authMode"], "token");

    let engine = cito_native::core::hub::HubEngine::open(&host.state.join("remote")).unwrap();
    let auth =
        cito_native::core::auth::HubAuth::new("token", Some("expected-token".into()), None, None)
            .unwrap();
    let server = engine.start_server("127.0.0.1", hub_port, auth).unwrap();
    for (target, endpoint, extra, message) in [
        (
            "work",
            url.as_str(),
            &["--auth", "none"][..],
            "Choose Token access",
        ),
        (
            "work",
            url.as_str(),
            &["--auth", "token", "--token", "wrong-token"],
            "Shared access token was rejected",
        ),
        ("studio", non_hub_url.as_str(), &[], "not a Cito Hub"),
    ] {
        let mut args = vec!["setup", "--hub", target, "--url", endpoint];
        args.extend_from_slice(extra);
        let (ok, out, err) = f.command(NATIVE, &args, "");
        assert!(!ok && err.contains(message), "{args:?}: {out} {err}");
        assert_eq!(fs::read(&f.config).unwrap(), before, "{args:?}");
    }
    // The now-reachable Hub would reject the preserved token. A metadata edit
    // must not turn this existing profile into a new credential submission.
    let (ok, out, err) = f.command(
        NATIVE,
        &[
            "setup", "--hub", "work", "--url", &url, "--user", "alice", "--json",
        ],
        "",
    );
    assert!(ok, "{out} {err}");
    assert!(
        serde_json::from_str::<Value>(&out)
            .unwrap()
            .get("warning")
            .is_none(),
        "{out}"
    );
    let after: Value = serde_json::from_slice(&fs::read(&f.config).unwrap()).unwrap();
    let mut expected = saved;
    expected["hubs"]["work"]["user"] = json!("alice");
    assert_eq!(after, expected);
    server.shutdown();
    engine.shutdown();
}

#[test]
fn ui_login_coalesces_by_hub_while_other_actions_settle() {
    let issuers = ["work", "personal"].map(|hub| {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        (hub, listener)
    });
    let mut hubs = json!({"local":{"url":"local://"}});
    for (hub, listener) in &issuers {
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        hubs[*hub] = json!({"url":format!("http://127.0.0.1:1/{hub}"),"issuer":issuer,"authMode":"oidc","clientId":"client"});
    }
    let f = Fixture::new(json!({"hubs":hubs,"default_hub":"local"}));
    let ui = f.dir.join("ui.py");
    script(
        &ui,
        r#"#!/usr/bin/env python3
import json, os, sys

def send(op, request_id, **args):
    print(json.dumps(dict(op=op, request_id=request_id, **args)), flush=True)

send('hub_action', 'first', action='login', hub='work')
send('hub_action', 'duplicate', action='switch_account', hub='work')
send('hub_action', 'other', action='login', hub='personal')
send('copy_activity_message', 'non-login', signal_id='missing', hub='local')
with open(os.path.join(os.environ['HOME'], 'ui-frames'), 'w') as out:
    for line in sys.stdin:
        out.write(line)
        out.flush()
"#,
    );
    let daemon = f.daemon(&[
        ("CITO_DISABLE_UI", "0"),
        ("CITO_UI_BINARY", ui.to_str().unwrap()),
    ]);
    let receipt = |id: &str| {
        fs::read_to_string(f.home.join("ui-frames"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|frame| frame["request_id"] == id)
    };
    // Hold both discovery replies until ingress has settled the duplicate and
    // processed a subsequent, unrelated action through the same UI pipe.
    let mut connections = [None, None];
    wait(|| {
        for ((_, listener), connection) in issuers.iter().zip(&mut connections) {
            if connection.is_none() {
                *connection = listener.accept().ok().map(|(stream, _)| stream);
            }
        }
        connections.iter().all(Option::is_some)
            && receipt("duplicate").is_some()
            && receipt("non-login").is_some()
    });
    let duplicate = receipt("duplicate").unwrap();
    assert_eq!(duplicate["op"], "settings", "{duplicate}");
    assert_eq!(duplicate["source_op"], "hub_action", "{duplicate}");
    assert!(duplicate.get("settings").is_none(), "{duplicate}");
    assert_eq!(duplicate["coalesced"], true, "{duplicate}");
    assert_eq!(duplicate["committed"], false, "{duplicate}");
    assert_eq!(duplicate["hub"], "work", "{duplicate}");
    assert!(receipt("first").is_none() && receipt("other").is_none());
    assert_eq!(http(f.port, "/health", None).0, 200);
    let fail_discovery = |mut stream: std::net::TcpStream| {
        let line = read_mock_request(&stream).unwrap().line;
        assert!(line.contains("/.well-known/openid-configuration"), "{line}");
        if let Err(error) = reply_mock_http(&mut stream, "200 OK", "application/json", b"{}") {
            // Discovery sockets are shared with background recovery, which can
            // abandon a request while the fixture is holding its reply. The
            // correlated login receipts below still require a completed reply.
            assert!(
                matches!(
                    error.kind(),
                    std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
                ),
                "{error}"
            );
        }
    };
    connections.into_iter().flatten().for_each(fail_discovery);
    wait(|| {
        // Background OIDC recovery also reads discovery. Serve its requests
        // without treating them as companion login attempts.
        for (_, listener) in &issuers {
            if let Ok((stream, _)) = listener.accept() {
                fail_discovery(stream);
            }
        }
        receipt("first").is_some() && receipt("other").is_some()
    });
    for id in ["first", "other"] {
        let frame = receipt(id).unwrap();
        assert_eq!(frame["op"], "error", "{frame}");
        assert!(
            frame["error"]
                .as_str()
                .unwrap()
                .contains("Discovery issuer mismatch"),
            "{frame}"
        );
    }
    f.stop(daemon);
}

#[test]
fn ui_login_hands_off_the_browser_and_cancel_allows_immediate_retry() {
    use std::io::Write;
    use std::time::{Duration, Instant};

    let mut f = Fixture::new(json!({}));
    f.env.remove("CITO_BROWSER_BIN");
    let (_, issuer) = spawn_oidc_role_denied_provider(&f, false);
    fs::write(&f.config, json!({"default_hub":"work","hubs":{"local":{"url":"local://"},
        "work":{"url":issuer,"issuer":issuer,"authMode":"oidc","clientId":"client","redirectPort":0}}}).to_string()).unwrap();
    let ui = f.dir.join("ui.py");
    script(
        &ui,
        r#"#!/usr/bin/env python3
import pathlib, sys, threading
home = pathlib.Path.home()
def send_actions():
    with (home / 'ui-actions').open() as actions:
        for line in actions:
            print(line, end='', flush=True)
threading.Thread(target=send_actions, daemon=True).start()
with (home / 'ui-frames').open('w') as out:
    for line in sys.stdin:
        out.write(line)
        out.flush()
"#,
    );
    let fifo = f.home.join("ui-actions");
    assert!(
        f.command("/usr/bin/mkfifo", &[fifo.to_str().unwrap()], "")
            .0
    );
    let mut actions = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(fifo)
        .unwrap();
    let env = [
        ("CITO_DISABLE_UI", "0"),
        ("CITO_UI_BINARY", ui.to_str().unwrap()),
    ];
    #[cfg(target_os = "macos")]
    let daemon = {
        // Fail closed on a browser-spawn regression without opening a real window.
        let child = f.spawn(
            "/usr/bin/sandbox-exec",
            &[
                "-p",
                r#"(version 1) (allow default) (deny process-exec (literal "/usr/bin/open"))"#,
                NATIVE,
                "daemon",
            ],
            &env,
        );
        wait(|| {
            assert!(!f.exited(child), "{}", f.output(child, true));
            try_http(f.port, "/health", None).is_ok_and(|(status, _)| status == 200)
        });
        child
    };
    #[cfg(not(target_os = "macos"))]
    let daemon = {
        script(
            &f.home.join("bin/xdg-open"),
            "#!/bin/sh\ntouch \"$HOME/browser-was-launched\"\nexit 1\n",
        );
        f.env.insert(
            "PATH".into(),
            format!("{}:{}", f.home.join("bin").display(), f.env["PATH"]),
        );
        f.daemon(&env)
    };
    let send = |verb: &str, request_id: &str| {
        json!({"op":"hub_action","action":verb,
        "hub":"work","request_id":request_id,"browser_handoff":true})
    };
    let frame = |id: &str, predicate: &dyn Fn(&Value) -> bool| {
        fs::read_to_string(f.home.join("ui-frames"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|frame| frame["request_id"] == id && predicate(frame))
    };
    let wait_frame = |id: &str, op: &str| {
        wait_for(Duration::from_secs(4), || {
            frame(id, &|f| f["op"] == op).is_some()
        });
        frame(id, &|f| f["op"] == op).unwrap()
    };
    let browser = |id: &str, select: bool| {
        let matches = |f: &Value| {
            f["op"] == "login_browser"
                && (f["url"].as_str().unwrap().contains("prompt=select_account") == select)
        };
        wait_for(Duration::from_secs(4), || frame(id, &matches).is_some());
        let frame = frame(id, &matches).unwrap();
        let raw = frame["url"].as_str().unwrap();
        let url = url::Url::parse(raw).unwrap();
        let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        let mut expected = url::Url::parse(&format!("{issuer}/authorize")).unwrap();
        expected.query_pairs_mut().extend_pairs([
            ("response_type", "code"),
            ("client_id", "client"),
            ("redirect_uri", &query["redirect_uri"]),
            ("scope", "openid profile email offline_access"),
            ("state", &query["state"]),
            ("nonce", &query["nonce"]),
            ("code_challenge", &query["code_challenge"]),
            ("code_challenge_method", "S256"),
        ]);
        if select {
            expected
                .query_pairs_mut()
                .append_pair("prompt", "select_account");
        }
        assert_eq!(
            frame,
            json!({"op":"login_browser","hub":"work","request_id":id,
            "source_op":"hub_action","url":expected.as_str()})
        );
        for key in ["state", "nonce", "code_challenge"] {
            assert_eq!(query[key].len(), 43, "{key}");
        }
        let mut redirect = url::Url::parse(&query["redirect_uri"]).unwrap();
        assert_eq!(redirect.host_str(), Some("127.0.0.1"));
        assert_eq!(redirect.path(), "/callback");
        redirect
            .query_pairs_mut()
            .append_pair("state", &query["state"])
            .append_pair("code", &query["nonce"]);
        (redirect, query["state"].clone())
    };
    let callback = |redirect: &url::Url, query: &str| {
        let mut socket =
            std::net::TcpStream::connect(("127.0.0.1", redirect.port().unwrap())).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        write!(socket, "GET /callback?{query} HTTP/1.1\r\n\r\n").unwrap();
        socket.shutdown(std::net::Shutdown::Write).unwrap();
        let mut response = String::new();
        std::io::Read::read_to_string(&mut socket, &mut response).unwrap();
        response
    };
    writeln!(actions, "{}", send("login", "first")).unwrap();
    let (first, first_state) = browser("first", false);
    assert!(callback(&first, "state=invalid").starts_with("HTTP/1.1 400"));
    let mut invalid = send("login", "invalid");
    invalid["browser_handoff"] = json!("true");
    writeln!(actions, "{invalid}").unwrap();
    assert_eq!(
        wait_frame("invalid", "error")["error_code"],
        "INVALID_INPUT"
    );
    let start = Instant::now();
    write!(
        actions,
        "{}\n{}\n",
        send("cancel_login", "cancel"),
        send("login", "retry")
    )
    .unwrap();
    wait_for(Duration::from_millis(750), || {
        frame("first", &|f| f["op"] == "error").is_some()
    });
    let cancelled = wait_frame("first", "error");
    assert!(
        cancelled["error"].as_str().unwrap().contains("cancelled"),
        "{cancelled}"
    );
    assert!(start.elapsed() < Duration::from_secs(1));
    let receipt = wait_frame("cancel", "settings");
    assert_eq!(receipt["ok"], true, "{receipt}");
    assert_eq!(receipt["source_op"], "hub_action", "{receipt}");
    assert_eq!(receipt["hub"], "work", "{receipt}");
    let (retry, retry_state) = browser("retry", false);
    assert_ne!(retry_state, first_state);
    assert!(frame("retry", &|f| f["coalesced"] == true).is_none());
    writeln!(actions, "{}", send("switch_account", "switch")).unwrap();
    assert_eq!(wait_frame("switch", "settings")["coalesced"], true);
    assert!(callback(&retry, retry.query().unwrap()).starts_with("HTTP/1.1 200"));
    let (switched, switched_state) = browser("retry", true);
    assert_ne!(switched_state, retry_state);
    assert!(callback(&switched, switched.query().unwrap()).starts_with("HTTP/1.1 200"));
    assert_eq!(wait_frame("retry", "state")["committed"], true);
    assert_eq!(
        read_json(f.state.join("oidc-token-work.json"))["verified_user"],
        "alice"
    );
    assert!(!f.home.join("browser-was-launched").exists());
    writeln!(actions, "{}", send("cancel_login", "idle")).unwrap();
    assert_eq!(wait_frame("idle", "settings")["ok"], true);
    let (status, receipt) = f.action(send("cancel_login", "http"));
    assert_eq!(status, 400, "{receipt}");
    assert_eq!(receipt["error"], "INVALID_INPUT: Unknown hub action");
    f.stop(daemon);
}

#[test]
fn paused_cli_status_reads_cache_while_mcp_status_resolves_the_caller() {
    let f = Fixture::new(json!({"hubs":{"local":{"url":"local://","autoListen":false}}}));
    f.provider("delivered_unconfirmed");
    let provider = f.state.join("plugins/fixture");
    let save = |sid: &str| {
        fs::write(provider.join("options.json"),json!({"session_id":sid,"sessions":[{"harness":"fixture","session_id":sid,"title":"New work","cwd":"/workspace","needs_reload":true}],"status":"alive","outcome":"delivered_unconfirmed"}).to_string()).unwrap()
    };
    save("before-idle");
    f.daemon(&[]);
    let calls = || {
        fs::read_to_string(provider.join("calls.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|request| request["op"] == "discover_sessions")
            .count()
    };
    assert_eq!(
        calls(),
        0,
        "A closed daemon with Auto-Listen off starts no background discovery"
    );
    let status = || {
        let started = std::time::Instant::now();
        let (ok, output, error) = f.command(NATIVE, &["status", "--json"], "");
        assert!(ok, "{error}");
        assert!(started.elapsed() < std::time::Duration::from_millis(1500));
        serde_json::from_str::<Value>(&output).unwrap()
    };
    assert_eq!(status()["available"], json!([]));
    assert_eq!(calls(), 0, "Cold CLI status must not start discovery");
    assert_eq!(f.snapshot()["available"][0]["session_id"], "before-idle");
    save("after-cli");
    let before = calls();
    let bindings = f.rows("SELECT hub,listener_id,status,listen_mode FROM local_listeners");
    assert_eq!(status()["available"][0]["session_id"], "before-idle");
    assert_eq!(
        calls(),
        before,
        "Warm CLI status must not refresh discovery"
    );
    assert_eq!(
        f.rows("SELECT hub,listener_id,status,listen_mode FROM local_listeners"),
        bindings
    );
    let before = calls();
    let started = std::time::Instant::now();
    let snapshot = f.tool(
        "cito_status",
        json!({}),
        json!({"expected_harness":"fixture","expected_session_id":"after-cli"}),
    );
    assert_eq!(snapshot["registered"], false);
    assert_eq!(calls(),before+1,"MCP status must request fresh discovery even though its session-scoped DTO omits the available-session list");
    assert!(started.elapsed() < std::time::Duration::from_millis(1500));

    let options_path = provider.join("options.json");
    let mut options: Value = read_json(&options_path);
    options["discover_delay_ms"] = json!(2000);
    fs::write(options_path, options.to_string()).unwrap();
    let resolve_calls = || {
        fs::read_to_string(provider.join("calls.jsonl"))
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|request| request["op"] == "resolve_caller")
            .count()
    };
    let before_resolve = resolve_calls();
    let before_discovery = calls();
    let started = std::time::Instant::now();
    let error = f.tool_result(
        "cito_status",
        json!({}),
        json!({"expected_harness":"fixture","expected_session_id":"after-cli"}),
    );
    assert_eq!(error["isError"], true, "{error}");
    let message = error.to_string();
    assert!(!message.contains("UNSUPPORTED_HARNESS"), "{error}");
    assert!(message.contains("TOOL_TIMEOUT"), "{error}");
    assert_eq!(calls(), before_discovery + 1);
    assert_eq!(
        resolve_calls(),
        before_resolve,
        "Discovery consumed the caller budget"
    );
    assert!(started.elapsed() < std::time::Duration::from_millis(1900));
}

#[test]
fn u1_discovery_hides_unconfigured_apps_and_refreshes_setup_lifecycle() {
    let f = Fixture::new(json!({}));
    // Discovery finds the live socket; subsequent probes also verify the process entrypoint.
    let script = f.dir.join("pi.js");
    fs::write(&script, include_str!("../endpoint.cjs")).unwrap();
    let endpoint = f.spawn(
        "node",
        &[script.to_str().unwrap()],
        &[("FIXTURE_HARNESS", "pi")],
    );
    wait(|| f.frames_for(endpoint, "ready").next().is_some());
    assert_eq!(
        f.plugin(PI, json!({"op":"discover_sessions"}))["sessions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    f.daemon(&[]);
    let available = || f.snapshot()["available"].clone();
    assert_eq!(available(), json!([]));
    assert!(!f.snapshot()["discovery"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["harness"] == "pi"));
    f.action_ok(json!({"op":"setup_apply","harness":"pi"}));
    let candidates = available();
    let candidate = candidates
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["harness"] == "pi")
        .expect("fast discovery must be visible on the first snapshot")
        .clone();
    assert!(candidate["endpoint_pid"].is_number());
    let snapshot = f.snapshot();
    assert_eq!(snapshot["hubs"][0]["auto_listen"], false);
    // A different principal's pause must not suppress this principal's enrollment.
    let db = f.db("state.sqlite");
    db.execute("INSERT INTO local_listeners(hub,listener_id,principal_id,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status) VALUES(\'local\',\'c_0123456789abcdef\',\'none#bob\',\'bob\',\'other-host\',\'other-host\',\'pi\',?,\'/tmp\',\'Other session\',\'\',\'self\',\'UNLISTENED\')", &[candidate["session_id"].clone()]).unwrap();
    f.action_ok(json!({"op":"set_auto_listen","hub":"local","enabled":true}));
    wait(|| {
        f.snapshot()["listeners"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["harness"] == "pi" && v["scope"] == "workspace")
    });
    let snapshot = f.snapshot();
    assert_eq!(snapshot["hubs"][0]["auto_listen"], true);
    assert_eq!(snapshot["settings"]["hubs"][0]["auto_listen"], true);
    assert!(
        snapshot["listeners"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["harness"] == "pi" && v["scope"] == "workspace"),
        "{snapshot}"
    );
    db.execute(
        "DELETE FROM local_listeners WHERE principal_id=\'none#bob\'",
        &[],
    )
    .unwrap();
    let saved: Value = read_json(&f.config);
    assert_eq!(saved["hubs"]["local"]["autoListen"], true);
    f.action_ok(json!({"op":"unlisten_session","hub":"local","harness":"pi","session_id":candidate["session_id"]}));
    f.action_ok(json!({"op":"refresh_available"}));
    assert_eq!(
        f.rows("SELECT status FROM local_listeners WHERE harness='pi'")[0]["status"],
        "UNLISTENED"
    );
    assert_eq!(f.snapshot()["hubs"][0]["auto_listen"], true);
    assert_eq!(
        f.rows("SELECT user_stopped FROM local_listeners WHERE harness='pi'")[0]["user_stopped"],
        1
    );
    // Re-enabling refreshes discovery but does not override either explicit stop.
    f.action_ok(
        json!({"op":"unlisten_session","hub":"local","harness":"human","session_id":"default"}),
    );
    f.action_ok(json!({"op":"set_auto_listen","hub":"local","enabled":true}));
    assert_eq!(
        f.rows("SELECT status FROM local_listeners WHERE harness='human'")[0]["status"],
        "UNLISTENED"
    );
    f.action_ok(json!({"op":"refresh_available"}));
    assert_eq!(
        f.rows("SELECT status,user_stopped FROM local_listeners WHERE harness='pi'"),
        [json!({"status":"UNLISTENED","user_stopped":1})]
    );
    f.action_ok(json!({"op":"listen_session","hub":"local","harness":"pi","session_id":candidate["session_id"],"endpoint_pid":candidate["endpoint_pid"],"cwd":candidate["cwd"]}));
    assert_eq!(
        f.rows("SELECT status,user_stopped FROM local_listeners WHERE harness='pi'"),
        [json!({"status":"ACTIVE","user_stopped":0})]
    );
    f.action_ok(json!({"op":"unlisten_all"}));
    assert_eq!(f.snapshot()["hubs"][0]["auto_listen"], false);
    f.action_ok(json!({"op":"set_auto_listen","hub":"local","enabled":true}));
    f.action_ok(json!({"op":"setup_remove_app","harness":"pi"}));
    assert_eq!(available(), json!([]));
    wait(|| {
        !f.snapshot()["discovery"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["harness"] == "pi")
    });
    f.action_ok(json!({"op":"setup_apply","harness":"pi"}));
    f.action_ok(json!({"op":"setup_disconnect_all"}));
    assert_eq!(available(), json!([]));
}

#[test]
fn codex_discovery_keeps_old_open_threads_past_live_listeners() {
    let _discovery = discovery_serial();
    let f = Fixture::new(json!({}));
    let source =
        cito_native::database::Database::open(&f.home.join(".codex/state_5.sqlite")).unwrap();
    source
        .execute(
            "CREATE TABLE threads(id TEXT,cwd TEXT,archived INTEGER,recency_at_ms INTEGER)",
            &[],
        )
        .unwrap();
    let old = cito_native::plugins::now_ms() - 1_800_000;
    let listening: Vec<_> = (0..8).map(|i| format!("listening-{i}")).collect();
    let open: Vec<_> = (0..9).map(|i| format!("open-{i}")).collect();
    let retained = "retained-past-both-slices";
    for (i, id) in std::iter::once(retained)
        .chain(open.iter().chain(&listening).map(String::as_str))
        .enumerate()
    {
        source
            .execute(
                "INSERT INTO threads VALUES(?,'/repo',0,?)",
                &[json!(id), json!(old + i as u64)],
            )
            .unwrap();
    }
    let app = f.dir.join("codex.mjs");
    fs::write(&app, "console.log('ready'); setInterval(()=>{},1000);").unwrap();
    let running = spawn_interactive(&f, "node", &[app.to_str().unwrap()], &[]);
    wait(|| f.output(running, false).contains("ready"));
    let mut retain = listening.clone();
    retain.push(retained.into());
    let receipt = f.plugin(CODEX, json!({"op":"discover_sessions","endpoint_pid":f.pid(running),"retained_session_ids":retain,"listening_session_ids":listening}));
    let ids: Vec<_> = receipt["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["session_id"].as_str().unwrap())
        .collect();
    let expected: Vec<_> = listening
        .iter()
        .rev()
        .chain(open[1..].iter().rev())
        .map(String::as_str)
        .chain(std::iter::once(retained))
        .collect();
    assert_eq!(ids, expected);
}

#[test]
fn codex_reopen_restores_retained_sessions_outside_recent_and_menu_slices() {
    let _discovery = discovery_serial();
    let f = Fixture::new(json!({"hubs":{"local":{"url":"local://","autoListen":true}}}));
    let source =
        cito_native::database::Database::open(&f.home.join(".codex/state_5.sqlite")).unwrap();
    source
        .execute(
            "CREATE TABLE threads(id TEXT,cwd TEXT,archived INTEGER,recency_at_ms INTEGER)",
            &[],
        )
        .unwrap();
    let now = cito_native::plugins::now_ms();
    for id in ["pinned", "automatic", "stopped"] {
        source
            .execute(
                "INSERT INTO threads VALUES(?,'/repo',0,?)",
                &[json!(id), json!(now)],
            )
            .unwrap();
    }
    assert_eq!(f.plugin(CODEX, json!({"op":"setup_apply"}))["ok"], true);
    let app = f.dir.join("codex.mjs");
    fs::write(&app, "console.log('ready'); setInterval(()=>{},1000);").unwrap();
    let process = spawn_interactive(&f, "node", &[app.to_str().unwrap()], &[]);
    wait(|| f.output(process, false).contains("ready"));
    // Use this build's real provider, independently of checked-in release staging.
    install_provider_command(&f, "codex", json!([CODEX]));
    f.daemon(&[]);
    wait(|| {
        f.rows("SELECT * FROM local_listeners WHERE harness='codex' AND status='ACTIVE'")
            .len()
            == 3
    });
    let pinned = f
        .rows("SELECT * FROM local_listeners WHERE harness='codex' AND session_id='pinned'")[0]
        .clone();
    f.action_ok(json!({"op":"set_listen_mode","hub":"local","listener_id":pinned["listener_id"],"listen_mode":"manual"}));
    f.action_ok(
        json!({"op":"unlisten_session","hub":"local","harness":"codex","session_id":"stopped"}),
    );
    // Integration close/reopen is deterministic even with unrelated host providers.
    f.action_ok(json!({"op":"setup_remove_app","harness":"codex"}));
    f.stop(process);
    assert!(f
        .rows("SELECT * FROM local_listeners WHERE harness='codex' AND status='ACTIVE'")
        .is_empty());
    let old = now - 1_800_000;
    source
        .execute("UPDATE threads SET recency_at_ms=?", &[json!(old)])
        .unwrap();
    f.db("state.sqlite").execute("UPDATE local_listeners SET last_activity_at_ms=?,last_activity_revision=? WHERE harness='codex'", &[json!(old),json!(old.to_string())]).unwrap();
    for i in 0..8 {
        source
            .execute(
                "INSERT INTO threads VALUES(?,'/repo',0,?)",
                &[json!(format!("menu-{i}")), json!(old + 1000 + i)],
            )
            .unwrap();
    }
    let reopened = spawn_interactive(&f, "node", &[app.to_str().unwrap()], &[]);
    wait(|| f.output(reopened, false).contains("ready"));
    let sliced = f.plugin(
        CODEX,
        json!({"op":"discover_sessions","endpoint_pid":f.pid(reopened)}),
    );
    assert_eq!(sliced["sessions"].as_array().unwrap().len(), 8);
    assert!(sliced["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["session_id"].as_str().unwrap().starts_with("menu-")));
    f.action_ok(json!({"op":"setup_apply","harness":"codex"}));
    f.action_ok(json!({"op":"refresh_available"}));
    wait(|| {
        f.rows("SELECT * FROM local_listeners WHERE harness='codex' AND status='ACTIVE'")
            .len()
            == 2
    });
    let rows = f.rows("SELECT * FROM local_listeners WHERE harness='codex'");
    for (id, mode) in [("pinned", "manual"), ("automatic", "auto")] {
        let row = rows.iter().find(|r| r["session_id"] == id).unwrap();
        assert_eq!(row["status"], "ACTIVE", "{row}");
        assert_eq!(row["listen_mode"], mode);
        assert_eq!(
            row["last_activity_at_ms"], old,
            "Reopen must preserve idle age"
        );
    }
    let stopped = rows.iter().find(|r| r["session_id"] == "stopped").unwrap();
    assert_eq!(stopped["status"], "UNLISTENED");
    assert_eq!(stopped["user_stopped"], 1);
}
#[test]
fn cli_disable_stops_active_listeners_and_invalidates_cached_discovery() {
    let f = Fixture::new(json!({}));
    let meta = f.provider("delivered");
    f.daemon(&[]);
    f.tool("cito_listen", json!({"about":"Disconnect me"}), meta);
    assert!(!f
        .rows("SELECT * FROM local_listeners WHERE harness='fixture' AND status='ACTIVE'")
        .is_empty());
    let options = f.state.join("plugins/fixture/options.json");
    let mut config: Value = read_json(&options);
    config["configured"] = json!(false);
    fs::write(&options, config.to_string()).unwrap();
    let (ok, out, error) = f.command(NATIVE, &["setup", "--disable", "fixture", "--json"], "");
    assert!(ok, "{out} {error}");
    assert!(f
        .rows("SELECT * FROM local_listeners WHERE harness='fixture' AND status='ACTIVE'")
        .is_empty());
    assert!(!f.snapshot()["available"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["harness"] == "fixture"));
    assert!(
        fs::read_to_string(f.state.join("plugins/fixture/calls.jsonl"))
            .unwrap()
            .lines()
            .any(|l| serde_json::from_str::<Value>(l).unwrap()["op"] == "setup_remove")
    );
}
#[test]
fn daemon_plugins_strip_inherited_caller_identity_but_honor_explicit_request_environment() {
    let mut f = Fixture::new(json!({}));
    for key in [
        "CODEX_THREAD_ID",
        "CLAUDE_SESSION_ID",
        "PI_CODING_AGENT_SESSION_FILE",
        "CITO_ENDPOINT_PID",
    ] {
        f.env.insert(key.into(), "inherited".into());
    }
    let meta = f.provider("delivered");
    f.daemon(&[]);
    f.tool("cito_listen", json!({"about":"Inspect environment"}), meta);
    let calls_path = f.state.join("plugins/fixture/calls.jsonl");
    let records = || {
        fs::read_to_string(&calls_path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .collect::<Vec<_>>()
    };
    for op in ["setup_apply", "setup_remove_app"] {
        f.action_ok(json!({"op":op,"harness":"fixture"}));
    }
    let calls = records();
    for op in ["setup_inspect", "setup_apply", "setup_remove"] {
        let setup: Vec<_> = calls.iter().filter(|r| r["op"] == op).collect();
        assert!(!setup.is_empty(), "Missing {op}");
        assert!(
            setup.iter().all(|r| r["process_env"] == json!({})),
            "{setup:?}"
        );
    }
    let resolve = calls
        .iter()
        .filter(|r| r["op"] == "resolve_caller")
        .collect::<Vec<_>>();
    assert!(!resolve.is_empty());
    assert!(
        resolve.iter().all(|r| r["process_env"] == json!({})),
        "{resolve:?}"
    );
    let dir = f.state.join("plugins/fixture");
    let plugin = cito_native::plugins::parse_manifest_dir(&dir, false).unwrap();
    let explicit = cito_native::plugins::plugin_request(&plugin,&json!({"op":"discover_sessions","state_dir":f.state,"env":{"HOME":f.home,"CITO_STATE_DIR":f.state,"CITO_CONFIG_PATH":f.config,"CODEX_THREAD_ID":"requested"}})).unwrap();
    assert_eq!(explicit["ok"], true);
    assert!(records()
        .iter()
        .any(|r| r["op"] == "discover_sessions"
            && r["process_env"]["CODEX_THREAD_ID"] == "requested"));
}
fn fixture_at_state(
    config: Value,
    state_at: impl FnOnce(&Fixture) -> std::path::PathBuf,
) -> Fixture {
    let mut f = Fixture::new(config);
    let state = state_at(&f);
    fs::create_dir_all(state.parent().unwrap()).unwrap();
    // HOME already exists in the fixture; move the initial config into it instead.
    if state == f.home {
        fs::rename(&f.config, state.join("config.json")).unwrap();
    } else {
        fs::rename(&f.state, &state).unwrap();
    }
    f.config = state.join("config.json");
    f.state = state;
    f.env
        .insert("CITO_STATE_DIR".into(), f.state.display().to_string());
    f.env
        .insert("CITO_CONFIG_PATH".into(), f.config.display().to_string());
    f
}

#[test]
fn uninstall_requires_exclusive_owner_lock_even_when_health_is_unreachable() {
    use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
    let f = fixture_at_state(json!({}), |f| f.home.join(".cito"));
    let mut preferences = read_json(&f.config);
    preferences["global_shortcut"] = json!("disabled");
    fs::write(&f.config, preferences.to_string()).unwrap();
    assert!(
        f.command(
            NATIVE,
            &["setup", "--uninstall", "--purge-data", "--dry-run"],
            ""
        )
        .0
    );
    assert_eq!(read_json(&f.config)["global_shortcut"], "disabled");
    let marker = f.state.join("retained-data");
    fs::write(&marker, "preserve").unwrap();
    let runtime = f.state.join("runtime");
    fs::create_dir_all(&runtime).unwrap();
    let staged = runtime.join("staged-data");
    fs::write(&staged, "staged").unwrap();
    let config_lock = fs::File::create(f.state.join("config.json.lock")).unwrap();
    let staging_lock = fs::File::create(runtime.join("staging.lock")).unwrap();
    let relocation_lock = fs::File::create(runtime.join("relocate.lock")).unwrap();
    assert_eq!(
        unsafe { libc::flock(relocation_lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    let (ok, _, error) = f.command(
        NATIVE,
        &["setup", "--uninstall", "--purge-data", "--json"],
        "",
    );
    assert!(!ok && error.contains("relocation in progress"), "{error}");
    assert_eq!(
        unsafe { libc::flock(relocation_lock.as_raw_fd(), libc::LOCK_UN) },
        0
    );
    let owner = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(f.state.join("daemon.lock"))
        .unwrap();
    // SAFETY: this test owns the descriptor until the explicit unlock below.
    assert_eq!(
        unsafe { libc::flock(owner.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    let (ok, _, error) = f.command(
        NATIVE,
        &["setup", "--uninstall", "--purge-data", "--json"],
        "",
    );
    assert!(!ok && error.contains("owner lock is held"), "{error}");
    assert_eq!(fs::read_to_string(&marker).unwrap(), "preserve");
    assert_eq!(fs::read_to_string(&staged).unwrap(), "staged");
    assert!(f.config.exists());
    // SAFETY: release the same owned file descriptor; the lock inode stays stable.
    assert_eq!(unsafe { libc::flock(owner.as_raw_fd(), libc::LOCK_UN) }, 0);
    let (ok, out, error) = f.command(
        NATIVE,
        &["setup", "--uninstall", "--purge-data", "--json"],
        "",
    );
    assert!(ok, "{out} {error}");
    assert!(!marker.exists());
    assert!(!f.config.exists());
    let entries = |dir: &std::path::Path| {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    assert_eq!(
        entries(&f.state),
        ["config.json.lock", "daemon.lock", "runtime"]
    );
    assert_eq!(entries(&runtime), ["relocate.lock", "staging.lock"]);
    // A recreated pathname would permit a second writer to lock a different inode.
    for (file, path) in [
        (owner, f.state.join("daemon.lock")),
        (config_lock, f.state.join("config.json.lock")),
        (staging_lock, runtime.join("staging.lock")),
        (relocation_lock, runtime.join("relocate.lock")),
    ] {
        let before = file.metadata().unwrap();
        let after = fs::symlink_metadata(&path).unwrap();
        assert_eq!(
            (after.dev(), after.ino()),
            (before.dev(), before.ino()),
            "{}",
            path.display()
        );
    }
}
#[test]
fn setup_purge_removes_corrupt_sqlite_without_starting_a_daemon() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    for operation in ["--disconnect-all", "--uninstall"] {
        let f = fixture_at_state(
            json!({"hubs":{"work":{"url":"https://hub.example.com"}}}),
            |f| f.home.join(".cito"),
        );
        fs::write(&f.config, "{incomplete").unwrap();
        let sentinel = f.home.join("retained");
        fs::write(&sentinel, "outside the profile").unwrap();
        for name in [
            "state.sqlite",
            "state.sqlite-wal",
            "hub.sqlite",
            "hub.sqlite-shm",
        ] {
            let path = f.state.join(name);
            fs::write(&path, "not a SQLite database").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        }
        symlink(&sentinel, f.state.join("hub.sqlite-journal")).unwrap();
        fs::write(f.state.join("oidc-token-work.json"), "cached credentials").unwrap();
        fs::create_dir(f.state.join("activity")).unwrap();
        fs::write(f.state.join("activity/history"), "local history").unwrap();
        fs::write(f.state.join("update-check.json"), "corrupt cache").unwrap();
        fs::write(f.state.join("update.lock"), "").unwrap();
        fs::create_dir(f.state.join("update-work")).unwrap();
        fs::write(f.state.join("update-work/release.dmg"), "partial").unwrap();
        let (ok, out, error) =
            f.command(NATIVE, &["setup", operation, "--purge-data", "--json"], "");
        assert!(ok, "{operation}: {out} {error}");
        let receipt: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(receipt["ok"], true);
        for name in [
            "state.sqlite",
            "state.sqlite-wal",
            "hub.sqlite",
            "hub.sqlite-shm",
            "hub.sqlite-journal",
            "update-check.json",
            "update.lock",
            "update-work",
            "oidc-token-work.json",
            "activity",
        ] {
            assert_eq!(
                fs::symlink_metadata(f.state.join(name)).unwrap_err().kind(),
                std::io::ErrorKind::NotFound,
                "{operation}: {name}"
            );
        }
        assert_eq!(
            fs::read_to_string(&sentinel).unwrap(),
            "outside the profile"
        );
        assert!(std::net::TcpListener::bind(("127.0.0.1", f.port)).is_ok());
        if operation == "--disconnect-all" {
            let config: Value = read_json(&f.config);
            assert_eq!(receipt["committed"], true);
            assert_eq!(config["hubs"], json!({}));
        } else {
            assert!(!f.config.exists());
        }
    }
}

#[test]
fn setup_purge_clears_invalid_user_and_preserves_valid_identity_online_and_offline() {
    for (online, user) in [
        (false, json!(false)),
        (false, json!("alice")),
        (true, json!("invalid user")),
        (true, json!("alice")),
    ] {
        let mut f = Fixture::new(json!({"user":"alice"}));
        f.env.remove("CITO_USER");
        let daemon = online.then(|| f.daemon(&[]));
        fs::write(
            &f.config,
            json!({"user":user,"futureSetting":"retained"}).to_string(),
        )
        .unwrap();
        let (ok, out, err) = f.command(NATIVE, &["setup", "--disconnect-all", "--purge-data"], "");
        assert!(ok, "online={online}, user={user}: {out} {err}");
        let config = read_json(&f.config);
        assert_eq!(config["futureSetting"], "retained");
        assert_eq!(config.get("user"), (user == "alice").then_some(&user));
        if let Some(daemon) = daemon {
            f.signal(daemon, libc::SIGTERM);
            wait(|| f.exited(daemon));
        }
        f.daemon(&[]); // Actual native config loader must admit the reset profile.
    }
}

#[test]
fn setup_uninstall_turns_off_auto_listen_online_and_offline_without_a_listener() {
    for online in [false, true] {
        let f = Fixture::new(json!({"hubs":{"local":{"url":"local://","autoListen":true},
            "work":{"url":"https://hub.example.com","autoListen":true,"enabled":false}},
            "futureSetting":"retained"}));
        let daemon = online.then(|| f.daemon(&[]));
        let (ok, out, err) = f.command(NATIVE, &["setup", "--uninstall", "--json"], "");
        assert!(ok, "online={online}: {out} {err}");
        if let Some(daemon) = daemon {
            wait(|| f.exited(daemon));
        }
        let config = read_json(&f.config);
        assert_eq!(config["futureSetting"], "retained");
        assert_eq!(config["hubs"]["local"]["autoListen"], false);
        assert_eq!(config["hubs"]["work"]["autoListen"], false);
        assert_eq!(config["hubs"]["work"]["enabled"], false);
    }
}

#[test]
fn claude_setup_rejects_aliased_dangling_targets_and_removal_preserves_committed_warnings() {
    use std::{
        os::unix::fs::{symlink, PermissionsExt},
        path::Path,
    };
    for bulk in [false, true] {
        let f = Fixture::new(json!({}));
        let plugin = f.state.join("plugins/claude");
        script(
            &plugin.join("driver"),
            &format!("#!/bin/sh\nexec '{}'\n", CLAUDE),
        );
        fs::write(plugin.join("plugin.json"), json!({"id":"claude", "kind":"agent-harness", "displayName":"Claude", "command":["./driver"]}).to_string()).unwrap();
        let claude = f.home.join(".claude");
        fs::create_dir(&claude).unwrap();
        let registration_alias = f.home.join(".claude.json");
        let settings_alias = claude.join("settings.json");
        let registration = f.home.join("registration.json");
        let settings = f.home.join("settings.json");
        symlink(".claude/../registration.json", &registration_alias).unwrap();
        symlink("../registration.json", &settings_alias).unwrap();
        let rejected = f.plugin(CLAUDE, json!({"op":"setup_apply"}));
        assert_eq!(rejected["ok"], false, "{rejected}");
        assert!(
            rejected.to_string().contains("distinct targets"),
            "{rejected}"
        );
        assert!(!registration.exists());
        fs::remove_file(&settings_alias).unwrap();
        symlink(&settings, &settings_alias).unwrap();
        fs::write(&registration, br#"{"theme":"dark"}"#).unwrap();
        fs::write(&settings, br#"{"theme":"dark"}"#).unwrap();
        let applied = f.plugin(CLAUDE, json!({"op":"setup_apply"}));
        assert_eq!(applied["ok"], true, "{applied}");
        let backups: Vec<_> = applied["actions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|action| Path::new(action["backupPath"].as_str().unwrap()))
            .collect();
        assert_eq!(backups.len(), 2);
        assert!(backups.iter().all(|path| path.is_file()));
        let unrelated = settings.with_extension("json.bak.personal");
        fs::write(&unrelated, "keep me").unwrap();

        let daemon = (!bulk).then(|| f.daemon(&[]));
        let sockets = f.state.join("sockets");
        fs::create_dir_all(&sockets).unwrap();
        let original = fs::metadata(&sockets).unwrap().permissions();
        fs::set_permissions(&sockets, fs::Permissions::from_mode(0o000)).unwrap();
        let denied = fs::read_dir(&sockets).is_err();
        let args = if bulk {
            vec!["setup", "--disconnect-all", "--json"]
        } else {
            vec!["setup", "--disable", "claude", "--json"]
        };
        let (ok, out, error) = f.command(NATIVE, &args, "");
        fs::set_permissions(&sockets, original).unwrap();
        assert!(ok, "{out} {error}");
        let receipt: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(receipt["ok"], true, "{receipt}");
        if denied {
            assert!(
                receipt.to_string().contains("runtime cleanup failed"),
                "{receipt}"
            );
            if bulk {
                assert_eq!(receipt["committed"], true);
                assert!(receipt["warning"].is_string(), "{receipt}");
            } else {
                assert!(
                    receipt["actions"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|action| action["status"] == "warning"),
                    "{receipt}"
                );
                assert!(try_http(f.port, "/health", None).is_ok());
            }
        }
        assert!(backups.iter().all(|path| !path.exists()));
        assert_eq!(fs::read_to_string(&unrelated).unwrap(), "keep me");
        for path in [&registration_alias, &settings_alias] {
            assert!(path.is_symlink());
            assert_eq!(read_json(path), json!({"theme":"dark"}));
        }
        if let Some(daemon) = daemon {
            f.signal(daemon, libc::SIGTERM);
            wait(|| f.exited(daemon));
        }
    }
}

#[test]
fn cli_setup_retains_hub_removal_marker_until_daemon_cleanup_succeeds() {
    for fail_cleanup in [false, true] {
        let f = Fixture::new(json!({"hubs":{"local":{"url":"local://"},
            "work":{"url":"https://hub.example.com","enabled":false}}}));
        f.daemon(&[]);
        let token = cito_native::core::login::cache_path(&f.state, "work").unwrap();
        if fail_cleanup {
            fs::create_dir(&token).unwrap(); // remove_file cannot remove a directory
        } else {
            fs::write(&token, "stale cached account").unwrap();
        }
        let (ok, out, err) = f.command(NATIVE, &["setup", "--remove-hub", "work", "--json"], "");
        assert!(ok, "{out} {err}");
        let receipt: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(receipt["ok"], true, "{receipt}");
        let config = read_json(&f.config);
        assert!(config["hubs"].get("work").is_none());
        assert_eq!(token.exists(), fail_cleanup);
        assert_eq!(
            config["pending_hub_removals"]["work"].is_string(),
            fail_cleanup
        );
        let removed = receipt["actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["target"] == "work")
            .unwrap();
        assert_eq!(
            removed["status"],
            if fail_cleanup { "warning" } else { "updated" }
        );
        if fail_cleanup {
            assert!(removed["detail"]
                .as_str()
                .unwrap()
                .contains("local refresh failed"));
        }
    }
}

#[test]
fn incomplete_update_work_cleanup_preserves_unknown_contents_but_settles_the_purge() {
    for operation in ["--disconnect-all", "--uninstall"] {
        let f = fixture_at_state(json!({"global_shortcut":"disabled"}), |f| {
            f.home.join(".cito")
        });
        let mount = f.state.join("update-work/mount");
        fs::create_dir_all(&mount).unwrap();
        // A populated directory is not proof that the updater owns a mounted disk image.
        fs::write(mount.join("keep"), b"unknown").unwrap();
        for name in ["update-check.json", "oidc-token-work.json", "state.sqlite"] {
            fs::write(f.state.join(name), b"obsolete").unwrap();
        }
        let (ok, _, error) = f.command(NATIVE, &["setup", operation, "--purge-data"], "");
        assert!(
            !ok && error.contains("update-work/mount"),
            "{operation}: {error}"
        );
        assert_eq!(fs::read(mount.join("keep")).unwrap(), b"unknown");
        for name in ["update-check.json", "oidc-token-work.json", "state.sqlite"] {
            assert!(!f.state.join(name).exists(), "{operation}: {name}");
        }
        if operation == "--disconnect-all" {
            assert!(read_json(&f.config).get("global_shortcut").is_none());
        }
    }
}

#[test]
fn shared_root_uninstall_distinguishes_foreign_files_from_generated_cli_shims() {
    use std::{
        os::unix::fs::{MetadataExt, PermissionsExt},
        path::Path,
    };

    for managed in [false, true] {
        let f = fixture_at_state(json!({}), |f| f.home.clone());
        let bin = f.state.join("bin");
        let paths = [bin.join("cito"), bin.join("cito-mcp")];
        if managed {
            let (ok, out, err) = f.command(NATIVE, &["setup", "--host-name", "fixture"], "");
            assert!(ok, "{out} {err}");
            assert!(paths.iter().all(|path| path.is_file()));
        } else {
            fs::create_dir(&bin).unwrap();
            for path in &paths {
                fs::write(
                    path,
                    format!("#!/bin/sh\n# User-owned {}\n", path.display()),
                )
                .unwrap();
                fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let snapshot = |path: &Path| {
            let m = fs::symlink_metadata(path).unwrap();
            (
                fs::read(path).unwrap(),
                m.dev(),
                m.ino(),
                m.mode(),
                m.modified().unwrap(),
            )
        };
        let before = paths.each_ref().map(|path| snapshot(path));
        let (ok, out, err) = f.command(
            NATIVE,
            &["setup", "--uninstall", "--purge-data", "--json"],
            "",
        );
        assert!(ok, "{out} {err}");
        let receipt: Value = serde_json::from_str(&out).unwrap();
        let actions = receipt["actions"].as_array().unwrap();
        for (path, before) in paths.iter().zip(before) {
            if managed {
                assert_eq!(
                    fs::symlink_metadata(path).unwrap_err().kind(),
                    std::io::ErrorKind::NotFound
                );
            } else {
                assert_eq!(snapshot(path), before, "{}", path.display());
                assert!(
                    actions.iter().any(|action| {
                        action["status"] == "warning"
                            && action["path"].as_str().is_some_and(|p| {
                                Path::new(p).ends_with(path.strip_prefix(&f.state).unwrap())
                            })
                            && action["detail"]
                                .as_str()
                                .is_some_and(|text| text.contains("unverified CLI shim"))
                    }),
                    "{out}"
                );
            }
        }
    }
}

#[test]
fn shared_root_removals_preserve_activity_with_packaged_and_current_drivers() {
    use std::time::Duration;

    // The checked-in executable is an arm64 macOS build; elsewhere exercise the
    // current driver without attempting to run an incompatible binary.
    for packaged in [false, true] {
        if packaged && !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            continue;
        }
        let mut f = fixture_at_state(json!({}), |f| f.home.clone());
        f.env.remove("CITO_BUILTIN_PLUGINS_DIR");
        let packaged_plugin = root().join("plugins/codex");
        if packaged {
            assert!(packaged_plugin.join("bin/cito-plugin-codex").is_file());
        } else {
            let source = f.dir.join("builtins");
            let plugin = source.join("codex");
            fs::create_dir_all(plugin.join("bin")).unwrap();
            fs::copy(CODEX, plugin.join("bin/cito-plugin-codex")).unwrap();
            fs::copy(
                packaged_plugin.join("plugin.json"),
                plugin.join("plugin.json"),
            )
            .unwrap();
            f.env.insert(
                "CITO_BUILTIN_PLUGINS_DIR".into(),
                source.display().to_string(),
            );
        }
        let codex = f.home.join(".codex");
        fs::create_dir(&codex).unwrap();
        let config = codex.join("config.toml");
        fs::write(
            &config,
            "[mcp_servers.cito]\ncommand = 'cito-mcp'\n\n[mcp_servers.other]\ncommand = 'other'\n",
        )
        .unwrap();
        let activity = f.state.join("activity/codex");
        fs::create_dir_all(&activity).unwrap();
        let document = activity.join("thread.json");
        fs::write(&document, b"unrelated document, not a Cito ledger").unwrap();
        let owned = [".json", ".wake.lock"]
            .map(|suffix| activity.join(format!("{}{suffix}", "a".repeat(64))));
        let initial = fs::read(&config).unwrap();
        for operation in ["setup_remove_app", "--uninstall"] {
            fs::write(&config, &initial).unwrap();
            for path in &owned {
                fs::write(path, b"{}").unwrap();
            }
            let out = if operation == "setup_remove_app" {
                let daemon = f.daemon(&[]);
                let (status, receipt) = f
                    .daemon_client()
                    .http("/control", &json!({"op":operation,"harness":"codex"}));
                assert_eq!(status, 200, "{receipt}");
                assert_eq!(receipt["committed"], true, "{receipt}");
                assert!(receipt["warning"].is_null(), "{receipt}");
                f.signal(daemon, libc::SIGTERM);
                assert!(f.wait_for_exit(daemon, Duration::from_secs(10)).success());
                receipt.to_string()
            } else {
                let (ok, out, err) =
                    f.command(NATIVE, &["setup", operation, "--purge-data", "--json"], "");
                assert!(ok, "packaged={packaged}: {out} {err}");
                out
            };
            assert_eq!(
                fs::read(&document).unwrap_or_else(|e| panic!("packaged={packaged}: {e}; {out}")),
                b"unrelated document, not a Cito ledger"
            );
            for path in &owned {
                assert_eq!(
                    fs::symlink_metadata(path).unwrap_err().kind(),
                    std::io::ErrorKind::NotFound
                );
            }
            let saved = fs::read_to_string(&config).unwrap();
            assert!(
                !saved.contains("mcp_servers.cito"),
                "packaged={packaged}: {out}"
            );
            assert!(saved.contains("mcp_servers.other"));
            assert!(!fs::read_dir(&f.state).unwrap().any(|entry| entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("activity.cito-preserved-")));
        }
    }
}

#[test]
fn shared_root_removal_retry_recovers_interrupted_activity() {
    use std::{os::unix::process::ExitStatusExt, path::Path, time::Duration};

    let packaged = root().join("plugins/codex/bin/cito-plugin-codex");
    let codex = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        packaged.to_str().unwrap()
    } else {
        CODEX
    };
    for (operation, foreign_conflict) in [
        ("--uninstall", false),
        ("--disconnect-all", false),
        ("setup_remove_app", false),
        ("setup_remove_app", true),
    ] {
        let f = fixture_at_state(json!({}), |f| f.home.clone());
        let driver = f.dir.join("driver");
        script(
            &driver,
            r#"#!/bin/sh
IFS= read -r request
case "$request" in
    *'"op":"setup_remove"'*'"dry_run":false'*|*'"dry_run":false'*'"op":"setup_remove"'*)
        if [ -f "$HOME/interrupt" ] && [ ! -e "$HOME/activity" ]; then
            rm "$HOME/interrupt"
            kill -KILL "$CITO_PLUGIN_GROUP_OWNER"
            exit
        fi ;;
esac
exec "$1" <<EOF
$request
EOF
"#,
        );
        install_provider_command(&f, "codex", json!([driver, codex]));
        let config = f.home.join(".codex/config.toml");
        fs::create_dir(config.parent().unwrap()).unwrap();
        fs::write(
            &config,
            "[mcp_servers.cito]\ncommand = 'cito-mcp'\n\n[mcp_servers.other]\ncommand = 'other'\n",
        )
        .unwrap();
        let source =
            cito_native::database::Database::open(&config.with_file_name("state_5.sqlite"))
                .unwrap();
        source
            .execute(
                "CREATE TABLE threads(id TEXT, cwd TEXT, source TEXT, git_branch TEXT)",
                &[],
            )
            .unwrap();
        let session = "retry-thread";
        source
            .execute(
                "INSERT INTO threads VALUES(?, ?, 'cli', NULL)",
                &[json!(session), json!(f.home)],
            )
            .unwrap();
        let lookup = || {
            let reply = f.plugin(
                codex,
                json!({"op":"resolve_caller","explicit_session_id":session,"require_open":false}),
            );
            assert_eq!(reply["caller"]["session_id"], session, "{reply}");
        };
        let ledger = cito_native::support::activity_ledger_path(
            &json!({"state_dir":f.state}),
            "codex",
            session,
        );
        let activity = ledger.parent().unwrap();
        let wake_lock = ledger.with_extension("wake.lock");
        lookup();
        drop(cito_native::support::FileLock::acquire(&wake_lock).unwrap());
        assert_eq!(read_json(&ledger)["cli"], true);
        fs::write(activity.join("old-notes.json"), b"original notes").unwrap();
        let other_ledger = Path::new("pi").join(ledger.file_name().unwrap());
        if foreign_conflict {
            fs::write(activity.join("thread.json"), b"original thread").unwrap();
            fs::create_dir(f.state.join("activity/pi")).unwrap();
            fs::write(
                f.state.join("activity").join(&other_ledger),
                b"old Pi ledger",
            )
            .unwrap();
        }
        fs::write(f.home.join("interrupt"), "").unwrap();
        let child = f.spawn(
            NATIVE,
            &["setup", "--uninstall", "--purge-data", "--json"],
            &[],
        );
        assert_eq!(
            f.wait_for_exit(child, Duration::from_secs(15)).signal(),
            Some(libc::SIGKILL)
        );
        assert!(!activity.exists());
        assert!(fs::read_to_string(&config)
            .unwrap()
            .contains("mcp_servers.cito"));
        let preserved: Vec<_> = fs::read_dir(&f.state)
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("activity.cito-preserved-")
            })
            .map(|entry| entry.path())
            .collect();
        assert_eq!(preserved.len(), 1);
        let saved = &preserved[0];
        let saved_ledger = saved.join("codex").join(ledger.file_name().unwrap());
        let saved_wake_lock = saved_ledger.with_extension("wake.lock");
        assert_eq!(read_json(&saved_ledger)["cli"], true);
        assert!(saved_wake_lock.is_file());

        source
            .execute("UPDATE threads SET source='vscode'", &[])
            .unwrap();
        lookup();
        drop(cito_native::support::FileLock::acquire(&wake_lock).unwrap());
        assert_eq!(read_json(&ledger)["cli"], false);
        // Cursor lock inodes are deliberately outside the purge allowlist.
        let cursor_locks = [
            ledger.with_extension("lock"),
            saved_ledger.with_extension("lock"),
        ];
        let cursor_conflict = cursor_locks.iter().all(|path| path.is_file());
        fs::write(activity.join("notes.json"), b"new notes").unwrap();
        if foreign_conflict {
            fs::write(activity.join("thread.json"), b"new thread").unwrap();
            fs::create_dir(f.state.join("activity/pi")).unwrap();
            fs::write(
                f.state.join("activity").join(&other_ledger),
                b"new Pi ledger",
            )
            .unwrap();
        }
        let receipt: Value = if operation == "setup_remove_app" {
            f.daemon(&[]);
            let (status, receipt) = f
                .daemon_client()
                .http("/control", &json!({"op":operation,"harness":"codex"}));
            assert_eq!(status, 200, "{receipt}");
            assert_eq!(receipt["committed"], true, "{receipt}");
            receipt
        } else {
            let (ok, out, err) =
                f.command(NATIVE, &["setup", operation, "--purge-data", "--json"], "");
            assert!(ok, "{operation}: {out} {err}");
            serde_json::from_str(&out).unwrap()
        };
        assert_eq!(receipt["ok"], true, "{operation}: {receipt}");
        let registration = fs::read_to_string(&config).unwrap();
        assert!(
            !registration.contains("mcp_servers.cito"),
            "{operation}: {receipt}"
        );
        assert!(registration.contains("mcp_servers.other"));
        for path in [&ledger, &saved_ledger, &wake_lock, &saved_wake_lock] {
            assert_eq!(
                fs::symlink_metadata(path).unwrap_err().kind(),
                std::io::ErrorKind::NotFound
            );
        }
        assert_eq!(
            fs::read(activity.join("old-notes.json")).unwrap(),
            b"original notes"
        );
        assert_eq!(fs::read(activity.join("notes.json")).unwrap(), b"new notes");
        if foreign_conflict {
            assert!(
                receipt["warning"]
                    .as_str()
                    .is_some_and(|warning| warning.contains("Preserved Activity entries")),
                "{receipt}"
            );
            assert_eq!(
                fs::read(activity.join("thread.json")).unwrap(),
                b"new thread"
            );
            assert_eq!(
                fs::read(saved.join("codex/thread.json")).unwrap(),
                b"original thread"
            );
            assert_eq!(
                fs::read(f.state.join("activity").join(&other_ledger)).unwrap(),
                b"new Pi ledger"
            );
            assert_eq!(
                fs::read(saved.join(&other_ledger)).unwrap(),
                b"old Pi ledger"
            );
        }
        if cursor_conflict {
            assert!(
                cursor_locks.iter().all(|path| path.is_file()),
                "{operation}: {receipt}"
            );
        } else if !foreign_conflict {
            assert!(!saved.exists(), "{operation}: {receipt}");
            assert!(
                !receipt.to_string().contains("Preserved Activity"),
                "{operation}: {receipt}"
            );
        }
    }
}

#[test]
fn shared_root_uninstall_removes_antigravity_endpoint_receipts() {
    use crate::plugins::ANTIGRAVITY;

    let f = fixture_at_state(json!({}), |f| f.home.clone());
    install_provider_command(&f, "antigravity", json!([ANTIGRAVITY]));
    assert_eq!(
        f.plugin(ANTIGRAVITY, json!({"op":"setup_apply"}))["ok"],
        true
    );
    let activity = f.state.join("activity/antigravity");
    let endpoints = activity.join("endpoints");
    fs::create_dir_all(&endpoints).unwrap();
    // No live endpoint to query; the shared-runtime cleanup owns this filename.
    fs::write(endpoints.join("123.json"), b"{}").unwrap();
    fs::write(endpoints.join(".lock"), b"").unwrap();
    fs::write(activity.join("notes.json"), b"foreign").unwrap();
    let saved = f
        .state
        .join("activity.cito-preserved-1234567890abcdef12345678");
    fs::rename(f.state.join("activity"), &saved).unwrap();
    fs::create_dir_all(&endpoints).unwrap();
    fs::write(endpoints.join("123.json"), b"{\"new\":true}").unwrap();
    fs::write(endpoints.join(".lock"), b"").unwrap();
    let (ok, out, err) = f.command(
        NATIVE,
        &["setup", "--uninstall", "--purge-data", "--json"],
        "",
    );
    assert!(ok, "{out} {err}");
    let receipt: Value = serde_json::from_str(&out).unwrap();
    assert!(
        receipt["actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|action| action["target"] == "antigravity" && action["status"] == "removed"),
        "{out}"
    );
    assert!(!endpoints.exists(), "{out}");
    assert!(!saved.exists(), "{out}");
    assert_eq!(fs::read(activity.join("notes.json")).unwrap(), b"foreign");
}

#[test]
fn shared_root_purge_preserves_unrelated_files_online_and_offline() {
    use std::os::unix::fs::symlink;
    for scenario in ["uninstall", "disconnect-live", "disconnect-offline"] {
        for at_home in [true, false] {
            let mut f = fixture_at_state(json!({"global_shortcut":"disabled"}), |f| {
                if at_home {
                    f.home.clone()
                } else {
                    f.dir.join("documents/profile")
                }
            });
            if !at_home {
                // An alias at the default path does not make its destination dedicated.
                symlink(&f.state, f.home.join(".cito")).unwrap();
            }
            // Use the Cargo-built implementation, not an older packaged driver.
            let source = f.dir.join("builtins");
            for (id, driver) in [("codex", CODEX), ("pi", PI)] {
                let plugin = source.join(id);
                fs::create_dir_all(plugin.join("bin")).unwrap();
                fs::copy(driver, plugin.join(format!("bin/cito-plugin-{id}"))).unwrap();
                fs::copy(
                    root().join("plugins").join(id).join("plugin.json"),
                    plugin.join("plugin.json"),
                )
                .unwrap();
            }
            f.env.insert(
                "CITO_BUILTIN_PLUGINS_DIR".into(),
                source.display().to_string(),
            );
            let child = (scenario != "disconnect-offline").then(|| f.daemon(&[]));
            let sentinels = [
                "notes.txt",
                "bin/personal",
                "runtime/plugins/personal/keep",
                "activity/research/keep",
                "activity/codex/notes.json",
                "state.sqlite-copy",
                "hub.sqlite_backup",
                "oidc-token-notes.txt",
                "update-check.json.tmp-manual",
                "update-work/personal",
                "pi/notes",
                "sockets/pi-pid-notes",
            ];
            for name in sentinels {
                let path = f.state.join(name);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, name).unwrap();
            }
            for name in ["oidc-token-work.json", "update-check.json"] {
                fs::write(f.state.join(name), "obsolete").unwrap();
            }
            if child.is_none() {
                fs::write(f.state.join("state.sqlite"), "corrupt").unwrap();
            }
            let ledger = f
                .state
                .join(format!("activity/codex/{}.json", "1".repeat(64)));
            fs::write(&ledger, "{}").unwrap();
            let uninstall = scenario == "uninstall";
            if uninstall && !at_home {
                let nested_home = f.state.join("nested-home");
                fs::create_dir(&nested_home).unwrap();
                let original = f
                    .env
                    .insert("HOME".into(), nested_home.display().to_string())
                    .unwrap();
                let (ok, _, error) =
                    f.command(NATIVE, &["setup", "--uninstall", "--purge-data"], "");
                f.env.insert("HOME".into(), original);
                assert!(
                    !ok && error.contains("cannot contain the home directory"),
                    "{error}"
                );
                assert!(!f.exited(child.unwrap()));
                assert!(ledger.exists() && f.config.exists());
            }
            let operation = if uninstall {
                "--uninstall"
            } else {
                "--disconnect-all"
            };
            let (ok, out, error) =
                f.command(NATIVE, &["setup", operation, "--purge-data", "--json"], "");
            assert!(ok, "{scenario} {at_home}: {out} {error}");
            for name in sentinels {
                assert_eq!(
                    fs::read(f.state.join(name)).unwrap_or_else(|error| panic!(
                        "{scenario} {at_home}: {name}: {error}; {out}"
                    )),
                    name.as_bytes(),
                    "{scenario} {at_home}: {name}"
                );
            }
            for name in ["oidc-token-work.json", "update-check.json"] {
                assert!(!f.state.join(name).exists(), "{scenario}: {name}");
            }
            assert!(
                !ledger.exists(),
                "{scenario}: Cito activity ledger survived"
            );
            if uninstall {
                assert!(f.exited(child.unwrap()));
                assert!(!f.config.exists());
            } else {
                assert!(read_json(&f.config).get("global_shortcut").is_none());
                if let Some(child) = child {
                    assert!(!f.exited(child));
                }
            }
            assert_eq!(
                f.state.join("state.sqlite").exists(),
                scenario == "disconnect-live"
            );
        }
    }
}

#[test]
fn host_name_receipt_distinguishes_failed_rename_from_unverified_publication() {
    use std::os::unix::fs::PermissionsExt;
    let mut f = Fixture::new(json!({"host_name":"original"}));
    let config_dir = f.dir.join("settings");
    fs::create_dir(&config_dir).unwrap();
    let config = config_dir.join("profile.json");
    fs::rename(&f.config, &config).unwrap();
    f.config = config;
    f.env
        .insert("CITO_CONFIG_PATH".into(), f.config.display().to_string());
    f.daemon(&[]);
    f.action_ok(json!({"op":"set_host_name","host_name":"original"}));
    for (mode, name, committed) in [(0o500, "rejected", false), (0o300, "visible", true)] {
        fs::set_permissions(&config_dir, fs::Permissions::from_mode(mode)).unwrap();
        let forbidden = if committed {
            fs::File::open(&config_dir).is_err()
        } else {
            fs::File::create(config_dir.join("probe")).is_err()
        };
        let (status, receipt) = f.action(json!({"op":"set_host_name","host_name":name}));
        fs::set_permissions(&config_dir, fs::Permissions::from_mode(0o700)).unwrap();
        if forbidden {
            assert_eq!(status, 400, "{receipt}");
            assert_eq!(receipt["ok"], false, "{receipt}");
            assert_eq!(receipt["committed"], committed, "{receipt}");
            assert_eq!(
                receipt["durability"],
                if committed {
                    json!("unverified")
                } else {
                    Value::Null
                }
            );
            assert_eq!(
                read_json(&f.config)["host_name"],
                if committed { name } else { "original" }
            );
        } else {
            assert_eq!(status, 200, "Privileged runner: {receipt}");
            assert_eq!(read_json(&f.config)["host_name"], name);
        }
    }
}

#[cfg(not(target_os = "macos"))]
#[test]
fn setup_rejects_desktop_flags_before_profile_or_bundle_access() {
    let mut f = Fixture::new(json!({}));
    fs::write(&f.config, "not JSON").unwrap();
    f.env.insert("CITO_STATE_DIR".into(), "".into());
    let plist = cito_native::setup::launch_agent_plist_path(&f.home);
    fs::create_dir_all(plist.parent().unwrap()).unwrap();
    fs::write(&plist, "sentinel").unwrap();
    let bundle = f.home.join("Cito.app");
    let dest = bundle.to_str().unwrap();
    let with_dest = format!("--build-app={dest}");
    for flags in [
        vec!["--open-app"],
        vec!["--build-app", dest],
        vec!["--dry-run", "--build-app", "--json"],
        vec!["--status", &with_dest, "--json"],
        vec![
            "--json",
            "--status",
            "--dry-run",
            "--open-app",
            "--login-item",
        ],
    ] {
        let mut args = vec!["setup"];
        args.extend(flags);
        let (ok, _, error) = f.command(NATIVE, &args, "");
        assert!(
            !ok && error.contains("macOS-only")
                && error.contains("cito daemon")
                && error.contains("cito setup --login-item"),
            "{args:?}: {error}"
        );
    }
    let (ok, help, _) = f.command(NATIVE, &["setup", "--help"], "");
    assert!(ok && help.contains("Linux is CLI-only") && help.contains("macOS only"));
    assert_eq!(fs::read_to_string(plist).unwrap(), "sentinel");
    assert_eq!(fs::read_to_string(&f.config).unwrap(), "not JSON");
    assert!(!bundle.exists() && !f.state.join("runtime").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn setup_systemd_login_item_settles_without_user_bus_on_live_purge_and_uninstall() {
    let mut f = Fixture::new(json!({}));
    let xdg = f.home.join("config");
    let bin = f.dir.join("commands");
    script(
        &bin.join("systemctl"),
        "#!/bin/sh\n: > \"$HOME/supervisor-invoked\"\nexit 1\n",
    );
    // logind uses the system bus. Only the read-only linger probe is allowed.
    script(
        &bin.join("loginctl"),
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$HOME/loginctl-args\"\nexit 1\n",
    );
    let path = f.env.get("PATH").unwrap();
    f.env
        .insert("PATH".into(), format!("{}:{path}", bin.display()));
    f.env
        .insert("XDG_CONFIG_HOME".into(), xdg.display().to_string());
    f.env.insert("CITO_PI_HOME".into(), "~/pi-agent".into());
    let custom = f.home.join("custom.json");
    fs::rename(&f.config, &custom).unwrap();
    f.env
        .insert("CITO_CONFIG_PATH".into(), custom.display().to_string());
    f.config = custom;
    let setup = |args: &[&str]| {
        let (ok, out, err) = f.command(NATIVE, args, "");
        assert!(ok, "{args:?}: {out} {err}");
        (out, err)
    };
    let install = || {
        let (_, advisory) = setup(&["setup", "--login-item", "--json"]);
        assert!(advisory.contains(r#"loginctl enable-linger "$USER""#));
        assert!(advisory.contains("not reloaded"));
        assert_eq!(read_json(&f.config)["launch_at_login"], true);
        let [unit, link] = login_unit(&xdg);
        let contents = fs::read_to_string(&link).unwrap();
        for line in [
            format!("ExecStart={}/bin/cito daemon", f.state.display()),
            format!("Environment=CITO_STATE_DIR={}", f.state.display()),
            format!("Environment=CITO_CONFIG_PATH={}", f.config.display()),
            format!("Environment=CITO_DAEMON_PORT={}", f.port),
            format!("Environment=CITO_PI_HOME={}/pi-agent", f.home.display()),
        ] {
            assert!(contents.lines().any(|actual| actual == line), "{contents}");
        }
        (unit, link)
    };
    let (unit, link) = install();
    assert!(try_http(f.port, "/health", None).is_err()); // setup did not start a daemon
    let daemon = f.daemon(&[]);
    let health = http(f.port, "/health", None).1;
    let (out, _) = setup(&["setup", "--disconnect-all", "--purge-data"]);
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap()["committed"],
        true
    );
    assert!(read_json(&f.config).get("launch_at_login").is_none());
    assert!(!unit.exists() && !link.is_symlink());
    assert_eq!(http(f.port, "/health", None).1["pid"], health["pid"]);
    assert_eq!(install(), (unit.clone(), link.clone()));
    setup(&["setup", "--uninstall"]);
    wait(|| f.exited(daemon));
    assert!(!unit.exists() && !link.is_symlink());
    assert!(!f.home.join("supervisor-invoked").exists());
    // SAFETY: geteuid only reads the caller's effective user ID.
    let uid = unsafe { libc::geteuid() };
    let probe = format!("--no-ask-password show-user {uid} --property=Linger --value\n");
    assert_eq!(
        fs::read_to_string(f.home.join("loginctl-args")).unwrap(),
        probe.repeat(2)
    );
}

#[cfg(target_os = "macos")]
#[test]
fn setup_open_app_restores_only_a_requested_login_item() {
    let f = Fixture::new(json!({"global_shortcut":"disabled"}));
    let plist = cito_native::setup::launch_agent_plist_path(&f.home);
    let setup = |flags: &[&str]| {
        let mut args = vec!["setup"];
        args.extend_from_slice(flags);
        let (ok, out, err) = f.command(NATIVE, &args, "");
        assert!(ok, "{args:?}: {out} {err}");
    };
    setup(&["--login-item"]);
    let contents = fs::read(&plist).unwrap();
    let update = cito_native::support::FileLock::acquire(&f.state.join("update.lock")).unwrap();
    let (ok, _, error) = f.command(NATIVE, &["setup", "--disconnect-all", "--purge-data"], "");
    assert!(!ok && error.contains("Update in progress"), "{error}");
    for flags in [
        &["--disconnect-all", "--purge-data", "--dry-run"][..],
        &["--disconnect-all"],
    ] {
        setup(flags);
        assert_eq!(read_json(&f.config)["global_shortcut"], "disabled");
        assert_eq!(read_json(&f.config)["launch_at_login"], true);
        assert_eq!(fs::read(&plist).unwrap(), contents);
    }
    drop(update);
    setup(&["--disconnect-all", "--purge-data"]);
    let config = read_json(&f.config);
    assert!(config.get("global_shortcut").is_none() && config.get("launch_at_login").is_none());
    assert!(!plist.exists());
    setup(&["--login-item"]);
    fs::remove_file(&plist).unwrap();
    // A refused writer lock must leave the missing plist alone; restoration
    // cannot run first and then wait for the config writer.
    let writer = f.config.with_extension("json.lock");
    fs::remove_file(&writer).unwrap();
    std::os::unix::fs::symlink(&f.config, &writer).unwrap();
    let (ok, _, err) = f.command(NATIVE, &["setup", "--open-app"], "");
    assert!(!ok && err.contains("lock"), "{err}");
    assert!(!plist.exists());
    fs::remove_file(writer).unwrap();
    setup(&["--open-app"]);
    assert_eq!(fs::read(&plist).unwrap(), contents);
    let modified = fs::metadata(&plist).unwrap().modified().unwrap();
    setup(&["--open-app"]);
    assert_eq!(fs::metadata(&plist).unwrap().modified().unwrap(), modified);
    setup(&["--no-login-item"]);
    assert_eq!(read_json(&f.config)["launch_at_login"], false);
    setup(&["--open-app"]);
    assert!(!plist.exists());
}

#[test]
fn setup_offline_retirement_is_atomic_and_isolates_driver_failures() {
    let f = Fixture::new(json!({"hubs":{"local":{"url":"local://"}}}));
    let meta = f.provider("delivered");
    let daemon = f.daemon(&[]);
    enroll(&f, meta);
    f.signal(daemon, libc::SIGTERM);
    wait(|| f.exited(daemon));
    assert_eq!(f.plugin(PI, json!({"op":"setup_apply"}))["ok"], true);
    let database = f.db("state.sqlite");
    database
        .execute(
            "CREATE TRIGGER block_retirement BEFORE UPDATE OF status ON local_listeners
         WHEN NEW.status='UNLISTENED' AND OLD.harness='fixture'
         BEGIN SELECT RAISE(ABORT, 'retirement blocked'); END",
            &[],
        )
        .unwrap();
    let args = ["setup", "--disconnect-all", "--json"];
    let (ok, _, error) = f.command(NATIVE, &args, "");
    assert!(!ok && error.contains("retirement blocked"), "{error}");
    assert!(f.rows("SELECT * FROM pending_hub_detaches").is_empty());
    assert_eq!(
        f.rows("SELECT status FROM local_listeners WHERE harness='fixture'")[0]["status"],
        "ACTIVE"
    );
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_inspect"}))["configured"],
        true
    );
    database
        .execute("DROP TRIGGER block_retirement", &[])
        .unwrap();
    fs::write(f.state.join("plugins/fixture/driver.py"), r#"
import json, sys
op = json.load(sys.stdin)['op']
message = {'update_badge': 'Badge endpoint unavailable', 'setup_remove': 'Plugin settings unavailable'}.get(op)
print(json.dumps({'ok': False, 'message': message} if message else {'ok': True}))
"#).unwrap();
    let config_before = fs::read(&f.config).unwrap();
    let (ok, out, error) = f.command(
        NATIVE,
        &["setup", "--disconnect-all", "--json", "--dry-run"],
        "",
    );
    assert!(ok, "{out} {error}");
    let preview: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["purge_data"], false);
    assert!(preview.get("committed").is_none());
    let actions = preview["actions"].as_array().unwrap();
    assert!(actions.iter().any(|action| action["target"] == "fixture"
        && action["status"] == "warning"
        && action["detail"] == "Plugin settings unavailable"));
    assert!(actions
        .iter()
        .any(|action| action["target"] == "pi" && action["status"] == "updated"));
    assert_eq!(fs::read(&f.config).unwrap(), config_before);
    assert!(f.rows("SELECT * FROM pending_hub_detaches").is_empty());
    assert_eq!(
        f.rows("SELECT status FROM local_listeners WHERE harness='fixture'")[0]["status"],
        "ACTIVE"
    );
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_inspect"}))["configured"],
        true
    );
    let (ok, out, error) = f.command(NATIVE, &args, "");
    assert!(ok, "{out} {error}");
    let receipt: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(receipt["committed"], true);
    let warning = receipt["warning"].as_str().unwrap();
    for expected in [
        "Hub detach could not be confirmed",
        "Badge endpoint unavailable",
        "Plugin settings unavailable",
    ] {
        assert!(warning.contains(expected), "{warning}");
    }
    assert_eq!(
        f.rows("SELECT status FROM local_listeners WHERE harness='fixture'")[0]["status"],
        "UNLISTENED"
    );
    assert_eq!(
        f.rows("SELECT hub_url FROM pending_hub_detaches")[0]["hub_url"],
        "local://"
    );
    assert_eq!(
        f.rows("SELECT status FROM local_listeners WHERE harness='human'")[0]["status"],
        "ACTIVE"
    );
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_inspect"}))["configured"],
        false
    );
}

#[test]
fn setup_invite_preview_admits_input_without_network_or_writes() {
    let f = Fixture::new(json!({}));
    let endpoint = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    endpoint.set_nonblocking(true).unwrap();
    let url = format!("http://{}", endpoint.local_addr().unwrap());
    let invalid = Err("Invalid hub invite");
    let empty = Err("non-empty Hub token");
    let fresh = Ok(("remote", "none", "untrusted"));
    let mut cold = vec![
        (format!("cito setup --url {url} --hub work"), Ok(("work", "auto", "untrusted"))),
        ("not-an-invite".into(), invalid),
        (format!("cito setup --url {url} --user self"), Err("User must")),
        (format!("cito setup --url {url} --auth unknown"), Err("access mode")),
        (format!("cito setup --url {url} --redirect-port 65536"), invalid),
        (json!({"url":format!(" {url} "),"auth_mode":"none","redirectPort":0}).to_string(), fresh),
        (json!({"url":url,"authMode":"none","auth_mode":42,"redirect_port":65535,"oidcRedirectPort":-1}).to_string(), fresh),
        (json!({"url":url,"token":"invite-token"}).to_string(), Ok(("remote", "auto", "untrusted"))),
        (json!({"url":url,"issuer":"https://id.example.com","clientId":"desktop"}).to_string(), Ok(("remote", "auto", "untrusted"))),
        (json!({"url":url,"token":""}).to_string(), empty),
        (json!({"url":url,"token":null}).to_string(), Err("token must be a string")),
        (json!({"url":url,"token":"invalid token"}).to_string(), Err("Invalid Hub token")),
        (json!({"url":url,"auth":"NONE","redirectPort":null}).to_string(), fresh),
        (json!({"url":url,"auth":"none","oidcRedirectPort":65535}).to_string(), fresh),
        (json!({"url":"local://"}).to_string(), invalid),
        (json!({"url":url,"name":"Local"}).to_string(), invalid),
        (json!({"url":url,"hub":"!local"}).to_string(), Err("Invalid hub name")),
        (json!({"url":url,"name":"a".repeat(33)}).to_string(), Err("Invalid hub name")),
        (json!({"url":url,"name":42}).to_string(), invalid),
        (json!({"url":format!("{url}/a b")}).to_string(), Err("Hub URL")),
        (format!("cito setup --url {url} --trust trusted"), invalid),
    ];
    for field in [
        "trust",
        "--trust",
        "config",
        "edit",
        "original_name",
        "reset_name",
    ] {
        cold.push((json!({"url":url,field:true}).to_string(), invalid));
    }
    for (key, invalid, error) in [
        ("authMode", json!(42), "access mode"),
        ("auth_mode", json!(42), "access mode"),
        ("auth", json!("unknown"), "access mode"),
        ("user", json!("self"), "User must"),
        ("redirectPort", json!(65536), "redirectPort"),
        ("redirect_port", json!(-1), "redirectPort"),
        ("oidcRedirectPort", json!("443"), "redirectPort"),
        ("token", json!(42), "token must be a string"),
        ("url", json!(42), "URL must be a string"),
    ] {
        let mut draft = json!({"url":url});
        draft[key] = invalid;
        cold.push((draft.to_string(), Err(error)));
    }
    let mut cases: Vec<_> = cold
        .into_iter()
        .map(|(input, result)| (json!({}), input, result))
        .collect();
    let token_endpoint = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    token_endpoint.set_nonblocking(true).unwrap();
    let token_url = format!("http://{}", token_endpoint.local_addr().unwrap());
    let token = "saved-private-token";
    let secret = "saved-private-secret";
    // Omitting authMode must not have the effect of explicitly selecting none.
    let work = json!({"natsUrl":format!("{token_url}/"),"disabled":true,"user":"alice",
        "token":token,"trust":"trusted","clientSecret":secret,"oidcRedirectPort":4321});
    let one = json!({"Work":work});
    let mut two = one.clone();
    two["personal"] = json!({"url":token_url,"enabled":false,"auth":"ToKeN","token":"other-token",
        "user":"bob","oidcIssuer":"https://id.example.com","oidcClientId":"personal"});
    let rejoin = Ok(("Work", "auto", "trusted"));
    let personal = Ok(("personal", "token", "untrusted"));
    let ambiguous = Err("Multiple saved Hub profiles match this URL. Specify a Hub name.");
    let preserve = json!({"url":token_url,"token":""}).to_string();
    let reenable =
        json!({"url":token_url,"token":"","disabled":false,"redirectPort":null}).to_string();
    cases.extend([
        (two.clone(), json!({"url":token_url}).to_string(), ambiguous),
        (two.clone(), preserve.clone(), ambiguous),
        (one.clone(), preserve.clone(), rejoin),
        (one.clone(), reenable.clone(), rejoin),
        (one.clone(), json!({"url":token_url,"token":"","disabled":null,"redirectPort":null}).to_string(), Err("disabled must be a boolean")),
        (one.clone(), json!({"url":token_url,"token":null}).to_string(), Err("token must be a string")),
        (one.clone(), json!({"url":token_url,"user":"bob","token":""}).to_string(), empty),
        (two.clone(), json!({"url":token_url,"hub":"work","token":""}).to_string(), rejoin),
        (two.clone(), format!("cito setup --url {token_url} --user alice"), rejoin),
        (two.clone(), json!({"url":token_url,"oidcIssuer":"https://id.example.com"}).to_string(), personal),
        (two.clone(), json!({"url":token_url,"clientId":"personal","client_id":"other","token":""}).to_string(), personal),
        (two, format!("cito setup --url {token_url} --client-id personal"), personal),
        (one.clone(), json!({"url":url,"name":"work","token":""}).to_string(), empty),
        (one.clone(), json!({"url":url,"name":"work"}).to_string(), Ok(("work-2", "auto", "untrusted"))),
        (json!({"Work":work,"work-2":{"url":url,"trust":"trusted","token":token,"disabled":true}}),
            json!({"url":url,"name":"work"}).to_string(), Ok(("work-3", "auto", "untrusted"))),
        (json!({"Work":{"url":token_url,"enabled":false}}), preserve.clone(), empty),
        (json!({"Work":{"url":token_url,"enabled":false,"token":""}}), preserve, empty),
    ]);
    let entries = |dir| {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let daemon = Fixture::new(json!({}));
    let pid = daemon.daemon(&[]);
    let check_public = |text: &str| {
        for private in [token, secret, "other-token", "invite-token"] {
            assert!(!text.contains(private), "exposed saved credential");
        }
    };
    let mut admitted = Vec::new();
    for (hubs, input, expected) in cases {
        let raw = json!({"hubs":hubs}).to_string();
        fs::write(&f.config, &raw).unwrap();
        fs::write(&daemon.config, &raw).unwrap();
        let before = (entries(&f.state), entries(&f.home));
        let output = f
            .command_builder(
                NATIVE,
                &["setup", "--dry-run", "--json", "--invite", &input],
            )
            .output()
            .unwrap();
        check_public(&String::from_utf8_lossy(&output.stdout));
        check_public(&String::from_utf8_lossy(&output.stderr));
        assert_eq!(
            output.status.code(),
            Some(i32::from(expected.is_err())),
            "{input}: {output:?}"
        );
        assert_eq!(fs::read(&f.config).unwrap(), raw.as_bytes());
        assert_eq!((entries(&f.state), entries(&f.home)), before);
        assert!(std::net::TcpStream::connect(("127.0.0.1", f.port)).is_err());
        let mut action = json!({"op":"paste_hub_invite","invite":input,"parse_only":true});
        let (status, preview) = daemon.action(action.clone());
        check_public(&preview.to_string());
        if status == 400 {
            assert_eq!(preview["committed"], false, "{preview}");
        } else {
            assert!(preview.get("committed").is_none(), "{preview}");
        }
        action["parse_only"] = json!(false);
        match expected {
            Err(error) => {
                assert!(output.stdout.is_empty(), "{output:?}");
                assert!(
                    String::from_utf8_lossy(&output.stderr).contains(error),
                    "{input}: {output:?}"
                );
                let (save_status, refused) = daemon.action(action);
                check_public(&refused.to_string());
                assert_eq!(save_status, 400);
                assert_eq!(refused["committed"], false, "{refused}");
                assert!(
                    refused["error"].as_str().unwrap().contains(error),
                    "{input}: {refused}"
                );
                if input == "not-an-invite" {
                    // Plain URL field text remains an uncommitted editing hint.
                    assert_eq!(status, 200);
                    assert_eq!(preview["config"]["endpoint"], "");
                } else {
                    assert_eq!(status, 400);
                    assert_eq!(preview, refused, "{input}");
                }
            }
            Ok((name, auth, trust)) => {
                let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(receipt["ok"], true);
                assert_eq!(receipt["op"], "paste_hub_invite");
                assert_eq!(receipt["dry_run"], true);
                assert_eq!(status, 200, "{input}: {preview}");
                let summary = json!({"resolved_name":name,"auth_mode":auth,"trust":trust});
                assert_eq!(receipt["config"], summary);
                for (key, value) in summary.as_object().unwrap() {
                    assert_eq!(preview["config"][key], *value, "{input}: {key}");
                }
                let review = &preview["config"]["review"];
                let saved = hubs.get(name);
                assert_eq!(review["rejoin"], saved.is_some(), "{input}");
                assert_eq!(
                    review["has_saved_token"],
                    saved.is_some_and(|p| p["token"].is_string())
                );
                assert!(preview["config"].get("token").is_none());
                assert!(review["revision"].as_str().is_some_and(|id| !id.is_empty()));
                if name == "Work" {
                    assert_eq!(preview["config"]["user"], "alice");
                    assert_eq!(review["enabled"], input == reenable);
                }
                admitted.push((raw.clone(), action, name, auth, trust));
            }
        }
        assert_eq!(fs::read(&daemon.config).unwrap(), raw.as_bytes());
        for probe in [&endpoint, &token_endpoint] {
            assert_eq!(
                probe.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        }
    }
    // Only now serve health and authenticated RPCs at the exact previewed URLs.
    let port = endpoint.local_addr().unwrap().port();
    let token_port = token_endpoint.local_addr().unwrap().port();
    drop((endpoint, token_endpoint));
    let engine = cito_native::core::hub::HubEngine::open(&f.dir.join("remote")).unwrap();
    let serve = |port, mode, token| {
        let auth = cito_native::core::auth::HubAuth::new(mode, token, None, None).unwrap();
        engine.start_server("127.0.0.1", port, auth).unwrap()
    };
    let public = serve(port, "none", None);
    let secured = serve(token_port, "token", Some(token.into()));
    for (raw, action, name, auth, trust) in admitted {
        fs::write(&daemon.config, raw).unwrap();
        let reenabled = action["invite"] == reenable;
        let has_invite_token = action["invite"].as_str().unwrap().contains("invite-token");
        let receipt = daemon.action_ok(action);
        check_public(&receipt.to_string());
        assert_eq!(receipt["committed"], true);
        assert!(receipt["warning"].is_null());
        let saved = read_json(&daemon.config);
        let profile = &saved["hubs"][name];
        // Legacy Work has token material, not a saved mode. Discovery (or its
        // disabled fallback) selects Token; the public endpoint overrides both
        // fresh Token and Team Sign-In hints with No Auth.
        let saved_auth = if name == "Work" || auth == "token" {
            "token"
        } else {
            "none"
        };
        assert_eq!(profile["authMode"], saved_auth);
        assert_eq!(profile["trust"], trust);
        if saved_auth == "token" {
            assert_eq!(profile["url"], token_url);
            assert_eq!(
                profile["token"],
                if name == "Work" { token } else { "other-token" }
            );
            if name == "Work" {
                assert_eq!(profile["clientSecret"], secret);
                assert!(profile.get("disabled").is_none());
                if reenabled {
                    assert_eq!(profile["enabled"], true);
                    assert!(profile.get("redirectPort").is_none());
                    assert_eq!(saved["default_hub"], name);
                } else {
                    assert_eq!(profile["enabled"], false);
                    assert_eq!(profile["redirectPort"], 4321);
                }
            }
        } else {
            assert_eq!(profile["url"], url);
            if has_invite_token {
                assert_eq!(profile["token"], "invite-token");
            } else {
                assert!(profile.get("token").is_none());
            }
            assert!(profile.get("clientSecret").is_none());
            assert!(profile.get("enabled").is_none());
        }
    }
    daemon.stop(pid);
    check_public(&daemon.output(pid, false));
    check_public(&daemon.output(pid, true));
    secured.shutdown();
    public.shutdown();
    engine.shutdown();
}

fn serve_access(engine: &HubEngine, port: u16, mode: &str) -> HubServer {
    let auth = cito_native::core::auth::HubAuth::new(
        mode,
        (mode == "token").then(|| "fixture-token".into()),
        (mode == "oidc").then(|| "https://id.example.com".into()),
        (mode == "oidc").then(|| "client".into()),
    )
    .unwrap();
    engine.start_server("127.0.0.1", port, auth).unwrap()
}

#[test]
fn add_hub_preview_resolves_access_without_committing() {
    let f = Fixture::new(json!({}));
    f.daemon(&[]);
    let snapshot = || invite_config_snapshot(&f);
    let before = snapshot();
    let engine = HubEngine::open(&f.dir.join("remote")).unwrap();
    let preview = |port, mode: Value| {
        let url = format!("http://127.0.0.1:{port}");
        [false, true].map(|reviewed| {
            let mut request =
                json!({"op":"paste_hub_invite","invite":url,"parse_only":true,"resolve_auth":true});
            if reviewed {
                request["changes"] = json!({});
            }
            let response = f.action_ok(request);
            let config = &response["config"];
            assert_eq!(config["auth_mode"], mode);
            assert_eq!(config["url"], url);
            assert_eq!(config["review"]["revision"].is_string(), reviewed);
            assert!(response.get("committed").is_none());
            assert_eq!(snapshot(), before);
            config.clone()
        })
    };
    preview(port(), Value::Null);
    preview(f.port, Value::Null); // Daemon health is not Hub access metadata.
    for mode in ["none", "token", "oidc"] {
        let server = serve_access(&engine, 0, mode);
        let port = server.port();
        let saves = preview(port, json!(mode)).map(|config| {
            let mut save = json!({"op":"setup_save_hub","set_default":false,"auto_listen":mode != "oidc",
                "expected_auth_mode":config["auth_mode"],"expected_name":config["resolved_name"]});
            if let Some(review) = config.get("review") {
                save["reviewed_invite"] = json!({"invite":config["url"],"changes":{},"revision":review["revision"]});
            } else {
                save["url"] = config["url"].clone();
            }
            save
        });
        server.shutdown();
        // Keep the URL, invite revision and proposed name unchanged across restarts.
        for next in [Some("oidc"), Some("token"), Some("none"), None] {
            if next == Some(mode) {
                continue;
            }
            let _server = next.map(|next| serve_access(&engine, port, next));
            for save in &saves {
                let (status, receipt) = f.action(save.clone());
                assert_eq!(
                    snapshot(),
                    before,
                    "{mode} -> {next:?}: {save} returned {receipt}"
                );
                assert_eq!(status, 400, "{receipt}");
                assert_eq!(receipt["committed"], false);
                assert_eq!(receipt["error_code"], "STALE_GENERATION");
                assert!(receipt["error"].as_str().unwrap().contains("access mode"));
            }
        }
        if mode == "none" {
            for save in saves {
                for invalid in [Value::Null, json!(false), json!("auto"), json!("NONE")] {
                    let mut invalid_save = save.clone();
                    invalid_save["expected_auth_mode"] = invalid;
                    let (status, receipt) = f.action(invalid_save);
                    assert_eq!(status, 400, "{receipt}");
                    assert!(receipt["error"]
                        .as_str()
                        .unwrap()
                        .starts_with("INVALID_INPUT:"));
                    assert_eq!(snapshot(), before);
                }
            }
        }
    }
    engine.shutdown();
}

fn invite_config_snapshot(f: &Fixture) -> (u64, std::time::SystemTime, Vec<u8>) {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(&f.config).unwrap();
    (
        meta.ino(),
        meta.modified().unwrap(),
        fs::read(&f.config).unwrap(),
    )
}

#[track_caller]
fn reviewed_save(
    f: &Fixture,
    invite: &str,
    mode: &str,
    rejoin: bool,
    enabled: bool,
    pinned: bool,
) -> Value {
    let before = invite_config_snapshot(f);
    let response = f.action_ok(json!({"op":"paste_hub_invite","parse_only":true,
        "resolve_auth":true,"invite":invite,"changes":{}}));
    assert_eq!(invite_config_snapshot(f), before);
    let config = &response["config"];
    let review = &config["review"];
    assert_eq!(review["rejoin"], rejoin);
    assert_eq!(review["enabled"], enabled);
    assert_eq!(review["auth_mode_pinned"], pinned);
    assert_eq!(config["auth_mode"], mode);
    let mut save = json!({"op":"setup_save_hub","expected_name":config["resolved_name"],"set_default":false,
        "reviewed_invite":{"invite":invite,"changes":{},"revision":review["revision"]}});
    if !pinned {
        save["expected_auth_mode"] = config["auth_mode"].clone();
    }
    save
}

#[track_caller]
fn rejected_save(f: &Fixture, save: &Value) -> Value {
    let before = invite_config_snapshot(f);
    let (status, receipt) = f.action(save.clone());
    assert_eq!(status, 400, "{receipt}");
    assert_eq!(invite_config_snapshot(f), before);
    receipt
}

#[test]
fn settings_automatic_edit_rediscovery_and_reviewed_endpoint_spelling() {
    let p = port();
    let url = format!("http://127.0.0.1:{p}");
    let alternate = format!("http://127.1:{p}/discard/..");
    let f = Fixture::new(json!({"hubs":{"local":{"url":"local://"},"work":{
        "url":url,"authMode":"token","token":"fixture-token","trust":"trusted","autoListen":false}}}));
    let engine = HubEngine::open(&f.dir.join("remote")).unwrap();
    let token_hub = serve_access(&engine, p, "token");
    f.daemon(&[]);
    let preview = |candidate: &str, comparison: Option<&str>| {
        let mut action = json!({"op":"paste_hub_invite","parse_only":true,"invite":candidate,"original_name":"work"});
        if let Some(url) = comparison {
            action["comparison_url"] = json!(url);
        }
        f.action_ok(action)["config"].clone()
    };
    assert_eq!(preview(&alternate, None)["same_endpoint"], true);
    assert_eq!(preview(&alternate, None)["trust"], "trusted");
    assert_eq!(
        preview(&format!("{url}/changed"), None)["same_endpoint"],
        false
    );
    assert_eq!(
        preview("http://[0:0:0:0:0:0:0:1]/ignored/..", Some("http://[::1]"))["same_endpoint"],
        true
    );
    assert_eq!(
        preview("http://[::2]", Some("http://[::1]"))["same_endpoint"],
        false
    );
    let spelling = |name, mode| {
        let snapshot = f.snapshot();
        let profile = snapshot["settings"]["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "work")
            .unwrap();
        json!({"op":"setup_save_hub","edit":true,"name":name,"original_name":"work","expected_url":profile["url"],
            "expected_profile_generation":profile["profile_generation"],"rediscover_auth":true,"expected_auth_mode":mode})
    };
    let discovery = f.action_ok(
        json!({"op":"paste_hub_invite","parse_only":true,"invite":alternate,
        "resolve_auth":true,"original_name":"work"}),
    );
    assert_eq!(discovery["config"]["auth_mode"], "token");
    assert!(!discovery.to_string().contains("fixture-token"));
    assert_eq!(f.action_ok(spelling("work", "token"))["committed"], true);
    assert_eq!(
        read_json(&f.config)["hubs"]["work"]["token"],
        "fixture-token"
    );
    let invite =
        json!({"name":"work","url":url,"token":"fixture-token","auth_mode":"token"}).to_string();
    let mut reviewed = reviewed_save(&f, &invite, "token", true, true, true);
    reviewed["auto_listen"] = json!(false);
    reviewed["reviewed_url"] = json!(format!("{url}/changed"));
    assert_eq!(
        rejected_save(&f, &reviewed)["error_code"],
        "STALE_GENERATION"
    );
    reviewed["reviewed_url"] = json!(alternate);
    assert_eq!(f.action_ok(reviewed)["committed"], true);
    let saved = read_json(&f.config);
    assert_eq!(saved["hubs"]["work"]["url"], alternate);
    assert_eq!(saved["hubs"]["work"]["token"], "fixture-token");
    assert_eq!(saved["hubs"]["work"]["trust"], "trusted");
    let stale_access = spelling("work", "token");
    token_hub.shutdown();
    let _none_hub = serve_access(&engine, p, "none");
    assert_eq!(
        rejected_save(&f, &stale_access)["error_code"],
        "STALE_GENERATION"
    );
    let mut retain = spelling("work", "token");
    retain.as_object_mut().unwrap().remove("expected_auth_mode");
    retain.as_object_mut().unwrap().remove("rediscover_auth");
    assert_eq!(f.action_ok(retain)["committed"], true);
    assert_eq!(read_json(&f.config)["hubs"]["work"]["authMode"], "token");
    let discovery = f.action_ok(
        json!({"op":"paste_hub_invite","parse_only":true,"invite":alternate,
        "resolve_auth":true,"original_name":"work"}),
    );
    assert_eq!(discovery["config"]["auth_mode"], "none");
    assert_eq!(f.action_ok(spelling("work", "none"))["committed"], true);
    let saved = read_json(&f.config);
    assert_eq!(saved["hubs"]["work"]["authMode"], "none");
    assert_eq!(saved["hubs"]["work"]["trust"], "trusted");
    assert!(saved["hubs"]["work"].get("token").is_none());
    engine.shutdown();
}

#[test]
fn reviewed_access_fences_legacy_rejoins_and_disabled_invites() {
    let port = port();
    let url = format!("http://127.0.0.1:{port}");
    let f = Fixture::new(
        json!({"default_hub":"local","hubs":{"local":{"url":"local://"},
        "work":{"url":url,"autoListen":false}}}),
    );
    let engine = HubEngine::open(&f.dir.join("remote")).unwrap();
    let serve = |mode| serve_access(&engine, port, mode);
    let server = serve("none");
    f.daemon(&[]);
    let preview = |name: &str, rejoin: bool| {
        let invite = if rejoin {
            url.clone()
        } else {
            json!({"name":name,"url":url,"enabled":false,"authMode":"none","autoListen":false})
                .to_string()
        };
        let mut save = reviewed_save(&f, &invite, "none", rejoin, rejoin, !rejoin);
        assert_eq!(save["expected_name"], name);
        save["auto_listen"] = json!(rejoin);
        save
    };
    assert!(read_json(&f.config)["hubs"]["work"]
        .get("authMode")
        .is_none());
    let rejoin = preview("work", true);
    // Direct callers may still explicitly fence a pinned mode.
    let direct = || {
        let mut save = preview("disabled", false);
        save["expected_auth_mode"] = json!("none");
        save
    };
    let disabled = direct();
    server.shutdown();
    for next in [Some("oidc"), None] {
        let _server = next.map(serve);
        for save in [&rejoin, &disabled] {
            let receipt = rejected_save(&f, save);
            assert_eq!(receipt["error_code"], "STALE_GENERATION");
            assert_eq!(receipt["committed"], false);
        }
    }
    let server = serve("none");
    assert_eq!(f.action_ok(rejoin)["committed"], true);
    let saved = read_json(&f.config);
    assert_eq!(saved["hubs"]["work"]["authMode"], "none");
    assert_eq!(saved["hubs"]["work"]["autoListen"], true);

    let save_disabled = |save: Value| {
        let name = save["expected_name"].as_str().unwrap().to_owned();
        let receipt = f.action_ok(save);
        assert_eq!(receipt["committed"], true);
        assert!(receipt["warning"].is_null());
        let saved = read_json(&f.config);
        let profile = &saved["hubs"][name];
        assert_eq!(profile["enabled"], false);
        assert_eq!(profile["autoListen"], false);
        assert_eq!(profile["authMode"], "none");
    };
    save_disabled(direct());
    save_disabled(preview("reachable", false));
    server.shutdown();
    save_disabled(preview("offline", false));
    engine.shutdown();
}

#[test]
fn disabled_automatic_invites_preserve_reviewed_oidc_through_enable() {
    use std::net::TcpListener;
    for rejoin in [false, true] {
        for choice in [Some(false), Some(true), None] {
            let port = port();
            let url = format!("http://127.0.0.1:{port}");
            let mut raw = json!({"default_hub":"local","hubs":{"local":{"url":"local://"}}});
            if rejoin {
                raw["hubs"]["work"] = json!({"url":url,"enabled":false,"autoListen":false});
            }
            let f = Fixture::new(raw);
            f.daemon(&[]);
            let engine = HubEngine::open(&f.dir.join("remote")).unwrap();
            let server = serve_access(&engine, port, "oidc");
            let invite = if rejoin {
                url
            } else {
                json!({"name":"work","url":url,"enabled":false}).to_string()
            };
            let mut save = reviewed_save(&f, &invite, "oidc", rejoin, false, false);
            if let Some(enabled) = choice {
                save["auto_listen"] = json!(enabled);
            }
            server.shutdown();
            for next in [None, Some("none")] {
                let _server = next.map(|mode| serve_access(&engine, port, mode));
                let receipt = rejected_save(&f, &save);
                assert_eq!(receipt["error_code"], "STALE_GENERATION");
                assert_eq!(receipt["committed"], false);
            }
            let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
            listener.set_nonblocking(true).unwrap();
            let malformed = std::thread::spawn(move || {
                wait_for(std::time::Duration::from_secs(3), || {
                    let Ok((mut stream, _)) = listener.accept() else {
                        return false;
                    };
                    assert_eq!(
                        read_mock_request(&stream).unwrap().line,
                        "GET /health HTTP/1.1"
                    );
                    reply_mock_http(
                        &mut stream,
                        "200 OK",
                        "application/json",
                        br#"{"ok":true,"auth_mode":"oidc","oidc":{"client_id":"client"}}"#,
                    )
                    .unwrap();
                    true
                });
            });
            let receipt = rejected_save(&f, &save);
            malformed.join().unwrap();
            assert_eq!(receipt["error"], "INVALID_INPUT: issuer required");

            let server = serve_access(&engine, port, "oidc");
            let receipt = f.action_ok(save);
            assert_eq!(receipt["committed"], true);
            assert!(receipt["warning"].is_null());
            for enabled in [false, true] {
                if enabled {
                    let toggle =
                        f.action_ok(json!({"op":"setup_toggle_hub","hub":"work","enabled":true}));
                    assert_eq!(toggle["committed"], true);
                }
                let profile = &read_json(&f.config)["hubs"]["work"];
                assert_eq!(profile["enabled"], enabled);
                assert_eq!(profile["authMode"], "oidc");
                assert_eq!(profile["issuer"], "https://id.example.com");
                assert_eq!(profile["clientId"], "client");
                assert_eq!(profile["autoListen"], choice.unwrap_or(false));
            }
            server.shutdown();
            engine.shutdown();
        }
    }
}

#[test]
fn pinned_url_rejoins_validate_live_modes_and_preserve_offline_credentials() {
    for mode in ["none", "token"] {
        for enabled in [false, true] {
            let port = port();
            let url = format!("http://127.0.0.1:{port}");
            let mut base = json!({"url":url,"enabled":enabled,"authMode":mode,"autoListen":false});
            if mode == "token" {
                base["token"] = json!("fixture-token");
            }
            let f = Fixture::new(
                json!({"default_hub":"local","hubs":{"local":{"url":"local://"},"work":base}}),
            );
            let engine = HubEngine::open(&f.dir.join("remote")).unwrap();
            let server = serve_access(&engine, port, mode);
            f.recording_daemon();
            f.action_ok(json!({"op":"open_settings","hub":"local"}));
            let preview = |choice| {
                let mut save = reviewed_save(&f, &url, mode, true, enabled, true);
                save["auto_listen"] = json!(choice);
                save
            };
            let commit = |choice, retry: bool| {
                let receipt = f.action_ok(preview(choice));
                assert_eq!(receipt["committed"], true);
                if retry {
                    assert!(receipt["warning"]
                        .as_str()
                        .unwrap()
                        .contains("Cito will retry automatically"));
                } else {
                    assert!(receipt["warning"].is_null());
                }
                let profile = &read_json(&f.config)["hubs"]["work"];
                assert_eq!(profile["enabled"], enabled);
                assert_eq!(profile["authMode"], mode);
                assert_eq!(profile.get("token"), base.get("token"));
                assert_eq!(profile["autoListen"], choice);
            };
            commit(false, false);
            server.shutdown();
            for choice in [false, true] {
                commit(choice, enabled);
            }
            if enabled {
                let mut save = preview(false);
                save["request_id"] = json!("mode-changed");
                let _server = serve_access(&engine, port, "oidc");
                let receipt = rejected_save(&f, &save);
                assert_eq!(
                    receipt["error"],
                    "INVALID_INPUT: This Hub requires Team Sign-In."
                );
                // INVALID_INPUT reports commit status on the correlated Settings frame.
                wait(|| {
                    ui_frames(&f).iter().any(|frame| {
                        frame["op"] == "settings"
                            && frame["request_id"] == "mode-changed"
                            && frame["committed"] == false
                    })
                });
            } else {
                let listener = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
                listener.set_nonblocking(true).unwrap();
                for choice in [false, true] {
                    commit(choice, false);
                }
                assert_eq!(
                    listener.accept().unwrap_err().kind(),
                    std::io::ErrorKind::WouldBlock
                );
            }
            engine.shutdown();
        }
    }
}

#[test]
fn reviewed_access_edits_do_not_import_an_inactive_oidc_cache() {
    let url = "https://hub.example.com";
    let issuer = "https://id.example.com";
    // With no saved access mode the profile defaults to No Auth, even if
    // legacy OIDC settings and a matching token file remain on disk.
    let f = Fixture::new(
        json!({"default_hub":"local","hubs":{"local":{"url":"local://"},
        "work":{"url":url,"enabled":false,"issuer":issuer,"clientId":"client"}}}),
    );
    f.daemon(&[]);
    let mut intent = json!({"invite":format!("cito setup --hub work --url {url}"),
        "changes":{"authMode":"oidc"}});
    let preview = f.action_ok(json!({"op":"paste_hub_invite","parse_only":true,
        "invite":intent["invite"],"changes":intent["changes"]}));
    assert_eq!(preview["config"]["review"]["rejoin"], true);
    intent["revision"] = preview["config"]["review"]["revision"].clone();
    let cache = json!({"id_token":"inactive","token_sha256":cito_native::core::identity::hash("inactive"),
        "expires_at":1,"issuer":issuer,"client_id":"client","verified_user":"alice",
        "verified_principal_id":format!("oidc:{issuer}|one")});
    cito_native::support::atomic_write_with_mode(
        &f.state.join("oidc-token-work.json"),
        cache.to_string().as_bytes(),
        Some(0o600),
    )
    .unwrap();
    let saved =
        f.action_ok(json!({"op":"setup_save_hub","reviewed_invite":intent,"set_default":false}));
    assert_eq!(saved["committed"], true);
    assert_eq!(read_json(&f.config)["hubs"]["work"]["authMode"], "oidc");
}

#[test]
fn setup_preserves_oidc_session_default_on_edits_and_rejoins_only() {
    let url = "https://hub.example.com/team";
    let issuer = "https://id.example.com";
    let f = Fixture::new(json!({"hubs":{
        "work":{"url":url,"authMode":"oidc","issuer":issuer,"clientId":"client","enabled":false},
        "personal":{"url":"https://private.example.com","authMode":"token","token":"shared;key","enabled":false}
    }}));
    f.daemon(&[]);
    let edit = |patch: Value| {
        f.action(json!({"op":"setup_save_hub","edit":true,
        "original_name":"work","name":"work","config":patch}))
    };
    let (status, saved) =
        edit(json!({"url":url,"auth_mode":"oidc","default_session_scope":"workspace"}));
    assert_eq!(status, 200, "{saved}");
    assert_eq!(saved["committed"], true);
    for explicit in [false, true] {
        let receipt = f.action_ok(
            json!({"op":"setup_save_hub","name":"work","name_explicit":explicit,
            "config":{"url":"https://HUB.example.com:443/team/","enabled":false}}),
        );
        assert_eq!(receipt["committed"], true, "{receipt}");
        let raw = read_json(&f.config);
        assert_eq!(raw["hubs"]["work"]["defaultSessionScope"], "workspace");
        assert!(raw["hubs"]["work"].get("default_session_scope").is_none());
    }
    let identity = f.action_ok(json!({"op":"whoami","hub":"work"}));
    assert_eq!(identity["status"], "disabled");
    assert_eq!(identity["is_admin"], Value::Null);
    assert_eq!(identity["default_session_scope"], "workspace");
    let (status, moved) = edit(
        json!({"url":"https://hub.example.com/other","auth_mode":"oidc",
        "issuer":issuer,"client_id":"client","default_session_scope":"workspace"}),
    );
    assert_eq!(status, 200, "{moved}");
    assert!(read_json(&f.config)["hubs"]["work"]
        .get("defaultSessionScope")
        .is_none());
    assert_eq!(
        f.action_ok(json!({"op":"whoami","hub":"work"}))["default_session_scope"],
        "self"
    );
    let (bad, _) = f.action(
        json!({"op":"setup_save_hub","edit":true,"original_name":"personal",
        "config":{"default_session_scope":"workspace"}}),
    );
    assert_eq!(bad, 400);
    let before = read_json(&f.config);
    let (status, rejected) = edit(
        json!({"url":"https://hub.example.com/public","auth_mode":"none",
        "default_session_scope":"workspace"}),
    );
    assert_eq!(status, 400, "{rejected}");
    assert_eq!(read_json(&f.config), before);
}

#[test]
fn export_hub_invite_keeps_token_opt_in_and_trust_local() {
    let f = Fixture::new(json!({"default_hub":"local","hubs":{
        "work":{"url":"https://hub.example.com","authMode":"token","token":"shared;key","trust":"trusted","enabled":false},
        "personal":{"url":"https://private.example.com","authMode":"none","enabled":false}
    }}));
    f.daemon(&[]);
    let export = |hub, include_token| {
        f.action_ok(json!({"op":"export_hub_invite","hub":hub,"include_token":include_token}))
    };
    let redacted = export("work", false);
    assert_eq!(redacted["includes_token"], false);
    assert!(redacted["notice"].is_string());
    assert!(!redacted.to_string().contains("shared;key"));
    let full = export("work", true);
    assert_eq!(full["includes_token"], true);
    let json: Value = serde_json::from_str(full["invite"].as_str().unwrap()).unwrap();
    assert_eq!(json["token"], "shared;key");
    assert!(json.get("trust").is_none());
    let open = export("personal", true);
    assert_eq!(open["includes_token"], false);
    assert_eq!(open["auth_mode"], "none");
    assert!(open["notice"].is_string());
}

#[test]
fn setup_save_hub_rejects_preview_replay_before_discovery() {
    use std::os::unix::fs::MetadataExt;

    let f = Fixture::new(json!({}));
    f.daemon(&[]);
    let endpoint = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    endpoint.set_nonblocking(true).unwrap();
    let url = format!("http://{}", endpoint.local_addr().unwrap());
    let invite = format!("cito setup --hub work --url {url} --auth none");
    let snapshot = || {
        (
            fs::metadata(&f.config).unwrap().ino(),
            fs::read(&f.config).unwrap(),
        )
    };
    let before = snapshot();
    let preview = f.action_ok(json!({"op":"paste_hub_invite","parse_only":true,"invite":invite}));
    let config = &preview["config"];
    assert!(config.get("op").is_none());
    assert_eq!(config["resolved_name"], "work");
    assert_eq!(config["has_enabled_remote_default"], false);
    let review = &config["review"];
    assert!(review["revision"].is_string());
    let reject = |mut action: Value| {
        action["op"] = json!("setup_save_hub");
        let (status, receipt) = f.action(action.clone());
        assert_eq!(status, 400, "{action}: {receipt}");
        assert!(
            receipt["error"]
                .as_str()
                .unwrap()
                .starts_with("INVALID_INPUT:"),
            "{receipt}"
        );
        assert_eq!(snapshot(), before);
        assert_eq!(
            endpoint.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    };
    reject(config.clone());
    let mut replay = config.clone();
    replay.as_object_mut().unwrap().remove("review");
    reject(replay.clone());
    replay["review"] = json!("invalid");
    reject(replay);

    // Exercise each marker independently, including a null value and a nested patch.
    for (key, value) in [
        ("review", review),
        ("resolved_name", &config["resolved_name"]),
        (
            "has_enabled_remote_default",
            &config["has_enabled_remote_default"],
        ),
        ("invite", &json!(invite)),
    ] {
        reject(json!({"url":url, key:value}));
        reject(json!({"config":{"url":url, key:value}}));
    }
    reject(json!({"review":null,"config":{"url":url}}));
    let intent = json!({"invite":invite,"revision":review["revision"]});
    reject(json!({"config":{"url":url,"reviewed_invite":intent}}));

    // Token edits require their own destination binding even when the patch and
    // revision would otherwise match a valid review for the final endpoint.
    let mut edited = json!({"invite":format!("cito setup --url {url}/other"),
        "changes":{"url":url,"token":"replacement"},"token_url":format!("{url}/"),
        "op":"paste_hub_invite","parse_only":true});
    let normalized = f.action_ok(json!({"op":"paste_hub_invite","parse_only":true,
        "invite":"cito setup --url https://hub.example.com/team", "changes":{"token":"replacement"},
        "token_url":"https://HUB.example.com:443/team/"}));
    assert_eq!(normalized["config"]["review"]["has_invite_token"], true);
    let admitted = f.action_ok(edited.clone());
    assert_eq!(admitted["config"]["review"]["has_invite_token"], true);
    assert!(!admitted.to_string().contains("replacement"));
    for bound in [None, Some(json!(format!("{url}/other")))] {
        if let Some(bound) = bound {
            edited["token_url"] = bound;
        } else {
            edited.as_object_mut().unwrap().remove("token_url");
        }
        assert_eq!(f.daemon_client().http("/control", &edited).0, 400);
        let mut intent = edited.clone();
        intent["revision"] = admitted["config"]["review"]["revision"].clone();
        reject(json!({"reviewed_invite":intent,"set_default":false}));
    }

    reject(json!({"url":url,"token":"replacement","token_url":format!("{url}/other")}));
    reject(json!({"config":{"url":url,"token":"replacement","token_url":format!("{url}/other")}}));

    // The same preview can still be confirmed explicitly against the original Hub.
    let port = endpoint.local_addr().unwrap().port();
    drop(endpoint);
    f.hub_on(port);
    let saved =
        f.action_ok(json!({"op":"setup_save_hub","reviewed_invite":intent,"set_default":false}));
    assert_eq!(saved["committed"], true);
    assert!(saved["warning"].is_null(), "{saved}");
    assert_eq!(read_json(&f.config)["hubs"]["work"]["url"], url);
    f.action_ok(json!({"op":"setup_save_hub","name":"personal","name_explicit":true,"url":url,"enabled":false}));
    f.action_ok(json!({"op":"setup_save_hub","edit":true,"original_name":"personal","config":{"user":"bob"}}));
    assert_eq!(read_json(&f.config)["hubs"]["personal"]["user"], "bob");
}

#[test]
fn reviewed_invite_auto_listen_is_a_local_choice() {
    let f = Fixture::new(json!({}));
    f.daemon(&[]);
    let save = |clipboard: bool, local: Option<bool>| {
        // A disabled profile exercises review and persistence without discovery.
        let invite = json!({"name":"work","url":"https://hub.example.com","enabled":false,
            "authMode":"none","autoListen":clipboard,"auto_listen":clipboard})
        .to_string();
        let preview =
            f.action_ok(json!({"op":"paste_hub_invite","parse_only":true,"invite":invite}));
        let mut action = json!({"op":"setup_save_hub","set_default":false,
            "reviewed_invite":{"invite":invite,"revision":preview["config"]["review"]["revision"]}});
        if let Some(enabled) = local {
            action["auto_listen"] = json!(enabled);
        }
        assert_eq!(f.action_ok(action)["committed"], true);
        read_json(&f.config)["hubs"]["work"].clone()
    };

    assert!(save(true, None).get("autoListen").is_none());
    assert_eq!(save(false, Some(true))["autoListen"], true);
    assert_eq!(save(false, None)["autoListen"], true);
    assert_eq!(save(true, Some(false))["autoListen"], false);
    assert_eq!(save(true, None)["autoListen"], false);
}

#[test]
fn setup_print_invite_requires_running_shared_hub() {
    let blocked = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = blocked.local_addr().unwrap().port();
    let f = Fixture::new(json!({"host_hub":{"enabled":true,"bind":"127.0.0.1","port":port}}));
    f.daemon(&[]);
    let args = ["setup", "--print-invite", "--json"];
    let host = || f.snapshot()["settings"]["host_hub"].clone();
    assert_eq!(host()["enabled"], true);
    assert_eq!(host()["running"], false);
    let (ok, out, error) = f.command(NATIVE, &args, "");
    assert!(!ok && out.is_empty(), "{out} {error}");
    assert!(error.contains("Shared Hub is not running"), "{error}");
    drop(blocked);
    f.action_ok(json!({"op":"set_host_hub"}));
    assert_eq!(host()["running"], true);
    assert_eq!(http(port, "/health", None).0, 200);
    let (ok, out, error) = f.command(NATIVE, &args, "");
    assert!(ok, "{out} {error}");
    let receipt: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(receipt["invite_command"], host()["invite_command"]);
    assert!(receipt["invite_command"]
        .as_str()
        .unwrap()
        .contains(&format!(":{port}")));
}

#[test]
fn setup_retry_reloads_profile_and_round_trips_a_local_self_signal() {
    let f = Fixture::new(json!({}));
    let meta = f.provider("delivered_unconfirmed");
    let plugin = f.state.join("plugins/fixture");
    fs::rename(plugin.join("driver.py"), plugin.join("provider.py")).unwrap();
    fs::write(
        plugin.join("driver.py"),
        r#"
import io, json, pathlib, runpy, sys
root = pathlib.Path(__file__).parent
line = sys.stdin.readline()
if json.loads(line)['op'] == 'setup_apply' and (root / 'fail').exists():
    print(json.dumps({'ok': False, 'message': 'Fixture setup refused'}))
else:
    sys.stdin = io.StringIO(line)
    runpy.run_path(str(root / 'provider.py'))
"#,
    )
    .unwrap();
    fs::write(plugin.join("fail"), "").unwrap();
    let disconnected = plugin.join("disconnected");
    fs::write(&disconnected, "").unwrap();
    let daemon = f.daemon(&[]);
    assert_initial_fixture_setup(&f, false);

    let setup = || {
        f.command_builder(NATIVE, &["setup", "--enable", "fixture", "--json"])
            .output()
            .unwrap()
    };
    let failed = setup();
    assert_eq!(failed.status.code(), Some(1), "{failed:?}");
    assert!(String::from_utf8_lossy(&failed.stderr).contains("Fixture setup refused"));
    assert!(disconnected.exists());
    assert_initial_fixture_setup(&f, false);

    fs::remove_file(plugin.join("fail")).unwrap();
    let retried = setup();
    assert!(retried.status.success(), "{retried:?}");
    let receipt: Value = serde_json::from_slice(&retried.stdout).unwrap();
    assert_eq!(receipt["ok"], true, "{receipt}");
    assert!(!disconnected.exists());
    f.stop(daemon);
    let reloaded = f.daemon(&[]);
    assert_ne!(f.pid(reloaded), f.pid(daemon));
    assert_initial_fixture_setup(&f, true);

    let agent = enroll(&f, meta.clone());
    enroll(&f, human());
    let original = f.tool(
        "cito_send",
        json!({"hub":"local","to":"@self","message":"Review this"}),
        meta.clone(),
    );
    assert_eq!(original["ok"], true, "{original}");
    let human_message = || {
        f.rows("SELECT signal_id,listener_id FROM local_signals WHERE hub='local' AND message='Review this'")
    };
    wait(|| !human_message().is_empty());
    let received = human_message();
    assert_eq!(received.len(), 1);
    let human = f.rows("SELECT listener_id FROM local_listeners WHERE hub='local' AND harness='human' AND status='ACTIVE'");
    assert_eq!(human, [json!({"listener_id":received[0]["listener_id"]})]);
    let returned = f.action_ok(
        json!({"op":"send_signal","hub":"local","to":agent["listener_id"],
        "message":"Reviewed","in_reply_to":received[0]["signal_id"]}),
    );
    assert_eq!(returned["ok"], true, "{returned}");
    wait(|| {
        f.rows("SELECT signal_id FROM local_signals WHERE hub='local' AND message='Reviewed'")
            .len()
            == 1
    });
    let inbox = f.tool("cito_inbox", json!({"hub":"local","ack_all":false}), meta);
    let signals = inbox["signals"].as_array().unwrap();
    assert_eq!(signals.len(), 1, "{inbox}");
    assert_eq!(signals[0]["message"], "Reviewed");
    let hub = f.db("hub.sqlite");
    let rows = hub
        .query(
            "SELECT seq, CAST(data AS TEXT) AS data FROM hub_signals ORDER BY seq",
            &[],
        )
        .unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0]["seq"], original["seq"]);
    assert_eq!(rows[1]["seq"], returned["seq"]);
    let original_row: Value = serde_json::from_str(rows[0]["data"].as_str().unwrap()).unwrap();
    let return_row: Value = serde_json::from_str(rows[1]["data"].as_str().unwrap()).unwrap();
    assert_eq!(original_row["to"], received[0]["listener_id"]);
    assert_eq!(original_row["from"]["listener_id"], agent["listener_id"]);
    assert_eq!(return_row["to"], agent["canonical_listener_id"]);
    assert_eq!(return_row["in_reply_to"], original_row["signal_id"]);
}

// Health is available before initial setup inspections finish. Establish the
// settled projection before measuring cache reuse or changing the provider.
fn assert_initial_fixture_setup(f: &Fixture, configured: bool) {
    let (status, snapshot) = f.action(json!({"op":"get_snapshot"}));
    assert_eq!(status, 200);
    let app = snapshot["settings"]["apps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|app| app["id"] == "fixture")
        .unwrap();
    assert_eq!(app["configured"], configured, "{app}");
}

#[test]
fn cold_setup_inspection_projects_checking_before_ready() {
    let f = Fixture::new(json!({}));
    f.provider("delivered");
    let options_path = f.state.join("plugins/fixture/options.json");
    let gate = f.dir.join("release-initial-inspection");
    let mut options: Value = read_json(&options_path);
    options["setup_gate"] = json!(gate);
    options["setup_gate_timeout_ms"] = json!(5000);
    fs::write(&options_path, options.to_string()).unwrap();
    f.recording_daemon();
    let app = |frame: &Value| {
        frame["settings"]["apps"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|app| app["id"] == "fixture")
            .cloned()
            .unwrap_or_default()
    };
    let pending = app(&f.snapshot());
    fs::write(&gate, "").unwrap();
    assert_eq!(pending["status"], "checking", "{pending}");
    assert_eq!(pending["detail"], "Checking setup…");
    assert_eq!(pending.get("configured"), Some(&Value::Null));
    assert_eq!(pending["installed"], false);
    assert_eq!(pending["paths"], json!([]));
    wait(|| {
        ui_frames(&f)
            .iter()
            .any(|frame| app(frame)["status"] == "ready")
    });
    let ready = app(&f.snapshot());
    assert_eq!(ready["status"], "ready", "{ready}");
    assert_eq!(ready["configured"], true);
    assert_eq!(ready["detail"], "Connected");
    assert_eq!(ready["needs_reload"], false);
}

#[test]
fn setup_inspection_cache_and_hub_rename_migrate_persistent_state() {
    let f = Fixture::new(
        json!({"hub_order":["work","local","blocked"],"hubs":{"local":{"url":"local://"},"work":{"url":"https://hub.example.com","enabled":false}}}),
    );
    f.provider("delivered");
    let daemon = f.daemon(&[]);
    assert_initial_fixture_setup(&f, true);
    let count = || {
        fs::read_to_string(f.state.join("plugins/fixture/calls.jsonl"))
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|r| r["op"] == "setup_inspect")
            .count()
    };
    let initial = count();
    assert_eq!(initial, 1);
    for _ in 0..3 {
        f.action_ok(json!({"op":"get_snapshot"}));
    }
    assert_eq!(count(), initial, "Snapshots reuse setup inspection");
    f.action_ok(json!({"op":"setup_apply","harness":"fixture"}));
    assert_eq!(count(), initial + 1);
    f.action_ok(json!({"op":"setup_remove_app","harness":"fixture"}));
    assert_eq!(count(), initial + 2);
    let db = f.db("state.sqlite");
    db.execute("INSERT INTO local_listeners(hub,listener_id,principal_id,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status,hub_url) SELECT 'work',listener_id,principal_id,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,'UNLISTENED','https://hub.example.com' FROM local_listeners WHERE hub='local' AND harness='human'",&[]).unwrap();
    db.execute("INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state) SELECT 'work','pending',listener_id,1,0,'bob','laptop','','Keep','now',9999999999999,'STORED_PASSIVE' FROM local_listeners WHERE hub='work'; INSERT INTO pending_hub_acks(hub,node_id,signal_id,channel_id,acked_at_ms,hub_url,principal_id) SELECT hub,listener_id,'pending','device:human',1,hub_url,principal_id FROM local_listeners WHERE hub='work'; INSERT INTO pending_hub_detaches(hub,listener_id,hub_url) SELECT hub,listener_id,hub_url FROM local_listeners WHERE hub='work'",&[]).unwrap();
    fs::write(f.state.join("oidc-token-work.json"), "retained credential").unwrap();
    f.action_ok(json!({"op":"setup_save_hub","edit":true,"original_name":"work","name":"cloud","url":"https://hub.example.com","enabled":false}));
    for table in [
        "local_listeners",
        "local_signals",
        "pending_hub_acks",
        "pending_hub_detaches",
    ] {
        assert_eq!(
            db.query(&format!("SELECT hub FROM {table} WHERE hub='cloud'"), &[])
                .unwrap()
                .len(),
            1,
            "{table}"
        );
        assert!(db
            .query(&format!("SELECT hub FROM {table} WHERE hub='work'"), &[])
            .unwrap()
            .is_empty());
    }
    assert!(!f.state.join("oidc-token-work.json").exists());
    assert_eq!(
        fs::read_to_string(f.state.join("oidc-token-cloud.json")).unwrap(),
        "retained credential"
    );
    db.execute("CREATE TRIGGER reject_rename BEFORE UPDATE ON local_listeners WHEN NEW.hub='blocked' BEGIN SELECT RAISE(ABORT,'injected rename failure'); END",&[]).unwrap();
    let failed = f.action(json!({"op":"setup_save_hub","edit":true,"original_name":"cloud","name":"blocked","url":"https://hub.example.com","enabled":false}));
    assert_eq!(failed.0, 200, "{failed:?}");
    assert_eq!(failed.1["committed"], true, "{failed:?}");
    assert!(failed.1["warning"]
        .as_str()
        .unwrap()
        .contains("injected rename failure"));
    let config: Value = read_json(&f.config);
    assert!(config["hubs"].get("cloud").is_none());
    assert_eq!(config["hubs"]["blocked"]["enabled"], false);
    assert_eq!(config["hub_order"], json!(["blocked", "local"]));
    assert_eq!(config["pending_hub_rename"]["from"], "cloud");
    assert_eq!(config["pending_hub_rename"]["to"], "blocked");
    assert!(f.state.join("oidc-token-cloud.json").exists());
    assert!(!f.state.join("oidc-token-blocked.json").exists());
    assert_eq!(
        db.query("SELECT * FROM local_listeners WHERE hub='cloud'", &[])
            .unwrap()
            .len(),
        1
    );
    f.stop(daemon);
    db.execute("DROP TRIGGER reject_rename", &[]).unwrap();
    f.daemon(&[]);
    assert!(read_json(&f.config).get("pending_hub_rename").is_none());
    assert!(!f.state.join("oidc-token-cloud.json").exists());
    assert_eq!(
        fs::read(f.state.join("oidc-token-blocked.json")).unwrap(),
        b"retained credential"
    );
    assert_eq!(
        f.rows("SELECT hub,message FROM local_signals WHERE signal_id='pending'"),
        [json!({"hub":"blocked","message":"Keep"})]
    );
}
#[test]
fn setup_refresh_preserves_cached_settings_without_blocking_hub_or_mcp_and_fences_stale_generations(
) {
    let f = Fixture::new(json!({}));
    let meta = f.provider("delivered");
    f.daemon(&[]);
    assert_initial_fixture_setup(&f, true);
    let options_path = f.state.join("plugins/fixture/options.json");
    let calls_path = f.state.join("plugins/fixture/calls.jsonl");
    let gate = f.dir.join("release-setup");
    let mut options: Value = read_json(&options_path);
    options["configured"] = json!(false);
    options["setup_gate"] = json!(gate);
    fs::write(&options_path, options.to_string()).unwrap();
    let count = |op: &str| {
        fs::read_to_string(&calls_path)
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|r| r["op"] == op)
            .count()
    };
    std::thread::scope(|scope| {
        let daemon = f.daemon_client();
        let first = scope
            .spawn(move || daemon.http("/ui", &json!({"op":"setup_apply","harness":"fixture"})));
        wait(|| count("setup_inspect") >= 2);
        let start = std::time::Instant::now();
        let snapshot = f.action(json!({"op":"get_snapshot"}));
        let peers = f.tool("cito_find", json!({}), meta);
        let elapsed = start.elapsed();
        let cached = snapshot.1["settings"]["apps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == "fixture")
            .unwrap()["configured"]
            .clone();
        options["configured"] = json!(true);
        fs::write(&options_path, options.to_string()).unwrap();
        let daemon = f.daemon_client();
        let second = scope
            .spawn(move || daemon.http("/ui", &json!({"op":"setup_apply","harness":"fixture"})));
        wait(|| count("setup_apply") >= 2);
        fs::write(&gate, "").unwrap();
        let first = first.join().unwrap();
        let second = second.join().unwrap();
        assert_eq!(snapshot.0, 200);
        assert_eq!(peers["ok"], true);
        assert_eq!(cached, true, "Refresh must retain the previous projection");
        assert!(
            elapsed < std::time::Duration::from_millis(800),
            "Blocked setup held service: {elapsed:?}"
        );
        assert_eq!(first.0, 200);
        assert_eq!(second.0, 200);
    });
    assert!(
        count("setup_inspect") >= 3,
        "A superseded inspection must refresh at the current generation"
    );
    let snapshot = f.snapshot();
    assert_eq!(
        snapshot["settings"]["apps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == "fixture")
            .unwrap()["configured"],
        true
    );
}
#[test]
fn directory_reports_the_filtered_local_total_beyond_its_display_cap() {
    let host = Fixture::new(json!({}));
    let (_, work) = host.hub();
    let unavailable = port();
    let f = Fixture::new(json!({"default_hub":"local","hubs":{
        "local":{"url":"local://"},
        "work":{"url":format!("http://127.0.0.1:{work}")},
        "offline":{"url":format!("http://127.0.0.1:{unavailable}")}
    }}));
    f.provider("delivered");
    let options = f.state.join("plugins/fixture/options.json");
    let mut config = read_json(&options);
    config["sessions"] = json!((0..57)
        .map(
            |i| json!({"harness":"fixture","session_id":format!("note-{i:02}"),
        "title":if i < 54 { "Review notes" } else { "Archive" },"cwd":"/workspace"})
        )
        .collect::<Vec<_>>());
    fs::write(options, config.to_string()).unwrap();
    f.recording_daemon();
    f.action_ok(json!({"op":"setup_apply","harness":"fixture"}));
    let query = |query| {
        f.action_ok(json!({"op":"query_directory","hub":"local","harness":"fixture","query":query}))
    };
    wait(|| {
        query("")["local_candidates"]
            .as_array()
            .is_some_and(|rows| rows.len() == 50)
    });
    for (term, shown, total) in [
        ("", 50, 57),
        ("review", 50, 54),
        ("archive", 3, 3),
        ("missing", 0, 0),
    ] {
        let page = query(term);
        assert_eq!(page["local_candidate_total"], total, "{page}");
        assert_eq!(
            page["local_discovery_reason"],
            json!((total == 0).then_some("no_matches")),
            "{page}"
        );
        assert_eq!(
            page["local_candidates"].as_array().unwrap().len(),
            shown,
            "{page}"
        );
    }
    let directory = |request, hub, query| {
        let raw = f.action_ok(
            json!({"op":"query_directory","request_id":request,"hub":hub,"query":query}),
        );
        assert!(raw.get("effective_scope").is_none(), "{raw}");
        let receipt = || {
            ui_frames(&f)
                .into_iter()
                .find(|frame| frame["op"] == "directory" && frame["request_id"] == request)
        };
        wait(|| receipt().is_some());
        (raw, receipt().unwrap())
    };
    let (raw, all) = directory("all-hubs", "", "");
    assert!(raw["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|warning| warning.as_str().unwrap().starts_with("offline:")));
    assert_eq!(all["query_outcome"]["status"], "partial");
    assert!(!all["peers"].as_array().unwrap().is_empty());
    assert!(all["hub_outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["hub"] == "offline" && row["status"] == "unavailable"));
    let (_, work) = directory("work-only", "", "hub:WORK archive");
    assert_eq!(
        work["effective_scope"],
        json!({"constraint":"resolved","hubs":["work"],"searched_hubs":["work"]})
    );
    assert_eq!(work["query_outcome"]["status"], "ok");
    assert_eq!(work["warnings"], json!([]));
    assert_eq!(work["warning_kinds"], json!({}));
    assert_eq!(work["matched_count"], 0);
    assert_eq!(work["local_candidate_total"], 3);
    assert!(work["local_candidates"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["hub"] == "work"));
    for (request, hub, query, expected) in [
        ("conflict", "local", "hub:work", "conflict"),
        ("unknown", "", "hub:unknown", "unknown"),
    ] {
        let (_, frame) = directory(request, hub, query);
        assert_eq!(frame["effective_scope"]["constraint"], expected);
        assert_eq!(frame["query_outcome"]["status"], expected);
        assert_eq!(frame["hub_outcomes"], json!([]));
        assert_eq!(frame["peers"], json!([]));
        assert_eq!(frame["local_candidates"], json!([]));
    }
    let mcp = f.tool("cito_find", json!({}), json!({}));
    assert!(mcp.get("query_outcome").is_none());
    assert!(mcp["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|warning| warning["hub"] == "offline"));
}

#[test]
fn settings_app_setup_projects_safe_partial_and_unknown_outcomes() {
    let f = Fixture::new(json!({}));
    f.provider("delivered");
    let dir = f.state.join("plugins/fixture");
    fs::write(dir.join("driver.py"), r#"import json, pathlib, sys
root = pathlib.Path(__file__).parent
request = json.loads(sys.stdin.readline())
if request['op'] != 'setup_apply':
    print(json.dumps(dict(ok=True, installed=True, configured=False, paths=[], sessions=[])))
else:
    mode = (root/'mode').read_text()
    if mode != 'conflict': (root/mode).write_text('installed')
    if mode == 'unknown': sys.exit(1)
    def action(target, status):
        return dict(target=target, status=status, path='/private/setup-config', backupPath='/private/setup-backup', detail='Driver diagnostic with /private/setup-config')
    actions = [action('settings', 'conflict')]
    if mode == 'partial': actions.insert(0, action('registration', 'created'))
    print(json.dumps(dict(ok=mode == 'conflict', actions=actions)))
"#).unwrap();
    f.recording_daemon();
    for mode in ["conflict", "partial", "unknown"] {
        fs::write(dir.join("mode"), mode).unwrap();
        let (status, receipt) =
            f.action(json!({"op":"setup_apply","harness":"fixture","request_id":mode}));
        assert_eq!(status, 400, "{receipt}");
        assert_eq!(receipt["ok"], false);
        assert_eq!(dir.join(mode).exists(), mode != "conflict");
        let readback = || {
            ui_frames(&f)
                .into_iter()
                .find(|frame| frame["request_id"] == mode && frame["op"] == "settings")
        };
        wait(|| readback().is_some());
        let frame = readback().unwrap();
        assert_eq!(frame["source_op"], "setup_apply");
        assert_eq!(frame["target"], json!({"harness":"fixture"}));
        for wire in [&receipt, &frame] {
            assert!(!wire.to_string().contains("/private/setup"));
            assert!(!wire.to_string().contains("Driver diagnostic"));
            if mode == "unknown" {
                assert_eq!(wire["outcome_unknown"], true);
                assert!(wire.get("committed").is_none());
                assert_eq!(wire["app_outcomes"], json!([]));
            } else {
                assert_eq!(wire["committed"], mode == "partial");
                assert_eq!(wire["error_code"], "SETUP_CONFLICT");
                let mut expected = vec![
                    json!({"target":"settings","status":"conflict","detail":"Existing configuration conflicts with setup."}),
                ];
                if mode == "partial" {
                    expected.insert(0, json!({"target":"registration","status":"created","detail":"Integration created."}));
                }
                assert_eq!(wire["app_outcomes"], json!(expected));
            }
        }
    }
}

#[test]
fn setup_apply_uses_reloaded_command_and_leaves_snapshot_available() {
    let f = Fixture::new(json!({}));
    let meta = f.provider("delivered");
    let dir = f.state.join("plugins/fixture");
    let old = dir.join("driver.py");
    let driver = r#"import json, pathlib, sys, time, os
root = pathlib.Path(__file__).parent
old = pathlib.Path(__file__).name == 'driver.py'
request = json.loads(sys.stdin.readline())
op = request['op']
reply = dict(ok=True, installed=True, configured=True, paths=[], actions=[])
def gate(entered, release):
    (root/entered).touch()
    deadline = time.monotonic() + 3
    while not (root/release).exists():
        if time.monotonic() >= deadline: sys.exit(1)
        time.sleep(.005)
if op == 'setup_apply' and not old: gate('entered','release')
if op == 'resolve_caller': reply['caller'] = dict(harness='fixture',session_id='session-1',cwd=str(root),title='Current',endpoint_pid=os.getppid())
if op == 'probe': reply.update(status='alive', current_session_id='session-1')
if op == 'discover_sessions':
    if old and (root/'arm').exists(): gate('old-flight','finish-old')
    reply['sessions'] = [dict(harness='fixture',session_id='old-session' if old else 'new-session',cwd=str(root))]
if op == 'update_badge' and request['badge']:
    (root/('old-badge' if old else 'new-badge')).write_text(request['badge'])
print(json.dumps(reply))
"#;
    fs::write(&old, driver).unwrap();
    f.daemon(&[]);
    assert_eq!(
        f.tool("cito_listen", json!({"about":"Badge target"}), meta)["ok"],
        true
    );
    wait(|| dir.join("old-badge").exists());
    assert!(f.snapshot()["available"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["session_id"] == "old-session"));
    fs::write(dir.join("arm"), b"").unwrap();
    f.action_ok(json!({"op":"set_auto_listen","hub":"local","enabled":true}));
    wait(|| dir.join("old-flight").exists());
    let manifest = dir.join("plugin.json");
    let mut changed: Value = read_json(&manifest);
    changed["command"] = json!(["python3", "./updated.py"]);
    fs::write(dir.join("updated.py"), driver).unwrap();
    fs::write(manifest, changed.to_string()).unwrap();
    std::thread::scope(|scope| {
        let daemon = f.daemon_client();
        let pending = scope
            .spawn(move || daemon.http("/ui", &json!({"op":"setup_apply","harness":"fixture"})));
        wait(|| dir.join("entered").exists());
        fs::remove_file(&old).unwrap();
        fs::write(dir.join("finish-old"), b"").unwrap();
        let snapshot = f.action(json!({"op":"get_snapshot"}));
        fs::write(dir.join("release"), b"done").unwrap();
        assert_eq!(snapshot.0, 200);
        let available = snapshot.1["available"].as_array().unwrap();
        assert!(
            available.iter().any(|r| r["session_id"] == "new-session"),
            "{available:?}"
        );
        assert!(available.iter().all(|r| r["session_id"] != "old-session"));
        wait(|| dir.join("new-badge").exists());
        assert_eq!(
            fs::read(dir.join("old-badge")).unwrap(),
            fs::read(dir.join("new-badge")).unwrap()
        );
        let receipt = pending.join().unwrap();
        assert_eq!(receipt.0, 200, "{}", receipt.1);
        assert_eq!(receipt.1["committed"], true);
    });
}

#[test]
fn disconnect_checks_config_after_plugin_preflight_before_removing_files() {
    let f = Fixture::new(json!({"hubs":{"work":{"url":"http://127.0.0.1:1","enabled":false}}}));
    f.provider("delivered");
    let dir = f.state.join("plugins/fixture");
    fs::write(
        dir.join("driver.py"),
        r#"import json, pathlib, sys, time
root = pathlib.Path(__file__).parent
req = json.loads(sys.stdin.readline())
if req['op'] == 'setup_remove':
    if req['dry_run']:
        (root/'preflight').touch()
        deadline = time.monotonic() + 4
        while not (root/'release').exists() and time.monotonic() < deadline: time.sleep(.005)
    else: (root/'integration').unlink()
print(json.dumps(dict(ok=True, installed=True, configured=True, paths=[], actions=[], sessions=[])))
"#,
    )
    .unwrap();
    fs::write(dir.join("integration"), b"configured").unwrap();
    f.daemon(&[]);
    for purge in [false, true] {
        std::thread::scope(|threads| {
            let daemon = f.daemon_client();
            let disconnect = threads.spawn(move || {
                daemon.http(
                    "/control",
                    &json!({"op":"setup_disconnect_all","purge_data":purge}),
                )
            });
            wait(|| dir.join("preflight").exists());
            let update = f.action(json!({"op":"setup_toggle_hub","hub":"work","enabled":!purge}));
            fs::write(dir.join("release"), "").unwrap();
            assert_eq!(update.0, 200, "{update:?}");
            let (status, body) = disconnect.join().unwrap();
            assert_eq!(status, 400, "{body}");
            assert!(body.to_string().contains("STALE_GENERATION"), "{body}");
        });
        assert_eq!(fs::read(dir.join("integration")).unwrap(), b"configured");
        assert_eq!(read_json(&f.config)["hubs"]["work"]["enabled"], !purge);
        for name in ["preflight", "release"] {
            fs::remove_file(dir.join(name)).unwrap();
        }
    }
}

#[test]
fn incomplete_activity_purge_keeps_same_owner_on_fresh_databases() {
    let f = fixture_at_state(json!({}), |f| f.home.join(".cito"));
    let daemon = f.daemon(&[]);
    let instance = f.rows("SELECT id FROM local_instance");
    // A regular file cannot be removed with remove_dir_all, regardless of test UID.
    fs::write(f.state.join("activity"), "not a directory").unwrap();
    let (status, receipt) = f.action(json!({"op":"setup_disconnect_all","purge_data":true}));
    assert_eq!(status, 400, "{receipt}");
    assert_eq!(receipt["ok"], false, "{receipt}");
    assert_eq!(receipt["committed"], true, "{receipt}");
    assert!(
        receipt.to_string().contains("RESET_INCOMPLETE"),
        "{receipt}"
    );
    assert_ne!(f.rows("SELECT id FROM local_instance"), instance);
    assert_eq!(
        f.rows("SELECT pid FROM daemon_owner")[0]["pid"],
        f.pid(daemon)
    );
    fs::remove_file(f.state.join("activity")).unwrap();
    assert_eq!(f.snapshot()["hubs"][0]["status"], "connected");
}

#[test]
fn setup_receipts_wait_for_post_mutation_inspections() {
    let f = Fixture::new(json!({}));
    f.provider("delivered");
    let options_path = f.state.join("plugins/fixture/options.json");
    let calls_path = f.state.join("plugins/fixture/calls.jsonl");
    let mut options: Value = read_json(&options_path);
    options["configured"] = json!(false);
    fs::write(&options_path, options.to_string()).unwrap();
    f.recording_daemon();
    assert_initial_fixture_setup(&f, false);
    let frames = || ui_frames(&f);
    let inspections = || {
        fs::read_to_string(&calls_path)
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|row| row["op"] == "setup_inspect")
            .count()
    };
    let configured = |frame: &Value| {
        frame["settings"]["apps"]
            .as_array()
            .unwrap_or_else(|| panic!("Missing settings apps in {frame}"))
            .iter()
            .find(|app| app["id"] == "fixture")
            .unwrap()["configured"]
            .clone()
    };
    for (index, (op, expected)) in [
        ("setup_apply", true),
        ("setup_remove_app", false),
        ("setup_apply", true),
        ("setup_disconnect_all", false),
    ]
    .into_iter()
    .enumerate()
    {
        let request_id = format!("setup-{index}");
        let marker = format!("while-blocked-{index}");
        let gate = f.dir.join(format!("release-setup-{index}"));
        let before = inspections();
        options["configured"] = json!(expected);
        options["setup_gate"] = json!(gate);
        options["setup_gate_timeout_ms"] = json!(5000);
        fs::write(&options_path, options.to_string()).unwrap();
        let action = json!({"op":op,"harness":"fixture","request_id":request_id});
        let daemon = f.daemon_client();
        std::thread::scope(|scope| {
            let pending = scope.spawn(move || daemon.http("/ui", &action));
            wait(|| inspections() > before);
            let snapshot = f.snapshot();
            // This unrelated correlated frame is an ordered mailbox barrier.
            f.action_ok(json!({"op":"open_menu","request_id":marker}));
            wait(|| frames().iter().any(|frame| frame["request_id"] == marker));
            let premature = frames()
                .into_iter()
                .filter(|frame| frame["request_id"] == request_id)
                .map(|frame| json!({"op":frame["op"],"configured":configured(&frame)}))
                .collect::<Vec<_>>();
            fs::write(&gate, "").unwrap();
            let response = pending.join().unwrap();
            assert_eq!(response.0, 200, "{response:?}");
            assert_eq!(
                configured(&snapshot),
                !expected,
                "Cached projection must remain available while refreshing"
            );
            assert!(
                premature.is_empty(),
                "{op} acknowledged before inspection settled: {premature:?}"
            );
        });
        wait(|| {
            ["settings", "state"].into_iter().all(|op| {
                frames()
                    .iter()
                    .any(|frame| frame["request_id"] == request_id && frame["op"] == op)
            })
        });
        let receipts = frames()
            .into_iter()
            .filter(|frame| frame["request_id"] == request_id)
            .collect::<Vec<_>>();
        assert_eq!(
            receipts.len(),
            2,
            "One settings receipt and one state receipt per successful action"
        );
        for receipt in receipts {
            assert_eq!(receipt["ok"], true);
            assert_eq!(receipt["source_op"], op);
            assert_eq!(
                configured(&receipt),
                expected,
                "{op}: {} receipt",
                receipt["op"]
            );
        }
    }
}
#[test]
fn auto_listen_reenrollment_preserves_ui_scope_on_the_hub() {
    let host = Fixture::new(json!({}));
    let (_, port) = host.hub();
    let f = Fixture::new(
        json!({"defaultHub":"work","hubs":{"work":{"url":format!("http://127.0.0.1:{port}"),"defaultScope":"self","autoListen":true}}}),
    );
    f.provider("delivered");
    let provider = f.state.join("plugins/fixture");
    let mut manifest = read_json(provider.join("plugin.json"));
    manifest["displayName"] = json!("Pi");
    fs::write(provider.join("plugin.json"), manifest.to_string()).unwrap();
    let mut options = read_json(provider.join("options.json"));
    options["cwd"] = json!("/");
    options["title"] = json!("");
    options["endpoint_pid"] = json!(std::process::id());
    options["sessions"] = json!([{"harness":"fixture","session_id":options["session_id"],
        "cwd":options["cwd"],"endpoint_pid":options["endpoint_pid"],"about":"Release audit"}]);
    fs::write(provider.join("options.json"), options.to_string()).unwrap();
    f.daemon(&[]);
    let active = || {
        f.rows("SELECT listener_id,scope,title,about FROM local_listeners WHERE hub='work' AND harness='fixture' AND listen_mode='auto' AND status='ACTIVE'")
    };
    wait(|| !active().is_empty());
    let before = &active()[0];
    assert_eq!(before["scope"], "workspace");
    assert_eq!(before["title"], "Release audit");
    assert_eq!(before["about"], "Release audit");
    f.action_ok(
        json!({"op":"set_scope","hub":"work","listener_id":before["listener_id"],"scope":"self"}),
    );
    f.action_ok(json!({"op":"set_auto_listen","hub":"work","enabled":false}));
    assert!(active().is_empty());
    f.action_ok(json!({"op":"set_auto_listen","hub":"work","enabled":true}));
    wait(|| !active().is_empty());
    assert_eq!(active()[0]["scope"], "self");
    let directory = f.tool(
        "cito_find",
        json!({"hub":"work","harness":"fixture"}),
        json!({}),
    );
    let listener = &directory["listeners"][0];
    assert_eq!(listener["listener_id"], before["listener_id"]);
    assert_eq!(listener["scope"], "self");
}

#[test]
fn u1_synthetic_sessions_follow_explicit_configuration_without_global_hardcoding() {
    let host = Fixture::new(json!({}));
    let (_, port) = host.hub();
    let f = Fixture::new(
        json!({"hubs":{"local":{"url":"local://"},"work":{"url":format!("http://127.0.0.1:{port}"),"autoListen":false}},"defaultHub":"local"}),
    );
    f.provider("delivered");
    let daemon = f.daemon(&[]);
    let snapshot = || f.snapshot();
    let local_auto_listen = || {
        snapshot()["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|hub| hub["name"] == "local")
            .unwrap()["auto_listen"]
            .clone()
    };
    wait(|| {
        snapshot()["available"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["harness"] == "fixture")
    });
    let options = f.state.join("plugins/fixture/options.json");
    let mut config: Value = read_json(&options);
    config["configured"] = json!(false);
    fs::write(&options, config.to_string()).unwrap();
    f.action_ok(json!({"op":"setup_apply","harness":"fixture"}));
    assert_eq!(snapshot()["available"], json!([]));
    config["configured"] = json!(true);
    fs::write(&options, config.to_string()).unwrap();
    f.action_ok(json!({"op":"setup_apply","harness":"fixture"}));
    assert!(snapshot()["available"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["harness"] == "fixture"));
    f.action_ok(json!({"op":"set_auto_listen","hub":"local","enabled":true}));
    f.action_ok(
        json!({"op":"unlisten_session","hub":"local","harness":"fixture","session_id":"session-1"}),
    );
    assert_eq!(local_auto_listen(), true);
    f.stop(daemon);
    let mut preferences: Value = read_json(&f.config);
    preferences["hubs"]["local"]["autoListen"] = json!(true);
    fs::write(&f.config, preferences.to_string()).unwrap();
    config["session_id"] = json!("live");
    let mut sessions: Vec<Value> = (0..8).map(|i| json!({"harness":"fixture","session_id":format!("historical-{i}"),"title":"History","cwd":"/tmp"})).collect();
    sessions.extend([
        json!({"harness":"fixture","session_id":"reload","title":"Reload","cwd":"/tmp","endpoint_pid":std::process::id(),"needs_reload":true}),
        json!({"harness":"fixture","session_id":"live","title":"Live","cwd":"/tmp","endpoint_pid":std::process::id()}),
        json!({"harness":"fixture","session_id":"departed","title":"Departed","cwd":"/tmp","endpoint_pid":i32::MAX})
    ]);
    config["sessions"] = json!(sessions);
    fs::write(&options, config.to_string()).unwrap();
    // Observe enrollment without triggering discovery through a snapshot.
    f.daemon(&[]);
    wait(|| {
        !f.rows("SELECT 1 FROM local_listeners WHERE harness='fixture' AND session_id='live' AND status='ACTIVE'").is_empty()
    });
    assert!(snapshot()["listeners"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["harness"] == "fixture" && v["session_id"] == "live"));
    let rows = f
        .rows("SELECT session_id FROM local_listeners WHERE harness='fixture' AND status='ACTIVE'");
    assert_eq!(rows, vec![json!({"session_id":"live"})]);
    assert_eq!(local_auto_listen(), true);
    let before = f.rows(
        "SELECT owner_token FROM local_listeners WHERE harness=\'fixture\' AND session_id=\'live\'",
    )[0]
    .clone();
    config["configured"] = json!(false);
    config["status"] = json!("closed_definitive");
    fs::write(&options, config.to_string()).unwrap();
    wait(|| {
        f.rows(
            "SELECT status FROM local_listeners WHERE harness=\'fixture\' AND session_id=\'live\'",
        )[0]["status"]
            == "UNLISTENED"
    });
    f.action_ok(
        json!({"op":"unlisten_session","hub":"local","harness":"fixture","session_id":"live"}),
    );
    assert_eq!(
        local_auto_listen(),
        true,
        "An inactive-row pause must not disable Auto-Listen"
    );
    config["configured"] = json!(true);
    config["status"] = json!("alive");
    fs::write(&options, config.to_string()).unwrap();
    f.action_ok(json!({"op":"refresh_available"}));
    assert_eq!(f.rows("SELECT user_stopped FROM local_listeners WHERE harness='fixture' AND session_id='live'")[0]["user_stopped"],1);
    assert_eq!(
        f.rows("SELECT status FROM local_listeners WHERE harness='fixture' AND session_id='live'")
            [0]["status"],
        "UNLISTENED"
    );
    f.action_ok(json!({"op":"set_auto_listen","hub":"local","enabled":true}));
    assert_eq!(f.rows("SELECT status,user_stopped FROM local_listeners WHERE harness='fixture' AND session_id='live'"), [json!({"status":"UNLISTENED","user_stopped":1})]);
    f.action_ok(json!({"op":"listen_session","hub":"local","harness":"fixture","session_id":"live","endpoint_pid":std::process::id(),"cwd":"/tmp"}));
    wait(|| {
        snapshot()["listeners"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["harness"] == "fixture" && r["session_id"] == "live")
    });
    assert_ne!(f.rows("SELECT owner_token FROM local_listeners WHERE harness=\'fixture\' AND session_id=\'live\'")[0]["owner_token"], before["owner_token"], "A recovered endpoint needs a new local binding");
    let recovered = f.rows(
        "SELECT owner_token FROM local_listeners WHERE harness=\'fixture\' AND session_id=\'live\'",
    )[0]
    .clone();
    // The PID stays alive while the endpoint switches identities between discovery passes.
    config["session_id"] = json!("replacement");
    config["sessions"] = json!([{"harness":"fixture","session_id":"replacement","title":"New session","cwd":"/tmp","endpoint_pid":std::process::id()}]);
    config["status"] = json!("switched");
    // Let the concurrent probe revoke after the enrollment pass snapshots rows.
    config["setup_delay_ms"] = json!(200);
    fs::write(&options, config.to_string()).unwrap();
    wait(|| {
        f.rows(
            "SELECT status FROM local_listeners WHERE harness=\'fixture\' AND session_id=\'live\'",
        )[0]["status"]
            == "UNLISTENED"
    });
    assert!(f.rows("SELECT updated_at FROM local_listeners WHERE harness=\'fixture\' AND session_id=\'live\'")[0]["updated_at"].as_u64().unwrap()>0);
    config["status"] = json!("alive");
    config.as_object_mut().unwrap().remove("setup_delay_ms");
    fs::write(&options, config.to_string()).unwrap();
    // Wait for the next confirmed discovery, not a fixed sleep or explicit cache refresh.
    wait(|| {
        snapshot()["listeners"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["harness"] == "fixture" && r["session_id"] == "replacement")
    });
    let old = &f.rows("SELECT status,owner_token FROM local_listeners WHERE harness=\'fixture\' AND session_id=\'live\'")[0];
    assert_eq!(
        old["owner_token"], recovered["owner_token"],
        "No intermediate re-enrollment from the pre-revocation cache"
    );
    assert_eq!(old["status"], "UNLISTENED");
    // Exercise wake-dispatch revocation independently of the probe path above.
    let dispatched=f.rows("SELECT listener_id,owner_token FROM local_listeners WHERE harness='fixture' AND session_id='replacement'")[0].clone();
    f.db("state.sqlite").execute("UPDATE local_listeners SET updated_at=1 WHERE harness='fixture' AND session_id='replacement'",&[]).unwrap();
    config["outcome"] = json!("session_switched");
    config["sessions"] = json!([{"harness":"fixture","session_id":"dispatch-replacement","title":"After dispatch","cwd":"/tmp","endpoint_pid":std::process::id()}]);
    fs::write(&options, config.to_string()).unwrap();
    let (status,result)=f.action(json!({"op":"send_signal","hub":"local","to":dispatched["listener_id"],"message":"Dispatch identity switch","request_id":"dispatch-switch-send"}));
    assert_eq!(status, 200, "{result}");
    wait(|| {
        f.rows("SELECT status FROM local_listeners WHERE harness='fixture' AND session_id='replacement'")[0]["status"]=="UNLISTENED"
    });
    assert!(f.rows("SELECT updated_at FROM local_listeners WHERE harness='fixture' AND session_id='replacement'")[0]["updated_at"].as_u64().unwrap()>1);
    assert!(
        !f.rows("SELECT signal_id FROM local_signals WHERE held_reason='session_switched'")
            .is_empty(),
        "The wake response, not a probe, revoked this binding"
    );
    config["session_id"] = json!("dispatch-replacement");
    config["outcome"] = json!("delivered");
    fs::write(&options, config.to_string()).unwrap();
    wait(|| {
        snapshot()["listeners"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["harness"] == "fixture" && r["session_id"] == "dispatch-replacement")
    });
    let old=&f.rows("SELECT status,owner_token FROM local_listeners WHERE harness='fixture' AND session_id='replacement'")[0];
    assert_eq!(old["status"], "UNLISTENED");
    assert_eq!(
        old["owner_token"], dispatched["owner_token"],
        "Dispatch revocation must reject the pre-revocation discovery cache"
    );
    // Cache evidence from S cannot enroll on a destination that has no S row.
    f.action_ok(json!({"op":"set_auto_listen","hub":"local","enabled":false}));
    f.action_ok(json!({"op":"refresh_available"}));
    let discoveries = || {
        fs::read_to_string(f.state.join("plugins/fixture/calls.jsonl"))
            .unwrap()
            .lines()
            .filter(|line| {
                serde_json::from_str::<Value>(line).unwrap()["op"] == "discover_sessions"
            })
            .count()
    };
    let confirmed = discoveries();
    config["status"] = json!("closed_definitive");
    config["discover_error"] = json!(true);
    fs::write(&options, config.to_string()).unwrap();
    wait(|| {
        f.rows("SELECT status FROM local_listeners WHERE hub='local' AND harness='fixture' AND session_id='dispatch-replacement'")[0]["status"]=="UNLISTENED"
    });
    assert_eq!(
        discoveries(),
        confirmed,
        "The cached evidence must predate this revocation"
    );
    config["status"] = json!("alive");
    fs::write(&options, config.to_string()).unwrap();
    assert!(f
        .rows("SELECT listener_id FROM local_listeners WHERE hub='work' AND harness='fixture'")
        .is_empty());
    f.action_ok(json!({"op":"set_auto_listen","hub":"work","enabled":true}));
    assert!(
        f.rows("SELECT listener_id FROM local_listeners WHERE hub='work' AND harness='fixture'")
            .is_empty(),
        "Hub B must not enroll from Hub A's pre-revocation cache"
    );
    config["discover_error"] = json!(false);
    fs::write(&options, config.to_string()).unwrap();
    f.action_ok(json!({"op":"refresh_available"}));
    wait(|| {
        f.rows("SELECT status FROM local_listeners WHERE hub='work' AND harness='fixture' AND session_id='dispatch-replacement'").iter().any(|row|row["status"]=="ACTIVE")
    });
    assert!(discoveries() > confirmed);
}

#[test]
fn user_plugin_overrides_take_precedence_and_fall_back_after_removal() {
    if std::env::var_os("CITO_TEST_PLUGIN_PRIORITY").is_some() {
        let (config, _) = cito_native::plugins::load_native_config().unwrap();
        let dirs = [
            config.home_dir.join("first/pi"),
            config.home_dir.join("second/pi"),
            config.state_dir.join("plugins/pi"),
        ];
        for (index, expected) in [
            "First override",
            "Second override",
            "User override",
            "builtin",
        ]
        .into_iter()
        .enumerate()
        {
            let (_, plugins) = cito_native::plugins::load_native_config().unwrap();
            let plugin = plugins.find_by_id("pi").unwrap();
            assert_eq!(plugins.plugins.iter().filter(|p| p.id == "pi").count(), 1);
            assert_eq!(plugin.is_builtin, index == 3);
            cito_native::setup::ensure_cli_shims_native(&config.state_dir, &plugins).unwrap();
            if index < 3 {
                assert_eq!(plugin.display_name, expected);
                assert_eq!(plugin.plugin_dir, dirs[index]);
                assert!(cito_native::setup::is_staged_plugin_intact(
                    &config.state_dir,
                    plugin
                ));
                cito_native::setup::ensure_single_plugin_staged(&config.state_dir, plugin).unwrap();
                let removed = cito_native::setup::remove_plugin_setup(
                    plugin,
                    &config.state_dir,
                    &config.config_path,
                    &config.home_dir,
                )
                .unwrap();
                assert_eq!(removed[0].target, expected);
                assert_eq!(removed[0].path, dirs[index].display().to_string());
                let actual =
                    cito_native::plugins::plugin_request(plugin, &json!({"op":"probe"})).unwrap();
                assert_eq!(actual["source"], expected);
                assert_eq!(
                    actual["cwd"],
                    json!(fs::canonicalize(&dirs[index]).unwrap())
                );
                assert_eq!(
                    cito_native::setup::try_inspect_plugin_setup(plugin).unwrap(),
                    (true, true, vec![dirs[index].display().to_string()])
                );
                assert!(!config.state_dir.join("runtime/plugins/pi").exists());
                let manifest: Value = read_json(config.state_dir.join("plugins/pi/plugin.json"));
                assert_eq!(
                    manifest["displayName"], "User override",
                    "Staging cannot overwrite a user plugin"
                );
                fs::remove_dir_all(&dirs[index]).unwrap();
            } else {
                assert_eq!(plugin.display_name, "Pi");
                assert!(config
                    .state_dir
                    .join("runtime/plugins/pi/plugin.json")
                    .is_file());
                assert!(!config.state_dir.join("plugins/pi").exists());
                assert!(cito_native::setup::is_staged_plugin_intact(
                    &config.state_dir,
                    plugin
                ));
            }
        }
        return;
    }
    let mut f = Fixture::new(json!({}));
    let driver = f.dir.join("override.py");
    script(&driver, "# purpose: Report the actual selected plugin command and setup source.\n# usage: python3 override.py DISPLAY_NAME\n# effects: Reads one request; emits JSON only.\n# requires: Python standard library.\nimport json, os, sys\nr=json.loads(sys.stdin.readline())\nprint(json.dumps({'ok':True,'installed':True,'configured':True,'source':sys.argv[1],'cwd':os.getcwd(),'paths':[r.get('plugin_dir','')],'actions':[{'target':sys.argv[1],'path':r.get('plugin_dir',''),'status':'removed','detail':'Fixture'}]}))\n");
    for (dir, display) in [
        (f.home.join("first/pi"), "First override"),
        (f.home.join("second/pi"), "Second override"),
        (f.state.join("plugins/pi"), "User override"),
    ] {
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("plugin.json"), json!({"id":"pi","kind":"agent","displayName":display,"command":["python3",driver,display]}).to_string()).unwrap();
    }
    f.env
        .insert("CITO_PLUGIN_PATH".into(), " ~/first : ~/second ".into());
    f.env.insert("CITO_TEST_PLUGIN_PRIORITY".into(), "1".into());
    let (ok, out, err) = f.command(
        std::env::current_exe().unwrap().to_str().unwrap(),
        &[
            "--exact",
            "daemon::discovery_and_setup::user_plugin_overrides_take_precedence_and_fall_back_after_removal",
            "--nocapture",
        ],
        "",
    );
    assert!(ok, "{out}\n{err}");
}

#[test]
fn path_and_identity_overrides_are_admitted_before_discovery() {
    if let Ok(expected) = std::env::var("CITO_TEST_EXPECT_CONFIG") {
        let loaded = cito_native::plugins::load_native_config();
        if expected == "work" {
            assert_eq!(loaded.unwrap().0.default_hub, expected);
        } else {
            assert!(loaded.unwrap_err().contains(&expected));
        }
        return;
    }
    let f = Fixture::new(json!({"default_hub":"work", "hubs":{"work":{"url":"local://"}}}));
    let exe = std::env::current_exe().unwrap();
    for (key, value, expected) in [
        ("CITO_HUB", None, "work"),
        ("CITO_HUB", Some(" \t"), "work"),
        ("CITO_HUB_TOKEN", Some(" leading"), "CITO_HUB_TOKEN"),
        ("CITO_HUB_TOKEN", Some("a\u{7}b"), "CITO_HUB_TOKEN"),
        ("CITO_HUB_TOKEN", Some("sample:valid+bytes"), "work"),
        (
            "CITO_OIDC_CLIENT_ID",
            Some("x\u{7}y"),
            "CITO_OIDC_CLIENT_ID",
        ),
        (
            "CITO_OIDC_REDIRECT_PORT",
            Some("0"),
            "CITO_OIDC_REDIRECT_PORT",
        ),
        ("CITO_OIDC_REDIRECT_PORT", Some(" 65535 "), "work"),
        (
            "CITO_OIDC_REDIRECT_PORT",
            Some("65536"),
            "CITO_OIDC_REDIRECT_PORT",
        ),
        ("HOME", None, "HOME"),
        ("HOME", Some(""), "HOME"),
        ("CITO_STATE_DIR", Some(" \t"), "CITO_STATE_DIR"),
        ("CITO_CONFIG_PATH", Some(""), "CITO_CONFIG_PATH"),
        ("CITO_PLUGIN_DIR", Some(" \t"), "CITO_PLUGIN_DIR"),
    ] {
        let mut cmd = f.command_builder(exe.to_str().unwrap(), &["--exact", "daemon::discovery_and_setup::path_and_identity_overrides_are_admitted_before_discovery", "--nocapture"]);
        cmd.env("CITO_TEST_EXPECT_CONFIG", expected);
        if let Some(value) = value {
            cmd.env(key, value);
        } else {
            cmd.env_remove(key);
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{key}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn legacy_cleanup_rejects_invalid_native_config_without_deleting_plugins() {
    let mut f = Fixture::new(json!({}));
    f.env.remove("CITO_USER");
    let legacy = f.state.join("plugins/pi");
    fs::create_dir_all(&legacy).unwrap();
    let manifest = legacy_manifest("pi");
    fs::write(legacy.join("plugin.json"), &manifest).unwrap();
    for raw in [
        "{",
        "[]",
        "{\"daemonPort\":0}",
        "{\"user\":\"invalid user\"}",
        "{\"hubs\":{\"work\":{\"url\":\"invalid\"}}}",
    ] {
        fs::write(&f.config, raw).unwrap();
        let (ok, out, err) = f.command(NATIVE, &["daemon"], "");
        assert!(!ok, "{raw}: {out} {err}");
        assert_eq!(
            fs::read_to_string(legacy.join("plugin.json")).unwrap(),
            manifest
        );
        assert_eq!(fs::read_to_string(&f.config).unwrap(), raw);
    }
    fs::write(&f.config, "{}").unwrap();
    f.env.insert("CITO_DAEMON_PORT".into(), "invalid".into());
    let (ok, out, err) = f.command(NATIVE, &["daemon"], "");
    assert!(!ok, "{out} {err}");
    assert!(err.contains("CITO_DAEMON_PORT"), "{err}");
    assert_eq!(
        fs::read_to_string(legacy.join("plugin.json")).unwrap(),
        manifest
    );
}

#[test]
fn bundled_plugin_sources_survive_user_root_and_child_symlinks() {
    if std::env::var_os("CITO_TEST_SOURCE_ALIASES").is_some() {
        use cito_native::{core::hub_plugins, plugins};
        let state = std::path::PathBuf::from(std::env::var("CITO_STATE_DIR").unwrap());
        let source = std::path::PathBuf::from(std::env::var("CITO_BUILTIN_PLUGINS_DIR").unwrap());
        let user = state.join("plugins");
        assert_eq!(
            plugins::resolve_bundled_plugin_dir("telegram"),
            source.join("telegram")
        );
        let originals: Vec<_> = ["telegram", "pi"]
            .into_iter()
            .map(|id| (id, fs::read(source.join(id).join("plugin.json")).unwrap()))
            .collect();
        for parent_alias in [true, false] {
            for native in [true, false] {
                if parent_alias {
                    std::os::unix::fs::symlink(&source, &user).unwrap();
                } else {
                    fs::create_dir_all(&user).unwrap();
                    for (id, _) in &originals {
                        std::os::unix::fs::symlink(source.join(id), user.join(id)).unwrap();
                    }
                }
                let readonly = plugins::load_plugins_readonly(&state);
                assert!(readonly.find_by_id("human").is_none());
                assert!(user.join("telegram").exists());
                if native {
                    let loaded = plugins::load_plugins(&state);
                    for (id, _) in &originals {
                        let plugin = loaded.find_by_id(id).unwrap();
                        assert!(plugin.is_builtin, "{id}");
                        assert_eq!(plugin.plugin_dir, source.join(id));
                    }
                } else {
                    let channels = hub_plugins::discover(
                        &[(user.clone(), false), (source.clone(), true)],
                        Some(&user),
                    )
                    .unwrap();
                    assert_eq!(
                        channels
                            .iter()
                            .find(|p| p.id == "telegram")
                            .unwrap()
                            .plugin_dir,
                        source.join("telegram")
                    );
                }
                for (id, original) in &originals {
                    assert_eq!(
                        fs::read(source.join(id).join("plugin.json")).unwrap(),
                        *original
                    );
                }
                if parent_alias {
                    assert!(user.is_symlink());
                    fs::remove_file(&user).unwrap();
                } else {
                    assert!(fs::read_dir(&user).unwrap().next().is_none());
                    fs::remove_dir(&user).unwrap();
                }
            }
        }
        return;
    }
    let mut f = Fixture::new(json!({}));
    // Relocate our own libtest binary so the real packaged-root resolver uses sandbox data.
    // No system binary, desktop application, daemon, or network service is launched.
    let package = f.dir.join("package");
    let executable = package.join("bin/plugin-test");
    fs::create_dir_all(executable.parent().unwrap()).unwrap();
    fs::copy(std::env::current_exe().unwrap(), &executable).unwrap();
    let source = package.join("plugins");
    for (id, driver) in [("telegram", TELEGRAM), ("pi", PI)] {
        fs::create_dir_all(source.join(id).join("bin")).unwrap();
        fs::copy(
            driver,
            source.join(id).join(format!("bin/cito-plugin-{id}")),
        )
        .unwrap();
        fs::copy(
            root().join("plugins").join(id).join("plugin.json"),
            source.join(id).join("plugin.json"),
        )
        .unwrap();
    }
    f.env.insert(
        "CITO_BUILTIN_PLUGINS_DIR".into(),
        source.display().to_string(),
    );
    f.env.insert("CITO_TEST_SOURCE_ALIASES".into(), "1".into());
    let (ok, out, err) = f.command(
        executable.to_str().unwrap(),
        &[
            "--exact",
            "daemon::discovery_and_setup::bundled_plugin_sources_survive_user_root_and_child_symlinks",
            "--nocapture",
        ],
        "",
    );
    assert!(ok, "{out} {err}");
}

fn legacy_manifest(id: &str) -> String {
    let shipped = fs::read(root().join("plugins").join(id).join("plugin.json")).unwrap();
    let mut manifest: Value = serde_json::from_slice(&shipped).unwrap();
    manifest["version"] = json!("0.20.3");
    manifest.to_string()
}

#[test]
fn legacy_staged_plugins_migrate_without_discarding_custom_overrides() {
    if let Ok(mode) = std::env::var("CITO_TEST_LEGACY_PLUGINS") {
        use cito_native::{core::hub_plugins, plugins};
        let state = std::path::PathBuf::from(std::env::var("CITO_STATE_DIR").unwrap());
        let user_root = state.join("plugins");
        let ids = ["pi", "codex", "antigravity", "claude", "telegram", "human"];
        if mode == "native" {
            let config_path = std::path::PathBuf::from(std::env::var("CITO_CONFIG_PATH").unwrap());
            let original_config = fs::read(&config_path).unwrap();
            let legacy_manifest = fs::read(user_root.join("pi/plugin.json")).unwrap();
            for hub in ["local", "work"] {
                for user in [
                    json!("invalid user"),
                    json!("self"),
                    json!(""),
                    json!(" "),
                    json!(" alice "),
                    json!(42),
                    json!(false),
                    json!([]),
                    json!({}),
                ] {
                    let mut raw =
                        json!({"hubs":{"local":{"url":"local://"},"work":{"url":"local://"}}});
                    raw["hubs"][hub]["user"] = user;
                    fs::write(&config_path, raw.to_string()).unwrap();
                    assert_eq!(
                        plugins::load_native_config().unwrap_err(),
                        format!("Invalid user for hub {hub}")
                    );
                    assert_eq!(
                        fs::read(user_root.join("pi/plugin.json")).unwrap(),
                        legacy_manifest
                    );
                    for id in ids {
                        assert!(user_root.join(id).is_dir(), "rejected config removed {id}");
                    }
                }
            }
            fs::write(
                &config_path,
                json!({"hubs":{"local":{"url":"local://","user":null}}}).to_string(),
            )
            .unwrap();
            let (config, loaded) = plugins::load_native_config().unwrap();
            assert_eq!(config.effective_user("local").unwrap(), config.user);
            fs::write(config_path, original_config).unwrap();
            assert!(loaded.find_by_id("human").is_none());
            for id in ids.into_iter().filter(|id| *id != "human") {
                let plugin = loaded.find_by_id(id).unwrap();
                assert!(plugin.is_builtin, "{id}");
                let manifest: Value = read_json(plugin.plugin_dir.join("plugin.json"));
                assert_eq!(manifest["version"], plugins::CITO_VERSION);
            }
        } else {
            let loaded = hub_plugins::discover(
                &plugins::plugin_roots_for_executable(
                    &state,
                    std::env::current_exe().ok().as_deref(),
                ),
                Some(&user_root),
            )
            .unwrap();
            let channel = loaded.iter().find(|p| p.id == "telegram").unwrap();
            assert_eq!(
                read_json(channel.plugin_dir.join("plugin.json"))["version"],
                plugins::CITO_VERSION
            );
            assert!(channel.plugin_dir.ends_with("plugins/telegram"));
            assert_ne!(channel.plugin_dir, user_root.join("telegram"));
            assert!(!loaded.iter().any(|p| p.id == "human"));
        }
        for id in ids {
            assert!(!user_root.join(id).exists(), "legacy copy remains: {id}");
        }
        let external = std::path::PathBuf::from(std::env::var("CITO_PLUGIN_DIR").unwrap());
        assert!(external.join("human/plugin.json").is_file());
        assert!(external.join("alias/plugin.json").is_file());
        // The companion stays reserved even for a current-version custom command.
        let companion = user_root.join("human");
        fs::create_dir_all(&companion).unwrap();
        fs::write(companion.join("plugin.json"), json!({"id":"human","kind":"human",
            "displayName":"Custom companion","version":plugins::CITO_VERSION,"command":["./run.sh"]}).to_string()).unwrap();
        let loaded = plugins::load_plugins(&state);
        assert!(loaded.find_by_id("human").is_none());
        assert!(!companion.exists());
        // Custom commands survive any version; native-shaped commands survive at the current version.
        for (version, command) in [
            (Value::Null, json!(["./run.sh"])),
            (json!("custom"), json!(["node", "custom.js"])),
            (
                json!(plugins::CITO_VERSION),
                json!(["./bin/cito-plugin-custom"]),
            ),
        ] {
            for (id, kind) in [("pi", "agent"), ("telegram", "human-channel")] {
                let dir = user_root.join(id);
                fs::create_dir_all(&dir).unwrap();
                if let Some(relative) = command[0].as_str().and_then(|s| s.strip_prefix("./")) {
                    let executable = dir.join(relative);
                    fs::create_dir_all(executable.parent().unwrap()).unwrap();
                    script(&executable, "#!/bin/sh\nexit 0\n");
                }
                fs::write(
                    dir.join("plugin.json"),
                    json!({"id":id,"kind":kind,
                    "displayName":"Custom override","version":version,"command":command})
                    .to_string(),
                )
                .unwrap();
            }
            let loaded = plugins::load_plugins(&state);
            for id in ["pi", "telegram"] {
                let plugin = loaded.find_by_id(id).unwrap();
                assert!(!plugin.is_builtin);
                assert_eq!(plugin.plugin_dir, user_root.join(id));
            }
            let channels = hub_plugins::discover(
                &plugins::plugin_roots_for_executable(
                    &state,
                    std::env::current_exe().ok().as_deref(),
                ),
                Some(&user_root),
            )
            .unwrap();
            assert_eq!(
                channels
                    .iter()
                    .find(|p| p.id == "telegram")
                    .unwrap()
                    .plugin_dir,
                user_root.join("telegram")
            );
        }
        return;
    }
    for mode in ["native", "hub"] {
        let mut f = Fixture::new(json!({}));
        for id in ["pi", "codex", "antigravity", "claude", "telegram"] {
            let dir = f.state.join("plugins").join(id);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("plugin.json"), legacy_manifest(id)).unwrap();
        }
        // The retired companion no longer has a shipped manifest.
        let retired = f.state.join("plugins/human");
        fs::create_dir_all(&retired).unwrap();
        fs::write(retired.join("plugin.json"), r#"{"id":"human","kind":"human-channel","displayName":"Human","version":"0.20.3","command":["./bin/cito-plugin-human"]}"#).unwrap();
        let external = f.dir.join("external");
        for name in ["human", "alias"] {
            let dir = external.join(name);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("plugin.json"),
                json!({"id":"human","kind":"human-channel",
                "displayName":"External companion","command":["./run.sh"]})
                .to_string(),
            )
            .unwrap();
        }
        f.env
            .insert("CITO_PLUGIN_PATH".into(), external.display().to_string());
        f.env
            .insert("CITO_PLUGIN_DIR".into(), external.display().to_string());
        f.env.insert("CITO_TEST_LEGACY_PLUGINS".into(), mode.into());
        let (ok, out, err) = f.command(
            std::env::current_exe().unwrap().to_str().unwrap(),
            &[
                "--exact",
                "daemon::discovery_and_setup::legacy_staged_plugins_migrate_without_discarding_custom_overrides",
                "--nocapture",
            ],
            "",
        );
        assert!(ok, "{mode}: {out}\n{err}");
    }
}

#[test]
fn lifecycle_setup_repairs_deleted_builtin_loaded_from_staged_plugins() {
    if std::env::var_os("CITO_TEST_STAGED_PLUGINS").is_some() {
        // Re-enter under the fixture environment without changing process-global
        // variables in the parent test runner.
        let (config, plugins) = cito_native::plugins::load_native_config().unwrap();
        let custom = plugins.find_by_id("custom-agent").unwrap();
        let custom_dir = config.state_dir.join("plugins/custom-agent");
        let cwd = fs::canonicalize(&custom_dir).unwrap();
        assert!(!custom.is_builtin);
        assert_eq!(custom.plugin_dir, custom_dir);
        let response =
            cito_native::plugins::plugin_request(custom, &json!({"op":"setup_inspect"})).unwrap();
        assert_eq!(response["cwd"], json!(cwd));
        assert_eq!(response["executable"], json!(custom_dir.join("./run.sh")));
        assert_eq!(
            cito_native::setup::try_inspect_plugin_setup(custom).unwrap(),
            (true, true, vec![cwd.display().to_string()])
        );
        assert!(plugins.find_by_id("pi").unwrap().is_builtin);
        return;
    }

    let mut f = Fixture::new(json!({}));
    let daemon = f.daemon(&[]);
    f.action_ok(json!({"op":"setup_apply","harness":"pi"}));
    f.stop(daemon);
    let custom = f.state.join("plugins/custom-agent");
    fs::create_dir_all(&custom).unwrap();
    fs::write(
        custom.join("plugin.json"),
        json!({"id":"custom-agent","kind":"agent","displayName":"Custom Agent","command":["./run.sh"]}).to_string(),
    ).unwrap();
    script(
        &custom.join("run.sh"),
        "#!/bin/sh\nread -r request\nprintf '{\"ok\":true,\"installed\":true,\"configured\":true,\"paths\":[\"%s\"],\"cwd\":\"%s\",\"executable\":\"%s\"}\\n' \"$(pwd -P)\" \"$(pwd -P)\" \"$0\"\n",
    );
    let check_plugins = |f: &mut Fixture| {
        f.env.insert("CITO_TEST_STAGED_PLUGINS".into(), "1".into());
        let (ok, out, err) = f.command(
            std::env::current_exe().unwrap().to_str().unwrap(),
            &[
                "--exact",
                "daemon::discovery_and_setup::lifecycle_setup_repairs_deleted_builtin_loaded_from_staged_plugins",
                "--nocapture",
            ],
            "",
        );
        f.env.remove("CITO_TEST_STAGED_PLUGINS");
        assert!(ok, "{out}\n{err}");
    };
    f.env.insert(
        "CITO_BUILTIN_PLUGINS_DIR".into(),
        f.state.join("runtime/plugins").display().to_string(),
    );
    check_plugins(&mut f);
    let mut daemon = f.daemon(&[]);
    let app = |f: &Fixture, id: &str| {
        let snapshot = f.snapshot();
        let apps: Vec<_> = snapshot["settings"]["apps"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p["id"] == id)
            .collect();
        assert_eq!(apps.len(), 1, "descriptor must remain unique: {id}");
        apps[0].clone()
    };
    assert_eq!(app(&f, "pi")["status"], "ready");
    assert_eq!(app(&f, "custom-agent")["status"], "ready");
    // Repairing one app must not repair another app's deleted staged files.
    let codex_manifest = f.state.join("runtime/plugins/codex/plugin.json");
    fs::remove_file(&codex_manifest).unwrap();
    // Repairs must use the distribution even though the loaded descriptor is staged.
    for asset in [
        "cito-bridge.ts",
        "package.json",
        "plugin.json",
        "bin/cito-plugin-pi",
    ] {
        let staged = f.state.join("runtime/plugins/pi").join(asset);
        fs::remove_file(&staged).unwrap();
        assert_eq!(app(&f, "pi")["status"], "repair_needed", "{asset}");
        f.action_ok(json!({"op":"setup_apply","harness":"pi"}));
        assert_eq!(
            fs::read(&staged).unwrap(),
            fs::read(root().join("plugins/pi").join(asset)).unwrap()
        );
        assert_eq!(app(&f, "pi")["status"], "ready", "{asset}");
    }
    assert!(!codex_manifest.exists());
    f.action_ok(json!({"op":"setup_apply","harness":"codex"}));
    assert!(codex_manifest.exists());
    let alias = f.dir.join("staged-plugins");
    std::os::unix::fs::symlink(f.state.join("runtime/plugins"), &alias).unwrap();
    for builtin_root in [
        f.state.join("runtime/plugins"),
        alias,
        f.state.join("plugins"),
    ] {
        f.env.insert(
            "CITO_BUILTIN_PLUGINS_DIR".into(),
            builtin_root.display().to_string(),
        );
        for missing_manifest in [true, false] {
            f.stop(daemon);
            let staged = f.state.join("runtime/plugins/pi");
            if missing_manifest {
                fs::remove_file(staged.join("plugin.json")).unwrap();
            } else {
                fs::remove_dir_all(&staged).unwrap();
            }
            // A new process must rediscover the descriptor, including through an alias.
            check_plugins(&mut f);
            daemon = f.daemon(&[]);
            assert_eq!(app(&f, "pi")["status"], "ready");
            let custom_app = app(&f, "custom-agent");
            assert_eq!(custom_app["status"], "ready");
            assert_eq!(
                custom_app["paths"],
                json!([fs::canonicalize(&custom).unwrap()])
            );
            f.action_ok(json!({"op":"setup_apply","harness":"pi"}));
            for asset in ["plugin.json", "bin/cito-plugin-pi", "cito-bridge.ts"] {
                assert_eq!(
                    fs::read(staged.join(asset)).unwrap(),
                    fs::read(root().join("plugins/pi").join(asset)).unwrap()
                );
            }
            assert_eq!(app(&f, "pi")["status"], "ready");
            assert_eq!(app(&f, "pi")["configured"], true);
        }
    }
}

#[test]
fn lifecycle_setup_repairs_shims_disconnects_listeners_and_keeps_daemon_ui_alive() {
    let f = Fixture::new(
        json!({"default_hub":"local","hubs":{"local":{"url":"local://"},"work":{"url":"https://hub.example.com","enabled":false}}}),
    );
    let meta = f.provider("delivered_unconfirmed");
    let channel = f.state.join("plugins/channel");
    fs::create_dir_all(&channel).unwrap();
    fs::write(
        channel.join("plugin.json"),
        json!({
            "id":"channel","kind":"human-channel","scope":"hub","displayName":"Messenger",
            "command":["python3",root().join("crates/cito-native/tests/hub/channel.py")],
            "fields":[{"key":"credential","scope":"hub","type":"secret","required":true}]
        })
        .to_string(),
    )
    .unwrap();
    let daemon = f.recording_daemon();
    wait(|| f.home.join("ui-pid").exists());
    enroll(&f, meta.clone());
    f.action_ok(json!({"op":"setup_apply","harness":"pi","request_id":"app-setup"}));
    let app = |snapshot: Value| {
        snapshot["settings"]["apps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == "pi")
            .unwrap()
            .clone()
    };
    assert_eq!(app(f.snapshot())["status"], "ready");
    fs::remove_dir_all(f.state.join("bin")).unwrap();
    fs::remove_dir_all(f.state.join("runtime/plugins")).unwrap();
    assert!(f.state.join("plugins/fixture/plugin.json").is_file());
    assert_eq!(app(f.snapshot())["status"], "repair_needed");
    f.action_ok(json!({"op":"setup_apply","harness":"pi"}));
    assert!(f.state.join("bin/cito-mcp").is_file());
    assert!(f.state.join("runtime/plugins/pi/plugin.json").is_file());
    assert_eq!(app(f.snapshot())["detail"], "Connected");
    assert!(ui_frames(&f)
        .iter()
        .any(|frame| frame["source_op"] == "setup_apply"
            && frame["harness"] == "pi"
            && frame["post_setup_hint"]
                .as_str()
                .is_some_and(|hint| hint.contains("/reload"))));
    enroll(&f, meta.clone());
    f.action_ok(json!({"op":"setup_remove_app","harness":"fixture","request_id":"app-remove"}));
    assert!(f
        .rows("SELECT * FROM local_listeners WHERE harness='fixture' AND status='ACTIVE'")
        .is_empty());
    for (op, request) in [
        ("setup_apply", "app-setup"),
        ("setup_remove_app", "app-remove"),
    ] {
        wait(|| {
            ui_frames(&f).into_iter().any(|frame| {
                frame["op"] == "settings"
                    && frame["ok"] == true
                    && frame["source_op"] == op
                    && frame["request_id"] == request
                    && frame["settings"]["apps"].is_array()
            })
        });
    }
    enroll(&f, meta);
    f.action_ok(json!({"op":"rename_session","harness":"fixture","session_id":"session-1","title":"Backend API"}));
    let row = f.rows("SELECT * FROM local_listeners WHERE harness='fixture'")[0].clone();
    f.db("state.sqlite").execute(
        "INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state) VALUES('local','purge-history',?,1,?,'bob','laptop','Sender','Retain until purge','2030-01-01T00:00:00.000Z',4102444800000,'STORED_PASSIVE')",
        &[row["listener_id"].clone(), row["binding_generation"].clone()],
    ).unwrap();
    f.action_ok(json!({"op":"save_hub_service","hub":"local","channel_id":"channel","values":{"credential":"saved-gateway"}}));
    let service_config = || {
        let rows = f
            .db("hub.sqlite")
            .query(
                "SELECT config_json FROM hub_plugin_services WHERE plugin_id='channel'",
                &[],
            )
            .unwrap();
        serde_json::from_str::<Value>(rows[0]["config_json"].as_str().unwrap()).unwrap()
    };
    assert_eq!(service_config()["credential"], "saved-gateway");
    let (ok, out, err) = f.command(NATIVE, &["setup", "--disconnect-all", "--json"], "");
    assert!(ok, "{out} {err}");
    assert_eq!(
        f.rows("SELECT title FROM session_custom_titles")[0]["title"],
        "Backend API"
    );
    assert_eq!(service_config()["credential"], "saved-gateway");
    assert!(!f
        .rows("SELECT * FROM local_signals WHERE signal_id='purge-history'")
        .is_empty());
    let config: Value = read_json(&f.config);
    assert!(config["hubs"].get("work").is_some());
    assert!(f
        .rows("SELECT * FROM local_listeners WHERE harness!='human' AND status='ACTIVE'")
        .is_empty());
    assert!(!f
        .rows("SELECT * FROM local_listeners WHERE harness='human' AND status='ACTIVE'")
        .is_empty());
    assert!(!f.exited(daemon));
    let ui_pid = fs::read_to_string(f.home.join("ui-pid"))
        .unwrap()
        .parse::<u32>()
        .unwrap();
    assert!(cito_native::support::alive(ui_pid));
    assert_eq!(http(f.port, "/health", None).0, 200);
    assert!(f.state.join("bin/cito-mcp").is_file());
    assert!(f.state.join("runtime/plugins/pi").is_dir());
    let host: Value = read_json(f.home.join(".pi/agent/settings.json"));
    assert!(
        host["packages"].is_null() || host["packages"] == json!([]),
        "{host}"
    );
    f.action_ok(json!({"op":"setup_disconnect_all","purge_data":true}));
    assert!(f.rows("SELECT * FROM session_custom_titles").is_empty());
    let config: Value = read_json(&f.config);
    assert_eq!(config["default_hub"], "local");
    assert!(config.get("defaultHub").is_none());
    assert_eq!(config["hubs"], json!({}));
    // Opening the fresh Hub seeds an empty service for installed plugins, not old credentials.
    assert_eq!(service_config(), json!({}));
    assert!(f.rows("SELECT * FROM local_signals").is_empty());
    assert!(f
        .rows("SELECT * FROM local_listeners WHERE harness!='human'")
        .is_empty());
    assert!(!f
        .rows("SELECT * FROM local_listeners WHERE harness='human'")
        .is_empty());
    assert!(!f.exited(daemon));
    assert!(cito_native::support::alive(ui_pid));
}
#[test]
fn setup_status_json_whitelists_hub_settings() {
    let config = json!({"host_hub":{"enabled":false,"bind":"127.0.0.1","port":4291,"auth_mode":"token","token":"host-secret","trust":"untrusted"},
        "hubs":{"work":{"url":"https://hub.example.com","authMode":"token","token":"remote-secret","enabled":true}}});
    let f = Fixture::new(config.clone());
    let (ok, out, err) = f.command(NATIVE, &["setup", "--status", "--json"], "");
    assert!(ok, "{err}");
    assert!(!out.contains("host-secret") && !out.contains("remote-secret"));
    let status: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        status["host_hub"],
        json!({"enabled":false,"bind":"127.0.0.1","port":4291,"auth_mode":"token","trust":"untrusted"})
    );
    assert_eq!(
        status["hubs"]["work"],
        json!({"url":"https://hub.example.com","authMode":"token","enabled":true})
    );
    assert_eq!(read_json(&f.config), config);
}

#[test]
fn cli_setup_reads_legacy_config_but_emits_only_canonical_keys() {
    let legacy = json!({"defaultHub":"work","hostHub":{"enabled":false,"port":4291},"defaultScope":"self",
        "hubs":{"work":{"natsUrl":"https://work.example.com","defaultScope":"workspace"},
                "personal":{"url":"local://"}}});
    let f = Fixture::new(legacy.clone());
    let assert_canonical = |value: &Value| {
        assert_eq!(value["default_hub"], "work");
        assert_eq!(
            value["hubs"]["work"]["url"],
            legacy["hubs"]["work"]["natsUrl"]
        );
        for key in ["defaultHub", "hostHub", "defaultScope"] {
            assert!(value.get(key).is_none(), "{value}");
        }
        for profile in value["hubs"].as_object().unwrap().values() {
            assert!(profile.get("natsUrl").is_none(), "{profile}");
            assert!(profile.get("defaultScope").is_none(), "{profile}");
        }
    };
    let (ok, out, err) = f.command(NATIVE, &["setup", "--status", "--json"], "");
    assert!(ok, "{out} {err}");
    let status: Value = serde_json::from_str(&out).unwrap();
    assert_canonical(&status);
    assert_eq!(
        status["host_hub"],
        json!({"enabled":false,"port":4291,"trust":"untrusted","bind":"0.0.0.0","auth_mode":"none"})
    );
    assert_eq!(read_json(&f.config), legacy);
    let (ok, out, err) = f.command(
        NATIVE,
        &["setup", "--disable-hub", "personal", "--json"],
        "",
    );
    assert!(ok, "{out} {err}");
    let result: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(result["default_hub"], "work");
    assert!(result.get("defaultHub").is_none());
    let saved: Value = read_json(&f.config);
    assert_canonical(&saved);
    assert_eq!(
        saved["host_hub"],
        json!({"enabled":false,"port":4291,"trust":"untrusted"})
    );
    assert_eq!(saved["hubs"]["personal"]["enabled"], false);
}

#[test]
fn v29_malformed_inspection_stays_unknown_and_surfaces_error() {
    let f = Fixture::new(json!({}));
    f.provider("delivered");
    fs::write(f.state.join("plugins/fixture/options.json"), "{").unwrap();
    f.recording_daemon();
    f.action(json!({"op":"open_settings"}));
    let mut app = None;
    wait(|| {
        app = ui_frames(&f)
            .into_iter()
            .rfind(|v| v["op"] == "settings")
            .and_then(|settings| {
                settings["settings"]["apps"]
                    .as_array()?
                    .iter()
                    .find(|a| a["id"] == "fixture")
                    .cloned()
            });
        app.as_ref().is_some_and(|app| app["status"] != "checking")
    });
    let app = app.unwrap();
    assert_eq!(app["status"], "error", "{app}");
    assert!(app["configured"].is_null());
    assert!(!app["detail"].as_str().unwrap().is_empty());
}

#[test]
fn setup_renders_structured_host_hub_bind_failure() {
    let f = Fixture::new(json!({"host_hub":{"enabled":false,"bind":"127.0.0.1"}}));
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = occupied.local_addr().unwrap().port();
    f.daemon(&[]);
    let before = fs::read(&f.config).unwrap();
    let (status, receipt) = f.action(json!({"op":"set_host_hub","enabled":true,"port":port}));
    assert_eq!(status, 400, "{receipt}");
    assert_eq!(receipt["ok"], false);
    let diagnostic: Value = serde_json::from_str(receipt["error"].as_str().unwrap()).unwrap();
    assert_eq!(diagnostic["error_code"], "HOST_HUB_BIND_FAILED");
    let detail = diagnostic["message"].as_str().unwrap();
    let reason = detail
        .split_once(" (os error ")
        .map_or(detail, |(reason, _)| reason);
    assert!(
        !reason.is_empty() && !reason.contains("Cannot bind host hub listener"),
        "{diagnostic}"
    );

    let (ok, out, err) = f.command(
        NATIVE,
        &[
            "setup",
            "--share-hub",
            "--share-port",
            &port.to_string(),
            "--share-trust",
            "untrusted",
        ],
        "",
    );
    assert!(!ok && out.is_empty(), "{out} {err}");
    assert_eq!(
        err.trim(),
        format!("cito setup: Cannot start sharing: {reason}")
    );
    assert_eq!(fs::read(&f.config).unwrap(), before);
    assert_eq!(f.snapshot()["settings"]["host_hub"]["running"], false);
}

#[test]
fn standalone_hub_data_dir_rejects_blank_and_only_expands_home_when_needed() {
    let mut f = Fixture::new(json!({}));
    let guard = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = guard.local_addr().unwrap().port().to_string();
    f.env.remove("HOME");
    for (value, expected) in [
        (None, "HOME"),
        (Some(" \t "), "CITO_HUB_DATA_DIR"),
        (Some("~/hub"), "HOME"),
    ] {
        if let Some(value) = value {
            f.env.insert("CITO_HUB_DATA_DIR".into(), value.into());
        } else {
            f.env.remove("CITO_HUB_DATA_DIR");
        }
        let (ok, _, err) = f.command(NATIVE, &["hub", "--port", &port], "");
        assert!(
            !ok && err.contains(&format!("{expected} must not be empty")),
            "{err}"
        );
    }
    let data = f.dir.join("hub-data");
    let (ok, _, err) = f.command(
        NATIVE,
        &["hub", "--port", &port, "--data-dir", data.to_str().unwrap()],
        "",
    );
    assert!(
        !ok && err.contains("Cannot bind host hub listener"),
        "{err}"
    );
    assert!(
        !data.join("hub.sqlite").exists(),
        "Storage opened before bind"
    );
}

#[test]
fn standalone_hub_validates_plugin_dir_before_opening_storage() {
    let mut f = Fixture::new(json!({}));
    let guard = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = guard.local_addr().unwrap().port().to_string();
    let plugins = f.dir.join("extra-plugins");
    fs::create_dir(&plugins).unwrap();
    for (index, value) in [None, Some(""), Some(" \t "), plugins.to_str()]
        .into_iter()
        .enumerate()
    {
        if let Some(value) = value {
            f.env.insert("CITO_PLUGIN_DIR".into(), value.into());
        } else {
            f.env.remove("CITO_PLUGIN_DIR");
        }
        let data = f.dir.join(format!("hub-data-{index}"));
        let (ok, _, err) = f.command(
            NATIVE,
            &["hub", "--port", &port, "--data-dir", data.to_str().unwrap()],
            "",
        );
        assert!(!ok, "The port is already occupied");
        let valid = value.is_none_or(|v| !v.trim().is_empty());
        let expected = if valid {
            "Cannot bind host hub listener"
        } else {
            assert!(!data.exists(), "Validation must precede directory creation");
            "CITO_PLUGIN_DIR must not be empty"
        };
        assert!(err.contains(expected), "{value:?}: {err}");
        assert!(
            !data.join("hub.sqlite").exists(),
            "Storage opened before bind"
        );
    }
}

#[test]
fn cli_help_precedes_config_and_state_access_for_every_command() {
    let mut f = Fixture::new(json!({}));
    fs::write(&f.config, "not valid JSON").unwrap();
    let hub_dir = f.dir.join("unused-hub");
    f.env
        .insert("CITO_HUB_DATA_DIR".into(), hub_dir.display().to_string());
    f.env.insert("CITO_HUB_PORT".into(), "0".into());
    let commands = [
        "status",
        "listen",
        "unlisten",
        "rename",
        "find",
        "send",
        "inbox",
        "setup",
        "hub",
        "daemon",
        "mcp-stdio",
    ];
    // A file in the parent position reliably blocks directory creation, even as root.
    for state in [f.dir.join("unused-state"), f.config.join("unused-state")] {
        f.env
            .insert("CITO_STATE_DIR".into(), state.display().to_string());
        let usage = |args: &[&str], prefix: &str| {
            let (ok, out, err) = f.command(NATIVE, args, "");
            assert!(
                ok && err.is_empty() && out.starts_with(prefix),
                "{args:?}: {out} {err}"
            );
            assert!(
                !state.exists() && !hub_dir.exists(),
                "{args:?} created state"
            );
            out
        };
        let top = usage(&["--help"], "Usage: cito <command>");
        for flag in ["-h", "help"] {
            assert_eq!(usage(&[flag], "Usage: cito <command>"), top);
        }
        for command in commands {
            assert!(
                top.lines()
                    .any(|line| line.split_whitespace().next() == Some(command)),
                "Missing {command} from top-level help"
            );
            let prefix = format!("Usage: cito {command}");
            let expected = usage(&["help", command], &prefix);
            for flag in ["--help", "-h", "help"] {
                assert_eq!(usage(&[command, flag], &prefix), expected);
            }
        }
        assert_eq!(fs::read_to_string(&f.config).unwrap(), "not valid JSON");
    }
}

#[test]
fn find_round_robins_hubs_and_ranks_visible_nodes_before_truncating() {
    let a = Fixture::new(json!({}));
    let b = Fixture::new(json!({}));
    let (_, primary) = a.hub();
    let (_, secondary) = b.hub();
    // Keep this a two-Hub ranking test: the implicit embedded Hub would add
    // a third turn with another route for the automatically enrolled Human.
    let f = Fixture::new(json!({"default_hub":"primary","hubs":{
        "primary":{"url":format!("http://127.0.0.1:{primary}")},
        "secondary":{"url":format!("http://127.0.0.1:{secondary}")},
        "local":{"url":"local://","enabled":false}
    }}));
    let meta = f.provider("delivered");
    let mut humans = Vec::new();
    for user in ["alice", "bob"] {
        let receipt: Value = ureq::post(&format!("http://127.0.0.1:{primary}/v1/rpc"))
            .set("X-Cito-User", user)
            .send_json(json!({"op":"human_device_attach","params":{
                "channel_id":"test:human","host_id":"test","host_name":"Test device",
                "binding_generation":1,"owner_token":"test"
            }}))
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(receipt["ok"], true, "{receipt}");
        humans.push(
            receipt["result"]["record"]["listener_id"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    // A canonical-ID-only sort would put the other Human and the retained Agent first.
    assert!(humans[1] < humans[0]);
    let now = cito_native::plugins::now_ms();
    for (port, id, user, age) in [
        (primary, "0000000000000000", "bob", 90_000),
        (primary, "8000000000000000", "bob", 0),
        (primary, "9000000000000000", "bob", 0),
        (secondary, "9000000000000000", "bob", 0),
        (secondary, "e000000000000000", "alice", 0),
    ] {
        let key = format!("c_{id}");
        rpc(
            port,
            "kv_create",
            json!({"key":key,"data":{
                "listener_id":key,"public_id":format!("{user}-{id}"),"principal_id":format!("none#{user}"),
                "owner_user":user,"harness":"remote-editor","session_id":id,
                "scope":"workspace","state":"ACTIVE","updated_at_ms":now-age,
                "title":if age > 0 { "Reconnecting thread" } else { "Active thread" }
            }}),
        );
    }
    f.daemon(&[]);
    let cli_find = |args: &[&str]| {
        let (ok, out, err) = f.command(NATIVE, &[&["find"], args].concat(), "");
        assert!(ok, "{out} {err}");
        out
    };
    let first_page = cli_find(&["--limit=2"]);
    assert_eq!(first_page, "Showing 2 of 6 listeners (5 online)\n  primary:@alice\n  secondary:bob/remote-editor#9000\n");
    assert_eq!(cli_find(&["--limit=50"]), concat!(
        "6 listeners (5 online)\n  primary:@alice\n  secondary:bob/remote-editor#9000\n  primary:@bob\n",
        "  secondary:alice/remote-editor#e000\n  primary:bob/remote-editor#8000\n  primary:bob/remote-editor#0000\n"
    ));
    let page = f.tool("cito_find", json!({"limit":2}), json!({}));
    assert_eq!(page["listeners"][1]["addresses"][0]["hub"], "secondary");
    assert_eq!(page["listeners"][1]["addresses"][1]["hub"], "primary");
    assert_eq!(
        cli_find(&["--harness", "remote-editor", "--limit=1"]),
        "Showing 1 of 4 listeners (3 online)\n  primary:bob/remote-editor#8000\n"
    );
    assert_eq!(
        cli_find(&["Reconnecting thread"]),
        "1 listener (0 online)\n  primary:bob/remote-editor#0000\n"
    );
    let (ok, _, err) = f.command(
        NATIVE,
        &["find", "--harness=remote-editor", "--session=s", "--json"],
        "",
    );
    assert!(
        !ok && err.starts_with("INVALID_INPUT: cito find does not accept session selectors"),
        "{err}"
    );
    for hub in ["primary", "secondary"] {
        f.tool(
            "cito_listen",
            json!({"hub":hub,"about":"Peer review"}),
            meta.clone(),
        );
        let status = f.tool("cito_status", json!({"hub":hub}), meta.clone());
        assert_eq!(status["registered"], true);
        assert!(
            status["display_address"]
                .as_str()
                .unwrap()
                .starts_with(&format!("{hub}:alice/fixture#")),
            "{status}"
        );
    }
    f.action_ok(json!({"op":"setup_set_default_hub","hub":"secondary"}));
    let pasted = first_page.lines().nth(1).unwrap().trim();
    for to in [pasted, "@alice"] {
        assert_eq!(
            f.tool(
                "cito_send",
                json!({"to":to,"message":"Peer review"}),
                meta.clone()
            )["ok"],
            true
        );
    }
    assert_eq!(
        f.rows("SELECT hub FROM local_sent_idempotency ORDER BY hub"),
        vec![json!({"hub":"primary"}), json!({"hub":"secondary"})]
    );
}

#[test]
fn cli_validation_dry_run_and_selective_harness_configuration() {
    let ids = ["pi", "codex", "antigravity", "claude"];
    let plugins = cito_native::plugins::LoadedPlugins {
        plugins: ids
            .into_iter()
            .map(|id| {
                cito_native::plugins::parse_manifest_dir(&root().join("plugins").join(id), true)
                    .unwrap()
            })
            .collect(),
        rejected_ids: Default::default(),
    };
    for id in ids {
        for flag in [format!("--{id}"), format!("--{id}=session-1")] {
            let (input, meta) = cito_native::core::cli::parse_cli(
                "rename",
                &["Backend API".into(), flag.clone()],
                &plugins,
            )
            .unwrap();
            assert_eq!(input["title"], "Backend API");
            assert_eq!(meta["expected_harness"], id);
            assert_eq!(
                meta["expected_session_id"],
                if flag.contains('=') {
                    json!("session-1")
                } else {
                    Value::Null
                }
            );
        }
    }
    let f = Fixture::new(json!({}));
    let legacy = f.state.join("plugins/pi");
    fs::create_dir_all(&legacy).unwrap();
    let manifest = legacy_manifest("pi");
    fs::write(legacy.join("plugin.json"), &manifest).unwrap();
    fs::write(legacy.join("keep"), "legacy payload").unwrap();
    let before = fs::read(&f.config).unwrap();
    for (args, reason) in [
        (vec!["setup", "--bogus"], "Unknown flag"),
        (vec!["setup", "--enable", "missing"], "Unknown harness"),
        (
            vec!["setup", "--hub", "work", "--url", "invalid"],
            "Enter a Hub URL using HTTP or HTTPS",
        ),
        (vec!["setup", "--enable-hub", "missing"], "Unknown hub"),
        (
            vec!["setup", "--share-port", "invalid"],
            "port must be an integer",
        ),
        (vec!["setup", "--invite"], "Missing value"),
        (
            vec!["setup", "--invite", "invalid", "--disconnect-all"],
            "must be used separately",
        ),
    ] {
        let (ok, out, err) = f.command(NATIVE, &args, "");
        assert!(!ok, "{args:?}: {out} {err}");
        assert!(err.contains(reason), "{args:?}: {err}");
        assert_eq!(
            fs::read_to_string(legacy.join("plugin.json")).unwrap(),
            manifest
        );
        assert_eq!(
            fs::read_to_string(legacy.join("keep")).unwrap(),
            "legacy payload"
        );
        assert_eq!(fs::read(&f.config).unwrap(), before);
    }
    for args in [
        vec![
            "setup",
            "--enable",
            "pi",
            "--dry-run",
            "--json",
            "--no-login-item",
        ],
        #[cfg(target_os = "macos")]
        vec!["setup", "--dry-run", "--build-app", "--json"],
        vec!["setup", "--status", "--json"],
        #[cfg(target_os = "macos")]
        vec!["setup", "--status", "--build-app", "--json"],
        vec!["setup", "--invite", "https://hub.example.com", "--dry-run"],
        vec!["setup", "--disconnect-all", "--purge-data", "--dry-run"],
        vec!["setup", "--print-invite", "--dry-run"],
    ] {
        let (ok, out, err) = f.command(NATIVE, &args, "");
        assert!(ok, "{args:?}: {out} {err}");
        assert_eq!(
            fs::read_to_string(legacy.join("plugin.json")).unwrap(),
            manifest
        );
        assert_eq!(
            fs::read_to_string(legacy.join("keep")).unwrap(),
            "legacy payload"
        );
        assert_eq!(fs::read(&f.config).unwrap(), before);
    }
    assert!(!f.home.join(".pi").exists());
    fs::write(&f.config, "{\"daemonPort\":0}").unwrap();
    let (ok, out, err) = f.command(NATIVE, &["setup", "--share-hub", "--json"], "");
    assert!(ok, "{out} {err}");
    let resulting_config: Value = read_json(&f.config);
    assert_eq!(resulting_config["daemonPort"], 0);
    assert_eq!(resulting_config["host_hub"]["enabled"], true);
    assert_eq!(
        fs::read_to_string(legacy.join("plugin.json")).unwrap(),
        manifest
    );
    assert_eq!(
        fs::read_to_string(legacy.join("keep")).unwrap(),
        "legacy payload"
    );
    fs::write(&f.config, &before).unwrap();
    assert!(
        f.command(
            NATIVE,
            &["setup", "--enable", "pi", "--json", "--no-login-item"],
            ""
        )
        .0
    );
    // Setup can recover a missing executable, not prove ownership of arbitrary user files.
    assert_eq!(fs::read(legacy.join("keep")).unwrap(), b"legacy payload");
    assert!(f.home.join(".pi/agent/settings.json").exists());
    assert!(!f.home.join(".codex/config.toml").exists());
    assert!(!f.home.join(".claude/settings.json").exists());
    assert_eq!(
        f.command(
            f.state.join("bin/cito").to_str().unwrap(),
            &["--version"],
            ""
        )
        .1
        .trim(),
        format!("cito v{}", env!("CARGO_PKG_VERSION"))
    );
    let before_invalid = fs::read(&f.config).unwrap();
    for (args, reason) in [
        (
            vec!["listen", "--session", "orphan"],
            "--session requires --harness",
        ),
        (vec!["listen", "--harness", "missing"], "Unknown harness"),
    ] {
        let (ok, out, err) = f.command(NATIVE, &args, "");
        assert!(!ok && err.contains(reason), "{args:?}: {out} {err}");
        assert_eq!(fs::read(&f.config).unwrap(), before_invalid);
    }
}
