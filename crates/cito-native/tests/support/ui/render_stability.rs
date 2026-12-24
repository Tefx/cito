use super::settlement::{input, latest};
use super::*;

#[test]
fn v45_directory_rebuilds_menu_only_for_visible_counters_or_scope_changes() {
    let (f, p) = ui_fixture();
    let mut state_frame = state();
    state_frame["hubs"][0]["auth_mode"] = json!("none");
    state_frame["hubs"][0]["supports_workspace_scope"] = json!(false);
    state_frame["listeners"][0]["user"] = json!("alice");
    send_ui_fixture(&f, p, state_frame);
    control(&f, p, "open_directory");
    let mut remote = peer("stable");
    remote["user"] = json!("alice");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[remote.clone()],"online_count":2,"matched_count":1}),
    );
    let before = inspect(&f, p);
    assert!(before.menu("scope:personal:repo-abcdefghijkl").is_null());
    remote["user"] = json!("bob");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[remote.clone()],"online_count":2,"matched_count":1}),
    );
    let scope = inspect(&f, p);
    assert!(scope.menu("scope:personal:repo-abcdefghijkl").is_null());
    assert_eq!(
        scope["rebuilds"], before["rebuilds"],
        "Directory identities cannot change Hub affordances"
    );
    remote["title"] = json!("Updated title");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[remote.clone()],"online_count":2,"matched_count":1,"warnings":["work: Temporarily unavailable"]}),
    );
    let updated = inspect(&f, p);
    assert_eq!(updated["rebuilds"], scope["rebuilds"]);
    assert_eq!(
        updated.directory("directory_warning_label")["hidden"],
        false
    );
    assert_eq!(
        updated.directory("dir_title:personal:stable")["text"],
        "Updated title"
    );
    remote["user"] = json!("carol");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[remote],"online_count":2,"matched_count":1,"warnings":[]}),
    );
    let same_scope = inspect(&f, p);
    assert_eq!(same_scope["rebuilds"], scope["rebuilds"]);
    assert_eq!(
        same_scope.directory("directory_warning_label")["hidden"],
        true
    );
}

#[test]
fn settings_banners_follow_the_originating_tab_and_hub() {
    let (f, p) = ui_fixture();
    let cfg = settings();
    super::settlement::open_settings(&f, p, &cfg, "channels");
    control(&f, p, "pair_channel:channel");
    let action = latest(&f, p, "channel_pair");
    pick(&f, p, "channel_hub_picker", "work");
    f.send(p, json!({"op":"settings","source_op":"channel_pair","request_id":action["request_id"],"hub":action["hub"],"channel_id":"channel","ok":false,"error":"Pairing failed on the previous Hub."}));
    let switched = inspect(&f, p);
    assert_eq!(switched["pending_controls"], json!([]));
    assert!(switched.settings("settings_error_banner").is_null());
    assert!(switched.menu("menu_error_row").is_null());

    f.send(p, json!({"op":"error","error":"Could not refresh setup."}));
    assert_eq!(
        inspect(&f, p).settings("settings_error_label")["text"],
        "Could not refresh setup."
    );
    pick(&f, p, "channel_hub_picker", "personal");
    assert_eq!(
        inspect_mounted(&f, p).settings("settings_error_label")["text"],
        "Pairing failed on the previous Hub."
    );

    control(&f, p, "pair_channel:channel");
    wait(|| f.frames_for(p, "channel_pair").count() == 2);
    let retry = f.frames_for(p, "channel_pair").next_back().unwrap();
    control(&f, p, "settings_tab:hubs");
    f.send(p, json!({"op":"error","source_op":"channel_pair","request_id":retry["request_id"],"hub":retry["hub"],"channel_id":"channel","error":"Pairing failed on the previous tab."}));
    assert!(inspect(&f, p).settings("settings_error_banner").is_null());
    control(&f, p, "settings_tab:channels");
    let restored = inspect(&f, p);
    assert_eq!(restored.settings("pair_channel:channel")["enabled"], true);
    assert_eq!(
        restored.settings("settings_error_label")["text"],
        "Pairing failed on the previous tab."
    );
}

#[test]
fn alternating_channel_inventories_do_not_rebuild_global_surfaces() {
    use super::lazy_rendering::render_state;

    let (f, p) = ui_fixture();
    let mut frame = state_with_settings(settings());
    frame["settings"]["settings_hub"] = json!("personal");
    send_ui_fixture(&f, p, frame.clone());
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");
    control(&f, p, "open_directory");
    let before = inspect(&f, p);
    let renders = render_state(&f, p);
    for (hub, detail) in [
        ("work", "Work inventory unavailable"),
        ("personal", "Personal inventory unavailable"),
    ] {
        frame["settings"]["settings_hub"] = json!(hub);
        frame["settings"]["channels"][0]["id"] = json!(format!("channel-{hub}"));
        frame["settings"]["channel_inventory_error"] = json!(detail);
        send_ui_fixture(&f, p, frame.clone());
        let current = inspect(&f, p);
        assert_eq!(current["rebuilds"], before["rebuilds"]);
        assert_eq!(
            render_state(&f, p)["directory_reloads"],
            renders["directory_reloads"]
        );
    }
    let personal = inspect(&f, p);
    assert!(personal
        .settings("settings_channel:channel-personal")
        .is_object());
    assert_eq!(
        personal.settings("channel_inventory_error")["text"],
        "Personal inventory unavailable"
    );
    pick(&f, p, "channel_hub_picker", "work");
    let work = inspect(&f, p);
    assert!(work.settings("settings_channel:channel-work").is_object());
    assert_eq!(
        work.settings("channel_inventory_error")["text"],
        "Work inventory unavailable"
    );
}

#[test]
fn same_channel_id_keeps_independent_pending_controls_on_mounted_hubs() {
    use super::settlement::{input, latest, open_settings};
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["settings_hub"] = json!("personal");
    open_settings(&f, p, &cfg, "channels");
    cfg["settings_hub"] = json!("work");
    f.send(p, json!({"op":"settings","settings":cfg}));
    input(&f, p, "channel_field:channel:account", "personal-draft");
    f.send(p, json!({"op":"test_control","id":"save_channel:channel"}));
    let personal = latest(&f, p, "channel_save");
    assert_eq!(personal["hub"], "personal");
    assert_eq!(
        inspect_mounted(&f, p).settings("save_channel:channel")["text"],
        "Saving…"
    );
    f.send(
        p,
        json!({"op":"test_pick","id":"channel_hub_picker","choice":"work"}),
    );
    input(&f, p, "channel_field:channel:account", "work-draft");
    assert_eq!(
        inspect_mounted(&f, p).settings("save_channel:channel")["enabled"],
        true
    );
    f.send(p, json!({"op":"test_control","id":"save_channel:channel"}));
    let work = latest(&f, p, "channel_save");
    assert_eq!(work["hub"], "work");
    assert_ne!(work["request_id"], personal["request_id"]);
    f.send(p, json!({"op":"error","source_op":"channel_save","hub":"personal","request_id":personal["request_id"],"error":"Save failed"}));
    let work_still_pending = inspect_mounted(&f, p);
    assert_eq!(
        work_still_pending["pending_controls"],
        json!([work["request_id"]])
    );
    assert_eq!(
        work_still_pending.settings("save_channel:channel")["text"],
        "Saving…"
    );
    assert!(work_still_pending
        .settings("settings_error_banner")
        .is_null());
    f.send(
        p,
        json!({"op":"test_pick","id":"channel_hub_picker","choice":"personal"}),
    );
    let back = inspect_mounted(&f, p);
    assert_eq!(back.settings("settings_error_label")["text"], "Save failed");
    assert_eq!(
        back.settings("channel_field:channel:account")["text"],
        "personal-draft"
    );
}

#[test]
fn state_replaces_collections_and_updates_scalars() {
    use super::lazy_rendering::render_state;

    let (f, p) = ui_fixture();
    let mut before = state();
    before["available"] =
        json!([{"harness":"fixture","session_id":"s2","title":"Available","cwd":"/tmp"}]);
    before["discovery"] = json!([{"harness":"fixture","status":"ready"}]);
    let mut remote = peer("remote");
    remote["is_self_principal"] = json!(true);
    before["remote_fleet_fixture"] = json!([remote]);
    before["activity"] = json!([{"hub":"personal","signal_id":"message","listener_id":"c_target",
        "from_user":"bob","from_host_name":"laptop","from_title":"Review","target_harness":"human",
        "target_title":"You","target_scoped_id":"personal:target","message":"Hello", "created_at":"2030-01-01T00:00:00Z",
        "unread":true,"for_me":true}]);
    before["settings"] = settings();
    send_ui_fixture(&f, p, before.clone());
    control(&f, p, "open_activity");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":before["activity"]}),
    );
    let initial = render_state(&f, p);
    assert_eq!(initial["listeners"], 1);
    for key in ["activity", "available", "discovery"] {
        assert_eq!(initial["collection_counts"][key], 1, "{key}");
    }
    assert_eq!(initial["collection_counts"]["fleet"], 2);

    let mut update = before;
    for key in [
        "activity",
        "available",
        "discovery",
        "remote_fleet_fixture",
        "listeners",
    ] {
        update[key] = json!([]);
    }
    update["hubs"] = json!([]);
    update["settings"]["hubs"] = json!([]);
    update["settings"]["apps"] = json!([]);
    update["settings"]["channels"] = json!([]);
    update["settings"]["launch_at_login"] = json!(true);
    update["unread_count"] = json!(2);
    send_ui_fixture(&f, p, update);
    assert_eq!(
        render_state(&f, p)["collection_counts"]["activity"],
        0,
        "Authority removal invalidates cached Activity immediately"
    );
    send_fixture(&f, p, json!({"op":"directory","peers":[],"activity":[]}));
    let projection = render_state(&f, p);
    assert_eq!(projection["listeners"], 0);
    assert_eq!(projection["unread_count"], 2);
    assert_eq!(projection["settings_launch_at_login"], true);
    for key in [
        "activity",
        "available",
        "discovery",
        "hubs",
        "fleet",
        "settings.apps",
        "settings.channels",
        "settings.hubs",
    ] {
        assert!(
            initial["collection_counts"][key].as_u64().unwrap() > 0,
            "{key}"
        );
        assert_eq!(projection["collection_counts"][key], 0, "{key}");
    }
}

#[test]
fn menu_rebuilds_only_for_rendered_hub_inputs() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    send_ui_fixture(&f, p, frame.clone());
    f.send(p, json!({"op":"test_menu_open"}));
    let before = inspect_mounted(&f, p);
    let options = "fleet_device_options:this_mac";
    assert!(before.menu(options).option("stop_all").is_object());
    let instance = before.menu(options)["instance"].clone();
    assert!(!instance.is_null());
    for (hub, field) in [
        (1, "human_ack_on_delivery"),
        (1, "auto_listen"),
        (0, "human_ack_on_delivery"),
    ] {
        frame["hubs"][hub][field] = json!(true);
        send_ui_fixture(&f, p, frame.clone());
        let steady = inspect_mounted(&f, p);
        assert_eq!(steady.menu(options)["instance"], instance);
        assert!(steady.menu(options).option("stop_all").is_object());
        assert_eq!(steady["rebuilds"], before["rebuilds"]);
    }
    frame["hubs"][1]["status"] = json!("offline");
    send_ui_fixture(&f, p, frame.clone());
    let attention = inspect_mounted(&f, p);
    assert!(attention.menu("other_hub_attention:work").is_object());
    frame["hubs"][0]["human_paused"] = json!(true);
    send_ui_fixture(&f, p, frame);
    assert!(inspect_mounted(&f, p).menu("resume_inbox").is_object());
}

