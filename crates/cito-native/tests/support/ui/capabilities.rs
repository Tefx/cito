use super::*;

// Managed ownership and a remote release are not available to the sandboxed
// daemon. Keep the producer's schema and installed version for these variants.
pub(super) fn update_fixture(
    base: &Value,
    owner: &str,
    state: &str,
    release: Option<&str>,
) -> Value {
    let mut update = base.clone();
    update["install_ownership"] = json!(owner);
    update["state"] = json!(state);
    update["progress"] = json!("idle");
    update["error"] = Value::Null;
    update["latest_version"] = json!(release);
    update["release_url"] = json!(
        release.map(|version| format!("https://github.com/Tefx/cito/releases/tag/v{version}"))
    );
    update["major_jump"] = json!(state == "confirmation_required");
    update
}

#[test]
fn inbox_management_approval_is_not_a_message_or_a_bulk_target() {
    let (f, ui) = ui_fixture();
    let mut snapshot = state();
    let authority = json!({"hub":"personal","instance":"slot-1","endpoint":"local://",
        "epoch":1,"principal_id":"alice","auth_mode":"none"});
    snapshot["hubs"][0]["action_authority"] = authority.clone();
    snapshot["hubs"][0]["can_manage_trust"] = json!(true);
    snapshot["hubs"][0]["established"] = json!(true);
    snapshot["unread_count"] = json!(1);
    let approval = json!({"hub":"personal","hub_authority":authority,
        "command":{"kind":"node","action":"rename","listener_id":"session","title":"Review"},
        "target":{"kind":"node","listener_id":"session","revision":1},"consequence":"Rename this session.",
        "settlement":{"approval_id":"approval-1","decision_status":"pending","execution_status":"not_executed",
            "grant_status":"unchanged","expires_at_ms":4102444800000_i64}});
    snapshot["pending_approvals"] = json!([approval]);
    send_ui_fixture(&f, ui, snapshot.clone());
    control(&f, ui, "open_activity");
    send_fixture(
        &f,
        ui,
        json!({"op":"directory","peers":[],"activity_total":1,"activity_unread_count":1,
        "activity_snapshot":"1:page","activity_bulk":{"version":1,"mark_read_snapshot":"read-only-messages",
        "clear_history_snapshot":"clear-only-messages","mark_read_count":1},"activity":[{"hub":"personal",
        "signal_id":"message","listener_id":"inbox","from_user":"bob","from_host_name":"desktop",
        "target_harness":"human","target_title":"Inbox","message":"Approve and Trust","unread":true,
        "created_at":"2030-01-01T00:00:00Z"}]}),
    );
    let inspect_inbox = || inspect(&f, ui);
    let mounted = inspect_inbox();
    assert!(mounted.directory("approval_untrusted_note").is_null());
    snapshot["pending_approvals"][0]["reason"] = json!("Review this change");
    send_ui_fixture(&f, ui, snapshot.clone());
    let updated = inspect_inbox();
    assert_eq!(
        updated.directory("approval_untrusted_note")["children"][1]["text"],
        "Review this change"
    );
    snapshot["pending_approvals"][0]["requester_title"] = json!("Review\nteam");
    send_ui_fixture(&f, ui, snapshot.clone());
    assert!(
        nodes(&inspect_inbox().directory("approval_card")["children"])
            .iter()
            .any(|label| label["text"] == "Requester: Review team")
    );
    assert_eq!(mounted.directory("approval_approve")["enabled"], true);
    assert_eq!(mounted.directory("message_reader")["hidden"], false);
    assert!(!nodes(&mounted.directory("message_reader")["children"])
        .iter()
        .any(|node| node["id"] == "approval_card"));
    assert!(nodes(&mounted.directory("inbox_approvals")["children"])
        .iter()
        .any(|node| node["id"] == "approval_card"));
    assert_eq!(
        mounted.directory("directory_summary")["text"],
        "1 message · 1 unread"
    );
    for (title, prefix) in [
        ("Mark All Read", "Mark 1 unread"),
        ("Clear History", "Remove 1 local history record"),
    ] {
        super::directory::directory_command(&f, ui, "activity_list_actions", title);
        let confirmation = inspect_inbox().directory("confirmation_sheet");
        assert!(confirmation["informative_text"]
            .as_str()
            .unwrap()
            .contains(prefix));
        control(&f, ui, "confirmation_cancel");
    }
    f.send(ui, json!({"op":"test_focus_field","id":"directory_table"}));
    f.send(
        ui,
        json!({"op":"test_key_event","character":"\u{7f}","key_code":51,"surface":"directory"}),
    );
    assert_eq!(
        inspect_inbox().directory("confirmation_sheet")["message_text"],
        "Remove unread message?"
    );
    control(&f, ui, "confirmation_cancel");
    control(&f, ui, "approval_approve");
    inspect_inbox(); // Synchronize with native control dispatch before examining the wire.
    let decision = f
        .frames_for(ui, "approval_decide")
        .last()
        .expect("approval decision");
    assert_eq!(decision["decision"], "approve");
    assert_eq!(decision["approval_id"], "approval-1");
    assert_eq!(
        inspect_inbox().directory("approval_approve")["enabled"],
        false
    );
    for op in [
        "ack_signals",
        "mark_activity_read",
        "clear_activity_history",
        "clear_activity_history_protected",
    ] {
        assert_eq!(f.frames_for(ui, op).count(), 0, "{op}");
    }
    for width in [600, 719, 720, 760] {
        f.send(
            ui,
            json!({"op":"test_resize_panel","width":width,"height":440}),
        );
        control(&f, ui, "activity_row:personal:message");
        let reader = inspect_inbox();
        assert_eq!(
            reader.directory("directory_scroll")["hidden"],
            width < 720,
            "{width}"
        );
        assert_eq!(reader.directory("message_reader")["hidden"], false);
        assert_eq!(reader.directory("inbox_approvals")["hidden"], false);
    }
    snapshot["pending_approvals"] = json!([]);
    send_ui_fixture(&f, ui, snapshot);
    let removed = inspect(&f, ui);
    assert_eq!(removed.directory("inbox_approvals")["hidden"], true);
    assert_eq!(
        removed.directory("directory_summary")["text"],
        "1 message · 1 unread"
    );
}

