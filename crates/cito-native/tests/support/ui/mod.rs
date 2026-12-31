use super::support::*;
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    time::{Duration, Instant},
};

const REQUEST_LIMIT: usize = 1_048_576;
const REOPEN_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) fn built_ui() -> &'static str {
    match option_env!("CITO_TEST_BUILT_UI") {
        Some(path) => path,
        None => panic!("Companion pipe tests require the debug profile"),
    }
}

/// The sandbox daemon owns the actual companion's stdin and stdout. HTTP is
/// used only for public control ingress, never to relay UI actions or frames.
struct ClosedLoop<'a> {
    fixture: &'a Fixture,
    daemon: usize,
}

impl<'a> ClosedLoop<'a> {
    fn new(fixture: &'a Fixture) -> Self {
        let daemon = fixture.daemon(&[("CITO_DISABLE_UI", "0"), ("CITO_UI_BINARY", built_ui())]);
        Self { fixture, daemon }
    }

    fn companion_pid(&self) -> u32 {
        let parent = self.fixture.pid(self.daemon).to_string();
        let mut pid = None;
        wait(|| {
            let (_, children, _) =
                self.fixture
                    .command("/usr/bin/pgrep", &["-P", &parent, "-x", "cito-ui"], "");
            pid = children.trim().parse::<u32>().ok();
            pid.is_some()
        });
        let pid = pid.unwrap();
        let (ok, path, err) =
            self.fixture
                .command("/bin/ps", &["-p", &pid.to_string(), "-o", "comm="], "");
        assert!(ok, "{err}");
        assert_eq!(
            fs::canonicalize(path.trim()).unwrap(),
            fs::canonicalize(built_ui()).unwrap()
        );
        pid
    }

    fn reopen(&self, action: Value) {
        let start = Instant::now();
        // The daemon returns success only when the attached UI replies to the
        // generated reopen_id; HTTP acceptance alone is not a success signal.
        assert_eq!(
            self.fixture.daemon_client().http("/control", &action),
            (200, json!({"ok":true}))
        );
        assert!(
            start.elapsed() < REOPEN_TIMEOUT,
            "Reopen took {:?}",
            start.elapsed()
        );
    }

    fn shutdown(self) {
        self.fixture.signal(self.daemon, libc::SIGTERM);
        assert!(self
            .fixture
            .wait_for_exit(self.daemon, REOPEN_TIMEOUT)
            .success());
    }
}

#[test]
fn spawn_ui_and_reopen_over_the_daemon_owned_pipe() {
    let _desktop = desktop_process_lock();
    let f = Fixture::new(json!({}));
    let cycle = ClosedLoop::new(&f);
    let pid = cycle.companion_pid();
    for action in [
        json!({"op":"reopen_ui"}),
        json!({"op":"reopen_ui","request_id":9}),
        json!({"op":"reopen_ui","request_id":"9"}),
    ] {
        cycle.reopen(action);
        assert_eq!(cycle.companion_pid(), pid);
    }
    cycle.shutdown();
    assert!(!cito_native::support::alive(pid));
}

#[test]
fn real_daemon_frame_over_one_mib_is_accepted_on_the_same_stream() {
    let _desktop = desktop_process_lock();
    let f = Fixture::new(json!({}));
    let cycle = ClosedLoop::new(&f);
    let pid = cycle.companion_pid();
    cycle.reopen(json!({"op":"reopen_ui"}));
    let mut action = json!({"op":"reopen_ui","request_id":""});
    let padding = REQUEST_LIMIT - action.to_string().len();
    action["request_id"] = json!("x".repeat(padding));
    assert_eq!(action.to_string().len(), REQUEST_LIMIT);
    // The actual daemon carries the request_id unchanged and adds its own
    // 32-digit reopen_id. The ack proves decoding of that oversized frame.
    cycle.reopen(action);
    cycle.reopen(json!({"op":"reopen_ui"}));
    assert_eq!(cycle.companion_pid(), pid);
    cycle.shutdown();
}

