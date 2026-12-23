use super::*;

/// Read the render counters without requesting offscreen preparation.
fn report(f: &Fixture, p: usize, command: Value, prefix: &str) -> Value {
    let count = f
        .output(p, true)
        .lines()
        .filter(|l| l.starts_with(prefix))
        .count();
    send_ui_fixture(f, p, command);
    wait(|| {
        f.output(p, true)
            .lines()
            .filter(|l| l.starts_with(prefix))
            .count()
            > count
    });
    serde_json::from_str(
        f.output(p, true)
            .lines()
            .rev()
            .find_map(|l| l.strip_prefix(prefix))
            .unwrap(),
    )
    .unwrap()
}

pub(super) fn render_state(f: &Fixture, p: usize) -> Value {
    report(
        f,
        p,
        json!({"op":"test_render_state"}),
        "cito-ui: render-state ",
    )
}

#[test]
fn menu_visibility_defers_views_but_status_updates_and_visibility_ipc_are_immediate() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    send_ui_fixture(&f, p, frame.clone());
    let initial = render_state(&f, p);
    assert_eq!(initial["menu_rebuilds"], 0);
    assert_eq!(initial["menu_dirty"], true);
    assert_eq!(initial["listeners"], 1);
    let active_image = initial["status_image"].clone();
    assert_ne!(active_image, "");

    frame["listeners"][0]["title"] = json!("Updated title");
    send_ui_fixture(&f, p, frame.clone());
    let title_only = render_state(&f, p);
    assert_eq!(title_only["status_updates"], initial["status_updates"]);
    assert_eq!(title_only["menu_rebuilds"], 0);
    frame["unread_count"] = json!(3);
    send_ui_fixture(&f, p, frame.clone());
    let unread = render_state(&f, p);
    assert_eq!(unread["unread_count"], 3);
    assert!(unread["button_tooltip"]
        .as_str()
        .unwrap()
        .contains("3 unread"));
    assert_eq!(
        unread["status_updates"].as_u64(),
        initial["status_updates"].as_u64().map(|n| n + 1)
    );
    assert_eq!(unread["status_image"], active_image);
    send_ui_fixture(&f, p, frame.clone());
    assert_eq!(
        render_state(&f, p)["status_updates"],
        unread["status_updates"]
    );

    f.send(p, json!({"op":"test_menu_open"}));
    let opened = render_state(&f, p);
    assert_eq!(opened["menu_open"], true);
    assert_eq!(opened["menu_dirty"], false);
    assert_eq!(opened["menu_rebuilds"], 1);
    // The render report and IPC are drained by independent readers.
    wait(|| {
        f.frames(p)
            .last()
            .is_some_and(|action| action["op"] == "open_menu")
    });
    frame["unread_count"] = json!(0);
    send_ui_fixture(&f, p, frame.clone());
    let cleared = inspect_mounted(&f, p);
    assert_eq!(cleared["rebuilds"], 1);
    assert_eq!(cleared.menu("activity_unread_badge")["hidden"], true);
    assert_eq!(cleared.menu("activity_unread_badge")["text"], "");
    let cleared = render_state(&f, p);
    assert!(!cleared["button_tooltip"]
        .as_str()
        .unwrap()
        .contains("unread"));
    frame["listeners"][0]["title"] = json!("Visible title");
    send_ui_fixture(&f, p, frame.clone());
    assert_eq!(render_state(&f, p)["menu_rebuilds"], 2);
    f.send(p, json!({"op":"test_menu_close"}));
    let closed = render_state(&f, p);
    assert_eq!(closed["menu_open"], false);
    wait(|| {
        f.frames(p)
            .last()
            .is_some_and(|action| action["op"] == "close_menu")
    });
    frame["listeners"][0]["title"] = json!("Latest hidden title");
    send_ui_fixture(&f, p, frame.clone());
    let dirty = render_state(&f, p);
    assert_eq!(dirty["menu_dirty"], true);
    assert_eq!(dirty["menu_rebuilds"], 2);
    let mounted = inspect_mounted(&f, p);
    assert_eq!(mounted["rebuilds"], 2);
    assert!(nodes(&mounted["items"])
        .iter()
        .all(|n| n["text"] != "Latest hidden title"));
    assert_eq!(render_state(&f, p), dirty);
    let snapshot = inspect(&f, p);
    assert_eq!(snapshot["rebuilds"], 3);
    assert!(nodes(&snapshot["items"])
        .iter()
        .any(|n| n["text"] == "Latest hidden title"));
    assert_eq!(render_state(&f, p)["menu_open"], false);
    assert_eq!(
        f.frames(p)
            .iter()
            .map(|v| v["op"].clone())
            .collect::<Vec<_>>(),
        vec![json!("open_menu"), json!("close_menu")]
    );

    // Tooltip-only changes must refresh even with the same icon/count.
    let mut second = listener();
    second["session_id"] = json!("s2");
    second["scoped_id"] = json!("personal:second");
    second["listener_id"] = json!("second");
    frame["listeners"].as_array_mut().unwrap().push(second);
    send_ui_fixture(&f, p, frame.clone());
    let tooltip = render_state(&f, p);
    assert!(tooltip["button_tooltip"]
        .as_str()
        .unwrap()
        .contains("2 sessions"));
    assert_eq!(tooltip["status_image"], active_image);
    assert_eq!(
        tooltip["status_updates"].as_u64(),
        cleared["status_updates"].as_u64().map(|n| n + 1)
    );

    // Returning through other states reuses the exact static image object.
    frame["hubs"][0]["status"] = json!("unreachable");
    send_ui_fixture(&f, p, frame.clone());
    let warning = render_state(&f, p);
    assert_ne!(warning["status_image"], active_image);
    frame["hubs"][0]["status"] = json!("connected");
    send_ui_fixture(&f, p, frame.clone());
    assert_eq!(render_state(&f, p)["status_image"], active_image);
    frame["hubs"][0]["status"] = json!("unreachable");
    send_ui_fixture(&f, p, frame);
    assert_eq!(render_state(&f, p)["status_image"], warning["status_image"]);
}