#[test]
fn inbox_bulk_uses_established_hubs_and_preserves_legacy_counts() {
    let host = Fixture::new(json!({}));
    let (_, port) = host.hub();
    let issuer = format!("http://127.0.0.1:{port}");
    let f = Fixture::new(json!({"default_hub":"local","hubs":{
        "local":{"url":"local://"},
        "work":{"url":issuer,"authMode":"oidc","issuer":issuer,"clientId":"client"}
    }}));
    f.recording_daemon();
    let snapshot = f.snapshot();
    let hub = |name| {
        snapshot["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|hub| hub["name"] == name)
            .unwrap()
    };
    assert_eq!(hub("local")["established"], true);
    let signed_out = hub("work");
    assert_eq!(signed_out["auth_mode"], "oidc");
    assert_eq!(signed_out["enabled"], true);
    assert_eq!(signed_out["principal_id"], "none#alice");
    assert_eq!(signed_out["established"], false);
    let ui = start(&f);
    f.send(ui, snapshot.clone());
    control(&f, ui, "open_activity");
    // Compare current and legacy count fields against the same real Hub projection.
    let mut page = json!({"op":"directory","peers":[],"activity":[],"activity_total":3,"activity_unread_count":3,
        "activity_bulk":{"version":1,"mark_read_snapshot":"eligible","mark_read_count":1,"skipped_unread_count":2}});
    send_fixture(&f, ui, page.clone());
    let list = inspect(&f, ui).directory("activity_list_actions");
    assert_eq!(list["options"][0]["enabled"], true);
    assert_eq!(list["options"][1]["enabled"], false);
    for help in [
        &list["tooltip"],
        &list["options"][1]["tooltip"],
        &list["options"][1]["accessibility_help"],
    ] {
        assert!(help
            .as_str()
            .unwrap()
            .contains("Select an active Hub or remove retained messages individually"));
    }
    let confirm = || {
        f.send(ui, json!({"op":"test_directory_menu_command","id":"activity_list_actions","title":"Mark All Read"}));
        let sheet = inspect(&f, ui).directory("confirmation_sheet");
        assert_eq!(sheet["message_text"], "Mark All Read?");
        assert_eq!(sheet["alert_style"], "informational");
        let detail = sheet["informative_text"].as_str().unwrap().to_owned();
        control(&f, ui, "confirmation_cancel");
        detail
    };
    let detail = confirm();
    assert!(detail.contains("local ("), "{detail}");
    assert!(!detail.contains("work ("), "{detail}");
    assert!(
        detail.contains("Mark 1 unread") && detail.contains("Skipped: 2 unread"),
        "{detail}"
    );
    page["activity_bulk"] = json!({"version":1,"skipped_unread_count":3});
    send_fixture(&f, ui, page.clone());
    let skipped = inspect(&f, ui).directory("activity_list_actions");
    assert_eq!(skipped["enabled"], false);
    for item in skipped["options"].as_array().unwrap() {
        assert_eq!(item["enabled"], false);
        assert!(item["accessibility_help"]
            .as_str()
            .unwrap()
            .contains("3 unread on inactive Hubs"));
    }
    assert!(skipped["tooltip"]
        .as_str()
        .unwrap()
        .contains("mark retained messages read individually"));
    page["activity_bulk"] = json!({"version":1,"mark_read_snapshot":"wrong-authority","mark_read_count":1,
        "mark_read_accounts":[{"hub":"work","user":"alice","principal_id":signed_out["principal_id"]}]});
    send_fixture(&f, ui, page.clone());
    assert_eq!(
        inspect(&f, ui).directory("activity_list_actions")["options"][0]["enabled"],
        false
    );
    page["activity_bulk"] = json!({"version":1,"mark_read_snapshot":"legacy"});
    send_fixture(&f, ui, page);
    let legacy = confirm();
    assert!(
        legacy.contains("Mark 3 unread") && !legacy.contains("Skipped:"),
        "{legacy}"
    );
    assert_eq!(f.frames_for(ui, "mark_activity_read").count(), 0);

    // Retained history from an earlier sign-in is a real local row, even
    // though this live OIDC Hub has not established an account.
    let store = f.db("state.sqlite");
    let principal = format!("{issuer}#alice");
    store.execute("INSERT INTO local_listeners(hub,listener_id,principal_id,hub_url,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status) VALUES('work','inbox',?,?,'alice','device','desktop','human','default','','Inbox','','self','ACTIVE')", &[json!(principal),json!(issuer)]).unwrap();
    store.execute("INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,held_reason,hub_url,principal_id) VALUES('work','retained','inbox',1,1,'bob','desktop','Review','Ready','now',1,'STORED_PASSIVE','fenced_before_dispatch',?,?)", &[json!(issuer),json!(principal)]).unwrap();
    control(&f, ui, "act_filter:all");
    let page = f.action_ok(settlement::latest(&f, ui, "query_directory"));
    let row = &page["activity"][0];
    assert_eq!(row["signal_id"], "retained");
    assert!(row["row_generation"].is_string());
    assert_eq!(page["activity_bulk"]["skipped_unread_count"], 1);
    assert!(page["activity_bulk"]["mark_read_snapshot"].is_null());
    f.send(ui, page.clone());
    let key = super::directory::received_key(row);
    let mark = format!("mark_read_activity:{key}");
    assert_eq!(inspect(&f, ui).directory(&mark)["enabled"], true);
    control(&f, ui, &mark);
    let ack = settlement::latest(&f, ui, "ack_signals");
    assert_eq!(ack["hub"], "work");
    assert_eq!(ack["signal_id"], "retained");
    assert_eq!(ack["expected_row_generation"], row["row_generation"]);
    f.action_ok(ack);
    f.send(ui, f.snapshot());
    let settled = f.action_ok(settlement::latest(&f, ui, "query_directory"));
    assert_ne!(settled["request_id"], page["request_id"]);
    assert_eq!(settled["activity_total"], 1);
    assert_eq!(settled["unread_count"], 0);
    f.send(ui, settled);
    assert!(inspect(&f, ui).directory(&mark).is_null());
    assert_eq!(f.frames_for(ui, "clear_activity_history").count(), 0);
}

#[test]
fn global_shortcut_projects_committed_choices_and_runtime_conflict_separately() {
    let (f, ui) = ui_fixture();
    f.recording_daemon();
    let commit = |action: &Value| {
        f.action_ok(action.clone());
        let mut receipt = None;
        wait(|| {
            receipt = ui_frames(&f).into_iter().find(|frame| {
                frame["source_op"] == "set_global_shortcut"
                    && frame["request_id"] == action["request_id"]
                    && frame["committed"] == true
            });
            receipt.is_some()
        });
        f.send(ui, receipt.unwrap());
    };
    let project = || {
        let mut frame = state_with_settings(settings());
        frame["global_shortcut"] = f.snapshot()["global_shortcut"].clone();
        send_ui_fixture(&f, ui, frame);
        inspect(&f, ui)
    };
    project();
    control(&f, ui, "open_settings");
    let default = inspect(&f, ui);
    assert_eq!(
        default.settings("global_shortcut_status")["text"],
        "Default · ⌃⌥K"
    );
    assert_eq!(default.settings("reset_global_shortcut")["hidden"], true);
    assert_eq!(
        default.menu("open_directory")["tooltip"],
        "Quick Search (⌘K in Cito · ⌃⌥K anywhere)"
    );

    let key = |character: &str, key_code: u16, modifiers: &[&str]| {
        f.send(ui, json!({"op":"test_key_event","surface":"settings","character":character,"key_code":key_code,"modifiers":modifiers}));
        inspect(&f, ui)
    };
    control(&f, ui, "record_global_shortcut");
    // A non-ANSI layout can put logical K on a different physical key.
    for (character, code) in [("k", 38), ("x", 40)] {
        let rejected = key(character, code, &["command"]);
        assert_eq!(
            rejected.settings("global_shortcut_status")["text"],
            "⌘K is reserved for Directory in Cito."
        );
        assert_eq!(
            rejected.settings("record_global_shortcut")["text"],
            "Recording…"
        );
    }
    assert_eq!(
        key(" ", 49, &[]).settings("global_shortcut_status")["text"],
        "Use a key with Command, Option, or Control."
    );
    let cancelled = key("\u{1b}", 53, &[]);
    assert_eq!(
        cancelled.settings("record_global_shortcut")["text"],
        default.settings("record_global_shortcut")["text"]
    );
    assert_eq!(
        cancelled["active_global_shortcut"],
        default["active_global_shortcut"]
    );
    assert_eq!(f.frames_for(ui, "set_global_shortcut").count(), 0);
    for tab in ["channels", "hubs"] {
        control(&f, ui, "record_global_shortcut");
        assert_eq!(
            key(" ", 49, &[]).settings("record_global_shortcut")["text"],
            "Recording…"
        );
        control(&f, ui, &format!("settings_tab:{tab}"));
        assert_eq!(inspect(&f, ui)["settings_tab"], tab);
        control(&f, ui, "settings_tab:apps");
        let returned = key("j", 38, &["control", "option"]);
        assert_eq!(
            returned.settings("record_global_shortcut")["text"],
            default.settings("record_global_shortcut")["text"]
        );
        assert_eq!(
            returned.settings("global_shortcut_status")["text"],
            default.settings("global_shortcut_status")["text"]
        );
        assert_eq!(f.frames_for(ui, "set_global_shortcut").count(), 0);
    }
    control(&f, ui, "record_global_shortcut");
    f.send(ui, json!({"op":"test_key_event","surface":"settings","character":"j","key_code":38,"modifiers":["shift"]}));
    assert_eq!(
        inspect(&f, ui).settings("global_shortcut_status")["text"],
        "Use a key with Command, Option, or Control."
    );
    assert_eq!(f.frames_for(ui, "set_global_shortcut").count(), 0);
    f.send(ui, json!({"op":"test_key_event","surface":"settings","character":"j","key_code":38,"modifiers":["control","option"],"repeat":true}));
    assert_eq!(
        inspect(&f, ui).settings("record_global_shortcut")["text"],
        "Recording…"
    );
    assert_eq!(f.frames_for(ui, "set_global_shortcut").count(), 0);
    f.send(ui, json!({"op":"test_shortcut_ime","preedit":"入力"}));
    wait(|| {
        f.output(ui, true)
            .contains("shortcut-ime marked=true consumed=false recording=true")
    });
    assert_eq!(f.frames_for(ui, "set_global_shortcut").count(), 0);

    f.send(ui, json!({"op":"test_key_event","surface":"settings","character":"j","key_code":38,"modifiers":["control","option"]}));
    let save = super::settlement::latest(&f, ui, "set_global_shortcut");
    assert_eq!(
        save["global_shortcut"],
        json!({"key_code":38,"modifiers":6144})
    );
    assert_eq!(
        inspect(&f, ui).settings("global_shortcut_status")["text"],
        "Default · ⌃⌥K"
    );
    let pending = inspect(&f, ui);
    for id in [
        "record_global_shortcut",
        "clear_global_shortcut",
        "reset_global_shortcut",
        "open_uninstall_confirm",
    ] {
        assert_eq!(pending.settings(id)["enabled"], false, "{id}");
        control(&f, ui, id);
    }
    assert_eq!(f.frames_for(ui, "set_global_shortcut").count(), 1);
    commit(&save);
    assert_eq!(project()["active_global_shortcut"], "⌃⌥J");

    f.send(
        ui,
        json!({"op":"test_unavailable_global_shortcut","key_code":40,"carbon_modifiers":6144}),
    );
    let action_count = f.frames_for(ui, "set_global_shortcut").count();
    control(&f, ui, "reset_global_shortcut");
    let conflicted = inspect(&f, ui);
    assert_eq!(conflicted["active_global_shortcut"], "⌃⌥J");
    assert_eq!(
        f.frames_for(ui, "set_global_shortcut").count(),
        action_count
    );
    assert_eq!(
        conflicted.settings("global_shortcut_status")["text"],
        "⌃⌥K is unavailable. Choose another shortcut."
    );
    assert_eq!(
        conflicted.menu("open_directory")["tooltip"],
        "Quick Search (⌘K in Cito · ⌃⌥J anywhere)"
    );
    assert_eq!(
        conflicted.settings("reset_global_shortcut")["enabled"],
        true
    );
    assert_eq!(f.snapshot()["global_shortcut"], save["global_shortcut"]);

    // Drive the label resolver directly as well: a synthetic empty key event
    // cannot override the host's actual Latin keyboard layout.
    for (code, layout, label) in [
        (38, Some("é"), "É"),
        (38, Some("界"), "J"),
        (38, None, "J"),
        (49, None, "Space"),
    ] {
        let prior = f.output(ui, true).len();
        f.send(
            ui,
            json!({"op":"test_shortcut_key_label","key_code":code,"layout_characters":layout}),
        );
        wait(|| {
            f.output(ui, true)[prior..]
                .lines()
                .any(|line| line == format!("cito-ui: shortcut-key-label {code}: {label}"))
        });
    }

    let space_and_navigation = [
        (49, "Space"),
        (36, "↩"),
        (76, "↩"),
        (48, "⇥"),
        (51, "⌫"),
        (117, "⌦"),
        (123, "←"),
        (124, "→"),
        (125, "↓"),
        (126, "↑"),
    ];
    let functions = [
        122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111, 105, 107, 113, 106, 64, 79, 80, 90,
    ];
    let chords = space_and_navigation
        .into_iter()
        .map(|(code, label)| (code, label.to_owned()))
        .chain(
            functions
                .into_iter()
                .enumerate()
                .map(|(i, code)| (code, format!("F{}", i + 1))),
        );
    for (code, label) in chords {
        control(&f, ui, "record_global_shortcut");
        // Control/dead-key events need not have printable event characters.
        key("", code, &["control"]);
        let action = f.frames_for(ui, "set_global_shortcut").next_back().unwrap();
        assert_eq!(
            action["global_shortcut"],
            json!({"key_code":code,"modifiers":4096})
        );
        commit(&action);
        let committed = project();
        assert_eq!(committed["active_global_shortcut"], format!("⌃{label}"));
    }

    control(&f, ui, "clear_global_shortcut");
    let clear = super::settlement::latest(&f, ui, "set_global_shortcut");
    assert_eq!(clear["global_shortcut"], "disabled");
    commit(&clear);
    let disabled = project();
    assert_eq!(
        disabled.settings("global_shortcut_status")["text"],
        "Disabled · Off"
    );
    assert_eq!(disabled.settings("clear_global_shortcut")["enabled"], false);
    assert_eq!(
        disabled.settings("record_global_shortcut")["text"],
        "Record…"
    );
    assert_eq!(
        disabled.menu("open_directory")["tooltip"],
        "Quick Search (⌘K in Cito · Global shortcut off)"
    );

    f.send(ui, json!({"op":"test_unavailable_global_shortcut"}));
    control(&f, ui, "reset_global_shortcut");
    let reset = super::settlement::latest(&f, ui, "set_global_shortcut");
    assert_eq!(reset["global_shortcut"], "default");
    commit(&reset);
    assert_eq!(f.snapshot()["global_shortcut"], "default");
    let restored = project();
    assert_eq!(restored["active_global_shortcut"], "⌃⌥K");
    assert_eq!(
        restored.settings("global_shortcut_status")["text"],
        "Default · ⌃⌥K"
    );
    assert_eq!(
        restored.menu("open_directory")["tooltip"],
        "Quick Search (⌘K in Cito · ⌃⌥K anywhere)"
    );
    control(&f, ui, "open_uninstall_confirm");
    control(&f, ui, "confirmation_accept");
    let disconnect = super::settlement::latest(&f, ui, "setup_disconnect_all");
    let pending_disconnect = inspect(&f, ui);
    for id in [
        "setup_app:codex",
        "app_maintenance:pi",
        "open_uninstall_confirm",
        "record_global_shortcut",
        "clear_global_shortcut",
        "reset_global_shortcut",
    ] {
        assert_eq!(pending_disconnect.settings(id)["enabled"], false, "{id}");
    }
    f.send(ui, json!({"op":"error","source_op":"setup_disconnect_all","request_id":disconnect["request_id"],"error":"Disconnect rolled back"}));
    let settled = inspect(&f, ui);
    assert_eq!(settled.settings("setup_app:codex")["enabled"], true);
    assert_eq!(settled.settings("record_global_shortcut")["enabled"], true);
}

#[test]
fn hovered_quick_search_tracks_live_shortcuts_and_purge_receipts() {
    let (f, ui) = ui_fixture();
    f.recording_daemon();
    let mut frame = state_with_settings(settings());
    frame["global_shortcut"] = f.snapshot()["global_shortcut"].clone();
    send_ui_fixture(&f, ui, frame);
    control(&f, ui, "open_settings");
    let id = "open_directory";
    let hover = || {
        f.send(ui, json!({"op":"test_menu_open"}));
        f.send(ui, json!({"op":"test_hover","id":id,"hovered":true}));
        let before = inspect(&f, ui);
        assert_eq!(before["popover_shown"], true);
        assert_eq!(before.menu(id)["hovered"], true);
        before
    };
    let assert_help = |before: &Value, shortcut: &str| {
        let current = inspect(&f, ui);
        assert_eq!(current["popover_shown"], true);
        assert_eq!(current["rebuilds"], before["rebuilds"]);
        for key in ["instance", "x", "y", "width", "height", "hovered"] {
            assert_eq!(
                current.menu(id)[key],
                before.menu(id)[key],
                "{shortcut}: {key}"
            );
        }
        assert_eq!(
            current.menu(id)["tooltip"],
            format!("Quick Search (⌘K in Cito · {shortcut})")
        );
    };
    let before = hover();
    assert_help(&before, "⌃⌥K anywhere");
    for (choice, help) in [
        (json!({"key_code":38,"modifiers":6144}), "⌃⌥J anywhere"),
        (json!("disabled"), "Global shortcut off"),
        (json!("default"), "⌃⌥K anywhere"),
    ] {
        f.action_ok(json!({"op":"set_global_shortcut","global_shortcut":choice}));
        f.send(ui, f.snapshot());
        assert_help(&before, help);
    }
    f.send(ui, json!({"op":"test_menu_close"}));
    control(&f, ui, "clear_global_shortcut");
    let mut rejected = super::settlement::latest(&f, ui, "set_global_shortcut");
    let before = hover();
    assert_help(&before, "Global shortcut off");
    // A daemon rejection exercises the matching rollback, not a passive replay.
    rejected["global_shortcut"] = json!("invalid");
    let (status, _) = f.action(rejected.clone());
    assert_eq!(status, 400);
    let receipt = |action: &Value| {
        let find = || {
            ui_frames(&f).into_iter().find(|frame| {
                frame["source_op"] == action["op"] && frame["request_id"] == action["request_id"]
            })
        };
        wait(|| find().is_some());
        find().unwrap()
    };
    f.send(ui, receipt(&rejected));
    assert_help(&before, "⌃⌥K anywhere");

    f.send(ui, json!({"op":"test_menu_close"}));
    control(&f, ui, "open_uninstall_confirm");
    control(&f, ui, "uninstall_purge_data");
    control(&f, ui, "confirmation_accept");
    let purge = super::settlement::latest(&f, ui, "setup_disconnect_all");
    assert_eq!(purge["purge_data"], true);
    let before = hover();
    assert_help(&before, "⌃⌥K anywhere");
    f.action_ok(purge.clone());
    let settled = receipt(&purge);
    assert_eq!(settled["committed"], true);
    f.send(ui, settled);
    assert_help(&before, "Global shortcut off");
    f.send(ui, f.snapshot());
    assert_help(&before, "Global shortcut off");
}

fn channels(f: &Fixture, ui: usize, cfg: &Value) -> Value {
    f.send(ui, json!({"op":"settings","settings":cfg}));
    control(f, ui, "settings_tab:channels");
    inspect(f, ui)
}

#[test]
fn native_channel_inventory_status_reaches_the_mounted_settings_hub() {
    let (f, p) = ui_fixture();
    f.recording_daemon();
    f.send(p, f.snapshot());
    f.send(p, json!({"op":"test_open_panel","surface":"settings"}));
    let open = super::settlement::latest(&f, p, "open_settings");
    let previous = ui_frames(&f).len();
    f.action_ok(open.clone());
    let mut receipt = None;
    wait(|| {
        receipt = ui_frames(&f).into_iter().skip(previous).find(|frame| {
            frame["op"] == "settings"
                && frame["settings"]["settings_hub"] == open["hub"]
                && frame["settings"]["channel_inventory_status"].is_string()
        });
        receipt.is_some()
    });
    let receipt = receipt.unwrap();
    let hub = receipt["settings"]["settings_hub"].as_str().unwrap();
    f.send(p, receipt.clone());
    f.send(p, json!({"op":"test_settings_key","key":"command-2"}));
    assert_eq!(
        super::lazy_rendering::render_state(&f, p)["channel_inventory_status"][hub],
        receipt["settings"]["channel_inventory_status"]
    );
    assert!(inspect_mounted(&f, p)
        .settings("settings_channels_tab")
        .is_object());
}

#[test]
fn this_mac_attachment_uses_the_daemon_binding_without_changing_inbox_pause() {
    use super::settlement::latest;

    let mut f = Fixture::new(json!({}));
    f.env.remove("CITO_HOST_NAME");
    let p = start(&f);
    f.recording_daemon();
    let local = |state: &Value| {
        state["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|hub| hub["name"] == "local")
            .unwrap()
            .clone()
    };
    let initial = f.snapshot();
    let hub = local(&initial);
    assert_eq!(hub["this_mac_human"]["state"], "attached");
    f.send(p, initial);
    f.send(p, json!({"op":"test_open_panel","surface":"settings"}));
    control(&f, p, "settings_tab:hubs");
    let detach =
        json!({"op":"test_set_human_device","hub":"local","attach":false,"invoker":"open_add_hub"});
    f.send(p, detach.clone());
    let sheet = inspect(&f, p);
    assert_eq!(
        sheet.settings("confirmation_accept")["text"],
        "Detach This Mac"
    );
    assert_eq!(f.frames_for(p, "set_human_device").count(), 0);

    // An independent daemon update must retain the exact native confirmation.
    f.action_ok(json!({"op":"set_host_name","host_name":"New device name"}));
    let renamed = f.snapshot();
    assert_eq!(
        renamed["settings"]["host_name"]["effective"],
        "New device name"
    );
    f.send(p, renamed);
    let updated = inspect_mounted(&f, p);
    for id in ["confirmation_accept", "open_add_hub"] {
        assert_eq!(
            updated.settings(id)["instance"],
            sheet.settings(id)["instance"]
        );
    }
    f.send(p, json!({"op":"test_settings_key","key":"escape"}));
    let cancelled = inspect(&f, p);
    assert!(cancelled.settings("confirmation_accept").is_null());
    assert_eq!(cancelled.settings("open_add_hub")["focused"], true);
    assert_eq!(f.frames_for(p, "set_human_device").count(), 0);

    f.send(p, detach.clone());
    control(&f, p, "confirmation_accept");
    let outgoing = latest(&f, p, "set_human_device");
    assert_eq!(outgoing["expected_authority"], hub["action_authority"]);
    assert_eq!(
        outgoing["expected_binding"],
        hub["this_mac_human"]["binding"]
    );
    f.action_ok(outgoing.clone());
    let terminal = || {
        ui_frames(&f).into_iter().find(|frame| {
            frame["request_id"] == outgoing["request_id"] && frame["target"]["attach"] == false
        })
    };
    wait(|| terminal().is_some());
    let terminal = terminal().unwrap();
    let detached = f.snapshot();
    assert_eq!(local(&detached)["this_mac_human"]["state"], "detached");
    assert_eq!(local(&detached)["human_paused"], hub["human_paused"]);

    // A receipt with the same request but a different slot instance cannot settle it.
    let mut wrong = terminal.clone();
    let mut replacement = wrong["receipt_authority"].clone();
    replacement["instance"] = json!("replacement");
    wrong["origin_authority"] = replacement;
    wrong["authority_changed"] = json!(true);
    f.send(p, wrong);
    assert_eq!(
        inspect_mounted(&f, p)["pending_controls"],
        json!([outgoing["request_id"]])
    );
    f.send(p, terminal);
    assert_eq!(inspect_mounted(&f, p)["pending_controls"], json!([]));
    f.send(p, detached);
    f.send(p, detach);
    assert!(inspect(&f, p).settings("confirmation_accept").is_null());
    assert_eq!(f.frames_for(p, "set_human_device").count(), 1);

    let daemon_device_action = |attach: bool| {
        let hub = local(&f.snapshot());
        f.action_ok(json!({"op":"set_human_device","hub":"local","attach":attach,
            "expected_authority":hub["action_authority"], "expected_binding":hub["this_mac_human"]["binding"]}));
    };
    daemon_device_action(true);
    f.send(p, f.snapshot());
    f.send(
        p,
        json!({"op":"test_set_human_device","hub":"local","attach":false}),
    );
    assert!(inspect(&f, p).settings("confirmation_accept").is_object());
    daemon_device_action(false);
    f.send(p, f.snapshot());
    let stale = inspect_mounted(&f, p);
    assert!(stale.settings("confirmation_accept").is_null());
    assert!(stale.settings("settings_error_label")["text"]
        .as_str()
        .unwrap()
        .contains("attachment changed"));
    assert_eq!(f.frames_for(p, "set_human_device").count(), 1);
}

#[test]
fn v48_non_admin_channel_authority_and_gateway_health() {
    let (f, ui) = ui_fixture();
    f.send(ui, state());
    control(&f, ui, "open_settings");
    let mut cfg = settings();
    cfg["channels"][0]["can_configure_hub"] = json!(false);
    cfg["channels"][0]["can_clear_hub"] = json!(false);
    cfg["channels"][0]["can_unpair"] = json!(false);
    cfg["channels"][0]["hub_ready"] = json!(false);
    cfg["channels"][0]["status"] = json!("not_configured");
    cfg["channels"][0]["fields"][0]["hidden"] = json!(true);
    let hidden = channels(&f, ui, &cfg);
    assert!(hidden.settings("settings_channel:channel").is_null());
    assert_eq!(
        hidden.settings("channels_managed_notice")["text"],
        "Not yet enabled by Hub administrator"
    );
    // A retained personal value cannot grant Unpair, but the Hub can grant it
    // even after clearing the shared gateway and without exposing field values.
    cfg["channels"][0]["enabled"] = json!(false);
    cfg["channels"][0]["fields"][1]["configured"] = json!(true);
    cfg["channels"][0]["fields"][1]["value"] = json!("saved-room");
    assert!(channels(&f, ui, &cfg)
        .settings("settings_channel:channel")
        .is_null());
    cfg["channels"][0]["fields"][1]["configured"] = json!(false);
    cfg["channels"][0]["fields"][1]["value"] = Value::Null;
    cfg["channels"][0]["can_unpair"] = json!(true);
    let after_clear = channels(&f, ui, &cfg);
    assert!(!after_clear.settings("settings_channel:channel").is_null());
    assert_eq!(
        after_clear.settings("more_channel:channel")["hidden"],
        false
    );
    assert_eq!(
        after_clear.settings("more_channel:channel")["enabled"],
        true
    );
    assert!(after_clear.settings("save_channel:channel").is_null());
    assert_eq!(after_clear.settings("test_channel:channel")["hidden"], true);
    cfg["channels"][0]["can_unpair"] = json!(false);
    cfg["channel_inventory_status"] = json!("error");
    cfg["channel_inventory_error"] = json!("Service unavailable");
    assert!(channels(&f, ui, &cfg)
        .settings("channels_managed_notice")
        .is_null());
    cfg["channel_inventory_error"] = Value::Null;
    cfg["channel_inventory_status"] = json!("current");
    cfg["channels"][0]["hub_ready"] = json!(true);
    cfg["channels"][0]["enabled"] = json!(true);
    cfg["channels"][0]["service_label"] = json!("@example_service");
    cfg["channels"][0]["inbound_mode"] = json!("outbound_only");
    for status in ["hub_ready", "ready", "paused"] {
        cfg["channels"][0]["status"] = json!(status);
        cfg["channels"][0]["configured"] = json!(status != "hub_ready");
        cfg["channels"][0]["fields"][1]["value"] = json!("room");
        let s = channels(&f, ui, &cfg);
        assert_eq!(
            s.settings("stratum_hub_title:channel")["text"],
            "@example_service · Alerts only"
        );
        assert!(s.settings("edit_hub_service:channel").is_null());
        assert!(s.settings("clear_channel_service:channel").is_null());
        assert!(s.settings("channel_delivery_mode_track:channel").is_null());
        if status == "hub_ready" {
            assert_eq!(
                s.settings("stratum_user_title:channel")["text"],
                "Personal Account (@alice)"
            );
        }
    }
    // Gateway health is independent of pairing status and administrator access.
    cfg["channels"][0]["warning"] = json!(true);
    cfg["channels"][0]["error_origin"] = json!("hub");
    cfg["channels"][0]["detail"] = json!("Gateway token needs attention.");
    let readonly = channels(&f, ui, &cfg);
    assert_eq!(
        readonly.settings("settings_channel_detail:channel")["text"],
        "Gateway token needs attention."
    );
    assert_eq!(
        readonly.settings("stratum_hub_status:channel")["text"],
        "Service needs attention"
    );
    assert!(readonly.settings("edit_hub_service:channel").is_null());
    assert!(readonly.settings("clear_channel_service:channel").is_null());
    cfg["channels"][0]["can_configure_hub"] = json!(true);
    cfg["channels"][0]["can_clear_hub"] = json!(true);
    cfg["channels"][0]["can_unpair"] = json!(true);
    cfg["channels"][0]["fields"][0]["hidden"] = json!(false);
    cfg["channel_inventory_status"] = json!("error");
    cfg["channel_inventory_error"] = json!("Inventory refresh failed");
    let stale = channels(&f, ui, &cfg);
    for id in [
        "edit_hub_service:channel",
        "toggle_channel:channel",
        "more_channel:channel",
        "test_channel:channel",
        "edit_user_channel:channel",
    ] {
        assert_eq!(stale.settings(id)["enabled"], false, "{id}");
    }
    cfg["channel_inventory_error"] = Value::Null;
    cfg["channel_inventory_status"] = json!("current");
    assert_eq!(
        channels(&f, ui, &cfg).settings("edit_hub_service:channel")["enabled"],
        true
    );
    control(&f, ui, "edit_hub_service:channel");
    super::settings_channels::channel_menu(&f, ui, "more_channel_service:channel", "Clear Service");
    let sheet = inspect(&f, ui).settings("confirmation_sheet");
    assert_eq!(
        sheet["message_text"],
        "Clear Service: Human Channel on personal?"
    );
    assert!(sheet["informative_text"]
        .as_str()
        .unwrap()
        .contains("Personal bindings are kept"));
    assert_eq!(f.frames_for(ui, "disconnect_human_channel").count(), 0);
    cfg["channels"][0]["service_identity"] = json!("new-service");
    channels(&f, ui, &cfg);
    control(&f, ui, "confirmation_accept");
    inspect(&f, ui);
    assert_eq!(f.frames_for(ui, "disconnect_human_channel").count(), 0);
    super::settings_channels::channel_menu(&f, ui, "more_channel_service:channel", "Clear Service");
    control(&f, ui, "confirmation_accept");
    inspect(&f, ui);
    let action = f.frames_for(ui, "disconnect_human_channel").next().unwrap();
    assert_eq!(action["reset_hub"], true);
    assert_eq!(action["reset_user"], false);
    assert_eq!(
        action["expected_authority"],
        cfg["channels"][0]["channel_authority"]
    );
    assert_eq!(action["expected_service_identity"], "new-service");
    confirm_channel_action(&f, ui, "disconnect_human_channel");
    let controls = inspect(&f, ui);
    assert!(controls.settings("toggle_inbox")["tooltip"]
        .as_str()
        .unwrap()
        .contains("all devices and external channels"));
    assert!(controls.settings("toggle_channel:channel")["tooltip"]
        .as_str()
        .unwrap()
        .contains("your personal destination only"));
    super::settings_channels::channel_menu(&f, ui, "more_channel:channel", "Unpair");
    assert!(
        inspect(&f, ui).settings("confirmation_sheet")["informative_text"]
            .as_str()
            .unwrap()
            .contains("other accounts are not changed")
    );
    control(&f, ui, "confirmation_accept");
    let unpair = super::settlement::latest(&f, ui, "channel_unpair");
    assert_eq!(unpair["expected_authority"], action["expected_authority"]);
    assert_eq!(unpair["expected_service_identity"], "new-service");
    assert_eq!(unpair["reset_hub"], false);
    assert_eq!(unpair["reset_user"], true);
}

#[test]
fn v48_personal_form_requires_every_required_value_and_explicit_edit_authority() {
    let (f, ui) = ui_fixture();
    f.send(ui, state());
    control(&f, ui, "open_settings");
    let mut cfg = settings();
    cfg["channels"][0]["has_hub_service"] = json!(false);
    let mut second = cfg["channels"][0]["fields"][1].clone();
    second["key"] = json!("destination");
    second["label"] = json!("Destination");
    cfg["channels"][0]["fields"] = json!([cfg["channels"][0]["fields"][1], second]);
    let s = channels(&f, ui, &cfg);
    assert!(s.settings("stratum_hub:channel").is_null());
    for (account, destination, enabled) in [
        ("42", "", false),
        ("42", "room", true),
        (" ", "room", false),
    ] {
        for (key, value) in [("account", account), ("destination", destination)] {
            f.send(ui, json!({"op":"test_settings_input","id":format!("channel_field:channel:{key}"),"value":value}));
        }
        assert_eq!(
            inspect(&f, ui).settings("test_channel:channel")["enabled"],
            enabled
        );
    }
    cfg["channels"][0]["configured"] = json!(true);
    cfg["channels"][0]["can_edit_personal"] = json!(false);
    let s = channels(&f, ui, &cfg);
    assert!(
        s.settings("edit_user_channel:channel")["hidden"] == true
            || s.settings("edit_user_channel:channel").is_null()
    );
    assert!(s.settings("save_channel:channel").is_null());
}

#[test]
fn v48_team_controls_use_authoritative_capabilities_and_directory_identity() {
    let (f, ui) = ui_fixture();
    let mut frame = state();
    frame["hubs"][0]["auto_listen"] = json!(true);
    frame["hubs"][0]["capabilities"] = json!({"status":"degraded","auth_valid":true,"rpc_status":"ready","sse_live":false,"observation_current":false});
    // Unknown status/auth strings remain usable projections, not dropped frames.
    frame["hubs"][0]["status"] = json!("recovering");
    frame["hubs"][0]["auth_mode"] = json!("custom");
    frame["listeners"][0]["is_self_principal"] = json!(false);
    frame["listeners"][0]["harness"] = json!("human");
    frame["listeners"][0]["display_address"] = json!("@bob");
    frame["listeners"][0]["user"] = json!("bob");
    send_ui_fixture(&f, ui, frame.clone());
    control(&f, ui, "open_directory");
    let loading = inspect(&f, ui);
    let id = "dir_title:personal:repo-abcdefghijkl";
    assert!(loading.directory(id).is_null());
    assert_eq!(
        loading.directory("directory_loading")["text"],
        "Loading Directory…"
    );
    let mut result = peer("repo-abcdefghijkl");
    result["harness"] = json!("human");
    result["display_address"] = json!("@bob");
    send_fixture(&f, ui, json!({"op":"directory","peers":[result]}));
    assert_eq!(inspect(&f, ui).directory(id)["text"], "@bob");
    frame["hubs"][0]["status"] = json!("connected");
    frame["hubs"][0]["auth_mode"] = json!("oidc");
    frame["listeners"][0] = listener();
    send_ui_fixture(&f, ui, frame.clone());
    pick(&f, ui, "menu_hub_picker", "work");
    pick(&f, ui, "menu_hub_picker", "personal");
    for (status, allowed, scope_allowed) in [
        ("connected", false, false),
        ("auth_required", true, false),
        ("disconnected", true, true),
    ] {
        frame["hubs"][0]["status"] = json!(status);
        for key in ["can_pin", "can_rename", "can_stop"] {
            frame["listeners"][0][key] = json!(allowed);
        }
        frame["listeners"][0]["can_set_scope"] = json!(scope_allowed);
        send_ui_fixture(&f, ui, frame.clone());
        let s = inspect(&f, ui);
        let overflow = s.menu("more:personal:repo-abcdefghijkl");
        assert_eq!(overflow.option("copy")["enabled"], true);
        for (command, expected) in [
            ("pin", allowed),
            ("rename", allowed),
            ("stop", allowed),
            ("self", scope_allowed),
            ("workspace", scope_allowed),
        ] {
            let item = match command {
                "self" | "workspace" => overflow.option("Visibility").option(command),
                _ => overflow.option(command),
            };
            if expected {
                assert_eq!(item["enabled"], true, "{command} · {status}");
            } else {
                assert!(item.is_null(), "{command} · {status}");
            }
        }
        assert_eq!(s.menu("session:personal:repo-abcdefghijkl")["height"], 46);
    }
    frame["hubs"][0]["supports_workspace_scope"] = json!(false);
    send_ui_fixture(&f, ui, frame);
    let final_state = inspect(&f, ui);
    let overflow = final_state.menu("more:personal:repo-abcdefghijkl");
    assert!(overflow.option("Visibility").is_null());
    assert!(overflow.option("self").is_null());
    assert!(overflow.option("workspace").is_null());
}

#[test]
fn v48_host_hub_and_nonconnected_drawers_gate_only_projected_affordances() {
    let (f, ui) = ui_fixture();
    let mut frame = state();
    let mut cfg = settings();
    for status in [
        "connecting",
        "auth_required",
        "disconnected",
        "unreachable",
        "error",
    ] {
        frame["hubs"][0]["status"] = json!(status);
        frame["hubs"][0]["can_login"] = json!(true);
        cfg["hubs"][0]["can_login"] = json!(true);
        frame["settings"] = cfg.clone();
        send_ui_fixture(&f, ui, frame.clone());
        let s = inspect(&f, ui);
        assert_eq!(
            s.menu("open_hub_settings:personal").is_null(),
            status == "connecting",
            "{status}"
        );
    }
    control(&f, ui, "open_settings");
    control(&f, ui, "settings_tab:hubs");
    control(&f, ui, "host_hub_options");
    for (mode, token, enabled, running) in [
        ("none", "retained", true, true),
        ("token", "", true, true),
        ("token", "secret", true, false),
        ("token", "secret", false, false),
        ("token", "secret", true, true),
    ] {
        cfg["host_hub"]["auth_mode"] = json!(mode);
        cfg["host_hub"]["token"] = json!(token);
        cfg["host_hub"]["enabled"] = json!(enabled);
        cfg["host_hub"]["running"] = json!(running);
        cfg["host_hub"]["error"] = json!("Sharing stopped");
        f.send(ui, json!({"op":"settings","settings":cfg}));
        let s = inspect(&f, ui);
        if !enabled {
            assert!(s.settings("host_hub_options_pane").is_null());
            control(&f, ui, "host_hub_options");
        }
        let expanded = inspect(&f, ui);
        assert_eq!(
            expanded.settings("copy_host_hub_token")["hidden"],
            mode != "token" || token.is_empty()
        );
        let invite = s.settings("copy_hub_invite");
        assert_eq!(invite.is_null(), !enabled && !running);
        if !invite.is_null() {
            assert_eq!(invite["enabled"], enabled && running);
        }
        assert!(!s.settings("login_hub:personal").is_null());
    }
    cfg["hubs"][0]["can_login"] = json!(false);
    f.send(ui, json!({"op":"settings","settings":cfg}));
    assert!(inspect(&f, ui).settings("login_hub:personal").is_null());
}

#[test]
fn candidate_readiness_counts_and_listen_actions_share_one_predicate() {
    let (f, ui) = ui_fixture();
    for (index, pid_bound, endpoint, reload, open) in [
        (0, true, None, false, false),
        (1, true, Some(42), false, true),
        (2, false, None, false, true),
        (3, true, None, true, true),
        (4, true, None, true, true),
    ] {
        let mut frame = state();
        let harness = format!("provider{index}");
        frame["hubs"][0]["auto_listen"] = json!(true);
        frame["harnesses"][0]["id"] = json!(harness);
        frame["harnesses"][0]["pid_bound"] = json!(pid_bound);
        if index == 4 {
            frame["harnesses"][0]["reload_command"] = json!("/refresh");
        }
        frame["available"] = json!([{"harness":harness,"session_id":"candidate","title":"Review","cwd":"/tmp","endpoint_pid":endpoint,"needs_reload":reload,"reload_hint":"Reopen the session to connect"}]);
        f.send(ui, frame);
        if index == 0 {
            control(&f, ui, "toggle_available");
        }
        let s = inspect(&f, ui);
        assert_eq!(
            s.menu(&format!("toggle_group:{harness}"))["text"],
            format!("Fixture · 1 {}", if open { "open" } else { "recent" })
        );
        assert!(s
            .menu(&format!("candidate:{harness}:candidate"))
            .is_object());
        if reload {
            assert_eq!(
                s.menu(&format!("candidate_hint:{harness}:candidate"))["text"],
                "Reopen the session to connect"
            );
            assert_eq!(
                s.menu(&format!("reload:{harness}:candidate")).is_object(),
                index == 4
            );
            assert!(s.menu(&format!("listen:{harness}:candidate")).is_null());
        } else {
            assert_eq!(
                s.menu(&format!("listen:{harness}:candidate"))["enabled"],
                open
            );
        }
    }
}

#[test]
fn v48_failed_destructive_receipts_preserve_drafts_and_newer_intent() {
    let (f, ui) = ui_fixture();
    let mut frame = state();
    let mut cfg = settings();
    cfg["channels"][0]["configured"] = json!(true);
    cfg["channels"][0]["status"] = json!("ready");
    cfg["channels"][0]["fields"][1]["value"] = json!("saved");
    frame["settings"] = cfg;
    f.send(ui, frame);
    control(&f, ui, "open_settings");
    control(&f, ui, "settings_tab:channels");
    control(&f, ui, "edit_user_channel:channel");
    f.send(
        ui,
        json!({"op":"test_settings_input","id":"channel_field:channel:account","value":"draft"}),
    );
    for (ok, value) in [(false, "draft"), (true, "newer")] {
        let before = f.frames_for(ui, "channel_unpair").count();
        super::settings_channels::channel_menu(&f, ui, "more_channel:channel", "Unpair");
        assert_eq!(
            inspect(&f, ui).settings("confirmation_accept")["text"],
            "Unpair"
        );
        assert_eq!(f.frames_for(ui, "channel_unpair").count(), before);
        control(&f, ui, "confirmation_accept");
        inspect(&f, ui);
        let request = f.frames_for(ui, "channel_unpair").next_back().unwrap();
        if ok {
            f.send(ui, json!({"op":"test_settings_input","id":"channel_field:channel:account","value":value}));
        }
        f.send(ui, json!({"op":if ok {"settings"} else {"error"},"ok":ok,"committed":ok,"source_op":"channel_unpair","request_id":request["request_id"],"hub":request["hub"],"channel_id":"channel","error_code":if ok {Value::Null} else {json!("CHANNEL_AUTHORITY_MISMATCH")},"error":if ok {Value::Null} else {json!("Review the current channel and try again.")}}));
        let settled = inspect(&f, ui);
        if !ok {
            assert_eq!(settled.settings("more_channel:channel")["enabled"], true);
            assert!(settled.settings("settings_error_label")["text"]
                .as_str()
                .unwrap()
                .contains("Review the current channel"));
        }
        assert_eq!(
            settled.settings("channel_field:channel:account")["text"],
            value
        );
    }
}

#[test]
fn v48_centered_channel_bars_bound_long_summaries_and_expanded_controls() {
    let (f, ui) = ui_fixture();
    let mut frame = state();
    // The inbox is hosted remotely; this Mac has no Human listener.
    frame["hubs"][0]["human_listener_id"] = json!("inbox");
    frame["hubs"][0]["human_can_set_scope"] = json!(true);
    frame["hubs"][0]["attachments"] = json!([{"channel_id":"hub:channel","location":"hub","display_name":"Shared Messenger Channel","availability":"ACTIVE","is_local":false}]);
    frame["hubs"][0]["human_state_status"] = json!("current");
    let mut cfg = settings();
    cfg["channels"][0]["configured"] = json!(true);
    cfg["channels"][0]["status"] = json!("ready");
    cfg["channels"][0]["fields"][1]["value"] = json!("room");
    cfg["hubs"][0]["human_state_status"] = json!("current");
    cfg["hubs"][0]["human_listener_id"] = json!("inbox");
    cfg["hubs"][0]["auth_mode"] = json!("oidc");
    cfg["hubs"][0]["human_can_set_scope"] = json!(true);
    cfg["hubs"][0]["supports_workspace_scope"] = json!(true);
    cfg["hubs"][0]["attachments"] = frame["hubs"][0]["attachments"].clone();
    frame["settings"] = cfg.clone();
    for paused in [false, true] {
        frame["hubs"][0]["human_paused"] = json!(paused);
        frame["settings"]["hubs"][0]["human_paused"] = json!(paused);
        f.send(ui, frame.clone());
        control(&f, ui, "open_settings");
        control(&f, ui, "settings_tab:channels");
        let s = inspect(&f, ui);
        let bar = s.settings("inbox_control_bar");
        let height = bar["height"].as_f64().unwrap();
        assert_eq!(height, 50.0);
        assert_eq!(bar["border_width"], 1);
        assert_eq!(bar["radius"], 10);
        let mid_y = |n: &Value| n["y"].as_f64().unwrap() + n["height"].as_f64().unwrap() / 2.0;
        let trailing: Vec<_> = ["toggle_inbox", "scope:inbox"]
            .into_iter()
            .map(|id| s.settings(id))
            .collect();
        let min_x = trailing
            .iter()
            .map(|n| n["x"].as_f64().unwrap())
            .fold(f64::INFINITY, f64::min);
        for action in trailing {
            assert!((mid_y(&action) - height / 2.0).abs() <= 1.5);
        }
        let inbox_summary = s.settings("inbox_control_summary");
        assert_eq!(inbox_summary["wraps"], false);
        assert_eq!(inbox_summary["maximum_lines"], 1);
        for id in ["inbox_control_title", "inbox_control_summary"] {
            let label = s.settings(id);
            assert!(label["x"].as_f64().unwrap() + label["width"].as_f64().unwrap() <= min_x - 8.0);
        }
        let badge = s.settings("settings_channel_badge:channel");
        let status = s.settings("settings_channel_status:channel");
        assert!((mid_y(&badge) - mid_y(&status)).abs() <= 1.0);
        let summary = s.settings("channel_summary:channel");
        let trailing_top = [
            "test_channel:channel",
            "toggle_channel:channel",
            "edit_user_channel:channel",
            "more_channel:channel",
        ]
        .into_iter()
        .map(|id| s.settings(id))
        .filter(|n| !n.is_null() && n["hidden"] != true)
        .map(|n| n["y"].as_f64().unwrap() + n["height"].as_f64().unwrap())
        .fold(f64::NEG_INFINITY, f64::max);
        assert!(trailing_top.is_finite());
        assert!(summary["y"].as_f64().unwrap() >= trailing_top + 4.0);
        assert_eq!(summary["x"], 12);
        let stratum = s.settings("stratum_user:channel");
        assert_eq!(
            summary["width"].as_f64().unwrap(),
            stratum["width"].as_f64().unwrap() - 24.0
        );
        assert!(stratum["height"].as_f64().unwrap() < 368.0);
    }
    // An open-settings receipt can observe a different inbox than the last state.
    cfg["hubs"][0]["user"] = json!("bob");
    cfg["hubs"][0]["human_listener_id"] = json!("new-inbox");
    cfg["hubs"][0]["human_scope"] = json!("workspace");
    cfg["hubs"][0]["human_control_revision"] = json!(9);
    cfg["hubs"][0]["human_availability"] = json!("ACTIVE");
    cfg["hubs"][0]["attachments"] = json!([{"channel_id":"hub:alerts","location":"hub","display_name":"Alerts","availability":"ACTIVE","is_local":false}]);
    f.send(
        ui,
        json!({"op":"settings","source_op":"open_settings","settings":cfg}),
    );
    let refreshed = inspect(&f, ui);
    assert_eq!(
        refreshed.settings("inbox_control_title")["text"],
        "Inbox · @bob"
    );
    assert_eq!(
        refreshed.settings("inbox_control_summary")["text"],
        "Alerts · Activity"
    );
    let scope = refreshed.settings("scope:new-inbox");
    assert_eq!(scope["text"], "Everyone");
    assert_eq!(scope["symbol"], "person.2");
    assert_eq!(scope["border_width"], 0);
    assert!(scope["tooltip"]
        .as_str()
        .unwrap()
        .contains("Any signed-in member"));
    assert_eq!(
        scope["choices"],
        json!([
            {"value":"self","title":"Only Me","detail":"Your own sessions and Macs on 'personal'","selected":false},
            {"value":"workspace","title":"Everyone","detail":"Any signed-in member on this Hub can find and message you","selected":true}
        ])
    );
    assert!(refreshed.settings("scope:inbox").is_null());
    let select = |value| {
        f.send(
            ui,
            json!({"op":"test_select_inbox_scope","id":"scope:new-inbox","value":value}),
        )
    };
    select("workspace");
    inspect(&f, ui);
    assert_eq!(f.frames_for(ui, "human_inbox_update").count(), 0);
    select("self");
    let pending = inspect(&f, ui);
    let scope = pending.settings("scope:new-inbox");
    assert_eq!(scope["text"], "Updating…");
    assert_eq!(scope["enabled"], false);
    assert_eq!(pending.settings("toggle_inbox")["text"], "Pause Inbox");
    let action = f.frames_for(ui, "human_inbox_update").next_back().unwrap();
    assert_eq!(action["hub"], "personal");
    assert_eq!(action["scope"], "self");
    assert_eq!(action["expected_control_revision"], 9);
    assert!(action.get("paused").is_none());
    cfg["hubs"][0]["human_scope"] = json!("self");
    f.send(ui, json!({"op":"settings","source_op":"human_inbox_update","request_id":action["request_id"],"ok":true,"settings":cfg}));
    let settled = inspect(&f, ui);
    assert_eq!(settled.settings("scope:new-inbox")["text"], "Only Me");
    assert_eq!(settled.settings("scope:new-inbox")["symbol"], "lock");
    assert_eq!(settled.settings("scope:new-inbox")["enabled"], true);
    assert_eq!(settled.settings("scope:new-inbox")["width"], scope["width"]);
    select("workspace");
    inspect(&f, ui);
    let action = f.frames_for(ui, "human_inbox_update").next_back().unwrap();
    assert_eq!(action["scope"], "workspace");
    control(&f, ui, "edit_user_channel:channel");
    let s = inspect(&f, ui);
    let band = s.settings("stratum_user:channel");
    for id in ["toggle_channel:channel", "more_channel:channel"] {
        let button = s.settings(id);
        assert!(
            band["height"].as_f64().unwrap()
                - button["y"].as_f64().unwrap()
                - button["height"].as_f64().unwrap()
                >= 7.0
        );
    }
}

#[test]
fn v48_reply_authority_separates_activity_ownership_from_send_permission() {
    let (f, ui) = ui_fixture();
    f.send(ui, state());
    control(&f, ui, "open_activity");
    let mut item = json!({"hub":"personal","signal_id":"reply","listener_id":"inbox","from_user":"bob","from_host_name":"laptop","from_title":"Review","from_scoped_id":"personal:bob","from_display_address":"@bob","target_harness":"human","target_title":"Human","target_scoped_id":"personal:inbox","message":"Review ready","created_at":"2030-01-01T00:00:00Z","unread":true,"for_me":true,"can_reply":false});
    for (allowed, route) in [
        (false, Some("personal:bob")),
        (true, None),
        (true, Some("personal:bob")),
    ] {
        item["can_reply"] = json!(allowed);
        item["from_scoped_id"] = json!(route);
        let replyable = allowed && route.is_some();
        send_fixture(
            &f,
            ui,
            json!({"op":"directory","peers":[],"activity":[item],"activity_filter":"me"}),
        );
        let s = inspect(&f, ui);
        assert_eq!(
            s.directory("reader_reply:personal:reply")["enabled"],
            replyable
        );
        f.send(ui, json!({"op":"test_directory_key","key":"return"}));
        let reading = inspect(&f, ui);
        assert_eq!(reading["composer_open"], false);
        assert!(reading.directory("reader_text")["text"]
            .as_str()
            .unwrap()
            .contains("Review ready"));
        f.send(ui, json!({"op":"test_directory_key","key":"shift-return"}));
        let after = inspect(&f, ui);
        assert_eq!(after["composer_open"], replyable);
        if replyable {
            assert_eq!(after.directory("composer_input")["text"], "");
        }
    }
    f.send(ui, json!({"op":"test_directory_key","key":"escape"}));
    let mut blocked = item.clone();
    blocked["signal_id"] = json!("blocked");
    blocked["can_reply"] = json!(false);
    blocked["created_at"] = json!("2029-01-01T00:00:00Z");
    send_fixture(
        &f,
        ui,
        json!({"op":"directory","peers":[],"activity":[item, blocked],"activity_filter":"me"}),
    );
    let shortcuts = || inspect(&f, ui).directory("directory_shortcuts")["text"].clone();
    f.send(ui, json!({"op":"test_focus_field","id":"directory_table"}));
    assert_eq!(shortcuts(), "↵ Read    ⎋ Close");
    f.send(ui, json!({"op":"test_directory_key","key":"down"}));
    assert_eq!(shortcuts(), "↵ Read    ⎋ Close");
    assert_eq!(
        inspect(&f, ui).directory("reader_reply:personal:blocked")["enabled"],
        false
    );
    f.send(ui, json!({"op":"test_directory_key","key":"up"}));
    assert_eq!(
        inspect(&f, ui).directory("reader_reply:personal:reply")["enabled"],
        true
    );
}

#[test]
fn v48_hub_form_errors_require_a_hub_operation_or_matching_submission() {
    let (f, ui) = ui_fixture();
    let frame = state_with_settings(settings());
    f.send(ui, frame);
    control(&f, ui, "open_settings");
    control(&f, ui, "settings_tab:hubs");
    control(&f, ui, "open_add_hub");
    for source in [Value::Null, json!(""), json!("channel_test")] {
        f.send(
            ui,
            json!({"op":"error","source_op":source,"error":"Unrelated failure"}),
        );
        let s = inspect(&f, ui);
        assert!(s.settings("add_hub_error").is_null());
        assert!(!s.settings("settings_error_banner").is_null());
    }
    for (id, value) in [
        ("settings_hub_name", "shared"),
        ("settings_hub_url", "https://shared.example.com"),
    ] {
        f.send(
            ui,
            json!({"op":"test_settings_input","id":id,"value":value}),
        );
    }
    control(&f, ui, "submit_add_hub");
    inspect(&f, ui);
    let request = f.frames_for(ui, "setup_save_hub").next_back().unwrap();
    f.send(
        ui,
        json!({"op":"error","request_id":request["request_id"],"error":"Correlated save failure"}),
    );
    let s = inspect(&f, ui);
    assert_eq!(
        s.settings("add_hub_error")["text"],
        "Correlated save failure"
    );
    assert_eq!(s.settings("submit_add_hub")["enabled"], true);
}