#[test]
fn control_reopen_opens_settings_before_remote_inventory_settles() {
    let _desktop = desktop_process_lock();
    let host = Fixture::new(json!({}));
    let plugin = host.state.join("hub/plugins/remote-channel");
    fs::create_dir_all(&plugin).unwrap();
    fs::write(plugin.join("plugin.json"), json!({"id":"remote-channel","kind":"human-channel","displayName":"Remote channel","scope":"hub",
        "command":["python3",root().join("crates/cito-native/tests/hub/channel.py")],"fields":[]}).to_string()).unwrap();
    let (_, hub_port) = host.hub();
    let proxy = port();
    let f = Fixture::new(json!({"default_hub":"work","hubs":{
        "local":{"url":"local://","enabled":false},
        "work":{"url":format!("http://127.0.0.1:{proxy}"),"authMode":"none","user":"alice"}
    }}));
    f.inventory_proxy(proxy, hub_port);
    let cycle = ClosedLoop::new(&f);
    let gate = json!({"name":"reopen"});
    assert_eq!(http(proxy, "/gate", Some(&gate)).0, 200);

    cycle.reopen(json!({"op":"reopen_ui"}));
    // Only the real companion opens Settings. The gated remote inventory
    // request witnesses that action independently of the control response.
    wait(|| http(proxy, "/status", None).1["waiting"] == json!(["reopen"]));
    assert_eq!(http(f.port, "/health", None).0, 200);
    assert_eq!(f.snapshot()["settings"]["channels"], json!([]));
    assert_eq!(http(proxy, "/release/reopen", None).0, 200);
    wait(|| f.snapshot()["settings"]["channels"][0]["id"] == "remote-channel");
    cycle.shutdown();
}

// Feed unmodified frames from the daemon-owned recorder into the production
// companion. Its reopen ack is a barrier after decoding the recorded stream.
fn replay_daemon_frames(fixture: &Fixture, barrier: &str) {
    let _desktop = desktop_process_lock();
    let ui = fixture.spawn(built_ui(), &["--daemon-stdio"], &[]);
    fixture.send_raw(ui, &fs::read(fixture.home.join("ui-frames")).unwrap());
    reopen_barrier(fixture, ui, barrier);
    fixture.eof(ui);
    assert!(fixture.wait_for_exit(ui, REOPEN_TIMEOUT).success());
    let stderr = fixture.output(ui, true);
    assert!(!stderr.contains("cito-ui:"), "{stderr}");
}

fn reopen_frame(id: &str, generation: u64, budget: Duration) -> Value {
    // Match Swift DispatchTime's uptime, not wall time or a relative deadline.
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime writes into one live, exclusively borrowed timespec.
    assert_eq!(unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut time) }, 0);
    let now = (time.tv_sec as u64) * 1_000_000_000 + time.tv_nsec as u64;
    let deadline = now + u64::try_from(budget.as_nanos()).unwrap();
    json!({"op":"reopen_ui","reopen_id":id,
        "ui_generation":generation,"deadline_uptime_ns":deadline})
}

fn reopen_barrier(fixture: &Fixture, ui: usize, barrier: &str) {
    let generation = 1;
    fixture.send(ui, reopen_frame(barrier, generation, REOPEN_TIMEOUT));
    wait_for(REOPEN_TIMEOUT, || {
        assert!(!fixture.exited(ui), "{}", fixture.output(ui, true));
        fixture.frames_for(ui, "reopen_ack")
            .any(|ack| ack["reopen_id"] == barrier && ack["ui_generation"] == generation)
    });
}

// This is a protocol probe, not a Swift substitute. It exercises the real
// daemon-owned pipe and can withhold reads without coordinating with runtime internals.
struct RawPeer {
    control: BufReader<TcpStream>,
    daemon: usize,
}

