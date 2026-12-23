use super::*;
use super::{lazy_rendering::render_state, settings_channels::channel_menu};

pub(super) fn open_settings(f: &Fixture, p: usize, cfg: &Value, tab: &str) {
    let frame = state_with_settings(cfg.clone());
    send_ui_fixture(f, p, frame);
    control(f, p, "open_settings");
    control(f, p, &format!("settings_tab:{tab}"));
    inspect(f, p);
}

pub(super) fn input(f: &Fixture, p: usize, id: &str, value: &str) {
    f.send(p, json!({"op":"test_settings_input","id":id,"value":value}));
}

pub(super) fn input_field_editor(f: &Fixture, p: usize, id: &str, value: &str) {
    f.send(p, json!({"op":"test_focus_field","id":id}));
    f.send(
        p,
        json!({"op":"test_settings_input","id":id,"value":value,"via_editor":true}),
    );
}

pub(super) fn latest(f: &Fixture, p: usize, op: &str) -> Value {
    inspect(f, p);
    f.frames_for(p, op)
        .next_back()
        .unwrap_or_else(|| panic!("missing {op}; emitted {:?}", f.frames(p)))
}

pub(super) fn rejected_work_sign_in(f: &Fixture, p: usize) -> Value {
    let action = latest(f, p, "hub_action");
    assert_eq!(action["hub"], "work");
    assert_eq!(action["action"], "login");
    rejected_hub_action(f, &action)
}

pub(super) fn rejected_hub_action(f: &Fixture, action: &Value) -> Value {
    // The companion still has a projection of a Hub the daemon no longer
    // knows. Relay the daemon's actual failure receipt.
    f.recording_daemon();
    f.action_ok(json!({"op":"open_settings","hub":"local"}));
    wait(|| !ui_frames(f).is_empty());
    let (status, body) = f.action(action.clone());
    assert_eq!(status, 400, "{body}");
    let mut receipt = None;
    wait(|| {
        receipt = ui_frames(f).into_iter().find(|frame| {
            frame["op"] == "error"
                && frame["source_op"] == "hub_action"
                && frame["hub"] == action["hub"]
                && frame["request_id"] == action["request_id"]
        });
        receipt.is_some()
    });
    receipt.unwrap()
}

#[test]
fn inbox_confirmation_polarity_preserves_history_until_explicit_removal() {
    for (command, title, operation, destructive) in [
        (
            "Mark All Read",
            "Mark All Read?",
            "mark_activity_read",
            false,
        ),
        (
            "Clear History",
            "Clear History?",
            "clear_activity_history_protected",
            true,
        ),
        (
            "Remove…",
            "Remove unread message?",
            "clear_activity_history",
            true,
        ),
    ] {
        let f = Fixture::new(json!({}));
        let caller = f.provider("delivered_unconfirmed");
        let mut relay = RelayLoop::new(&f);
        f.tool(
            "cito_listen",
            json!({"title":"Review","about":"Review"}),
            caller.clone(),
        );
        f.tool(
            "cito_send",
            json!({"to":"@self","message":"Review needed"}),
            caller,
        );
        relay.until(|s| s.menu("open_activity")["accessibility_label"] == "Inbox, 1 unread");
        relay.control("open_activity");
        let ready = relay.until(|s| s.directory("activity_list_actions")["enabled"] == true);
        let list = ready.directory("activity_list_actions");
        assert_eq!(list["options"][1]["enabled"], true);
        assert_eq!(list["options"][1]["accessibility_help"], "");
        assert_eq!(ready.directory("activity_history_help")["hidden"], true);
        let selected = ready["directory_selected_id"].as_str().unwrap();
        let selected_message = operation == "clear_activity_history";
        let id = if selected_message {
            let row = &f.rows("SELECT hub,seq,signal_id FROM local_signals")[0];
            format!("reader_actions:{}", super::directory::received_key(row))
        } else {
            "activity_list_actions".to_owned()
        };
        assert_eq!(ready.directory(&id)["enabled"], true);
        let visible_rows = || f.rows("SELECT signal_id FROM local_signals WHERE activity_hidden=0");
        let history = visible_rows();
        assert_eq!(history.len(), 1);

        let ui = relay.ui;
        let key = |key| f.send(ui, json!({"op":"test_directory_key","key":key}));
        let accept = "confirmation_accept";
        let cancel = "confirmation_cancel";
        let (style, primary, secondary) = if destructive {
            ("warning", cancel, accept)
        } else {
            ("informational", accept, cancel)
        };
        let open = || {
            f.send(
                ui,
                json!({"op":"test_directory_menu_command","id":id,"title":command}),
            );
            let s = inspect_mounted(&f, ui);
            let sheet = s.directory("confirmation_sheet");
            assert_eq!(sheet["message_text"], title);
            assert_eq!(sheet["alert_style"], style);
            assert_eq!(sheet["buttons"], json!([primary, secondary]));
            assert_eq!(sheet["default_id"], primary);
            assert_eq!(s.directory(primary)["focused"], true);
            assert_eq!(s.directory(secondary)["focused"], false);
        };
        let assert_cancelled = || {
            assert!(inspect_mounted(&f, ui)
                .directory("confirmation_sheet")
                .is_null());
            assert_eq!(f.frames_for(ui, operation).count(), 0, "{title}");
            assert_eq!(visible_rows(), history);
        };

        open();
        for (backward, focused) in [(false, secondary), (true, primary), (true, secondary)] {
            f.send(
                ui,
                json!({"op":"test_tab","surface":"directory","backward":backward}),
            );
            assert_eq!(
                inspect_mounted(&f, ui).directory(focused)["focused"],
                true,
                "{title}: Tab (backward: {backward}) should focus {focused}"
            );
        }
        key("escape");
        assert_cancelled();

        open();
        key("return");
        if destructive {
            assert_cancelled();
            open();
            control(&f, ui, accept);
        }
        assert!(inspect_mounted(&f, ui)
            .directory("confirmation_sheet")
            .is_null());
        assert_eq!(f.frames_for(ui, operation).count(), 1, "{title}");
        if selected_message {
            assert_eq!(latest(&f, ui, operation)["signal_id"], selected);
        }
        relay.until(|s| s.menu("open_activity")["accessibility_label"] == "Inbox, 0 unread");
        assert_eq!(
            visible_rows(),
            if destructive { vec![] } else { history },
            "{title}"
        );
    }
}

#[test]
fn inbox_receipt_enables_resume_after_the_paused_projection_arrives_first() {
    let f = Fixture::new(json!({}));
    let mut cycle = RelayLoop::new(&f);
    cycle.until(|s| s.menu("header_subtitle")["text"] == "Personal inbox active");
    cycle.control("open_settings");
    cycle.control("settings_tab:channels");
    cycle.until(|s| s.settings("toggle_inbox")["enabled"] == true);
    cycle.control("toggle_inbox");
    let pause = latest(&f, cycle.ui, "human_inbox_update");
    f.action_ok(pause.clone());
    let receipt = recorded_frame(&f, "state", &pause["request_id"]);
    assert_eq!(receipt["receipt_authority"], pause["expected_authority"]);
    assert!(receipt["receipt_authority"]["instance"].is_string());
    // Project exactly the committed rows first: settlement alone must refresh Resume.
    let mut passive = receipt.clone();
    for key in [
        "request_id",
        "source_op",
        "operation",
        "target",
        "receipt_authority",
        "ok",
        "committed",
    ] {
        passive.as_object_mut().unwrap().remove(key);
    }
    f.send(cycle.ui, passive);
    assert_eq!(inspect(&f, cycle.ui).menu("resume_inbox")["enabled"], false);
    let mut wrong = receipt.clone();
    wrong["receipt_authority"]["instance"] = json!("different-slot");
    f.send(cycle.ui, wrong);
    assert_eq!(
        inspect(&f, cycle.ui)["pending_controls"],
        json!([pause["request_id"]])
    );
    f.send(cycle.ui, receipt);
    let settled = inspect(&f, cycle.ui);
    assert_eq!(settled["pending_controls"], json!([]));
    assert_eq!(settled.menu("resume_inbox")["enabled"], true);
}

#[test]
fn cached_settings_shows_subscription_errors_only_on_the_active_surface() {
    for tab in ["apps", "hubs", "channels"] {
        let (f, p) = ui_fixture();
        open_settings(&f, p, &settings(), tab);
        let request = latest(&f, p, "open_settings");
        let message = "Could not refresh the selected Hub.";
        let mut failure = json!({"op":"error","source_op":"open_settings","hub":request["hub"],"request_id":"unrelated","error":message});
        f.send(p, failure.clone());
        let unrelated = inspect_mounted(&f, p);
        assert!(unrelated.settings("settings_error_label").is_null());
        assert!(unrelated.settings("channel_inventory_error").is_null());
        failure["request_id"] = request["request_id"].clone();
        f.send(p, failure);
        let failed = inspect_mounted(&f, p);
        let inline = tab == "channels";
        assert_eq!(failed["settings_tab"], tab);
        for (id, visible) in [
            ("settings_error_label", !inline),
            ("channel_inventory_error", inline),
        ] {
            let label = failed.settings(id);
            if visible {
                assert_eq!(label["text"], message, "{tab}");
                assert_eq!(label["hidden"], false);
            } else {
                assert!(label.is_null() || label["hidden"] == true);
            }
        }
    }
}

#[test]
fn channel_subscription_timeout_waits_for_explicit_recovery() {
    let mut f = Fixture::new(json!({}));
    f.env
        .insert("CITO_UI_RECEIPT_TIMEOUT".into(), "0.15".into());
    let p = start(&f);
    let mut cfg = settings();
    cfg["channels"] = json!([]);
    cfg["channel_inventory_status"] = json!("unfetched");
    open_settings(&f, p, &cfg, "channels");
    let initial = latest(&f, p, "open_settings");
    wait(|| inspect_mounted(&f, p).settings("channel_inventory_error")["text"].is_string());
    send_ui_fixture(&f, p, state_with_settings(cfg));
    assert_eq!(
        inspect_mounted(&f, p).settings("channel_inventory_error")["text"],
        "No confirmation was received. Refresh before retrying."
    );
    assert_eq!(f.frames_for(p, "open_settings").count(), 1);
    assert!(inspect_mounted(&f, p)
        .settings("settings_error_label")
        .is_null());
    f.send(p, json!({"op":"test_settings_key","key":"command-2"}));
    wait(|| f.frames_for(p, "open_settings").count() == 2);
    assert_ne!(
        latest(&f, p, "open_settings")["request_id"],
        initial["request_id"]
    );
}

#[test]
fn inventory_failure_ownership_survives_subscription_failure_until_an_independent_read() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    open_settings(&f, p, &cfg, "channels");
    input(&f, p, "channel_field:channel:account", "alice");
    control(&f, p, "test_channel:channel");
    let test = latest(&f, p, "channel_test");
    let warning = "Inventory refresh failed.";
    f.send(p, json!({"op":"channel_test_result","hub":"personal","channel_id":"channel",
        "request_id":test["request_id"],"ok":true,"detail":"Test sent","maintenance_warning":warning}));
    cfg["channel_inventory_status"] = json!("error");
    cfg["channel_inventory_error"] = json!(warning);
    cfg["channel_inventory_test_request_id"] = test["request_id"].clone();
    f.send(p, json!({"op":"settings","hub":"personal","settings":cfg}));
    let owned = inspect(&f, p);
    let detail = "settings_channel_detail:channel";
    assert_eq!(owned.settings(detail)["diagnostic_tone"], "advisory");
    assert!(owned.settings("channel_inventory_error").is_null());

    // Identical text on the next autonomous read is no longer the test's warning.
    cfg.as_object_mut()
        .unwrap()
        .remove("channel_inventory_test_request_id");
    send_ui_fixture(&f, p, state_with_settings(cfg));
    let independent = inspect(&f, p);
    assert_eq!(
        independent.settings(detail)["text"],
        owned.settings(detail)["text"]
    );
    assert_eq!(
        independent.settings("channel_inventory_error")["text"],
        warning
    );
}

#[test]
fn nested_companion_reopens_the_outer_app_without_daemon_stdio() {
    let mut f = Fixture::new(json!({}));
    let contents = f.dir.join("Installed Apps/Cito.app/Contents");
    let helper = contents.join("Helpers/Cito.app/Contents/MacOS/cito-ui");
    fs::create_dir_all(helper.parent().unwrap()).unwrap();
    fs::copy(test_ui_binary(), &helper).unwrap();
    script(
        &contents.join("MacOS/Cito"),
        "#!/bin/sh\nprintf '%s\\n' \"$$\" \"$@\"\n",
    );
    f.env.remove("CITO_UI_HEADLESS");
    let p = f.spawn(helper.to_str().unwrap(), &[], &[]);
    f.eof(p);
    wait(|| f.exited(p));
    f.stop(p);
    assert_eq!(
        f.output(p, false),
        format!("{}\nsetup\n--open-app\n", f.pid(p))
    );
}