#[test]
fn another_hubs_shared_ack_and_candidate_enrollment_keep_menu_and_listen_mounted() {
    let host = Fixture::new(json!({}));
    let (_, port) = host.hub();
    let f = Fixture::new(
        json!({"default_hub":"local","hubs":{"local":{"url":"local://","autoListen":true},
        "work":{"url":format!("http://127.0.0.1:{port}"),"autoListen":false}}}),
    );
    let meta = f.provider("delivered");
    f.daemon(&[]);
    // Leave Hub Auto-Listen on but keep this candidate available for a manual Listen.
    f.action_ok(
        json!({"op":"unlisten_session","hub":"local","harness":"fixture","session_id":"session-1"}),
    );
    f.action_ok(json!({"op":"refresh_available"}));
    let ui = start(&f);
    let work = |state: &Value| {
        state["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["name"] == "work")
            .unwrap()
            .clone()
    };
    wait(|| work(&f.snapshot())["human_control_revision"].is_number());
    let first = f.snapshot();
    let remote = work(&first);
    assert_eq!(remote["status"], "connected");
    assert_eq!(first["available"][0]["session_id"], "session-1");
    assert!(first["available"][0]["listening_hubs"].is_null());
    f.send(ui, first);
    f.send(ui, json!({"op":"test_menu_open"}));
    let before = inspect_mounted(&f, ui);
    let options = "fleet_device_options:this_mac";
    assert!(super::menu::local_stop_available(&before));
    assert!(!before.menu(options)["instance"].is_null());
    f.action_ok(
        json!({"op":"human_inbox_update","hub":"work","principal_id":remote["principal_id"],
        "expected_control_revision":remote["human_control_revision"],"ack_on_delivery":false}),
    );
    let changed = f.snapshot();
    assert_ne!(
        remote["human_control_revision"],
        work(&changed)["human_control_revision"]
    );
    assert_eq!(work(&changed)["human_ack_on_delivery"], false);
    f.send(ui, changed);
    let after = inspect_mounted(&f, ui);
    assert_eq!(after["rebuilds"], before["rebuilds"]);
    assert_eq!(
        after.menu(options)["instance"],
        before.menu(options)["instance"]
    );

    let listen = "listen:fixture:session-1";
    assert_eq!(before.menu(listen)["enabled"], true);
    f.tool("cito_listen", json!({"hub":"work","about":"Review"}), meta);
    let enrolled = f.snapshot();
    assert_eq!(enrolled["available"][0]["listening_hubs"], json!(["work"]));
    f.send(ui, enrolled);
    let steady = inspect_mounted(&f, ui);
    assert_eq!(steady["rebuilds"], before["rebuilds"]);
    for id in [listen, "quit"] {
        assert!(!before.menu(id)["instance"].is_null());
        assert_eq!(steady.menu(id)["instance"], before.menu(id)["instance"]);
    }
    control(&f, ui, listen);
    let action = latest(&f, ui, "listen_session");
    assert_eq!(action["hub"], "local");
    assert_eq!(action["session_id"], "session-1");
    assert_eq!(f.action_ok(action)["committed"], true);
    let local = f.snapshot();
    assert!(local["listeners"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["hub"] == "local" && row["session_id"] == "session-1"));
    assert!(local["available"].as_array().unwrap().is_empty());
    f.send(ui, local);
    let updated = inspect_mounted(&f, ui);
    assert_ne!(updated["rebuilds"], before["rebuilds"]);
    assert!(updated.menu(listen).is_null());
}

#[test]
fn another_hubs_enrollment_preserves_candidate_order_and_visible_menu_slice() {
    let host = Fixture::new(json!({}));
    let (hub, port) = host.hub();
    let f = Fixture::new(json!({"default_hub":"local","hubs":{
        "local":{"url":"local://","autoListen":false},
        "work":{"url":format!("http://127.0.0.1:{port}"),"autoListen":false}}}));
    f.provider("delivered");
    let daemon = f.daemon(&[]);
    let ui = start(&f);
    let options = f.state.join("plugins/fixture/options.json");
    let sessions: Vec<_> = ('a'..='j').enumerate().map(|(i, id)| {
        let pid = [std::process::id(), f.pid(daemon), host.pid(hub)].get(i).copied();
        json!({"harness":"fixture","session_id":id,"title":format!("Review {id}"),"cwd":f.home,"updated_at_ms":10-i,"endpoint_pid":pid})
    }).collect();
    let discover = |index: usize, count: usize| {
        let row = &sessions[index];
        fs::write(
            &options,
            json!({"session_id":row["session_id"],"endpoint_pid":row["endpoint_pid"],
            "status":"alive","outcome":"delivered","sessions":sessions[..count]})
            .to_string(),
        )
        .unwrap();
        f.action_ok(json!({"op":"refresh_available"}));
    };
    let enroll = |id: &str| {
        f.action_ok(
            json!({"op":"listen_session","hub":"work","harness":"fixture","session_id":id}),
        );
    };
    let check = |before: &Value, frame: Value| {
        let ids: Vec<_> = frame["available"]
            .as_array()
            .unwrap()
            .iter()
            .take(3)
            .map(|row| row["session_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["a", "b", "c"]);
        assert_eq!(frame["available"][0]["listening_hubs"], json!(["work"]));
        assert_eq!(frame["available"][1]["listening_hubs"], json!(["work"]));
        f.send(ui, frame);
        let after = inspect_mounted(&f, ui);
        assert_eq!(after["rebuilds"], before["rebuilds"]);
        for id in [
            "quit",
            "listen:fixture:a",
            "listen:fixture:b",
            "listen:fixture:c",
        ] {
            assert_eq!(before.menu(id)["enabled"], true, "{id}");
            assert!(!before.menu(id)["instance"].is_null());
            assert_eq!(
                after.menu(id)["instance"],
                before.menu(id)["instance"],
                "{id}"
            );
        }
    };
    discover(0, 3);
    enroll("a");
    let first = f.snapshot();
    assert_eq!(first["available"].as_array().unwrap().len(), 3);
    assert!(first["available"][1]["listening_hubs"].is_null());
    f.send(ui, first);
    f.send(ui, json!({"op":"test_menu_open"}));
    let before = inspect_mounted(&f, ui);
    discover(1, 3);
    enroll("b");
    check(&before, f.snapshot());

    // Repeating the transition with a full preview pulls a tenth row into
    // the union for work only. Local's total and first eight do not change.
    f.action_ok(json!({"op":"unlisten_session","hub":"work","harness":"fixture","session_id":"b"}));
    discover(1, 10);
    let nine = f.snapshot();
    assert_eq!(nine["available"].as_array().unwrap().len(), 9);
    f.send(ui, nine);
    let full = inspect_mounted(&f, ui);
    assert_eq!(
        full.menu("toggle_available")["text"],
        "AVAILABLE ON THIS MAC · 10"
    );
    assert!(full.menu("candidate:fixture:h").is_object());
    assert!(full.menu("candidate:fixture:i").is_null());
    enroll("b");
    let ten = f.snapshot();
    assert_eq!(ten["available"].as_array().unwrap().len(), 10);
    check(&full, ten);

    control(&f, ui, "listen:fixture:b");
    let action = latest(&f, ui, "listen_session");
    assert_eq!(action["hub"], "local");
    assert_eq!(action["session_id"], "b");
    assert_eq!(f.action_ok(action)["committed"], true);
    f.send(ui, f.snapshot());
    let updated = inspect_mounted(&f, ui);
    assert_ne!(updated["rebuilds"], full["rebuilds"]);
    assert_eq!(
        updated.menu("toggle_available")["text"],
        "AVAILABLE ON THIS MAC · 9"
    );
    // The first local listener ends the empty Fleet's automatic expansion.
    control(&f, ui, "toggle_available");
    let expanded = inspect_mounted(&f, ui);
    assert!(expanded.menu("listen:fixture:b").is_null());
    assert!(expanded.menu("candidate:fixture:i").is_object());
}

#[test]
fn pushed_remote_and_online_changes_requery_only_the_open_directory() {
    let (f, p) = ui_fixture();
    let mut frame = state_with_settings(settings());
    send_ui_fixture(&f, p, frame.clone());
    control(&f, p, "open_settings");
    control(&f, p, "open_directory");
    let before = super::lazy_rendering::render_state(&f, p);
    let before_menu = inspect(&f, p)["rebuilds"].as_u64().unwrap();
    let queries = || f.frames_for(p, "query_directory").collect::<Vec<_>>();
    let initial = queries().len();
    let mut remote = peer("remote");
    remote["is_self_principal"] = json!(true);
    frame["remote_fleet_fixture"] = json!([remote]);
    send_ui_fixture(&f, p, frame.clone());
    let after_remote = super::lazy_rendering::render_state(&f, p);
    assert_eq!(queries().len(), initial);
    assert_eq!(
        after_remote["settings_rebuilds"],
        before["settings_rebuilds"]
    );
    assert!(inspect(&f, p)["rebuilds"].as_u64().unwrap() > before_menu);

    frame["directory_online_count"] = json!(3);
    frame["activity_hub"] = json!("");
    send_ui_fixture(&f, p, frame.clone());
    super::lazy_rendering::render_state(&f, p);
    assert_eq!(queries().len(), initial);
    frame["directory_revision"] =
        json!({"order":["personal","work"],"by_hub":{"personal":"first","work":"first"}});
    send_ui_fixture(&f, p, frame.clone());
    send_ui_fixture(&f, p, frame.clone());
    let after_count = super::lazy_rendering::render_state(&f, p);
    let count_queries = queries();
    assert_eq!(count_queries.len(), initial + 1);
    assert_eq!(
        after_count["settings_rebuilds"],
        before["settings_rebuilds"]
    );

    control(&f, p, "close_directory");
    frame["directory_online_count"] = json!(1);
    send_ui_fixture(&f, p, frame);
    let after_close = super::lazy_rendering::render_state(&f, p);
    assert_eq!(after_close["directory_open"], false);
    assert_eq!(queries().len(), initial + 1);
}

#[test]
fn scoped_directory_revision_refreshes_same_count_rows_not_activity_badges() {
    let (f, p) = ui_fixture();
    let meta = f.provider("delivered_unconfirmed");
    f.daemon(&[]);
    assert_eq!(
        f.tool(
            "cito_listen",
            json!({"hub":"local","about":"Directory fixture"}),
            meta
        )["ok"],
        true
    );
    let initial = f.snapshot();
    let revision = initial["directory_revision"].clone();
    assert!(revision["by_hub"]["local"].is_string());
    f.send(p, initial.clone());
    f.send(p, json!({"op":"test_open_panel","surface":"directory"}));
    latest(&f, p, "open_directory");
    let queries = || f.frames_for(p, "query_directory").count();
    let before = queries();
    let mut badge = initial.clone();
    badge["activity_hub"] = json!("");
    badge["unread_count"] = json!(2);
    badge["directory_online_count"] = json!(42);
    f.send(p, badge);
    assert_eq!(
        super::lazy_rendering::render_state(&f, p)["unread_count"],
        2
    );
    assert_eq!(queries(), before);

    // Changing the title keeps membership (and the network count) the same.
    f.action_ok(json!({"op":"rename_session","hub":"local","harness":"fixture","session_id":"session-1","title":"Renamed session"}));
    let renamed = f.snapshot();
    assert_eq!(
        initial["directory_online_count"],
        renamed["directory_online_count"]
    );
    assert_ne!(revision, renamed["directory_revision"]);
    f.send(p, renamed.clone());
    wait(|| queries() == before + 1);
    f.send(p, renamed);
    super::lazy_rendering::render_state(&f, p);
    assert_eq!(queries(), before + 1);
}

#[test]
fn v45_invite_reading_feedback_settles_without_committing_a_hub() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    let cfg = settings();
    frame["settings"] = cfg.clone();
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:hubs");
    f.send(p, json!({"op":"test_clipboard","text":"{\"name\":\"shared\",\"url\":\"https://hub.example.com\"}"}));
    control(&f, p, "paste_hub_invite");
    let request = latest(&f, p, "paste_hub_invite");
    let pending = inspect(&f, p).settings("paste_hub_invite");
    assert_eq!(pending["text"], "Reviewing…");
    f.send(p, json!({"op":"hub_invite","source_op":"paste_hub_invite","request_id":request["request_id"],"ok":true,"config":{"name":"shared","url":"https://hub.example.com"}}));
    let reviewed = inspect(&f, p);
    let button = reviewed.settings("paste_hub_invite");
    assert_eq!(button["text"], "Join from Clipboard");
    assert_eq!(button["width"], pending["width"]);
    assert_eq!(reviewed.settings("settings_hub_name")["text"], "shared");
    assert_eq!(reviewed.settings("submit_add_hub")["text"], "Join Hub");
    assert_eq!(f.frames_for(p, "setup_save_hub").count(), 0);
}

#[test]
fn v45_settings_dedup_scroll_editor_and_inventory_diagnostics() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    let frame = state_with_settings(cfg.clone());
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:hubs");
    control(&f, p, "open_add_hub");
    f.send(p, json!({"op":"test_settings_scroll","offset":80}));
    let before = inspect(&f, p);
    let scroll = before.settings("settings_hubs_tab");
    send_ui_fixture(&f, p, json!({"op":"settings","settings":cfg}));
    let same = inspect(&f, p);
    assert_eq!(
        same.settings("settings_hubs_tab")["instance"],
        scroll["instance"]
    );
    cfg["hubs"][0]["human_paused"] = json!(true);
    cfg["hubs"][0]["human_control_revision"] = json!(4);
    send_ui_fixture(&f, p, json!({"op":"settings","settings":cfg}));
    assert_eq!(
        inspect(&f, p).settings("settings_hubs_tab")["instance"],
        scroll["instance"]
    );
    cfg["launch_at_login"] = json!(true);
    send_ui_fixture(&f, p, json!({"op":"settings","settings":cfg}));
    let changed = inspect(&f, p);
    assert_eq!(
        changed.settings("settings_hubs_tab")["content_y"],
        scroll["content_y"]
    );
    f.send(p, json!({"op":"test_focus_field","id":"settings_hub_name"}));
    f.send(p, json!({"op":"test_clipboard","text":"Draft"}));
    f.send(p, json!({"op":"test_settings_key","key":"command-v"}));
    assert_eq!(
        inspect(&f, p).settings("settings_hub_name")["text"],
        "Draft"
    );
    f.send(p, json!({"op":"test_editor_marked","value":"compose"}));
    let editing = inspect(&f, p);
    let editor = editing["field_editors"][0].clone();
    assert_eq!(editor["marked"], true);
    assert_eq!(editor["attached"], true);
    assert_eq!(editor["can_undo"], true);
    cfg["host_hub"]["token"] = json!("changed");
    send_ui_fixture(&f, p, json!({"op":"settings","settings":cfg}));
    let refreshed = inspect(&f, p);
    for key in [
        "instance",
        "id",
        "marked",
        "attached",
        "can_undo",
        "selection_location",
        "selection_length",
    ] {
        assert_eq!(refreshed["field_editors"][0][key], editor[key], "{key}");
    }
    assert_eq!(
        refreshed.settings("settings_hub_name")["instance"],
        editing.settings("settings_hub_name")["instance"]
    );
    f.send(p, json!({"op":"test_end_editing"}));
    control(&f, p, "settings_tab:channels");
    cfg["channel_inventory_error"] = json!("Channel inventory temporarily unavailable. Try again.");
    send_ui_fixture(&f, p, json!({"op":"settings","settings":cfg}));
    let diagnostic = inspect(&f, p);
    assert_eq!(diagnostic.settings("toggle_inbox")["text"], "Resume Inbox");
    assert!(!diagnostic.settings("channel_inventory_error").is_null());
    assert!(!diagnostic.settings("settings_channel:channel").is_null());
    assert!(diagnostic.settings("settings_channel:inventory").is_null());
    assert_eq!(
        nodes(&diagnostic["settings_items"])
            .iter()
            .filter(|n| n["id"] == "settings_channel:channel")
            .count(),
        1
    );
    cfg["channel_inventory_error"] = Value::Null;
    send_ui_fixture(&f, p, json!({"op":"settings","settings":cfg}));
    assert!(inspect(&f, p).settings("channel_inventory_error").is_null());
}

#[test]
fn settings_errors_cap_banner_previews_but_keep_the_full_form_error_during_editing() {
    let message =
        "The destination did not respond. Check the connection before trying again. ".repeat(8);
    let message = message.trim_end();
    for (style, raw_style) in [("overlay", 1), ("legacy", 0)] {
        let (f, p) = ui_fixture();
        let mut cfg = settings();
        cfg["host_hub"]["enabled"] = json!(true);
        send_ui_fixture(&f, p, state_with_settings(cfg.clone()));
        control(&f, p, "open_settings");
        control(&f, p, "settings_tab:hubs");
        control(&f, p, "toggle_host_hub");
        let toggle = latest(&f, p, "set_host_hub");
        f.send(p, json!({"op":"error","source_op":"set_host_hub","request_id":toggle["request_id"],"error":message}));
        f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
        let banner_state = inspect(&f, p);
        assert_eq!(
            banner_state.settings("settings_hubs_tab")["scroller_style"],
            raw_style
        );
        let banner = banner_state.settings("settings_error_label");
        assert_eq!(banner["maximum_lines"], 2);
        assert_eq!(banner["truncates_last_visible_line"], true);
        assert_eq!(banner["tooltip"], message);
        control(&f, p, "dismiss_settings_error");

        control(&f, p, "open_add_hub");
        input(&f, p, "settings_hub_name", "studio");
        input(&f, p, "settings_hub_url", "https://hub.example.com");
        control(&f, p, "submit_add_hub");
        let request = latest(&f, p, "setup_save_hub");
        f.send(p, json!({"op":"test_focus_field","id":"settings_hub_url"}));
        f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
        let before = inspect(&f, p);
        f.send(p, json!({"op":"settings","source_op":"setup_save_hub","request_id":request["request_id"],"ok":false,"error":message}));
        let mounted = inspect(&f, p);
        assert_eq!(
            mounted.settings("settings_hubs_tab")["scroller_style"],
            raw_style
        );
        assert_eq!(mounted["field_editors"][0]["id"], "settings_hub_url");
        assert_eq!(
            mounted["field_editors"][0]["instance"],
            before["field_editors"][0]["instance"]
        );
        let preview = mounted.settings("add_hub_error");
        assert_eq!(preview["text"], message);
        assert!(preview["height"].as_f64().unwrap() > 26.0);
        assert_eq!(preview["maximum_lines"], 0);
        assert_eq!(preview["truncates_last_visible_line"], false);
        assert_eq!(preview["tooltip"], message);

        cfg["host_hub"]["error"] = json!(message);
        send_ui_fixture(&f, p, json!({"op":"settings","settings":cfg}));
        let host = inspect(&f, p).settings("host_hub_error");
        assert_eq!(host["maximum_lines"], 0);
        assert_eq!(host["wraps"], true);
        assert_eq!(host["text"], message);
        assert_eq!(host["tooltip"], message);

        f.send(p, json!({"op":"test_end_editing"}));
        f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
        let full_state = inspect(&f, p);
        assert_eq!(
            full_state.settings("settings_hubs_tab")["scroller_style"],
            raw_style
        );
        let full = full_state.settings("add_hub_error");
        assert_eq!(full["maximum_lines"], 0);
        assert_eq!(full["truncates_last_visible_line"], false);
        assert_eq!(full["text"], message);
        assert!(full["height"].as_f64().unwrap() > 26.0);
    }
}

#[test]
fn v45_directory_timestamp_dedup_hover_copy_and_error_clear() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    control(&f, p, "open_directory");
    let mut remote = peer("stable");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[remote.clone()],"online_count":2,"matched_count":1,"warnings":[]}),
    );
    // Keep feedback live across directory updates and snapshot round trips.
    let copy_peer = || {
        let id = "copy_dir:personal:stable";
        control(&f, p, id);
        f.send(
            p,
            json!({"op":"test_expire_copy_feedback","id":id,"after_seconds":8}),
        );
    };
    copy_peer();
    f.send(
        p,
        json!({"op":"test_hover","id":"copy_dir:personal:stable","hovered":true}),
    );
    let before = inspect(&f, p);
    remote["last_seen_at"] = Value::Null;
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[remote.clone()],"online_count":2,"matched_count":1,"warnings":[]}),
    );
    let after = inspect(&f, p);
    assert_eq!(after["rebuilds"], before["rebuilds"]);
    let copy = after.directory("copy_dir:personal:stable");
    assert_eq!(
        copy["instance"],
        before.directory("copy_dir:personal:stable")["instance"]
    );
    assert_eq!(copy["text"], "✓ Copied");
    assert_eq!(copy["hovered"], true);
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[remote.clone(),peer("sibling")],"online_count":2,"matched_count":2,"warnings":[]}),
    );
    let reconfigured = inspect(&f, p);
    let retained = reconfigured.directory("copy_dir:personal:stable");
    assert_eq!(retained["instance"], copy["instance"]);
    assert_eq!(retained["hovered"], true);
    assert_eq!(retained["text"], "✓ Copied");
    f.send(p, json!({"op":"error","source_op":"query_directory","error":"Directory temporarily unavailable"}));
    let failed = inspect(&f, p);
    assert!(!failed.directory("directory_warning_label")["hidden"]
        .as_bool()
        .unwrap());
    remote["title"] = json!("Peer without a timestamp");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[remote.clone()],"online_count":2,"matched_count":1,"warnings":[]}),
    );
    let cleared = inspect(&f, p);
    assert_eq!(
        cleared.directory("dir_title:personal:stable")["text"],
        "Peer without a timestamp"
    );
    assert_eq!(cleared.directory("directory_warning_label")["hidden"], true);
    // Start a fresh feedback window for the cell-replacement check.
    copy_peer();
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[peer("replacement")],"online_count":2}),
    );
    assert!(inspect(&f, p)
        .directory("copy_dir:personal:stable")
        .is_null());
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[remote],"online_count":2}),
    );
    let restored = inspect(&f, p).directory("copy_dir:personal:stable");
    assert_eq!(restored["text"], "✓ Copied");
    assert_eq!(restored["accessibility_label"], "✓ Copied");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"online_count":0,"matched_count":0,"warnings":[],"unread_count":3,"activity_has_any":true}),
    );
    let counters = inspect(&f, p);
    assert_eq!(counters["unread_count"], 3);
    assert_eq!(counters["directory_online_count"], 0);
    assert!(counters["rebuilds"].as_u64().unwrap() > cleared["rebuilds"].as_u64().unwrap());
}

