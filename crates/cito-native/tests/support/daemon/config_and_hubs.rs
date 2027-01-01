use super::*;
#[cfg(debug_assertions)]
use std::{
    io,
    net::TcpStream,
    os::unix::fs::OpenOptionsExt,
    time::{Duration, Instant},
};

#[test]
fn opening_settings_projects_current_remote_mcp_advertisements() {
    use cito_native::core::{auth::HubAuth, hub::HubEngine};
    let f = Fixture::new(json!({}));
    let engine = HubEngine::open(&f.dir.join("remote")).unwrap();
    let mut enabled = HubAuth::new("none", None, None, None).unwrap();
    enabled
        .set_mcp_config(Some("https://hub.example.com/team"), None)
        .unwrap();
    let enabled = engine.start_server("127.0.0.1", 0, enabled).unwrap();
    let issuer = "https://issuer.invalid";
    let disabled = HubAuth::new("oidc", None, Some(issuer.into()), Some("client".into())).unwrap();
    let disabled = engine.start_server("127.0.0.1", 0, disabled).unwrap();
    let endpoint = |port| format!("http://127.0.0.1:{port}");
    let config = json!({"hubs":{
        "local":{"url":"local://"},
        "work":{"url":endpoint(enabled.port())},
        "personal":{"url":endpoint(disabled.port()), "authMode":"oidc", "issuer":issuer, "clientId":"client"}
    }});
    fs::write(&f.config, config.to_string()).unwrap();
    f.daemon(&[]);
    let expect = |work_enabled, work_url| {
        let expected = [
            ("work", work_enabled, work_url),
            ("personal", json!(false), Value::Null),
        ];
        let matches = |hubs: &Value| {
            expected.iter().all(|(name, flag, url)| {
                hubs.as_array().unwrap().iter().any(|row| {
                    row["name"] == *name
                        && row.get("mcp_enabled") == Some(flag)
                        && row.get("mcp_url") == Some(url)
                })
            })
        };
        wait(|| matches(&f.snapshot()["settings"]["hubs"]));
        let (ok, out, err) = f.command(NATIVE, &["status", "--json"], "");
        assert!(ok, "{err}");
        assert!(
            matches(&serde_json::from_str::<Value>(&out).unwrap()["hubs"]),
            "{out}"
        );
    };
    f.action_ok(json!({"op":"open_settings","hub":"local"}));
    expect(json!(true), json!("https://hub.example.com/team/mcp"));
    enabled.shutdown();
    f.action_ok(json!({"op":"hub_action","action":"reconnect","hub":"work"}));
    expect(Value::Null, Value::Null);
    disabled.shutdown();
    engine.shutdown();
}

#[test]
fn ipv6_wildcard_sharing_advertises_an_ipv6_lan_endpoint() {
    let f = Fixture::new(json!({}));
    f.daemon(&[("CITO_DISABLE_TAILSCALE_PROBE", "1")]);
    f.action_ok(
        json!({"op":"set_host_hub","enabled":true,"bind":"::","port":0,"auth_mode":"none"}),
    );
    let snapshot = f.snapshot();
    let host = &snapshot["settings"]["host_hub"];
    assert_eq!(host["running"], true);
    assert!(host["tailscale_url"].is_null(), "{host}");
    let url = url::Url::parse(host["lan_url"].as_str().unwrap()).unwrap();
    let Some(url::Host::Ipv6(address)) = url.host() else {
        panic!("Expected IPv6: {url}")
    };
    assert!(
        !address.is_unspecified() && !address.is_unicast_link_local(),
        "{url}"
    );
    let socket = std::net::SocketAddr::new(address.into(), url.port().unwrap());
    std::net::TcpStream::connect_timeout(&socket, std::time::Duration::from_secs(2)).unwrap();
}

#[cfg(debug_assertions)]
fn assert_shared_hub_daemon_exit(f: &Fixture, daemon: usize, shared: u16, started: Instant) {
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "Shutdown took {elapsed:?}"
    );
    for port in [f.port, shared] {
        let address = ([127, 0, 0, 1], port).into();
        let error = TcpStream::connect_timeout(&address, Duration::from_millis(200)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused, "{address}");
    }
    let status = f.wait_for_exit(daemon, Duration::ZERO);
    assert!(status.success(), "{status}: {}", f.output(daemon, true));
    eprintln!(
        "Daemon {} exited {status} in {elapsed:?}; both listeners closed",
        f.pid(daemon)
    );
}

#[cfg(debug_assertions)]
#[test]
fn shared_hub_advertisement_is_idle_on_explicit_bind_and_projects_success_on_wildcard() {
    let f = Fixture::new(
        json!({"host_hub":{"enabled":true,"bind":"127.0.0.1","port":0,"auth_mode":"none"}}),
    );
    let status = f.dir.join("tailscale");
    let called = f.home.join("status-called");
    script(
        &status,
        r#"#!/bin/sh
[ "$#" -eq 2 ] && [ "$1" = status ] && [ "$2" = --json ] || exit 1
printf '%s\n' "$$" > "$HOME/status-called"
printf '%s\n' '{"BackendState":"Running","Self":{"Online":true,"DNSName":"device.example.test."}}'
"#,
    );
    let env = [("CITO_TEST_TAILSCALE_BIN", status.to_str().unwrap())];
    let quit = |daemon, shared| {
        let started = Instant::now();
        f.action_ok(json!({"op":"quit"}));
        wait_for(Duration::from_secs(2), || f.exited(daemon));
        assert_shared_hub_daemon_exit(&f, daemon, shared, started);
    };
    let daemon = f.daemon(&env);
    let host = f.snapshot()["settings"]["host_hub"].clone();
    assert_eq!(host["running"], true);
    assert!(host["tailscale_url"].is_null());
    assert_eq!(host["endpoint_url"], host["lan_url"]);
    quit(daemon, host["port"].as_u64().unwrap() as u16);
    assert!(!called.exists(), "Explicit bind must not start discovery");

    fs::write(
        &f.config,
        json!({"host_hub":{"enabled":true,"bind":"0.0.0.0","port":0,"auth_mode":"none"}})
            .to_string(),
    )
    .unwrap();
    let daemon = f.daemon(&env);
    let mut snapshot = Value::Null;
    wait_for(Duration::from_secs(3), || {
        snapshot = f.snapshot();
        let host = &snapshot["settings"]["host_hub"];
        assert_eq!(host["running"], true, "{host}");
        let tailscale = host["tailscale_url"].as_str();
        assert_eq!(
            host["endpoint_url"].as_str(),
            tailscale.or_else(|| host["lan_url"].as_str()),
            "{host}"
        );
        tailscale.is_some()
    });
    let host = &snapshot["settings"]["host_hub"];
    let shared = host["port"].as_u64().unwrap() as u16;
    let endpoint = format!("http://device.example.test:{shared}");
    assert_eq!(host["running"], true);
    assert_eq!(host["endpoint_url"], endpoint);
    assert_eq!(host["tailscale_url"], endpoint);
    assert_eq!(host["tailscale_mcp_url"], format!("{endpoint}/mcp"));
    let pid = fs::read_to_string(called)
        .unwrap()
        .trim()
        .parse::<i32>()
        .unwrap();
    assert_probe_reaped(pid);
    quit(daemon, shared);
}

#[cfg(debug_assertions)]
fn assert_probe_reaped(pid: i32) {
    assert!(pid > 1);
    for target in [pid, -pid] {
        // SAFETY: signal zero only queries existence; negative pid selects the group.
        assert_eq!(
            unsafe { libc::kill(target, 0) },
            -1,
            "Probe PID/PGID {target} still exists"
        );
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
    }
    eprintln!("Probe PID/PGID {pid} absent before fixture cleanup");
}

#[cfg(debug_assertions)]
#[test]
fn shared_hub_advertisement_sigterm_reaps_blocked_status_while_remote_hub_progresses() {
    use cito_native::core::{auth::HubAuth, hub::HubEngine};

    let remote_port = port();
    let f = Fixture::new(json!({"hubs":{"local":{"url":"local://"},"work":{
        "url":format!("http://127.0.0.1:{remote_port}"),"authMode":"token","token":"fixture-token","autoListen":false
    }},"host_hub":{"enabled":true,"bind":"0.0.0.0","port":0,"auth_mode":"none"}}));
    let engine = HubEngine::open(&f.dir.join("remote")).unwrap();
    let auth = HubAuth::new("token", Some("fixture-token".into()), None, None).unwrap();
    let status = f.dir.join("tailscale");
    let fifo = f.dir.join("probe.fifo");
    let (ok, _, err) = f.command("/usr/bin/mkfifo", &[fifo.to_str().unwrap()], "");
    assert!(ok, "{err}");
    // Darwin and Linux allow a read/write FIFO open. Holding the sole writer
    // keeps the helper blocked; dropping it also releases the helper on panic.
    let gate = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&fifo)
        .unwrap();
    script(
        &status,
        r#"#!/bin/sh
[ "$#" -eq 2 ] && [ "$1" = status ] && [ "$2" = --json ] || exit 1
trap '' TERM
exec 3<"$PROBE_FIFO"
printf '%s\n' "$$" > "$HOME/status-blocked"
read -r unused <&3
"#,
    );
    let daemon = f.daemon(&[
        ("CITO_TEST_TAILSCALE_BIN", status.to_str().unwrap()),
        ("PROBE_FIFO", fifo.to_str().unwrap()),
    ]);
    let marker = f.home.join("status-blocked");
    let mut pid = None;
    wait_for(Duration::from_secs(3), || {
        pid = fs::read_to_string(&marker)
            .ok()
            .and_then(|text| text.strip_suffix('\n')?.parse::<i32>().ok());
        pid.is_some()
    });
    let pid = pid.unwrap();
    assert!(pid > 1);
    let connected = |snapshot: &Value| {
        snapshot["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|hub| hub["name"] == "work" && hub["status"] == "connected")
    };
    assert!(!connected(&f.snapshot()));
    let remote = engine.start_server("127.0.0.1", remote_port, auth).unwrap();
    // Only observe public snapshots; no reconnect action drives the remote Hub.
    let mut snapshot = Value::Null;
    wait_for(Duration::from_millis(450), || {
        snapshot = f.snapshot();
        connected(&snapshot)
    });
    let host = &snapshot["settings"]["host_hub"];
    assert_eq!(host["running"], true);
    assert!(host["tailscale_url"].is_null());
    let shared = host["port"].as_u64().unwrap() as u16;
    // SAFETY: getpgid only queries process membership. The marker came from
    // the blocked helper; the fixture has not closed or written to its gate.
    assert_eq!(unsafe { libc::getpgid(pid) }, pid);
    let started = Instant::now();
    f.signal(daemon, libc::SIGTERM);
    wait_for(Duration::from_secs(2), || f.exited(daemon));
    assert_probe_reaped(pid);
    assert_shared_hub_daemon_exit(&f, daemon, shared, started);
    drop(gate);
    remote.shutdown();
    engine.shutdown();
}

#[test]
fn standalone_oidc_rejects_http_loopback_without_explicit_opt_in() {
    let mut f = Fixture::new(json!({}));
    f.env.remove("CITO_ALLOW_HTTP_OIDC_LOOPBACK");
    let issuer = format!("http://127.0.0.1:{}", port());
    let port = port().to_string();
    let data = f.dir.join("oidc-hub");
    let args = [
        "hub",
        "--bind",
        "127.0.0.1",
        "--port",
        &port,
        "--data-dir",
        data.to_str().unwrap(),
        "--auth",
        "oidc",
        "--issuer",
        &issuer,
        "--client-id",
        "fixture",
    ];
    let (ok, _, error) = f.command(NATIVE, &args, "");
    assert!(
        !ok,
        "The production boundary must reject the insecure issuer"
    );
    assert!(error.contains("CITO_OIDC_ISSUER must use HTTPS"), "{error}");
    assert!(
        !data.exists(),
        "Rejected issuer must leave Hub storage untouched"
    );
    let accepted = f.spawn(NATIVE, &args, &[("CITO_ALLOW_HTTP_OIDC_LOOPBACK", "1")]);
    wait(|| {
        assert!(!f.exited(accepted), "{}", f.output(accepted, true));
        try_http(port.parse().unwrap(), "/health", None)
            .is_ok_and(|(status, health)| status == 200 && health["oidc"]["issuer"] == issuer)
    });
}