#[test]
fn menu_reopens_at_the_mounted_outer_scroll_offset() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    frame["remote_fleet_fixture"] = json!((0..60)
        .map(|index| {
            let id = format!("device-{index:02}");
            let mut row = peer(&id);
            row["host_id"] = json!(id);
            row["host_name"] = json!(format!("Device {index:02}"));
            row["is_self_principal"] = json!(true);
            row
        })
        .collect::<Vec<_>>());
    send_ui_fixture(&f, p, frame);
    f.send(p, json!({"op":"test_menu_open"}));
    let opened = inspect(&f, p);
    assert_eq!(opened["menu_vertical_scroll_owners"], 1);
    assert_eq!(opened["menu_scroll"]["scroll_required"], true);
    assert_eq!(opened["menu_scroll"]["content_y"], 0);
    f.send(
        p,
        json!({"op":"test_scroll","id":"menu_scroll","offset":160}),
    );
    let scrolled = inspect_mounted(&f, p);
    assert_snapshot_clean(&scrolled);
    assert_eq!(scrolled["menu_scroll"]["content_y"], 160);
    f.send(p, json!({"op":"test_menu_close"}));
    assert_eq!(inspect_mounted(&f, p)["popover_shown"], false);
    f.send(p, json!({"op":"test_menu_open"}));
    let reopened = inspect_mounted(&f, p);
    assert_snapshot_clean(&reopened);
    assert_eq!(reopened["menu_vertical_scroll_owners"], 1);
    assert_eq!(
        reopened["menu_scroll"]["content_y"],
        scrolled["menu_scroll"]["content_y"]
    );
}

#[test]
fn closed_settings_reselects_disabled_hub_without_reopening_discovery() {
    let (f, p) = ui_fixture();
    let frame = state_with_settings(settings());
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");
    pick(&f, p, "channel_hub_picker", "work");
    control(&f, p, "close_settings");
    assert_eq!(render_state(&f, p)["settings_open"], false);
    let before = f.frames(p).len();
    let mut cfg = settings();
    cfg["hubs"][1]["enabled"] = json!(false);
    f.send(p, json!({"op":"settings","settings":cfg}));
    assert_eq!(render_state(&f, p)["settings_open"], false);
    assert!(f.frames(p)[before..]
        .iter()
        .all(|v| v["op"] != "open_settings"));
    control(&f, p, "open_settings");
    wait(|| {
        f.frames(p)
            .iter()
            .skip(before)
            .any(|v| v["op"] == "open_settings" && v["hub"] == "personal")
    });
}

