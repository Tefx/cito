use super::support::*;
use serde_json::{json, Value};
use std::fs;

/// Deliberate HTTP `/ui` relay harness preserving daemon frame order without
/// synthesizing state/settings/result frames.
struct RelayLoop<'a> {
    f: &'a Fixture,
    ui: usize,
    action_offset: usize,
    frames: Vec<Value>,
    frame_offset: u64,
    results: Vec<(Value, u16, Value)>,
}
impl<'a> RelayLoop<'a> {
    fn new(f: &'a Fixture) -> Self {
        f.recording_daemon();
        Self {
            f,
            ui: start(f),
            action_offset: 0,
            frames: Vec::new(),
            frame_offset: 0,
            results: Vec::new(),
        }
    }
    fn pump(&mut self) {
        self.pump_through(|_| false);
    }
    /// Pause after a particular producer frame so tests can observe one settlement
    /// before its following projections enter AppKit.
    fn pump_through(&mut self, stop: impl Fn(&Value) -> bool) -> bool {
        let (f, ui) = (self.f, self.ui);
        self.relay_through(|frame| {
            inspect(f, ui);
            stop(frame)
        })
    }
    fn relay_through(&mut self, mut stop: impl FnMut(&Value) -> bool) -> bool {
        let (end, actions) = self.f.with_output(self.ui, false, |output| {
            // The stdout reader appends complete lines; parse only the suffix
            // not yet forwarded and release the reader lock before HTTP I/O.
            let actions = output[self.action_offset..]
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .collect::<Vec<_>>();
            (output.len(), actions)
        });
        for action in actions {
            let (status, result) = self.f.action(action.clone());
            self.results.push((action, status, result));
        }
        self.action_offset = end;
        use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
        let mut file = fs::File::open(self.f.home.join("ui-frames")).unwrap();
        let end = file.metadata().unwrap().len();
        file.seek(SeekFrom::Start(self.frame_offset)).unwrap();
        let mut input = BufReader::new(file.take(end.saturating_sub(self.frame_offset)));
        let mut line = String::new();
        loop {
            let bytes = input.read_line(&mut line).unwrap();
            // The producer may still be writing its last line. Retain that
            // line's starting offset until its newline lands.
            if !line.ends_with('\n') {
                return false;
            }
            self.frame_offset += bytes as u64;
            if let Ok(frame) = serde_json::from_str::<Value>(&line) {
                self.f.send(self.ui, frame.clone());
                let reached = stop(&frame);
                self.frames.push(frame);
                if reached {
                    return true;
                }
            }
            line.clear();
        }
    }
    /// Observe the mounted state after draining the available batch.
    #[track_caller]
    fn until(&mut self, predicate: impl Fn(&Value) -> bool) -> Value {
        self.until_snapshot(predicate, false)
    }
    /// Observe transient feedback before relaying any later frames.
    #[track_caller]
    fn until_frame(&mut self, predicate: impl Fn(&Value) -> bool) -> Value {
        self.until_snapshot(predicate, true)
    }
    #[track_caller]
    fn until_snapshot(&mut self, predicate: impl Fn(&Value) -> bool, stop_on_match: bool) -> Value {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(24);
        loop {
            let (f, ui) = (self.f, self.ui);
            let mut snapshot = None;
            let matched = self.relay_through(|_| {
                let s = inspect(f, ui);
                let matched = stop_on_match && predicate(&s);
                snapshot = Some(s);
                matched
            });
            let s = snapshot.unwrap_or_else(|| inspect(f, ui));
            if matched || (!stop_on_match && predicate(&s)) {
                return s;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "Relay timeout (active tab: {}; latest operation: {:?})",
                s["settings_tab"],
                self.results.last().map(|(a, status, _)| (&a["op"], status))
            );
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
    }
    fn control(&mut self, id: &str) {
        control(self.f, self.ui, id);
        inspect(self.f, self.ui);
    }
    fn input(&mut self, id: &str, value: &str) {
        self.f.send(
            self.ui,
            json!({"op":"test_settings_input","id":id,"value":value}),
        );
        inspect(self.f, self.ui);
    }
    fn snapshot(&mut self, surface: &str, name: &str) {
        self.pump();
        // render_png already checks the mounted view before capture and again
        // after any requested capture. No extra identical inspections needed.
        render_png(self.f, self.ui, surface, name);
    }
}

/// Real daemon `spawn_ui` NDJSON transport owning actual Swift `stdin`/`stdout`,
/// paired with an opt-in headless test-command FIFO (`CITO_UI_TEST_COMMANDS_FD=3`)
/// and inspector stderr file (`$HOME/ui-stderr`).
struct ClosedLoop<'a> {
    f: &'a Fixture,
    daemon: usize,
    commands: fs::File,
    stderr_offset: u64,
    stderr_tail: Vec<u8>,
}
impl<'a> ClosedLoop<'a> {
    fn new(f: &'a Fixture) -> Self {
        Self::with_env(f, &[])
    }
    fn with_env(f: &'a Fixture, extra: &[(&str, &str)]) -> Self {
        use std::os::unix::{ffi::OsStrExt, fs::OpenOptionsExt};

        let commands_path = f.home.join("ui-commands");
        let c_path = std::ffi::CString::new(commands_path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        let launcher = f.dir.join("native-ui.sh");
        script(
            &launcher,
            "#!/bin/sh\necho $$ >> \"$HOME/ui-pids\"\nexec 3<> \"$HOME/ui-commands\"\nCITO_UI_TEST_COMMANDS_FD=3 exec \"$TEST_UI\" 2>> \"$HOME/ui-stderr\"\n",
        );
        let mut env = vec![
            ("CITO_DISABLE_UI", "0"),
            ("CITO_UI_BINARY", launcher.to_str().unwrap()),
            ("TEST_UI", test_ui_binary()),
        ];
        env.extend_from_slice(extra);
        let daemon = f.daemon(&env);
        let mut commands = None;
        wait(|| {
            assert!(!f.exited(daemon), "{}", f.output(daemon, true));
            commands = fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&commands_path)
                .ok();
            commands.is_some()
        });
        Self {
            f,
            daemon,
            commands: commands.unwrap(),
            stderr_offset: 0,
            stderr_tail: Vec::new(),
        }
    }
    fn drain_stderr_lines(&mut self) -> Vec<String> {
        use std::io::{Read, Seek, SeekFrom};
        let Ok(mut file) = fs::File::open(self.f.home.join("ui-stderr")) else {
            return Vec::new();
        };
        if file.seek(SeekFrom::Start(self.stderr_offset)).is_err() {
            return Vec::new();
        }
        let mut chunk = Vec::new();
        if file.read_to_end(&mut chunk).is_err() || chunk.is_empty() {
            return Vec::new();
        }
        self.stderr_offset += chunk.len() as u64;
        self.stderr_tail.extend_from_slice(&chunk);
        let mut lines = Vec::new();
        while let Some(pos) = self.stderr_tail.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.stderr_tail.drain(..=pos).collect();
            lines.push(
                String::from_utf8_lossy(&line[..line.len() - 1])
                    .trim_end_matches('\r')
                    .to_owned(),
            );
        }
        lines
    }
    fn send_command(&mut self, command: Value) {
        use std::io::Write;
        writeln!(self.commands, "{command}").unwrap();
        self.commands.flush().unwrap();
    }
    fn inspect_unchecked(&mut self, appearance: Option<&str>) -> Value {
        let _ = self.drain_stderr_lines();
        self.send_command(json!({"op":"test_prepare_offscreen"}));
        self.send_command(json!({"op":"test_inspect_menu","appearance":appearance}));
        let mut matched = None;
        wait(|| {
            assert!(
                !self.f.exited(self.daemon),
                "{}",
                self.f.output(self.daemon, true)
            );
            for line in self.drain_stderr_lines() {
                if let Some(payload) = line.strip_prefix("cito-ui: menu ") {
                    matched = Some(serde_json::from_str::<Value>(payload).unwrap());
                }
            }
            matched.is_some()
        });
        matched.unwrap()
    }
    fn inspect(&mut self) -> Value {
        let snapshot = self.inspect_unchecked(None);
        assert_snapshot_clean(&snapshot);
        snapshot
    }
    #[track_caller]
    fn until(&mut self, predicate: impl Fn(&Value) -> bool) -> Value {
        use std::time::{Duration, Instant};
        let deadline = Instant::now() + Duration::from_secs(24);
        let mut interval = Duration::from_millis(15);
        loop {
            let s = self.inspect();
            if predicate(&s) {
                return s;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "Closed-loop timeout (menu: {}, selected Hub: {}, tab: {}, Directory: {} / {} / {}, form error: {}, Settings error: {})",
                s.menu("header_subtitle")["text"],
                s.menu("menu_hub_picker")["tooltip"],
                s["settings_tab"],
                s["directory_mode"],
                s["directory_hub"],
                s.directory("directory_empty_heading")["text"],
                s.settings("add_hub_error")["text"],
                s.settings("settings_error_label")["text"]
            );
            // Most frames arrive immediately. Back off when waiting on a daemon
            // refresh rather than continuously traversing the AppKit view tree.
            std::thread::sleep(interval.min(deadline.saturating_duration_since(Instant::now())));
            interval = (interval * 2).min(Duration::from_millis(100));
        }
    }
    fn control(&mut self, id: &str) {
        self.send_command(json!({"op":"test_prepare_offscreen"}));
        self.send_command(json!({"op":"test_control","id":id}));
        self.inspect();
    }
    fn pick(&mut self, id: &str, choice: &str) {
        self.send_command(json!({"op":"test_pick","id":id,"choice":choice}));
        self.inspect();
    }
    fn input(&mut self, id: &str, value: &str) {
        self.send_command(json!({"op":"test_settings_input","id":id,"value":value}));
        self.inspect();
    }
    fn open_panel(&mut self, surface: &str, mode: Option<&str>) {
        self.send_command(json!({"op":"test_open_panel","surface":surface,"mode":mode}));
        self.inspect();
    }
    fn pids(&self) -> Vec<i32> {
        fs::read_to_string(self.f.home.join("ui-pids"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.parse().ok())
            .collect()
    }
}