impl RawPeer {
    fn start(f: &Fixture) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port().to_string();
        let peer = f.dir.join("stdio-probe");
        script(
            &peer,
            r#"#!/usr/bin/env python3
import array, fcntl, json, os, selectors, socket, sys, termios
peer = socket.create_connection(('127.0.0.1', int(os.environ['CITO_TEST_PEER_PORT'])), timeout=5)
peer.settimeout(None)
control = peer.makefile('rb', buffering=0)
with selectors.DefaultSelector() as selector, open(os.path.join(os.environ['HOME'], 'ui-frames'), 'ab', buffering=0) as log:
    selector.register(peer, selectors.EVENT_READ)
    selector.register(0, selectors.EVENT_READ)
    while True:
        for key, _ in selector.select():
            if key.fd == 0:
                data = os.read(0, 65536)
                if not data: sys.exit(0)
                log.write(data)
                continue
            line = control.readline()
            if not line: sys.exit(0)
            packet = json.loads(line)
            cmd = packet.get('probe')
            result = {}
            if cmd == 'pause':
                selector.unregister(0)
            elif cmd == 'resume':
                selector.register(0, selectors.EVENT_READ)
            elif cmd == 'pending':
                available = array.array('i', [0])
                fcntl.ioctl(0, termios.FIONREAD, available)
                result['bytes'] = available[0]
            else:
                print(json.dumps(packet['action']), flush=True)
            peer.sendall(json.dumps(result).encode() + b'\n')
"#,
        );
        let daemon = f.daemon(&[
            ("CITO_DISABLE_UI", "0"),
            ("CITO_UI_BINARY", peer.to_str().unwrap()),
            ("CITO_TEST_PEER_PORT", &port),
        ]);
        let mut stream = None;
        wait_for(REOPEN_TIMEOUT, || match listener.accept() {
            Ok((socket, _)) => {
                stream = Some(socket);
                true
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => false,
            Err(error) => panic!("{error}"),
        });
        let stream = stream.unwrap();
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(REOPEN_TIMEOUT)).unwrap();
        stream.set_write_timeout(Some(REOPEN_TIMEOUT)).unwrap();
        wait_for(REOPEN_TIMEOUT, || !ui_frames(f).is_empty());
        Self {
            control: BufReader::new(stream),
            daemon,
        }
    }

    fn command(&mut self, packet: Value) -> Value {
        writeln!(self.control.get_mut(), "{packet}").unwrap();
        let mut line = String::new();
        self.control.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn send(&mut self, action: Value) {
        self.command(json!({"action":action}));
    }

    fn quit(&mut self, request_id: Value, budget: Duration) {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: clock_gettime writes into one live, exclusively borrowed timespec.
        assert_eq!(
            unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut time) },
            0
        );
        let uptime = (time.tv_sec as u64) * 1_000_000_000 + time.tv_nsec as u64;
        let deadline = uptime + u64::try_from(budget.as_nanos()).unwrap();
        self.send(json!({"op":"quit","request_id":request_id,"deadline_uptime_ns":deadline}));
    }
}

fn raw_frame(f: &Fixture, predicate: impl Fn(&Value) -> bool) -> Value {
    let mut found = None;
    wait_for(REOPEN_TIMEOUT, || {
        found = ui_frames(f).into_iter().find(&predicate);
        found.is_some()
    });
    found.unwrap()
}

#[test]
fn v141_raw_pipe_reopen_and_quit_respect_deadline_and_connection() {
    let f = Fixture::new(json!({}));
    let mut peer = RawPeer::start(&f);
    let client = f.daemon_client();
    let reopen = |id| client.http("/control", &json!({"op":"reopen_ui","request_id":id}));
    std::thread::scope(|threads| {
        let wrong = threads.spawn(|| reopen(json!(9)));
        let frame = raw_frame(&f, |row| row["op"] == "reopen_ui" && row["request_id"] == 9);
        let generation = frame["ui_generation"].as_u64().unwrap();
        assert!(frame["deadline_uptime_ns"].is_u64());
        peer.send(json!({"op":"reopen_ack","reopen_id":frame["reopen_id"],"ui_generation":generation + 1}));
        let valid = threads.spawn(|| reopen(json!("9")));
        let next = raw_frame(&f, |row| {
            row["op"] == "reopen_ui" && row["request_id"] == "9"
        });
        assert_ne!(next["reopen_id"], frame["reopen_id"]);
        peer.send(
            json!({"op":"reopen_ack","reopen_id":next["reopen_id"],"ui_generation":generation}),
        );
        assert_eq!(valid.join().unwrap(), (200, json!({"ok":true})));
        assert_eq!(wrong.join().unwrap().0, 400);
        peer.send(
            json!({"op":"reopen_ack","reopen_id":frame["reopen_id"],"ui_generation":generation}),
        );

        peer.command(json!({"probe":"pause"}));
        let blocked = threads.spawn(|| reopen(json!("x".repeat(800_000))));
        wait_for(Duration::from_secs(2), || {
            peer.command(json!({"probe":"pending"}))["bytes"]
                .as_u64()
                .unwrap()
                > 0
        });
        peer.quit(json!("stalled"), Duration::from_secs(2));
        assert_eq!(blocked.join().unwrap().0, 400);
        assert_eq!(http(f.port, "/health", None).0, 200);
        peer.command(json!({"probe":"resume"}));
        let recovery = threads.spawn(|| reopen(json!("recovered")));
        let next = raw_frame(&f, |row| {
            row["op"] == "reopen_ui" && row["request_id"] == "recovered"
        });
        peer.send(json!({"op":"reopen_ack","reopen_id":next["reopen_id"]}));
        assert_eq!(recovery.join().unwrap(), (200, json!({"ok":true})));
        assert!(!ui_frames(&f)
            .iter()
            .any(|row| row["request_id"] == "stalled"));
    });
    peer.quit(json!("expired"), Duration::ZERO);
    let result = raw_frame(&f, |row| row["request_id"] == "expired");
    assert_eq!(result["committed"], false, "{result}");
    peer.quit(json!(77), Duration::from_secs(3));
    let result = raw_frame(&f, |row| row["request_id"] == 77);
    assert_eq!(result["quit_status"], "accepted", "{result}");
    assert!(result["committed"].is_null(), "{result}");
    assert!(f.wait_for_exit(peer.daemon, REOPEN_TIMEOUT).success());
}