#[test]
fn passive_settings_receipts_and_tab_navigation_keep_native_chrome_and_picker() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    super::settlement::open_settings(&f, p, &cfg, "channels");
    let first = inspect_mounted(&f, p);
    assert_eq!(
        first.settings("channel_hub_picker")["selected_id"],
        "personal"
    );
    control(&f, p, "settings_tab:apps");
    cfg["launch_at_login"] = json!(true);
    cfg["channels"][0]["detail"] = json!("A projected service update");
    f.send(p, json!({"op":"settings","hub":"personal","settings":cfg}));
    control(&f, p, "settings_tab:channels");
    let updated = inspect_mounted(&f, p);
    for id in [
        "settings_tab:channels",
        "settings_launch_at_login",
        "open_updates",
        "channel_hub_picker",
    ] {
        assert!(first.settings(id)["instance"].is_string(), "{id}");
        assert_eq!(
            updated.settings(id)["instance"],
            first.settings(id)["instance"],
            "{id}"
        );
    }
    assert_eq!(updated["settings_launch_at_login"], true);
    pick(&f, p, "channel_hub_picker", "work");
    assert_eq!(
        inspect_mounted(&f, p).settings("channel_hub_picker")["selected_id"],
        "work"
    );
    let requests = f
        .frames_for(p, "open_settings")
        .filter(|frame| frame["hub"] == "work")
        .count();
    assert_eq!(requests, 1);
}

#[test]
fn closing_inline_rename_dirties_the_cached_menu_without_a_hidden_rebuild() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    f.send(p, json!({"op":"test_menu_open"}));
    pick(&f, p, "more:personal:repo-abcdefghijkl", "rename");
    assert!(!inspect(&f, p)
        .menu("rename_field:personal:repo-abcdefghijkl")
        .is_null());
    let editing = render_state(&f, p);
    f.send(p, json!({"op":"test_menu_close"}));
    let closed = render_state(&f, p);
    assert_eq!(closed["menu_dirty"], true);
    assert_eq!(closed["menu_rebuilds"], editing["menu_rebuilds"]);
    f.send(p, json!({"op":"test_menu_open"}));
    let reopened = inspect(&f, p);
    assert!(reopened
        .menu("rename_field:personal:repo-abcdefghijkl")
        .is_null());
    assert!(reopened.menu("rename:personal:repo-abcdefghijkl").is_null());
    let overflow = reopened.menu("more:personal:repo-abcdefghijkl");
    assert_eq!(overflow["accessibility_role"], "AXMenuButton");
    assert_eq!(overflow.option("rename")["enabled"], true);
}