fn render_png(f: &Fixture, p: usize, surface: &str, name: &str) {
    if std::env::var_os("CITO_TEST_SNAPSHOT_DIR").is_some() {
        let stem = name.strip_suffix(".png").unwrap_or(name);
        for appearance in ["light", "dark"] {
            render_png_as(
                f,
                p,
                surface,
                &format!("{stem}_{appearance}.png"),
                Some(appearance),
            );
        }
    } else {
        render_png_as(f, p, surface, name, None);
    }
}
fn render_png_as(f: &Fixture, p: usize, surface: &str, name: &str, appearance: Option<&str>) {
    let snapshot = inspect_as(f, p, appearance);
    let Some(dir) = std::env::var_os("CITO_TEST_SNAPSHOT_DIR") else {
        return;
    };
    capture_png(
        f,
        p,
        surface,
        &std::path::Path::new(&dir).join(name),
        appearance,
        (surface == "settings")
            .then(|| snapshot["settings_items"].as_array().unwrap().get(1))
            .flatten()
            .map(|sheet| {
                (
                    (sheet["width"].as_f64().unwrap() * 2.0) as u32,
                    (sheet["height"].as_f64().unwrap() * 2.0) as u32,
                )
            }),
    );
    inspect_as(f, p, appearance);
}
fn capture_png(
    f: &Fixture,
    p: usize,
    surface: &str,
    path: &std::path::Path,
    appearance: Option<&str>,
    panel_size: Option<(u32, u32)>,
) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    prepare_offscreen(f, p);
    f.send(
        p,
        json!({"op":"test_render_png","surface":surface,"path":path,"appearance":appearance}),
    );
    wait(|| {
        f.output(p, true)
            .contains(&format!("rendered {}", path.display()))
    });
    let data = fs::read(path).unwrap();
    assert_eq!(&data[..8], b"\x89PNG\r\n\x1a\n");
    assert!(data.len() > 1000);
    let width = u32::from_be_bytes(data[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(data[20..24].try_into().unwrap());
    match (surface, panel_size) {
        ("settings" | "directory", Some(size)) => assert_eq!((width, height), size),
        ("settings", None) => assert_eq!((width, height), (1040, 920)),
        ("directory", _) => assert_eq!((width, height), (1472, 880)),
        ("menu", Some(size)) => assert_eq!((width, height), size),
        ("menu", None) => assert_eq!(width, 680),
        _ => panic!("Unexpected screenshot surface: {surface}"),
    }
    assert!(height > 100);
}

fn hubs() -> Value {
    json!([{"name":"personal","status":"connected","user":"alice","auth_mode":"oidc","error":null,"is_builtin":false,"supports_workspace_scope":true,"human_can_set_scope":true,"can_login":false},{"name":"work","status":"connected","user":"alice","auth_mode":"none","error":null,"is_builtin":false,"supports_workspace_scope":false,"human_can_set_scope":false,"can_login":false}])
}
fn listener() -> Value {
    json!({"hub":"personal","listener_id":"c_abcdefghijkl","public_id":"repo-abcdefghijkl","scoped_id":"personal:repo-abcdefghijkl","display_address":"alice/fixture#abcd","harness":"fixture","session_id":"s1","title":"café conversation","cwd":"/tmp","repo":null,"scope":"self","is_self_principal":true,"can_set_scope":true,"can_pin":true,"can_rename":true,"can_stop":true})
}
fn state() -> Value {
    json!({"op":"state","hubs":hubs(),"listeners":[listener()],"harnesses":[{"id":"fixture","display_name":"Fixture","sf_symbol":"terminal","tint":"purple","tier":"stable","order":0}],"unread_count":0,"directory_online_count":2})
}
fn stock_directory_harnesses() -> Value {
    json!(["pi", "codex", "antigravity", "claude"]
        .into_iter()
        .map(|id| {
            let app =
                cito_native::plugins::parse_manifest_dir(&root().join("plugins").join(id), true)
                    .unwrap();
            json!({"id":app.id,"display_name":app.display_name,"sf_symbol":app.sf_symbol,
                "tint":app.tint,"tier":app.tier,"order":app.order,"kind":"agent-harness"})
        })
        .collect::<Vec<_>>())
}
fn state_with_settings(settings: Value) -> Value {
    let mut frame = state();
    frame["settings"] = settings;
    frame
}
fn ui_fixture() -> (Fixture, usize) {
    let f = Fixture::new(json!({}));
    let ui = start(&f);
    (f, ui)
}
fn test_ui_binary() -> &'static str {
    match option_env!("CITO_TEST_BUILT_UI") {
        Some(path) => path,
        None => panic!("UI oracle tests require a non-release companion build"),
    }
}
fn start(f: &Fixture) -> usize {
    f.spawn(test_ui_binary(), &[], &[])
}
#[track_caller]
fn inspect(f: &Fixture, p: usize) -> Value {
    inspect_as(f, p, None)
}
fn prepare_offscreen(f: &Fixture, p: usize) {
    f.send(p, json!({"op":"test_prepare_offscreen"}));
}
fn inspect_unchecked(f: &Fixture, p: usize, appearance: Option<&str>) -> Value {
    prepare_offscreen(f, p);
    inspect_command(f, p, "test_inspect_menu", appearance)
}
fn inspect_mounted(f: &Fixture, p: usize) -> Value {
    inspect_command(f, p, "test_inspect_mounted", None)
}
fn inspect_command(f: &Fixture, p: usize, op: &str, appearance: Option<&str>) -> Value {
    inspect_frame(f, p, json!({"op":op,"appearance":appearance}))
}
#[track_caller]
fn inspect_frame(f: &Fixture, p: usize, command: Value) -> Value {
    const PREFIX: &str = "cito-ui: menu ";
    // The reader appends whole lines. Only inspect replies after this request,
    // not the accumulated snapshots from every preceding UI interaction.
    let start = f.with_output(p, true, str::len);
    f.send(p, command.clone());
    let mut snapshot = None;
    wait(|| {
        assert!(
            !f.exited(p),
            "UI exited while handling {command}: {}",
            f.with_output(p, true, |text| text
                .lines()
                .rev()
                .find(|line| !line.starts_with(PREFIX))
                .unwrap_or("")
                .to_owned())
        );
        snapshot = f.with_output(p, true, |text| {
            text[start..]
                .lines()
                .rev()
                .find_map(|line| line.strip_prefix(PREFIX))
                .map(str::to_owned)
        });
        snapshot.is_some()
    });
    serde_json::from_str(&snapshot.unwrap()).unwrap()
}
#[track_caller]
fn assert_snapshot_clean(snapshot: &Value) {
    assert_eq!(
        snapshot["truncated_labels"],
        json!([]),
        "{:?}",
        ["items", "directory_items", "settings_items"]
            .into_iter()
            .flat_map(|key| nodes(&snapshot[key]))
            .filter(|n| snapshot["truncated_labels"]
                .as_array()
                .is_some_and(|ids| ids.contains(&n["id"])))
            .collect::<Vec<_>>()
    );
    assert_eq!(snapshot["overlapping_siblings"], json!([]));
    assert_eq!(snapshot["clipped_views"], json!([]));
    for key in [
        "tight_padding",
        "non_anchored_action_bars",
        "low_contrast_labels",
        "jargon_leaks",
        "address_mismatches",
        "semantic_violations",
    ] {
        assert_eq!(snapshot[key], json!([]), "{key}");
    }
}
#[track_caller]
fn inspect_as(f: &Fixture, p: usize, appearance: Option<&str>) -> Value {
    let snapshot = inspect_unchecked(f, p, appearance);
    assert_snapshot_clean(&snapshot);
    snapshot
}
#[track_caller]
fn is_green(node: &Value, plane: &str) -> bool {
    let rgba = node[plane]
        .as_array()
        .unwrap_or_else(|| panic!("missing {plane}: {node}"));
    let [r, g, b, a] = [0, 1, 2, 3].map(|i| rgba[i].as_f64().unwrap());
    a > 0.5 && g > r + 0.1 && g > b + 0.1
}