#[test]
fn v141_raw_pipe_settings_inventory_does_not_own_find_or_stale_view() {
    let host = Fixture::new(json!({}));
    let plugin = host.state.join("hub/plugins/remote-channel");
    fs::create_dir_all(&plugin).unwrap();
    fs::write(plugin.join("plugin.json"), json!({"id":"remote-channel","kind":"human-channel","displayName":"Remote channel","scope":"hub",
        "command":["python3",root().join("crates/cito-native/tests/hub/channel.py")],"fields":[]}).to_string()).unwrap();
    let (_, hub_port) = host.hub();
    let proxy = port();
    let f = Fixture::new(json!({"hubs":{"local":{"url":"local://"},
        "work":{"url":format!("http://127.0.0.1:{proxy}"),"authMode":"none","user":"alice"}}}));
    f.inventory_proxy(proxy, hub_port);
    let mut peer = RawPeer::start(&f);
    assert_eq!(http(proxy, "/gate", Some(&json!({"name":"open"}))).0, 200);
    peer.send(json!({"op":"open_settings","hub":"work","request_id":31}));
    wait_for(Duration::from_secs(3), || {
        http(proxy, "/status", None).1["waiting"] == json!(["open"])
    });
    let opening = raw_frame(&f, |row| row["request_id"] == 31);
    assert_eq!(opening["settings"]["settings_hub"], "work");
    assert_eq!(opening["settings"]["channel_inventory_status"], "unfetched");
    peer.send(json!({"op":"open_directory","hub":"local","query":"unmatched","request_id":"31"}));
    peer.send(json!({"op":"open_settings","hub":"local","request_id":"switch"}));
    let page = raw_frame(&f, |row| row["request_id"] == "31");
    assert_eq!(page["op"], "directory");
    assert_eq!(page["hub"], "local");
    assert_eq!(page["query"], "unmatched");
    assert_eq!(page["query_outcome"]["status"], "ok");
    assert_eq!(page["peers"], json!([]));
    peer.send(json!({"op":"query_directory","hub":"local","harness_mode":"invalid","request_id":32}));
    let rejected = raw_frame(&f, |row| row["request_id"] == json!(32));
    assert_eq!(rejected["op"], "error");
    assert_eq!(rejected["source_op"], "query_directory");
    assert_eq!(rejected["hub"], "local");
    assert_eq!(rejected["ok"], false);
    assert_eq!(rejected["committed"], false);
    assert_eq!(rejected["error"], "Unknown harness mode");
    let switched = raw_frame(&f, |row| row["request_id"] == "switch");
    assert_eq!(switched["settings"]["settings_hub"], "local");
    assert_eq!(http(proxy, "/status", None).1["waiting"], json!(["open"]));
    let legacy = f.action_ok(
        json!({"op":"query_directory","hub":"local","request_id":"legacy","query":"unmatched"}),
    );
    assert_eq!(legacy["op"], "directory");
    assert_eq!(legacy["request_id"], "legacy");
    assert!(page["activity_snapshot"].is_string());
    for field in ["hub", "query", "matched_count", "peers", "activity_snapshot"] {
        assert_eq!(legacy[field], page[field], "{field}");
    }
    assert_eq!(http(proxy, "/release/open", None).0, 200);
    wait_for(REOPEN_TIMEOUT, || {
        http(proxy, "/status", None).1["completed"] == json!(["open"])
    });
    // Snapshot and independently correlated write receipt still belong to the current owner.
    f.action_ok(json!({"op":"set_host_name","host_name":"Review desk","request_id":"barrier"}));
    raw_frame(&f, |row| row["request_id"] == "barrier");
    let frames = ui_frames(&f);
    assert!(!frames.iter().any(|row| row["request_id"] == "legacy"));
    let after = frames
        .iter()
        .skip_while(|row| row["request_id"] != "switch");
    assert!(after.filter(|row| row["settings"].is_object()).all(|row| {
        row["settings"]["settings_hub"] == "local"
            && !row["settings"]["channels"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|channel| channel["id"] == "remote-channel")
    }));
    f.signal(peer.daemon, libc::SIGTERM);
    assert!(f.wait_for_exit(peer.daemon, REOPEN_TIMEOUT).success());
}