#[test]
fn hidden_panels_retain_models_and_render_only_on_open_or_explicit_setup() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    let mut cfg = settings();
    frame["settings"] = cfg.clone();
    send_ui_fixture(&f, p, frame.clone());
    let cold = render_state(&f, p);
    assert_eq!(cold["settings_rebuilds"], 0);
    assert_eq!(cold["directory_reloads"], 0);
    f.send(p, json!({"op":"test_open_panel","surface":"settings"}));
    f.send(p, json!({"op":"test_open_panel","surface":"directory"}));
    let request = super::settlement::latest(&f, p, "open_directory");
    let mut directory =
        json!({"op":"directory","peers":[peer("deferred")],"matched_count":1,"online_count":7});
    for key in ["request_id", "query", "scope", "harness"] {
        directory[key] = request[key].clone();
    }
    send_ui_fixture(&f, p, directory);
    let opened = render_state(&f, p);
    assert_eq!(opened["settings_rebuilds"], 1);
    assert_eq!(opened["directory_reloads"], 2);
    control(&f, p, "close_settings");
    control(&f, p, "close_directory");
    let closed = render_state(&f, p);
    frame.as_object_mut().unwrap().remove("settings");
    cfg["launch_at_login"] = json!(true);
    f.send(p, json!({"op":"settings","settings":cfg}));
    frame["harnesses"][0]["display_name"] = json!("Hidden Harness");
    send_ui_fixture(&f, p, frame.clone());
    let hidden = render_state(&f, p);
    assert_eq!(hidden["settings_launch_at_login"], true);
    assert_eq!(hidden["directory_peers"], 1);
    for key in ["settings_rebuilds", "directory_reloads"] {
        assert_eq!(hidden[key], closed[key], "{key}");
    }
    for key in ["settings_dirty", "directory_dirty"] {
        assert_eq!(hidden[key], true, "{key}");
    }
    f.send(p, json!({"op":"test_open_panel","surface":"settings"}));
    f.send(p, json!({"op":"test_open_panel","surface":"directory"}));
    let reopened = render_state(&f, p);
    for key in ["settings_rebuilds", "directory_reloads"] {
        assert_eq!(
            reopened[key].as_u64(),
            closed[key].as_u64().map(|n| n + 1),
            "{key}"
        );
    }
    assert_eq!(reopened["settings_dirty"], false);
    assert_eq!(reopened["directory_dirty"], false);
    let snapshot = inspect(&f, p);
    assert_eq!(
        snapshot.directory("dir_title:personal:deferred")["text"],
        "deferred"
    );
    control(&f, p, "close_settings");
    control(&f, p, "close_directory");
    cfg["launch_at_login"] = json!(false);
    f.send(p, json!({"op":"settings","settings":cfg}));
    frame["harnesses"][0]["display_name"] = json!("Inspection Harness");
    send_ui_fixture(&f, p, frame.clone());
    let before_inspect = render_state(&f, p);
    inspect_mounted(&f, p);
    assert_eq!(render_state(&f, p), before_inspect);
    prepare_offscreen(&f, p);
    let inspected = inspect_mounted(&f, p);
    assert_eq!(
        inspected.directory("dir_title:personal:deferred")["text"],
        "deferred"
    );
    let flushed = render_state(&f, p);
    assert_eq!(flushed["settings_open"], false);
    assert_eq!(flushed["directory_open"], false);
    for key in ["settings_rebuilds", "directory_reloads"] {
        assert_eq!(
            flushed[key].as_u64(),
            before_inspect[key].as_u64().map(|n| n + 1),
            "{key}"
        );
    }
    assert_eq!(
        render_state(&f, p)["settings_rebuilds"],
        flushed["settings_rebuilds"]
    );

    frame["harnesses"][0]["display_name"] = json!("Captured Harness");
    send_ui_fixture(&f, p, frame);
    let before_capture = render_state(&f, p);
    assert_eq!(before_capture["directory_dirty"], true);
    let path = f.home.join("lazy-directory.png");
    f.send(
        p,
        json!({"op":"test_render_png","surface":"directory","path":path}),
    );
    assert_eq!(render_state(&f, p), before_capture);
    prepare_offscreen(&f, p);
    let captured = render_state(&f, p);
    assert_eq!(captured["directory_dirty"], false);
    assert_eq!(
        captured["directory_reloads"].as_u64(),
        before_capture["directory_reloads"].as_u64().map(|n| n + 1)
    );
    assert_eq!(captured["directory_open"], false);
    assert_eq!(&fs::read(path).unwrap()[..8], b"\x89PNG\r\n\x1a\n");
}

#[test]
fn update_timeout_does_not_retire_daemon_progress() {
    for (phase, label) in [
        ("installing", "Downloading and installing…"),
        ("verifying", "Verifying update…"),
        ("staged", "Update staged. Cito is preparing to restart…"),
    ] {
        let (f, p) = super::settlement::ui_with_short_receipt_timeout();
        f.daemon(&[]);
        let base = f.snapshot()["update"].clone();
        let mut frame = state_with_settings(settings());
        let mut update = super::capabilities::update_fixture(
            &base,
            "standalone_managed",
            "available",
            Some("1.2.3"),
        );
        frame["update"] = update.clone();
        send_ui_fixture(&f, p, frame);
        control(&f, p, "open_settings");
        control(&f, p, "open_updates");
        assert_eq!(
            inspect(&f, p).settings("check_for_updates")["enabled"],
            true
        );
        control(&f, p, "check_for_updates");
        let request = super::settlement::latest(&f, p, "check_for_updates");
        assert_eq!(
            inspect(&f, p)["pending_controls"],
            json!([request["request_id"]])
        );
        update["progress"] = json!(phase);
        f.send(p, json!({"op":"state","update":update}));
        wait(|| inspect(&f, p)["pending_controls"] == json!([]));
        let expired = inspect(&f, p);
        assert_eq!(expired.settings("update_status")["text"], label);
        assert_eq!(expired.settings("check_for_updates")["enabled"], false);
    }
}