fn nodes(tree: &Value) -> Vec<Value> {
    let mut result = Vec::new();
    if let Some(rows) = tree.as_array() {
        for node in rows {
            result.push(node.clone());
            result.extend(nodes(&node["children"]));
        }
    }
    result
}
trait SnapshotViews {
    fn menu(&self, id: &str) -> Value;
    fn settings(&self, id: &str) -> Value;
    fn directory(&self, id: &str) -> Value;
    fn option(&self, id: &str) -> Value;
}
impl SnapshotViews for Value {
    fn menu(&self, id: &str) -> Value {
        node(self, "items", id)
    }
    fn settings(&self, id: &str) -> Value {
        node(self, "settings_items", id)
    }
    fn directory(&self, id: &str) -> Value {
        node(self, "directory_items", id)
    }
    fn option(&self, id: &str) -> Value {
        self["options"]
            .as_array()
            .and_then(|items| items.iter().find(|item| item["id"] == id))
            .cloned()
            .unwrap_or_default()
    }
}
fn node(snapshot: &Value, surface: &str, id: &str) -> Value {
    fn find<'a>(children: &'a Value, id: &str) -> Option<&'a Value> {
        children.as_array()?.iter().find_map(|child| {
            if child["id"] == id {
                Some(child)
            } else {
                find(&child["children"], id)
            }
        })
    }
    find(&snapshot[surface], id).cloned().unwrap_or_default()
}
fn control(f: &Fixture, p: usize, id: &str) {
    prepare_offscreen(f, p);
    f.send(p, json!({"op":"test_control","id":id}));
}
fn pick(f: &Fixture, p: usize, id: &str, choice: &str) {
    prepare_offscreen(f, p);
    f.send(p, json!({"op":"test_pick","id":id,"choice":choice}));
}
#[track_caller]
fn assert_segment_press(f: &Fixture, p: usize, id: &str, edge: &str, commit: bool) {
    let samples = || {
        f.output(p, true)
            .lines()
            .filter_map(|line| {
                line.strip_prefix("cito-ui: segment-press ")
                    .map(str::to_owned)
            })
            .collect::<Vec<_>>()
    };
    let before = samples().len();
    f.send(
        p,
        json!({"op":"test_control","id":id,"segment_press":edge,"commit":commit}),
    );
    inspect(f, p);
    let after = samples();
    assert_eq!(
        after.len(),
        before + 1,
        "no press sample for {id} at {edge}"
    );
    assert_eq!(after[before], "true", "{id} at {edge}");
}