#[test]
fn mounted_peer_menu_tracks_hub_policy_without_replacing_the_row() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    frame["hubs"][0]["auto_listen"] = json!(false);
    send_ui_fixture(&f, p, frame.clone());
    control(&f, p, "open_directory");
    let mut row = peer("review");
    row["is_self_principal"] = json!(true);
    row["listen_mode"] = json!("auto");
    row["can_pin"] = json!(false);
    row["can_rename"] = json!(true);
    row["session_id"] = json!("review-session");
    row["local_binding"] = json!({"listener_id":row["listener_id"],"generation":7,"status":"ACTIVE","revision":"displayed"});
    send_fixture(&f, p, json!({"op":"directory","peers":[row]}));
    let id = "dir_peer:personal:review";
    let pinned = || f.frames_for(p, "set_listen_mode").count();
    let pin_from_row = || {
        f.send(
            p,
            json!({"op":"test_directory_pointer_menu","id":id,"title":"Pin"}),
        )
    };
    let before = inspect(&f, p);
    assert_eq!(before.directory("directory_rename_commit")["enabled"], true);
    assert_eq!(before.directory("directory_pin")["hidden"], true);
    pin_from_row();
    inspect(&f, p);
    assert_eq!(pinned(), 0);

    // Pin is a per-attachment capability, independent of the device Auto-Listen setting.
    frame["hubs"][0]["auto_listen"] = json!(true);
    send_ui_fixture(&f, p, frame.clone());
    pin_from_row();
    inspect(&f, p);
    assert_eq!(pinned(), 0);
    row["can_pin"] = json!(true);
    send_fixture(&f, p, json!({"op":"directory","peers":[row]}));
    let after = inspect(&f, p);
    assert_eq!(after.directory("directory_pin")["hidden"], false);
    assert_eq!(
        after.directory(id)["instance"],
        before.directory(id)["instance"]
    );
    pin_from_row();
    let pin = latest(&f, p, "set_listen_mode");
    assert_eq!(pin["listener_id"], row["listener_id"]);
    assert_eq!(pin["expected_binding"], row["local_binding"]);
    assert_eq!(pin["hub"], "personal");
    assert_eq!(pin["listen_mode"], "manual");

    frame["hubs"][0]["auto_listen"] = json!(false);
    send_ui_fixture(&f, p, frame);
    row["can_pin"] = json!(false);
    send_fixture(&f, p, json!({"op":"directory","peers":[row]}));
    assert_eq!(
        inspect(&f, p).directory(id)["instance"],
        before.directory(id)["instance"]
    );
    pin_from_row();
    inspect(&f, p);
    assert_eq!(pinned(), 1);
}