#[test]
fn homebrew_update_failure_keeps_retry_and_copy_without_a_dmg_link() {
    let (f, p) = ui_fixture();
    f.daemon(&[]);
    let base = f.snapshot()["update"].clone();
    let mut frame = state_with_settings(settings());
    frame["update"] = super::capabilities::update_fixture(
        &base,
        "homebrew_managed",
        "homebrew_available",
        Some("1.2.3"),
    );
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "open_updates");
    assert_eq!(
        inspect(&f, p).settings("check_for_updates")["enabled"],
        true
    );
    control(&f, p, "check_for_updates");
    let request = super::settlement::latest(&f, p, "check_for_updates");
    f.send(p, json!({"op":"error","source_op":"check_for_updates","request_id":request["request_id"],"error":"Could not check for updates."}));
    f.send(
        p,
        json!({"op":"test_resize_panel","surface":"settings","width":480,"height":360}),
    );
    for appearance in ["light", "dark"] {
        f.send(p, json!({"op":"test_appearance","appearance":appearance}));
        let failed = inspect_as(&f, p, Some(appearance));
        if let Some(dir) = std::env::var_os("CITO_TEST_SNAPSHOT_DIR") {
            let path = std::path::Path::new(&dir)
                .join(format!("updates-homebrew-failure-{appearance}.png"));
            capture_png(&f, p, "settings", &path, Some(appearance), Some((960, 720)));
        }
        assert_eq!(
            failed.settings("update_error")["text"],
            "Could not check for updates."
        );
        assert!(failed.settings("download_update_manually").is_null());
        let surface = failed.settings("settings_updates");
        assert_eq!(surface["width"], 480);
        assert_eq!(surface["height"], 268);
        assert_eq!(surface["y"], failed.settings("settings_footer")["height"]);
        for id in ["retry_update", "copy_update_homebrew_command"] {
            let action = failed.settings(id);
            assert_eq!(action["enabled"], true);
            assert!(action["y"].as_f64().unwrap() >= 0.0);
            assert_eq!(action["can_become_key_view"], true);
            f.send(p, json!({"op":"test_control","id":id,"focus_only":true}));
            assert_eq!(inspect(&f, p).settings(id)["focused"], true);
        }
        f.send(
            p,
            json!({"op":"test_settings_key","key":"space","via":"responder"}),
        );
        assert_eq!(
            inspect(&f, p)["clipboard"],
            "brew upgrade --cask tefx/tap/cito"
        );
        f.send(
            p,
            json!({"op":"test_expire_copy_feedback","id":"copy_update_homebrew_command"}),
        );
    }
    f.send(
        p,
        json!({"op":"test_control","id":"copy_update_homebrew_command","pointer":true}),
    );
    let copied = inspect(&f, p);
    assert_eq!(copied["clipboard"], "brew upgrade --cask tefx/tap/cito");
    assert_eq!(
        copied.settings("copy_update_homebrew_command")["text"],
        "✓ Copied"
    );
}

#[test]
fn cold_settings_apps_wait_for_inspection_before_enabling_setup() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    assert_eq!(render_state(&f, p)["settings_rebuilds"], 0);
    f.send(p, json!({"op":"test_open_panel","surface":"settings"}));
    let cold = inspect(&f, p);
    assert_eq!(
        cold.settings("settings_app_status:fixture")["text"],
        "Checking…"
    );
    assert_eq!(cold.settings("setup_app:fixture")["enabled"], false);
    control(&f, p, "setup_app:fixture");
    inspect(&f, p);
    assert_eq!(f.frames_for(p, "setup_apply").count(), 0);

    let mut cfg = settings();
    cfg["apps"] = json!([{"id":"fixture","display_name":"Fixture","tier":"stable",
        "configured":false,"status":"not_configured","detail":"Click Set Up to connect","paths":[]}]);
    f.send(p, json!({"op":"settings","settings":cfg}));
    let inspected = inspect(&f, p);
    assert_eq!(inspected.settings("setup_app:fixture")["text"], "Set Up");
    assert_eq!(inspected.settings("setup_app:fixture")["enabled"], true);
}