#[track_caller]
fn assert_idle_directory_composer(snapshot: &Value) {
    assert_eq!(snapshot["composer_open"], true);
    assert_eq!(snapshot["composer_target"], "");
    assert_eq!(snapshot["composer_reply_signal_id"], "");
    assert_eq!(snapshot.directory("composer_input")["text"], "");
    assert_eq!(snapshot.directory("composer_cancel")["hidden"], true);
    assert_eq!(snapshot.directory("composer_send")["enabled"], false);
}

fn listening_header(snapshot: &Value) -> Value {
    snapshot.menu("listening_sessions_header")["children"][0]["text"].clone()
}
fn confirm_channel_action(f: &Fixture, p: usize, op: &str) {
    inspect(f, p);
    let action = f.frames_for(p, op).next_back().unwrap();
    f.send(p, json!({"op":"settings","ok":true,"committed":true,"hub":action["hub"],"channel_id":action["channel_id"],"source_op":op,"request_id":action["request_id"]}));
}
/// Synthetic directory frames echo the real UI request, just as the daemon does.
fn send_fixture(f: &Fixture, p: usize, mut frame: Value) {
    if frame["op"] == "directory" && frame["request_id"].is_null() {
        inspect_mounted(f, p);
        if let Some(request) = f
            .frames(p)
            .iter()
            .rev()
            .find(|a| matches!(a["op"].as_str(), Some("query_directory" | "open_directory")))
        {
            for key in ["request_id", "query", "scope", "harness", "harness_mode"] {
                frame[key] = request[key].clone();
            }
            if frame["activity"].is_array() && request["mode"] == "activity" {
                for (coordinate, request_key) in [
                    ("activity_hub", "hub"),
                    ("activity_filter", "filter"),
                    ("activity_query", "query"),
                ] {
                    if frame.get(coordinate).is_none() {
                        frame[coordinate] = request[request_key].clone();
                    }
                }
            }
        }
    }
    send_ui_fixture(f, p, frame);
}