#[test]
fn directory_pointer_context_menu_uses_the_hit_row_without_falling_back() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    control(&f, p, "open_directory");
    let selected = peer("selected");
    let hit = peer("hit");
    send_fixture(&f, p, json!({"op":"directory","peers":[selected,hit]}));
    control(&f, p, "dir_peer:personal:selected");
    let pointer = |id: &str| {
        let start = f.with_output(p, true, str::len);
        f.send(
            p,
            json!({"op":"test_directory_pointer_menu","id":id,"title":"Copy Address"}),
        );
        let snapshot = inspect(&f, p);
        let menu = f.with_output(p, true, |output| {
            output[start..]
                .lines()
                .find_map(|line| {
                    line.strip_prefix("cito-ui: directory-pointer-menu ")
                        .map(|payload| serde_json::from_str::<Value>(payload).unwrap())
                })
                .unwrap_or_else(|| panic!("No pointer result for {id}"))
        });
        (menu, snapshot)
    };
    let (other, copied) = pointer("dir_peer:personal:hit");
    assert_ne!(other["clicked_row"], other["selected_row"]);
    assert!(other["titles"]
        .as_array()
        .unwrap()
        .contains(&json!("Copy Address")));
    assert_eq!(copied["clipboard"], hit["display_address"]);
    assert_eq!(copied["directory_selected_id"], selected["scoped_id"]);

    let (group, after_group) = pointer("dir_section:network");
    assert_eq!(group["selected_row"], other["selected_row"]);
    assert_ne!(group["clicked_row"], group["selected_row"]);
    assert!(
        group["titles"].is_null(),
        "Do not show an empty or inherited group menu"
    );
    assert_eq!(after_group["clipboard"], hit["display_address"]);

    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"local_candidates":[{
        "hub":"personal","harness":"fixture","harness_label":"Fixture","session_id":"local-review",
        "title":"Local review","cwd":"/workspace","ready_to_listen":true,"needs_reload":false}]}),
    );
    let (empty_group, after_empty_group) = pointer("dir_section:network");
    assert_ne!(empty_group["clicked_row"], empty_group["selected_row"]);
    assert!(empty_group["titles"].is_null());
    assert_eq!(after_empty_group["clipboard"], hit["display_address"]);
}

#[test]
fn settled_empty_workspace_refits_the_mounted_recovery_control_on_resize() {
    let f = Fixture::new(json!({}));
    f.recording_daemon();
    let ui = start(&f);
    f.send(ui, f.snapshot());
    for (mode, recovery) in [
        ("directory", "directory_reset_filters"),
        ("activity", "act_reset_search"),
    ] {
        f.send(ui, json!({"op":"test_open_panel","mode":mode,"width":1200}));
        f.send(
            ui,
            json!({"op":"test_resize_panel","width":1200,"height":440}),
        );
        f.send(
            ui,
            json!({"op":"test_directory_query","query":"nonexistent-result"}),
        );
        f.send(ui, f.action_ok(latest(&f, ui, "query_directory")));
        let wide = inspect(&f, ui);
        let mounted = wide.directory("directory_empty_state")["instance"].clone();
        let queries = f.frames_for(ui, "query_directory").count();
        let panel = wide.directory("directory_panel")["instance"].clone();
        for width in [1200.0_f64, 480.0, 1024.0] {
            f.send(
                ui,
                json!({"op":"test_resize_panel","width":width,"height":440}),
            );
            let s = inspect(&f, ui);
            assert_eq!(s.directory("directory_panel")["instance"], panel);
            let empty = s.directory("directory_empty_state");
            assert_eq!(empty["instance"], mounted);
            assert_eq!(empty["hidden"], false);
            let box_width = width.min(520.0);
            let box_x = (width - box_width) / 2.0;
            assert_eq!(empty["width"], box_width);
            assert_eq!(empty["x"], box_x);
            for id in ["directory_empty_heading", "directory_empty_detail"] {
                let label = s.directory(id);
                assert_eq!(label["width"], box_width - 40.0);
                assert_eq!(label["hidden"], false);
            }
            let button = s.directory(recovery);
            let x = button["x"].as_f64().unwrap();
            let w = button["width"].as_f64().unwrap();
            assert!(x >= 0.0 && x + w <= box_width);
            assert!((box_x + x + w / 2.0 - width / 2.0).abs() < 1.0);
            assert_eq!(button["can_become_key_view"], true);
            assert_eq!(button["enabled"], true);
            assert_eq!(f.frames_for(ui, "query_directory").count(), queries);
        }
        f.send(
            ui,
            json!({"op":"test_resize_panel","width":480,"height":440}),
        );
        f.send(
            ui,
            json!({"op":"test_control","id":recovery,"focus_only":true}),
        );
        assert_eq!(inspect(&f, ui).directory(recovery)["focused"], true);
        f.send(ui, json!({"op":"test_directory_key","key":"return"}));
        assert_eq!(latest(&f, ui, "query_directory")["query"], "");
    }
}

#[test]
fn activity_reads_the_selected_body_and_acknowledges_only_a_sent_reply() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    control(&f, p, "open_activity");
    let item = json!({"hub":"personal","signal_id":"review","listener_id":"inbox","from_user":"bob","from_host_name":"laptop","from_scoped_id":"personal:sender","can_reply":true,"target_harness":"human","target_title":"Inbox","in_reply_to":"parent","reply_preview":"3. **Please** `review`\n4. Later","message":"**Partial** `preview`","message_truncated":true,"created_at":"2030-01-01T00:00:00Z","unread":true,"row_generation":"review-generation"});
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":[item],"activity_total":1,"activity_filter":"me","activity_query":"","activity_snapshot":"1:fixture"}),
    );
    assert_eq!(inspect(&f, p).directory("message_reader")["hidden"], false);
    let awaiting = latest(&f, p, "read_activity_message");
    assert_eq!(
        inspect(&f, p).directory("expand_activity:personal:review")["enabled"],
        false
    );
    assert_eq!(awaiting["signal_id"], "review");
    let pending = inspect(&f, p).directory("reader_text");
    let text = pending["text"].as_str().unwrap();
    assert!(text.contains("In reply to: Please review\n"));
    assert!(text.ends_with("Partial preview\n\nLoading the full message…"));
    assert!(pending["runs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|run| run["text"] == "Partial" && run["bold"] == true));
    f.send(p, json!({"op":"error","source_op":"read_activity_message","request_id":awaiting["request_id"],"error":"Message unavailable"}));
    let failed = inspect(&f, p);
    assert!(failed.directory("reader_text")["text"]
        .as_str()
        .unwrap()
        .contains("Message unavailable"));
    assert_eq!(failed.directory("directory_warning_label")["hidden"], true);
    assert_eq!(
        failed.directory("expand_activity:personal:review")["enabled"],
        true
    );
    assert_eq!(f.frames_for(p, "read_activity_message").count(), 1);
    control(&f, p, "expand_activity:personal:review");
    let body = latest(&f, p, "read_activity_message");
    assert_ne!(body["request_id"], awaiting["request_id"]);
    let raw = "**Full** message for `review`";
    f.send(p, json!({"op":"activity_message_body","source_op":"read_activity_message","ok":true,"request_id":body["request_id"],"hub":"personal","signal_id":"review","message":raw}));
    let full = inspect(&f, p);
    assert!(full.directory("reader_text")["text"]
        .as_str()
        .unwrap()
        .ends_with("Full message for review"));
    assert!(full.directory("expand_activity:personal:review").is_null());
    control(&f, p, "reader_copy:personal:review");
    assert_eq!(inspect(&f, p)["clipboard"], raw);
    assert_eq!(f.frames_for(p, "copy_activity_message").count(), 0);
    control(&f, p, "reader_reply:personal:review");
    assert!(inspect(&f, p)
        .directory("reader_reply:personal:review")
        .is_null());
    f.send(p, json!({"op":"test_composer_input","value":"Approved"}));
    control(&f, p, "composer_send");
    let reply = latest(&f, p, "send_signal");
    assert_eq!(reply["in_reply_to"], "personal:review");
    f.send(
        p,
        json!({"op":"composer_result","request_id":"different-request","ok":true}),
    );
    assert_eq!(inspect(&f, p)["composer_open"], true);
    assert_eq!(f.frames_for(p, "ack_signals").count(), 0);
    f.send(
        p,
        json!({"op":"composer_result","request_id":reply["request_id"],"ok":true}),
    );
    assert_eq!(latest(&f, p, "ack_signals")["signal_id"], "review");
    let sent = inspect(&f, p);
    assert_eq!(sent["composer_open"], false);
    assert_eq!(
        sent.directory("reader_reply:personal:review")["enabled"],
        true
    );
}

fn show_reader_message(f: &Fixture, p: usize, id: &str, message: &str) -> Value {
    send_fixture(
        f,
        p,
        json!({"op":"directory","peers":[],"activity":[{"hub":"personal","signal_id":id,"listener_id":"inbox","from_user":"alice","from_host_name":"desktop","from_scoped_id":"personal:sender","can_reply":true,"target_harness":"human","target_title":"Inbox","message":message,"created_at":"2030-01-01T00:00:00Z","unread":true}],"activity_unread_count":1}),
    );
    inspect(f, p).directory("reader_text")
}

fn reader_links(reader: &Value) -> Vec<&Value> {
    let runs = reader["runs"].as_array().unwrap();
    assert!(runs.iter().all(|run| run["attachment"] == false));
    runs.iter().filter(|run| run["link"] != "").collect()
}

#[test]
fn activity_reader_preserves_hundreds_of_link_and_rule_blocks() {
    use std::fmt::Write;
    use std::time::{Duration, Instant};

    for (prefix, separator, count) in [
        ("", "\n\n***\n\n", 320),
        ("> ", "\n\n", 512),
        (">> ", "\n>>\n", 512),
    ] {
        let (f, p) = ui_fixture();
        send_ui_fixture(&f, p, state());
        control(&f, p, "open_activity");
        let mut markdown = String::new();
        let mut rendered = String::new();
        for i in 0..count {
            let url = format!("https://id.example.com/{i}");
            write!(markdown, "{prefix}[{url}]({url})").unwrap();
            if prefix.is_empty() {
                markdown.push_str(separator);
                write!(rendered, "{url}\n\n⸻\n\n").unwrap();
            } else {
                write!(rendered, "▎ {url}").unwrap();
                if i + 1 < count {
                    markdown.push_str(separator);
                    rendered.push_str("\n\n");
                }
            }
        }
        if prefix.is_empty() {
            markdown.push_str("End of document");
            rendered.push_str("End of document");
        }
        let started = Instant::now();
        let reader = show_reader_message(&f, p, "large", &markdown);
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "Reader did not settle within the oracle deadline for {prefix:?}: {:?}",
            started.elapsed()
        );
        let text = reader["text"]
            .as_str()
            .unwrap()
            .split_once("\n\n")
            .unwrap_or_else(|| panic!("Reader did not select the message: {}", reader["text"]))
            .1;
        assert_eq!(text, rendered, "paragraph prefix {prefix:?}");
        let links = reader_links(&reader);
        assert_eq!(links.len(), count);
        for (i, run) in links.into_iter().enumerate() {
            assert_eq!(run["link"], format!("https://id.example.com/{i}"));
            assert_eq!(run["text"], run["link"]);
        }
        assert_eq!(f.frames_for(p, "ack_signals").count(), 0);
    }
}