#[test]
fn remote_mcp_health_updates_preserve_the_mounted_apps_document_and_focus() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    super::settlement::open_settings(&f, p, &cfg, "apps");
    f.send(p, json!({"op":"test_settings_scroll","offset":0}));
    let guide = "open_remote_mcp_guide";
    f.send(p, json!({"op":"test_focus_field","id":guide}));
    let before = inspect(&f, p);
    assert_eq!(before.settings(guide)["focused"], true);
    let host = "https://sharing.example.com/mcp";
    let remote = "https://work.example.com/mcp";
    for (running, enabled, url, expected) in [
        (true, None, None, host),
        (true, Some(true), Some(remote), remote),
        (true, Some(false), Some(remote), host),
        (false, None, None, ""),
    ] {
        cfg["host_hub"]["enabled"] = json!(true);
        cfg["host_hub"]["running"] = json!(running);
        cfg["host_hub"]["mcp_url"] = json!(host);
        cfg["hubs"][1]["mcp_enabled"] = json!(enabled);
        cfg["hubs"][1]["mcp_url"] = json!(url);
        f.send(p, json!({"op":"settings","settings":cfg}));
        let after = inspect(&f, p);
        assert_eq!(after.settings("remote_mcp_endpoint")["text"], expected);
        assert_eq!(after.settings(guide)["focused"], true);
        for id in [
            "settings_apps_tab",
            "global_shortcut_row",
            "remote_mcp_connectors",
            guide,
        ] {
            assert_eq!(
                after.settings(id)["instance"],
                before.settings(id)["instance"],
                "{id}"
            );
        }
        assert_eq!(
            after.settings("settings_apps_tab")["content_y"],
            before.settings("settings_apps_tab")["content_y"]
        );
    }
}

#[test]
fn remote_mcp_disclosure_is_independent_of_first_signal_and_tab_mounts() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["apps"][0]["status"] = json!("not_configured");
    cfg["apps"][0]["configured"] = json!(false);
    super::settlement::open_settings(&f, p, &cfg, "apps");
    let initial = inspect_mounted(&f, p);
    assert!(initial.settings("first_signal_guide").is_object());
    assert_eq!(initial.settings("remote_mcp_instructions")["hidden"], false);
    f.send(p, json!({"op":"test_control","id":"remote_mcp_disclosure"}));
    assert_eq!(
        inspect_mounted(&f, p).settings("remote_mcp_instructions")["hidden"],
        true
    );
    f.send(p, json!({"op":"test_control","id":"dismiss_first_signal"}));
    f.send(p, json!({"op":"test_settings_key","key":"command-3"}));
    f.send(p, json!({"op":"test_settings_key","key":"command-1"}));
    let after = inspect_mounted(&f, p);
    assert!(after.settings("first_signal_guide").is_null());
    assert_eq!(after.settings("remote_mcp_instructions")["hidden"], true);
    f.send(p, json!({"op":"test_control","id":"remote_mcp_disclosure"}));
    assert_eq!(
        inspect_mounted(&f, p).settings("remote_mcp_instructions")["hidden"],
        false
    );
}

#[test]
fn directory_arrows_preserve_unaffected_row_views_without_reloading() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    control(&f, p, "open_directory");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[peer("one"),peer("two"),peer("three")],"matched_count":3,"online_count":3}),
    );
    let spectator = "dir_mode:directory";
    f.send(p, json!({"op":"test_hover","id":spectator,"hovered":true}));
    let before = inspect(&f, p);
    assert_eq!(before.directory(spectator)["hovered"], true);
    assert_eq!(before.directory("msg_dir:personal:one")["enabled"], true);
    assert!(before.directory("msg_dir:personal:three").is_null());
    let reloads = render_state(&f, p)["directory_reloads"].clone();
    assert!(reloads.as_u64().unwrap() > 0);
    for (key, selected) in [("up", "one"), ("down", "two"), ("up", "one")] {
        f.send(p, json!({"op":"test_directory_key","key":key}));
        let after = inspect(&f, p);
        assert_eq!(
            after["directory_selected_id"],
            format!("personal:{selected}")
        );
        for id in ["one", "two", "three"] {
            let row = format!("dir_peer:personal:{id}");
            assert_eq!(after.directory(&row)["selected"], id == selected);
            assert_eq!(
                after.directory(&row)["instance"],
                before.directory(&row)["instance"]
            );
        }
        assert_eq!(after.directory(spectator)["hovered"], true);
        let inspector = after.directory("directory_inspector");
        let title = after.directory(&format!("dir_title:personal:{selected}"))["text"].clone();
        assert_eq!(title, selected);
        assert!(
            nodes(&inspector["children"])
                .iter()
                .any(|node| node["text"] == title && node["hidden"] == false),
            "expected {title}: {inspector}"
        );
        let action = format!("msg_dir:personal:{selected}");
        assert!(nodes(&after.directory("composer_destination")["children"])
            .iter()
            .any(|node| node["id"] == action && node["enabled"] == true));
        assert_eq!(render_state(&f, p)["directory_reloads"], reloads);
    }
}