/// Route synthetic daemon inputs through the production companion presentation.
/// Relay and closed-loop tests already receive projected producer frames.
fn send_ui_fixture(f: &Fixture, p: usize, mut frame: Value) {
    complete_fixture_fleet(&mut frame);
    cito_native::daemon::project_companion_frame(&mut frame, &f.home);
    f.send(p, frame);
}

fn complete_fixture_fleet(frame: &mut Value) {
    if frame["op"] != "state" || !frame["fleet"].is_null() {
        return;
    }
    let remote = frame
        .as_object_mut()
        .and_then(|fields| fields.remove("remote_fleet_fixture"));
    let Some(listeners) = frame["listeners"].as_array() else {
        return;
    };
    let fleet: Vec<_> = listeners
        .iter()
        .map(|row| (row, true))
        .chain(
            remote
                .as_ref()
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|row| (row, false)),
        )
        .filter(|(row, _)| row["harness"] != "human" && row["is_self_principal"] != false)
        .map(|(row, local)| {
            // Fill omitted source coordinates in the terse UI scenarios; the
            // daemon's device projector owns the resulting companion fields.
            let mut node = row.clone();
            let hub = row["hub"].as_str().unwrap_or("personal");
            node["hub"] = json!(hub);
            let id = row["scoped_id"].as_str().or(row["public_id"].as_str()).unwrap_or_default();
            let prefix = format!("{hub}:");
            node["scoped_id"] = json!(format!("{prefix}{}", id.strip_prefix(&prefix).unwrap_or(id)));
            node["is_self_principal"] = json!(true);
            for key in ["can_pin", "can_rename", "can_stop", "can_set_scope"] {
                if node.get(key).is_none() {
                    node[key] = json!(true);
                }
            }
            let host = if local { "this-mac" } else { row["host_id"].as_str().unwrap_or("remote") };
            let name = row["host_name"].as_str().unwrap_or(if local { "This Mac" } else { "Laptop" });
            let attachment = json!({"channel_id":format!("{host}:{}", row["harness"].as_str().unwrap_or_default()),"location":"device","host_id":host,"host_name":name,"display_name":name,"availability":row["availability"].as_str().unwrap_or("ACTIVE"),"is_local":local});
            cito_native::daemon::DaemonService::project_fleet_device(
                node, attachment, row["listen_mode"].as_str().unwrap_or("manual"), name, row["can_message"] != false, local,
            )
        })
        .collect();
    frame["fleet"] = json!(fleet);
}
fn peer(id: &str) -> Value {
    json!({"hub":"personal","listener_id":format!("c_{id}"),"display_address":format!("bob/fixture#{}", &cito_native::core::identity::hash(id)[..4]),"public_id":id,"scoped_id":format!("personal:{id}"),"user":"bob","host_id":"remote","host_name":"laptop","harness":"fixture","title":id,"about":"Schema work","repo":"acme/service","branch":"main","scope":"workspace","last_seen_at":"2030-01-01T00:00:00Z","is_self_principal":false,"channels":["laptop"]})
}
fn settings() -> Value {
    json!({"apps":[{"id":"pi","display_name":"Pi","tier":"stable","installed":true,"configured":true,"status":"configured","detail":"Connected","paths":["/tmp/settings.json"]},{"id":"codex","display_name":"Codex","tier":"stable","installed":true,"configured":false,"status":"not_configured","detail":"Click Set Up to connect","paths":[]},{"id":"cursor","display_name":"Cursor","tier":"experimental","installed":false,"configured":false,"status":"not_configured","detail":"Click Set Up to connect","paths":[]}],"channel_inventory_status":"current","channels":[{"id":"channel","display_name":"Human Channel","channel_authority":{"endpoint":"local://","epoch":1,"principal_id":"alice","auth_mode":"none"},"sf_symbol":"paperplane.fill","tint":"blue","enabled":true,"configured":false,"status":"hub_ready","detail":"Ready","hub_provided":false,"pairing_supported":true,"has_hub_service":true,"hub_ready":true,"can_configure_hub":true,"can_clear_hub":true,"can_edit_personal":true,"can_pair":true,"can_test":true,"can_unpair":true,"error_origin":null,"fields":[{"key":"secret","scope":"hub","label":"Secret","type":"secret","required":true,"placeholder":"Token","value":"secret","configured":true},{"key":"account","scope":"user","label":"Account","type":"string","required":true,"placeholder":"Account","value":"","configured":false}]}],"hubs":[{"name":"personal","url":"local://","auth_mode":"none","is_builtin":true,"supports_workspace_scope":false,"can_login":false,"enabled":true,"is_default":true,"status":"connected","user":"alice","error":null},{"name":"work","url":"http://127.0.0.1:4291","auth_mode":"none","is_builtin":false,"supports_workspace_scope":false,"human_can_set_scope":false,"can_login":false,"enabled":true,"is_default":false,"status":"connected","user":"alice","error":null}],"host_hub":{"enabled":false,"running":false,"port":4291,"endpoint_url":"http://127.0.0.1:4291","token":"","invite_command":"","error":null},"launch_at_login":false})
}

mod capabilities;
mod directory;
mod lazy_rendering;
mod menu;
mod oidc_settlement;
mod oracle_e2e;
mod render_stability;
mod settings_channels;
mod settings_hubs;
mod settlement;