/// Exercise the pre-view Companion API directly. Link the production Swift files;
/// only the app entry point is replaced, so no Carbon registration or visible UI is needed.
#[test]
fn companion_update_shortcut_and_listen_settlement() {
    let mut f = Fixture::new(
        json!({"default_hub":"local", "launch_at_login":true, "hubs":{"local":{"url":"local://","auto_listen":false}}}),
    );
    f.env
        .insert("CFFIXED_USER_HOME".into(), f.home.display().to_string());
    let main = f.dir.join("main.swift");
    fs::write(&main, r#"import AppKit
let app = NSApplication.shared
let usesPrivatePasteboard = true
let appPasteboard = NSPasteboard.withUniqueName()
defer { appPasteboard.releaseGlobally() }
let c = Companion()
func receive() { c.receive(Data(readLine()!.utf8)) }
let defaults = UserDefaults.standard, key = "CitoDirectoryHotKey"
let custom = try GlobalHotKey.Binding(keyCode: 1, modifiers: 4096)
let legacy = try JSONEncoder().encode(custom)
defaults.set(legacy, forKey: key)
receive() // daemon startup, with default shortcut and ownership
precondition(c.updateState?.install_ownership == .unmanaged && c.updateState?.state == .unmanaged)
precondition(c.globalHotKeyPreference == .default && c.activeGlobalHotKeyBinding == custom)
receive() // repeat projection while migration is in flight
precondition(defaults.data(forKey: key) == legacy)
receive() // correlated set_global_shortcut receipt
precondition(c.globalHotKeyPreference == .custom(custom) && defaults.data(forKey: key) == nil)
precondition(c.activeGlobalHotKeyBinding == custom && c.globalHotKeyRegistrationConflict == nil)
c.prepareOffscreenViews()
func entrance(_ id: String, help: String) -> MenuControl {
    let control: MenuControl = c.findView(in: c.menuPopover.rows, id: id)!
    precondition(control.toolTip == help && control.accessibilityHelp() == help)
    return control
}
_ = entrance("open_activity", help: "Inbox (⌘2 in the Cito menu)")
let quickSearch = entrance("open_directory", help: "Quick Search (⌘K in Cito · \(custom.title) anywhere)")
_ = entrance("open_settings", help: "Settings (⌘, in Cito)")
c.testUnavailableGlobalHotKey = .standard
c.setGlobalHotKeyDefault()
precondition(c.activeGlobalHotKeyBinding == custom && c.globalHotKeyPreference == .custom(custom) && c.globalHotKeyRegistrationConflict != nil)
c.openSettingsPanel(activate: false)
let appsTab: NSScrollView = c.findView(in: c.settingsPanel!.contentView!, id: SettingsTab.apps.scrollId)!
let mountedApps = appsTab.documentView!
c.checkForUpdates()
receive()
precondition(c.updateState?.progress == .idle)
c.installUpdate(version: "1.0.0", confirmMajor: true, from: .settings)
receive()
precondition(c.updateState?.progress == .failed && c.updateState?.error != nil)
precondition(mountedApps === appsTab.documentView && appsTab.window === c.settingsPanel)
c.settingsVisible = false
var reg = ShortcutRegistration()
reg.apply(.default) { _ in true }
precondition(reg.activeBinding == .standard)
reg.apply(.custom(custom)) { _ in false }
precondition(reg.activeBinding == .standard && reg.preference == .default && reg.conflict == "\(custom.title) is unavailable. Choose another shortcut.")
reg.apply(.disabled) { binding in precondition(binding == nil); return true }
precondition(reg.conflict == nil && reg.preference == .disabled)
var binds: [GlobalHotKey.Binding?] = []
reg.apply(.custom(custom)) { binds.append($0); return true }
precondition(reg.activeBinding == custom && reg.conflict == nil)
reg.purge { binds.append($0); return true }
precondition(reg.activeBinding == nil && reg.preference == .default)
reg.apply(.default) { binds.append($0); return true }
precondition(reg.activeBinding == nil && binds == [custom, nil])
for path in ["/Applications/Cito.app", NSHomeDirectory() + "/Applications/Cito.app"] {
    let detail = "Cito is installed at \(path). Open it there to finish setup."
    let text = relocationResultText(installed: true, detail: detail)
    precondition(text.title == "Cito installed" && text.detail == detail)
}
let denied = "Drag Cito to Applications in Finder to authenticate. Permission denied"
precondition(relocationResultText(installed: false, detail: denied).detail == denied)
let failed = "Read-only file system"
precondition(relocationResultText(installed: false, detail: failed).detail == failed)
let w = KeyWindow(contentRect: .zero, styleMask: [.titled], backing: .buffered, defer: true)
c.settingsPanel = w
let editor = NSTextView(frame: .zero)
w.contentView = editor
precondition(w.makeFirstResponder(editor))
let esc = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: w.windowNumber, context: nil, characters: "\u{1b}", charactersIgnoringModifiers: "\u{1b}", isARepeat: false, keyCode: 53)!
c.recordingGlobalHotKey = true
editor.setMarkedText("a", selectedRange: NSRange(location:1,length:0), replacementRange: NSRange(location:NSNotFound,length:0))
precondition(!c.recordGlobalHotKey(esc, in: w) && c.recordingGlobalHotKey)
for key in ["escape", "return", "command-w", "command-comma", "command-k", "command-1", "command-2", "command-3"] {
    precondition(!c.allowPanelKey(key, in: w))
    precondition(w.firstResponder === editor && editor.hasMarkedText())
}
editor.unmarkText()
precondition(c.allowPanelKey("command-2", in: w))
precondition(c.recordGlobalHotKey(esc, in: w) && !c.recordingGlobalHotKey && c.globalHotKeyPreference == .custom(custom))
c.settingsPanel = nil
c.ensureDirectoryPanel()
c.directoryVisible = true
c.queryDirectory()
receive() // real Directory query result
let row = c.localCandidates.first { $0.harness == "fixture" }!
precondition(row.ready_to_listen && row.session_id == "session-1" && !row.harness_label.isEmpty)
let index = c.directoryRows.firstIndex(of: .candidate(row))!
c.directoryTableView!.selectRowIndexes(IndexSet(integer: index), byExtendingSelection: false)
c.listenToCandidate(row, compose: true)
receive() // wrong request id
precondition(c.composerTarget.isEmpty)
c.hostNameEditor.draft = "edited"
receive() // the Settings draft does not own the Directory composer
precondition(!c.composerTarget.isEmpty && c.composerState.draft?.displayTarget.isEmpty == false && c.pendingComposer == nil)
precondition(c.hostNameEditor.draft == "edited")
c.hostNameEditor.draft = nil
c.closeComposer()
c.listenToCandidate(row, compose: true)
precondition(c.openComposer(target: "local:other", hub: "local"))
c.composerInputField!.stringValue = "Preserved edit"
receive() // the existing composer draft, unlike Settings, owns this editor
precondition(c.composerTarget == "local:other" && c.composerDraftText == "Preserved edit")
c.closeComposer()
c.listenToCandidate(row, compose: true)
c.endDirectoryVisit()
receive() // old visit
precondition(c.composerTarget.isEmpty)
let peerData = Data(readLine()!.utf8)
let peer = try JSONDecoder().decode(RemotePeer.self, from: peerData)
let legacyPeer = try JSONDecoder().decode(RemotePeer.self, from: Data(readLine()!.utf8))
precondition(peer.session_id == row.session_id && legacyPeer.session_id == nil)
precondition(peer.listen_mode != nil && peer.scope != nil)
var oldWire = try JSONSerialization.jsonObject(with: peerData) as! [String: Any]
oldWire["can_pin"] = "unknown"
oldWire["listen_mode"] = ["unexpected"]
let tolerantlyDecodedPeer = try JSONDecoder().decode(RemotePeer.self, from: JSONSerialization.data(withJSONObject: oldWire))
precondition(tolerantlyDecodedPeer.can_pin == nil && tolerantlyDecodedPeer.listen_mode == nil && tolerantlyDecodedPeer.scoped_id == peer.scoped_id)
// Exercise the legacy Menu sender, which used to include a derived title.
c.emit(["op":"listen_session", "harness":row.harness,"session_id":row.session_id,"title":row.title])
c.testUnavailableGlobalHotKey = nil
c.setGlobalHotKeyBinding(custom)
receive()
precondition(c.activeGlobalHotKeyBinding == custom)
c.openMenuInbox()
receive() // real Activity query result, with both bulk commands available
let listActions = c.directoryFacetControls["activity_list_actions"]!
let tracked = listActions.menu!.items.first { $0.title == "Mark All Read" }!
precondition(tracked.isEnabled)
c.updateDirectoryQuery("No matching messages")
// AppKit can dispatch the item from the menu that was already tracking.
precondition(NSApp.sendAction(tracked.action!, to: tracked.target, from: tracked))
precondition(c.confirmationSheet == nil)
precondition(c.directoryActionNotice?.message == "The activity scope changed. Review it and confirm again.")
defaults.set(legacy, forKey: key)
c.recordingGlobalHotKey = true
c.emit(["op":"setup_disconnect_all","purge_data":true])
receive()
precondition(defaults.data(forKey:key) == nil && c.globalHotKeyPreference == .default)
precondition(c.activeGlobalHotKeyBinding == nil && c.globalHotKeyError == nil && !c.recordingGlobalHotKey)
precondition(entrance("open_directory", help: "Quick Search (⌘K in Cito · Global shortcut off)") === quickSearch)
precondition([c.visibleMenuBanner, c.visibleSettingsBanner].contains { $0?.message.contains("local data purge failed") == true })
print(String(decoding: try JSONSerialization.data(withJSONObject: ["op":"observed_reset", "has_legacy_key":defaults.object(forKey:key) != nil]), as: UTF8.self))
"#).unwrap();
    let probe = f.dir.join("shortcut-listen-probe");
    let mut build = f.command_builder(
        "/usr/bin/swiftc",
        &[
            "-whole-module-optimization",
            "-num-threads",
            "4",
            "-DCITO_HEADLESS_ORACLE",
            "-warnings-as-errors",
            "-target",
            "arm64-apple-macos13.0",
        ],
    );
    for path in fs::read_dir(root().join("src/macos"))
        .unwrap()
        .map(|p| p.unwrap().path())
    {
        if path.extension().is_some_and(|ext| ext == "swift")
            && path.file_name().unwrap() != "main.swift"
        {
            build.arg(path);
        }
    }
    let built = build.arg(main).arg("-o").arg(&probe).output().unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    f.provider("delivered");
    f.recording_daemon();
    f.action_ok(json!({"op":"refresh_available"}));
    let p = f.spawn(probe.to_str().unwrap(), &[], &[]);
    let action = |op: &str, n: usize| {
        wait(|| {
            assert!(!f.exited(p), "{}", f.output(p, true));
            f.frames_for(p, op).count() >= n
        });
        f.frames_for(p, op).nth(n - 1).unwrap()
    };
    let receipt = |a: &Value| {
        f.action_ok(a.clone());
        let find = || {
            ui_frames(&f).into_iter().find(|v| {
                v["request_id"] == a["request_id"]
                    && v["source_op"] == a["op"]
                    && v["ok"].is_boolean()
            })
        };
        wait(|| find().is_some());
        find().unwrap()
    };
    wait(|| f.snapshot()["update"]["state"] == "unmanaged");
    let snapshot = f.snapshot();
    f.send(p, snapshot.clone());
    f.send(p, snapshot);
    let migrate = action("set_global_shortcut", 1);
    assert_eq!(
        migrate["global_shortcut"],
        json!({"key_code":1,"modifiers":4096})
    );
    f.send(p, receipt(&migrate));
    f.send(p, receipt(&action("check_for_updates", 1)));
    let install = action("install_update", 1);
    assert_eq!(install["confirm_major"], true);
    f.send(p, receipt(&install));
    let query = action("query_directory", 1);
    let directory = f.action_ok(query);
    assert!(
        directory["local_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["harness"] == "fixture"),
        "{directory}"
    );
    f.send(p, directory);
    for i in 1..=3 {
        let a = action("listen_session", i);
        assert!(a.get("title").is_none());
        let settled = receipt(&a);
        if i == 1 {
            let mut stale = settled.clone();
            stale["request_id"] = json!("stale");
            f.send(p, stale);
        }
        f.send(p, settled);
    }
    let directory = f.action_ok(json!({"op":"query_directory","hub":"local"}));
    let mut peer = directory["peers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["harness"] == "fixture" && p["session_id"] == "session-1")
        .unwrap()
        .clone();
    f.send(p, peer.clone());
    peer.as_object_mut().unwrap().remove("session_id");
    f.send(p, peer);
    assert!(action("listen_session", 4).get("title").is_none());
    f.send(p, receipt(&action("set_global_shortcut", 2)));
    let sender = f.provider("delivered_unconfirmed");
    f.tool(
        "cito_send",
        json!({"to":"@self","message":"Review"}),
        sender,
    );
    wait(|| f.snapshot()["unread_count"] == 1);
    f.send(p, f.action_ok(action("open_directory", 1)));
    let matching_queries = || {
        f.frames_for(p, "query_directory")
            .filter(|frame| frame["mode"] == "activity" && frame["query"] == "No matching messages")
            .collect::<Vec<_>>()
    };
    wait(|| {
        assert!(!f.exited(p), "{}", f.output(p, true));
        matching_queries().len() >= 2
    });
    let queries = matching_queries();
    assert_eq!(queries.len(), 2);
    assert_ne!(queries[0]["request_id"], queries[1]["request_id"]);
    assert_eq!(f.frames_for(p, "mark_activity_read").count(), 0);
    let before = read_json(&f.config);
    assert!(before["global_shortcut"].is_object());
    assert_eq!(before["launch_at_login"], true);
    let purge = action("setup_disconnect_all", 1);
    let work = f.state.join("update-work");
    fs::create_dir_all(&work).unwrap();
    fs::write(work.join("retained"), "unknown file").unwrap();
    let (status, body) = f.daemon_client().http("/control", &purge);
    assert_eq!(status, 400, "{body}");
    assert!(body.to_string().contains("RESET_INCOMPLETE"));
    let config = read_json(&f.config);
    assert!(config.get("global_shortcut").is_none() && config.get("launch_at_login").is_none());
    let frame = || {
        ui_frames(&f)
            .into_iter()
            .find(|v| v["op"] == "error" && v["request_id"] == purge["request_id"])
    };
    wait(|| frame().is_some());
    let frame = frame().unwrap();
    assert_eq!(frame["committed"], true);
    assert!(
        frame["error"]
            .as_str()
            .unwrap()
            .contains("local data purge failed"),
        "{frame}"
    );
    f.send(p, frame);
    wait(|| f.exited(p));
    f.stop(p);
    assert_eq!(
        f.frames_for(p, "observed_reset")
            .next()
            .map(|v| v["has_legacy_key"].clone()),
        Some(json!(false)),
        "{}",
        f.output(p, true)
    );
    assert_eq!(f.frames_for(p, "set_global_shortcut").count(), 2);
    assert_eq!(f.frames_for(p, "send_signal").count(), 0);
}

#[test]
fn update_recovery_retries_the_failed_operation_and_delivery_mode_requires_restart_approval() {
    let (f, p) = ui_fixture();
    f.daemon(&[]);
    let mut cfg = settings();
    cfg["channels"][0]["supports_outbound_only"] = json!(true);
    cfg["apps"][0]["status"] = json!("repair_needed");
    open_settings(&f, p, &cfg, "apps");
    let mut update = super::capabilities::update_fixture(
        &f.snapshot()["update"],
        "standalone_managed",
        "available",
        Some("0.99.0"),
    );
    let push = |update: &Value| {
        let mut frame = state();
        frame["update"] = update.clone();
        send_ui_fixture(&f, p, frame);
    };
    push(&update);
    control(&f, p, "open_updates");
    for (op, title) in [
        ("check_for_updates", "Check Again"),
        ("install_update", "Retry Install"),
    ] {
        control(&f, p, op);
        let attempt = latest(&f, p, op);
        let mut failed = update.clone();
        failed["progress"] = json!("failed");
        failed["error"] = json!("Update operation failed");
        f.send(p, json!({"op":"error","source_op":op,"request_id":attempt["request_id"],"ok":false,"error":failed["error"],"update":failed}));
        assert_eq!(inspect(&f, p).settings("retry_update")["text"], title);
        control(&f, p, "retry_update");
        let retry = latest(&f, p, op);
        assert_ne!(retry["request_id"], attempt["request_id"]);
        if op == "install_update" {
            assert_eq!(retry["version"], attempt["version"]);
        }
        f.send(p, json!({"op":"state","source_op":op,"request_id":retry["request_id"],"ok":true,"committed":true,"update":update}));
    }
    control(&f, p, "close_updates");
    control(&f, p, "settings_tab:channels");
    control(&f, p, "edit_hub_service:channel");
    pick(&f, p, "channel_delivery_mode:channel", "outbound_only");
    assert_eq!(
        inspect(&f, p).settings("channel_delivery_mode:channel")["selected_id"],
        "outbound_only"
    );
    control(&f, p, "settings_tab:apps");
    update["progress"] = json!("staged");
    update["restart_request"] = json!("approval");
    push(&update);
    let staged = inspect(&f, p);
    assert_eq!(
        f.frames_for(p, "confirm_staged_restart")
            .collect::<Vec<_>>(),
        Vec::<Value>::new(),
        "A delivery-mode draft must not be discarded by automatic restart approval"
    );
    assert!(staged.settings("update_confirmation").is_object());
    control(&f, p, "close_updates");
    assert_eq!(
        inspect(&f, p).settings("open_updates")["text"],
        "Updates… · Approval Needed"
    );
    control(&f, p, "open_updates");
    control(&f, p, "confirm_update");
    assert_eq!(latest(&f, p, "confirm_staged_restart")["confirm"], true);
    control(&f, p, "close_updates");
    let fenced = inspect(&f, p);
    assert_eq!(fenced.settings("open_updates")["text"], "Updates…");
    for id in [
        "setup_app:pi",
        "remove_app:pi",
        "open_uninstall_confirm",
        "record_global_shortcut",
        "clear_global_shortcut",
        "reset_global_shortcut",
    ] {
        assert_eq!(fenced.settings(id)["enabled"], false, "{id}");
        control(&f, p, id);
    }
    for op in [
        "setup_apply",
        "setup_remove_app",
        "setup_disconnect_all",
        "set_global_shortcut",
    ] {
        assert_eq!(f.frames_for(p, op).count(), 0, "{op}");
    }
}

#[test]
fn directory_return_copies_and_stays_in_an_ordinary_workspace() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    f.send(p, json!({"op":"test_open_panel","surface":"directory"}));
    let open = latest(&f, p, "open_directory");
    let mut selected = peer("selected");
    selected["copy_address"] = json!("personal:alice/fixture#selected");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","request_id":open["request_id"],"query":"","scope":"all","harness":"all","peers":[selected]}),
    );
    f.send(p, json!({"op":"test_focus_field","id":"directory_search"}));
    let press_return = |modifiers: &[&str], repeat| {
        f.send(p, json!({"op":"test_key_event","character":"\r","key_code":36,"surface":"directory","modifiers":modifiers,"repeat":repeat}));
        inspect(&f, p)
    };
    for (modifiers, repeat) in [
        (&["option"][..], false),
        (&["control"][..], false),
        (&[][..], true),
    ] {
        assert_ne!(
            press_return(modifiers, repeat)["clipboard"],
            selected["copy_address"]
        );
        assert_eq!(f.frames_for(p, "record_directory_reference").count(), 0);
    }
    for width in [480, 600, 720, 760] {
        f.send(
            p,
            json!({"op":"test_resize_panel","width":width,"height":440}),
        );
        f.send(p, json!({"op":"test_clipboard","text":"previous"}));
        let copied = press_return(&[], false);
        assert_eq!(copied["directory_open"], true, "{width}");
        assert_eq!(copied["clipboard"], selected["copy_address"], "{width}");
        assert_eq!(copied.directory("directory_scroll")["hidden"], false);
        assert_eq!(
            copied.directory("directory_inspector")["hidden"],
            width < 600
        );
        assert_eq!(copied.directory("directory_inspect")["text"], "Inspect…");
        assert!(copied.directory("directory_selection_actions").is_null());
        assert_eq!(
            latest(&f, p, "record_directory_reference")["scoped_id"],
            selected["scoped_id"]
        );
    }
    assert_eq!(f.frames_for(p, "record_directory_reference").count(), 4);
    assert_eq!(f.frames_for(p, "send_signal").count(), 0);
}

#[test]
fn quick_select_copies_and_records_only_the_settled_directory_slice() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    f.send(p, json!({"op":"test_open_quick_select"}));
    let open = latest(&f, p, "open_directory");
    let return_pid = render_state(&f, p)["quick_select_return_pid"].clone();
    send_fixture(&f, p, json!({"op":"directory","peers":[peer("old")]}));
    f.send(p, json!({"op":"test_directory_query","query":"new"}));
    let query = latest(&f, p, "query_directory");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","request_id":open["request_id"],"query":"","scope":"all","harness":"all","peers":[peer("old")]}),
    );
    f.send(p, json!({"op":"test_focus_field","id":"directory_search"}));
    let press_return = || {
        f.send(
            p,
            json!({"op":"test_key_event","character":"\r","key_code":36,"surface":"directory"}),
        )
    };
    press_return();
    assert_eq!(inspect(&f, p)["directory_open"], true);
    assert_eq!(render_state(&f, p)["quick_select_return_pid"], return_pid);
    assert!(f
        .frames_for(p, "record_directory_reference")
        .next()
        .is_none());

    let selected = peer("new");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","request_id":query["request_id"],"query":"new","scope":"all","harness":"all","peers":[selected]}),
    );
    press_return();
    let settled = inspect(&f, p);
    assert_eq!(settled["directory_open"], false);
    assert_eq!(settled["clipboard"], selected["display_address"]);
    assert_eq!(render_state(&f, p)["quick_select_return_pid"], 0);
    let recorded = latest(&f, p, "record_directory_reference");
    assert_eq!(recorded["scoped_id"], selected["scoped_id"]);
    assert!(recorded["request_id"]
        .as_str()
        .is_some_and(|id| !id.is_empty()));
}

#[test]
fn activity_query_failure_and_stale_directory_failure_keep_their_ingress_modes() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    f.send(p, json!({"op":"test_open_panel","surface":"directory"}));
    let directory = latest(&f, p, "open_directory");
    assert_segment_press(&f, p, "dir_mode:activity", "center", false);
    control(&f, p, "dir_mode:activity");
    let activity = latest(&f, p, "query_directory");
    assert_eq!(activity["mode"], "activity");
    for (request, error, visible) in [
        (directory, "Old Directory failure", false),
        (activity.clone(), "Activity unavailable", true),
    ] {
        f.send(p, json!({"op":"error","source_op":request["op"],"request_id":request["request_id"],"error":error}));
        let snapshot = inspect(&f, p);
        let notice = snapshot.directory("directory_warning_label");
        assert_eq!(notice["hidden"], !visible);
        assert_eq!(
            snapshot.directory("directory_empty_state")["hidden"],
            visible
        );
        if visible {
            assert_eq!(notice["tooltip"], error);
        }
    }
    control(&f, p, "directory_query_retry");
    let retry = latest(&f, p, "query_directory");
    assert_ne!(retry["request_id"], activity["request_id"]);
    for field in [
        "mode",
        "hub",
        "query",
        "scope",
        "harness",
        "activity_filter",
    ] {
        assert_eq!(retry[field], activity[field], "retry changed {field}");
    }
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":[],"activity_filter":"me","activity_total":0}),
    );
    assert_eq!(
        inspect(&f, p).directory("directory_warning_label")["hidden"],
        true
    );
    control(&f, p, "dir_mode:directory");
    assert_eq!(
        inspect(&f, p).directory("directory_warning_label")["hidden"],
        true
    );
}

#[test]
fn all_hubs_directory_drops_replaced_authority_before_recapturing_the_viewport() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    frame["hubs"][0]["url"] = json!("https://hub.example.com");
    frame["hubs"][0]["principal_id"] = json!("original");
    send_ui_fixture(&f, p, frame.clone());
    f.send(p, json!({"op":"test_open_panel","surface":"directory"}));
    let request = latest(&f, p, "open_directory");
    let mut peers: Vec<_> = (0..25).map(|i| peer(&format!("stale-{i}"))).collect();
    let mut other = peer("unaffected");
    other["hub"] = json!("work");
    other["scoped_id"] = json!("work:unaffected");
    other["copy_address"] = json!(format!(
        "work:{}",
        other["display_address"].as_str().unwrap()
    ));
    peers.push(other.clone());
    peers.extend((0..15).map(|i| {
        let mut row = peer(&format!("unaffected-{i}"));
        row["hub"] = json!("work");
        row["scoped_id"] = json!(format!("work:unaffected-{i}"));
        row["copy_address"] = json!(format!("work:{}", row["display_address"].as_str().unwrap()));
        row
    }));
    send_fixture(&f, p, json!({"op":"directory","peers":peers}));
    f.send(
        p,
        json!({"op":"test_scroll","id":"directory_scroll","offset":400}),
    );
    assert!(
        inspect(&f, p).directory("directory_scroll")["content_y"]
            .as_f64()
            .unwrap()
            > 0.0
    );

    frame["hubs"][0]["principal_id"] = json!("replacement");
    send_ui_fixture(&f, p, frame);
    let after = inspect(&f, p);
    assert_eq!(after["directory_selected_id"], other["scoped_id"]);
    assert_eq!(after["directory_hub"], "");
    assert_eq!(after.directory("directory_scroll")["content_y"], 0);
    assert!(after.directory("dir_peer:personal:stale-0").is_null());
    send_fixture(
        &f,
        p,
        json!({"op":"directory","request_id":request["request_id"],"query":"","scope":"all","harness":"all","peers":peers}),
    );
    let after_stale_reply = inspect(&f, p);
    assert_eq!(
        after_stale_reply["directory_selected_id"],
        other["scoped_id"]
    );
    assert_eq!(
        after_stale_reply.directory("directory_scroll")["content_y"],
        0
    );
    assert!(after_stale_reply
        .directory("dir_peer:personal:stale-0")
        .is_null());
    assert_eq!(latest(&f, p, "query_directory")["hub"], "");
}