#[test]
fn native_tracking_exits_and_window_close_clear_hover() {
    let (f, p) = ui_fixture();
    let frame = state_with_settings(settings());
    send_ui_fixture(&f, p, frame);
    f.send(p, json!({"op":"test_open_panel","surface":"settings"}));
    f.send(p, json!({"op":"test_open_panel","surface":"directory"}));
    let panels = render_state(&f, p);
    assert_eq!(panels["panel_effect_states"], json!([0, 0]));
    assert_eq!(panels["panel_uses_window_background"], json!([true, true]));
    assert_eq!(panels["panel_uses_normal_level"], json!([true, true]));
    for (surface, id) in [
        ("settings", "settings_tab:apps"),
        ("directory", "dir_mode:directory"),
    ] {
        f.send(p, json!({"op":"test_hover","id":id,"hovered":true}));
        let hovered = render_state(&f, p);
        assert_eq!(hovered["hovered"], id);
        f.send(p, json!({"op":"test_panel_resign_key","surface":surface}));
        assert_eq!(render_state(&f, p)["hovered"], "");
        f.send(p, json!({"op":"test_hover","id":id,"hovered":true}));
        f.send(p, json!({"op":"test_hover_exit"}));
        assert_eq!(render_state(&f, p)["hovered"], "");
    }
    f.send(p, json!({"op":"test_menu_open"}));
    f.send(p, json!({"op":"test_hover","id":"quit","hovered":true}));
    f.send(
        p,
        json!({"op":"test_hover","id":"close_settings","hovered":true}),
    );
    let unchanged = render_state(&f, p);
    assert_eq!(unchanged["hovered"], "quit");
    f.send(p, json!({"op":"test_hover_exit"}));
    assert_eq!(render_state(&f, p)["hovered"], "");
    f.send(
        p,
        json!({"op":"test_hover","id":"settings_tab:apps","hovered":true}),
    );
    f.send(p, json!({"op":"test_hover","id":"quit","hovered":true}));
    f.send(p, json!({"op":"test_menu_close"}));
    let closed = render_state(&f, p);
    assert_eq!(closed["hovered"], "");
}

#[test]
fn cached_dates_and_fast_text_width_match_appkit_reference_metrics() {
    let (f, p) = ui_fixture();
    let metrics = report(
        &f,
        p,
        json!({"op":"test_text_metrics",
            "strings":["", "Stop", "Stop All", "Settings…", "Pause Inbox", "alice/fixture#abcd", "café", "中英宽度", "😀", "  spaced  ", "line\nbreak", "é"],
            "timestamps":["2000-01-01T00:00:00.125Z", "2000-01-01T00:00:00Z", "2030-01-01T01:30:00.500+01:30", "2030-01-01T00:00:00Z", "invalid", "2999-01-01T00:00:00Z", "2000-01-01T00:00:00.999Z"]
        }),
        "cito-ui: text-metrics ",
    );
    for row in metrics["widths"].as_array().unwrap() {
        assert_eq!(row["actual"], row["expected"], "{row}");
    }
    for row in metrics["dates"].as_array().unwrap() {
        assert_eq!(row["actual"], row["expected"], "{row}");
    }
    assert_eq!(metrics["dates"][4]["relative"], "Just now");
    assert_eq!(metrics["dates"][5]["relative"], "Just now");
    assert!(metrics["dates"][0]["relative"]
        .as_str()
        .unwrap()
        .ends_with("d ago"));
}
