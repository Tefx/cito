use super::support::*;
use serde_json::{json, Value};
use std::{
    fs,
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
    cycle.reopen(json!({"op":"reopen_ui"}));
    assert_eq!(cycle.companion_pid(), pid);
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
    fixture.send(ui, json!({"op":"reopen_ui","reopen_id":barrier}));
    wait_for(REOPEN_TIMEOUT, || {
        fixture
            .frames_for(ui, "reopen_ack")
            .any(|ack| ack["reopen_id"] == barrier)
    });
    fixture.eof(ui);
    assert!(fixture.wait_for_exit(ui, REOPEN_TIMEOUT).success());
    let stderr = fixture.output(ui, true);
    assert!(!stderr.contains("cito-ui:"), "{stderr}");
}

mod pipe;