#[test]
fn host_access_receipt_owns_the_banner_and_committed_warnings_use_advisory_ink() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["host_hub"]["enabled"] = json!(true);
    open_settings(&f, p, &cfg, "hubs");
    control(&f, p, "host_hub_options");
    control(&f, p, "host_hub_auth:token");
    let request = latest(&f, p, "set_host_hub");
    assert_eq!(request["auth_mode"], "token");
    let error = "Could not change access.";
    cfg["host_hub"]["action_error"] = json!(error);
    cfg["host_hub"]["error"] = json!("Listener failed.");
    f.send(p, json!({"op":"settings","source_op":"set_host_hub","request_id":request["request_id"],"ok":false,"error":error,"settings":cfg}));
    let failed = inspect(&f, p);
    assert_eq!(failed.settings("settings_error_label")["text"], error);
    assert_eq!(
        failed.settings("settings_error_label")["diagnostic_tone"],
        "error"
    );
    assert_eq!(
        failed.settings("host_hub_error")["text"],
        "Listener failed."
    );

    control(&f, p, "host_hub_auth:token");
    let retry = latest(&f, p, "set_host_hub");
    assert_ne!(retry["request_id"], request["request_id"]);
    let warning = "Saved; refresh will retry.";
    let maintenance = "Cleanup pending.";
    send_ui_fixture(
        &f,
        p,
        json!({"op":"state","source_op":"set_host_hub","request_id":retry["request_id"],"ok":true,"committed":true,
            "warning":warning,"maintenance_warning":maintenance}),
    );
    let settled = inspect(&f, p);
    assert_eq!(
        settled.settings("settings_error_label")["text"],
        format!("{warning}\n{maintenance}")
    );
    assert_eq!(
        settled.settings("settings_error_label")["diagnostic_tone"],
        "advisory"
    );
}

#[test]
fn ipc_delivers_live_state_while_the_menu_is_tracking() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    f.send(p, json!({"op":"test_menu_open"}));
    assert_eq!(render_state(&f, p)["menu_open"], true);
    f.send(p, json!({"op":"test_menu_tracking_probe"}));
    wait(|| f.output(p, true).contains("menu-tracking-start"));
    let mut change = state();
    change["unread_count"] = json!(8);
    send_ui_fixture(&f, p, change);
    wait(|| f.output(p, true).contains("menu-tracking-unread 8"));
    assert_eq!(render_state(&f, p)["unread_count"], 8);
}

#[test]
fn blocked_outbound_pipe_keeps_appkit_responsive_and_preserves_order() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Child, Stdio};

    struct Reap(Child);
    impl Drop for Reap {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let f = Fixture::new(json!({}));
    let binary = test_ui_binary();
    let log = f.dir.join("ui-stderr");
    let mut child = Reap(
        f.command_builder(binary, &[])
            .stdin(Stdio::piped())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap(),
    );
    let mut input = child.0.stdin.take().unwrap();
    let output = child.0.stdout.take().unwrap();
    let query = "a".repeat(512 * 1024);
    let mut changed = state();
    changed["listeners"] = json!([]);
    changed["directory_revision"] =
        json!({"order":["personal","work"],"by_hub":{"personal":"stopped","work":"stable"}});
    for frame in [
        state(),
        json!({"op":"test_directory_query","query":query}),
        changed,
        json!({"op":"test_open_panel","surface":"settings"}),
    ] {
        writeln!(input, "{frame}").unwrap();
    }
    // Leave stdout undrained: the query is larger than the pipe can hold.
    // AppKit must still consume a subsequent state before the test drains it.
    wait(|| {
        std::fs::read_to_string(&log)
            .unwrap()
            .contains("state hubs=2 listeners=0")
    });

    let (send, recv) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(output).lines().take(4) {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    for op in [
        "open_directory",
        "query_directory",
        "query_directory",
        "open_settings",
    ] {
        let line = recv
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap()
            .unwrap();
        let frame: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(frame["op"], op);
        if op == "query_directory" {
            assert_eq!(frame["query"], query);
        }
    }
    reader.join().unwrap();
}

#[test]
fn directory_projection_loss_retries_once_and_late_result_cannot_settle_the_retry() {
    let (f, p) = ui_fixture();
    f.recording_daemon();
    f.action_ok(json!({"op":"open_settings","hub":"local"}));
    wait(|| !ui_frames(&f).is_empty());
    f.send(p, json!({"op":"test_open_panel","surface":"directory"}));
    let first = latest(&f, p, "open_directory");
    let directory_receipt = |request: &Value| {
        f.action_ok(request.clone());
        let mut receipt = None;
        wait(|| {
            receipt = ui_frames(&f).into_iter().find(|frame| {
                frame["op"] == "directory" && frame["request_id"] == request["request_id"]
            });
            receipt.is_some()
        });
        receipt.unwrap()
    };
    let original = directory_receipt(&first);
    assert_eq!(original["effective_scope"]["constraint"], "resolved");
    let mut malformed = original.clone();
    malformed["peers"] = json!(17);
    f.send(p, malformed);
    wait(|| f.frames_for(p, "query_directory").count() == 1);
    let retry = f.frames_for(p, "query_directory").next().unwrap();
    f.send(p, original);
    assert!(render_state(&f, p)["directory_coverage"].is_null());
    let mut missing = directory_receipt(&retry);
    missing.as_object_mut().unwrap().remove("peers");
    f.send(p, missing);
    let failed = inspect_mounted(&f, p);
    assert_eq!(failed.directory("directory_query_retry")["hidden"], false);
    assert_eq!(failed.directory("directory_empty_state")["hidden"], true);
    assert_eq!(f.frames_for(p, "query_directory").count(), 1);
    f.send(p, json!({"op":"test_control","id":"directory_query_retry"}));
    let manual = latest(&f, p, "query_directory");
    assert_ne!(manual["request_id"], retry["request_id"]);
    let valid = directory_receipt(&manual);
    f.send(p, valid.clone());
    let rendered = render_state(&f, p);
    assert_eq!(
        rendered["directory_coverage"]["status"],
        valid["query_outcome"]["status"]
    );
    assert_eq!(
        rendered["directory_coverage"]["searched_hubs"],
        valid["effective_scope"]["searched_hubs"]
    );
    assert_eq!(
        inspect_mounted(&f, p).directory("directory_query_retry")["hidden"],
        true
    );
}

#[test]
fn malformed_projection_settles_only_its_matching_receipt() {
    let (f, p) = ui_fixture();
    open_settings(&f, p, &settings(), "channels");
    control(&f, p, "pair_channel:channel");
    let first = latest(&f, p, "channel_pair");
    // The envelope is valid, but this is not a valid SettingsPayload.
    let mut receipt = json!({"op":"settings","source_op":"channel_pair","request_id":first["request_id"],"hub":"work","channel_id":"channel","ok":true,"committed":true,"settings":{"apps":17}});
    send_ui_fixture(&f, p, receipt.clone());
    assert_eq!(
        inspect(&f, p)["pending_controls"],
        json!([first["request_id"]])
    );
    receipt["hub"] = first["hub"].clone();
    send_ui_fixture(&f, p, receipt);
    let settled = inspect(&f, p);
    assert_eq!(settled["pending_controls"], json!([]));
    assert_eq!(settled.settings("pair_channel:channel")["enabled"], true);
    assert!(settled.settings("settings_channel:channel").is_object());
    assert!(settled.settings("settings_error_label")["text"]
        .as_str()
        .unwrap()
        .contains("reply could not be displayed"));
}

pub(super) fn ui_with_short_receipt_timeout() -> (Fixture, usize) {
    let f = Fixture::new(json!({}));
    let p = f.spawn(test_ui_binary(), &[], &[("CITO_UI_RECEIPT_TIMEOUT", "1")]);
    (f, p)
}

#[test]
fn missing_pair_receipt_expires_and_late_code_cannot_overwrite_retry() {
    let (f, p) = ui_with_short_receipt_timeout();
    open_settings(&f, p, &settings(), "channels");
    control(&f, p, "pair_channel:channel");
    let first = latest(&f, p, "channel_pair");
    assert_eq!(
        inspect(&f, p).settings("pair_channel:channel")["enabled"],
        false
    );
    wait(|| inspect(&f, p)["pending_controls"] == json!([]));
    let expired = inspect(&f, p);
    assert_eq!(expired.settings("pair_channel:channel")["enabled"], true);
    assert!(expired.settings("settings_error_label")["text"]
        .as_str()
        .unwrap()
        .contains("No confirmation"));
    control(&f, p, "pair_channel:channel");
    wait(|| f.frames_for(p, "channel_pair").count() == 2);
    let retry = f.frames_for(p, "channel_pair").next_back().unwrap();
    f.send(p, json!({"op":"pair_code","hub":first["hub"],"channel_id":"channel","request_id":first["request_id"],"pairing_command":"late-code"}));
    let pending = inspect(&f, p);
    assert_eq!(pending["pending_controls"], json!([retry["request_id"]]));
    assert_eq!(pending["clipboard"], expired["clipboard"]);
}

#[test]
fn closed_hub_save_failure_routes_to_hubs_without_claiming_the_next_draft() {
    let (f, p) = ui_fixture();
    open_settings(&f, p, &settings(), "hubs");
    control(&f, p, "open_add_hub");
    input(&f, p, "settings_hub_name", "studio");
    input(&f, p, "settings_hub_url", "https://old.example.com");
    control(&f, p, "submit_add_hub");
    let request = latest(&f, p, "setup_save_hub");
    control(&f, p, "cancel_add_hub");
    control(&f, p, "open_add_hub");
    input(&f, p, "settings_hub_url", "https://new.example.com");
    control(&f, p, "settings_tab:apps");
    f.send(p, json!({"op":"error","source_op":"setup_save_hub","request_id":request["request_id"],"error":"Hub could not be saved."}));
    let apps = inspect(&f, p);
    assert_eq!(apps["pending_controls"], json!([]));
    assert!(apps.settings("settings_error_label").is_null());
    control(&f, p, "settings_tab:hubs");
    let hubs = inspect(&f, p);
    assert_eq!(
        hubs.settings("settings_error_label")["text"],
        "Hub could not be saved."
    );
    assert!(hubs.settings("add_hub_error").is_null());
    assert_eq!(
        hubs.settings("settings_hub_url")["text"],
        "https://new.example.com"
    );
}

#[test]
fn pending_setup_inspection_does_not_settle_first_launch() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["apps"][0]["configured"] = Value::Null;
    cfg["apps"][0]["status"] = json!("checking");
    cfg["apps"][0]["detail"] = json!("Checking setup…");
    send_ui_fixture(&f, p, state_with_settings(cfg.clone()));
    assert_eq!(render_state(&f, p)["onboarding_checked"], false);
    cfg["apps"][0]["configured"] = json!(false);
    cfg["apps"][0]["status"] = json!("not_configured");
    cfg["apps"][0]["detail"] = json!("Click Set Up to connect");
    send_ui_fixture(&f, p, state_with_settings(cfg));
    assert_eq!(render_state(&f, p)["onboarding_checked"], true);
}

#[test]
fn menu_card_failure_stays_on_menu_and_is_scoped_to_its_hub_and_retry() {
    let (f, p) = ui_fixture();
    let mut frame = state_with_settings(settings());
    frame["hubs"][0]["auto_listen"] = json!(false);
    send_ui_fixture(&f, p, frame.clone());
    control(&f, p, "open_settings");
    f.send(p, json!({"op":"test_menu_open"}));
    let auto = "fleet_device_auto:this_mac";
    assert_eq!(inspect(&f, p).menu(auto)["text"], "Auto: Off");
    control(&f, p, auto);
    let action = latest(&f, p, "set_auto_listen");
    f.send(p, json!({"op":"error","source_op":"set_auto_listen","request_id":action["request_id"],"error":"Auto-Listen could not be changed."}));
    let failed = inspect(&f, p);
    let child = |s: &Value| {
        nodes(&s.menu("menu_error_row")["children"])
            .into_iter()
            .find(|node| node["diagnostic_tone"] == "error")
            .unwrap()
    };
    assert_eq!(child(&failed)["height"], 14);
    assert!(failed.settings("settings_error_banner").is_null());
    control(&f, p, auto);
    let rejected = latest(&f, p, "set_auto_listen");
    assert_ne!(rejected["request_id"], action["request_id"]);
    let long = "Auto-Listen could not be changed. Check the connection to the Hub and try again.";
    f.send(p, json!({"op":"error","source_op":"set_auto_listen","request_id":rejected["request_id"],"error":long}));
    let wrapped = inspect(&f, p);
    let label = child(&wrapped);
    assert_eq!(label["text"], long);
    assert_eq!(label["height"], 28, "{label}");
    assert!(label["y"].as_i64().unwrap() >= 0);
    assert!(
        label["y"].as_i64().unwrap() + 28
            <= wrapped.menu("menu_error_row")["height"].as_i64().unwrap()
    );

    control(&f, p, auto);
    let retry = latest(&f, p, "set_auto_listen");
    assert_ne!(retry["request_id"], rejected["request_id"]);
    assert!(inspect(&f, p).menu("menu_error_row").is_null());
    let mut settled = frame;
    settled["hubs"][0]["auto_listen"] = json!(true);
    settled["ok"] = json!(true);
    settled["source_op"] = json!("set_auto_listen");
    settled["request_id"] = retry["request_id"].clone();
    send_ui_fixture(&f, p, settled);
    assert!(inspect(&f, p).menu("menu_error_row").is_null());

    assert_eq!(inspect(&f, p).menu(auto)["text"], "Auto: On");
    control(&f, p, auto);
    wait(|| f.frames_for(p, "set_auto_listen").count() == 4);
    let late = f.frames_for(p, "set_auto_listen").next_back().unwrap();
    pick(&f, p, "menu_hub_picker", "work");
    f.send(p, json!({"op":"error","source_op":"set_auto_listen","request_id":late["request_id"],"error":"Previous Hub failed."}));
    let switched = inspect(&f, p);
    assert_eq!(switched["pending_controls"], json!([]));
    assert!(switched.menu("menu_error_row").is_null());
    assert!(switched.settings("settings_error_banner").is_null());
}

#[test]
fn control_reopen_opens_settings_before_remote_inventory_settles() {
    use std::time::{Duration, Instant};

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
    let mut l = ClosedLoop::new(&f);
    assert_eq!(
        l.until(|s| s.menu("header").is_object())["settings_open"],
        false
    );
    let gate = json!({"name":"reopen"});
    assert_eq!(http(proxy, "/gate", Some(&gate)).0, 200);

    let port = f.port;
    let start = Instant::now();
    let daemon = f.daemon_client();
    let reopen = std::thread::spawn(move || daemon.http("/control", &json!({"op":"reopen_ui"})));
    wait(|| http(proxy, "/status", None).1["waiting"] == json!(["reopen"]));
    let held = Instant::now();
    assert_eq!(http(port, "/health", None).0, 200);
    assert_eq!(reopen.join().unwrap(), (200, json!({"ok":true})));
    assert!(start.elapsed() < Duration::from_secs(5));
    l.until(|s| s["settings_open"] == true);
    assert_eq!(f.snapshot()["settings"]["channels"], json!([]));

    // Outlast the real reopen deadline, but not the Hub's ten-second RPC timeout.
    std::thread::sleep(Duration::from_millis(5100).saturating_sub(held.elapsed()));
    assert_eq!(http(proxy, "/release/reopen", None).0, 200);
    wait(|| f.snapshot()["settings"]["channels"][0]["id"] == "remote-channel");
    l.control("settings_tab:channels");
    l.until(|s| s.settings("settings_channel:remote-channel").is_object());
}

pub(super) fn publish_and_hold_receipt(f: &Fixture, action: &Value) -> Value {
    assert_eq!(f.action_ok(action.clone())["committed"], true);
    let receipt = recorded_frame(f, "composer_result", &action["request_id"]);
    assert_eq!(receipt["committed"], true);
    receipt
}

#[test]
fn uncertain_composer_retry_cannot_extend_the_original_publication_window() {
    verify_late_lookup_settlement("expired");
}

#[test]
fn late_composer_lookup_reconciles_an_unchanged_draft() {
    verify_late_lookup_settlement("unchanged");
}

#[test]
fn late_composer_lookup_preserves_an_edited_draft() {
    verify_late_lookup_settlement("edited");
}

#[test]
fn late_composer_lookup_cannot_reauthorize_a_draft() {
    verify_late_lookup_settlement("deauthorized");
}