#[test]
fn activity_reader_scales_across_html_and_quoted_rule_boundaries() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    control(&f, p, "open_activity");
    let malformed =
        "> [one](https://example.com)[]()\n[](<https://example.com> \"a\n    ***\nb\")\n    ---";
    let source = format!("{malformed}\n3. [three](https://example.com)\n>\n>    ***");
    let witness = format!("{malformed}\n3. three\n\n⸻");
    let reader = show_reader_message(&f, p, "lazy", &source);
    assert_eq!(
        reader["text"]
            .as_str()
            .unwrap()
            .split_once("\n\n")
            .unwrap()
            .1,
        witness
    );
    let links = reader_links(&reader);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0]["text"], "three");
    assert_eq!(links[0]["link"], "https://example.com");
    control(&f, p, "reader_copy:personal:lazy");
    assert_eq!(inspect(&f, p)["clipboard"], source);

    let note = "\n\n<!-- note -->\n\n";
    let rule = "\n⸻\n";
    let quoted = ("> ", "▎ ");
    let nested = (">> ", "▎ ");
    let plain = ("", "");
    let families = [
        ("standalone", "", plain, "\n***\n", rule, ""),
        ("quoted", "", quoted, "\n\n", "\n\n", ""),
        ("nested", "", nested, "\n>>\n", "\n\n", ""),
        ("html", "<!-- note -->\n\n", quoted, "\n\n", "\n\n", ""),
        ("stars", "", quoted, "\n> ***\n", rule, ""),
        ("underscores", "", quoted, "\n> ___\n", rule, ""),
        (
            "comments",
            "<!-- a -->\n<!-- b -->\n\n",
            nested,
            "\n>> ***\n",
            rule,
            "\n\n<!-- c -->\n<!-- d -->",
        ),
        ("dashes", "", quoted, "\n>\n> - - -\n", "\n\n⸻\n", ""),
        ("interleaved", "", plain, note, note, ""),
        ("quoted-interleaved", "", quoted, note, note, ""),
        (
            "headings",
            "",
            ("> Details\n> ", "▎ Details\n"),
            "\n# Heading\n",
            "\nHeading\n",
            "",
        ),
        ("setext", "", quoted, "\n> ---\n", "\n", ""),
    ];
    let c5 = [("c5-prefix", 0), ("c5-middle", 1), ("c5-suffix", 2)];
    let series = families.into_iter().map(|case| (case, None)).chain(
        c5.into_iter()
            .map(|(name, half)| ((name, "", quoted, "\n\n", "\n\n", ""), Some(half))),
    );
    for (case, halves_before_c5) in series {
        let (family, before, (prefix, rendered_prefix), separator, rendered_separator, after) =
            case;
        let times = [128, 512, 1024].map(|n| {
            let id = format!("{family}-{n}");
            let at = halves_before_c5.map(|halves| n * halves / 2);
            let mut blocks: Vec<_> = (0..n)
                .map(|i| format!("{prefix}[link{i}](https://id.example.com/{i})"))
                .collect();
            let mut rendered: Vec<_> = (0..n)
                .map(|i| format!("{rendered_prefix}link{i}"))
                .collect();
            if let Some(index) = at {
                blocks.insert(index, source.clone());
                rendered.insert(index, witness.clone());
            }
            let message = format!("{before}{}{after}", blocks.join(separator));
            let expected = format!("{before}{}{after}", rendered.join(rendered_separator));
            let start = f.with_output(p, true, str::len);
            let reader = show_reader_message(&f, p, &id, &message);
            let mut links = reader_links(&reader);
            if let Some(index) = at {
                let three = links.remove(index);
                assert_eq!(three["text"], "three", "{id}");
                assert_eq!(three["link"], "https://example.com", "{id}");
            }
            assert_eq!(links.len(), n, "{family}");
            for (i, link) in links.into_iter().enumerate() {
                assert_eq!(link["text"], format!("link{i}"));
                assert_eq!(link["link"], format!("https://id.example.com/{i}"));
            }
            let text = reader["text"]
                .as_str()
                .unwrap()
                .split_once("\n\n")
                .unwrap()
                .1;
            assert_eq!(text, expected, "{id}");
            let rules = if rendered_separator.contains('⸻') {
                n - 1
            } else {
                usize::from(at.is_some())
            };
            assert_eq!(text.matches('⸻').count(), rules, "{id}");
            control(&f, p, &format!("reader_copy:personal:{id}"));
            assert_eq!(inspect(&f, p)["clipboard"], message, "{id}");
            f.with_output(p, true, |log| {
                let mut samples = log[start..]
                    .lines()
                    .filter_map(|line| line.strip_prefix("cito-ui: reader-show-ns "));
                let ns = samples.next().unwrap().parse::<u64>().unwrap();
                assert!(samples.next().is_none());
                std::time::Duration::from_nanos(ns)
            })
        });
        eprintln!("{family} show CPU (128/512/1024): {times:?}");
        // Allow 2x per-block variation, but reject per-link document reparsing (64x).
        assert!(
            times[1] < 8 * times[0] && times[2] < 16 * times[0],
            "{family}: {times:?}"
        );
    }
}

