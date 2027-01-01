use super::{
    host_hub::{advertised_hub_hosts, tailscale_host_from_status},
    mcp::{default_session_title, SendMode},
    projection::{address_peers, sender_display_address},
    ui_ipc::resolve_ui_binary,
    *,
};
use base64::Engine;
use std::io::{BufReader, Read, Write};
use std::net::{IpAddr, TcpStream};
use std::sync::mpsc;

use crate::core::{
    auth::HubAuth,
    hub::{TestDirectory, TestEngine},
    primitives::UNRESOLVED_HUB_URL_ERROR,
};

impl DaemonService {
    pub(super) fn retire_id(&self, hub: &str, id: &str, reason: &str) -> Result<bool, String> {
        self.access.retire_captured(hub, id, reason)
    }
}

fn test_config(dir: &TestDirectory) -> NativeConfig {
    NativeConfig {
        state_dir: dir.join("state"),
        config_path: dir.join("config.json"),
        home_dir: dir.join("home"),
        daemon_port: 0,
        user: "alice".into(),
        default_hub: "local".into(),
    }
}

fn http_endpoint(config: &NativeConfig) -> Result<(http_actions::HttpEndpoint, String), String> {
    let endpoint = http_actions::HttpEndpoint::publish(config)?;
    let secret = crate::plugins::read_loopback_secret(&config.state_dir)?.unwrap();
    Ok((
        endpoint,
        format!("{}: {secret}\r\n", crate::plugins::LOOPBACK_AUTH_HEADER),
    ))
}

fn test_plugins(plugins: Vec<crate::plugins::PluginDescriptor>) -> LoadedPlugins {
    LoadedPlugins {
        plugins,
        rejected_ids: Default::default(),
    }
}

fn script_plugin(
    dir: &TestDirectory,
    script: &std::path::Path,
) -> crate::plugins::PluginDescriptor {
    crate::plugins::PluginDescriptor {
        id: "fixture".into(),
        kind: "agent".into(),
        display_name: "Fixture".into(),
        surfaces: None,
        tier: "test".into(),
        order: 0,
        sf_symbol: "terminal".into(),
        tint: "blue".into(),
        cli_flag: false,
        pid_bound: false,
        auto_listen: Default::default(),
        plugin_dir: dir.to_path_buf(),
        is_builtin: false,
        command: vec![
            "/usr/bin/python3".into(),
            script.to_string_lossy().into_owned(),
        ],
        channel_env: None,
        fields: vec![],
        post_setup_hint: None,
        post_disconnect_hint: None,
        reload_hint: None,
        reload_command: None,
        caller_env: vec![],
        launcher_env_keys: Default::default(),
        process_matchers: vec![],
        channel: Default::default(),
    }
}

pub(super) fn serve_responses<const N: usize>(
    listener: TcpListener,
    responses: [(u16, Value); N],
) -> thread::JoinHandle<Result<(), String>> {
    test_worker(move || {
        for (status, body) in responses {
            let mut stream = crate::core::http_boundary::accept_test_client(&listener)?;
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .map_err(|e| e.to_string())?;
            let mut reader = BufReader::new(&stream);
            let head =
                crate::core::http_boundary::read_head(&mut reader, 16384).map_err(|(_, e)| e)?;
            reader
                .read_exact(&mut vec![0; head.length])
                .map_err(|e| e.to_string())?;
            respond(&mut stream, status, &body);
        }
        Ok(())
    })
}

struct TestService(Option<DaemonService>);
impl TestService {
    fn open(config: &NativeConfig, plugins: &LoadedPlugins) -> Result<Self, String> {
        DaemonService::open(config, plugins).map(|service| Self(Some(service)))
    }
    fn local() -> Result<(TestDirectory, Self), String> {
        let dir =
            TestDirectory(std::env::temp_dir().join(format!("cito-daemon-{}", random_uuid_v4())));
        let config = profile_config(&dir, json!({}));
        let service = Self::open(&config, &test_plugins(vec![]))?;
        Ok((dir, service))
    }
    fn replace_slot(&mut self, client: HubClient) {
        if let Some(old) = self.slots.insert(client.name.clone(), client) {
            old.close();
        }
        self.sync_activity_authorities().unwrap();
    }
    fn into_inner(mut self) -> DaemonService {
        self.0.take().unwrap()
    }
}
impl std::ops::Deref for TestService {
    type Target = DaemonService;
    fn deref(&self) -> &Self::Target {
        self.0.as_ref().unwrap()
    }
}
impl std::ops::DerefMut for TestService {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0.as_mut().unwrap()
    }
}
impl Drop for TestService {
    fn drop(&mut self) {
        if let Some(service) = self.0.as_mut() {
            service.shutdown();
        }
    }
}

struct ServiceCleanup {
    service: Arc<Mutex<DaemonService>>,
}
impl Drop for ServiceCleanup {
    fn drop(&mut self) {
        self.service
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .shutdown();
    }
}

#[test]
fn reopen_ui_waits_for_attachment_and_preserves_the_request() -> Result<(), String> {
    let (_dir, service) = TestService::local()?;
    let owner = Mutex::new(service.into_inner());
    let result = thread::scope(|scope| -> Result<(), String> {
        let launch = owner.lock().unwrap().companion.launch.clone();
        let waiter = scope.spawn(|| {
            http_actions::reopen_ui(&owner, Some(&json!(42)), None, Some(Duration::from_secs(3)))
        });
        let limit = Instant::now() + Duration::from_secs(2);
        while !launch.requested.load(Ordering::Acquire) {
            assert!(Instant::now() < limit, "reopen did not request a UI launch");
            thread::yield_now();
        }
        let mailbox = Arc::new(UiMailbox::default());
        owner.lock().unwrap().set_ui(mailbox.clone());
        let next_reopen = |mailbox: &UiMailbox| loop {
            let frame: Value = serde_json::from_slice(&mailbox.next().unwrap()).unwrap();
            if frame["op"] == "reopen_ui" {
                break frame;
            }
        };
        let frame = next_reopen(&mailbox);
        assert_eq!(frame["request_id"], 42);
        assert!(!waiter.is_finished());
        mailbox.acknowledge_reopen(frame["reopen_id"].as_str().unwrap());
        assert_eq!(waiter.join().unwrap()?, json!({"ok":true}));

        let waiter = scope
            .spawn(|| http_actions::reopen_ui(&owner, None, None, Some(Duration::from_secs(3))));
        let pending = next_reopen(&mailbox);
        owner.lock().unwrap().set_ui(Arc::new(UiMailbox::default()));
        mailbox.acknowledge_reopen(pending["reopen_id"].as_str().unwrap());
        assert_eq!(
            waiter.join().unwrap().unwrap_err(),
            "UNAVAILABLE: UI is not connected"
        );
        // Neither disabled UI nor an elapsed deadline may deliver to a late mailbox.
        for wait in [None, Some(Duration::ZERO)] {
            assert_eq!(
                http_actions::reopen_ui(&owner, None, None, wait).unwrap_err(),
                "UNAVAILABLE: UI is not connected"
            );
        }
        owner.lock().unwrap().disconnect_ui();
        assert_eq!(
            http_actions::reopen_ui(&owner, None, None, Some(Duration::from_millis(10)))
                .unwrap_err(),
            "UNAVAILABLE: UI is not connected"
        );
        Ok(())
    });
    owner.lock().unwrap().shutdown();
    assert_eq!(
        http_actions::reopen_ui(&owner, None, None, None).unwrap_err(),
        "Shutting down"
    );
    result
}

#[test]
fn oversized_and_malformed_companion_queries_reject_and_resume_at_the_next_frame(
) -> Result<(), String> {
    let (dir, service) = TestService::local()?;
    let service = Arc::new(Mutex::new(service.into_inner()));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    let script = dir.join("query-ui");
    fs::write(
        &script,
        r#"#!/usr/bin/python3
import json, signal, sys
signal.alarm(5)
print(json.dumps(dict(op='query_directory', query='x' * 1048576, request_id='over-limit')))
print('{')
print(json.dumps(dict(op='query_directory', mode='activity', request_id='next')), flush=True)
errors = []
for line in sys.stdin:
    frame = json.loads(line)
    if frame['op'] == 'error':
        assert frame['committed'] is False
        errors.append(frame['error_code'])
    if frame.get('request_id') == 'next':
        assert frame['op'] == 'directory' and errors == ['RESOURCE_LIMIT', 'INVALID_INPUT']
        sys.exit(0)
sys.exit(1)
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let mut ui = ui_ipc::spawn_ui_binary(service, &script).ok_or("Cannot start test UI")?;
    let status = ui.child.wait().unwrap();
    ui.reader.join().unwrap();
    ui.writer.join().unwrap();
    assert!(status.success(), "{status}");
    Ok(())
}

fn in_quit_test_child(hub_url: Option<&str>) -> Result<bool, String> {
    // Shutdown and the endpoint override are both process-wide.
    if std::env::var_os("CITO_QUIT_CHILD").is_some() {
        return Ok(true);
    }
    let test = std::thread::current();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", test.name().unwrap(), "--nocapture"])
        .env("CITO_QUIT_CHILD", "1");
    if let Some(url) = hub_url {
        child.env("CITO_HUB_URL", url);
    }
    let output = child.output().map_err(|e| e.to_string())?;
    assert!(
        output.status.success(),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    Ok(false)
}

#[test]
fn quit_survives_settings_eof_and_override_preserves_the_saved_profile() -> Result<(), String> {
    if !in_quit_test_child(Some("http://127.0.0.1:1"))? {
        return Ok(());
    }
    let dir = TestDirectory(std::env::temp_dir().join(format!("cito-quit-{}", random_uuid_v4())));
    let config = profile_config(
        &dir,
        json!({"default_hub":"work","hubs":{"work":{"url":"http://127.0.0.1:2"}}}),
    );
    let service = TestService::open(&config, &test_plugins(vec![]))?;
    let settings = service.settings();
    let work = settings["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["name"] == "work")
        .unwrap();
    assert_eq!(work["saved_url"], "http://127.0.0.1:2");
    assert_eq!(work["url"], "http://127.0.0.1:1");
    let service = Arc::new(Mutex::new(service.into_inner()));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    let script = dir.join("exiting-ui");
    fs::write(&script, "#!/bin/sh\nprintf '%s\\n' '{\"op\":\"open_settings\",\"hub\":\"work\"}' '{\"op\":\"quit\"}'\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(!shutdown_requested());
    let mut ui = ui_ipc::spawn_ui_binary(service.clone(), &script).ok_or("Cannot start test UI")?;
    ui.child.wait().unwrap();
    ui.reader.join().unwrap();
    ui.writer.join().unwrap();
    assert!(shutdown_requested());
    Ok(())
}

#[test]
fn quit_legacy_accepts_closed_outbound_mailbox_only_for_active_generation() -> Result<(), String> {
    if !in_quit_test_child(None)? {
        return Ok(());
    }
    let (_dir, service) = TestService::local()?;
    let service = Arc::new(Mutex::new(service.into_inner()));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    let attach = |mailbox: &Arc<UiMailbox>| {
        let mut s = service.lock().unwrap();
        s.set_ui(mailbox.clone());
        s.companion.generation
    };
    let old = Arc::new(UiMailbox::default());
    let stale = attach(&old);
    let mailbox = Arc::new(UiMailbox::default());
    let active = attach(&mailbox);
    let legacy = json!({"op":"quit"});
    let replaced = Some("UI connection replaced".to_owned());
    assert_eq!(
        ui_ipc::admit_quit(&service, &mailbox, stale, &legacy).err(),
        replaced
    );

    // Writer EPIPE closes outbound delivery without disconnecting the reader.
    mailbox.close();
    assert_eq!(
        ui_ipc::admit_quit(&service, &old, stale, &legacy).err(),
        replaced
    );
    let modern = json!({"op":"quit", "request_id":"quit", "deadline_uptime_ns":1});
    assert_eq!(
        ui_ipc::admit_quit(&service, &mailbox, active, &modern).err(),
        replaced
    );
    assert!(!shutdown_requested());
    assert!(matches!(
        ui_ipc::admit_quit(&service, &mailbox, active, &legacy)?,
        ui_ipc::QuitAdmission::Legacy
    ));
    assert!(shutdown_requested());
    Ok(())
}

#[test]
fn reopen_fails_when_spawned_companion_never_reads_stdin() -> Result<(), String> {
    let (dir, service) = TestService::local()?;
    let service = Arc::new(Mutex::new(service.into_inner()));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    let script = dir.join("stalled-ui");
    // Model a pipe descriptor temporarily inheritable while another worker spawns codesign.
    let (pipe, _reader) = std::os::unix::net::UnixStream::pair().unwrap();
    let fd = std::os::fd::AsRawFd::as_raw_fd(&pipe);
    assert_eq!(unsafe { libc::fcntl(fd, libc::F_SETFD, 0) }, 0);
    fs::write(
        &script,
        format!("#!/bin/sh\n[ \"$#:$1\" = '1:--daemon-stdio' ] && [ ! -S /dev/fd/{fd} ] || exit 1\nexec /bin/sleep 30\n"),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let mut ui = ui_ipc::spawn_ui_binary(service.clone(), &script).ok_or("Cannot start test UI")?;
    let result = http_actions::reopen_ui(&service, None, None, Some(Duration::from_millis(50)));
    let running = ui.child.try_wait().unwrap().is_none();
    let _ = ui.child.kill();
    ui.child.wait().unwrap();
    ui.reader.join().unwrap();
    ui.writer.join().unwrap();
    assert!(running);
    assert_eq!(result.unwrap_err(), "UNAVAILABLE: UI is not connected");
    Ok(())
}

#[test]
fn composer_prearm_failures_settle_once() -> Result<(), String> {
    let dir = TestDirectory(std::env::temp_dir().join(format!("cito-prearm-{}", random_uuid_v4())));
    fs::create_dir_all(dir.join("home")).map_err(|e| e.to_string())?;
    let config = test_config(&dir);
    fs::write(&config.config_path, "{}").unwrap();
    let service = Arc::new(Mutex::new(DaemonService::open(
        &config,
        &test_plugins(vec![]),
    )?));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    let open = json!({"op":"open_directory","mode":"activity"});
    http_actions::dispatch_action(&service, &open, None)?;
    for generation in [None, Some(u64::MAX)] {
        fs::write(&config.config_path, "{").unwrap();
        {
            let mailbox = Arc::new(UiMailbox::default());
            service.lock().unwrap().companion.mailbox = Some(mailbox.clone());
            assert!(http_actions::dispatch_action(
                &service,
                &json!({"op":"send_signal","request_id":"composer"}),
                generation
            )
            .is_err());
            let mut count = 0;
            while !mailbox.pending.lock().unwrap().is_empty() {
                let frame: Value = serde_json::from_slice(&mailbox.next().unwrap()).unwrap();
                assert_ne!(frame["op"], "error", "{frame}");
                if frame["op"] == "composer_result" {
                    count += 1;
                    assert_eq!(frame["ok"], false);
                    assert_eq!(frame["committed"], false);
                    assert_eq!(frame["authority_changed"], generation.is_some());
                    assert_eq!(frame["source_op"], "send_signal");
                    assert_eq!(frame["request_id"], "composer");
                    assert!(frame["error"].is_string());
                }
            }
            assert_eq!(count, 1);
        }
    }
    http_actions::dispatch_action(&service, &json!({"op":"close_directory"}), None)?;
    let mailbox = Arc::new(UiMailbox::default());
    service.lock().unwrap().companion.mailbox = Some(mailbox.clone());
    assert!(http_actions::dispatch_action(&service, &json!({"op":"send_signal"}), None).is_err());
    let mut banners = 0;
    while !mailbox.pending.lock().unwrap().is_empty() {
        let frame: Value = serde_json::from_slice(&mailbox.next().unwrap()).unwrap();
        if frame["op"] == "error" {
            banners += 1;
            assert!(frame["error"].is_string());
            assert!(frame.get("source_op").is_none());
        }
    }
    assert_eq!(banners, 1);
    Ok(())
}

#[test]
fn login_request_rejection_preserves_existing_hub_diagnostic() -> Result<(), String> {
    let (_dir, service) = TestService::local()?;
    service.mutate_config(|raw| {
        raw["hubs"]["work"] = json!({"url":"https://hub.example.com","authMode":"oidc",
            "issuer":"https://id.example.com","clientId":"client","enabled":false});
        Ok(())
    })?;
    let service = Arc::new(Mutex::new(service.into_inner()));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    for (hub, code) in [("local", "INVALID_INPUT:"), ("work", "HUB_DISABLED:")] {
        service
            .lock()
            .unwrap()
            .set_hub_error(hub, "Existing diagnostic".into(), false);
        let error = http_actions::dispatch_action(
            &service,
            &json!({"op":"hub_action",
            "action":"login","hub":hub,"login_mode":"headless","session":"a".repeat(32)}),
            None,
        )
        .unwrap_err();
        assert!(error.starts_with(code), "{error}");
        assert_eq!(
            service.lock().unwrap().hub_error(hub),
            Some(("Existing diagnostic", false))
        );
    }
    Ok(())
}

#[test]
fn companion_sign_in_enables_the_disabled_profile_before_discovery() -> Result<(), String> {
    let (_dir, service) = TestService::local()?;
    // A real loopback Hub rejects discovery for both the cancelled background
    // recovery and the interactive attempt. Neither can open a browser.
    let issuer =
        service
            .local
            .start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
    let url = format!("http://{}", issuer.address);
    service.mutate_config(|raw| {
        raw["hubs"]["work"] = json!({"url":"http://127.0.0.1:1","authMode":"oidc","issuer":url,"clientId":"client","enabled":false});
        Ok(())
    })?;
    let service = Arc::new(Mutex::new(service.into_inner()));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    let generation = {
        let mut guard = service.lock().unwrap();
        guard.reload_slots()?;
        guard.profile_generation("work").unwrap()
    };
    let login = |expected: &str| {
        http_actions::dispatch_action(
            &service,
            &json!({"op":"hub_action","action":"login","hub":"work","expected_profile_generation":expected}),
            None,
        )
    };
    assert!(login("stale").unwrap_err().starts_with("STALE_GENERATION:"));
    assert_eq!(
        service.lock().unwrap().raw_config()?["hubs"]["work"]["enabled"],
        false
    );
    let error = login(&generation).unwrap_err();
    assert!(error.starts_with("AUTH_UNAVAILABLE:"), "{error}");
    assert_eq!(
        service.lock().unwrap().raw_config()?["hubs"]["work"]["enabled"],
        true
    );
    Ok(())
}

#[test]
fn ui_login_keeps_ingress_profile_while_worker_waits_for_service() -> Result<(), String> {
    queued_login_race(false, false)
}

#[test]
fn ui_login_yields_to_committed_control_disable() -> Result<(), String> {
    queued_login_race(true, true)?;
    // A second Disable still supersedes a queued sign-in: the profile bytes
    // alone cannot distinguish these requests from a subsequent explicit login.
    queued_login_race(false, true)
}

fn queued_login_race(enabled: bool, disable: bool) -> Result<(), String> {
    let (dir, service) = TestService::local()?;
    let config_path = service.config.config_path.clone();
    let issuer = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", issuer.local_addr().unwrap());
    service.mutate_config(|raw| {
        raw["hubs"]["work"] =
            json!({"url":"http://127.0.0.1:1","authMode":"oidc","issuer":url,"clientId":"first","enabled":enabled});
        Ok(())
    })?;
    let service = Arc::new(Mutex::new(service.into_inner()));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    let control = TcpListener::bind("127.0.0.1:0").unwrap();
    let script = dir.join("ui.py");
    fs::write(&script, format!(r#"#!/usr/bin/python3
import json, socket, sys
with socket.create_connection(('127.0.0.1', {}), timeout=5) as control:
    assert control.recv(1) == b'!'
    for rid in ('first', 'duplicate'):
        print(json.dumps(dict(op='hub_action', action='login', hub='work', request_id=rid)), flush=True)
    for line in sys.stdin:
        rid = json.loads(line).get('request_id')
        if rid in ('duplicate', 'first'):
            control.sendall(line.encode())
            if rid == 'first': break
"#, control.local_addr().unwrap().port())).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let mut ui = ui_ipc::spawn_ui_binary(service.clone(), &script).ok_or("Cannot start test UI")?;
    let result = (|| -> Result<Value, String> {
        let stream = crate::core::http_boundary::accept_test_client(&control)?;
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .map_err(|e| e.to_string())?;
        let mut reader = BufReader::new(stream);
        let receipt = |reader: &mut BufReader<TcpStream>| -> Result<Value, String> {
            let mut line = String::new();
            std::io::BufRead::read_line(reader, &mut line).map_err(|e| e.to_string())?;
            serde_json::from_str(&line).map_err(|e| e.to_string())
        };
        let mut ingress = || {
            reader
                .get_mut()
                .write_all(b"!")
                .map_err(|e| e.to_string())?;
            let duplicate = receipt(&mut reader)?;
            if duplicate["request_id"] != "duplicate" || duplicate["coalesced"] != true {
                return Err(format!("Expected coalescing at ingress: {duplicate}"));
            }
            Ok(())
        };
        if disable {
            let http = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = http.local_addr().unwrap();
            let (endpoint, auth) = http_endpoint(&service.lock().unwrap().config)?;
            thread::scope(|threads| -> Result<(), String> {
                let shared = service.clone();
                threads.spawn(move || {
                    let stream = crate::core::http_boundary::accept_test_client(&http).unwrap();
                    http_actions::handle_http(stream, shared, &endpoint);
                });
                let disable = crate::core::config::with_config_lock(&config_path, || {
                    let request = threads.spawn(move || {
                        let mut client = TcpStream::connect(address).unwrap();
                        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                        let body = json!({"op":"setup_toggle_hub","hub":"work","enabled":false}).to_string();
                        write!(client, "POST /control HTTP/1.1\r\nHost: {address}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
                        crate::plugins::read_http_response(&mut client)
                    });
                    // Disable holds service until it can publish under the config
                    // lock. The UI reader can still capture the old profile.
                    let deadline = Instant::now() + Duration::from_secs(3);
                    while service.try_lock().is_ok() {
                        assert!(Instant::now() < deadline, "Disable did not take service");
                        thread::yield_now();
                    }
                    if enabled {
                        // Only the pre-disable reload can start this background
                        // discovery; drain it before the UI sends either request.
                        serve_responses(issuer.try_clone().unwrap(), [(200, json!({}))])
                            .join()
                            .unwrap()?;
                    }
                    ingress()?;
                    Ok(request)
                })?
                .join()
                .unwrap()?;
                assert_eq!(disable.status, 200, "{}", disable.body);
                assert_eq!(
                    serde_json::from_str::<Value>(&disable.body).unwrap()["committed"],
                    true
                );
                Ok(())
            })?;
        } else {
            let guard = service.lock().unwrap();
            ingress()?;
            guard.mutate_config(|raw| {
                raw["hubs"]["work"]["clientId"] = json!("second");
                Ok(())
            })?;
        }
        receipt(&mut reader)
    })();
    let _ = ui.child.kill();
    let _ = ui.child.wait();
    ui.mailbox.close();
    ui.reader.join().unwrap();
    ui.writer.join().unwrap();
    let stale = result?;
    assert_eq!(stale["op"], "error");
    assert_eq!(stale["request_id"], "first");
    assert_eq!(stale["error"], "Hub changed during login");
    assert_eq!(stale["hub"], "work");
    assert!(service.lock().unwrap().hub_error("work").is_none());
    issuer.set_nonblocking(true).unwrap();
    assert_eq!(
        issuer.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "Superseded login attempted discovery"
    );
    assert_eq!(
        service.lock().unwrap().raw_config()?["hubs"]["work"]["enabled"],
        false
    );
    Ok(())
}

#[test]
fn setup_and_daemon_config_writers_share_the_publication_lock() -> Result<(), String> {
    let (dir, service) = TestService::local()?;
    let config = service.config.clone();
    let service = Arc::new(Mutex::new(service.into_inner()));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    fs::write(&config.config_path, "{\"count\":0}").unwrap();
    let alias = dir.join("alias.json");
    std::os::unix::fs::symlink(&config.config_path, &alias).unwrap();
    // Hold setup inside its transform. Daemon must not enter until setup commits.
    for path in [&config.config_path, &alias] {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (daemon_tx, daemon_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let setup = scope.spawn(move || {
                crate::setup::mutate_file("cito", path, false, Some(0o600), |old| {
                    let mut raw: Value = serde_json::from_str(old.unwrap()).unwrap();
                    entered_tx.send(()).unwrap();
                    release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                    raw["count"] = json!(raw["count"].as_u64().unwrap() + 1);
                    Ok((
                        "updated".into(),
                        Some(raw.to_string()),
                        "Updated counter".into(),
                    ))
                })
            });
            entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            let service = service.clone();
            let daemon = scope.spawn(move || {
                service.lock().unwrap().mutate_config(|raw| {
                    daemon_tx.send(()).unwrap();
                    raw["count"] = json!(raw["count"].as_u64().unwrap() + 1);
                    Ok(())
                })
            });
            assert!(
                daemon_rx.recv_timeout(Duration::from_millis(100)).is_err(),
                "Daemon bypassed setup lock"
            );
            release_tx.send(()).unwrap();
            setup.join().unwrap().unwrap();
            daemon.join().unwrap().unwrap();
            daemon_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        });
    }
    let raw: Value = serde_json::from_slice(&fs::read(&config.config_path).unwrap()).unwrap();
    assert_eq!(raw["count"], 4);
    thread::scope(|scope| {
        let account = crate::core::login::ACCOUNT_PUBLICATION.lock().unwrap();
        let (entered, started) = mpsc::channel();
        let (done, committed) = mpsc::channel();
        let worker = scope.spawn(move || {
            let result = service.lock().unwrap().mutate_config(|raw| {
                raw["hubs"]["work"] = json!({"url":"https://hub.example.com","enabled":false});
                entered.send(()).unwrap();
                Ok(())
            });
            done.send(result).unwrap();
        });
        started.recv_timeout(Duration::from_secs(2)).unwrap();
        let early = committed.recv_timeout(Duration::from_millis(100));
        drop(account);
        assert!(
            early.is_err(),
            "Config committed during account publication"
        );
        worker.join().unwrap();
        committed.recv().unwrap().unwrap();
    });
    assert!(alias.is_symlink());
    Ok(())
}

#[test]
fn external_config_publication_waits_without_owning_service() -> Result<(), String> {
    let (_dir, service) = TestService::local()?;
    let path = service.config.config_path.clone();
    let service = Arc::new(Mutex::new(service.into_inner()));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    service.lock().unwrap().mutate_config(|raw| {
        raw["hubs"]["work"] = json!({"url":"https://hub.example.com","enabled":false});
        Ok(())
    })?;
    for action in [
        json!({"op":"set_launch_at_login","enabled":false}),
        json!({"op":"setup_save_hub","name":"local","edit":true,"original_name":"local","config":{"autoListen":true}}),
        json!({"op":"setup_remove_hub","hub":"work"}),
    ] {
        let (entered, started) = mpsc::channel();
        let (finished, result) = mpsc::channel();
        let worker = crate::core::config::with_config_lock(&path, || {
            let owner = service.clone();
            let input = action.clone();
            let worker = test_worker(move || {
                entered.send(()).unwrap();
                finished
                    .send(http_actions::dispatch_action(&owner, &input, None))
                    .unwrap();
            });
            started
                .recv_timeout(Duration::from_secs(2))
                .map_err(|e| e.to_string())?;
            assert!(
                result.recv_timeout(Duration::from_millis(40)).is_err(),
                "{action}"
            );
            assert!(
                service.try_lock().is_ok(),
                "Config writer blocked service: {action}"
            );
            Ok(worker)
        })?;
        worker.join().unwrap();
        assert_eq!(result.recv().unwrap()?["committed"], true, "{action}");
    }
    let saved = service.lock().unwrap().raw_config()?;
    assert_eq!(saved["launch_at_login"], false);
    assert_eq!(saved["hubs"]["local"]["autoListen"], true);
    assert!(saved["hubs"].get("work").is_none());
    Ok(())
}

#[test]
fn action_failures_emit_correlated_settings_without_outer_errors() -> Result<(), String> {
    let dir = TestDirectory(
        std::env::temp_dir().join(format!("cito-frame-settlement-{}", random_uuid_v4())),
    );
    fs::create_dir_all(dir.join("home")).map_err(|e| e.to_string())?;
    let config = test_config(&dir);
    fs::write(&config.config_path, "{}").map_err(|e| e.to_string())?;
    let service = Arc::new(Mutex::new(DaemonService::open(
        &config,
        &test_plugins(vec![]),
    )?));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    let result = (|| {
        {
            let mut s = service.lock().unwrap();
            assert!(s
                .tool(
                    "cito_status",
                    &json!({}),
                    &json!({"expected_session_id":" \t "})
                )
                .unwrap_err()
                .starts_with("INVALID_INPUT:"));
            assert!(s
                .tool(
                    "cito_status",
                    &json!({}),
                    &json!({"expected_harness":" human "})
                )
                .unwrap_err()
                .starts_with("FORBIDDEN:"));
            s.listen(
                "local",
                &json!({"about":"Old receiver"}),
                &json!({"harness":"fixture","session_id":"old","endpoint_pid":12345}),
            )?;
            s.state.db.execute("CREATE TRIGGER fail_retirement BEFORE UPDATE OF status ON local_listeners WHEN OLD.session_id='old' BEGIN SELECT RAISE(ABORT,'retirement unavailable'); END", &[])?;
            let registered = s.listen(
                "local",
                &json!({"about":"New receiver"}),
                &json!({"harness":"fixture","session_id":"new","endpoint_pid":12345}),
            )?;
            assert_eq!(registered["committed"], true, "{registered}");
            assert!(
                string(&registered, "warning").contains("retirement unavailable"),
                "{registered}"
            );
            s.state.db.execute("DROP TRIGGER fail_retirement", &[])?;
            let backend =
                super::super::database::Database::open(&config.state_dir.join("hub.sqlite"))?;
            backend.execute("ALTER TABLE hub_kv RENAME TO unavailable_hub_kv", &[])?;
            let renamed = s.rename_session("fixture", "new", "Custom title")?;
            assert!(!renamed["warnings"].as_array().unwrap().is_empty());
            assert!(renamed["warning"].is_string());
            backend.execute("ALTER TABLE unavailable_hub_kv RENAME TO hub_kv", &[])?;
        }
        http_actions::dispatch_action(
            &service,
            &json!({"op":"open_settings","hub":"local"}),
            None,
        )?;
        for action in [
            json!({"op":"channel_test","channel_id":"missing","hub":"local","request_id":"test"}),
            json!({"op":"channel_save","channel_id":"missing","hub":"local","request_id":"save"}),
            json!({"op":"set_host_hub","enabled":true,"bind":"invalid address","request_id":"host"}),
            json!({"op":"setup_save_hub","name":"work","url":"http://","request_id":"form"}),
        ] {
            let mailbox = Arc::new(UiMailbox::default());
            service.lock().unwrap().companion.mailbox = Some(mailbox.clone());
            assert!(http_actions::dispatch_action(&service, &action, None).is_err());
            let mut settlements = 0;
            while !mailbox.pending.lock().unwrap().is_empty() {
                let frame: Value =
                    serde_json::from_slice(&mailbox.next().unwrap()).map_err(|e| e.to_string())?;
                assert_ne!(frame["op"], "error", "{frame}");
                if frame["op"] == "settings" {
                    settlements += 1;
                    assert_eq!(frame["ok"], false);
                    assert_eq!(frame["request_id"], action["request_id"]);
                    assert_eq!(frame["source_op"], action["op"]);
                    assert!(frame["error"].is_string(), "{frame}");
                }
            }
            assert_eq!(settlements, 1);
        }
        Ok(())
    })();
    result
}

#[test]
fn credential_save_restricts_existing_external_config_mode() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-config-mode-{}", random_uuid_v4())));
    fs::create_dir_all(dir.join("external")).map_err(|e| e.to_string())?;
    let config = NativeConfig {
        state_dir: dir.join("state"),
        config_path: dir.join("external/config.json"),
        home_dir: dir.join("home"),
        daemon_port: 0,
        user: "alice".into(),
        default_hub: "local".into(),
    };
    fs::write(&config.config_path, "{}").map_err(|e| e.to_string())?;
    fs::set_permissions(&config.config_path, fs::Permissions::from_mode(0o644))
        .map_err(|e| e.to_string())?;
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    let saved = service.mutate_config(|raw| {
        raw["token"] = json!("secret");
        Ok(())
    });
    service.shutdown();
    saved?;
    let stored: Value =
        serde_json::from_str(&fs::read_to_string(&config.config_path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    assert_eq!(stored["token"], "secret");
    assert_eq!(
        fs::metadata(&config.config_path)
            .map_err(|e| e.to_string())?
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    Ok(())
}

#[test]
fn authoritative_commits_survive_secondary_local_projection_failures() -> Result<(), String> {
    let dir = TestDirectory(
        std::env::temp_dir().join(format!("cito-commit-projection-{}", random_uuid_v4())),
    );
    fs::create_dir_all(dir.join("home")).map_err(|e| e.to_string())?;
    let config = test_config(&dir);
    fs::write(&config.config_path, "{}").map_err(|e| e.to_string())?;
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    let result = (|| -> Result<(), String> {
        service.local.set_plugin_roots(&[])?;
        let registered = service.action(&json!({"op":"set_human_device","attach":true}))?;
        let id = string(&registered, "canonical_listener_id");
        assert!(!id.is_empty(), "{registered}");
        let client = service.slot("local")?.clone();
        let agent = service.listen(
            "local",
            &json!({"about":"Receiver","scope":"self"}),
            &json!({"harness":"fixture","session_id":"session","title":"Receiver"}),
        )?;
        let agent_id = string(&agent, "canonical_listener_id");
        assert!(!agent_id.is_empty(), "{agent}");
        service.state.db.execute("CREATE TRIGGER fail_projection BEFORE UPDATE ON local_listeners BEGIN SELECT RAISE(ABORT,'injected projection failure'); END",&[])?;
        let mailbox = Arc::new(UiMailbox::default());
        service.companion.mailbox = Some(mailbox.clone());
        for mut action in [
            json!({"op":"human_inbox_update","scope":"self"}),
            json!({"op":"set_scope","listener_id":id,"scope":"workspace"}),
            json!({"op":"set_scope","listener_id":agent_id,"scope":"workspace"}),
        ] {
            action["request_id"] = json!(random_uuid_v4());
            let target = action["listener_id"].as_str().unwrap_or(id);
            let original = service
                .state
                .listener("local", target)?
                .ok_or("Missing local receiver")?;
            let result = service.action(&action)?;
            assert_eq!(result["committed"], true, "{result}");
            assert!(result.get("receipt_authority").is_none());
            let mut receipts = Vec::new();
            while !mailbox.pending.lock().unwrap().is_empty() {
                let frame: Value = serde_json::from_slice(&mailbox.next().unwrap()).unwrap();
                if frame["request_id"] == action["request_id"] {
                    receipts.push(frame);
                }
            }
            assert_eq!(receipts.len(), 1, "{receipts:?}");
            let receipt = &receipts[0];
            assert_eq!(receipt["operation"], action["op"]);
            assert_eq!(receipt["target"]["hub"], "local");
            assert_eq!(receipt["target"]["listener_id"], action["listener_id"]);
            assert_eq!(
                receipt["receipt_authority"]["principal_id"],
                client.identity["principal_id"]
            );
            assert_eq!(receipt["receipt_authority"]["endpoint"], "local://");
            assert_eq!(
                receipt["receipt_authority"],
                receipt["hubs"][0]["action_authority"]
            );
            assert!(receipt["error"].is_null());
            assert!(string(receipt, "warning").contains("injected projection failure"));
            assert!(
                string(&result, "warning").contains("injected projection failure"),
                "{result}"
            );
            assert_eq!(
                client
                    .kv_get(target)?
                    .ok_or("Missing authoritative record")?
                    .0["scope"],
                action["scope"]
            );
            assert_eq!(
                service.state.listener("local", target)?.unwrap()["scope"],
                original["scope"]
            );
        }
        assert_eq!(
            service
                .action(&json!({"op":"set_scope","listener_id":"c_missing","scope":"workspace"}))
                .unwrap_err(),
            "LISTENER_NOT_FOUND: Session is no longer listening"
        );
        let before = client.kv_get(id)?.unwrap().0;
        let rejected = service
            .action(&json!({"op":"human_inbox_update","paused":true,"expected_control_revision":0}))
            .unwrap_err();
        assert!(
            !rejected.contains("injected projection failure"),
            "{rejected}"
        );
        assert_eq!(client.kv_get(id)?.unwrap().0, before);
        service
            .state
            .db
            .execute("DROP TRIGGER fail_projection", &[])?;
        service.mutate_config(|raw| {
            raw["hubs"]["local"]["autoListen"] = json!(false);
            Ok(())
        })?;
        service.slots.get_mut("local").unwrap().config["autoListen"] = json!(false);
        service.state.db.execute(
            "UPDATE local_listeners SET user_stopped=1,listen_mode='auto' WHERE hub='local' AND harness='fixture'",
            &[],
        )?;
        service.state.db.execute("CREATE TRIGGER fail_auto_projection BEFORE UPDATE OF user_stopped ON local_listeners BEGIN SELECT RAISE(ABORT,'injected auto-listen projection failure'); END", &[])?;
        let enabled = service.action(&json!({"op":"set_auto_listen","enabled":true}))?;
        assert_eq!(enabled["committed"], true, "{enabled}");
        assert_eq!(enabled["ok"], true, "{enabled}");
        assert!(
            enabled["warning"].is_null(),
            "Enabling must not write user_stopped: {enabled}"
        );
        assert_eq!(service.raw_config()?["hubs"]["local"]["autoListen"], true);
        assert_eq!(service.slot("local")?.config["autoListen"], true);
        assert_eq!(
            service.state.listener("local", agent_id)?.unwrap()["user_stopped"],
            1
        );
        let rejected = service.action(&json!({"op":"set_auto_listen","enabled":"yes"}));
        assert!(rejected.unwrap_err().starts_with("INVALID_INPUT:"));
        assert_eq!(service.raw_config()?["hubs"]["local"]["autoListen"], true);
        assert_eq!(
            service.state.listener("local", agent_id)?.unwrap()["status"],
            "ACTIVE"
        );
        let disabled = service.action(&json!({"op":"set_auto_listen","enabled":false}))?;
        assert_eq!(disabled["committed"], true, "{disabled}");
        assert!(
            string(&disabled, "warning").contains("injected auto-listen projection failure"),
            "{disabled}"
        );
        assert_eq!(service.raw_config()?["hubs"]["local"]["autoListen"], false);
        assert_eq!(service.slot("local")?.config["autoListen"], false);
        assert_eq!(
            service.state.listener("local", agent_id)?.unwrap()["status"],
            "ACTIVE"
        );
        service
            .state
            .db
            .execute("DROP TRIGGER fail_auto_projection", &[])?;
        service.state.db.execute("CREATE TRIGGER fail_projection BEFORE UPDATE ON local_listeners BEGIN SELECT RAISE(ABORT,'injected projection failure'); END",&[])?;
        service.mutate_config(|raw| {
            raw["user"] = json!("bob");
            Ok(())
        })?;
        let error = service.reload_slots().unwrap_err();
        assert!(error.contains("injected projection failure"), "{error}");
        assert_eq!(service.raw_config()?["user"], "bob");
        assert!(Arc::ptr_eq(&service.slot("local")?.closed, &client.closed));
        assert!(
            !client.closed.load(Ordering::SeqCst),
            "Failed reload must retain the old event owner until replacement"
        );
        service
            .state
            .db
            .execute("DROP TRIGGER fail_projection", &[])?;
        // A queued probe from the retired slot cannot commit even if the
        // successor retains the same listener generation and owner token.
        let queued = service.state.listener("local", agent_id)?.unwrap();
        let state = service.state.clone();
        let (ready, rx) = std::sync::mpsc::channel();
        thread::scope(|threads| -> Result<(), String> {
            let writer = threads.spawn(|| -> Result<(), String> {
                let registration = state.registration_lock(&client.name)?;
                let _guard = registration.lock().unwrap();
                ready.send(()).unwrap();
                let deadline = Instant::now() + Duration::from_secs(2);
                while !client.closed.load(Ordering::SeqCst) && Instant::now() < deadline {
                    client.wait_for_event(client.event_revision(), deadline);
                }
                assert!(client.closed.load(Ordering::SeqCst));
                let error = super::super::receiver::apply_probe(
                    &state,
                    &client,
                    &queued,
                    &json!({"ok":true,"status":"alive"}),
                )
                .unwrap_err();
                assert!(error.starts_with("STALE_GENERATION:"), "{error}");
                Ok(())
            });
            rx.recv().unwrap();
            service.reload_slots()?;
            writer.join().unwrap()?;
            Ok(())
        })?;
        assert_eq!(
            state.listener("local", agent_id)?.unwrap()["status"],
            "FENCED_INACTIVE"
        );
        Ok(())
    })();
    result
}

#[test]
fn data_reset_waits_for_retired_workers_outside_service() -> Result<(), String> {
    check_data_reset_worker_drain(false)
}

#[test]
fn shutdown_during_data_reset_preserves_both_admission_fences() -> Result<(), String> {
    check_data_reset_worker_drain(true)
}

fn check_data_reset_worker_drain(start_shutdown: bool) -> Result<(), String> {
    let dir = TestDirectory(std::env::temp_dir().join(format!("cito-reset-{}", random_uuid_v4())));
    let config = test_config(&dir);
    fs::create_dir_all(&config.home_dir).unwrap();
    let mut s = TestService::open(&config, &test_plugins(vec![]))?;
    let slot = s.slot("local")?.clone();
    let retired_state = s.state.clone();
    let retired_hub = s.local.clone();
    let (closed, arrived) = std::sync::mpsc::channel();
    let (release, done) = std::sync::mpsc::channel();
    s.hub_workers.workers.insert(
        ("local".into(), HubWorker::Directory),
        test_worker(move || {
            let deadline = Instant::now() + Duration::from_secs(3);
            while !slot.closed.load(Ordering::Acquire) && Instant::now() < deadline {
                slot.wait_for_event(slot.event_revision(), deadline);
            }
            if slot.closed.load(Ordering::Acquire) {
                closed.send(()).unwrap();
                let _ = done.recv_timeout(Duration::from_secs(2));
            }
        }),
    );
    let service = Arc::new(Mutex::new(s.into_inner()));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    thread::scope(|threads| -> Result<(), String> {
        let reset = threads.spawn(|| {
            http_actions::dispatch_action(
                &service,
                &json!({"op":"setup_disconnect_all","purge_data":true}),
                None,
            )
        });
        arrived
            .recv_timeout(Duration::from_secs(4))
            .map_err(|e| e.to_string())?;
        if start_shutdown {
            // The runtime fences new calls before joining this admitted reset.
            service.lock().unwrap().lifecycle.begin_shutdown();
        }
        let start = Instant::now();
        let close_menu =
            || http_actions::dispatch_action(&service, &json!({"op":"close_menu"}), None);
        let error = close_menu().unwrap_err();
        assert!(error.contains("reset in progress"), "{error}");
        assert!(start.elapsed() < Duration::from_millis(300));
        release.send(()).unwrap();
        assert_eq!(reset.join().unwrap()?["committed"], true);
        assert_eq!(
            retired_state
                .db
                .execute("DELETE FROM daemon_owner", &[])
                .unwrap_err(),
            "Database closed"
        );
        assert!(retired_hub.reset_data().is_err());
        if start_shutdown {
            assert_eq!(close_menu().unwrap_err(), "Shutting down");
        } else {
            close_menu()?;
        }
        Ok(())
    })
}

#[test]
fn mcp_http_releases_service_for_directory_enrollment_publication_and_retirement(
) -> Result<(), String> {
    use std::io::Write;
    for (tool, mut args, gate) in [
        ("directory_worker", json!({}), "kv_snapshot"),
        ("cito_find", json!({"hub":"work"}), "kv_snapshot"),
        // listen's final directory read starts after both Hub and local enrollment commit.
        (
            "cito_listen",
            json!({"about":"Review","hub":"work"}),
            "kv_snapshot",
        ),
        (
            "cito_send",
            json!({"to":"work:@self","message":"Review"}),
            "js_publish",
        ),
        ("cito_unlisten", json!({"hub":"work"}), "kv_get"),
        (
            "query_directory",
            json!({"hub":"work","request_id":"query"}),
            "kv_snapshot",
        ),
        (
            "set_human_device",
            json!({"hub":"work","attach":true}),
            "human_device_attach",
        ),
        ("unlisten_all", json!({"hub":"work"}), "kv_get"),
        (
            "send_signal",
            json!({"to":"work:@self","message":"Review","request_id":"late-composer"}),
            "send_reply_from_human",
        ),
    ] {
        let dir =
            TestDirectory(std::env::temp_dir().join(format!("cito-mcp-rpc-{}", random_uuid_v4())));
        fs::create_dir_all(dir.join("home")).unwrap();
        let config = test_config(&dir);
        let engine = TestEngine(HubEngine::open(&dir.join("work"))?);
        let work = engine.start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
        fs::write(&config.config_path, json!({"default_hub":"local","hubs":{"local":{"url":"local://"},"work":{"url":format!("http://{}", work.address)}}}).to_string()).unwrap();
        let provider = dir.join("plugins/fixture");
        fs::create_dir_all(&provider).unwrap();
        fs::write(provider.join("plugin.json"),json!({"id":"fixture","kind":"agent","displayName":"Fixture","command":["python3","-c","import sys,json; json.load(sys.stdin); print(json.dumps({'ok':True,'caller':{'harness':'fixture','session_id':'session','cwd':'/workspace'}}))"]}).to_string()).unwrap();
        let mut s = TestService::open(
            &config,
            &test_plugins(vec![crate::plugins::parse_manifest_dir(&provider, false)?]),
        )?;
        if let Some(handle) = s
            .hub_workers
            .workers
            .remove(&("work".into(), HubWorker::AutoHuman))
        {
            handle.join().unwrap();
        }
        if matches!(
            tool,
            "directory_worker" | "cito_unlisten" | "unlisten_all" | "send_signal"
        ) {
            let binding = s.listen(
                "work",
                &json!({"about":"Stop me"}),
                &json!({"harness":"fixture","session_id":"session"}),
            )?;
            if tool == "send_signal" {
                args["to"] = binding["listener_id"].clone();
            }
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let mut cfg = s.slot("work")?.config.clone();
        cfg["url"] = json!(url);
        s.mutate_config(|raw| {
            raw["hubs"]["work"]["url"] = json!(url);
            Ok(())
        })?;
        s.state.db.execute(
            "UPDATE local_listeners SET hub_url=? WHERE hub='work'",
            &[json!(url)],
        )?;
        let remote = HubClient::new("work".into(), cfg, "alice", None);
        let principal = remote.identity.clone();
        let engine = engine.0.clone();
        s.replace_slot(remote);
        let mailbox = Arc::new(UiMailbox::default());
        if tool == "send_signal" {
            s.companion.mailbox = Some(mailbox.clone());
        }
        let service = Arc::new(Mutex::new(s.into_inner()));
        let _cleanup = ServiceCleanup {
            service: service.clone(),
        };
        let (entered, ready) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel();
        thread::scope(|threads| -> Result<(), String> {
            let server = threads.spawn(move || -> Result<(), String> {
                loop {
                    let mut stream = crate::core::http_boundary::accept_test_client(&listener)?;
                    stream
                        .set_read_timeout(Some(Duration::from_secs(3)))
                        .unwrap();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let head = crate::core::http_boundary::read_head(&mut reader, 16384)
                        .map_err(|(_, e)| e)?;
                    if head.target == "/health" {
                        respond(&mut stream, 200, &json!({"ok":true,"auth_mode":"none"}));
                        continue;
                    }
                    let mut bytes = vec![0; head.length];
                    reader.read_exact(&mut bytes).unwrap();
                    let req: Value = serde_json::from_slice(&bytes).unwrap();
                    let op = string(&req, "op");
                    let result = engine.rpc(op, &req["params"], Some(&principal))?;
                    if op == gate {
                        entered.send(()).unwrap();
                        wait.recv_timeout(Duration::from_secs(4))
                            .map_err(|e| e.to_string())?;
                    }
                    respond(&mut stream, 200, &json!({"ok":true,"result":result}));
                    if op == gate {
                        return Ok(());
                    }
                }
            });
            if tool == "directory_worker" {
                let (old, id) = {
                    let mut s = service.lock().unwrap();
                    let id = s.session_node_id("work", "fixture", "session")?;
                    s.action(&json!({"op":"set_auto_listen","hub":"work","enabled":true}))?;
                    s.action(&json!({"op":"set_listen_mode","hub":"work","listener_id":id,"listen_mode":"auto"}))?;
                    assert_eq!(
                        s.state.listener("work", &id)?.unwrap()["listen_mode"],
                        "auto"
                    );
                    let old = s.slot("work")?.clone();
                    // The witness is the scheduled directory worker; do not gate a
                    // receiver or an enrollment's own independent RPC instead.
                    for row in s.state.active()? {
                        let hub = string(&row, "hub");
                        let revision = s.slot(hub)?.event_revision();
                        s.hub_workers
                            .hubs
                            .entry(hub.into())
                            .or_default()
                            .observations
                            .insert(
                                HubWorker::Listener(string(&row, "listener_id").into()),
                                (revision, Instant::now() + Duration::from_secs(30)),
                            );
                    }
                    // The relay gates one request at a time. Isolate the
                    // directory worker from the independent management poll.
                    let runtime = s.hub_workers.hubs.entry("work".into()).or_default();
                    runtime.management_inputs =
                        (old.directory_revision(), old.reconnect_revision());
                    runtime.observations.insert(
                        HubWorker::Management,
                        (
                            old.event_revision(),
                            Instant::now() + Duration::from_secs(30),
                        ),
                    );
                    s.poll()?;
                    assert!(s
                        .hub_workers
                        .workers
                        .contains_key(&("work".into(), HubWorker::Directory)));
                    (old, id)
                };
                ready
                    .recv_timeout(Duration::from_secs(3))
                    .map_err(|e| e.to_string())?;
                for action in [
                    json!({"op":"set_listen_mode","hub":"work","listener_id":id,"listen_mode":"manual"}),
                    json!({"op":"set_auto_listen","hub":"work","enabled":false}),
                    json!({"op":"close_menu"}),
                ] {
                    let start = Instant::now();
                    http_actions::dispatch_action(&service, &action, None)?;
                    assert!(
                        start.elapsed() < Duration::from_millis(300),
                        "{action}: {:?}",
                        start.elapsed()
                    );
                }
                let (held, entered) = std::sync::mpsc::channel();
                let (done, hold) = std::sync::mpsc::channel();
                let lock = service.lock().unwrap().state.registration_lock(&old.name)?;
                threads.spawn(move || {
                    let _reg = lock.lock().unwrap();
                    held.send(()).unwrap();
                    let _ = hold.recv_timeout(Duration::from_secs(2));
                });
                entered
                    .recv_timeout(Duration::from_secs(1))
                    .map_err(|e| e.to_string())?;
                let start = Instant::now();
                {
                    let mut s = service.lock().unwrap();
                    assert_eq!(
                        s.state.listener("work", &id)?.unwrap()["listen_mode"],
                        "manual"
                    );
                    s.mutate_config(|v| {
                        v["hubs"]["work"]["url"] = json!(format!("http://{}", work.address));
                        Ok(())
                    })?;
                    s.reload_slots()?;
                    assert!(old.closed.load(Ordering::Acquire));
                    assert!(!Arc::ptr_eq(&old.closed, &s.slot("work")?.closed));
                    assert_eq!(s.raw_config()?["hubs"]["work"]["autoListen"], false);
                }
                assert!(start.elapsed() < Duration::from_millis(300));
                done.send(()).map_err(|e| e.to_string())?;
                release.send(()).map_err(|e| e.to_string())?;
                return server.join().unwrap();
            }
            let local = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = local.local_addr().unwrap();
            let mut client = TcpStream::connect(addr).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let stream = crate::core::http_boundary::accept_test_client(&local)?;
            let mcp = tool.starts_with("cito_");
            let (path, body) = if mcp {
                (
                    "/mcp",
                    json!({"id":1,"jsonrpc":"2.0","method":"tools/call","params":{"name":tool,"arguments":args,"_meta":{"expected_harness":"fixture"}}}),
                )
            } else {
                let mut action = args;
                action["op"] = json!(tool);
                ("/action", action)
            };
            let body = body.to_string();
            let (endpoint, auth) = http_endpoint(&config)?;
            write!(client,"POST {path} HTTP/1.1\r\nHost: {addr}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
            let shared = service.clone();
            let worker =
                threads.spawn(move || http_actions::handle_http(stream, shared, &endpoint));
            ready
                .recv_timeout(Duration::from_secs(4))
                .map_err(|e| format!("{tool} never entered {gate}: {e}"))?;
            if tool == "query_directory" {
                let ui = service.lock().unwrap().companion.generation;
                for (op, generation) in [("open_directory", Some(ui)), ("query_directory", None)] {
                    // The Directory RPC has not been released yet. Activity must
                    // produce its final frame, not just enqueue an acknowledgement.
                    let frame = http_actions::dispatch_action(
                        &service,
                        &json!({"op":op,"mode":"activity","hub":"work","request_id":"local-activity"}),
                        generation,
                    )?;
                    assert_eq!(frame["request_id"], "local-activity", "{frame}");
                    assert_eq!(frame["activity_total"], 0, "{frame}");
                    assert_eq!(frame["warnings"], json!([]), "{frame}");
                }
            }
            // The response is still gated: acquiring the service here proves the
            // request is not holding it across the remote RPC.
            drop(
                service
                    .try_lock()
                    .map_err(|_| format!("{tool} held service across {gate}"))?,
            );
            http_actions::dispatch_action(&service, &json!({"op":"close_menu"}), None)?;
            let disable = json!({"op":"setup_toggle_hub","hub":"work","enabled":false});
            if tool == "set_human_device" {
                // Attaching the Human device is not committed just because the mock
                // Hub has its response ready. Wait for the HTTP worker to finish.
                release.send(()).map_err(|e| e.to_string())?;
                server.join().unwrap()?;
                worker.join().unwrap();
                let raw = crate::plugins::read_http_response(&mut client)?;
                assert_eq!(raw.status, 200, "{}", raw.body);
                let result: Value = serde_json::from_str(&raw.body).unwrap();
                assert_eq!(result["status"], "listening", "{result}");
                assert_eq!(result["harness"], "human", "{result}");
                http_actions::dispatch_action(&service, &disable, None)?;
                return Ok(());
            }
            if matches!(tool, "cito_send" | "send_signal") {
                // Return the committed publication, then switch authority before
                // the request can re-enter the service to project that result.
                let mut s = service.lock().unwrap();
                release.send(()).map_err(|_| "Publication held service")?;
                let deadline = Instant::now() + Duration::from_secs(3);
                while s.state.db.query("SELECT 1 FROM local_sent_idempotency WHERE hub='work' AND status='wake_accepted'",&[])?.is_empty() {
                    assert!(Instant::now()<deadline,"publication was never recorded");
                    thread::yield_now();
                }
                s.action(&disable)?;
            } else {
                http_actions::dispatch_action(&service, &disable, None)?;
                release
                    .send(())
                    .map_err(|_| format!("{tool} held service across {gate}"))?;
            }
            server.join().unwrap()?;
            worker.join().unwrap();
            let raw = crate::plugins::read_http_response(&mut client)?;
            let rpc: Value = serde_json::from_str(&raw.body).unwrap();
            let result: Value = if mcp {
                serde_json::from_str(string(&rpc["result"]["content"][0], "text")).unwrap()
            } else {
                rpc
            };
            if tool == "cito_listen" {
                assert_eq!(result["committed"], true, "{result}");
                assert_eq!(
                    string(&result, "warning")
                        .matches("STALE_GENERATION")
                        .count(),
                    1
                );
            } else if matches!(tool, "cito_send" | "send_signal") {
                assert_eq!(result["committed"], true, "{result}");
                assert!(string(&result, "signal_id").starts_with("work:sig_"));
                if tool == "send_signal" {
                    let mut receipts = Vec::new();
                    while !mailbox.pending.lock().unwrap().is_empty() {
                        let frame: Value =
                            serde_json::from_slice(&mailbox.next().unwrap()).unwrap();
                        if frame["request_id"] == "late-composer" {
                            assert_eq!(frame["op"], "composer_result", "{frame}");
                            receipts.push(frame);
                        }
                    }
                    assert_eq!(receipts.len(), 1);
                    assert_eq!(result["request_id"], "late-composer");
                    assert_eq!(result["authority_changed"], true);
                    assert_eq!(receipts[0]["request_id"], result["request_id"]);
                    assert_eq!(receipts[0]["source_op"], "send_signal");
                    assert_eq!(receipts[0]["committed"], true);
                    assert_eq!(receipts[0]["authority_changed"], true);
                    assert_eq!(receipts[0]["hub"], "work");
                    assert_eq!(receipts[0]["signal_id"], result["signal_id"]);
                    assert_eq!(receipts[0]["ok"], true);
                    assert!(receipts[0]["warning"].is_string());
                }
                assert_eq!(
                    string(&result, "maintenance_warning")
                        .matches("STALE_GENERATION")
                        .count(),
                    1
                );
            } else if tool == "cito_unlisten" {
                assert!(
                    result["committed"] == true || result["error"]["code"] == "DETACH_PENDING",
                    "{result}"
                );
            } else if tool == "unlisten_all" {
                assert!(
                    result["committed"] == true
                        || string(&result, "error").starts_with("DETACH_PENDING:"),
                    "{result}"
                );
                assert_eq!(service.lock().unwrap().state.db.query("SELECT user_stopped FROM local_listeners WHERE hub='work' AND harness='fixture'",&[])?[0]["user_stopped"],1);
            } else if tool == "query_directory" {
                assert!(
                    string(&result, "error").starts_with("STALE_GENERATION:"),
                    "{result}"
                );
            } else {
                assert_eq!(
                    result["error"]["code"], "STALE_GENERATION",
                    "{tool}: {result}"
                );
            }
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn invite_join_settles_each_request_and_records_its_saved_hub() -> Result<(), String> {
    let dir = TestDirectory(std::env::temp_dir().join(format!("cito-invite-{}", random_uuid_v4())));
    fs::create_dir_all(dir.join("home")).unwrap();
    let engine = TestEngine(HubEngine::open(&dir.join("remote"))?);
    let work = engine.start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
    let work_url = format!("http://{}", work.address);
    let config = profile_config(
        &dir,
        json!({"hubs":{"local":{"url":"local://"},"work":{"url":work_url}}}),
    );
    let service = Arc::new(Mutex::new(DaemonService::open(
        &config,
        &test_plugins(vec![]),
    )?));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    let derived_url = "http://127.0.0.1:1";
    let derived = crate::core::identity::hub_name_from_url(derived_url);
    for (request, target) in [
        ("parse", "work"),
        ("existing", "work"),
        ("mixed-case", "Work-2"),
        ("derived", derived.as_str()),
        ("reject", "work"),
        ("warn", "warning"),
    ] {
        let mailbox = Arc::new(UiMailbox::default());
        let url = match request {
            "derived" => derived_url,
            "mixed-case" => "https://hub.example.com",
            "warn" => "http://127.0.0.1:2",
            _ => &work_url,
        };
        // Fail alias maintenance after publishing the warning profile.
        let mut invite = json!({"name":target,"url":url,"set_default":request == "warn"});
        if matches!(request, "derived" | "mixed-case") {
            invite["enabled"] = json!(false);
        }
        if request == "derived" {
            invite.as_object_mut().unwrap().remove("name");
        }
        if request == "mixed-case" {
            invite["name"] = json!("Work");
        }
        if request == "parse" {
            invite["url"] = json!(format!("{url} "));
        }
        if request == "reject" {
            invite["authMode"] = json!("token");
        }
        {
            let mut s = service.lock().unwrap();
            s.companion.mailbox = Some(mailbox.clone());
            s.set_hub_error(target, "old error".into(), false);
            if request == "warn" {
                s.state.db.execute("INSERT INTO local_hub_aliases(hub_url,alias,route_url,target_hub) VALUES(?1,'warning',?1,'work')", &[json!(work_url)])?;
                s.state.db.execute("CREATE TRIGGER fail_warning_cleanup BEFORE UPDATE ON local_hub_aliases WHEN OLD.alias='warning' BEGIN SELECT RAISE(ABORT,'alias maintenance unavailable'); END", &[])?;
            }
        }
        let result = http_actions::dispatch_action(
            &service,
            &json!({"op":"paste_hub_invite","invite":invite.to_string(),"request_id":request,"parse_only":request=="parse"}),
            None,
        );
        let mut frames = Vec::new();
        while !mailbox.pending.lock().unwrap().is_empty() {
            let frame: Value = serde_json::from_slice(&mailbox.next().unwrap()).unwrap();
            if frame["request_id"] == request {
                assert_eq!(frame["source_op"], "paste_hub_invite");
                frames.push(frame);
            }
        }
        let s = service.lock().unwrap();
        match request {
            "parse" => {
                assert!(result?["committed"].is_null());
                assert_eq!(
                    frames.iter().map(|v| string(v, "op")).collect::<Vec<_>>(),
                    ["hub_invite"]
                );
                assert_eq!(frames[0]["config"]["resolved_name"], target);
                assert_eq!(frames[0]["config"]["url"], work_url);
                assert_eq!(frames[0]["config"]["endpoint"], work_url);
                assert_eq!(s.hub_error(target).unwrap().0, "old error");
            }
            "reject" => {
                let error = result.unwrap_err();
                assert_eq!(s.hub_error(target).unwrap().0, error);
                assert_eq!(frames.len(), 1);
                assert_eq!(
                    error,
                    "INVALID_INPUT: This Hub does not require authentication. Choose No Auth."
                );
                assert_eq!(
                    frames[0]["error"],
                    "This Hub does not require authentication. Choose No Auth."
                );
            }
            _ => {
                let result = result?;
                assert_eq!(result["committed"], true);
                assert_eq!(s.raw_config()?["hubs"][target]["url"], invite["url"]);
                assert!(s.hub_error(target).is_none());
                assert_eq!(
                    frames.iter().map(|v| string(v, "op")).collect::<Vec<_>>(),
                    ["settings", "state"]
                );
                assert!(frames.iter().all(|v| v["committed"] == true));
                assert_eq!(frames[0]["hub"], target);
                assert_eq!(frames[0]["warning"], result["warning"]);
                assert_eq!(
                    result["warning"].is_string(),
                    request == "warn",
                    "{request}: {result}"
                );
            }
        }
    }
    Ok(())
}

const BINDING_TABLES: [(&str, &str); 4] = [
    ("local_listeners", "listener_id"),
    ("local_signals", "signal_id"),
    ("pending_hub_acks", "signal_id"),
    ("pending_hub_detaches", "listener_id"),
];
fn insert_legacy_binding(state: &LocalState, id: &str, url: &str) -> Result<(), String> {
    let args = [json!(id), json!(url)];
    state.db.execute("INSERT INTO local_listeners(hub,listener_id,principal_id,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status,hub_url) VALUES('work',?1,'none#alice','alice','host','Desk','fixture',?1,'','','','self','UNLISTENED',?2)", &args)?;
    state.db.execute("INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,hub_url,principal_id) VALUES('work',?1,?1,1,0,'alice','Desk','','Review','2026-01-01',0,'STORED_PASSIVE',?2,'none#alice')", &args)?;
    state.db.execute("INSERT INTO pending_hub_acks(hub,node_id,signal_id,seq,channel_id,acked_at_ms,hub_url,principal_id) VALUES('work',?1,?1,1,'host:fixture',1,?2,'none#alice')", &args)?;
    state.db.execute(
        "INSERT INTO pending_hub_detaches(hub,listener_id,hub_url) VALUES('work',?1,?2)",
        &args,
    )?;
    Ok(())
}

fn work_binding_rows(state: &LocalState) -> Result<Vec<Vec<Value>>, String> {
    BINDING_TABLES
        .iter()
        .map(|(table, key)| {
            state.db.query(
                &format!("SELECT * FROM {table} WHERE hub='work' ORDER BY {key}"),
                &[],
            )
        })
        .collect()
}

#[test]
fn unjoinable_saved_hub_is_isolated_without_mutating_bindings() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-unresolved-{}", random_uuid_v4())));
    let config = profile_config(&dir, json!({}));
    let engine = TestEngine(HubEngine::open(&dir.join("remote"))?);
    let server = engine.start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
    let a = format!("http://{}", server.address);
    let state = LocalState::open(&config.state_dir)?;
    insert_legacy_binding(&state, "legacy-a", &a)?;
    // A released base may parse on its own but fail to join a request path.
    // Neither startup nor an unrelated edit may reinterpret its durable bindings.
    let unresolved = "http://127.0.0.1:4291 ";
    state.db.execute(
        "UPDATE local_listeners SET status='ACTIVE' WHERE listener_id='legacy-a'",
        &[],
    )?;
    let before = work_binding_rows(&state)?;
    state.db.execute("INSERT INTO local_hub_aliases(hub_url,alias,route_url,target_hub) VALUES(?1,'previous',?1,'work')", &[json!(a)])?;
    state.db.execute(
        "INSERT INTO local_hub_aliases(hub_url,alias,route_url) VALUES(?1,'legacy',?1)",
        &[json!(unresolved)],
    )?;
    for enabled in [false, true] {
        let file = json!({"default_hub":"work","hubs":{"work":{"url":unresolved,"enabled":enabled},"extra":{"url":"http://127.0.0.1:1","enabled":false}, "personal":{"url":a,"user":"bob"}}});
        fs::write(&config.config_path, file.to_string()).unwrap();
        let mut service = TestService::open(&config, &test_plugins(vec![]))?;
        assert!(!service.slots.contains_key("work"));
        assert_eq!(
            service
                .hub_error("work")
                .map(|(e, transient)| (e.starts_with(UNRESOLVED_HUB_URL_ERROR), transient)),
            enabled.then_some((true, false))
        );
        for hub in ["local", "personal"] {
            service.listen(
                hub,
                &json!({"about":"Review"}),
                &json!({"harness":"fixture","session_id":"review"}),
            )?;
        }
        service.action(
            &json!({"op":"setup_save_hub","edit":true,"original_name":"local","trust":"trusted"}),
        )?;
        assert_eq!(service.raw_config()?["hubs"]["local"]["url"], "local://");
        service.action(&json!({"op":"setup_remove_hub","hub":"extra"}))?;
        assert_eq!(service.raw_config()?["hubs"]["work"]["url"], unresolved);
        assert_eq!(work_binding_rows(&state)?, before);
        assert_eq!(
            state.db.query(
                "SELECT alias,route_url FROM local_hub_aliases ORDER BY alias",
                &[]
            )?,
            [
                json!({"alias":"legacy","route_url":unresolved}),
                json!({"alias":"previous","route_url":a})
            ]
        );
        if enabled {
            service.mutate_config(|raw| {
                raw["hubs"]["work"]["url"] = json!(a);
                Ok(())
            })?;
            service.reload_slots()?;
            assert!(service.hub_error("work").is_none());
            assert!(service.slots.contains_key("work"));
            service.mutate_config(|raw| {
                raw["hubs"]["work"]["url"] = json!(unresolved);
                Ok(())
            })?;
            service.reload_slots()?;
            assert!(service.hub_error("work").is_some());
            // The legacy URL cannot be canonicalized, but its exact pre-image admits repair.
            service.action(
                &json!({"op":"setup_save_hub","edit":true,"original_name":"work",
                "config":{"expected_url":unresolved,"url":a,"enabled":false}}),
            )?;
            let saved = service.raw_config()?;
            assert_eq!(saved["hubs"]["work"]["url"], a);
            assert!(saved["hubs"]["work"].get("expected_url").is_none());
            assert!(service.hub_error("work").is_none());
        }
    }
    Ok(())
}

#[test]
fn unresolved_incumbent_releases_endpoint_before_sibling_admission() -> Result<(), String> {
    for sibling in ["alpha", "zulu"] {
        let dir = TestDirectory(std::env::temp_dir().join(random_uuid_v4()));
        let engine = TestEngine(HubEngine::open(&dir.join("remote"))?);
        let server =
            engine.start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
        let url = format!("http://{}", server.address);
        let config = profile_config(&dir, json!({"hubs":{(sibling):{"url":url}}}));
        let mut service = TestService::open(&config, &test_plugins(vec![]))?;
        let registration = service.listen(
            sibling,
            &json!({"about":"Review"}),
            &json!({"harness":"fixture","session_id":"review"}),
        )?;
        let id = string(&registration, "canonical_listener_id");
        let listener = service.state.listener(sibling, id)?.unwrap();
        assert_eq!(listener["status"], "ACTIVE");
        service.send(
            sibling,
            &json!({"hub":sibling,"to":id,"message":"Queued review"}),
            &json!({}),
        )?;
        poll_listener(
            &service.state,
            service.slot(sibling)?,
            &listener,
            None,
            &config.state_dir,
            |_| {},
        )?;
        let signals = |s: &DaemonService| {
            s.state.db.query(
                "SELECT * FROM local_signals WHERE hub=? AND listener_id=?",
                &[json!(sibling), json!(id)],
            )
        };
        let listener = service.state.listener(sibling, id)?.unwrap();
        let queued = signals(&service)?;
        assert_eq!(queued.len(), 1);
        assert!(queued[0]["acknowledged_at_ms"].is_null());

        service.mutate_config(|raw| {
            raw["hubs"][sibling]["enabled"] = json!(false);
            raw["hubs"]["work"] = json!({"url":url});
            Ok(())
        })?;
        service.reload_slots()?;
        assert!(service.slots.contains_key("work"));
        assert!(!service.slots.contains_key(sibling));
        service
            .hub_workers
            .workers
            .remove(&("work".into(), HubWorker::AutoHuman))
            .unwrap()
            .join()
            .unwrap();
        insert_legacy_binding(&service.state, "work-review", &url)?;
        let before = work_binding_rows(&service.state)?;

        service.mutate_config(|raw| {
            raw["hubs"][sibling]["enabled"] = json!(true);
            raw["hubs"]["work"]["url"] = json!(format!("{url} "));
            Ok(())
        })?;
        service.reload_slots()?;
        assert!(service.slots.contains_key(sibling), "{sibling}");
        assert!(service.hub_error(sibling).is_none());
        assert!(!service.slots.contains_key("work"));
        let settings = service.settings();
        let work = settings["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["name"] == "work")
            .unwrap();
        assert!(
            string(work, "error").starts_with(UNRESOLVED_HUB_URL_ERROR),
            "{work}"
        );
        assert_eq!(work_binding_rows(&service.state)?, before);
        assert_eq!(service.state.listener(sibling, id)?, Some(listener));
        assert_eq!(signals(&service)?, queued);
    }
    Ok(())
}

#[test]
fn legacy_hub_bindings_reopen_without_rebinding_distinct_mounts() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-hub-bindings-{}", random_uuid_v4())));
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let host = listener.local_addr().unwrap();
    let a = format!("http://{host}/team//%2e");
    let b = format!("http://{host}/team/");
    let other = format!("http://{host}/team-b//");
    let config = profile_config(&dir, json!({"hubs":{"work":{"url":a,"enabled":false}}}));
    let tables = BINDING_TABLES;
    let state = LocalState::open(&config.state_dir)?;
    insert_legacy_binding(&state, "legacy-a", &format!("http://{host}/team//."))?;
    insert_legacy_binding(&state, "legacy-b", &b)?;
    insert_legacy_binding(&state, "other", &other)?;
    drop(state);
    let upgraded = TestService::open(&config, &test_plugins(vec![]))?;
    drop(upgraded);
    // Released startup compares the persisted listener URL to the profile byte-for-byte.
    // Its pending ACK query uses that same raw URL and the current principal.
    let state = LocalState::open(&config.state_dir)?;
    assert_eq!(state.db.query("SELECT listener_id FROM local_listeners WHERE hub='work' AND status<>'FENCED_INACTIVE' AND hub_url=?", &[json!(a)])?, [json!({"listener_id":"legacy-a"})]);
    assert_eq!(state.db.query("SELECT signal_id FROM pending_hub_acks WHERE hub=? AND hub_url=? AND principal_id IN (?,?)", &[json!("work"),json!(a),json!("none#alice"),json!("none:alice")])?, [json!({"signal_id":"legacy-a"})]);
    for (table, key) in tables {
        assert_eq!(
            state.db.query(
                &format!("SELECT {key} AS id,hub_url FROM {table} WHERE hub='work' ORDER BY id"),
                &[]
            )?,
            [
                json!({"id":"legacy-a","hub_url":a}),
                json!({"id":"legacy-b","hub_url":b}),
                json!({"id":"other","hub_url":other})
            ],
            "{table}"
        );
    }
    // A rollback with a different spelling of B adds rows alongside its older ones.
    let b_current = format!("{b}//");
    fs::write(
        &config.config_path,
        json!({"hubs":{"work":{"url":b_current,"enabled":false}}}).to_string(),
    )
    .unwrap();
    insert_legacy_binding(&state, "rollback-b", &b_current)?;
    insert_legacy_binding(&state, "unknown", "not a URL")?;
    drop(state);
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    assert_eq!(
        service.state.db.query("PRAGMA user_version", &[])?,
        [json!({"user_version":8})]
    );
    for (table, key) in tables {
        assert_eq!(
            service.state.db.query(
                &format!("SELECT {key} AS id,hub_url FROM {table} WHERE hub='work' ORDER BY id"),
                &[]
            )?,
            [
                json!({"id":"legacy-a","hub_url":a}),
                json!({"id":"legacy-b","hub_url":b_current}),
                json!({"id":"other","hub_url":other}),
                json!({"id":"rollback-b","hub_url":b_current}),
                json!({"id":"unknown","hub_url":"not a URL"})
            ],
            "{table}"
        );
    }
    let server = test_worker(move || -> Result<_, String> {
        let mut observed = Vec::new();
        for _ in 0..3 {
            let mut stream = crate::core::http_boundary::accept_test_client(&listener)?;
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .map_err(|e| e.to_string())?;
            let mut reader = BufReader::new(&stream);
            let head =
                crate::core::http_boundary::read_head(&mut reader, 16_384).map_err(|(_, e)| e)?;
            let mut body = vec![0; head.length];
            reader.read_exact(&mut body).map_err(|e| e.to_string())?;
            let body: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
            assert_eq!(body["op"], "signal_ack");
            observed.push((
                head.target,
                body["params"]["signals"][0]["signal_id"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            ));
            assert_eq!(body["params"]["signals"][0]["seq"], 1);
            assert!(body["params"].get("signal_ids").is_none());
            respond(
                &mut stream,
                200,
                &json!({"ok":true,"result":{"acknowledgments":[]}}),
            );
        }
        observed.sort();
        Ok(observed)
    });
    for (url, remaining) in [(&a, 4), (&b_current, 2)] {
        service.replace_slot(HubClient::new(
            "work".into(),
            json!({"url":url}),
            "alice",
            None,
        ));
        service.flush_acks();
        service
            .hub_workers
            .workers
            .remove(&("work".into(), HubWorker::Acks))
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(
            service
                .state
                .db
                .query("SELECT signal_id FROM pending_hub_acks", &[])?
                .len(),
            remaining
        );
    }
    let observed = server.join().unwrap()?;
    assert_eq!(
        observed,
        [
            ("/team//v1/rpc".into(), "legacy-a".into()),
            ("/team/v1/rpc".into(), "legacy-b".into()),
            ("/team/v1/rpc".into(), "rollback-b".into())
        ]
    );
    drop(service);
    fs::write(
        &config.config_path,
        json!({"user":"alice","hubs":{"work":{"url":b_current}}}).to_string(),
    )
    .unwrap();
    let service = TestService::open(&config, &test_plugins(vec![]))?;
    let old = service.state.listener("work", "legacy-a")?.unwrap();
    assert_eq!(old["status"], "FENCED_INACTIVE");
    assert_eq!(old["hub_url"], a);
    assert_eq!(
        service.state.listener("work", "rollback-b")?.unwrap()["status"],
        "UNLISTENED"
    );
    Ok(())
}

#[test]
fn retained_ack_prevents_bare_signal_retry_on_another_hub() -> Result<(), String> {
    let mut f = event_tests::Fixture::new()?;
    let s = &mut f.service;
    let caller = json!({"harness":"agent","session_id":"initial"});
    for hub in ["local", "work"] {
        let receipt = s.listen(hub, &json!({"about":"Review"}), &caller)?;
        let row = s
            .state
            .listener(hub, string(&receipt, "canonical_listener_id"))?
            .unwrap();
        let signal = json!({"signal_id":"shared","target_generation":row["binding_generation"],"message":hub,
            "from":{"principal_id":row["principal_id"],"user":"alice","host_name":"desktop","title":"Review"}});
        assert!(s.state.admit(
            hub,
            &row,
            &signal,
            1,
            "now",
            now_ms() + 60_000,
            &Value::Null
        )?);
    }
    let mut inbox = |id: &str| {
        s.tool(
            "cito_inbox",
            &json!({"ack_ids":[id]}),
            &json!({"expected_harness":"agent"}),
        )
    };
    assert_eq!(inbox("local:shared")?["acknowledged_count"], 1);
    assert!(inbox("shared").unwrap_err().contains("Ambiguous ack ID"));
    assert_eq!(inbox("local:shared")?["acknowledged_count"], 0);
    assert_eq!(inbox("work:shared")?["acknowledged_count"], 1);
    Ok(())
}

#[test]
fn ack_flush_never_sends_unproven_v7_intent_for_reused_id() -> Result<(), String> {
    let dir = TestDirectory(
        std::env::temp_dir().join(format!("cito-migrated-acks-{}", random_uuid_v4())),
    );
    let config = profile_config(&dir, json!({}));
    let service = TestService::open(&config, &test_plugins(vec![]))?;
    let caller = json!({"harness":"agent","session_id":"initial"});
    let listener = service.listen("local", &json!({"about":"Review"}), &caller)?;
    let id = &listener["canonical_listener_id"];
    let publish = |signal_id| {
        service.local.rpc("js_publish", &json!({"subject":format!("cito.signal.{}", id.as_str().unwrap()),"data":{"signal_id":signal_id,"to":id,"message":"Review"}}), None)
    };
    let prior = publish("reused")?;
    // The original publication aged out before the ID was used again.
    crate::core::database::Database::open(&config.state_dir.join("hub.sqlite"))?.execute(
        "DELETE FROM hub_signals WHERE seq=?",
        std::slice::from_ref(&prior["seq"]),
    )?;
    let newer = publish("reused")?;
    assert_ne!(prior["seq"], newer["seq"]);
    let exact = publish("proven")?;
    let db = service.state.db.clone();
    let principal = service
        .state
        .listener("local", id.as_str().unwrap())?
        .unwrap()["principal_id"]
        .clone();
    drop(service);
    db.execute("DROP TABLE pending_hub_acks;
        CREATE TABLE pending_hub_acks(hub TEXT NOT NULL,node_id TEXT NOT NULL,signal_id TEXT NOT NULL,channel_id TEXT NOT NULL,acked_at_ms INTEGER NOT NULL,hub_url TEXT,principal_id TEXT,PRIMARY KEY(hub,node_id,signal_id)); PRAGMA user_version=7;", &[])?;
    db.execute(
        "INSERT INTO pending_hub_acks VALUES('local',?,'reused','host:agent',1,'local://',?)",
        &[id.clone(), principal.clone()],
    )?;
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    let pending = || db.query("SELECT signal_id,seq FROM pending_hub_acks", &[]);
    assert_eq!(pending()?, [json!({"signal_id":"reused","seq":null})]);
    db.execute("INSERT INTO pending_hub_acks(hub,node_id,signal_id,seq,channel_id,acked_at_ms,hub_url,principal_id) VALUES('local',?,'proven',?,'host:agent',2,'local://',?)", &[id.clone(), exact["seq"].clone(), principal])?;
    service.flush_acks();
    service
        .hub_workers
        .workers
        .remove(&("local".into(), HubWorker::Acks))
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(pending()?, [json!({"signal_id":"reused","seq":null})]);
    let read = service.local.rpc(
        "stream_get_message",
        &json!({"stream":"CITO_SIGNALS","seqs":[newer["seq"],exact["seq"]]}),
        None,
    )?;
    assert_eq!(read["messages"][0]["seq"], newer["seq"]);
    assert!(read["messages"][0]["acked_at_ms"].is_null());
    assert_eq!(read["messages"][1]["seq"], exact["seq"]);
    assert!(read["messages"][1]["acked_at_ms"].is_number());
    Ok(())
}

#[test]
fn ack_flush_batches_by_node_and_channel_and_fences_replaced_intents() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let client = || HubClient::new("work".into(), json!({"url":url}), "alice", None);
    service.replace_slot(client());
    let db = service.state.db.clone();
    for (at, node, channel, id) in [
        (1, "a", "host:agent", "one"),
        (2, "b", "host:agent", "two"),
        (3, "a", "host:agent", "three"),
        (4, "a", "host:human", "four"),
    ] {
        db.execute("INSERT INTO pending_hub_acks(hub,node_id,signal_id,seq,channel_id,acked_at_ms,hub_url,principal_id) VALUES('work',?,?,?3,?,?3,?,'none#alice')", &[json!(node), json!(id), json!(at), json!(channel), json!(url)])?;
    }
    let worker = |service: &mut DaemonService| {
        service.flush_acks();
        service
            .hub_workers
            .workers
            .remove(&("work".into(), HubWorker::Acks))
            .unwrap()
    };
    let running = worker(&mut service);
    for (node, channel, signals) in [
        (
            "a",
            "host:agent",
            json!([{"signal_id":"one","seq":1},{"signal_id":"three","seq":3}]),
        ),
        ("b", "host:agent", json!([{"signal_id":"two","seq":2}])),
        ("a", "host:human", json!([{"signal_id":"four","seq":4}])),
    ] {
        let mut stream = crate::core::http_boundary::accept_test_client(&listener)?;
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(&stream);
        let head = crate::core::http_boundary::read_head(&mut reader, 16384).map_err(|(_, e)| e)?;
        let mut bytes = vec![0; head.length];
        reader.read_exact(&mut bytes).unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["op"], "signal_ack");
        assert_eq!(
            body["params"],
            json!({"node_id":node,"channel_id":channel,"signals":signals})
        );
        if signals[0]["signal_id"] == "one" {
            db.execute(
                "UPDATE pending_hub_acks SET acked_at_ms=5 WHERE signal_id='three'",
                &[],
            )?;
        }
        if channel == "host:human" {
            respond(&mut stream, 503, &json!({"ok":false,"error":"unavailable"}));
        } else {
            respond(
                &mut stream,
                200,
                &json!({"ok":true,"result":{"acknowledgments":[]}}),
            );
        }
    }
    running.join().unwrap();
    assert_eq!(
        db.query(
            "SELECT signal_id FROM pending_hub_acks ORDER BY acked_at_ms",
            &[]
        )?,
        [json!({"signal_id":"four"}), json!({"signal_id":"three"})]
    );
    assert!(service
        .hub_workers
        .ack_backoff
        .lock()
        .unwrap()
        .contains_key("work"));
    service.remove_slot("work")?;
    service.flush_acks();
    assert!(service.hub_workers.ack_backoff.lock().unwrap().is_empty());
    service.replace_slot(client());
    let ok = (200, json!({"ok":true,"result":{"acknowledgments":[]}}));
    let server = serve_responses(listener, [ok.clone(), ok]);
    worker(&mut service).join().unwrap();
    server.join().unwrap()?;
    assert!(db.query("SELECT 1 FROM pending_hub_acks", &[])?.is_empty());
    Ok(())
}

#[test]
fn in_flight_receiver_keeps_its_binding_across_a_spelling_edit() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-receiver-{}", random_uuid_v4())));
    let engine = TestEngine(HubEngine::open(&dir.join("remote"))?);
    let server = engine.start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
    let url = format!("http://{}", server.address);
    let config = profile_config(&dir, json!({"hubs":{"work":{"url":url}}}));
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    let registration = service.listen(
        "work",
        &json!({"about":"Review"}),
        &json!({"harness":"fixture","session_id":"session"}),
    )?;
    let client = service.slot("work")?.clone();
    let captured = service
        .state
        .listener("work", string(&registration, "canonical_listener_id"))?
        .unwrap();
    for message in ["Remote acknowledgment", "Local acknowledgment"] {
        service.send(
            "work",
            &json!({"hub":"work","to":captured["listener_id"],"message":message}),
            &json!({}),
        )?;
    }
    poll_listener(
        &service.state,
        &client,
        &captured,
        None,
        &config.state_dir,
        |_| {},
    )?;
    let signals = service.state.db.query(
        "SELECT * FROM local_signals WHERE hub='work' AND listener_id=? ORDER BY seq",
        &[captured["listener_id"].clone()],
    )?;
    assert_eq!(signals.len(), 2);
    let next = format!("{url}/");
    service.mutate_config(|raw| {
        raw["hubs"]["work"]["url"] = json!(next);
        Ok(())
    })?;
    service.reload_slots()?;
    assert_eq!(client.binding_url(), next);
    assert!(!client.closed.load(Ordering::Acquire));
    poll_listener(
        &service.state,
        &client,
        &captured,
        None,
        &config.state_dir,
        |_| {},
    )?;
    // A remote ACK can return after the spelling sync. It must update the captured
    // signal without creating an outgoing ACK. A local ACK uses the synced spelling.
    let updated = service.state.db.transaction(|db| {
        super::super::state::mark_signal_acknowledged(db, &signals[0], &json!(now_ms()))
    })?;
    assert_eq!(updated.as_deref(), Some(next.as_str()));
    service.state.acknowledge(
        "work",
        string(&captured, "listener_id"),
        std::slice::from_ref(&signals[1]["signal_id"]),
        "host:fixture",
    )?;
    assert_eq!(
        service.state.db.query(
            "SELECT signal_id,hub_url FROM pending_hub_acks WHERE hub='work'",
            &[]
        )?,
        [json!({"signal_id":signals[1]["signal_id"],"hub_url":next})]
    );
    Ok(())
}

#[test]
fn hub_drafts_project_daemon_endpoints_without_committing() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let before = service.raw_config()?;
    let mailbox = Arc::new(UiMailbox::default());
    service.companion.mailbox = Some(mailbox.clone());
    for (draft, mut expected) in [
        (
            " HTTPS://EXAMPLE.COM:443/team/ ",
            json!({"url":"HTTPS://EXAMPLE.COM:443/team/","endpoint":"https://example.com/team","resolved_name":"example"}),
        ),
        (
            " local ",
            json!({"url":"local://","endpoint":"local://","resolved_name":"remote"}),
        ),
        ("https://", json!({"url":"https://","endpoint":""})),
    ] {
        service.action(
            &json!({"op":"paste_hub_invite","parse_only":true,"invite":draft,"request_id":"draft"}),
        )?;
        expected["has_enabled_remote_default"] = json!(false);
        if expected["endpoint"] != "" {
            expected["trust"] = json!(if expected["endpoint"] == "local://" {
                "trusted"
            } else {
                "untrusted"
            });
            expected["auth_mode"] = json!(if expected["endpoint"] == "local://" {
                "none"
            } else {
                "auto"
            });
        }
        let mut receipt = None;
        while !mailbox.pending.lock().unwrap().is_empty() {
            let frame: Value = serde_json::from_slice(&mailbox.next().unwrap()).unwrap();
            if frame["op"] == "hub_invite" {
                assert!(receipt.replace(frame).is_none());
            }
        }
        assert_eq!(
            receipt.unwrap(),
            json!({"op":"hub_invite","source_op":"paste_hub_invite","request_id":"draft","config":expected})
        );
    }
    let malformed =
        service.action(&json!({"op":"paste_hub_invite","parse_only":true,"invite":"{bad"}));
    assert_eq!(malformed.unwrap_err(), "INVALID_INPUT: Invalid hub invite");
    assert_eq!(service.raw_config()?, before);
    service.mutate_config(|raw| {
        raw["hubs"]["work"] = json!({"url":"http://127.0.0.1:1"});
        raw["default_hub"] = json!("work");
        Ok(())
    })?;
    let before = service.raw_config()?;
    let review = service.action(&json!({"op":"paste_hub_invite","parse_only":true,"invite":"cito setup --hub personal --url https://hub.example.com --auth oidc --default"}))?;
    let parsed = &review["config"];
    assert_eq!(parsed["has_enabled_remote_default"], true);
    assert_eq!(parsed["name"], "personal");
    assert_eq!(parsed["auth_mode"], "oidc");
    assert_eq!(parsed["trust"], "untrusted");
    assert_eq!(parsed["set_default"], false);
    assert_eq!(service.raw_config()?, before);
    Ok(())
}

#[test]
fn repoint_transfers_owned_destination_without_replacing_its_receipt() -> Result<(), String> {
    let (_dir, service) = TestService::local()?;
    let db = &service.state.db;
    let url = "https://c.example.com";
    db.execute("INSERT INTO local_hub_aliases(hub_url,alias,route_url,target_hub,source_config) VALUES(?1,'office',?1,'work',?2)", &[json!(url), json!(json!({"profile":{"url":url},"reset_name":false}).to_string())])?;
    let receipt = || {
        db.query("SELECT hub_url,alias,route_url,source_config FROM local_hub_aliases WHERE target_hub='team'", &[])
    };
    let expected = db.query(
        "SELECT hub_url,alias,route_url,source_config FROM local_hub_aliases",
        &[],
    )?;
    for source in ["work", "team"] {
        db.execute("INSERT INTO local_hub_aliases(hub_url,alias,route_url,target_hub,source_config) VALUES('https://b.example.com','office','',?,'null')", &[json!(source)])?;
        db.transaction(|db| {
            http_actions::repoint_hub_aliases(db, source, "team", &format!("{url}/"))
        })?;
        assert_eq!(receipt()?, expected);
    }
    let old = "https://b.example.com";
    for owner in [None, Some("personal")] {
        db.execute("INSERT INTO local_hub_aliases(hub_url,alias,route_url,target_hub) VALUES(?1,'Work',?1,?2),(?3,'Work',?3,'office')", &[json!(url), json!(owner), json!(old)])?;
        db.transaction(|db| {
            http_actions::repoint_hub_aliases(db, "office", "team", &format!("{url}/"))
        })?;
        let rows = db.query("SELECT hub_url,route_url,target_hub,source_config FROM local_hub_aliases WHERE alias='Work' ORDER BY hub_url", &[])?;
        let destinations = if owner.is_some() {
            [
                json!({"hub_url":old,"route_url":"","target_hub":"team","source_config":"null"}),
                json!({"hub_url":url,"route_url":url,"target_hub":owner,"source_config":null}),
            ]
        } else {
            [
                json!({"hub_url":old,"route_url":old,"target_hub":null,"source_config":null}),
                json!({"hub_url":url,"route_url":"","target_hub":"team","source_config":"null"}),
            ]
        };
        assert_eq!(rows, destinations);
        db.execute("DELETE FROM local_hub_aliases WHERE alias='Work'", &[])?;
    }
    Ok(())
}

#[test]
fn url_derived_hub_rename_replays_only_a_settled_move() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-url-name-{}", random_uuid_v4())));
    let engine = TestEngine(HubEngine::open(&dir.join("hub"))?);
    let server = engine.start_server(
        "127.0.0.1",
        0,
        Arc::new(HubAuth::new("none", None, None, None)?),
    )?;
    let url = format!("http://{}", server.address);
    let config = profile_config(
        &dir,
        json!({"default_hub":"local","hubs":{
            "local":{"url":"local://"}, "work":{"url":url}, "remote":{"url":"http://127.0.0.1:1","enabled":false}
        }}),
    );
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    let action = json!({"op":"setup_save_hub","edit":true,"original_name":"work","reset_name":true,"set_default":true});
    assert_eq!(service.action(&action)?["committed"], true);
    let renamed = service.raw_config()?;
    assert_eq!(renamed["default_hub"], "remote-2");
    assert_eq!(renamed["hubs"]["remote-2"]["url"], url);
    assert_eq!(service.action(&action)?["committed"], true);
    assert_eq!(service.raw_config()?, renamed);

    // A former name collision can disappear, and an unrelated account can
    // share the endpoint. Neither changes the destination of the receipt.
    service.action(&json!({"op":"setup_remove_hub","hub":"remote"}))?;
    assert_eq!(service.action(&action)?["committed"], true);
    service.action(
        &json!({"op":"setup_save_hub","name":"remote","name_explicit":true,"url":url,"user":"bob"}),
    )?;
    let raw = service.raw_config()?;
    assert_eq!(service.action(&action)?["committed"], true);
    assert_eq!(service.raw_config()?, raw);

    for original in ["absent", "work"] {
        // A matching explicit destination alone is not evidence of a rename;
        // nor can an explicit edit replay a reset-name receipt.
        let explicit =
            json!({"op":"setup_save_hub","edit":true,"original_name":original,"name":"remote-2"});
        assert!(service
            .action(&explicit)
            .unwrap_err()
            .contains("Unknown hub to edit"));
    }
    let mut conflict = action.clone();
    conflict["config"] = json!({"user":"bob"});
    assert!(service
        .action(&conflict)
        .unwrap_err()
        .contains("Unknown hub to edit"));
    service.state.db.execute(
        "INSERT INTO wake_retries(hub,listener_id,retry_at_ms) VALUES('work','fixture',1)",
        &[],
    )?;
    assert!(service
        .action(&action)
        .unwrap_err()
        .contains("rename is not settled"));
    assert_eq!(service.raw_config()?, raw);
    service
        .state
        .db
        .execute("DELETE FROM wake_retries WHERE hub='work'", &[])?;
    service.action(&json!({"op":"setup_remove_hub","hub":"remote-2"}))?;
    let remaining = service.raw_config()?;
    assert_eq!(remaining["hubs"]["remote"]["url"], url);
    let mut deleted = action;
    deleted["set_default"] = json!(false);
    deleted["config"] = json!({"user":"bob"});
    assert!(service
        .action(&deleted)
        .unwrap_err()
        .contains("Unknown hub to edit"));
    assert_eq!(service.raw_config()?, remaining);

    let replacement =
        engine.start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
    let moved = format!("http://{}", replacement.address);
    let explicit = json!({"op":"setup_save_hub","edit":true,"original_name":"remote","name":"account","user":"carol","url":moved});
    assert_eq!(service.action(&explicit)?["committed"], true);
    assert_eq!(service.action(&explicit)?["committed"], true);
    let renamed = service.raw_config()?;
    let probe = TcpListener::bind("127.0.0.1:0").unwrap();
    let new_url = format!("http://{}", probe.local_addr().unwrap());
    let stale = json!({"op":"setup_save_hub","edit":true,"original_name":"account","expected_url":url,"url":new_url,"urlChanged":true});
    assert_eq!(
        service.action(&stale).unwrap_err(),
        "INVALID_INPUT: Hub URL changed while editing; reopen and confirm"
    );
    probe.set_nonblocking(true).unwrap();
    assert_eq!(
        probe.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    // The receipt's source and the live target must both satisfy the form's precondition.
    for expected in [&url, &moved] {
        let mut guarded = explicit.clone();
        guarded["expected_url"] = json!(expected);
        assert_eq!(
            service.action(&guarded).unwrap_err(),
            "INVALID_INPUT: Hub URL changed while editing; reopen and confirm"
        );
    }
    for (outer, nested) in [(json!(false), json!(moved)), (json!(moved), json!(42))] {
        let invalid = json!({"op":"setup_save_hub","edit":true,"original_name":"account",
            "expected_url":outer,"config":{"expected_url":nested,"user":"bob"}});
        assert!(service
            .action(&invalid)
            .unwrap_err()
            .starts_with("INVALID_INPUT:"));
    }
    assert_eq!(service.raw_config()?, renamed);
    let mut missing_change = explicit.clone();
    missing_change.as_object_mut().unwrap().remove("user");
    assert!(service
        .action(&missing_change)
        .unwrap_err()
        .contains("Unknown hub to edit"));
    // Even a byte-identical in-place save retires rename replay authority.
    let saved = service.raw_config()?;
    service.action(
        &json!({"op":"setup_save_hub","edit":true,"original_name":"account","name":"account"}),
    )?;
    assert_eq!(service.raw_config()?, saved);
    assert!(service
        .action(&explicit)
        .unwrap_err()
        .contains("Unknown hub to edit"));
    Ok(())
}

#[test]
fn hub_edit_reset_name_restores_the_advertised_name() -> Result<(), String> {
    use crate::core::auth::HubAuth;

    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-hub-name-{}", random_uuid_v4())));
    let engine = TestEngine(HubEngine::open(&dir.join("hub"))?);
    let mut auth = HubAuth::new("none", None, None, None)?;
    auth.advertise_name(Some("Acme Cloud"))?;
    let auth = Arc::new(auth);
    let server = engine.start_server("127.0.0.1", 0, auth.clone())?;
    let url = format!("http://{}", server.address);
    let config = profile_config(
        &dir,
        json!({"default_hub":"work","hub_order":["Acme-Cloud","local","work"],"hubs":{"local":{"url":"local://"},"work":{"url":url}}}),
    );
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    let before = fs::read(&config.config_path).map_err(|e| e.to_string())?;
    let preview = service.action(
        &json!({"op":"paste_hub_invite","invite":url,"parse_only":true,"original_name":"work"}),
    )?;
    let mut action = json!({
        "op":"setup_save_hub","edit":true,"original_name":"work","reset_name":true,
        "expected_name":preview["config"]["resolved_name"],
    });
    assert_eq!(action["expected_name"], "remote");
    let review = service.action(&action)?;
    assert_eq!(review["committed"], false);
    assert_eq!(review["ok"], false);
    assert_eq!(review["config"], json!({"resolved_name":"Acme-Cloud"}));
    assert_eq!(fs::read(&config.config_path).unwrap(), before);
    action["expected_name"] = review["config"]["resolved_name"].clone();
    let receipt = service.action(&action)?;
    assert_eq!(receipt["committed"], true);
    let bytes = fs::read(&config.config_path).map_err(|e| e.to_string())?;
    assert_eq!(service.action(&action)?["committed"], true);
    assert_eq!(
        fs::read(&config.config_path).map_err(|e| e.to_string())?,
        bytes
    );
    let raw = service.raw_config()?;
    assert_eq!(raw["default_hub"], "Acme-Cloud");
    assert_eq!(raw["hub_order"], json!(["local", "Acme-Cloud"]));
    assert!(raw["hubs"].get("work").is_none());
    assert_eq!(raw["hubs"]["Acme-Cloud"]["url"], url);
    assert!(raw["hubs"]["Acme-Cloud"].get("reset_name").is_none());
    assert!(raw["hubs"]["Acme-Cloud"].get("expected_name").is_none());

    // A simultaneous endpoint change is not a collision with the edited profile.
    let replacement = engine.start_server("127.0.0.1", 0, auth)?;
    let next_url = format!("http://{}", replacement.address);
    assert_eq!(
        service.action(&json!({
            "op":"setup_save_hub","edit":true,"original_name":"Acme-Cloud","reset_name":true,
            "config":{"url":next_url},
        }))?["committed"],
        true
    );
    let raw = service.raw_config()?;
    assert_eq!(raw["hubs"]["Acme-Cloud"]["url"], next_url);
    assert!(raw["hubs"].get("Acme-Cloud-2").is_none());
    // Add checks the final available name, including the collision suffix.
    let mut add = json!({"op":"setup_save_hub","url":url,"expected_name":"Acme-Cloud"});
    let review = service.action(&add)?;
    assert_eq!(review["committed"], false);
    assert_eq!(review["config"]["resolved_name"], "Acme-Cloud-2");
    assert_eq!(service.raw_config()?, raw);
    add["expected_name"] = review["config"]["resolved_name"].clone();
    assert_eq!(service.action(&add)?["committed"], true);
    let raw = service.raw_config()?;
    assert_eq!(raw["hubs"]["Acme-Cloud-2"]["url"], url);
    assert!(raw["hubs"]["Acme-Cloud-2"].get("expected_name").is_none());
    // An explicit rename to an occupied name still fails, without marking its owner as failed.
    assert!(service
        .action(&json!({
            "op":"setup_save_hub","edit":true,"original_name":"Acme-Cloud","name":"local"
        }))
        .is_err());
    assert_eq!(service.raw_config()?, raw);
    let settings = service.settings();
    let hubs = settings["hubs"].as_array().unwrap();
    assert!(hubs.iter().find(|h| h["name"] == "Acme-Cloud").unwrap()["error"].is_string());
    assert!(hubs.iter().find(|h| h["name"] == "local").unwrap()["error"].is_null());
    Ok(())
}

#[test]
fn saving_remote_hub_observes_mcp_without_persisting_discovery() -> Result<(), String> {
    use crate::core::auth::HubAuth;

    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-hub-mcp-{}", random_uuid_v4())));
    let engine = TestEngine(HubEngine::open(&dir.join("hub"))?);
    let mut enabled = HubAuth::new("none", None, None, None)?;
    enabled.set_mcp_config(Some("https://hub.example.com/team"), None)?;
    let enabled = engine.start_server("127.0.0.1", 0, enabled)?;
    let disabled = engine.start_server(
        "127.0.0.1",
        0,
        HubAuth::new(
            "oidc",
            None,
            Some("http://127.0.0.1:1".into()),
            Some("client".into()),
        )?,
    )?;
    let config = profile_config(&dir, json!({}));
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    for (server, edit, expected_url) in [
        (&enabled, false, json!("https://hub.example.com/team/mcp")),
        (&disabled, true, Value::Null),
    ] {
        let result = service.action(&json!({"op":"setup_save_hub","name":"work",
            "edit":edit,"name_explicit":true,"url":format!("http://{}",server.address)}))?;
        assert_eq!(result["committed"], true);
        let settings = service.settings();
        let hub = settings["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|hub| hub["name"] == "work")
            .unwrap();
        assert_eq!(hub["mcp_enabled"], !edit);
        assert_eq!(hub["mcp_url"], expected_url);
        let saved = service.raw_config()?;
        assert!(saved["hubs"]["work"].get("mcp_enabled").is_none());
        assert!(saved["hubs"]["work"].get("mcp_url").is_none());
    }
    Ok(())
}

#[test]
fn failed_oidc_recovery_keeps_signed_out_mcp_advertisement() -> Result<(), String> {
    let dir = TestDirectory(std::env::temp_dir().join(random_uuid_v4()));
    let engine = TestEngine(HubEngine::open(&dir.join("remote"))?);
    let issuer = "http://127.0.0.1:1";
    let auth = HubAuth::new("oidc", None, Some(issuer.into()), Some("client".into()))?;
    let remote = engine.start_server("127.0.0.1", 0, auth)?;
    let config = profile_config(
        &dir,
        json!({"hubs":{"work":{"url":format!("http://{}", remote.address),
            "authMode":"oidc","issuer":issuer,"clientId":"client"}}}),
    );
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    let slot = service.slot("work")?.clone();
    service
        .hub_workers
        .workers
        .remove(&("work".into(), HubWorker::McpHealth))
        .unwrap()
        .join()
        .unwrap();
    service.refresh_hub_mcp_health();
    let check = |rows: &Value| {
        let work = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "work")
            .unwrap();
        assert_eq!(work["status"], "auth_required");
        assert_eq!(work["mcp_enabled"], false);
        assert_eq!(work.get("mcp_url"), Some(&Value::Null));
    };
    check(&service.settings()["hubs"]);
    let deadline = Instant::now() + Duration::from_secs(2);
    while service.hub_control("work").unwrap().recovery.is_some() {
        assert!(Instant::now() < deadline);
        service.reload_slots()?;
    }
    assert!(Arc::ptr_eq(&slot.closed, &service.slot("work")?.closed));
    check(&service.snapshot()?["hubs"]);
    Ok(())
}

#[test]
fn open_settings_returns_while_discovery_is_still_in_flight() -> Result<(), String> {
    let dir = TestDirectory(std::env::temp_dir().join(random_uuid_v4()));
    let config = profile_config(&dir, json!({}));
    let gate = TcpListener::bind("127.0.0.1:0").unwrap();
    let script = dir.join("provider.py");
    fs::write(
        &script,
        format!(
            r#"import json, socket, sys
op = json.loads(sys.stdin.readline())['op']
if op == 'discover_sessions':
    with socket.create_connection(('127.0.0.1', {}), timeout=3) as gate:
        gate.recv(1)
print(json.dumps(dict(ok=True, configured=True, installed=True, paths=[], sessions=[])))
"#,
            gate.local_addr().unwrap().port()
        ),
    )
    .unwrap();
    let plugins = test_plugins(vec![crate::plugins::PluginDescriptor {
        kind: "agent-harness".into(),
        ..script_plugin(&dir, &script)
    }]);
    let mut daemon = TestService::open(&config, &plugins)?;
    settle_setup_inspections(&mut daemon);
    let service = Arc::new(Mutex::new(daemon.into_inner()));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    let (completed, receipt) = mpsc::channel();
    let opening = test_worker(move || {
        let _ = completed.send(http_actions::dispatch_action(
            &service,
            &json!({"op":"open_settings","hub":"local"}),
            None,
        ));
    });
    let mut waiting = crate::core::http_boundary::accept_test_client(&gate)?;
    let result = receipt.recv_timeout(Duration::from_millis(750));
    waiting.write_all(b"!").unwrap();
    opening.join().unwrap();
    assert_eq!(result.expect("Settings blocked on discovery")?["ok"], true);
    Ok(())
}

#[test]
fn open_settings_discards_mcp_health_from_a_replaced_slot() -> Result<(), String> {
    use crate::core::{
        auth::HubAuth,
        http_boundary::{accept_test_client, read_head, write_json},
    };
    use std::{io::BufReader, net::TcpListener, sync::mpsc};

    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-mcp-refresh-{}", random_uuid_v4())));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let engine = TestEngine(HubEngine::open(&dir.join("healthy"))?);
    let sibling = engine.start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
    let config = profile_config(
        &dir,
        json!({"hubs":{"local":{"url":"local://"},"personal":{"url":format!("http://{}",sibling.address)},"work":{"url":endpoint,"authMode":"oidc","issuer":"http://127.0.0.1:1","clientId":"client"}}}),
    );
    let service = Arc::new(Mutex::new(DaemonService::open(
        &config,
        &test_plugins(vec![]),
    )?));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    let mut auth = HubAuth::new(
        "oidc",
        None,
        Some("http://127.0.0.1:1".into()),
        Some("client".into()),
    )?;
    auth.set_mcp_config(Some("https://hub.example.com/team"), None)?;
    let (probing, probe_started) = mpsc::channel();
    let (release_probe, release) = mpsc::channel();
    let budget = Duration::from_secs(1);
    thread::scope(|scope| {
        let remote = scope.spawn(move || {
            let mut socket = accept_test_client(&listener).unwrap();
            socket.set_read_timeout(Some(budget)).unwrap();
            let request = read_head(&mut BufReader::new(&socket), 4096).unwrap();
            assert_eq!(
                (request.method.as_str(), request.target.as_str()),
                ("GET", "/health")
            );
            probing.send(()).unwrap();
            release.recv_timeout(budget).unwrap();
            write_json(&mut socket, 200, auth.health().to_string().as_bytes()).unwrap();
        });
        let repoint = (|| -> Result<(), String> {
            probe_started
                .recv_timeout(budget)
                .map_err(|e| e.to_string())?;
            // The companion dispatches these actions serially. Both must settle
            // while the remote still holds the first /health response.
            for op in ["open_settings", "close_settings"] {
                http_actions::dispatch_action(&service, &json!({"op":op,"hub":"personal"}), None)?;
            }
            let mut guard = service.lock().unwrap();
            guard
                .hub_workers
                .workers
                .remove(&("personal".into(), HubWorker::McpHealth))
                .unwrap()
                .join()
                .unwrap();
            guard.refresh_hub_mcp_health();
            let snapshot = guard.snapshot()?;
            let healthy = snapshot["hubs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|h| h["name"] == "personal")
                .unwrap();
            assert_eq!(
                healthy["mcp_url"],
                format!("http://{}/mcp", sibling.address)
            );
            let cold = snapshot["hubs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|h| h["name"] == "work")
                .unwrap();
            assert_eq!(cold.get("mcp_enabled"), Some(&Value::Null));
            assert_eq!(cold.get("mcp_url"), Some(&Value::Null));
            guard.mutate_config(|raw| {
                raw["hubs"]["work"]["url"] = json!("http://127.0.0.1:1");
                Ok(())
            })?;
            guard.reload_slots()
        })();
        release_probe.send(()).unwrap();
        remote.join().unwrap();
        repoint
    })?;
    let mut guard = service.lock().unwrap();
    // Settle the successful response from the retired authority before reading
    // its successor. No observation from the replacement has been installed yet.
    for _ in 0..2 {
        // First discard the old success, then install the replacement's failed probe.
        guard
            .hub_workers
            .workers
            .remove(&("work".into(), HubWorker::McpHealth))
            .unwrap()
            .join()
            .unwrap();
        guard.refresh_hub_mcp_health();
        let settings = guard.settings();
        let work = settings["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "work")
            .unwrap();
        assert_eq!(work["url"], "http://127.0.0.1:1");
        assert_eq!(work.get("mcp_enabled"), Some(&Value::Null));
        assert_eq!(work.get("mcp_url"), Some(&Value::Null));
    }
    Ok(())
}

#[test]
fn advertised_explicit_hub_names_reach_standalone_health() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-hub-name-{}", random_uuid_v4())));
    let engine = TestEngine(HubEngine::open(&dir.join("hub"))?);
    let mut auth = crate::core::auth::HubAuth::new("none", None, None, None)?;
    auth.advertise_name(Some("Work_Internal"))?;
    for reserved in ["local", "Local", "LOCAL"] {
        assert_eq!(
            auth.advertise_name(Some(reserved)).unwrap_err(),
            "INVALID_INPUT: Invalid Hub name (local is reserved)"
        );
    }
    assert_eq!(auth.health()["name"], "Work_Internal");
    let server = engine.start_server("127.0.0.1", 0, Arc::new(auth))?;
    let url = format!("http://{}", server.address);
    assert_eq!(
        crate::core::config::probe_hub_health(&url, true).name(),
        Some("Work_Internal")
    );
    Ok(())
}

#[test]
fn expected_access_forces_live_discovery_even_for_metadata_edits() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = serve_responses(
        listener,
        [
            (200, json!({"ok":true,"auth_mode":"none"})),
            (200, json!({"ok":true,"auth_mode":"oidc"})),
            (200, json!({"ok":true,"auth_mode":"oidc"})),
        ],
    );
    service.action(
        &json!({"op":"setup_save_hub","name":"work","name_explicit":true,
        "url":url,"authMode":"none","autoListen":false,"expected_auth_mode":"none"}),
    )?;
    let before = service.raw_config()?;
    let mut edit = json!({"op":"setup_save_hub","edit":true,"original_name":"work",
        "authMode":"none","autoListen":true,"expected_auth_mode":"none"});
    // Neither the submitted mode nor the live mode alone is sufficient.
    for expected in ["none", "oidc"] {
        edit["expected_auth_mode"] = json!(expected);
        assert!(service
            .action(&edit)
            .unwrap_err()
            .starts_with("STALE_GENERATION:"));
        assert_eq!(service.raw_config()?, before);
    }
    server.join().unwrap()?;
    // A direct metadata edit without the fence can still be made offline.
    edit.as_object_mut().unwrap().remove("expected_auth_mode");
    assert_eq!(service.action(&edit)?["committed"], true);
    assert_eq!(service.raw_config()?["hubs"]["work"]["autoListen"], true);
    Ok(())
}

#[test]
fn automatic_hub_edit_admits_workspace_scope_for_reviewed_oidc() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    service.mutate_config(|raw| {
        raw["hubs"]["work"] = json!({"url":url,"authMode":"none","autoListen":false});
        Ok(())
    })?;
    let before = service.raw_config()?;
    let server = serve_responses(
        listener,
        [
            (200, json!({"ok":true,"auth_mode":"none"})),
            (
                200,
                json!({"ok":true,"auth_mode":"oidc","oidc":{"issuer":url,"client_id":"client"}}),
            ),
        ],
    );
    let edit = json!({"op":"setup_save_hub","edit":true,"original_name":"work",
        "rediscover_auth":true,"expected_auth_mode":"oidc",
        "config":{"defaultSessionScope":"workspace"}});
    let stale = service.action(&edit);
    let unchanged = service.raw_config()?;
    let saved = service.action(&edit);
    assert!(
        matches!(stale, Err(ref error) if error.starts_with("STALE_GENERATION:")),
        "{stale:?}"
    );
    assert_eq!(unchanged, before);
    assert_eq!(saved?["committed"], true);
    server.join().unwrap()?;
    let config = service.raw_config()?;
    assert_eq!(config["hubs"]["work"]["authMode"], "oidc");
    assert_eq!(config["hubs"]["work"]["defaultSessionScope"], "workspace");
    Ok(())
}

#[test]
fn invite_preview_and_save_reject_invalid_drafts_before_discovery() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let before = service.raw_config()?;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let mut invites = Vec::new();
    for (key, invalid) in [
        ("authMode", json!(42)),
        ("auth_mode", json!(42)),
        ("auth", json!("unknown")),
        ("user", json!("self")),
        ("user", json!(false)),
        ("redirectPort", json!(65536)),
        ("oidcRedirectPort", json!(-1)),
        ("redirect_port", json!("443")),
        ("token", json!(42)),
        ("token", Value::Null),
        ("token", json!("")),
        ("token", json!("invalid token")),
        ("url", json!(42)),
    ] {
        let mut draft = json!({"url":url});
        draft[key] = invalid;
        let error = service
            .action(&json!({"op":"setup_save_hub","config":draft}))
            .unwrap_err();
        assert!(error.starts_with("INVALID_INPUT:"), "{key}: {error}");
        invites.push((draft.to_string(), error.clone()));
        draft["name"] = json!("work");
        invites.push((draft.to_string(), error));
    }
    for option in ["--user self", "--auth unknown", "--redirect-port 65536"] {
        let invite = format!("cito\tsetup --url {url} {option}");
        let error = super::host_hub::admit_hub_invite(&invite, &before)
            .err()
            .unwrap();
        invites.push((invite, error));
    }
    for (invite, error) in invites {
        for parse_only in [true, false] {
            let action = json!({"op":"paste_hub_invite","parse_only":parse_only,"invite":invite});
            assert_eq!(service.action(&action).unwrap_err(), error, "{action}");
        }
    }
    assert_eq!(service.raw_config()?, before);
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    Ok(())
}

#[test]
fn invite_preview_keeps_saved_secrets_private_and_advertised_names_fresh() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    service.mutate_config(|raw| {
        raw["hubs"]["Work"] = json!({"url":url,"enabled":false,"user":"alice","trust":"trusted",
            "token":"saved-token","clientSecret":"saved-secret"});
        Ok(())
    })?;
    let before = service.raw_config()?;
    let mailbox = Arc::new(UiMailbox::default());
    service.companion.mailbox = Some(mailbox.clone());
    for (patch, name, auth, trust) in [
        // A legacy saved token is a credential hint, not a saved access mode.
        (json!({"url":url,"token":""}), "Work", "auto", "trusted"),
        (
            json!({"url":url,"token":"","authMode":"token"}),
            "Work",
            "token",
            "trusted",
        ),
        (
            json!({"url":url,"user":"bob"}),
            "remote",
            "auto",
            "untrusted",
        ),
    ] {
        let receipt = service.action(
            &json!({"op":"paste_hub_invite","parse_only":true,"invite":patch.to_string()}),
        )?;
        let frame: Value = serde_json::from_slice(&mailbox.next().unwrap()).unwrap();
        assert_eq!(frame["op"], "hub_invite");
        assert_eq!(frame["config"], receipt["config"]);
        assert_eq!(frame["config"]["resolved_name"], name);
        assert_eq!(frame["config"]["auth_mode"], auth);
        assert_eq!(frame["config"]["trust"], trust);
        let rejoin = name == "Work";
        assert_eq!(frame["config"]["review"]["rejoin"], rejoin);
        assert_eq!(frame["config"]["review"]["has_saved_token"], rejoin);
        assert_eq!(frame["config"]["review"]["enabled"], !rejoin);
        assert_eq!(
            frame["config"]["user"],
            if rejoin { "alice" } else { "bob" }
        );
        assert!(frame["config"].get("token").is_none());
        assert!(!frame.to_string().contains("saved-"));
        assert!(mailbox.pending.lock().unwrap().is_empty());
    }
    assert_eq!(service.raw_config()?, before);
    let server = serve_responses(
        listener,
        [(200, json!({"ok":true,"auth_mode":"none","name":"work"}))],
    );
    let receipt = service.action(
        &json!({"op":"paste_hub_invite","invite":format!("cito setup --url {url} --user bob")}),
    );
    server.join().unwrap()?;
    assert_eq!(receipt?["committed"], true);
    let saved = service.raw_config()?;
    assert_eq!(saved["hubs"]["Work"], before["hubs"]["Work"]);
    let fresh = &saved["hubs"]["work-2"];
    assert_eq!(fresh["user"], "bob");
    assert_eq!(fresh["trust"], "untrusted");
    assert!(fresh.get("token").is_none() && fresh.get("clientSecret").is_none());
    Ok(())
}

#[test]
fn invite_confirmation_requires_the_reviewed_config_and_patch_before_discovery(
) -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let source = json!({"url":url,"name":"work","token":"invite-private","clientSecret":"hidden-private","autoListen":true});
    let review = service
        .action(&json!({"op":"paste_hub_invite","parse_only":true,"invite":source.to_string()}))?;
    assert!(!review.to_string().contains("private"));
    let authority = &review["config"]["review"];
    assert_eq!(authority["rejoin"], false);
    assert_eq!(authority["has_invite_token"], true);
    let mut save = json!({"op":"setup_save_hub","set_default":false,
        "reviewed_invite":{"invite":source.to_string(),"revision":authority["revision"]}});
    for changes in [
        json!({"user":"bob"}),
        json!({"name":"personal"}),
        json!({"url":format!("{url}/other")}),
    ] {
        save["reviewed_invite"]["changes"] = changes;
        assert!(service.action(&save).unwrap_err().contains("changed"));
    }
    save["reviewed_invite"]["changes"] = json!({});
    service.mutate_config(|raw| {
        raw["hubs"]["work"] = json!({"url":url,"enabled":false,"user":"alice"});
        Ok(())
    })?;
    let before = service.raw_config()?;
    assert!(service.action(&save).unwrap_err().contains("changed"));
    assert_eq!(service.raw_config()?, before);
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    let fresh = service
        .action(&json!({"op":"paste_hub_invite","parse_only":true,"invite":source.to_string()}))?;
    assert_eq!(fresh["config"]["review"]["rejoin"], true);
    save["reviewed_invite"]["revision"] = fresh["config"]["review"]["revision"].clone();
    assert_eq!(service.action(&save)?["committed"], true);
    let profile = &service.raw_config()?["hubs"]["work"];
    assert_eq!(profile["token"], "invite-private");
    assert_eq!(profile["user"], "alice");
    assert!(profile.get("autoListen").is_none() && profile.get("clientSecret").is_none());
    Ok(())
}

#[test]
fn invite_confirmation_tracks_the_verified_oidc_subject_through_discovery() -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;

    for switch_during_probe in [false, true] {
        let (_dir, mut service) = TestService::local()?;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let issuer = "http://127.0.0.1:1";
        service.mutate_config(|raw| {
            raw["hubs"]["work"] = json!({"url":url,"enabled":true,"authMode":"oidc","issuer":issuer,"clientId":"client"});
            Ok(())
        })?;
        let cache = service.config.state_dir.join("oidc-token-work.json");
        let endpoint = url.clone();
        let publish = move |subject: &str, user: &str, token: &str| {
            let record = json!({"id_token":token,"hub_endpoint":endpoint,"token_sha256":crate::core::identity::hash(token),
                "expires_at":1,"issuer":issuer,"client_id":"client","verified_user":user,
                "verified_principal_id":format!("oidc:{issuer}|{subject}")});
            crate::support::atomic_write_with_mode(
                &cache,
                record.to_string().as_bytes(),
                Some(0o600),
            )
        };
        let config = service.config.config_path.clone();
        let snapshot = || {
            (
                fs::metadata(&config).unwrap().ino(),
                fs::read(&config).unwrap(),
            )
        };
        let before = snapshot();
        let source = format!("cito setup --url {url}");
        let preview = json!({"op":"paste_hub_invite","invite":source,"parse_only":true});
        publish("one", "alice", "private-first")?;
        let first = service.action(&preview)?;
        assert!(!first.to_string().contains("private-first"));
        let mut save = json!({"op":"setup_save_hub","set_default":true,
            "reviewed_invite":{"invite":source,"revision":first["config"]["review"]["revision"]}});
        publish("two", "alice", "private-second")?;
        assert!(service.action(&save).unwrap_err().contains("changed"));
        assert_eq!(snapshot(), before);
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );

        let fresh = service.action(&preview)?;
        assert_ne!(first["config"]["review"], fresh["config"]["review"]);
        save["reviewed_invite"]["revision"] = fresh["config"]["review"]["revision"].clone();
        publish("two", "renamed", "private-renewed")?;
        let server = test_worker(move || -> Result<(), String> {
            let mut stream = crate::core::http_boundary::accept_test_client(&listener)?;
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream.set_nonblocking(false).unwrap();
            let head = crate::core::http_boundary::read_head(&mut BufReader::new(&stream), 16384)
                .map_err(|(_, e)| e)?;
            assert_eq!(head.target, "/health");
            assert!(!head.headers.contains_key("authorization"));
            if switch_during_probe {
                publish("three", "renamed", "private-third")?;
            }
            respond(&mut stream, 200, &json!({"ok":true,"auth_mode":"oidc"}));
            Ok(())
        });
        let result = service.action(&save);
        server.join().unwrap()?;
        if switch_during_probe {
            assert!(result.unwrap_err().contains("changed"));
            assert_eq!(snapshot(), before);
        } else {
            assert_eq!(result?["committed"], true);
            assert_eq!(service.raw_config()?["default_hub"], "work");
        }
    }
    Ok(())
}

#[test]
fn edited_rejoin_guards_only_the_saved_oidc_account_before_and_during_discovery(
) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;

    for changes in [
        json!({"clientId":null}),
        json!({"clientId":"other"}),
        json!({"issuer":"https://id.example.com"}),
        json!({"authMode":"none"}),
        json!({"authMode":"token","token":"replacement"}),
    ] {
        // A slot reload after discovery starts background health checks. Keep
        // each observation on its own listener, including the unchanged control.
        for (old, new) in [
            (None, Some("one")),
            (Some("one"), None),
            (Some("one"), Some("two")),
            (Some("one"), Some("one")),
        ] {
            let (_dir, mut service) = TestService::local()?;
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let issuer = "http://127.0.0.1:1";
            service.mutate_config(|raw| {
                raw["hubs"]["work"] = json!({"url":url,"enabled":true,
                    "auth":" OiDc ","oidcIssuer":issuer,"client_id":"client"});
                raw["hubs"]["personal"] = json!({"url":format!("{url}/personal"),"enabled":false,
                    "authMode":"oidc","issuer":issuer,"clientId":"client"});
                Ok(())
            })?;
            let sibling = service.raw_config()?["hubs"]["personal"].clone();
            let config = service.config.config_path.clone();
            let snapshot = || {
                (
                    fs::metadata(&config).unwrap().ino(),
                    fs::read(&config).unwrap(),
                )
            };
            let before = snapshot();
            let dir = service.config.state_dir.clone();
            let account = |hub: &str, subject: Option<&str>| -> Result<(), String> {
                let path = dir.join(format!("oidc-token-{hub}.json"));
                let Some(subject) = subject else {
                    if path.exists() {
                        fs::remove_file(path).map_err(|e| e.to_string())?;
                    }
                    return Ok(());
                };
                let endpoint = if hub == "personal" {
                    format!("{url}/personal")
                } else {
                    url.clone()
                };
                let record = json!({"id_token":subject,"hub_endpoint":endpoint,"token_sha256":crate::core::identity::hash(subject),
                    "expires_at":1,"issuer":issuer,"client_id":"client","verified_user":"alice",
                    "verified_principal_id":format!("oidc:{issuer}|{subject}")});
                crate::support::atomic_write_with_mode(
                    &path,
                    record.to_string().as_bytes(),
                    Some(0o600),
                )
            };
            let mode = changes["authMode"].as_str().unwrap_or("oidc");
            let health =
                json!({"ok":true,"auth_mode":mode,"oidc":{"issuer":issuer,"client_id":"client"}});
            let preview = json!({"op":"paste_hub_invite","parse_only":true,"invite":format!("cito setup --hub work --url {url}"),"changes":changes,"token_url":url});
            let mut save =
                json!({"op":"setup_save_hub","set_default":true,"reviewed_invite":preview});
            account("work", old)?;
            let review = service.action(&preview)?["config"]["review"].clone();
            assert_eq!(review["rejoin"], true);
            save["reviewed_invite"]["revision"] = review["revision"].clone();
            account("personal", new)?;
            assert_eq!(service.action(&preview)?["config"]["review"], review);
            account("work", new)?;
            if old != new {
                assert!(service
                    .action(&save)
                    .unwrap_err()
                    .contains("account changed"));
                assert_eq!(snapshot(), before);
                assert_eq!(
                    listener.accept().unwrap_err().kind(),
                    std::io::ErrorKind::WouldBlock
                );

                // Re-review, then reverse the transition while /health is in flight.
                let fresh = service.action(&preview)?["config"]["review"].clone();
                assert_ne!(fresh, review);
                save["reviewed_invite"]["revision"] = fresh["revision"].clone();
            }
            listener.set_nonblocking(false).unwrap();
            let result = thread::scope(|scope| {
                let server = scope.spawn(|| -> Result<(), String> {
                    let mut stream = crate::core::http_boundary::accept_test_client(&listener)?;
                    stream
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let head =
                        crate::core::http_boundary::read_head(&mut BufReader::new(&stream), 16384)
                            .map_err(|(_, e)| e)?;
                    assert_eq!(head.target, "/health");
                    assert!(!head.headers.contains_key("authorization"));
                    account("work", old)?;
                    respond(&mut stream, 200, &health);
                    if mode == "token" {
                        serve_responses(listener, [(200, json!({"ok":true,"result":{}}))])
                            .join()
                            .unwrap()?;
                    }
                    Ok(())
                });
                let result = service.action(&save);
                server.join().unwrap().unwrap();
                result
            });
            if old != new {
                assert!(result.unwrap_err().contains("account changed"));
                assert_eq!(snapshot(), before);
                continue;
            }
            assert_eq!(result?["committed"], true);
            let saved = service.raw_config()?;
            assert_eq!(saved["default_hub"], "work");
            assert_eq!(saved["hubs"]["work"]["authMode"], mode);
            assert_eq!(
                saved["hubs"]["work"]["clientId"],
                changes["clientId"].as_str().unwrap_or("client")
            );
            assert_eq!(saved["hubs"]["personal"], sibling);
        }
    }
    Ok(())
}

type HostLookup = (String, u16, mpsc::Sender<IpAddr>);

thread_local! {
    static HOST_LOOKUPS: std::cell::RefCell<Option<mpsc::Sender<HostLookup>>> = const { std::cell::RefCell::new(None) };
}

pub(in crate::core) fn resolve_self_join_host(host: &str, port: u16) -> Option<IpAddr> {
    HOST_LOOKUPS.with_borrow(|lookups| {
        let requests = lookups.as_ref()?;
        let (answer, reply) = mpsc::channel();
        requests.send((host.into(), port, answer)).unwrap();
        // Fail closed on timeout so a lock regression releases the blocked publisher.
        Some(
            reply
                .recv_timeout(Duration::from_secs(5))
                .unwrap_or([127, 0, 0, 1].into()),
        )
    })
}

#[test]
fn shared_listener_recognizes_expanded_ipv6_and_custom_dns_aliases() {
    assert!(host_hub::unspecified_bind("0:0:0:0:0:0:0:0"));
    assert!(!host_hub::unspecified_bind("::1"));
    let address = "127.0.0.1:4291".parse().unwrap();
    let (tx, rx) = mpsc::channel::<HostLookup>();
    thread::scope(|scope| {
        let lookup = scope.spawn(move || {
            HOST_LOOKUPS.set(Some(tx));
            host_hub::is_own_host_hub_url("http://alias.example.com:4291", Some(address))
        });
        let (host, port, answer) = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!((host.as_str(), port), ("alias.example.com", 4291));
        answer.send(address.ip()).unwrap();
        assert!(lookup.join().unwrap());
    });
}

#[test]
fn reviewed_join_resolves_before_account_publication_and_rechecks_the_subject() -> Result<(), String>
{
    use std::os::unix::fs::MetadataExt;

    let (_dir, mut service) = TestService::local()?;
    service.action(
        &json!({"op":"set_host_hub","enabled":true,"bind":"127.0.0.1","port":0,"auth_mode":"none"}),
    )?;
    let port = service.host.server.as_ref().unwrap().port();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let config = service.config.clone();
    service.mutate_config(|raw| {
        raw["hubs"]["remote"] = json!({"url":format!("http://remote.example.ts.net:{port}"),"enabled":true});
        for hub in ["work", "personal"] {
            raw["hubs"][hub] = json!({"url":format!("https://hub.example.com/{hub}"),"enabled":false,
                "authMode":"oidc","issuer":issuer,"clientId":"client"});
        }
        Ok(())
    })?;
    let personal = service.raw_config()?["hubs"]["personal"].clone();
    seed_oidc_refresh(&config, &issuer, "personal", "alice")?;
    seed_oidc_refresh(&config, &issuer, "work", "bob")?;
    let snapshot = || {
        (
            fs::metadata(&config.config_path).unwrap().ino(),
            fs::read(&config.config_path).unwrap(),
        )
    };
    let before = snapshot();
    let preview = json!({"op":"paste_hub_invite","parse_only":true,
        "invite":"cito setup --hub work --url https://hub.example.com/work","changes":{"authMode":"none"}});
    let review = service.action(&preview)?;
    assert_eq!(review["config"]["auth_mode"], "none");
    let mut save = json!({"op":"setup_save_hub","set_default":false,"reviewed_invite":preview});
    save["reviewed_invite"]["revision"] = review["config"]["review"]["revision"].clone();
    let service = Arc::new(Mutex::new(service.into_inner()));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    let saving_service = service.clone();
    let (requests, lookups) = mpsc::channel::<HostLookup>();
    let lookup = || {
        let (host, requested, answer) = lookups.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(host, "remote.example.ts.net");
        assert_eq!(requested, port);
        answer
    };
    thread::scope(|scope| {
        let saving = scope.spawn(move || {
            HOST_LOOKUPS.set(Some(requests));
            let run = || http_actions::dispatch_action(&saving_service, &save, None);
            assert_eq!(run().unwrap_err(), host_hub::OWN_HUB_ERROR);
            assert_eq!(snapshot(), before);
            let error = run().unwrap_err();
            assert!(error.contains("account changed"), "{error}");
            assert_eq!(snapshot(), before);
        });
        // Exactly one lookup of the saved profile per attempt: the first
        // observes a self-join, the second races an account publication.
        lookup().send(IpAddr::from([127, 0, 0, 1])).unwrap();
        let pending = lookup();
        assert!(
            service.try_lock().is_ok(),
            "DNS must not own the service mutex"
        );
        let token = sign_oidc_token(&issuer, "alice", now_ms() / 1000 + 600);
        let server = respond_to_refresh(listener, &token);
        let result = crate::core::login::recover_cancellable(
            (&config.state_dir, &config.config_path),
            "personal",
            &personal,
            None,
            false,
            false,
            (&|| false, None),
        );
        server.join().unwrap()?;
        assert_eq!(result?.0, token);
        let published = fs::read(config.state_dir.join("oidc-token-personal.json")).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&published).unwrap()["id_token"],
            token
        );
        // Simulate a separately established account on work. A cache for
        // personal cannot establish identity on work, even for the same issuer.
        seed_oidc_refresh(&config, &issuer, "work", "alice")?;
        pending
            .send([192, 0, 2, 1].into())
            .expect("publication waited for DNS");
        saving.join().unwrap();
        assert!(matches!(
            lookups.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        Ok(())
    })
}

#[test]
fn invite_preview_and_save_agree_on_normalized_fields() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let url = "https://hub.example.com";
    for (fields, port) in [
        (json!({"auth_mode":"none","redirectPort":0}), json!(0)),
        (
            json!({"auth":"none","oidcRedirectPort":65535}),
            json!(65535),
        ),
        (
            json!({"authMode":"NONE","auth_mode":42,"redirect_port":443,"oidcRedirectPort":-1}),
            json!(443),
        ),
        (json!({"auth_mode":"none","redirectPort":null}), Value::Null),
    ] {
        let mut draft = fields;
        draft["url"] = json!(format!(" {url} "));
        draft["name"] = json!("work");
        draft["enabled"] = json!(false);
        let mut action =
            json!({"op":"paste_hub_invite","parse_only":true,"invite":draft.to_string()});
        let before = service.raw_config()?;
        let preview = service.action(&action)?;
        let parsed = &preview["config"];
        assert!(parsed.get("op").is_none());
        assert_eq!(parsed["url"], url);
        assert_eq!(parsed["endpoint"], url);
        assert_eq!(parsed["auth_mode"], "none");
        assert_eq!(parsed["redirect_port"], port);
        assert_eq!(parsed["set_default"], true);
        assert_eq!(service.raw_config()?, before);
        action["parse_only"] = json!(false);
        assert_eq!(service.action(&action)?["committed"], true);
        let saved = &service.raw_config()?["hubs"]["work"];
        assert_eq!(saved["url"], parsed["url"]);
        assert_eq!(saved["authMode"], parsed["auth_mode"]);
        assert_eq!(saved["redirectPort"], parsed["redirect_port"]);
    }
    Ok(())
}

#[test]
fn hub_invite_parser_drops_inactive_edit_fields() -> Result<(), String> {
    use super::host_hub::parse_hub_invite;

    let plain = r#"{"name":"work","url":"https://hub.example.com"}"#;
    let inactive = r#"{"name":"work","url":"https://hub.example.com","edit":false,"original_name":null,"reset_name":false}"#;
    assert_eq!(parse_hub_invite(inactive)?, parse_hub_invite(plain)?);
    assert_eq!(
        parse_hub_invite("cito setup --hub Local --url local://"),
        Err("INVALID_INPUT: Invalid hub invite".into())
    );
    for invite in [
        "cito setup --url https://hub.example.com --trust trusted",
        "cito setup --trust=trusted --url https://hub.example.com",
        "cito setup --url local://",
    ] {
        assert!(parse_hub_invite(invite).is_err());
    }
    Ok(())
}

#[test]
fn explicit_hub_names_round_trip_and_reject_case_folded_collisions() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-hub-name-{}", random_uuid_v4())));
    let config = profile_config(&dir, json!({}));
    let plugins = test_plugins(vec![]);
    let underscore_url = "https://underscore.example.com";
    let hyphen_url = "https://hyphen.example.com";
    let invite_url = "https://invite.example.com";
    let service = Arc::new(Mutex::new(DaemonService::open(&config, &plugins)?));
    {
        let _cleanup = ServiceCleanup {
            service: service.clone(),
        };
        let (endpoint, auth) = http_endpoint(&config)?;
        let save = |action: Value| -> Result<_, String> {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let mut client = TcpStream::connect(address).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let body = action.to_string();
            write!(client, "POST /action HTTP/1.1\r\nHost: {address}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
            client.shutdown(std::net::Shutdown::Write).unwrap();
            let stream = crate::core::http_boundary::accept_test_client(&listener)?;
            http_actions::handle_http(stream, service.clone(), &endpoint);
            let response = crate::plugins::read_http_response(&mut client)?;
            let body: Value = serde_json::from_str(&response.body).unwrap();
            Ok((response.status, body))
        };
        let add = |name, url| {
            save(json!({
                "op":"setup_save_hub","name":name,"name_explicit":true,
                "url":url,"enabled":false,"authMode":"none",
            }))
        };
        let (status, receipt) = add("  Work_Internal  ", underscore_url)?;
        assert_eq!(status, 200, "{receipt}");
        assert_eq!(receipt["committed"], true);
        let read_config = || -> Value {
            serde_json::from_slice(&fs::read(&config.config_path).unwrap()).unwrap()
        };
        let saved = read_config();
        assert_eq!(saved["hubs"]["Work_Internal"]["url"], underscore_url);
        assert!(saved["hubs"].get("Work-Internal").is_none());

        let collision = (
            400,
            json!({"ok":false,"committed":false,"error":"INVALID_INPUT: Hub name already exists"}),
        );
        assert_eq!(add("work_internal", hyphen_url)?, collision);
        let (status, stale) = save(
            json!({"op":"setup_remove_hub","hub":"Work_Internal","expected_profile_generation":"obsolete"}),
        )?;
        assert_eq!(status, 400);
        assert_eq!(stale["error_code"], "STALE_GENERATION");
        assert_eq!(stale["committed"], false);
        assert_eq!(read_config(), saved);

        let (status, receipt) = add("Work-Internal", hyphen_url)?;
        assert_eq!(status, 200, "{receipt}");
        assert_eq!(receipt["committed"], true);
        let saved = read_config();
        assert_eq!(saved["hubs"]["Work_Internal"]["url"], underscore_url);
        assert_eq!(saved["hubs"]["Work-Internal"]["url"], hyphen_url);
        assert_eq!(
            save(json!({
                "op":"setup_save_hub","edit":true,"original_name":"Work-Internal","name":"work_internal",
            }))?,
            collision
        );
        assert_eq!(read_config(), saved);

        let (status, receipt) = save(json!({
            "op":"setup_save_hub","edit":true,"original_name":"local","url":"local://","user":"alice",
        }))?;
        assert_eq!(status, 200, "{receipt}");
        assert_eq!(receipt["committed"], true);
        assert_eq!(read_config()["hubs"]["local"]["user"], "alice");

        let before = fs::read(&config.config_path).unwrap();
        for invite in [
            json!({"name":"local","url":"local://","edit":true,"original_name":"local","user":"eve"}),
            json!({"name":"work","url":"local://","edit":true}),
            json!({"name":"work","url":"local://","original_name":"local"}),
            json!({"name":"work","url":"local://","reset_name":true}),
            json!({"hub":"LOCAL","url":"local://"}),
            json!({"url":"local://"}),
            json!({"url":invite_url,"trust":"trusted"}),
        ] {
            for parse_only in [false, true] {
                assert_eq!(
                    save(
                        json!({"op":"paste_hub_invite","invite":invite.to_string(),"parse_only":parse_only})
                    )?,
                    (
                        400,
                        json!({"ok":false,"committed":false,"error":"INVALID_INPUT: Invalid hub invite"})
                    ),
                    "{invite}, parse_only={parse_only}"
                );
                assert_eq!(fs::read(&config.config_path).unwrap(), before);
            }
        }
        let saved = read_config();
        let invite = |name, url| {
            save(json!({
                "op":"paste_hub_invite",
                "invite":json!({"name":name,"url":url,"enabled":false,"set_default":false}).to_string(),
            }))
        };
        for (name, url, error) in [
            ("local", "local://", "INVALID_INPUT: Invalid hub invite"),
            ("local", invite_url, "INVALID_INPUT: Invalid hub invite"),
            (" Local ", invite_url, "INVALID_INPUT: Invalid hub invite"),
            ("!local", invite_url, "INVALID_INPUT: Invalid hub name"),
            ("___", invite_url, "INVALID_INPUT: Invalid hub invite"),
        ] {
            assert_eq!(
                invite(name, url)?,
                (400, json!({"ok":false,"committed":false,"error":error})),
                "{name}"
            );
            assert_eq!(read_config(), saved);
        }
        let (status, receipt) = invite("Invite_Internal", invite_url)?;
        assert_eq!(status, 200, "{receipt}");
        assert_eq!(receipt["committed"], true);
        let saved = read_config();
        assert_eq!(saved["hubs"]["Invite_Internal"]["url"], invite_url);
        assert!(saved["hubs"].get("Invite-Internal").is_none());
    }
    drop(service);

    let reopened = TestService::open(&config, &plugins)?;
    let settings = reopened.settings();
    let hubs = settings["hubs"].as_array().unwrap();
    for (name, url) in [
        ("Work_Internal", underscore_url),
        ("Work-Internal", hyphen_url),
        ("Invite_Internal", invite_url),
    ] {
        assert_eq!(hubs.iter().find(|h| h["name"] == name).unwrap()["url"], url);
    }
    let local = hubs.iter().find(|h| h["name"] == "local").unwrap();
    assert_eq!(local["url"], "local://");
    assert_eq!(local["user"], "alice");
    assert!(hubs.iter().all(|h| h["name"] != "work_internal"));
    Ok(())
}

#[test]
fn case_only_hub_rename_preserves_oidc_credentials_and_profile() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-hub-case-{}", random_uuid_v4())));
    let config = profile_config(
        &dir,
        json!({
            "hub_order":["local","work-internal"],
            "hubs":{
                "local":{"url":"local://"},
                "work-internal":{"url":"https://hub.example.com","enabled":false,"authMode":"oidc","issuer":"https://id.example.com","clientId":"client"},
            },
        }),
    );
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    fs::write(
        config.state_dir.join("oidc-token-work-internal.json"),
        "retained credential",
    )
    .unwrap();
    service.state.db.execute("INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_listener_id,from_title,message,created_at,expires_at_ms,state,batch_id,batch_card,queue_written) VALUES('work-internal','s1','node',1,1,'alice','host','alice-abcdef1234567890','','literal work-internal:s1','now',0,'STORED_PASSIVE','batch','old card',1)", &[])?;
    let rename = json!({"op":"setup_save_hub","edit":true,"original_name":"work-internal","name":"Work-Internal"});
    service.state.db.execute("CREATE TRIGGER interrupt_rename BEFORE UPDATE OF hub ON local_signals BEGIN SELECT RAISE(ABORT,'interrupted move'); END", &[])?;
    let interrupted = service.action(&rename)?;
    assert_eq!(interrupted["committed"], true);
    assert!(
        string(&interrupted, "warning").contains("interrupted move"),
        "{interrupted}"
    );
    let pending = service.raw_config()?;
    assert_eq!(pending["pending_hub_rename"]["from"], "work-internal");
    assert_eq!(pending["pending_hub_rename"]["to"], "Work-Internal");
    assert_eq!(
        service
            .state
            .db
            .query("SELECT hub FROM local_signals WHERE signal_id='s1'", &[])?[0]["hub"],
        "work-internal"
    );
    service
        .state
        .db
        .execute("DROP TRIGGER interrupt_rename", &[])?;
    drop(service);
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    assert!(service.raw_config()?.get("pending_hub_rename").is_none());
    // Reproduce interruption after both moves but before marker retirement.
    fs::write(&config.config_path, pending.to_string()).unwrap();
    service.reload_slots()?;
    assert!(service.raw_config()?.get("pending_hub_rename").is_none());
    assert_eq!(service.action(&rename)?["committed"], true);
    assert_eq!(service.action(&rename)?["committed"], true);
    let rows = service.state.db.query(
        "SELECT hub,batch_id,batch_card,queue_written FROM local_signals WHERE signal_id='s1'",
        &[],
    )?;
    assert_eq!(
        rows,
        [
            json!({"hub":"Work-Internal","batch_id":"batch","queue_written":1,"batch_card":"old card"})
        ]
    );
    assert!(service.state.matches_hub_alias(
        "work-internal",
        "Work-Internal",
        "https://HUB.example.com:443/"
    )?);
    assert!(!service.state.matches_hub_alias(
        "work-internal",
        "Work-Internal",
        "https://hub.example.com/other"
    )?);
    let saved = service.raw_config()?;
    assert!(saved["hubs"].get("work-internal").is_none());
    assert_eq!(saved["hubs"]["Work-Internal"]["authMode"], "oidc");
    assert_eq!(saved["hub_order"], json!(["local", "Work-Internal"]));
    // Checking path existence alone cannot distinguish casing on APFS.
    let token_files: Vec<_> = fs::read_dir(&config.state_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("oidc-token-"))
        .collect();
    assert_eq!(token_files, ["oidc-token-.Work-.Internal.json"]);
    assert_eq!(
        config.state_dir.join(&token_files[0]),
        crate::core::login::cache_path(&config.state_dir, "Work-Internal")?
    );
    assert_eq!(
        fs::read_to_string(config.state_dir.join(&token_files[0])).unwrap(),
        "retained credential"
    );
    service.action(
        &json!({"op":"setup_save_hub","edit":true,"original_name":"Work-Internal","name":"office"}),
    )?;
    let endpoint = "https://hub.example.com";
    assert!(service
        .state
        .matches_hub_alias("work-internal", "office", endpoint)?);
    service.action(&json!({"op":"setup_save_hub","name_explicit":true,"name":"work-internal","url":"https://other.example.com","enabled":false}))?;
    assert!(!service
        .state
        .matches_hub_alias("work-internal", "office", endpoint)?);
    assert!(service
        .state
        .matches_hub_alias("Work-Internal", "office", endpoint)?);
    service.action(&json!({"op":"setup_save_hub","edit":true,"original_name":"office","url":"https://hub.example.com/new"}))?;
    assert!(!service
        .state
        .matches_hub_alias("Work-Internal", "office", endpoint)?);
    Ok(())
}

#[test]
fn mcp_send_accepts_mixed_case_hub_prefixes_but_not_mixed_case_harnesses() {
    use crate::plugins::{validate_harness_id, validate_hub_name};
    assert!(validate_hub_name("local"));
    assert!(validate_hub_name("Work-Internal"));
    assert!(validate_hub_name(&"A".repeat(32)));
    for name in ["", "Local", "LOCAL", "-Work", "Wörk", &"A".repeat(33)] {
        assert!(!validate_hub_name(name), "{name}");
    }
    assert!(validate_harness_id("work-internal"));
    assert!(!validate_harness_id("Work-Internal"));

    let tools = crate::core::mcp_protocol::tools_list();
    let schema = |name| {
        &tools["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap()["inputSchema"]["properties"]
    };
    for tool in tools["tools"].as_array().unwrap() {
        assert_eq!(
            tool["inputSchema"]["properties"]["hub"],
            schema("cito_send")["hub"]
        );
    }
    assert_eq!(
        schema("cito_find")["harness"]["pattern"],
        "^[a-z0-9][a-z0-9_-]{0,31}$"
    );
    let validate_to = |to| {
        crate::core::mcp_protocol::validate_tool_input(
            "cito_send",
            &json!({"to":to,"message":"hello"}),
        )
    };
    assert!(validate_to("Work-Internal:alice/fixture#abc").is_ok());
    assert!(validate_to("Local:alice/fixture#abc").is_err());
    assert!(validate_to("Work-Internal:alice/Fixture#abc").is_err());
}

#[test]
fn hub_edit_without_name_reset_preserves_the_existing_alias() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-hub-alias-{}", random_uuid_v4())));
    let url = "https://canonical.example.com";
    let config = profile_config(
        &dir,
        json!({"defaultHub":"personal","hostHub":{"enabled":false},"defaultScope":"self","hubs":{"personal":{"natsUrl":"local://","defaultScope":"self"},"work":{"url":url,"enabled":false,"autoListen":true}}}),
    );
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    for auto_listen in [false, true] {
        let mut action = json!({
            "op":"setup_save_hub","edit":true,"original_name":"work","autoListen":auto_listen,
        });
        if auto_listen {
            action["reset_name"] = json!(false);
        }
        assert_eq!(service.action(&action)?["committed"], true);
        let raw = service.raw_config()?;
        let saved = &raw["hubs"]["work"];
        assert_eq!(raw["default_hub"], "personal");
        assert_eq!(raw["host_hub"]["enabled"], false);
        for key in ["defaultHub", "hostHub", "defaultScope"] {
            assert!(raw.get(key).is_none(), "{key}");
        }
        let personal = &raw["hubs"]["personal"];
        assert_eq!(personal["url"], "local://");
        assert!(personal.get("natsUrl").is_none());
        assert!(personal.get("defaultScope").is_none());
        assert_eq!(saved["url"], url);
        assert_eq!(saved["autoListen"], auto_listen);
        assert!(saved.get("reset_name").is_none());
        assert!(raw["hubs"].get("canonical").is_none());
    }
    service.action(
        &json!({"op":"setup_save_hub","edit":true,"original_name":"personal","reset_name":true,"name":"remote","url":"local://"}),
    )?;
    let raw = service.raw_config()?;
    assert_eq!(raw["default_hub"], "personal");
    assert_eq!(raw["hubs"]["personal"]["url"], "local://");
    assert!(raw["hubs"]["personal"].get("reset_name").is_none());
    Ok(())
}

#[test]
fn disabled_hub_does_not_probe_or_trust_a_submitted_discovery_name() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    for mut profile in [
        json!({"enabled":false}),
        json!({"disabled":true}),
        json!({"enabled":true,"disabled":true}),
    ] {
        profile["url"] = json!(url);
        profile["discovered_name"] = json!("forged");
        let (cfg, _, outcome) =
            crate::core::config::admit_hub_config(&Value::Null, profile, false, true, None)
                .unwrap();
        assert!(matches!(outcome, HubProbeOutcome::Skipped));
        assert!(cfg.get("discovered_name").is_none());
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}

#[test]
fn hub_save_distinguishes_invalid_health_and_unverified_access() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let before = service.raw_config()?;
    for (status, body) in [
        (404, json!({"ok":true,"auth_mode":"none"})),
        (200, json!({"auth_mode":"token"})),
        (200, json!({"ok":true})),
        (200, json!({"ok":true,"auth_mode":"other"})),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = serve_responses(listener, [(status, body)]);
        let result = service
            .action(&json!({"op":"setup_save_hub","name":"studio","name_explicit":true,"url":url}));
        server.join().unwrap()?;
        assert_eq!(
            result.unwrap_err(),
            "INVALID_INPUT: Reached server, but this URL is not a Cito Hub."
        );
        assert_eq!(service.raw_config()?, before);
    }
    for (name, rpc) in [
        ("studio", (503, json!({"message":"Try again"}))),
        ("personal", (200, json!({"ok":true}))),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = serve_responses(
            listener,
            [(200, json!({"ok":true,"auth_mode":"token"})), rpc],
        );
        let receipt = service.action(&json!({"op":"setup_save_hub","name":name,"name_explicit":true,"url":url,"token":"shared-key"}))?;
        server.join().unwrap()?;
        assert_eq!(receipt["committed"], true);
        assert!(string(&receipt, "warning").contains("could not be verified"));
        assert_eq!(service.raw_config()?["hubs"][name]["token"], "shared-key");
    }
    Ok(())
}

#[test]
fn hub_discovery_releases_service_and_config_locks_and_fences_concurrent_edits(
) -> Result<(), String> {
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::mpsc;
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-discovery-{}", random_uuid_v4())));
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let config = test_config(&dir);
    fs::write(&config.config_path, "{}").map_err(|e| e.to_string())?;
    let service = Arc::new(Mutex::new(DaemonService::open(
        &config,
        &test_plugins(vec![]),
    )?));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    let result = (|| -> Result<(), String> {
        service
            .lock()
            .unwrap()
            .set_hub_error("suggestion", "other profile error".into(), false);
        for (op, requested, explicit, concurrent, target) in [
            ("setup_save_hub", "suggestion", false, false, "team_hub"),
            ("setup_save_hub", "127", false, false, "remote"),
            ("setup_save_hub", "work", true, true, "work"),
            ("setup_save_hub", "work", true, false, "work"),
            ("paste_hub_invite", "alias", false, true, "alias"),
            ("paste_hub_invite", "alias", false, false, "alias"),
            ("paste_hub_invite", "", false, false, "team_hub-2"),
            ("setup_save_hub", "team_hub-2", false, false, "team_hub-2"),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
            let port = listener.local_addr().map_err(|e| e.to_string())?.port();
            let url = format!("http://127.1:{port}");
            let (started, observed) = mpsc::sync_channel(1);
            let (release, wait) = mpsc::sync_channel(1);
            let server = test_worker(move || -> Result<(), String> {
                let mut stream = crate::core::http_boundary::accept_test_client(&listener)?;
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .map_err(|e| e.to_string())?;
                let mut bytes = [0; 4096];
                stream.read(&mut bytes).map_err(|e| e.to_string())?;
                started.send(()).map_err(|e| e.to_string())?;
                wait.recv_timeout(Duration::from_secs(3))
                    .map_err(|e| e.to_string())?;
                let mut health = json!({"ok":true,"auth_mode":"oidc","oidc":{"issuer":"http://127.0.0.1:1","client_id":"client","redirect_port":4280}});
                if target != "remote" {
                    health["name"] = json!("team_hub");
                }
                let body = health.to_string();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .map_err(|e| e.to_string())
            });
            let mut action = json!({"op":op,"name":requested,"name_explicit":explicit,"url":url,"edit":requested == "team_hub-2"});
            if op == "paste_hub_invite" {
                action = json!({"op":op,"invite":json!({"hub":requested,"url":url}).to_string()});
            }
            let worker_service = service.clone();
            let worker = test_worker(move || {
                super::http_actions::dispatch_action(&worker_service, &action, None)
            });
            observed
                .recv_timeout(Duration::from_secs(3))
                .map_err(|e| e.to_string())?;
            let s = service
                .try_lock()
                .map_err(|_| "Discovery held the service mutex")?;
            crate::core::config::with_config_lock(&config.config_path, || Ok(()))?;
            if concurrent {
                s.mutate_config(|raw| {
                    raw["theme"] = json!(target);
                    Ok(())
                })?;
            }
            release.send(()).map_err(|e| e.to_string())?;
            drop(s);
            let saved = worker.join().map_err(|_| "Discovery worker panicked")?;
            server.join().map_err(|_| "Health fixture panicked")??;
            if concurrent {
                assert!(saved.unwrap_err().contains("Configuration changed"));
            } else {
                assert_eq!(saved?["committed"], true);
                let s = service.lock().map_err(|_| "Daemon lock poisoned")?;
                assert_eq!(s.hub_error("suggestion").unwrap().0, "other profile error");
                let entry = &s.raw_config()?["hubs"][target];
                assert_eq!(entry["url"], url);
                assert_eq!(entry["redirectPort"], 4280);
                assert!(entry.get("discovered_name").is_none());
                assert!(entry.get("name_explicit").is_none());
                assert_eq!(
                    s.settings()["hubs"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|hub| hub["name"] == target)
                        .unwrap()["redirect_port"],
                    4280
                );
            }
        }
        Ok(())
    })();
    result
}

pub(super) fn settle_setup_inspections(service: &mut DaemonService) {
    service.refresh_setup_inspections();
    let deadline = Instant::now() + Duration::from_secs(15);
    while service
        .setup
        .inspections
        .values()
        .any(|entry| entry.worker.is_some())
    {
        assert!(Instant::now() < deadline, "Setup inspection did not settle");
        service.refresh_setup_inspections();
        thread::sleep(Duration::from_millis(2));
    }
}

fn take_state_frame(ui: &UiMailbox) -> Value {
    ui.pending
        .lock()
        .unwrap()
        .drain(..)
        .map(|(_, bytes)| serde_json::from_slice::<Value>(&bytes).unwrap())
        .rfind(|frame| frame["op"] == "state")
        .expect("Missing state frame")
}

#[test]
fn background_push_projects_current_human_channels_and_complete_ordered_hubs() -> Result<(), String>
{
    let mut fixture = event_tests::Fixture::new()?;
    let service = &mut fixture.service;
    service.mutate_config(|raw| {
        raw["hubs"]["archive"] = json!({"url":"https://archive.example.com","enabled":false});
        raw["hubs"]["work"]["redirect_port"] = json!(4321);
        Ok(())
    })?;
    service.reload_slots()?;
    let ui = Arc::new(UiMailbox::default());
    service.companion.mailbox = Some(ui.clone());
    service.push_ui();
    let initial = take_state_frame(&ui);
    let names = |rows: &Value| {
        rows.as_array()
            .unwrap()
            .iter()
            .map(|r| r["name"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(&initial["settings"]["hubs"]),
        ["local", "work", "archive"]
    );
    assert_eq!(names(&initial["hubs"]), ["local", "work"]);
    assert_eq!(initial["hubs"][1]["redirect_port"], 4321);
    let channels = |frame: &Value| {
        frame["listeners"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["hub"] == "work" && r["harness"] == "human")
            .unwrap()["channels"]
            .clone()
    };
    assert_ne!(channels(&initial), json!(["Laptop"]));
    service.slot("work")?.human_request("human_device_attach", &json!({"channel_id":"second:human","host_id":"second","host_name":"Laptop","binding_generation":1,"owner_token":"fixture"}))?;
    service.push_ui();
    let status = take_state_frame(&ui);
    let full = service.snapshot()?;
    assert!(status.get("settings").is_none());
    for frame in [&status, &full] {
        assert!(frame.get("sessions").is_none());
        assert!(frame.get("host_name").is_none());
        assert_eq!(channels(frame), json!(["Laptop"]));
    }
    assert!(full["settings"]["host_name"]["effective"].is_string());
    assert_eq!(status["hubs"], full["hubs"]);
    let mut expected = full["settings"]["hubs"].as_array().unwrap()[..2].to_vec();
    for hub in &mut expected {
        hub["available_count"] = json!(0);
        hub["needs_reload_count"] = json!(0);
        hub["fleet_active_count"] = json!(0);
        hub["fleet_offline_count"] = json!(0);
    }
    assert_eq!(status["hubs"], json!(expected));
    Ok(())
}

#[test]
fn hub_order_actions_include_implicit_local_and_keep_default_independent() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let raw = json!({"defaultHub":"work","hubs":{"work":{"url":"http://127.0.0.1:1"},"archive":{"url":"https://hub.example.com","enabled":false}}});
    for (action, default, order) in [
        (
            json!({"op":"setup_set_default_hub","hub":"local"}),
            "local",
            json!(["work", "local", "archive"]),
        ),
        (
            json!({"op":"setup_reorder_hub","hub":"local","direction":"up"}),
            "work",
            json!(["local", "work", "archive"]),
        ),
    ] {
        service.mutate_config(|v| {
            *v = raw.clone();
            Ok(())
        })?;
        service.reload_slots()?;
        service.action(&action)?;
        assert_eq!(service.snapshot()?["hub"], default);
        assert_eq!(service.raw_config()?["hub_order"], order);
    }
    Ok(())
}

#[test]
fn hub_order_actions_persist_and_rank_settings_directory_and_mcp() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-hub-order-{}", random_uuid_v4())));
    let engine = TestEngine(HubEngine::open(&dir.join("work"))?);
    let work = engine.start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
    let config = profile_config(
        &dir,
        json!({"defaultHub":"local","hubs":{
            "local":{"url":"local://"},"work":{"url":format!("http://{}", work.address)},"archive":{"url":"https://archive.example.com","enabled":false}
        }}),
    );
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    let ui = Arc::new(UiMailbox::default());
    service.companion.mailbox = Some(ui.clone());
    service.push_ui();
    assert_eq!(take_state_frame(&ui)["hubs"][0]["name"], "local");
    let receipt = service.action(
        &json!({"op":"setup_reorder_hub","hub":"work","direction":"up","request_id":"reorder"}),
    )?;
    assert_eq!(receipt["committed"], true);
    let reorder = take_state_frame(&ui);
    assert_eq!(reorder["request_id"], "reorder");
    assert_eq!(reorder["settings"]["hubs"][0]["name"], "work");
    assert_eq!(
        service.raw_config()?["hub_order"],
        json!(["work", "local", "archive"])
    );

    let before = service.raw_config()?;
    for invalid in [
        json!({"op":"setup_reorder_hub","hub":"work","direction":"left"}),
        json!({"op":"setup_reorder_hub","hub":"missing","direction":"down"}),
        json!({"op":"setup_set_default_hub","hub":"archive"}),
        json!({"op":"setup_set_default_hub","hub":1}),
    ] {
        assert!(service
            .action(&invalid)
            .unwrap_err()
            .starts_with("INVALID_INPUT:"));
    }
    assert_eq!(service.raw_config()?, before);
    for (hub, direction) in [("work", "up"), ("archive", "down")] {
        service.action(&json!({"op":"setup_reorder_hub","hub":hub,"direction":direction}))?;
        assert_eq!(service.raw_config()?, before);
    }
    service.action(&json!({"op":"setup_reorder_hub","hub":"local","direction":"down"}))?;
    assert_eq!(
        service.raw_config()?["hub_order"],
        json!(["work", "archive", "local"])
    );
    let directory = service.action(&json!({"op":"query_directory"}))?;
    assert_eq!(directory["peers"][0]["hub"], "work");
    let find = service.tool("cito_find", &json!({"limit":1}), &json!({}))?;
    assert_eq!(find["listeners"][0]["hub"], "local");
    assert_eq!(
        service.action(&json!({"op":"setup_set_default_hub","hub":"work"}))?["committed"],
        true
    );
    let raw = service.raw_config()?;
    assert!(raw.get("defaultHub").is_none());
    assert_eq!(raw["default_hub"], "work");
    assert_eq!(service.settings()["settings_hub"], "work");
    let find = service.tool("cito_find", &json!({"limit":1}), &json!({}))?;
    assert_eq!(find["listeners"][0]["hub"], "work");

    // Out-of-band order changes must invalidate the background status frame too.
    service.action(&json!({"op":"close_directory"}))?;
    take_state_frame(&ui);
    service.mutate_config(|v| {
        v["hub_order"] = json!(["local", "work", "archive"]);
        Ok(())
    })?;
    service.push_ui();
    let reordered = take_state_frame(&ui);
    assert!(reordered.get("settings").is_none());
    assert_eq!(reordered["hubs"][0]["name"], "local");
    service.action(&json!({"op":"setup_remove_hub","hub":"work"}))?;
    assert_eq!(
        service.raw_config()?["hub_order"],
        json!(["local", "archive"])
    );
    assert_eq!(service.snapshot()?["hub"], "local");
    service.action(&json!({"op":"setup_disconnect_all","purge_data":true}))?;
    assert!(service.raw_config()?.get("hub_order").is_none());
    Ok(())
}

#[test]
fn update_projection_explains_only_unmanaged_ownership() -> Result<(), String> {
    use updater::{Release, UnmanagedReason};

    let (_dir, mut service) = TestService::local()?;
    let initial = service.settings();
    assert_eq!(initial["update"]["state"], "unchecked");
    assert!(initial["update"].get("unmanaged_reason").is_none());

    let release = Release {
        latest_version: "0.99.0".into(),
        release_url: "https://example.com/releases/tag/v0.99.0".into(),
    };
    service.updates.known = Some(UpdateState::Available(release.clone()));
    for (reason, wire) in [
        (UnmanagedReason::UnsignedOrDevBuild, "unsigned_or_dev_build"),
        (UnmanagedReason::OutsideApplications, "outside_applications"),
    ] {
        service.updates.ownership = Some(InstallOwnership::Unmanaged(reason));
        let update = &service.settings()["update"];
        assert_eq!(update["install_ownership"], "unmanaged");
        assert_eq!(update["state"], "unmanaged");
        assert_eq!(update["unmanaged_reason"], wire);
        assert!(update["latest_version"].is_null());
    }

    for (owner, known, wire, state) in [
        (
            InstallOwnership::StandaloneManaged,
            UpdateState::Available(release.clone()),
            "standalone_managed",
            "available",
        ),
        (
            InstallOwnership::HomebrewManaged,
            UpdateState::HomebrewAvailable(release),
            "homebrew_managed",
            "homebrew_available",
        ),
    ] {
        service.updates.ownership = Some(owner);
        service.updates.known = Some(known);
        let update = &service.settings()["update"];
        assert_eq!(update["install_ownership"], wire);
        assert_eq!(update["state"], state);
        assert_eq!(update["latest_version"], "0.99.0");
        assert!(update.get("unmanaged_reason").is_none());
    }
    Ok(())
}

#[test]
fn updater_admits_off_loop_and_settles_only_the_requesting_mailbox() -> Result<(), String> {
    let (_dir, mut s) = TestService::local()?;
    let mailbox = Arc::new(UiMailbox::default());
    s.set_ui(mailbox.clone());
    for (op, progress) in [
        ("check_for_updates", "checking"),
        ("install_update", "installing"),
    ] {
        let rev = s.ui_revision(None)?;
        let action = json!({"op":op, "version":"1.0.0", "confirm_major":true, "request_id":op});
        let admitted = s.action(&action)?;
        assert_eq!(admitted["accepted"], true);
        assert_eq!(admitted["request_id"], op);
        assert!(s.action(&action).unwrap_err().contains("in progress"));
        let running = s.ui_revision(None)?;
        assert_ne!(running, rev);
        assert_eq!(running["update"]["progress"], progress);
        assert_eq!(s.snapshot()?["update"], running["update"]);
        assert_eq!(s.settings()["update"], running["update"]);
        mailbox.pending.lock().unwrap().clear();
        let deadline = Instant::now() + Duration::from_secs(3);
        while matches!(s.updates.phase, UpdatePhase::Running { .. }) {
            assert!(Instant::now() < deadline);
            s.poll_updates();
            thread::yield_now();
        }
        let terminal: Value = serde_json::from_slice(&mailbox.next().unwrap()).unwrap();
        assert_eq!(terminal["request_id"], op);
        assert_eq!(terminal["source_op"], op);
        assert_eq!(terminal["ok"], op == "check_for_updates");
        assert_eq!(terminal["update"]["install_ownership"], "unmanaged");
        assert_eq!(
            terminal["update"]["unmanaged_reason"],
            "unsigned_or_dev_build"
        );
        assert_eq!(
            terminal["update"]["error"].is_string(),
            op == "install_update"
        );
        assert_eq!(terminal["update"], s.ui_revision(None)?["update"]);
        assert_ne!(s.ui_revision(None)?["update"], running["update"]);
    }
    let cache = s.config.state_dir.join(crate::core::update_work::CACHE);
    fs::write(&cache, "old cache").unwrap();
    s.action(&json!({"op":"check_for_updates","request_id":"retired"}))?;
    let replacement = Arc::new(UiMailbox::default());
    s.set_ui(replacement.clone());
    s.action(&json!({"op":"setup_disconnect_all", "purge_data":true}))?;
    assert!(!cache.exists());
    assert!(replacement.pending.lock().unwrap().iter().all(|(_, line)| {
        serde_json::from_slice::<Value>(line).unwrap()["request_id"] != "retired"
    }));
    let reset = &s.settings()["update"];
    assert_eq!(reset["progress"], "idle");
    assert_eq!(reset["state"], "unmanaged");
    assert_eq!(reset["unmanaged_reason"], "unsigned_or_dev_build");
    assert!(reset["error"].is_null() && reset["latest_version"].is_null());
    Ok(())
}

#[test]
fn updater_fences_cold_direct_start_before_daemon_ownership() -> Result<(), String> {
    let (_dir, service) = TestService::local()?;
    let config = &service.config;
    // The endpoint is vacant but an updater owns handover. Hold daemon.lock too:
    // direct startup must reject at admission, not enter the owner path or serve.
    let fence = fs::File::open(&config.state_dir).unwrap();
    fence.try_lock().unwrap();
    let _owner = crate::setup::acquire_daemon_owner(&config.state_dir)?;
    let error = run_daemon_inner(
        config,
        &service.plugins,
        TcpListener::accept,
        crate::support::poll_until,
    )
    .unwrap_err();
    assert!(error.contains("Update handover in progress"), "{error}");
    assert!(matches!(crate::plugins::handover_stale_daemon(config), Err(e) if e == error));
    assert_eq!(crate::plugins::ensure_daemon(config).unwrap_err(), error);
    drop(fence);
    assert!(matches!(
        crate::plugins::handover_stale_daemon(config)?,
        crate::plugins::DaemonAdmission::Start(Some(_))
    ));
    Ok(())
}

#[test]
fn staged_helper_exit_releases_update_admission_and_preserves_the_diagnostic() -> Result<(), String>
{
    use std::process::{Command, Stdio};
    let (_dir, mut s) = TestService::local()?;
    let dir = s.config.state_dir.clone();
    let work = dir.join(crate::core::update_work::WORK);
    fs::create_dir(&work).unwrap();
    for detail in [Some("Handover identity changed"), None] {
        let child = Command::new("/bin/sh").current_dir(&work).args(["-c", "echo staged; read detail; if [ -n \"$detail\" ]; then printf %s \"$detail\" > handover-error; fi; exit 1"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let (mut resume, worker) = updater::track_staged(&dir, child, || {})?;
        s.updates.observe_restart_recovery(worker);
        assert_eq!(s.updates.projection()["restart_status"], "recovering");
        assert!(s.check_update_reset().is_err());
        assert!(s.retire_update_check().is_none());
        s.poll_updates();
        assert_eq!(s.updates.projection()["progress"], "staged");
        writeln!(resume, "{}", detail.unwrap_or_default()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while matches!(s.updates.phase, UpdatePhase::Recovering(_)) {
            assert!(Instant::now() < deadline);
            s.poll_updates();
            thread::yield_now();
        }
        assert!(s.retire_update_check().is_none());
        let update = s.updates.projection();
        assert_eq!(update["progress"], "failed");
        assert_eq!(update["restart_status"], "failed");
        assert!(update["error"]
            .as_str()
            .unwrap()
            .contains(detail.unwrap_or("helper exited")));
        assert!(s.check_update_reset().is_ok());
        assert!(!work.join("handover-error").exists());
    }
    Ok(())
}

#[test]
fn staged_restart_requires_the_attached_generation_and_a_single_use_decision() -> Result<(), String>
{
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    for mode in [
        "confirm",
        "cancel",
        "replaced",
        "disconnected",
        "headless",
        "expired",
    ] {
        let (_root, mut s) = TestService::local()?;
        s.updates.next_check = Instant::now() + DaemonUpdates::INTERVAL;
        if mode != "headless" {
            s.set_ui(Arc::default());
        }
        let generation = s.companion.generation;
        let dir = s.config.state_dir.clone();
        let marker = dir.join("decision");
        let child = Command::new("/bin/sh")
            .current_dir(&dir)
            .args([
                "-c",
                "echo verifying; echo staged; read -r reply; printf %s \"$reply\" >decision",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let verifying = Arc::new(AtomicBool::new(false));
        let transition = verifying.clone();
        let (go, ready) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let worker = test_worker(move || {
            ready.recv().unwrap();
            let result = updater::track_staged(&dir, child, || {
                transition.store(true, Ordering::Release);
                tx.send(()).unwrap();
                ready.recv().unwrap();
            });
            UpdateOutcome::Install(InstallOwnership::StandaloneManaged, result)
        });
        s.updates.phase = UpdatePhase::Running {
            command: UpdateCommand::Install {
                version: "0.30.1".into(),
                confirm_major: false,
                verifying,
                restart_id: "restart-approval".into(),
            },
            request: Some((generation, json!("install"))),
            worker,
        };
        assert_eq!(s.updates.projection()["progress"], "installing");
        go.send(()).unwrap();
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(s.updates.projection()["progress"], "verifying");
        if mode == "replaced" {
            s.set_ui(Arc::default());
        }
        go.send(()).unwrap();
        s.finish_update();
        let staged = s.updates.projection();
        assert_eq!(staged["progress"], "staged");
        if !matches!(mode, "headless" | "replaced") {
            assert!(!marker.exists());
            assert!(staged["restart_request"].is_string());
            assert_eq!(staged["restart_status"], "awaiting_confirmation");
            let reply = json!({"op":"confirm_staged_restart", "restart_request":staged["restart_request"], "confirm":mode == "confirm", "request_id":9});
            assert!(s.confirm_staged_restart(&reply, None).is_err());
            assert!(s
                .confirm_staged_restart(&reply, Some(generation + 1))
                .is_err());
            if mode == "disconnected" {
                s.disconnect_ui();
            } else if mode == "expired" {
                s.updates
                    .expire_restart_offer(Instant::now() + Duration::from_secs(600));
            } else {
                let receipt = s.confirm_staged_restart(&reply, Some(generation))?;
                assert_eq!(receipt["request_id"], 9);
                assert_eq!(receipt["committed"], mode == "confirm");
                assert_eq!(receipt["update"], s.ui_revision(None)?["update"]);
                if mode == "confirm" {
                    s.disconnect_ui(); // Closing the companion cannot cancel the confirmed helper.
                }
            }
            assert!(s.confirm_staged_restart(&reply, Some(generation)).is_err());
        } else {
            assert!(staged["restart_request"].is_null());
        }
        let confirmed = matches!(mode, "headless" | "confirm");
        assert_eq!(
            s.updates.projection()["restart_status"],
            if confirmed { "confirmed" } else { "cancelling" }
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        while matches!(s.updates.phase, UpdatePhase::Restarting(..)) {
            assert!(Instant::now() < deadline);
            s.poll_updates();
            thread::yield_now();
        }
        assert_eq!(
            fs::read_to_string(marker).unwrap(),
            if confirmed { "restart" } else { "" }
        );
        assert_eq!(
            s.updates.projection()["restart_status"],
            if confirmed { "completed" } else { "cancelled" }
        );
        assert!(s.check_update_reset().is_ok());
    }
    Ok(())
}

#[test]
fn directory_open_refreshes_once_while_queries_search_the_installed_inventory() -> Result<(), String>
{
    let mut fixture = event_tests::Fixture::new()?;
    fixture.service.shutdown();
    let mut daemon = TestService::open(&fixture.service.config, &fixture.service.plugins)?;
    let s = &mut daemon;
    // Warm the retained cache and its 30-second scan interval first: simply
    // opening the surface (background demand) cannot cause the next scan.
    s.refresh_available()?;
    let root = s.config.config_path.parent().unwrap().to_owned();
    let scans = || {
        fs::read_to_string(root.join("calls.jsonl"))
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|v| v["request"]["op"] == "discover_sessions")
            .count()
    };
    let initial_scans = scans();
    let query = |text: &str| json!({"op":"query_directory","hub":"local","query":text});
    let before = s.action(&query(""))?;
    assert_eq!(before["local_candidates"][0]["session_id"], "initial");
    fs::write(root.join("session"), "new-note").unwrap();
    let ui = Arc::new(UiMailbox::default());
    s.set_ui(ui.clone());
    let generation = Some(s.companion.generation);
    // Block an older search so the burst supersedes even the open request.
    // Its discovery demand must survive despite never reaching the worker.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    s.replace_slot(HubClient::new(
        "work".into(),
        json!({"url":url}),
        "alice",
        None,
    ));
    let service = Arc::new(Mutex::new(daemon.into_inner()));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    http_actions::dispatch_action(
        &service,
        &json!({"op":"query_directory","hub":"work","request_id":"older"}),
        generation,
    )?;
    let mut stream = crate::core::http_boundary::accept_test_client(&listener)?;
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut reader = BufReader::new(&stream);
    let head = crate::core::http_boundary::read_head(&mut reader, 16384).map_err(|(_, e)| e)?;
    let mut body = vec![0; head.length];
    reader.read_exact(&mut body).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["op"],
        "kv_snapshot"
    );
    http_actions::dispatch_action(
        &service,
        &json!({"op":"open_directory","hub":"local","request_id":"open"}),
        generation,
    )?;
    for text in ["new", "new-", "new-note"] {
        let mut action = query(text);
        action["request_id"] = json!(text);
        assert_eq!(
            http_actions::dispatch_action(&service, &action, generation)?["ok"],
            true
        );
    }
    let worker = service
        .lock()
        .unwrap()
        .companion
        .directory_worker
        .take()
        .unwrap();
    respond(
        &mut stream,
        200,
        &json!({"ok":true,"result":{"entries":[]}}),
    );
    worker.join().unwrap();
    let mut pages = Vec::new();
    while !ui.pending.lock().unwrap().is_empty() {
        let frame: Value = serde_json::from_slice(&ui.next().unwrap()).unwrap();
        assert_ne!(frame["op"], "error", "{frame}");
        if frame["op"] == "directory" {
            pages.push(frame);
        }
    }
    assert_eq!(pages.len(), 1, "{pages:?}");
    let empty = &pages[0];
    assert_eq!(empty["request_id"], "new-note");
    assert_eq!(empty["query"], "new-note");
    assert_eq!(empty["hub"], "local");
    let mut s = service.lock().unwrap();
    assert_eq!(empty["local_candidates"], json!([]));
    assert_eq!(
        scans(),
        initial_scans,
        "Directory performed synchronous discovery"
    );
    let revision = s.ui_revision(None)?;
    let activity = s.discovery.session_activity.as_ref().unwrap();
    let observed = activity.completion_revision();
    s.poll()?;
    s.discovery
        .session_activity
        .as_ref()
        .unwrap()
        .wait_for_completion(observed, Instant::now() + Duration::from_secs(3));
    // A UI publication between worker completion and cache installation must
    // not consume the invalidation intended for the newly installed rows.
    s.push_ui();
    ui.pending.lock().unwrap().clear();
    s.poll()?;
    assert_ne!(
        revision["activity_revision"],
        s.ui_revision(None)?["activity_revision"]
    );
    assert!(take_state_frame(&ui)["activity_hub"].is_string());
    let after = s.action(&query("new-note"))?;
    for key in ["peers", "shown_count", "matched_count", "online_count"] {
        assert_eq!(empty[key], after[key], "{key}");
    }
    let rows = &after["local_candidates"];
    assert_eq!(
        rows,
        &json!([{"harness":"agent","harness_label":"agent","session_id":"new-note","title":"Work","custom_title":false,"cwd":"/workspace","repo":"","branch":"","hub":"local","endpoint_pid":null,"hub_ready":true,"endpoint_ready":false,"ready_to_listen":false,"listen_readiness":"endpoint_unavailable","needs_reload":false,"reload_command":null,"last_active_ms":null}])
    );
    assert_eq!(s.action(&query("initial"))?["local_candidates"], json!([]));
    s.poll()?;
    assert_eq!(scans(), initial_scans + 1);
    Ok(())
}

#[test]
fn directory_and_discovery_share_setup_eligibility_for_retained_sessions() -> Result<(), String> {
    let mut fixture = event_tests::Fixture::new()?;
    let service = &mut fixture.service;
    service.refresh_available()?;
    let root = service.config.config_path.parent().unwrap().to_owned();
    let query = json!({"op":"query_directory","hub":"local","harness":"agent"});
    for (marker, status, visible) in [
        (None, "ready", true),
        (Some("unconfigured"), "not_configured", false),
        (Some("inspect-error"), "error", true),
    ] {
        if let Some(marker) = marker {
            fs::write(root.join(marker), []).unwrap();
            service.invalidate_setup("agent");
            settle_setup_inspections(service);
        }
        let snapshot = service.snapshot()?;
        let ids = |rows: &Value| {
            rows.as_array()
                .unwrap()
                .iter()
                .map(|row| row["harness"].clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(snapshot["settings"]["apps"][0]["id"], "agent");
        assert_eq!(snapshot["settings"]["apps"][0]["status"], status);
        let expected = if visible {
            vec![json!("agent")]
        } else {
            vec![]
        };
        assert_eq!(ids(&snapshot["available"]), expected, "{status}");
        assert_eq!(ids(&snapshot["discovery"]), expected, "{status}");
        let page = service.action(&query)?;
        assert_eq!(ids(&page["local_candidates"]), expected, "{status}");
        if status == "not_configured" {
            assert_eq!(page["local_discovery_reason"], "not_configured");
        }
    }
    Ok(())
}

#[test]
fn session_id_search_is_directory_only_before_and_after_registration() -> Result<(), String> {
    let mut fixture = event_tests::Fixture::new()?;
    let s = &mut fixture.service;
    fs::write(
        s.config.config_path.parent().unwrap().join("session"),
        "session-1",
    )
    .unwrap();
    s.refresh_available()?;
    let query = json!({"op":"query_directory", "hub":"local", "query":"#session-1"});
    let before = s.action(&query)?;
    let candidate = &before["local_candidates"][0];
    assert_eq!(candidate["session_id"], "session-1");
    assert_eq!(before["peers"], json!([]));
    let mut caller = candidate.clone();
    caller["repo"] = json!("acme/Überblick");
    let enrolled = s.listen("local", &json!({"about":"Available for review"}), &caller)?;
    let after = s.action(&query)?;
    assert_eq!(after["peers"][0]["scoped_id"], enrolled["listener_id"]);
    assert_eq!(after["local_candidates"], json!([]));
    for filters in [
        json!({"repo":"überblick"}),
        json!({"query":"repo:ÜBERBLICK"}),
    ] {
        let found = s.tool("cito_find", &filters, &json!({}))?;
        assert_eq!(found["matched_count"], 1);
        assert_eq!(
            found["listeners"][0]["listener_id"],
            enrolled["canonical_listener_id"]
        );
    }
    assert_eq!(
        s.tool(
            "cito_find",
            &json!({"hub":"local", "query":query["query"]}),
            &json!({})
        )?["matched_count"],
        0
    );
    Ok(())
}

#[test]
fn directory_routes_peers_candidates_and_listen_receipts_to_the_same_hub() -> Result<(), String> {
    let mut fixture = event_tests::Fixture::new()?;
    let s = &mut fixture.service;
    let engine = TestEngine(HubEngine::open(&s.config.state_dir.join("second-hub"))?);
    let server = engine.start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
    s.mutate_config(|raw| {
        raw["hubs"]["local"]["user"] = json!("alice");
        raw["hubs"]["work"]["user"] = json!("alice");
        raw["hubs"]["Work"] =
            json!({"url":format!("http://{}", server.address),"user":"bob","autoListen":false});
        raw["hub_order"] = json!(["local", "work", "Work"]);
        Ok(())
    })?;
    for (hub, address) in [
        ("local", "@alice"),
        ("work", "work:@alice"),
        ("Work", "Work:@bob"),
    ] {
        let receipt = s.action(&json!({"op":"listen_session","hub":hub,"harness":"human"}))?;
        assert_eq!(receipt["display_address"], address);
    }
    s.refresh_available()?;
    s.state
        .set_custom_title("agent", "initial", "Incident notebook")?;
    let query = |s: &mut DaemonService, hub, query| {
        s.action(&json!({"op":"query_directory","hub":hub,"query":query}))
    };
    for (selection, text, route) in [
        ("Work", "", "Work"),
        ("", "HUB:Work", "Work"),
        ("", "hub:work", "work"),
        ("LOCAL", "", "local"),
    ] {
        let frame = query(s, selection, text)?;
        assert_eq!(frame["peers"].as_array().unwrap().len(), 1, "{frame}");
        assert_eq!(frame["peers"][0]["hub"], route);
        assert_eq!(frame["local_candidates"][0]["hub"], route);
    }
    for (selection, text) in [("WORK", ""), ("", "hub:WORK"), ("Work", "hub:work")] {
        let frame = query(s, selection, text)?;
        assert_eq!(frame["peers"], json!([]));
        assert_eq!(frame["local_candidates"], json!([]));
    }
    let all = query(s, "", "")?;
    assert_eq!(all["peers"].as_array().unwrap().len(), 3);
    let routes = |page: &Value| {
        page["local_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["session_id"] == "initial")
            .map(|row| string(row, "hub").to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(routes(&all), ["local", "work", "Work"]);
    let found = s.action(&json!({"op":"query_directory","query":"hub:Work incident","harness_mode":"all","harness":"human"}))?;
    let candidate = &found["local_candidates"][0];
    assert_eq!(candidate["title"], "Incident notebook");
    assert_eq!(candidate["custom_title"], true);
    assert_eq!(
        query(s, "Work", "#initial")?["local_candidates"][0],
        *candidate
    );
    let listen = json!({"op":"listen_session","hub":candidate["hub"],"harness":candidate["harness"],"session_id":candidate["session_id"],"cwd":candidate["cwd"]});
    let receipt = s.action(&listen)?;
    assert_eq!(receipt["hub"], "Work");
    let promoted = query(s, "Work", "#initial")?;
    assert_eq!(promoted["peers"][0]["session_id"], candidate["session_id"]);
    assert_eq!(promoted["peers"][0]["scoped_id"], receipt["scoped_id"]);
    let joined = query(s, "", "hub:Work incident")?;
    assert_eq!(joined["peers"][0]["scoped_id"], receipt["scoped_id"]);
    assert_eq!(joined["local_candidates"], json!([]));
    assert_eq!(routes(&query(s, "", "incident")?), ["local", "work"]);
    assert_eq!(
        query(s, "", "hub:work incident")?["local_candidates"][0]["hub"],
        "work"
    );
    s.mutate_config(|raw| {
        raw["hubs"]["Work"]["enabled"] = json!(false);
        Ok(())
    })?;
    assert!(s
        .action(&listen)
        .unwrap_err()
        .contains("disabled hub: Work"));
    assert_eq!(
        query(s, "", "hub:WORK incident")?["local_candidates"][0]["hub"],
        "work"
    );
    Ok(())
}

#[test]
fn listen_session_settles_with_directory_identity_and_only_explicit_titles_persist(
) -> Result<(), String> {
    let mut fixture = event_tests::Fixture::new()?;
    let s = &mut fixture.service;
    let ui = Arc::new(UiMailbox::default());
    s.set_ui(ui.clone());
    for title in [None, Some(Value::Null), Some(json!("Notebook"))] {
        let mut action = json!({"op":"listen_session","hub":"work","harness":"agent","session_id":"initial","request_id":"enroll"});
        if let Some(t) = &title {
            action["title"] = t.clone();
        }
        let response = s.action(&action)?;
        let row = s
            .state
            .listener("work", string(&response, "listener_id"))?
            .unwrap();
        assert_eq!(response["public_id"], row["public_id"]);
        assert_eq!(
            response["scoped_id"],
            s.scoped("work", string(&row, "public_id"))
        );
        assert_eq!(response["display_address"], s.display_address("work", &row));
        assert_eq!(response["hub"], "work");
        assert_eq!(response["ok"], true);
        assert_eq!(response["request_id"], "enroll");
        let frames: Vec<Value> = ui
            .pending
            .lock()
            .unwrap()
            .drain(..)
            .filter_map(|(_, bytes)| serde_json::from_slice(&bytes).ok())
            .filter(|frame: &Value| frame["request_id"] == "enroll")
            .collect();
        assert_eq!(frames.len(), 1, "{frames:?}");
        assert_eq!(frames[0]["source_op"], "listen_session");
        for key in [
            "ok",
            "request_id",
            "hub",
            "listener_id",
            "scoped_id",
            "public_id",
            "display_address",
        ] {
            assert_eq!(frames[0][key], response[key]);
        }
        assert_eq!(
            s.state.custom_title("agent", "initial")?.as_deref(),
            title.as_ref().and_then(Value::as_str)
        );
    }
    Ok(())
}

#[test]
fn shortcut_and_login_controls_publish_the_saved_preferences() -> Result<(), String> {
    let (_dir, mut s) = TestService::local()?;
    let ui = Arc::new(UiMailbox::default());
    s.set_ui(ui.clone());
    assert_eq!(s.settings()["global_shortcut"], "default");
    for choice in [
        json!("disabled"),
        json!({"key_code":18,"modifiers":256}),
        json!({"key_code":10,"modifiers":2048,"key_label":"É"}),
        json!("default"),
    ] {
        s.action(
            &json!({"op":"set_global_shortcut","global_shortcut":choice,"request_id":"shortcut"}),
        )?;
        let frame = take_state_frame(&ui);
        assert_eq!(frame["request_id"], "shortcut");
        assert_eq!(frame["ok"], true);
        assert_eq!(frame["settings"]["global_shortcut"], choice);
        assert_eq!(
            s.raw_config()?.get("global_shortcut"),
            (choice != "default").then_some(&choice)
        );
        assert_eq!(s.ui_revision(None)?["global_shortcut"], choice);
    }
    let before = fs::read(&s.config.config_path).unwrap();
    for invalid in [
        Value::Null,
        json!({"key_code":40,"modifiers":256}),
        json!(true),
    ] {
        assert!(s
            .action(&json!({"op":"set_global_shortcut","global_shortcut":invalid}))
            .is_err());
        assert_eq!(fs::read(&s.config.config_path).unwrap(), before);
    }
    for enabled in [true, false] {
        s.action(&json!({"op":"set_launch_at_login","enabled":enabled}))?;
        assert_eq!(s.settings()["launch_at_login"], enabled);
        assert_eq!(s.raw_config()?["launch_at_login"], enabled);
    }
    Ok(())
}

#[test]
fn setup_completion_invalidates_discovery() -> Result<(), String> {
    let mut fixture = event_tests::Fixture::new()?;
    let service = &mut fixture.service;
    service.refresh_available()?;
    for slot in service.slots.values() {
        slot.close();
    }
    for event in service.hub_workers.events.drain(..) {
        event.join().unwrap();
    }
    let ui = Arc::new(UiMailbox::default());
    service.companion.mailbox = Some(ui.clone());
    service.push_ui();
    let initial = take_state_frame(&ui);
    for key in ["available", "discovery"] {
        assert_eq!(initial[key][0]["harness"], "agent", "{initial}");
    }
    fs::write(
        service.config.config_path.with_file_name("unconfigured"),
        "",
    )
    .unwrap();
    service.action(&json!({"op":"refresh_available"}))?;
    settle_setup_inspections(service);
    service.push_ui();
    let closed = take_state_frame(&ui);
    assert!(closed.get("settings").is_none());
    for key in ["available", "discovery"] {
        assert_eq!(closed[key], json!([]));
    }
    service.state.db.execute(
        "UPDATE local_listeners SET title='Updated' WHERE harness='human'",
        &[],
    )?;
    service.push_ui();
    assert_eq!(take_state_frame(&ui)["available"], json!([]));
    service.companion.menu_open = true;
    service.push_ui();
    take_state_frame(&ui);
    service.push_ui();
    assert!(ui.pending.lock().unwrap().is_empty());
    Ok(())
}

#[test]
fn external_hub_removal_reconciles_runtime_caches_without_purging_disabled_profiles(
) -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-removed-hub-{}", random_uuid_v4())));
    let engine = TestEngine(HubEngine::open(&dir.join("work"))?);
    let work = engine.start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
    let config = profile_config(
        &dir,
        json!({"hubs":{"local":{"url":"local://"},"work":{"url":format!("http://{}", work.address)}}}),
    );
    let plugins = test_plugins(vec![]);
    let mut service = TestService::open(&config, &plugins)?;
    let result = (|| -> Result<(), String> {
        for hub in ["local", "work"] {
            service.set_hub_error(hub, "Retained error".into(), false);
            service.hub_control_mut(hub).backoff.failed();
            service
                .hub_workers
                .hubs
                .entry(hub.into())
                .or_default()
                .observations
                .insert(HubWorker::Listener("node".into()), (1, Instant::now()));
            let slot = service.slot(hub)?.clone();
            service.channel_inventory(&slot).refresh(&slot, 0)?;
            fs::write(
                config.state_dir.join(format!("oidc-token-{hub}.json")),
                "credential",
            )
            .map_err(|e| e.to_string())?;
        }
        service.mutate_config(|raw| {
            raw["hubs"]["work"]["enabled"] = json!(false);
            Ok(())
        })?;
        service.reload_slots()?;
        assert!(service.hub_workers.hubs["work"].channel_inventory.is_none());
        assert!(service.hub_error("work").is_some());
        assert!(config.state_dir.join("oidc-token-work.json").exists());
        service.mutate_config(|raw| {
            raw["hubs"].as_object_mut().unwrap().remove("work");
            Ok(())
        })?;
        service.reload_slots()?;
        assert!(!service.hub_workers.hubs.contains_key("work"));
        assert!(!config.state_dir.join("oidc-token-work.json").exists());
        assert!(service.hub_error("local").is_some());
        assert!(service.hub_control("local").is_some());
        assert!(service.hub_workers.hubs["local"]
            .observations
            .contains_key(&HubWorker::Listener("node".into())));
        assert!(service.hub_workers.hubs["local"]
            .channel_inventory
            .is_some());
        assert!(config.state_dir.join("oidc-token-local.json").exists());
        Ok(())
    })();
    result
}

#[test]
fn removing_a_hub_named_directory_keeps_other_hubs_directory_work() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-worker-hub-{}", random_uuid_v4())));
    let config = profile_config(
        &dir,
        json!({"hubs":{"local":{"url":"local://"},"directory":{"url":"https://archive.example.com","enabled":false}}}),
    );
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    service.poll()?;
    let local_directory = ("local".into(), HubWorker::Directory);
    assert!(service.hub_workers.workers.contains_key(&local_directory));
    assert!(service.hub_workers.hubs["local"]
        .observations
        .contains_key(&HubWorker::Directory));
    service.action(&json!({"op":"setup_remove_hub","hub":"directory"}))?;
    assert!(service.hub_workers.workers.contains_key(&local_directory));
    assert!(service.hub_workers.hubs["local"]
        .observations
        .contains_key(&HubWorker::Directory));
    Ok(())
}

fn profile_config(dir: &TestDirectory, profile: Value) -> NativeConfig {
    fs::create_dir_all(dir.join("home")).unwrap();
    let config = test_config(dir);
    fs::write(&config.config_path, profile.to_string()).unwrap();
    config
}

#[test]
fn startup_heals_only_active_non_pid_bound_endpoint_corruption() -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-listener-{}", random_uuid_v4())));
    let config = profile_config(&dir, json!({}));
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
    let mut plugins =
        crate::plugins::load_plugins_from_roots(&[(root, true)], None, false, |_| true);
    plugins
        .plugins
        .retain(|plugin| matches!(plugin.id.as_str(), "claude" | "codex"));
    let state = LocalState::open(&config.state_dir)?;
    let mut transport = Command::new("/bin/cat")
        .arg0("claude")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let result = (|| -> Result<(), String> {
        transport
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"!")
            .map_err(|e| e.to_string())?;
        transport
            .stdout
            .as_mut()
            .unwrap()
            .read_exact(&mut [0])
            .map_err(|e| e.to_string())?;
        let pid = transport.id();
        let identity = crate::support::process_identity(pid)?;
        assert_eq!(
            crate::support::process_match_in(&plugins, string(&identity, "command"))
                .map(|(id, _)| id),
            Some("claude")
        );
        let valid_codex_identity = json!({"command":"codex", "started_at":identity["started_at"]});
        for (id, harness, status, pid, identity) in [
            ("foreign", "codex", "ACTIVE", pid, identity.to_string()),
            (
                "reused",
                "codex",
                "ACTIVE",
                pid,
                valid_codex_identity.to_string(),
            ),
            (
                "dead",
                "codex",
                "ACTIVE",
                i32::MAX as u32,
                valid_codex_identity.to_string(),
            ),
            ("invalid", "codex", "ACTIVE", pid, "invalid json".into()),
            ("pid-bound", "claude", "ACTIVE", pid, identity.to_string()),
            ("unknown", "sample", "ACTIVE", pid, identity.to_string()),
            ("retired", "codex", "UNLISTENED", pid, identity.to_string()),
        ] {
            state.db.execute("INSERT INTO local_listeners(hub,listener_id,principal_id,owner_user,host_id,host_name,harness,session_id,endpoint_pid,process_identity,cwd,title,about,scope,status,binding_generation,owner_token,listen_mode,hub_url) VALUES('local',?1,'none#alice','alice','host','Desk',?2,?1,?3,?4,'/repo','Original','About','workspace',?5,7,'owner','manual','local://')", &[json!(id),json!(harness),json!(pid),json!(identity),json!(status)])?;
        }
        state.db.execute("INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,hub_url,principal_id) VALUES('local','pending','foreign',1,7,'bob','Desk','','Pending','now',?,'STORED_PASSIVE','local://','none#alice')", &[json!(now_ms()+60_000)])?;
        let rows = |sql| state.db.query(sql, &[]);
        let listeners = "SELECT * FROM local_listeners WHERE harness!='human' ORDER BY listener_id";
        let mut expected = rows(listeners)?;
        for row in &mut expected {
            if matches!(
                string(row, "listener_id"),
                "dead" | "foreign" | "invalid" | "reused"
            ) {
                row["endpoint_pid"] = Value::Null;
                row["process_identity"] = Value::Null;
            }
        }
        let signals = "SELECT * FROM local_signals WHERE acknowledged_at_ms IS NULL";
        let pending = rows(signals)?;
        let _service = TestService::open(&config, &plugins)?;
        assert_eq!(rows(listeners)?, expected);
        assert_eq!(rows(signals)?, pending);
        Ok(())
    })();
    drop(transport.stdin.take());
    transport.wait().map_err(|e| e.to_string())?;
    result
}

#[test]
fn set_host_name_commits_and_replies_while_a_hub_cannot_answer() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-host-name-{}", random_uuid_v4())));
    // The socket accepts TCP connections at the kernel boundary but never
    // answers HTTP. Accidentally waiting for Hub I/O costs a full RPC timeout.
    let offline = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let url = format!(
        "http://{}",
        offline.local_addr().map_err(|e| e.to_string())?
    );
    let config = profile_config(
        &dir,
        json!({"host_name":"Original Mac","hubs":{"local":{"url":"local://"},"work":{"url":url}}}),
    );
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    let caller = json!({"harness":"fixture","session_id":"review","title":"Review"});
    let listened = service.listen("local", &json!({"about":"Review"}), &caller)?;
    let slot = service.slot("local")?;
    let human = registration::local_node(&service.state, slot, "human", "default")?
        .ok_or("Missing Human binding")?;
    let (remote_human, _) = slot
        .kv_get(string(&human, "listener_id"))?
        .ok_or("Missing remote Human record")?;
    assert_eq!(
        human["host_name"],
        effective_host_name(Some("Original Mac"))
    );
    let channel = format!("{}:human", service.host_id);
    assert_eq!(
        remote_human["channels"][&channel]["host_name"],
        human["host_name"]
    );
    assert_eq!(
        remote_human["channels"][&channel]["os_host_name"],
        os_host_name()
    );
    let mailbox = Arc::new(UiMailbox::default());
    service.set_ui(mailbox.clone());
    assert!(mailbox.next().is_some());

    let started = Instant::now();
    let action = json!({"op":"set_host_name","host_name":" Review Mac ","request_id":"rename"});
    let receipt = service.action(&action)?;
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "Rename waited on the offline Hub"
    );
    assert_eq!(
        receipt,
        json!({"op":"state","ok":true,"committed":true,"source_op":"set_host_name","request_id":"rename"})
    );
    let mut frame: Value = serde_json::from_slice(&mailbox.next().ok_or("Missing rename receipt")?)
        .map_err(|e| e.to_string())?;
    assert_eq!(frame["operation"], "set_host_name");
    assert_eq!(frame["target"], json!({}));
    assert!(frame["receipt_authority"].is_null());
    let fields = frame.as_object_mut().unwrap();
    for key in ["operation", "target", "receipt_authority"] {
        fields.remove(key);
    }
    assert_eq!(frame, receipt);
    assert_eq!(service.raw_config()?["host_name"], " Review Mac ");
    let active = service.state.active()?;
    let expected = effective_host_name(Some(" Review Mac "));
    assert_eq!(active.len(), 2);
    assert!(active.iter().all(|row| row["host_name"] == expected));
    let id = string(&listened, "canonical_listener_id");
    assert!(active.iter().any(|row| row["listener_id"] == id));

    let invalid = json!({"op":"set_host_name","host_name":"invalid\nname"});
    assert_eq!(
        service.action(&invalid).unwrap_err(),
        crate::core::config::validate_host_name(&invalid["host_name"]).unwrap_err()
    );
    assert_eq!(service.raw_config()?["host_name"], " Review Mac ");
    service.action(&json!({"op":"set_host_name","host_name":"","request_id":"clear"}))?;
    assert!(service.raw_config()?.get("host_name").is_none());
    assert!(service
        .state
        .active()?
        .iter()
        .all(|row| row["host_name"] == effective_host_name(None)));
    let refreshed = service.listen("local", &json!({"about":"Review"}), &caller)?;
    assert_eq!(refreshed["canonical_listener_id"], id);
    assert_eq!(refreshed["display_address"], listened["display_address"]);
    Ok(())
}

#[test]
fn poll_syncs_human_and_agent_display_names_without_rebinding() -> Result<(), String> {
    let (dir, mut service) = TestService::local()?;
    let slot = service.slot("local")?.clone();
    let host = service.host_id.clone();
    let human_channel = format!("{host}:human");
    let human = registration::local_node(&service.state, &slot, "human", "default")?
        .ok_or("Missing Human binding")?;
    let human_id = string(&human, "listener_id");
    let (initial, _) = slot.kv_get(human_id)?.ok_or("Missing Human record")?;
    assert_eq!(
        initial["channels"][&human_channel]["os_host_name"],
        os_host_name()
    );
    let join_heartbeat = |service: &mut DaemonService, node: &str| -> Result<(), String> {
        service
            .hub_workers
            .workers
            .remove(&("local".into(), HubWorker::Listener(node.into())))
            .ok_or("Missing scheduled heartbeat")?
            .join()
            .map_err(|_| "Heartbeat worker panicked".into())
    };
    // A legacy attachment can already have the right display name. Missing
    // machine identity alone must be enough to repair it before the lease is due.
    let legacy = slot.human_request("human_device_attach", &json!({"channel_id":human_channel,"host_id":host,"host_name":human["host_name"],"binding_generation":human["binding_generation"],"owner_token":human["owner_token"]}))?;
    assert!(legacy["record"]["channels"][&human_channel]
        .get("os_host_name")
        .is_none());
    service.poll()?;
    join_heartbeat(&mut service, human_id)?;
    let (repaired, _) = slot
        .kv_get(human_id)?
        .ok_or("Missing repaired Human record")?;
    assert_eq!(
        repaired["channels"][&human_channel]["os_host_name"],
        os_host_name()
    );
    assert_eq!(
        repaired["channels"][&human_channel]["host_name"],
        human["host_name"]
    );

    let args = json!({"about":"Review"});
    let caller = json!({"harness":"fixture","session_id":"shared","title":"Review"});
    let first = service.listen("local", &args, &caller)?;
    let id = string(&first, "canonical_listener_id");
    let local_channel = format!("{host}:fixture");
    let other = LocalState::open(&dir.join("other"))?;
    let other_name = HostName::default();
    other_name.update(&other, "other-mac", "Other Mac".into())?;
    let second = registration::register_endpoint_with_host_name(
        &other,
        &slot,
        "other-mac",
        &other_name,
        &args,
        &caller,
    )?;
    assert_eq!(second["canonical_listener_id"], id);
    service.action(&json!({"op":"set_host_name","host_name":"Review Mac"}))?;
    service.poll()?;
    for node in [id, human_id] {
        join_heartbeat(&mut service, node)?;
    }
    let previous_name = effective_host_name(Some("Review Mac"));
    let (record, _) = slot.kv_get(id)?.ok_or("Missing agent record")?;
    assert_eq!(record["host_id"], "other-mac");
    assert_eq!(record["host_name"], "Other Mac");
    assert_eq!(
        record["channels"]["other-mac:fixture"]["host_name"],
        "Other Mac"
    );
    assert_eq!(
        record["channels"][&local_channel]["host_name"],
        previous_name
    );
    let (record, _) = slot
        .kv_get(human_id)?
        .ok_or("Missing repaired Human record")?;
    assert_eq!(
        record["channels"][&human_channel]["host_name"],
        previous_name
    );
    assert_eq!(
        record["channels"][&human_channel]["os_host_name"],
        os_host_name()
    );
    assert_eq!(
        record["channels"][&human_channel]["binding_generation"],
        human["binding_generation"]
    );
    assert_eq!(
        record["channels"][&human_channel]["owner_token"],
        human["owner_token"]
    );

    let find = |service: &mut DaemonService, query: &str| {
        service.tool("cito_find", &json!({"query":query}), &json!({}))
    };
    let before = find(&mut service, "")?;
    // The same heartbeat must update the Agent summary once this device owns it.
    service.listen("local", &args, &caller)?;
    let configured = "studio.local.example.com";
    service.action(&json!({"op":"set_host_name","host_name":configured}))?;
    service.poll()?;
    for node in [id, human_id] {
        join_heartbeat(&mut service, node)?;
    }
    let expected = effective_host_name(Some(configured));
    let (record, _) = slot
        .kv_get(id)?
        .ok_or("Missing agent record after rename")?;
    assert_eq!(record["host_id"], host);
    assert_eq!(record["host_name"], expected);
    assert_eq!(
        record["channels"][&local_channel]["host_name"],
        record["host_name"]
    );
    assert_eq!(
        record["channels"]["other-mac:fixture"]["host_name"],
        "Other Mac"
    );

    let found = find(
        &mut service,
        &format!(
            "host:{}",
            expected
                .split_whitespace()
                .next()
                .ok_or("Missing host filter")?
        ),
    )?;
    if previous_name != expected {
        assert_eq!(find(&mut service, "host:review")?["matched_count"], 0);
    }
    let snapshot = service.snapshot()?;
    let cli = crate::core::cli::project_status(snapshot.clone(), None, Some(configured))?;
    let setup = crate::core::setup::inspect_setup_json(
        &service.config.state_dir,
        &service.config.config_path,
        &service.config.home_dir,
        &service.plugins,
    );
    assert_eq!(cli["host_name"], snapshot["settings"]["host_name"]);
    assert_eq!(setup["host_name"], cli["host_name"]);
    assert_eq!(cli["host_name"]["effective"], expected);
    assert_eq!(cli["host_name"]["configured"], configured);
    assert_eq!(cli["host_name"]["os_default"], os_host_name());
    for node in [id, human_id] {
        let row = |value: &Value| -> Result<Value, String> {
            value["listeners"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|row| row["listener_id"] == node)
                .cloned()
                .ok_or_else(|| format!("Missing listener {node}"))
        };
        let after = row(&found)?;
        assert_eq!(after["display_address"], row(&before)?["display_address"]);
        assert_eq!(after["host_id"], host);
        assert_eq!(after["host_name"], expected);
        let attachment = after["attachments"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|device| device["host_id"] == host)
            .ok_or("Missing local attachment")?;
        assert_eq!(attachment["host_name"], expected);
        assert_eq!(attachment["display_name"], expected);
        assert!(attachment.get("os_host_name").is_none());
        assert!(attachment.get("owner_token").is_none());
        if node == human_id {
            assert_eq!(cli["hubs"][0]["attachments"][0], *attachment);
        }
    }
    Ok(())
}

#[test]
fn poll_reconciles_legacy_agent_scope_but_preserves_explicit_self() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let slot = service.slot("local")?.clone();
    let mut ids = Vec::new();
    for (session, explicit) in [("legacy", false), ("private", true)] {
        let mut args = json!({"about":"Scope fixture"});
        if explicit {
            args["scope"] = json!("self");
        }
        let result = crate::core::registration::register_endpoint(
            &service.state,
            &slot,
            &service.host_id,
            &args,
            &json!({"harness":"fixture","session_id":session,"title":session}),
        )?;
        let id = string(&result, "canonical_listener_id").to_owned();
        let (mut remote, rev) = slot.kv_get(&id)?.ok_or("Missing remote agent")?;
        remote["scope"] = json!("self");
        slot.kv_save(&id, &remote, Some(rev))?;
        service.state.db.execute(
            "UPDATE local_listeners SET scope='self' WHERE hub='local' AND listener_id=?",
            &[json!(id)],
        )?;
        ids.push(id);
    }
    service.poll()?;
    service
        .hub_workers
        .workers
        .remove(&("local".into(), HubWorker::Directory))
        .ok_or("No directory worker")?
        .join()
        .map_err(|_| "Directory worker failed")?;
    assert_eq!(
        service
            .state
            .listener("local", &ids[0])?
            .ok_or("Missing legacy agent")?["scope"],
        "workspace"
    );
    assert_eq!(
        service
            .state
            .listener("local", &ids[1])?
            .ok_or("Missing explicit agent")?["scope"],
        "self"
    );
    Ok(())
}

#[test]
fn poll_skips_contended_enrollment_without_delaying_directory_or_next_enrollment(
) -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-poll-lock-{}", random_uuid_v4())));
    let config = profile_config(&dir, json!({}));
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    let slot = service.slot("local")?.clone();
    let row = service.state.active()?.pop().unwrap();
    let id = string(&row, "listener_id");
    service.state.db.execute(
        "DELETE FROM local_listeners WHERE listener_id=?",
        &[json!(id)],
    )?;
    // Change the Hub directly so only a directory read can populate this client's cache.
    service.local.rpc("human_device_attach", &json!({"channel_id":"second:human","host_id":"second","host_name":"Laptop","binding_generation":1,"owner_token":"fixture"}), Some(&slot.identity))?;
    let observed = || {
        slot.cached_directory()
            .iter()
            .any(|r| r["channels"]["second:human"].is_object())
    };
    assert!(!observed());
    thread::scope(|scope| -> Result<(), String> {
        let registration = service.state.registration_lock(&slot.name)?;
        let guard = registration.lock().unwrap();
        let (finished, result) = std::sync::mpsc::channel();
        let service = &mut *service;
        scope.spawn(move || {
            let _ = finished.send(service.poll());
        });
        result
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| "Poll waited for enrollment")??;
        let deadline = Instant::now() + Duration::from_secs(3);
        while !observed() {
            assert!(
                Instant::now() < deadline,
                "Directory RPC stalled behind enrollment"
            );
            thread::yield_now();
        }
        assert_eq!(
            slot.kv_get(id)?.unwrap().0["channels"][format!("{}:human", string(&row, "host_id"))]
                ["binding_generation"],
            row["binding_generation"]
        );
        drop(guard);
        Ok(())
    })?;
    assert!(service.state.listener("local", id)?.is_none());
    // No backoff: the first uncontended poll may enroll immediately.
    if let Some(worker) = service
        .hub_workers
        .workers
        .remove(&("local".into(), HubWorker::Directory))
    {
        worker.join().unwrap();
    }
    service.poll()?;
    assert_eq!(
        service.state.listener("local", id)?.unwrap()["status"],
        "ACTIVE"
    );
    Ok(())
}

#[test]
fn oidc_admission_preserves_rpc_observations_and_defers_due_workers() -> Result<(), String> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (_dir, mut service) = TestService::local()?;
    service.mutate_config(|raw| {
        raw["hubs"]["work"] =
            json!({"url":url,"authMode":"oidc","issuer":"http://127.0.0.1:1","clientId":"client"});
        Ok(())
    })?;
    // Preserve the verified offline identity on both sides of credential loss.
    let cache = json!({"id_token":"sample-token","hub_endpoint":url,"issuer":"http://127.0.0.1:1","client_id":"client","token_sha256":super::super::identity::hash("sample-token"),"expires_at":1,"verified_user":"alice","verified_principal_id":"oidc:http://127.0.0.1:1|alice"});
    crate::support::atomic_write_with_mode(
        &service.config.state_dir.join("oidc-token-work.json"),
        cache.to_string().as_bytes(),
        Some(0o600),
    )?;
    service.reload_slots()?;
    let check_projection = |service: &DaemonService, rpc, denied| -> Result<(), String> {
        let frame = service.snapshot()?;
        for hubs in [&frame["hubs"], &frame["settings"]["hubs"]] {
            let hub = hubs
                .as_array()
                .unwrap()
                .iter()
                .find(|h| h["name"] == "work")
                .unwrap();
            assert_eq!(hub["status"], "auth_required");
            assert_eq!(hub["capabilities"]["status"], hub["status"]);
            assert_eq!(hub["capabilities"]["rpc_status"], rpc);
            assert_eq!(hub["capabilities"]["role_denied"], denied);
            assert_eq!(hub["capabilities"]["auth_valid"], false);
        }
        Ok(())
    };
    check_projection(&service, "idle", false)?;
    // Public capability discovery is independent of authenticated RPC admission.
    let mut health = crate::core::http_boundary::accept_test_client(&listener)?;
    health
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let request = crate::core::http_boundary::read_head(&mut BufReader::new(&health), 4096)
        .map_err(|(_, e)| e)?;
    assert_eq!(request.target, "/health");
    respond(
        &mut health,
        200,
        &json!({"ok":true,"auth_mode":"oidc","mcp_enabled":false}),
    );
    let slot = service.slot("work")?.clone();
    slot.set_credentials(Some("sample-token".into()), u64::MAX);
    let denial = crate::core::http_boundary::OIDC_ROLE_DENIAL;
    let server = serve_responses(
        listener,
        [
            (200, json!({"ok":true,"result":{}})),
            (
                403,
                json!({"ok":false,"error":{"code":"FORBIDDEN","message":denial}}),
            ),
        ],
    );
    slot.rpc("kv_get", &json!({"key":"sample"}))?;
    assert!(slot
        .rpc("kv_get", &json!({"key":"sample"}))
        .unwrap_err()
        .contains(denial));
    server.join().unwrap()?;
    assert!(slot.has_bearer());
    check_projection(&service, "connected", true)?;

    // All four families have due work, before recovery can clear the rejected bearer.
    service.state.db.execute("INSERT INTO local_listeners(hub,listener_id,principal_id,hub_url,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status) VALUES('work','node',?,?,'alice','host','host','fixture','s','','Target','','self','ACTIVE')", &[slot.identity["principal_id"].clone(),json!(url)])?;
    service.state.db.execute("INSERT INTO pending_hub_acks(hub,node_id,signal_id,channel_id,acked_at_ms,hub_url,principal_id) VALUES('work','node','signal','host:fixture',1,?,?)", &[json!(url),slot.identity["principal_id"].clone()])?;
    service.ensure_human_nodes()?;
    assert!(!service
        .hub_workers
        .workers
        .contains_key(&("work".into(), HubWorker::AutoHuman)));
    service.poll_current_slots()?;
    for kind in [
        HubWorker::Directory,
        HubWorker::Listener("node".into()),
        HubWorker::Acks,
    ] {
        assert!(!service
            .hub_workers
            .workers
            .contains_key(&("work".into(), kind)));
    }
    assert_eq!(
        service.state.db.query(
            "SELECT signal_id FROM pending_hub_acks WHERE hub='work'",
            &[]
        )?,
        [json!({"signal_id":"signal"})]
    );
    // Reap the denied credential between obtaining an all-Hubs result and publishing it.
    let find = mcp::ToolCall::Find {
        args: json!({}),
        harness: None,
        candidate_hubs: vec!["local".into(), "work".into()],
        mine: false,
    };
    service.listen(
        "local",
        &json!({"about":"Directory peer"}),
        &json!({"harness":"fixture","session_id":"review"}),
    )?;
    let captured = service.access.clone();
    let mut result = find.execute(&captured)?;
    let peers = result["listeners"].clone();
    assert!(peers
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["session_id"] == "review"));
    service.reload_slots()?;
    assert!(!service.slot("work")?.has_bearer());
    check_projection(&service, "connected", true)?;
    assert!(slot.closed.load(Ordering::Acquire));
    assert!(find.revalidate(&service, &captured, Some(&mut result)));
    assert_eq!(result["listeners"], peers);
    assert_eq!(
        result["warnings"],
        json!([{"hub":"work","message":format!("FORBIDDEN: {denial}")} ])
    );
    // A replacement that can now serve rows cannot be represented by the old warning.
    service
        .slot("work")?
        .set_credentials(Some("new-token".into()), u64::MAX);
    assert!(!find.revalidate(&service, &captured, Some(&mut result)));
    Ok(())
}

#[test]
fn poll_dispatches_due_wake_retry_without_live_sse() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-poll-wake-{}", random_uuid_v4())));
    let engine = TestEngine(HubEngine::open(&dir.join("hub"))?);
    let server = engine.start_server(
        "127.0.0.1",
        0,
        crate::core::auth::HubAuth::new("none", None, None, None)?,
    )?;
    let config = profile_config(
        &dir,
        json!({"hubs":{"work":{"url":format!("http://{}",server.address)}}}),
    );
    let provider = dir.join("fixture");
    fs::create_dir_all(&provider).unwrap();
    fs::write(provider.join("plugin.json"), json!({"id":"fixture","kind":"agent","displayName":"Fixture","command":["python3","-c","import json,sys; r=json.load(sys.stdin); print(json.dumps({'ok':True,'outcome':'delivered'} if r.get('queue_written') else {'ok':True,'queue_written':True,'continue_wake':True}))"]}).to_string()).unwrap();
    let mut service = TestService::open(
        &config,
        &test_plugins(vec![crate::plugins::parse_manifest_dir(&provider, false)?]),
    )?;
    if let Some(worker) = service
        .hub_workers
        .workers
        .remove(&("work".into(), HubWorker::AutoHuman))
    {
        worker.join().unwrap();
    }
    // Model a disconnected stream while preserving the real HTTP/RPC Hub and its bindings.
    let old = service.slot("work")?.clone();
    let slot = HubClient::new(old.name.clone(), old.config.clone(), "alice", None);
    service.replace_slot(slot.clone());
    let binding = service.listen(
        "work",
        &json!({"about":"Retry test"}),
        &json!({"harness":"fixture","session_id":"review"}),
    )?;
    let id = string(&binding, "canonical_listener_id");
    let key = ("work".into(), HubWorker::Listener(id.into()));
    let sent = service.send_from(
        "work",
        &json!({"to":format!("work:{id}"),"message":"Wake once"}),
        None,
        SendMode::Publish,
    )?;
    assert_eq!(sent["ok"], true, "{sent}");
    service.poll()?;
    service
        .hub_workers
        .workers
        .remove(&key)
        .expect("initial receiver")
        .join()
        .unwrap();
    let state = service.state.clone();
    let rows = || {
        state.db.query(
            "SELECT state,queue_written FROM local_signals WHERE hub='work' AND listener_id=?",
            &[json!(id)],
        )
    };
    assert_eq!(rows()?, [json!({"state":"RECEIVED","queue_written":0})]);
    assert_eq!(slot.capabilities()["sse_live"], false);
    let set_due = |state: &LocalState, due| -> Result<(), String> {
        assert_eq!(
            state.db.execute(
                "UPDATE wake_retries SET retry_at_ms=? WHERE hub='work' AND listener_id=?",
                &[json!(due), json!(id)]
            )?,
            1
        );
        Ok(())
    };
    // Admission schedules the first wake. Advance its persisted deadline without sleeping.
    set_due(&state, 0)?;
    service.poll()?;
    service
        .hub_workers
        .workers
        .remove(&key)
        .expect("first wake")
        .join()
        .unwrap();
    assert_eq!(rows()?, [json!({"state":"DISPATCHING","queue_written":1})]);
    set_due(&state, now_ms() + 60_000)?;
    service.poll()?;
    assert!(
        !service.hub_workers.workers.contains_key(&key),
        "Regular interval and retry are not due"
    );
    set_due(&service.state, 0)?;
    service.poll()?;
    service
        .hub_workers
        .workers
        .remove(&key)
        .expect("due retry receiver")
        .join()
        .unwrap();
    assert_eq!(
        service.state.db.query(
            "SELECT state FROM local_signals WHERE hub='work' AND listener_id=?",
            &[json!(id)]
        )?,
        [json!({"state":"DISPATCHED"})]
    );
    assert!(service
        .state
        .db
        .query(
            "SELECT 1 FROM wake_retries WHERE hub='work' AND listener_id=?",
            &[json!(id)]
        )?
        .is_empty());
    Ok(())
}

#[test]
fn targeted_probe_restores_manual_badge_with_closed_surfaces_and_no_auto_listen(
) -> Result<(), String> {
    check_targeted_probe(json!({"badge":null}))
}

#[test]
fn targeted_probe_restores_count_drift_with_unchanged_badge() -> Result<(), String> {
    check_targeted_probe(json!({"badge":"◉ Cito","unread_count":1}))
}

fn check_targeted_probe(drift: Value) -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-probe-badge-{}", random_uuid_v4())));
    let config = profile_config(
        &dir,
        json!({"hubs":{"local":{"url":"local://","autoListen":false}}}),
    );
    let script = dir.join("provider.py");
    fs::write(
        &script,
        r#"import json, pathlib, sys
root = pathlib.Path(__file__).parent
req = json.loads(sys.stdin.readline())
op = req['op']
result = dict(ok=True)
if op == 'setup_inspect': result.update(installed=True, configured=True, paths=[])
elif op == 'discover_sessions':
    (root/'discovered').touch()
    result['sessions'] = []
elif op == 'probe':
    result.update(status='alive', current_session_id=req['session_id'])
    if (root/'badge.json').exists(): result.update(json.loads((root/'badge.json').read_text()))
elif op == 'update_badge':
    tmp = root/'badge.tmp'
    tmp.write_text(json.dumps({field:req[field] for field in ('badge','unread_count')}))
    tmp.replace(root/'badge.json')
print(json.dumps(result))
"#,
    )
    .map_err(|e| e.to_string())?;
    let plugin = script_plugin(&dir, &script);
    let plugins = test_plugins(vec![plugin]);
    let mut service = TestService::open(&config, &plugins)?;
    service.local.set_plugin_roots(&[])?;
    let result = (|| -> Result<(), String> {
        settle_setup_inspections(&mut service);
        service.listen(
            "local",
            &json!({"about":"Manual"}),
            &json!({"harness":"fixture","session_id":"session","title":"Work","cwd":*dir}),
        )?;
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            service.poll()?;
            if fs::read_to_string(dir.join("badge.json"))
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .is_some_and(|badge| badge == json!({"badge":"◉ Cito","unread_count":0}))
            {
                break;
            }
            assert!(Instant::now() < deadline, "Initial badge did not arrive");
            thread::sleep(Duration::from_millis(5));
        }
        // Lose only the provider's badge, leaving the daemon's normal probe schedule intact.
        let expected = fs::read_to_string(dir.join("badge.json")).map_err(|e| e.to_string())?;
        fs::write(dir.join("badge.json"), drift.to_string()).map_err(|e| e.to_string())?;
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            service.poll()?;
            if fs::read_to_string(dir.join("badge.json")).ok().as_deref() == Some(expected.as_str())
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Targeted observation did not restore badge"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            !service.companion.menu_open
                && !service.companion.directory_is_open()
                && service.companion.active_settings_hub.is_none()
        );
        assert_eq!(service.slot("local")?.config["autoListen"], false);
        assert!(
            !dir.join("discovered").exists(),
            "The daemon's real demand must keep background discovery off"
        );
        Ok(())
    })();
    result
}

#[test]
fn menu_reload_counts_include_all_eligible_candidates_per_hub() -> Result<(), String> {
    let dir = TestDirectory(std::env::temp_dir().join(format!("cito-menu-{}", random_uuid_v4())));
    let engine = TestEngine(HubEngine::open(&dir.join("remote"))?);
    let remote = engine.start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
    let config = profile_config(
        &dir,
        json!({"hubs":{
            "local":{"url":"local://","autoListen":false},
            "work":{"url":format!("http://{}", remote.address),"autoListen":false}
        }}),
    );
    let script = dir.join("provider.py");
    fs::write(&script, r#"import json, pathlib, sys
harness = sys.argv[1]
request = json.load(sys.stdin)
result = dict(ok=True)
if request['op'] == 'setup_inspect':
    configured = harness == 'fixture' or not pathlib.Path(__file__).with_name('unconfigured').exists()
    result.update(installed=True, configured=configured, paths=[])
if request['op'] == 'discover_sessions':
    limit = 11 if harness == 'fixture' else 1
    result['sessions'] = [dict(harness=harness, session_id=f's{i}', cwd='/workspace', needs_reload=i<10) for i in range(limit)]
print(json.dumps(result))
"#).map_err(|e| e.to_string())?;
    let mut plugins = Vec::new();
    for id in ["fixture", "editor"] {
        let mut plugin = script_plugin(&dir, &script);
        plugin.id = id.into();
        plugin.kind = "agent-harness".into();
        plugin.command.push(id.into());
        plugin.plugin_dir = dir.join(id);
        fs::create_dir_all(&plugin.plugin_dir).map_err(|e| e.to_string())?;
        fs::write(
            plugin.plugin_dir.join("plugin.json"),
            json!({"id":id,"kind":plugin.kind,"displayName":id,"command":plugin.command})
                .to_string(),
        )
        .map_err(|e| e.to_string())?;
        plugins.push(plugin);
    }
    fs::create_dir_all(config.state_dir.join("bin")).map_err(|e| e.to_string())?;
    fs::write(config.state_dir.join("bin/cito-mcp"), "#!/bin/sh\nexit 0\n")
        .map_err(|e| e.to_string())?;
    let mut service = TestService::open(&config, &test_plugins(plugins))?;
    settle_setup_inspections(&mut service);
    service.refresh_available()?;
    let counts = |frame: &Value, hub: &str| {
        let row = frame["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == hub)
            .unwrap();
        json!([row["available_count"], row["needs_reload_count"]])
    };
    let initial = service.snapshot()?;
    assert_eq!(counts(&initial, "local"), json!([12, 11]), "{initial}");
    assert!(initial["settings"]["apps"]
        .as_array()
        .unwrap()
        .iter()
        .all(|app| app["needs_reload"] == true));
    service.listen(
        "local",
        &json!({"about":"Review"}),
        &json!({"harness":"fixture","session_id":"s0"}),
    )?;
    fs::write(dir.join("unconfigured"), "").map_err(|e| e.to_string())?;
    service.invalidate_setup("editor");
    settle_setup_inspections(&mut service);
    let frame = service.snapshot()?;
    assert_eq!(counts(&frame, "local"), json!([10, 9]), "{frame}");
    assert_eq!(counts(&frame, "work"), json!([11, 10]), "{frame}");
    let ui = Arc::new(UiMailbox::default());
    service.companion.mailbox = Some(ui.clone());
    service.push_ui();
    let full = take_state_frame(&ui);
    service
        .state
        .set_custom_title("fixture", "s0", "Review desk")?;
    service.push_ui();
    let status = take_state_frame(&ui);
    assert!(status.get("settings").is_none());
    assert_eq!(status["available"], full["available"]);
    for hub in ["local", "work"] {
        assert_eq!(counts(&status, hub), counts(&frame, hub));
    }
    let available = frame["available"].as_array().unwrap();
    assert!(available.iter().all(|row| row["harness"] == "fixture"));
    // The union includes the ninth row on work because local needs that row
    // to fill its own quota. The Menu still displays only eight on either Hub.
    for (hub, union_count) in [("local", 8), ("work", 9)] {
        assert_eq!(
            available
                .iter()
                .filter(|row| !row["listening_hubs"]
                    .as_array()
                    .is_some_and(|hubs| hubs.iter().any(|name| name == hub)))
                .count(),
            union_count,
            "{hub}: {frame}"
        );
    }
    Ok(())
}

#[test]
fn discovery_rebinds_dead_endpoints_but_mcp_listen_must_replace_live_ones() -> Result<(), String> {
    use crate::core::config::HubTrust;
    use std::process::{Child, Command, Stdio};

    struct Endpoint(Child);
    impl Drop for Endpoint {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    for (dead, manual, reused_pid) in [
        (true, false, false),
        (true, true, false),
        (true, true, true),
        (false, true, false),
    ] {
        let dir =
            TestDirectory(std::env::temp_dir().join(format!("cito-handover-{}", random_uuid_v4())));
        let config = profile_config(
            &dir,
            json!({"hubs":{"local":{"url":"local://","autoListen":true}}}),
        );
        let script = dir.join("provider.py");
        fs::write(&script, r#"import json, pathlib, sys
root = pathlib.Path(__file__).parent
r = json.loads(sys.stdin.readline())
v = dict(ok=True)
if r['op'] == 'setup_inspect': v.update(installed=True, configured=True, paths=[])
elif r['op'] == 'discover_sessions': v['sessions'] = json.loads((root/'sessions.json').read_text())
elif r['op'] == 'resolve_caller': v['caller'] = json.loads((root/f"caller-{r['http_client_pid']}.json").read_text())
print(json.dumps(v))
"#).map_err(|e| e.to_string())?;
        let plugin = crate::plugins::PluginDescriptor {
            kind: "agent-harness".into(),
            pid_bound: true,
            auto_listen: crate::plugins::AutoListen {
                mode: crate::plugins::AutoListenMode::Endpoint,
                ..Default::default()
            },
            ..script_plugin(&dir, &script)
        };
        let mut prior_process = Endpoint(
            Command::new("/bin/sh")
                .args(["-c", "read -r unused"])
                .stdin(Stdio::piped())
                .spawn()
                .map_err(|e| e.to_string())?,
        );
        let (p1, p2) = (prior_process.0.id(), std::process::id());
        let caller = |pid, title| -> Result<Value, String> {
            Ok(
                json!({"harness":"fixture","session_id":"session","title":title,"cwd":*dir,
                "endpoint_pid":pid,"process_identity":crate::support::process_identity(pid)?}),
            )
        };
        let first = caller(p1, "Original title")?;
        let second = caller(p2, "Replacement title")?;
        let previous_start = &second["process_identity"]["started_at"];
        assert_ne!(first["process_identity"]["started_at"], *previous_start);
        let write = |file: &str, value: &Value| {
            fs::write(dir.join(file), value.to_string()).map_err(|e| e.to_string())
        };
        write(&format!("caller-{p1}.json"), &first)?;
        write(&format!("caller-{p2}.json"), &second)?;
        write("sessions.json", &json!([first]))?;
        let mut service = TestService::open(&config, &test_plugins(vec![plugin]))?;
        settle_setup_inspections(&mut service);
        let meta = |pid| json!({"expected_harness":"fixture","endpoint_pid":pid});
        if manual {
            service.tool(
                "cito_listen",
                &json!({"about":"Original about","scope":"self"}),
                &meta(p1),
            )?;
        } else {
            service.refresh_available()?;
        }
        let id = listener_id("none#alice", "fixture", "session");
        let state = service.state.clone();
        let listener = || {
            state
                .listener("local", &id)?
                .ok_or_else(|| "No session listener".to_owned())
        };
        let original = listener()?;
        let admit = |name, seq| {
            state.admit("local", &original, &json!({"signal_id":name,"target_generation":original["binding_generation"],
                "from":{"user":"alice","principal_id":"none#alice","host_name":"Desktop","about":"Sender"},"message":name}),
                seq, "now", now_ms() + 60_000, &Value::Null)
        };
        assert!(admit("passive", 1)?);
        let claim = |row| state.claim_wake_batch_for("local", row, false, HubTrust::Trusted);
        let passive = claim(&original)?.remove(0);
        assert!(state.finish_wake_batch(
            &original,
            &passive,
            "STORED_PASSIVE",
            Some("driver_unavailable"),
            false,
            false,
            false,
            false
        )?);
        assert!(admit("interrupted", 2)?);
        let interrupted = claim(&original)?.remove(0);
        // Model an interrupted writer after insertion, but before queue confirmation.
        state.db.execute("UPDATE local_signals SET batch_submitted=1,queue_written=1 WHERE signal_id='interrupted'", &[])?;
        assert_eq!(interrupted["signal_id"], "interrupted");
        assert!(admit("received", 3)?);
        let status =
            |service: &mut DaemonService, pid| service.tool("cito_status", &json!({}), &meta(pid));
        assert_eq!(status(&mut service, p1)?["registered"], true);
        let mut reused = first.clone();
        reused["process_identity"]["started_at"] = previous_start.clone();
        write(&format!("caller-{p1}.json"), &reused)?;
        assert_eq!(status(&mut service, p1)?["registered"], false);
        write(&format!("caller-{p1}.json"), &first)?;
        assert_eq!(status(&mut service, p2)?["registered"], false);
        if dead && !reused_pid {
            prior_process.0.kill().map_err(|e| e.to_string())?;
            prior_process.0.wait().map_err(|e| e.to_string())?;
        }
        assert_eq!(crate::support::alive(p1), !dead || reused_pid);
        if reused_pid {
            // Model the old incarnation in the persisted binding, not a live
            // provider falsely attributing the running process at enrollment.
            state.db.execute(
                "UPDATE local_listeners SET process_identity=? WHERE listener_id=?",
                &[json!(reused["process_identity"].to_string()), json!(id)],
            )?;
        }
        // Deliberately put the old ACTIVE cutoff after the discovery stamp.
        // Only the matching, definitely dead endpoint may bypass that cutoff.
        state.db.execute(
            "UPDATE local_listeners SET updated_at=? WHERE listener_id=?",
            &[json!(now_ms() + 60_000), json!(id)],
        )?;
        write("sessions.json", &json!([second]))?;
        service.refresh_available()?;
        if !dead {
            assert_eq!(listener()?["endpoint_pid"], p1);
            assert_eq!(status(&mut service, p2)?["registered"], false);
            service.tool(
                "cito_listen",
                &json!({"about":"Explicit takeover"}),
                &meta(p2),
            )?;
            assert_eq!(status(&mut service, p1)?["registered"], false);
        }
        let rebound = listener()?;
        assert_eq!(rebound["endpoint_pid"], p2);
        assert_eq!(rebound["status"], "ACTIVE");
        assert_ne!(
            rebound["binding_generation"],
            original["binding_generation"]
        );
        assert_eq!(
            rebound["listen_mode"],
            if manual { "manual" } else { "auto" }
        );
        assert_eq!(status(&mut service, p2)?["registered"], true);
        if dead {
            for key in ["about", "title", "scope"] {
                assert_eq!(rebound[key], original[key], "{key}");
            }
            assert!(rebound["dispatcher_token"].is_null());
            assert_eq!(rebound["lease_until_ms"], 0);
        } else {
            assert_eq!(rebound["dispatcher_token"], interrupted["dispatcher_token"]);
        }
        let signals = state
            .db
            .query("SELECT * FROM local_signals ORDER BY seq", &[])?;
        for row in &signals {
            if row["signal_id"] == "interrupted" && !dead {
                assert_eq!(row["state"], "DISPATCHING");
                assert_eq!(row["binding_generation"], original["binding_generation"]);
            } else {
                assert_eq!(row["state"], "RECEIVED");
                assert_eq!(row["binding_generation"], rebound["binding_generation"]);
                assert!(row["dispatcher_token"].is_null());
                assert!(row["held_reason"].is_null());
            }
        }
        assert_eq!(signals[0]["batch_id"], passive["batch_id"]);
        assert_eq!(signals[1]["batch_id"], interrupted["batch_id"]);
        assert_eq!(signals[1]["queue_written"], 1);
        assert!(!state
            .db
            .query(
                "SELECT 1 FROM wake_retries WHERE listener_id=?",
                &[json!(id)]
            )?
            .is_empty());
        if !dead {
            assert!(claim(&rebound)?.is_empty());
            // Let the previous dispatcher's lease expire without waiting on wall time.
            state.db.execute(
                "UPDATE local_listeners SET lease_until_ms=0 WHERE listener_id=?",
                &[json!(id)],
            )?;
        }
        let mut claimed = Vec::new();
        loop {
            let batch = claim(&rebound)?;
            if batch.is_empty() {
                break;
            }
            claimed.extend(batch.iter().map(|row| string(row, "signal_id").to_owned()));
            assert!(state.finish_wake_batch(
                &rebound,
                &batch[0],
                "DISPATCHED",
                None,
                true,
                true,
                true,
                false
            )?);
        }
        claimed.sort();
        assert_eq!(
            claimed,
            if dead {
                vec!["interrupted", "passive", "received"]
            } else {
                vec!["passive", "received"]
            }
        );
    }
    Ok(())
}

#[test]
fn activity_auto_listen_pin_stop_idle_and_reopen_follow_orthogonal_intent() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-lifecycle-{}", random_uuid_v4())));
    let config = profile_config(
        &dir,
        json!({"hubs":{"local":{"url":"local://","autoListen":true}}}),
    );
    let script = dir.join("provider.py");
    fs::write(
        &script,
        r#"import json, pathlib, sys
root = pathlib.Path(__file__).parent
r = json.loads(sys.stdin.readline())
op = r['op']
v = dict(ok=True)
if op == 'setup_inspect': v.update(installed=True, configured=True, paths=[])
elif op == 'discover_sessions': v['sessions'] = json.loads((root/'sessions.json').read_text())
elif op == 'probe': v['status'] = (root/'probe.txt').read_text()
print(json.dumps(v))
"#,
    )
    .map_err(|e| e.to_string())?;
    let plugin = crate::plugins::PluginDescriptor {
        kind: "agent-harness".into(),
        auto_listen: crate::plugins::AutoListen {
            mode: crate::plugins::AutoListenMode::Activity,
            recent_window_ms: Some(900_000),
            idle_timeout_ms: Some(3_600_000),
        },
        ..script_plugin(&dir, &script)
    };
    let plugins = test_plugins(vec![plugin.clone()]);
    let mut candidates:Vec<Value>=(0..12).map(|i|json!({"harness":"fixture","session_id":format!("s{i}"),"title":"Work","about":"Review session routing","cwd":"/workspace","activity":{"revision":10,"at_ms":now_ms(),"kind":"unknown"}})).collect();
    candidates[1]["title"] = json!("");
    candidates[1]["cwd"] = json!("/");
    candidates[2]["title"] = json!("workspace");
    candidates[2]["repo"] = json!("acme/service");
    let save = |rows: &Vec<Value>| {
        fs::write(dir.join("sessions.json"), json!(rows).to_string()).map_err(|e| e.to_string())
    };
    save(&candidates)?;
    fs::write(dir.join("probe.txt"), "alive").map_err(|e| e.to_string())?;
    let mut service = TestService::open(&config, &plugins)?;
    service.local.set_plugin_roots(&[])?;
    let result = (|| {
        settle_setup_inspections(&mut service);
        service.refresh_available()?;
        let agents = || {
            service.state.active().map(|rows| {
                rows.into_iter()
                    .filter(|r| r["harness"] == "fixture")
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(
            agents()?.len(),
            12,
            "Activity candidates must not inherit the eight-card menu limit"
        );
        assert!(agents()?.iter().all(|r| r["listen_mode"] == "auto"));
        let id = listener_id("none#alice", "fixture", "s0");
        let state = service.state.clone();
        let row = || {
            state
                .listener("local", &id)?
                .ok_or_else(|| "Missing session row".to_string())
        };
        assert_eq!(row()?["last_activity_revision"], "10");
        assert_eq!(row()?["title"], "Work");
        assert_eq!(row()?["about"], "Review session routing");
        for (session, title) in [("s1", "Review session routing"), ("s2", "service")] {
            let id = listener_id("none#alice", "fixture", session);
            assert_eq!(state.listener("local", &id)?.unwrap()["title"], title);
            assert_eq!(
                service.slot("local")?.kv_get(&id)?.unwrap().0["title"],
                title
            );
        }
        // Retirement of a sibling invalidates the provider after candidates
        // were collected. Even embedded enrollment must recheck that revision.
        state.db.execute(
            "UPDATE local_listeners SET last_activity_at_ms=? WHERE session_id='s11'",
            &[json!(now_ms() - 3_600_001)],
        )?;
        let mut additional = candidates.clone();
        let mut late_candidate = candidates[0].clone();
        late_candidate["session_id"] = json!("late");
        additional.push(late_candidate);
        save(&additional)?;
        service.refresh_available()?;
        let idle = listener_id("none#alice", "fixture", "s11");
        assert_eq!(
            state.listener("local", &idle)?.unwrap()["retirement_reason"],
            "idle"
        );
        let late = listener_id("none#alice", "fixture", "late");
        assert!(state.listener("local", &late)?.is_none());
        service.refresh_available()?;
        assert_eq!(state.listener("local", &late)?.unwrap()["status"], "ACTIVE");
        save(&candidates)?;
        service.listen("local", &json!({"about":"Pinned"}), &candidates[0])?;
        let saved = service.action(&json!({"op":"setup_save_hub","edit":true,"name":"local","config":{"autoListen":false}}))?;
        assert_eq!(saved["committed"], true);
        assert_eq!(service.slot("local")?.config["autoListen"], false);
        assert_eq!(row()?["listen_mode"], "manual");
        let retired = listener_id("none#alice", "fixture", "s1");
        assert_eq!(
            state.listener("local", &retired)?.unwrap()["retirement_reason"],
            "auto_disabled"
        );
        assert_eq!(
            service.slot("local")?.kv_get(&retired)?.unwrap().0["state"],
            "UNLISTENED"
        );
        service.action(&json!({"op":"set_auto_listen","hub":"local","enabled":true}))?;
        service.refresh_available()?;
        assert_eq!(
            state.listener("local", &retired)?.unwrap()["status"],
            "ACTIVE"
        );
        service.action(&json!({"op":"set_auto_listen","hub":"local","enabled":false}))?;
        assert_eq!(
            service
                .state
                .active()?
                .iter()
                .filter(|r| r["harness"] == "fixture")
                .count(),
            1
        );
        assert_eq!(row()?["listen_mode"], "manual");
        service.action(
            &json!({"op":"set_listen_mode","hub":"local","listener_id":id,"listen_mode":"auto"}),
        )?;
        let unpinned = row()?;
        assert_eq!(unpinned["status"], "ACTIVE");
        assert_eq!(unpinned["listen_mode"], "auto");
        assert!(unpinned["retirement_reason"].is_null());
        assert_eq!(unpinned["user_stopped"], 0);
        service.action(&json!({"op":"set_auto_listen","hub":"local","enabled":true}))?;
        service.refresh_available()?;
        service.action(
            &json!({"op":"set_listen_mode","hub":"local","listener_id":id,"listen_mode":"auto"}),
        )?;
        service.action(
            &json!({"op":"unlisten_session","hub":"local","harness":"fixture","session_id":"s0"}),
        )?;
        assert_eq!(service.slot("local")?.config["autoListen"], true);
        service.action(&json!({"op":"set_auto_listen","hub":"local","enabled":false}))?;
        service.action(&json!({"op":"set_auto_listen","hub":"local","enabled":true}))?;
        candidates[0]["activity"]["revision"] = json!(11);
        save(&candidates)?;
        service.refresh_available()?;
        let reopened = LocalState::open(&config.state_dir)?;
        let stopped = reopened
            .listener("local", &id)?
            .ok_or("Missing stopped row")?;
        assert_eq!(stopped["user_stopped"], 1);
        assert_eq!(stopped["status"], "UNLISTENED");
        service.listen("local", &json!({"about":"Manual resume"}), &candidates[0])?;
        let manual = row()?;
        assert_eq!(manual["listen_mode"], "manual");
        assert_eq!(manual["user_stopped"], 0);
        service.state.db.execute(
            "UPDATE local_listeners SET last_activity_at_ms=? WHERE listener_id=?",
            &[json!(now_ms() - 3_600_001), json!(id)],
        )?;
        service.auto_listen()?;
        assert_eq!(row()?["status"], "ACTIVE");
        service.action(
            &json!({"op":"set_listen_mode","hub":"local","listener_id":id,"listen_mode":"auto"}),
        )?;
        let client = service.slot("local")?;
        let channel = format!("{}:fixture", service.host_id);
        assert_eq!(row()?["listen_mode"], "auto");
        let (mut shared, revision) = client.kv_get(&id)?.unwrap();
        shared["listen_mode"] = json!("manual");
        shared["channels"][&channel]["updated_at_ms"] = json!(0);
        client.kv_save(&id, &shared, Some(revision))?;
        assert!(DaemonService::heartbeat_agent(
            &service.state,
            client,
            &service.host_id,
            &channel,
            &manual,
            || None,
        )?);
        let (shared, _) = client.kv_get(&id)?.unwrap();
        assert_eq!(shared["listen_mode"], "auto");
        assert_eq!(shared["channels"][&channel]["listen_mode"], "auto");
        assert!(
            shared["channels"][&channel]["updated_at_ms"]
                .as_u64()
                .unwrap()
                > 0
        );
        assert!(!DaemonService::heartbeat_agent(
            &service.state,
            client,
            &service.host_id,
            &channel,
            &stopped,
            || None,
        )?);
        service.state.db.execute(
            "UPDATE local_listeners SET last_activity_at_ms=?,lease_until_ms=? WHERE listener_id=?",
            &[
                json!(now_ms() - 3_600_001),
                json!(now_ms() + 30_000),
                json!(id),
            ],
        )?;
        service.auto_listen()?;
        assert_eq!(row()?["status"], "ACTIVE");
        service.state.db.execute(
            "UPDATE local_listeners SET lease_until_ms=0 WHERE listener_id=?",
            &[json!(id)],
        )?;
        service.state.db.execute("INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,delivered_at_ms) VALUES('local','grace',?,1,1,'bob','host','Sender','hello','',?,'DISPATCHED',?)",&[json!(id),json!(now_ms()+1000),json!(now_ms())])?;
        candidates[0]["activity"] = json!({"revision":12,"at_ms":now_ms(),"kind":"cito_effect"});
        save(&candidates)?;
        service.refresh_available()?;
        assert_eq!(row()?["status"], "ACTIVE");
        service.state.db.execute(
            "UPDATE local_signals SET delivered_at_ms=? WHERE signal_id='grace'",
            &[json!(now_ms() - 300_001)],
        )?;
        service.state.db.execute(
            "INSERT OR REPLACE INTO wake_retries VALUES('local',?,?)",
            &[json!(id), json!(now_ms() + 30_000)],
        )?;
        let lock = service.state.registration_lock("local")?;
        let (ready, rx) = std::sync::mpsc::channel();
        let (release, done) = std::sync::mpsc::channel();
        thread::scope(|scope| -> Result<(), String> {
            scope.spawn(move || {
                let _guard = lock.lock().unwrap();
                ready.send(()).unwrap();
                let _ = done.recv_timeout(Duration::from_secs(2));
            });
            rx.recv().unwrap();
            service.auto_listen()?;
            assert_eq!(
                service.state.listener("local", &id)?.unwrap()["status"],
                "ACTIVE"
            );
            release.send(()).unwrap();
            Ok(())
        })?;
        service.auto_listen()?;
        assert!(
            service
                .state
                .db
                .query(
                    "SELECT * FROM wake_retries WHERE hub='local' AND listener_id=?",
                    &[json!(id)]
                )?
                .is_empty(),
            "Idle retirement must clear scheduling left by prior work"
        );
        let retired = row()?;
        assert_eq!(retired["status"], "UNLISTENED");
        assert_eq!(retired["retirement_reason"], "idle");
        assert_eq!(retired["retired_activity_revision"], "11");
        assert_eq!(retired["user_stopped"], 0);
        candidates[0]["activity"] = json!({"revision":11,"at_ms":now_ms(),"kind":"user_turn"});
        save(&candidates)?;
        service.refresh_available()?;
        assert_eq!(row()?["status"], "UNLISTENED");
        // A candidate without prompt history registers with its title as the fallback.
        candidates[0]["about"] = Value::Null;
        candidates[0]["activity"]["revision"] = json!(13);
        save(&candidates)?;
        service.refresh_available()?;
        assert_eq!(row()?["status"], "ACTIVE");
        assert_eq!(row()?["about"], "Work");
        candidates[0]["title"] = json!("Renamed");
        candidates[0]["about"] = json!("Review recovery");
        // A long provider closure must not renew an expired automatic lease.
        service.retire_id("local", &id, "hard_exit")?;
        let old = now_ms() - 3_600_001;
        service.state.db.execute(
            "UPDATE local_listeners SET last_activity_at_ms=? WHERE listener_id=?",
            &[json!(old), json!(id)],
        )?;
        candidates[0]["activity"]["at_ms"] = json!(old);
        save(&candidates)?;
        service.refresh_available()?;
        assert_eq!(row()?["status"], "UNLISTENED");
        candidates[0]["activity"] = json!({"revision":14,"at_ms":now_ms(),"kind":"user_turn"});
        save(&candidates)?;
        service.refresh_available()?;
        service.auto_listen()?;
        let renewed = row()?;
        assert_eq!(renewed["status"], "ACTIVE");
        assert_eq!(renewed["title"], "Renamed");
        assert_eq!(renewed["about"], "Review recovery");
        assert!(renewed["last_activity_at_ms"]
            .as_u64()
            .is_some_and(|at| at > old));
        service.listen("local", &json!({"about":"Pinned"}), &candidates[0])?;
        let captured = row()?;
        fs::write(dir.join("probe.txt"), "closed_definitive").map_err(|e| e.to_string())?;
        let result = super::super::receiver::plugin_request(
            &plugin,
            &json!({"op":"probe","session_id":captured["session_id"],"endpoint_pid":captured["endpoint_pid"],"process_identity":captured["process_identity"],"cwd":captured["cwd"],"state_dir":config.state_dir}),
            None,
            Some((&service.state, &captured)),
        )?;
        super::super::receiver::apply_probe(
            &service.state,
            service.slot("local")?,
            &captured,
            &result,
        )?;
        let closed = row()?;
        assert_eq!(closed["user_stopped"], 0);
        assert_eq!(closed["status"], "UNLISTENED");
        fs::write(dir.join("probe.txt"), "alive").map_err(|e| e.to_string())?;
        service.refresh_available()?;
        let restored = row()?;
        assert_eq!(restored["listen_mode"], "manual");
        assert_eq!(restored["about"], "Pinned");
        assert_eq!(
            restored["last_activity_at_ms"],
            closed["last_activity_at_ms"]
        );
        service.action(
            &json!({"op":"set_listen_mode","hub":"local","listener_id":id,"listen_mode":"auto"}),
        )?;
        // A still-pending wake protects the listener even without a dispatch lease.
        service.state.db.execute(
            "UPDATE local_listeners SET last_activity_at_ms=? WHERE listener_id=?",
            &[json!(now_ms() - 3_600_001), json!(id)],
        )?;
        service.state.db.execute("UPDATE local_signals SET state='DISPATCHING',held_reason=NULL,acknowledged_at_ms=NULL,expires_at_ms=? WHERE signal_id='grace'",&[json!(now_ms()+30_000)])?;
        service.auto_listen()?;
        assert_eq!(row()?["status"], "ACTIVE");
        service.state.db.execute("UPDATE local_signals SET state='DISPATCHED',acknowledged_at_ms=? WHERE signal_id='grace'",&[json!(now_ms())])?;
        service
            .plugins
            .plugins
            .iter_mut()
            .find(|p| p.id == "fixture")
            .ok_or("Missing plugin")?
            .auto_listen
            .idle_timeout_ms = None;
        service.auto_listen()?;
        assert_eq!(row()?["status"], "ACTIVE");
        for action in [
            json!({"op":"unlisten_all"}),
            json!({"op":"unlisten_all","hub":null}),
            json!({"op":"unlisten_all","hub":"local"}),
        ] {
            service.action(&json!({"op":"set_auto_listen","hub":"local","enabled":true}))?;
            for candidate in &candidates[..2] {
                service.listen("local", &json!({"about":"Stop witness"}), candidate)?;
            }
            let auto_id = listener_id("none#alice", "fixture", "s1");
            service.action(&json!({"op":"set_listen_mode","hub":"local","listener_id":auto_id,"listen_mode":"auto"}))?;
            let expected = service
                .state
                .active()?
                .iter()
                .filter(|r| r["harness"] == "fixture")
                .count();
            assert!(expected >= 2);
            assert_eq!(service.action(&action)?["removed"], expected, "{action}");
            assert_eq!(service.action(&action)?["removed"], 0, "{action}");
            assert_eq!(service.slot("local")?.config["autoListen"], false);
            assert!(service
                .state
                .active()?
                .iter()
                .all(|r| r["harness"] != "fixture"));
            for session in ["s0", "s1"] {
                let row = service
                    .state
                    .listener("local", &listener_id("none#alice", "fixture", session))?
                    .ok_or("Missing stopped row")?;
                assert_eq!(row["user_stopped"], 1, "{action}");
            }
        }
        Ok(())
    })();
    if let Some(mut activity) = service.discovery.session_activity.take() {
        activity.shutdown()?;
    }
    result
}

fn sign_oidc_token(issuer: &str, subject: &str, expires: u64) -> String {
    let issued = expires.min(now_ms() / 1000).saturating_sub(1);
    let claims =
        json!({"iss":issuer,"sub":subject,"aud":"client","iat":issued,"exp":expires as f64 + 0.5});
    jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::EdDSA),
        &claims,
        &jsonwebtoken::EncodingKey::from_ed_pem(include_bytes!(
            "../../../tests/hub/fixtures/ed25519-private.pem"
        ))
        .unwrap(),
    )
    .unwrap()
}

fn seed_oidc_refresh(
    config: &NativeConfig,
    issuer: &str,
    hub: &str,
    subject: &str,
) -> Result<(), String> {
    let expired_at = now_ms() / 1000 - 60;
    let expired = sign_oidc_token(issuer, subject, expired_at);
    let (_, hubs, _) = crate::core::config::read_normalized_config(&config.config_path)?;
    let profile = hubs.get(hub).ok_or("Missing OIDC fixture Hub")?;
    let endpoint = crate::core::primitives::canonical_hub_endpoint(
        crate::core::config::configured_hub_url(profile),
    )?;
    let cache = json!({"id_token":expired,"hub_endpoint":endpoint,"refresh_token":"refresh","issuer":issuer,"client_id":"client","token_sha256":super::super::identity::hash(&expired),"expires_at":expired_at as f64 + 0.5,"verified_user":subject,"verified_principal_id":format!("oidc:{issuer}|{subject}")});
    crate::support::atomic_write_with_mode(
        &crate::core::login::cache_path(&config.state_dir, hub)?,
        cache.to_string().as_bytes(),
        Some(0o600),
    )
}

fn respond_to_refresh(
    listener: TcpListener,
    token: &str,
) -> thread::JoinHandle<Result<(), String>> {
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let der = include_bytes!("../../../tests/hub/fixtures/ed25519-public.der");
    let jwk = json!({"kty":"OKP","crv":"Ed25519","alg":"EdDSA","x":base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&der[der.len()-32..])});
    let discovery = json!({"issuer":issuer,"jwks_uri":format!("{issuer}/keys"),"authorization_endpoint":format!("{issuer}/authorize"),"token_endpoint":format!("{issuer}/token")});
    serve_responses(
        listener,
        [
            (200, discovery),
            (200, json!({"id_token":token,"refresh_token":"refresh"})),
            (200, json!({"keys":[jwk]})),
        ],
    )
}

#[test]
fn coalesced_account_switch_skips_the_cached_refresh_credential() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    service.mutate_config(|raw| {
        raw["hubs"]["work"] = json!({"url":"http://127.0.0.1:1","authMode":"oidc","issuer":issuer,"clientId":"client"});
        Ok(())
    })?;
    seed_oidc_refresh(&service.config, &issuer, "work", "alice")?;
    // Drain the first background discovery before admitting the UI request.
    let discovery = serve_responses(listener.try_clone().unwrap(), [(200, json!({}))]);
    service.reload_slots()?;
    discovery.join().unwrap()?;
    let action = json!({"op":"hub_action","action":"login","hub":"work"});
    let request =
        http_actions::LoginRequest::capture(&service.config.config_path, "work", &action)?;
    let switch = json!({"action":"switch_account"});
    assert!(request.coalesce(&switch));
    assert!(request.coalesce(&action));
    // Only account selection bypasses the refresh endpoint. Omit the browser
    // endpoint to observe that branch without launching a system browser.
    let discovery = serve_responses(
        listener,
        [(
            200,
            json!({"issuer":issuer,"jwks_uri":format!("{issuer}/keys"),"token_endpoint":format!("{issuer}/token")}),
        )],
    );
    let service = Arc::new(Mutex::new(service.into_inner()));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    let result = http_actions::dispatch_login(&service, &action, None, Ok(request.clone()));
    discovery.join().unwrap()?;
    assert!(result
        .unwrap_err()
        .contains("Missing authorization_endpoint"));
    assert!(!request.coalesce(&switch));
    Ok(())
}

#[test]
fn oidc_pre_expiry_recovery_preserves_slot_and_inventory_until_verified_replacement(
) -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-renewal-{}", random_uuid_v4())));
    fs::create_dir_all(dir.join("home")).map_err(|e| e.to_string())?;
    let config = test_config(&dir);
    fs::write(&config.config_path, "{}").map_err(|e| e.to_string())?;
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let engine = TestEngine(HubEngine::open(&dir.join("work"))?);
    let work = engine.start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
    let raw = json!({"hubs":{"local":{"url":"local://"},"work":{"url":format!("http://{}", work.address),"authMode":"oidc","issuer":issuer,"clientId":"client"}}});
    fs::write(&config.config_path, raw.to_string()).map_err(|e| e.to_string())?;
    seed_oidc_refresh(&config, &issuer, "work", "alice")?;
    let old_token = sign_oidc_token(&issuer, "alice", now_ms() / 1000 + 25);
    let first = respond_to_refresh(listener.try_clone().unwrap(), &old_token);
    service.reload_slots()?;
    first.join().unwrap()?;
    let deadline = Instant::now() + Duration::from_secs(3);
    while service.slot("work")?.bearer().as_deref() != Some(&old_token) {
        assert!(
            Instant::now() < deadline,
            "First credential was not installed"
        );
        service.reload_slots()?;
    }
    let old = service.slot("work")?.clone();
    let closed = old.closed.clone();
    old.human_request("human_device_attach", &json!({"channel_id":"fixture:human","host_id":"fixture","host_name":"Fixture","binding_generation":1,"owner_token":"fixture"}))?;
    old.directory()?;
    let rows = old.cached_directory();
    assert!(!rows.is_empty());
    let inventory = service.channel_inventory(&old);
    inventory.refresh(&old, 0)?;
    service.reload_slots()?;
    assert!(!closed.load(Ordering::SeqCst));
    assert_eq!(
        service.slot("work")?.bearer().as_deref(),
        Some(old_token.as_str())
    );
    assert!(Arc::ptr_eq(
        &inventory,
        service.hub_workers.hubs["work"]
            .channel_inventory
            .as_ref()
            .unwrap()
    ));
    assert_eq!(service.slot("work")?.cached_directory().len(), rows.len());
    let expires = now_ms() / 1000 + 2;
    let token = sign_oidc_token(&issuer, "alice", expires);
    respond_to_refresh(listener, &token).join().unwrap()?;
    let deadline = Instant::now() + Duration::from_secs(3);
    while service.slot("work")?.bearer().as_deref() != Some(&token) {
        assert!(
            Instant::now() < deadline,
            "Verified credential was not installed"
        );
        service.reload_slots()?;
        thread::yield_now();
    }
    assert_eq!(service.slot("work")?.expires_at(), expires);
    assert_eq!(
        service.slot("work")?.bearer().as_deref(),
        Some(token.as_str())
    );
    assert!(!closed.load(Ordering::SeqCst));
    assert!(Arc::ptr_eq(&closed, &service.slot("work")?.closed));
    assert!(Arc::ptr_eq(
        &inventory,
        service.hub_workers.hubs["work"]
            .channel_inventory
            .as_ref()
            .unwrap()
    ));
    assert_eq!(service.slot("work")?.cached_directory().len(), rows.len());
    // Start a real renewal just before expiry, placing the still-live slot in backoff.
    thread::sleep(Duration::from_millis(
        (expires * 1000 - 400).saturating_sub(now_ms()),
    ));
    service.reload_slots()?;
    assert!(service.hub_control("work").unwrap().auth_retry_at > expires * 1000);
    thread::sleep(Duration::from_millis(
        (expires * 1000).saturating_sub(now_ms()),
    ));
    // The issuer has gone away. An expired credential cannot retain a slot
    // during a new recovery attempt, even within the previous retry window.
    service.reload_slots()?;
    assert!(
        closed.load(Ordering::SeqCst),
        "Expiry must retire the stream even while renewal is pending"
    );
    assert!(service.slots["work"].cached_directory().is_empty());
    assert!(service.hub_workers.hubs["work"].channel_inventory.is_none());
    assert_eq!(
        service.slots["work"].capabilities()["rpc_status"],
        "connected"
    );
    Ok(())
}

#[test]
fn channel_inventory_preserves_channels_on_transport_failure() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let slot = HubClient::new(
        "work".into(),
        json!({"url":format!("http://{}",listener.local_addr().unwrap())}),
        "alice",
        None,
    );
    service.replace_slot(slot.clone());
    let inventory = service.channel_inventory(&slot);
    let unfetched = service.settings_for_hub("work");
    assert_eq!(unfetched["channel_inventory_status"], "unfetched");
    assert_eq!(unfetched["channels"], json!([]));
    assert!(unfetched["channel_inventory_error"].is_null());
    let channels = json!([{"id":"fixture","status":"ready","fields":[]}]);
    let server = serve_responses(
        listener,
        [
            (503, json!({"message":"Initial failure"})),
            (200, json!({"ok":true,"result":{"channels":channels}})),
            (200, json!({"ok":true,"result":{"channels":["invalid"]}})),
        ],
    );
    let error = inventory.refresh(&slot, 0).unwrap_err();
    {
        let cached = inventory.cached.lock().map_err(|e| e.to_string())?;
        assert!(cached.value["channels"].is_null());
        assert_eq!(cached.value["status"], "error");
    }
    let settings = service.settings_for_hub("work");
    assert_eq!(settings["channels"], json!([]));
    assert_eq!(settings["channel_inventory_error"], error);
    assert_eq!(settings["channel_inventory_status"], "error");
    assert!(service.settings_for_hub("local")["channel_inventory_error"].is_null());
    inventory.refresh(&slot, 1)?;
    let current = service.settings_for_hub("work");
    assert_eq!(current["channel_inventory_status"], "current");
    assert_eq!(current["channels"][0]["status"], "ready");
    slot.set_route_trust(crate::core::config::HubTrust::Trusted);
    let revalidating = service.settings_for_hub("work");
    assert_eq!(revalidating["channel_inventory_status"], "current");
    assert_eq!(revalidating["channels"], current["channels"]);
    assert!(revalidating["channel_inventory_error"].is_null());
    assert_eq!(
        inventory
            .cached
            .lock()
            .unwrap()
            .validity_at(&slot, Instant::now() + Duration::from_secs(30)),
        super::channels::InventoryValidity::Expired
    );
    for generation in 2..4 {
        let error = inventory.refresh(&slot, generation).unwrap_err();
        let settings = service.settings_for_hub("work");
        assert_eq!(settings["channel_inventory_error"], error);
        assert_eq!(settings["channel_inventory_status"], "error");
        assert_eq!(settings["channels"][0]["id"], "fixture");
        assert_eq!(settings["channels"][0]["status"], "ready");
        let cached = inventory.cached.lock().map_err(|e| e.to_string())?;
        assert_eq!(cached.value["channels"], channels);
        assert_eq!(cached.value["status"], "error");
        assert!(cached.value["detail"]
            .as_str()
            .is_some_and(|s| !s.is_empty()));
        assert_eq!(cached.completed_gen, generation + 1);
    }
    server.join().unwrap()
}

#[test]
fn channel_settings_offer_ordered_reuse_only_for_matching_services() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let fields = |destination| {
        json!([
            {"key":"destination","scope":"user","value":destination},
            {"key":"routing","scope":"hub","value":"shared"},
            {"key":"different_scope","scope":"user","value":"not-a-service-credential"},
            {"key":"redacted","scope":"user","redacted":true,"value":"hidden"},
            {"key":"credential","scope":"user","type":"secret","value":"hidden"},
            {"key":"empty","scope":"user","value":""}
        ])
    };
    let preferred = json!({"id":"fixture","configured":true,"service_identity":"shared-service",
        "display_label":"  Preferred Account ","fields":fields("preferred")});
    let mut backup_listener = None;
    let mut target_listener = None;
    for (name, channels) in [
        (
            "incomplete",
            json!([{"id":"fixture","configured":true,"service_identity":"shared-service","fields":[{"key":"note","scope":"user","value":"optional"}]}]),
        ),
        (
            "first",
            json!([
                preferred,
                {"id":"different","configured":true,"service_identity":"other-service","fields":fields("wrong")},
                {"id":"already-configured","configured":true,"service_identity":"shared-service","fields":fields("wrong")},
                {"id":"not-ready","configured":true,"service_identity":"shared-service","fields":fields("wrong")}
            ]),
        ),
        (
            "backup",
            json!([{"id":"fixture","configured":true,"service_identity":"shared-service","display_label":" ","fields":fields("backup")} ]),
        ),
        (
            "target",
            json!([
                {"id":"fixture","configured":false,"hub_ready":true,"can_edit_personal":true,"service_identity":"shared-service","fields":[{"scope":"user","key":"destination","required":true},{"scope":"user","key":"note"},{"scope":"hub","key":"different_scope"}]},
                {"id":"different","configured":false,"hub_ready":true,"service_identity":"shared-service","reusable_binding":{"source_hub":"unverified"}},
                {"id":"already-configured","configured":true,"hub_ready":true,"service_identity":"shared-service"},
                {"id":"not-ready","configured":false,"hub_ready":false,"service_identity":"shared-service"}
            ]),
        ),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let slot = HubClient::new(
            name.into(),
            json!({"url":format!("http://{}", listener.local_addr().unwrap())}),
            "alice",
            None,
        );
        service.replace_slot(slot.clone());
        if name == "backup" {
            backup_listener = Some(listener.try_clone().unwrap());
        } else if name == "target" {
            target_listener = Some(listener.try_clone().unwrap());
        }
        let server = serve_responses(
            listener,
            [(200, json!({"ok":true,"result":{"channels":channels}}))],
        );
        let result = service.channel_inventory(&slot).refresh(&slot, 0);
        server.join().unwrap()?;
        result?;
    }
    for (first, second, label, destination) in [
        ("first", "backup", "Preferred Account", "preferred"),
        ("backup", "first", "Account", "backup"),
    ] {
        service.mutate_config(|v| {
            v["hub_order"] = json!(["incomplete", first, second]);
            Ok(())
        })?;
        let settings = service.settings_for_hub("target");
        let channels = settings["channels"].as_array().unwrap();
        assert_eq!(
            channels[0]["reusable_binding"],
            json!({"source_hub":first,"source_authority":service.hub_authority(service.slot(first)?),"display_label":label,"values":{"destination":destination}})
        );
        assert!(channels[1..]
            .iter()
            .all(|channel| channel.get("reusable_binding").is_none()));
    }
    // A reachable source with a failed list retains its rows for diagnostics,
    // but the next healthy source must win even when its order is lower.
    let server = serve_responses(
        backup_listener.unwrap(),
        [(
            403,
            json!({"ok":false,"error":{"code":"PERMISSIONS_VIOLATION","message":"Channel listing not permitted"}}),
        )],
    );
    let backup = service.slot("backup")?.clone();
    assert!(service
        .channel_inventory(&backup)
        .refresh(&backup, 1)
        .is_err());
    server.join().unwrap()?;
    assert_eq!(backup.connection_status(), "connected");
    assert_eq!(
        service.settings_for_hub("backup")["channels"][0]["configured"],
        true
    );
    assert_eq!(
        service.settings_for_hub("target")["channels"][0]["reusable_binding"]["source_hub"],
        "first"
    );
    let server = serve_responses(target_listener.unwrap(), [(401, json!({}))]);
    let target = service.slot("target")?.clone();
    service.channel_inventory(&target).refresh(&target, 1)?;
    server.join().unwrap()?;
    let settings = service.settings_for_hub("target");
    assert_eq!(target.capabilities()["auth_reason"], "anonymous_rejected");
    assert!(settings["channel_inventory_error"].is_null());
    assert_eq!(settings["channels"][0]["id"], "fixture");
    assert!(settings["channels"][0].get("reusable_binding").is_none());
    Ok(())
}

fn install_inventory_channel(dir: &TestDirectory, engine: &HubEngine) -> Result<(), String> {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/hub/channel.py");
    install_inventory_script(dir, engine, &script)
}

fn install_inventory_script(
    dir: &TestDirectory,
    engine: &HubEngine,
    script: &Path,
) -> Result<(), String> {
    let plugin_root = dir.join("channel-plugins");
    let plugin_dir = plugin_root.join("fixture");
    fs::create_dir_all(&plugin_dir).map_err(|e| e.to_string())?;
    fs::write(
        plugin_dir.join("plugin.json"),
        json!({
            "id": "fixture",
            "kind": "human-channel",
            "displayName": "Fixture",
            "supportsOutboundOnly": true,
            "setupGuide": ["Create a service credential"], "setupGuideUrl": "https://example.com/guide",
            "serviceIdentity": { "field": "credential", "separator": ":" },
            "command": ["python3", script],
            "fields": [
                { "key": "credential", "scope": "hub", "label": "Credential", "type": "secret", "required": true },
                { "key": "destination", "scope": "user", "label": "Destination", "type": "text", "required": true },
                { "key": "secret_note", "scope": "user", "label": "Secret", "type": "secret", "required": false },
                { "key": "notify", "scope": "user", "label": "Notify", "type": "boolean", "required": false }
            ]
        })
        .to_string(),
    )
    .map_err(|e| e.to_string())?;
    engine.set_plugin_roots(&[plugin_root])
}

#[test]
fn channel_link_and_test_use_the_destination_boolean_schema() -> Result<(), String> {
    let (dir, daemon) = TestService::local()?;
    let engine = TestEngine(HubEngine::open(&dir.join("work"))?);
    let server = engine.start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
    install_inventory_channel(&dir, &daemon.local)?;
    install_inventory_channel(&dir, &engine)?;
    daemon.mutate_config(|raw| {
        raw["hubs"]["work"] = json!({"url":format!("http://{}",server.address)});
        Ok(())
    })?;
    let service = Arc::new(Mutex::new(daemon.into_inner()));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    let run = |action| http_actions::dispatch_action(&service, &action, None);
    run(
        json!({"op":"channel_save","hub":"local","channel_id":"fixture","values":{"credential":"account:token","destination":"room","notify":false}}),
    )?;
    run(
        json!({"op":"save_hub_service","hub":"work","channel_id":"fixture","values":{"credential":"account:token"}}),
    )?;
    run(json!({"op":"open_settings","hub":"work"}))?;
    let settings = service.lock().unwrap().settings_for_hub("work");
    let channel = &settings["channels"][0];
    let reuse = &channel["reusable_binding"];
    assert_eq!(reuse["values"]["notify"], "false", "{channel}");
    run(
        json!({"op":"channel_save","scope":"user","hub":"work","channel_id":"fixture","values":reuse["values"],"expected_authority":channel["channel_authority"],"expected_channel_binding":channel["channel_binding_revision"],"expected_reuse_source":reuse["source_authority"],"expected_service_identity":channel["service_identity"]}),
    )?;
    for values in [json!({}), json!({"notify":"true"})] {
        run(json!({"op":"channel_test","hub":"work","channel_id":"fixture","values":values}))?;
    }
    let frames = fs::read_to_string(dir.join("channel-plugins/fixture/frames.jsonl"))
        .map_err(|e| e.to_string())?;
    let flags: Vec<Value> = frames
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|r| r["op"] == "test")
        .map(|r| r["user_config"]["notify"].clone())
        .collect();
    assert_eq!(flags, [json!(false), json!(true)]);
    Ok(())
}

#[test]
fn stopping_sharing_releases_service_while_an_accepted_plugin_call_drains() -> Result<(), String> {
    let (dir, mut daemon) = TestService::local()?;
    let gate = TcpListener::bind("127.0.0.1:0").unwrap();
    let script = dir.join("channel.py");
    fs::write(
        &script,
        format!(
            r#"import json, socket, sys
for line in sys.stdin:
    r = json.loads(line)
    if r['op'] == 'shutdown': break
    if r['op'] == 'test':
        with socket.create_connection(('127.0.0.1', {}), timeout=3) as gate:
            gate.recv(1)
        print(json.dumps(dict(op='rpc_result', req_id=r['req_id'], ok=True)), flush=True)
"#,
            gate.local_addr().unwrap().port()
        ),
    )
    .unwrap();
    install_inventory_script(&dir, &daemon.local, &script)?;
    daemon.local.rpc(
        "human_channels_configure",
        &json!({"plugin_id":"fixture","hub_config":{"credential":"shared:secret"}}),
        Some(&crate::core::identity::principal("alice")),
    )?;
    daemon.action(
        &json!({"op":"set_host_hub","enabled":true,"bind":"127.0.0.1","port":0,"auth_mode":"none"}),
    )?;
    let address = daemon.host.server.as_ref().unwrap().address;
    let client = HubClient::new(
        "work".into(),
        json!({"url":format!("http://{address}"),"authMode":"none"}),
        "alice",
        None,
    );
    let service = Arc::new(Mutex::new(daemon.into_inner()));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    let rpc =
        test_worker(move || client.rpc("human_channels_test", &json!({"plugin_id":"fixture"})));
    let mut waiting = crate::core::http_boundary::accept_test_client(&gate)?;
    let shared = service.clone();
    let stop = test_worker(move || {
        http_actions::dispatch_action(&shared, &json!({"op":"set_host_hub","enabled":false}), None)
    });
    // Shutdown closes the socket before it joins the listener's RPC worker.
    assert!(rpc.join().unwrap().is_err());
    let during = service.try_lock().is_ok_and(|s| s.host.draining);
    waiting.write_all(b"!").unwrap();
    assert_eq!(stop.join().unwrap()?["committed"], true);
    assert!(
        during,
        "listener drain held service or finished before its worker"
    );
    assert!(service.lock().unwrap().host.server.is_none());
    Ok(())
}

#[test]
fn local_channel_activity_follows_slot_and_host_lifetimes_before_reload() -> Result<(), String> {
    let (dir, mut service) = TestService::local()?;
    let engine = service.local.clone();
    install_inventory_channel(&dir, &engine)?;
    let owner = crate::core::identity::principal("alice");
    let test = || {
        engine.rpc(
            "human_channels_test",
            &json!({"plugin_id":"fixture"}),
            Some(&owner),
        )
    };
    engine.rpc(
        "human_channels_configure",
        &json!({"plugin_id":"fixture","hub_config":{"credential":"shared:secret"}}),
        Some(&owner),
    )?;
    assert_eq!(test()?["ok"], true);
    service.remove_slot("local")?;
    assert!(test().unwrap_err().starts_with("HUB_DISABLED:"));
    service.sync_host_hub(&json!({"enabled":true,"bind":"127.0.0.1","port":0}))?;
    assert_eq!(test()?["ok"], true);
    service.install_host_server(None);
    assert!(test().unwrap_err().starts_with("HUB_DISABLED:"));
    Ok(())
}

#[test]
fn channel_test_failed_readback_keeps_both_typed_request_ids() -> Result<(), String> {
    use crate::core::{auth::HubAuth, database::Database};
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-channel-test-{}", random_uuid_v4())));
    let remote = dir.join("hub");
    let engine = TestEngine(HubEngine::open(&remote)?);
    install_inventory_channel(&dir, &engine)?;
    let auth = Arc::new(HubAuth::new("none", None, None, None)?);
    let server = engine.start_server("127.0.0.1", 0, auth)?;
    let config = profile_config(
        &dir,
        json!({"user":"alice","default_hub":"work","hubs":{
        "work":{"url":format!("http://{}", server.address),"autoListen":false}}}),
    );
    let service = Arc::new(Mutex::new(
        TestService::open(&config, &test_plugins(vec![]))?.into_inner(),
    ));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    let mailbox = Arc::new(UiMailbox::default());
    service.lock().unwrap().set_ui(mailbox.clone());
    let run = |action| http_actions::dispatch_action(&service, &action, None);
    run(
        json!({"op":"channel_save","hub":"work","channel_id":"fixture","enabled":true,
        "values":{"credential":"fixture:secret","destination":"room"}}),
    )?;
    run(json!({"op":"open_settings","hub":"work"}))?;
    let db = Database::open(&remote.join("hub.sqlite"))?;
    db.execute(
        "ALTER TABLE hub_pairing_codes RENAME COLUMN instruction TO fixture_instruction",
        &[],
    )?;
    let ids = [json!(9), json!("9")];
    let capture = std::env::var_os("CITO_TEST_SNAPSHOT_DIR");
    let mut captured = Vec::new();
    for (id, other) in ids.iter().zip(ids.iter().rev()) {
        mailbox.pending.lock().unwrap().clear();
        let receipt =
            run(json!({"op":"channel_test","hub":"work","channel_id":"fixture","request_id":id}))?;
        assert_eq!(receipt["request_id"], *id);
        assert_eq!(receipt["ok"], true);
        assert_eq!(receipt["committed"], true);
        assert!(receipt["pid"].is_number()); // Actual persistent Human Channel driver.
        assert_eq!(receipt["channel_inventory_test_request_id"], *id);
        let service = service.lock().unwrap();
        let revision = service.ui_revision(Some("work"))?;
        let observation = &revision["inventories"]["work"];
        assert_eq!(observation[0], "error");
        assert_eq!(observation[4], *id);
        assert_ne!(observation[4], *other);
        assert_eq!(
            service.settings_for_hub("work")["channel_inventory_test_request_id"],
            *id
        );
        let pending = mailbox.pending.lock().unwrap();
        let frames: Vec<Value> = pending
            .iter()
            .filter_map(|(_, bytes)| {
                let frame: Value = serde_json::from_slice(bytes).unwrap();
                (frame["operation"] == "channel_test").then(|| {
                    if capture.is_some() {
                        captured.extend_from_slice(bytes);
                    }
                    frame
                })
            })
            .collect();
        assert_eq!(frames.len(), 2, "{frames:?}");
        assert_eq!(frames[0]["op"], "channel_test_result");
        assert_eq!(frames[1]["op"], "settings");
        let settings = &frames[1]["settings"];
        for frame in &frames {
            assert_eq!(frame["request_id"], *id);
            assert_ne!(frame["request_id"], *other);
            assert_eq!(frame["committed"], true);
            assert_eq!(frame["channel_inventory_test_request_id"], *id);
            assert_eq!(
                frame["channel_inventory_error"],
                settings["channel_inventory_error"]
            );
            assert_eq!(frame["hub"], "work");
            assert_eq!(frame["channel_id"], "fixture");
        }
        assert_eq!(settings["channel_inventory_status"], "error");
        assert_eq!(settings["channel_inventory_test_request_id"], *id);
        // The remote Hub must not expose the deliberately broken SQL column.
        assert_eq!(settings["channel_inventory_error"], "Hub internal error");
        assert_eq!(settings["channels"][0]["configured"], true);
        assert_eq!(settings["channels"][0]["can_test"], false);
        assert!(settings["channels"][0]["channel_binding_revision"].is_null());
    }
    db.execute(
        "ALTER TABLE hub_pairing_codes RENAME COLUMN fixture_instruction TO instruction",
        &[],
    )?;
    run(json!({"op":"open_settings","hub":"work"}))?;
    let recovered = service.lock().unwrap().settings_for_hub("work");
    assert_eq!(recovered["channel_inventory_status"], "current");
    assert!(recovered["channel_inventory_test_request_id"].is_null());
    assert_eq!(recovered["channels"][0]["can_test"], true);
    if let Some(directory) = capture {
        fs::write(Path::new(&directory).join("channel-test.ndjson"), captured)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[test]
fn open_settings_tracks_remote_binding_after_failed_read_update_and_unpair() -> Result<(), String> {
    use crate::core::auth::HubAuth;
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-remote-reuse-{}", random_uuid_v4())));
    let engine = TestEngine(HubEngine::open(&dir.join("remote"))?);
    let auth = Arc::new(HubAuth::new("none", None, None, None)?);
    let server = engine.start_server("127.0.0.1", 0, auth.clone())?;
    let port = server.port();
    let config = profile_config(
        &dir,
        json!({"user":"alice","hubs":{"local":{"url":"local://"},"work":{"url":format!("http://{}", server.address)}}}),
    );
    let daemon = TestService::open(&config, &test_plugins(vec![]))?;
    install_inventory_channel(&dir, &engine)?;
    install_inventory_channel(&dir, &daemon.local)?;
    let owner = crate::core::identity::principal("alice");
    let configure = |engine: &HubEngine, patch: Value| {
        engine.rpc("human_channels_configure", &patch, Some(&owner))
    };
    configure(
        &daemon.local,
        json!({"plugin_id":"fixture","hub_config":{"credential":"shared:target"}}),
    )?;
    configure(
        &engine,
        json!({"plugin_id":"fixture","hub_config":{"credential":"shared:source"},"user_config":{"destination":"first"}}),
    )?;
    let service = Arc::new(Mutex::new(daemon.into_inner()));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    http_actions::dispatch_action(&service, &json!({"op":"open_settings","hub":"local"}), None)?;
    let mut daemon = service.lock().unwrap();
    let source = daemon.slot("work")?.clone();
    drop(server);
    assert!(daemon
        .channel_inventory(&source)
        .refresh(&source, 0)
        .is_err());
    assert!(daemon.settings()["channels"][0]["reusable_binding"].is_null());
    let _server = engine.start_server("127.0.0.1", port, auth)?;
    source.directory()?;
    let ui = Arc::new(UiMailbox::default());
    daemon.companion.mailbox = Some(ui.clone());
    for destination in [Some("first"), Some("second"), None] {
        match destination {
            Some("first") => (), // Recovery without opening the source's Settings.
            Some(value) => {
                configure(
                    &engine,
                    json!({"plugin_id":"fixture","user_config":{"destination":value}}),
                )?;
            }
            None => {
                configure(&engine, json!({"plugin_id":"fixture","reset_user":true}))?;
            }
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut frame = Value::Null;
        loop {
            daemon.poll()?;
            if !ui.pending.lock().unwrap().is_empty() {
                frame = take_state_frame(&ui);
            }
            let target = &frame["settings"];
            let link = &target["channels"][0]["reusable_binding"];
            // A temporarily ineligible source during the unpair read is not proof
            // that its inventory observed the actual unpair.
            let source_configured = &daemon.settings_for_hub("work")["channels"][0]["configured"];
            if source_configured == &json!(destination.is_some())
                && target["settings_hub"] == "local"
                && match destination {
                    Some(value) => {
                        link["source_hub"] == "work" && link["values"]["destination"] == value
                    }
                    None => link.is_null(),
                }
            {
                break;
            }
            assert!(Instant::now() < deadline, "Remote binding did not converge to {destination:?}: {link}; source configured={source_configured}");
            thread::sleep(Duration::from_millis(10));
        }
    }
    Ok(())
}

#[test]
fn open_settings_does_not_link_a_retained_or_rotated_target() -> Result<(), String> {
    use crate::core::{auth::HubAuth, database::Database};
    let dir = TestDirectory(std::env::temp_dir().join(format!("cito-link-{}", random_uuid_v4())));
    let remote = dir.join("remote");
    let target = TestEngine(HubEngine::open(&remote)?);
    let server = target.start_server(
        "127.0.0.1",
        0,
        Arc::new(HubAuth::new("none", None, None, None)?),
    )?;
    let config = profile_config(
        &dir,
        json!({"user":"alice","hubs":{"local":{"url":"local://"},"work":{"url":format!("http://{}", server.address)}}}),
    );
    let daemon = TestService::open(&config, &test_plugins(vec![]))?;
    install_inventory_channel(&dir, &daemon.local)?;
    install_inventory_channel(&dir, &target)?;
    let owner = crate::core::identity::principal("alice");
    let configure = |engine: &HubEngine, patch: Value| {
        engine.rpc("human_channels_configure", &patch, Some(&owner))
    };
    configure(
        &daemon.local,
        json!({"plugin_id":"fixture","hub_config":{"credential":"shared:source"},"user_config":{"destination":"source-room"}}),
    )?;
    configure(
        &target,
        json!({"plugin_id":"fixture","hub_config":{"credential":"shared:target"}}),
    )?;
    let service = Arc::new(Mutex::new(daemon.into_inner()));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    let dispatch = |action: &Value| http_actions::dispatch_action(&service, action, None);
    let open = json!({"op":"open_settings","hub":"work"});
    dispatch(&json!({"op":"open_settings","hub":"local"}))?;
    let remote_edit = json!({"op":"channel_save","hub":"work","channel_id":"fixture","scope":"hub","values":{"credential":"shared:target"}});
    assert_eq!(dispatch(&remote_edit)?["committed"], true);
    assert_eq!(service.lock().unwrap().settings()["settings_hub"], "local");
    dispatch(&open)?;
    let settings = || service.lock().unwrap().settings();
    let initial = &settings()["channels"][0];
    assert_eq!(initial["configured"], false);
    assert_eq!(initial["service_identity"], "shared");
    let binding = &initial["reusable_binding"];
    assert_eq!(binding["values"]["destination"], "source-room");
    let mut link = json!({"op":"channel_save","hub":"work","channel_id":"fixture","scope":"user","enabled":true,"values":binding["values"],"expected_service_identity":initial["service_identity"]});

    configure(
        &target,
        json!({"plugin_id":"fixture","hub_config":{"credential":"rotated:target"}}),
    )?;
    let db = Database::open(&remote.join("hub.sqlite"))?;
    db.execute(
        "ALTER TABLE hub_pairing_codes RENAME TO unavailable_codes",
        &[],
    )?;
    let mailbox = Arc::new(UiMailbox::default());
    service.lock().unwrap().companion.mailbox = Some(mailbox.clone());
    let error = dispatch(&open).unwrap_err();
    let mut projected = 0;
    while !mailbox.pending.lock().unwrap().is_empty() {
        let frame: Value = serde_json::from_slice(&mailbox.next().unwrap()).unwrap();
        assert_ne!(frame["op"], "error", "{frame}");
        if frame["op"] == "settings" && frame["source_op"] == "open_settings" {
            projected += 1;
            assert_eq!(frame["ok"], false);
            assert_eq!(frame["error"], frame["settings"]["channel_inventory_error"]);
        }
    }
    assert_eq!(projected, 1, "{error}");
    service.lock().unwrap().companion.mailbox = None;
    let failed = settings();
    assert_eq!(failed["settings_hub"], "work");
    assert!(failed["channel_inventory_error"].is_string());
    let retained = &failed["channels"][0];
    assert_eq!(retained["service_identity"], "shared");
    assert_eq!(retained["configured"], false);
    assert!(retained.get("reusable_binding").is_none());
    db.execute(
        "ALTER TABLE unavailable_codes RENAME TO hub_pairing_codes",
        &[],
    )?;

    assert!(dispatch(&link).unwrap_err().starts_with("CONFLICT:"));
    for invalid in [Value::Null, json!("")] {
        link["expected_service_identity"] = invalid;
        assert!(dispatch(&link)
            .unwrap_err()
            .contains("CONFLICT: expected_service_identity must be a non-empty string"));
    }
    let hub_save = json!({"op":"channel_save","scope":"hub","hub":"work","channel_id":"fixture","values":{"credential":"old:target"},"expected_service_identity":"shared"});
    assert!(dispatch(&hub_save).unwrap_err().starts_with("CONFLICT:"));
    assert_eq!(settings()["channels"][0]["service_identity"], "shared");
    dispatch(&open)?;
    let current = &settings()["channels"][0];
    assert_eq!(current["service_identity"], "rotated");
    assert_eq!(current["configured"], false);
    assert_eq!(current["fields"][1]["value"], "");
    link["expected_service_identity"] = current["service_identity"].clone();
    assert_eq!(dispatch(&link)?["committed"], true);
    assert_eq!(
        settings()["channels"][0]["fields"][1]["value"],
        "source-room"
    );
    let manual = json!({"op":"channel_save","hub":"work","channel_id":"fixture","values":{"destination":"manual-room"}});
    assert_eq!(dispatch(&manual)?["committed"], true);
    assert_eq!(
        settings()["channels"][0]["fields"][1]["value"],
        "manual-room"
    );
    Ok(())
}

#[test]
fn builtin_channel_inventory_drives_reuse_and_ui_revisions() -> Result<(), String> {
    let dir = TestDirectory(
        std::env::temp_dir().join(format!("cito-builtin-channel-{}", random_uuid_v4())),
    );
    let engine = TestEngine(HubEngine::open(&dir.join("work"))?);
    let work = engine.start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
    let config = profile_config(
        &dir,
        json!({
            "default_hub": "local",
            "hub_order": ["local", "work"],
            "hubs": {
                "local": { "url": "local://", "user": "alice" },
                "work": { "url": format!("http://{}", work.address), "user": "bob" }
            }
        }),
    );
    let mut daemon = TestService::open(&config, &test_plugins(vec![]))?;
    install_inventory_channel(&dir, &daemon.local)?;
    install_inventory_channel(&dir, &engine)?;
    engine.rpc(
        "human_channels_configure",
        &json!({"plugin_id":"fixture","hub_config":{"credential":"shared-service:secret"}}),
        Some(&crate::core::identity::principal("bob")),
    )?;
    // Isolate inventory-driven invalidation: a delayed event-stream notification
    // must not independently advance the revision during the assertion.
    for (name, user) in [("local", "alice"), ("work", "bob")] {
        let slot = daemon.slot(name)?;
        let client = HubClient::new(name.into(), slot.config.clone(), user, slot.local.clone());
        daemon.replace_slot(client);
    }
    let service = Arc::new(Mutex::new(daemon.into_inner()));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    let mailbox = Arc::new(UiMailbox::default());
    {
        let mut daemon = service.lock().unwrap();
        assert_eq!(
            daemon.snapshot()?["settings"]["channels"][0]["id"],
            "fixture"
        );
        daemon.set_ui(mailbox.clone());
        assert!(take_state_frame(&mailbox)["settings"]
            .get("channels")
            .is_none());
        daemon.action(
            &json!({"op":"setup_reorder_hub","hub":"work","direction":"up","request_id":"reorder"}),
        )?;
        let frame = take_state_frame(&mailbox);
        assert_eq!(frame["request_id"], "reorder");
        assert_eq!(frame["settings"]["hubs"][0]["name"], "work");
        assert!(frame["settings"].get("channels").is_none());
        daemon.action(&json!({"op":"setup_reorder_hub","hub":"work","direction":"down"}))?;
        daemon.disconnect_ui();
    }
    let destination = "d".repeat(5 * 1024);
    for action in [
        json!({
            "op": "channel_save", "hub": "local", "channel_id": "fixture",
            "display_label": "Preferred Account", "inbound_mode":"outbound_only",
            "values": { "credential": "shared-service:secret", "destination": destination, "secret_note": "hidden" }
        }),
        json!({ "op": "open_settings", "hub": "work" }),
    ] {
        http_actions::dispatch_action(&service, &action, None)?;
    }

    let ui = Arc::new(UiMailbox::default());
    let push_expecting_frame = |ui: &Arc<UiMailbox>| -> Value {
        service.lock().unwrap().push_ui();
        let frame = take_state_frame(ui);
        service.lock().unwrap().push_ui();
        assert!(ui.pending.lock().unwrap().is_empty());
        frame
    };
    service.lock().unwrap().companion.mailbox = Some(ui.clone());
    let initial = push_expecting_frame(&ui);
    let local_settings = service.lock().unwrap().settings_for_hub("local");
    assert_eq!(
        local_settings["channels"][0]["inbound_mode"],
        "outbound_only"
    );
    let ch = &initial["settings"]["channels"][0];
    assert_eq!(ch["setup_guide"], json!(["Create a service credential"]));
    assert_eq!(ch["setup_guide_url"], "https://example.com/guide");
    let work = initial["settings"]["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["name"] == "work")
        .unwrap();
    assert_eq!(work["can_configure_hub"], true);
    assert_eq!(initial["settings"]["settings_hub"], "work");
    assert_eq!(ch["configured"], false);
    assert_eq!(ch["hub_ready"], true);
    assert_eq!(ch["supports_outbound_only"], true);
    assert_eq!(ch["service_identity"], "shared-service");
    assert_eq!(ch["service_label"], Value::Null);
    assert_eq!(ch["inbound_mode"], "primary");
    assert_eq!(
        ch["reusable_binding"],
        json!({ "source_hub": "local", "source_authority": initial["settings"]["hubs"][0]["action_authority"], "display_label": "Preferred Account", "values": { "destination": destination } })
    );

    service.lock().unwrap().companion.mailbox = None;
    http_actions::dispatch_action(
        &service,
        &json!({"op": "setup_reorder_hub", "hub": "work", "direction": "up"}),
        None,
    )?;
    service.lock().unwrap().companion.mailbox = Some(ui.clone());
    assert_eq!(
        push_expecting_frame(&ui)["settings"]["hubs"][0]["name"],
        "work"
    );

    let mutate_remote_inventory = |op, request: Value| -> Result<(), String> {
        let mut daemon = service.lock().unwrap();
        let slot = daemon.slot("work")?.clone();
        slot.rpc(op, &request)?;
        let inventory = daemon.channel_inventory(&slot);
        let generation = inventory.cached.lock().unwrap().completed_gen;
        inventory.refresh(&slot, generation)
    };
    mutate_remote_inventory("human_channels_test", json!({"plugin_id": "fixture"}))?;
    assert_eq!(
        push_expecting_frame(&ui)["settings"]["channels"][0]["service_label"],
        "@shared-service"
    );

    mutate_remote_inventory(
        "human_channels_configure",
        json!({"plugin_id": "fixture", "inbound_mode": "outbound_only"}),
    )?;
    assert_eq!(
        push_expecting_frame(&ui)["settings"]["channels"][0]["inbound_mode"],
        "outbound_only"
    );
    let current = service.lock().unwrap().settings_for_hub("work");
    let target = &current["channels"][0];
    let link = &target["reusable_binding"];
    let intent = json!({"op":"channel_save","hub":"work","channel_id":"fixture","enabled":true,"scope":"user",
        "values":link["values"],"expected_authority":target["channel_authority"],"expected_service_identity":target["service_identity"],
        "expected_channel_binding":target["channel_binding_revision"],"expected_reuse_source":link["source_authority"]});
    let (source, state_dir) = {
        let daemon = service.lock().unwrap();
        (daemon.local.clone(), daemon.config.state_dir.clone())
    };
    let db = crate::core::database::Database::open(&state_dir.join("hub.sqlite"))?;
    let dispatch = || http_actions::dispatch_action(&service, &intent, None);
    db.execute(
        "ALTER TABLE hub_pairing_codes RENAME TO unavailable_codes",
        &[],
    )?;
    assert!(
        dispatch().is_err(),
        "A failed source read must not be replaced by cached values"
    );
    db.execute(
        "ALTER TABLE unavailable_codes RENAME TO hub_pairing_codes",
        &[],
    )?;
    let owner = crate::core::identity::principal("alice");
    let configure_source =
        |patch: Value| source.rpc("human_channels_configure", &patch, Some(&owner));
    configure_source(json!({"plugin_id":"fixture","reset_user":true}))?;
    assert!(
        dispatch().unwrap_err().starts_with("CONFLICT:"),
        "Revocation beats the captured link"
    );
    assert_eq!(
        service.lock().unwrap().settings_for_hub("work")["channels"][0]["configured"],
        false
    );
    configure_source(json!({"plugin_id":"fixture","user_config":{"destination":destination}}))?;
    assert_eq!(
        dispatch()?["committed"],
        true,
        "Live recovery must supersede an earlier failure"
    );
    let linked = &service.lock().unwrap().settings_for_hub("work")["channels"][0];
    assert_eq!(linked["configured"], true);
    assert_eq!(linked["fields"][1]["value"], destination);
    let wrong_scope = json!({"op":"channel_save","hub":"work","channel_id":"fixture","scope":"user","values":{"credential":"different:service"}});
    assert!(http_actions::dispatch_action(&service, &wrong_scope, None)
        .unwrap_err()
        .starts_with("INVALID_INPUT:"));
    assert_eq!(
        service.lock().unwrap().settings_for_hub("work")["channels"][0]["service_identity"],
        "shared-service"
    );
    Ok(())
}

#[test]
fn stop_sharing_and_purge_recover_broken_preferences_and_report_partial_commit(
) -> Result<(), String> {
    let (_dir, mut s) = TestService::local()?;
    let path = s.config.config_path.clone();
    let start =
        json!({"op":"set_host_hub","enabled":true,"bind":"127.0.0.1","port":0,"auth_mode":"none"});
    for broken in [
        "{",
        r#"{"host_name":42,"daemonPort":99999,"host_hub":{"enabled":true,"port":"bad"},"retain":7}"#,
    ] {
        fs::write(&path, "{}").unwrap();
        s.action(&start)?;
        assert!(s.host.server.as_ref().unwrap().is_running());
        let enabled = fs::read(&path).unwrap();
        fs::write(&path, broken).unwrap();
        let stop = s.action(&json!({"op":"set_host_hub","enabled":false}))?;
        assert_eq!(stop["committed"], true);
        assert!(s.host.server.is_none());
        if broken == "{" {
            assert_eq!(stop["ok"], false);
            assert_eq!(fs::read(&path).unwrap(), b"{");
            // Simulate the stale enabled preference becoming readable again.
            fs::write(&path, enabled).unwrap();
            for _ in 0..2 {
                s.reload_slots()?;
                assert!(s.host.server.is_none());
            }
        } else {
            assert_eq!(s.raw_config()?["host_hub"]["enabled"], false);
        }
    }
    fs::create_dir(s.config.state_dir.join("oidc-token-blocked.json")).unwrap();
    let service = Arc::new(Mutex::new(s.into_inner()));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    let result = http_actions::dispatch_action(
        &service,
        &json!({"op":"setup_disconnect_all","purge_data":true}),
        None,
    )?;
    assert_eq!(result["committed"], true, "{result}");
    assert_eq!(result["ok"], false);
    assert!(string(&result, "error").contains("RESET_INCOMPLETE"));
    let after = service.lock().unwrap().raw_config()?;
    assert_eq!(after["retain"], 7);
    assert_eq!(after["default_hub"], "local");
    assert!(after.get("host_name").is_none() && after.get("daemonPort").is_none());
    Ok(())
}

#[test]
fn denied_control_approval_keeps_a_noncommit_in_the_receipt_and_state_frame() -> Result<(), String>
{
    let (_dir, mut service) = TestService::local()?;
    let agent = |session| json!({"harness":"fixture","session_id":session});
    let caller = service.listen("local", &json!({"about":"Caller"}), &agent("caller"))?;
    let target = service.listen("local", &json!({"about":"Target"}), &agent("target"))?;
    let id = string(&caller, "canonical_listener_id");
    let owner = service.state.listener("local", id)?.unwrap();
    let slot = service.slot("local")?.clone();
    slot.rpc("management_policy", &json!({"policy":"ask"}))?;
    let pending = slot.rpc("node_control", &json!({"idempotency_key":"review-rename",
        "caller":{"kind":"native","listener_id":id,"host_id":owner["host_id"],"owner_token":owner["owner_token"]},
        "command":{"kind":"node","listener_id":target["canonical_listener_id"],"action":"rename","title":"Changed"}}))?;
    assert_eq!(pending["decision_status"], "pending");
    let mailbox = Arc::new(UiMailbox::default());
    service.companion.mailbox = Some(mailbox.clone());
    let result = service.action(&json!({"op":"approval_decide","hub":"local",
        "request_id":"deny-rename","decision":"deny","approval_id":pending["approval_id"]}))?;
    assert_eq!(result["settlement"]["decision_status"], "denied");
    assert_eq!(result["committed"], false);
    let mut correlated = None;
    while !mailbox.pending.lock().unwrap().is_empty() {
        let frame: Value = serde_json::from_slice(&mailbox.next().unwrap()).unwrap();
        if frame["request_id"] == "deny-rename" {
            correlated = Some(frame);
        }
    }
    let frame = correlated.ok_or("Missing approval state receipt")?;
    assert_eq!(frame["op"], "state");
    assert_eq!(frame["settlement"], result["settlement"]);
    assert_eq!(frame["committed"], false);
    Ok(())
}

#[test]
fn caller_resolution_and_purge_probe_drain_leave_service_available() -> Result<(), String> {
    for gated_op in ["resolve_caller", "probe"] {
        let dir =
            TestDirectory(std::env::temp_dir().join(format!("cito-worker-{}", random_uuid_v4())));
        let config = profile_config(&dir, json!({}));
        let gate = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = gate.local_addr().unwrap().port();
        let script = dir.join("provider.py");
        fs::write(
            &script,
            format!(
                r#"import json, socket, sys
op = json.load(sys.stdin)['op']
if op == '{gated_op}':
    with socket.create_connection(('127.0.0.1', {port}), timeout=5) as gate:
        gate.recv(1)
print(json.dumps({{'ok': True, 'configured': False, 'paths': [], 'actions': [],
                  'caller': {{'harness': 'fixture', 'session_id': 'review', 'cwd': '/workspace'}},
                  'status': 'alive'}}))
"#
            ),
        )
        .unwrap();
        let plugins = test_plugins(vec![script_plugin(&dir, &script)]);
        let mut service = TestService::open(&config, &plugins)?;
        let action = if gated_op == "probe" {
            service.listen(
                "local",
                &json!({"about":"Review"}),
                &json!({"harness":"fixture","session_id":"review"}),
            )?;
            service.schedule_probes()?;
            json!({"op":"setup_disconnect_all","purge_data":true})
        } else {
            json!({"op":"listen_session","hub":"local","harness":"fixture","session_id":"review"})
        };
        let service = Arc::new(Mutex::new(service.into_inner()));
        let _cleanup = ServiceCleanup {
            service: service.clone(),
        };
        let mut waiting = (gated_op == "probe")
            .then(|| crate::core::http_boundary::accept_test_client(&gate))
            .transpose()?;
        let worker = test_worker({
            let service = service.clone();
            move || http_actions::dispatch_action(&service, &action, None)
        });
        if waiting.is_none() {
            waiting = Some(crate::core::http_boundary::accept_test_client(&gate)?);
        }
        let available = if gated_op == "probe" {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                if service.try_lock().is_ok_and(|s| {
                    s.lifecycle.purge_in_flight()
                        && s.discovery.probes.is_empty()
                        && s.state.active().is_ok()
                }) {
                    break !worker.is_finished();
                }
                if Instant::now() >= deadline || worker.is_finished() {
                    break false;
                }
                thread::sleep(Duration::from_millis(1));
            }
        } else {
            service.try_lock().is_ok()
        };
        waiting
            .unwrap()
            .write_all(b"!")
            .map_err(|e| e.to_string())?;
        let receipt = worker.join().unwrap()?;
        assert!(available, "{gated_op} blocked unrelated service work");
        assert_eq!(receipt["committed"], true, "{receipt}");
    }
    Ok(())
}

#[test]
fn profile_auto_listen_edits_stage_the_same_device_checkpoint_as_the_toggle() -> Result<(), String>
{
    let (_dir, mut service) = TestService::local()?;
    for enabled in [true, false] {
        let receipt = service.action(&json!({"op":"setup_save_hub","name":"local","edit":true,
            "original_name":"local","config":{"autoListen":enabled}}))?;
        assert_eq!(receipt["committed"], true, "{receipt}");
        let pending = service.state.db.query("SELECT pending_key,pending_auto_listen FROM local_device_control WHERE endpoint='local://'", &[])?;
        assert_eq!(pending.len(), 1, "{pending:?}");
        assert!(pending[0]["pending_key"].is_string(), "{pending:?}");
        assert_eq!(pending[0]["pending_auto_listen"], i64::from(enabled));
        assert_eq!(
            service.raw_config()?["hubs"]["local"]["autoListen"],
            enabled
        );
    }
    Ok(())
}

#[test]
fn uninstall_reports_the_removed_integration_when_local_retirement_fails() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-remove-app-{}", random_uuid_v4())));
    let config = profile_config(&dir, json!({}));
    let installed = dir.join("installed.json");
    fs::write(&installed, "{}").unwrap();
    let script = dir.join("provider.py");
    let installed_path = json!(installed);
    fs::write(&script, format!(r#"import json, pathlib, sys
path = pathlib.Path({installed_path})
request = json.load(sys.stdin)
actions = []
if request['op'] == 'setup_remove':
    path.unlink()
    actions.append({{'target': 'fixture', 'path': str(path), 'status': 'removed', 'detail': 'Removed integration'}})
print(json.dumps({{'ok': True, 'actions': actions, 'configured': path.exists(), 'paths': [str(path)]}}))
"#)).unwrap();
    let plugins = test_plugins(vec![script_plugin(&dir, &script)]);
    let mut service = TestService::open(&config, &plugins)?;
    let binding = service.listen(
        "local",
        &json!({"about":"Review"}),
        &json!({"harness":"fixture","session_id":"review"}),
    )?;
    service.state.db.execute("CREATE TRIGGER refuse_retirement BEFORE UPDATE ON local_listeners WHEN NEW.status='UNLISTENED' BEGIN SELECT RAISE(ABORT,'retirement blocked'); END", &[])?;
    let receipt = service.action(&json!({"op":"setup_remove_app","harness":"fixture"}))?;
    assert_eq!(receipt["ok"], false, "{receipt}");
    assert_eq!(receipt["committed"], true, "{receipt}");
    assert!(string(&receipt, "error").contains("retirement blocked"));
    assert!(!installed.exists());
    assert_eq!(
        service
            .state
            .listener("local", string(&binding, "canonical_listener_id"))?
            .unwrap()["status"],
        "ACTIVE"
    );
    Ok(())
}

#[test]
fn disconnect_failure_keeps_the_committed_retirement_prefix() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let mut ids = Vec::new();
    for session in ["first", "second"] {
        let row = service.listen(
            "local",
            &json!({"about":"Review"}),
            &json!({"harness":"fixture","session_id":session}),
        )?;
        ids.push(string(&row, "canonical_listener_id").to_owned());
    }
    ids.sort();
    assert!(ids
        .iter()
        .all(|id| crate::core::identity::canonical_node_id(id).as_ref() == Ok(id)));
    service.state.db.execute(&format!("CREATE TRIGGER refuse_retirement BEFORE UPDATE ON local_listeners WHEN NEW.status='UNLISTENED' AND OLD.listener_id='{}' BEGIN SELECT RAISE(ABORT,'retirement blocked'); END", ids[1]), &[])?;
    let receipt = service.action(&json!({"op":"setup_disconnect_all"}))?;
    assert_eq!(receipt["committed"], true, "{receipt}");
    assert_eq!(receipt["ok"], false, "{receipt}");
    assert!(string(&receipt, "error").contains("retirement blocked"));
    assert_eq!(
        service.state.listener("local", &ids[0])?.unwrap()["status"],
        "UNLISTENED"
    );
    assert_eq!(
        service.state.listener("local", &ids[1])?.unwrap()["status"],
        "ACTIVE"
    );
    Ok(())
}

#[test]
fn bulk_disconnect_uses_live_registrations_when_the_profile_is_damaged() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-disconnect-{}", random_uuid_v4())));
    let raw = json!({"user":"alice","hubs":{"local":{"url":"local://","autoListen":true}}});
    let config = profile_config(&dir, raw.clone());
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    for (op, broken) in [
        ("unlisten_all", "{broken"),
        ("setup_disconnect_all", "[]"),
        (
            "setup_disconnect_all",
            r#"{"host_name":42,"host_hub":{"enabled":false,"port":"bad"}}"#,
        ),
    ] {
        fs::write(&config.config_path, raw.to_string()).map_err(|e| e.to_string())?;
        service.reload_slots()?;
        let binding = service.listen(
            "local",
            &json!({"about":"Test receiver"}),
            &json!({"harness":"agent","session_id":"a","title":"Example"}),
        )?;
        let id = string(&binding, "canonical_listener_id");
        assert_eq!(
            service.state.listener("local", id)?.unwrap()["status"],
            "ACTIVE"
        );
        fs::write(&config.config_path, broken).map_err(|e| e.to_string())?;
        for op in ["close_directory", "close_menu", "close_settings"] {
            assert_eq!(service.action(&json!({"op":op}))?["ok"], true);
        }
        assert!(service
            .action(&json!({"op":"setup_toggle_hub","hub":"local","enabled":false}))
            .is_err());
        let result = service.action(&json!({"op":op}))?;
        assert_eq!(result["ok"], true);
        assert_eq!(
            service.state.listener("local", id)?.unwrap()["status"],
            "UNLISTENED"
        );
        assert_eq!(fs::read(&config.config_path).unwrap(), broken.as_bytes());
    }
    Ok(())
}

#[test]
fn agent_stop_all_and_url_scoped_send_reservations_preserve_personal_state() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-daemon-unit-{}", random_uuid_v4())));
    fs::create_dir_all(dir.join("home")).map_err(|e| e.to_string())?;
    let config = test_config(&dir);
    fs::write(&config.config_path, json!({"user":"alice","hubs":{"local":{"url":"local://"},"archive":{"url":"https://hub.example.com","enabled":false,"autoListen":true}}}).to_string()).map_err(|e| e.to_string())?;
    let plugins = test_plugins(vec![]);
    let mut service = TestService::open(&config, &plugins)?;
    service.local.set_plugin_roots(&[])?;
    let result = (|| {
        // Pause can precede local enrollment, even when the Hub already knows this Node.
        service
            .state
            .db
            .execute("DELETE FROM local_listeners WHERE harness=\'human\'", &[])?;
        let human_id = listener_id(
            string(&service.slot("local")?.identity, "principal_id"),
            "human",
            "default",
        );
        service.retire_id("local", &human_id, "user")?;
        assert_eq!(
            service
                .state
                .listener("local", &human_id)?
                .ok_or("Missing pause placeholder")?["about"],
            "Human"
        );
        let mut change = json!({"op":"human_inbox_update","hub":"local","principal_id":"none#bob","paused":true,"expected_control_revision":1,"about":"Release approvals","scope":"self"});
        assert!(service
            .action(&change)
            .unwrap_err()
            .starts_with("STALE_GENERATION:"));
        change["principal_id"] = service.slot("local")?.identity["principal_id"].clone();
        let updated = service.action(&change)?;
        assert_eq!(updated["record"]["human_paused"], true);
        assert_eq!(updated["committed"], true);
        assert_eq!(
            service.snapshot()?["hubs"][0]["human_about"],
            "Release approvals"
        );
        assert_eq!(
            service.snapshot()?["hubs"][0]["human_state_status"],
            "current"
        );
        assert_eq!(
            service.snapshot()?["hubs"][0]["human_ack_on_delivery"],
            true
        );
        service.action(&json!({"op":"human_inbox_update","hub":"local","paused":false,"ack_on_delivery":false,"expected_control_revision":2}))?;
        let snapshot = service.snapshot()?;
        assert_eq!(snapshot["hubs"][0]["human_about"], "Release approvals");
        assert_eq!(snapshot["hubs"][0]["human_ack_on_delivery"], false);
        for harness in ["human", "fixture"] {
            super::super::registration::register_endpoint(
                &service.state,
                service.slot("local")?,
                &service.host_id,
                &json!({"about":"Receiver","scope":"workspace"}),
                &json!({"harness":harness,"session_id":"default","title":"Receiver"}),
            )?;
        }
        let target = service
            .state
            .active()?
            .into_iter()
            .find(|row| row["harness"] == "fixture")
            .ok_or("Missing agent")?;
        let args = json!({"to":target["listener_id"],"message":"Review | ready","idempotency_key":"same|key"});
        service.state.db.execute("CREATE TRIGGER reject_sent_maintenance BEFORE UPDATE ON local_sent_idempotency BEGIN SELECT RAISE(ABORT,'maintenance unavailable'); END", &[])?;
        let committed_args = json!({"to":target["listener_id"],"message":"Committed despite local maintenance","idempotency_key":"maintenance"});
        let committed = service.send("local", &committed_args, &json!({}))?;
        assert_eq!(committed["ok"], true);
        assert!(committed["seq"].as_u64().is_some_and(|seq| seq > 0));
        assert!(committed["maintenance_warning"]
            .as_str()
            .unwrap()
            .contains("local sent history"));
        service
            .state
            .db
            .execute("DROP TRIGGER reject_sent_maintenance", &[])?;
        let recovered = service.send("local", &committed_args, &json!({}))?;
        assert_eq!(recovered["signal_id"], committed["signal_id"]);
        assert_eq!(recovered["seq"], committed["seq"]);
        assert!(recovered["maintenance_warning"].is_null());
        let first = service.send_from("local", &args, None, SendMode::Publish)?;
        assert_eq!(
            service.send_from("local", &args, None, SendMode::Publish)?["signal_id"],
            first["signal_id"]
        );
        // Keep the embedded transport hermetic while changing the target URL input
        // used by the real send reservation path under the same Hub name.
        let original = service.slot("local")?.config.clone();
        let mut moved = original.clone();
        moved["url"] = json!("https://hub.example.com");
        service.replace_slot(HubClient::new(
            "local".into(),
            moved,
            "alice",
            Some(service.local.clone()),
        ));
        let second = service.send("local", &args, &json!({}))?;
        assert_ne!(second["signal_id"], first["signal_id"]);
        assert_eq!(
            service
                .state
                .db
                .query("SELECT * FROM local_sent_idempotency", &[])?
                .len(),
            3
        );
        service.replace_slot(HubClient::new(
            "local".into(),
            original,
            "alice",
            Some(service.local.clone()),
        ));
        service.listen(
            "local",
            &json!({"about":"Historical manual binding"}),
            &json!({"harness":"fixture","session_id":"closed","title":"Closed"}),
        )?;
        let closed = service.session_node_id("local", "fixture", "closed")?;
        service.retire_id("local", &closed, "hard_exit")?;
        service.state.db.execute("INSERT INTO local_listeners(hub,listener_id,principal_id,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status,retirement_reason) VALUES('archive','historical','none#alice','alice','host','host','fixture','archived','','Archive','','workspace','UNLISTENED','hard_exit')", &[])?;
        service.action(&json!({"op":"unlisten_all","hub":"archive"}))?;
        assert_eq!(
            service.raw_config()?["hubs"]["archive"]["autoListen"],
            false
        );
        let archived = service
            .state
            .listener("archive", "historical")?
            .ok_or("Missing archive row")?;
        assert_eq!(archived["user_stopped"], 1);
        assert!(archived["retirement_reason"].is_null());
        assert_eq!(
            service.state.listener("local", &closed)?.unwrap()["user_stopped"],
            0
        );
        assert!(
            service
                .hub_control("archive")
                .unwrap()
                .discovery_stop
                .load(Ordering::Acquire)
                > 0
        );
        assert_eq!(
            service
                .hub_control("local")
                .unwrap()
                .discovery_stop
                .load(Ordering::Acquire),
            0
        );
        service.action(&json!({"op":"unlisten_all"}))?;
        let stopped = service.state.listener("local", &closed)?.unwrap();
        assert_eq!(stopped["user_stopped"], 1);
        assert!(stopped["retirement_reason"].is_null());
        let remaining = service.state.active()?;
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0]["harness"], "human");
        let remote = service
            .slot("local")?
            .kv_get(string(&remaining[0], "listener_id"))?
            .ok_or("Missing personal registration")?
            .0;
        assert_eq!(remote["human_paused"], false);
        assert_eq!(
            remote["channels"][format!("{}:human", service.host_id)]["state"],
            "ACTIVE"
        );
        let settings = service.settings_for_hub("local");
        let disabled = settings["hubs"]
            .as_array()
            .ok_or("Missing hubs")?
            .iter()
            .find(|hub| hub["name"] == "archive")
            .ok_or("Missing disabled Hub")?;
        assert_eq!(disabled["user"], service.config.effective_user("archive")?);
        assert_eq!(
            disabled["auto_listen"], false,
            "Bulk stop disables even an empty disabled Hub"
        );
        let personal = remaining[0].clone();
        let personal_signal = service.send(
            "local",
            &json!({"to":personal["listener_id"],"message":"Unread personal notification"}),
            &json!({}),
        )?;
        let state = service.state.clone();
        let engine = service.local.clone();
        let pending = || state.db.query("SELECT * FROM pending_hub_detaches", &[]);
        let unpaused = |client: &HubClient| -> Result<bool, String> {
            Ok(client
                .kv_get(string(&personal, "listener_id"))?
                .ok_or("Missing personal registration")?
                .0["human_paused"]
                == false)
        };
        let unread = || -> Result<bool, String> {
            Ok(engine.rpc(
                "stream_get_message",
                &json!({"stream":"CITO_SIGNALS","seq":personal_signal["seq"]}),
                None,
            )?["acked_at_ms"]
                .is_null())
        };
        service.listen(
            "local",
            &json!({"about":"Receiver"}),
            &json!({"harness":"fixture","session_id":"default","title":"Receiver"}),
        )?;
        let client = service.slot("local")?.clone();
        let backend = super::super::database::Database::open(&config.state_dir.join("hub.sqlite"))?;
        backend.execute("ALTER TABLE hub_kv RENAME TO unavailable_hub_kv", &[])?;
        assert!(service
            .retire_id("local", string(&personal, "listener_id"), "user")
            .is_err());
        assert!(service
            .retire_id("local", string(&target, "listener_id"), "user")
            .is_err());
        assert_eq!(
            LocalState::open(&config.state_dir)?
                .db
                .query("SELECT * FROM pending_hub_detaches", &[])?
                .len(),
            2
        );
        assert_eq!(
            service
                .state
                .listener("local", string(&personal, "listener_id"))?
                .ok_or("Missing paused listener")?["status"],
            "UNLISTENED"
        );
        service.ensure_human_nodes()?; // Failed reconciliation retains local intent.
        backend.execute("ALTER TABLE unavailable_hub_kv RENAME TO hub_kv", &[])?;
        assert!(unpaused(&client)?);
        service.ensure_human_nodes()?;
        assert!(unpaused(&client)?);
        assert!(pending()?.is_empty());
        assert_eq!(
            client
                .kv_get(string(&target, "listener_id"))?
                .ok_or("Missing agent registration")?
                .0["state"],
            "UNLISTENED"
        );
        assert!(unread()?);
        let other = LocalState::open(&dir.join("other-mac"))?;
        super::super::registration::register_endpoint(
            &other,
            &client,
            "other-mac",
            &json!({"about":"Receiver"}),
            &json!({"harness":"human","session_id":"default","title":"Receiver"}),
        )?;
        service.ensure_human_nodes()?;
        assert!(
            unpaused(&client)?,
            "Device detach and sibling attach must preserve shared inbox policy"
        );
        backend.execute("ALTER TABLE hub_kv RENAME TO unavailable_hub_kv", &[])?;
        assert!(service
            .retire_id("local", string(&personal, "listener_id"), "user")
            .is_err());
        backend.execute("ALTER TABLE unavailable_hub_kv RENAME TO hub_kv", &[])?;
        assert!(service
            .state
            .db
            .query(
                "SELECT * FROM local_signals WHERE acknowledged_at_ms IS NOT NULL",
                &[]
            )?
            .is_empty());
        super::super::registration::register_endpoint(
            &service.state,
            &client,
            &service.host_id,
            &json!({"about":"Receiver"}),
            &json!({"harness":"human","session_id":"default","title":"Receiver"}),
        )?;
        service.ensure_human_nodes()?;
        assert!(unpaused(&client)?);
        assert!(pending()?.is_empty());
        assert!(unread()?);
        let client = HubClient::new(
            "local".into(),
            service.slot("local")?.config.clone(),
            string(&personal, "owner_user"),
            Some(service.local.clone()),
        );
        let mut raw = service.raw_config()?;
        raw["hubs"]["local"]["enabled"] = json!(false);
        fs::write(&config.config_path, raw.to_string()).map_err(|e| e.to_string())?;
        service.reload_slots()?;
        assert!(!service.slots.contains_key("local"));
        assert!(service
            .retire_id("local", string(&personal, "listener_id"), "user")
            .unwrap_err()
            .starts_with("DETACH_PENDING:"));
        assert_eq!(
            service
                .state
                .db
                .query("SELECT hub_url FROM pending_hub_detaches", &[])?[0]["hub_url"],
            "local://"
        );

        raw["hubs"]["local"]["url"] = json!("https://other.example.com");
        fs::write(&config.config_path, raw.to_string()).map_err(|e| e.to_string())?;
        // Preserve the embedded transport as a sentinel: URL fencing must
        // reject the detach before it can mutate even an available Hub.
        let edited = HubClient::new(
            "local".into(),
            raw["hubs"]["local"].clone(),
            string(&personal, "owner_user"),
            Some(service.local.clone()),
        );
        let original_intent = pending()?;
        DaemonService::reconcile_unlistened(&service.state, &edited, &service.host_id)?;
        assert_eq!(pending()?, original_intent);
        assert!(unpaused(&client)?);

        // Historical unknown targets must never act as wildcard URLs.
        service.state.db.execute(
            "UPDATE pending_hub_detaches SET hub_url=NULL WHERE hub='local' AND listener_id=?",
            &[personal["listener_id"].clone()],
        )?;
        DaemonService::reconcile_unlistened(&service.state, &client, &service.host_id)?;
        assert!(pending()?.is_empty());
        assert!(unpaused(&client)?);

        // Rejected work was discarded. Restoring the original URL permits
        // a fresh explicit pause to reconcile against its captured target.
        raw["hubs"]["local"]["url"] = json!("local://");
        fs::write(&config.config_path, raw.to_string()).map_err(|e| e.to_string())?;
        assert!(service
            .retire_id("local", string(&personal, "listener_id"), "user")
            .unwrap_err()
            .starts_with("DETACH_PENDING:"));
        assert_eq!(
            service
                .state
                .db
                .query("SELECT hub_url FROM pending_hub_detaches", &[])?[0]["hub_url"],
            "local://"
        );
        raw["hubs"]["local"]["enabled"] = json!(true);
        fs::write(&config.config_path, raw.to_string()).map_err(|e| e.to_string())?;
        service.reload_slots()?;
        assert!(unpaused(&client)?);
        assert!(pending()?.is_empty());
        assert!(unread()?);
        Ok(())
    })();
    result
}

#[test]
fn default_titles_prefer_explicit_names_then_repo_cwd_and_about() {
    let about = "Release audit";
    for (row, expected) in [
        (
            json!({"title":"Review","cwd":"/work/Review","repo":"acme/service","title_is_fallback":false}),
            "Review",
        ),
        (
            json!({"title":"Review","cwd":"/work/Review","repo":"acme/service"}),
            "service",
        ),
        (
            json!({"title":"old-dir","title_is_fallback":true,"cwd":"/home/alice","repo":"acme/session"}),
            "session",
        ),
        (json!({"cwd":"/work/workspace"}), "workspace"),
        (json!({"cwd":"/home/alice"}), "alice"),
        (json!({"cwd":"/","title_is_fallback":true}), about),
    ] {
        assert_eq!(default_session_title(&row, about), expected, "{row}");
    }
}

#[test]
fn malformed_control_actions_leave_config_unchanged() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let config_before = service.raw_config()?;
    let hub_count = service.hub_workers.hubs.len();
    for key in ["parse_only", "enabled", "disabled"] {
        for mut action in [
            json!({"op":"paste_hub_invite","invite":"cito setup --hub work --url https://hub.example.com"}),
            json!({"op":"setup_save_hub","edit":true,"name":"local","config":{"url":"local://"}}),
        ] {
            if action["config"].is_object() {
                action["config"][key] = json!("false");
            } else {
                action[key] = json!("false");
            }
            assert_eq!(
                service.action(&action).unwrap_err(),
                format!("INVALID_INPUT: {key} must be a boolean")
            );
        }
    }
    for (action, expected) in [
        (json!({"op":"hub_action","hub":"local"}), "INVALID_INPUT:"),
        (
            json!({"op":"hub_action","hub":"local","action":true}),
            "INVALID_INPUT:",
        ),
        (
            json!({"op":"hub_action","hub":"local","action":"other"}),
            "INVALID_INPUT:",
        ),
        (
            json!({"op":"set_human_device","hub":"local"}),
            "INVALID_INPUT:",
        ),
        (
            json!({"op":"set_human_device","attach":"false"}),
            "INVALID_INPUT:",
        ),
        (json!({"op":"set_launch_at_login"}), "INVALID_INPUT:"),
        (
            json!({"op":"set_launch_at_login","enabled":1}),
            "INVALID_INPUT:",
        ),
        (
            json!({"op":"hub_action","hub":"missing","action":"reconnect"}),
            "NOT_FOUND:",
        ),
        (
            json!({"op":"hub_action","hub":"missing","action":"disconnect"}),
            "NOT_FOUND:",
        ),
        (
            json!({"op":"setup_toggle_hub","hub":"missing","enabled":false}),
            "NOT_FOUND:",
        ),
        (
            json!({"op":"setup_toggle_hub","hub":"local","enabled":0}),
            "INVALID_INPUT:",
        ),
        (
            json!({"op":"hub_action","hub":42,"action":"reconnect"}),
            "INVALID_INPUT:",
        ),
        (
            json!({"op":"hub_action","hub":" ","action":"disconnect"}),
            "INVALID_INPUT:",
        ),
    ] {
        let error = service.action(&action).unwrap_err();
        assert!(error.starts_with(expected), "{action}: {error}");
    }
    assert_eq!(service.raw_config()?, config_before);
    assert_eq!(service.hub_workers.hubs.len(), hub_count);
    assert!(service.hub_error("missing").is_none());
    Ok(())
}

#[test]
fn a_pending_detach_cannot_fail_a_different_target_on_the_same_hub() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let enrolled = ["blocked", "healthy"].map(|session| {
        service.listen(
            "local",
            &json!({"about":"Receiver"}),
            &json!({"harness":"fixture","session_id":session,"title":"Receiver"}),
        )
    });
    let [blocked, healthy] = enrolled;
    let (blocked, healthy) = (blocked?, healthy?);
    let backend =
        crate::core::database::Database::open(&service.config.state_dir.join("hub.sqlite"))?;
    backend.execute("CREATE TRIGGER reject_one_detach BEFORE UPDATE ON hub_kv WHEN json_extract(CAST(OLD.value AS TEXT),'$.session_id')='blocked' BEGIN SELECT RAISE(ABORT,'Target unavailable'); END", &[])?;
    let stop = |session| json!({"op":"unlisten_session","hub":"local","harness":"fixture","session_id":session});
    assert!(service
        .action(&stop("blocked"))
        .unwrap_err()
        .starts_with("DETACH_PENDING:"));
    assert_eq!(service.action(&stop("healthy"))?["committed"], true);
    let pending = || {
        service
            .state
            .db
            .query("SELECT listener_id FROM pending_hub_detaches", &[])
    };
    assert_eq!(
        pending()?,
        vec![json!({"listener_id":blocked["canonical_listener_id"]})]
    );
    let slot = service.slot("local")?;
    for (enrolled, expected) in [(&blocked, "ACTIVE"), (&healthy, "UNLISTENED")] {
        let id = string(enrolled, "canonical_listener_id");
        assert_eq!(
            service
                .state
                .listener("local", id)?
                .ok_or("Missing local binding")?["status"],
            "UNLISTENED"
        );
        assert_eq!(
            slot.kv_get(id)?.ok_or("Missing remote Node")?.0["state"],
            expected
        );
    }
    backend.execute("DROP TRIGGER reject_one_detach", &[])?;
    DaemonService::reconcile_unlistened(&service.state, slot, &service.host_id)?;
    assert!(pending()?.is_empty());
    Ok(())
}

#[test]
fn reconnect_preserves_registration_authority_and_fences_stale_detach_completions(
) -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let caller =
        json!({"harness":"fixture","session_id":"late-cleanup","title":"Cleanup","cwd":""});
    let enrolled = service.listen("local", &json!({"about":"Cleanup"}), &caller)?;
    let id = string(&enrolled, "canonical_listener_id");
    let old = service.slot("local")?.clone();
    let prior = service
        .state
        .listener("local", id)?
        .ok_or("Missing old binding")?;
    let (mut remote, revision) = old.kv_get(id)?.ok_or("Missing old remote binding")?;
    remote["owner_token"] = json!("sibling-owner");
    remote["channels"]["sibling:fixture"] = json!({"channel_id":"sibling:fixture","kind":"fixture","host_id":"sibling","state":"ACTIVE","owner_token":"sibling-owner","priority":100,"updated_at_ms":now_ms()});
    old.kv_save(id, &remote, Some(revision))?;
    let remote = old.kv_get(id)?.ok_or("Missing Hub-stamped sibling")?.0;
    assert!(service.retire_id("local", id, "user")?);
    let authority = service.state.registration_lock("local")?;
    assert!(Arc::ptr_eq(
        &service.state.clone().registration_lock("local")?,
        &authority
    ));
    assert!(!Arc::ptr_eq(
        &service.state.registration_lock("other")?,
        &authority
    ));
    service.action(&json!({"op":"hub_action","hub":"local","action":"reconnect"}))?;
    let current = service.slot("local")?.clone();
    assert!(old.closed.load(Ordering::SeqCst));
    assert!(
        !Arc::ptr_eq(&old.closed, &current.closed),
        "Reconnect must actually replace the client"
    );
    assert!(
        Arc::ptr_eq(&service.state.registration_lock(&current.name)?, &authority),
        "Reconnect must preserve registration authority"
    );
    let guard = authority
        .lock()
        .map_err(|_| "Test registration lock poisoned")?;
    assert!(matches!(
        service.state.registration_lock(&current.name)?.try_lock(),
        Err(std::sync::TryLockError::WouldBlock)
    ));
    drop(guard);
    service.listen("local", &json!({"about":"Replacement"}), &caller)?;
    let replacement = service
        .state
        .listener("local", id)?
        .ok_or("Missing replacement")?;
    assert_eq!(
        replacement["binding_generation"], prior["binding_generation"],
        "Live sibling retains the shared generation"
    );
    assert_ne!(replacement["owner_token"], prior["owner_token"]);
    // Fail the real reconciler's remote IO, retaining the newer intent.
    let backend =
        super::super::database::Database::open(&service.config.state_dir.join("hub.sqlite"))?;
    backend.execute("ALTER TABLE hub_kv RENAME TO unavailable_hub_kv", &[])?;
    let revoked = service.retire_id("local", id, "user");
    backend.execute("ALTER TABLE unavailable_hub_kv RENAME TO hub_kv", &[])?;
    assert!(
        revoked.is_err(),
        "Explicit detach must report transport failure"
    );
    let newer = service
        .state
        .listener("local", id)?
        .ok_or("Missing newer revocation")?;
    assert_eq!(newer["status"], "UNLISTENED");
    assert_eq!(newer["owner_token"], replacement["owner_token"]);
    let generation = newer["binding_generation"]
        .as_u64()
        .ok_or("Missing generation")?;
    let pending = service.state.db.query(
        "SELECT * FROM pending_hub_detaches WHERE hub='local' AND listener_id=?",
        &[json!(id)],
    )?;
    assert_eq!(pending.len(), 1);
    service.state.clear_pending_detach_if_current(
        "local",
        id,
        prior["binding_generation"]
            .as_u64()
            .ok_or("Missing old generation")?,
        string(&prior, "owner_token"),
    )?;
    service.state.clear_pending_detach_if_current(
        "local",
        id,
        generation + 1,
        string(&newer, "owner_token"),
    )?;
    assert_eq!(
        service.state.db.query(
            "SELECT * FROM pending_hub_detaches WHERE hub='local' AND listener_id=?",
            &[json!(id)]
        )?,
        pending,
        "Old completion or wrong generation cannot erase newer cleanup"
    );
    let stale = crate::core::state::DetachTarget::capture(&prior, &prior["hub_url"]);
    {
        let _guard = authority
            .lock()
            .map_err(|_| "Test registration lock poisoned")?;
        DaemonService::reconcile_detach_locked(&service.state, &current, &service.host_id, &stale)?;
    }
    let channel = format!("{}:fixture", service.host_id);
    assert_eq!(
        current.kv_get(id)?.ok_or("Missing orphan")?.0["channels"][&channel]["state"],
        "ACTIVE"
    );
    DaemonService::reconcile_unlistened(&service.state, &current, &service.host_id)?;
    assert!(service
        .state
        .db
        .query(
            "SELECT 1 FROM pending_hub_detaches WHERE hub='local' AND listener_id=?",
            &[json!(id)]
        )?
        .is_empty());
    let after = current.kv_get(id)?.ok_or("Missing cleaned Node")?.0;
    assert_eq!(after["channels"][&channel]["state"], "UNLISTENED");
    assert_eq!(
        after["channels"]["sibling:fixture"],
        remote["channels"]["sibling:fixture"]
    );
    assert_eq!(after["owner_token"], "sibling-owner");
    Ok(())
}

#[test]
fn mcp_human_handles_distinguish_self_from_a_second_principal_with_the_same_name(
) -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let other = json!({"principal_id":"oidc:https://id.example.com|second","owner_user":"alice","oidc":true});
    service.local.rpc("human_device_attach", &json!({"channel_id":"other:human","host_id":"other","host_name":"Laptop","owner_token":"fixture","binding_generation":1}), Some(&other))?;
    service.local.rpc(
        "human_inbox_update",
        &json!({"expected_control_revision":1,"scope":"workspace"}),
        Some(&other),
    )?;
    let result = service.tool("cito_find", &json!({"harness":"human"}), &json!({}))?;
    let rows = result["listeners"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{result}");
    for row in rows {
        assert_eq!(row["display_address"], row["scoped_id"], "{row}");
        let sent = service.send(
            "local",
            &json!({"to":row["display_address"],"message":"Review"}),
            &json!({}),
        )?;
        assert_eq!(sent["to"], row["scoped_id"]);
    }
    let send = |to| service.send("local", &json!({"to":to,"message":"Review"}), &json!({}));
    assert!(send("@alice").unwrap_err().contains("Ambiguous target"));
    assert_eq!(send("@SELF")?["to"], send("@self")?["to"]);
    Ok(())
}

#[test]
fn local_enrollment_widens_snapshot_addresses_without_a_directory_query() -> Result<(), String> {
    let (_dir, service) = TestService::local()?;
    for session in ["session-26", "session-324"] {
        service.listen(
            "local",
            &json!({"about":"Session"}),
            &json!({"harness":"fixture","session_id":session,"title":"Review","cwd":""}),
        )?;
    }
    let snapshot = service.snapshot()?;
    for (session, address) in [
        ("session-26", "alice/fixture#a5705540"),
        ("session-324", "alice/fixture#a5706e4d"),
    ] {
        let row = snapshot["listeners"]
            .as_array()
            .ok_or("Missing listeners")?
            .iter()
            .find(|row| row["session_id"] == session)
            .ok_or("Missing enrolled session")?;
        assert_eq!(row["display_address"], address);
        assert!(service
            .slot("local")?
            .cached_directory()
            .iter()
            .any(|peer| peer["listener_id"] == row["listener_id"]));
    }
    let id = listener_id("none#alice", "fixture", "session-324");
    for state in ["UNLISTENED", "ACTIVE"] {
        let slot = service.slot("local")?;
        let (mut stale, revision) = slot.kv_get(&id)?.ok_or("Missing collision peer")?;
        stale["state"] = json!(state);
        stale["updated_at_ms"] = json!(1);
        for channel in stale["channels"]
            .as_object_mut()
            .ok_or("Missing channels")?
            .values_mut()
        {
            channel["state"] = json!("UNLISTENED");
            channel["updated_at_ms"] = json!(1);
        }
        slot.kv_save(&id, &stale, Some(revision))?;
        slot.directory()?;
        let merged = address_peers(&service.state, slot)
            .into_iter()
            .find(|peer| peer["listener_id"] == id)
            .ok_or("Missing merged witness")?;
        assert_eq!(merged["channels"], stale["channels"]);
        assert!(super::super::identity::is_live_peer(&merged, now_ms()));
        let snapshot = service.snapshot()?;
        for (session, address) in [
            ("session-26", "alice/fixture#a5705540"),
            ("session-324", "alice/fixture#a5706e4d"),
        ] {
            assert_eq!(
                snapshot["listeners"]
                    .as_array()
                    .ok_or("Missing listeners")?
                    .iter()
                    .find(|row| row["session_id"] == session)
                    .ok_or("Missing session")?["display_address"],
                address
            );
        }
    }
    // A registration absent from the Hub cache still participates locally.
    service.local.rpc(
        "kv_delete",
        &json!({"key":id}),
        Some(&super::super::identity::principal("alice")),
    )?;
    service.slot("local")?.directory()?;
    let snapshot = service.snapshot()?;
    let first = snapshot["listeners"]
        .as_array()
        .ok_or("Missing listeners")?
        .iter()
        .find(|row| row["session_id"] == "session-26")
        .ok_or("Missing first session")?;
    assert_eq!(first["display_address"], "alice/fixture#a5705540");
    let activity = service.activity_dto(vec![json!({"hub":"local","listener_id":"missing","from_listener_id":"alice-abcd123456789012","from_user":"alice","from_harness":"fixture","message":"hello"})], &service.address_book());
    assert_eq!(activity[0]["from_display_address"], "alice/fixture#abcd");
    assert!(activity[0]["target_display_address"].is_null());
    Ok(())
}

#[test]
fn late_revocation_blocks_only_the_revoking_hub_until_new_discovery() -> Result<(), String> {
    let (dir, mut service) = TestService::local()?;
    let config = service.config.clone();
    // Exercise late revocation in both destination iteration orders without
    // a network server or sleeps: setup inspection performs the local transition.
    let other = TestEngine(HubEngine::open(&dir.join("other-hub"))?);
    service.replace_slot(HubClient::new(
        "work".into(),
        json!({"url":"local://"}),
        "alice",
        Some(Arc::new(other.clone())),
    ));
    let script = dir.join("fixture.py");
    fs::write(&script,r#"# purpose: drive discovery and late setup-time revocation in a unit sandbox.
# usage: python3 fixture.py with one NDJSON plugin request.
# effects: reads candidate/revocation files and updates only the sandbox state database.
# requires: Python 3, sqlite3, and a pre-created local state.
import json, pathlib, sqlite3, sys, time
root = pathlib.Path(__file__).parent
request = json.loads(sys.stdin.readline())
result = dict(ok=True)
if request['op'] == 'discover_sessions':
    candidates = json.loads((root / 'candidate.json').read_text())
    result['sessions'] = [dict(row, cwd=str(root)) for row in (candidates if isinstance(candidates, list) else [candidates])]
elif request['op'] == 'setup_inspect':
    marker = root / 'revoke.json'
    if marker.exists():
        revoke = json.loads(marker.read_text())
        with sqlite3.connect(root / 'state' / 'state.sqlite') as db:
            db.execute("UPDATE local_listeners SET status='UNLISTENED',updated_at=? WHERE hub=? AND harness='fixture' AND session_id=? AND status='ACTIVE'", (time.time_ns() // 1000000, revoke['hub'], revoke['session_id']))
    result.update(installed=True, configured=True, paths=[])
print(json.dumps(result), flush=True)
"#).map_err(|e|e.to_string())?;
    service
        .plugins
        .plugins
        .push(crate::plugins::PluginDescriptor {
            kind: "agent-harness".into(),
            pid_bound: true,
            ..script_plugin(&dir, &script)
        });
    service.invalidate_setup("fixture");
    settle_setup_inspections(&mut service);
    service.discovery.session_activity = Some(crate::core::session_activity::SessionActivity::new(
        &config,
        &service.plugins,
    ));
    let order: Vec<_> = service.slots.keys().cloned().collect();
    for revoked_hub in order {
        for slot in service.slots.values_mut() {
            slot.config["autoListen"] = json!(false);
        }
        let session = format!("fanout-{revoked_hub}");
        let candidate = json!({"harness":"fixture","session_id":session,"title":"Review","cwd":"","endpoint_pid":std::process::id()});
        fs::write(dir.join("candidate.json"), candidate.to_string()).map_err(|e| e.to_string())?;
        service.listen(&revoked_hub, &json!({"about":"Review"}), &candidate)?;
        service.refresh_available()?;
        if !service
            .discovery
            .session_activity
            .as_ref()
            .is_some_and(|activity| {
                activity
                    .candidates()
                    .any(|row| row["session_id"] == session)
            })
        {
            return Err("Expected a confirmed cached candidate".into());
        }
        fs::write(
            dir.join("revoke.json"),
            json!({"hub":revoked_hub,"session_id":session}).to_string(),
        )
        .map_err(|e| e.to_string())?;
        for slot in service.slots.values_mut() {
            slot.config["autoListen"] = json!(true);
        }
        service.invalidate_setup("fixture");
        settle_setup_inspections(&mut service);
        service.auto_listen()?;
        let rows = service.state.db.query(
            "SELECT hub,status FROM local_listeners WHERE harness='fixture' AND session_id=?",
            &[json!(session)],
        )?;
        assert_eq!(rows.len(), 2, "{rows:?}");
        for row in &rows {
            assert_eq!(
                row["status"],
                if row["hub"] == revoked_hub {
                    "UNLISTENED"
                } else {
                    "ACTIVE"
                },
                "{rows:?}"
            );
        }
        fs::remove_file(dir.join("revoke.json")).map_err(|e| e.to_string())?;
        service.auto_listen()?;
        let active = service.state.db.query("SELECT hub FROM local_listeners WHERE harness='fixture' AND session_id=? AND status='ACTIVE'", &[json!(session)])?;
        assert_eq!(active.len(), 1, "{active:?}");
        assert_ne!(
            active[0]["hub"], revoked_hub,
            "Stale presentation cannot restore the revoked binding"
        );
        service.refresh_available()?;
        if service.state.db.query("SELECT 1 FROM local_listeners WHERE harness='fixture' AND session_id=? AND status='ACTIVE'",&[json!(session)])?.len()!=2 { return Err("New discovery must restore enrollment on both Hubs".into()); }
    }
    Ok(())
}
#[test]
fn sender_addresses_use_readable_metadata_before_directory_arrival() {
    for (hub, expected) in [
        ("local", "alice/fixture#abcd"),
        ("work", "work:alice/fixture#abcd"),
    ] {
        assert_eq!(
            sender_display_address(
                hub,
                "local",
                Some("alice-abcd123456789012"),
                "alice",
                "fixture",
                &[],
                &Value::Null
            )
            .as_deref(),
            Some(expected)
        );
    }
    assert_eq!(
        sender_display_address(
            "local",
            "local",
            None,
            "alice",
            "fixture",
            &[],
            &Value::Null
        ),
        None
    );
    assert_eq!(
        sender_display_address("local", "local", None, "alice", "human", &[], &Value::Null)
            .as_deref(),
        Some("@alice")
    );
}

#[test]
fn legacy_human_sender_addresses_require_an_unambiguous_handle() {
    let display = |hub: &str, user: &str, peers: &[Value], viewer: &Value| {
        sender_display_address(hub, "local", None, user, "human", peers, viewer)
    };
    let human = |owner: &str, principal: &str| {
        json!({"harness":"human","owner_user":owner,"principal_id":principal,
            "listener_id":listener_id(principal, "human", "default")})
    };
    let bob = crate::core::identity::principal("bob");
    let peer = human("Bob", "none#bob");
    let other = human("BOB", "oidc:https://id.example.com|other");
    let aliases = [other.clone(), human("bob", "https://id.example.com#other")];
    let sole = std::slice::from_ref(&peer);
    for (peers, viewer) in [
        (sole, &Value::Null),
        (sole, &bob),
        (&[][..], &bob),
        (&[human("bob", "")][..], &Value::Null),
        (&aliases[..], &Value::Null),
    ] {
        assert_eq!(
            display("local", "bob", peers, viewer).as_deref(),
            Some("@bob")
        );
    }
    assert_eq!(
        display("work", "bob", sole, &bob).as_deref(),
        Some("work:@bob")
    );
    assert_eq!(display("local", "bob", sole, &other), None);
    assert_eq!(display("local", "bob", &[peer, other], &Value::Null), None);
    for user in ["self", "SELF.", "bob smith", "bob/alice", "@bob"] {
        assert_eq!(display("local", user, &[], &Value::Null), None);
    }
}

#[test]
fn endpoint_admission_uses_normalized_urls_users_and_oidc_clients() {
    let base = json!({"authMode":"oidc","issuer":"https://id.example.com","clientId":"one","url":"https://hub.example.com/team","user":"alice"});
    let mut raw = json!({"hubs":{"a":base,"b":{"auth_mode":"oidc","oidcIssuer":"https://id.example.com","client_id":"one","natsUrl":"https://HUB.example.com:443/team/","user":"ALICE"}}});
    let validate = |raw: &Value| host_hub::validate_hub_edit(raw, None, None);
    assert_eq!(
        validate(&raw).unwrap_err(),
        host_hub::duplicate_hub_error("a")
    );
    for (key, value) in [
        ("client_id", json!("two")),
        ("oidcIssuer", json!("https://other.example.com")),
        ("user", json!("bob")),
        ("disabled", json!(true)),
    ] {
        let mut allowed = raw.clone();
        allowed["hubs"]["b"][key] = value;
        validate(&allowed).unwrap();
    }
    raw["hubs"]["b"] = json!({"url":"http://127.0.0.9:4291"});
    raw["hostHub"] = json!({"enabled":true});
    assert_eq!(validate(&raw).unwrap_err(), host_hub::OWN_HUB_ERROR);
    for (bind, own, other) in [
        ("::1", "[::1]", "127.0.0.1"),
        ("127.0.0.1", "127.0.0.1", "[::1]"),
    ] {
        raw["hostHub"]["bind"] = json!(bind);
        raw["hubs"]["b"]["url"] = json!(format!("http://{own}:4291"));
        assert_eq!(validate(&raw).unwrap_err(), host_hub::OWN_HUB_ERROR);
        raw["hubs"]["b"]["url"] = json!(format!("http://{other}:4291"));
        validate(&raw).unwrap();
    }
}

#[test]
fn reload_fences_existing_aliases_and_skips_competing_slots() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-endpoints-{}", random_uuid_v4())));
    let mirror_engine = TestEngine(HubEngine::open(&dir.join("mirror"))?);
    let work_engine = TestEngine(HubEngine::open(&dir.join("work"))?);
    let auth = Arc::new(HubAuth::new("none", None, None, None)?);
    let mirror = mirror_engine.start_server("127.0.0.1", 0, auth.clone())?;
    let work = work_engine.start_server("127.0.0.1", 0, auth)?;
    let config = profile_config(
        &dir,
        json!({"hostHub":{"enabled":true,"port":0,"bind":"127.0.0.1","auth_mode":"none","extension":7},"hubs":{"local":{"url":"local://"},"mirror":{"url":format!("http://{}", mirror.address)},"work":{"url":format!("http://{}", work.address)}}}),
    );
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    let port = service.host.server.as_ref().unwrap().port();
    service.action(&json!({"op":"set_host_hub","port":port}))?;
    assert_eq!(service.raw_config()?["host_hub"]["extension"], 7);
    let remote = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let url = format!("http://{}", remote.local_addr().map_err(|e| e.to_string())?);
    drop(remote);
    for name in ["mirror", "work"] {
        service
            .hub_workers
            .workers
            .remove(&(name.into(), HubWorker::AutoHuman))
            .expect("remote enrollment")
            .join()
            .unwrap();
    }
    let active = service.state.active()?;
    for name in ["mirror", "work"] {
        assert!(active.iter().any(|r| r["hub"] == name));
    }
    let mut raw = service.raw_config()?;
    raw["hubs"]["mirror"]["url"] = json!(format!("http://127.0.0.1:{port}"));
    raw["hubs"]["primary"] = json!({"url":url});
    raw["hubs"]["work"]["url"] = json!(format!("{url}/"));
    fs::write(&config.config_path, raw.to_string()).map_err(|e| e.to_string())?;
    for _ in 0..2 {
        service.reload_slots()?;
        assert!(service.slots.contains_key("primary"));
        for (name, error) in [
            ("mirror", host_hub::OWN_HUB_ERROR.to_owned()),
            ("work", host_hub::duplicate_hub_error("primary")),
        ] {
            assert!(!service.slots.contains_key(name));
            assert_eq!(service.hub_error(name), Some((error.as_str(), false)));
            let id = string(
                active.iter().find(|r| r["hub"] == name).unwrap(),
                "listener_id",
            );
            assert_eq!(
                service.state.listener(name, id)?.unwrap()["status"],
                "FENCED_INACTIVE"
            );
        }
    }
    Ok(())
}

#[test]
fn last_enabled_hub_cannot_be_disabled_or_removed_but_legacy_profiles_remain_editable(
) -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-hub-guard-{}", random_uuid_v4())));
    let config = profile_config(
        &dir,
        json!({"hubs":{"personal":{"url":"local://"},"archive":{"url":"https://archive.example.com","disabled":true}}}),
    );
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    let before = fs::read(&config.config_path).unwrap();
    for action in [
        json!({"op":"setup_toggle_hub","hub":"personal","enabled":false}),
        json!({"op":"hub_action","hub":"personal","action":"disconnect"}),
        json!({"op":"setup_save_hub","edit":true,"original_name":"personal","name":"renamed","enabled":false}),
        json!({"op":"setup_remove_hub","hub":"personal"}),
    ] {
        assert_eq!(
            service.action(&action).unwrap_err(),
            "INVALID_INPUT: At least one Hub must remain enabled",
            "{action}"
        );
        assert_eq!(fs::read(&config.config_path).unwrap(), before);
        assert!(service.slots.contains_key("personal"));
    }
    // Historical files with no enabled Hub are still valid mutation pre-images.
    let mut raw = service.raw_config()?;
    raw["hubs"]["personal"]["enabled"] = json!(false);
    fs::write(&config.config_path, raw.to_string()).map_err(|e| e.to_string())?;
    for enabled in [false, true] {
        let result =
            service.action(&json!({"op":"setup_toggle_hub","hub":"personal","enabled":enabled}))?;
        assert_eq!(result["committed"], true);
        assert_eq!(service.slots.contains_key("personal"), enabled);
    }
    Ok(())
}

#[test]
fn invalid_embedded_duplicate_does_not_replace_live_authority() -> Result<(), String> {
    let (dir, mut service) = TestService::local()?;
    let path = &dir.join("config.json");
    let authority = service.slots["local"].clone();
    let mut raw = service.raw_config()?;
    raw["hubs"]["personal"] = json!({"url":"local://","authMode":"invalid","user":false});
    raw["user"] = json!("bob");
    fs::write(path, raw.to_string()).map_err(|e| e.to_string())?;
    assert!(service
        .reload_slots()
        .unwrap_err()
        .contains("Invalid user for hub personal"));
    assert!(service.normalized_hub_profile(&raw, "local").is_err());
    for action in [
        json!({"op":"setup_toggle_hub","hub":"local","enabled":false}),
        json!({"op":"setup_remove_hub","hub":"personal"}),
        json!({"op":"setup_save_hub","edit":true,"original_name":"personal","url":"local://","user":null,"authMode":"none"}),
    ] {
        assert!(service.action(&action).is_err(), "{action}");
        assert!(Arc::ptr_eq(
            &authority.closed,
            &service.slots["local"].closed
        ));
        assert!(!authority.closed.load(Ordering::Acquire));
        assert_eq!(service.raw_config()?, raw);
    }
    assert!(service
        .mutate_config(|v| {
            v["hubs"].as_object_mut().unwrap().remove("personal");
            Ok(())
        })
        .is_err());
    Ok(())
}

#[test]
fn default_hub_repair_handles_missing_defaults_and_all_disabled_hubs() {
    for (mut config, expected) in [
        (
            json!({"hubs":{"alpha":{"enabled":true},"local":{"enabled":true}}}),
            "local",
        ),
        (
            json!({"defaultHub":"zeta","hubs":{"alpha":{},"local":{},"zeta":{}}}),
            "zeta",
        ),
        (
            json!({"default_hub":"missing","hubs":{"alpha":{"enabled":false},"local":{"disabled":true}}}),
            "local",
        ),
        (
            json!({"defaultHub":"missing","hubs":{"zeta":{"enabled":false},"alpha":{"disabled":true}}}),
            "alpha",
        ),
        (json!({"hubs":{}}), "local"),
    ] {
        repair_default_hub(&mut config);
        assert_eq!(config["default_hub"], expected);
        assert!(config.get("defaultHub").is_none());
    }
}
#[test]
fn saved_profile_validation_precedes_local_hub_collapse() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-saved-hub-{}", random_uuid_v4())));
    let valid = json!({"default_hub":"local","hubs":{"local":{"url":"local://"}}});
    let config = profile_config(&dir, valid.clone());
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    let write = |value: &Value| {
        fs::write(&config.config_path, value.to_string()).map_err(|e| e.to_string())
    };
    for (profile, field) in [
        (
            json!({"url":"local://","redirectPort":"bad"}),
            "redirectPort",
        ),
        (
            json!({"url":"local://","redirectPort":65536}),
            "redirectPort",
        ),
        (json!({"url":false}), "Hub URL"),
        (json!({"url":null}), "Hub URL"),
        (
            json!({"url":"https://hub.example.com","authMode":"oidc","enabled":false}),
            "issuer",
        ),
    ] {
        let mut bad = valid.clone();
        bad["hubs"]["discarded"] = profile;
        write(&valid)?;
        let err = service
            .mutate_config(|v| {
                *v = bad.clone();
                Ok(())
            })
            .unwrap_err();
        assert!(err.contains(field), "{err}");
        assert_eq!(service.raw_config()?, valid);

        write(&bad)?;
        let err = service.reload_slots().unwrap_err();
        assert!(err.contains(field), "{err}");
        let err = service
            .mutate_config(|v| {
                *v = valid.clone();
                Ok(())
            })
            .unwrap_err();
        assert!(err.contains(field), "{err}");
        assert_eq!(service.raw_config()?, bad);
    }
    Ok(())
}

#[test]
fn config_mutation_rejects_non_objects_under_lock() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-config-shape-{}", random_uuid_v4())));
    let result = (|| {
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let config = test_config(&dir);
        let plugins = test_plugins(vec![]);
        let mut service = TestService::open(&config, &plugins)?;
        let result = (|| {
            for raw in ["[]", "42", "true", "\"config\"", "null"] {
                fs::write(&config.config_path, raw).map_err(|e| e.to_string())?;
                assert_eq!(
                    service.mutate_config(|v| {
                        v["user"] = json!("bob");
                        Ok(())
                    }),
                    Err("INVALID_INPUT: Config must be an object".into())
                );
                assert_eq!(
                    fs::read_to_string(&config.config_path).map_err(|e| e.to_string())?,
                    raw
                );
            }
            let before = r#"{"other":7}"#;
            fs::write(&config.config_path, before).map_err(|e| e.to_string())?;
            for candidate in [
                json!({"hubs":[]}),
                json!({"hubs":{"work":[]}}),
                json!({"hubs":{"work":{"authMode":"invalid"}}}),
                json!({"hubs":{"work":{"enabled":false,"user":"alice smith"}}}),
                json!({"default_hub":"missing"}),
                json!({"defaultHub":"missing"}),
                json!({"defaultHub":"local","default_hub":"missing"}),
                json!({"default_hub":"local","defaultHub":"missing"}),
                json!({"default_hub":42}),
                json!({"defaultHub":null}),
                json!({"user":"alice smith"}),
                json!({"user":42}),
            ] {
                let error = service
                    .mutate_config(|v| {
                        *v = candidate;
                        Ok(())
                    })
                    .unwrap_err();
                assert!(error.starts_with("INVALID_INPUT:"), "{error}");
                assert_eq!(
                    fs::read_to_string(&config.config_path).map_err(|e| e.to_string())?,
                    before
                );
            }
            service.mutate_config(|v| {
                v["user"] = json!("bob");
                Ok(())
            })?;
            assert_eq!(service.raw_config()?, json!({"other":7,"user":"bob"}));
            for key in ["defaultHub", "default_hub"] {
                let mut candidate = json!({"hubs":{"work":{"url":"local://","authMode":"none"}}});
                candidate[key] = json!("work");
                service.mutate_config(|v| {
                    *v = candidate.clone();
                    Ok(())
                })?;
                assert_eq!(
                    service.raw_config()?,
                    json!({"default_hub":"work","hubs":{"work":{"url":"local://","authMode":"none"}}})
                );
            }
            for (requested, url, expected) in [
                ("Acme Cloud", "https://hub.example.com", "Acme-Cloud"),
                (
                    "Work Internal",
                    "https://internal.example.com",
                    "Work-Internal",
                ),
                ("", "https://node.example.com", "node"),
                ("", "https://node.other.example.com", "node-2"),
                ("", "https://local.example.com", "local-2"),
                ("", "https://cito.internal.acme.example", "acme"),
                ("", "https://www.login.id.example.com", "example"),
                ("", "https://id.sso.example", "sso"),
                ("", "https://auth.test.local", "auth"),
                ("", "https://login.node.ts.net", "login"),
                ("", "http://192.0.2.8:4291", "remote"),
                ("", "http://[::1]:4291", "remote-2"),
                ("", "http://192.168.1.2:4291", "lan"),
                ("", "http://10.1.2.3:4291", "lan-2"),
                ("", "http://172.16.0.2:4291", "lan-3"),
                ("", "http://100.64.0.2:4291", "tailscale"),
                ("", "http://10.1..:4291", "10"),
                ("", "http://10.1.2.3..:4291", "10-2"),
                ("", "http://127.1", "remote-3"),
                ("", "http://10.1", "lan-4"),
                // The WHATWG parser treats the final dot as equivalent on IPv4.
                ("", "http://10.1.", "lan-4"),
            ] {
                service.action(
                    &json!({"op":"setup_save_hub","name":requested,"name_explicit":!requested.is_empty(),"url":url,"enabled":false,"authMode":"none"}),
                )?;
                assert_eq!(service.raw_config()?["hubs"][expected]["url"], url);
            }
            service.mutate_config(|v| {
                v["host_hub"] = json!({"bind":"::1","enabled":false});
                Ok(())
            })?;
            let settings = service.settings();
            assert_eq!(settings["host_hub"]["endpoint_url"], "http://[::1]:4291");
            assert_eq!(settings["host_hub"]["lan_url"], "http://[::1]:4291");
            assert!(settings["host_hub"]["lan_invite_command"]
                .as_str()
                .unwrap()
                .contains("--url http://[::1]:4291"));
            service.action(
                &json!({"op":"setup_save_hub","name":"user","name_explicit":true,"url":"https://user.example.com","enabled":false}),
            )?;
            assert!(service.action(&json!({"op":"setup_save_hub","edit":true,"original_name":"user","name":"user","url":"http://"})).is_err());
            let user_error = service
                .hub_error("user")
                .map(|(error, transient)| (error.to_owned(), transient))
                .unwrap();
            for requested in ["!!!", "local", "Local", "LOCAL", "acme-cloud"] {
                let before = fs::read(&config.config_path).map_err(|e| e.to_string())?;
                assert!(service.action(&json!({"op":"setup_save_hub","name":requested,"name_explicit":true,"url":"https://different.example.com","enabled":false,"authMode":"none"})).is_err());
                assert_eq!(
                    fs::read(&config.config_path).map_err(|e| e.to_string())?,
                    before
                );
            }
            assert_eq!(
                service.hub_error("user").unwrap(),
                (user_error.0.as_str(), user_error.1)
            );
            assert!(service.action(&json!({"op":"setup_save_hub","edit":true,"original_name":"work","name":"work","url":"http://"})).is_err());
            let work_error = service
                .hub_error("work")
                .map(|(error, transient)| (error.to_owned(), transient))
                .unwrap();
            for (op, requested, canonical, url) in [
                (
                    "setup_save_hub",
                    Some("Acme Cloud"),
                    "Acme-Cloud",
                    "https://hub.example.com",
                ),
                (
                    "setup_save_hub",
                    None,
                    "node-2",
                    "https://node.other.example.com",
                ),
            ] {
                assert!(service.action(&json!({"op":op,"edit":true,"original_name":canonical,"name":canonical,"url":"http://"})).is_err());
                let failed = service.settings_for_hub(canonical);
                let disabled = failed["hubs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|hub| hub["name"] == canonical)
                    .unwrap();
                assert_eq!(disabled["status"], "disabled");
                assert!(disabled["error"].is_null());
                assert!(service.hub_error(canonical).is_some());
                let mut retry = json!({"op":op,"url":url,"enabled":false,"authMode":"none"});
                if let Some(requested) = requested {
                    retry["name"] = json!(requested);
                    retry["name_explicit"] = json!(true);
                }
                assert_eq!(
                    service.action(&retry)?,
                    json!({"ok":true,"committed":true,"redirect_port":null})
                );
                let recovered = service.settings_for_hub(canonical);
                assert!(recovered["hubs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|hub| hub["name"] == canonical)
                    .unwrap()["error"]
                    .is_null());
                assert!(service.hub_error(canonical).is_none());
                assert_eq!(
                    service.hub_error("work").unwrap(),
                    (work_error.0.as_str(), work_error.1)
                );
            }
            service.action(&json!({"op":"setup_save_hub","edit":true,"original_name":"Acme-Cloud","name":"Acme Cloud","url":"https://updated.example.com","enabled":false,"authMode":"none"}))?;
            assert_eq!(
                service.raw_config()?["hubs"]["Acme-Cloud"]["url"],
                "https://updated.example.com"
            );
            Ok(())
        })();
        service.shutdown();
        result
    })();
    result
}
#[test]
fn ui_acknowledgements_preserve_other_hubs_with_colliding_signal_ids() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-ack-scope-{}", random_uuid_v4())));
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let config = test_config(&dir);
    fs::write(
        &config.config_path,
        json!({"hubs":{"local":{"url":"local://","enabled":false},"work":{"url":"https://work.example.com","enabled":false}}})
            .to_string(),
    )
    .map_err(|e| e.to_string())?;
    let plugins = test_plugins(vec![]);
    let mut service = TestService::open(&config, &plugins)?;
    assert!(service.slots.is_empty());
    let result = (|| {
        for (hub, url) in [("local", "local://"), ("work", "https://work.example.com")] {
            service.state.db.execute("INSERT INTO local_listeners(hub,listener_id,principal_id,hub_url,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status) VALUES(?,'node','none#alice',?,'alice','host','host','human','s','','Target','','self','ACTIVE')", &[json!(hub),json!(url)])?;
            service.state.db.execute("INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,hub_url,principal_id) VALUES(?,'shared','node',1,1,'alice','host','','message','now',?,'RECEIVED',?,'none#alice')", &[json!(hub),json!(now_ms()+60_000),json!(url)])?;
        }
        let all = service.action(&json!({"op":"query_directory","mode":"activity","hub":""}))?;
        assert_eq!(all["hub"], "");
        assert_eq!(all["activity_total"], 2);
        let work = service.action(
            &json!({"op":"query_directory","mode":"activity","hub":"work","query":"hub:work"}),
        )?;
        assert_eq!(work["hub"], "work");
        assert_eq!(work["activity_total"], 1);
        assert_eq!(work["activity_unread_count"], 1);
        assert_eq!(work["unread_count"], 2);
        let passive = service.snapshot()?;
        assert_eq!(passive["activity_hub"], "work");
        assert_eq!(passive["activity_total"], 1);
        assert_eq!(passive["unread_count"], 2);
        assert_eq!(passive["activity_snapshot"], work["activity_snapshot"]);
        assert_eq!(
            passive["activity_bulk"],
            json!({"version":1,"mark_read_snapshot":null,"clear_history_snapshot":null,"skipped_unread_count":1}),
            "Retained history for disabled Hubs is not a protected action"
        );
        assert!(service
            .action(&json!({"op":"ack_signals","signal_ids":["shared"]}))
            .is_err());
        let row = all["activity"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["hub"] == "local")
            .unwrap();
        assert!(row["row_generation"].is_string());
        service.action(&json!({"op":"ack_signals","hub":"local","signal_id":"shared","expected_row_generation":row["row_generation"]}))?;
        let after = service.action(&json!({"op":"query_directory","mode":"activity","hub":""}))?;
        assert_eq!(after["activity_total"], 2);
        assert_eq!(after["unread_count"], 1);
        let state = service.state.clone();
        let unread = || {
            state.db.query(
                "SELECT hub FROM local_signals WHERE acknowledged_at_ms IS NULL",
                &[],
            )
        };
        assert_eq!(unread()?, vec![json!({"hub":"work"})]);
        service.action(&json!({"op":"query_directory","mode":"activity","filter":"me"}))?;
        service.action(&json!({"op":"ack_signals","signal_ids":["work:shared"],"filter":"me","query":"not present"}))?;
        let queued = state.db.query(
            "SELECT channel_id FROM pending_hub_acks WHERE hub='work' AND signal_id='shared'",
            &[],
        )?;
        assert_eq!(
            queued[0]["channel_id"],
            format!("{}:human", service.host_id)
        );
        assert!(unread()?.is_empty());
        Ok(())
    })();
    result
}

fn activity_pair() -> Result<(TestDirectory, TestService), String> {
    let (dir, service) = TestService::local()?;
    seed_activity_pair(&service.state)?;
    Ok((dir, service))
}

fn seed_activity_pair(state: &LocalState) -> Result<(), String> {
    state.db.execute("INSERT INTO local_listeners(hub,listener_id,principal_id,hub_url,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status) VALUES('local','node','none#alice','local://','alice','host','host','human','s','','Target','','self','ACTIVE')", &[])?;
    for (id, message) in [("matching", "review ready"), ("unmatched", "build passed")] {
        state.db.execute("INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,hub_url,principal_id) VALUES('local',?,'node',2,1,'alice','host','',?,'now',?,'RECEIVED','local://','none#alice')", &[json!(id),json!(message),json!(now_ms()+60_000)])?;
    }
    Ok(())
}

#[test]
fn passive_revision_reuses_activity_head_until_scoped_state_changes() -> Result<(), String> {
    let mut fixture = event_tests::Fixture::new()?;
    let service = &mut fixture.service;
    let state = service.state.clone();
    seed_activity_pair(&state)?;
    service.refresh_available()?;
    // Initial Hub reconciliation may write local state. Finish it before taking
    // the baseline so the next poll isolates a discovery-only change.
    service.poll()?;
    let deadline = Instant::now() + Duration::from_secs(3);
    while service
        .hub_workers
        .workers
        .values()
        .any(|worker| !worker.is_finished())
    {
        assert!(
            Instant::now() < deadline,
            "Initial Hub reconciliation did not finish"
        );
        thread::sleep(Duration::from_millis(2));
    }
    let mailbox = Arc::new(UiMailbox::default());
    service.set_ui(mailbox.clone());
    assert_eq!(
        take_state_frame(&mailbox)["available"][0]["session_id"],
        "initial"
    );
    let action = json!({"op":"query_directory","mode":"activity","hub":"local","query":"review"});
    service.action(&action)?;
    let first = mailbox
        .pending
        .lock()
        .unwrap()
        .drain(..)
        .map(|(_, bytes)| serde_json::from_slice::<Value>(&bytes).unwrap())
        .rfind(|frame| frame["op"] == "directory")
        .expect("Missing Activity Directory frame");
    assert_eq!(first["activity_total"], 1);
    assert_eq!(first["unread_count"], 2);
    let head = || state.query_activity_page("all", "local", "review", None);
    let before = head()?;
    let initial_revision = service.ui_revision(None)?;
    let root = service.config.config_path.parent().unwrap();
    fs::write(root.join("session"), "new-session").map_err(|error| error.to_string())?;
    state.invalidate_discovery("agent")?;
    let deadline = Instant::now() + Duration::from_secs(3);
    let polled_revision = loop {
        let activity = service.discovery.session_activity.as_ref().unwrap();
        let observed = activity.completion_revision();
        service.poll()?;
        let revision = service.ui_revision(None)?;
        if revision["activity_revision"] != initial_revision["activity_revision"] {
            break revision;
        }
        assert!(
            Instant::now() < deadline,
            "Passive discovery did not change"
        );
        service
            .discovery
            .session_activity
            .as_ref()
            .unwrap()
            .wait_for_completion(observed, deadline);
    };
    for field in ["db_changes", "db_data_version", "profiles"] {
        assert_eq!(polled_revision[field], initial_revision[field], "{field}");
    }
    let passive = take_state_frame(&mailbox);
    assert_eq!(passive["available"][0]["session_id"], "new-session");
    for field in [
        "activity",
        "activity_snapshot",
        "activity_bulk",
        "activity_total",
        "activity_unread_count",
        "unread_count",
    ] {
        assert_eq!(passive[field], first[field], "{field}");
    }
    assert!(Arc::ptr_eq(&before, &head()?));

    // A different SQLite connection can commit without changing total_changes().
    let other = LocalState::open(&service.config.state_dir)?;
    other.db.execute(
        "UPDATE local_signals SET acknowledged_at_ms=42 WHERE signal_id='matching'",
        &[],
    )?;
    service.push_ui();
    let changed = take_state_frame(&mailbox);
    assert_eq!(changed["activity"][0]["unread"], false);
    assert_eq!(changed["activity_total"], 1);
    assert_eq!(changed["activity_unread_count"], 0);
    assert_eq!(changed["unread_count"], 1);
    assert!(!Arc::ptr_eq(&before, &head()?));
    let stale = state.query_activity_page("all", "local", "review", Some((1, &before.snapshot)));
    assert!(matches!(stale, Err(error) if error.starts_with("STALE_GENERATION:")));
    Ok(())
}

#[test]
fn activity_sender_principal_requires_authoritative_identity() -> Result<(), String> {
    let (_dir, service) = activity_pair()?;
    let row = service
        .state
        .query_activity("all", "", "review ready")?
        .rows
        .remove(0);
    assert_eq!(row["principal_id"], "none#alice"); // Recipient, not sender.
    assert_eq!(service.snapshot()?["has_sent_signal"], false);
    let peers = HashMap::from([(
        "local",
        vec![
            json!({"listener_id":"c_abcdefghijkl","public_id":"alice-abcdefghijkl",
                "principal_id":"none#alice","owner_user":"alice","display_address":"@alice"}),
            json!({"listener_id":"c_bcdefghijklm","public_id":"bob-bcdefghijklm",
                "principal_id":"none#bob","owner_user":"bob"}),
        ],
    )]);
    for (source, authoritative, expected) in [
        ("c_abcdefghijkl", Value::Null, json!(true)),
        ("local:bob-bcdefghijklm", Value::Null, json!(false)),
        ("c_abcdefghijkl", json!("none#bob"), json!(false)),
        ("work:c_abcdefghijkl", Value::Null, Value::Null),
        ("@alice", Value::Null, Value::Null),
        ("", Value::Null, Value::Null),
    ] {
        let mut row = row.clone();
        row["from_listener_id"] = json!(source);
        row["from_principal_id"] = authoritative;
        let projected = service.activity_dto(vec![row], &peers);
        assert_eq!(
            projected[0].get("from_is_self_principal"),
            Some(&expected),
            "{source}"
        );
    }
    Ok(())
}

#[test]
fn protected_mark_read_projects_only_eligible_unread_across_hubs() -> Result<(), String> {
    let (_dir, mut service) = activity_pair()?;
    service.action(&json!({"op":"setup_save_hub","name":"work","name_explicit":true,"url":"https://work.example.com","enabled":false}))?;
    service.state.db.execute("INSERT INTO local_listeners(hub,listener_id,principal_id,hub_url,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status)
        SELECT 'work',listener_id,principal_id,'https://work.example.com',owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status FROM local_listeners WHERE hub='local' AND listener_id='node';
        INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,hub_url,principal_id,acknowledged_at_ms)
        SELECT 'work',signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,'https://work.example.com',principal_id,CASE WHEN signal_id='matching' THEN 100 END FROM local_signals WHERE hub='local' AND listener_id='node'", &[])?;
    let query = json!({"op":"query_directory","mode":"activity","hub":"","filter":"all"});
    let all = service.action(&query)?;
    let bulk = &all["activity_bulk"];
    assert_eq!(all["activity_total"], 4);
    assert_eq!(all["activity_unread_count"], 3);
    assert_eq!(bulk["mark_read_count"], 2);
    assert_eq!(
        bulk["mark_read_accounts"],
        json!([{"hub":"local","user":"alice","principal_id":"none#alice"}])
    );
    assert!(bulk.get("clear_history_accounts").is_none());
    assert_eq!(bulk["skipped_unread_count"], 1);
    assert!(bulk["clear_history_snapshot"].is_null());
    assert!(service.action(&json!({"op":"clear_activity_history_protected","hub":"","filter":"all","query":"","activity_snapshot":bulk["mark_read_snapshot"]})).is_err());
    service.action(&json!({"op":"mark_activity_read","hub":"","filter":"all","query":"","activity_snapshot":bulk["mark_read_snapshot"]}))?;
    let settled = service.action(&query)?;
    assert_eq!(settled["activity_total"], 4);
    assert_eq!(settled["activity_unread_count"], 1);
    assert_eq!(settled["unread_count"], 1);
    assert_eq!(
        settled["activity_bulk"],
        json!({"version":1,"mark_read_snapshot":null,"clear_history_snapshot":null,"skipped_unread_count":1})
    );
    assert_eq!(
        service.state.db.query(
            "SELECT hub,signal_id FROM local_signals WHERE acknowledged_at_ms IS NULL",
            &[]
        )?,
        [json!({"hub":"work","signal_id":"unmatched"})]
    );
    Ok(())
}

#[test]
fn disabled_exact_ack_fences_a_replacement_account() -> Result<(), String> {
    let (_dir, mut service) = activity_pair()?;
    let mut config = json!({"user":"alice","hubs":{"local":{"url":"local://","enabled":false}}});
    fs::write(&service.config.config_path, config.to_string()).map_err(|e| e.to_string())?;
    service.reload_current()?;
    let query = json!({"op":"query_directory","mode":"activity","hub":"local","filter":"unread"});
    let page = service.action(&query)?;
    let row = &page["activity"][0];
    assert!(row["row_generation"].is_string(), "{page}");
    let ack = json!({"op":"ack_signals","hub":"local","signal_id":row["signal_id"],"expected_row_generation":row["row_generation"]});
    config["user"] = json!("bob");
    fs::write(&service.config.config_path, config.to_string()).map_err(|e| e.to_string())?;
    service.reload_current()?;
    assert!(service
        .action(&ack)
        .unwrap_err()
        .starts_with("STALE_GENERATION:"));
    let replaced = service.action(&query)?;
    assert_eq!(replaced["activity_unread_count"], 0);
    assert_eq!(replaced["unread_count"], 0);
    assert_eq!(replaced["activity"], json!([]));
    let mut continuation = query.clone();
    continuation["activity_offset"] = json!(1);
    continuation["activity_snapshot"] = page["activity_snapshot"].clone();
    assert!(service
        .action(&continuation)
        .unwrap_err()
        .starts_with("STALE_GENERATION:"));
    let read = json!({"op":"read_activity_message","hub":"local","signal_id":row["signal_id"]});
    assert!(service
        .action(&read)
        .unwrap_err()
        .starts_with("LISTENER_NOT_FOUND:"));
    config["hubs"]["local"]["enabled"] = json!(true);
    fs::write(&service.config.config_path, config.to_string()).map_err(|e| e.to_string())?;
    service.reload_current()?;
    assert_eq!(service.slot("local")?.identity["owner_user"], "bob");
    assert!(service
        .action(&ack)
        .unwrap_err()
        .starts_with("STALE_GENERATION:"));
    assert!(service
        .state
        .db
        .query("SELECT 1 FROM pending_hub_acks", &[])?
        .is_empty());
    assert_eq!(
        service.state.db.query(
            "SELECT COUNT(*) AS n FROM local_signals WHERE acknowledged_at_ms IS NULL",
            &[]
        )?[0]["n"],
        2
    );
    Ok(())
}

#[test]
fn activity_authority_requires_an_established_oidc_principal() -> Result<(), String> {
    let (_dir, mut service) = activity_pair()?;
    let endpoint = "https://work.example.com";
    service.state.db.execute(
        "UPDATE local_listeners SET hub='work',hub_url=? WHERE listener_id='node';",
        &[json!(endpoint)],
    )?;
    service.state.db.execute(
        "UPDATE local_signals SET hub='work',hub_url=? WHERE listener_id='node';",
        &[json!(endpoint)],
    )?;
    for (oidc, principal, signed_in, visible, eligible) in [
        (false, "none#alice", true, 2, 0),
        (true, "", true, 2, 0),
        (true, "none#bob", false, 0, 0),
        (true, "none#alice", false, 2, 0),
        (true, "none#alice", true, 2, 2),
    ] {
        let mut slot = HubClient::new(
            "work".into(),
            json!({"url":endpoint,"authMode":"oidc"}),
            "alice",
            None,
        );
        slot.identity["oidc"] = json!(oidc);
        slot.identity["principal_id"] = json!(principal);
        assert_eq!(
            DaemonService::established(&slot),
            oidc && !principal.is_empty()
        );
        if signed_in {
            slot.set_credentials(Some("sample-token".into()), u64::MAX);
        }
        service.replace_slot(slot);
        for filter in ["me", "unread", "all"] {
            let page = service.state.query_activity(filter, "", "")?;
            assert_eq!(
                (page.total, page.unread, page.eligible_unread),
                (visible, visible, eligible)
            );
            assert_eq!(page.mark_read_snapshot.is_some(), eligible > 0);
            assert_eq!(page.clear_history_snapshot.is_some(), eligible > 0);
            assert!(page
                .rows
                .iter()
                .all(|row| row["row_generation"].is_string()));
        }
        assert_eq!(service.state.activity_counts()?, (visible, visible));
    }
    Ok(())
}

#[test]
fn activity_local_read_survives_oidc_disconnect_but_not_disabled_repoint() -> Result<(), String> {
    let (_dir, mut service) = activity_pair()?;
    let endpoint = "http://127.0.0.1:1";
    service.state.db.execute("UPDATE local_listeners SET hub='work',hub_url='http://127.0.0.1:1',principal_id='http://127.0.0.1:1#alice' WHERE listener_id='node'; UPDATE local_signals SET hub='work',hub_url='http://127.0.0.1:1',principal_id='http://127.0.0.1:1#alice',state='STORED_PASSIVE',held_reason='fenced_before_dispatch',expires_at_ms=1 WHERE listener_id='node'", &[])?;
    service.mutate_config(|raw| {
        raw["hubs"]["work"] =
            json!({"url":endpoint,"authMode":"oidc","issuer":endpoint,"clientId":"client"});
        Ok(())
    })?;
    service.reload_current()?;
    assert!(!DaemonService::established(service.slot("work")?));
    let query = json!({"op":"query_directory","mode":"activity","hub":"work","filter":"all"});
    let page = service.action(&query)?;
    assert_eq!(page["activity_total"], 2);
    assert_eq!(page["unread_count"], 2);
    assert_eq!(page["activity_bulk"]["skipped_unread_count"], 2);
    assert!(page["activity_bulk"]["mark_read_snapshot"].is_null());
    let row = &page["activity"][0];
    assert!(row["row_generation"].is_string(), "{page}");
    service.action(&json!({"op":"ack_signals","hub":"work","signal_id":row["signal_id"],"expected_row_generation":row["row_generation"]}))?;
    let updated = service.action(&query)?;
    assert_eq!(updated["activity_total"], 2);
    assert_eq!(updated["activity_unread_count"], 1);
    assert_eq!(updated["unread_count"], 1);
    assert_eq!(
        service.state.db.query(
            "SELECT signal_id FROM pending_hub_acks WHERE hub='work'",
            &[]
        )?,
        [json!({"signal_id":row["signal_id"]})]
    );

    service.mutate_config(|raw| {
        raw["hubs"]["work"]["enabled"] = json!(false);
        Ok(())
    })?;
    service.reload_current()?;
    let retained = service.action(&query)?;
    assert_eq!(retained["unread_count"], 1);
    let unread = retained["activity"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["unread"] == true)
        .unwrap();
    assert!(unread["row_generation"].is_string());
    service.mutate_config(|raw| {
        raw["hubs"]["work"]["url"] = json!("http://127.0.0.1:2");
        Ok(())
    })?;
    service.reload_current()?;
    let replaced = service.action(&query)?;
    assert_eq!(replaced["activity_total"], 0);
    assert_eq!(replaced["unread_count"], 0);
    let continued = json!({"op":"query_directory","mode":"activity","hub":"work","activity_offset":1,"activity_snapshot":retained["activity_snapshot"]});
    assert!(service
        .action(&continued)
        .unwrap_err()
        .starts_with("STALE_GENERATION:"));
    assert!(service.action(&json!({"op":"ack_signals","hub":"work","signal_id":unread["signal_id"],"expected_row_generation":unread["row_generation"]})).unwrap_err().starts_with("STALE_GENERATION:"));
    Ok(())
}

#[test]
fn directory_literal_all_plugin_does_not_collide_with_legacy_unfiltered_harness(
) -> Result<(), String> {
    let (dir, mut service) = TestService::local()?;
    service
        .plugins
        .plugins
        .push(crate::plugins::PluginDescriptor {
            id: "all".into(),
            ..script_plugin(&dir, &dir.join("unused.py"))
        });
    service.listen(
        "local",
        &json!({"about":"Review"}),
        &json!({"harness":"all","session_id":"review"}),
    )?;
    for (mode, id, expected) in [
        (None, "all", vec!["all", "human"]),
        (None, "human", vec!["human"]),
        (Some("all"), "human", vec!["all", "human"]),
        (Some("plugin"), "all", vec!["all"]),
        (Some("human"), "all", vec!["human"]),
    ] {
        let mut action = json!({"op":"query_directory","hub":"local","harness":id});
        if let Some(mode) = mode {
            action["harness_mode"] = json!(mode);
        }
        let frame = service.action(&action)?;
        assert_eq!(frame["harness"], id);
        assert_eq!(frame.get("harness_mode"), action.get("harness_mode"));
        let mut harnesses: Vec<_> = frame["peers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| string(row, "harness"))
            .collect();
        harnesses.sort_unstable();
        assert_eq!(harnesses, expected, "{frame}");
    }
    assert!(service
        .action(&json!({"op":"query_directory","harness_mode":"plugin","harness":""}))
        .unwrap_err()
        .starts_with("INVALID_INPUT:"));
    Ok(())
}

#[test]
fn activity_response_counts_and_protects_matches_outside_the_visible_window() -> Result<(), String>
{
    for (op, token, clears) in [
        ("mark_activity_read", "mark_read_snapshot", false),
        (
            "clear_activity_history_protected",
            "clear_history_snapshot",
            true,
        ),
    ] {
        let (_dir, mut service) = activity_pair()?;
        let state = service.state.clone();
        state.db.execute("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<82) INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,hub_url,principal_id) SELECT 'local','review-'||i,'node',i+10,1,'alice','host','','review pending','now',?,'RECEIVED','local://','none#alice' FROM n", &[json!(now_ms()+60_000)])?;
        let frame =
            service.action(&json!({"op":"open_directory","mode":"activity","query":"review"}))?;
        assert_eq!(frame["activity"].as_array().unwrap().len(), 80);
        assert_eq!(frame["activity_total"], 83);
        assert_eq!(frame["activity_unread_count"], 83);
        assert_eq!(frame["activity_next_offset"], 80);
        let continuation = json!({"op":"query_directory","mode":"activity","query":"review","activity_offset":frame["activity_next_offset"],"activity_snapshot":frame["activity_snapshot"]});
        let tail = service.action(&continuation)?;
        assert_eq!(tail["activity"].as_array().unwrap().len(), 3);
        assert_eq!(tail["activity_bulk"], frame["activity_bulk"]);
        assert_eq!(
            tail["activity_bulk"]["clear_history_accounts"],
            json!([{"hub":"local","user":"alice","principal_id":"none#alice"}])
        );
        assert!(tail["activity_next_offset"].is_null());
        let ids: Vec<_> = [&frame, &tail]
            .into_iter()
            .flat_map(|p| p["activity"].as_array().unwrap())
            .map(|r| string(r, "signal_id"))
            .collect();
        assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(frame["warnings"], json!([]));
        assert_eq!(frame["activity_bulk"]["version"], 1);
        let action = json!({"op":op,"hub":frame["activity_hub"],"filter":frame["activity_filter"],"query":frame["activity_query"],"activity_snapshot":frame["activity_bulk"][token]});
        for (key, value) in [
            ("query", json!("build")),
            ("activity_snapshot", frame["activity_snapshot"].clone()),
        ] {
            let mut stale = action.clone();
            stale[key] = value;
            assert!(service
                .action(&stale)
                .unwrap_err()
                .starts_with("STALE_GENERATION:"));
        }
        state.db.execute("INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,hub_url,principal_id) VALUES('local','backdated','node',900,1,'alice','host','','review late','1999-01-01T00:00:00Z',?,'RECEIVED','local://','none#alice')", &[json!(now_ms()+60_000)])?;
        assert_eq!(service.action(&continuation)?["activity"], tail["activity"]);
        assert_eq!(service.action(&action)?["committed"], true);
        if clears {
            assert!(service
                .action(&continuation)
                .unwrap_err()
                .starts_with("STALE_GENERATION:"));
        }
        assert_eq!(state.db.query("SELECT COUNT(*) AS n,SUM(activity_hidden) AS hidden FROM local_signals WHERE acknowledged_at_ms IS NOT NULL", &[])?, [json!({"n":83,"hidden":if clears {83} else {0}})]);
        assert_eq!(state.db.query("SELECT signal_id FROM local_signals WHERE acknowledged_at_ms IS NULL AND activity_hidden=0 ORDER BY signal_id", &[])?, [json!({"signal_id":"backdated"}), json!({"signal_id":"unmatched"})]);
        assert!(service
            .action(&action)
            .unwrap_err()
            .starts_with("STALE_GENERATION:"));
        // A legacy caller can still perform its original bulk operation. It
        // does not send a protected token or need to recognize the new fields.
        let page = state.query_activity("all", "", "review")?;
        if clears {
            service.action(&json!({"op":"clear_activity_history","bulk":true,"query":"review","activity_snapshot":page.snapshot}))?;
        } else {
            service.action(&json!({"op":"ack_signals","ack_all":true,"query":"review"}))?;
        }
        assert_eq!(
            state.db.query(
                "SELECT COUNT(*) AS n FROM local_signals WHERE acknowledged_at_ms IS NULL",
                &[]
            )?,
            [json!({"n":1})]
        );
    }
    Ok(())
}

#[test]
fn unfiltered_activity_continuation_keeps_the_global_badge_live() -> Result<(), String> {
    let (_dir, mut service) = activity_pair()?;
    let state = service.state.clone();
    state.db.execute("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<80) INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,hub_url,principal_id) SELECT 'local','signal-'||i,'node',i+10,1,'alice','host','','message','now',1,'STORED_PASSIVE','local://','none#alice' FROM n", &[])?;
    let query = json!({"op":"query_directory","mode":"activity","filter":"all","hub":""});
    let head = service.action(&query)?;
    assert_eq!(head["activity_offset"], 0);
    assert_eq!(head["activity_next_offset"], 80);
    let mut continuation = query.clone();
    continuation["activity_offset"] = head["activity_next_offset"].clone();
    continuation["activity_snapshot"] = head["activity_snapshot"].clone();
    let before = service.action(&continuation)?;
    assert_eq!(before["activity"].as_array().unwrap().len(), 2);
    assert_eq!(before["activity_unread_count"], 82);
    let row = &head["activity"][0];
    service.action(&json!({"op":"ack_signals","hub":row["hub"],"signal_id":row["signal_id"],"seq":row["seq"],"expected_row_generation":row["row_generation"]}))?;
    assert!(service
        .action(&continuation)
        .unwrap_err()
        .starts_with("STALE_GENERATION:"));
    let renewed = service.action(&query)?;
    assert_ne!(renewed["activity_snapshot"], head["activity_snapshot"]);
    assert_eq!(renewed["activity_total"], 82);
    assert_eq!(renewed["activity_unread_count"], 81);
    assert_eq!(renewed["unread_count"], 81);
    continuation["activity_snapshot"] = renewed["activity_snapshot"].clone();
    let before = service.action(&continuation)?;
    assert_eq!(before["activity_unread_count"], 81);
    state.db.execute("INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,hub_url,principal_id) VALUES('local','backdated','node',900,1,'alice','host','','new arrival','1999-01-01T00:00:00Z',1,'STORED_PASSIVE','local://','none#alice')", &[])?;
    let current = service.action(&query)?;
    assert_eq!(current["activity_total"], 83);
    assert_eq!(current["activity_unread_count"], 82);
    assert_eq!(current["unread_count"], 82);
    let after = service.action(&continuation)?;
    assert_eq!(after["unread_count"], current["unread_count"]);
    for key in [
        "activity",
        "activity_total",
        "activity_unread_count",
        "activity_snapshot",
        "activity_bulk",
    ] {
        assert_eq!(after[key], before[key], "{key}");
    }
    Ok(())
}

#[test]
fn activity_reply_projection_excludes_self_and_missing_return_addresses() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let human = super::super::registration::local_node(
        &service.state,
        service.slot("local")?,
        "human",
        "default",
    )?
    .ok_or("Missing Human")?;
    for (id, sender, user) in [
        (
            "same-node",
            human["public_id"].clone(),
            human["owner_user"].clone(),
        ),
        (
            "same-user-fallback",
            Value::Null,
            human["owner_user"].clone(),
        ),
        (
            "same-user-alias",
            json!("@self"),
            human["owner_user"].clone(),
        ),
        ("missing-address", Value::Null, json!("")),
        (
            "different-human",
            json!("bob-0123456789abcdef"),
            json!("bob"),
        ),
        (
            "different-human-qualified",
            json!("local:bob-0123456789abcdef"),
            json!("bob"),
        ),
        (
            "foreign-prefix",
            json!("other:bob-0123456789abcdef"),
            json!("bob"),
        ),
        ("unbound-null", Value::Null, json!("bob")),
        ("unbound-empty", json!(""), json!("bob")),
        ("unbound-handle", json!("@bob"), json!("bob")),
    ] {
        service.state.db.execute("INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_harness,from_listener_id,from_title,message,created_at,expires_at_ms,state,hub_url,principal_id) VALUES('local',?,?,1,1,?,'host','human',?,'','message','now',?,'RECEIVED',?,?)", &[json!(id),human["listener_id"].clone(),user,sender,json!(now_ms()+60_000),human["hub_url"].clone(),human["principal_id"].clone()])?;
    }
    // Use a fresh slot without a background worker so pre-sync is deterministic.
    let slot = HubClient::new(
        "local".into(),
        service.slot("local")?.config.clone(),
        string(&human, "owner_user"),
        Some(service.local.clone()),
    );
    service.replace_slot(slot.clone());
    let query = json!({"op":"query_directory","mode":"activity","filter":"me"});
    let frame = service.action(&query)?;
    let rows = frame["activity"].as_array().unwrap();
    assert_eq!(rows.len(), 10, "{frame}");
    for row in rows {
        let bound = matches!(
            row["signal_id"].as_str(),
            Some("different-human" | "different-human-qualified")
        );
        assert_eq!(row["can_reply"], bound, "{row}");
        if bound {
            assert_eq!(row["from_scoped_id"], "bob-0123456789abcdef", "{row}");
        }
    }
    // Once the full directory is observed, the same unknown sender is unavailable.
    slot.directory()?;
    let observed = service.action(&query)?;
    let rows = observed["activity"].as_array().unwrap();
    assert_eq!(rows.len(), 10, "{observed}");
    assert!(
        rows.iter().all(|row| row["can_reply"] == false),
        "{observed}"
    );
    Ok(())
}

#[test]
fn activity_receipts_fence_replaced_rows_and_settle_single_hub_bulk() -> Result<(), String> {
    let (_dir, mut service) = activity_pair()?;
    let query = json!({"op":"query_directory","mode":"activity","hub":"local"});
    let page = service.action(&query)?;
    let first = &page["activity"][0];
    assert!(first["row_generation"].is_string());
    let mut ack = json!({"op":"ack_signals","hub":"local","signal_id":first["signal_id"],"expected_row_generation":first["row_generation"]});
    service
        .state
        .db
        .execute("UPDATE local_signals SET seq=seq+1", &[])?;
    assert!(service
        .action(&ack)
        .unwrap_err()
        .starts_with("STALE_GENERATION:"));
    let fresh = service.action(&query)?;
    assert_eq!(fresh["activity_unread_count"], 2);
    ack["expected_row_generation"] = fresh["activity"][0]["row_generation"].clone();
    service.action(&ack)?;
    let ui = Arc::new(UiMailbox::default());
    service.set_ui(ui.clone());
    take_state_frame(&ui);
    for (op, key, total) in [
        ("mark_activity_read", "mark_read_snapshot", 2),
        (
            "clear_activity_history_protected",
            "clear_history_snapshot",
            0,
        ),
    ] {
        let current = service.snapshot()?;
        let action = json!({"op":op,"request_id":op,"hub":"local","filter":"all","query":"","activity_snapshot":current["activity_bulk"][key]});
        service.action(&action)?;
        let frame = take_state_frame(&ui);
        assert_eq!(frame["request_id"], op);
        assert_eq!(frame["target"]["hub"], "local");
        assert_eq!(frame["committed"], true);
        assert_eq!(frame["activity_total"], total);
        assert_eq!(frame["activity_unread_count"], 0);
    }
    Ok(())
}

#[test]
fn activity_copy_emits_one_receipt_with_the_exact_stored_body() -> Result<(), String> {
    let (_dir, mut service) = activity_pair()?;
    let message = "quoted \"body\"\n🙂".repeat(90_000);
    service.state.db.execute(
        "UPDATE local_signals SET message=? WHERE signal_id='matching'",
        &[json!(message)],
    )?;
    let mailbox = Arc::new(UiMailbox::default());
    service.set_ui(mailbox.clone());
    let snapshot: Value = serde_json::from_slice(&mailbox.next().unwrap()).unwrap();
    let preview = snapshot["activity"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["signal_id"] == "matching")
        .unwrap();
    assert_eq!(preview["message_truncated"], true);
    assert!(preview["message"].as_str().unwrap().len() <= 512);
    service.action(&json!({"op":"copy_activity_message","hub":"local","signal_id":"matching","request_id":"copy"}))?;
    let receipts: Vec<Value> = mailbox
        .pending
        .lock()
        .unwrap()
        .drain(..)
        .map(|(_, wire)| serde_json::from_slice(&wire).unwrap())
        .filter(|frame: &Value| frame["request_id"] == "copy")
        .collect();
    assert_eq!(
        receipts,
        vec![json!({"op":"activity_message","request_id":"copy","message":message})]
    );
    Ok(())
}

#[test]
fn bulk_acknowledgements_roll_back_on_queue_failure() -> Result<(), String> {
    let (_dir, service) = activity_pair()?;
    let state = &service.state;
    state.db.execute("CREATE TRIGGER reject_second_ack BEFORE INSERT ON pending_hub_acks WHEN NEW.signal_id IN ('matching','unmatched') AND EXISTS (SELECT 1 FROM pending_hub_acks WHERE signal_id IN ('matching','unmatched')) BEGIN SELECT RAISE(ABORT,'second ack rejected'); END", &[])?;
    assert_eq!(
        state
            .acknowledge_activity(&json!({"hub":"local","ack_all":true}), "host")
            .unwrap_err(),
        "second ack rejected"
    );
    assert_eq!(state.activity_counts()?.1, 2);
    assert!(state
        .db
        .query("SELECT 1 FROM pending_hub_acks", &[])?
        .is_empty());
    Ok(())
}

#[test]
fn activity_search_scopes_bulk_but_not_explicit_acknowledgements() -> Result<(), String> {
    let (_dir, mut service) = activity_pair()?;
    let state = service.state.clone();
    assert_eq!(state.query_activity("all", "", " review ")?.total, 1);
    service.action(&json!({"op":"ack_signals","ack_all":true,"query":" review "}))?;
    let remaining = state.db.query(
        "SELECT signal_id FROM local_signals WHERE acknowledged_at_ms IS NULL",
        &[],
    )?;
    assert_eq!(remaining, vec![json!({"signal_id":"unmatched"})]);
    service.action(
        &json!({"op":"ack_signals","hub":"local","signal_id":"unmatched","filter":"me","query":"review"}),
    )?;
    assert_eq!(state.activity_counts()?.1, 0);
    Ok(())
}

#[test]
fn passive_agent_activity_is_visible_without_human_unread_or_bulk_ack() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let mailbox = Arc::new(UiMailbox::default());
    service.set_ui(mailbox.clone());
    let _: Value = serde_json::from_slice(&mailbox.next().unwrap()).unwrap();

    let state = service.state.clone();
    state.db.execute("INSERT INTO local_listeners(hub,listener_id,principal_id,hub_url,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status) VALUES('local','agent-node','none#alice','local://','alice','host','host','fixture','s','','Target','','self','ACTIVE')", &[])?;
    state.db.execute("INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_harness,from_title,message,created_at,expires_at_ms,state,hub_url,principal_id) VALUES('local','passive','agent-node',1,1,'alice','host','fixture','','Agent inbox','now',?,'STORED_PASSIVE','local://','none#alice')", &[json!(now_ms()+60_000)])?;

    service.push_ui();
    let status: Value = serde_json::from_slice(&mailbox.next().unwrap()).unwrap();
    assert!(status.get("activity").is_none(), "{status}");
    assert_eq!(status["unread_count"], 0);
    assert_eq!(status["activity_has_any"], true);

    let frame = service.snapshot()?;
    let other = service
        .action(&json!({"op":"query_directory","mode":"activity","hub":"other","filter":"me"}))?;
    assert_eq!(other["activity_has_any"], false);
    assert_eq!(frame["activity_filter"], "all");
    assert_eq!(frame["unread_count"], 0);
    assert_eq!(frame["activity"][0]["signal_id"], "passive");
    assert_eq!(frame["activity"][0]["target_harness"], "fixture");
    assert_eq!(frame["activity"][0]["unread"], false);
    assert!(frame["activity"][0]["acknowledged_at_ms"].is_null());
    let unread =
        service.action(&json!({"op":"query_directory","mode":"activity","filter":"unread"}))?;
    assert_eq!(unread["activity"], json!([]));

    service.action(&json!({"op":"ack_signals","filter":"all","ack_all":true}))?;
    assert_eq!(
        state.db.query(
            "SELECT state,acknowledged_at_ms FROM local_signals WHERE signal_id='passive'",
            &[]
        )?,
        vec![json!({"state":"STORED_PASSIVE","acknowledged_at_ms":null})]
    );
    assert!(state
        .db
        .query(
            "SELECT signal_id FROM pending_hub_acks WHERE signal_id='passive'",
            &[]
        )?
        .is_empty());
    Ok(())
}

#[test]
fn activity_counts_include_legacy_principal_and_endpoint_aliases() -> Result<(), String> {
    let (_dir, mut service) = activity_pair()?;
    service.state.db.execute("UPDATE local_listeners SET principal_id='oidc:https://id.example.com|alice',hub_url='https://work.example.com' WHERE listener_id='node';
        UPDATE local_signals SET principal_id='https://id.example.com#alice',hub_url='https://work.example.com:443/' WHERE listener_id='node'",&[])?;
    let mut slot = HubClient::new(
        "local".into(),
        json!({"url":"https://work.example.com","authMode":"oidc"}),
        "alice",
        None,
    );
    slot.identity =
        json!({"oidc":true,"principal_id":"https://id.example.com#alice","owner_user":"alice"});
    service.replace_slot(slot);
    let filtered = service.action(
        &json!({"op":"query_directory","mode":"activity","hub":"local","query":"review"}),
    )?;
    assert_eq!(filtered["activity_total"], 1);
    assert_eq!(filtered["activity_unread_count"], 1);
    assert_eq!(filtered["unread_count"], 2);
    let passive = service.snapshot()?;
    assert_eq!(passive["unread_count"], 2);
    assert_eq!(passive["activity_has_any"], true);
    Ok(())
}

#[test]
fn clearing_human_history_keeps_acknowledged_passive_storage() -> Result<(), String> {
    let (_dir, service) = TestService::local()?;
    let state = service.state.clone();
    let client = service.slot("local")?.clone();
    let human = super::super::registration::local_node(&state, &client, "human", "default")?
        .ok_or("Missing Human")?;
    let id = string(&human, "listener_id");
    state.db.execute("INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,hub_url,principal_id) VALUES('local','clear-human',?,3,1,'alice','host','','clear me','now',?,'RECEIVED',?,?)", &[json!(id),json!(now_ms()+60_000),human["hub_url"].clone(),human["principal_id"].clone()])?;
    state.clear_activity_history(
        &json!({"hub":"local","signal_id":"clear-human","activity_snapshot":state.query_activity("all", "local", "")?.snapshot}),
        "all",
        &service.host_id,
    )?;
    let cleared = state.db.query("SELECT state,activity_hidden,acknowledged_at_ms FROM local_signals WHERE signal_id='clear-human'",&[])?;
    assert_eq!(cleared[0]["state"], "STORED_PASSIVE");
    assert_eq!(cleared[0]["activity_hidden"], 1);
    assert!(cleared[0]["acknowledged_at_ms"].is_number());
    Ok(())
}

#[test]
fn human_heartbeat_refreshes_only_aged_channel_observations() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let client = service.slot("local")?.clone();
    let human =
        super::super::registration::local_node(&service.state, &client, "human", "default")?
            .ok_or("Missing Human")?;
    let id = string(&human, "listener_id");
    let channel = format!("{}:human", service.host_id);
    let hub_db =
        super::super::database::Database::open(&service.config.state_dir.join("hub.sqlite"))?;
    let action = json!({"op":"set_device_host_name","hub":"local",
        "host_id":service.host_id,"host_name":"Studio"});
    let rename = service.action(&action)?;
    assert_eq!(rename["device_name"]["host_name"], "Studio");
    for (age, expected_heartbeats) in [(0, 0), (21_000, 1), (0, 0)] {
        let mut remote = client.kv_get(id)?.ok_or("Missing remote Human")?.0;
        remote["channels"][&channel]["updated_at_ms"] = json!(now_ms() - age);
        hub_db.execute(
            "UPDATE hub_kv SET value=CAST(? AS BLOB) WHERE key=?",
            &[json!(remote.to_string()), json!(id)],
        )?;
        client.directory()?;
        let own = client
            .cached_directory()
            .into_iter()
            .find(|row| row["listener_id"] == id)
            .unwrap();
        assert_eq!(own["channels"][&channel]["host_name"], "Studio");
        assert_eq!(
            own["channels"][&channel]["reported_display_host_name"],
            service.host_name.current()
        );
        let count = || -> Result<u64, String> {
            Ok(hub_db.query(
                "SELECT COUNT(*) AS n FROM hub_audit_log WHERE action='human_device_heartbeat'",
                &[],
            )?[0]["n"]
                .as_u64()
                .unwrap_or(0))
        };
        let before = count()?;
        service.poll()?;
        for (_, task) in service.hub_workers.workers.drain() {
            task.join().map_err(|_| "Receiver panicked")?;
        }
        assert_eq!(
            count()? - before,
            expected_heartbeats,
            "Heartbeat age {age}"
        );
    }

    Ok(())
}

#[test]
fn device_rename_reports_unsupported_without_falling_back_to_a_local_edit() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let legacy = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let url = format!("http://{}", legacy.local_addr().map_err(|e| e.to_string())?);
    // Mirror the previous Hub's actual unknown-op envelope and verify the sole request.
    let server = test_worker(move || -> Result<(), String> {
        let mut stream = crate::core::http_boundary::accept_test_client(&legacy)?;
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .map_err(|e| e.to_string())?;
        let mut reader = BufReader::new(&stream);
        let head = crate::core::http_boundary::read_head(&mut reader, 16384).map_err(|(_, e)| e)?;
        let mut bytes = vec![0; head.length];
        reader.read_exact(&mut bytes).map_err(|e| e.to_string())?;
        assert_eq!(head.target, "/v1/rpc");
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({"op":"device_set_host_name","params":{"host_id":"desk","host_name":"Studio"}})
        );
        respond(
            &mut stream,
            400,
            &json!({"ok":false,"error":{"code":"INVALID_INPUT","message":"Unknown hub RPC op: device_set_host_name"}}),
        );
        Ok(())
    });
    let client = HubClient::new(
        "work".into(),
        json!({"url":url,"authMode":"none"}),
        "alice",
        None,
    );
    service.replace_slot(client);
    let before = service.host_name.current();
    let action =
        json!({"op":"set_device_host_name","hub":"work","host_id":"desk","host_name":"Studio"});
    let result = service.access.execute_hub_control("work", &action);
    server.join().map_err(|_| "Legacy Hub worker panicked")??;
    let error = result.unwrap_err();
    assert_eq!(error, "UNSUPPORTED: Upgrade the Hub to rename devices");
    let mut frame = json!({"op":"error","error":error});
    companion_projection::correlate_receipt(&mut frame, &action, Some("work"), Value::Null);
    assert_eq!(frame["error_code"], "UNSUPPORTED");
    assert_eq!(frame["target"], json!({"hub":"work","host_id":"desk"}));
    assert_eq!(frame["committed"], false);
    assert_eq!(service.host_name.current(), before);
    Ok(())
}

#[test]
fn embedded_inbox_projection_uses_current_channels_without_open_settings() -> Result<(), String> {
    let (dir, service) = TestService::local()?;
    install_inventory_channel(&dir, &service.local)?;
    let local = service.slot("local")?;
    local.directory()?;
    let project = || service.snapshot_from(&service.hub_samples(false), false);
    let initial = project()?;
    assert_eq!(initial["hubs"][0]["human_control_revision"], 1);
    service.local.rpc(
        "human_inbox_update",
        &json!({"expected_control_revision":1,"paused":true}),
        Some(&local.identity),
    )?;
    let frame = project()?;
    assert!(frame["settings"].get("channels").is_none());
    assert_eq!(frame["hubs"][0]["human_paused"], true);
    assert_eq!(frame["hubs"][0]["human_control_revision"], Value::Null);
    assert_eq!(frame["hubs"][0]["human_state_status"], "stale");
    service.local.rpc(
        "human_inbox_update",
        &json!({"expected_control_revision":2,"paused":false}),
        Some(&local.identity),
    )?;
    let resumed = project()?;
    assert_eq!(resumed["hubs"][0]["human_paused"], false);
    assert_eq!(resumed["hubs"][0]["human_control_revision"], Value::Null);
    local.directory()?;
    assert_eq!(project()?["hubs"][0]["human_control_revision"], 3);
    Ok(())
}

#[test]
fn inbox_projection_orders_channel_reads_and_directory_commits_on_the_same_hub(
) -> Result<(), String> {
    let (dir, mut service) = TestService::local()?;
    let peer = TestEngine(HubEngine::open(&dir.join("work"))?);
    install_inventory_channel(&dir, &peer)?;
    let server = peer.start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
    let slot = HubClient::new(
        "work".into(),
        json!({"url":format!("http://{}",server.address),"authMode":"none"}),
        "alice",
        None,
    );
    service.replace_slot(slot.clone());
    let events = slot.start_events().ok_or("Missing event stream")?;
    let result = (|| {
        slot.human_request("human_device_attach", &json!({"channel_id":"other:human","host_id":"other","host_name":"Other","binding_generation":1,"owner_token":"other"}))?;
        peer.rpc("human_channels_configure", &json!({"plugin_id":"fixture","hub_config":{"credential":"shared:secret"},"user_config":{"destination":"room"}}), Some(&slot.identity))?;
        slot.directory()?;
        let inventory = service.channel_inventory(&slot);
        inventory.refresh(&slot, 0)?;
        let ui = Arc::new(UiMailbox::default());
        service.companion.mailbox = Some(ui.clone());
        let settings = || service.settings_for_hub("work");
        let initial = settings()["channels"][0].clone();
        assert_eq!(initial["delivery_enabled"], true);
        let work = |frame: &Value| {
            frame["hubs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["name"] == "work")
                .unwrap()
                .clone()
        };
        service.push_ui();
        let first = work(&take_state_frame(&ui));
        assert_eq!(first["human_paused"], false);
        assert_eq!(first["human_control_revision"], 1);
        let deadline = Instant::now() + Duration::from_secs(3);
        while slot.capabilities()["sse_live"] != true {
            if Instant::now() >= deadline {
                return Err("Event stream never connected".into());
            }
            thread::yield_now();
        }
        let revision = slot.event_revision();
        peer.rpc(
            "kv_put",
            &json!({"key":"unrelated","data_b64":"e30="}),
            Some(&slot.identity),
        )?;
        slot.wait_for_event(revision, deadline);
        assert_ne!(
            slot.event_revision(),
            revision,
            "The unrelated event must reach the transport"
        );
        assert_eq!(settings()["channel_inventory_status"], "current");
        assert_eq!(settings()["channels"][0], initial);

        // A second client commits a pause. A newer inventory must not be overwritten
        // by the older Directory sample even though that sample is still valid.
        peer.rpc(
            "human_inbox_update",
            &json!({"expected_control_revision":1,"paused":true}),
            Some(&slot.identity),
        )?;
        let before = service.ui_revision(None)?;
        inventory.refresh(&slot, 1)?;
        assert_ne!(
            service.ui_revision(None)?["inventories"],
            before["inventories"]
        );
        service.push_ui();
        let light = take_state_frame(&ui);
        assert!(light.get("settings").is_none());
        let newest = settings();
        for frame in [
            light,
            newest.clone(),
            service.settings_for_hub("local"),
            service.snapshot_from(&service.hub_samples(false), false)?,
        ] {
            let row = work(&frame);
            assert_eq!(row["human_paused"], true);
            assert_eq!(row["human_control_revision"], Value::Null);
            assert_eq!(row["human_state_status"], "stale");
            assert_eq!(row["human_availability"], "UNLISTENED");
            assert_eq!(row["human_can_set_scope"], false);
        }
        assert_eq!(newest["channels"][0]["inbox_paused"], true);
        assert_eq!(newest["channels"][0]["delivery_enabled"], false);
        slot.human_request(
            "human_inbox_update",
            &json!({"expected_control_revision":2,"paused":false}),
        )?;
        let current = work(&settings());
        assert_eq!(current["human_control_revision"], 3);
        assert_eq!(current["human_state_status"], "current");
        assert_eq!(current["human_paused"], false);
        let resumed = &settings()["channels"][0];
        assert_eq!(resumed["inbox_paused"], false);
        assert_eq!(resumed["delivery_enabled"], true);
        assert_eq!(resumed["detail"], initial["detail"]);
        // The same cached bytes become decisive again after a Directory-owned Resume.
        peer.rpc(
            "human_inbox_update",
            &json!({"expected_control_revision":3,"paused":true}),
            Some(&slot.identity),
        )?;
        let before = service.ui_revision(None)?;
        inventory.refresh(&slot, 2)?;
        assert_ne!(
            before["inventories"],
            service.ui_revision(None)?["inventories"]
        );
        assert_eq!(work(&settings())["human_control_revision"], Value::Null);
        peer.rpc(
            "human_inbox_update",
            &json!({"expected_control_revision":4,"paused":false}),
            Some(&slot.identity),
        )?;
        // A replacement with the same endpoint and principal starts its own clock.
        let replacement = HubClient::new("work".into(), slot.config.clone(), "alice", None);
        replacement.directory()?;
        service.replace_slot(replacement);
        let replaced = service.settings_for_hub("work");
        assert_eq!(work(&replaced)["human_control_revision"], 5);
        assert_eq!(work(&replaced)["human_paused"], false);
        assert_eq!(replaced["channel_inventory_status"], "unfetched");
        Ok(())
    })();
    slot.close();
    events.join().map_err(|_| "Event worker panicked")?;
    result
}

#[test]
fn inbox_evidence_survives_failed_reads_but_not_revoked_credentials() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let slot = HubClient::new(
        "work".into(),
        json!({"url":format!("http://{}",listener.local_addr().unwrap()),"authMode":"token","token":"first"}),
        "alice",
        None,
    );
    service.replace_slot(slot.clone());
    let inventory = service.channel_inventory(&slot);
    let directory = |paused, revision| {
        (
            200,
            json!({"ok":true,"result":{"entries":[{"listener_id":"human","principal_id":"none#alice","harness":"human","human_paused":paused,"human_control_revision":revision}]}}),
        )
    };
    let channels = |paused| {
        (
            200,
            json!({"ok":true,"result":{"channels":[{"id":"fixture","configured":true,"enabled":true,"can_test":true,"inbox_paused":paused}]}}),
        )
    };
    let failure = (503, json!({"message":"Inventory unavailable"}));
    let server = serve_responses(
        listener,
        [
            directory(true, 1),
            channels(true),
            channels(false),
            failure.clone(),
            (200, json!({"ok":true,"result":{"channels":[]}})),
            channels(false),
            directory(false, 2),
            channels(true),
            failure,
        ],
    );
    let check = |paused: bool, revision: Value, status: &str| {
        let settings = service.settings_for_hub("work");
        let hub = settings["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["name"] == "work")
            .unwrap();
        assert_eq!(hub["human_paused"], paused);
        assert_eq!(hub["human_control_revision"], revision);
        assert_eq!(
            hub["human_state_status"],
            if revision.is_null() {
                "stale"
            } else {
                "current"
            }
        );
        assert_eq!(settings["channel_inventory_status"], status);
        if let Some(row) = settings["channels"].get(0) {
            assert_eq!(row["inbox_paused"], paused);
            assert_eq!(row["delivery_enabled"], status == "current" && !paused);
            assert_eq!(row["can_test"], status == "current");
        }
    };
    slot.directory()?;
    inventory.refresh(&slot, 0)?;
    check(true, json!(1), "current");
    inventory.refresh(&slot, 1)?;
    check(false, Value::Null, "current");
    assert!(inventory.refresh(&slot, 2).is_err());
    check(false, Value::Null, "error");
    for generation in 3..5 {
        inventory.refresh(&slot, generation)?;
        check(false, Value::Null, "current");
    }
    slot.directory()?;
    check(false, json!(2), "current");
    inventory.refresh(&slot, 5)?;
    check(true, Value::Null, "current");
    slot.clear_credentials(None)?;
    let revoked = service.settings_for_hub("work");
    assert_eq!(revoked["channel_inventory_status"], "stale");
    assert_eq!(revoked["channels"][0]["inbox_paused"], Value::Null);
    slot.set_credentials(Some("next".into()), u64::MAX);
    assert!(inventory.refresh(&slot, 6).is_err());
    check(false, json!(2), "error");
    server.join().unwrap()
}

#[test]
fn settings_before_directory_retains_inventory_delivery_policy() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = serve_responses(
        listener,
        [(
            200,
            json!({"ok":true,"result":{"channels":[{"id":"messenger","enabled":true,"configured":true,"inbox_paused":true,"delivery_enabled":false}]}}),
        )],
    );
    let remote = HubClient::new(
        "local".into(),
        json!({"url":url,"authMode":"token","token":"test-only"}),
        "alice",
        None,
    );
    service.channel_inventory(&remote).refresh(&remote, 0)?;
    server.join().unwrap()?;
    service.replace_slot(remote);
    let settings = service.settings_for_hub("local");
    let hub = settings["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|hub| hub["name"] == "local")
        .unwrap();
    assert_eq!(hub["human_state_status"], "unknown");
    assert_eq!(hub.get("human_ack_on_delivery"), Some(&Value::Null));
    assert_eq!(settings["channels"][0]["inbox_paused"], true);
    assert_eq!(settings["channels"][0]["delivery_enabled"], false);
    Ok(())
}
#[test]
fn directory_history_records_only_explicit_copy_and_successful_send_or_reply() -> Result<(), String>
{
    let (_dir, mut service) = TestService::local()?;
    let agent = json!({"harness":"fixture","session_id":"sender","title":"Sender"});
    let sender = service.listen("local", &json!({"about":"Sender"}), &agent)?;
    let copied = service.listen(
        "local",
        &json!({"about":"Copy target"}),
        &json!({"harness":"fixture","session_id":"copy","title":"Copy target"}),
    )?;
    let host_name = "Messages Mac";
    service.action(&json!({"op":"set_host_name","host_name":host_name}))?;
    let expected_host = effective_host_name(Some(host_name));
    let directory = service.action(&json!({"op":"query_directory"}))?;
    let copy_peer = directory["peers"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|peer| peer["listener_id"] == copied["canonical_listener_id"])
        .ok_or("Missing Copy target from directory")?;
    let state = service.state.clone();
    let refs = || {
        state.directory_mru().map(|rows| {
            rows.iter()
                .map(|row| string(row, "scoped_id").to_owned())
                .collect::<HashSet<_>>()
        })
    };
    assert!(refs()?.is_empty());
    assert!(service
        .action(&json!({"op":"record_directory_reference","scoped_id":"@self"}))
        .is_err());
    assert!(service
        .action(&json!({"op":"send_signal","to":"@self","message":"Self send cannot commit"}))
        .is_err());
    assert!(refs()?.is_empty());

    service.action(&json!({"op":"record_directory_reference","scoped_id":copy_peer["scoped_id"],"request_id":"copy"}))?;
    let copy_key = format!("local:{}", string(&copied, "listener_id"));
    assert_eq!(refs()?, HashSet::from([copy_key.clone()]));

    let source = service.send_from(
        "local",
        &json!({"to":"@self","message":"Please reply"}),
        Some(agent),
        SendMode::Publish,
    )?;
    let human_key = format!("local:{}", string(&source, "to"));
    assert_eq!(
        refs()?,
        HashSet::from([copy_key.clone(), human_key.clone()])
    );
    let reply = service.action(&json!({"op":"send_signal","to":sender["listener_id"],"message":"Reply","in_reply_to":source["signal_id"]}))?;
    let agent_key = format!("local:{}", string(&sender, "listener_id"));
    assert_eq!(refs()?, HashSet::from([copy_key, human_key, agent_key]));

    let hub = super::super::database::Database::open(&service.config.state_dir.join("hub.sqlite"))?;
    for (receipt, harness) in [(&source, "fixture"), (&reply, "human")] {
        let rows = hub.query(
            "SELECT CAST(data AS TEXT) AS data FROM hub_signals WHERE seq=?",
            &[receipt["seq"].clone()],
        )?;
        let data: Value =
            serde_json::from_str(string(&rows[0], "data")).map_err(|e| e.to_string())?;
        assert_eq!(data["from"]["host_name"], expected_host);
        assert_eq!(data["from"]["harness"], harness);
    }
    let recorded = state.directory_mru()?;
    service.action(&json!({"op":"query_directory"}))?;
    service.action(&json!({"op":"get_snapshot"}))?;
    service.poll()?;
    assert_eq!(state.directory_mru()?, recorded);
    Ok(())
}

#[test]
fn same_title_review_trace_keeps_work_references_and_refuses_an_unavailable_selection(
) -> Result<(), String> {
    let dir = TestDirectory(std::env::temp_dir().join(random_uuid_v4()));
    let engine = TestEngine(HubEngine::open(&dir.join("work"))?);
    let server = engine.start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
    let config = profile_config(
        &dir,
        json!({"default_hub":"work","hubs":{
        "work":{"url":format!("http://{}",server.address)},"local":{"url":"local://"}}}),
    );
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    let requester = json!({"harness":"author","session_id":"requester","title":"Review"});
    let reviewer = json!({"harness":"reviewer","session_id":"reviewer","title":"Review"});
    let listen = |hub, agent| service.listen(hub, &json!({"about":"Review"}), agent);
    let author = listen("work", &requester)?;
    let peer = listen("work", &reviewer)?;
    let sibling = listen("local", &reviewer)?;
    assert_eq!(author["title"], "Review");
    assert_eq!(author["title"], peer["title"]);
    assert_ne!(
        author["canonical_listener_id"],
        peer["canonical_listener_id"]
    );
    assert_eq!(
        sibling["canonical_listener_id"],
        peer["canonical_listener_id"]
    );
    let send = |caller: &Value, to: &Value, text: &str, parent: &Value| {
        service.send_from(
            "work",
            &json!({"to":to,"message":text,"in_reply_to":parent["signal_id"]}),
            Some(caller.clone()),
            SendMode::Publish,
        )
    };
    let a = send(
        &requester,
        &peer["listener_id"],
        "Review the release",
        &Value::Null,
    )?;
    let b = send(&reviewer, &author["listener_id"], "Review started", &a)?;
    let c = send(
        &reviewer,
        &json!("work:@self"),
        "Hold for the missing rollback test?",
        &Value::Null,
    )?;
    let d = service.action(
        &json!({"op":"send_signal","hub":"work","to":peer["listener_id"],
        "message":"Wait for tomorrow's test run.","in_reply_to":c["signal_id"]}),
    )?;
    let e = service.send_from("work", &json!({"to":author["listener_id"],"message":"Holding for the test","in_reply_to":a["signal_id"]}), Some(reviewer), SendMode::Publish)?;
    let work = crate::core::database::Database::open(&dir.join("work/hub.sqlite"))?;
    let rows = work.query(
        "SELECT signal_id, CAST(data AS TEXT) AS payload FROM hub_signals ORDER BY seq",
        &[],
    )?;
    assert_eq!(rows.len(), 5);
    for (row, (receipt, parent, sender, target)) in rows.iter().zip([
        (&a, None, "author", &peer),
        (&b, Some(&a), "reviewer", &author),
        (&c, None, "reviewer", &Value::Null),
        (&d, Some(&c), "human", &peer),
        (&e, Some(&a), "reviewer", &author),
    ]) {
        let payload: Value = serde_json::from_str(string(row, "payload")).unwrap();
        assert_eq!(
            receipt["signal_id"],
            format!("work:{}", string(row, "signal_id"))
        );
        assert_eq!(payload["from"]["harness"], sender);
        if target.is_object() {
            assert_eq!(payload["to"], target["canonical_listener_id"]);
        } else {
            assert_eq!(
                payload["to"],
                crate::core::identity::listener_id("none#alice", "human", "default")
            );
        }
        assert_eq!(
            payload["in_reply_to"],
            json!(parent.map(|p| string(p, "signal_id").strip_prefix("work:").unwrap()))
        );
    }
    drop(server);
    let error = service
        .send_from(
            "work",
            &json!({"to":peer["listener_id"],"message":"Follow up"}),
            Some(requester),
            SendMode::Publish,
        )
        .unwrap_err();
    assert!(error.starts_with("HUB_UNAVAILABLE:"), "{error}");
    let local = crate::core::database::Database::open(&config.state_dir.join("hub.sqlite"))?;
    assert!(local
        .query("SELECT signal_id FROM hub_signals", &[])?
        .is_empty());
    assert_eq!(
        work.query("SELECT signal_id FROM hub_signals", &[])?.len(),
        5
    );
    Ok(())
}

#[test]
fn queued_composer_send_cannot_publish_under_a_replaced_profile() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let target = service.listen(
        "local",
        &json!({"about":"Review"}),
        &json!({"harness":"fixture","session_id":"review"}),
    )?;
    let hub = &service.snapshot()?["hubs"][0];
    let authority = json!({"epoch":hub["authority_epoch"],"endpoint":hub["endpoint"],
        "principal_id":hub["principal_id"],"auth_mode":hub["auth_mode"]});
    let mailbox = Arc::new(UiMailbox::default());
    service.companion.mailbox = Some(mailbox.clone());
    for (field, other) in [
        ("epoch", json!(0)),
        ("endpoint", json!("https://hub.example.com")),
        ("principal_id", json!("none#bob")),
        ("auth_mode", json!("token")),
    ] {
        let mut action = json!({"op":"send_signal","hub":"local","to":target["listener_id"],"message":"Wait",
                                "request_id":field,"expected_authority":authority});
        action["expected_authority"][field] = other;
        assert_eq!(service.action(&action).unwrap_err(), action::STALE_HUB);
        assert!(!mailbox.pending.lock().unwrap().is_empty());
        let receipt: Value = serde_json::from_slice(&mailbox.next().unwrap()).unwrap();
        assert_eq!(receipt["op"], "composer_result");
        assert_eq!(receipt["request_id"], field);
        assert_eq!(receipt["authority_changed"], true);
        assert_eq!(receipt["committed"], false);
        assert_eq!(receipt["outcome_unknown"], false);
        assert!(receipt["signal_id"].is_null());
        while !mailbox.pending.lock().unwrap().is_empty() {
            let frame: Value = serde_json::from_slice(&mailbox.next().unwrap()).unwrap();
            assert!(frame["request_id"].is_null(), "{frame}");
        }
    }
    let missing_parent = json!({"op":"send_signal","hub":"local","to":target["listener_id"],
        "message":"Reply","request_id":"pruned-parent","in_reply_to":"missing-parent","parent_seq":7});
    let error = service.action(&missing_parent).unwrap_err();
    assert!(error.starts_with("STALE_GENERATION:"), "{error}");
    let receipt: Value = serde_json::from_slice(&mailbox.next().unwrap()).unwrap();
    assert_eq!(receipt["request_id"], "pruned-parent");
    assert_eq!(receipt["committed"], false);
    assert_eq!(receipt["outcome_unknown"], false);
    assert!(service
        .state
        .db
        .query("SELECT 1 FROM local_sent_idempotency", &[])?
        .is_empty());
    Ok(())
}

#[test]
fn composer_reconciliation_requires_the_original_request_and_live_authority() -> Result<(), String>
{
    let (_dir, mut service) = TestService::local()?;
    let target = service.listen(
        "local",
        &json!({"about":"Review"}),
        &json!({"harness":"fixture","session_id":"review"}),
    )?;
    let hub = &service.snapshot()?["hubs"][0];
    let mut send = json!({"op":"send_signal","hub":"local","to":target["listener_id"],
        "message":"Approved","idempotency_key":"review","request_id":"initial",
        "expected_authority":{"epoch":hub["authority_epoch"],"endpoint":hub["endpoint"],
            "principal_id":hub["principal_id"],"auth_mode":hub["auth_mode"]}});
    service.state.db.execute("CREATE TRIGGER lose_composer_receipt BEFORE UPDATE ON local_sent_idempotency BEGIN SELECT RAISE(ABORT,'lost local receipt'); END", &[])?;
    let original = service.action(&send)?;
    assert!(original["maintenance_warning"].is_string());
    service
        .state
        .db
        .execute("DROP TRIGGER lose_composer_receipt", &[])?;
    send["request_id"] = json!("lookup");
    send["reconcile_only"] = json!(true);
    assert_eq!(service.action(&send)?["signal_id"], original["signal_id"]);
    for (field, value) in [
        ("message", json!("Changed")),
        ("in_reply_to", json!("source")),
        ("to", json!("@self")),
        ("hub", json!("other")),
        ("idempotency_key", json!("other")),
        ("reconcile_only", json!("true")),
    ] {
        let mut different = send.clone();
        different[field] = value;
        assert!(service.action(&different).is_err(), "{field}");
    }
    for field in ["hub", "idempotency_key", "expected_authority"] {
        let mut incomplete = send.clone();
        incomplete.as_object_mut().unwrap().remove(field);
        assert!(service.action(&incomplete).is_err(), "{field}");
    }
    send["expected_authority"]["epoch"] = json!(0);
    assert_eq!(service.action(&send).unwrap_err(), action::STALE_HUB);
    assert_eq!(
        service
            .state
            .db
            .query("SELECT signal_id FROM local_sent_idempotency", &[])?
            .len(),
        1
    );
    let args = json!({"to":target["listener_id"],"message":"Approved","reconcile_only":true});
    assert!(crate::core::mcp_protocol::validate_tool_input("cito_send", &args).is_err());
    Ok(())
}

#[test]
fn composer_receipt_names_the_committed_reply_even_when_the_activity_refresh_fails(
) -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let agent = |session| json!({"harness":"fixture","session_id":session,"title":"Review"});
    let (requester, reviewer) = (agent("requester"), agent("reviewer"));
    let first = service.listen("local", &json!({"about":"Requester"}), &requester)?;
    let second = service.listen("local", &json!({"about":"Reviewer"}), &reviewer)?;
    let requester_route = format!("local:{}", string(&first, "canonical_listener_id"));
    let reviewer_route = format!("local:{}", string(&second, "canonical_listener_id"));
    let send = |to: &str, message: &str, parent: Value, caller: &Value| {
        service.send_from(
            "local",
            &json!({"to":to,"message":message,"in_reply_to":parent}),
            Some(caller.clone()),
            SendMode::Publish,
        )
    };
    let a = send(
        &reviewer_route,
        "A: Review the release",
        Value::Null,
        &requester,
    )?;
    let b = send(
        &requester_route,
        "B: Review started",
        a["signal_id"].clone(),
        &reviewer,
    )?;
    let c = send(
        "local:@self",
        "C: Hold for the rollback test?",
        Value::Null,
        &reviewer,
    )?;
    let hub = super::super::database::Database::open(&service.config.state_dir.join("hub.sqlite"))?;
    let row = |receipt: &Value| -> Result<(Value, Value), String> {
        let found = hub
            .query(
                "SELECT CAST(data AS TEXT) AS data,acked_at_ms FROM hub_signals WHERE seq=?",
                &[receipt["seq"].clone()],
            )?
            .pop()
            .ok_or("Publication not found")?;
        Ok((
            serde_json::from_str(string(&found, "data")).map_err(|e| e.to_string())?,
            found["acked_at_ms"].clone(),
        ))
    };
    let slot = service.slot("local")?;
    let human = crate::core::registration::local_node(&service.state, slot, "human", "default")?
        .ok_or("Missing Human inbox")?;
    poll_listener(
        &service.state,
        slot,
        &human,
        None,
        &service.config.state_dir,
        |_| {},
    )?;
    let page = service.action(&json!({"op":"open_directory","mode":"activity","filter":"me"}))?;
    let parent = &page["activity"][0];
    assert_eq!(parent["signal_id"], c["signal_id"]);
    assert_eq!(parent["can_reply"], true);
    assert!(
        row(&c)?.1.is_null(),
        "Opening Activity must not mark it read"
    );

    let mailbox = Arc::new(UiMailbox::default());
    service.companion.mailbox = Some(mailbox.clone());
    service.state.db.execute("CREATE TRIGGER fail_send_history BEFORE UPDATE ON local_sent_idempotency BEGIN SELECT RAISE(ABORT,'lost local receipt'); END", &[])?;
    service
        .state
        .db
        .execute("DROP TABLE local_outbound_activity", &[])?;
    let d = service.action(&json!({"op":"send_signal","request_id":"reply-request","hub":parent["hub"],"to":parent["from_scoped_id"],"in_reply_to":format!("local:{}", string(parent,"signal_id")),"message":"D: Please hold."}))?;
    let (published, _) = row(&d)?;
    assert_eq!(published["in_reply_to"], c["signal_id"]);
    assert!(row(&c)?.1.is_number());
    let mut receipts = Vec::new();
    while !mailbox.pending.lock().unwrap().is_empty() {
        let frame: Value = serde_json::from_slice(&mailbox.next().unwrap()).unwrap();
        if frame["op"] == "composer_result" {
            receipts.push(frame);
        }
    }
    assert_eq!(receipts.len(), 1);
    let receipt = &receipts[0];
    assert_eq!(d["committed"], true);
    assert_eq!(d["authority_changed"], false);
    assert_eq!(d["request_id"], "reply-request");
    assert_eq!(receipt["request_id"], d["request_id"]);
    assert_eq!(receipt["source_op"], "send_signal");
    assert_eq!(receipt["committed"], true);
    assert_eq!(receipt["authority_changed"], false);
    assert_eq!(receipt["ok"], true);
    assert_eq!(receipt["hub"], "local");
    assert_eq!(
        receipt["signal_id"],
        format!("local:{}", string(&published, "signal_id"))
    );
    assert!(receipt["warning"].is_string());
    assert!(
        service.state.query_activity("all", "", "").is_err(),
        "Refresh really is unavailable"
    );
    assert_eq!(
        hub.query("SELECT count(*) AS n FROM hub_signals", &[])?,
        [json!({"n":4})]
    );

    let e = service.send_from("local", &json!({"to":requester_route,"message":"E: Holding for the test","in_reply_to":a["signal_id"]}), Some(reviewer), SendMode::Publish)?;
    assert_eq!(row(&b)?.0["in_reply_to"], a["signal_id"]);
    assert_eq!(row(&e)?.0["in_reply_to"], a["signal_id"]);
    assert_eq!(
        hub.query("SELECT count(*) AS n FROM hub_signals", &[])?,
        [json!({"n":5})]
    );
    Ok(())
}

#[test]
fn human_activity_tracks_remote_targets_without_duplicate_local_echoes() -> Result<(), String> {
    let (_dir, mut sender) = TestService::local()?;
    assert_eq!(sender.snapshot()?["has_sent_signal"], false);
    let (_peer_dir, mut remote) = TestService::local()?;
    remote.replace_slot(HubClient::new(
        "local".into(),
        json!({"url":"local://"}),
        "alice",
        Some(sender.local.clone()),
    ));
    let register = |service: &DaemonService, session: &str| {
        service.listen(
            "local",
            &json!({"about":session}),
            &json!({"harness":"fixture","session_id":session,"title":session}),
        )
    };
    let target = register(&remote, "remote")?;
    let local = register(&sender, "local")?;
    let send = |service: &mut DaemonService, target: &Value, body: &str| {
        service.action(&json!({"op":"send_signal","to":target["listener_id"],"message":body}))
    };
    let local_send = send(&mut sender, &local, "Local delivery")?;
    let parent = remote.send_from(
        "local",
        &json!({"to":"@self","message":"Please review"}),
        Some(json!({"harness":"fixture","session_id":"remote"})),
        SendMode::Publish,
    )?;
    let slot = sender.slot("local")?;
    let human = crate::core::registration::local_node(&sender.state, slot, "human", "default")?
        .ok_or("Missing Human receiver")?;
    poll_listener(
        &sender.state,
        slot,
        &human,
        None,
        &sender.config.state_dir,
        |_| {},
    )?;
    let body = "Remote body. ".repeat(100) + "End.";
    let sent = sender.action(&json!({"op":"send_signal","to":target["listener_id"],"message":body,"in_reply_to":parent["signal_id"]}))?;
    let page =
        sender.action(&json!({"op":"query_directory","mode":"activity","query":"remote body"}))?;
    assert_eq!(page["activity_total"], 1);
    let row = &page["activity"][0];
    assert_eq!(row["outbound"], true);
    assert_eq!(row["reply_preview"], "Please review");
    assert!(row["in_reply_to"].is_string());
    assert!(row["from_host_name"].is_string());
    assert_eq!(row["unread"], false);
    assert_eq!(row["can_reply"], false);
    assert_eq!(
        row["target_scoped_id"],
        format!("local:{}", string(&sent, "to"))
    );
    assert_eq!(row["message_truncated"], true);
    let read = sender.action(
        &json!({"op":"read_activity_message","hub":"local","signal_id":row["signal_id"]}),
    )?;
    assert_eq!(read["op"], "activity_message_body");
    assert_eq!(read["message"], body);
    assert_eq!(
        sender.state.db.query(
            "SELECT seq,signal_id FROM local_outbound_activity ORDER BY seq",
            &[]
        )?,
        [
            json!({"seq":local_send["seq"],"signal_id":local_send["signal_id"]}),
            json!({"seq":sent["seq"],"signal_id":row["signal_id"]})
        ]
    );
    sender.action(&json!({"op":"clear_activity_history","bulk":true,"query":"remote body","activity_snapshot":page["activity_snapshot"]}))?;
    assert_eq!(
        sender.state.query_activity("all", "", "remote body")?.total,
        0
    );
    assert!(sender
        .state
        .activity_message("local", &json!({"signal_id":row["signal_id"]}))
        .is_err());
    let filtered = sender.snapshot()?;
    assert_eq!(filtered["activity_total"], 0);
    assert_eq!(filtered["has_sent_signal"], true);
    let config = sender.config.clone();
    drop(sender);
    let restarted = TestService::open(&config, &test_plugins(vec![]))?;
    assert_eq!(restarted.snapshot()?["has_sent_signal"], true);
    Ok(())
}

#[test]
fn outbound_activity_attributes_agent_cli_and_human_inbox_independently() -> Result<(), String> {
    let (_dir, mut sender) = TestService::local()?;
    let (_peer_dir, mut peer) = TestService::local()?;
    peer.replace_slot(HubClient::new(
        "local".into(),
        json!({"url":"local://"}),
        "alice",
        Some(sender.local.clone()),
    ));
    let agent = json!({"harness":"fixture","session_id":"reviewer","title":"Review sender"});
    let local_agent = sender.listen("local", &json!({"about":"Review"}), &agent)?;
    let remote = peer.listen(
        "local",
        &json!({"about":"Receive"}),
        &json!({"harness":"fixture","session_id":"remote"}),
    )?;
    let send = |caller, to: &Value, message| {
        sender.send_from(
            "local",
            &json!({"to":to,"message":message}),
            caller,
            SendMode::Publish,
        )
    };
    let agent_remote = send(
        Some(agent.clone()),
        &remote["listener_id"],
        "Agent to remote",
    )?;
    let agent_human = send(Some(agent), &json!("@self"), "Agent to Human")?;
    let cli = send(None, &remote["listener_id"], "CLI to remote")?;
    let slot = sender.slot("local")?;
    let human = registration::local_node(&sender.state, slot, "human", "default")?
        .ok_or("Missing Human receiver")?;
    let human_id = string(&human, "listener_id");
    // A retained Hub publication can claim this host and principal. The local
    // ledger must not treat either assertion as proof of Human authorship.
    let mut data = json!({"to":human_id,"signal_id":"spoof","message":"Spoofed reply","from":{
        "principal_id":slot.identity["principal_id"],"host_name":"desk","host_id":sender.host_id,"harness":"human","user":"alice"
    },"in_reply_to":agent_remote["signal_id"]});
    let spoof_seq = slot.rpc(
        "js_publish",
        &json!({"subject":format!("cito.signal.{human_id}"),"data":data}),
    )?["seq"]
        .clone();
    // Restore the predecessor wire payload; ordinary publishes no longer accept parent_seq.
    data["parent_seq"] = agent_remote["seq"].clone();
    let hub = crate::core::database::Database::open(&sender.config.state_dir.join("hub.sqlite"))?;
    assert_eq!(
        hub.execute(
            "UPDATE hub_signals SET data=CAST(? AS BLOB) WHERE seq=?",
            &[json!(data.to_string()), spoof_seq],
        )?,
        1
    );
    poll_listener(
        &sender.state,
        slot,
        &human,
        None,
        &sender.config.state_dir,
        |_| {},
    )?;
    let sent = sender.action(&json!({"op":"query_directory","mode":"activity","filter":"sent"}))?;
    assert_eq!(sent["activity_supports_sent"], true);
    assert_eq!(sent["activity_total"], 0);
    assert!(sent["activity_bulk"]["mark_read_snapshot"].is_null());
    assert_eq!(sender.snapshot()?["activity_supports_sent"], true);
    let error = sender
        .action(&json!({"op":"ack_signals","filter":"sent","ack_all":true}))
        .unwrap_err();
    assert!(error.starts_with("INVALID_INPUT:"), "{error}");
    let error = sender
        .action(&json!({"op":"query_directory","mode":"activity","filter":"invalid"}))
        .unwrap_err();
    assert!(error.starts_with("INVALID_INPUT:"), "{error}");
    assert_eq!(sender.companion.activity_filter, "sent");
    let all = sender.action(&json!({"op":"query_directory","mode":"activity","filter":"all"}))?;
    assert_eq!(
        (
            all["activity_total"].as_u64(),
            all["activity_unread_count"].as_u64()
        ),
        (Some(4), Some(2))
    );
    let rows = all["activity"].as_array().unwrap();
    let agent_out = rows
        .iter()
        .find(|row| row["seq"] == agent_remote["seq"])
        .unwrap();
    assert_eq!(agent_out["outbound"], true);
    assert_eq!(agent_out["from_harness"], "fixture");
    assert_eq!(agent_out["from_listener_id"], local_agent["listener_id"]);
    assert_eq!(agent_out["from_title"], "Review sender");
    assert_eq!(agent_out["delivery_hint"], agent_remote["delivery_hint"]);
    assert_eq!(
        sender
            .state
            .query_activity("all", "local", "review sender")?
            .total,
        2
    );
    let cli_out = rows.iter().find(|row| row["seq"] == cli["seq"]).unwrap();
    assert_eq!(cli_out["outbound"], true);
    assert!(cli_out["from_harness"].is_null());
    assert!(cli_out["from_listener_id"].is_null());
    assert_eq!(cli_out["from_title"], "");
    assert_eq!(cli_out["from_is_self_principal"], true);
    let agent_in = rows
        .iter()
        .find(|row| row["seq"] == agent_human["seq"])
        .unwrap();
    for incoming in [
        agent_in,
        rows.iter().find(|row| row["signal_id"] == "spoof").unwrap(),
    ] {
        assert_eq!(incoming["for_me"], true);
        assert_eq!(incoming["unread"], true);
        assert_eq!(incoming["sent_by_me"], false);
        assert_eq!(incoming["outbound"], false);
    }
    let spoof = rows.iter().find(|row| row["signal_id"] == "spoof").unwrap();
    assert_eq!(spoof["from_host_id"], sender.host_id);
    assert_eq!(spoof["reply_preview"], "Agent to remote");
    assert_eq!(sender.state.activity_counts()?, (4, 2));

    // Once the Hub has pruned the first publication, the raw ID can be
    // reused. The exact preview must still find the original Agent ledger row.
    assert_eq!(
        hub.execute(
            "DELETE FROM hub_signals WHERE seq=?",
            &[agent_remote["seq"].clone()]
        )?,
        1
    );
    let slot = sender.slot("local")?;
    slot.rpc(
        "js_publish",
        &json!({"subject":format!("cito.signal.{human_id}"),"data":{
            "to":human_id,"signal_id":agent_remote["signal_id"],"message":"Reused ID","from":{
                "principal_id":slot.identity["principal_id"],"host_name":"desk","user":"alice"
            }
        }}),
    )?;
    poll_listener(
        &sender.state,
        slot,
        &human,
        None,
        &sender.config.state_dir,
        |_| {},
    )?;
    assert!(sender
        .state
        .activity_message("local", &json!({"signal_id":agent_remote["signal_id"]}))
        .unwrap_err()
        .contains("Ambiguous"));
    let reply = sender.action(&json!({"op":"query_directory","hub":"local","mode":"activity","filter":"me","query":"Spoofed reply"}))?;
    assert_eq!(reply["activity_total"], 1);
    assert_eq!(reply["activity"][0]["reply_preview"], "Agent to remote");
    Ok(())
}

#[test]
fn activity_follow_up_requires_routable_nonself_recipient() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let target = service.listen(
        "local",
        &json!({"about":"Review"}),
        &json!({"harness":"fixture","session_id":"review"}),
    )?;
    let target_id = string(&target, "canonical_listener_id");
    service.action(&json!({"op":"send_signal","to":target["listener_id"],"message":"Review"}))?;
    let get = || {
        service
            .state
            .query_activity("sent", "local", "")
            .map(|page| page.rows)
    };
    let slot = service.slot("local")?;
    let peers = HashMap::from([("local", slot.directory()?)]);
    let routable = &service.activity_dto(get()?, &peers)[0];
    assert_eq!(routable["can_follow_up"], true);
    assert!(routable["follow_up_unavailable_reason"].is_null());
    assert_eq!(
        routable["target_scoped_id"],
        format!("local:{}", string(&target, "listener_id"))
    );
    let unobserved = &service.activity_dto(get()?, &HashMap::new())[0];
    assert_eq!(unobserved["can_follow_up"], false);
    assert_eq!(
        unobserved["follow_up_unavailable_reason"],
        "recipient_unavailable"
    );
    let mut self_row = get()?.pop().unwrap();
    self_row["listener_id"] = json!(registration::local_node_id(
        &service.state,
        slot,
        "human",
        "default"
    )?);
    self_row["target_public_id"] = json!("");
    let self_send = &service.activity_dto(vec![self_row], &peers)[0];
    assert_eq!(self_send["can_follow_up"], false);
    assert_eq!(self_send["follow_up_unavailable_reason"], "self_send");
    assert_eq!(
        self_send["target_scoped_id"],
        format!(
            "local:{}",
            crate::core::identity::public_listener_id("alice", string(self_send, "listener_id"))
        )
    );
    assert!(service.retire_id("local", target_id, "user")?);
    let stopped = &service.activity_dto(get()?, &peers)[0];
    assert_eq!(stopped["can_follow_up"], false);
    assert_eq!(
        stopped["follow_up_unavailable_reason"],
        "recipient_unavailable"
    );
    Ok(())
}

fn next_send_rpc(listener: &TcpListener) -> Result<(TcpStream, Value), String> {
    use crate::core::http_boundary::{accept_test_client, read_head};
    let stream = accept_test_client(listener)?;
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(&stream);
    let head = read_head(&mut reader, 16384).map_err(|(_, e)| e)?;
    let mut body = vec![0; head.length];
    reader.read_exact(&mut body).map_err(|e| e.to_string())?;
    let request = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    Ok((stream, request))
}

#[test]
fn hidden_exact_replies_never_probe_or_publish_on_a_legacy_hub() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    service.replace_slot(HubClient::new(
        "work".into(),
        json!({"url":format!("http://{}", listener.local_addr().unwrap())}),
        "alice",
        None,
    ));
    assert!(!service.slot("work")?.supports_scoped_reply_grant());
    let args = json!({"hub":"work","to":"work:bob-1000000000000000","message":"Reply",
        "in_reply_to":"work:source","parent_seq":1,"idempotency_key":"legacy"});
    let access = &service.access;
    thread::scope(|scope| -> Result<(), String> {
        let call = scope.spawn(|| access.send_from("work", &args, None, SendMode::Publish));
        let (mut stream, request) = next_send_rpc(&listener)?;
        assert_eq!(request["op"], "kv_snapshot");
        respond(
            &mut stream,
            200,
            &json!({"ok":true,"result":{"entries":[]}}),
        );
        let result = call.join().unwrap().unwrap_err();
        assert_eq!(
            crate::core::http_boundary::coded_error(&result).0,
            "FORBIDDEN_TARGET_SCOPE"
        );
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        Ok(())
    })?;
    assert!(service
        .state
        .db
        .query("SELECT 1 FROM local_sent_idempotency", &[])?
        .is_empty());
    Ok(())
}

#[test]
fn racing_send_recovery_retains_the_publish_hint_in_either_order() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let target = service.listen(
        "local",
        &json!({"about":"Review"}),
        &json!({"harness":"fixture","session_id":"review"}),
    )?;
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    service.replace_slot(HubClient::new(
        "work".into(),
        json!({"url":format!("http://{}", listener.local_addr().unwrap())}),
        "alice",
        None,
    ));
    // Commit on the real Hub, holding both HTTP responses until both calls saw pending.
    let forward = |expected| -> Result<_, String> {
        let (stream, request) = next_send_rpc(&listener)?;
        assert_eq!(request["op"], expected);
        let result = service.slot("local")?.rpc(expected, &request["params"])?;
        Ok((stream, json!({"ok":true,"result":result})))
    };
    for recovery_first in [false, true] {
        let args = json!({"hub":"work","to":target["listener_id"],"message":"Review","idempotency_key":format!("race-{recovery_first}")});
        let access = &service.access;
        let send = || access.send_from("work", &args, None, SendMode::Publish);
        let published = thread::scope(|scope| -> Result<_, String> {
            let original = scope.spawn(send);
            let (mut stream, directory) = forward("kv_snapshot")?;
            respond(&mut stream, 200, &directory);
            let publication = forward("js_publish")?;
            let retry = scope.spawn(send);
            let recovery = forward("sent_receipt")?;
            assert_eq!(publication.1["result"]["delivery_hint"], "live_stream");
            assert!(recovery.1["result"].get("delivery_hint").is_none());
            assert_eq!(publication.1["result"]["seq"], recovery.1["result"]["seq"]);
            let mut replies = [(original, publication), (retry, recovery)];
            if recovery_first {
                replies.reverse();
            }
            for (call, (mut stream, response)) in replies {
                respond(&mut stream, 200, &response);
                let receipt = call.join().unwrap()?;
                assert!(receipt["maintenance_warning"].is_null());
                assert_eq!(receipt["seq"], response["result"]["seq"]);
                assert_eq!(
                    receipt.get("delivery_hint"),
                    response["result"].get("delivery_hint")
                );
            }
            send()
        })?;
        assert_eq!(published["delivery_hint"], "live_stream");
        assert_eq!(
            service.state.db.query(
                "SELECT delivery_hint FROM local_sent_idempotency WHERE seq=?",
                &[published["seq"].clone()]
            )?,
            [json!({"delivery_hint":"live_stream"})]
        );
        assert_eq!(
            service.state.db.query(
                "SELECT delivery_hint,from_harness FROM local_outbound_activity WHERE seq=?",
                &[published["seq"].clone()]
            )?,
            [json!({"delivery_hint":"live_stream","from_harness":null})]
        );
    }
    Ok(())
}

#[test]
fn legacy_pending_outbound_activity_uses_retry_caller_for_nonhuman_sends() -> Result<(), String> {
    let (_dir, service) = TestService::local()?;
    let agent = json!({"harness":"fixture","session_id":"reviewer","title":"Reviewer"});
    let sender = service.listen("local", &json!({"about":"Review"}), &agent)?;
    let target = service.listen(
        "local",
        &json!({"about":"Receive"}),
        &json!({"harness":"fixture","session_id":"receiver"}),
    )?;
    let db = &service.state.db;
    for (caller, expected_harness, sender_id, message) in [
        (
            Some(agent),
            json!("fixture"),
            sender["listener_id"].clone(),
            "Agent recovery",
        ),
        (None, Value::Null, Value::Null, "CLI recovery"),
    ] {
        let args = json!({"hub":"local","to":target["listener_id"],"message":message,"idempotency_key":message});
        db.execute("CREATE TRIGGER lose_receipt BEFORE INSERT ON local_outbound_activity BEGIN SELECT RAISE(ABORT,'lost local commit'); END", &[])?;
        let sent = service.send_from("local", &args, caller.clone(), SendMode::Publish)?;
        assert!(sent["maintenance_warning"].is_string());
        assert_eq!(
            service.state.query_activity("all", "local", message)?.total,
            0
        );
        db.execute("DROP TRIGGER lose_receipt; UPDATE local_sent_idempotency SET human_context=NULL WHERE status='PENDING_PUBLISH'", &[])?;
        let recovered = service.send_from("local", &args, caller, SendMode::ReconcileOnly)?;
        assert_eq!(recovered["seq"], sent["seq"]);
        assert_eq!(recovered["signal_id"], sent["signal_id"]);
        assert!(recovered["maintenance_warning"].is_null());
        let page = service.state.query_activity("all", "local", message)?;
        assert_eq!(page.total, 1);
        assert_eq!(page.rows[0]["from_harness"], expected_harness);
        assert_eq!(page.rows[0]["from_listener_id"], sender_id);
        assert!(page.rows[0]["delivery_hint"].is_null());
        assert_eq!(page.rows[0]["sent_by_me"], false);
    }
    assert_eq!(service.state.query_activity("sent", "local", "")?.total, 0);
    let hub = crate::core::database::Database::open(&service.config.state_dir.join("hub.sqlite"))?;
    assert_eq!(
        hub.query("SELECT count(*) AS n FROM hub_signals", &[])?,
        [json!({"n":2})]
    );
    Ok(())
}

#[test]
fn outbound_activity_recovery_keeps_ledger_for_stopped_and_fenced_receivers() -> Result<(), String>
{
    let (_dir, mut service) = TestService::local()?;
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let config = json!({"url":format!("http://{}", listener.local_addr().unwrap())});
    // Both callers use the same real Hub and reservation authority. The HTTP
    // leg lets the test hold a directory observation across the other send.
    service.replace_slot(HubClient::new(
        "work".into(),
        config.clone(),
        "alice",
        Some(service.local.clone()),
    ));
    let slot = service.slot("work")?;
    let receive = json!({"harness":"fixture","session_id":"review","title":"Reviewer"});
    let human = json!({"harness":"human","session_id":"default","title":"Human"});
    registration::register_automatic_human_with_host_name(
        &service.state,
        slot,
        &service.host_id,
        &service.host_name,
        &json!({"about":"Human receiver"}),
        &human,
    )?;
    let target = service.listen("work", &json!({"about":"Review"}), &receive)?;
    let canonical = string(&target, "canonical_listener_id");
    let args = json!({"hub":"work","to":target["listener_id"],"message":"Ready to review","idempotency_key":"review"});
    let db = &service.state.db;
    db.execute("CREATE TRIGGER lose_receipt BEFORE UPDATE ON local_sent_idempotency BEGIN SELECT RAISE(ABORT,'lost local receipt'); END", &[])?;
    let mut racing = service.access.clone();
    racing.slots.insert(
        "work".into(),
        HubClient::new("work".into(), config, "alice", None),
    );
    let (first, recovered) = thread::scope(|threads| -> Result<_, String> {
        let retry = threads
            .spawn(|| racing.send_from("work", &args, Some(human.clone()), SendMode::Publish));
        let (mut stream, request) = next_send_rpc(&listener)?;
        assert_eq!(request["op"], "kv_snapshot");
        let directory = slot.rpc("kv_snapshot", &request["params"])?;
        let first = service.send_from("work", &args, Some(human.clone()), SendMode::Publish)?;
        assert!(first["maintenance_warning"].is_string());
        assert_eq!(
            db.query("SELECT status FROM local_sent_idempotency", &[])?,
            [json!({"status":"PENDING_PUBLISH"})]
        );
        db.execute("DROP TRIGGER lose_receipt", &[])?;
        let row = service
            .state
            .listener("work", canonical)?
            .ok_or("Missing local Agent")?;
        poll_listener(
            &service.state,
            slot,
            &row,
            None,
            &service.config.state_dir,
            |_| {},
        )?;
        let raw_id = string(&first, "signal_id").strip_prefix("work:").unwrap();
        assert_eq!(
            db.query("SELECT signal_id FROM local_signals WHERE hub='work'", &[])?,
            [json!({"signal_id":raw_id})]
        );
        assert!(service.retire_id("work", canonical, "user")?);
        // Retained receiver evidence can still carry an older URL spelling.
        db.execute(
            "UPDATE local_signals SET hub_url=? WHERE hub='work' AND signal_id=?",
            &[json!(format!("{}/", slot.endpoint())), json!(raw_id)],
        )?;
        assert_eq!(
            service.state.listener("work", canonical)?.unwrap()["status"],
            "UNLISTENED"
        );
        respond(&mut stream, 200, &json!({"ok":true,"result":directory}));
        let (mut stream, request) = next_send_rpc(&listener)?;
        let op = string(&request, "op");
        let result = slot.rpc(op, &request["params"]);
        let response = match result {
            Ok(value) => json!({"ok":true,"result":value}),
            Err(error) => json!({"ok":false,"error":{"message":error}}),
        };
        respond(&mut stream, 200, &response);
        assert_eq!(
            op, "sent_receipt",
            "Do not attempt a new publication to the retired Agent"
        );
        Ok((first, retry.join().unwrap()?))
    })?;
    assert_eq!(recovered["seq"], first["seq"]);
    assert_eq!(recovered["signal_id"], first["signal_id"]);
    assert_eq!(first["delivery_hint"], "live_stream");
    assert!(recovered.get("delivery_hint").is_none());
    assert!(recovered["maintenance_warning"].is_null());
    assert_eq!(
        db.query(
            "SELECT seq,from_harness,delivery_hint FROM local_outbound_activity",
            &[]
        )?,
        [json!({"seq":first["seq"],"from_harness":"human","delivery_hint":null})]
    );
    for status in ["UNLISTENED", "FENCED_INACTIVE"] {
        db.execute(
            "UPDATE local_listeners SET status=? WHERE hub='work' AND listener_id=?",
            &[json!(status), json!(canonical)],
        )?;
        let all = service
            .state
            .query_activity("all", "work", "Ready to review")?;
        assert_eq!(all.total, 1);
        assert_eq!(all.rows[0]["outbound"] == 1, status == "FENCED_INACTIVE");
        assert_eq!(
            service
                .state
                .query_activity("sent", "work", "Ready to review")?
                .total,
            1
        );
    }
    assert_eq!(
        db.query("SELECT seq,status FROM local_sent_idempotency", &[])?,
        [json!({"seq":first["seq"],"status":"wake_accepted"})]
    );
    Ok(())
}

#[test]
fn recovered_human_reply_settles_pruned_parent_and_remote_history_once() -> Result<(), String> {
    check_pruned_parent_settlement(false)
}

#[test]
fn legacy_committed_reply_settles_only_the_matching_local_parent() -> Result<(), String> {
    check_pruned_parent_settlement(true)
}

fn check_pruned_parent_settlement(legacy: bool) -> Result<(), String> {
    let (_dir, sender) = TestService::local()?;
    let (_peer_dir, mut peer) = TestService::local()?;
    peer.replace_slot(HubClient::new(
        "local".into(),
        json!({"url":"local://"}),
        "alice",
        Some(sender.local.clone()),
    ));
    let agent = json!({"harness":"fixture","session_id":"review","title":"Reviewer"});
    let target = peer.listen("local", &json!({"about":"Review"}), &agent)?;
    let slot = sender.slot("local")?;
    let human = registration::local_node(&sender.state, slot, "human", "default")?
        .ok_or("Missing Human receiver")?;
    let parent = peer.send_from(
        "local",
        &json!({"to":"@self","message":"Please review"}),
        Some(agent),
        SendMode::Publish,
    )?;
    poll_listener(
        &sender.state,
        slot,
        &human,
        None,
        &sender.config.state_dir,
        |_| {},
    )?;
    let parent_id = &parent["signal_id"];
    let hub = crate::core::database::Database::open(&sender.config.state_dir.join("hub.sqlite"))?;
    assert_eq!(
        hub.execute(
            "DELETE FROM hub_signals WHERE seq=? AND acked_at_ms IS NULL",
            &[parent["seq"].clone()]
        )?,
        1
    );
    let db = &sender.state.db;
    // A retry can linger from an older receiver state. Settlement must reconcile it.
    db.execute(
        "INSERT INTO wake_retries(hub,listener_id,retry_at_ms) VALUES('local',?,1)",
        &[human["listener_id"].clone()],
    )?;
    let read_at = || -> Result<Value, String> {
        Ok(db.query(
            "SELECT acknowledged_at_ms FROM local_signals WHERE hub='local' AND signal_id=?",
            std::slice::from_ref(parent_id),
        )?[0]["acknowledged_at_ms"]
            .clone())
    };
    let history = || db.query("SELECT * FROM local_outbound_activity", &[]);
    let retries = || db.query("SELECT listener_id FROM wake_retries", &[]);
    // Fail local maintenance after the Hub has committed the reply, leaving a
    // real pending reservation and no local history/read commit.
    db.execute("CREATE TRIGGER fail_outbound BEFORE INSERT ON local_outbound_activity BEGIN SELECT RAISE(ABORT,'lost local commit'); END", &[])?;
    let args = json!({"hub":"local","to":target["listener_id"],"message":"Approved","in_reply_to":parent_id,"idempotency_key":"review"});
    let send = |args: &Value, mode| {
        sender.send_from(
            "local",
            args,
            Some(json!({"harness":"human","session_id":"default"})),
            mode,
        )
    };
    let first = send(&args, SendMode::Publish)?;
    assert!(first["maintenance_warning"].is_string());
    assert!(read_at()?.is_null());
    assert!(history()?.is_empty());
    assert_eq!(retries()?, [json!({"listener_id":human["listener_id"]})]);
    assert_eq!(
        db.query("SELECT status FROM local_sent_idempotency", &[])?,
        [json!({"status":"PENDING_PUBLISH"})]
    );
    db.execute("DROP TRIGGER fail_outbound", &[])?;
    let canonical = string(&target, "canonical_listener_id");
    assert!(peer.retire_id("local", canonical, "user")?);
    let mut compatible_alias = args.clone();
    compatible_alias["to"] = json!(format!(
        "alice/fixture#{}",
        canonical.trim_start_matches("c_")
    ));
    if legacy {
        // Reconstruct the older daemon's persisted post-commit state from the
        // real publication receipt, before local read settlement existed.
        db.execute("UPDATE local_sent_idempotency SET status='wake_accepted',seq=?,human_context=NULL WHERE signal_id=?", &[first["seq"].clone(),first["signal_id"].clone()])?;
        let set_sender = |route: &Value| {
            db.execute(
                "UPDATE local_signals SET from_listener_id=? WHERE hub='local' AND signal_id=?",
                &[route.clone(), parent_id.clone()],
            )
        };
        let original_sender = db.query(
            "SELECT from_listener_id FROM local_signals WHERE hub='local' AND signal_id=?",
            std::slice::from_ref(parent_id),
        )?[0]["from_listener_id"]
            .clone();
        assert_eq!(set_sender(&human["listener_id"])?, 1);
        assert_eq!(
            send(&args, SendMode::Publish)?["signal_id"],
            first["signal_id"]
        );
        assert!(
            read_at()?.is_null(),
            "A different sender cannot settle the parent"
        );
        assert_eq!(retries()?.len(), 1);
        assert_eq!(set_sender(&original_sender)?, 1);
    } else {
        for (field, value) in [
            ("to", json!("@self")),
            ("message", json!("Different payload")),
        ] {
            let mut changed = args.clone();
            changed[field] = value;
            let error = send(&changed, SendMode::Publish).unwrap_err();
            assert!(error.starts_with("IDEMPOTENCY_KEY_CONFLICT:"), "{error}");
        }
        assert!(read_at()?.is_null());
        assert!(history()?.is_empty());
        assert_eq!(
            db.query("SELECT status FROM local_sent_idempotency", &[])?,
            [json!({"status":"PENDING_PUBLISH"})]
        );
    }
    let recovered = if legacy {
        send(&args, SendMode::ReconcileOnly)?
    } else {
        send(&compatible_alias, SendMode::Publish)?
    };
    assert_eq!(recovered["seq"], first["seq"]);
    assert_eq!(recovered["signal_id"], first["signal_id"]);
    assert!(recovered["maintenance_warning"].is_null());
    let timestamp = read_at()?;
    assert!(timestamp.as_u64().is_some_and(|at| at > 0));
    assert!(retries()?.is_empty());
    let rows = history()?;
    if legacy {
        assert!(
            rows.is_empty(),
            "Legacy receipts must not fabricate history"
        );
    } else {
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["signal_id"], recovered["signal_id"]);
        assert_eq!(rows[0]["target_public_id"], target["listener_id"]);
        assert_eq!(rows[0]["target_harness"], "fixture");
        assert_eq!(rows[0]["target_title"], "Reviewer");
        assert_eq!(rows[0]["in_reply_to"], *parent_id);
        assert_eq!(rows[0]["parent_seq"], parent["seq"]);
        assert_eq!(rows[0]["message"], "Approved");
    }
    assert_eq!(
        send(&args, SendMode::Publish)?["signal_id"],
        recovered["signal_id"]
    );
    assert_eq!(history()?, rows);
    assert_eq!(read_at()?, timestamp);
    assert!(db.query("SELECT 1 FROM pending_hub_acks", &[])?.is_empty());
    assert_eq!(
        hub.query("SELECT seq FROM hub_signals", &[])?,
        [json!({"seq":recovered["seq"]})]
    );
    assert!(hub
        .query("SELECT 1 FROM hub_audit_log WHERE action='ack'", &[])?
        .is_empty());
    Ok(())
}

#[test]
fn outbound_activity_survives_profile_replacement_without_crossing_authority() -> Result<(), String>
{
    let (_dir, mut service) = TestService::local()?;
    let (_peer_dir, peer) = TestService::local()?;
    let start = || {
        peer.local
            .start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)
    };
    let first = start()?;
    let second = start()?;
    let endpoint = format!("http://{}", first.address);
    let other = format!("http://{}", second.address);
    let bind = |s: &mut DaemonService, url: &str, user: &str, enabled: bool| {
        s.mutate_config(|raw| {
            raw["hubs"]["work"] = json!({"url":url,"user":user,"enabled":enabled});
            Ok(())
        })?;
        s.reload_slots()
    };
    let target = peer.listen(
        "local",
        &json!({"about":"Review"}),
        &json!({"harness":"fixture","session_id":"target"}),
    )?;
    let send = |s: &mut DaemonService, message: &str| {
        s.action(
            &json!({"op":"send_signal","hub":"work","to":target["listener_id"],"message":message}),
        )
    };
    let page = |s: &mut DaemonService| {
        s.action(&json!({"op":"query_directory","mode":"activity","hub":"work"}))
    };
    bind(&mut service, &endpoint, "alice", true)?;
    send(&mut service, "First authority")?;
    let old = page(&mut service)?;
    assert_eq!(old["activity_total"], 1);
    let id = &old["activity"][0]["signal_id"];
    for (url, user, enabled) in [
        (&other, "alice", true),
        (&endpoint, "bob", true),
        (&endpoint, "alice", false),
    ] {
        bind(&mut service, url, user, enabled)?;
        let current = page(&mut service)?;
        assert_eq!(current["activity"], json!([]));
        assert_eq!(current["activity_total"], 0);
        assert_eq!(current["activity_has_any"], false);
        for op in ["read_activity_message", "copy_activity_message"] {
            assert!(service
                .action(&json!({"op":op,"hub":"work","signal_id":id}))
                .unwrap_err()
                .starts_with("LISTENER_NOT_FOUND:"));
        }
        service.action(&json!({"op":"clear_activity_history","hub":"work","signal_id":id,"activity_snapshot":current["activity_snapshot"]}))?;
        if enabled && url == &other {
            send(&mut service, "Replacement authority")?;
            let replacement = page(&mut service)?;
            let new_id = &replacement["activity"][0]["signal_id"];
            for op in [
                "clear_activity_history",
                "read_activity_message",
                "copy_activity_message",
            ] {
                assert!(service.action(&json!({"op":op,"hub":"work","signal_id":new_id,"activity_snapshot":old["activity_snapshot"]})).unwrap_err().starts_with("STALE_GENERATION:"));
            }
            service.action(&json!({"op":"clear_activity_history","bulk":true,"hub":"work","activity_snapshot":replacement["activity_snapshot"]}))?;
            assert_eq!(page(&mut service)?["activity_total"], 0);
        }
    }
    bind(&mut service, &endpoint, "alice", true)?;
    let restored = page(&mut service)?;
    let mut expected = old["activity"].clone();
    let legacy_body = &old["activity"][0]["body_generation"];
    assert_ne!(&restored["activity"][0]["body_generation"], legacy_body);
    assert!(service.action(&json!({"op":"read_activity_message","hub":"work","signal_id":id,"outbound":true,"expected_body_generation":legacy_body})).unwrap_err().starts_with("STALE_GENERATION:"));
    expected[0]["body_generation"] = restored["activity"][0]["body_generation"].clone();
    // A restored profile has no fresh directory observation yet. The stored
    // publication survives independently of its current recipient route.
    expected[0]["can_follow_up"] = json!(false);
    expected[0]["follow_up_unavailable_reason"] = json!("recipient_unavailable");
    assert_eq!(restored["activity"], expected);
    assert_eq!(restored["activity_has_any"], true);
    assert_ne!(restored["activity_snapshot"], old["activity_snapshot"]);
    assert_eq!(
        service.action(&json!({"op":"read_activity_message","hub":"work","signal_id":id}))?
            ["message"],
        "First authority"
    );
    service.action(&json!({"op":"clear_activity_history","hub":"work","signal_id":id,"activity_snapshot":restored["activity_snapshot"]}))?;
    assert_eq!(page(&mut service)?["activity_total"], 0);
    Ok(())
}

#[test]
fn oidc_activity_requires_an_established_subject_and_scopes_reply_previews() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let issuer = "http://127.0.0.1:1";
    let cache = service.config.state_dir.join("oidc-token-work.json");
    let profile = |s: &mut DaemonService, enabled: bool| {
        s.mutate_config(|raw| {
            raw["hubs"]["work"] = json!({"url":issuer,"authMode":"oidc","issuer":issuer,"clientId":"client","enabled":enabled}); Ok(())
        })?;
        s.reload_slots()
    };
    // Retained rows across account changes, including the static account whose
    // ID coincides with the unsigned OIDC slot's placeholder identity.
    let alice = format!("oidc:{issuer}|one");
    let bob = format!("oidc:{issuer}|two");
    for (id, owner, parent) in [
        ("parent", alice.as_str(), None),
        ("first", &alice, Some("parent")),
        ("second", &bob, Some("parent")),
        ("static", "none#alice", None),
    ] {
        service.state.db.execute("INSERT INTO local_outbound_activity(hub,signal_id,hub_url,principal_id,listener_id,target_public_id,target_user,target_harness,target_title,from_user,from_host_name,message,in_reply_to,created_at) VALUES('work',?,?,?,'target','target','bob','fixture','Review','alice','host',?,?, 'now')", &[json!(id),json!(issuer),json!(owner),json!(format!("Message {id}")),json!(parent)])?;
    }
    let mut previous = None;
    for (account, expected) in [
        (Some(&alice), 2),
        (None, 0),
        (Some(&bob), 1),
        (Some(&alice), 2),
    ] {
        profile(&mut service, false)?;
        let settings_hub = |service: &DaemonService, name: &str| {
            service.settings()["hubs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|hub| hub["name"] == name)
                .unwrap()
                .clone()
        };
        let work = settings_hub(&service, "work");
        assert_eq!(work["enabled"], false);
        assert_eq!(work["established"], false);
        if let Some(owner) = account {
            let record = json!({"id_token":"fixture-token","hub_endpoint":issuer,"issuer":issuer,"client_id":"client","token_sha256":super::super::identity::hash("fixture-token"),"expires_at":1,"verified_user":"alice","verified_principal_id":owner});
            crate::support::atomic_write_with_mode(
                &cache,
                record.to_string().as_bytes(),
                Some(0o600),
            )?;
        } else {
            fs::remove_file(&cache).map_err(|e| e.to_string())?;
        }
        profile(&mut service, true)?;
        let work = settings_hub(&service, "work");
        assert_eq!(work["enabled"], true);
        assert_eq!(
            work["principal_id"],
            account.map_or("none#alice", String::as_str)
        );
        assert_eq!(work["established"], account.is_some());
        assert_eq!(settings_hub(&service, "local")["established"], true);
        let query = |filter: &str| json!({"op":"query_directory","hub":"work","mode":"activity","filter":filter});
        assert!(!service.slot("work")?.auth_valid());
        for filter in ["sent", "all"] {
            let offline = service.action(&query(filter))?;
            assert_eq!(offline["activity"], json!([]));
            assert_eq!(offline["activity_total"], 0);
            assert_eq!(offline["activity_has_any"], false);
            assert!(offline["activity_bulk"]["clear_history_snapshot"].is_null());
        }
        assert!(service
            .action(&json!({"op":"read_activity_message","hub":"work","signal_id":"parent"}))
            .unwrap_err()
            .starts_with("LISTENER_NOT_FOUND:"));
        if let Some(owner) = account {
            let slot = service.slot("work")?;
            let config = slot.config.clone();
            let identity = slot.identity.clone();
            let token = sign_oidc_token(
                issuer,
                owner.split_once('|').unwrap().1,
                now_ms() / 1000 + 600,
            );
            service.reload_slots_with_login(Some(("work", &config, (token, identity))))?;
            assert!(service.slot("work")?.auth_valid());
        }
        let frame = service.action(&query("all"))?;
        assert_eq!(frame["activity_total"], expected);
        assert_eq!(frame["activity_has_any"], expected != 0);
        assert_eq!(frame["activity"].as_array().unwrap().len(), expected);
        let sent = service.action(&query("sent"))?;
        assert_eq!(sent["activity_total"], expected);
        assert_eq!(
            sent["activity_bulk"]["clear_history_snapshot"].is_string(),
            expected > 0
        );
        assert_eq!(sent["activity_supports_sent"], true);
        assert!(sent["activity_bulk"]["mark_read_snapshot"].is_null());
        let read = service
            .action(&json!({"op":"read_activity_message","hub":"work","signal_id":"parent"}));
        if account == Some(&alice) {
            assert_eq!(read?["message"], "Message parent");
            let reply = frame["activity"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["signal_id"] == "first")
                .unwrap();
            assert_eq!(reply["reply_preview"], "Message parent");
        } else {
            assert!(read.unwrap_err().starts_with("LISTENER_NOT_FOUND:"));
            assert!(frame["activity"]
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r.get("reply_preview").is_none()));
        }
        if let Some(snapshot) = previous {
            assert!(service.action(&json!({"op":"clear_activity_history","bulk":true,"hub":"work","activity_snapshot":snapshot})).unwrap_err().starts_with("STALE_GENERATION:"));
        }
        previous = Some(frame["activity_snapshot"].clone());
        if account.is_some() {
            // Credential loss can precede the next maintenance reload.
            service.slot("work")?.clear_credentials(None)?;
            assert_eq!(service.action(&query("sent"))?["activity_total"], 0);
            assert_eq!(service.snapshot()?["activity_has_any"], false);
            let clear = json!({"op":"clear_activity_history_protected","hub":"work","filter":"sent","query":"",
                "activity_snapshot":sent["activity_bulk"]["clear_history_snapshot"]});
            assert!(service
                .action(&clear)
                .unwrap_err()
                .starts_with("STALE_GENERATION:"));
        }
    }
    Ok(())
}

#[test]
fn activity_mutations_validate_selectors_and_preserve_opaque_ids() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let slot = service.slot("local")?;
    let human = crate::core::registration::local_node_id(&service.state, slot, "human", "default")?;
    for id in ["   ", "   : "] {
        service.local.rpc("js_publish", &json!({"subject":format!("cito.signal.{human}"),"data":{"to":human,"signal_id":id,"message":"Message","from":{"user":"bob","host_name":"desk"}}}), None)?;
    }
    let human_row = service
        .state
        .listener("local", &human)?
        .ok_or("Missing Human listener")?;
    poll_listener(
        &service.state,
        slot,
        &human_row,
        None,
        &service.config.state_dir,
        |_| {},
    )?;
    let query = json!({"op":"query_directory","mode":"activity","hub":"local"});
    let before = service.action(&query)?;
    assert_eq!(before["unread_count"], 2);
    let snapshot = &before["activity_snapshot"];
    for invalid in [
        json!({"op":"ack_signals","hub":"local","signal_id":"   ","ack_all":true}),
        json!({"op":"ack_signals","hub":"local","signal_ids":["   "],"ack_all":true}),
        json!({"op":"ack_signals","hub":"local","ack_all":true,"filter":"typo"}),
        json!({"op":"clear_activity_history","hub":"local","bulk":true,"filter":"typo","activity_snapshot":snapshot}),
        json!({"op":"clear_activity_history","hub":"local","signal_id":"   ","bulk":true,"activity_snapshot":snapshot}),
        json!({"op":"mark_activity_read","hub":"local","filter":"typo","query":"","activity_snapshot":before["activity_bulk"]["mark_read_snapshot"]}),
    ] {
        assert!(
            service
                .action(&invalid)
                .unwrap_err()
                .starts_with("INVALID_INPUT:"),
            "{invalid}"
        );
    }
    let unchanged = service.action(&query)?;
    assert_eq!(unchanged["activity"], before["activity"]);
    assert_eq!(unchanged["unread_count"], 2);
    assert!(service
        .state
        .db
        .query("SELECT 1 FROM pending_hub_acks", &[])?
        .is_empty());
    let row = before["activity"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["signal_id"] == "   ")
        .unwrap();
    assert_eq!(
        service.action(
            &json!({"op":"read_activity_message","hub":"local","signal_id":row["signal_id"]})
        )?["message"],
        "Message"
    );
    service.action(&json!({"op":"ack_signals","hub":"local","signal_id":row["signal_id"],"expected_row_generation":row["row_generation"]}))?;
    let after = service.action(&query)?;
    assert_eq!(after["activity_total"], 2);
    assert_eq!(after["unread_count"], 1);
    service.action(&json!({"op":"ack_signals","signal_ids":["local:   : "]}))?;
    service.action(&json!({"op":"clear_activity_history","hub":"local","signal_id":"   ","activity_snapshot":after["activity_snapshot"]}))?;
    let final_page = service.action(&query)?;
    assert_eq!(final_page["unread_count"], 0);
    assert_eq!(final_page["activity_total"], 1);
    assert_eq!(final_page["activity"][0]["signal_id"], "   : ");
    Ok(())
}

#[test]
fn human_send_preserves_the_raw_reply_id_after_source_retention() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let target = service.listen(
        "local",
        &json!({"about":"Inbox"}),
        &json!({"harness":"fixture","session_id":"target","title":"Target","cwd":""}),
    )?;
    let hub = super::super::database::Database::open(&service.config.state_dir.join("hub.sqlite"))?;
    let human = crate::core::registration::local_node_id(
        &service.state,
        service.slot("local")?,
        "human",
        "default",
    )?;
    let slot = service.slot("local")?;
    let publish = |id| {
        service.local.rpc(
        "js_publish",
        &json!({"subject":format!("cito.signal.{human}"),"data":{"signal_id":id,"to":human,"message":"Please reply","from":{"principal_id":slot.identity["principal_id"],"user":"alice","host_name":"host","harness":"fixture","listener_id":target["listener_id"]}}}),
        None,
    )
    };
    let source = publish("thread:source")?;
    let human_row = service
        .state
        .listener("local", &human)?
        .ok_or("Missing Human listener")?;
    // Keep a real local copy while independently pruning the Hub's copy.
    let pruned = publish("pruned:parent")?;
    poll_listener(
        &service.state,
        slot,
        &human_row,
        None,
        &service.config.state_dir,
        |_| {},
    )?;
    let state = service.state.clone();
    let local_acks = || {
        state.db.query("SELECT signal_id,acknowledged_at_ms FROM local_signals WHERE signal_id IN ('thread:source','pruned:parent') ORDER BY signal_id", &[])
    };
    assert_eq!(
        local_acks()?,
        [
            json!({"signal_id":"pruned:parent","acknowledged_at_ms":null}),
            json!({"signal_id":"thread:source","acknowledged_at_ms":null})
        ]
    );
    assert_eq!(
        hub.execute(
            "DELETE FROM hub_signals WHERE seq=? AND acked_at_ms IS NULL",
            &[pruned["seq"].clone()]
        )?,
        1
    );
    let mut check = |reference: &str, expected: &str| -> Result<(), String> {
        let receipt = service.action(&json!({"op":"send_signal","to":target["listener_id"],"message":"Reply","in_reply_to":reference}))?;
        let row = hub.query("SELECT json_extract(CAST(data AS TEXT),'$.in_reply_to') AS source FROM hub_signals WHERE seq=?", &[receipt["seq"].clone()])?;
        assert_eq!(row, [json!({"source":expected})]);
        Ok(())
    };
    check("local:thread:source", "thread:source")?;
    assert!(local_acks()?[1]["acknowledged_at_ms"].is_number());
    let audit_acks = || {
        hub.query(
            "SELECT COUNT(*) AS n FROM hub_audit_log WHERE action='ack'",
            &[],
        )
    };
    let before = audit_acks()?;
    check("local:pruned:parent", "pruned:parent")?;
    assert!(local_acks()?[0]["acknowledged_at_ms"].is_number());
    assert_eq!(
        audit_acks()?,
        before,
        "A pruned parent cannot be acknowledged again on the Hub"
    );
    assert!(state
        .db
        .query("SELECT 1 FROM pending_hub_acks", &[])?
        .is_empty());
    assert_eq!(
        hub.execute(
            "DELETE FROM hub_signals WHERE seq=? AND acked_at_ms IS NOT NULL",
            &[source["seq"].clone()]
        )?,
        1
    );
    check("local:thread:source", "thread:source")?;
    check("local:thread:missing", "thread:missing")?;
    check("thread:source", "thread:source")?;
    check("plain", "plain")?;
    let recipient = state
        .listener("local", string(&target, "canonical_listener_id"))?
        .unwrap();
    poll_listener(
        &state,
        service.slot("local")?,
        &recipient,
        None,
        &service.config.state_dir,
        |_| {},
    )?;
    let received = state.query_activity("all", "local", "Reply")?.rows;
    let reply = received
        .iter()
        .find(|row| row["in_reply_to"] == "pruned:parent")
        .unwrap();
    assert_eq!(reply["parent_seq"], pruned["seq"]);
    // A pre-upgrade copy has only the raw reference. Migration must not guess its sequence.
    state
        .db
        .execute("ALTER TABLE local_signals DROP COLUMN parent_seq", &[])?;
    let reopened = crate::core::state::LocalState::open(&service.config.state_dir)?;
    let rows = reopened.query_activity("all", "local", "Reply")?.rows;
    let legacy = rows
        .into_iter()
        .find(|row| row["seq"] == reply["seq"])
        .unwrap();
    assert_eq!(legacy.get("parent_seq"), Some(&Value::Null));
    assert_eq!(
        service.activity_dto(vec![legacy], &service.address_book())[0]["reply_preview"],
        "Please reply"
    );
    service.action(&json!({"op":"setup_save_hub","name":"Work","name_explicit":true,"url":"https://old.example.com","enabled":false}))?;
    service.action(&json!({"op":"setup_save_hub","name":"work","edit":true,"original_name":"Work","url":"https://new.example.com"}))?;
    let raw = "Work:review";
    let mut args = json!({"to":target["listener_id"],"message":"Raw reply","in_reply_to":raw});
    assert_eq!(
        service
            .send_from("local", &args, None, SendMode::Publish)
            .unwrap_err(),
        "INVALID_INPUT: Reply belongs to another Hub"
    );
    args["in_reply_to_is_raw"] = json!(true);
    assert!(service
        .tool("cito_send", &args, &json!({}))
        .unwrap_err()
        .contains("Unknown argument"));
    args["op"] = json!("send_signal");
    assert!(service
        .action(&args)
        .unwrap_err()
        .contains("Unknown argument"));
    args.as_object_mut().unwrap().remove("in_reply_to_is_raw");
    args["in_reply_to"] = json!(format!("signal/local:{raw}"));
    let receipt = service.action(&args)?;
    let row = hub.query("SELECT json_extract(CAST(data AS TEXT),'$.in_reply_to') AS source FROM hub_signals WHERE seq=?", &[receipt["seq"].clone()])?;
    assert_eq!(row, [json!({"source":raw})]);
    Ok(())
}

#[test]
fn human_reply_converges_local_copies_with_both_pruned_parent_receipts() -> Result<(), String> {
    use crate::core::http_boundary::{accept_test_client, read_head};

    let dir = TestDirectory(std::env::temp_dir().join(format!("cito-reply-{}", random_uuid_v4())));
    let engine = TestEngine(HubEngine::open(&dir.join("hub"))?);
    engine.pause_worker();
    let hub = super::super::database::Database::open(&dir.join("hub/hub.sqlite"))?;
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let url = format!(
        "http://{}",
        listener.local_addr().map_err(|e| e.to_string())?
    );
    let config = profile_config(
        &dir,
        json!({"hubs":{"local":{"url":"local://"},"work":{"url":url}}}),
    );
    let principal = HubClient::new("work".into(), json!({"url":url}), "alice", None).identity;
    let parents = ["parent-opt-in", "parent-legacy"];
    thread::scope(|scope| -> Result<(), String> {
        let peer = scope.spawn(|| -> Result<_, String> {
            let mut receipts = Vec::new();
            while receipts.len() < parents.len() {
                let mut stream = accept_test_client(&listener)?;
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .map_err(|e| e.to_string())?;
                let mut reader = BufReader::new(&stream);
                let head = read_head(&mut reader, 16384).map_err(|(_, e)| e)?;
                if head.target == "/health" {
                    respond(&mut stream, 200, &json!({"ok":true,"auth_mode":"none"}));
                    continue;
                }
                if head.target == "/v1/events" {
                    // The test observes events directly on the Hub subscription.
                    respond(&mut stream, 503, &json!({"ok":false}));
                    continue;
                }
                assert_eq!(head.target, "/v1/rpc");
                let mut bytes = vec![0; head.length];
                reader.read_exact(&mut bytes).map_err(|e| e.to_string())?;
                let mut request: Value =
                    serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
                let mut params = request["params"].take();
                let op = string(&request, "op");
                if op == "send_exact_reply_from_human" {
                    assert!(params["parent_seq"].is_number());
                    assert_eq!(params["pruned_parent_receipt"], true);
                    // Match v0.32.0, which ignores the new request field. The
                    // real Hub produces the legacy receipt, not this adapter.
                    if params["in_reply_to"] == parents[1] {
                        params
                            .as_object_mut()
                            .unwrap()
                            .remove("pruned_parent_receipt");
                    }
                }
                match engine.rpc(op, &params, Some(&principal)) {
                    Ok(mut result) => {
                        if op == "send_exact_reply_from_human"
                            && params["in_reply_to"] == parents[1]
                        {
                            // Expose the older Hub's wire shape at the HTTP boundary.
                            assert_eq!(
                                result.as_object_mut().unwrap().remove("delivery_hint"),
                                Some(json!("live_stream"))
                            );
                        }
                        respond(&mut stream, 200, &json!({"ok":true,"result":result}));
                        if op == "send_exact_reply_from_human" {
                            receipts.push(result);
                        }
                    }
                    Err(error) => respond(&mut stream, 400, &json!({"ok":false,"error":error})),
                }
            }
            Ok(receipts)
        });
        let mut service = TestService::open(&config, &test_plugins(vec![]))?;
        if let Some(worker) = service
            .hub_workers
            .workers
            .remove(&("work".into(), HubWorker::AutoHuman))
        {
            worker.join().unwrap();
        }
        let target = service.listen(
            "work",
            &json!({"about":"Review"}),
            &json!({"harness":"fixture","session_id":"review"}),
        )?;
        let slot = service.slot("work")?;
        let human_row = registration::local_node(&service.state, slot, "human", "default")?
            .ok_or("Missing Human listener")?;
        let human = string(&human_row, "listener_id");
        for parent in parents {
            engine.rpc("js_publish", &json!({"subject":format!("cito.signal.{human}"),"data":{"signal_id":parent,"to":human,"message":"Please reply","from":{"principal_id":principal["principal_id"],"user":"alice","host_name":"desk","harness":"fixture","listener_id":target["listener_id"]}}}), None)?;
        }
        poll_listener(
            &service.state,
            slot,
            &human_row,
            None,
            &config.state_dir,
            |_| {},
        )?;
        let local_parents = || {
            service.state.db.query(
            "SELECT signal_id,acknowledged_at_ms FROM local_signals WHERE hub='work' AND listener_id=? ORDER BY seq",
            &[json!(human)],
        )
        };
        assert_eq!(
            local_parents()?,
            parents.map(|id| json!({"signal_id":id,"acknowledged_at_ms":null}))
        );
        assert_eq!(
            hub.execute(
                "DELETE FROM hub_signals WHERE subject=? AND acked_at_ms IS NULL",
                &[json!(format!("cito.signal.{human}"))]
            )?,
            2
        );
        let events = engine.subscribe(None)?;
        for (parent, expected_hint) in parents.into_iter().zip([Some(json!("live_stream")), None]) {
            let args = json!({"to":target["listener_id"],"message":"Approved","in_reply_to":parent,"idempotency_key":parent});
            let send = || {
                service.send_from(
                    "work",
                    &args,
                    Some(json!({"harness":"human","session_id":"default"})),
                    SendMode::Publish,
                )
            };
            let reply = send()?;
            assert_eq!(reply["ok"], true);
            assert_eq!(reply.get("delivery_hint"), expected_hint.as_ref());
            assert_eq!(events.try_recv().unwrap()["type"], "signal");
            assert_eq!(send()?, reply);
            assert!(matches!(
                events.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Empty)
            ));
            assert_eq!(
                service.state.db.query(
                    "SELECT delivery_hint FROM local_sent_idempotency WHERE seq=?",
                    std::slice::from_ref(&reply["seq"])
                )?,
                [json!({"delivery_hint":expected_hint})]
            );
        }
        let receipts = peer.join().unwrap()?;
        assert_eq!(receipts[0].get("acked_at_ms"), Some(&Value::Null));
        assert!(receipts[1].get("parent_pruned_at_ms").is_none());
        let timestamps = [
            &receipts[0]["parent_pruned_at_ms"],
            &receipts[1]["acked_at_ms"],
        ];
        assert!(timestamps
            .iter()
            .all(|at| at.as_i64().is_some_and(|at| at > 0)));
        assert_eq!(
            local_parents()?,
            [
                json!({"signal_id":parents[0],"acknowledged_at_ms":timestamps[0]}),
                json!({"signal_id":parents[1],"acknowledged_at_ms":timestamps[1]}),
            ]
        );
        assert!(hub
            .query("SELECT 1 FROM hub_audit_log WHERE action='ack'", &[])?
            .is_empty());
        assert!(hub
            .query(
                "SELECT 1 FROM hub_signals WHERE acked_at_ms IS NOT NULL",
                &[]
            )?
            .is_empty());
        assert!(service
            .state
            .db
            .query("SELECT 1 FROM pending_hub_acks", &[])?
            .is_empty());
        Ok(())
    })
}

#[test]
fn legacy_host_hub_provisions_credentials_only_on_listener_edits() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let mut legacy = json!({"enabled":true,"bind":"127.0.0.1","port":0});
    fs::write(
        &service.config.config_path,
        json!({"host_hub":legacy}).to_string(),
    )
    .map_err(|e| e.to_string())?;
    service.reload_slots()?;
    let address = service.host.server.as_ref().unwrap().address;
    let check_auth = |expected: &str| {
        let outcome = probe_hub_health(&format!("http://{address}"), true);
        assert!(
            matches!(outcome, HubProbeOutcome::Healthy { ref auth_mode, .. } if auth_mode == expected),
            "{outcome:?}"
        );
    };
    assert_eq!(service.raw_config()?["host_hub"], legacy);
    check_auth("none");
    // An explicit null is not the same configuration as an absent field.
    let mut invalid = legacy.clone();
    invalid["auth_mode"] = Value::Null;
    assert!(service.sync_host_hub(&invalid).is_err());
    check_auth("none");
    service.action(&json!({"op":"set_host_hub","trust":"trusted"}))?;
    legacy["trust"] = json!("trusted");
    assert_eq!(service.raw_config()?["host_hub"], legacy);
    check_auth("none");
    service.action(&json!({"op":"set_host_hub"}))?;
    assert_eq!(service.raw_config()?["host_hub"], legacy);
    check_auth("none");
    service.action(&json!({"op":"set_host_hub","port":address.port()}))?;
    let saved = &service.raw_config()?["host_hub"];
    assert_eq!(saved["auth_mode"], "token");
    assert_eq!(saved["token"].as_str().unwrap().len(), 64);
    assert_eq!(saved["trust"], "trusted");
    assert_eq!(service.host.server.as_ref().unwrap().address, address);
    check_auth("token");
    service.sync_host_hub(&json!({"enabled":false,"token":"unused credential"}))?;
    assert!(service.host.server.is_none());
    Ok(())
}

#[test]
fn invalid_host_hub_reload_preserves_running_server() -> Result<(), String> {
    for (status, expected) in [
        (
            json!({"BackendState":"Running","Self":{"DNSName":"mac-studio.tailnet.ts.net.","TailscaleIPs":["100.64.0.2"]}}),
            Some("mac-studio.tailnet.ts.net"),
        ),
        (
            json!({"BackendState":"Running","Self":{"DNSName":"","TailscaleIPs":["fd7a:115c:a1e0::2","100.64.0.2"]}}),
            Some("100.64.0.2"),
        ),
        (
            json!({"BackendState":"Stopped","Self":{"DNSName":"offline.tailnet.ts.net."}}),
            None,
        ),
        (
            json!({"BackendState":"Running","Self":{"TailscaleIPs":["fd7a:115c:a1e0::2"]}}),
            None,
        ),
    ] {
        assert_eq!(tailscale_host_from_status(&status).as_deref(), expected);
        if status["BackendState"] == "Running" {
            let mut offline = status.clone();
            offline["Self"]["Online"] = json!(false);
            assert_eq!(tailscale_host_from_status(&offline), None);
            for magic in [false, true] {
                let mut candidate = status.clone();
                candidate["CurrentTailnet"] = json!({"MagicDNSEnabled":magic});
                candidate["Self"]["DNSName"] = json!("studio.local.");
                candidate["Self"]["TailscaleIPs"] = json!(["100.64.0.9"]);
                assert_eq!(
                    tailscale_host_from_status(&candidate).as_deref(),
                    Some("100.64.0.9")
                );
                candidate["Self"]["DNSName"] = json!("studio.tailnet.ts.net.");
                assert_eq!(
                    tailscale_host_from_status(&candidate).as_deref(),
                    Some(if magic {
                        "studio.tailnet.ts.net"
                    } else {
                        "100.64.0.9"
                    })
                );
            }
        }
    }
    let bind = "127.0.0.1";
    let (endpoint, tailscale, lan) = advertised_hub_hosts(bind);
    assert_eq!(tailscale, None);
    assert_eq!(endpoint, bind);
    assert_eq!(lan, bind);
    for bind in ["0.0.0.0", "::"] {
        let (endpoint, tailscale, lan) = advertised_hub_hosts(bind);
        assert_eq!(endpoint, tailscale.as_deref().unwrap_or(&lan));
    }
    let dir = TestDirectory(
        std::env::temp_dir().join(format!("cito-host-validation-{}", random_uuid_v4())),
    );
    let result = (|| {
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let config = test_config(&dir);
        let plugins = test_plugins(vec![]);
        let shared = Arc::new(Mutex::new(
            TestService::open(&config, &plugins)?.into_inner(),
        ));
        let _cleanup = ServiceCleanup {
            service: shared.clone(),
        };
        let result = (|| {
            let mut service = shared.lock().unwrap();
            let host = json!({"enabled":true,"bind":"127.0.0.1","port":0,"auth_mode":"token","token":"previous-token"});
            let mut committed = json!({"host_hub":host,"other":7}).to_string();
            fs::write(&config.config_path, &committed).map_err(|e| e.to_string())?;
            service.reload_slots()?;
            let address = service.host.server.as_ref().unwrap().address;
            service.reload_slots()?;
            assert_eq!(service.host.server.as_ref().unwrap().address, address);
            let rpc = |address, token: &str| -> Result<(), String> {
                let response: Value = ureq::post(&format!("http://{address}/v1/rpc"))
                    .set("Authorization", &format!("Bearer {token}"))
                    .timeout(Duration::from_secs(2))
                    .send_json(json!({"op":"kv_snapshot"}))
                    .map_err(|e| e.to_string())?
                    .into_json()
                    .map_err(|e| e.to_string())?;
                assert_eq!(response["ok"], true);
                assert!(response["result"]["entries"].is_array());
                Ok(())
            };
            let occupied = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
            let occupied_port = occupied.local_addr().map_err(|e| e.to_string())?.port();
            for (key, value) in [
                ("auth_mode", json!("invalid")),
                ("auth_mode", Value::Null),
                ("token", json!(" ")),
                ("token", json!(false)),
                ("port", json!(70000)),
                ("port", json!(-1)),
                ("bind", json!("")),
                ("bind", json!("127.0.0.1\u{0000}")),
                ("bind", json!("invalid-bind-host")),
                ("bind", json!("not:an:ip:address")),
                ("port", json!(occupied_port)),
            ] {
                let bind_failure = key == "port" && value == json!(occupied_port);
                let assert_error = |error: &str| {
                    if bind_failure {
                        let diagnostic: Value = serde_json::from_str(error)
                            .unwrap_or_else(|err| panic!("expected JSON, got {error}: {err}"));
                        assert_eq!(
                            diagnostic["error_code"], "HOST_HUB_BIND_FAILED",
                            "{diagnostic}"
                        );
                        assert!(
                            diagnostic["message"].as_str().is_some_and(|message| {
                                !message.is_empty()
                                    && !message.contains("Cannot bind host hub listener")
                            }),
                            "{diagnostic}"
                        );
                    } else {
                        assert!(error.starts_with("INVALID_INPUT:"), "{key}: {error}");
                    }
                };
                let mut invalid = host.clone();
                invalid[key] = value.clone();
                let reload = json!({"host_hub":invalid}).to_string();
                fs::write(&config.config_path, &reload).map_err(|e| e.to_string())?;
                service.reload_slots()?;
                let settings = service.settings();
                let error = settings["host_hub"]["error"].as_str().unwrap();
                assert_error(error);
                assert_eq!(settings["host_hub"]["running"], true);
                assert_eq!(settings["host_hub"]["port"], address.port());
                let invite = super::host_hub::parse_hub_invite(string(
                    &settings["host_hub"],
                    "invite_command",
                ))?;
                assert_eq!(invite["token"], "previous-token");
                assert_eq!(invite["authMode"], "token");
                assert_eq!(invite["url"], format!("http://{address}"));
                assert_eq!(service.host.server.as_ref().unwrap().address, address);
                assert_eq!(
                    fs::read(&config.config_path).map_err(|e| e.to_string())?,
                    reload.as_bytes()
                );
                rpc(address, "previous-token")?;

                // Restoring the exact applied config clears reload feedback without rebinding.
                fs::write(&config.config_path, &committed).map_err(|e| e.to_string())?;
                service.reload_slots()?;
                assert_eq!(service.settings()["host_hub"]["error"], Value::Null);
                assert_eq!(service.host.server.as_ref().unwrap().address, address);
                rpc(address, "previous-token")?;

                let mut action = json!({"op":"set_host_hub","enabled":true});
                action[key] = value;
                let error = service.action(&action).unwrap_err();
                assert_error(&error);
                assert_eq!(service.settings()["host_hub"]["error"], error);
                // An unchanged config cannot resolve a rejected UI action.
                service.reload_slots()?;
                assert_eq!(service.settings()["host_hub"]["error"], error);
                assert_eq!(
                    fs::read(&config.config_path).map_err(|e| e.to_string())?,
                    committed.as_bytes()
                );
                assert_eq!(service.host.server.as_ref().unwrap().address, address);
                rpc(address, "previous-token")?;
            }

            // A valid external edit supersedes the reload/action error without
            // abandoning the current socket or its working credentials.
            let mut valid = host.clone();
            valid["port"] = json!(address.port());
            committed = json!({"host_hub":valid,"other":7}).to_string();
            fs::write(&config.config_path, &committed).map_err(|e| e.to_string())?;
            service.reload_slots()?;
            assert_eq!(service.settings()["host_hub"]["error"], Value::Null);
            assert_eq!(service.host.server.as_ref().unwrap().address, address);
            rpc(address, "previous-token")?;

            // An unchanged profile still has to recover a listener that has exited.
            let stopped = service.host.server.as_ref().unwrap();
            stopped.shutdown();
            assert!(!stopped.is_running());
            assert_eq!(service.settings()["host_hub"]["running"], false);
            assert!(TcpStream::connect(address).is_err());
            service.reload_slots()?;
            assert!(service.host.server.as_ref().unwrap().is_running());
            assert_eq!(service.settings()["host_hub"]["running"], true);
            rpc(address, "previous-token")?;

            // Port zero defers endpoint validation until the new socket is bound.
            let mut duplicate = service.raw_config()?;
            duplicate["hubs"] =
                json!({"a":{"url":"http://127.0.0.1:1"},"b":{"url":"http://127.0.0.1:1"}});
            let duplicate = duplicate.to_string();
            fs::write(&config.config_path, &duplicate).map_err(|e| e.to_string())?;
            // A rejected candidate must not tear down even an existing connection.
            let mut pending = TcpStream::connect(address).map_err(|e| e.to_string())?;
            pending
                .set_read_timeout(Some(Duration::from_secs(2)))
                .map_err(|e| e.to_string())?;
            pending
                .write_all(b"GET /health HTTP/1.1\r\n")
                .map_err(|e| e.to_string())?;
            let result =
                service.action(&json!({"op":"set_host_hub","port":0,"token":"uncommitted-token"}));
            assert_eq!(result.unwrap_err(), host_hub::duplicate_hub_error("a"));
            write!(pending, "Host: {address}\r\n\r\n").map_err(|e| e.to_string())?;
            assert_eq!(
                crate::plugins::read_http_response(&mut pending)?.status,
                200
            );
            assert_eq!(
                fs::read_to_string(&config.config_path).map_err(|e| e.to_string())?,
                duplicate
            );
            fs::write(&config.config_path, &committed).map_err(|e| e.to_string())?;
            assert_eq!(service.host.server.as_ref().unwrap().address, address);
            rpc(address, "previous-token")?;

            // Updating credentials keeps the bound socket but retires its old workers.
            let revision = service.snapshot()?["directory_revision"].clone();
            service.action(
                &json!({"op":"set_host_hub","port":address.port(),"token":"--replacement=token"}),
            )?;
            assert_eq!(service.host.server.as_ref().unwrap().address, address);
            assert_ne!(service.snapshot()?["directory_revision"], revision);
            let hosted = &service.settings()["host_hub"];
            for key in ["invite_command", "lan_invite_command"] {
                let invite = super::host_hub::parse_hub_invite(string(hosted, key))?;
                assert_eq!(invite["token"], "--replacement=token");
                rpc(address, string(&invite, "token"))?;
            }
            let rejected = ureq::post(&format!("http://{address}/v1/rpc"))
                .set("Authorization", "Bearer previous-token")
                .timeout(Duration::from_secs(2))
                .send_json(json!({"op":"kv_snapshot"}));
            assert!(matches!(rejected, Err(ureq::Error::Status(401, _))));

            // Trust changes must preserve not just the address but an accepted connection.
            let mut pending = TcpStream::connect(address).map_err(|e| e.to_string())?;
            pending
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            pending.write_all(b"GET /health HTTP/1.1\r\n").unwrap();
            let local = service.slot("local")?.clone();
            let mut expected = service.raw_config()?["host_hub"].clone();
            expected["trust"] = json!("trusted");
            service.action(&json!({"op":"set_host_hub","target":"trust","trust":"trusted"}))?;
            assert_eq!(service.raw_config()?["host_hub"], expected);
            assert_eq!(local.route_trust(), crate::core::config::HubTrust::Trusted);
            write!(pending, "Host: {address}\r\n\r\n").unwrap();
            assert_eq!(
                crate::plugins::read_http_response(&mut pending)?.status,
                200
            );
            for key in ["invite_command", "lan_invite_command"] {
                let invite = service.settings()["host_hub"][key]
                    .as_str()
                    .unwrap()
                    .to_owned();
                assert!(!invite.contains("--trust"));
                assert!(super::host_hub::parse_hub_invite(&invite)?
                    .get("trust")
                    .is_none());
            }

            // Saving the current port still sends an explicit settings acknowledgement.
            let ui = Arc::new(UiMailbox::default());
            service.companion.mailbox = Some(ui.clone());
            for open in [false, true] {
                if open {
                    drop(service);
                    http_actions::dispatch_action(
                        &shared,
                        &json!({"op":"open_settings","hub":"local"}),
                        None,
                    )?;
                    service = shared.lock().unwrap();
                }
                let mut settings = service.settings();
                if !open {
                    let fields = settings.as_object_mut().unwrap();
                    assert!(fields.remove("channels").is_some());
                    assert!(fields.remove("channel_inventory_status").is_some());
                }
                service.action(
                    &json!({"op":"set_host_hub","port":address.port(),"request_id":"save-port"}),
                )?;
                let mut frames = ui.pending.lock().map_err(|e| e.to_string())?;
                let receipt = frames
                    .drain(..)
                    .find_map(|(_, bytes)| {
                        let frame: Value = serde_json::from_slice(&bytes).unwrap();
                        (frame["op"] == "settings" && frame["request_id"] == "save-port")
                            .then_some(frame)
                    })
                    .expect("missing host settings acknowledgement");
                assert_eq!(receipt["ok"], true);
                assert_eq!(receipt["settings"], settings);
            }

            // Port zero requests a distinct listener while the old socket is still held.
            let previous = service.snapshot()?["directory_revision"].clone();
            service.action(&json!({"op":"set_host_hub","port":0}))?;
            assert_ne!(service.snapshot()?["directory_revision"], previous);
            let replacement = service.host.server.as_ref().unwrap().address;
            assert_ne!(replacement, address);
            rpc(replacement, "--replacement=token")?;
            fs::write(
                &config.config_path,
                json!({"host_hub":{"enabled":false}}).to_string(),
            )
            .map_err(|e| e.to_string())?;
            service.reload_slots()?;
            assert!(service.host.server.is_none());
            assert!(TcpStream::connect(replacement).is_err());
            Ok(())
        })();
        result
    })();
    result
}
#[test]
fn packaged_app_resolves_ui_and_honors_overrides() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-ui-layout-{}", random_uuid_v4())));
    let root = dir.join("Cito.app/Contents");
    fs::create_dir_all(root.join("Helpers")).map_err(|e| e.to_string())?;
    let bin = root.join("Helpers/cito-ui");
    fs::write(&bin, "").map_err(|e| e.to_string())?;
    assert_eq!(resolve_ui_binary(&root, None), Some(bin));
    let override_bin = dir.join("custom-ui");
    fs::write(&override_bin, "").map_err(|e| e.to_string())?;
    assert_eq!(
        resolve_ui_binary(&root, Some(override_bin.clone())),
        Some(override_bin)
    );
    Ok(())
}
#[test]
fn config_publication_follows_dangling_and_relative_symlinks() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-boundary-{}", random_uuid_v4())));
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let target = dir.join("managed.json");
    fs::write(&target, "{}").map_err(|e| e.to_string())?;
    let config = test_config(&dir);
    std::os::unix::fs::symlink(&target, &config.config_path).map_err(|e| e.to_string())?;
    let plugins = test_plugins(vec![]);
    let service = TestService::open(&config, &plugins)?;
    // Publication must follow a dangling symlink instead of replacing it.
    fs::remove_file(&target).map_err(|e| e.to_string())?;
    service.mutate_config(|value| {
        value["user"] = json!("bob");
        Ok(())
    })?;
    assert!(fs::symlink_metadata(&config.config_path)
        .map_err(|e| e.to_string())?
        .file_type()
        .is_symlink());
    let stored: Value =
        serde_json::from_str(&fs::read_to_string(&target).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    assert_eq!(stored["user"], "bob");
    // Resolve directory symlinks before interpreting a relative parent.
    fs::remove_file(&config.config_path).map_err(|e| e.to_string())?;
    fs::create_dir_all(dir.join("real/sub")).map_err(|e| e.to_string())?;
    std::os::unix::fs::symlink("real/sub", dir.join("linkdir")).map_err(|e| e.to_string())?;
    std::os::unix::fs::symlink("linkdir/../settings.json", &config.config_path)
        .map_err(|e| e.to_string())?;
    assert!(!dir.join("real/settings.json").exists());
    service.mutate_config(|value| {
        value["user"] = json!("charlie");
        Ok(())
    })?;
    let stored: Value =
        serde_json::from_str(&fs::read_to_string(&config.config_path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    assert_eq!(stored["user"], "charlie");
    assert!(dir.join("real/settings.json").is_file());
    assert!(!dir.join("settings.json").exists());
    assert!(fs::symlink_metadata(&config.config_path)
        .map_err(|e| e.to_string())?
        .file_type()
        .is_symlink());
    Ok(())
}

#[test]
fn activity_sender_placement_survives_upgrade_from_version_seven() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let target = service.listen(
        "local",
        &json!({"about":"Inbox"}),
        &json!({"harness":"fixture","session_id":"target"}),
    )?;
    let id = string(&target, "canonical_listener_id");
    let slot = service.slot("local")?;
    let listener = service.state.listener("local", id)?.unwrap();
    let receive = || {
        poll_listener(
            &service.state,
            slot,
            &listener,
            None,
            &service.config.state_dir,
            |_| {},
        )
    };
    let reply = |message, host: Option<&str>, name| {
        slot.rpc(
            "send_reply_from_human",
            &json!({"to":id,"message":message,"host_id":host,"host_name":name}),
        )
    };
    reply("legacy", None, "mail")?;
    receive()?;
    // An otherwise complete v7 store must not skip the additive migration.
    let db = &service.state.db;
    db.execute(
        "ALTER TABLE local_signals DROP COLUMN from_host_id; PRAGMA user_version=7",
        &[],
    )?;
    for _ in 0..2 {
        let reopened = LocalState::open(&service.config.state_dir)?;
        assert_eq!(
            reopened.db.query("PRAGMA user_version", &[])?[0]["user_version"],
            8
        );
    }
    let server =
        service
            .local
            .start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
    let sent: Value = ureq::post(&format!("http://{}/mcp", server.address))
        .timeout(Duration::from_secs(3))
        .send_json(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"cito_send","arguments":{"to":id,"message":"hosted"}}}))
        .unwrap().into_json().unwrap();
    assert_eq!(sent["result"]["structuredContent"]["ok"], true, "{sent}");
    reply("channel", None, "mail")?;
    reply("physical", Some("laptop-a"), "Hub")?;
    receive()?;
    let mut page =
        service.action(&json!({"op":"query_directory","mode":"activity","filter":"all"}))?;
    project_companion_frame(&mut page, &service.config.home_dir);
    let mut senders = json!({});
    for row in page["activity"].as_array().unwrap() {
        let mut sender = json!({});
        for key in ["from_host_id", "from_host_name", "from_harness"] {
            sender[key] = row[key].clone();
        }
        senders[string(row, "message")] = sender;
    }
    // Swift replays these exact projection fields through the Inbox store and reader.
    let expected: Value =
        serde_json::from_str(include_str!("../../../tests/activity-senders.json")).unwrap();
    assert_eq!(senders, expected);
    Ok(())
}

#[test]
fn session_and_activity_projections_do_not_expose_ownership_secrets() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    // Local state contains ownership secrets; every exported session/activity
    // row must cross the DTO projection even in lightweight status updates.
    let active = service.state.active()?;
    assert!(!active.is_empty());
    let snapshot = service.snapshot()?;
    let listeners = snapshot["listeners"].as_array().unwrap();
    assert!(!listeners.is_empty());
    for row in listeners {
        assert!(row.get("owner_token").is_none());
        assert!(row.get("dispatcher_token").is_none());
        assert!(row.get("hub_url").is_none());
        assert_eq!(row["is_self_principal"], true);
        assert_eq!(row["can_set_scope"], false);
        for control in ["can_pin", "can_rename", "can_stop"] {
            assert_eq!(row[control], row["harness"] != "human", "{row}");
        }
    }
    for hubs in [&snapshot["hubs"], &snapshot["settings"]["hubs"]] {
        let hub = hubs
            .as_array()
            .unwrap()
            .iter()
            .find(|hub| hub["name"] == "local")
            .unwrap();
        assert_eq!(hub["is_builtin"], true);
        assert_eq!(hub["supports_workspace_scope"], false);
        assert_eq!(hub["human_can_set_scope"], false);
        assert_eq!(hub["can_login"], false);
    }
    let row = &active[0];
    let signal = json!({"signal_id":"dto-signal","target_generation":row["binding_generation"],"from":{"principal_id":row["principal_id"],"user":"alice","host_name":"desktop"},"message":"hello"});
    service.state.admit(
        "local",
        row,
        &signal,
        1,
        "2026-01-01T00:00:00Z",
        now_ms() + 60_000,
        &Value::Null,
    )?;
    assert!(
        service
            .state
            .db
            .query("SELECT * FROM wake_retries", &[])?
            .is_empty(),
        "Human admission must not schedule wake work"
    );
    // Clear must also reconcile a retained legacy retry row.
    service.state.db.execute(
        "INSERT INTO wake_retries VALUES('local',?,0)",
        &[row["listener_id"].clone()],
    )?;
    service.state.db.execute(
        "UPDATE local_signals SET dispatcher_token='secret-dispatcher'",
        &[],
    )?;
    let snapshot = service.snapshot()?;
    let activity = &snapshot["activity"];
    assert!(!activity.as_array().unwrap().is_empty());
    assert!(!activity.to_string().contains("secret-dispatcher"));
    assert!(activity[0].get("dispatcher_token").is_none());
    assert_eq!(activity[0]["message"], "hello");
    assert!(
        activity[0]["can_reply"].is_boolean(),
        "Activity DTOs retain reply authority"
    );
    let cleared = service
        .action(&json!({"op":"clear_activity_history","hub":"local","signal_id":"dto-signal","activity_snapshot":snapshot["activity_snapshot"]}))?;
    assert_eq!(cleared["committed"], true);
    assert!(service
        .state
        .db
        .query("SELECT * FROM wake_retries", &[])?
        .is_empty());
    Ok(())
}

#[test]
fn companion_auth_diagnostics_preserve_authored_text() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let authored = "Review invalid_grant and bearer token required";
    service.listen(
        "local",
        &json!({"title":authored,"about":authored}),
        &json!({"harness":"fixture","session_id":"review"}),
    )?;
    let human = service
        .state
        .active()?
        .into_iter()
        .find(|row| row["harness"] == "human")
        .unwrap();
    let signal = json!({"signal_id":"review","from":{"principal_id":human["principal_id"],"user":"alice","host_name":"desktop"},"message":authored});
    assert!(service.state.admit(
        "local",
        &human,
        &signal,
        1,
        "2026-01-01T00:00:00Z",
        now_ms() + 60_000,
        &Value::Null
    )?);
    for (raw, recovery) in [
        (
            "UNAUTHORIZED: bearer token required",
            "Check the Hub access settings in Settings → Hubs & Network.",
        ),
        ("invalid_grant", "Sign in to this Hub again in Cito."),
    ] {
        service.set_hub_error("local", raw.into(), false);
        let mut snapshot = service.snapshot()?;
        assert_eq!(snapshot["hubs"][0]["error"], raw);
        project_companion_frame(&mut snapshot, &service.config.home_dir);
        for hub in [&snapshot["hubs"][0], &snapshot["settings"]["hubs"][0]] {
            assert_eq!(hub["error"], recovery);
        }
        let agent = snapshot["listeners"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["session_id"] == "review")
            .unwrap();
        assert_eq!(agent["title"], authored);
        assert_eq!(agent["about"], authored);
        assert_eq!(snapshot["activity"][0]["message"], authored);
    }
    Ok(())
}

#[test]
fn directory_warnings_keep_hub_labels_and_only_sanitize_companion_copy() -> Result<(), String> {
    let (dir, mut service) = TestService::local()?;
    let engine = TestEngine(HubEngine::open(&dir.join("protected"))?);
    let server = engine.start_server(
        "127.0.0.1",
        0,
        HubAuth::new("token", Some("fixture".into()), None, None)?,
    )?;
    service.mutate_config(|raw| {
        raw["hubs"]["work"] = json!({"url":format!("http://{}", server.address),"authMode":"none"});
        Ok(())
    })?;
    let mailbox = Arc::new(UiMailbox::default());
    service.companion.mailbox = Some(mailbox.clone());
    let receipt = service.action(&json!({"op":"query_directory","request_id":"search"}))?;
    assert_eq!(
        receipt["warnings"],
        json!(["work: UNAUTHORIZED: bearer token required"])
    );
    assert!(!mailbox.pending.lock().unwrap().is_empty());
    let frame: Value = serde_json::from_slice(&mailbox.next().unwrap()).unwrap();
    assert_eq!(frame["request_id"], "search");
    assert!(receipt.get("query_outcome").is_none());
    assert_eq!(frame["query_outcome"]["status"], "partial");
    assert!(frame["hub_outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|outcome| { outcome["hub"] == "work" && outcome["status"] == "auth_required" }));
    assert_eq!(
        frame["warnings"],
        json!(["work: Check the Hub access settings in Settings → Hubs & Network."])
    );
    Ok(())
}

#[test]
fn implicit_send_enrollment_requires_an_open_caller() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-send-caller-{}", random_uuid_v4())));
    let config = profile_config(&dir, json!({}));
    let script = dir.join("fixture.py");
    fs::write(&script, r#"
import json, pathlib, sys

request = json.loads(sys.stdin.readline())
result = dict(ok=True)
if request['op'] == 'resolve_caller':
    if request['require_open'] and pathlib.Path(__file__).with_suffix('.closed').exists():
        result = dict(ok=False, error_code='SESSION_NOT_OPEN', message='Fixture session is closed')
    else:
        result['caller'] = dict(harness='fixture', session_id='sender', title='Fixture sender', cwd='')
print(json.dumps(result))
"#).map_err(|e| e.to_string())?;
    let mut service = TestService::open(
        &config,
        &test_plugins(vec![crate::plugins::PluginDescriptor {
            kind: "agent-harness".into(),
            ..script_plugin(&dir, &script)
        }]),
    )?;
    let marker = script.with_extension("closed");
    let args = json!({"to":"@self","message":"Hello"});
    let meta = json!({"expected_harness":"fixture"});
    let sender = |service: &TestService| {
        crate::core::registration::local_node(
            &service.state,
            service.slot("local")?,
            "fixture",
            "sender",
        )
    };

    fs::write(&marker, "").map_err(|e| e.to_string())?;
    assert_eq!(
        service
            .caller(&meta, false)?
            .ok_or("Missing permissive caller")?["session_id"],
        "sender"
    );
    let result = service.tool("cito_send", &args, &meta);
    assert!(
        matches!(&result, Err(error) if error.starts_with("SESSION_NOT_OPEN:")),
        "{result:?}"
    );
    assert!(sender(&service)?.is_none());

    fs::remove_file(&marker).map_err(|e| e.to_string())?;
    // An existing binding on a second device is still the same session.
    let other = LocalState::open(&dir.join("other"))?;
    let binding = registration::register_endpoint(
        &other,
        service.slot("local")?,
        "other",
        &json!({"about":"Sender"}),
        &json!({"harness":"fixture","session_id":"sender","title":"Sender"}),
    )?;
    let self_send = json!({"to":binding["listener_id"],"message":"Loop"});
    let error = service.tool("cito_send", &self_send, &meta).unwrap_err();
    assert!(error.starts_with("SELF_SEND_FORBIDDEN:"), "{error}");
    assert!(sender(&service)?.is_none());
    assert_eq!(service.tool("cito_send", &args, &meta)?["ok"], true);
    assert_eq!(
        sender(&service)?.ok_or("Missing enrolled sender")?["status"],
        "ACTIVE"
    );

    // A caller with an existing binding does not need another open check.
    fs::write(&marker, "").map_err(|e| e.to_string())?;
    assert_eq!(service.tool("cito_send", &args, &meta)?["ok"], true);
    Ok(())
}

#[test]
fn send_receipt_survives_wake_maintenance_failure() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    service.state.db.execute("DROP TABLE wake_retries", &[])?;
    let sent = service.tool("cito_send", &json!({"to":"@self","message":"committed despite maintenance failure","idempotency_key":"maintenance"}), &json!({}))?;
    assert_eq!(sent["ok"], true);
    assert!(sent["signal_id"].as_str().unwrap().contains("sig_"));
    assert!(sent["maintenance_warning"].is_string(), "{sent}");
    let reservation = service
        .state
        .db
        .query("SELECT * FROM local_sent_idempotency", &[])?;
    assert_eq!(reservation.len(), 1);
    assert_eq!(reservation[0]["status"], "wake_accepted");
    service.state.db.execute("CREATE TABLE wake_retries(hub TEXT NOT NULL,listener_id TEXT NOT NULL,retry_at_ms INTEGER NOT NULL,PRIMARY KEY(hub,listener_id))", &[])?;
    Ok(())
}

#[test]
fn loopback_auth_precedes_dispatch_and_never_reaches_mcp_callers() -> Result<(), String> {
    let (dir, mut service) = TestService::local()?;
    let script = dir.join("caller.py");
    fs::write(
        &script,
        r#"import json, pathlib, sys
request = json.load(sys.stdin)
if request['op'] == 'resolve_caller':
    pathlib.Path(__file__).with_name('received.json').write_text(json.dumps(request))
print(json.dumps(dict(ok=True, caller=dict(harness='fixture',session_id='default'))))
"#,
    )
    .unwrap();
    service.plugins.plugins.push(script_plugin(&dir, &script));
    let (endpoint, auth) = http_endpoint(&service.config)?;
    let shared = Arc::new(Mutex::new(service.into_inner()));
    let _cleanup = ServiceCleanup {
        service: shared.clone(),
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let post = |path: &str, header: &str, body: &Value| -> Result<(u16, Value), String> {
        let mut client = TcpStream::connect(address).unwrap();
        let body = body.to_string();
        write!(client,"POST {path} HTTP/1.1\r\nHost: {address}\r\n{header}X-Sample: retained\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
        client.shutdown(std::net::Shutdown::Write).unwrap();
        http_actions::handle_http(
            crate::core::http_boundary::accept_test_client(&listener)?,
            shared.clone(),
            &endpoint,
        );
        let response = crate::plugins::read_http_response(&mut client)?;
        Ok((
            response.status,
            serde_json::from_str(&response.body).unwrap(),
        ))
    };
    let call = |params: Value| json!({"jsonrpc":"2.0","id":"request","method":"tools/call","params":params});
    let valid = call(json!({"name":"cito_status","_meta":{"expected_harness":"fixture"}}));
    for header in ["", "X-Cito-Daemon-Secret: wrong\r\n"] {
        for path in ["/ui", "/action", "/control"] {
            assert_eq!(post(path, header, &json!({"op":"open_menu"}))?.0, 401);
        }
        assert_eq!(post("/mcp", header, &valid)?.0, 401);
        assert!(!shared.lock().unwrap().companion.menu_open);
        assert!(!dir.join("received.json").exists());
    }
    for params in [
        json!({"name":"unknown"}),
        json!({"name":"cito_find","arguments":{"limit":0}}),
        json!({"name":"cito_find","arguments":null}),
        json!({"name":"cito_listen"}),
        json!({"name":"cito_find","_meta":1}),
        json!([]),
    ] {
        let (status, response) = post("/mcp", &auth, &call(params))?;
        assert_eq!(status, 200);
        assert_eq!(response["id"], "request");
        assert_eq!(response["error"]["code"], -32602, "{response}");
        assert!(response.get("result").is_none());
    }
    let (status, response) = post("/mcp", &auth, &valid)?;
    assert_eq!(status, 200);
    assert_eq!(response["result"]["isError"], false, "{response}");
    let request: Value =
        serde_json::from_slice(&fs::read(dir.join("received.json")).unwrap()).unwrap();
    assert_eq!(request["meta"]["headers"]["x-sample"], "retained");
    assert!(!request
        .to_string()
        .contains(crate::plugins::LOOPBACK_AUTH_HEADER));
    assert_eq!(post("/control", &auth, &json!({"op":"open_menu"}))?.0, 200);
    assert!(shared.lock().unwrap().companion.menu_open);
    Ok(())
}

#[test]
fn local_http_enforces_host_origin_content_type_and_framing() -> Result<(), String> {
    use std::io::Write;
    let (_dir, service) = TestService::local()?;
    let shared = Arc::new(Mutex::new(service.into_inner()));
    let _cleanup = ServiceCleanup {
        service: shared.clone(),
    };
    {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let address = listener.local_addr().map_err(|e| e.to_string())?;
        let other_port = if address.port() == 1 { 2 } else { 1 };
        let (endpoint, auth) = http_endpoint(&shared.lock().unwrap().config)?;
        let endpoint = Arc::new(endpoint);
        for (method, headers, status) in [
            ("GET /health?detail=true", format!("Host: {address}\r\n"), 200),
            ("GET /absent",format!("Host: {address}\r\n"),404),
            ("POST /mcp?truncated",format!("Host: {address}\r\nContent-Type: application/json\r\n"),400),
            (
                "GET /health",
                format!("Host: {address}\r\nOrigin: http://{address}\r\n"),
                200,
            ),
            (
                "GET /health",
                format!("Host: {address}\r\nOrigin: http://127.0.0.1:{other_port}\r\n"),
                403,
            ),
            (
                "GET /health",
                format!("Host: attacker.example:{}\r\n", address.port()),
                403,
            ),
            (
                "POST /mcp",
                format!("Host: {address}\r\nContent-Type: text/plain\r\n"),
                415,
            ),
            ("POST /mcp", format!("Host: {address}\r\nContent-Type: application/json\r\n"), 200),
            ("POST /mcp", format!("Host: {address}\r\nContent-Type: application/json\r\nOrigin: http://127.0.0.1:{other_port}\r\n"), 403),
            ("POST /mcp", format!("Host: attacker.example:{}\r\nContent-Type: application/json\r\n", address.port()), 403),
        ] {
            let service = shared.clone();
            let mut client = TcpStream::connect(address).map_err(|e| e.to_string())?;
            let stream = crate::core::http_boundary::accept_test_client(&listener)?;
            let body = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}).to_string();
            let sent = if method.starts_with("GET") || method.ends_with("?truncated") { "" } else { &body };
            let auth = if method.starts_with("GET /health") { "" } else { &auth };
            write!(client, "{method} HTTP/1.1\r\n{headers}{auth}Content-Length: {}\r\n\r\n{sent}",body.len()).map_err(|e| e.to_string())?;
            client.shutdown(std::net::Shutdown::Write).map_err(|e|e.to_string())?;
            // Queue the fixture's complete request before an early rejection can close the socket.
            let endpoint = endpoint.clone();
            let worker = test_worker(move || {
                super::http_actions::handle_http(stream, service, &endpoint)
            });
            // Read the declared frame, not transport EOF: early request rejection
            // may close unread request bytes after delivering its complete response.
            let response = crate::plugins::read_http_response(&mut client)?;
            worker.join().map_err(|_| "HTTP worker panicked")?;
            assert_eq!(response.status, status, "{}", response.body);
            let _: Value = serde_json::from_str(&response.body).map_err(|e|e.to_string())?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct HttpAttributionTrace {
    lookups: usize,
    requests: Vec<(Option<u64>, usize)>,
}

thread_local! {
    static HTTP_ATTRIBUTION_TRACE: std::cell::RefCell<Option<HttpAttributionTrace>> = const { std::cell::RefCell::new(None) };
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) fn observe_http_peer_lookup() {
    HTTP_ATTRIBUTION_TRACE.with_borrow_mut(|trace| {
        if let Some(trace) = trace {
            trace.lookups += 1;
        }
    });
}

pub(super) fn observe_http_attribution(pid: Option<&Value>) {
    HTTP_ATTRIBUTION_TRACE.with_borrow_mut(|trace| {
        if let Some(trace) = trace {
            trace
                .requests
                .push((pid.and_then(Value::as_u64), trace.lookups));
        }
    });
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn local_http_resolves_each_eligible_request_once_even_on_a_transferred_connection(
) -> Result<(), String> {
    let (_dir, service) = TestService::local()?;
    let shared = Arc::new(Mutex::new(service.into_inner()));
    let _cleanup = ServiceCleanup {
        service: shared.clone(),
    };
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let (endpoint, auth) = http_endpoint(&shared.lock().unwrap().config)?;
    let mut previous_pid = None;
    for scenario in [
        "explicit",
        "find",
        "transfer",
        "shared",
        "fragmented_header",
        "fragmented_reused_body",
    ] {
        // A separate process is necessary: the daemon deliberately excludes its own PID.
        let mut command = std::process::Command::new("python3");
        command.args([
            "-c",
            r#"
import http.client, json, os, sys, time, traceback
conn = http.client.HTTPConnection("127.0.0.1", int(sys.argv[1]), timeout=5)
conn.auto_open = False
conn.connect()

def request(request_id, scenario=None):
    name = "cito_find" if scenario == "find" else "cito_status"
    meta = {"_http_client": 1}
    if scenario == "explicit":
        meta["pid"] = os.getpid()
    body = json.dumps({"jsonrpc": "2.0", "id": request_id, "method": "tools/call",
                       "params": {"name": name, "_meta": meta}})
    headers = {"Content-Type": "application/json", **dict([os.environ['AUTH'].strip().split(': ')])}
    if scenario and scenario != "shared":
        headers["Connection"] = "close"
    conn.request("POST", "/mcp", body, headers)
    response = conn.getresponse()
    assert response.status == 200 and json.load(response)["id"] == request_id
    connection = response.getheader("Connection")
    assert connection == ("close" if scenario else "keep-alive"), (sys.argv[2], request_id, connection)

try:
    scenario = sys.argv[2]
    if scenario.startswith('fragmented_'):
        if scenario == 'fragmented_header':
            prefix, fragment = b'GET /health HTTP/1.1\r\n', b'Host: '
        else:
            request(0)
            # Idle wait does not consume the second frame's budget.
            time.sleep(0.45)
            prefix, fragment = (f'POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{sys.argv[1]}\r\n{os.environ["AUTH"]}Content-Type: application/json\r\nContent-Length: 40\r\n\r\n'.encode(), b'{')
        conn.send(prefix)
        time.sleep(0.25)
        conn.send(fragment)
        conn.sock.settimeout(0.32)
        response = http.client.HTTPResponse(conn.sock); response.begin()
        assert response.status == 400 and 'error' in json.load(response)
        print(os.getpid(), flush=True)
        sys.exit(0)
    for request_id in range(3):
        request(request_id)
    print(os.getpid(), flush=True)
    if scenario in ("transfer", "shared"):
        # Release the child only after the parent has chosen whether to keep its FD.
        ready, release = os.pipe()
        child = os.fork()
        if child == 0:
            try:
                os.close(release)
                assert os.read(ready, 1) == b"\x01"
                os.close(ready)
                request(3, scenario)
            except BaseException:
                traceback.print_exc()
                os._exit(1)
            os._exit(0)
        os.close(ready)
        try:
            if scenario == "transfer":
                conn.close()
            os.write(release, b"\x01")
        finally:
            os.close(release)
            _, status = os.waitpid(child, 0)
        assert os.waitstatus_to_exitcode(status) == 0
        print(child)
    else:
        request(3, scenario)
finally:
    conn.close()
"#,
            &port.to_string(),
            scenario,
        ]);
        let path = std::env::var_os("PATH").ok_or("Missing PATH for the HTTP peer fixture")?;
        command
            .env_clear()
            .env("PATH", path)
            .env("AUTH", &auth)
            .stdin(std::process::Stdio::null());
        command
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let peer = test_worker(move || {
            crate::support::run_command_with_timeout(command, Duration::from_secs(8))
        });
        let accepted = crate::core::http_boundary::accept_test_client(&listener);
        HTTP_ATTRIBUTION_TRACE
            .with_borrow_mut(|trace| *trace = Some(HttpAttributionTrace::default()));
        if let Ok(stream) = accepted {
            super::http_actions::handle_http(stream, shared.clone(), &endpoint);
        }
        let trace = HTTP_ATTRIBUTION_TRACE
            .with_borrow_mut(Option::take)
            .unwrap();
        let output = peer
            .join()
            .map_err(|_| "HTTP peer worker panicked")??
            .ok_or("HTTP peer timed out")?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let pids = String::from_utf8_lossy(&output.stdout)
            .split_whitespace()
            .map(str::parse::<u64>)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        // Each entry pairs the attributed PID with the cumulative peer lookup count.
        if scenario.starts_with("fragmented_") {
            assert_eq!(
                trace.requests.len(),
                usize::from(scenario == "fragmented_reused_body")
            );
            continue;
        }
        let fourth = match (scenario, pids.as_slice()) {
            ("transfer", [parent, child]) if parent != child => (Some(*child), 4),
            ("shared", [parent, child]) if parent != child => (None, 4),
            ("explicit" | "find", [_]) => (None, 3),
            _ => return Err(format!("Unexpected fixture PIDs for {scenario}: {pids:?}")),
        };
        let pid = Some(pids[0]);
        assert_ne!(previous_pid, pid);
        assert_eq!(
            trace.requests,
            [(pid, 1), (pid, 2), (pid, 3), fourth],
            "{scenario}"
        );
        previous_pid = pid;
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
#[test]
fn local_http_keeps_endpoint_hints_separate_from_peer_attribution() -> Result<(), String> {
    use std::io::Write;
    let (_dir, service) = TestService::local()?;
    let (endpoint, auth) = http_endpoint(&service.config)?;
    let service = Arc::new(Mutex::new(service.into_inner()));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let bound = listener.local_addr().map_err(|e| e.to_string())?;
    for pid in [None, Some(std::process::id())] {
        let mut client = std::net::TcpStream::connect(bound).map_err(|e| e.to_string())?;
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .map_err(|e| e.to_string())?;
        let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "name":"cito_status", "_meta":{"endpoint_pid":pid,"_http_client":1}
        }})
        .to_string();
        write!(client, "POST /mcp HTTP/1.1\r\nHost: {bound}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).map_err(|e| e.to_string())?;
        let (stream, _) = listener.accept().map_err(|e| e.to_string())?;
        HTTP_ATTRIBUTION_TRACE
            .with_borrow_mut(|trace| *trace = Some(HttpAttributionTrace::default()));
        super::http_actions::handle_http(stream, service.clone(), &endpoint);
        let trace = HTTP_ATTRIBUTION_TRACE
            .with_borrow_mut(Option::take)
            .unwrap();
        let response = crate::plugins::read_http_response(&mut client)?;
        assert_eq!(response.status, 200, "{}", response.body);
        // A missing hint triggers a real lookup, but a self-connection cannot
        // supply transport identity. An explicit hint must skip the lookup.
        let lookups = usize::from(cfg!(target_os = "linux") && pid.is_none());
        assert_eq!(trace.requests, [(None, lookups)]);
        if let Some(pid) = pid {
            assert_eq!(
                crate::support::caller_pid_hint(&json!({"endpoint_pid":pid}), true)?,
                Some(pid)
            );
        }
    }
    Ok(())
}

#[test]
fn coalesced_snapshots_retain_command_results() -> Result<(), String> {
    let mailbox = UiMailbox::default();
    for i in 0..40 {
        mailbox.emit(json!({"op":"settings","hub":"local","revision":i}));
    }
    let mailbox_results = [
        json!({"op":"settings","hub":"local","request_id":"gateway-save"}),
        json!({"op":"settings","hub":"local","request_id":"personal-save"}),
        json!({"op":"settings","hub":"local","ok":true,"source_op":"setup_save_hub"}),
        json!({"op":"state","ok":true,"source_op":"clear_activity_history","request_id":"delete-a"}),
        json!({"op":"state","ok":true,"source_op":"ack_signals","request_id":"read-b"}),
        json!({"op":"composer_result","ok":true}),
        json!({"op":"pair_code","code":"123456"}),
    ];
    let results: Vec<_> = mailbox_results
        .into_iter()
        .chain((0..82).map(
            |i| json!({"op":"state","request_id":format!("save-{i}"),"ok":true,"committed":true}),
        ))
        .collect();
    for result in &results {
        assert!(mailbox.emit(result.clone()));
    }
    let snapshot = json!({"op":"settings","hub":"local","revision":40});
    mailbox.emit(snapshot.clone());
    assert_eq!(
        mailbox.pending.lock().map_err(|e| e.to_string())?.len(),
        1 + results.len()
    );
    for expected in results.into_iter().chain(std::iter::once(snapshot)) {
        let bytes = mailbox.next().ok_or("Missing UI frame")?;
        let actual: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        assert_eq!(actual, expected);
    }
    mailbox.close();
    assert_eq!(mailbox.next(), None);
    Ok(())
}
#[test]
fn snapshot_hub_principal_follows_the_oidc_subject_not_the_username() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let hub_config = json!({"url":"https://hub.example.com","authMode":"oidc"});
    for sub in ["subject-one", "subject-two"] {
        let principal_id = format!("oidc:https://id.example.com|{sub}");
        let mut client = HubClient::new("work".into(), hub_config.clone(), "alice", None);
        client.identity =
            json!({"principal_id":principal_id,"owner_user":"alice","sub":sub,"oidc":true});
        service.replace_slot(client);

        let snapshot = service.snapshot_from(&service.hub_samples(false), false)?;
        for hubs in [&snapshot["hubs"], &snapshot["settings"]["hubs"]] {
            let work = hubs
                .as_array()
                .into_iter()
                .flatten()
                .find(|hub| hub["name"] == "work")
                .ok_or("Missing work Hub")?;
            assert_eq!(work["user"], "alice");
            assert_eq!(work["principal_id"], principal_id);
            assert_eq!(work["sub"], sub);
        }
    }
    Ok(())
}

#[test]
fn snapshot_counts_distinct_active_nodes_and_keeps_retained_remote_rows() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let work = HubClient::new(
        "work".into(),
        json!({"url":"https://hub.example.com","authMode":"none"}),
        "alice",
        None,
    );
    service.mutate_config(|raw| {
        raw["hub_order"] = json!(["work", "missing", "work"]);
        Ok(())
    })?;
    service.replace_slot(work);

    let row = |id: &str, user: &str, scope: &str, updated_at_ms: u64| {
        json!({"listener_id":id,"public_id":id,"principal_id":format!("none#{user}"),
            "owner_user":user,"harness":"fixture","scope":scope,"state":"ACTIVE",
            "host_id":"legacy-device","host_name":"Legacy device",
            "updated_at_ms":updated_at_ms,"server_now_ms":100_000})
    };
    let shared = row("c_aaaaaaaaaaaaaaaa", "alice", "self", 100_000);
    let retained = row("c_bbbbbbbbbbbbbbbb", "alice", "self", 40_000);
    let visible = row("c_cccccccccccccccc", "bob", "workspace", 100_000);
    let hidden = row("c_dddddddddddddddd", "bob", "self", 100_000);
    let samples = std::collections::HashMap::from([
        (
            "local",
            super::projection::HubSample::capture(&service.slots["local"], vec![shared.clone()]),
        ),
        (
            "work",
            super::projection::HubSample::capture(
                &service.slots["work"],
                vec![shared, retained, visible, hidden],
            ),
        ),
    ]);
    let snapshot = service.snapshot_from(&samples, false)?;
    assert_eq!(snapshot["directory_online_count"], 2);
    let routes: Vec<_> = snapshot["fleet"]
        .as_array()
        .ok_or("Missing Fleet projection")?
        .iter()
        .filter(|row| row["harness"] == "fixture")
        .map(|row| (string(row, "hub"), string(row, "listener_id")))
        .collect();
    assert_eq!(
        routes,
        [
            ("work", "c_aaaaaaaaaaaaaaaa"),
            ("work", "c_bbbbbbbbbbbbbbbb"),
            ("local", "c_aaaaaaaaaaaaaaaa"),
        ]
    );
    Ok(())
}

#[test]
fn offline_device_policy_replays_only_at_its_observed_revision() -> Result<(), String> {
    use crate::core::management::{DeviceAction, DeviceCommand};
    use crate::core::ControlCommand;
    let (_dir, mut service) = TestService::local()?;
    service.action(&json!({"op":"set_human_device","attach":true}))?;
    let slot = service.slot("local")?.clone();
    let args = json!({"host_id": service.host_id});
    let reconcile = |s: &DaemonService| {
        let lock = s.state.registration_lock(&slot.name)?;
        let _guard = lock.lock().unwrap();
        s.reconcile_management_locked(&slot)
    };
    // A Human device advertises without any Agent enrollment.
    reconcile(&service)?;
    let before = slot.rpc("device_control_get", &args)?;
    assert_eq!(before["supports_remote_management"], true);
    assert_eq!(before["desired_revision"], 0);
    service.action(&json!({"op":"set_auto_listen","hub":"local","enabled":true}))?;
    assert_eq!(
        slot.rpc("device_control_get", &args)?["desired_revision"],
        0
    );
    reconcile(&service)?;
    let replayed = slot.rpc("device_control_get", &args)?;
    assert_eq!(replayed["desired_auto_listen"], true);
    assert_eq!(replayed["applied_revision"], replayed["desired_revision"]);
    let base = replayed["desired_revision"].as_i64().unwrap();

    // Capture a local pending Off, then let an authenticated remote On win.
    service.action(&json!({"op":"set_auto_listen","hub":"local","enabled":false}))?;
    let command = ControlCommand::Device(DeviceCommand {
        host_id: service.host_id.clone(),
        action: DeviceAction::SetAutoListen { enabled: true },
    });
    let receipt = slot.submit_control(&command, "remote-on", Some(base), None)?;
    assert_eq!(
        slot.submit_control(&command, "remote-on", Some(base), None)?,
        receipt
    );
    let stale = slot
        .submit_control(&command, "stale-offline-key", Some(base), None)
        .unwrap_err();
    assert!(
        matches!(
            action::action_error_code(&stale),
            Some(crate::core::http_boundary::ErrorCode::ControlRevisionConflict)
        ),
        "{stale}"
    );
    reconcile(&service)?;
    let latest = slot.rpc("device_control_get", &args)?;
    assert_eq!(latest["desired_revision"], json!(receipt.control_revision));
    assert_eq!(latest["desired_auto_listen"], true);
    assert_eq!(latest["applied_revision"], latest["desired_revision"]);
    assert_eq!(service.raw_config()?["hubs"]["local"]["autoListen"], true);
    assert_eq!(
        service.state.db.query("PRAGMA user_version", &[])?[0]["user_version"],
        8
    );
    Ok(())
}

#[test]
fn policy_recovery_keeps_published_keys_across_lost_checkpoints() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    service.action(&json!({"op":"set_human_device","attach":true}))?;
    let slot = service.slot("local")?.clone();
    let lock = service.state.registration_lock("local")?;
    let reconcile = |s: &DaemonService| {
        let _guard = lock.lock().unwrap();
        s.reconcile_management_locked(&slot)
    };
    let args = json!({"host_id":service.host_id});
    let status = || slot.rpc("device_control_get", &args);
    reconcile(&service)?;
    let db = service.state.db.clone();
    db.execute("CREATE TRIGGER lose_checkpoint BEFORE UPDATE OF applied_revision ON local_device_control BEGIN SELECT RAISE(ABORT,'lost checkpoint'); END", &[])?;
    service.action(&json!({"op":"set_auto_listen","hub":"local","enabled":true}))?;
    assert!(reconcile(&service).unwrap_err().contains("lost checkpoint"));
    let on = status()?;
    assert_eq!(on["desired_auto_listen"], true);

    // More offline edits than key slots, then an interruption between staging
    // and config rename. Only the published bulk Off may supersede the lost On.
    for enabled in [false, true] {
        service.action(&json!({"op":"set_auto_listen","hub":"local","enabled":enabled}))?;
    }
    service.action(&json!({"op":"unlisten_all","hub":"local"}))?;
    {
        let _guard = lock.lock().unwrap();
        service.queue_device_policy(&slot, true)?;
    }
    assert_eq!(service.raw_config()?["hubs"]["local"]["autoListen"], false);
    assert!(reconcile(&service).unwrap_err().contains("lost checkpoint"));
    let off = status()?;
    assert_eq!(off["desired_auto_listen"], false);
    assert_eq!(
        db.query("SELECT desired_revision FROM local_device_control", &[])?[0]["desired_revision"],
        on["desired_revision"]
    );
    assert_eq!(off["applied_revision"], 0);

    db.execute("DROP TRIGGER lose_checkpoint", &[])?;
    service.action(&json!({"op":"set_auto_listen","hub":"local","enabled":true}))?;
    reconcile(&service)?;
    let latest = status()?;
    assert_eq!(latest["desired_auto_listen"], true);
    assert_eq!(latest["desired_revision"], latest["applied_revision"]);
    assert!(latest["desired_revision"].as_i64() > off["desired_revision"].as_i64());
    assert_eq!(service.raw_config()?["hubs"]["local"]["autoListen"], true);
    Ok(())
}

#[test]
fn managed_stop_replays_before_auto_listen_and_only_explicit_listen_clears_it() -> Result<(), String>
{
    use crate::core::management::{DeviceAction, DeviceCommand, NodeAction, NodeCommand};
    use crate::core::ControlCommand;
    let (_dir, mut service) = TestService::local()?;
    service.action(&json!({"op":"set_human_device","attach":true}))?;
    let slot = service.slot("local")?.clone();
    let host_id = service.host_id.clone();
    let caller = json!({"harness":"fixture","session_id":"managed-stop","title":"First title"});
    let input = json!({"about":"Example session"});
    let enrollment = service.listen("local", &input, &caller)?;
    let id = string(&enrollment, "canonical_listener_id");
    let (mut record, revision) = slot.kv_get(id)?.unwrap();
    record["channels"]["travel:fixture"] = json!({"state":"ACTIVE","host_id":"travel","host_name":"Travel laptop","listen_mode":"auto","updated_at_ms":slot.server_now(),"owner_token":"travel-owner"});
    slot.kv_save(id, &record, Some(revision))?;
    for (action, mode) in [(NodeAction::Unpin, "auto"), (NodeAction::Pin, "manual")] {
        let command = ControlCommand::Node(NodeCommand {
            listener_id: id.into(),
            device: Some(host_id.clone()),
            action,
        });
        assert_eq!(
            service.action(&json!({"op":"control","hub":"local","command":command}))?["committed"],
            true
        );
        assert_eq!(
            service.state.listener("local", id)?.unwrap()["listen_mode"],
            mode
        );
    }
    let stop = ControlCommand::Device(DeviceCommand {
        host_id: host_id.clone(),
        action: DeviceAction::StopAll,
    });
    let receipt = slot.submit_control(&stop, "bulk-stop", None, None)?;
    let stopped = receipt.control_revision.unwrap();
    let on = ControlCommand::Device(DeviceCommand {
        host_id: host_id.clone(),
        action: DeviceAction::SetAutoListen { enabled: true },
    });
    let on = slot
        .submit_control(&on, "then-on", None, None)?
        .control_revision
        .unwrap();
    let reconcile = |s: &DaemonService| {
        let lock = s.state.registration_lock(&slot.name)?;
        let _guard = lock.lock().unwrap();
        s.reconcile_management_locked(&slot)
    };
    service.state.db.execute("CREATE TRIGGER refuse_retirement BEFORE UPDATE OF status ON local_listeners WHEN NEW.status='UNLISTENED' BEGIN SELECT RAISE(ABORT,'fixture cannot save retirement'); END",&[])?;
    assert!(reconcile(&service).is_err());
    let status = slot.rpc("device_control_get", &json!({"host_id":host_id}))?;
    assert_eq!(status["attempted_revision"], on);
    assert!(status["applied_revision"].as_i64().unwrap() < stopped);
    assert!(status["last_error"].is_string());
    service
        .state
        .db
        .execute("DROP TRIGGER refuse_retirement", &[])?;
    reconcile(&service)?;
    let status = slot.rpc("device_control_get", &json!({"host_id":host_id}))?;
    assert_eq!(status["applied_revision"], on);
    assert!(status["last_error"].is_null());
    assert_eq!(
        service.state.listener("local", id)?.unwrap()["status"],
        "UNLISTENED"
    );
    let channel = format!("{host_id}:fixture");
    let record = slot.kv_get(id)?.unwrap().0;
    assert_eq!(record["channels"]["travel:fixture"]["state"], "ACTIVE");
    assert_eq!(record["channels"][&channel]["state"], "UNLISTENED");
    assert!(service
        .listen(
            "local",
            &json!({"about":"Example session","_auto":true}),
            &caller
        )
        .is_err());
    assert_eq!(
        slot.attachment_control(&host_id, "fixture", "managed-stop")?
            .unwrap()["stop_revision"],
        stopped
    );
    service.listen("local", &input, &caller)?;
    let reenrolled = slot.kv_get(id)?.unwrap().0;
    assert_eq!(reenrolled["channels"][&channel]["state"], "ACTIVE");
    assert_ne!(
        reenrolled["channels"][&channel]["owner_token"],
        record["channels"][&channel]["owner_token"]
    );
    assert_eq!(
        reenrolled["channels"]["travel:fixture"],
        record["channels"]["travel:fixture"]
    );
    assert!(slot
        .attachment_control(&host_id, "fixture", "managed-stop")?
        .unwrap()["stop_revision"]
        .is_null());
    // The same committed stop cannot retire a later explicit enrollment.
    reconcile(&service)?;
    assert_eq!(
        service.state.listener("local", id)?.unwrap()["status"],
        "ACTIVE"
    );
    Ok(())
}

#[test]
fn reviewed_remote_stop_fences_reenrollment_and_disables_only_its_device() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let slot = service.slot("local")?.clone();
    slot.human_request("human_device_attach", &json!({"channel_id":"desk:human","host_id":"desk","host_name":"Desk","owner_token":"human-owner","binding_generation":1,"remote_management_v1":true,"auto_listen":true}))?;
    let enrolled = service.listen(
        "local",
        &json!({"about":"Work"}),
        &json!({"harness":"fixture","session_id":"worker","title":"Work"}),
    )?;
    let id = string(&enrolled, "canonical_listener_id");
    let enroll = |owner: &str| -> Result<(), String> {
        let (mut row, rev) = slot.kv_get(id)?.unwrap();
        row["channels"]["desk:fixture"] = json!({"host_id":"desk","state":"ACTIVE","listen_mode":"manual","owner_token":owner,"binding_generation":1});
        slot.kv_save(id, &row, Some(rev))?;
        slot.directory()?;
        Ok(())
    };
    let preview = |service: &DaemonService| -> Result<Value, String> {
        service.refresh_management_projection(&slot)?;
        let frame = service.snapshot()?;
        let device = frame["fleet"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["host_id"] == "desk" && row["harness"] == "human")
            .unwrap();
        assert_eq!(device["device_can_manage"], true);
        let status = &device["device_control"];
        assert_eq!(status["affected_enrollments"][0]["listener_id"], id);
        assert!(!status.to_string().contains("owner"));
        Ok(
            json!({"op":"control","hub":"local","expected_authority":frame["hubs"][0]["action_authority"],
            "command":{"kind":"device","host_id":"desk","action":"stop_all"}, "expected_revision":status["desired_revision"],
            "expected_stop":{"auto_listen":status["reported_auto_listen"],"desired_revision":status["desired_revision"],
            "stop_all_revision":status["stop_all_revision"],"device_incarnation":status["device_incarnation"],
            "affected_enrollments":status["affected_enrollments"]}}),
        )
    };
    service.reconcile_management_locked(&slot)?;
    enroll("")?;
    assert!(
        slot.rpc("device_control_get", &json!({"host_id":"desk"}))?["affected_enrollments"]
            .is_null()
    );
    enroll("first")?;
    let stale = preview(&service)?;
    enroll("second")?;
    assert!(service
        .action(&stale)
        .unwrap_err()
        .starts_with("CONTROL_REVISION_CONFLICT:"));
    let mut current = preview(&service)?;
    current["idempotency_key"] = json!("reviewed-stop");
    assert_ne!(
        current["expected_stop"]["affected_enrollments"],
        stale["expected_stop"]["affected_enrollments"]
    );
    let result = service.action(&current)?;
    assert_eq!(result["committed"], true);
    assert_eq!(
        service.action(&current)?["settlement"],
        result["settlement"]
    );
    current.as_object_mut().unwrap().remove("expected_stop");
    assert!(service
        .action(&current)
        .unwrap_err()
        .starts_with("IDEMPOTENCY_CONFLICT:"));
    let status = slot.rpc("device_control_get", &json!({"host_id":"desk"}))?;
    assert_eq!(status["desired_auto_listen"], false);
    assert_eq!(
        status["desired_revision"],
        result["settlement"]["control_revision"]
    );
    assert_eq!(status["stop_all_revision"], status["desired_revision"]);
    assert_eq!(status["affected_enrollments"], json!([]));
    assert_eq!(
        service.state.listener("local", id)?.unwrap()["status"],
        "ACTIVE"
    );
    Ok(())
}

#[test]
fn fleet_splits_owned_devices_and_keeps_local_controls_in_passive_frames() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let caller = json!({"harness":"fixture","session_id":"fleet","title":"Fleet session"});
    let enrolled = service.listen("local", &json!({"about":"Fleet session"}), &caller)?;
    let id = string(&enrolled, "canonical_listener_id");
    let slot = service.slot("local")?.clone();
    let (mut row, revision) = slot.kv_get(id)?.ok_or("Missing enrollment")?;
    let now = slot.server_now();
    row["channels"]["travel:fixture"] = json!({"state":"ACTIVE","host_id":"travel","host_name":"Travel laptop","listen_mode":"auto","updated_at_ms":now,"owner_token":"private"});
    // Save through the real Hub; aging a new channel before the write would be
    // ineffective because Hub renewal stamps changed attachments on admission.
    slot.kv_save(id, &row, Some(revision))?;
    let (saved, _) = slot.kv_get(id)?.ok_or("Missing saved enrollment")?;
    let travel_review = HubEngine::directory_node_review(&saved, Some("travel"), slot.server_now())
        .ok_or("Missing review for the saved travel attachment")?;
    slot.directory()?;
    let ui = Arc::new(UiMailbox::default());
    service.companion.mailbox = Some(ui.clone());
    service.push_ui();
    let initial = take_state_frame(&ui);
    let initial_revision = service.ui_revision(None)?;
    service.mutate_config(|raw| {
        raw["host_name"] = json!("New workstation");
        Ok(())
    })?;
    let revised = service.ui_revision(None)?;
    assert_eq!(revised["host_name"]["configured"], "New workstation");
    assert_ne!(initial_revision["host_name"], revised["host_name"]);
    assert_eq!(initial_revision["db_changes"], revised["db_changes"]);

    let scoped = format!("local:{}", enrolled["listener_id"].as_str().unwrap());
    service.state.record_directory_reference(&scoped, 500)?;
    service
        .state
        .record_directory_reference("local:c_ffffffffffffffff", 501)?;
    service.push_ui();
    let passive = take_state_frame(&ui);
    assert!(passive.get("settings").is_none());
    for frame in [&initial, &passive] {
        let entries: Vec<_> = frame["fleet"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|device| device["listener_id"] == id)
            .collect();
        assert_eq!(entries.len(), 2, "{entries:?}");
        let local = entries
            .iter()
            .find(|entry| entry["is_local"] == true)
            .unwrap();
        let travel = entries
            .iter()
            .find(|entry| entry["host_id"] == "travel")
            .unwrap();
        assert_eq!(local["host_id"], service.host_id);
        assert_eq!(local["listen_mode"], "manual");
        for key in ["can_pin", "can_rename", "can_stop"] {
            assert_eq!(local[key], true);
            assert_eq!(travel[key], true);
            assert!(travel["local_binding"].is_null());
        }
        assert_eq!(local["can_message"], true);
        assert_eq!(travel["can_message"], true);
        assert_eq!(travel["listen_mode"], "auto");
        assert_eq!(travel["host_name"], "Travel laptop");
        assert_eq!(
            travel["attachments"],
            json!([{"channel_id":"travel:fixture","location":"device",
            "host_id":"travel","host_name":"Travel laptop","display_name":"Travel laptop","availability":"ACTIVE","is_local":false,
            "listen_mode":"auto","control_review":travel_review}])
        );
        for entry in entries {
            assert_eq!(entry["scoped_id"], scoped);
            if frame == &passive {
                assert_eq!(entry["mru_rank"], 2);
                assert_eq!(entry["last_referenced_at_ms"], 500);
            } else {
                assert!(entry["mru_rank"].is_null());
            }
        }
    }
    // Apply the Hub's observation clock to the same record without waiting for TTLs.
    row["server_now_ms"] = json!(now + 60_000);
    row["channels"]["expired:fixture"] =
        json!({"state":"ACTIVE","host_id":"expired","updated_at_ms":now.saturating_sub(1_800_000)});
    let samples = HashMap::from([(
        "local",
        super::projection::HubSample::capture(&slot, vec![row]),
    )]);
    let aged = service.snapshot_from(&samples, false)?;
    let fleet = aged["fleet"].as_array().unwrap();
    assert_eq!(
        fleet.iter().find(|row| row["host_id"] == "travel").unwrap()["availability"],
        "DISCONNECTED_RETAINED"
    );
    assert!(fleet.iter().all(|row| row["host_id"] != "expired"));
    Ok(())
}

#[test]
fn snapshot_and_remote_human_projection_share_the_hub_clock_and_freshness() -> Result<(), String> {
    for (mode_fields, auth_mode) in [
        (json!({"authMode":"none"}), "none"),
        (
            json!({"authMode":"token","auth_mode":"oidc","token":"test-only"}),
            "token",
        ),
        (json!({"authMode":"oidc","token":"test-only"}), "oidc"),
        (json!({"auth_mode":"oidc"}), "oidc"),
    ] {
        check_remote_scope_projection(mode_fields, auth_mode)?;
    }
    Ok(())
}

fn check_remote_scope_projection(mut mode_fields: Value, auth_mode: &str) -> Result<(), String> {
    let oidc = auth_mode == "oidc";
    let dir = TestDirectory(std::env::temp_dir().join(format!(
        "cito-projection-{}",
        crate::support::random_uuid_v4()
    )));
    fs::create_dir_all(dir.join("home")).map_err(|e| e.to_string())?;
    let config = test_config(&dir);
    fs::write(&config.config_path, "{}").map_err(|e| e.to_string())?;
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let url = format!(
        "http://{}",
        listener.local_addr().map_err(|e| e.to_string())?
    );
    let responses = [
        (
            200,
            json!({"ok":true,"result":{"server_now_ms":1000,"record":{"listener_id":"c_fixture","public_id":"alice-fixture","principal_id":"none#alice","owner_user":"alice","harness":"human","session_id":"default","state":"UNLISTENED","scope":"workspace","about":"Keep","human_control_revision":3,"updated_at_ms":1000,"channels":{"remote:human":{"host_id":"remote","host_name":"Laptop","state":"ACTIVE","updated_at_ms":1000}}}}}),
        ),
        (401, json!({})),
        (200, json!({"ok":true,"result":{}})),
        (401, json!({})),
    ];
    let server = serve_responses(listener, responses);
    mode_fields["url"] = json!(url);
    let client = HubClient::new("work".into(), mode_fields, "alice", None);
    if oidc {
        client.set_credentials(Some("initial".into()), u64::MAX);
    }
    client.human_request("human_device_attach", &json!({}))?;
    fs::write(
        &config.config_path,
        json!({"hubs":{"local":{"url":"local://"},"work":{"url":client.config["url"]}}})
            .to_string(),
    )
    .map_err(|e| e.to_string())?;
    service.replace_slot(client.clone());
    let snapshot = service.snapshot()?;
    let hub = snapshot["hubs"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["name"] == "work"))
        .ok_or("Missing Hub projection")?;
    let project_peer = |service: &DaemonService, sample: &super::projection::HubSample| {
        let row = client
            .cached_directory()
            .into_iter()
            .find(|row| row["harness"] == "human")
            .unwrap();
        service.peer_dto("work", &row, "alice", sample)
    };
    let peer = project_peer(&service, &service.hub_samples(false)["work"]);
    assert_eq!(hub["human_availability"], "ACTIVE");
    assert_eq!(hub["human_state_status"], "current");
    assert_eq!(hub["auth_mode"], auth_mode);
    assert_eq!(hub["supports_workspace_scope"], oidc, "{auth_mode}");
    assert_eq!(hub["human_can_set_scope"], oidc, "{auth_mode}");
    assert_eq!(peer["can_set_scope"], oidc, "{auth_mode}");
    let samples = service.hub_samples(false);
    let agent = service.peer_dto(
        "work",
        &json!({"listener_id":"c_agent","harness":"fixture","principal_id":client.identity["principal_id"],"scope":"workspace"}),
        "alice/fixture",
        &samples["work"],
    );
    assert_eq!(agent["can_set_scope"], oidc, "{auth_mode}");
    assert!(snapshot["listeners"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["hub"] != "work"));
    assert_eq!(peer["human_availability"], hub["human_availability"]);
    assert_eq!(hub["human_ack_on_delivery"], true);
    assert_eq!(peer["human_ack_on_delivery"], true);
    assert_eq!(peer["human_state_status"], hub["human_state_status"]);
    assert_eq!(peer["human_can_set_scope"], hub["human_can_set_scope"]);
    assert_eq!(peer["attachments"], hub["attachments"]);
    assert_eq!(hub["attachments"][0]["channel_id"], "remote:human");
    assert_eq!(peer["last_seen_at"], crate::core::identity::iso(1000));
    for current in [true, false] {
        let samples = service.hub_samples(true);
        if current {
            assert!(client.rpc("human_channels_list", &json!({})).is_err());
        } else {
            if oidc {
                let mut renewed =
                    HubClient::new("work".into(), client.config.clone(), "alice", None);
                renewed.set_credentials(Some("renewed".into()), u64::MAX);
                renewed.inherit_authority(&client);
            }
            client.rpc("human_channels_list", &json!({}))?;
        }
        assert_ne!(client.human_observation_current(Instant::now()), current);
        let frame = service.snapshot_from(&samples, true)?;
        let peer = project_peer(&service, &samples["work"]);
        let hub = frame["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == "work")
            .unwrap();
        for projected in [hub, &peer] {
            assert_eq!(
                projected["human_state_status"],
                if current { "current" } else { "stale" }
            );
            assert_eq!(
                projected["human_can_set_scope"],
                current && oidc,
                "{auth_mode}"
            );
        }
    }
    assert!(client.rpc("human_channels_list", &json!({})).is_err());
    server.join().unwrap()?;
    let snapshot = service.snapshot()?;
    let hub = snapshot["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "work")
        .unwrap();
    let peer = project_peer(&service, &service.hub_samples(false)["work"]);
    assert_eq!(hub["human_state_status"], "stale");
    assert_eq!(hub["human_can_set_scope"], false);
    assert_eq!(hub["human_state_status"], peer["human_state_status"]);
    if oidc {
        assert_eq!(hub["status"], "auth_required");
        assert_eq!(hub["capabilities"]["auth_valid"], false);
        assert_eq!(peer["can_set_scope"], false);
        client.set_credentials(Some("offline-renewal".into()), u64::MAX);
        assert!(client.rpc("human_channels_list", &json!({})).is_err());
        assert!(client.auth_valid());
        assert_eq!(client.connection_status(), "disconnected");
        let offline = service.snapshot()?;
        let samples = service.hub_samples(false);
        let peer = project_peer(&service, &samples["work"]);
        assert_eq!(peer["hub"], "work");
        assert_eq!(peer["can_set_scope"], false);
        for (principal, owned) in [
            (&client.identity["principal_id"], true),
            (&json!("none#bob"), false),
        ] {
            let agent = service.peer_dto(
                "work",
                &json!({"listener_id":"c_agent","harness":"fixture","principal_id":principal}),
                "",
                &samples["work"],
            );
            assert_eq!(agent["can_set_scope"], false);
            assert_eq!(agent["is_self_principal"], owned);
        }
        assert_eq!(peer["human_can_set_scope"], false);
        let hub = offline["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "work")
            .unwrap();
        assert_eq!(hub["human_can_set_scope"], false);
    }
    Ok(())
}
#[test]
fn explicit_nested_pids_preserve_endpoint_errors_and_provider_fallback() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-explicit-{}", random_uuid_v4())));
    let config = test_config(&dir);
    let mut plugins = vec![];
    for id in ["a-bound", "z-fallback"] {
        let path = config.state_dir.join("plugins").join(id);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("plugin.json"),json!({"id":id,"kind":"agent","displayName":id,"pidBound":id=="a-bound","command":["python3","./driver.py"]}).to_string()).unwrap();
        fs::write(path.join("driver.py"),r#"import json,sys,pathlib,os
req=json.loads(sys.stdin.readline());root=pathlib.Path(__file__).parent
op=req['op'];result={'ok':True}
if op=='resolve_caller':
 if root.name=='a-bound':
  code='BINDING_REQUIRED' if (root/'unmatched').exists() else 'ENDPOINT_UNAVAILABLE'
  result={'ok':False,'error_code':code,'message':'Matching endpoint is unavailable'}
 else: result={'ok':True,'caller':{'harness':root.name,'session_id':'live','cwd':'/workspace','title':'Fallback','endpoint_pid':os.getppid()}}
elif op=='discover_sessions': result['sessions']=[]
elif op=='setup_inspect': result.update(installed=True,configured=True,paths=[])
print(json.dumps(result))
"#).unwrap();
        plugins.push(crate::plugins::parse_manifest_dir(&path, false)?);
    }
    let mut service = TestService::open(
        &config,
        &LoadedPlugins {
            plugins,
            rejected_ids: Default::default(),
        },
    )?;
    let pid = std::process::id();
    for meta in [
        json!({"endpoint_pid":pid}),
        json!({"_stdio":{"endpoint_pid":pid}}),
        json!({"_meta":{"endpoint_pid":pid}}),
    ] {
        let error = service
            .tool(
                "cito_send",
                &json!({"to":"@self","message":"Must not downgrade"}),
                &meta,
            )
            .unwrap_err();
        assert!(error.starts_with("ENDPOINT_UNAVAILABLE:"), "{error}");
    }
    assert!(service
        .state
        .db
        .query("SELECT * FROM local_sent_idempotency", &[])?
        .is_empty());
    fs::write(config.state_dir.join("plugins/a-bound/unmatched"), "").unwrap();
    let status = service.tool(
        "cito_status",
        &json!({}),
        &json!({"_stdio":{"endpoint_pid":pid}}),
    )?;
    assert_eq!(status["registered"], false, "{status}");
    let caller = service
        .caller(&json!({"_stdio":{"endpoint_pid":pid}}), true)?
        .unwrap();
    assert_eq!(caller["harness"], "z-fallback");
    Ok(())
}

#[test]
fn ui_mailbox_emits_complete_ndjson_snapshots_and_receipts() {
    let command = "pair \"code\"\n".repeat(600);
    let url = format!("https://id.example.com/pair?code={}", "x".repeat(6000));
    let credential = "x".repeat(8192);
    let attachments: Vec<_> = (0..129)
        .map(|i| json!({"channel_id":format!("device-{i}"),"display_name":"é".repeat(1024)}))
        .collect();
    let listeners: Vec<_> = (0..65)
        .map(|i| json!({"listener_id":format!("node-{i}"),"cwd":"/workspace"}))
        .collect();
    let snapshot = json!({"op":"state","listeners":listeners,"fleet":listeners,
        "hubs":[{"attachments":attachments}],"settings":{"host_hub":{"token":credential,"invite_command":command},
        "channels":[{"id":"channel","pairing_command":command,"pairing_url":url}]}});
    let pair = json!({"op":"pair_code","request_id":"pair","hub":"local","channel_id":"channel",
        "pairing_command":command,"pairing_url":url});
    let invite =
        json!({"op":"hub_invite","request_id":"invite","config":{"url":url,"token":credential}});
    let mailbox = UiMailbox::default();
    for frame in [&snapshot, &pair, &invite] {
        assert!(mailbox.emit(frame.clone()));
    }
    for frame in [snapshot, pair, invite] {
        let wire = mailbox.next().unwrap();
        assert_eq!(wire.split(|&byte| byte == b'\n').count(), 2);
        assert_eq!(wire.last(), Some(&b'\n'));
        assert_eq!(serde_json::from_slice::<Value>(&wire).unwrap(), frame);
    }
    for id in 0..256 {
        assert!(mailbox.emit(json!({"op":"state","request_id":id})));
    }
    assert!(!mailbox.emit(json!({"op":"state","request_id":256})));
    assert!(mailbox.closed.load(Ordering::Acquire));
    assert!(mailbox.next().is_none());
    let mailbox = UiMailbox::default();
    for i in 0..32 {
        assert_eq!(
            mailbox.emit(json!({"op":"state","request_id":i,"body":"x".repeat(1024*1024)})),
            i < 31
        );
    }
    assert!(mailbox.closed.load(Ordering::Acquire));
}

#[test]
fn mcp_positive_json_integer_limits_share_exact_numeric_admission() {
    for (wire, expected) in [
        ("1", Some(1)),
        ("1.0", Some(1)),
        ("1e1", Some(10)),
        ("4503599627370496.0", Some(1 << 52)),
        ("9007199254740992.0", None),
        ("9007199254740994.0", None),
        ("18446744073709551615", Some(u64::MAX)),
        ("18446744073709551616", None),
        ("1.5", None),
        ("-1", None),
        ("0", None),
        ("0.0", None),
        (r#""1""#, None),
    ] {
        let value = serde_json::from_str::<Value>(wire).unwrap();
        assert_eq!(
            crate::core::mcp_protocol::json_integer_u64(&value),
            expected,
            "{wire}"
        );
        for (tool, max) in [("cito_find", 50), ("cito_inbox", 1000)] {
            assert_eq!(
                crate::core::mcp_protocol::validate_tool_input(tool, &json!({"limit":value}))
                    .is_ok(),
                expected.is_some_and(|n| n <= max),
                "{tool}: {wire}"
            );
        }
    }
    for nonfinite in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(serde_json::Number::from_f64(nonfinite).is_none());
        assert_eq!(
            crate::core::mcp_protocol::json_integer_u64(&json!(nonfinite)),
            None
        );
    }
}

#[test]
fn mcp_signal_reference_bounds_count_utf8_bytes() {
    let reference = "é".repeat(64);
    let max = format!("signal/{}:batch_{}", "w".repeat(32), "x".repeat(122));
    assert_eq!(max.len(), 168);
    for (id, ack_ok, reply_ok) in [
        (String::new(), false, false),
        (reference.clone(), true, true),
        (format!("{reference}x"), false, false),
        (format!("work:{reference}"), true, true),
        (format!("work:{reference}x"), false, false),
        (format!("signal/work:{reference}"), true, true),
        (format!("signal/work:{reference}x"), false, false),
        ("signal/work:".into(), false, false),
        (format!("batch/work:{reference}"), true, false),
        (format!("batch/work:{reference}x"), false, false),
        ("batch/work:".into(), false, true), // An opaque signal ID for send.
        (format!("{max}x"), false, false),
        (max, true, true),
    ] {
        for (tool, args, valid) in [
            ("cito_inbox", json!({"ack_ids":[id]}), ack_ok),
            (
                "cito_send",
                json!({"to":"@self","message":"reply","in_reply_to":id}),
                reply_ok,
            ),
        ] {
            assert_eq!(
                crate::core::mcp_protocol::validate_tool_input(tool, &args).is_ok(),
                valid,
                "{tool}: {} bytes",
                id.len()
            );
        }
        let args = json!({"to":"@self","message":"reply","idempotency_key":id});
        assert_eq!(
            crate::core::mcp_protocol::validate_tool_input("cito_send", &args).is_ok(),
            (1..=128).contains(&id.len())
        );
    }
}

#[test]
fn mcp_reference_schema_patterns_match_ascii_and_expose_utf8_limit() {
    let tools = crate::core::mcp_protocol::tools_list();
    let property = |tool, key: &str| {
        &tools["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["name"] == tool)
            .unwrap()["inputSchema"]["properties"][key]
    };
    let schemas = json!([
        property("cito_send", "in_reply_to"),
        property("cito_inbox", "ack_ids")["items"]["oneOf"][0],
    ]);
    let max = format!("signal/{}:batch_{}", "w".repeat(33), "x".repeat(122));
    let utf8 = "é".repeat(64);
    let probes = [
        (String::new(), [false, false], [false, false]),
        ("signal/work:".into(), [false, false], [false, false]),
        ("signal/work:\n".into(), [true, true], [true, true]),
        ("signal/local:".into(), [false, false], [false, false]),
        ("signal/LOCAL:".into(), [true, true], [true, true]), // Opaque, not a valid Hub prefix.
        ("batch/work:".into(), [true, false], [true, false]),
        ("batch/work:batch_x".into(), [true, true], [true, true]),
        (format!("{max}x"), [false, false], [false, false]),
        (max, [true, true], [true, true]),
        (format!("signal/work:{utf8}"), [true, true], [true, true]),
        (format!("signal/work:{utf8}x"), [true, true], [false, false]),
    ];
    for (id, _, [send_ok, ack_ok]) in &probes {
        assert_eq!(
            crate::core::mcp_protocol::validate_tool_input(
                "cito_send",
                &json!({"to":"@self","message":"reply","in_reply_to":id})
            )
            .is_ok(),
            *send_ok,
            "{id:?}"
        );
        assert_eq!(
            crate::core::mcp_protocol::validate_tool_input("cito_inbox", &json!({"ack_ids":[id]}))
                .is_ok(),
            *ack_ok,
            "{id:?}"
        );
    }
    // JSON Schema uses ECMAScript regexes. Execute the published patterns instead
    // of approximating them with a different regex engine in Rust.
    let output = std::process::Command::new("node")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .args([
            "-e",
            r#"
const [schemas, probes] = JSON.parse(process.argv[1]);
for (const [id, expected] of probes) {
    const length = [...id].length;
    for (const [index, schema] of schemas.entries()) {
        const admitted = length >= schema.minLength && length <= (schema.maxLength ?? Infinity) &&
            schema.anyOf.some(branch => length <= (branch.maxLength ?? Infinity) &&
                new RegExp(branch.pattern, 'u').test(id));
        if (admitted !== expected[index]) throw Error(`${index}: ${JSON.stringify(id)}`);
    }
}
"#,
            &json!([schemas, probes]).to_string(),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn mcp_metadata_never_grants_human_authority() -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-authority-{}", random_uuid_v4())));
    let config = test_config(&dir);
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    for tool in [
        "cito_listen",
        "cito_unlisten",
        "cito_send",
        "cito_inbox",
        "cito_status",
    ] {
        assert!(service
            .tool(tool, &json!({}), &json!({"expected_harness":"human"}))
            .unwrap_err()
            .starts_with("FORBIDDEN:"));
        assert!(service
            .tool(tool, &json!({"harness":"human"}), &json!({}))
            .unwrap_err()
            .starts_with("FORBIDDEN:"));
    }
    Ok(())
}

#[test]
fn remove_hub_never_unlinks_a_case_folded_legacy_credential() -> Result<(), String> {
    let (_dir, mut s) = TestService::local()?;
    s.mutate_config(|raw| {
        raw["hubs"]["work"] = json!({"url":"https://hub.example.com","enabled":false});
        Ok(())
    })?;
    let legacy = s.config.state_dir.join("oidc-token-Work.json");
    let canonical = crate::core::login::cache_path(&s.config.state_dir, "Work")?;
    fs::write(&legacy, "legacy").unwrap();
    fs::write(&canonical, "current").unwrap();
    let unknown = s
        .action(&json!({"op":"setup_remove_hub","hub":"Work"}))
        .unwrap_err();
    assert!(unknown.starts_with("NOT_FOUND:"));
    assert!(s.raw_config()?["hubs"]["work"].is_object());
    assert_eq!(
        s.action(&json!({"op":"setup_remove_hub","hub":"work"}))?["committed"],
        true
    );
    assert_eq!(fs::read(legacy).unwrap(), b"legacy");
    assert_eq!(fs::read(canonical).unwrap(), b"current");
    Ok(())
}

#[test]
fn cli_removal_reconciles_cold_state_only_for_an_absent_previously_configured_hub(
) -> Result<(), String> {
    let (dir, service) = TestService::local()?;
    let config = test_config(&dir);
    let work = json!({"url":"https://hub.example.com","enabled":false});
    service.mutate_config(|raw| {
        raw["hubs"]["work"] = work.clone();
        Ok(())
    })?;
    for hub in ["work", "Work"] {
        service.state.db.execute(
            "INSERT INTO wake_retries VALUES(?,'node',?)",
            &[json!(hub), json!(u64::MAX / 2)],
        )?;
    }
    drop(service);
    let saved = crate::setup::mutate_file("cito", &config.config_path, false, Some(0o600), |_| {
        Ok((
            "updated".into(),
            Some(json!({"hubs":{"local":{"url":"local://"}}}).to_string()),
            "Removed work".into(),
        ))
    })?;
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    let legacy = config.state_dir.join("oidc-token-Work.json");
    fs::write(&legacy, "legacy").unwrap();
    let action =
        |hub: &str| json!({"op":"setup_remove_hub","hub":hub,"removed_from":saved.backup_path});
    assert!(service
        .action(&action("Work"))
        .unwrap_err()
        .starts_with("NOT_FOUND:"));
    assert_eq!(service.action(&action("work"))?["committed"], true);
    assert_eq!(
        service
            .state
            .db
            .query("SELECT hub FROM wake_retries", &[])?,
        vec![json!({"hub":"Work"})]
    );
    assert_eq!(fs::read(&legacy).unwrap(), b"legacy");
    fs::remove_file(legacy).unwrap();
    service.mutate_config(|raw| {
        raw["hubs"]["work"] = work;
        Ok(())
    })?;
    let token = config.state_dir.join("oidc-token-work.json");
    fs::write(&token, "replacement").unwrap();
    assert!(service.action(&action("work"))?["warning"].is_string());
    assert!(service.raw_config()?["hubs"]["work"].is_object());
    assert_eq!(fs::read(token).unwrap(), b"replacement");
    Ok(())
}

#[test]
fn setup_remove_hub_requires_explicit_hub_and_retires_runtime_on_credential_warning(
) -> Result<(), String> {
    let dir =
        TestDirectory(std::env::temp_dir().join(format!("cito-remove-hub-{}", random_uuid_v4())));
    let config = profile_config(
        &dir,
        json!({"default_hub":"work","hubs":{"local":{"url":"local://"},"work":{"url":"http://127.0.0.1:1"}}}),
    );
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    for bad in [
        json!({"op":"setup_remove_hub"}),
        json!({"op":"setup_remove_hub","hub":Value::Null}),
        json!({"op":"setup_remove_hub","hub":"   "}),
    ] {
        assert!(service
            .action(&bad)
            .unwrap_err()
            .starts_with("INVALID_INPUT:"));
    }
    assert!(service.slots.contains_key("work"));
    // Make token cleanup fail with EISDIR while removing work.
    fs::create_dir_all(service.config.state_dir.join("oidc-token-work.json"))
        .map_err(|e| e.to_string())?;
    let removed = service.action(&json!({"op":"setup_remove_hub","hub":"work"}))?;
    assert_eq!(removed["committed"], true);
    assert!(removed["warning"].is_string(), "{removed}");
    assert!(!service.slots.contains_key("work"));
    assert!(service.hub_control("work").is_none());
    let token = service.config.state_dir.join("oidc-token-work.json");
    let before = service.raw_config()?;
    let generation = string(&before[ConfigSnapshot::PENDING_HUB_REMOVALS], "work");
    assert_eq!(generation.len(), 32);
    fs::remove_dir(&token).map_err(|e| e.to_string())?;
    service.mutate_config(|raw| {
        raw["hubs"]["work"] = json!({"url":"https://hub.example.com","enabled":false});
        Ok(())
    })?;
    fs::write(&token, b"replacement").map_err(|e| e.to_string())?;
    let service = Arc::new(Mutex::new(service.into_inner()));
    let _cleanup = ServiceCleanup {
        service: service.clone(),
    };
    http_actions::reconcile_hub_removals(&service);
    assert_eq!(fs::read(&token).unwrap(), b"replacement");
    assert_eq!(
        service.lock().unwrap().raw_config()?[ConfigSnapshot::PENDING_HUB_REMOVALS]["work"],
        generation
    );
    Ok(())
}

#[test]
fn stop_replaces_fenced_binding_without_reviving_previous_hub_activity() -> Result<(), String> {
    let (_dir, mut service) = TestService::local()?;
    let slot = service.slot("local")?;
    let principal = string(&slot.identity, "principal_id");
    let id = listener_id(principal, "agent", "session");
    service.state.db.execute("INSERT INTO local_listeners(hub,listener_id,principal_id,hub_url,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status) VALUES('local',?,?,'https://old.example.com','alice','host','host','agent','session','','Old','','self','FENCED_INACTIVE')", &[json!(id),json!(principal)])?;
    service.state.db.execute("INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,hub_url,principal_id) VALUES('local','old-signal',?,1,1,'bob','host','Sender','Work','now',?,'STORED_PASSIVE','https://old.example.com',?)", &[json!(id),json!(now_ms()+60_000),json!(principal)])?;
    service.action(
        &json!({"op":"unlisten_session","hub":"local","harness":"agent","session_id":"session"}),
    )?;
    let row = service
        .state
        .listener("local", &id)?
        .ok_or("Missing Stop row")?;
    assert_eq!(row["status"], "UNLISTENED");
    assert_eq!(row["hub_url"], "local://");
    assert_eq!(row["user_stopped"], 1);
    assert_eq!(service.state.query_activity("all", "", "")?.total, 0);
    assert_eq!(
        service.state.db.query(
            "SELECT hub_url FROM local_signals WHERE signal_id='old-signal'",
            &[]
        )?,
        vec![json!({"hub_url":"https://old.example.com"})]
    );
    Ok(())
}

#[test]
fn control_scope_damaged_unlisten_all_and_auto_listen_profile_lock() -> Result<(), String> {
    let dir = TestDirectory(
        std::env::temp_dir().join(format!("cito-control-scope-{}", random_uuid_v4())),
    );
    let config = profile_config(
        &dir,
        json!({"default_hub":"local","hubs":{"local":{"url":"local://","autoListen":true}}}),
    );
    let mut service = TestService::open(&config, &test_plugins(vec![]))?;
    service.action(&json!({"op":"set_human_device","attach":true}))?;
    for bad_scope in [json!("invalid"), json!(""), json!(123)] {
        assert!(service
            .action(&json!({"op":"human_inbox_update","scope":bad_scope}))
            .unwrap_err()
            .starts_with("INVALID_INPUT:"));
    }
    assert_eq!(
        service.action(&json!({"op":"human_inbox_update","scope":"self"}))?["committed"],
        true
    );

    // Concurrent profile change on disk before set_auto_listen acquires config lock.
    let profile = service.auto_listen_profile("local")?;
    let mut raw = service.raw_config()?;
    raw["hubs"]["local"]["url"] = json!("http://127.0.0.1:1");
    fs::write(&service.config.config_path, raw.to_string()).map_err(|e| e.to_string())?;
    let stale = service
        .set_auto_listen_locked("local", false, &profile, &mut mcp::Detaches::default())
        .unwrap_err();
    assert!(stale.starts_with("STALE_GENERATION:"), "{stale}");
    assert_eq!(service.raw_config()?["hubs"]["local"]["autoListen"], true);

    // The in-memory fallback alone cannot commit a stop on a damaged profile.
    fs::write(&service.config.config_path, "{").map_err(|e| e.to_string())?;
    let stopped = service.action(&json!({"op":"unlisten_all"}))?;
    assert_eq!(stopped["ok"], false);
    assert_eq!(stopped["committed"], false);
    assert_eq!(stopped["removed"], 0);
    assert_eq!(stopped["policy_errors"].as_array().unwrap().len(), 1);
    assert!(
        string(&stopped, "error").contains("config.json"),
        "{stopped}"
    );
    assert_eq!(service.slots["local"].config["autoListen"], false);
    assert_eq!(fs::read(&service.config.config_path).unwrap(), b"{");
    Ok(())
}