fn verify_late_lookup_settlement(transition: &str) {
    use std::io::Write;

    eprintln!("Late lookup settlement: {transition}");
    let f = Fixture::new(json!({}));
    let caller = f.provider("delivered_unconfirmed");
    let mut pipe = composer_pipe(&f);
    f.tool("cito_listen", json!({"about":"Review"}), caller.clone());
    f.tool(
        "cito_send",
        json!({"to":"@self","message":"Review?"}),
        caller,
    );
    wait(|| !f.rows("SELECT signal_id FROM local_signals").is_empty());
    // Leave time to observe the pending receipt under nextest's default load.
    // The independent composer clock still drives the 30-minute boundary.
    let ui = f.spawn(test_ui_binary(), &[], &[("CITO_UI_RECEIPT_TIMEOUT", "3")]);
    let live = f.snapshot();
    f.send(ui, live.clone());
    f.send(ui, json!({"op":"test_open_panel","mode":"activity"}));
    let page = f.action_ok(latest(&f, ui, "open_directory"));
    let parent = page["activity"][0]["signal_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let key = super::directory::received_key(&page["activity"][0]);
    f.send(ui, page);
    control(&f, ui, &format!("reader_reply:{key}"));
    f.send(ui, json!({"op":"test_composer_input","value":"Approved"}));
    let time = |seconds: f64| f.send(ui, json!({"op":"test_composer_time","seconds":seconds}));
    let submit = || {
        control(&f, ui, "composer_send");
        latest(&f, ui, "send_signal")
    };
    let timeout = || {
        wait(|| inspect(&f, ui).directory("composer_send")["enabled"] == true);
    };
    time(0.0);
    let first = submit();
    assert!(first.get("reconcile_only").is_none());
    writeln!(pipe, "{first}").unwrap();
    let original = recorded_frame(&f, "composer_result", &first["request_id"]);
    assert_eq!(original["committed"], true);
    timeout();
    time(1799.999);
    let lookup = submit();
    writeln!(pipe, "{lookup}").unwrap();
    let late = recorded_frame(&f, "composer_result", &lookup["request_id"]);
    assert_eq!(late["committed"], true);
    let reference = json!({"hub":late["hub"],"signal_id":late["signal_id"]});
    assert_eq!(
        reference,
        json!({"hub":original["hub"],"signal_id":original["signal_id"]})
    );
    timeout();
    let newer = if transition == "expired" {
        for seconds in [1800.0, 1801.0] {
            time(seconds);
            control(&f, ui, "composer_send");
            f.send(
                ui,
                json!({"op":"test_key_event","surface":"directory","character":"\r","key_code":36}),
            );
            let blocked = inspect(&f, ui);
            assert_eq!(blocked.directory("composer_send")["enabled"], false);
            assert_eq!(blocked.directory("composer_input")["text"], "Approved");
            assert_eq!(blocked["composer_reply_signal_id"], parent);
            let error = blocked.directory("composer_error");
            assert!(
                error["tooltip"]
                    .as_str()
                    .is_some_and(|text| text.contains("Check Activity")),
                "{error}"
            );
            if !error["text"].as_str().unwrap().contains("Check Activity") {
                assert_eq!(blocked.directory("composer_error_details")["hidden"], false);
                control(&f, ui, "composer_error_details");
                assert!(inspect(&f, ui).directory("details_text")["text"]
                    .as_str()
                    .unwrap()
                    .contains("Check Activity"));
                control(&f, ui, "details_done");
            }
            assert_eq!(f.frames_for(ui, "send_signal").count(), 2);
        }
        None
    } else {
        let newer = submit();
        assert_ne!(lookup["request_id"], newer["request_id"]);
        assert_eq!(
            inspect(&f, ui).directory("composer_send")["text"],
            "Sending…"
        );
        // Submit before protection expires; dispatch after the original reservation expires.
        time(1800.0);
        Some(newer)
    };
    for action in std::iter::once(&lookup).chain(newer.as_ref()) {
        assert_ne!(action["request_id"], first["request_id"]);
        assert_eq!(action["idempotency_key"], first["idempotency_key"]);
        assert_eq!(action["expected_authority"], first["expected_authority"]);
        assert_eq!(action["reconcile_only"], true);
    }
    if transition == "edited" {
        f.send(ui, json!({"op":"test_composer_input","value":"New draft"}));
    } else if transition == "deauthorized" {
        let mut changed = live;
        changed["hubs"][0]["authority_epoch"] = json!(0);
        f.send(ui, changed);
    }
    f.send(ui, late.clone());
    let assert_settled = || {
        let settled = inspect(&f, ui);
        assert_eq!(
            settled["composer_open"],
            matches!(transition, "edited" | "deauthorized")
        );
        assert_eq!(
            render_state(&f, ui)["composer_reference"],
            if transition == "deauthorized" {
                Value::Null
            } else {
                reference.clone()
            }
        );
        if transition == "edited" {
            assert_eq!(settled.directory("composer_input")["text"], "New draft");
            assert_eq!(settled.directory("composer_send")["enabled"], true);
        } else if transition == "deauthorized" {
            assert_eq!(settled.directory("composer_input")["text"], "Approved");
            assert_eq!(settled.directory("composer_send")["enabled"], false);
        }
    };
    assert_settled();
    let hub = f.db("hub.sqlite");
    let signal_id = late["signal_id"]
        .as_str()
        .unwrap()
        .strip_prefix("local:")
        .unwrap();
    if let Some(newer) = &newer {
        expire_composer_reservation(&f, signal_id);
        writeln!(pipe, "{newer}").unwrap();
        let failure = recorded_frame(&f, "composer_result", &newer["request_id"]);
        assert_eq!(failure["committed"], false);
        assert_eq!(failure["outcome_unknown"], true);
        assert!(failure["signal_id"].is_null());
        f.send(ui, failure);
        f.send(ui, late.clone());
        assert_settled();
    }
    assert_eq!(
        f.frames_for(ui, "send_signal").count(),
        2 + usize::from(newer.is_some())
    );
    assert_eq!(f.frames_for(ui, "ack_signals").count(), 0);
    let signals = hub
        .query("SELECT signal_id FROM hub_signals ORDER BY seq", &[])
        .unwrap();
    assert_eq!(
        signals,
        vec![json!({"signal_id":parent}), json!({"signal_id":signal_id})]
    );
    assert_eq!(
        hub.query("SELECT action FROM hub_audit_log WHERE action='ack'", &[])
            .unwrap()
            .len(),
        1
    );
}

fn expire_composer_reservation(f: &Fixture, signal_id: &str) -> u64 {
    let now = cito_native::plugins::now_ms();
    assert_eq!(f.db("state.sqlite").execute(
        "UPDATE local_sent_idempotency SET expires_at_ms=? WHERE signal_id=? AND expires_at_ms>?", &[json!(now), json!(signal_id), json!(now)]
    ).unwrap(), 1);
    now
}

// Relay the companion's actual actions through the supervised stdio reader. Holding
// the return frames here lets the test order timeouts, projections and receipts.
fn composer_pipe(f: &Fixture) -> fs::File {
    let fifo = f.home.join("ui-actions");
    assert!(
        f.command("/usr/bin/mkfifo", &[fifo.to_str().unwrap()], "")
            .0
    );
    let input = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(fifo)
        .unwrap();
    let relay = f.dir.join("relay.py");
    script(
        &relay,
        r#"#!/usr/bin/env python3
import os, sys, threading
os.chdir(os.environ['HOME'])
def actions():
    with open('ui-actions') as stream:
        for line in stream:
            print(line, end='', flush=True)
threading.Thread(target=actions, daemon=True).start()
with open('ui-frames', 'a') as frames:
    for line in sys.stdin:
        frames.write(line)
        frames.flush()
"#,
    );
    f.daemon(&[
        ("CITO_DISABLE_UI", "0"),
        ("CITO_UI_BINARY", relay.to_str().unwrap()),
    ]);
    wait(|| !ui_frames(f).is_empty());
    input
}

pub(super) fn recorded_frame(f: &Fixture, op: &str, request: &Value) -> Value {
    let find = || {
        ui_frames(f)
            .into_iter()
            .find(|frame| frame["op"] == op && frame["request_id"] == *request)
    };
    wait(|| find().is_some());
    find().unwrap()
}

fn assert_legacy_composer_action(action: &Value) {
    assert!(action.get("expected_authority").is_none());
    assert!(action.get("reconcile_only").is_none());
    // Legacy daemons remove only the UI envelope before strict tool validation.
    let mut args = action.clone();
    let fields = args.as_object_mut().unwrap();
    fields.remove("op");
    fields.remove("request_id");
    cito_native::core::mcp_protocol::validate_tool_input("cito_send", &args).unwrap();
}

#[test]
fn composer_reply_uses_the_latest_live_capability_even_with_unchanged_authority() {
    let (f, ui) = ui_with_short_receipt_timeout();
    let caller = f.provider("delivered_unconfirmed");
    f.recording_daemon();
    f.tool("cito_listen", json!({"about":"Review"}), caller.clone());
    let parent = f.tool(
        "cito_send",
        json!({"to":"@self","message":"Review?"}),
        caller,
    );
    wait(|| !f.rows("SELECT signal_id FROM local_signals").is_empty());
    let live = f.snapshot();
    assert_eq!(live["composer_reconcile_only"], true);
    assert_eq!(live["activity_bulk"]["version"], 1);
    assert!(live["hubs"][0]["authority_epoch"].is_u64());
    assert!(!live["hubs"][0]["principal_id"].as_str().unwrap().is_empty());
    f.send(ui, live.clone());
    f.send(ui, json!({"op":"test_open_panel","mode":"activity"}));
    // A legacy Activity producer has no publication selector.
    let mut page = f.action_ok(latest(&f, ui, "open_directory"));
    page["activity"][0].as_object_mut().unwrap().remove("seq");
    f.send(ui, page);
    let id = format!("local:{}", parent["signal_id"].as_str().unwrap());
    control(&f, ui, &format!("reader_reply:{id}"));
    f.send(ui, json!({"op":"test_composer_input","value":"Approved"}));

    let mut legacy = live.clone();
    legacy["composer_reconcile_only"] = json!(false);
    f.send(ui, legacy.clone());
    control(&f, ui, "composer_send");
    let reply = latest(&f, ui, "send_signal");
    assert_eq!(reply["in_reply_to"], id);
    assert_legacy_composer_action(&reply);
    f.action_ok(reply.clone());
    let mut receipt = recorded_frame(&f, "composer_result", &reply["request_id"]);
    assert_eq!(receipt["committed"], true);

    // Withhold acceptance until the draft is uncertain, then withdraw support by omission.
    wait(|| inspect(&f, ui).directory("composer_send")["text"] == "Send ⏎");
    assert_eq!(inspect(&f, ui).directory("composer_send")["enabled"], false);
    f.send(ui, live);
    assert_eq!(inspect(&f, ui).directory("composer_send")["enabled"], true);
    legacy
        .as_object_mut()
        .unwrap()
        .remove("composer_reconcile_only");
    f.send(ui, legacy);
    control(&f, ui, "composer_send");
    f.send(ui, json!({"op":"test_directory_key","key":"return"}));
    let blocked = inspect(&f, ui);
    assert_eq!(blocked.directory("composer_send")["enabled"], false);
    assert_eq!(blocked.directory("composer_error_details")["enabled"], true);
    control(&f, ui, "composer_error_details");
    let details = inspect_unchecked(&f, ui, None).directory("details_text");
    let wording = details["text"].as_str().unwrap();
    assert!(wording.contains("Send outcome unknown. This daemon cannot verify it"));
    assert!(wording.contains("Sending again may duplicate the message."));
    assert!(wording.contains(
        "Check Activity, but not seeing the message there does not prove it was not sent."
    ));
    assert_eq!(blocked.directory("composer_input")["text"], "Approved");
    assert_eq!(f.frames_for(ui, "send_signal").count(), 1);
    control(&f, ui, "details_done");

    receipt.as_object_mut().unwrap().retain(|key, _| {
        matches!(
            key.as_str(),
            "op" | "request_id" | "ok" | "error" | "warning"
        )
    });
    f.send(ui, receipt);
    assert_eq!(inspect(&f, ui)["composer_open"], false);
    assert_eq!(f.frames_for(ui, "send_signal").count(), 1);
}

#[test]
fn legacy_composer_error_after_hub_commit_cannot_authorize_resend() {
    use std::io::Write;

    let host = Fixture::new(json!({}));
    let (_, hub_port) = host.hub();
    let proxy_port = port();
    let f = Fixture::new(json!({"default_hub":"work","hubs":{
        "local":{"url":"local://","enabled":false},
        "work":{"url":format!("http://127.0.0.1:{proxy_port}"),"authMode":"none","user":"alice"}
    }}));
    // Lose the publication response only after the backend has completed it.
    // The daemon (not the relay) must produce the ambiguous error.
    let proxy = f.dir.join("publication-proxy.py");
    script(
        &proxy,
        r#"#!/usr/bin/env python3
import http.server, json, socketserver, sys, urllib.request

class Proxy(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        body = self.rfile.read(int(self.headers['Content-Length']))
        request = urllib.request.Request('http://127.0.0.1:' + sys.argv[2] + self.path,
            data=body, headers={k: v for k, v in self.headers.items()
                if k.lower() in ('authorization', 'x-cito-user', 'content-type')})
        with urllib.request.urlopen(request, timeout=5) as response:
            result = response.read()
        if json.loads(body)['op'] == 'send_reply_from_human':
            return
        self.send_response(200)
        self.send_header('Content-Length', str(len(result)))
        self.end_headers()
        self.wfile.write(result)

with socketserver.ThreadingTCPServer(('127.0.0.1', int(sys.argv[1])), Proxy) as server:
    print('{"op":"ready"}', flush=True)
    server.serve_forever()
"#,
    );
    let relay = f.spawn(
        "python3",
        &[
            proxy.to_str().unwrap(),
            &proxy_port.to_string(),
            &hub_port.to_string(),
        ],
        &[],
    );
    wait(|| f.frames_for(relay, "ready").next().is_some());
    let caller = f.provider("delivered_unconfirmed");
    let mut pipe = composer_pipe(&f);
    f.tool(
        "cito_listen",
        json!({"hub":"work","about":"Review"}),
        caller,
    );
    let mut live = f.snapshot();
    assert_eq!(
        live.as_object_mut()
            .unwrap()
            .remove("composer_reconcile_only"),
        Some(json!(true))
    );
    let ui = f.spawn(test_ui_binary(), &[], &[]);
    f.send(ui, live.clone());
    f.send(ui, json!({"op":"test_open_panel","surface":"directory"}));
    let page = f.action_ok(latest(&f, ui, "open_directory"));
    let target = page["peers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["harness"] == "fixture")
        .unwrap()["scoped_id"]
        .as_str()
        .unwrap()
        .to_owned();
    f.send(ui, page);
    control(&f, ui, &format!("dir_peer:{target}"));
    control(&f, ui, &format!("msg_dir:{target}"));
    f.send(ui, json!({"op":"test_composer_input","value":"Approved"}));
    f.send(ui, json!({"op":"test_composer_time","seconds":0.0}));
    control(&f, ui, "composer_send");
    let publish = latest(&f, ui, "send_signal");
    assert_eq!(publish["hub"], "work");
    assert_legacy_composer_action(&publish);
    writeln!(pipe, "{publish}").unwrap();
    let mut receipt = recorded_frame(&f, "composer_result", &publish["request_id"]);
    assert_eq!(receipt["ok"], false, "{receipt}");
    assert_eq!(receipt["committed"], false);
    assert!(
        receipt["error"]
            .as_str()
            .unwrap()
            .contains("closed by peer"),
        "{receipt}"
    );
    // Relay the ambiguous error with the previous daemon's field set.
    assert_eq!(
        receipt.as_object_mut().unwrap().remove("outcome_unknown"),
        Some(json!(true))
    );
    let hub = host.db("hub/hub.sqlite");
    let signals = || {
        hub.query("SELECT signal_id FROM hub_signals ORDER BY seq", &[])
            .unwrap()
    };
    let original = signals();
    assert_eq!(original.len(), 1, "{original:?}");
    let signal_id = original[0]["signal_id"].as_str().unwrap();

    f.send(ui, receipt);
    let assert_blocked = |reason: &str| {
        control(&f, ui, "composer_send");
        f.send(
            ui,
            json!({"op":"test_key_event","surface":"directory","character":"\r","key_code":36}),
        );
        let blocked = inspect(&f, ui);
        assert_eq!(blocked["composer_open"], true);
        assert_eq!(blocked.directory("composer_input")["text"], "Approved");
        assert_eq!(blocked.directory("composer_send")["enabled"], false);
        assert!(blocked.directory("composer_error")["text"]
            .as_str()
            .unwrap()
            .contains(reason));
        assert_eq!(render_state(&f, ui)["composer_reference"], Value::Null);
        assert_eq!(f.frames_for(ui, "send_signal").count(), 1);
    };
    assert_blocked("cannot verify");
    let mut offline = live.clone();
    let work = offline["hubs"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|h| h["name"] == "work")
        .unwrap();
    work["status"] = json!("disconnected");
    work["connected"] = json!(false);
    f.send(ui, offline);
    f.send(ui, json!({"op":"test_composer_time","seconds":1801.0}));
    let now = expire_composer_reservation(&f, signal_id);
    assert_eq!(
        hub.execute(
            "UPDATE hub_signals SET created_ms=? WHERE signal_id=?",
            &[json!(now - 1_800_001), json!(signal_id)]
        )
        .unwrap(),
        1
    );
    f.send(ui, live);
    assert_blocked("Retry protection expired");
    assert_eq!(signals(), original);
    assert_eq!(
        hub.query("SELECT id FROM hub_audit_log WHERE action='send'", &[])
            .unwrap()
            .len(),
        1
    );
    assert_eq!(f.frames_for(ui, "ack_signals").count(), 0);
}

#[test]
fn human_reply_round_trip_preserves_the_original_agent_correlation() {
    for pruned in [false, true] {
        check_human_reply_round_trip(pruned);
    }
}

fn check_human_reply_round_trip(pruned: bool) {
    use std::io::Write;

    let port = port();
    let pi = Fixture::new(json!({"default_hub":"work","hubs":{
        "work":{"url":format!("http://127.0.0.1:{port}"),"authMode":"none","user":"alice"}}}));
    let codex = Fixture::new(json!({"default_hub":"work","hubs":{"work":{"url":"local://"}}}));
    // Use deterministic providers for the two callers; the Hub, daemons and companion are real.
    let caller = |f: &Fixture, harness: &str, name: &str| {
        let plugin = install_builtin_override(
            f,
            harness,
            json!({"id":harness,"kind":"agent-harness","displayName":name,"tier":"stable","command":["python3","./driver.py"]}),
        );
        fs::write(
            plugin.join("driver.py"),
            include_str!("../provider.py").replace("\"fixture\"", &format!("\"{harness}\"")),
        )
        .unwrap();
        fs::write(
            plugin.join("options.json"),
            json!({"session_id":"review","status":"alive","outcome":"delivered_unconfirmed"})
                .to_string(),
        )
        .unwrap();
        json!({"expected_harness":harness,"expected_session_id":"review"})
    };
    let p = caller(&pi, "pi", "Pi");
    let c = caller(&codex, "codex", "Codex");
    let mut pipe = composer_pipe(&codex);
    codex.action_ok(json!({"op":"set_host_hub","enabled":true,"port":port,"bind":"127.0.0.1","auth_mode":"none"}));
    pi.daemon(&[]);
    let listen = |f: &Fixture, meta| {
        f.tool(
            "cito_listen",
            json!({"about":"Review changes","scope":"workspace"}),
            meta,
        )
    };
    let p_target = listen(&pi, p.clone());
    let c_target = listen(&codex, c.clone());
    let send = |f: &Fixture, sender: &Value, to: &Value, text: &str, parent: &Value| {
        let mut args = json!({"hub":"work","to":to,"message":text});
        if parent.is_string() {
            args["in_reply_to"] = parent.clone();
        }
        f.tool("cito_send", args, sender.clone())["signal_id"].clone()
    };
    let receive = |f: &Fixture, meta: &Value, id: &Value, parent: &Value| {
        let mut delivered = Value::Null;
        wait(|| {
            let inbox = f.tool(
                "cito_inbox",
                json!({"hub":"work","ack_all":false}),
                meta.clone(),
            );
            delivered = inbox["signals"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| &row["signal_id"] == id)
                .cloned()
                .unwrap_or_default();
            delivered.is_object()
        });
        assert_eq!(&delivered["in_reply_to"], parent, "{delivered}");
    };
    let a = send(
        &pi,
        &p,
        &c_target["listener_id"],
        "A: Review the change",
        &Value::Null,
    );
    receive(&codex, &c, &a, &Value::Null);
    let b = send(
        &codex,
        &c,
        &p_target["listener_id"],
        "B: Review started",
        &a,
    );
    receive(&pi, &p, &b, &a);
    let notice = send(
        &codex,
        &c,
        &json!("@self"),
        "C: Approve the change?",
        &Value::Null,
    );
    let parent = notice.as_str().unwrap().strip_prefix("work:").unwrap();
    let hub = codex.db("hub.sqlite");
    let local = codex.db("state.sqlite");
    let parent_ack =
        |db: &cito_native::database::Database, sql: &str| db.query(sql, &[json!(parent)]).unwrap();
    let hub_ack = || {
        parent_ack(
            &hub,
            "SELECT acked_at_ms AS ack FROM hub_signals WHERE signal_id=?",
        )
    };
    let local_ack = || {
        parent_ack(
            &local,
            "SELECT acknowledged_at_ms AS ack FROM local_signals WHERE signal_id=?",
        )
    };
    wait(|| local_ack().len() == 1);
    let ui = codex.spawn(test_ui_binary(), &[], &[("CITO_UI_RECEIPT_TIMEOUT", "1.0")]);
    codex.send(ui, codex.snapshot());
    codex.send(
        ui,
        json!({"op":"test_open_panel","surface":"directory","mode":"activity"}),
    );
    let open = latest(&codex, ui, "open_directory");
    let page = codex.action_ok(open.clone());
    let row = page["activity"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["signal_id"] == parent && row["unread"] == true)
        .unwrap();
    let key = super::directory::received_key(row);
    codex.send(ui, page);
    control(&codex, ui, &format!("activity_row:{key}"));
    control(&codex, ui, &format!("reader_reply:{key}"));
    assert_eq!(inspect(&codex, ui)["composer_reply_signal_id"], parent);
    assert_eq!(local_ack(), [json!({"ack":null})]);
    assert_eq!(hub_ack(), [json!({"ack":null})]);

    let input = |text| codex.send(ui, json!({"op":"test_composer_input","value":text}));
    let submit = || {
        control(&codex, ui, "composer_send");
        latest(&codex, ui, "send_signal")
    };
    let published = || {
        hub.query("SELECT signal_id FROM hub_signals WHERE json_extract(CAST(data AS TEXT),'$.in_reply_to')=?", &[json!(parent)]).unwrap()
    };
    let draft = "D: Approved";
    input(draft);
    codex.tool("cito_unlisten", json!({"hub":"work"}), c.clone());
    let first = submit();
    assert_eq!(first["in_reply_to"], notice);
    writeln!(pipe, "{first}").unwrap();
    let failed = recorded_frame(&codex, "composer_result", &first["request_id"]);
    assert_eq!(failed["committed"], false);
    assert_eq!(failed["outcome_unknown"], false, "{failed}");
    assert!(published().is_empty());
    assert_eq!(local_ack(), [json!({"ack":null})]);
    assert_eq!(hub_ack(), [json!({"ack":null})]);
    codex.send(ui, failed);
    assert_eq!(
        inspect(&codex, ui).directory("composer_input")["text"],
        draft
    );

    assert_eq!(
        listen(&codex, c.clone())["listener_id"],
        c_target["listener_id"]
    );
    if pruned {
        // Reproduce the post-prune storage boundary while the local parent is still visible.
        hub.execute(
            "DELETE FROM hub_signals WHERE signal_id=?",
            &[json!(parent)],
        )
        .unwrap();
    } else {
        local.execute("CREATE TRIGGER reject_sent_commit BEFORE UPDATE ON local_sent_idempotency BEGIN SELECT RAISE(ABORT,'Injected history maintenance failure'); END", &[]).unwrap();
    }
    let retry = submit();
    assert_ne!(retry["request_id"], first["request_id"]);
    assert_eq!(retry["idempotency_key"], first["idempotency_key"]);
    writeln!(pipe, "{retry}").unwrap();
    let success = recorded_frame(&codex, "composer_result", &retry["request_id"]);
    assert_eq!(success["committed"], true);
    if pruned {
        assert!(success["warning"].is_null());
    } else {
        assert!(success["warning"]
            .as_str()
            .unwrap()
            .contains("local sent history"));
    }
    let rows = published();
    assert_eq!(rows.len(), 1);
    let d = json!(format!("work:{}", rows[0]["signal_id"].as_str().unwrap()));
    assert_eq!(success["signal_id"], d);
    if pruned {
        assert!(hub_ack().is_empty());
        assert!(hub
            .query("SELECT id FROM hub_audit_log WHERE action='ack'", &[])
            .unwrap()
            .is_empty());
    } else {
        assert!(hub_ack()[0]["ack"].is_number());
    }
    // Hold the publication receipt and omit its passive reprojection until the UI times out.
    wait(|| inspect(&codex, ui).directory("composer_send")["enabled"] == true);
    let uncertain = inspect(&codex, ui);
    assert!(uncertain.directory("composer_error")["text"]
        .as_str()
        .unwrap()
        .contains("outcome unknown"));
    assert_eq!(uncertain.directory("composer_input")["text"], draft);
    assert_eq!(render_state(&codex, ui)["composer_reference"], Value::Null);
    let newer = "Newer unsent edit";
    input(newer);
    let maintenance = success["maintenance_warning"].clone();
    assert_eq!(success["warning"], maintenance);
    codex.send(ui, success);
    let settled = inspect(&codex, ui);
    assert_eq!(settled["composer_open"], true);
    assert_eq!(settled.directory("composer_input")["text"], newer);
    let advisory = settled.directory("directory_warning_label");
    if pruned {
        assert_eq!(advisory["hidden"], true);
    } else {
        assert_eq!(advisory["hidden"], false);
        assert_eq!(advisory["text"], maintenance);
        assert_eq!(advisory["tooltip"], maintenance);
        assert_eq!(
            advisory["text"]
                .as_str()
                .unwrap()
                .matches("local sent history")
                .count(),
            1
        );
    }
    assert_eq!(
        render_state(&codex, ui)["composer_reference"],
        json!({"hub":"work","signal_id":d})
    );
    codex.send(ui, json!({"op":"test_clipboard","text":"Not the receipt"}));
    codex.send(ui, json!({"op":"test_copy_last_sent_message"}));
    wait(|| inspect(&codex, ui)["clipboard"] == d);
    assert_eq!(
        inspect(&codex, ui).directory("composer_input")["text"],
        newer
    );
    assert_eq!(codex.frames_for(ui, "ack_signals").count(), 0);
    assert_eq!(codex.frames_for(ui, "send_signal").count(), 2);
    if !pruned {
        local
            .execute("DROP TRIGGER reject_sent_commit", &[])
            .unwrap();
    }
    let mut reconcile = retry;
    reconcile["request_id"] = json!("reconcile-committed-reply");
    reconcile["reconcile_only"] = json!(true);
    writeln!(pipe, "{reconcile}").unwrap();
    let recovered = recorded_frame(&codex, "composer_result", &reconcile["request_id"]);
    assert_eq!(recovered["signal_id"], d);
    assert_eq!(recovered["committed"], true);
    wait(|| local_ack()[0]["ack"].is_number());
    assert!(local
        .query("SELECT signal_id FROM pending_hub_acks", &[])
        .unwrap()
        .is_empty());
    receive(&codex, &c, &d, &notice);
    let e = send(
        &codex,
        &c,
        &p_target["listener_id"],
        "E: Review finished",
        &a,
    );
    receive(&pi, &p, &e, &a);
    assert_ne!(a, notice);
    assert_ne!(a, d);
    assert_eq!(published(), rows);
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum ComposerReconciliationCase {
    Expired,
    Pruned,
    Pending,
    Recovered,
    Unsent,
    LateUnsent,
    Late,
    Offline,
    Replaced,
    Legacy,
    LegacySuccess,
    Marked,
}

#[test]
fn composer_reconciliation_never_publishes_across_queue_expiry() {
    use ComposerReconciliationCase::*;
    verify_composer_reconciliation([Expired, Pruned, Pending, Recovered]);
}

#[test]
fn composer_reconciliation_handles_definitive_and_late_receipts() {
    use ComposerReconciliationCase::*;
    verify_composer_reconciliation([Unsent, LateUnsent, Late, Marked]);
}

#[test]
fn composer_reconciliation_respects_authority_and_legacy_capabilities() {
    use ComposerReconciliationCase::*;
    verify_composer_reconciliation([Offline, Replaced, Legacy, LegacySuccess]);
}

fn verify_composer_reconciliation(cases: [ComposerReconciliationCase; 4]) {
    use std::io::Write;
    use ComposerReconciliationCase::*;
    for case in cases {
        eprintln!("Composer case: {case:?}");
        let f = Fixture::new(json!({}));
        let caller = f.provider("delivered_unconfirmed");
        let mut pipe = composer_pipe(&f);
        let listen = || f.tool("cito_listen", json!({"about":"Review"}), caller.clone());
        listen();
        // The initial Directory round trip shares the composer receipt timer.
        // Allow the same parallel-load headroom in every case, before any send.
        let ui = f.spawn(test_ui_binary(), &[], &[("CITO_UI_RECEIPT_TIMEOUT", "2.0")]);
        let mut live = f.snapshot();
        assert_eq!(live["composer_reconcile_only"], true);
        if matches!(case, Legacy | LegacySuccess) {
            live.as_object_mut()
                .unwrap()
                .remove("composer_reconcile_only");
        }
        f.send(ui, live.clone());
        f.send(ui, json!({"op":"test_open_panel","surface":"directory"}));
        let page = f.action_ok(latest(&f, ui, "open_directory"));
        let peer = page["peers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["harness"] == "fixture")
            .unwrap();
        let target = peer["scoped_id"].as_str().unwrap().to_owned();
        f.send(ui, page);
        control(&f, ui, &format!("dir_peer:{target}"));
        control(&f, ui, &format!("msg_dir:{target}"));
        f.send(ui, json!({"op":"test_composer_input","value":"Approved"}));
        let enter = || {
            f.send(
                ui,
                json!({"op":"test_key_event","surface":"directory","character":"\r","key_code":36}),
            )
        };
        let submit = || {
            control(&f, ui, "composer_send");
            // Use the dispatch barrier itself to observe the pending control. A
            // second full traversal can outlive the real receipt timer under load.
            let send = inspect(&f, ui).directory("composer_send");
            (f.frames_for(ui, "send_signal").next_back().unwrap(), send)
        };
        let state = f.db("state.sqlite");
        let hub = f.db("hub.sqlite");
        let published = || {
            hub.query("SELECT signal_id FROM hub_signals ORDER BY seq", &[])
                .unwrap()
        };
        let allocated =
            || f.rows("SELECT signal_id FROM local_sent_idempotency ORDER BY signal_id");
        let count = || {
            hub.query("SELECT id FROM hub_audit_log WHERE action='send'", &[])
                .unwrap()
                .len()
        };
        if matches!(case, Unsent | LateUnsent) {
            f.tool("cito_unlisten", json!({}), caller.clone());
        }
        if case == LateUnsent {
            f.send(ui, json!({"op":"test_composer_time","seconds":0.0}));
        }
        let (first, _) = submit();
        let authority = &live["hubs"][0];
        assert!(authority["authority_epoch"].is_u64());
        assert!(!authority["principal_id"].as_str().unwrap().is_empty());
        if matches!(case, Legacy | LegacySuccess) {
            assert_legacy_composer_action(&first);
        } else {
            assert!(first.get("reconcile_only").is_none());
            assert_eq!(
                first["expected_authority"],
                json!({
                    "epoch":authority["authority_epoch"], "endpoint":authority["endpoint"],
                    "auth_mode":authority["auth_mode"], "principal_id":authority["principal_id"]
                })
            );
        }
        writeln!(pipe, "{first}").unwrap();
        let mut receipt = recorded_frame(&f, "composer_result", &first["request_id"]);
        let mut requests = 1;
        if matches!(case, Unsent | LateUnsent) {
            assert_eq!(receipt["ok"], false);
            assert_eq!(receipt["outcome_unknown"], false, "{receipt}");
            assert_eq!(receipt["committed"], false);
            assert!(receipt["signal_id"].is_null());
            // The companion projection strips the LISTENER_NOT_FOUND code.
            let denial = "Target listener was revoked";
            assert_eq!(receipt["error"], denial, "{receipt}");
            assert!(published().is_empty() && allocated().is_empty() && count() == 0);
            if case == LateUnsent {
                // The actual receipt timer ends Sending. Then expire the UI protection
                // window without issuing any lookup or modifying the draft.
                wait(|| inspect(&f, ui).directory("composer_send")["enabled"] == true);
                f.send(ui, json!({"op":"test_composer_time","seconds":1800.0}));
                let expired = inspect(&f, ui);
                assert_eq!(expired.directory("composer_send")["enabled"], false);
                assert!(expired.directory("composer_error")["text"]
                    .as_str()
                    .unwrap()
                    .contains("Retry protection expired"));
                assert_eq!(f.frames_for(ui, "send_signal").count(), 1);
            }
            f.send(ui, receipt);
            let rejected = inspect(&f, ui);
            assert_eq!(rejected["composer_open"], true);
            assert_eq!(rejected.directory("composer_input")["text"], "Approved");
            assert_eq!(rejected.directory("composer_send")["enabled"], true);
            assert_eq!(rejected.directory("composer_error")["text"], denial);
            assert_eq!(render_state(&f, ui)["composer_reference"], Value::Null);
            listen();
            let retry = if case == LateUnsent {
                f.send(
                    ui,
                    json!({"op":"test_focus_field","id":"composer_input","caret_only":true}),
                );
                enter();
                assert_eq!(inspect(&f, ui).directory("composer_send")["enabled"], false);
                assert_eq!(f.frames_for(ui, "send_signal").count(), 2);
                enter();
                inspect(&f, ui);
                assert_eq!(f.frames_for(ui, "send_signal").count(), 2);
                latest(&f, ui, "send_signal")
            } else {
                submit().0
            };
            assert_eq!(retry["to"], first["to"]);
            assert_eq!(retry["message"], first["message"]);
            assert_ne!(retry["request_id"], first["request_id"]);
            assert_eq!(retry["idempotency_key"], first["idempotency_key"]);
            assert!(retry.get("reconcile_only").is_none());
            writeln!(pipe, "{retry}").unwrap();
            receipt = recorded_frame(&f, "composer_result", &retry["request_id"]);
            requests += 1;
        }
        assert_eq!(receipt["committed"], true, "{case:?}: {receipt}");
        let original = published();
        assert_eq!(original.len(), 1);
        assert_eq!(allocated(), original);
        assert_eq!(
            receipt["signal_id"],
            format!("local:{}", original[0]["signal_id"].as_str().unwrap())
        );
        match case {
            Offline | Replaced => {
                let mut changed = live.clone();
                if case == Offline {
                    changed["hubs"][0]["status"] = json!("disconnected");
                    changed["hubs"][0]["connected"] = json!(false);
                } else {
                    changed["hubs"][0]["authority_epoch"] = json!(0);
                }
                f.send(ui, changed);
                assert_eq!(inspect(&f, ui).directory("composer_send")["enabled"], false);
                f.send(ui, receipt.clone());
                assert_eq!(inspect(&f, ui)["composer_open"], case == Replaced);
                f.send(ui, live);
            }
            Marked => {
                f.send(
                    ui,
                    json!({"op":"test_focus_field","id":"composer_input","caret_only":true}),
                );
                f.send(
                    ui,
                    json!({"op":"test_editor_marked","surface":"directory","value":"preedit"}),
                );
                f.send(ui, receipt.clone());
                let marked = inspect(&f, ui);
                assert_eq!(marked["field_editors"][0]["marked"], true);
                assert_eq!(marked.directory("composer_send")["enabled"], false);
                f.send(ui, json!({"op":"test_cancel_marked"}));
                wait(|| inspect(&f, ui)["composer_target"] == "");
            }
            Unsent | LateUnsent | LegacySuccess => f.send(ui, receipt.clone()),
            Legacy => wait(|| {
                inspect(&f, ui).directory("composer_error")["text"]
                    .as_str()
                    .is_some_and(|s| s.contains("Check Activity"))
            }),
            Expired | Pruned | Pending | Recovered | Late => {
                wait(|| inspect(&f, ui).directory("composer_send")["enabled"] == true);
                if matches!(case, Pending | Recovered) {
                    state
                        .execute(
                            "UPDATE local_sent_idempotency SET status='PENDING_PUBLISH',seq=0",
                            &[],
                        )
                        .unwrap();
                    if case == Pending {
                        hub.execute("DELETE FROM hub_signals", &[]).unwrap();
                    }
                }
                if case == Expired {
                    writeln!(pipe, "{}", json!({"op":"reopen_ui","request_id":"barrier"})).unwrap();
                }
                let (retry, sending) = submit();
                requests += 1;
                assert_ne!(retry["request_id"], first["request_id"]);
                assert_eq!(retry["idempotency_key"], first["idempotency_key"]);
                assert_eq!(retry["expected_authority"], first["expected_authority"]);
                assert_eq!(retry["reconcile_only"], true);
                let assert_pending = |send: Value| {
                    assert_eq!(send["text"], "Sending…", "{case:?}: {retry}");
                    assert_eq!(send["enabled"], false, "{case:?}: {retry}");
                };
                assert_pending(sending);
                let pending_ids = || {
                    f.frames_for(ui, "send_signal")
                        .map(|action| action["request_id"].clone())
                        .collect::<Vec<_>>()
                };
                assert_eq!(
                    pending_ids(),
                    [first["request_id"].clone(), retry["request_id"].clone()]
                );
                control(&f, ui, "composer_send");
                enter();
                assert_pending(inspect(&f, ui).directory("composer_send"));
                assert_eq!(
                    pending_ids().len(),
                    requests,
                    "{case:?}: {:?}",
                    pending_ids()
                );
                if case == Pruned {
                    state
                        .execute("DELETE FROM local_sent_idempotency", &[])
                        .unwrap();
                    hub.execute("DELETE FROM hub_signals", &[]).unwrap();
                }
                writeln!(pipe, "{retry}").unwrap();
                if case == Expired {
                    // The serial dispatcher is waiting for the first ACK. A second,
                    // out-of-band ACK proves the reader enqueued the retry before expiry.
                    let release = recorded_frame(&f, "reopen_ui", &json!("barrier"));
                    let daemon = f.daemon_client();
                    let probe = std::thread::spawn(move || {
                        daemon.http("/ui", &json!({"op":"reopen_ui","request_id":"probe"}))
                    });
                    let seen = recorded_frame(&f, "reopen_ui", &json!("probe"));
                    writeln!(
                        pipe,
                        "{}",
                        json!({"op":"reopen_ack","reopen_id":seen["reopen_id"]})
                    )
                    .unwrap();
                    assert_eq!(probe.join().unwrap().0, 200);
                    let now =
                        expire_composer_reservation(&f, original[0]["signal_id"].as_str().unwrap());
                    hub.execute(
                        "UPDATE hub_signals SET created_ms=?",
                        &[json!(now - 1_800_001)],
                    )
                    .unwrap();
                    writeln!(
                        pipe,
                        "{}",
                        json!({"op":"reopen_ack","reopen_id":release["reopen_id"]})
                    )
                    .unwrap();
                }
                let lookup = recorded_frame(&f, "composer_result", &retry["request_id"]);
                if matches!(case, Recovered | Late) {
                    assert_eq!(lookup["signal_id"], receipt["signal_id"]);
                    if case == Late {
                        f.send(ui, receipt.clone());
                        assert_idle_directory_composer(&inspect(&f, ui));
                    }
                    f.send(ui, lookup);
                } else {
                    assert_eq!(lookup["outcome_unknown"], true, "{case:?}: {lookup}");
                    assert!(lookup["signal_id"].is_null());
                    f.send(ui, lookup);
                    let (again, _) = submit();
                    requests += 1;
                    assert_ne!(again["request_id"], retry["request_id"]);
                    assert_eq!(again["idempotency_key"], first["idempotency_key"]);
                    assert_eq!(again["reconcile_only"], true);
                    writeln!(pipe, "{again}").unwrap();
                    let failed = recorded_frame(&f, "composer_result", &again["request_id"]);
                    assert_eq!(failed["committed"], false);
                    assert!(failed["signal_id"].is_null());
                    f.send(ui, failed);
                }
            }
        }
        let settled = inspect(&f, ui);
        if matches!(case, Expired | Pruned | Pending | Legacy | Replaced) {
            assert_eq!(
                settled.directory("composer_input")["text"],
                "Approved",
                "{case:?}"
            );
            assert_eq!(settled["composer_open"], true);
            assert_eq!(render_state(&f, ui)["composer_reference"], Value::Null);
            if case == Replaced {
                assert_eq!(settled.directory("composer_input")["hidden"], true);
            }
            if case == Legacy {
                assert_eq!(settled.directory("composer_send")["enabled"], false);
            }
            if case == Expired {
                f.send(ui, receipt.clone());
                assert_idle_directory_composer(&inspect(&f, ui));
                assert_eq!(
                    render_state(&f, ui)["composer_reference"]["signal_id"],
                    receipt["signal_id"]
                );
            }
        } else {
            assert_idle_directory_composer(&settled);
            assert_eq!(
                render_state(&f, ui)["composer_reference"]["signal_id"],
                receipt["signal_id"]
            );
        }
        if !matches!(case, Pruned | Pending) {
            control(&f, ui, "composer_send");
            enter();
            inspect(&f, ui);
        }
        assert_eq!(
            f.frames_for(ui, "send_signal").count(),
            requests,
            "{case:?}"
        );
        assert_eq!(f.frames_for(ui, "ack_signals").count(), 0);
        assert_eq!(count(), 1, "{case:?}");
        assert_eq!(
            published(),
            if matches!(case, Pending | Pruned) {
                vec![]
            } else {
                original.clone()
            },
            "{case:?}"
        );
        assert_eq!(
            allocated(),
            if case == Pruned { vec![] } else { original },
            "{case:?}"
        );
    }
}

#[test]
fn composer_reply_retires_only_the_submitted_attempt_and_never_acks_a_replaced_listener() {
    let (f, ui) = ui_with_short_receipt_timeout();
    let mut frame = state();
    frame["composer_reconcile_only"] = json!(true);
    frame["hubs"][0]["authority_epoch"] = json!(1);
    frame["hubs"][0]["principal_id"] = json!("alice-id");
    send_ui_fixture(&f, ui, frame);
    control(&f, ui, "open_activity");
    let project = |listener: &str| {
        send_fixture(
            &f,
            ui,
            json!({"op":"directory","peers":[],"activity_filter":"me","activity":[{
            "hub":"personal","signal_id":"parent","listener_id":listener,"from_user":"bob","from_host_name":"laptop",
            "from_scoped_id":"personal:bob","target_harness":"human","target_title":"Inbox","message":"Review?",
            "created_at":"2030-01-01T00:00:00Z","unread":true,"can_reply":true}]}),
        );
    };
    project("inbox");
    control(&f, ui, "reader_reply:personal:parent");
    f.send(ui, json!({"op":"test_composer_input","value":"Approved"}));
    let submit = || {
        control(&f, ui, "composer_send");
        latest(&f, ui, "send_signal")
    };
    let expired = submit();
    wait(|| inspect(&f, ui).directory("composer_send")["enabled"] == true);
    let retry = submit();
    assert_eq!(expired["idempotency_key"], retry["idempotency_key"]);
    assert_ne!(expired["request_id"], retry["request_id"]);
    for frame in [
        json!({"op":"composer_result","ok":true,"request_id":expired["request_id"]}),
        json!({"op":"composer_result","source_op":"send_signal","ok":false,"committed":false,"outcome_unknown":false,"request_id":expired["request_id"]}),
        json!({"op":"state","source_op":"send_signal","request_id":retry["request_id"],"ok":true}),
    ] {
        f.send(ui, frame);
        assert_eq!(
            inspect(&f, ui).directory("composer_send")["text"],
            "Sending…"
        );
    }
    let mut current = retry;
    for mut frame in [
        json!({"op":"composer_result","ok":false,"committed":false,"outcome_unknown":false}),
        json!({"op":"composer_result","ok":false,"committed":true}),
        json!({"op":"composer_result","ok":true,"committed":false}),
        json!({"op":"composer_result","ok":true,"hub":"personal","signal_id":"work:other"}),
    ] {
        frame["request_id"] = current["request_id"].clone();
        f.send(ui, frame);
        let s = inspect(&f, ui);
        assert_eq!(s.directory("composer_input")["text"], "Approved");
        assert_eq!(s.directory("composer_send")["enabled"], true);
        assert_eq!(render_state(&f, ui)["composer_reference"], Value::Null);
        current = submit();
        assert_eq!(current["reconcile_only"], true);
        assert_eq!(current["idempotency_key"], expired["idempotency_key"]);
    }
    project("replacement");
    f.send(
        ui,
        json!({"op":"composer_result","request_id":current["request_id"],"ok":true}),
    );
    assert_eq!(inspect(&f, ui)["composer_open"], false);
    control(&f, ui, "reader_reply:personal:parent");
    f.send(
        ui,
        json!({"op":"test_composer_input","value":"Another reply"}),
    );
    let send = submit();
    f.send(ui, json!({"op":"composer_result","ok":true,"hub":"work","signal_id":"work:other","request_id":send["request_id"]}));
    assert_eq!(
        inspect(&f, ui).directory("composer_input")["text"],
        "Another reply"
    );
    assert_eq!(f.frames_for(ui, "ack_signals").count(), 0);
}

#[test]
fn listen_and_message_is_bound_to_search_filter_selection_and_authority() {
    for transition in [
        "none",
        "search",
        "filter",
        "selection",
        "authority",
        "settings draft",
        "composer draft",
        "marked composer",
    ] {
        let (f, p) = ui_fixture();
        let mut frame = state();
        frame["hubs"][0]["authority_epoch"] = json!(1);
        frame["settings"] = settings();
        frame["settings"]["host_name"] =
            json!({"effective":"Studio","configured":"Studio","os_default":"Studio"});
        let mut existing = peer("existing");
        existing["is_self_principal"] = json!(true);
        frame["remote_fleet_fixture"] = json!([existing]);
        send_ui_fixture(&f, p, frame.clone());
        control(&f, p, "open_directory");
        let candidate = |session: &str| {
            json!({"hub":"personal","harness":"fixture","harness_label":"Fixture",
            "session_id":session,"title":session,"cwd":"/workspace","repo":"acme/service","branch":"main","ready_to_listen":true,"needs_reload":false})
        };
        let publish = || {
            send_fixture(
                &f,
                p,
                json!({"op":"directory","peers":[],"local_candidates":[candidate("review"),candidate("build")]}),
            )
        };
        publish();
        let listen = || f.send(p, json!({"op":"test_directory_key","key":"shift-return"}));
        listen();
        listen();
        inspect(&f, p);
        assert_eq!(f.frames_for(p, "listen_session").count(), 1, "{transition}");
        let request = latest(&f, p, "listen_session");
        assert_eq!(request["session_id"], "review");
        match transition {
            "search" => {
                for query in ["review", ""] {
                    f.send(p, json!({"op":"test_directory_query","query":query}));
                    publish();
                }
            }
            "filter" => {
                for filter in ["mine", "all"] {
                    control(&f, p, &format!("dir_scope:{filter}"));
                    publish();
                }
            }
            "selection" => f.send(p, json!({"op":"test_directory_key","key":"down"})),
            "authority" => {
                frame["hubs"][0]["authority_epoch"] = json!(2);
                send_ui_fixture(&f, p, frame);
                publish();
            }
            "settings draft" => {
                control(&f, p, "open_settings");
                control(&f, p, "settings_tab:hubs");
                f.send(p, json!({"op":"test_focus_field","id":"host_name"}));
                input(&f, p, "host_name", "Untouched device name");
                assert_eq!(
                    inspect(&f, p).settings("host_name")["text"],
                    "Untouched device name"
                );
            }
            "composer draft" | "marked composer" => {
                control(&f, p, "message:remote:personal:existing");
                assert_eq!(inspect(&f, p)["composer_target"], "personal:existing");
                f.send(
                    p,
                    json!({"op":"test_focus_field","id":"composer_input","caret_only":true}),
                );
                if transition == "marked composer" {
                    f.send(
                        p,
                        json!({"op":"test_editor_marked","surface":"directory","value":"中"}),
                    );
                } else {
                    f.send(
                        p,
                        json!({"op":"test_composer_input","value":"An existing edit"}),
                    );
                }
            }
            _ => {}
        }
        let before = inspect(&f, p);
        assert_eq!(
            before["directory_selected_id"],
            if transition == "selection" {
                "candidate:personal:fixture:build"
            } else {
                "candidate:personal:fixture:review"
            },
            "{transition}"
        );
        f.send(p, json!({"op":"state","source_op":"listen_session","request_id":request["request_id"],
            "hub":"personal","ok":true,"committed":true,"scoped_id":"personal:review","display_address":"alice/fixture#abcd"}));
        let settled = inspect(&f, p);
        match transition {
            "none" | "settings draft" => {
                assert_eq!(
                    settled["composer_target"], "personal:review",
                    "{transition}"
                );
                assert_eq!(settled.directory("composer_send")["enabled"], true);
                if transition == "settings draft" {
                    assert_eq!(
                        settled.settings("host_name")["text"],
                        "Untouched device name"
                    );
                }
            }
            "composer draft" | "marked composer" => {
                assert_eq!(settled["composer_target"], "personal:existing");
                assert!(settled.directory("composer_error")["text"]
                    .as_str()
                    .unwrap()
                    .contains("current draft"));
                let editor = |s: &Value| {
                    s["field_editors"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|e| e["id"] == "composer_input")
                        .unwrap()
                        .clone()
                };
                assert_eq!(editor(&settled)["marked"], transition == "marked composer");
                for key in ["selection_location", "selection_length", "attached"] {
                    assert_eq!(
                        editor(&settled)[key],
                        editor(&before)[key],
                        "{transition}: {key}"
                    );
                }
                assert_eq!(
                    settled.directory("composer_input")["text"],
                    before.directory("composer_input")["text"]
                );
            }
            _ => assert_eq!(settled["composer_open"], false, "{transition}"),
        }
        assert_eq!(settled["pending_controls"], json!([]), "{transition}");
        assert_eq!(f.frames_for(p, "send_signal").count(), 0, "{transition}");
    }
}

#[test]
fn companion_decodes_complete_passive_listener_and_attachment_collections() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    frame["hubs"][0]["attachments"] = json!((0..129).map(|i| json!({"channel_id":format!("device-{i}"),"location":"device","display_name":format!("Device {i}"),"availability":"ACTIVE","is_local":false})).collect::<Vec<_>>());
    frame["listeners"] = json!((0..65)
        .map(|i| {
            let mut row = listener();
            for key in ["listener_id", "public_id", "scoped_id", "session_id"] {
                row[key] = json!(format!("node-{i}"));
            }
            row
        })
        .collect::<Vec<_>>());
    send_ui_fixture(&f, p, frame);
    assert_eq!(render_state(&f, p)["listeners"], 65);
    assert_eq!(inspect(&f, p)["hub_attachment_counts"]["personal"], 129);
}

#[test]
fn swift_decodes_daemon_fleet_after_host_name_and_directory_reference_commits() {
    let hub = Fixture::new(json!({}));
    let (_, port) = hub.hub();
    let url = format!("http://127.0.0.1:{port}");
    let remote = "remote-device";
    let enrolled: Value = ureq::post(&format!("{url}/v1/rpc"))
        .set("X-Cito-User", "alice")
        .send_json(json!({"op":"human_device_attach","params":{
            "channel_id":format!("{remote}:human"),"host_id":remote,"host_name":"Travel laptop",
            "binding_generation":1,"owner_token":"remote-binding"
        }}))
        .unwrap()
        .into_json()
        .unwrap();
    assert_eq!(enrolled["ok"], true, "{enrolled}");
    let node = &enrolled["result"]["record"]["listener_id"];

    let f = Fixture::new(
        json!({"default_hub":"work", "host_name":"Original name", "hubs":{
            "work":{"url":url,"authMode":"none"}, "local":{"url":"local://","enabled":false}
        }}),
    );
    f.recording_daemon();
    f.action_ok(json!({"op":"set_human_device","hub":"work","attach":true}));
    let local = f.rows("SELECT host_id FROM local_listeners WHERE hub='work' AND harness='human' AND status='ACTIVE'");
    let local_host = &local[0]["host_id"];
    assert_ne!(local_host, remote);

    let mut scoped_id = Value::Null;
    wait(|| {
        let directory = f.action_ok(json!({"op":"query_directory","hub":"work"}));
        if let Some(peer) = directory["peers"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|peer| {
                peer["listener_id"] == *node
                    && peer["attachments"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|a| a["host_id"] == remote)
            })
        {
            scoped_id = peer["scoped_id"].clone();
            true
        } else {
            false
        }
    });
    // Keep the menu open on the daemon so revision changes push full state.
    f.action_ok(json!({"op":"open_menu"}));
    let p = f.spawn(test_ui_binary(), &[], &[("CITO_UI_FLEET_WIRE_TRACE", "1")]);
    let round_trip = |op: &str, request_id: &str, action: Value| {
        let mut action = action;
        action["op"] = json!(op);
        action["request_id"] = json!(request_id);
        let receipt = f.action_ok(action);
        assert_eq!(receipt["op"], "state", "{receipt}");
        assert_eq!(receipt["source_op"], op);
        assert_eq!(receipt["request_id"], request_id);
        assert_eq!(receipt["ok"], true);
        assert_eq!(receipt["committed"], true);
        // The mutation settles before its passive projection. Relay both original
        // lines and require the latter to arrive without requesting a new snapshot.
        let mut projection = None;
        wait(|| {
            let wire = fs::read_to_string(f.home.join("ui-frames")).unwrap_or_default();
            let mut receipt_line = None;
            for line in wire
                .split_inclusive('\n')
                .filter(|line| line.ends_with('\n'))
            {
                let frame: Value = serde_json::from_str(line).unwrap();
                if frame["op"] == "state" && frame["request_id"] == request_id {
                    assert_eq!(frame["operation"], op);
                    assert_eq!(frame["source_op"], receipt["source_op"]);
                    assert_eq!(frame["committed"], receipt["committed"]);
                    assert!(frame["target"].is_object());
                    assert_eq!(frame["receipt_authority"], Value::Null);
                    receipt_line = Some(line);
                } else if frame["op"] == "state"
                    && frame["settings"]["host_name"]["configured"] == "New name"
                    && frame["fleet"].as_array().is_some_and(|fleet| {
                        fleet.iter().any(|row| {
                            row["host_id"] == remote
                                && row["listener_id"] == *node
                                && row["mru_rank"].is_number()
                                    == (op == "record_directory_reference")
                        })
                    })
                {
                    if let Some(receipt_line) = receipt_line {
                        f.send_raw(p, receipt_line.as_bytes());
                        f.send_raw(p, line.as_bytes());
                        projection = Some(frame);
                        return true;
                    }
                }
            }
            false
        });
        let trace_count = if op == "record_directory_reference" {
            2
        } else {
            1
        };
        render_state(&f, p); // In-order NDJSON barrier after Frame.read.
        let log = f.output(p, true);
        let traces: Vec<Value> = log
            .lines()
            .filter_map(|line| {
                let json = line.strip_prefix("cito-ui: fleet-wire ")?;
                Some(serde_json::from_str(json).unwrap())
            })
            .collect();
        let frame = projection.unwrap();
        assert_eq!(traces.len(), trace_count, "{log}\n{frame}");
        (frame, traces.into_iter().last().unwrap())
    };
    let (_, renamed) = round_trip("set_host_name", "rename", json!({"host_name":"New name"}));
    let (recorded_frame, copied) = round_trip(
        "record_directory_reference",
        "copy",
        json!({"scoped_id":scoped_id}),
    );
    let history = f.rows("SELECT scoped_id, last_referenced_at_ms FROM directory_mru");
    assert_eq!(history.len(), 1);
    assert_eq!(history[0]["scoped_id"], scoped_id);
    for trace in [&renamed, &copied] {
        let name = &trace["host_name"];
        assert_eq!(name["configured"], "New name");
        assert_eq!(name["environment"], f.env["CITO_HOST_NAME"]);
        assert_eq!(name["effective"], name["environment"]);
        assert_eq!(
            name["os_default"],
            cito_native::core::identity::os_host_name()
        );
        let fleet = trace["fleet"].as_array().unwrap();
        assert_eq!(fleet.len(), 2, "{fleet:?}");
        for (host, host_name, is_local) in [
            (local_host.clone(), &name["effective"], true),
            (json!(remote), &json!("Travel laptop"), false),
        ] {
            let entry = fleet.iter().find(|entry| entry["host_id"] == host).unwrap();
            assert_eq!(entry["listener_id"], *node);
            assert_eq!(entry["scoped_id"], scoped_id);
            assert_eq!(entry["host_name"], *host_name);
            assert_eq!(entry["listen_mode"], "manual");
            assert_eq!(entry["is_local"], is_local);
            assert_eq!(entry["can_message"], false); // Neither device is an Agent.
            assert_eq!(entry["can_stop"], false);
            assert_eq!(
                entry["attachments"],
                json!([{
                    "channel_id":format!("{}:human", host.as_str().unwrap()), "location":"device",
                    "host_id":host, "display_name":host_name,"availability":"ACTIVE","is_local":is_local
                }])
            );
            if trace == &copied {
                assert_eq!(
                    entry["last_referenced_at_ms"],
                    history[0]["last_referenced_at_ms"]
                );
                assert_eq!(entry["mru_rank"], 1);
            } else {
                assert!(entry.get("last_referenced_at_ms").is_none());
                assert!(entry.get("mru_rank").is_none());
            }
        }
    }
    assert_eq!(recorded_frame["settings"]["host_name"], copied["host_name"]);
}

#[test]
fn human_device_names_and_machine_supersession_reach_the_directory_cell() {
    let hub = Fixture::new(json!({}));
    let (_, port) = hub.hub();
    let url = format!("http://127.0.0.1:{port}");
    let mut f = Fixture::new(
        json!({"default_hub":"work","host_name":"Configured name","hubs":{
            "work":{"url":url,"authMode":"none"},"local":{"url":"local://","enabled":false}
        }}),
    );
    f.env
        .insert("CITO_HOST_NAME".into(), "Office override".into());
    let device = |op, host, name| {
        let receipt: Value = ureq::post(&format!("{url}/v1/rpc"))
            .set("X-Cito-User", "alice")
            .send_json(json!({"op":op,"params":{
                "channel_id":format!("{host}:human"),"host_id":host,
                "host_name":name,"os_host_name":"desktop.local",
                "binding_generation":1,"owner_token":host
            }}))
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(receipt["ok"], true, "{receipt}");
        receipt["result"]["record"].clone()
    };
    let mut cycle = RelayLoop::new(&f);
    f.action_ok(json!({"op":"set_human_device","hub":"work","attach":true}));
    let local = f.rows("SELECT host_id FROM local_listeners WHERE hub='work' AND harness='human' AND status='ACTIVE'");
    let local_host = local[0]["host_id"].as_str().unwrap();
    let old = device("human_device_attach", "retired", "Retired label");
    assert_eq!(
        old["channels"]["retired:human"]["os_host_name"],
        "desktop.local"
    );
    cycle.until(|s| s.menu("header").is_object());
    cycle.control("open_directory");
    let ui = cycle.ui;
    f.send(ui, json!({"op":"test_directory_query","query":"@alice"}));
    let before = cycle.until(|s| {
        s["directory_matched_count"] == 1
            && s["directory_selected_id"].as_str().is_some_and(|id| {
                s.directory(&format!("dir_meta:{id}"))["text"]
                    .as_str()
                    .is_some_and(|text| text.ends_with("Office override, Retired label"))
            })
    });
    let scoped = before["directory_selected_id"].as_str().unwrap();
    let meta = format!("dir_meta:{scoped}");

    // Changing the UUID-like host identity and friendly label does not change
    // the underlying machine. Preserve an interior suffix through both layers.
    let replacement = "studio.local.example.com.local";
    device("human_device_attach", "replacement", replacement);
    let settled = device("human_device_detach", "retired", "Retired label");
    assert_eq!(settled["listener_id"], old["listener_id"]);
    assert!(
        settled["channels"].get("retired:human").is_none(),
        "{settled}"
    );
    assert_eq!(settled["device_generation_fences"]["retired:human"], 1);
    assert_eq!(
        settled["channels"]["replacement:human"]["host_name"],
        replacement
    );
    assert_eq!(
        settled["channels"]["replacement:human"]["os_host_name"],
        "desktop.local"
    );

    f.send(ui, json!({"op":"test_open_panel","surface":"directory"}));
    let updated = cycle.until(|s| {
        s.directory(&meta)["text"]
            .as_str()
            .is_some_and(|text| text.ends_with("Office override, studio.local.example.com"))
    });
    assert_eq!(updated["directory_selected_id"], scoped);
    let frame = cycle
        .frames
        .iter()
        .rev()
        .find(|frame| frame["op"] == "directory" && frame["query"] == "@alice")
        .unwrap();
    let peer = &frame["peers"][0];
    assert_eq!(peer["scoped_id"], scoped);
    assert_eq!(peer["host_name"], "Office override");
    let attachments =
        cito_native::core::lease::attachments(&settled, local_host, cito_native::plugins::now_ms());
    assert_eq!(peer["attachments"], json!(attachments));
    assert_eq!(attachments.len(), 2);
    let remote = attachments
        .iter()
        .find(|a| a["host_id"] == "replacement")
        .unwrap();
    assert_eq!(remote["display_name"], replacement); // Swift, not Rust, stripped this suffix.
    let text = updated.directory(&meta)["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(text.matches("Office override").count(), 1);
    assert_eq!(text.matches("studio.local.example.com").count(), 1);
    assert!(!text.contains("Configured name") && !text.contains("Retired label"));
}

#[test]
fn attachment_dedup_uses_device_host_before_channel_and_hub_channel_before_host() {
    use cito_native::core::lease::attachments;

    let (f, p) = ui_fixture();
    let now = 100_000;
    let channels = json!({
        "legacy-route":{"host_id":"desktop","host_name":"Retained","state":"ACTIVE","updated_at_ms":1},
        "current-route":{"host_id":"desktop","host_name":"Active","state":"ACTIVE","updated_at_ms":now},
        "hub:alerts":{"host_id":"hub","display_name":"Alerts","state":"ACTIVE"},
        "hub:messages":{"host_id":"hub","display_name":"Messages","state":"ACTIVE"}
    });
    let project = |channels| attachments(&json!({"channels":channels}), "desktop", now);
    let expected = project(channels.clone())
        .into_iter()
        .map(|row| row["channel_id"].clone())
        .collect::<Vec<_>>();
    assert_eq!(expected, ["current-route", "hub:alerts", "hub:messages"]);
    // Project each route through the actual wire producer before merging the
    // candidates. A normal daemon frame has already deduplicated them and
    // therefore cannot detect a Swift regression in the choice of key.
    let mut candidates: Vec<_> = channels
        .as_object()
        .unwrap()
        .iter()
        .flat_map(|(id, channel)| project(json!({id:channel})))
        .collect();
    assert_eq!(candidates.len(), 4);
    for count in 1..=2 {
        f.send(
            p,
            json!({"op":"test_attachment_display","attachments":candidates}),
        );
        let mut response = String::new();
        wait(|| {
            response = f.output(p, true);
            response
                .lines()
                .filter(|line| line.starts_with("cito-ui: attachment-display "))
                .count()
                >= count
        });
        let payload = response
            .lines()
            .rev()
            .find_map(|line| line.strip_prefix("cito-ui: attachment-display "))
            .unwrap();
        let displayed: Vec<Value> = serde_json::from_str(payload).unwrap();
        assert_eq!(displayed, expected);
        candidates.reverse();
    }
}

#[test]
fn settings_refresh_scalars_and_channels_and_state_banners_redraw() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    let mut base = state_with_settings(cfg.clone());
    send_ui_fixture(&f, p, base.clone());
    f.send(p, json!({"op":"test_menu_open"}));
    let menu = render_state(&f, p);
    let mut warning = base.clone();
    warning["warning"] = json!("Connection is degraded.");
    send_ui_fixture(&f, p, warning);
    assert!(
        render_state(&f, p)["menu_rebuilds"].as_u64().unwrap()
            > menu["menu_rebuilds"].as_u64().unwrap()
    );
    assert!(!inspect(&f, p).menu("menu_error_row").is_null());

    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");
    assert!(!inspect(&f, p)
        .settings("settings_channel:channel")
        .is_null());
    let settings_before = render_state(&f, p);
    base["warning"] = json!("Refresh will retry shortly.");
    send_ui_fixture(&f, p, base.clone());
    assert!(
        render_state(&f, p)["settings_rebuilds"].as_u64().unwrap()
            > settings_before["settings_rebuilds"].as_u64().unwrap()
    );
    assert_eq!(
        inspect(&f, p).settings("settings_error_label")["text"],
        "Refresh will retry shortly."
    );
    control(&f, p, "dismiss_settings_error");

    cfg["channels"] = json!([]);
    cfg["hubs"][0]["human_paused"] = json!(true);
    cfg["hubs"][0]["status"] = json!("disconnected");
    cfg["channel_inventory_error"] = json!("Service unavailable.");
    cfg["launch_at_login"] = json!(true);
    f.send(p, json!({"op":"settings","settings":cfg}));
    let unavailable = inspect(&f, p);
    assert_eq!(
        unavailable.settings("channel_inventory_error")["text"],
        "Service unavailable."
    );
    assert_eq!(unavailable.settings("toggle_inbox")["text"], "Resume Inbox");
    assert!(unavailable.settings("settings_channel:channel").is_null());
    assert_eq!(unavailable["settings_launch_at_login"], true);

    cfg["channel_inventory_error"] = Value::Null;
    cfg["channels"] = base["settings"]["channels"].clone();
    cfg["hubs"][0]["human_paused"] = json!(false);
    base["settings"] = cfg;
    base.as_object_mut().unwrap().remove("warning");
    send_ui_fixture(&f, p, base);
    let fresh = inspect(&f, p);
    assert!(fresh.settings("channel_inventory_error").is_null());
    assert_eq!(fresh.settings("toggle_inbox")["text"], "Pause Inbox");
    assert!(!fresh.settings("settings_channel:channel").is_null());
}

#[test]
fn identical_channel_and_operation_diagnostics_keep_separate_owners() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["channel_inventory_error"] = json!("Inventory could not refresh.");
    cfg["channels"][0]["warning"] = json!(true);
    cfg["channels"][0]["detail"] = json!("Account needs attention.");
    open_settings(&f, p, &cfg, "channels");
    let mounted = inspect(&f, p);
    for id in [
        "channel_inventory_error",
        "inbox_control_summary",
        "settings_channel_detail:channel",
    ] {
        let text = &mounted.settings(id)["text"];
        assert!(text.as_str().is_some_and(|s| !s.is_empty()));
        send_ui_fixture(
            &f,
            p,
            json!({"op":"error","source_op":"set_launch_at_login","error":text}),
        );
        let view = inspect(&f, p);
        assert_eq!(view.settings(id)["text"], *text);
        assert_eq!(view.settings("settings_error_label")["text"], *text);
    }
    // The delivery summary is not evidence of an inventory read, even with identical copy.
    cfg["channel_inventory_error"] = mounted.settings("inbox_control_summary")["text"].clone();
    cfg["channels"][0]["warning"] = json!(false);
    send_ui_fixture(&f, p, json!({"op":"settings","settings":cfg}));
    let changed = inspect(&f, p);
    assert_eq!(
        changed.settings("channel_inventory_error")["text"],
        cfg["channel_inventory_error"]
    );
    assert_eq!(
        changed.settings("inbox_control_summary")["text"],
        cfg["channel_inventory_error"]
    );
    assert!(changed
        .settings("settings_channel_detail:channel")
        .is_null());
    assert_eq!(
        changed.settings("settings_error_label")["text"],
        "Account needs attention."
    );
}

#[test]
fn hub_only_disconnect_discards_only_its_submitted_gateway_draft() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["channels"][0]["configured"] = json!(true);
    cfg["channels"][0]["status"] = json!("ready");
    open_settings(&f, p, &cfg, "channels");
    control(&f, p, "edit_hub_service:channel");
    control(&f, p, "edit_user_channel:channel");
    for (key, value) in [
        ("secret", "Old gateway draft"),
        ("account", "Unsaved account"),
    ] {
        f.send(p, json!({"op":"test_settings_input","id":format!("channel_field:channel:{key}"),"value":value}));
    }
    let before = inspect(&f, p);
    assert_eq!(
        before.settings("channel_field:channel:account")["text"],
        "Unsaved account"
    );
    channel_menu(&f, p, "more_channel_service:channel", "Clear Service");
    assert_eq!(
        inspect(&f, p).settings("confirmation_accept")["text"],
        "Clear Service"
    );
    assert_eq!(f.frames_for(p, "disconnect_human_channel").count(), 0);
    control(&f, p, "confirmation_accept");
    confirm_channel_action(&f, p, "disconnect_human_channel");
    let after = inspect(&f, p);
    assert_eq!(after["pending_channel_resets"], json!([]));
    assert_eq!(
        after.settings("channel_field:channel:account")["text"],
        "Unsaved account"
    );
    assert!(after.settings("channel_field:channel:secret").is_null());
    control(&f, p, "edit_hub_service:channel");
    control(&f, p, "save_hub_service:channel");
    inspect(&f, p);
    let action = f.frames_for(p, "save_hub_service").next_back().unwrap();
    assert!(
        action["values"]["secret"].is_null(),
        "Cleared gateway draft must not be resubmitted"
    );
}

#[test]
fn channel_receipts_without_channel_ids_settle_resets_and_retire_only_committed_secrets() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["channels"][0]["configured"] = json!(true);
    cfg["channels"][0]["status"] = json!("ready");
    cfg["channels"][0]["fields"][0]["value"] = Value::Null;
    cfg["channels"][0]["fields"][1]["value"] = json!("saved");
    open_settings(&f, p, &cfg, "channels");
    let latest = |op: &str| f.frames_for(p, op).next_back().unwrap();
    let input = |key: &str, text: &str| {
        f.send(p, json!({"op":"test_settings_input","id":format!("channel_field:channel:{key}"),"value":text}))
    };
    control(&f, p, "edit_hub_service:channel");
    input("secret", "draft-token");
    control(&f, p, "save_hub_service:channel");
    inspect(&f, p);
    let request = latest("save_hub_service");
    f.send(p, json!({"op":"settings","action":"save_hub_service","request_id":request["request_id"],"committed":true}));
    let settled = inspect(&f, p);
    assert_eq!(settled["pending_channel_saves"], json!([]));
    assert!(!settled.settings("channel_field:channel:secret").is_null());
    control(&f, p, "save_hub_service:channel");
    inspect(&f, p);
    assert_eq!(latest("save_hub_service")["values"], json!({}));

    control(&f, p, "edit_user_channel:channel");
    input("account", "new draft");
    for fenced in [true, false] {
        let before = f.frames_for(p, "channel_unpair").count();
        channel_menu(&f, p, "more_channel:channel", "Unpair");
        assert_eq!(
            inspect(&f, p).settings("confirmation_accept")["text"],
            "Unpair"
        );
        assert_eq!(f.frames_for(p, "channel_unpair").count(), before);
        control(&f, p, "confirmation_accept");
        inspect(&f, p);
        let reset = latest("channel_unpair");
        f.send(p, json!({"op":"settings","action":"channel_unpair","request_id":reset["request_id"],"committed":true,"authority_changed":fenced}));
        let settled = inspect(&f, p);
        assert_eq!(settled["pending_channel_resets"], json!([]));
        let field = settled.settings("channel_field:channel:account");
        if fenced {
            assert_eq!(field["text"], "new draft");
        } else {
            assert!(field.is_null());
        }
    }
    control(&f, p, "edit_user_channel:channel");
    assert_eq!(
        inspect(&f, p).settings("channel_field:channel:account")["text"],
        "saved"
    );
}

#[test]
fn a_fenced_pair_receipt_settles_only_the_matching_control_without_copying() {
    let (f, p) = ui_fixture();
    open_settings(&f, p, &settings(), "channels");
    control(&f, p, "pair_channel:channel");
    inspect(&f, p);
    let action = f.frames_for(p, "channel_pair").next_back().unwrap();
    let id = action["request_id"].clone();
    let mut receipt = json!({"op":"settings","source_op":"channel_pair","channel_id":"channel","request_id":id,"hub":"work","authority_changed":true,"committed":true,"warning":"Hub changed."});
    send_ui_fixture(&f, p, receipt.clone());
    assert_eq!(inspect(&f, p)["pending_controls"], json!([id]));
    receipt["hub"] = action["hub"].clone();
    send_ui_fixture(&f, p, receipt);
    let settled = inspect(&f, p);
    assert_eq!(settled["pending_controls"], json!([]));
    assert_eq!(
        settled.settings("settings_error_label")["text"],
        "Hub changed."
    );
    f.send(p, json!({"op":"pair_code","hub":action["hub"],"channel_id":"channel","request_id":id,"pairing_command":"obsolete-command"}));
    let late = inspect(&f, p);
    assert_eq!(late["clipboard"], settled["clipboard"]);
    assert!(late.settings("pairing_instruction:channel").is_null());
}

#[test]
fn read_only_pairing_editor_can_select_and_copy_and_feedback_restores_full_width() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["channels"][0]["configured"] = json!(true);
    cfg["channels"][0]["status"] = json!("ready");
    cfg["channels"][0]["can_edit_personal"] = json!(false);
    open_settings(&f, p, &cfg, "channels");
    let ready = inspect(&f, p);
    assert_eq!(ready.settings("edit_user_channel:channel")["hidden"], true);
    assert_eq!(ready.settings("pair_channel:channel")["text"], "Re-pair…");
    control(&f, p, "pair_channel:channel");
    inspect(&f, p);
    let pair = f.frames_for(p, "channel_pair").next_back().unwrap();
    let instruction = "Open your account, then enter this code.\nCode: 123456";
    let command = format!("pair {}", "é".repeat(3000));
    let url = format!("https://id.example.com/pair?code={}", "a".repeat(6000));
    f.send(p, json!({"op":"pair_code","hub":"personal","channel_id":"channel","request_id":pair["request_id"],"instruction":instruction,"pairing_command":command,"pairing_url":url}));
    let copied = inspect(&f, p);
    assert_eq!(copied["clipboard"], command);
    assert!(copied.settings("open_pair_url:channel").is_object());
    let width = copied.settings("copy_pair_command:channel")["width"].clone();
    assert_eq!(
        copied.settings("copy_pair_command:channel")["text"],
        "✓ Copied"
    );
    f.send(
        p,
        json!({"op":"test_expire_copy_feedback","id":"copy_pair_command:channel"}),
    );
    let restored = inspect(&f, p);
    let copy = restored.settings("copy_pair_command:channel");
    assert_eq!(copy["width"], width);
    assert_eq!(copy["text"], "Copy Command");
    assert_eq!(copy["accessibility_label"], "Copy Command");

    f.send(
        p,
        json!({"op":"test_focus_field","id":"pairing_instruction:channel","caret_only":true}),
    );
    let editor = inspect(&f, p)["field_editors"][0].clone();
    assert_eq!(editor["id"], "pairing_instruction:channel");
    assert_eq!(editor["editable"], false);
    assert_eq!(editor["selection_length"], 0);
    for key in ["command-a", "command-c"] {
        f.send(p, json!({"op":"test_settings_key","key":key,"via":"panel"}));
    }
    let selected = inspect(&f, p);
    assert_eq!(
        selected["field_editors"][0]["selection_length"],
        instruction.len()
    );
    assert_eq!(selected["clipboard"], instruction);
    f.send(
        p,
        json!({"op":"test_settings_key","key":"command-x","via":"panel"}),
    );
    assert_eq!(
        inspect(&f, p).settings("pairing_instruction:channel")["text"],
        instruction
    );
}