#[test]
fn activity_follows_reader_visibility_without_prefetching_the_compact_list() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    let open = |width| {
        f.send(
            p,
            json!({"op":"test_open_panel","mode":"activity","width":width}),
        )
    };
    let items = ["one", "two"].map(|id| json!({"hub":"personal","signal_id":id,"listener_id":"inbox","from_user":"bob","from_host_name":"desktop","target_harness":"human","target_title":"Inbox","message":"**Preview**","message_truncated":true,"created_at":"2030-01-01T00:00:00Z","unread":true,"row_generation":format!("generation-{id}")}));
    let page = || {
        send_fixture(
            &f,
            p,
            json!({"op":"directory","peers":[],"activity":items,"activity_snapshot":"1:fixture"}),
        )
    };
    let key = |key| f.send(p, json!({"op":"test_directory_key","key":key}));
    let requests = || {
        f.frames_for(p, "read_activity_message")
            .map(|request| request["signal_id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };

    open(719);
    page();
    f.send(p, json!({"op":"test_clipboard","text":"Unchanged"}));
    key("down");
    let compact = inspect(&f, p);
    assert_eq!(compact["directory_selected_id"], "two");
    assert_eq!(compact.directory("message_reader")["hidden"], true);
    assert!(requests().is_empty());

    f.send(
        p,
        json!({"op":"test_resize_panel","width":720,"height":440}),
    );
    let split = inspect(&f, p);
    assert_eq!(split.directory("message_reader")["hidden"], false);
    assert_eq!(requests(), ["two"]);
    page(); // A passive repaint does not duplicate an in-flight read.
    key("up");
    key("down");
    inspect(&f, p);
    assert_eq!(requests(), ["two", "one", "two"]);

    f.send(
        p,
        json!({"op":"test_resize_panel","width":719,"height":440}),
    );
    key("up");
    assert_eq!(inspect(&f, p).directory("message_reader")["hidden"], true);
    assert_eq!(requests(), ["two", "one", "two"]);
    control(&f, p, "activity_row:personal:one");
    assert_eq!(inspect(&f, p).directory("message_reader")["hidden"], false);
    assert_eq!(requests(), ["two", "one", "two", "one"]);

    f.send(
        p,
        json!({"op":"test_resize_panel","width":736,"height":440}),
    );
    control(&f, p, "close_directory");
    assert_eq!(inspect(&f, p)["directory_open"], false);
    open(736);
    page();
    let reopened = inspect(&f, p);
    assert_eq!(reopened["directory_selected_id"], "one");
    assert_eq!(requests(), ["two", "one", "two", "one", "one"]);
    assert_eq!(reopened["clipboard"], "Unchanged");
    assert_eq!(
        reopened.directory("mark_read_activity:personal:one")["enabled"],
        true
    );
    assert_eq!(f.frames_for(p, "ack_signals").count(), 0);
}

#[test]
fn activity_resumes_visible_reads_when_directory_confirmations_settle() {
    use super::directory::directory_command;

    let f = Fixture::new(json!({}));
    let caller = f.provider("delivered_unconfirmed");
    f.daemon(&[]);
    f.tool("cito_listen", json!({"about":"Review"}), caller.clone());
    for n in 1..=3 {
        let message = format!("Review {n}: {} End {n}", "details ".repeat(80));
        f.tool(
            "cito_send",
            json!({"to":"@self","message":message}),
            caller.clone(),
        );
        wait(|| f.snapshot()["unread_count"] == n);
    }
    let ui = start(&f);
    f.send(ui, f.snapshot());
    f.send(
        ui,
        json!({"op":"test_open_panel","mode":"activity","width":719}),
    );
    f.send(ui, json!({"op":"test_clipboard","text":"Unchanged"}));
    control(&f, ui, "act_filter:unread");
    let page = f.action_ok(latest(&f, ui, "query_directory"));
    let ids: Vec<_> = page["activity"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            assert_eq!(item["message_truncated"], true);
            item["signal_id"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(ids.len(), 3);
    let keys = page["activity"]
        .as_array()
        .unwrap()
        .iter()
        .map(super::directory::received_key)
        .collect::<Vec<_>>();
    f.send(ui, page);
    let resize = |width| {
        f.send(
            ui,
            json!({"op":"test_resize_panel","width":width,"height":440}),
        )
    };
    let escape = || f.send(ui, json!({"op":"test_directory_key","key":"escape"}));
    let reads = || f.frames_for(ui, "read_activity_message").count();
    let open = |id: &str, command| {
        if id == "activity_list_actions" {
            directory_command(&f, ui, id, command);
        } else {
            f.send(
                ui,
                json!({"op":"test_directory_pointer_menu","id":id,"title":command}),
            );
        }
        let sheet = inspect_mounted(&f, ui).directory("confirmation_sheet");
        assert!(sheet["instance"].is_string(), "{command}");
        sheet["instance"].clone()
    };
    let check_read = |index: usize, focus: &str| {
        let pending = inspect_mounted(&f, ui);
        assert!(pending.directory("confirmation_sheet").is_null());
        assert_eq!(pending.directory("message_reader")["hidden"], false);
        assert_eq!(pending["directory_selected_id"], ids[index]);
        assert_eq!(reads(), index + 1);
        let request = f
            .frames_for(ui, "read_activity_message")
            .next_back()
            .unwrap();
        assert_eq!(request["signal_id"], ids[index]);
        let body = f.action_ok(request);
        f.send(ui, body.clone());
        let full = inspect_mounted(&f, ui);
        assert!(full.directory("reader_text")["text"]
            .as_str()
            .unwrap()
            .ends_with(body["message"].as_str().unwrap()));
        for state in [pending, full] {
            assert_eq!(state.directory(focus)["focused"], true, "{focus}");
            assert_eq!(state["clipboard"], "Unchanged");
        }
        assert_eq!(reads(), index + 1);
        assert_eq!(f.snapshot()["unread_count"], 3 - index);
        for op in [
            "ack_signals",
            "mark_activity_read",
            "clear_activity_history",
            "copy_activity_message",
        ] {
            assert_eq!(f.frames_for(ui, op).count(), 0, "{op}");
        }
    };

    // An exact removal stays valid across a resize, but not a change of target.
    let row = format!("activity_row:{}", keys[0]);
    open(&row, "Remove…");
    escape();
    assert_eq!(
        inspect_mounted(&f, ui).directory("message_reader")["hidden"],
        true
    );
    assert_eq!(reads(), 0);
    open(&row, "Remove…");
    resize(736);
    assert_eq!(
        inspect_mounted(&f, ui).directory("message_reader")["hidden"],
        false
    );
    assert_eq!(reads(), 0);
    escape();
    check_read(0, "directory_table");

    // Another client acknowledges only the selected message.
    let replace = |index: usize| {
        f.action_ok(json!({"op":"ack_signals","hub":"local","signal_id":ids[index]}));
        let queries = f.frames_for(ui, "query_directory").count();
        f.send(ui, f.snapshot());
        wait(|| f.frames_for(ui, "query_directory").count() > queries);
        f.send(ui, f.action_ok(latest(&f, ui, "query_directory")));
        let replaced = inspect_mounted(&f, ui);
        assert_eq!(replaced["directory_selected_id"], ids[index + 1]);
        replaced
    };
    let sheet = open("activity_list_actions", "Mark All Read");
    assert_eq!(
        replace(0).directory("confirmation_sheet")["instance"],
        sheet
    );
    assert_eq!(reads(), 1);
    escape();
    check_read(1, "activity_list_actions");

    open(&format!("activity_row:{}", keys[1]), "Remove…");
    assert_eq!(
        replace(1).directory("directory_warning_label")["text"],
        "The message changed. Review it and try again."
    );
    check_read(2, "directory_table");

    // Neither submission nor its pending-control repaint may fetch the target.
    resize(719);
    for (invoker, command, op) in [
        (
            format!("activity_row:{}", keys[2]),
            "Remove…",
            "clear_activity_history",
        ),
        (
            "activity_list_actions".into(),
            "Clear History",
            "clear_activity_history_protected",
        ),
    ] {
        control(&f, ui, "close_directory");
        f.send(ui, json!({"op":"test_open_panel","mode":"activity"}));
        f.send(ui, f.action_ok(latest(&f, ui, "open_directory")));
        open(&invoker, command);
        resize(736);
        control(&f, ui, "confirmation_accept");
        assert_eq!(latest(&f, ui, op)["op"], op);
        assert_eq!(reads(), 3);
        resize(719);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum ActivityDeleteOutcome {
    Commit,
    Reject,
    LateCommit,
    NoReceipt,
}

#[test]
fn activity_waits_for_delete_settlement_across_delayed_directory_pages() {
    use ActivityDeleteOutcome::*;
    check_delayed_activity_deletes([
        ("Remove…", true, Commit),
        ("Remove…", false, Commit),
        ("Clear History", true, Commit),
        ("Remove…", true, Reject),
        ("Clear History", true, Reject),
    ]);
}

#[test]
fn activity_single_delete_settles_late_or_missing_receipts() {
    use ActivityDeleteOutcome::*;
    check_delayed_activity_deletes([("Remove…", true, LateCommit), ("Remove…", true, NoReceipt)]);
}

#[test]
fn activity_bulk_delete_settles_late_or_missing_receipts() {
    use ActivityDeleteOutcome::*;
    check_delayed_activity_deletes([
        ("Clear History", true, LateCommit),
        ("Clear History", true, NoReceipt),
    ]);
}

#[test]
fn expired_bulk_clear_does_not_own_other_hubs_or_survive_retirement() {
    let host = Fixture::new(json!({}));
    let (_, port) = host.hub();
    let f = Fixture::new(json!({"default_hub":"local","hubs":{
        "local":{"url":"local://"},
        "work":{"url":format!("http://127.0.0.1:{port}"),"authMode":"none"}
    }}));
    let sender = f.provider("delivered_unconfirmed");
    f.recording_daemon();
    f.tool(
        "cito_listen",
        json!({"hub":"work","about":"Review"}),
        sender.clone(),
    );
    f.tool(
        "cito_send",
        json!({"hub":"work","to":"@self","message":"Review on work"}),
        sender,
    );
    wait(|| f.snapshot()["unread_count"] == 1);
    let seed = |start, end| {
        f.db("state.sqlite").execute("WITH RECURSIVE deliveries(n) AS (SELECT ? UNION ALL SELECT n+1 FROM deliveries WHERE n<?) INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,hub_url,principal_id) SELECT hub,'review-'||n,listener_id,1000+n,1,'bob','desktop','Review','Ready','now',?,'RECEIVED',hub_url,principal_id FROM local_listeners CROSS JOIN deliveries WHERE hub='local' AND harness='human' AND status='ACTIVE'", &[json!(start), json!(end), json!(cito_native::plugins::now_ms() + 120_000)]).unwrap();
    };
    seed(1, 81);
    let ui = f.spawn(test_ui_binary(), &[], &[("CITO_UI_RECEIPT_TIMEOUT", "2")]);
    f.send(ui, f.snapshot());
    control(&f, ui, "open_activity");
    control(&f, ui, "act_filter:all");
    let pick = |hub| {
        f.send(
            ui,
            json!({"op":"test_pick","id":"directory_hub_picker","choice":hub}),
        )
    };
    let query = || latest(&f, ui, "query_directory");
    let project = || {
        f.send(ui, f.action_ok(query()));
        inspect_mounted(&f, ui)
    };
    pick("work");
    assert_eq!(query()["hub"], "work");
    assert_eq!(
        project().directory("activity_list_actions")["enabled"],
        true
    );
    super::directory::directory_command(&f, ui, "activity_list_actions", "Clear History");
    control(&f, ui, "confirmation_accept");
    let clear = latest(&f, ui, "clear_activity_history_protected");
    assert_eq!(clear["hub"], "work");
    // Do not submit the clear or deliver a result: observe the real receipt timer.
    wait(|| {
        inspect_mounted(&f, ui).directory("directory_warning_label")["text"]
            == "No confirmation was received. Refresh before retrying."
    });
    assert_eq!(
        inspect_mounted(&f, ui).directory("activity_list_actions")["enabled"],
        false
    );
    pick("local");
    let local = project();
    assert_eq!(local["directory_hub"], "local");
    assert_eq!(local.directory("activity_list_actions")["enabled"], true);
    assert_eq!(local.directory("activity_next_page")["enabled"], true);

    // Retiring work clamps the now-hidden picker to All Hubs, which would
    // overlap the expired clear if the revoked mutation still owned a fence.
    f.action_ok(json!({"op":"setup_toggle_hub","hub":"work","enabled":false}));
    f.send(ui, f.snapshot());
    assert_eq!(query()["hub"], "");
    let all = project();
    assert_eq!(all.directory("directory_hub_picker")["hidden"], true);
    assert_eq!(
        all.directory("activity_list_actions")["options"][0]["enabled"],
        true
    );
    assert_eq!(all.directory("activity_next_page")["enabled"], true);
    control(&f, ui, "activity_next_page");
    let continuation = query();
    assert_eq!(continuation["activity_offset"], 80);
    seed(82, 82);
    let tail = f.action_ok(continuation);
    assert_eq!(
        tail["unread_count"].as_u64(),
        Some(all["unread_count"].as_u64().unwrap() + 1)
    );
    assert_eq!(tail["activity_unread_count"], all["unread_count"]);
    f.send(ui, tail.clone());
    assert_eq!(
        inspect_mounted(&f, ui)["unread_count"],
        tail["unread_count"]
    );
    control(&f, ui, "open_activity");
    let first = latest(&f, ui, "open_directory");
    assert!(first.get("activity_offset").is_none());
    assert_eq!(f.action_ok(first)["activity_offset"], 0);
}

fn check_delayed_activity_deletes(
    cases: impl IntoIterator<Item = (&'static str, bool, ActivityDeleteOutcome)>,
) {
    use super::directory::directory_command;
    use ActivityDeleteOutcome::*;
    for (command, unread, outcome) in cases {
        let f = Fixture::new(json!({}));
        let caller = f.provider("delivered_unconfirmed");
        f.recording_daemon();
        f.tool("cito_listen", json!({"about":"Review"}), caller.clone());
        let publish = |label: &str, count: usize| {
            let message = format!("{label}: {}", "details ".repeat(80));
            f.tool(
                "cito_send",
                json!({"to":"@self","message":message}),
                caller.clone(),
            );
            wait(|| f.snapshot()["unread_count"] == count);
        };
        publish("Original", 1);
        if !unread {
            f.action_ok(json!({"op":"ack_signals","ack_all":true}));
        }
        let expires = matches!(outcome, LateCommit | NoReceipt);
        let ui = if expires {
            // Leave time for the native close/open and query round trips before
            // asserting the pre-expiry fence; expiry still exercises the real timer.
            f.spawn(test_ui_binary(), &[], &[("CITO_UI_RECEIPT_TIMEOUT", "8")])
        } else {
            start(&f)
        };
        f.send(ui, f.snapshot());
        f.send(
            ui,
            json!({"op":"test_open_panel","mode":"activity","width":719}),
        );
        f.send(ui, json!({"op":"test_clipboard","text":"Unchanged"}));
        let page = f.action_ok(latest(&f, ui, "open_directory"));
        assert_eq!(page["activity_filter"], "me");
        let original = page["activity"][0]["signal_id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(page["activity"][0]["unread"], unread);
        assert_eq!(page["activity"][0]["message_truncated"], true);
        let original_key = super::directory::received_key(&page["activity"][0]);
        f.send(ui, page);
        let bulk = command == "Clear History";
        let (invoker, op) = if bulk {
            (
                "activity_list_actions".to_owned(),
                "clear_activity_history_protected",
            )
        } else {
            (
                format!("activity_row:{original_key}"),
                "clear_activity_history",
            )
        };
        let submit = || {
            if bulk {
                directory_command(&f, ui, &invoker, command);
            } else {
                f.send(
                    ui,
                    json!({"op":"test_directory_pointer_menu","id":invoker,"title":command}),
                );
            }
        };
        if unread {
            submit();
            assert!(inspect_mounted(&f, ui)
                .directory("confirmation_sheet")
                .is_object());
        }
        // Keep this genuine query result in transit until after the delete is emitted.
        publish("Arrival", usize::from(unread) + 1);
        f.send(ui, f.snapshot());
        let delayed = f.action_ok(latest(&f, ui, "query_directory"));
        let arrival = delayed["activity"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["signal_id"] != original)
            .unwrap();
        let arrival_key = super::directory::received_key(arrival);
        let arrival = arrival["signal_id"].clone();
        let resize = || {
            f.send(
                ui,
                json!({"op":"test_resize_panel","width":736,"height":440}),
            )
        };
        if unread {
            resize();
            control(&f, ui, "confirmation_accept");
        } else {
            submit();
            resize();
        }
        let delete = latest(&f, ui, op);
        assert!(delete["request_id"].is_string());
        let reads = || f.frames_for(ui, "read_activity_message").count();
        assert_eq!(reads(), 0);
        f.send(ui, delayed);
        let pending = inspect_mounted(&f, ui);
        assert_eq!(pending["directory_selected_id"], original);
        assert_eq!(pending.directory("message_reader")["hidden"], false);
        assert!(pending.directory("confirmation_sheet").is_null());
        assert_eq!(reads(), 0, "{command}, unread={unread}");
        if bulk && outcome == Commit {
            // A different row in the same scope is also deferred until the refresh.
            control(&f, ui, &format!("activity_row:{arrival_key}"));
            assert_eq!(inspect_mounted(&f, ui)["directory_selected_id"], arrival);
            assert_eq!(reads(), 0);
        }
        let check_fenced = || {
            let state = inspect_mounted(&f, ui);
            assert_eq!(state["directory_selected_id"], original);
            assert_eq!(state.directory("message_reader")["hidden"], false);
            assert_eq!(reads(), 0, "{command}");
            let actions = state.directory("activity_list_actions");
            assert_eq!(actions["enabled"], !bulk);
            assert_eq!(actions["options"][0]["enabled"], !bulk);
            assert_eq!(actions["options"][1]["enabled"], !bulk);
            if bulk {
                directory_command(&f, ui, "activity_list_actions", "Mark All Read");
                assert!(inspect_mounted(&f, ui)
                    .directory("confirmation_sheet")
                    .is_null());
            }
        };
        let stale = expires.then(|| {
            // An inspection reply on stderr does not fence the action queue on stdout.
            // Never replay a previous visit's request while the new one is in flight.
            let next_page = |op: &str, event: Value| {
                let before = f.frames_for(ui, op).count();
                f.send(ui, event);
                wait(|| f.frames_for(ui, op).count() > before);
                f.action_ok(f.frames_for(ui, op).nth(before).unwrap())
            };
            let unread_page = || {
                next_page(
                    "query_directory",
                    json!({"op":"test_control","id":"act_filter:unread"}),
                )
            };
            let overlap = unread_page();
            assert_eq!(overlap["activity_filter"], "unread");
            assert!(overlap["activity_bulk"]["mark_read_snapshot"].is_string());
            f.send(ui, overlap);
            check_fenced();
            control(&f, ui, "close_directory");
            let reopened = next_page(
                "open_directory",
                json!({"op":"test_open_panel","mode":"activity","width":736}),
            );
            assert_eq!(reopened["activity_filter"], "unread");
            f.send(ui, reopened);
            check_fenced();
            // Issue another same-selector query before expiry but withhold the page.
            unread_page()
        });
        let queries = || f.frames_for(ui, "query_directory").count();
        let before = queries();
        if outcome == Reject {
            f.db("state.sqlite").execute("CREATE TRIGGER keep_history BEFORE UPDATE OF activity_hidden ON local_signals BEGIN SELECT RAISE(ABORT, 'Keep history'); END", &[]).unwrap();
        }
        let receipt = (outcome != NoReceipt).then(|| {
            let (status, result) = f.action(delete.clone());
            assert_eq!(
                status,
                if outcome == Reject { 400 } else { 200 },
                "{result}"
            );
            let receipt = || {
                ui_frames(&f).into_iter().find(|frame| {
                    frame["request_id"] == delete["request_id"] && frame["source_op"] == op
                })
            };
            wait(|| receipt().is_some());
            receipt().unwrap()
        });
        if let Some(stale) = stale {
            wait(|| queries() > before);
            let fresh = f.action_ok(latest(&f, ui, "query_directory"));
            assert_ne!(stale["request_id"], fresh["request_id"]);
            f.send(ui, stale);
            check_fenced();
            // Settle late receipts on both sides of the authoritative page.
            if outcome == NoReceipt || bulk {
                f.send(ui, fresh);
                let state = inspect_mounted(&f, ui);
                assert_eq!(state.directory("activity_list_actions")["enabled"], true);
                assert_eq!(reads(), 1);
            }
        }
        if let Some(receipt) = receipt {
            f.send(ui, receipt);
        }
        let survived = matches!(outcome, Reject | NoReceipt);
        if outcome == Reject {
            assert_eq!(
                inspect_mounted(&f, ui).directory("directory_warning_label")["hidden"],
                false
            );
        }
        if survived {
            // Suppression was not an attempt; no repaint or manual retry is needed.
            assert_eq!(
                latest(&f, ui, "read_activity_message")["signal_id"],
                original
            );
        } else {
            let updated = f.action_ok(latest(&f, ui, "query_directory"));
            assert!(queries() > before);
            assert_eq!(updated["activity_total"], 1);
            assert_eq!(updated["activity"][0]["signal_id"], arrival);
            f.send(ui, updated);
            assert_eq!(
                latest(&f, ui, "read_activity_message")["signal_id"],
                arrival
            );
        }
        f.send(ui, f.action_ok(latest(&f, ui, "read_activity_message")));
        let full = inspect_mounted(&f, ui);
        assert_eq!(full["clipboard"], "Unchanged");
        assert!(full.directory("reader_text")["text"]
            .as_str()
            .unwrap()
            .ends_with("details"));
        assert_eq!(reads(), 1);
        assert_eq!(f.frames_for(ui, "ack_signals").count(), 0);
        assert_eq!(f.frames_for(ui, "mark_activity_read").count(), 0);
        assert_eq!(f.snapshot()["unread_count"], if survived { 2 } else { 1 });
    }
}

#[test]
fn timed_out_send_settles_from_the_daemons_reference_without_replacing_a_new_edit() {
    use super::lazy_rendering::render_state;

    let f = Fixture::new(json!({}));
    let caller = f.provider("delivered_unconfirmed");
    f.recording_daemon();
    f.tool("cito_listen", json!({"about":"Receipt target"}), caller);
    let ui = f.spawn(
        test_ui_binary(),
        &[],
        &[("CITO_UI_RECEIPT_TIMEOUT", "0.35")],
    );
    f.send(ui, f.snapshot());
    f.send(ui, json!({"op":"test_open_panel","surface":"directory"}));
    let page = f.action_ok(latest(&f, ui, "open_directory"));
    let peer = page["peers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["harness"] == "fixture")
        .unwrap();
    let target = peer["scoped_id"].as_str().unwrap();
    let message = format!("msg_dir:{target}");
    f.send(ui, page.clone());
    control(&f, ui, &format!("dir_peer:{target}"));
    control(&f, ui, &message);
    f.send(ui, json!({"op":"test_focus_field","id":"composer_input"}));
    let press_return = || {
        f.send(
            ui,
            json!({"op":"test_key_event","surface":"directory","character":"\r","key_code":36}),
        )
    };
    f.send(
        ui,
        json!({"op":"test_editor_marked","surface":"directory","value":"編集中"}),
    );
    assert!(inspect(&f, ui)["field_editors"]
        .as_array()
        .unwrap()
        .iter()
        .any(|editor| editor["id"] == "composer_input" && editor["marked"] == true));
    control(&f, ui, "composer_send"); // AXPress uses the same IME guard.
    f.send(
        ui,
        json!({"op":"test_control","id":"composer_send","pointer":true}),
    );
    assert_eq!(inspect(&f, ui)["composer_open"], true);
    assert_eq!(f.frames_for(ui, "send_signal").count(), 0);
    press_return();
    assert_eq!(inspect(&f, ui)["composer_open"], true);
    assert_eq!(f.frames_for(ui, "send_signal").count(), 0);
    f.send(ui, json!({"op":"test_end_editing"}));
    f.send(
        ui,
        json!({"op":"test_composer_input","value":"Submitted text"}),
    );
    f.send(ui, json!({"op":"test_focus_field","id":"directory_table"}));
    f.send(ui, json!({"op":"test_composer_time","seconds":100}));
    press_return();
    let copied = inspect(&f, ui);
    assert_eq!(copied["clipboard"], peer["copy_address"]);
    assert_eq!(copied.directory("composer_input")["text"], "Submitted text");
    assert_eq!(f.frames_for(ui, "send_signal").count(), 0);
    f.send(ui, json!({"op":"test_focus_field","id":"composer_send"}));
    f.send(
        ui,
        json!({"op":"test_directory_key","key":"space","via":"responder"}),
    );
    let submitted = latest(&f, ui, "send_signal");
    let receipt = settlement::publish_and_hold_receipt(&f, &submitted);
    assert_eq!(receipt["ok"], true);
    let published = f
        .db("hub.sqlite")
        .query(
            "SELECT signal_id FROM hub_signals WHERE signal_id IS NOT NULL",
            &[],
        )
        .unwrap();
    assert_eq!(published.len(), 1);
    let raw = published[0]["signal_id"].as_str().unwrap();
    assert_eq!(receipt["signal_id"], format!("local:{raw}"));

    wait(|| {
        inspect(&f, ui).directory("composer_error")["text"]
            == "Send outcome unknown. Check Activity before retrying."
    });
    assert_eq!(render_state(&f, ui)["composer_reference"], Value::Null);
    f.send(ui, json!({"op":"test_composer_time","seconds":1901}));
    press_return();
    control(&f, ui, "composer_send");
    let expired = inspect(&f, ui);
    assert_eq!(expired.directory("composer_send")["enabled"], false);
    assert_eq!(
        expired.directory("composer_input")["text"],
        "Submitted text"
    );
    assert!(expired.directory("composer_error")["text"]
        .as_str()
        .unwrap()
        .contains("Edit the draft"));
    assert_eq!(f.frames_for(ui, "send_signal").count(), 1);
    f.send(
        ui,
        json!({"op":"test_composer_input","value":"A newer edit"}),
    );
    // The field schedules its layout after AppKit finishes editing.
    wait(|| inspect(&f, ui).directory("composer_send")["enabled"] == true);
    f.send(ui, receipt.clone());
    assert_eq!(
        inspect(&f, ui).directory("composer_input")["text"],
        "A newer edit"
    );
    assert_eq!(
        render_state(&f, ui)["composer_reference"],
        json!({"hub":"local","signal_id":receipt["signal_id"]})
    );
    control(&f, ui, "dir_mode:activity");
    control(&f, ui, "dir_mode:directory");
    f.send(ui, receipt);
    assert_eq!(render_state(&f, ui)["composer_reference"], Value::Null);
    assert_eq!(f.frames_for(ui, "send_signal").count(), 1);
}

#[test]
fn copy_in_settings_releases_the_mounted_inbox_copy_feedback_immediately() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    let endpoint = "https://work.example.com/mcp";
    cfg["hubs"][1]["mcp_enabled"] = json!(true);
    cfg["hubs"][1]["mcp_url"] = json!(endpoint);
    super::settlement::open_settings(&f, p, &cfg, "apps");
    f.send(
        p,
        json!({"op":"test_open_panel","surface":"directory","mode":"activity"}),
    );
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":[{
        "hub":"personal","signal_id":"copy","listener_id":"agent","from_user":"bob","from_host_name":"laptop",
        "target_harness":"fixture","target_title":"Session","message":"Inbox body","created_at":"2030-01-01T00:00:00Z","unread":true
    }],"activity_filter":"me"}),
    );
    let reader_copy = "reader_copy:personal:copy";
    f.send(p, json!({"op":"test_control","id":reader_copy}));
    let inbox = inspect_mounted(&f, p);
    assert_eq!(inbox.directory(reader_copy)["text"], "✓ Copied");
    assert_eq!(inbox["clipboard"], "Inbox body");
    f.send(
        p,
        json!({"op":"test_control","id":"copy_connector_mcp_url"}),
    );
    let settings = inspect_mounted(&f, p);
    assert_eq!(settings.directory(reader_copy)["text"], "Copy");
    assert_eq!(
        settings.directory(reader_copy)["instance"],
        inbox.directory(reader_copy)["instance"]
    );
    assert_eq!(settings["clipboard"], endpoint);
}

#[test]
fn delayed_activity_copy_requires_the_original_scope_and_clipboard() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    control(&f, p, "open_activity");
    let item = json!({"hub":"personal","signal_id":"long","listener_id":"agent","from_user":"bob","from_host_name":"laptop","target_harness":"fixture","target_title":"Session","message":"Preview","message_truncated":true,"created_at":"2030-01-01T00:00:00Z","unread":true});
    let mut other = item.clone();
    other["signal_id"] = json!("other");
    let projection = json!({"op":"directory","peers":[],"activity":[item, other],"activity_total":2,"activity_filter":"me","activity_query":"","activity_snapshot":"1:fixture"});
    send_fixture(&f, p, projection.clone());
    let copy = || {
        control(&f, p, "reader_copy:personal:long");
        latest(&f, p, "copy_activity_message")
    };
    let raw = "**Full** `body`\n\n👩‍💻";
    let reply = |request: Value| {
        f.send(
            p,
            json!({"op":"activity_message","request_id":request["request_id"],"message":raw}),
        );
        inspect(&f, p)
    };
    let request = copy();
    f.send(p, json!({"op":"test_clipboard","text":"External edit"}));
    assert_eq!(reply(request)["clipboard"], "External edit");
    let request = copy();
    control(&f, p, "dir_mode:directory");
    control(&f, p, "dir_mode:activity");
    send_fixture(&f, p, projection.clone());
    assert_eq!(reply(request)["clipboard"], "External edit");
    let request = copy();
    f.send(p, json!({"op":"test_directory_key","key":"down"}));
    let moved = reply(request);
    assert_eq!(moved["directory_selected_id"], "other");
    assert_eq!(moved["clipboard"], "External edit");
    f.send(p, json!({"op":"test_directory_key","key":"up"}));
    let request = copy();
    let mut replacement = projection;
    replacement["activity"][0]["message"] = json!("New preview, same ID");
    send_fixture(&f, p, replacement);
    let replaced = reply(request);
    assert_eq!(replaced["directory_selected_id"], "long");
    assert_eq!(replaced["clipboard"], "External edit");
    assert_eq!(reply(copy())["clipboard"], raw);
}

#[test]
fn v45_activity_copy_survives_cell_replacement_and_confirmation_stays_mounted() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    control(&f, p, "open_activity");
    let item = json!({"hub":"personal","signal_id":"stable","listener_id":"agent","from_user":"bob","from_host_name":"laptop","from_title":"Build","target_harness":"fixture","target_title":"Session","target_scoped_id":"personal:agent","message":"Build ready","created_at":"2030-01-01T00:00:00Z","unread":true,"for_me":true});
    let mut frame = json!({"op":"directory","peers":[],"activity":[item],"activity_total":1,"activity_filter":"me","activity_query":"","activity_snapshot":"1:fixture","activity_bulk":{"version":1,"clear_history_snapshot":"fixture-clear"},"warnings":[]});
    send_fixture(&f, p, frame.clone());
    // Keep feedback live across the native sheet and multiple snapshot round trips.
    // The final peer copy below still exercises the production expiration timer.
    let copy_activity = || {
        let id = "reader_copy:personal:stable";
        control(&f, p, id);
        f.send(
            p,
            json!({"op":"test_expire_copy_feedback","id":id,"after_seconds":8}),
        );
    };
    copy_activity();
    f.send(p, json!({"op":"test_directory_menu_command","id":"activity_list_actions","title":"Clear History"}));
    let before = inspect(&f, p);
    let confirm = before.directory("confirmation_cancel");
    frame["activity"][0]["message"] = json!("Build ready with details");
    send_fixture(&f, p, frame.clone());
    let after = inspect(&f, p);
    assert_eq!(
        after.directory("confirmation_cancel")["instance"],
        confirm["instance"]
    );
    assert_eq!(after.directory("confirmation_cancel")["focused"], true);
    let underlying = after.directory("reader_copy:personal:stable");
    assert_eq!(underlying["hidden"], false);
    control(&f, p, "confirmation_cancel");
    assert_eq!(
        inspect(&f, p).directory("reader_copy:personal:stable")["text"],
        "✓ Copied"
    );
    assert!(
        after["activity_copy_remaining"]["personal:stable"]
            .as_f64()
            .unwrap()
            > 0.0
    );
    // Switching away forces a peer cell to replace the activity row before it returns.
    copy_activity();
    control(&f, p, "dir_mode:directory");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[peer("replacement")]}),
    );
    control(&f, p, "copy_dir:personal:replacement");
    control(&f, p, "dir_mode:activity");
    send_fixture(&f, p, frame);
    let copied = inspect_mounted(&f, p);
    assert_eq!(
        copied.directory("reader_copy:personal:stable")["text"],
        "Copy"
    );
    assert_eq!(copied["activity_copy_remaining"], json!({}));
    let remaining = copied["directory_copy_remaining"]["personal:replacement"]
        .as_f64()
        .unwrap();
    assert!(remaining > 0.0);
    // The peer was copied last. After its deadline both caches should release their IDs.
    use std::time::{Duration, Instant};
    std::thread::sleep(Duration::from_secs_f64(remaining));
    // A busy main run loop may deliver the timer after its scheduled deadline.
    let deadline = Instant::now() + Duration::from_secs(3);
    let empty = json!({});
    loop {
        let expired = inspect(&f, p);
        if expired["directory_copy_remaining"] == empty
            && expired["activity_copy_remaining"] == empty
        {
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "Copy feedback did not expire; last snapshot: {expired}"
        );
        std::thread::sleep(remaining.min(Duration::from_millis(50)));
    }
}