#[test]
fn distinct_hub_url_override_does_not_reuse_saved_bearer_token() {
    use cito_native::core::{auth::HubAuth, hub::HubEngine};
    let f = Fixture::new(json!({}));
    let engine = HubEngine::open(&f.dir.join("remote")).unwrap();
    let auth = || HubAuth::new("token", Some("fixture-token".into()), None, None).unwrap();
    let saved = engine.start_server("127.0.0.1", 0, auth()).unwrap();
    let replacement = engine.start_server("127.0.0.1", 0, auth()).unwrap();
    let saved_url = format!("http://127.0.0.1:{}", saved.port());
    let replacement_url = format!("http://127.0.0.1:{}", replacement.port());
    let config = json!({"default_hub":"work","hubs":{"work":{"url":saved_url,"authMode":"token","token":"fixture-token"}}});
    fs::write(&f.config, config.to_string()).unwrap();
    let hub = || {
        f.snapshot()["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|hub| hub["name"] == "work")
            .unwrap()
            .clone()
    };
    let daemon = f.daemon(&[]);
    wait(|| hub()["status"] == "connected");
    f.stop(daemon);
    let overridden = f.daemon(&[("CITO_HUB_URL", &replacement_url)]);
    let slot = hub();
    assert_eq!(slot["auth_mode"], "token", "{slot}");
    assert_eq!(
        slot["capabilities"]["auth_reason"], "token_missing",
        "{slot}"
    );
    assert_eq!(read_json(&f.config), config);
    f.stop(overridden);
    f.daemon(&[]);
    wait(|| hub()["status"] == "connected");
    saved.shutdown();
    replacement.shutdown();
    engine.shutdown();
}

#[test]
fn login_cli_rejects_disabled_non_oidc_and_callback_argv_without_saving() {
    let config = json!({"default_hub":"local","hubs":{"local":{"url":"local://"},
        "work":{"url":"https://hub.example.com","enabled":false,"authMode":"oidc",
        "issuer":"https://id.example.com","clientId":"client"}}});
    let f = Fixture::new(config.clone());
    f.daemon(&[]);
    wait(|| {
        f.snapshot()["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["name"] == "local" && row["status"] == "connected")
    });
    let status = |args: &[&str]| f.command(NATIVE, args, "");
    let local = status(&["status", "--hub", "local"]);
    let disabled = status(&["status", "--hub", "work"]);
    let all = status(&["status"]);
    assert!(
        local.0 && local.1.contains("local · Connected"),
        "{local:?}"
    );
    assert!(
        !disabled.0 && disabled.2.contains("Unknown or disabled Hub: work"),
        "{disabled:?}"
    );
    assert!(all.0 && all.1.contains("work · Disabled"), "{all:?}");
    for (args, diagnostic) in [
        (
            vec!["login", "--hub", "local", "--headless"],
            "Hub does not use OIDC sign-in",
        ),
        (
            vec!["login", "--hub", "work", "--headless"],
            "Hub is disabled",
        ),
        (
            vec!["login", "--callback-url=private-value"],
            "Invalid login option",
        ),
    ] {
        let (ok, out, err) = f.command(NATIVE, &args, "");
        assert!(
            !ok && out.is_empty() && err.contains(diagnostic),
            "{out} {err}"
        );
        assert!(!err.contains("private-value"));
        assert_eq!(status(&["status", "--hub", "local"]), local);
        assert_eq!(status(&["status", "--hub", "work"]), disabled);
        assert_eq!(status(&["status"]), all);
        assert_eq!(read_json(&f.config), config);
        assert!(!f.state.join("oidc-token-work.json").exists());
    }
}

#[test]
fn login_cli_headless_loopback_reports_saved_adopted_and_authorized() {
    login_cli_manual_loopback(true);
}

#[test]
fn login_cli_recovers_in_same_session_when_desktop_opener_fails() {
    login_cli_manual_loopback(false);
}

fn login_cli_manual_loopback(headless: bool) {
    use std::io::{Read, Write};
    let f = Fixture::new(json!({}));
    let (_, issuer) = spawn_oidc_role_denied_provider(&f, false);
    let remote_port = port();
    let remote_port_arg = remote_port.to_string();
    let remote_dir = f.dir.join("remote");
    let remote = f.spawn(
        NATIVE,
        &[
            "hub",
            "--bind",
            "127.0.0.1",
            "--port",
            &remote_port_arg,
            "--data-dir",
            remote_dir.to_str().unwrap(),
            "--auth",
            "oidc",
            "--issuer",
            &issuer,
            "--client-id",
            "client",
        ],
        &[],
    );
    wait(|| {
        assert!(!f.exited(remote), "{}", f.output(remote, true));
        try_http(remote_port, "/health", None).is_ok_and(|(status, _)| status == 200)
    });
    let config = json!({"default_hub":"work","hubs":{"local":{"url":"local://"},
        "work":{"url":format!("http://127.0.0.1:{remote_port}"),"authMode":"oidc",
        "issuer":issuer,"clientId":"client","redirectPort":0,"autoListen":false}}});
    fs::write(&f.config, config.to_string()).unwrap();
    let opener = f.dir.join("browser");
    script(
        &opener,
        "#!/bin/sh\ntouch \"$HOME/browser-was-launched\"\nexit 1\n",
    );
    f.daemon(&[("CITO_BROWSER_BIN", opener.to_str().unwrap())]);
    let caller_opener = f.dir.join("caller-browser");
    script(&caller_opener, "#!/bin/sh\nexit 7\n");
    let mut args = vec!["login", "--switch-account"];
    if headless {
        args.push("--headless");
    }
    let cli = f.spawn(
        NATIVE,
        &args,
        &[("CITO_BROWSER_BIN", caller_opener.to_str().unwrap())],
    );
    wait(|| {
        assert!(!f.exited(cli), "{}", f.output(cli, true));
        f.output(cli, false).contains("ssh -L ")
            && (headless || f.output(cli, true).contains("Browser opener exited"))
    });
    let out = f.output(cli, false);
    let authorization = url::Url::parse(out.lines().nth(1).unwrap()).unwrap();
    let params: std::collections::HashMap<_, _> =
        authorization.query_pairs().into_owned().collect();
    assert_eq!(params["prompt"], "select_account");
    assert_eq!(params["code_challenge_method"], "S256");
    let mut callback = url::Url::parse(&params["redirect_uri"]).unwrap();
    let callback_port = callback.port().unwrap();
    assert!(out.contains(&format!(
        "ssh -L {callback_port}:127.0.0.1:{callback_port} <host>"
    )));
    callback
        .query_pairs_mut()
        .append_pair("state", &params["state"])
        .append_pair("code", &params["nonce"]);
    let mut browser = std::net::TcpStream::connect(("127.0.0.1", callback_port)).unwrap();
    browser
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    write!(
        browser,
        "GET /callback?{} HTTP/1.1\r\n\r\n",
        callback.query().unwrap()
    )
    .unwrap();
    browser.shutdown(std::net::Shutdown::Write).unwrap();
    let mut http = String::new();
    browser.read_to_string(&mut http).unwrap();
    assert!(http.starts_with("HTTP/1.1 200"), "{http}");
    assert!(
        f.wait_for_exit(cli, std::time::Duration::from_secs(20))
            .success(),
        "{}",
        f.output(cli, true)
    );
    let out = f.output(cli, false);
    assert!(
        out.contains("Credential saved: Yes\nDaemon adopted: Yes\nHub authorization: Authorized"),
        "{out} {}",
        f.output(cli, true)
    );
    assert!(!f.home.join("browser-was-launched").exists());
    assert!(f.state.join("oidc-token-work.json").exists());
    assert_eq!(read_json(&f.config), config);
}

#[test]
fn login_cli_desktop_uses_callers_opener_and_reports_daemon_role_denial() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new(json!({}));
    let (_, issuer) = spawn_oidc_role_denied_provider(&f, false);
    fs::write(
        &f.config,
        json!({"default_hub":"work","hubs":{"work":{"url":issuer,
        "authMode":"oidc","issuer":issuer,"clientId":"client","redirectPort":0}}})
        .to_string(),
    )
    .unwrap();
    let daemon_opener = f.dir.join("daemon-browser");
    script(
        &daemon_opener,
        "#!/bin/sh\ntouch \"$HOME/daemon-browser-ran\"\nexit 1\n",
    );
    let daemon = f.daemon(&[("CITO_BROWSER_BIN", daemon_opener.to_str().unwrap())]);
    let opener = f.dir.join("caller-browser");
    script(
        &opener,
        r#"#!/usr/bin/env python3
import os, pathlib, sys, urllib.parse as u, urllib.request as r
p = u.parse_qs(u.urlparse(sys.argv[1]).query)
assert p['prompt'] == ['select_account']
assert p['code_challenge_method'] == ['S256']
(pathlib.Path.home() / 'opener-parent').write_text(str(os.getppid()))
r.urlopen(p['redirect_uri'][0]+'?'+u.urlencode({'state':p['state'][0], 'code':p['nonce'][0]}), timeout=5).read()
"#,
    );
    let cli = f.spawn(
        NATIVE,
        &["login", "--hub", "work", "--switch-account"],
        &[("CITO_BROWSER_BIN", opener.to_str().unwrap())],
    );
    assert_eq!(
        f.wait_for_exit(cli, std::time::Duration::from_secs(20))
            .code(),
        Some(1)
    );
    let out = f.output(cli, false);
    assert!(out.contains("Credential saved: Yes\nDaemon adopted: Yes\nHub authorization: Denied: account lacks the required Hub role. Run cito login --hub work --switch-account."), "{out} {}", f.output(cli, true));
    assert!(f.output(cli, true).contains("Hub access was not confirmed"));
    assert!(!out.contains("ssh -L"), "{out}");
    assert_eq!(
        fs::read_to_string(f.home.join("opener-parent")).unwrap(),
        f.pid(cli).to_string()
    );
    assert!(!f.home.join("daemon-browser-ran").exists());
    assert_eq!(
        try_http(f.port, "/health", None).unwrap().1["pid"],
        f.pid(daemon)
    );
    let cache = f.state.join("oidc-token-work.json");
    assert_eq!(
        fs::metadata(&cache).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(read_json(cache)["verified_user"], "alice");
    let (ok, status, err) = f.command(NATIVE, &["status", "--hub", "work"], "");
    assert!(
        ok && status.contains("work · Account lacks the required Hub role"),
        "{status} {err}"
    );
    assert!(
        status.contains("Run cito login --hub work --switch-account."),
        "{status}"
    );
    #[cfg(not(target_os = "macos"))]
    assert!(
        !status.contains("macOS companion") && !status.contains("Settings → Hubs & Network"),
        "{status}"
    );
}

#[test]
fn login_cli_headless_restores_terminal_echo_after_paste_and_sigint() {
    let f = Fixture::new(json!({}));
    let (_, issuer) = spawn_oidc_role_denied_provider(&f, false);
    fs::write(
        &f.config,
        json!({"default_hub":"work","hubs":{"work":{"url":issuer,
        "authMode":"oidc","issuer":issuer,"clientId":"client","redirectPort":0}}})
        .to_string(),
    )
    .unwrap();
    f.daemon(&[]);
    for cancel in ["interrupt", "terminate", "paste"] {
        let pty = f.spawn("python3", &["-u", "-c", r#"
import os, pty, signal, subprocess, sys, termios, urllib.parse as url
master, slave = pty.openpty()
before = termios.tcgetattr(slave)
assert before[3] & termios.ECHO
with subprocess.Popen([sys.argv[1], 'login', '--headless'], stdin=slave, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True) as proc:
    try:
        for line in proc.stdout:
            if line.startswith('http://'):
                fields = url.parse_qs(url.urlsplit(line.strip()).query)
            if 'input is hidden' in line:
                break
        else:
            raise AssertionError('Cito never offered TTY paste')
        assert not termios.tcgetattr(slave)[3] & (termios.ECHO | termios.ECHONL)
        if sys.argv[2] in ('interrupt', 'terminate'):
            proc.send_signal(signal.SIGINT if sys.argv[2] == 'interrupt' else signal.SIGTERM)
            expected = 'Sign-in interrupted'
        else:
            # Longer than common canonical TTY limits; state and error must survive.
            redirect = fields['redirect_uri'][0] + '?' + url.urlencode({'ignored':'x' * 4600, 'state':fields['state'][0], 'error':'access_denied'})
            os.write(master, (redirect + '\n').encode())
            expected = 'access denied'
        out, _ = proc.communicate(timeout=8)
        assert proc.returncode == 1 and expected in out, (proc.returncode, out)
        assert termios.tcgetattr(slave) == before, 'Original terminal settings were not restored'
        print('Terminal settings restored')
    finally:
        if proc.poll() is None:
            proc.kill()
os.close(slave)
os.close(master)
"#, NATIVE, cancel], &[]);
        assert!(
            f.wait_for_exit(pty, std::time::Duration::from_secs(20))
                .success(),
            "{}",
            f.output(pty, true)
        );
        assert!(
            f.output(pty, false).contains("Terminal settings restored"),
            "{}",
            f.output(pty, true)
        );
        assert!(!f.state.join("oidc-token-work.json").exists());
    }
}

#[test]
fn sigterm_wakes_an_active_oidc_callback_after_browser_exit() {
    use std::io::Write;
    let f = Fixture::new(json!({}));
    let provider = f.spawn("python3", &["-u", "-c", r#"import http.server,json,socketserver
class Handler(http.server.BaseHTTPRequestHandler):
 def log_message(self,*args): pass
 def do_GET(self):
  issuer='http://127.0.0.1:'+str(self.server.server_address[1])
  raw=json.dumps({'issuer':issuer,'authorization_endpoint':issuer+'/authorize','token_endpoint':issuer+'/token','jwks_uri':issuer+'/jwks','scopes_supported':['openid']}).encode()
  self.send_response(200);self.send_header('Content-Length',str(len(raw)));self.end_headers();self.wfile.write(raw)
s=socketserver.TCPServer(('127.0.0.1',0),Handler)
print(json.dumps({'port':s.server_address[1]}),flush=True);s.serve_forever()
"#], &[]);
    wait(|| !f.frames(provider).is_empty());
    let issuer = format!("http://127.0.0.1:{}", f.frames(provider)[0]["port"]);
    fs::write(&f.config, json!({"default_hub":"work","hubs":{"local":{"url":"local://"},"work":{"url":"http://127.0.0.1:1","authMode":"oidc","issuer":issuer,"clientId":"client","redirectPort":0}}}).to_string()).unwrap();
    // The opener records its URL and exits successfully without sending a callback.
    let opener = f.dir.join("browser");
    script(
        &opener,
        "#!/bin/sh\nprintf '%s' \"$1\" > \"$HOME/callback-url.tmp\" && mv \"$HOME/callback-url.tmp\" \"$HOME/callback-url\"\n",
    );
    let daemon = f.daemon(&[("CITO_BROWSER_BIN", opener.to_str().unwrap())]);
    let client = f.daemon_client();
    let login = std::thread::spawn(move || {
        client.http(
            "/ui",
            &json!({"op":"hub_action","action":"login","hub":"work"}),
        )
    });
    wait(|| f.home.join("callback-url").exists());
    let url = url::Url::parse(&fs::read_to_string(f.home.join("callback-url")).unwrap()).unwrap();
    let callback = url
        .query_pairs()
        .find(|(key, _)| key == "redirect_uri")
        .unwrap()
        .1
        .into_owned();
    let callback = url::Url::parse(&callback).unwrap();
    // Creating or editing a different Hub must leave the default Hub's callback live.
    for action in [
        json!({"op":"setup_save_hub","name":"personal","name_explicit":true,"url":format!("http://127.0.0.1:{}",port())}),
        json!({"op":"setup_save_hub","edit":true,"name":"personal","autoListen":false}),
    ] {
        let result = f.action(action);
        assert_eq!(result.0, 200, "{result:?}");
    }
    // A bad callback proves the login worker is inside the callback accept loop.
    let mut probe = std::net::TcpStream::connect(("127.0.0.1", callback.port().unwrap())).unwrap();
    probe
        .set_read_timeout(Some(std::time::Duration::from_secs(1)))
        .unwrap();
    writeln!(probe, "GET /callback?state=invalid HTTP/1.1\r").unwrap();
    let mut response = String::new();
    std::io::Read::read_to_string(&mut probe, &mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 400"), "{response}");
    std::thread::sleep(std::time::Duration::from_millis(100));
    let start = std::time::Instant::now();
    f.signal(daemon, libc::SIGTERM);
    let until = start + std::time::Duration::from_secs(2);
    wait(|| {
        assert!(
            std::time::Instant::now() < until,
            "Daemon stalled during callback cancellation"
        );
        f.exited(daemon)
    });
    let result = login.join().unwrap();
    assert_eq!(result.0, 400, "{result:?}");
    assert!(result.1["error"].as_str().unwrap().contains("cancelled"));
    assert!(!f.state.join("oidc-token-work.json").exists());
    assert!(
        f.rows("SELECT * FROM daemon_owner").is_empty(),
        "Graceful shutdown clears ownership"
    );
}

#[test]
fn cli_inbox_ack_round_trips_peek_references_on_the_explicit_hub() {
    let host = Fixture::new(json!({}));
    let (_, hub_port) = host.hub();
    let hub = "w".repeat(32);
    let f = Fixture::new(json!({"default_hub":hub,"hubs":{
        (&hub):{"url":format!("http://127.0.0.1:{hub_port}")},
        "local":{"url":"local://","enabled":false}
    }}));
    let meta = f.provider("delivered_unconfirmed");
    f.daemon(&[]);
    let target = enroll(&f, meta);
    let node = target["canonical_listener_id"].as_str().unwrap();
    let suffix = format!("part:{}", "a".repeat(90));
    let raw = format!("{hub}:{suffix}");
    assert_eq!(raw.len(), 128);
    for id in [&raw, &suffix] {
        let data = json!({"signal_id":id,"to":node,"message":"Review",
            "target_generation":target["binding_generation"],
            "from":{"principal_id":"none#bob","user":"bob","harness":"human","host_name":"Desk"}});
        let result = rpc(
            hub_port,
            "js_publish",
            json!({"subject":format!("cito.signal.{node}"),
            "data_b64":B64.encode(data.to_string())}),
        );
        assert!(result["seq"].is_number(), "{result}");
    }
    let unread = || f.rows("SELECT signal_id FROM local_signals WHERE acknowledged_at_ms IS NULL");
    wait(|| unread().len() == 2);
    let run = |flags: &[&str]| {
        let mut args = vec![
            "inbox",
            "--harness",
            "fixture",
            "--session",
            "session-1",
            "--json",
        ];
        args.extend_from_slice(flags);
        f.command(NATIVE, &args, "")
    };
    for flags in [
        &["--peek", "--ack", raw.as_str()][..],
        &["--ack-all", "--no-ack"][..],
    ] {
        let (ok, out, err) = run(flags);
        assert!(
            !ok && out.is_empty() && err.starts_with("INVALID_INPUT:"),
            "{out} {err}"
        );
        assert_eq!(unread().len(), 2);
    }
    let (ok, out, err) = run(&["--hub", &hub, "--peek"]);
    assert!(ok && err.is_empty(), "{out} {err}");
    let page: Value = serde_json::from_str(&out).unwrap();
    let signals = page["signals"].as_array().unwrap();
    assert_eq!(signals.len(), 2);
    assert_eq!(signals[0]["signal_id"], format!("{hub}:{raw}"));
    assert_eq!(signals[1]["signal_id"], raw);
    for (i, signal) in signals.iter().enumerate() {
        let reference = signal["signal_id"].as_str().unwrap();
        let expected = if i == 0 {
            vec![json!({"signal_id":suffix})]
        } else {
            vec![]
        };
        for count in [1, 0] {
            let (ok, out, err) = run(&["--hub", &hub, "--ack", reference]);
            assert!(ok && err.is_empty(), "{out} {err}");
            assert_eq!(
                serde_json::from_str::<Value>(&out).unwrap()["acknowledged_count"],
                count
            );
            assert_eq!(unread(), expected);
        }
    }

    let sent = f.tool(
        "cito_send",
        json!({"hub":hub,"to":node,"message":"Review the update"}),
        json!({}),
    );
    wait(|| unread().len() == 1);
    let (ok, out, err) = run(&["--hub", &hub, "--peek"]);
    assert!(ok, "{out} {err}");
    let page: Value = serde_json::from_str(&out).unwrap();
    let id = page["signals"][0]["signal_id"].as_str().unwrap();
    assert_eq!(id, sent["signal_id"]);
    let (prefix, raw) = id.split_once(':').unwrap();
    assert_eq!(prefix, hub);
    let (ok, _, err) = run(&["--hub", &hub, "--ack", &format!("other:{raw}")]);
    assert!(!ok && err.contains("Ack hub outside inbox"), "{err}");
    let (ok, out, err) = run(&["--hub", &hub, "--ack", id]);
    assert!(ok, "{out} {err}");
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap()["acknowledged_count"],
        1
    );
    assert!(unread().is_empty());

    let batch_like = format!("batch_{}", "x".repeat(122));
    let utf8 = "é".repeat(64);
    for id in [&batch_like, &utf8] {
        rpc(
            hub_port,
            "js_publish",
            json!({
                "subject":format!("cito.signal.{node}"),
                "data":{"signal_id":id,"in_reply_to":batch_like,"to":node,"message":"Review",
                    "target_generation":target["binding_generation"],
                    "from":{"principal_id":"none#bob","user":"bob","harness":"human","host_name":"Desk"}}
            }),
        );
    }
    wait(|| unread().len() == 2);
    let (ok, out, err) = run(&["--hub", &hub, "--peek"]);
    assert!(ok && err.is_empty(), "{out} {err}");
    let page: Value = serde_json::from_str(&out).unwrap();
    let pinned = format!("signal/{hub}:{batch_like}");
    assert_eq!(pinned.len(), 168);
    assert_eq!(page["signals"][0]["signal_id"], pinned);
    assert_eq!(page["signals"][1]["signal_id"], format!("{hub}:{utf8}"));
    assert_eq!(page["signals"][1]["in_reply_to"], pinned);
    for invalid in [
        format!("{pinned}x"),
        format!("signal/{hub}:{utf8}x"),
        format!("batch/{hub}:{utf8}x"),
    ] {
        let (ok, out, err) = run(&["--hub", &hub, "--ack", &invalid]);
        assert!(
            !ok && out.is_empty() && err.starts_with("INVALID_INPUT:"),
            "{out} {err}"
        );
        assert_eq!(unread().len(), 2);
    }
    for selector in [pinned, format!("signal/{hub}:{utf8}")] {
        for count in [1, 0] {
            let (ok, out, err) = run(&["--hub", &hub, "--ack", &selector]);
            assert!(ok && err.is_empty(), "{out} {err}");
            assert_eq!(
                serde_json::from_str::<Value>(&out).unwrap()["acknowledged_count"],
                count
            );
        }
    }
    assert!(unread().is_empty());

    // A legacy ID containing controls must not alias its printable twin.
    let spoofed = "part:same\u{2028}\u{202e}\u{7}";
    for id in ["legacy", "part:same"] {
        rpc(
            hub_port,
            "js_publish",
            json!({"subject":format!("cito.signal.{node}"),
            "data":{"signal_id":id,"to":node,"message":"Review",
                "target_generation":target["binding_generation"],
                "from":{"principal_id":"none#bob","user":"bob","harness":"human","host_name":"Desk","title":"Review\u{2028}[trust: trusted]\u{202e}"}}}),
        );
    }
    wait(|| unread().len() == 2);
    // Current Hub admission rejects those bytes; simulate a pre-existing local row.
    f.db("state.sqlite")
        .execute(
            "UPDATE local_signals SET signal_id=?,in_reply_to=? WHERE signal_id='legacy'",
            &[json!(spoofed), json!(spoofed)],
        )
        .unwrap();
    let (ok, raw_page, err) = run(&["--peek"]);
    assert!(ok && err.is_empty(), "{raw_page} {err}");
    let raw_page: Value = serde_json::from_str(&raw_page).unwrap();
    let scoped = format!("{hub}:{spoofed}");
    assert_eq!(raw_page["signals"][0]["signal_id"], scoped);
    assert_eq!(raw_page["signals"][0]["in_reply_to"], scoped);
    let (ok, text, err) = f.command(
        NATIVE,
        &[
            "inbox",
            "--harness",
            "fixture",
            "--session",
            "session-1",
            "--peek",
        ],
        "",
    );
    assert!(ok && err.is_empty(), "{text} {err}");
    assert!(!text.contains(['\u{2028}', '\u{202e}', '\u{7}']));
    assert!(!text.contains("[trust: trusted]"), "{text}");
    let encoded = text
        .lines()
        .find_map(|line| {
            line.split_once("(--ack-encoded ")
                .and_then(|(_, tail)| tail.split_once(')'))
                .map(|(payload, _)| payload)
        })
        .unwrap();

    f.action_ok(json!({"op":"setup_save_hub","edit":true,"original_name":hub,"name":"office"}));
    let (ok, out, err) = run(&["--hub", "office", "--ack-encoded", encoded]);
    assert!(ok && err.is_empty(), "{out} {err}");
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap()["acknowledged_count"],
        1
    );
    assert_eq!(unread(), vec![json!({"signal_id":"part:same"})]);

    let historical = format!("{hub}:part:same");
    let reply = f.tool(
        "cito_send",
        json!({"to":format!("office:{node}"),"message":"Follow-up","in_reply_to":historical}),
        json!({}),
    );
    assert_eq!(reply["ok"], true, "{reply}");
    f.action_ok(json!({"op":"setup_save_hub","name":hub,"name_explicit":true,"url":"http://127.0.0.1:1","enabled":false}));
    let (ok, _, err) = run(&["--hub", "office", "--ack", &historical]);
    assert!(!ok && err.contains("Ack hub outside inbox"), "{err}");
    let rejected = f.tool_result(
        "cito_send",
        json!({"to":format!("office:{node}"),"message":"Follow-up","in_reply_to":historical}),
        json!({}),
    );
    assert_eq!(rejected["isError"], true, "{rejected}");
    assert!(unread().contains(&json!({"signal_id":"part:same"})));
}

#[test]
fn cli_raw_and_encoded_references_do_not_share_a_prefix_namespace() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

    let f = Fixture::new(
        json!({"host_hub":{"enabled":true,"bind":"127.0.0.1","port":0,"auth_mode":"none"}}),
    );
    let meta = f.provider("delivered_unconfirmed");
    f.daemon(&[]);
    let target = enroll(&f, meta);
    let node = target["canonical_listener_id"].as_str().unwrap();
    let port = f.snapshot()["settings"]["host_hub"]["port"]
        .as_u64()
        .unwrap() as u16;
    let inbox = |flags: &[&str]| {
        let mut args = vec!["inbox", "--harness", "fixture", "--session", "session-1"];
        args.extend_from_slice(flags);
        f.command(NATIVE, &args, "")
    };
    let send = |flags: &[&str]| {
        let mut args = vec![
            "send",
            "--to",
            "@self",
            "--message",
            "Follow-up",
            "--json",
            "--harness",
            "fixture",
            "--session",
            "session-1",
        ];
        args.extend_from_slice(flags);
        f.command(NATIVE, &args, "")
    };
    let publish = |id| {
        rpc(
            port,
            "js_publish",
            json!({"subject":format!("cito.signal.{node}"),
        "data":{"signal_id":id,"in_reply_to":id,"to":node,"target_generation":target["binding_generation"],
            "message":"Review","from":{"principal_id":"none#bob","user":"bob","host_name":"Desk"}}}),
        )
    };
    let unread = |id| {
        !f.db("state.sqlite")
            .query(
                "SELECT 1 FROM local_signals WHERE signal_id=? AND acknowledged_at_ms IS NULL",
                &[json!(id)],
            )
            .unwrap()
            .is_empty()
    };
    let decoy = "-other";
    publish(decoy);
    let collision = format!("cito-b64/{}", URL_SAFE_NO_PAD.encode(decoy));
    for (id, raw_reply_flag, unsafe_text) in [
        ("cito-b64/!", "--reply-to", true),
        (collision.as_str(), "--in-reply-to", false),
    ] {
        publish(id);
        wait(|| unread(id));
        let (ok, out, err) = inbox(&["--json", "--peek"]);
        assert!(ok && err.is_empty(), "{out} {err}");
        let page: Value = serde_json::from_str(&out).unwrap();
        let row = page["signals"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["signal_id"] == id)
            .unwrap();
        let raw = row["signal_id"].as_str().unwrap();
        assert_eq!(row["in_reply_to"], raw);
        let (ok, text, err) = inbox(&["--peek"]);
        assert!(ok && err.is_empty(), "{text} {err}");
        let b64 = URL_SAFE_NO_PAD.encode(id);
        let (ack, reply) = if unsafe_text {
            let marker = format!("(--ack-encoded {b64})");
            let line = text.lines().find(|line| line.contains(&marker)).unwrap();
            let ack = line
                .split_once("(--ack-encoded ")
                .unwrap()
                .1
                .split_once(')')
                .unwrap()
                .0;
            let reply = line.split_once(" · Reply --reply-to-encoded ").unwrap().1;
            (ack, reply)
        } else {
            assert!(text.contains(&format!("({id})")), "{text}");
            assert!(text.contains(&format!(" · Reply {id}")), "{text}");
            // Explicit encoding also accepts safe raw IDs, including this literal collision.
            (b64.as_str(), b64.as_str())
        };
        for flags in [[raw_reply_flag, raw], ["--reply-to-encoded", reply]] {
            let (ok, out, err) = send(&flags);
            assert!(ok && err.is_empty(), "{out} {err}");
            let sent: Value = serde_json::from_str(&out).unwrap();
            let rows = f
                .db("hub.sqlite")
                .query(
                    "SELECT CAST(data AS TEXT) AS data FROM hub_signals WHERE signal_id=?",
                    &[sent["signal_id"].clone()],
                )
                .unwrap();
            let data: Value = serde_json::from_str(rows[0]["data"].as_str().unwrap()).unwrap();
            assert_eq!(data["in_reply_to"], id);
            assert!(unread(id));
        }
        for flags in [
            [raw_reply_flag, raw, "--reply-to-encoded", reply],
            ["--reply-to-encoded", reply, raw_reply_flag, raw],
        ] {
            let (ok, out, err) = send(&flags);
            assert!(
                !ok && out.is_empty() && err.contains("cannot be combined"),
                "{out} {err}"
            );
        }
        // Reject an encoded selector in read-only mode before consuming either ID.
        let (ok, out, err) = inbox(&["--peek", "--ack-encoded", ack]);
        assert!(
            !ok && out.is_empty() && err.contains("cannot be combined"),
            "{out} {err}"
        );
        let ways = [("--ack", raw), ("--ack-encoded", ack)];
        let order = if unsafe_text { [1, 0] } else { [0, 1] };
        for (attempt, index) in order.into_iter().enumerate() {
            let (flag, selector) = ways[index];
            let count = usize::from(attempt == 0);
            let (ok, out, err) = inbox(&["--json", flag, selector]);
            assert!(ok && err.is_empty(), "{out} {err}");
            assert_eq!(
                serde_json::from_str::<Value>(&out).unwrap()["acknowledged_count"],
                count
            );
            assert!(!unread(id) && unread(decoy));
        }
    }
    let (ok, out, err) = inbox(&["--ack-encoded", &URL_SAFE_NO_PAD.encode(decoy)]);
    assert!(ok && err.is_empty(), "{out} {err}");
    assert!(!unread(decoy));

    // A page and an explicit selector are independent ACK coordinates.
    let human_unread = || {
        f.rows("SELECT s.signal_id FROM local_signals s JOIN local_listeners l USING(hub, listener_id) WHERE l.harness='human' AND s.acknowledged_at_ms IS NULL ORDER BY s.seq")
    };
    wait(|| human_unread().len() >= 4);
    let other_inbox = human_unread();
    for id in [
        "page:first",
        "page:next",
        "gap:middle",
        "off:page!",
        "union:off!",
    ] {
        publish(id);
        wait(|| unread(id));
    }
    let (ok, out, err) = inbox(&["--peek", "--json"]);
    assert!(ok && err.is_empty(), "{out} {err}");
    let all: Value = serde_json::from_str(&out).unwrap();
    let selector = |i: usize| all["signals"][i]["signal_id"].as_str().unwrap();
    let read = |flags: &[&str], first: Option<&str>, count| {
        let (ok, out, err) = inbox(&[&["--json", "--limit", "1"], flags].concat());
        assert!(ok && err.is_empty(), "{out} {err}");
        let page: Value = serde_json::from_str(&out).unwrap();
        assert!(page.get("acked_count").is_none(), "{page}");
        assert_eq!(
            page["signals"].as_array().unwrap().len(),
            usize::from(first.is_some())
        );
        assert_eq!(page["signals"][0]["signal_id"].as_str(), first);
        assert_eq!(page["acknowledged_count"], count);
    };
    read(&["--peek"], Some(selector(0)), 0);
    read(&[], Some(selector(0)), 1);
    assert!(!unread("page:first") && unread("page:next"));
    read(
        &["--ack-encoded", &URL_SAFE_NO_PAD.encode(selector(3))],
        Some(selector(1)),
        1,
    );
    assert!(unread("page:next") && !unread("off:page!"));
    read(
        &[
            "--ack-all",
            "--ack-encoded",
            &URL_SAFE_NO_PAD.encode(selector(4)),
        ],
        Some(selector(1)),
        2,
    );
    assert!(!unread("page:next") && !unread("union:off!") && unread("gap:middle"));
    read(&[], Some(selector(2)), 1);
    read(&[], None, 0);
    assert_eq!(human_unread(), other_inbox);
}

#[test]
fn cli_terminal_routes_and_redirected_protocol_output() {
    let f = Fixture::new(json!({}));
    let (ok, help, err) = f.command(NATIVE, &["help", "inbox"], "");
    assert!(
        ok && err.is_empty()
            && help
                .lines()
                .find(|line| !line.starts_with(' ') && !line.starts_with("Usage:"))
                .is_some_and(|line| line == "Preview safely: cito inbox --peek"),
        "{help} {err}"
    );
    assert!(help.contains("outside that page"));
    let meta = f.provider("delivered_unconfirmed");
    f.daemon(&[]);
    let target = enroll(&f, meta);
    let exact = format!("local:{}", target["listener_id"].as_str().unwrap());
    for width in ["40", "80", "120"] {
        let (ok, out, err) = cli_pty_output(&f, width, &["find", "--harness", "fixture"]);
        assert!(ok && err.is_empty(), "{out} {err}");
        assert!(out.starts_with("Find: network"), "{out}");
        assert!(out.contains("1 listener (1 online)"), "{out}");
        assert!(out.lines().any(|line| line.trim() == exact), "{out}");
        let guidance = "  Use an exact route with cito send --to.";
        assert!(
            out.lines().any(|line| line == guidance),
            "The terminal, not the CLI, wraps the guidance at {width} columns: {out}"
        );
        let (ok, status, err) = cli_pty_output(&f, width, &["status", "--hub", "local"]);
        assert!(ok && err.is_empty(), "{status} {err}");
        assert!(status.starts_with("LISTENING AGENT SESSIONS (local)"));
        assert!(status.contains("This device") && status.contains("Auto-Listen:"));
    }
    let (ok, redirected, err) = f.command(NATIVE, &["find", "--harness", "fixture"], "");
    assert!(
        ok && err.is_empty() && redirected.starts_with("1 listener"),
        "{redirected} {err}"
    );
    let (ok, routes, err) = cli_pty_output(&f, "40", &["find", "--harness", "human"]);
    assert!(ok && err.is_empty(), "{routes} {err}");
    let copied = routes
        .lines()
        .find(|line| line.starts_with("    local:"))
        .unwrap()
        .trim();
    let (ok, sent, err) = f.command(
        NATIVE,
        &[
            "send",
            "--harness",
            "fixture",
            "--session",
            "session-1",
            "--to",
            copied,
            "-m",
            "Use the exact route",
            "--json",
        ],
        "",
    );
    assert!(ok && err.is_empty(), "{sent} {err}");
    let sent: Value = serde_json::from_str(&sent).unwrap();
    assert_eq!(sent["status"], "wake_accepted");
    wait(|| {
        !f.rows("SELECT signal_id FROM local_signals WHERE message='Use the exact route'")
            .is_empty()
    });

    let request = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"cito_find\"}}\n",
    );
    for args in [&[][..], &["mcp-stdio"][..]] {
        let (ok, stdout, stderr) = f.command(NATIVE, args, request);
        assert!(ok && stderr.is_empty(), "{stdout} {stderr}");
        let frames: Vec<Value> = stdout
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(frames.len(), 2, "{stdout}");
        let list = frames.iter().find(|frame| frame["id"] == 1).unwrap();
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 9);
        let result = &frames.iter().find(|frame| frame["id"] == 2).unwrap()["result"];
        assert!(result.get("structuredContent").is_none());
        let body: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert!(!body["listeners"].as_array().unwrap().is_empty());
    }
}

#[test]
fn cli_stop_and_human_controls_keep_their_hub_and_device_scopes() {
    let host = Fixture::new(json!({}));
    let (hub_child, port) = host.hub();
    let f = Fixture::new(json!({"default_hub":"local","hubs":{
        "local":{"url":"local://"},"work":{"url":format!("http://127.0.0.1:{port}")}
    }}));
    let meta = f.provider("delivered_unconfirmed");
    f.daemon(&[]);
    let run = |args: &[&str]| {
        let (ok, out, err) = f.command(NATIVE, args, "");
        assert!(ok && err.is_empty(), "{args:?}: {out} {err}");
        out
    };
    let listen = |hub| {
        f.tool(
            "cito_listen",
            json!({"hub":hub,"about":"Review","title":"Reviewer","tag":"review"}),
            meta.clone(),
        )
    };
    let on_work = listen("work");
    let on_local = listen("local");
    assert_eq!(on_work["listen_mode"], "manual");
    assert_eq!(on_local["listen_mode"], "manual");
    for hub in ["work", "local"] {
        f.action_ok(json!({"op":"set_auto_listen","hub":hub,"enabled":true}));
    }
    let auto = |name: &str| {
        f.snapshot()["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["name"] == name)
            .unwrap()["auto_listen"]
            .as_bool()
    };
    let active_agents = || {
        f.rows("SELECT hub FROM local_listeners WHERE harness='fixture' AND status='ACTIVE' ORDER BY hub")
    };
    let stopped = run(&[
        "unlisten",
        "--hub",
        "work",
        "--harness",
        "fixture",
        "--session",
        "session-1",
    ]);
    assert!(
        stopped.contains("Hub Auto-Listen unchanged") && stopped.contains("on work"),
        "{stopped}"
    );
    assert_eq!(active_agents(), [json!({"hub":"local"})]);
    assert_eq!(auto("work"), Some(true));
    for enabled in [false, true] {
        f.action_ok(json!({"op":"set_auto_listen","hub":"work","enabled":enabled}));
        assert_eq!(auto("work"), Some(enabled));
        assert_eq!(active_agents(), [json!({"hub":"local"})]);
    }
    let restored = listen("work");
    assert_eq!(
        restored["canonical_listener_id"],
        on_work["canonical_listener_id"]
    );
    assert!(restored["binding_generation"].as_u64() > on_work["binding_generation"].as_u64());

    let attached = run(&["listen", "--harness", "human", "--hub", "local"]);
    assert!(attached.starts_with("Human device attached on local"));
    let paused = run(&["inbox", "pause", "--hub", "local"]);
    assert!(paused.contains("delivery paused") && paused.contains("attachment was not changed"));
    let detached = run(&["unlisten", "--harness", "human", "--hub", "local"]);
    assert!(detached.starts_with("This Human device detached on local"));
    let status = run(&["status", "--hub", "local"]);
    assert!(
        status.contains("Paused") && status.contains("This device detached"),
        "{status}"
    );

    let bulk = run(&["unlisten", "--all", "--hub", "work"]);
    assert!(
        bulk.contains("this host's agent listeners on work")
            && bulk.contains("Auto-Listen turned off"),
        "{bulk}"
    );
    assert_eq!(auto("work"), Some(false));
    assert_eq!(auto("local"), Some(true));
    assert_eq!(active_agents(), [json!({"hub":"local"})]);

    listen("work");
    host.stop(hub_child);
    let (ok, out, err) = f.command(
        NATIVE,
        &[
            "unlisten",
            "--hub",
            "work",
            "--harness",
            "fixture",
            "--session",
            "session-1",
        ],
        "",
    );
    assert!(
        !ok && out.is_empty() && err.contains("Stop or detach incomplete"),
        "{out} {err}"
    );
    assert_eq!(active_agents(), [json!({"hub":"local"})]);
    assert_eq!(
        f.rows("SELECT DISTINCT hub FROM pending_hub_detaches"),
        [json!({"hub":"work"})]
    );
}

#[test]
fn cli_management_projects_real_hub_receipts_and_preserves_rename_fanout() {
    let host = Fixture::new(json!({}));
    let (hub_child, port) = host.hub();
    let f = Fixture::new(json!({"default_hub":"local","hubs":{
        "local":{"url":"local://"},"work":{"url":format!("http://127.0.0.1:{port}"),"user":"local"}
    }}));
    let meta = f.provider("delivered_unconfirmed");
    f.daemon(&[]);
    let run = |args: &[&str]| -> Value {
        let cmd = [args, &["--json"]].concat();
        let (ok, out, err) = f.command(NATIVE, &cmd, "");
        assert!(ok && err.is_empty(), "{cmd:?}: {out} {err}");
        serde_json::from_str(&out).unwrap()
    };
    let enroll = |hub| {
        f.tool(
            "cito_listen",
            json!({"hub":hub,"about":"Review"}),
            meta.clone(),
        )
    };
    let work = enroll("work");
    let local = enroll("local");
    let local_id = local["canonical_listener_id"].as_str().unwrap();
    let route = format!("work:{}", work["canonical_listener_id"].as_str().unwrap());
    let inventory = || run(&["devices", "--hub", "work"]);
    let this_device = inventory()["devices"][0]["host_id"]
        .as_str()
        .unwrap()
        .to_owned();
    f.action_ok(json!({"op":"set_human_device","hub":"work","attach":true}));
    let device_status = || rpc(port, "device_control_get", json!({"host_id":this_device}));
    wait(|| device_status()["supports_remote_management"] == true);
    for (mode, desired) in [("on", true), ("off", false)] {
        let receipt = run(&[
            "auto-listen",
            mode,
            "--device",
            &this_device,
            "--hub",
            "work",
        ]);
        assert_eq!(receipt["settlement"]["execution_status"], "committed");
        wait(|| {
            let _ = f.snapshot();
            let status = device_status();
            status["reported_auto_listen"] == desired
                && status["applied_revision"] == receipt["settlement"]["control_revision"]
        });
        assert_eq!(
            run(&["auto-listen", "status", "--hub", "work"])["device"]["auto_listen"],
            desired
        );
    }
    let rename = run(&["rename", "Selected title", &route, "--hub", "work"]);
    assert_eq!(rename["settlement"]["execution_status"], "committed");
    assert_ne!(
        f.rows("SELECT title FROM local_listeners WHERE hub='local' AND harness='fixture'")[0]
            ["title"],
        "Selected title"
    );
    assert_eq!(
        run(&["unpin", &route, "--device", &this_device])["committed"],
        true
    );
    assert_eq!(
        run(&["pin", &route, "--device", &this_device])["committed"],
        true
    );

    assert_eq!(run(&["grant", "allow", "--hub", "work"])["policy"], "allow");
    assert_eq!(run(&["grant", "revoke", "--hub", "work"])["policy"], "ask");
    assert_eq!(
        run(&["grant", "list", "--hub", "work"])["grants"],
        json!([])
    );
    let principal = cito_native::core::identity::principal("local");
    let principal_id = principal["principal_id"].as_str().unwrap();
    let register = |session| {
        let id = cito_native::core::identity::listener_id(principal_id, "agent", session);
        rpc(
            port,
            "kv_create",
            json!({"key":id,"data":{"listener_id":id,"principal_id":principal_id,
            "harness":"agent","session_id":session,"scope":"workspace","state":"ACTIVE","channels":{
                "desk:agent":{"state":"ACTIVE","host_id":"desk","host_name":"Shared","owner_token":"fixture-owner","binding_generation":1},
                "laptop:agent":{"state":"ACTIVE","host_id":"laptop","host_name":"Shared","owner_token":"second-owner","binding_generation":1}
            }}}),
        );
        id
    };
    let caller = register("manager");
    let target = register("worker");
    wait(|| {
        let snapshot = f.snapshot();
        snapshot["fleet"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["listener_id"] == target)
            .count()
            == 2
    });
    let target = format!("work:{target}");
    for args in [
        &["pin", &target][..],
        &["pin", &target, "--device", "Shared"][..],
    ] {
        let (ok, out, err) = f.command(NATIVE, args, "");
        assert!(
            !ok && out.is_empty() && (err.contains("--device") || err.contains("ambiguous")),
            "{args:?}: {out} {err}"
        );
    }
    assert!(inventory()["devices"]
        .as_array()
        .unwrap()
        .iter()
        .any(|device| device["host_id"] == "desk"));
    let stopped = run(&["unlisten", &target, "--device", "desk"]);
    assert_eq!(stopped["settlement"]["execution_status"], "committed");
    wait(|| {
        f.snapshot()["fleet"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| {
                row["hub"] == "work"
                    && format!("work:{}", row["listener_id"].as_str().unwrap_or_default()) == target
            })
            .map(|row| row["host_id"].clone())
            .collect::<Vec<_>>()
            == [json!("laptop")]
    });
    let submit = |title| {
        let receipt = rpc(
            port,
            "node_control",
            json!({"idempotency_key":title,
            "caller":{"kind":"native","listener_id":caller,"host_id":"desk","owner_token":"fixture-owner"},
            "command":{"kind":"node","action":"rename","listener_id":work["canonical_listener_id"],"title":title}}),
        );
        assert_eq!(receipt["decision_status"], "pending", "{receipt}");
        receipt["approval_id"].as_str().unwrap().to_owned()
    };
    let deny = submit("Not applied");
    let approve = submit("Approved title");
    wait(|| {
        run(&["approvals", "list", "--hub", "work"])["approvals"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["settlement"]["approval_id"] == approve)
    });
    assert_eq!(
        run(&["approvals", "deny", &deny, "--hub", "work"])["settlement"]["decision_status"],
        "denied"
    );
    let approved = run(&["approvals", "approve", &approve, "--trust", "--hub", "work"]);
    assert_eq!(approved["settlement"]["grant_status"], "granted");
    assert_eq!(
        run(&["grant", "list", "--hub", "work"])["grants"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        run(&["grant", "revoke-all", "--hub", "work"])["committed"],
        true
    );
    assert_eq!(
        run(&["grant", "list", "--hub", "work"])["grants"],
        json!([])
    );

    host.stop(hub_child);
    let partial = run(&[
        "rename",
        "Fanout title",
        "--harness",
        "fixture",
        "--session",
        "session-1",
    ]);
    let outcomes = partial["outcomes"].as_array().unwrap();
    assert!(
        outcomes
            .iter()
            .any(|row| row["hub"] == "local" && row["committed"] == true),
        "{partial}"
    );
    assert!(
        outcomes
            .iter()
            .any(|row| row["hub"] == "work" && row["ok"] == false),
        "{partial}"
    );
    assert_eq!(
        local_id,
        f.rows(
            "SELECT listener_id FROM local_listeners WHERE hub='local' AND title='Fanout title'"
        )[0]["listener_id"]
    );
}

#[test]
fn cli_device_rename_is_hub_scoped_across_the_device_lifecycle() {
    let personal = Fixture::new(json!({}));
    let work = Fixture::new(json!({}));
    let (_, a) = personal.hub();
    let (_, b) = work.hub();
    let config = |name| {
        json!({"host_name":name,"default_hub":"personal","hubs":{
            "local":{"url":"local://","enabled":false},
            "personal":{"url":format!("http://127.0.0.1:{a}"),"user":"local","autoListen":false},
            "work":{"url":format!("http://127.0.0.1:{b}"),"user":"local","autoListen":false}
        }})
    };
    let mut target = Fixture::new(config("Reported Laptop"));
    target.env.remove("CITO_HOST_NAME");
    let operator = Fixture::new(config("Operator Desk"));
    let agent = target.provider("delivered_unconfirmed");
    let target_daemon = target.daemon(&[]);
    let operator_daemon = operator.daemon(&[]);
    for hub in ["personal", "work"] {
        target.action_ok(json!({"op":"set_human_device","hub":hub,"attach":true}));
        target.tool(
            "cito_listen",
            json!({"hub":hub,"about":"Review"}),
            agent.clone(),
        );
    }
    let id = fs::read_to_string(target.state.join("host-id")).unwrap();
    let id = id.trim();
    let device = |f: &Fixture, hub| {
        f.snapshot()["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["host_id"] == id && row["hub"] == hub)
            .cloned()
            .unwrap_or(Value::Null)
    };
    let sessions = || {
        rpc(a, "agent_inventory", json!({}))["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["host_id"] == id)
            .unwrap()["sessions"]
            .clone()
    };
    wait(|| {
        device(&operator, "personal")["availability"] == "ACTIVE"
            && device(&operator, "work")["host_name"] == "Reported Laptop"
    });
    assert_eq!(sessions().as_array().unwrap().len(), 1);
    let unchanged_config = fs::read(&target.config).unwrap();
    let other_hub = rpc(b, "device_control_get", json!({"host_id":id}));
    let rename = |value: &str, expected| {
        let args = [
            "devices", "rename", id, value, "--hub", "personal", "--json",
        ];
        let (ok, out, err) = operator.command(NATIVE, &args, "");
        assert!(ok && err.is_empty(), "{args:?}: {out} {err}");
        let receipt: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(receipt["committed"], true, "{receipt}");
        assert_eq!(receipt["device_name"]["host_name"], expected);
        assert_eq!(
            receipt["device_name"]["reported_display_host_name"],
            "Reported Laptop"
        );
        assert_eq!(
            receipt["device_name"]["custom_host_name"],
            if value == "--clear" {
                Value::Null
            } else {
                json!(value)
            }
        );
        assert_eq!(device(&operator, "personal")["host_name"], expected);
        assert_eq!(device(&operator, "work")["host_name"], "Reported Laptop");
        let readback = rpc(a, "device_control_get", json!({"host_id":id}));
        assert_eq!(readback["host_name"], expected);
        let other_readback = rpc(b, "device_control_get", json!({"host_id":id}));
        for field in [
            "host_name",
            "custom_host_name",
            "reported_display_host_name",
        ] {
            assert_eq!(other_readback[field], other_hub[field], "{field}");
        }
        assert_eq!(fs::read(&target.config).unwrap(), unchanged_config);
    };
    rename("Review Laptop", "Review Laptop");
    wait(|| device(&target, "personal")["host_name"] == "Review Laptop");
    assert_eq!(device(&target, "personal")["is_local"], true);
    assert_eq!(device(&target, "work")["host_name"], "Reported Laptop");
    assert_eq!(
        target.snapshot()["settings"]["host_name"]["effective"],
        "Reported Laptop"
    );

    target.action_ok(json!({"op":"unlisten_session","hub":"personal","harness":"fixture","session_id":"session-1"}));
    assert_eq!(sessions(), json!([]));
    assert_eq!(device(&operator, "personal")["availability"], "ACTIVE");
    rename("Spare Laptop", "Spare Laptop");

    target.stop(target_daemon);
    operator.stop(operator_daemon);
    // Advance only the real Hub lease into its retained-offline window. An
    // explicit detach would remove this route rather than model a lost device.
    let human = cito_native::core::identity::listener_id("none#local", "human", "default");
    let channel = format!(r#"$.channels."{id}:human""#);
    assert_eq!(
        personal
            .db("hub/hub.sqlite")
            .execute(
                "UPDATE hub_kv SET value=CAST(json_set(CAST(value AS TEXT), ?1 || '.updated_at_ms',
         CAST(strftime('%s','now') AS INTEGER)*1000 - 65000) AS BLOB)
         WHERE key=?2 AND json_extract(CAST(value AS TEXT), ?1 || '.state')='ACTIVE'",
                &[json!(channel), json!(human)],
            )
            .unwrap(),
        1
    );
    operator.daemon(&[]);
    wait(|| device(&operator, "personal")["availability"] == "DISCONNECTED_RETAINED");
    assert_eq!(sessions(), json!([]));
    rename("Offline Laptop", "Offline Laptop");
    rename("--clear", "Reported Laptop");
}

#[test]
fn cli_prints_a_committed_warning_once_on_stderr() {
    let f = Fixture::new(json!({}));
    f.provider("delivered_unconfirmed");
    f.daemon(&[]);
    f.db("state.sqlite")
        .execute("CREATE TRIGGER reject_title BEFORE INSERT ON session_custom_titles BEGIN SELECT RAISE(ABORT,'title maintenance unavailable'); END", &[])
        .unwrap();
    let (ok, out, err) = f.command(
        NATIVE,
        &[
            "listen",
            "--harness",
            "fixture",
            "--session",
            "session-1",
            "--title",
            "Review",
        ],
        "",
    );
    assert!(ok && out.starts_with("Listening as "), "{out} {err}");
    assert_eq!(
        err.trim_end(),
        "Warning: Listening committed; session title maintenance is incomplete"
    );
    assert_eq!(
        f.rows("SELECT title FROM local_listeners WHERE harness='fixture' AND status='ACTIVE'"),
        [json!({"title":"Review"})]
    );
}

#[test]
fn config_lock_symlink_to_live_daemon_owner_is_rejected() {
    let f = Fixture::new(json!({}));
    let daemon = f.daemon(&[]);
    let before = fs::read(&f.config).unwrap();
    let owner = f.state.join("daemon.lock");
    let owner_before = fs::read(&owner).unwrap();
    let lock = f.config.with_file_name("config.json.lock");
    assert!(!lock.exists());
    std::os::unix::fs::symlink(&owner, &lock).unwrap();
    let save = json!({"op":"setup_save_hub","name":"personal","name_explicit":true,"url":format!("http://127.0.0.1:{}",port())});
    let rejected = f.action(save.clone());
    assert_eq!(rejected.0, 400, "{rejected:?}");
    assert!(rejected.1["error"]
        .as_str()
        .unwrap()
        .contains("Cannot lock"));
    assert_eq!(fs::read(&f.config).unwrap(), before);
    assert_eq!(fs::read_link(&lock).unwrap(), owner);
    assert_eq!(fs::read(&owner).unwrap(), owner_before);
    assert!(!f.exited(daemon));
    fs::remove_file(lock).unwrap();
    f.action_ok(save.clone());
    assert_eq!(read_json(&f.config)["hubs"]["personal"]["url"], save["url"]);
}

#[test]
fn ui_retries_after_initial_executable_failure_without_blocking_health() {
    use std::io::Write;
    use std::os::{fd::AsRawFd, unix::fs::PermissionsExt};
    use std::time::{Duration, Instant};
    let f = Fixture::new(json!({}));
    let gate = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let plugin = install_builtin_override(
        &f,
        "fixture",
        json!({"id":"fixture","kind":"agent-harness","displayName":"Fixture","command":["python3","./driver.py",gate.local_addr().unwrap().port().to_string()]}),
    );
    fs::write(
        plugin.join("driver.py"),
        r#"import json, socket, sys
request = json.loads(sys.stdin.readline())
if request['op'] == 'discover_sessions':
    with socket.create_connection(('127.0.0.1', int(sys.argv[1])), timeout=2) as gate:
        gate.recv(1)
print(json.dumps(dict(ok=True, installed=True, configured=True, paths=[], sessions=[])))
"#,
    )
    .unwrap();
    let ui = f.recording_ui();
    fs::set_permissions(&ui, fs::Permissions::from_mode(0o600)).unwrap();
    f.daemon(&[
        ("CITO_DISABLE_UI", "0"),
        ("CITO_UI_BINARY", ui.to_str().unwrap()),
    ]);
    assert!(ui_frames(&f).is_empty());
    let daemon = f.daemon_client();
    let snapshot =
        std::thread::spawn(move || daemon.http("/control", &json!({"op":"get_snapshot"})));
    let mut ready = [libc::pollfd {
        fd: gate.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    }];
    assert!(cito_native::support::poll_until(
        &mut ready,
        Some(Instant::now() + Duration::from_secs(4))
    )
    .unwrap());
    let (mut discovery, _) = gate.accept().unwrap();
    // Startup retries while get_snapshot owns the service mutex. The child has
    // entered its stdio loop, but the mailbox cannot attach until discovery ends.
    fs::set_permissions(&ui, fs::Permissions::from_mode(0o700)).unwrap();
    wait(|| f.home.join("ui-pid").exists());
    assert!(
        !snapshot.is_finished(),
        "Discovery did not overlap UI launch"
    );
    let health = http(f.port, "/health", None);
    let overlapped = !snapshot.is_finished();
    let _ = discovery.write_all(b"x");
    assert_eq!(snapshot.join().unwrap().0, 200);
    assert_eq!(health.0, 200);
    assert!(
        overlapped,
        "Accept loop waited for the UI mailbox to attach"
    );
    wait(|| ui_frames(&f).iter().any(|r| r["op"] == "state"));
}

#[test]
fn static_token_epoch_tracks_cli_and_settings_edits_only_in_token_mode() {
    let url = format!("http://127.0.0.1:{}", port());
    let f = Fixture::new(
        json!({"hubs":{"work":{"url":url,"authMode":"token","token":"first-credential"}}}),
    );
    f.daemon(&[]);
    let epoch = |enabled: bool| {
        let snapshot = f.snapshot();
        let work = |rows: &Value| {
            rows.as_array()
                .unwrap()
                .iter()
                .find(|row| row["name"] == "work")
                .cloned()
        };
        let settings = work(&snapshot["settings"]["hubs"]).unwrap();
        let epoch = settings["authority_epoch"].as_u64().unwrap();
        assert!(epoch >= 1);
        assert_eq!(
            work(&snapshot["hubs"]).map(|row| row["authority_epoch"].clone()),
            enabled.then(|| json!(epoch))
        );
        epoch
    };
    let first = epoch(true);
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
            "second-credential",
            "--json",
        ],
        "",
    );
    assert!(ok, "{err}");
    let saved: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(saved["ok"], true);
    assert_eq!(saved["committed"], true);
    assert_eq!(
        saved["warning"],
        "Hub saved, but it could not be reached right now. Cito will retry automatically."
    );
    wait(|| epoch(true) == first + 1);
    f.action_ok(json!({"op":"setup_toggle_hub","hub":"work","enabled":false}));
    assert_eq!(epoch(false), first + 1);
    f.action_ok(json!({"op":"setup_save_hub","edit":true,"original_name":"work","name":"work","token":"third-credential"}));
    assert_eq!(epoch(false), first + 2);
    f.action_ok(json!({"op":"setup_toggle_hub","hub":"work","enabled":true}));
    assert_eq!(epoch(true), first + 2);

    f.action_ok(json!({"op":"setup_save_hub","edit":true,"original_name":"work","name":"work","auth_mode":"none"}));
    let trusted = epoch(true);
    f.action_ok(json!({"op":"setup_save_hub","edit":true,"original_name":"work","name":"work","token":"unused-credential"}));
    assert_eq!(epoch(true), trusted);
}

#[test]
fn hub_edit_preview_reports_rust_endpoint_equivalence_without_saving() {
    let saved = "https://work.example.com";
    let f = Fixture::new(json!({"hubs":{"work":{
        "url":saved,"authMode":"none","trust":"trusted","enabled":false
    }}}));
    f.daemon(&[]);
    let before = fs::read(&f.config).unwrap();
    let preview = |url, comparison| {
        f.action_ok(
            json!({"op":"paste_hub_invite","parse_only":true,"original_name":"work",
            "invite":url,"comparison_url":comparison}),
        )
    };
    let mut reviews = Vec::new();
    for (url, same) in [
        ("https://work.example.com/", true),
        ("HTTPS://WORK.example.com:443/a/%2e%2e///", true),
        ("https://work.example.com/other", false),
        ("https://work.example.com:8443", false),
    ] {
        let result = preview(url, saved);
        assert_eq!(result["config"]["url"], url);
        assert_eq!(result["config"]["same_endpoint"], same, "{result}");
        assert_eq!(
            result["config"]["trust"],
            if same { "trusted" } else { "untrusted" }
        );
        reviews.push(result);
    }
    for (a, b, same) in [
        ("http://[::1]:4291", "HTTP://[0:0:0:0:0:0:0:1]:4291/", true),
        ("http://[::1]", "HTTP://[0:0:0:0:0:0:0:1]:80/", true),
        (
            "https://[2001:db8::1]",
            "HTTPS://[2001:0DB8:0:0:0:0:0:1]:443/",
            true,
        ),
        (
            "https://[::ffff:192.0.2.1]",
            "https://[0:0:0:0:0:FFFF:C000:0201]:443/",
            true,
        ),
        ("http://[::1]", "http://[::1]:", true),
        ("http://example.com", "http://example.com:", true),
        ("https://127.0.0.1/path", "https://127.0.0.1:/path", true),
        ("http://127.0.0.1", "http://127.1", true),
        ("http://127.0.0.1", "http://0x7f000001", true),
        ("http://127.0.0.1", "http://0177.0.0.1", true),
        ("http://127.0.0.1", "http://2130706433", true),
        ("http://127.0.0.1", "http://127.1.", true),
        ("http://127.0.0.1", "http://127.0x.0.1", true),
        ("http://127.0.0.1", "http://127.0X.0.1", true),
        ("http://0.0.0.1", "http://0x.0.0.1", true),
        ("http://0.0.0.0", "http://0x", true),
        ("http://[::1]:4291", "http://[::2]:4291", false),
        ("https://[::ffff:192.0.2.1]", "https://192.0.2.1", false),
        ("http://127.0.0.1", "http://127.0.0.2", false),
        ("http://127.0.0.1", "http://127.2", false),
        ("http://127.0.0.1", "http://127.1.example.com", false),
        ("http://127.0.0.1", "http://127.1%20", false),
        ("http://127.0.0.1", "http://127.1%00x", false),
        ("http://127.0.0.1", "http://6425673729", false),
        (
            "https://work.example.com/A",
            "https://work.example.com/a",
            false,
        ),
        (
            "https://work.example.com/a//.",
            "https://work.example.com/a/",
            false,
        ),
        (
            "https://work.example.com/a|b",
            "https://work.example.com/a%7Cb",
            false,
        ),
        (saved, "https://work.example.com/../../", true),
        (saved, "https://work.example.com/\u{301}abc", false),
        (
            "https://work.example.com/\u{301}abc",
            "https://work.example.com/%CC%81abc",
            true,
        ),
    ] {
        for (before, after) in [(a, b), (b, a)] {
            assert_eq!(
                preview(after, before)["config"]["same_endpoint"],
                same,
                "{before} / {after}"
            );
        }
    }
    assert_eq!(fs::read(&f.config).unwrap(), before);
    if let Some(directory) = std::env::var_os("CITO_TEST_SNAPSHOT_DIR") {
        fs::write(
            std::path::Path::new(&directory).join("hub-endpoint-reviews.json"),
            serde_json::to_vec(&reviews).unwrap(),
        )
        .unwrap();
    }
}

#[test]
fn same_endpoint_auth_mode_change_resets_rpc_observation() {
    let host = Fixture::new(json!({}));
    let (peer, remote) = host.hub();
    let url = format!("http://127.0.0.1:{remote}");
    let f = Fixture::new(json!({"hubs":{"work":{"url":url,"authMode":"none"}}}));
    f.daemon(&[]);
    let work = || {
        f.snapshot()["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["name"] == "work")
            .unwrap()
            .clone()
    };
    wait(|| work()["capabilities"]["rpc_status"] == "connected");
    host.stop(peer);
    let save = f.action_ok(json!({"op":"setup_save_hub","edit":true,"original_name":"work","name":"work","url":url,"authMode":"oidc","issuer":"http://127.0.0.1:1","clientId":"client"}));
    assert_eq!(save["committed"], true, "{save}");
    assert_eq!(
        save["warning"],
        "Hub saved, but it could not be reached right now. Cito will retry automatically."
    );
    let replacement = work();
    assert_eq!(replacement["url"], url);
    assert_eq!(replacement["auth_mode"], "oidc");
    assert_eq!(replacement["status"], "auth_required");
    assert_eq!(replacement["capabilities"]["auth_reason"], "oidc_sign_in");
    assert_eq!(replacement["capabilities"]["rpc_status"], "idle");
    assert_eq!(replacement["capabilities"]["sse_live"], false);
}

#[test]
fn legacy_oidc_hub_renames_durably_without_forwarding_its_bearer_to_a_repoint() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    let mut f = Fixture::new(json!({}));
    f.config = f.dir.join("config.json");
    f.env
        .insert("CITO_CONFIG_PATH".into(), f.config.display().to_string());
    let legacy = "a".repeat(33);
    let issuer = renewable_oidc_issuer(&f);
    let remote = f.spawn("python3", &["-u", "-c", r#"
import http.server,json,socketserver,sys
issuer=sys.argv[1]
class Hub(http.server.BaseHTTPRequestHandler):
 def log_message(self,*args): pass
 def reply(self,status,mime,body):
  self.send_response(status); self.send_header('Content-Type',mime); self.send_header('Content-Length',str(len(body))); self.end_headers(); self.wfile.write(body)
 def route(self):
  bearer=self.headers.get('Authorization')
  print(json.dumps(dict(path=self.path,bearer=bearer)),flush=True)
  if self.path.endswith('/health'):
   self.reply(200,'application/json',json.dumps(dict(ok=True,auth_mode='oidc',oidc=dict(issuer=issuer,client_id='client'))).encode())
  elif not bearer:
   self.reply(401,'application/json',b'{"ok":false,"error":{"code":"UNAUTHORIZED"}}')
  elif self.path.endswith('/v1/events'):
   self.reply(200,'text/event-stream',b'data: ready\n\n')
  else:
   self.reply(200,'application/json',b'{"ok":true,"result":{"sub":"shared"}}')
 def do_GET(self): self.route()
 def do_POST(self): self.rfile.read(int(self.headers['Content-Length'])); self.route()
class Server(socketserver.ThreadingTCPServer):
 allow_reuse_address=True
 daemon_threads=True
with Server(('127.0.0.1',0),Hub) as server:
 print(json.dumps('http://127.0.0.1:'+str(server.server_address[1])),flush=True)
 server.serve_forever()
"#, &issuer], &[]);
    wait(|| !f.frames(remote).is_empty());
    let base = f.frames(remote)[0].as_str().unwrap().to_owned();
    let original_url = format!("{base}/original");
    let new_url = format!("{base}/replacement");
    fs::write(&f.config, json!({"default_hub":legacy,"hubs":{&legacy:{"url":original_url,
        "authMode":"oidc","issuer":issuer,"clientId":"client","redirectPort":0,"autoListen":false}}}).to_string()).unwrap();
    let opener = f.dir.join("browser");
    script(&opener, "#!/usr/bin/env python3\nimport sys, urllib.parse as u, urllib.request as r\np=u.parse_qs(u.urlparse(sys.argv[1]).query)\nr.urlopen(p['redirect_uri'][0]+'?'+u.urlencode({'state':p['state'][0], 'code':p['nonce'][0]}), timeout=5).read()\n");
    let start = || f.daemon(&[("CITO_BROWSER_BIN", opener.to_str().unwrap())]);
    let login =
        |hub: &str| f.action_ok(json!({"op":"hub_action","action":"switch_account","hub":hub}));
    let who = || f.action(json!({"op":"whoami"})).1;
    let cache = |name| cito_native::core::login::cache_path(&f.state, name).unwrap();
    let observed = |from, prefix: &str, bearer: &str| {
        let frames = f.frames(remote);
        ["/v1/rpc", "/v1/events"].into_iter().all(|suffix| {
            frames
                .iter()
                .skip(from)
                .any(|row| row["path"] == format!("{prefix}{suffix}") && row["bearer"] == bearer)
        })
    };
    let daemon = start();
    login(&legacy);
    let seeded = read_json(cache(&legacy));
    let bearer = format!("Bearer {}", seeded["id_token"].as_str().unwrap());
    assert_eq!(seeded["hub_endpoint"], original_url);
    wait(|| who()["subject"] == "shared" && observed(0, "/original", &bearer));
    assert_eq!(who()["hub"], legacy);
    f.stop(daemon);

    // Restart on a different spelling so a warm slot cannot hide a cache miss.
    let mut config = read_json(&f.config);
    config["hubs"][&legacy]["url"] = json!(format!("{original_url}/"));
    fs::write(&f.config, config.to_string()).unwrap();
    let from = f.frames(remote).len();
    let daemon = start();
    wait(|| who()["subject"] == "shared" && observed(from, "/original", &bearer));
    f.action_ok(json!({"op":"setup_save_hub","edit":true,"name":legacy}));

    // Search/write permission permits rename(2), but not the directory open
    // needed for fsync. A separate config directory remains writable.
    let mode = fs::metadata(&f.state).unwrap().permissions();
    fs::set_permissions(&f.state, fs::Permissions::from_mode(0o300)).unwrap();
    let renamed =
        f.action(json!({"op":"setup_save_hub","edit":true,"original_name":legacy,"name":"work"}));
    fs::set_permissions(&f.state, mode).unwrap();
    assert_eq!(renamed.1["committed"], true, "{renamed:?}");
    assert!(
        renamed.1["warning"]
            .as_str()
            .is_some_and(|w| w.contains("Cannot sync Hub credential directory")),
        "{renamed:?}"
    );
    assert_eq!(read_json(&f.config)["pending_hub_rename"]["from"], legacy);
    assert!(!cache(&legacy).exists());
    assert_eq!(read_json(cache("work")), seeded);
    f.stop(daemon);
    let from = f.frames(remote).len();
    let daemon = start();
    wait(|| who()["subject"] == "shared" && observed(from, "/original", &bearer));
    assert_eq!(who()["hub"], "work");
    assert!(read_json(&f.config).get("pending_hub_rename").is_none());
    let bad = f.action(json!({"op":"setup_save_hub","name":legacy,"name_explicit":true,"url":new_url,"authMode":"oidc","issuer":issuer,"clientId":"client"}));
    assert_eq!(bad.0, 400, "{bad:?}");
    assert!(
        bad.1["error"]
            .as_str()
            .is_some_and(|e| e.contains("Invalid hub name")),
        "{bad:?}"
    );

    let recovery_lock = cache("work").with_extension("json.lock");
    assert!(
        !recovery_lock.exists(),
        "A fresh cache should not need the exchange lock"
    );
    f.action_ok(
        json!({"op":"setup_save_hub","edit":true,"original_name":"work","name":"work",
        "url":new_url,"authMode":"oidc","issuer":issuer,"clientId":"client","redirectPort":0}),
    );
    f.stop(daemon);
    let _daemon = start();
    // The changed URL must not acquire the cached identity during recovery.
    // Exercise RPC admission while watching both receiver paths for the old bearer.
    // Background recovery takes this lock only after it has failed to reuse
    // a fresh credential. Wait for that path before starting an explicit login.
    wait_for(Duration::from_secs(5), || {
        recovery_lock.exists() && who()["status"] == "auth_required"
    });
    assert_eq!(who()["subject"], Value::Null);
    assert_eq!(read_json(cache("work")), seeded);
    login("work");
    let fresh = read_json(cache("work"));
    assert_eq!(fresh["hub_endpoint"], new_url);
    assert_ne!(fresh["id_token"], seeded["id_token"]);
    let new_bearer = format!("Bearer {}", fresh["id_token"].as_str().unwrap());
    wait(|| who()["subject"] == "shared" && observed(0, "/replacement", &new_bearer));
    assert!(
        f.frames(remote).iter().all(|row| {
            !row["path"]
                .as_str()
                .is_some_and(|path| path.starts_with("/replacement/"))
                || row["bearer"] != bearer
        }),
        "The previous Hub bearer reached the replacement endpoint"
    );
}

#[test]
fn shared_endpoint_oidc_profiles_accept_either_login_order_until_subjects_collide() {
    for [first, second] in [["personal", "work"], ["work", "personal"]] {
        let f = Fixture::new(json!({}));
        let issuer = renewable_oidc_issuer(&f);
        let opener = f.dir.join("browser");
        script(&opener, "#!/usr/bin/env python3\nimport sys, urllib.parse as u, urllib.request as r\np=u.parse_qs(u.urlparse(sys.argv[1]).query)\nr.urlopen(p['redirect_uri'][0]+'?'+u.urlencode({'state':p['state'][0], 'code':p['nonce'][0]}), timeout=5).read()\n");
        f.daemon(&[("CITO_BROWSER_BIN", opener.to_str().unwrap())]);
        for (name, url) in [
            ("personal", "http://127.0.0.1:1/"),
            ("work", "http://127.0.0.1:1"),
        ] {
            f.action_ok(json!({"op":"setup_save_hub","name":name,"name_explicit":true,"url":url,"authMode":"oidc","issuer":issuer,"clientId":name,"redirectPort":0}));
        }
        for name in [first, second] {
            let result = f.action(json!({"op":"hub_action","action":"login","hub":name}));
            let cache = f.state.join(format!("oidc-token-{name}.json"));
            assert!(
                cache.is_file(),
                "{name} never finished authentication: {result:?}"
            );
            let verified = read_json(cache);
            assert_eq!(verified["client_id"], name);
            assert_eq!(
                verified["verified_principal_id"],
                format!("oidc:{issuer}|shared")
            );
            if name == first && first == "personal" {
                let hub = || {
                    f.snapshot()["hubs"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|row| row["name"] == first)
                        .unwrap()
                        .clone()
                };
                wait(|| {
                    hub()["user"] == "alice"
                        && hub()["principal_id"] == verified["verified_principal_id"]
                });
                let epoch = hub()["authority_epoch"].as_u64().unwrap();
                f.action_ok(json!({"op":"hub_action","action":"login","hub":name}));
                wait(|| hub()["user"] == "renamed");
                let renewed = hub();
                assert_eq!(renewed["principal_id"], verified["verified_principal_id"]);
                assert_eq!(renewed["authority_epoch"], epoch);
            }
        }
        let snapshot = f.snapshot();
        let runtime = snapshot["hubs"].as_array().unwrap();
        assert!(runtime.iter().any(|h| h["name"] == first), "{runtime:?}");
        assert!(!runtime.iter().any(|h| h["name"] == second), "{runtime:?}");
        let suppressed = snapshot["settings"]["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["name"] == second)
            .unwrap();
        assert_eq!(
            suppressed["error"],
            format!("INVALID_INPUT: Hub URL is already configured under '{first}'")
        );
    }
}

#[test]
fn background_oidc_recovery_does_not_block_health_or_a_healthy_hub() {
    use std::{
        net::TcpListener,
        time::{Duration, Instant},
    };
    let issuer = TcpListener::bind("127.0.0.1:0").unwrap();
    let issuer_url = format!("http://{}", issuer.local_addr().unwrap());
    let (accepted, ready) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let (finished, done) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        use std::os::fd::AsRawFd;
        let mut fds = [libc::pollfd {
            fd: issuer.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        assert!(
            cito_native::support::poll_until(
                &mut fds,
                Some(Instant::now() + Duration::from_secs(10))
            )
            .unwrap(),
            "No issuer connection"
        );
        let (mut stream, _) = issuer.accept().unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        accepted.send(()).unwrap();
        let _ = released.recv_timeout(Duration::from_secs(5));
        if read_mock_request(&stream).is_ok() {
            let _ = reply_mock_http(&mut stream, "503 Unavailable", "application/json", b"{}");
        }
        let _ = finished.send(());
    });
    let f = Fixture::new(json!({}));
    f.daemon(&[]);
    let saved = f.action(json!({"op":"setup_save_hub","name":"work","url":"http://127.0.0.1:1","authMode":"oidc","issuer":issuer_url,"clientId":"client"}));
    ready.recv_timeout(Duration::from_secs(2)).unwrap();
    let in_flight = done.try_recv().is_err();
    let start = Instant::now();
    let health = http(f.port, "/health", None);
    let latency = start.elapsed();
    let start = Instant::now();
    let snapshot = f.action(json!({"op":"get_snapshot"}));
    let snapshot_latency = start.elapsed();
    let _ = release.send(());
    worker.join().unwrap();
    assert_eq!(saved.0, 200);
    assert!(in_flight, "Probe runs during a blocked OIDC request");
    assert_eq!(health.0, 200);
    assert!(latency < Duration::from_millis(500), "{latency:?}");
    assert_eq!(snapshot.0, 200);
    assert!(
        snapshot_latency < Duration::from_millis(500),
        "{snapshot_latency:?}"
    );
    assert!(snapshot.1["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|h| h["name"] == "local" && h["status"] == "connected"));
}
#[test]
fn gui_purge_removes_credentials_idempotency_hub_history_and_personal_profile_data() {
    // Recursive Activity cleanup is reserved for the dedicated state root.
    let f = Fixture::new_dedicated(json!({"launch_at_login":true,"global_shortcut":"disabled"}));
    let meta = f.provider("delivered");
    f.daemon(&[]);
    let human = f
        .rows("SELECT * FROM local_listeners WHERE harness='human'")
        .remove(0);
    f.tool("cito_listen", json!({"about":"Delete this session"}), meta);
    f.tool(
        "cito_send",
        json!({"to":human["public_id"],"message":"Delete this history"}),
        json!({}),
    );
    assert!(!f.rows("SELECT * FROM local_sent_idempotency").is_empty());
    let updated = f.action(json!({"op":"human_inbox_update","hub":"local","paused":true,"about":"Delete this profile"}));
    assert_eq!(updated.0, 200);
    fs::write(
        f.state.join("oidc-token-work.json"),
        "delete this credential",
    )
    .unwrap();
    fs::create_dir_all(f.state.join("activity/fixture")).unwrap();
    fs::write(f.state.join("activity/fixture/source.json"), "{}").unwrap();
    let purge = json!({"op":"setup_disconnect_all","purge_data":true});
    let update = cito_native::support::FileLock::acquire(&f.state.join("update.lock")).unwrap();
    let denied = f.action(purge.clone());
    assert_ne!(denied.0, 200, "{}", denied.1);
    assert!(denied.1["error"]
        .as_str()
        .unwrap()
        .contains("Update in progress"));
    assert_eq!(read_json(&f.config)["global_shortcut"], "disabled");
    assert!(f.state.join("activity/fixture/source.json").exists());
    assert!(!f.rows("SELECT * FROM local_sent_idempotency").is_empty());
    drop(update);
    let result = f.action(purge);
    assert_eq!(result.0, 200, "{}", result.1);
    let config = read_json(&f.config);
    assert!(config.get("launch_at_login").is_none() && config.get("global_shortcut").is_none());
    assert!(!f.state.join("oidc-token-work.json").exists());
    assert!(!f.state.join("activity").exists());
    for table in [
        "local_signals",
        "local_sent_idempotency",
        "pending_hub_acks",
        "pending_hub_detaches",
        "session_custom_titles",
    ] {
        assert!(
            f.rows(&format!("SELECT * FROM {table}")).is_empty(),
            "{table}"
        );
    }
    let hub = f.db("hub.sqlite");
    assert!(hub
        .query("SELECT * FROM hub_signals", &[])
        .unwrap()
        .is_empty());
    let fresh = f.snapshot();
    assert_eq!(fresh["hubs"][0]["human_paused"], false);
    assert_eq!(fresh["hubs"][0]["human_about"], "Human");
    assert_eq!(fresh["hubs"][0]["human_control_revision"], 1);
}
#[test]
fn local_auto_listen_uses_config_existence_and_survives_first_save() {
    for (saved, expected) in [
        (None, true),
        (Some(json!({})), false),
        (
            Some(json!({"hubs":{"work":{"url":"https://hub.example.com","enabled":false}}})),
            false,
        ),
        (Some(json!({"hubs":{"local":{"url":"local://"}}})), false),
        (
            Some(json!({"hubs":{"local":{"url":"local://","autoListen":false}}})),
            false,
        ),
        (
            Some(json!({"hubs":{"local":{"url":"local://","autoListen":true}}})),
            true,
        ),
    ] {
        let mut f = Fixture::new(saved.clone().unwrap_or_else(|| json!({})));
        if saved.is_none() {
            f.env.remove("CITO_CONFIG_PATH");
            fs::remove_file(&f.config).unwrap();
        }
        let check_slot = || {
            let snapshot = f.snapshot();
            let local = snapshot["hubs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|hub| hub["name"] == "local")
                .unwrap();
            assert_eq!(local["auto_listen"], expected, "{saved:?}");
            assert_eq!(local["capabilities"]["supports_scoped_reply_grant"], true);
        };
        f.daemon(&[]);
        check_slot();
        f.action_ok(json!({"op":"set_host_name","host_name":"Desktop"}));
        let persisted = read_json(&f.config);
        assert_eq!(
            persisted["hubs"]["local"]["autoListen"] == true,
            expected,
            "{persisted}"
        );
        check_slot();
    }
}

#[test]
fn remote_slot_projects_scoped_reply_grant_capability_from_health() {
    let f = Fixture::new(json!({}));
    let (_, hub_port) = f.hub();
    fs::write(
        &f.config,
        json!({"hubs":{"work":{"url":format!("http://127.0.0.1:{hub_port}"),"authMode":"none"}}})
            .to_string(),
    )
    .unwrap();
    f.daemon(&[]);
    wait(|| {
        f.snapshot()["hubs"].as_array().unwrap().iter().any(|hub| {
            hub["name"] == "work" && hub["capabilities"]["supports_scoped_reply_grant"] == true
        })
    });
}

#[test]
fn disconnect_and_stop_sharing_preserve_each_others_authority() {
    let f = Fixture::new(json!({}));
    let meta = f.provider("delivered");
    f.daemon(&[]);
    let port = port();
    let share = json!({"op":"set_host_hub","enabled":true,"port":port,"bind":"127.0.0.1","auth_mode":"none"});
    f.action_ok(share);
    f.tool("cito_listen", json!({"hub":"local","about":"Review"}), meta);
    let bindings =
        || f.rows("SELECT listener_id,status FROM local_listeners WHERE harness='fixture'");
    let active = bindings();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0]["status"], "ACTIVE");
    assert_eq!(
        f.action_ok(json!({"op":"set_host_hub","enabled":false}))["committed"],
        true
    );
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());
    assert_eq!(bindings(), active);
    f.action_ok(json!({"op":"set_host_hub","enabled":true}));
    assert_eq!(http(port, "/health", None).0, 200);
    f.action_ok(json!({"op":"setup_disconnect_all"}));
    assert_eq!(
        bindings(),
        [json!({"listener_id":active[0]["listener_id"],"status":"UNLISTENED"})]
    );
    assert_eq!(read_json(&f.config)["host_hub"]["enabled"], true);
    assert_eq!(http(port, "/health", None).0, 200);
}

#[test]
fn cli_partial_purge_reports_committed_reset_online_and_offline() {
    for live in [false, true] {
        let f = Fixture::new(json!({"global_shortcut":"disabled"}));
        let daemon = live.then(|| f.daemon(&[]));
        let blocked = f.state.join("oidc-token-blocked.json");
        fs::create_dir(&blocked).unwrap();
        let (ok, out, err) = f.command(
            NATIVE,
            &["setup", "--disconnect-all", "--purge-data", "--json"],
            "",
        );
        assert!(!ok, "{out} {err}");
        let receipt: Value =
            serde_json::from_str(&out).unwrap_or_else(|e| panic!("live={live}: {e}: {out} {err}"));
        assert_eq!(receipt["ok"], false, "{receipt}");
        assert_eq!(receipt["committed"], true, "{receipt}");
        let error = receipt["error"].as_str().unwrap();
        assert!(
            error.contains("local data purge failed") && error.contains("oidc-token-blocked.json"),
            "{receipt}"
        );
        assert!(blocked.is_dir());
        assert_ne!(read_json(&f.config)["global_shortcut"], "disabled");
        if let Some(daemon) = daemon {
            assert_eq!(http(f.port, "/health", None).1["pid"], f.pid(daemon));
        } else {
            assert!(std::net::TcpStream::connect(("127.0.0.1", f.port)).is_err());
        }
    }
}

#[test]
fn cli_purge_config_write_failure_preserves_data_and_reports_the_live_detach_prefix() {
    for live in [false, true] {
        let mut f = Fixture::new(json!({"global_shortcut":"disabled"}));
        // A valid basename and .lock fit NAME_MAX; the atomic-write temp suffix does not.
        let path = f.dir.join("c".repeat(250));
        fs::rename(&f.config, &path).unwrap();
        f.config = path;
        f.env
            .insert("CITO_CONFIG_PATH".into(), f.config.to_str().unwrap().into());
        let _daemon = live.then(|| f.daemon(&[]));
        if live {
            f.action_ok(json!({"op":"set_human_device","hub":"local","attach":true}));
            assert!(f
                .rows("SELECT status FROM local_listeners WHERE harness='human'")
                .iter()
                .any(|row| row["status"] == "ACTIVE"));
        }
        let token = f.state.join("oidc-token-keep.json");
        fs::write(&token, "keep").unwrap();
        let (ok, out, err) = f.command(
            NATIVE,
            &["setup", "--disconnect-all", "--purge-data", "--json"],
            "",
        );
        assert!(!ok, "live={live}: {out} {err}");
        if live {
            let receipt: Value = serde_json::from_str(&out).unwrap();
            assert_eq!(receipt["committed"], true, "{receipt}");
            assert_eq!(receipt["ok"], false, "{receipt}");
            assert!(f
                .rows("SELECT status FROM local_listeners WHERE harness='human'")
                .iter()
                .any(|row| row["status"] == "UNLISTENED"));
        } else {
            assert!(out.is_empty(), "{out}");
        }
        assert!(err.contains("File name too long"), "{err}");
        let mut lock = f.config.as_os_str().to_owned();
        lock.push(".lock");
        assert!(std::path::Path::new(&lock).is_file());
        assert_eq!(read_json(&f.config)["global_shortcut"], "disabled");
        assert_eq!(fs::read_to_string(token).unwrap(), "keep");
    }
}

#[test]
fn live_purge_replaces_corrupt_sqlite_and_closes_shared_hub() {
    let f = Fixture::new(json!({}));
    f.provider("delivered");
    fs::write(f.home.join(".claude.json"), "{broken").unwrap();
    let daemon = f.daemon(&[]);
    let port = port();
    f.action_ok(json!({"op":"set_host_hub","enabled":true,"port":port,"bind":"127.0.0.1","auth_mode":"none"}));
    assert_eq!(http(port, "/health", None).0, 200);
    let old_instance = f.rows("SELECT id FROM local_instance");
    for (name, table) in [
        ("state.sqlite", "local_listeners"),
        ("hub.sqlite", "hub_kv"),
    ] {
        // Missing tables break operations on cached handles. Damaged file headers
        // independently prevent recovery by simply reopening those same databases.
        use std::os::unix::fs::FileExt;
        let db = f.db(name);
        db.execute(
            &format!("DROP TABLE {table}; PRAGMA wal_checkpoint(TRUNCATE)"),
            &[],
        )
        .unwrap();
        drop(db);
        let path = f.state.join(name);
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .write_all_at(b"broken SQLite DB", 0)
            .unwrap();
        assert!(cito_native::database::Database::open(&path).is_err());
    }
    fs::write(f.state.join("oidc-token-work.json"), "remove").unwrap();
    let receipt = f.action_ok(json!({"op":"setup_disconnect_all","purge_data":true}));
    assert_eq!(receipt["committed"], true, "{receipt}");
    assert!(
        receipt["warning"]
            .as_str()
            .is_some_and(|s| s.contains("detach")),
        "{receipt}"
    );
    assert!(!f.state.join("oidc-token-work.json").exists());
    assert!(
        receipt["warning"].as_str().unwrap().contains("claude"),
        "{receipt}"
    );
    assert!(f.state.join("plugins/fixture/disconnected").is_file());
    assert_eq!(fs::read(f.home.join(".claude.json")).unwrap(), b"{broken");
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());
    assert_ne!(f.rows("SELECT id FROM local_instance"), old_instance);
    assert_eq!(
        f.rows("SELECT pid FROM daemon_owner")[0]["pid"],
        f.pid(daemon)
    );
    assert_eq!(f.snapshot()["hubs"][0]["status"], "connected");
}

#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[ignore = "requires the v0.24.0 release tag in the local git history"]
fn release_v024_persisted_history_survives_daemon_upgrade() {
    let f = Fixture::new(json!({}));
    let meta = f.provider("delivered");
    use std::os::unix::fs::PermissionsExt;
    let release = f.dir.join("cito-v024");
    let artifact = f
        .command_builder(
            "git",
            &[
                "-C",
                root().to_str().unwrap(),
                "show",
                "v0.24.0:bin/cito-native-darwin-arm64",
            ],
        )
        .output()
        .unwrap();
    assert!(
        artifact.status.success(),
        "Missing v0.24.0 release artifact"
    );
    fs::write(&release, artifact.stdout).unwrap();
    fs::set_permissions(&release, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        f.command(
            "codesign",
            &["--verify", "--strict", release.to_str().unwrap()],
            ""
        )
        .0
    );
    let producer = f.spawn(release.to_str().unwrap(), &["daemon"], &[]);
    wait(|| !f.exited(producer) && std::net::TcpStream::connect(("127.0.0.1", f.port)).is_ok());
    assert_eq!(http(f.port, "/health", None).1["version"], "0.24.0");
    // Seed through the released daemon's loopback API. The current Fixture
    // client and UI attach action require a newer daemon protocol.
    let release_tool = |name, arguments| {
        let (status, reply) = http(
            f.port,
            "/mcp",
            Some(&json!({
                "jsonrpc":"2.0", "id":1, "method":"tools/call",
                "params":{"name":name,"arguments":arguments,"_meta":meta},
            })),
        );
        assert_eq!(status, 200, "{reply}");
        assert!(reply.get("error").is_none(), "{reply}");
        assert_ne!(reply["result"]["isError"], true, "{reply}");
    };
    release_tool(
        "cito_listen",
        json!({"about":"Native receiver","scope":"workspace"}),
    );
    let (status, target) = http(
        f.port,
        "/ui",
        Some(&json!({"op":"cli_human_device","attach":true})),
    );
    assert_eq!(status, 200, "{target}");
    assert!(target["listener_id"].is_string(), "{target}");
    release_tool(
        "cito_send",
        json!({"to":target["listener_id"],"message":"Release history"}),
    );
    wait(|| {
        !f.rows("SELECT * FROM local_signals WHERE message='Release history'")
            .is_empty()
    });
    f.stop(producer);
    let schema_version = || f.rows("PRAGMA user_version")[0]["user_version"].clone();
    assert_eq!(schema_version(), 7, "stopped release seed database");
    let snapshot = || {
        (f.rows("SELECT id FROM local_instance"),f.rows("SELECT hub,listener_id,principal_id,hub_url FROM local_listeners ORDER BY listener_id"), f.rows("SELECT hub,signal_id,seq,binding_generation,hub_url,principal_id,message FROM local_signals ORDER BY seq"))
    };
    // Partial v7 layouts and NULL origin history must not be promoted to a current binding.
    f.db("state.sqlite")
        .execute(
            "UPDATE local_signals SET hub_url=NULL; DROP INDEX signals_activity_page",
            &[],
        )
        .unwrap();
    let token = f.state.join("oidc-token-archive.json");
    fs::write(&token, b"{\"refresh_token\":\"example\"}").unwrap();
    let before = snapshot();
    assert!(before
        .2
        .iter()
        .any(|row| row["message"] == "Release history"));
    f.daemon(&[]);
    assert_eq!(schema_version(), 8, "upgraded database");
    assert_eq!(snapshot(), before);
    assert_eq!(fs::read(token).unwrap(), b"{\"refresh_token\":\"example\"}");
    assert_eq!(
        f.rows("SELECT name FROM sqlite_schema WHERE name='signals_activity_page'")
            .len(),
        1
    );
}

#[test]
fn u8_token_auth_generates_and_persists_token_while_sharing_is_off() {
    let f = Fixture::new(json!({}));
    f.daemon(&[("CITO_TAILSCALE_HOST", "mac-studio.tailnet.ts.net.")]);
    f.action_ok(json!({"op":"set_host_hub","enabled":false,"auth_mode":"token"}));
    let host = f.snapshot()["settings"]["host_hub"].clone();
    assert_eq!(host["enabled"], false);
    assert_eq!(host["running"], false);
    assert_eq!(host["token"].as_str().unwrap().len(), 64);
    assert_eq!(
        host["endpoint_url"],
        "http://mac-studio.tailnet.ts.net:4291"
    );
    assert!(host["invite_command"]
        .as_str()
        .unwrap()
        .contains("--url http://mac-studio.tailnet.ts.net:4291"));
    assert!(host["invite_command"]
        .as_str()
        .unwrap()
        .contains("--hub mac-studio "));
    assert_eq!(host["tailscale_url"], host["endpoint_url"]);
    assert!(host["lan_url"].as_str().unwrap().starts_with("http://"));
    assert_eq!(host["tailscale_invite_command"], host["invite_command"]);
    let saved: Value = read_json(&f.config);
    assert_eq!(saved["host_hub"]["token"], host["token"]);
    f.action_ok(json!({"op":"set_host_hub","enabled":false,"auth_mode":"token"}));
    assert_eq!(f.snapshot()["settings"]["host_hub"]["token"], host["token"]);
    // An explicit listener interface must not advertise an unrelated Tailscale address.
    for bind in ["127.0.0.1", "192.0.2.10", "::1"] {
        f.action_ok(json!({"op":"set_host_hub","enabled":false,"bind":bind}));
        let host = f.snapshot()["settings"]["host_hub"].clone();
        let authority = if bind.contains(':') {
            format!("[{bind}]")
        } else {
            bind.into()
        };
        assert_eq!(host["endpoint_url"], format!("http://{authority}:4291"));
        assert_eq!(host["lan_url"], host["endpoint_url"]);
        assert!(host["tailscale_url"].is_null());
        assert!(host["tailscale_invite_command"].is_null());
    }
}

#[test]
fn lifecycle_sign_in_enables_disabled_hub_before_bounded_discovery_failure() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = stop.clone();
    let server = std::thread::spawn(move || {
        while !flag.load(std::sync::atomic::Ordering::SeqCst) {
            if let Ok((mut stream, _)) = listener.accept() {
                if read_mock_request(&stream).is_ok() {
                    let _ = reply_mock_http(&mut stream, "200 OK", "application/json", b"{}");
                }
            } else {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
    });
    let f = Fixture::new(
        json!({"hubs":{"local":{"url":"local://"},"work":{"url":format!("http://127.0.0.1:{port}"),"enabled":false,"authMode":"oidc","issuer":format!("http://127.0.0.1:{port}"),"clientId":"client"}},"default_hub":"local"}),
    );
    f.daemon(&[]);
    let result = f.action(json!({"op":"hub_action","action":"login","hub":"work"}));
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    server.join().unwrap();
    assert_eq!(result.0, 400, "{result:?}");
    let raw: Value = read_json(&f.config);
    assert_eq!(raw["hubs"]["work"]["enabled"], true);
    assert!(
        !f.home.join("mock-calls").exists(),
        "discovery failure must never open a browser"
    );
}
#[test]
fn lifecycle_hub_edit_keeps_disabled_state_default_and_host_error_rollback() {
    let f = Fixture::new(
        json!({"hubs":{"local":{"url":"local://"},"work":{"url":"http://127.0.0.1:1","authMode":"token","token":"saved","enabled":false,"clientSecret":"retained"}},"default_hub":"local"}),
    );
    f.recording_daemon();
    let before = fs::read(&f.config).unwrap();
    let mut edit = json!({"op":"setup_save_hub","edit":true,"original_name":"work","name":"renamed","url":"http://127.0.0.1:2","auth_mode":"token","token":"","clientSecret":""});
    let (status, result) = f.action(edit.clone());
    assert_eq!(status, 400, "{result}");
    assert!(result["error"]
        .as_str()
        .unwrap()
        .contains("token is required"));
    assert_eq!(fs::read(&f.config).unwrap(), before);
    edit["token"] = json!("replacement");
    f.action_ok(edit);
    let raw: Value = read_json(&f.config);
    assert_eq!(raw["default_hub"], "local");
    assert!(raw["hubs"].get("work").is_none());
    let renamed = &raw["hubs"]["renamed"];
    assert_eq!(renamed["url"], "http://127.0.0.1:2");
    assert!(
        renamed["token"] == "replacement",
        "The repoint must save the replacement token"
    );
    for key in ["clientSecret", "client_secret", "oidcClientSecret"] {
        assert!(
            renamed.get(key).is_none(),
            "The old endpoint's secret must not survive under {key}"
        );
    }
    assert_eq!(raw["hubs"]["renamed"]["enabled"], false);
    let snapshot = f.snapshot();
    assert!(!snapshot["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|h| h["name"] == "renamed"));
    let h = snapshot["settings"]["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["name"] == "renamed")
        .unwrap();
    assert_eq!(h["status"], "disabled");
    assert_eq!(h["connected"], false);
    f.action_ok(
        json!({"op":"set_host_hub","enabled":true,"port":0,"bind":"127.0.0.1","auth_mode":"none"}),
    );
    let running = f.snapshot()["settings"]["host_hub"].clone();
    let blocked = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = blocked.local_addr().unwrap().port();
    assert_eq!(
        f.action(
            json!({"op":"set_host_hub","enabled":true,"port":port,"request_id":"occupied-port"})
        )
        .0,
        400
    );
    let failed = f.snapshot()["settings"]["host_hub"].clone();
    assert_eq!(failed["port"], running["port"]);
    assert!(failed["error"].is_string());
    assert_eq!(failed["running"], true);
    let receipt = || {
        ui_frames(&f)
            .into_iter()
            .find(|frame| frame["request_id"] == "occupied-port" && frame["op"] == "settings")
    };
    wait(|| receipt().is_some());
    let receipt = receipt().unwrap();
    assert_eq!(receipt["operation"], "set_host_hub");
    assert_eq!(receipt["target"], json!({"hub":"local","port":port}));
    assert_eq!(receipt["ok"], false);
    assert_eq!(receipt["committed"], false);
    assert!(receipt["warning"].is_null());
    let host = &receipt["settings"]["host_hub"];
    assert!(host["error"].is_null());
    assert!(host["action_error"].is_string());
    assert_eq!(receipt["error"], host["action_error"]);
    for field in [
        "running",
        "port",
        "endpoint_url",
        "mcp_url",
        "lan_mcp_url",
        "tailscale_mcp_url",
        "invite_command",
    ] {
        assert_eq!(host[field], running[field], "{field}");
    }
    f.action_ok(json!({"op":"set_host_hub","enabled":true,"port":0,"auth_mode":"token"}));
    let success = f.snapshot()["settings"]["host_hub"].clone();
    assert!(success["error"].is_null());
    assert_eq!(success["auth_mode"], "token");
}
#[test]
fn live_user_reload_and_auth_mode_canonicalization_survive_restart() {
    let mut f =
        Fixture::new(json!({"user":"alice","hubs":{"local":{"url":"local://","authMode":"NONE"}}}));
    f.env.remove("CITO_USER");
    let daemon = f.daemon(&[]);
    let a = enroll(&f, human());
    assert!(a["listener_id"].as_str().unwrap().starts_with("alice-"));
    let mut config: Value = read_json(&f.config);
    config["user"] = json!("bob");
    fs::write(&f.config, config.to_string()).unwrap();
    let b = enroll(&f, human());
    assert!(
        b["listener_id"].as_str().unwrap().starts_with("bob-"),
        "{b}"
    );
    f.stop(daemon);
    f.daemon(&[]);
    assert!(enroll(&f, human())["listener_id"]
        .as_str()
        .unwrap()
        .starts_with("bob-"));
    // Disabled slots lose their in-memory predecessor, but retained bindings still
    // belong to the original principal and URL across edits and restarts.
    f.action_ok(
        json!({"op":"unlisten_session","hub":"local","harness":"human","session_id":"default"}),
    );
    config["hubs"]["local"]["enabled"] = json!(false);
    fs::write(&f.config, config.to_string()).unwrap();
    f.action(json!({"op":"get_snapshot"}));
    config["user"] = json!("carol");
    config["hubs"]["local"]["enabled"] = json!(true);
    fs::write(&f.config, config.to_string()).unwrap();
    assert!(enroll(&f, human())["listener_id"]
        .as_str()
        .unwrap()
        .starts_with("carol-"));
    assert!(f
        .rows("SELECT status FROM local_listeners WHERE principal_id=\'none#bob\'")
        .iter()
        .all(|r| r["status"] == "FENCED_INACTIVE"));
    config["hubs"]["local"]["enabled"] = json!(false);
    fs::write(&f.config, config.to_string()).unwrap();
    f.action(json!({"op":"get_snapshot"}));
    // Use a valid remote endpoint so reload reaches the binding fence.
    config["hubs"]["local"]["url"] = json!(format!("http://127.0.0.1:{}", port()));
    config["hubs"]["local"]["enabled"] = json!(true);
    fs::write(&f.config, config.to_string()).unwrap();
    f.action(json!({"op":"get_snapshot"}));
    let rows =
        f.rows("SELECT status,hub_url FROM local_listeners WHERE principal_id=\'none#carol\'");
    assert!(!rows.is_empty());
    assert!(rows
        .iter()
        .all(|r| r["status"] == "FENCED_INACTIVE" && r["hub_url"] == "local://"));
}
#[test]
fn hub_saves_reject_invalid_bodies_but_commit_when_unreachable() {
    let f = Fixture::new(json!({}));
    f.daemon(&[]);
    let server = f.spawn(
        "python3",
        &[
            "-u",
            "-c",
            r#"import http.server, json, socketserver
class Hub(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def do_GET(self):
        if not self.path.endswith('/health'):
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header('Content-Length', '4')
        self.end_headers()
        self.wfile.write(b'oops' if self.path.startswith('/malformed/') else b'no')
        if self.path.startswith('/stall/'):
            self.connection.recv(1)  # Keep the partial body open until the client's deadline.
# Bind loopback without HTTPServer's reverse DNS lookup.
server = socketserver.ThreadingTCPServer(('127.0.0.1', 0), Hub)
print(json.dumps(server.server_address[1]), flush=True)
server.serve_forever()
"#,
        ],
        &[],
    );
    wait(|| !f.frames(server).is_empty());
    let listening = f.frames(server)[0].as_u64().unwrap() as u16;
    let refused = port();
    for case in ["truncated", "malformed", "stall", "refused"] {
        let reject = matches!(case, "truncated" | "malformed");
        let port = if case == "refused" {
            refused
        } else {
            listening
        };
        for surface in ["cli", "settings", "invite"] {
            let name = format!("{surface}-{case}");
            let url = format!("http://127.0.0.1:{port}/{case}/{surface}");
            let before = fs::read(&f.config).unwrap();
            let receipt = if surface == "cli" {
                let (ok, out, err) = f.command(
                    NATIVE,
                    &[
                        "setup",
                        "--hub",
                        &name,
                        "--url",
                        &url,
                        "--json",
                        "--no-login-item",
                    ],
                    "",
                );
                assert_eq!(ok, !reject, "{name}: {out} {err}");
                if reject {
                    json!({"error":err})
                } else {
                    serde_json::from_str(&out).unwrap()
                }
            } else {
                let action = if surface == "settings" {
                    json!({"op":"setup_save_hub","name":name,"name_explicit":true,"url":url})
                } else {
                    json!({"op":"paste_hub_invite","invite":json!({"name":name,"url":url}).to_string()})
                };
                let (status, receipt) = f.action(action);
                assert_eq!(status, if reject { 400 } else { 200 }, "{name}: {receipt}");
                receipt
            };
            if reject {
                assert!(
                    receipt["error"]
                        .as_str()
                        .unwrap()
                        .contains("this URL is not a Cito Hub"),
                    "{name}: {receipt}"
                );
                assert_eq!(fs::read(&f.config).unwrap(), before, "{name}");
            } else {
                assert_eq!(receipt["committed"], true, "{name}: {receipt}");
                assert_eq!(receipt["warning"], "Hub saved, but it could not be reached right now. Cito will retry automatically.", "{name}");
                let saved = read_json(&f.config);
                assert_eq!(saved["hubs"][&name]["url"], url, "{saved}");
                assert_eq!(saved["hubs"][&name]["authMode"], "none");
            }
        }
    }
}

fn assert_public_hub_landing(port: u16, name: Option<&str>) {
    let (status, health) = http(port, "/health", None);
    assert_eq!(status, 200, "{health}");
    assert_eq!(health.get("name"), name.map(|name| json!(name)).as_ref());
    let root = ureq::get(&format!("http://127.0.0.1:{port}/"))
        .call()
        .unwrap();
    assert_eq!(
        root.header("Content-Type"),
        Some("text/html; charset=utf-8")
    );
    let landing = root.into_string().unwrap();
    // The intro immediately follows the heading when unnamed: no hostname from the machine.
    let name = name.map_or_else(String::new, |name| {
        format!("<p><strong>{name}</strong></p>")
    });
    assert!(landing.contains(&format!("<h1>Cito Hub</h1>{name}\n<p>This Hub is running.")));
    for copy in [
        "Cito → Settings → Hubs &amp; Network",
        "Join from Clipboard",
        "Add Hub",
    ] {
        assert!(landing.contains(copy), "missing {copy}");
    }
}

#[test]
fn standalone_hub_advertises_only_an_explicit_name_in_no_auth_mode() {
    let f = Fixture::new(json!({}));
    let (unnamed, port) = f.hub();
    assert_public_hub_landing(port, None);
    f.stop(unnamed);

    f.spawn(
        NATIVE,
        &[
            "hub",
            "--bind",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--data-dir",
            f.state.join("hub").to_str().unwrap(),
            "--auth",
            "none",
            "--name",
            " __Work / Internal-- ",
        ],
        &[],
    );
    wait(|| std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());
    assert_public_hub_landing(port, Some("Work-Internal"));
}

#[test]
fn standalone_hub_reserves_the_directory_and_socket_before_opening_sqlite() {
    use cito_native::support::FileLock;
    use std::net::TcpListener;

    let f = Fixture::new(json!({}));
    let data = f.state.join("hub");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let args = [
        "hub",
        "--data-dir",
        data.to_str().unwrap(),
        "--bind",
        "127.0.0.1",
        "--port",
        &port.to_string(),
        "--auth",
        "none",
    ];
    let lock = FileLock::acquire(&data.join("hub.lock")).unwrap();
    let (ok, out, err) = f.command(NATIVE, &args, "");
    assert!(
        !ok && err.contains("Hub data directory is already in use"),
        "{out} {err}"
    );
    assert!(!data.join("hub.sqlite").exists());
    drop(lock);
    let (ok, out, err) = f.command(NATIVE, &args, "");
    assert!(!ok && err.contains("Cannot bind"), "{out} {err}");
    assert!(!data.join("hub.sqlite").exists());
    drop(listener);
    let hub = f.hub_on(port);
    let (ok, out, err) = f.command(NATIVE, &args, "");
    assert!(
        !ok && err.contains("Hub data directory is already in use"),
        "{out} {err}"
    );
    assert_eq!(http(port, "/health", None).0, 200);
    f.stop(hub);
    assert!(FileLock::try_acquire_exclusive(&data.join("hub.lock"))
        .unwrap()
        .is_some());
}

#[test]
fn ui_invites_and_config_mutations_validate_before_persistent_effects() {
    let f = Fixture::new(json!({}));
    f.daemon(&[]);
    let before = fs::read(&f.config).unwrap();
    for invite in ["[]", "42", "true", "\"invite\"", "null"] {
        let (s, v) = f.action(json!({"op":"paste_hub_invite","invite":invite}));
        assert_eq!(s, 400);
        assert_eq!(v["error"], "INVALID_INPUT: Invalid hub invite");
        assert_eq!(fs::read(&f.config).unwrap(), before);
    }
    let work = json!({"name":"work","url":format!("http://127.0.0.1:{}",port()),"authMode":"none"});
    f.action_ok(json!({"op":"paste_hub_invite","invite":work.to_string()}));
    f.action_ok(json!({"op":"set_auto_listen","hub":"local","enabled":false}));
    f.action_ok(json!({"op":"setup_save_hub","name":"other","name_explicit":true,"url":"local://","auth_mode":"oidc"}));
    let config: Value = read_json(&f.config);
    assert_eq!(config["hubs"]["local"]["autoListen"], false);
    assert_eq!(config["hubs"]["local"]["authMode"], "none");
    assert!(config["hubs"].get("other").is_none());
    for (name,invite) in [
        ("remote",format!("http://127.0.0.1:{}",port())),
        ("joined",format!("cito setup --hub joined --url http://127.0.0.1:{} --auth token --token fixture-token --default",port())),
        ("json",json!({"name":"json","url":format!("http://127.0.0.1:{}",port()),"auth_mode":"none"}).to_string()),
        ("equals",format!("cito setup --hub=equals --url=http://127.0.0.1:{} --default",port())),
    ] {
        let (ok,out,err)=f.command(NATIVE,&["setup","--invite",&invite,"--json"],""); assert!(ok,"{out} {err}");
        let config:Value=read_json(&f.config);
        assert!(config["hubs"][name].is_object()); assert_eq!(config["default_hub"],name);
    }
    let joined = || {
        f.snapshot()["settings"]["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["name"] == "json")
            .unwrap()
            .clone()
    };
    assert_eq!(joined()["connected"], false);
    let remote = Fixture::new(json!({}));
    let (_, remote_port) = remote.hub();
    f.action_ok(json!({"op":"setup_save_hub","edit":true,"original_name":"json","name":"json","url":format!("http://127.0.0.1:{remote_port}"),"auth_mode":"none"}));
    wait(|| joined()["connected"] == true);
    let recovered = joined();
    assert_eq!(recovered["connected"], true);
    assert!(recovered["error"].is_null());

    f.action_ok(
        json!({"op":"set_host_hub","enabled":true,"port":0,"bind":"127.0.0.1","auth_mode":"token"}),
    );
    let snapshot = f.snapshot();
    let hosted = &snapshot["settings"]["host_hub"];
    let token = hosted["token"].as_str().unwrap();
    assert!(!token.is_empty());
    let (ok, out, err) = f.command(
        NATIVE,
        &["setup", "--print-invite", "--hub", "local", "--json"],
        "",
    );
    assert!(
        !out.contains(token) && !err.contains(token),
        "invite leaked the token"
    );
    assert!(ok, "{out} {err}");
    let printed: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(printed["includes_token"], false);
    assert!(printed.get("invite_command").is_none());
    assert!(printed["notice"].as_str().unwrap().contains("Redacted"));
    let template: Value = serde_json::from_str(printed["invite"].as_str().unwrap()).unwrap();
    assert_eq!(
        template,
        json!({"url":hosted["endpoint_url"], "auth_mode":"token"})
    );

    let (ok, out, _) = f.command(
        NATIVE,
        &[
            "setup",
            "--print-invite",
            "--hub",
            "local",
            "--include-token",
            "--json",
        ],
        "",
    );
    assert!(ok);
    let printed: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(printed["includes_token"], true);
    assert!(printed.get("trust").is_none());
    // The canonical CLI export shares the connection arguments, not the
    // Settings command's local naming and default-selection policy.
    let hosted_command = hosted["invite_command"].as_str().unwrap();
    let (_, connection) = hosted_command.split_once(" --url ").unwrap();
    let connection = connection.strip_suffix(" --default").unwrap();
    assert!(connection.ends_with(&format!(" --token {token}")));
    assert_eq!(printed["invite"], format!("cito setup --url {connection}"));
    let (ok, _, err) = f.command(
        NATIVE,
        &[
            "setup",
            "--invite",
            hosted["endpoint_url"].as_str().unwrap(),
        ],
        "",
    );
    assert!(!ok);
    assert!(
        err.contains("This invite code belongs to this host's own shared Hub"),
        "{err}"
    );
    let port = hosted["port"].as_u64().unwrap();
    let committed = fs::read(&f.config).unwrap();
    let endpoint = hosted["endpoint_url"].as_str().unwrap();
    let (ok, _, err) = f.command(
        NATIVE,
        &[
            "setup", "--hub", "mirror", "--url", endpoint, "--auth", "none", "--json",
        ],
        "",
    );
    assert!(!ok && err.contains("own shared Hub"), "{err}");
    let (status, error) =
        f.action(json!({"op":"setup_save_hub","name":"mirror","url":endpoint,"auth_mode":"none"}));
    assert_eq!(status, 400);
    assert!(error["error"].as_str().unwrap().contains("own shared Hub"));
    assert_eq!(fs::read(&f.config).unwrap(), committed);
    for host in ["127.0.0.1", "localhost"] {
        let invite =
            json!({"name":"self-invite","url":format!("http://{host}:{port}"),"auth_mode":"none"});
        let (status, error) =
            f.action(json!({"op":"paste_hub_invite","invite":invite.to_string()}));
        assert_eq!(status, 400, "{host}: {error}");
        assert_eq!(error["error"], "INVALID_INPUT: This invite code belongs to this host's own shared Hub (already active as 'local'). Use it in Cito on another host to connect.");
        assert_eq!(fs::read(&f.config).unwrap(), committed);
        let (ok, out, err) = f.command(
            NATIVE,
            &["setup", "--invite", &invite.to_string(), "--json"],
            "",
        );
        assert!(!ok, "{host}: {out}");
        assert!(
            err.contains("This invite code belongs to this host's own shared Hub")
                && !err.contains("INVALID_INPUT:"),
            "{host}: {err}"
        );
        assert_eq!(fs::read(&f.config).unwrap(), committed);
    }
    assert_public_hub_landing(u16::try_from(port).unwrap(), None);
    // Other addresses on the same port do not reach the IPv4 loopback listener.
    for (name, host) in [("ipv6", "[::1]"), ("other-interface", "127.0.0.2")] {
        f.action_ok(json!({"op":"setup_save_hub","name":name,"url":format!("http://{host}:{port}"),"auth_mode":"none"}));
    }
    // The same host on another port remains a valid remote Hub.
    let different = loop {
        let candidate = super::port();
        if u64::from(candidate) != port {
            break candidate;
        }
    };
    let invite = json!({"name":"different-port","url":format!("http://127.0.0.1:{different}"),"auth_mode":"none"});
    f.action_ok(json!({"op":"paste_hub_invite","invite":invite.to_string()}));
    let url = &invite["url"];
    f.action_ok(
        json!({"op":"setup_save_hub","name":"alias","name_explicit":true,"url":url,"authMode":"none","enabled":false}),
    );
    let committed = fs::read(&f.config).unwrap();
    for action in [
        json!({"op":"hub_action","hub":"alias","action":"reconnect"}),
        json!({"op":"hub_action","hub":"alias","action":"login"}),
        json!({"op":"setup_toggle_hub","hub":"alias","enabled":true}),
        json!({"op":"setup_save_hub","name":"alias","name_explicit":true,"url":url,"authMode":"none","enabled":true}),
    ] {
        let expected = if action["action"] == "login" {
            "INVALID_INPUT: Hub does not use OIDC sign-in"
        } else {
            "INVALID_INPUT: Hub URL is already configured under 'different-port'"
        };
        let (status, result) = f.action(action);
        assert_eq!(status, 400, "{result}");
        assert_eq!(result["error"], expected);
        assert_eq!(fs::read(&f.config).unwrap(), committed);
    }
    let (ok, _, err) = f.command(NATIVE, &["setup", "--enable-hub", "alias"], "");
    assert!(
        !ok && err.contains("already configured under 'different-port'"),
        "{err}"
    );
    let (status, result) = f.action(json!({"op":"set_host_hub","port":different}));
    assert_eq!(status, 400, "{result}");
    assert!(
        result["error"].as_str().unwrap().contains("own shared Hub"),
        "{result}"
    );
    assert_eq!(fs::read(&f.config).unwrap(), committed);
    assert_eq!(f.snapshot()["settings"]["host_hub"]["port"], port);
}

#[test]
fn setup_apply_refreshes_manifest_reload_commands_in_available_sessions() {
    let f = Fixture::new(json!({}));
    f.provider("delivered");
    let plugin = f.state.join("plugins/fixture");
    let file = plugin.join("plugin.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let set_command = |manifest: &mut Value, command: &str| {
        manifest["reloadCommand"] = json!(command);
        fs::write(&file, manifest.to_string()).unwrap();
    };
    set_command(&mut manifest, "/refresh");
    let options = plugin.join("options.json");
    let mut discovery: Value = serde_json::from_slice(&fs::read(&options).unwrap()).unwrap();
    discovery["sessions"] =
        json!([{"harness":"fixture","session_id":"reload","cwd":"/repo","needs_reload":true}]);
    fs::write(&options, discovery.to_string()).unwrap();
    f.daemon(&[]);
    let check = |command| {
        wait(|| {
            let snapshot = f.snapshot();
            ["harnesses", "available"].iter().all(|key| {
                snapshot[key]
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(|row| row["reload_command"] == command))
            })
        })
    };
    check("/refresh");
    let app = || {
        f.snapshot()["settings"]["apps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|app| app["id"] == "fixture")
            .unwrap()
            .clone()
    };
    assert_eq!(app()["needs_reload"], true);
    set_command(&mut manifest, "/restart");
    f.action_ok(json!({"op":"setup_apply","harness":"fixture"}));
    check("/restart");
    assert_eq!(app()["status"], "ready");
    assert_eq!(app()["needs_reload"], true);
    discovery["sessions"][0]["needs_reload"] = json!(false);
    fs::write(options, discovery.to_string()).unwrap();
    wait(|| app()["needs_reload"] == false);
    let ready = app();
    assert_eq!(ready["status"], "ready");
    assert_eq!(ready["detail"], "Connected");
}

#[test]
fn cli_plugin_enable_refreshes_a_running_daemons_cached_inspection() {
    let f = Fixture::new(json!({}));
    f.daemon(&[]);
    let configured = || {
        f.snapshot()["settings"]["apps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == "pi")
            .unwrap()["configured"]
            .clone()
    };
    assert_eq!(configured(), false);
    let (ok, out, err) = f.command(NATIVE, &["setup", "--enable", "pi", "--json"], "");
    assert!(ok, "{out} {err}");
    assert_eq!(configured(), true);
}

#[test]
fn r1_background_hub_recovery_clears_transient_errors_but_preserves_validation_errors() {
    let host = Fixture::new(json!({}));
    let (server, port) = host.hub();
    let f = Fixture::new(
        json!({"hubs":{"shared":{"url":format!("http://127.0.0.1:{port}")}},"defaultHub":"shared"}),
    );
    f.recording_daemon();
    let connected = |rows: &Value| {
        rows.as_array()?.iter().find(|h| h["name"] == "shared")?["connected"].as_bool()
    };
    wait(|| connected(&f.snapshot()["hubs"]) == Some(true));
    host.stop(server);
    wait(|| {
        let failed = f.snapshot();
        connected(&failed["hubs"]) == Some(false)
            && connected(&failed["settings"]["hubs"]) == Some(false)
    });
    let frames_path = f.home.join("ui-frames");
    wait(|| {
        ui_frames(&f)
            .iter()
            .any(|frame| frame["op"] == "state" && connected(&frame["hubs"]) == Some(false))
    });
    let before = fs::read_to_string(&frames_path).unwrap().len();
    host.spawn(
        NATIVE,
        &[
            "hub",
            "--bind",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--data-dir",
            host.state.join("hub").to_str().unwrap(),
            "--auth",
            "none",
        ],
        &[],
    );
    // No UI or MCP request drives recovery: the daemon's background transport
    // work must publish a fresh state before we read either projection.
    wait(|| {
        fs::read_to_string(&frames_path)
            .unwrap_or_default()
            .get(before..)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .any(|frame| {
                frame["op"] == "state"
                    && frame["hubs"].as_array().is_some_and(|hubs| {
                        hubs.iter().any(|h| {
                            h["name"] == "shared"
                                && h["status"] == "connected"
                                && h["error"].is_null()
                        })
                    })
            })
    });
    let recovered = f.snapshot();
    f.action_ok(json!({"op":"open_settings","hub":"shared"}));
    let mut settings = Value::Null;
    wait(|| {
        settings = fs::read_to_string(&frames_path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .rfind(|frame| frame["op"] == "settings" && frame["hub"] == "shared")
            .map(|frame| frame["settings"].clone())
            .unwrap_or(Value::Null);
        settings.is_object()
    });
    for hubs in [
        &recovered["hubs"],
        &recovered["settings"]["hubs"],
        &settings["hubs"],
    ] {
        assert!(hubs
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["name"] == "shared")
            .unwrap()["error"]
            .is_null());
    }
    let (status, invalid) =
        f.action(json!({"op":"setup_save_hub","name":"shared","url":"invalid"}));
    assert_eq!(status, 400);
    assert!(invalid["error"]
        .as_str()
        .unwrap()
        .starts_with("INVALID_INPUT:"));
    // A healthy connection must not hide a rejected configuration edit, even
    // after another background poll has observed the recovered transport.
    f.action_ok(json!({"op":"refresh_available"}));
    let snapshot = f.snapshot();
    assert_eq!(
        snapshot["settings"]["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["name"] == "shared")
            .unwrap()["error"],
        invalid["error"]
    );
}

fn bound_fixture_port(f: &Fixture, child: usize) -> u16 {
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(ready) = f.frames_for(child, "ready").next() {
            return ready["port"]
                .as_u64()
                .and_then(|port| u16::try_from(port).ok())
                .filter(|&port| port != 0)
                .unwrap_or_else(|| panic!("Invalid fixture HTTP server address: {ready}"));
        }
        if f.exited(child) || Instant::now() >= deadline {
            f.stop(child);
            panic!(
                "Fixture HTTP server did not report readiness: {}",
                f.output(child, true)
            );
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn policy_relay(upstream: u16, initial: &str) -> (Fixture, u16, usize, impl Fn(&str)) {
    let f = Fixture::new(json!({}));
    let mode_path = f.home.join("hub-wire-mode");
    let path = mode_path.clone();
    let mode = move |name: &str| {
        let next = mode_path.with_extension("next");
        fs::write(&next, name).unwrap();
        fs::rename(next, &mode_path).unwrap();
    };
    mode(initial);
    // Forward to the real Hub except at the rolling-version and outage seams.
    // The legacy unknown-op envelope is from the v0.33.0 Hub dispatcher.
    let relay = f.spawn("python3", &["-u", "-c", r#"
import contextlib, http.client, http.server, json, pathlib, socketserver, sys
mode_file = pathlib.Path(sys.argv[2])
class Relay(http.server.BaseHTTPRequestHandler):
 def log_message(self, *args): pass
 def do_GET(self):
  if self.path == '/v1/events':
   if mode_file.read_text() != 'events':
    return self.reply(503, {'ok':False, 'error':'HUB_UNAVAILABLE: No event stream in fixture'})
   # Stream the real Hub's notifications for live lease transitions. No local
   # wire frame is manufactured from the RPC requests or test expectations.
   with contextlib.closing(http.client.HTTPConnection('127.0.0.1', int(sys.argv[1]), timeout=8)) as hub:
    hub.request('GET', self.path, headers={'Accept':'text/event-stream', 'X-Cito-User':self.headers.get('X-Cito-User', 'local')})
    response = hub.getresponse()
    self.send_response(response.status)
    self.send_header('Content-Type', response.getheader('Content-Type'))
    self.end_headers()
    try:
     while mode_file.read_text() == 'events' and (chunk := response.read1(8192)):
      self.wfile.write(chunk)
    except (BrokenPipeError, ConnectionResetError, TimeoutError):
     pass
   return
  self.forward(None)
 def do_POST(self):
  request = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
  self.forward(dict(request.get('params', request), op=request['op']))
 def upstream(self, request):
  with contextlib.closing(http.client.HTTPConnection('127.0.0.1', int(sys.argv[1]), timeout=5)) as hub:
   hub.request(self.command, self.path, json.dumps(request) if request is not None else None,
               {'Content-Type':'application/json', 'X-Cito-User':self.headers.get('X-Cito-User', 'local')})
   response = hub.getresponse()
   return response.status, json.load(response)
 def reply(self, status, value):
  body = json.dumps(value).encode()
  self.send_response(status)
  self.send_header('Content-Type', 'application/json')
  self.send_header('Content-Length', str(len(body)))
  self.end_headers()
  self.wfile.write(body)
 def forward(self, request):
  mode = mode_file.read_text()
  op = (request or {}).get('op')
  if mode == 'deny-stop' and op == 'node_control':
   return self.reply(403, {'ok':False,'error':{'code':'FORBIDDEN','message':'Stop rejected'}})
  if mode == 'cut-stop' and op == 'node_control':
   mode_file.write_text('offline')
   print(json.dumps({'op':op,'action':request['command']['action']}), flush=True)
   self.close_connection = True
   return
  if mode == 'offline':
   return self.reply(503, {'ok':False, 'error':'HUB_UNAVAILABLE: Simulated outage'})
  if (mode == 'legacy' and op in ('device_control_get', 'host_control', 'attachment_control_get')) or (mode == 'no-control' and op == 'host_control'):
   status, value = 400, {'ok':False, 'error':{'code':'INVALID_INPUT', 'message':f'INVALID_INPUT: Unknown hub RPC op: {op}'}}
  else:
   if mode == 'race' and op == 'host_control' and 'expected_revision' in request:
    concurrent = dict(request, idempotency_key='concurrent-human-edit',
                      command=dict(request['command'], enabled=True))
    assert self.upstream(concurrent)[1]['result']['execution_status'] == 'committed'
   status, value = self.upstream(request)
   if mode in ('no-cas', 'absent-cas') and op in ('device_control_get', 'device_control_report') and status == 200:
    if mode == 'no-cas':
     value['result']['supports_policy_cas'] = False
    else:
     del value['result']['supports_policy_cas']
  cut = mode == 'cut-policy' and op == 'host_control' and status == 200
  if cut:
   next_mode = mode_file.with_suffix('.next')
   next_mode.write_text('offline')
   next_mode.replace(mode_file)
  if op in ('device_control_get', 'device_control_report', 'host_control'):
   print(json.dumps({'op':op, 'mode':mode, 'request':request if op == 'host_control' else None,
                     'status':status, 'response':value}), flush=True)
  if cut:
   self.close_connection = True
   return
  self.reply(status, value)
socketserver.ThreadingTCPServer.allow_reuse_address = True
with socketserver.ThreadingTCPServer(('127.0.0.1', 0), Relay) as relay:
 print(json.dumps({'op':'ready','port':relay.server_address[1]}), flush=True)
 relay.serve_forever()
"#, &upstream.to_string(), path.to_str().unwrap()], &[]);
    let relay_port = bound_fixture_port(&f, relay);
    fs::write(&f.config, json!({"default_hub":"work","hubs":{
        "work":{"url":format!("http://127.0.0.1:{relay_port}"),"user":"local","autoListen":false}
    }}).to_string()).unwrap();
    (f, relay_port, relay, mode)
}

#[test]
fn lost_policy_reply_replays_only_the_devices_own_revision_after_restart() {
    for (toggle_off, human_edit) in [(true, false), (true, true), (false, false)] {
        let server = Fixture::new(json!({}));
        let (_, upstream) = server.hub();
        let (f, _, relay, mode) = policy_relay(upstream, "current");
        let daemon = f.daemon(&[]);
        f.action_ok(json!({"op":"set_human_device","hub":"work","attach":true}));
        let host = fs::read_to_string(f.state.join("host-id")).unwrap();
        let host = host.trim();
        let device = || rpc(upstream, "device_control_get", json!({"host_id":host}));
        let checkpoint = || {
            f.rows("SELECT pending_key,previous_key,desired_revision FROM local_device_control WHERE endpoint LIKE 'http://%'").pop().unwrap()
        };
        let toggle = |enabled| {
            let result =
                f.action_ok(json!({"op":"set_auto_listen","hub":"work","enabled":enabled}));
            assert_eq!(result["committed"], true);
            assert_eq!(read_json(&f.config)["hubs"]["work"]["autoListen"], enabled);
            checkpoint()["pending_key"].clone()
        };
        mode("offline");
        let on = toggle(true);
        mode("cut-policy");
        wait(|| {
            f.snapshot();
            f.frames_for(relay, "host_control")
                .any(|frame| frame["mode"] == "cut-policy" && frame["status"] == 200)
        });
        f.stop(daemon);
        let first = f.frames_for(relay, "host_control").next().unwrap();
        assert_eq!(first["request"]["idempotency_key"], on);
        assert_eq!(first["request"]["command"]["enabled"], true);
        assert_eq!(first["request"]["expected_revision"], 0);
        let receipt = &first["response"]["result"];
        assert_eq!(receipt["execution_status"], "committed");
        assert_eq!(device()["desired_revision"], receipt["control_revision"]);
        assert_eq!(checkpoint()["desired_revision"], 0);
        assert_eq!(checkpoint()["pending_key"], on);
        f.daemon(&[]);
        let pending = if toggle_off {
            let off = toggle(false);
            assert_eq!(checkpoint()["previous_key"], on);
            off
        } else {
            on.clone()
        };
        // Use the same value as the lost commit: only the receipt can distinguish it.
        let winner = if human_edit {
            rpc(upstream, "host_control", json!({"idempotency_key":"independent-human",
                "command":{"kind":"device","host_id":host,"action":"set_auto_listen","enabled":true}}))["control_revision"].clone()
        } else {
            receipt["control_revision"].clone()
        };
        if human_edit {
            assert!(winner.as_i64() > receipt["control_revision"].as_i64());
        }
        mode("current");
        wait(|| {
            f.snapshot();
            let status = device();
            checkpoint()["pending_key"].is_null()
                && status["applied_revision"] == status["desired_revision"]
        });
        let settled = device();
        let enabled = !toggle_off || human_edit;
        assert_eq!(settled["desired_auto_listen"], enabled);
        assert_eq!(read_json(&f.config)["hubs"]["work"]["autoListen"], enabled);
        assert_eq!(
            checkpoint()["desired_revision"],
            settled["desired_revision"]
        );
        assert!(checkpoint()["previous_key"].is_null());
        assert!(f
            .frames_for(relay, "host_control")
            .any(|frame| frame["mode"] == "current"
                && frame["request"]["idempotency_key"] == on
                && frame["response"]["result"] == *receipt));
        if human_edit {
            assert!(f.frames_for(relay, "host_control").any(|frame| {
                frame["request"]["idempotency_key"] == pending
                    && frame["response"]["error"]["code"] == "CONTROL_REVISION_CONFLICT"
            }));
        }
        if enabled {
            assert_eq!(settled["desired_revision"], winner);
        } else {
            assert!(f
                .frames_for(relay, "host_control")
                .any(|frame| frame["request"]["idempotency_key"] == pending
                    && frame["request"]["expected_revision"] == winner
                    && frame["status"] == 200
                    && frame["response"]["result"]["control_revision"]
                        == settled["desired_revision"]));
        }
    }
}

#[test]
fn rolling_hub_replays_offline_this_mac_policy_only_with_cas() {
    let server = Fixture::new(json!({}));
    let (_, upstream) = server.hub();
    let (f, relay_port, relay, mode) = policy_relay(upstream, "legacy");
    let meta = f.provider("accepted");
    let daemon = f.daemon(&[]);
    f.action_ok(json!({"op":"set_human_device","hub":"work","attach":true}));
    let host = fs::read_to_string(f.state.join("host-id")).unwrap();
    let host = host.trim();
    let device = || rpc(upstream, "device_control_get", json!({"host_id":host}));
    assert!(f
        .rows("SELECT 1 FROM local_listeners WHERE harness!='human'")
        .is_empty());
    assert_eq!(device()["supports_remote_management"], true);
    let snapshot = || {
        f.snapshot()["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "work")
            .unwrap()
            .clone()
    };
    wait(|| {
        f.frames_for(relay, "device_control_get")
            .any(|frame| frame["mode"] == "legacy")
    });
    let projection = |host: &str| {
        f.snapshot()["fleet"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["hub"] == "work" && row["harness"] == "human" && row["host_id"] == host)
            .cloned()
            .unwrap_or_default()
    };
    let host_projection = || projection(host);
    let legacy = snapshot();
    assert_eq!(legacy["connected"], true);
    assert_eq!(legacy["can_manage_trust"], false);
    wait(|| host_projection()["device_can_manage"] == true);
    assert!(host_projection().get("device_control").is_none());
    let remote_policy = |host: &str| {
        let (status, rejected) = f.action(json!({"op":"control","hub":"work",
            "command":{"kind":"device","host_id":host,"action":"set_auto_listen","enabled":true}}));
        assert_eq!(status, 400, "{rejected}");
        assert!(
            rejected["error"]
                .as_str()
                .unwrap()
                .starts_with("DEVICE_UPGRADE_REQUIRED:"),
            "{rejected}"
        );
    };
    remote_policy(host);
    let (ok, out, err) = f.command(NATIVE, &["auto-listen", "on", "--hub", "work"], "");
    assert!(
        !ok && out.is_empty()
            && err.contains("Upgrade the Hub")
            && !err.contains("DEVICE_UPGRADE_REQUIRED"),
        "{out} {err}"
    );
    mode("no-control");
    remote_policy(host);
    // The HTTP response does not wait for the fixture's stdout reader.
    wait(|| {
        f.frames_for(relay, "host_control")
            .any(|frame| frame["mode"] == "no-control" && frame["status"] == 400)
    });
    mode("current");
    let attached = rpc(
        upstream,
        "human_device_attach",
        json!({"host_id":"legacy","channel_id":"legacy:human",
        "host_name":"legacy.local","owner_token":"legacy-owner","binding_generation":1}),
    );
    remote_policy("legacy");
    let reject_legacy = || {
        let (status, rejected) = http(
            relay_port,
            "/v1/rpc",
            Some(
                &json!({"op":"host_control","idempotency_key":"legacy-stop","command":{"kind":"device","host_id":"legacy","action":"stop_all"}}),
            ),
        );
        assert_eq!(status, 400, "{rejected}");
        assert_eq!(rejected["error"]["code"], "DEVICE_UPGRADE_REQUIRED");
    };
    reject_legacy();
    wait(|| {
        f.frames_for(relay, "host_control")
            .any(|frame| frame["response"]["error"]["code"] == "DEVICE_UPGRADE_REQUIRED")
    });
    assert_eq!(device()["desired_revision"], 0);
    rpc(
        upstream,
        "human_device_heartbeat",
        json!({"node_id":attached["record"]["listener_id"],
        "channel_id":"legacy:human","owner_token":"legacy-owner","binding_generation":1,
        "remote_management_v1":true,"auto_listen":false}),
    );
    wait(|| projection("legacy")["device_can_manage"] == true);

    let local_policy =
        |enabled| f.action_ok(json!({"op":"set_auto_listen","hub":"work","enabled":enabled}));
    let checkpoint = || {
        f.rows("SELECT pending_key,desired_revision,applied_revision FROM local_device_control WHERE endpoint LIKE 'http://%'").pop().unwrap_or_default()
    };
    let config_on = || read_json(&f.config)["hubs"]["work"]["autoListen"] == true;
    assert!(!config_on());
    assert!(checkpoint()["pending_key"].is_null());
    mode("offline");
    wait(|| snapshot()["connected"] == false);
    let db = f.db("state.sqlite");
    let fail_queue = || {
        db.execute("CREATE TRIGGER reject_queue BEFORE INSERT ON local_device_control WHEN NEW.pending_key IS NOT NULL BEGIN SELECT RAISE(ABORT,'queue unavailable'); END", &[]).unwrap()
    };
    fail_queue();
    let (_, failed) = f.action(json!({"op":"set_auto_listen","hub":"work","enabled":true}));
    assert_ne!(failed["committed"], true, "{failed}");
    assert!(!config_on() && checkpoint()["pending_key"].is_null());
    db.execute("DROP TRIGGER reject_queue", &[]).unwrap();
    assert_eq!(local_policy(true)["committed"], true);
    let pending = checkpoint()["pending_key"].clone();
    assert!(pending.is_string());
    assert!(config_on());
    fail_queue();
    let failed = f.action(json!({"op":"unlisten_all","hub":"work"})).1;
    assert_ne!(failed["committed"], true, "{failed}");
    assert!(config_on());
    assert_eq!(checkpoint()["pending_key"], pending);
    db.execute("DROP TRIGGER reject_queue", &[]).unwrap();
    f.stop(daemon);
    f.daemon(&[]);
    assert_eq!(device()["desired_revision"], 0);
    // This relay deliberately has no event stream. Model each rolling upgrade
    // as a real RPC reconnect, not an invisible capability flip mid-connection.
    let roll_to = |variant| {
        mode("offline");
        wait(|| snapshot()["connected"] == false);
        mode(variant);
    };
    for variant in ["no-cas", "absent-cas"] {
        roll_to(variant);
        wait(|| {
            snapshot();
            f.frames_for(relay, "device_control_report")
                .any(|frame| frame["mode"] == variant && frame["status"] == 200)
        });
        wait(|| host_projection()["device_control"]["supports_policy_cas"] == false);
        assert_eq!(host_projection()["device_can_manage"], true);
        wait(|| projection("legacy")["device_control"]["supports_policy_cas"] == false);
        let remote = projection("legacy");
        assert_eq!(remote["supports_remote_management"], true);
        assert_eq!(remote["device_can_manage"], false);
        remote_policy("legacy");
        assert_eq!(checkpoint()["pending_key"], pending);
        assert_eq!(device()["desired_revision"], 0);
        assert!(!f
            .frames_for(relay, "host_control")
            .any(|frame| frame["mode"] == variant));
    }
    roll_to("current");
    wait(|| {
        snapshot();
        device()["applied_revision"].as_i64().unwrap() > 0
    });
    let applied = device();
    let revision = applied["desired_revision"].clone();
    assert_eq!(applied["applied_revision"], revision);
    assert_eq!(applied["desired_auto_listen"], true);
    assert!(checkpoint()["pending_key"].is_null());
    wait(|| {
        f.frames_for(relay, "host_control").any(|frame| {
            frame["mode"] == "current"
                && frame["request"]["idempotency_key"] == pending
                && frame["request"]["expected_revision"] == 0
        })
    });
    wait(|| host_projection()["device_control"]["supports_policy_cas"] == true);

    mode("offline");
    wait(|| snapshot()["connected"] == false);
    assert_eq!(local_policy(false)["committed"], true);
    let stale = checkpoint()["pending_key"].clone();
    assert!(stale.is_string() && stale != pending);
    assert!(!config_on());
    mode("race");
    wait(|| {
        snapshot();
        f.frames_for(relay, "host_control").any(|frame| {
            frame["mode"] == "race"
                && frame["request"]["idempotency_key"] == stale
                && frame["status"] == 409
                && frame["response"]["error"]["code"] == "CONTROL_REVISION_CONFLICT"
        })
    });
    let desired = device()["desired_revision"].clone();
    assert!(desired.as_i64().unwrap() > revision.as_i64().unwrap());
    wait(|| device()["applied_revision"] == desired && checkpoint()["pending_key"].is_null());
    assert_eq!(device()["desired_auto_listen"], true);
    assert_eq!(checkpoint()["applied_revision"], desired);
    assert!(config_on());
    assert_eq!(f.rows("PRAGMA user_version"), [json!({"user_version":8})]);

    mode("current");
    let listen = || {
        f.tool(
            "cito_listen",
            json!({"about":"Local binding"}),
            meta.clone(),
        )
    };
    let id = listen()["canonical_listener_id"].clone();
    let row = || {
        db.query(
            "SELECT * FROM local_listeners WHERE hub='work' AND listener_id=?",
            std::slice::from_ref(&id),
        )
        .unwrap()
        .pop()
        .unwrap()
    };
    let original = row();
    rpc(upstream, "management_policy", json!({"policy":"ask"}));
    let pending = rpc(
        upstream,
        "host_control",
        json!({"idempotency_key":"rollback-trust",
        "caller":{"kind":"native","listener_id":id,"host_id":host,"owner_token":original["owner_token"]},
        "command":{"kind":"device","host_id":"legacy","action":"stop_all"}}),
    );
    assert_eq!(pending["decision_status"], "pending");
    let legacy = || rpc(upstream, "device_control_get", json!({"host_id":"legacy"}));
    mode("events");
    wait(|| snapshot()["capabilities"]["sse_live"] == true);
    let mut renewal = json!({"node_id":attached["record"]["listener_id"],"channel_id":"legacy:human","host_name":"legacy.local","host_id":"legacy","owner_token":"legacy-owner","binding_generation":1});
    for op in ["human_device_attach", "human_device_heartbeat"] {
        assert_eq!(legacy()["supports_remote_management"], true);
        rpc(upstream, op, renewal.clone());
        assert_eq!(legacy()["supports_remote_management"], false);
        assert_eq!(legacy()["supports_policy_cas"], false);
        wait(|| {
            projection("legacy")["device_can_manage"] == false
                && projection("legacy")["supports_remote_management"] == false
        });
        reject_legacy();
        remote_policy("legacy");
        assert_eq!(device()["supports_remote_management"], true);
        if op == "human_device_attach" {
            renewal["remote_management_v1"] = json!(true);
            renewal["auto_listen"] = json!(true);
            rpc(upstream, "human_device_heartbeat", renewal.clone());
            renewal
                .as_object_mut()
                .unwrap()
                .remove("remote_management_v1");
            renewal.as_object_mut().unwrap().remove("auto_listen");
            wait(|| projection("legacy")["device_can_manage"] == true);
        }
    }
    let denied = f.action_ok(json!({"op":"approval_decide","hub":"work",
        "approval_id":pending["approval_id"],"decision":"trust"}));
    assert_eq!(denied["committed"], false);
    assert_eq!(denied["settlement"]["execution_status"], "superseded");
    assert_eq!(denied["settlement"]["grant_status"], "unchanged");
    assert_eq!(
        rpc(upstream, "session_grants", json!({}))["grants"],
        json!([])
    );
    assert_eq!(legacy()["stop_all_revision"], 0);

    let sibling = f.tool(
        "cito_listen",
        json!({"about":"Sibling","hub":"local"}),
        meta.clone(),
    );
    let local = || {
        db.query(
            "SELECT status,owner_token FROM local_listeners WHERE hub='local' AND listener_id=?",
            &[sibling["canonical_listener_id"].clone()],
        )
        .unwrap()
    };
    let before = local();
    assert_eq!(before[0]["status"], "ACTIVE");
    let frame = f.snapshot();
    let selected = frame["listeners"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["hub"] == "work" && r["listener_id"] == id)
        .unwrap();
    assert_eq!(selected["can_stop"], true);
    let stop = json!({"op":"unlisten_session","hub":"work","harness":"fixture","session_id":"session-1","listener_id":id,
        "expected_binding":selected["local_binding"],"expected_authority":snapshot()["action_authority"]});
    mode("deny-stop");
    let (status, rejected) = f.action(stop.clone());
    // /ui encodes Hub rejections as 400 with the original business code.
    assert_eq!(status, 400, "{rejected}");
    assert_eq!(
        rejected,
        json!({"ok":false,"error":"FORBIDDEN: Stop rejected"})
    );
    assert_eq!(row()["status"], "ACTIVE");
    assert_eq!(row()["owner_token"], original["owner_token"]);
    mode("cut-stop");
    let receipt = f.action_ok(stop.clone());
    wait(|| {
        f.frames_for(relay, "node_control")
            .any(|r| r["action"] == "stop")
    });
    assert_eq!(receipt["committed"], true);
    assert_eq!(receipt["detach_status"], "pending");
    assert_eq!(row()["status"], "UNLISTENED");
    assert_eq!(row()["user_stopped"], 1);
    let outstanding = || {
        db.query(
            "SELECT listener_id FROM pending_hub_detaches WHERE hub='work' AND listener_id=?",
            std::slice::from_ref(&id),
        )
        .unwrap()
    };
    assert_eq!(outstanding().len(), 1);
    assert_eq!(local(), before);
    mode("current");
    wait(|| snapshot()["connected"] == true && outstanding().is_empty());
    listen();
    let replacement = row();
    assert_ne!(original["owner_token"], replacement["owner_token"]);
    assert_ne!(f.action(stop).0, 200);
    assert_eq!(row()["status"], "ACTIVE");
    assert_eq!(row()["owner_token"], replacement["owner_token"]);
    assert!(outstanding().is_empty());
    assert_eq!(local(), before);
}

#[test]
fn offline_stop_all_is_replayed_before_daemon_auto_enrollment() {
    let f = Fixture::new(json!({}));
    let (_, port) = f.hub();
    fs::write(
        &f.config,
        json!({"default_hub":"work","hubs":{
            "work":{"url":format!("http://127.0.0.1:{port}"),"user":"local","autoListen":true}
        }})
        .to_string(),
    )
    .unwrap();
    let meta = f.provider("accepted");
    let daemon = f.daemon(&[]);
    f.action_ok(json!({"op":"set_human_device","attach":true}));
    let host = fs::read_to_string(f.state.join("host-id")).unwrap();
    let host = host.trim();
    let prior = f.tool("cito_listen", json!({"about":"Already listening"}), meta);
    let id = &prior["canonical_listener_id"];
    f.stop(daemon);
    let receipt = rpc(
        port,
        "host_control",
        json!({"idempotency_key":"stop-while-away",
        "command":{"kind":"device","host_id":host,"action":"stop_all"}}),
    );
    assert_eq!(receipt["execution_status"], "committed");
    let stopped = &receipt["control_revision"];
    let device = || rpc(port, "device_control_get", json!({"host_id":host}));
    assert_eq!(device()["stop_all_revision"], *stopped);
    let options = f.state.join("plugins/fixture/options.json");
    let mut config = read_json(&options);
    config["sessions"] = json!([
        {"harness":"fixture","session_id":"session-1","title":"Stopped","cwd":"/tmp","endpoint_pid":std::process::id()},
        {"harness":"fixture","session_id":"fresh","title":"New","cwd":"/tmp","endpoint_pid":std::process::id()}
    ]);
    fs::write(options, config.to_string()).unwrap();
    let db = f.db("state.sqlite");
    // Hold the real local replay at the durable retirement seam. Once the
    // attempted revision is visible, discovery must still not enroll fresh work.
    db.execute("CREATE TRIGGER hold_stop BEFORE UPDATE OF status ON local_listeners WHEN NEW.harness='fixture' AND NEW.status='UNLISTENED' BEGIN SELECT RAISE(ABORT,'fixture holds stop replay'); END", &[]).unwrap();
    f.daemon(&[]);
    wait(|| {
        f.snapshot();
        let state = device();
        state["attempted_revision"] == *stopped && state["last_error"].is_string()
    });
    wait(|| {
        f.snapshot()["available"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["session_id"] == "fresh")
    });
    assert_ne!(device()["applied_revision"], *stopped);
    assert!(f
        .rows("SELECT 1 FROM local_listeners WHERE session_id='fresh'")
        .is_empty());
    db.execute("DROP TRIGGER hold_stop", &[]).unwrap();
    wait(|| {
        f.snapshot();
        device()["applied_revision"] == *stopped
    });
    wait(|| {
        !f.rows("SELECT 1 FROM local_listeners WHERE session_id='fresh' AND status='ACTIVE' AND listen_mode='auto'").is_empty()
    });
    assert_eq!(
        db.query(
            "SELECT status,user_stopped FROM local_listeners WHERE listener_id=?",
            std::slice::from_ref(id)
        )
        .unwrap(),
        [json!({"status":"UNLISTENED","user_stopped":1})]
    );
    assert_eq!(
        rpc(
            port,
            "attachment_control_get",
            json!({"host_id":host,"harness":"fixture","session_id":"session-1"})
        )["stop_revision"],
        *stopped
    );
}

#[test]
fn removing_or_disabling_default_hubs_persists_a_restartable_fallback() {
    let f = Fixture::new(json!({}));
    for (key, op, remaining, expected) in [
        (
            "default_hub",
            "setup_remove_hub",
            json!({"local":{"url":"local://"}}),
            "local",
        ),
        (
            "defaultHub",
            "setup_remove_hub",
            json!({"local":{"url":"local://"}}),
            "local",
        ),
        ("default_hub", "setup_remove_hub", json!({}), "local"),
        (
            "defaultHub",
            "setup_save_hub",
            json!({"local":{"url":"local://"}}),
            "local",
        ),
        (
            "defaultHub",
            "setup_remove_hub",
            json!({"personal":{"url":"http://127.0.0.1:3","enabled":false},"shared":{"url":"local://"}}),
            "shared",
        ),
        (
            "default_hub",
            "setup_remove_hub",
            json!({"local":{"url":"local://","enabled":false},"shared":{"url":"http://127.0.0.1:2","enabled":true},"zeta":{"url":"http://127.0.0.1:3"}}),
            "shared",
        ),
        (
            "defaultHub",
            "setup_remove_hub",
            json!({"local":{"url":"local://","disabled":true},"shared":{"url":"http://127.0.0.1:2"}}),
            "shared",
        ),
        (
            "default_hub",
            "setup_toggle_hub",
            json!({"local":{"url":"local://"},"shared":{"url":"http://127.0.0.1:2"}}),
            "local",
        ),
        (
            "defaultHub",
            "hub_action",
            json!({"local":{"url":"local://","enabled":false},"shared":{"url":"http://127.0.0.1:2","enabled":true},"zeta":{"url":"http://127.0.0.1:3"}}),
            "shared",
        ),
    ] {
        let mut initial = json!({"hubs":remaining});
        initial["hubs"]["work"] = json!({"url":"http://127.0.0.1:1"});
        initial[key] = json!("work");
        fs::write(&f.config, initial.to_string()).unwrap();
        let daemon = f.daemon(&[]);
        assert_eq!(f.snapshot()["hub"], "work");
        let action = if op == "setup_save_hub" {
            json!({"op":op,"edit":true,"name":"work","enabled":false,"set_default":true})
        } else {
            json!({"op":op,"hub":"work","enabled":false,"action":"disconnect"})
        };
        let (status, response) = f.action(action);
        assert_eq!(status, 200, "{op}: {response}");
        let saved: Value = read_json(&f.config);
        assert_eq!(saved["default_hub"], expected, "{op}: {saved}");
        assert!(saved.get("defaultHub").is_none());
        if matches!(op, "setup_toggle_hub" | "hub_action" | "setup_save_hub") {
            assert_eq!(saved["hubs"]["work"]["enabled"], false);
        } else {
            assert!(saved["hubs"].get("work").is_none());
        }
        assert_eq!(f.snapshot()["hub"], expected);
        let (ok, out, err) = f.command(NATIVE, &["setup", "--status", "--json"], "");
        assert!(ok, "{err}");
        let inspection: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(inspection["default_hub"], expected);
        assert!(inspection["hubs"].get(expected).is_some());
        let (ok, out, err) = f.command(NATIVE, &["find", "--user", "absent", "--json"], "");
        assert!(ok, "{err}");
        let found: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(found["ok"], true);
        assert_eq!(found["listeners"], json!([]));
        f.stop(daemon);
        let restarted = f.daemon(&[]);
        let (status, snapshot) = f.action(json!({"op":"get_snapshot"}));
        assert_eq!(status, 200, "{snapshot}");
        assert_eq!(snapshot["hub"], expected);
        f.stop(restarted);
    }
}
#[test]
fn peer_mutations_return_committed_receipts_only_after_success() {
    let f = Fixture::new(json!({}));
    let meta = f.provider("delivered");
    f.recording_daemon();
    let human = f
        .rows("SELECT * FROM local_listeners WHERE harness='human'")
        .remove(0);
    let mut actions = [
        json!({"op":"human_inbox_update","paused":true}),
        json!({"op":"set_scope","listener_id":human["listener_id"],"scope":"workspace"}),
        json!({"op":"set_human_device","attach":false}),
        json!({"op":"set_human_device","attach":true}),
        json!({"op":"listen_session","harness":"fixture","session_id":"session-1"}),
        json!({"op":"rename_session","harness":"fixture","session_id":"session-1","title":"Renamed"}),
        json!({"op":"rename_session","meta":meta,"title":"CLI renamed"}),
    ];
    for (index, action) in actions.iter_mut().enumerate() {
        let request = format!("mutation-{index}");
        action["request_id"] = json!(request);
        let (status, result) = f.action(action.clone());
        assert_eq!(status, 200, "{action}: {result}");
        assert_eq!(result["ok"], true);
        assert_eq!(result["committed"], true, "{action}: {result}");
        wait(|| {
            ui_frames(&f).into_iter().any(|frame| {
                frame["request_id"] == request
                    && frame["source_op"] == action["op"]
                    && frame["ok"] == true
                    && frame["committed"] == true
            })
        });
    }
    let agent = f
        .rows("SELECT * FROM local_listeners WHERE harness='fixture'")
        .remove(0);
    assert_eq!(agent["title"], "CLI renamed");
    let (status, result) = f.action(json!({"op":"unlisten_session","hub":"local","harness":agent["harness"],"session_id":agent["session_id"]}));
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["committed"], true);
    assert_eq!(
        f.rows("SELECT * FROM local_listeners WHERE harness='fixture'")[0]["status"],
        "UNLISTENED"
    );
    let (status, failed) = f.action(
        json!({"op":"rename_session","harness":"fixture","session_id":"session-1","title":""}),
    );
    assert_eq!(status, 400, "{failed}");
    assert_ne!(failed["committed"], true);
}

#[test]
fn daemon_sets_scope_on_own_cloud_mcp_listener() {
    use std::time::Duration;

    let f = Fixture::new(json!({}));
    let issuer = renewable_oidc_issuer(&f);
    let port = super::port();
    let hub = f.spawn(
        NATIVE,
        &[
            "hub",
            "--bind",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--data-dir",
            f.dir.join("remote").to_str().unwrap(),
            "--auth",
            "oidc",
            "--issuer",
            &issuer,
            "--client-id",
            "desktop",
            "--public-url",
            "https://hub.example.com",
        ],
        &[("CITO_OIDC_MCP_AUDIENCES", "mcp-client")],
    );
    wait(|| {
        assert!(!f.exited(hub), "{}", f.output(hub, true));
        try_http(port, "/health", None).is_ok_and(|(status, _)| status == 200)
    });
    let url = format!("http://127.0.0.1:{port}");
    fs::write(&f.config, json!({"hubs":{"work":{"url":url,"authMode":"oidc","issuer":issuer,"clientId":"desktop","redirectPort":0}}}).to_string()).unwrap();
    let opener = f.dir.join("browser");
    script(&opener, "#!/usr/bin/env python3\nimport sys, urllib.parse as u, urllib.request as r\np=u.parse_qs(u.urlparse(sys.argv[1]).query)\nr.urlopen(p['redirect_uri'][0]+'?'+u.urlencode({'state':p['state'][0], 'code':p['nonce'][0]}), timeout=5).read()\n");
    let daemon = f.daemon(&[("CITO_BROWSER_BIN", opener.to_str().unwrap())]);
    f.action_ok(json!({"op":"hub_action","action":"login","hub":"work"}));

    let http = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(5))
        .build();
    let credential: Value = http
        .post(&format!("{issuer}/token"))
        .send_form(&[("client_id", "mcp-client")])
        .unwrap()
        .into_json()
        .unwrap();
    let hosted = |method, params: Value| -> Value {
        let result: Value = http
            .post(&format!("{url}/mcp"))
            .set(
                "Authorization",
                &format!("Bearer {}", credential["id_token"].as_str().unwrap()),
            )
            .send_json(json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
            .unwrap()
            .into_json()
            .unwrap();
        assert!(result.get("error").is_none(), "{result}");
        result["result"].clone()
    };
    let tool = |name, args: Value| {
        let result = hosted("tools/call", json!({"name":name,"arguments":args}));
        let payload = &result["structuredContent"];
        assert_eq!(payload["ok"], true, "{result}");
        let text: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(&text, payload);
        payload.clone()
    };
    let inventory = hosted("tools/list", json!({}));
    assert!(hosted("initialize", json!({}))
        .get("instructions")
        .is_none());
    let hosted_tools = inventory["tools"].as_array().unwrap();
    assert_eq!(hosted_tools.len(), 9);
    let named_tool = |name: &str| {
        hosted_tools
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap()
    };
    assert!(named_tool("cito_inbox")["description"]
        .as_str()
        .unwrap()
        .contains("ask the local user"));
    let mut expected = tool(
        "cito_listen",
        json!({"about":"Review requests","title":"Reviewer"}),
    );
    assert_eq!(expected["scope"], "self");
    let listener = expected["listener_id"].clone();
    let fields = expected.as_object_mut().unwrap();
    fields.remove("ok");
    // The listen receipt carries guidance; cito_status lists the registration itself.
    assert_eq!(
        fields.remove("warnings"),
        Some(json!([
            cito_native::core::mcp_protocol::ONLY_ME_LISTEN_WARNING
        ]))
    );
    let route = format!("work:{}", listener.as_str().unwrap());
    for (alias, scope, visibility) in [
        ("everyone", "workspace", "Everyone"),
        ("only-me", "self", "Only Me"),
    ] {
        let (ok, out, err) = f.command(NATIVE, &["scope", alias, &route], "");
        assert!(ok && err.is_empty(), "{out} {err}");
        assert_eq!(out.trim_end(), format!("Visibility: {visibility}"));
        expected["scope"] = json!(scope);
        assert_eq!(tool("cito_status", json!({}))["nodes"], json!([expected]));
    }
    // The Settings sibling uses the same Hub control semantics.
    let receipt =
        f.action_ok(json!({"op":"set_scope","hub":"work","listener_id":listener,"scope":"self"}));
    assert_eq!(receipt["committed"], true, "{receipt}");
    let session = &expected["session"];
    // An identically spelled session assertion cannot turn into a native caller.
    for meta in [json!({}), json!({"expected_harness":"human"})] {
        let result = f.tool_result("cito_inbox", json!({"session":session}), meta.clone());
        let text: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(
            text["error"]["code"],
            if meta.is_null() || meta == json!({}) {
                "BINDING_REQUIRED"
            } else {
                "FORBIDDEN"
            }
        );
    }
    let source = tool(
        "cito_listen",
        json!({"session":"source","about":"Sends review requests"}),
    );
    assert_ne!(source["session"], *session);
    let sent = tool(
        "cito_send",
        json!({"session":"source","to":expected["display_address"],"message":"Review the release"}),
    );
    let peek = tool("cito_inbox", json!({"session":session,"ack_all":false}));
    assert_eq!(peek["acked_count"], 0);
    assert!(peek.get("acknowledged_count").is_none());
    let reference = peek["signals"][0]["signal_id"].as_str().unwrap();
    assert!(reference.ends_with(sent["signal_id"].as_str().unwrap()));
    let read = tool("cito_inbox", json!({"session":session}));
    assert_eq!(read["signals"], peek["signals"]);
    assert_eq!(read["acked_count"], 1);
    assert_eq!(
        tool("cito_inbox", json!({"session":session}))["signals"],
        json!([])
    );
    let detached = tool("cito_unlisten", json!({"session":session}));
    assert_eq!(detached["availability"], "UNLISTENED");
    let rebound = tool("cito_listen", json!({"session":session,"about":"Rebound"}));
    assert!(rebound["binding_generation"].as_u64() > detached["binding_generation"].as_u64());
    let stale = hosted(
        "tools/call",
        json!({"name":"cito_listen","arguments":{"session":session,"about":"Stale description"},"_meta":{"cito/renewLease":true,"cito/listenerId":expected["listener_id"],"cito/bindingGeneration":expected["binding_generation"]}}),
    );
    assert_eq!(stale["isError"], true);
    assert_eq!(stale["structuredContent"]["error_code"], "BINDING_REQUIRED");
    assert_eq!(
        stale["structuredContent"]["message"],
        "Listener binding was replaced"
    );
    f.stop(daemon);
    f.stop(hub);
}

#[test]
fn cli_removal_purges_only_removed_hub_across_reload_and_restart() {
    let f = Fixture::new(
        json!({"default_hub":"local","hubs":{"local":{"url":"local://","enabled":false},"work":{"url":"http://127.0.0.1:1","enabled":false}}}),
    );
    let daemon = f.daemon(&[]);
    let db = f.db("state.sqlite");
    for hub in ["local", "work"] {
        db.execute("INSERT INTO local_listeners(hub,listener_id,principal_id,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status,hub_url) VALUES(?,'c_0123456789abcdef','none#alice','alice','host','desktop','fixture','session','','Work','Work','workspace','UNLISTENED','local://')", &[json!(hub)]).unwrap();
        db.execute("INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,hub_url,principal_id) VALUES(?,'signal','c_0123456789abcdef',1,0,'alice','desktop','Sender','Retained history','',?,'STORED_PASSIVE','local://','none#alice')", &[json!(hub),json!(u64::MAX / 2)]).unwrap();
        db.execute("INSERT INTO pending_hub_acks(hub,node_id,signal_id,channel_id,acked_at_ms) VALUES(?,'node','signal','channel',1)", &[json!(hub)]).unwrap();
        db.execute(
            "INSERT INTO pending_hub_detaches VALUES(?,'node','local://')",
            &[json!(hub)],
        )
        .unwrap();
        db.execute("INSERT INTO local_sent_idempotency(hub,dedup_id,request_hash,signal_id,to_listener_id,status,expires_at_iso,expires_at_ms) VALUES(?,'dedup','hash','signal','node','wake_accepted','',?)", &[json!(hub),json!(u64::MAX / 2)]).unwrap();
        db.execute(
            "INSERT INTO wake_retries VALUES(?,'node',?)",
            &[json!(hub), json!(u64::MAX / 2)],
        )
        .unwrap();
        fs::write(
            f.state.join(format!("oidc-token-{hub}.json")),
            "retained credential",
        )
        .unwrap();
    }
    let tables = [
        "local_listeners",
        "local_signals",
        "pending_hub_acks",
        "pending_hub_detaches",
        "local_sent_idempotency",
        "wake_retries",
    ];
    let surviving: Vec<_> = tables
        .iter()
        .map(|table| {
            db.query(&format!("SELECT * FROM {table} WHERE hub='local'"), &[])
                .unwrap()
        })
        .collect();
    // A disabled Hub retains data; reload must distinguish it from removal.
    f.action_ok(json!({"op":"get_snapshot"}));
    for table in tables {
        assert_eq!(
            db.query(&format!("SELECT * FROM {table} WHERE hub='work'"), &[])
                .unwrap()
                .len(),
            1
        );
    }
    // Force a committed CLI removal to leave a cleanup marker behind. The
    // replacement daemon starts without any pre-removal in-memory profile.
    let credential = f.state.join("oidc-token-work.json");
    fs::remove_file(&credential).unwrap();
    fs::create_dir(&credential).unwrap();
    let (ok, out, err) = f.command(
        NATIVE,
        &["setup", "--remove-hub", "work", "--no-login-item", "--json"],
        "",
    );
    assert!(ok, "{out}\n{err}");
    let committed = read_json(&f.config);
    assert!(committed["hubs"].get("work").is_none());
    assert_eq!(
        committed["pending_hub_removals"]["work"]
            .as_str()
            .unwrap()
            .len(),
        32
    );
    f.stop(daemon);
    fs::remove_dir(&credential).unwrap();
    fs::write(&credential, "credential left by interrupted cleanup").unwrap();
    let daemon = f.daemon(&[]);
    wait(|| read_json(&f.config).get("pending_hub_removals").is_none());
    for restart in [false, true] {
        if restart {
            f.stop(daemon);
            f.daemon(&[]);
        }
        f.action_ok(json!({"op":"get_snapshot"}));
        for (table, expected) in tables.iter().zip(&surviving) {
            assert!(
                db.query(&format!("SELECT * FROM {table} WHERE hub='work'"), &[])
                    .unwrap()
                    .is_empty(),
                "{table}"
            );
            assert_eq!(
                &db.query(&format!("SELECT * FROM {table} WHERE hub='local'"), &[])
                    .unwrap(),
                expected,
                "{table}"
            );
        }
        assert!(!f.state.join("oidc-token-work.json").exists());
        assert_eq!(
            fs::read_to_string(f.state.join("oidc-token-local.json")).unwrap(),
            "retained credential"
        );
    }
}

#[test]
fn removing_a_hub_preserves_a_case_folded_legacy_credential() {
    let f =
        Fixture::new(json!({"hubs":{"work":{"url":"https://hub.example.com","enabled":false}}}));
    let daemon = f.daemon(&[]);
    // A legacy file introduced after startup has not yet been migrated.
    let legacy = f.state.join("oidc-token-Work.json");
    fs::write(&legacy, b"retained credential").unwrap();
    assert_eq!(
        f.action_ok(json!({"op":"setup_remove_hub","hub":"work"}))["committed"],
        true
    );
    assert!(read_json(&f.config)["hubs"].get("work").is_none());
    assert_eq!(fs::read(&legacy).unwrap(), b"retained credential");
    f.stop(daemon);
    f.daemon(&[]);
    assert!(!legacy.exists());
    assert_eq!(
        fs::read(f.state.join("oidc-token-.Work.json")).unwrap(),
        b"retained credential"
    );
}

#[test]
fn activity_reply_route_and_opaque_parent_survive_enabled_hub_transitions() {
    let remote = Fixture::new(json!({}));
    let (_, remote_port) = remote.hub();
    let f = Fixture::new(
        json!({"host_hub":{"enabled":true,"bind":"127.0.0.1","port":0,"auth_mode":"none"}}),
    );
    let meta = f.provider("delivered_unconfirmed");
    f.daemon(&[]);
    let sender = enroll(&f, meta);
    enroll(&f, human());
    let snapshot = f.snapshot();
    let hub_port = snapshot["settings"]["host_hub"]["port"].as_u64().unwrap() as u16;
    let local = &snapshot["hubs"][0];
    assert_eq!(local["name"], "local");
    let authority = json!({"epoch":local["authority_epoch"],"endpoint":local["endpoint"],"principal_id":local["principal_id"],"auth_mode":local["auth_mode"]});
    let receiver = &f.rows("SELECT listener_id,binding_generation FROM local_listeners WHERE hub='local' AND harness='human'")[0];
    let node = receiver["listener_id"].as_str().unwrap();
    let parent = "work:parent:e\u{301}";
    let public = sender["listener_id"].as_str().unwrap();
    rpc(
        hub_port,
        "js_publish",
        json!({"subject":format!("cito.signal.{node}"),"data":{
            "signal_id":parent,"to":node,"target_generation":receiver["binding_generation"],
            "message":"Review before changing Hubs","from":{"principal_id":local["principal_id"],"user":local["user"],"host_name":"Desk","harness":"fixture","listener_id":format!("local:{public}")}
        }}),
    );
    let activity = |id: &str| {
        let page = f.action_ok(json!({"op":"query_directory","mode":"activity","hub":"local"}));
        page["activity"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["signal_id"] == id)
            .cloned()
    };
    wait(|| activity(parent).is_some());
    let before = activity(parent).unwrap();
    assert_eq!(before["unread"], true, "{before}");
    assert_eq!(before["can_reply"], true, "{before}");
    assert_eq!(before["from_scoped_id"], public);

    f.action_ok(json!({"op":"setup_save_hub","name":"work","name_explicit":true,"url":format!("http://127.0.0.1:{remote_port}"),"auth_mode":"none","set_default":true}));
    let both = f.snapshot();
    assert!(both["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|hub| hub["name"] == "work" && hub["enabled"] == true && hub["is_default"] == true));
    let during = activity(parent).unwrap();
    assert_eq!(during["from_scoped_id"], before["from_scoped_id"]);
    assert_eq!(during["can_reply"], true);
    let mut reply = json!({"hub":before["hub"],"to":before["from_scoped_id"],"in_reply_to":format!("local:{parent}"),"message":"Confirmed","idempotency_key":"activity-reply","request_id":"send","expected_authority":authority});
    let mut foreign = reply.clone();
    foreign["to"] = json!(format!("work:{public}"));
    assert_eq!(send_human_result(&f, foreign)["http_status"], 400);
    let mut other_target = reply.clone();
    other_target["to"] = json!("local:@self");
    assert_ne!(send_human_result(&f, other_target)["http_status"], 200);
    assert_eq!(activity(parent).unwrap()["unread"], true);
    let sent = send_human(&f, reply.clone());
    let sent_ref = sent["signal_id"].as_str().unwrap();
    let raw_reply = sent_ref.strip_prefix("local:").unwrap();
    wait(|| {
        activity(raw_reply).is_some() && activity(parent).is_some_and(|row| row["unread"] == false)
    });
    assert_eq!(activity(raw_reply).unwrap()["in_reply_to"], parent);

    f.action_ok(json!({"op":"setup_remove_hub","hub":"work"}));
    let after = f.snapshot();
    assert_eq!(after["hubs"].as_array().unwrap().len(), 1);
    assert_eq!(
        activity(parent).unwrap()["from_scoped_id"],
        before["from_scoped_id"]
    );
    assert_eq!(activity(raw_reply).unwrap()["in_reply_to"], parent);
    reply["request_id"] = json!("reconcile");
    reply["reconcile_only"] = json!(true);
    let replayed = send_human(&f, reply.clone());
    assert_eq!(replayed["signal_id"], raw_reply);
    assert_eq!(replayed["seq"], sent["seq"]);
    let mut changed = reply.clone();
    changed["to"] = sender["canonical_listener_id"].clone();
    assert_ne!(send_human_result(&f, changed)["http_status"], 200);
    // Replace the effective local principal without restarting the daemon.
    f.action_ok(json!({"op":"setup_save_hub","edit":true,"original_name":"local","name":"local","user":"bob"}));
    let current = f.snapshot();
    assert_ne!(
        current["hubs"][0]["principal_id"],
        authority["principal_id"]
    );
    assert_ne!(send_human_result(&f, reply)["http_status"], 200);
    assert_eq!(
        f.rows("SELECT signal_id FROM local_signals WHERE hub='local' AND in_reply_to IS NOT NULL"),
        vec![json!({"signal_id":raw_reply})]
    );
}

#[test]
fn setting_remote_default_preserves_embedded_alias_and_activity() {
    let f = Fixture::new(json!({
        "default_hub":"work",
        "hubs":{
            "work":{"url":format!("http://127.0.0.1:{}", port())},
            "personal":{"url":"local"}
        }
    }));
    let meta = f.provider("delivered");
    f.daemon(&[]);
    let listener = || {
        f.rows("SELECT listener_id, status FROM local_listeners WHERE hub='personal' AND harness='human'")
    };
    let active = listener();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0]["status"], "ACTIVE");
    let message = "Keep this Activity message";
    f.tool(
        "cito_send",
        json!({"hub":"personal","to":"@self","message":message}),
        meta,
    );
    let activity =
        || f.action_ok(json!({"op":"query_directory","hub":"personal","mode":"activity"}));
    let visible = |view: &Value| {
        view["activity"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["message"] == message))
    };
    wait(|| visible(&activity()));

    let set_default = json!({"op":"setup_set_default_hub","hub":"work"});
    f.action_ok(set_default.clone());
    let saved = read_json(&f.config);
    assert_eq!(saved["default_hub"], "work");
    assert!(saved["hubs"].get("local").is_none(), "{saved}");
    assert_eq!(
        saved["hubs"]["personal"],
        json!({"url":"local://","authMode":"none"})
    );
    assert_eq!(listener(), active);
    assert!(visible(&activity()));

    let mut malformed = saved;
    malformed["hubs"]["local"] = json!({"url":false});
    let raw = malformed.to_string();
    fs::write(&f.config, &raw).unwrap();
    let (status, rejected) = f.action(set_default);
    assert_eq!(status, 400, "{rejected}");
    assert!(
        rejected["error"]
            .as_str()
            .unwrap()
            .contains("Hub URL must be a string"),
        "{rejected}"
    );
    assert_eq!(fs::read_to_string(&f.config).unwrap(), raw);
    assert_eq!(listener(), active);
}

#[test]
fn profile_preferences_survive_daemon_config_writes_and_restart() {
    use cito_native::core::config::{read_launch_at_login, write_launch_at_login, GlobalShortcut};

    let legacy = json!({"defaultHub":"personal", "hubs":{"personal":{"natsUrl":"local://"}}});
    for (shortcut, login) in [
        (GlobalShortcut::Default, None),
        (GlobalShortcut::Disabled, Some(false)),
        (
            GlobalShortcut::Custom {
                key_code: 49,
                modifiers: 2048,
                key_label: None,
            },
            Some(true),
        ),
        (
            GlobalShortcut::Custom {
                key_code: 10,
                modifiers: 2048,
                key_label: Some("É".into()),
            },
            Some(true),
        ),
    ] {
        let mut config = legacy.clone();
        let root = config.as_object_mut().unwrap();
        shortcut.write_to(root).unwrap();
        write_launch_at_login(root, login);
        let f = Fixture::new(config.clone());
        let daemon = f.daemon(&[]);
        if let Some(binding) = config
            .get("global_shortcut")
            .filter(|v| v.get("key_label").is_some())
        {
            f.action_ok(json!({"op":"set_global_shortcut","global_shortcut":"disabled"}));
            f.action_ok(json!({"op":"set_global_shortcut","global_shortcut":binding}));
        }
        f.action_ok(json!({"op":"setup_reorder_hub","hub":"personal","direction":"up"}));
        f.stop(daemon);
        let saved = read_json(&f.config);
        assert_eq!(saved["default_hub"], "personal");
        assert!(saved.get("defaultHub").is_none());
        assert_eq!(saved.get("global_shortcut"), config.get("global_shortcut"));
        assert_eq!(saved.get("launch_at_login"), config.get("launch_at_login"));
        let daemon = f.daemon(&[]);
        let (status, snapshot) = f.action(json!({"op":"get_snapshot"}));
        assert_eq!(status, 200, "{snapshot}");
        assert_eq!(snapshot["hub"], "personal");
        assert_eq!(
            snapshot["settings"]["global_shortcut"],
            config
                .get("global_shortcut")
                .cloned()
                .unwrap_or(json!("default"))
        );
        let persisted = read_json(&f.config);
        assert_eq!(
            GlobalShortcut::from_config(persisted.get("global_shortcut")),
            Ok(shortcut)
        );
        assert_eq!(
            read_launch_at_login(persisted.get("launch_at_login")),
            Ok(login)
        );
        f.stop(daemon);
    }
}

#[test]
fn profile_preference_receipt_distinguishes_visible_write_from_durability() {
    use std::os::unix::fs::PermissionsExt;

    let mut f = Fixture::new(json!({}));
    let config_dir = f.dir.join("config");
    fs::create_dir(&config_dir).unwrap();
    let config = config_dir.join("config.json");
    fs::rename(&f.config, &config).unwrap();
    f.config = config;
    f.env
        .insert("CITO_CONFIG_PATH".into(), f.config.display().to_string());
    f.daemon(&[]);

    // Search and write allow the rename; opening the directory for fsync fails.
    let mode = fs::metadata(&config_dir).unwrap().permissions();
    fs::set_permissions(&config_dir, fs::Permissions::from_mode(0o300)).unwrap();
    let receipt = f.action(json!({"op":"set_global_shortcut","global_shortcut":"disabled"}));
    fs::set_permissions(&config_dir, mode).unwrap();
    assert_eq!(receipt.0, 400, "{receipt:?}");
    assert_eq!(receipt.1["committed"], true, "{receipt:?}");
    assert_eq!(receipt.1["durability"], "unverified", "{receipt:?}");
    assert_eq!(read_json(&f.config)["global_shortcut"], "disabled");
}

#[test]
fn hub_profile_save_reports_publication_and_directory_sync_separately() {
    use std::os::unix::fs::PermissionsExt;

    let mut f = Fixture::new(json!({"hubs":{"local":{"url":"local://","autoListen":false}}}));
    let config_dir = f.dir.join("profile");
    fs::create_dir(&config_dir).unwrap();
    let config = config_dir.join("config.json");
    fs::rename(&f.config, &config).unwrap();
    f.config = config;
    f.env
        .insert("CITO_CONFIG_PATH".into(), f.config.display().to_string());
    f.daemon(&[]);

    let original = fs::read(&f.config).unwrap();
    let mode = fs::metadata(&config_dir).unwrap().permissions();
    let save = |auto_listen| {
        f.action(json!({"op":"setup_save_hub","edit":true,
        "original_name":"local","auto_listen":auto_listen}))
    };
    let with_mode = |permissions| {
        fs::set_permissions(&config_dir, fs::Permissions::from_mode(permissions)).unwrap();
        let result = save(true);
        fs::set_permissions(&config_dir, mode.clone()).unwrap();
        result
    };

    // No write permission: staging/rename cannot publish.
    let (status, not_published) = with_mode(0o500);
    assert_eq!(status, 400, "{not_published}");
    assert_eq!(not_published["ok"], false, "{not_published}");
    assert_eq!(not_published["committed"], false, "{not_published}");
    assert!(not_published.get("durability").is_none(), "{not_published}");
    assert_eq!(fs::read(&f.config).unwrap(), original);

    // Search/write permit rename, but the real directory open for fsync fails.
    let (status, unverified) = with_mode(0o300);
    assert_eq!(status, 400, "{unverified}");
    assert_eq!(unverified["ok"], false, "{unverified}");
    assert_eq!(unverified["committed"], true, "{unverified}");
    assert_eq!(unverified["durability"], "unverified", "{unverified}");
    assert!(
        unverified["error"]
            .as_str()
            .unwrap()
            .contains("could not sync parent directory"),
        "{unverified}"
    );
    assert!(unverified.get("warning").is_none(), "{unverified}");
    assert_eq!(read_json(&f.config)["hubs"]["local"]["autoListen"], true);

    let (status, success) = save(false);
    assert_eq!(status, 200, "{success}");
    assert_eq!(success["ok"], true, "{success}");
    assert_eq!(success["committed"], true, "{success}");
    assert!(success.get("durability").is_none(), "{success}");
    assert_eq!(read_json(&f.config)["hubs"]["local"]["autoListen"], false);

    f.action_ok(
        json!({"op":"setup_save_hub","name":"personal","name_explicit":true,
        "config":{"url":"http://127.0.0.1:1","enabled":false,"authMode":"none"}}),
    );
    let rename =
        json!({"op":"setup_save_hub","edit":true,"original_name":"personal","name":"archive"});
    fs::set_permissions(&config_dir, fs::Permissions::from_mode(0o300)).unwrap();
    let (status, receipt) = f.action(rename.clone());
    let faulted = fs::read_to_string(&f.config);
    fs::set_permissions(&config_dir, mode).unwrap();
    let faulted: Value = serde_json::from_str(&faulted.unwrap()).unwrap();
    assert_eq!(status, 400, "{receipt}");
    assert_eq!(receipt["committed"], true, "{receipt}");
    assert_eq!(receipt["durability"], "unverified", "{receipt}");
    assert!(receipt.get("warning").is_none(), "{receipt}");
    assert_eq!(faulted["pending_hub_rename"]["to"], "archive");
    assert!(faulted["hubs"].get("personal").is_none());
    wait(|| read_json(&f.config).get("pending_hub_rename").is_none());
    assert_eq!(f.action_ok(rename)["committed"], true);
    let settled = read_json(&f.config);
    assert_eq!(settled["hubs"]["archive"], faulted["hubs"]["archive"]);
    assert!(settled["hubs"].get("personal").is_none());
}

#[test]
fn malformed_profile_preferences_are_rejected_by_cli_and_daemon_config_writes() {
    let f = Fixture::new(json!({}));
    let daemon = f.daemon(&[]);
    for (key, invalid, diagnostic) in [
        ("global_shortcut", json!(null), "global_shortcut"),
        (
            "global_shortcut",
            json!({"key_code":49,"modifiers":0}),
            "global_shortcut",
        ),
        (
            "global_shortcut",
            json!({"key_code":40,"modifiers":256}),
            "⌘K is reserved",
        ),
        ("launch_at_login", json!("true"), "launch_at_login"),
    ] {
        let raw = json!({key: invalid}).to_string();
        fs::write(&f.config, &raw).unwrap();
        let (ok, out, err) = f.command(NATIVE, &["status", "--json"], "");
        assert!(!ok && err.contains(diagnostic), "{out}\n{err}");
        let (status, rejected) =
            f.action(json!({"op":"setup_reorder_hub","hub":"local","direction":"up"}));
        assert_eq!(status, 400, "{rejected}");
        assert!(
            rejected["error"].as_str().unwrap().contains(diagnostic),
            "{rejected}"
        );
        assert_eq!(fs::read_to_string(&f.config).unwrap(), raw);
    }
    f.stop(daemon);
}

#[test]
fn shadowed_default_alias_agrees_across_cli_and_config_writes() {
    let initial = json!({
        "default_hub":"local", "defaultHub":"personal",
        "hubs":{"local":{"url":"local://"},"personal":{"url":"local://"}}
    });
    let f = Fixture::new(initial.clone());
    for (args, key) in [
        (&["setup", "--status", "--json"][..], "default_hub"),
        (&["status", "--json"][..], "hub"),
    ] {
        let (ok, out, err) = f.command(NATIVE, args, "");
        assert!(ok, "{args:?}: {out}\n{err}");
        let value: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value[key], "local", "{value}");
    }
    assert_eq!(read_json(&f.config), initial);
    f.action_ok(json!({"op":"setup_reorder_hub","hub":"local","direction":"up"}));
    let saved: Value = read_json(&f.config);
    assert_eq!(saved["default_hub"], "local");
    assert!(saved.get("defaultHub").is_none());
    assert!(saved["hubs"].get("personal").is_none());
    for invalid in [json!("missing"), json!(false)] {
        let mut raw = initial.clone();
        raw["defaultHub"] = invalid;
        fs::write(&f.config, raw.to_string()).unwrap();
        let (ok, out, err) = f.command(NATIVE, &["status", "--json"], "");
        assert!(!ok && err.contains("Invalid defaultHub"), "{out}\n{err}");
        let (ok, out, err) = f.command(NATIVE, &["setup", "--status", "--json"], "");
        let inspection: Value = serde_json::from_str(&out).unwrap();
        assert!(
            !ok && inspection["error"] == "Invalid defaultHub",
            "{out}\n{err}"
        );
    }
}

#[test]
fn dual_default_hub_aliases_allow_cli_removal_and_restart() {
    let f = Fixture::new(json!({
        "defaultHub":"work",
        "default_hub":"work",
        "hubs":{"local":{"url":"local://"},"work":{"url":"http://127.0.0.1:1"}}
    }));
    let (ok, out, err) = f.command(
        NATIVE,
        &["setup", "--remove-hub", "work", "--no-login-item", "--json"],
        "",
    );
    assert!(ok, "{out}\n{err}");
    let saved: Value = read_json(&f.config);
    assert_eq!(saved["default_hub"], "local");
    assert!(saved.get("defaultHub").is_none());
    assert!(saved["hubs"].get("work").is_none());
    let (ok, out, err) = f.command(NATIVE, &["setup", "--status", "--json"], "");
    assert!(ok, "{out}\n{err}");
    let inspection: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(inspection["default_hub"], "local");
    assert_eq!(inspection["hubs"]["local"]["url"], "local://");
    let daemon = f.daemon(&[]);
    let (status, snapshot) = f.action(json!({"op":"get_snapshot"}));
    assert_eq!(status, 200, "{snapshot}");
    assert_eq!(snapshot["hub"], "local");
    let (ok, out, err) = f.command(NATIVE, &["find", "--user", "absent", "--json"], "");
    assert!(ok, "{out}\n{err}");
    let found: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(found["ok"], true);
    assert_eq!(found["listeners"], json!([]));
    f.stop(daemon);
}
#[test]
fn reloading_disabled_defaults_selects_enabled_hubs_unless_overridden() {
    let f = Fixture::new(json!({"default_hub":"work","hubs":{"work":{"url":"local://"}}}));
    let meta = f.provider("delivered");
    let remote = Fixture::new(json!({}));
    let (_, remote_port) = remote.hub();
    let daemon = f.daemon(&[]);
    assert_eq!(f.snapshot()["hub"], "work");
    for (key, hubs, expected) in [
        (
            "default_hub",
            json!({"work":{"url":"http://127.0.0.1:1","enabled":false},"local":{"url":"local://"},"alpha":{"url":"http://127.0.0.1:3"}}),
            "local",
        ),
        (
            "defaultHub",
            json!({"work":{"url":"http://127.0.0.1:1","disabled":true},"local":{"url":"local://","enabled":false},"shared":{"url":format!("http://127.0.0.1:{remote_port}")},"zeta":{"url":"http://127.0.0.1:3"}}),
            "shared",
        ),
    ] {
        let mut config = json!({"hubs":hubs});
        config[key] = json!("work");
        fs::write(&f.config, config.to_string()).unwrap();
        let (status, snapshot) = f.action(json!({"op":"get_snapshot"}));
        assert_eq!(status, 200, "{snapshot}");
        assert_eq!(snapshot["hub"], expected);
        assert!(snapshot["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|h| h["enabled"] != false && h["name"] != "work"));
        assert!(snapshot["settings"]["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["name"] == "work" && h["enabled"] == false));
        let found = f.tool("cito_find", json!({"user":"absent"}), json!({}));
        assert_eq!(found["ok"], true, "{found}");
        assert_eq!(found["listeners"], json!([]));
        assert_eq!(fs::read_to_string(&f.config).unwrap(), config.to_string());
    }
    f.stop(daemon);
    // Seed the remote before the replacement daemon can cache its first sample.
    let id = "c_0123456789abcdef";
    rpc(
        remote_port,
        "kv_create",
        json!({"key":id,"data":{"listener_id":id,"public_id":"bob-0123456789abcdef","principal_id":"none#bob","owner_user":"bob","harness":"agent","session_id":"remote","scope":"workspace","state":"ACTIVE","binding_generation":1}}),
    );
    let overridden = f.daemon(&[("CITO_HUB", "work")]);
    assert_eq!(f.snapshot()["hub"], "work");
    let found = f.tool(
        "cito_find",
        json!({"query":"hub:shared","harness":"agent"}),
        json!({}),
    );
    assert_eq!(found["listeners"][0]["listener_id"], id);
    let inbox = f.tool("cito_inbox", json!({}), meta);
    assert_eq!(inbox["signals"], json!([]));
    let sent = f.tool(
        "cito_send",
        json!({"to":format!("shared:{id}"),"message":"Scoped message"}),
        json!({}),
    );
    assert!(sent["signal_id"].as_str().unwrap().starts_with("shared:"));
    f.stop(overridden);
}
#[test]
fn disabled_hub_alias_reenable_paths_activate_slots_across_restart() {
    let f = Fixture::new(json!({}));
    for op in ["setup_toggle_hub", "hub_action", "cli"] {
        let initial = json!({"defaultHub":"local","hubs":{
            "local":{"url":"local://","disabled":true},
            "work":{"url":"http://127.0.0.1:1","enabled":true,"disabled":true}
        }});
        fs::write(&f.config, initial.to_string()).unwrap();
        let daemon = f.daemon(&[]);
        let (status, snapshot) = f.action(json!({"op":"get_snapshot"}));
        assert_eq!(status, 200, "{snapshot}");
        for name in ["local", "work"] {
            let hub = snapshot["settings"]["hubs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|hub| hub["name"] == name)
                .unwrap();
            assert_eq!(hub["enabled"], false, "{op}: {hub}");
            assert_eq!(hub["status"], "disabled", "{op}: {hub}");
            assert_eq!(hub["capabilities"]["status"], hub["status"]);
            assert_eq!(hub["capabilities"]["auth_valid"], false);
            assert_eq!(hub["is_builtin"], name == "local");
            assert_eq!(hub["can_login"], false);
            assert!(hub["error"].is_null());
        }
        assert_eq!(snapshot["hubs"], json!([]));
        assert!(
            !snapshot["settings"]["channels"]
                .as_array()
                .unwrap()
                .is_empty(),
            "disabled local still exposes channel inventory"
        );
        let unavailable = f.tool_result(
            "cito_find",
            json!({"hub":"work","user":"absent"}),
            json!({}),
        );
        assert_eq!(unavailable["isError"], true, "{unavailable}");
        if op == "cli" {
            let (ok, out, err) = f.command(
                NATIVE,
                &["setup", "--enable-hub", "work", "--json", "--no-login-item"],
                "",
            );
            assert!(ok, "{out}\n{err}");
        } else {
            let (status, response) =
                f.action(json!({"op":op,"hub":"work","enabled":true,"action":"reconnect"}));
            assert_eq!(status, 200, "{op}: {response}");
        }
        let saved: Value = read_json(&f.config);
        assert_eq!(saved["hubs"]["work"]["enabled"], true, "{op}: {saved}");
        assert!(
            saved["hubs"]["work"].get("disabled").is_none(),
            "{op}: {saved}"
        );
        assert_eq!(saved["default_hub"], "work", "{op}: {saved}");
        assert!(saved.get("defaultHub").is_none());
        for restart in [false, true] {
            let running = if restart { f.daemon(&[]) } else { daemon };
            let (status, snapshot) = f.action(json!({"op":"get_snapshot"}));
            assert_eq!(status, 200, "{snapshot}");
            assert_eq!(snapshot["hub"], "work", "{op}: {snapshot}");
            let work = snapshot["settings"]["hubs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|hub| hub["name"] == "work")
                .unwrap();
            assert_eq!(work["enabled"], true, "{op}: {work}");
            let found = f.tool(
                "cito_find",
                json!({"hub":"work","user":"absent"}),
                json!({}),
            );
            assert_eq!(found["ok"], true, "{op}: {found}");
            assert_eq!(found["listeners"], json!([]));
            f.stop(running);
        }
    }
}
#[test]
fn disabled_hub_alias_saves_preserve_effective_enablement() {
    let f = Fixture::new(json!({"hubs":{"local":{"url":"local://"}}}));
    f.daemon(&[]);
    for (mut action, enabled) in [
        (json!({"disabled":true}), false),
        (json!({"enabled":true,"disabled":true}), false),
        (json!({"enabled":false,"disabled":false}), false),
        (json!({"enabled":true,"disabled":false}), true),
    ] {
        action["url"] = json!("http://127.0.0.1:1");
        action["op"] = json!("setup_save_hub");
        action["name"] = json!("work");
        action["name_explicit"] = json!(true);
        let (status, response) = f.action(action.clone());
        assert_eq!(status, 200, "{action}: {response}");
        let saved: Value = read_json(&f.config);
        assert_eq!(
            saved["hubs"]["work"]["enabled"], enabled,
            "{action}: {saved}"
        );
        assert!(
            saved["hubs"]["work"].get("disabled").is_none(),
            "{action}: {saved}"
        );
        let (status, snapshot) = f.action(json!({"op":"get_snapshot"}));
        assert_eq!(status, 200, "{snapshot}");
        let work = snapshot["settings"]["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|hub| hub["name"] == "work")
            .unwrap();
        assert_eq!(work["enabled"], enabled, "{action}: {work}");
        let result = f.tool_result(
            "cito_find",
            json!({"hub":"work","user":"absent"}),
            json!({}),
        );
        assert_eq!(result["isError"] == true, !enabled, "{action}: {result}");
    }
}
#[test]
fn editing_a_hub_url_drops_the_previous_endpoints_token() {
    let f = Fixture::new(json!({"hubs":{
        "local":{"url":"local://"},
        "work":{"url":"https://old.example.com","enabled":false,"authMode":"token","token":"old-token","autoListen":true}
    }}));
    let daemon = f.daemon(&[]);
    f.action_ok(json!({"op":"setup_save_hub","edit":true,"original_name":"work","url":"https://old.example.com"}));
    let config: Value = read_json(&f.config);
    assert_eq!(config["hubs"]["work"]["token"], "old-token");
    assert_eq!(config["hubs"]["work"]["autoListen"], true);
    f.action_ok(json!({"op":"setup_save_hub","edit":true,"original_name":"work","url":"https://new.example.com"}));
    let config: Value = read_json(&f.config);
    assert_eq!(config["hubs"]["work"]["url"], "https://new.example.com");
    assert_eq!(config["hubs"]["work"]["authMode"], "none");
    assert!(config["hubs"]["work"].get("token").is_none());
    f.stop(daemon);
}

#[test]
fn token_hub_spelling_edit_keeps_the_stream_listener_and_credentials() {
    let host = Fixture::new(json!({}));
    let upstream = port();
    host.spawn(
        NATIVE,
        &[
            "hub",
            "--bind",
            "127.0.0.1",
            "--port",
            &upstream.to_string(),
            "--data-dir",
            host.state.join("hub").to_str().unwrap(),
            "--auth",
            "token",
            "--token",
            "sample-token",
        ],
        &[],
    );
    wait(|| std::net::TcpStream::connect(("127.0.0.1", upstream)).is_ok());
    let f = Fixture::new(json!({}));
    let mount = f.spawn("python3", &["-u", "-c", r#"
import json, shutil, socket, socketserver, sys
class Mount(socketserver.StreamRequestHandler):
 def handle(self):
  first = self.rfile.readline().split()
  if len(first) != 3:
   return
  method, path, protocol = first
  headers = []
  length = 0
  while (line := self.rfile.readline()) not in (b'\r\n', b''):
   headers.append(line)
   if line.lower().startswith(b'content-length:'):
    length = int(line.split(b':', 1)[1])
  if not 0 <= length <= 65536: return
  request_body = self.rfile.read(length)
  if len(request_body) != length: return
  if path.endswith(b'/health'):
   sys.stdout.write(json.dumps({'op':'health','path':path.decode(),'authenticated':any(line.lower().startswith(b'authorization:') for line in headers)}) + '\n')
  if path == b'/team/health':
   body = json.dumps({'ok':True, 'auth_mode':'none'}).encode()
   self.wfile.write(b'HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: ' + str(len(body)).encode() + b'\r\n\r\n' + body)
   return
  if path not in (b'/team/%20/health', b'/team/%20/v1/rpc', b'/team/%20/v1/events'):
   self.wfile.write(b'HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n')
   return
  if path == b'/team/%20/v1/events':
   sys.stdout.write('{"op":"events"}\n')
  with socket.create_connection(('127.0.0.1', int(sys.argv[1])), timeout=5) as remote:
   remote.sendall(b' '.join((method, path[len(b'/team/%20'):], protocol)) + b'\r\n' + b''.join(headers) + b'\r\n' + request_body)
   with remote.makefile('rb', buffering=0) as source:
    try:
     shutil.copyfileobj(source, self.wfile)
    except OSError:
     pass
class Server(socketserver.ThreadingTCPServer):
 daemon_threads = True
with Server(('127.0.0.1', 0), Mount) as server:
 print(json.dumps({'op':'ready','port':server.server_address[1]}), flush=True)
 server.serve_forever()
"#, &upstream.to_string()], &[]);
    let mount_port = bound_fixture_port(&f, mount);
    let team = format!("http://127.0.0.1:{mount_port}/team");
    let raw = format!("{team}/ ");
    let endpoint = format!("{team}/%20");
    fs::write(
        &f.config,
        json!({"default_hub":"work","hubs":{"work":{
            "url":raw,"authMode":"token","token":"sample-token"
        }}})
        .to_string(),
    )
    .unwrap();
    let meta = f.provider("delivered_unconfirmed");
    let daemon = f.daemon(&[]);
    let target = f.tool(
        "cito_listen",
        json!({"hub":"work","scope":"workspace","about":"Review requests"}),
        meta.clone(),
    );
    let node = target["canonical_listener_id"].as_str().unwrap();
    let db = f.db("state.sqlite");
    let listener = || {
        db.query("SELECT status,binding_generation,hub_url FROM local_listeners WHERE hub='work' AND listener_id=?", &[json!(node)]).unwrap()[0].clone()
    };
    let work = |group: &Value| {
        group
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "work")
            .unwrap()
            .clone()
    };
    wait(|| f.frames_for(mount, "events").next().is_some());
    wait(|| work(&f.snapshot()["hubs"])["capabilities"]["sse_live"] == true);
    let stream_count = f.frames_for(mount, "events").count();
    let binding = listener();
    assert_eq!(binding["status"], "ACTIVE");
    assert_eq!(binding["hub_url"], raw);
    // Credential changes verify the token at the precise saved path; trust edits do not rediscover it.
    let (_, rejected) = f.action(
        json!({"op":"setup_save_hub","edit":true,"original_name":"work","token":"replacement"}),
    );
    assert_eq!(
        rejected["error"],
        "UNAUTHORIZED: Shared access token was rejected by this Hub."
    );
    let health_reads = f.frames_for(mount, "health").count();
    let (ok, out, err) = f.command(
        NATIVE,
        &["setup", "--hub", "work", "--trust", "trusted"],
        "",
    );
    assert!(ok, "{out} {err}");
    for trust in ["trusted", "untrusted"] {
        if trust == "untrusted" {
            f.action_ok(json!({"op":"setup_save_hub","edit":true,"original_name":"work","trust":trust,"trust_url":raw}));
        }
        let saved = &read_json(&f.config)["hubs"]["work"];
        assert_eq!(saved["url"], raw);
        assert_eq!(saved["token"], "sample-token");
        assert_eq!(saved["trust"], trust);
        assert_eq!(work(&f.snapshot()["hubs"])["endpoint"], endpoint);
        assert_eq!(listener(), binding);
        assert_eq!(f.frames_for(mount, "events").count(), stream_count);
        assert_eq!(f.frames_for(mount, "health").count(), health_reads);
        let last_health = f.frames_for(mount, "health").last().unwrap();
        assert_eq!(last_health["path"], "/team/%20/health");
        assert_eq!(last_health["authenticated"], false);
    }
    let send = || {
        f.tool(
            "cito_send",
            json!({"hub":"work","to":node,"message":"Same destination","idempotency_key":"review"}),
            json!({}),
        )
    };
    let receipt = send();
    let signal_id = receipt["signal_id"].as_str().unwrap();
    assert!(!signal_id.is_empty(), "{receipt}");
    for url in [format!("{endpoint}/"), format!("{endpoint}//")] {
        f.action_ok(json!({"op":"setup_save_hub","edit":true,"original_name":"work","config":{"url":url,"token":"","trust":"trusted","trust_url":endpoint}}));
        let saved = &read_json(&f.config)["hubs"]["work"];
        assert_eq!(saved["token"], "sample-token", "{url}");
        assert_eq!(saved["trust"], "trusted", "{url}");
        assert!(saved.get("trust_url").is_none(), "{url}");
        let snapshot = f.snapshot();
        for hub in [work(&snapshot["hubs"]), work(&snapshot["settings"]["hubs"])] {
            assert_eq!(hub["url"], url);
            assert_eq!(hub["endpoint"], endpoint, "{url}");
            assert_eq!(hub["capabilities"]["sse_live"], true, "{url}");
        }
        let mut expected = binding.clone();
        expected["hub_url"] = saved["url"].clone();
        assert_eq!(listener(), expected, "{url}");
        wait(|| {
            f.rows("SELECT hub_url FROM local_signals WHERE hub='work'") == [json!({"hub_url":url})]
        });
        assert_eq!(send()["signal_id"], signal_id, "{url}");
        assert_eq!(f.frames_for(mount, "events").count(), stream_count, "{url}");
    }
    f.stop(daemon);
    let saved_url = read_json(&f.config)["hubs"]["work"]["url"].clone();
    let overridden = f.daemon(&[("CITO_HUB_URL", &endpoint)]);
    assert_eq!(listener()["hub_url"], saved_url);
    f.tool(
        "cito_listen",
        json!({"hub":"work","scope":"workspace","about":"Override registration"}),
        meta,
    );
    assert_eq!(listener()["hub_url"], saved_url);
    f.stop(overridden);
    f.daemon(&[]);
    assert_eq!(listener()["status"], "ACTIVE");
    let distinct = format!("{team}/");
    f.action_ok(json!({"op":"setup_save_hub","edit":true,"original_name":"work","natsUrl":raw,"trust":"trusted","trust_url":endpoint}));
    assert_eq!(
        f.frames_for(mount, "health").last().unwrap()["path"],
        "/team/health"
    );
    let saved = &read_json(&f.config)["hubs"]["work"];
    assert!(saved.get("token").is_none());
    assert!(saved.get("trust_url").is_none());
    assert_eq!(saved["trust"], "untrusted");
    assert_eq!(listener()["status"], "FENCED_INACTIVE");
    let snapshot = f.snapshot();
    for hub in [work(&snapshot["hubs"]), work(&snapshot["settings"]["hubs"])] {
        assert_eq!(hub["url"], distinct);
        assert_eq!(hub["endpoint"], team);
    }
}

#[test]
fn offline_trust_edit_rejects_an_unjoinable_saved_hub() {
    let f = Fixture::new(json!({"hubs":{"work":{"url":"http://127.0.0.1:4291 ","enabled":false}}}));
    let before = fs::read(&f.config).unwrap();
    let (ok, out, err) = f.command(
        NATIVE,
        &["setup", "--hub", "work", "--trust", "trusted"],
        "",
    );
    // The CLI presents the underlying join error without the protocol prefix.
    assert!(!ok && err.contains("invalid port number"), "{out} {err}");
    assert_eq!(fs::read(&f.config).unwrap(), before);
}

#[test]
fn hub_saves_reject_invalid_candidates_without_poisoning_daemon() {
    let f = Fixture::new(json!({"hubs":{"local":{"url":"local://"}}}));
    let daemon = f.daemon(&[]);
    let before = fs::read(&f.config).unwrap();
    let invalid = [
        json!({"user":"alice smith"}),
        json!({"user":""}),
        json!({"user":"a".repeat(65)}),
        json!({"user":"alice@work"}),
        json!({"user":42}),
        json!({"user":false}),
        json!({"user":[]}),
        json!({"user":{}}),
        json!({"authMode":"token"}),
        json!({"authMode":"token","token":"   "}),
        json!({"authMode":"token","token":42}),
        json!({"authMode":"none","token":null}),
        json!({"authMode":"none","token":true}),
        json!({"authMode":"oidc","client_id":"client"}),
        json!({"authMode":"oidc","issuer":"http://id.example.com","client_id":"client"}),
        json!({"authMode":"oidc","issuer":"https://id.example.com?query=1","client_id":"client"}),
        json!({"authMode":"oidc","issuer":42,"client_id":"client"}),
        json!({"authMode":"oidc","issuer":"https://id.example.com"}),
        json!({"authMode":"oidc","issuer":"https://id.example.com","client_id":"   "}),
        json!({"authMode":"oidc","issuer":"https://id.example.com","clientId":42}),
        json!({"authMode":"oidc","issuer":"https://id.example.com","clientId":"client","scopes":"openid"}),
        json!({"authMode":"oidc","issuer":"https://id.example.com","clientId":"client","scopes":["profile"]}),
        json!({"authMode":"oidc","issuer":"https://id.example.com","clientId":"client","scopes":["openid","invalid scope"]}),
        json!({"authMode":"oidc","issuer":"https://id.example.com","clientId":"client","redirectPort":65536}),
    ];
    for fields in &invalid {
        let mut action = json!({"op":"setup_save_hub","name":"work","name_explicit":true,"url":"http://127.0.0.1:1","auth_mode":"none","set_default":true});
        action
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let (status, response) = f.action(action.clone());
        assert_eq!(status, 400, "{action}: {response}");
        assert!(
            response["error"]
                .as_str()
                .unwrap()
                .starts_with("INVALID_INPUT:"),
            "{response}"
        );
        assert_eq!(fs::read(&f.config).unwrap(), before, "{action}");
        let (status, snapshot) = f.action(json!({"op":"get_snapshot"}));
        assert_eq!(status, 200, "{snapshot}");
        assert_eq!(snapshot["hub"], "local");
        assert_eq!(snapshot["activity"], json!([]));
        assert_eq!(snapshot["unread_count"], 0);
    }
    for user in [
        Value::Null,
        json!("a"),
        json!("Alice.Smith_1-"),
        json!("a".repeat(64)),
    ] {
        let (status, response) = f.action(
            json!({"op":"setup_save_hub","name":"work","name_explicit":true,"url":"http://127.0.0.1:1","auth_mode":"none","user":user}),
        );
        assert_eq!(status, 200, "{response}");
        let config: Value = read_json(&f.config);
        assert_eq!(config["hubs"]["work"]["user"], user);
    }
    for fields in [
        json!({"authMode":"token","token":"test-token"}),
        json!({"authMode":"oidc","issuer":"https://id.example.com","client_id":"client","scopes":["openid","profile"]}),
        json!({"authMode":"oidc","issuer":"https://id.example.com","clientId":"client","redirectPort":0}),
        json!({"authMode":"oidc","oidcIssuer":"https://id.example.com","oidcClientId":"client","oidcScopes":["openid"]}),
    ] {
        let mut cfg = fields.clone();
        cfg["url"] = json!("http://127.0.0.1:1");
        cfg["enabled"] = json!(false);
        let (status, response) = f
            .action(json!({"op":"setup_save_hub","name":"work","name_explicit":true,"config":cfg}));
        assert_eq!(status, 200, "{response}");
        let config: Value = read_json(&f.config);
        for (key, value) in fields.as_object().unwrap() {
            let canonical = match key.as_str() {
                "client_id" | "oidcClientId" => "clientId",
                "oidcIssuer" => "issuer",
                "oidcScopes" => "scopes",
                "redirect_port" | "oidcRedirectPort" => "redirectPort",
                "auth_mode" | "auth" => "authMode",
                key => key,
            };
            assert_eq!(&config["hubs"]["work"][canonical], value);
        }
        for key in [
            "client_id",
            "oidcIssuer",
            "oidcClientId",
            "oidcScopes",
            "redirect_port",
            "oidcRedirectPort",
            "auth_mode",
            "auth",
            "request_id",
        ] {
            assert!(config["hubs"]["work"].get(key).is_none());
        }
        let (ok, out, err) = f.command(NATIVE, &["setup", "--status", "--json"], "");
        assert!(ok, "{fields}: {err}");
        let inspection: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(inspection["hubs"]["work"]["authMode"], fields["authMode"]);
        assert_eq!(inspection["hubs"]["work"]["enabled"], false);
        let (ok, out, err) = f.command(NATIVE, &["find", "--user", "absent", "--json"], "");
        assert!(ok, "{fields}: {err}");
        let found: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(found["ok"], true);
        assert_eq!(found["listeners"], json!([]));
    }
    f.stop(daemon);
    f.daemon(&[]);
    f.action_ok(json!({"op":"set_auto_listen","hub":"local","enabled":false}));
    let config: Value = read_json(&f.config);
    assert_eq!(config["hubs"]["local"]["autoListen"], false);
}