#[test]
fn gateway_clear_only_bar_fits_and_new_channel_edits_remove_saved_feedback() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["channels"][0]["hub_ready"] = json!(false);
    cfg["channels"][0]["fields"][0]["hidden"] = json!(true);
    open_settings(&f, p, &cfg, "channels");
    let snapshot = inspect(&f, p);
    let more = snapshot.settings("more_channel_service:channel");
    let stratum = snapshot.settings("stratum_hub:channel");
    assert_eq!(more["enabled"], true);
    assert_eq!(more["x"], 12);
    assert!(
        more["y"].as_f64().unwrap() + more["height"].as_f64().unwrap()
            <= stratum["height"].as_f64().unwrap()
    );
    cfg["channels"][0]["hub_ready"] = json!(true);
    f.send(p, json!({"op":"settings","settings":cfg}));
    let input = |value| {
        f.send(
            p,
            json!({"op":"test_settings_input","id":"channel_field:channel:account","value":value}),
        )
    };
    input("first draft");
    control(&f, p, "save_channel:channel");
    inspect(&f, p);
    let saved = f.frames_for(p, "channel_save").next_back().unwrap();
    cfg["channels"][0]["fields"][1]["value"] = json!("first draft");
    f.send(p, json!({"op":"settings","settings":cfg,"ok":true,"source_op":"channel_save","request_id":saved["request_id"]}));
    let confirmed = inspect(&f, p);
    let button = |s: &Value| s.settings("save_channel:channel");
    assert_eq!(button(&confirmed)["text"], "✓ Saved");
    input("newer edit");
    let editing = inspect(&f, p);
    assert_eq!(button(&editing)["instance"], button(&confirmed)["instance"]);
    assert_eq!(button(&editing)["green"], false);
    assert_eq!(button(&editing)["text"], "Save");
    assert_eq!(button(&editing)["accessibility_label"], "Save");
    control(&f, p, "settings_tab:apps");
    control(&f, p, "settings_tab:channels");
    let remounted = inspect(&f, p);
    assert_eq!(button(&remounted)["text"], "Save");
    assert_eq!(
        remounted.settings("channel_field:channel:account")["text"],
        "newer edit"
    );
}