#[test]
fn invalid_rename_shows_banner_without_replacing_the_focused_editor() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    f.send(p, json!({"op":"test_menu_open"}));
    pick(&f, p, "more:personal:repo-abcdefghijkl", "rename");
    f.send(p, json!({"op":"test_settings_input","id":"rename_field:personal:repo-abcdefghijkl","value":"   "}));
    f.send(
        p,
        json!({"op":"test_focus_field","id":"rename_field:personal:repo-abcdefghijkl"}),
    );
    let before = inspect(&f, p);
    assert_eq!(before["field_editors"][0]["attached"], true);
    f.send(p, json!({"op":"test_menu_key","key":"return"}));
    let rejected = inspect(&f, p);
    assert!(!rejected.menu("menu_error_row").is_null());
    assert_eq!(
        rejected["rename_field_identity"],
        before["rename_field_identity"]
    );
    for key in [
        "instance",
        "id",
        "attached",
        "selection_location",
        "selection_length",
    ] {
        assert_eq!(
            rejected["field_editors"][0][key], before["field_editors"][0][key],
            "{key}"
        );
    }
    assert!(f.frames_for(p, "rename_session").next().is_none());
    control(&f, p, "dismiss_menu_error");
    let dismissed = inspect(&f, p);
    assert!(dismissed.menu("menu_error_row").is_null());
    assert_eq!(
        dismissed["field_editors"][0]["instance"],
        before["field_editors"][0]["instance"]
    );
    let id = "rename_field:personal:repo-abcdefghijkl";
    f.send(p, json!({"op":"test_menu_key","key":"escape"}));
    assert!(inspect(&f, p).menu(id).is_null());
    pick(&f, p, "more:personal:repo-abcdefghijkl", "rename");
    input(&f, p, id, "Example agjpqy");
    f.send(p, json!({"op":"test_focus_field","id":id}));
    f.send(p, json!({"op":"test_menu_key","key":"return"}));
    assert!(inspect(&f, p).menu(id).is_null());
    let action = latest(&f, p, "rename_session");
    assert_eq!(action["title"], "Example agjpqy");
    assert_eq!(f.frames_for(p, "rename_session").count(), 1);
}