fn registration_provider(f: &Fixture, id: &str) {
    let path = install_builtin_override(
        f,
        id,
        json!({"id":id,"kind":"agent-harness",
        "displayName":"Fixture agent","tier":"experimental","pidBound":false,"command":["python3","./driver.py"]}),
    );
    fs::write(
        path.join("driver.py"),
        r#"import json, pathlib, sys
request = json.load(sys.stdin)
root = pathlib.Path(__file__).resolve().parent
caller = dict(harness=root.name, session_id='review', title='Review', cwd=str(root))
print(json.dumps(dict(ok=True, caller=caller, status='alive', current_session_id='review',
                      installed=True, configured=True, paths=[], sessions=[])))
"#,
    )
    .unwrap();
}

fn listen_fixture(f: &Fixture, hub: &str, harness: &str) {
    f.tool(
        "cito_listen",
        json!({"hub":hub,"about":"Review","scope":"workspace"}),
        json!({"expected_harness":harness,"expected_session_id":"review"}),
    );
}

#[test]
fn v141_raw_pipe_reviewed_local_stop_preserves_other_hubs_and_devices() {
    let hub = Fixture::new(json!({}));
    let (_, upstream) = hub.hub();
    let config = json!({"hubs":{"local":{"url":"local://","autoListen":false},
        "work":{"url":format!("http://127.0.0.1:{upstream}"),"authMode":"none","user":"alice","autoListen":true}}});
    let sibling = Fixture::new(config.clone());
    registration_provider(&sibling, "sibling");
    sibling.daemon(&[]);
    listen_fixture(&sibling, "work", "sibling");
    let f = Fixture::new(config);
    for id in ["alpha", "bravo"] {
        registration_provider(&f, id);
    }
    let mut peer = RawPeer::start(&f);
    listen_fixture(&f, "local", "alpha");
    listen_fixture(&f, "work", "alpha");
    let review = || {
        let snapshot = f.snapshot();
        let work = snapshot["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|hub| hub["name"] == "work")
            .unwrap();
        let host = fs::read_to_string(f.state.join("host-id")).unwrap();
        let bindings: Vec<_> = snapshot["listeners"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| {
                row["hub"] == "work" && row["host_id"] == host && row["harness"] != "human"
            })
            .filter_map(|row| row.get("local_binding").cloned())
            .collect();
        json!({"op":"unlisten_all","hub":"work","expected_authority":work["action_authority"],
            "expected_stop":{"host_id":host,"auto_listen":work["auto_listen"],"bindings":bindings}})
    };
    let mut stale = review();
    assert_eq!(
        stale["expected_stop"]["bindings"].as_array().unwrap().len(),
        1,
        "{stale}"
    );
    listen_fixture(&f, "work", "bravo");
    stale["request_id"] = json!("stale-review");
    peer.send(stale);
    let rejected = raw_frame(&f, |row| row["request_id"] == "stale-review");
    assert_eq!(rejected["error_code"], "STALE_GENERATION", "{rejected}");
    assert_eq!(rejected["committed"], false);
    assert_eq!(read_json(&f.config)["hubs"]["work"]["autoListen"], true);
    assert_eq!(f.rows("SELECT listener_id FROM local_listeners WHERE hub='work' AND harness!='human' AND status='ACTIVE'").len(), 2);

    let mut current = review();
    assert_eq!(
        current["expected_stop"]["bindings"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "{current}"
    );
    current["request_id"] = json!("current-review");
    peer.send(current);
    let result = raw_frame(&f, |row| row["request_id"] == "current-review");
    assert_eq!(result["committed"], true, "{result}");
    assert_eq!(result["removed"], 2, "{result}");
    assert_eq!(result["auto_listen_disabled"], true, "{result}");
    assert_eq!(read_json(&f.config)["hubs"]["work"]["autoListen"], false);
    assert_eq!(
        read_json(&sibling.config)["hubs"]["work"]["autoListen"],
        true
    );
    assert_eq!(
        f.rows(
            "SELECT hub,harness FROM local_listeners WHERE harness!='human' AND status='ACTIVE'"
        ),
        vec![json!({"hub":"local","harness":"alpha"})]
    );
    let sibling_id = sibling
        .rows("SELECT listener_id FROM local_listeners WHERE harness='sibling'")
        .remove(0)["listener_id"]
        .clone();
    let sibling_node = hub
        .db("hub/hub.sqlite")
        .query(
            "SELECT json_extract(CAST(value AS TEXT),'$.state') AS status FROM hub_kv WHERE key=?",
            &[sibling_id],
        )
        .unwrap();
    assert_eq!(sibling_node, vec![json!({"status":"ACTIVE"})]);
}

#[test]
fn v141_raw_pipe_disconnect_all_reports_actual_prefix_warnings_and_failure() {
    let f = Fixture::new(json!({"hubs":{"local":{"url":"local://","autoListen":false}}}));
    for id in ["alpha", "bravo", "charlie"] {
        registration_provider(&f, id);
    }
    let mut peer = RawPeer::start(&f);
    for id in ["alpha", "bravo", "charlie"] {
        listen_fixture(&f, "local", id);
    }
    let rows = f.rows("SELECT listener_id,harness FROM local_listeners WHERE harness!='human' AND status='ACTIVE' ORDER BY hub,listener_id");
    let [first, second, third] = rows.as_slice() else {
        panic!("{rows:?}")
    };
    // Fail the first target's remote cleanup and the second target's local transaction.
    // The third target must not be attempted, and no integration removal may follow.
    let trigger_literal = |row: &Value| {
        let id = row["listener_id"].as_str().unwrap();
        assert!(id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'));
        id.to_owned()
    };
    f.db("hub.sqlite")
        .execute(
            &format!(
                "CREATE TRIGGER reject_remote BEFORE UPDATE ON hub_kv
        WHEN OLD.key='{}' BEGIN SELECT RAISE(ABORT,'remote cleanup blocked'); END",
                trigger_literal(first)
            ),
            &[],
        )
        .unwrap();
    f.db("state.sqlite").execute(&format!("CREATE TRIGGER reject_local BEFORE UPDATE OF status ON local_listeners
        WHEN NEW.status='UNLISTENED' AND OLD.listener_id='{}' BEGIN SELECT RAISE(ABORT,'local stop blocked'); END", trigger_literal(second)), &[]).unwrap();
    peer.send(json!({"op":"setup_disconnect_all","request_id":23}));
    let result = raw_frame(&f, |row| row["request_id"] == 23);
    assert_eq!(result["op"], "settings", "{result}");
    assert_eq!(result["committed"], true, "{result}");
    assert_eq!(result["ok"], false, "{result}");
    assert_eq!(result["outcome_unknown"], false, "{result}");
    assert_eq!(result["removed"], 1, "{result}");
    assert_eq!(result["outcomes"][0]["listener_id"], first["listener_id"]);
    assert_eq!(result["outcomes"][0]["detach_status"], "pending");
    assert_eq!(
        result["failed_target"]["listener_id"],
        second["listener_id"]
    );
    assert!(result["local_errors"][0]
        .as_str()
        .unwrap()
        .contains("local stop blocked"));
    assert!(result["warnings"][0]
        .as_str()
        .unwrap()
        .contains("remote cleanup blocked"));
    assert_eq!(f.rows("SELECT listener_id,status FROM local_listeners WHERE harness!='human' ORDER BY hub,listener_id"),
        vec![json!({"listener_id":first["listener_id"],"status":"UNLISTENED"}),
             json!({"listener_id":second["listener_id"],"status":"ACTIVE"}),
             json!({"listener_id":third["listener_id"],"status":"ACTIVE"})]);
    assert_eq!(http(f.port, "/health", None).0, 200);
}

mod pipe;