#[test]
fn channel_pair_without_prior_test_result_disables_immediately() {
    let (f, p) = ui_fixture();
    open_settings(&f, p, &settings(), "channels");
    let before = render_state(&f, p);
    control(&f, p, "pair_channel:channel");
    let pending = render_state(&f, p);
    assert!(
        pending["settings_rebuilds"].as_u64().unwrap()
            > before["settings_rebuilds"].as_u64().unwrap()
    );
    let s = inspect(&f, p);
    let button = s.settings("pair_channel:channel");
    assert_eq!(button["text"], "Pairing…");
    assert_eq!(button["enabled"], false);
    let count = f.frames_for(p, "channel_pair").count();
    assert_eq!(count, 1);
    control(&f, p, "pair_channel:channel");
    inspect(&f, p);
    assert_eq!(f.frames_for(p, "channel_pair").count(), count);
}

#[test]
fn menu_close_removes_inline_rename_without_a_background_frame() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    f.send(p, json!({"op":"test_menu_open"}));
    pick(&f, p, "more:personal:repo-abcdefghijkl", "rename");
    f.send(
        p,
        json!({"op":"test_focus_field","id":"rename_field:personal:repo-abcdefghijkl"}),
    );
    assert_eq!(render_state(&f, p)["mounted_rename"], true);
    f.send(p, json!({"op":"test_key_event","surface":"menu","character":"\r","key_code":36,"repeat":true}));
    assert_eq!(render_state(&f, p)["mounted_rename"], true);
    assert_eq!(f.frames_for(p, "rename_session").count(), 0);
    f.send(p, json!({"op":"test_menu_close"}));
    let closed = render_state(&f, p);
    assert_eq!(
        closed["mounted_rename"], false,
        "Close must remove the actual native field before any inspection flush"
    );
    f.send(p, json!({"op":"test_menu_open"}));
    let reopened = inspect(&f, p);
    assert!(reopened
        .menu("rename_field:personal:repo-abcdefghijkl")
        .is_null());
    assert!(reopened.menu("rename:personal:repo-abcdefghijkl").is_null());
    let overflow = reopened.menu("more:personal:repo-abcdefghijkl");
    assert_eq!(overflow["accessibility_role"], "AXMenuButton");
    assert_eq!(overflow.option("rename")["enabled"], true);
    assert!(f.frames_for(p, "rename_session").next().is_none());
}