#[test]
fn app_receipt_updates_only_its_tab_while_a_channel_editor_is_composing() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    send_ui_fixture(&f, p, state_with_settings(cfg.clone()));
    control(&f, p, "open_settings");
    let app = cfg["apps"][0]["id"].as_str().unwrap();
    let maintenance = format!("app_maintenance:{app}");
    let feedback = format!("app_maintenance_feedback:{app}");
    let status = format!("settings_app_status:{app}");
    f.send(
        p,
        json!({"op":"test_settings_menu_command","id":maintenance,"title":"Check & Repair"}),
    );
    let request = latest(&f, p, "setup_apply");
    assert_eq!(inspect(&f, p).settings(&feedback)["text"], "Checking…");
    control(&f, p, "settings_tab:channels");
    let field = "channel_field:channel:account";
    f.send(p, json!({"op":"test_focus_field","id":field}));
    f.send(
        p,
        json!({"op":"test_clipboard","text":"account".repeat(32)}),
    );
    f.send(p, json!({"op":"test_settings_key","key":"command-v"}));
    f.send(
        p,
        json!({"op":"test_editor_marked","value":"draft","reveal_caret":true}),
    );
    let before = inspect(&f, p);
    let editor = &before["field_editors"][0];
    assert_eq!(editor["marked"], true);
    assert_eq!(editor["can_undo"], true);
    assert!(editor["visible_x"].as_f64().unwrap() > 0.0);
    let assert_same_editor = |snapshot: &Value| {
        // AppKit may end its event-driven undo group between frames.
        for key in [
            "instance",
            "id",
            "attached",
            "marked",
            "can_undo",
            "selection_location",
            "selection_length",
            "visible_x",
        ] {
            assert_eq!(snapshot["field_editors"][0][key], editor[key], "{key}");
        }
    };

    cfg["apps"][0]["needs_reload"] = json!(true);
    f.send(p, json!({"op":"settings","ok":true,"source_op":"setup_apply","request_id":request["request_id"],"settings":cfg}));
    let after = inspect(&f, p);
    assert_same_editor(&after);
    assert_eq!(
        after.settings(field)["instance"],
        before.settings(field)["instance"]
    );
    assert_eq!(
        after["settings_rebuild_deferred"], false,
        "an unrelated receipt must not queue a channel rebuild"
    );
    assert_eq!(after["pending_app_checks"], json!([]));
    assert_eq!(
        after.settings(&status)["text"],
        "Reload Needed · Reload or restart the app to pick up setup."
    );
    let hub_row = after.settings("settings_hub:personal");
    assert!(hub_row["instance"].is_string());
    assert_eq!(
        hub_row["instance"],
        before.settings("settings_hub:personal")["instance"]
    );

    cfg["hubs"][0]["human_paused"] = json!(true);
    f.send(p, json!({"op":"settings","settings":cfg}));
    let paused = inspect(&f, p);
    assert_eq!(paused["settings_rebuild_deferred"], true);
    assert_same_editor(&paused);
    assert_eq!(
        paused.settings("settings_hub:personal")["instance"],
        hub_row["instance"]
    );
    f.send(p, json!({"op":"test_end_editing"}));
    assert_eq!(
        inspect(&f, p).settings("toggle_inbox")["text"],
        "Resume Inbox"
    );
}

#[test]
fn channel_save_expiry_preserves_the_active_marked_text_editor() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["channels"][0]["configured"] = json!(true);
    cfg["channels"][0]["status"] = json!("ready");
    cfg["channels"][0]["fields"][1]["configured"] = json!(true);
    cfg["channels"][0]["fields"][1]["value"] = json!("42");
    let frame = state_with_settings(cfg.clone());
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");
    control(&f, p, "edit_user_channel:channel");
    control(&f, p, "save_channel:channel");
    let save = latest(&f, p, "channel_save");
    f.send(p, json!({"op":"settings","settings":cfg,"ok":true,"source_op":"channel_save","channel_id":"channel","request_id":save["request_id"]}));
    let saved = inspect(&f, p);
    assert_eq!(
        saved.settings("channel_summary:channel")["text"],
        "42 · ✓ Saved"
    );
    assert_eq!(
        saved.settings("settings_channel_status:channel")["text"],
        "Connected"
    );
    control(&f, p, "edit_user_channel:channel");
    f.send(
        p,
        json!({"op":"test_focus_field","id":"channel_field:channel:account"}),
    );
    f.send(p, json!({"op":"test_editor_marked","value":"composing"}));
    let editing = inspect(&f, p);
    assert_eq!(editing["field_editors"][0]["marked"], true);
    // Observe the real scheduled expiry rather than synthesizing its rebuild.
    wait(|| {
        let refreshed = inspect(&f, p);
        for key in [
            "instance",
            "id",
            "marked",
            "attached",
            "can_undo",
            "selection_location",
            "selection_length",
        ] {
            assert_eq!(
                refreshed["field_editors"][0][key], editing["field_editors"][0][key],
                "{key}"
            );
        }
        assert_eq!(
            refreshed.settings("channel_field:channel:account")["instance"],
            editing.settings("channel_field:channel:account")["instance"]
        );
        refreshed["settings_rebuild_deferred"] == true
    });
}

#[test]
fn v45_menu_candidate_timestamp_empty_drawer_and_active_rename_stability() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    frame["hubs"] = json!([hubs()[0].clone()]);
    frame["listeners"] = json!([]);
    frame["available"] = json!([{"harness":"fixture","session_id":"s1","title":"Available","cwd":"/tmp","endpoint_pid":123,"updated_at_ms":1}]);
    send_ui_fixture(&f, p, frame.clone());
    let before = inspect(&f, p);
    assert!(before.menu("empty").is_null());
    frame["available"][0]["updated_at_ms"] = json!(2);
    frame["available"][0]["title_fallback_hubs"] = json!(["work"]);
    send_ui_fixture(&f, p, frame.clone());
    assert_eq!(inspect(&f, p)["rebuilds"], before["rebuilds"]);
    frame["available"][0]["title_fallback_hubs"] = json!(["personal"]);
    send_ui_fixture(&f, p, frame.clone());
    let title_id = "candidate_title:fixture:s1";
    let relabeled = inspect(&f, p);
    assert_eq!(before.menu(title_id)["text"], "Available");
    assert_ne!(
        relabeled.menu(title_id)["text"],
        before.menu(title_id)["text"]
    );
    frame["available"][0]["endpoint_pid"] = json!(456);
    send_ui_fixture(&f, p, frame.clone());
    assert_ne!(inspect(&f, p)["rebuilds"], relabeled["rebuilds"]);
    control(&f, p, "listen:fixture:s1");
    assert_eq!(latest(&f, p, "listen_session")["endpoint_pid"], 456);
    frame["available"] = json!([]);
    frame["hubs"][0]["status"] = json!("connecting");
    send_ui_fixture(&f, p, frame.clone());
    let reconnect = inspect(&f, p);
    assert!(reconnect.menu("empty").is_object());
    assert!(reconnect.menu("open_hub_settings:personal").is_null());
    f.send(p, json!({"op":"test_menu_open"}));
    frame["hubs"][0]["status"] = json!("connected");
    let title = "Example agjpqy";
    let mut local = listener();
    local["title"] = json!(title);
    frame["listeners"] = json!([local]);
    frame["remote_fleet_fixture"] = json!(["other-host", "updates", "alerts", "notes"].map(|id| {
        let mut remote = peer(id);
        remote["is_self_principal"] = json!(true);
        remote
    }));
    send_ui_fixture(&f, p, frame.clone());
    let session = "personal:repo-abcdefghijkl";
    let id = format!("rename_field:{session}");
    pick(&f, p, &format!("more:{session}"), "rename");
    f.send(p, json!({"op":"test_focus_field","id":id}));
    let mounted = inspect(&f, p);
    let field = mounted.menu(&id);
    let detail = mounted.menu(&format!("session_detail:{session}"));
    let card = mounted.menu(&format!("session:{session}"));
    let number = |view: &Value, key: &str| view[key].as_f64().unwrap();
    assert_eq!(field["text"], title);
    assert_eq!(field["font_size"], 13);
    assert!(number(&field, "drawing_height") >= number(&field, "line_height"));
    assert!(number(&field, "editor_clip_height") >= number(&field, "line_height"));
    assert_eq!(field["visible_height"], field["height"]);
    assert!(number(&field, "y") >= number(&detail, "y") + number(&detail, "height"));
    assert!(number(&field, "y") + number(&field, "height") <= number(&card, "height"));
    assert!(number(&field, "x") + number(&field, "width") <= number(&card, "width"));
    assert!(mounted["menu_scroll"]["fully_visible_rows"]
        .as_array()
        .unwrap()
        .contains(&json!(format!("session:{session}"))));
    assert_eq!(mounted["field_editors"][0]["attached"], true);
    assert_eq!(mounted["field_editors"][0]["selection_length"], title.len());
    f.send(
        p,
        json!({"op":"test_editor_marked","surface":"menu","value":"編集中"}),
    );
    let editing = inspect(&f, p);
    assert_eq!(editing["field_editors"][0]["marked"], true);
    frame["unread_count"] = json!(1);
    frame["remote_fleet_fixture"][0]["last_seen_at"] = json!("2030-01-01T00:00:30Z");
    send_ui_fixture(&f, p, frame);
    let refreshed = inspect(&f, p);
    assert_eq!(refreshed["rebuilds"], editing["rebuilds"]);
    for key in [
        "instance",
        "id",
        "marked",
        "attached",
        "can_undo",
        "selection_location",
        "selection_length",
    ] {
        assert_eq!(
            refreshed["field_editors"][0][key], editing["field_editors"][0][key],
            "{key}"
        );
    }
    assert_eq!(
        refreshed["rename_field_identity"],
        editing["rename_field_identity"]
    );
    assert!(refreshed
        .menu("session:remote:personal:other-host")
        .is_object());
    pick(&f, p, "fleet_device_picker", "this-mac");
    assert!(inspect(&f, p)
        .menu("session:remote:personal:other-host")
        .is_null());
    f.send(p, json!({"op":"test_end_editing"}));
    f.send(p, json!({"op":"test_menu_key","key":"escape"}));
    assert!(inspect(&f, p).menu(&id).is_null());
    assert!(f.frames_for(p, "rename_session").next().is_none());
}