#[test]
fn host_port_matching_receipt_settles_normalized_values_and_keeps_new_drafts() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["host_hub"]["enabled"] = json!(true);
    open_settings(&f, p, &cfg, "hubs");
    control(&f, p, "host_hub_options");
    f.send(
        p,
        json!({"op":"test_settings_input","id":"host_hub_port","value":" \n4291\t "}),
    );
    assert_eq!(
        inspect(&f, p).settings("apply_host_hub_port")["enabled"],
        false,
        "Whitespace around the existing port must remain unchanged"
    );
    for value in [" 4501 \n", "\t4502 "] {
        f.send(
            p,
            json!({"op":"test_settings_input","id":"host_hub_port","value":value}),
        );
        control(&f, p, "apply_host_hub_port");
        assert_eq!(
            inspect(&f, p).settings("apply_host_hub_port")["enabled"],
            false
        );
        let request = f.frames_for(p, "set_host_hub").next_back().unwrap();
        assert_eq!(request["port"], value.trim().parse::<u16>().unwrap());
        f.send(
            p,
            json!({"op":"settings","request_id":"unrelated","settings":cfg}),
        );
        assert_eq!(
            inspect(&f, p).settings("apply_host_hub_port")["enabled"],
            false
        );
        f.send(
            p,
            json!({"op":"test_settings_input","id":"host_hub_port","value":" 4600 "}),
        );
        // The daemon retains/normalizes to its old port; a matching receipt still settles.
        f.send(p, json!({"op":"settings","source_op":"set_host_hub","ok":true,"request_id":request["request_id"],"settings":cfg}));
        let s = inspect(&f, p);
        let apply = s.settings("apply_host_hub_port");
        assert_eq!(apply["text"], "Apply Port");
        assert_eq!(apply["enabled"], true);
        assert_eq!(s.settings("host_hub_port")["text"], " 4600 ");
    }
    // Sharing and access do not commit an unrelated port draft.
    f.send(
        p,
        json!({"op":"test_settings_input","id":"host_hub_port","value":" \t4700 "}),
    );
    f.send(p, json!({"op":"test_focus_field","id":"host_hub_port"}));
    for id in ["host_hub_auth:token", "toggle_host_hub"] {
        let before = f.frames_for(p, "set_host_hub").count();
        control(&f, p, id);
        control(&f, p, id);
        let focused = inspect(&f, p);
        assert_eq!(focused["settings_rebuild_deferred"], true);
        assert_eq!(f.frames_for(p, "set_host_hub").count(), before + 1);
        assert!(f
            .frames_for(p, "set_host_hub")
            .next_back()
            .unwrap()
            .get("port")
            .is_none());
        assert_eq!(focused.settings("host_hub_port")["text"], " \t4700 ");
    }
}

#[test]
fn every_settings_popover_entry_closes_it_and_advertises_shortcut() {
    for (id, tab) in [
        ("open_hub_settings:personal", "hubs"),
        ("empty_open_setup", "apps"),
        ("empty_open_channels", "channels"),
        ("open_settings", "apps"),
    ] {
        let (f, p) = ui_fixture();
        let mut frame = state();
        frame["listeners"] = json!([]);
        frame["settings"] = settings();
        send_ui_fixture(&f, p, frame);
        f.send(p, json!({"op":"test_menu_open"}));
        if id == "open_hub_settings:personal" {
            control(&f, p, "menu_hub_options");
        }
        let before = inspect(&f, p);
        assert_eq!(
            before.menu("open_settings")["accessibility_label"],
            "Settings"
        );
        assert_eq!(
            before.menu("open_settings")["tooltip"],
            "Settings (⌘, in Cito)"
        );
        assert!(before.menu("settings_shortcut_badge").is_null());
        assert!(!before.menu(id).is_null(), "{id}");
        control(&f, p, id);
        let after = inspect(&f, p);
        assert_eq!(before["popover_shown"], true, "{id}");
        assert_eq!(after["popover_shown"], false, "{id}");
        assert_eq!(f.frames_for(p, "close_menu").count(), 1, "{id}");
        assert_eq!(render_state(&f, p)["settings_open"], true);
        for candidate in ["apps", "channels", "hubs"] {
            assert_eq!(
                after.settings(&format!("settings_{candidate}_tab"))["hidden"],
                candidate != tab,
                "{id}: {candidate}"
            );
        }
    }
}

#[test]
fn local_key_monitor_accepts_only_exact_command_shortcuts() {
    let (f, p) = ui_fixture();
    let frame = state_with_settings(settings());
    send_ui_fixture(&f, p, frame);
    for (character, op) in [(",", "open_settings"), ("k", "open_directory")] {
        let count = || f.frames_for(p, op).count();
        let baseline = count();
        f.send(p, json!({"op":"test_menu_open"}));
        for modifiers in [
            json!([]),
            json!(["command", "shift"]),
            json!(["command", "option"]),
            json!(["command", "control"]),
        ] {
            f.send(
                p,
                json!({"op":"test_key_event","surface":"menu","character":character,"modifiers":modifiers}),
            );
            render_state(&f, p);
            assert_eq!(count(), baseline, "extra modifiers must not invoke {op}");
        }
        for modifiers in [json!(["command"]), json!(["command", "capsLock"])] {
            f.send(p, json!({"op":"test_menu_open"}));
            assert_eq!(inspect(&f, p)["popover_shown"], true);
            f.send(
                p,
                json!({"op":"test_key_event","surface":"menu","character":character,"modifiers":modifiers}),
            );
            let after = inspect(&f, p);
            assert_eq!(after["popover_shown"], false);
        }
        assert_eq!(
            count(),
            baseline + if op == "open_directory" { 1 } else { 2 }
        );
    }
}

pub(super) fn assert_compact_checkbox(checkbox: &Value) {
    assert_eq!(checkbox["native_button"], true);
    assert_eq!(checkbox["control_size"], 1); // NSControl.ControlSize.small
    assert_eq!(checkbox["font_size"], 11);
    assert_eq!(checkbox["accessibility_role"], "AXCheckBox");
    assert_eq!(checkbox["accepts_first_mouse"], false);
    assert_eq!(checkbox["switch_fits"], true, "{checkbox}");
    assert!(checkbox["width"].as_f64().unwrap() >= checkbox["intrinsic_width"].as_f64().unwrap());
}

#[test]
fn settings_checkbox_first_mouse_activates_without_changing_launch_preference() {
    let (f, p) = ui_fixture();
    open_settings(&f, p, &settings(), "apps");
    let id = "settings_launch_at_login";
    let button = inspect(&f, p).settings(id);
    assert_compact_checkbox(&button);
    assert_eq!(button["can_become_key_view"], true);
    f.send(p, json!({"op":"test_window_button_events","id":id}));
    wait(|| {
        f.output(p, true)
            .contains("window-button-event key-activation")
    });
    let output = f.output(p, true);
    let gestures: Vec<_> = output
        .lines()
        .filter_map(|line| line.strip_prefix("cito-ui: window-button-event "))
        .collect();
    assert_eq!(gestures, ["first-click false true 0", "key-activation 1"]);
    wait(|| f.frames_for(p, "set_launch_at_login").count() == 1);
    assert_eq!(latest(&f, p, "set_launch_at_login")["enabled"], true);
    assert_eq!(inspect(&f, p).settings(id)["accessibility_value"], 0);
}

#[test]
fn native_form_accessibility_checkbox_values_and_tab_navigation() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    open_settings(&f, p, &cfg, "hubs");
    let stopped = inspect(&f, p);
    assert_eq!(
        stopped.settings("settings_hubs_tab")["scroll_required"],
        false
    );
    assert!(stopped.settings("host_hub_trust_track").is_null());
    cfg["host_hub"]["enabled"] = json!(true);
    cfg["host_hub"]["running"] = json!(true);
    cfg["host_hub"]["lan_url"] = json!("http://192.168.1.10:4291");
    cfg["host_hub"]["tailscale_url"] = json!("http://100.64.0.10:4291");
    f.send(p, json!({"op":"settings","settings":cfg}));
    assert!(inspect(&f, p).settings("host_hub_options_pane").is_null());
    control(&f, p, "host_hub_options");
    assert_eq!(
        inspect(&f, p).settings("settings_hubs_tab")["scroll_required"],
        true
    );
    let host_trust = "host_hub_trust:untrusted";
    f.send(
        p,
        json!({"op":"test_control","id":host_trust,"focus_only":true}),
    );
    assert_eq!(inspect(&f, p).settings(host_trust)["focused"], true);
    control(&f, p, "host_hub_addr:lan");
    assert_eq!(inspect(&f, p).settings(host_trust)["focused"], true);
    control(&f, p, "open_add_hub");
    let s = inspect(&f, p);
    for (id, label) in [
        ("host_hub_port", "Host Hub port"),
        ("settings_hub_url", "Hub URL"),
        ("settings_hub_name", "Hub name"),
        ("settings_hub_user", "Hub username"),
    ] {
        assert_eq!(s.settings(id)["accessibility_label"], label, "{id}");
    }
    f.send(p, json!({"op":"test_focus_field","id":"settings_hub_url"}));
    f.send(p, json!({"op":"test_tab"}));
    let s = inspect(&f, p);
    assert_eq!(
        s["field_editors"][0]["id"],
        "settings_hub_name",
        "url={}; name={}; editors={}",
        s.settings("settings_hub_url"),
        s.settings("settings_hub_name"),
        s["field_editors"]
    );
    f.send(p, json!({"op":"test_tab","backward":true}));
    assert_eq!(inspect(&f, p)["field_editors"][0]["id"], "settings_hub_url");
    f.send(p, json!({"op":"test_end_editing"}));
    let trust = "settings_hub_trust:untrusted";
    f.send(p, json!({"op":"test_control","id":trust,"focus_only":true}));
    assert_eq!(inspect(&f, p).settings(trust)["focused"], true);
    for (mode, fields) in [
        (
            "token",
            vec![
                ("settings_hub_token", "Hub token"),
                ("settings_hub_user", "Hub username"),
            ],
        ),
        (
            "oidc",
            vec![
                ("settings_hub_issuer", "OIDC issuer URL"),
                ("settings_hub_client_id", "OIDC client ID"),
                ("settings_hub_redirect_port", "OIDC redirect port"),
            ],
        ),
    ] {
        control(&f, p, &format!("settings_hub_auth:{mode}"));
        let collapsed = inspect(&f, p);
        assert_eq!(collapsed.settings("add_hub_form")["height"], 284);
        assert_eq!(collapsed.settings(trust)["focused"], true);
        let auth = collapsed.settings("settings_hub_auth_track");
        let track = collapsed.settings("settings_hub_trust_track");
        assert_eq!(
            auth["y"].as_f64().unwrap() - track["y"].as_f64().unwrap(),
            32.0
        );
        assert_eq!(track["height"], 26);
        if mode == "oidc" {
            assert_eq!(
                collapsed.settings("manual_hub_oidc")["accessibility_label"],
                "▸ Configure OIDC settings manually…"
            );
            assert!(collapsed.settings("settings_hub_client_id").is_null());
            f.send(
                p,
                json!({"op":"test_focus_field","id":"settings_hub_client_id"}),
            );
            let expanded = inspect(&f, p);
            assert_eq!(expanded.settings("add_hub_form")["height"], 330);
            assert_eq!(expanded.settings("settings_hub_trust_track")["height"], 26);
            assert_eq!(expanded["field_editors"][0]["id"], "settings_hub_client_id");
            f.send(p, json!({"op":"test_end_editing"}));
        }
        let s = inspect(&f, p);
        for (id, label) in fields {
            assert_eq!(s.settings(id)["accessibility_label"], label);
        }
    }
    for enabled in [false, true] {
        cfg["launch_at_login"] = json!(enabled);
        f.send(p, json!({"op":"settings","settings":cfg}));
        let s = inspect(&f, p);
        let checkbox = s.settings("settings_launch_at_login");
        assert_eq!(checkbox["native_button"], true);
        assert_eq!(checkbox["can_become_key_view"], true);
        assert_eq!(checkbox["accessibility_role"], "AXCheckBox");
        assert_eq!(checkbox["accessibility_value"], u8::from(enabled));
        assert_eq!(checkbox["accessibility_label"], "Start Cito at Login");
    }
    control(&f, p, "settings_launch_at_login");
    inspect(&f, p);
    assert_eq!(latest(&f, p, "set_launch_at_login")["enabled"], false);

    control(&f, p, "settings_tab:apps");
    let trigger = "open_uninstall_confirm";
    f.send(p, json!({"op":"test_control","id":trigger,"drag":[false]}));
    let canceled = inspect(&f, p);
    assert!(canceled.settings("confirmation_sheet").is_null());
    assert_eq!(canceled.settings(trigger)["accepts_first_mouse"], false);
    assert_eq!(canceled.settings(trigger)["can_become_key_view"], true);
    assert_eq!(canceled.settings(trigger)["focused"], true);
    f.send(p, json!({"op":"test_tab","backward":true}));
    assert_eq!(inspect(&f, p).settings(trigger)["focused"], false);
    f.send(p, json!({"op":"test_tab"}));
    assert_eq!(inspect(&f, p).settings(trigger)["focused"], true);
    f.send(
        p,
        json!({"op":"test_settings_key","key":"space","via":"responder"}),
    );
    assert!(inspect(&f, p).settings("confirmation_sheet").is_object());
    control(&f, p, "confirmation_cancel");
    f.send(p, json!({"op":"test_settings_scroll","offset":0}));
    f.send(
        p,
        json!({"op":"test_control","id":trigger,"drag":[false,true]}),
    );
    for enabled in [false, true] {
        let checkbox = inspect(&f, p).settings("uninstall_purge_data");
        assert_eq!(checkbox["native_button"], true);
        assert_eq!(checkbox["accessibility_role"], "AXCheckBox");
        assert_eq!(checkbox["accessibility_value"], u8::from(enabled));
        assert_eq!(
            checkbox["accessibility_label"],
            "Also delete local data and Hub settings"
        );
        if !enabled {
            control(&f, p, "uninstall_purge_data");
        }
    }
    control(&f, p, "confirmation_cancel");
    control(&f, p, "settings_tab:channels");
    f.send(
        p,
        json!({"op":"test_focus_field","id":"channel_field:channel:account"}),
    );
    assert_eq!(
        inspect(&f, p).settings("channel_field:channel:account")["accessibility_label"],
        "Account"
    );
    f.send(p, json!({"op":"test_end_editing"}));
    control(&f, p, "edit_hub_service:channel");
    assert_eq!(
        inspect(&f, p).settings("channel_field:channel:secret")["accessibility_label"],
        "Secret"
    );
    f.send(p, json!({"op":"test_open_panel","surface":"directory"}));
    let s = inspect(&f, p);
    for (id, label) in [
        ("directory_search", "Search directory and activity"),
        ("composer_input", "Message"),
    ] {
        assert_eq!(s.directory(id)["accessibility_label"], label);
    }
    for panel in s["key_panels"].as_array().unwrap() {
        assert_eq!(panel["automatic_key_view_loop"], true);
    }
}

#[test]
fn app_check_pending_uses_checking_label_and_accessibility() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["apps"] = json!([{"id":"fixture","display_name":"Fixture","tier":"stable","installed":true,"configured":true,"status":"configured","detail":"Connected","paths":[]}]);
    open_settings(&f, p, &cfg, "apps");
    let maintenance = "app_maintenance:fixture";
    let status = "app_maintenance_feedback:fixture";
    let check = || {
        f.send(
            p,
            json!({"op":"test_settings_menu_command","id":maintenance,"title":"Check & Repair"}),
        )
    };
    let idle = inspect(&f, p).settings(maintenance);
    assert_eq!(idle["accessibility_label"], "Manage Fixture");
    assert_eq!(idle["accessibility_role"], "AXMenuButton");
    assert_eq!(idle["menu_titles"], json!(["Check & Repair", "Disconnect"]));
    check();
    let pending = inspect(&f, p);
    assert_eq!(pending.settings(status)["text"], "Checking…");
    assert_eq!(pending.settings(maintenance)["enabled"], false);
    let request = latest(&f, p, "setup_apply");
    send_ui_fixture(
        &f,
        p,
        json!({"op":"state","source_op":"setup_apply","request_id":request["request_id"],"committed":true,"ok":true}),
    );
    let unconfirmed = inspect(&f, p);
    assert!(unconfirmed.settings(status).is_null());
    assert_eq!(unconfirmed.settings(maintenance)["enabled"], true);
    check();
    let request = latest(&f, p, "setup_apply");
    f.send(p, json!({"op":"settings","source_op":"setup_apply","request_id":request["request_id"],"ok":true,"settings":cfg}));
    let checked = inspect(&f, p);
    assert_eq!(checked.settings(status)["text"], "✓ Checked");
    assert_eq!(checked.settings(maintenance)["enabled"], true);
}
