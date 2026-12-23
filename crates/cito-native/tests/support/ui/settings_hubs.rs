use super::settlement::{input, latest, open_settings};
use super::*;

#[test]
fn remote_mcp_url_follows_saved_health_without_remounting_the_editor() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    open_settings(&f, p, &cfg, "hubs");
    let copy_id = "copy_remote_hub_mcp_url";
    let url = "https://hub.example.com/team/mcp";
    let actions = |snapshot: &Value| {
        snapshot.settings("settings_hub:work")["children"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|view| view["accessibility_role"] == "AXButton")
            .map(|view| {
                json!([
                    view["id"],
                    view["text"],
                    view["enabled"],
                    view["x"],
                    view["y"],
                    view["width"],
                    view["height"]
                ])
            })
            .collect::<Vec<_>>()
    };
    for (style, appearance) in [None, Some("legacy"), Some("overlay")]
        .into_iter()
        .flat_map(|style| ["light", "dark"].map(|appearance| (style, appearance)))
    {
        f.send(p, json!({"op":"test_appearance","appearance":appearance}));
        if let Some(style) = style {
            f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
        }
        let snapshot = inspect_as(&f, p, Some(appearance));
        if let Some(style) = style {
            assert_eq!(
                snapshot.settings("settings_hubs_tab")["scroller_style"],
                i32::from(style == "overlay")
            );
        }
        let baseline = actions(&snapshot);
        assert_eq!(
            baseline
                .iter()
                .map(|action| action[0].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["hub_options:work", "auto_listen_hub:work"]
        );
        cfg["hubs"][1]
            .as_object_mut()
            .unwrap()
            .remove("mcp_enabled");
        cfg["hubs"][1]["mcp_url"] = json!(url);
        f.send(p, json!({"op":"settings","settings":cfg}));
        let rows = inspect_as(&f, p, Some(appearance));
        assert_eq!(actions(&rows), baseline, "{style:?}, {appearance}");
        assert!(rows.settings(copy_id).is_null());
        control(&f, p, "hub_options:work");
        control(&f, p, "edit_hub:work");
        f.send(p, json!({"op":"test_editor_marked","value":"draft"}));
        let editors = inspect(&f, p)["field_editors"].clone();
        assert_eq!(editors[0]["marked"], true);
        for (flag, projected_url, visible) in [
            (None, url, false),
            (Some(true), url, true),
            (Some(false), url, false),
            (Some(true), "", false),
            (Some(true), url, true),
            (None, url, false),
        ] {
            let hub = cfg["hubs"][1].as_object_mut().unwrap();
            hub.remove("mcp_enabled");
            if let Some(flag) = flag {
                hub.insert("mcp_enabled".into(), json!(flag));
            }
            hub.insert("mcp_url".into(), json!(projected_url));
            f.send(p, json!({"op":"settings","settings":cfg}));
            let sheet = inspect_as(&f, p, Some(appearance));
            for key in [
                "id",
                "instance",
                "marked",
                "selection_location",
                "selection_length",
            ] {
                assert_eq!(sheet["field_editors"][0][key], editors[0][key], "{key}");
            }
            assert_eq!(sheet.settings("hub_mcp_row").is_object(), visible);
            if visible {
                assert_eq!(sheet.settings("hub_mcp_url")["text"], url);
                assert_eq!(sheet.settings(copy_id)["enabled"], true);
                assert_eq!(sheet.settings(copy_id)["accessibility_role"], "AXButton");
                assert_eq!(
                    sheet.settings(copy_id)["accessibility_label"],
                    "Copy MCP URL"
                );
                control(&f, p, copy_id);
                assert_eq!(inspect_as(&f, p, Some(appearance))["clipboard"], url);
            } else {
                assert!(sheet.settings(copy_id).is_null());
                assert!(sheet.settings("hub_mcp_url").is_null());
            }
        }
        f.send(p, json!({"op":"test_end_editing"}));
        cfg["hubs"][1]["mcp_enabled"] = json!(true);
        f.send(p, json!({"op":"settings","settings":cfg}));
        f.send(p, json!({"op":"test_clipboard","text":"sentinel"}));
        f.send(p, json!({"op":"test_focus_field","id":copy_id}));
        f.send(
            p,
            json!({"op":"test_settings_key","key":"space","via":"responder"}),
        );
        assert_eq!(inspect(&f, p)["clipboard"], url);
        control(&f, p, "cancel_add_hub");
        control(&f, p, "hub_options:work");
        cfg["hubs"][1]["mcp_enabled"] = json!(false);
        f.send(p, json!({"op":"settings","settings":cfg}));
        assert_eq!(actions(&inspect_as(&f, p, Some(appearance))), baseline);
    }
}

#[test]
fn connected_hub_row_keeps_copy_and_account_actions_outside_options() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    let url = "https://hub.example.com/team/mcp";
    cfg["hubs"][0]["is_default"] = json!(false);
    cfg["hubs"][0]["mcp_enabled"] = json!(true);
    cfg["hubs"][0]["mcp_url"] = json!(url);
    cfg["hubs"][1]["is_default"] = json!(true);
    cfg["hubs"][1]["auth_mode"] = json!("oidc");
    send_ui_fixture(&f, p, json!({"op":"settings","settings":cfg}));
    f.send(p, json!({"op":"test_open_panel","surface":"settings"}));
    control(&f, p, "settings_tab:hubs");
    let copy_id = "copy_hub_mcp_url:work";
    for (appearance, style) in ["light", "dark"]
        .into_iter()
        .flat_map(|appearance| ["legacy", "overlay"].map(|style| (appearance, style)))
    {
        f.send(p, json!({"op":"test_appearance","appearance":appearance}));
        f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
        for (flag, candidate, status, title, visible) in [
            (None, Some(url), "connecting", "Sign In…", false),
            (Some(false), Some(url), "connected", "Switch Account", false),
            (Some(true), None, "connected", "Switch Account", false),
            (Some(true), Some(""), "connected", "Switch Account", false),
            (Some(true), Some(url), "connected", "Switch Account", true),
            (Some(true), Some(url), "auth_required", "Sign In…", true),
        ] {
            cfg["hubs"][1]["mcp_enabled"] = json!(flag);
            cfg["hubs"][1]["mcp_url"] = json!(candidate);
            cfg["hubs"][1]["status"] = json!(status);
            cfg["hubs"][1]["can_login"] = json!(status != "connected");
            f.send(p, json!({"op":"settings","settings":cfg}));
            let s = inspect_as(&f, p, Some(appearance));
            assert_eq!(
                s.settings("settings_hubs_tab")["scroller_style"],
                i32::from(style == "overlay")
            );
            assert!(s.settings("settings_hubs_tab")["fully_visible_rows"]
                .as_array()
                .unwrap()
                .contains(&json!("settings_hub:work")));
            assert!(s.settings("copy_hub_mcp_url:personal").is_null());
            assert_eq!(s.settings("login_hub:work")["text"], title);
            assert_eq!(
                s.settings("hub_options:work")["accessibility_label"],
                "More options for work"
            );
            for id in ["edit_hub", "toggle_hub", "remove_hub", "set_default_hub"] {
                assert!(s.settings(&format!("{id}:work")).is_null());
            }
            assert!(s.settings("default_hub:work").is_object());
            let hub_name = s.settings("settings_hub_name:work");
            assert!(
                hub_name["label_width"].as_f64().unwrap()
                    >= hub_name["label_measured_width"].as_f64().unwrap()
            );
            let copy = s.settings(copy_id);
            assert_eq!(copy.is_object(), visible);
            if visible {
                assert_eq!(copy["accessibility_role"], "AXButton");
                assert_eq!(copy["accessibility_label"], "Copy MCP URL");
                if status == "connected" {
                    render_png_as(
                        &f,
                        p,
                        "settings",
                        &format!("mcp_hub_row_{appearance}_{style}.png"),
                        Some(appearance),
                    );
                }
                control(&f, p, copy_id);
                let copied = inspect_as(&f, p, Some(appearance));
                assert_eq!(copied["clipboard"], url);
                assert_eq!(copied.settings(copy_id)["text"], "✓ MCP URL Copied");
                assert_eq!(copied.settings(copy_id)["width"], copy["width"]);
            }
        }
    }

    // Retiling narrows both mounted rows without remounting their actions.
    // Ensure the legacy scroller actually takes width before testing retile.
    for name in ["archive", "sandbox", "shared"] {
        cfg["hubs"].as_array_mut().unwrap().push(json!({"name":name,"url":format!("https://{name}.example.com"),"enabled":false,"auth_mode":"none","status":"disabled"}));
    }
    f.send(p, json!({"op":"settings","settings":cfg}));
    let wide = inspect(&f, p);
    f.send(p, json!({"op":"test_tile_scroll_views","style":"legacy"}));
    let narrow = inspect(&f, p);
    assert_eq!(narrow.settings("settings_hubs_tab")["scroller_style"], 0);
    for hub in ["personal", "work"] {
        let id = format!("settings_hub:{hub}");
        let wide_row = wide.settings(&id);
        let narrow_row = narrow.settings(&id);
        let shrink = wide_row["width"].as_f64().unwrap() - narrow_row["width"].as_f64().unwrap();
        assert!(shrink > 0.0);
        for action in wide_row["children"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|view| view["accessibility_role"] == "AXButton")
        {
            let id = action["id"].as_str().unwrap();
            let resized = narrow.settings(id);
            assert_eq!(resized["instance"], action["instance"], "{id}");
            assert_eq!(resized["width"], action["width"], "{id}");
            let shift = action["x"].as_f64().unwrap() - resized["x"].as_f64().unwrap();
            assert!((shift - shrink).abs() < 0.5, "{id}: {shift} != {shrink}");
        }
    }
}

#[test]
fn hub_form_exposes_the_default_name_token_guidance_and_preflight_without_hover() {
    let name = "application-release-team-hub";
    let token = "fixture-saved-token-never-rendered";
    let f = Fixture::new(json!({"hubs":{
        "local":{"url":"local://"},
        "work":{"url":"https://studio.example.com","enabled":false,"authMode":"token","token":token,"user":"alice"},
        "legacy":{"url":"https://legacy.example.com","enabled":false,"authMode":"token","token":""}
    }}));
    f.recording_daemon();
    let p = start(&f);
    send_ui_fixture(&f, p, f.snapshot());
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:hubs");
    control(&f, p, "hub_options:work");
    control(&f, p, "edit_hub:work");
    input(&f, p, "settings_hub_name", "");
    let preview = latest(&f, p, "paste_hub_invite");
    assert_eq!(preview["original_name"], "work");
    assert_eq!(preview["invite"], "https://studio.example.com");
    send_ui_fixture(&f, p, hub_form_reply(&f, preview, 200));
    let unchanged = inspect(&f, p);
    assert_eq!(
        unchanged.settings("hub_default_name")["text"],
        "Default: studio"
    );
    assert_eq!(
        unchanged.settings("settings_hub_name")["placeholder"],
        "Default: studio"
    );
    let saved = unchanged.settings("hub_token_instructions")["text"].clone();
    assert!(saved
        .as_str()
        .unwrap()
        .contains("Leave blank to keep the saved token"));
    f.send(p, json!({"op":"test_focus_field","id":"settings_hub_url"}));
    let field = inspect(&f, p).settings("settings_hub_url")["instance"].clone();
    input(
        &f,
        p,
        "settings_hub_url",
        &format!("https://{name}.example.com"),
    );
    let preview = latest(&f, p, "paste_hub_invite");
    let reply = hub_form_reply(&f, preview, 200);
    assert_eq!(reply["config"]["resolved_name"], name);
    send_ui_fixture(&f, p, reply);
    assert_eq!(
        inspect(&f, p).settings("settings_hub_url")["instance"],
        field
    );
    let expected = format!("Default: {name}");
    for (style, width, height) in [
        ("legacy", 480, 360),
        ("overlay", 520, 460),
        ("legacy", 680, 560),
    ] {
        f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
        f.send(
            p,
            json!({"op":"test_resize_panel","surface":"settings","width":width,"height":height}),
        );
        let s = inspect(&f, p);
        let default_name = s.settings("hub_default_name");
        assert_eq!(default_name["text"], expected);
        assert_eq!(default_name["hidden"], false);
        assert_eq!(default_name["maximum_lines"], 0);
        assert_eq!(
            s.settings("settings_hub_name")["placeholder"],
            "See default above"
        );
        let instruction = s.settings("hub_token_instructions");
        assert_eq!(instruction["hidden"], false);
        assert!(instruction["text"]
            .as_str()
            .unwrap()
            .starts_with("Enter a token for this Hub."));
        assert_eq!(
            s.settings("settings_hub_token")["placeholder"],
            "Paste token from host Mac"
        );
        assert_eq!(s.settings("settings_hub_token")["secure"], true);
        assert!(!s.to_string().contains(token));
    }
    input(&f, p, "settings_hub_url", "not a Hub URL");
    let invalid = inspect(&f, p);
    let diagnostic = invalid.settings("add_hub_error");
    assert_eq!(
        diagnostic["text"],
        "Hub URL must start with http:// or https://."
    );
    assert_eq!(diagnostic["hidden"], false);
    assert_eq!(diagnostic["maximum_lines"], 0);
    assert!(invalid.settings("hub_default_name")["hidden"] == true);
    assert!(!invalid.to_string().contains(token));
    assert_eq!(read_json(&f.config)["hubs"]["work"]["token"], token);
    assert_eq!(f.frames_for(p, "setup_save_hub").count(), 0);
    input(&f, p, "settings_hub_url", "https://STUDIO.example.com:443/");
    send_ui_fixture(
        &f,
        p,
        hub_form_reply(&f, latest(&f, p, "paste_hub_invite"), 200),
    );
    let restored = inspect(&f, p);
    assert!(restored.settings("add_hub_error").is_null());
    assert_eq!(restored.settings("hub_token_instructions")["text"], saved);
    assert_eq!(
        restored.settings("settings_hub_token")["placeholder"],
        "Optional replacement"
    );
    assert!(!restored.to_string().contains(token));
    control(&f, p, "cancel_add_hub");
    control(&f, p, "hub_options:legacy");
    control(&f, p, "edit_hub:legacy");
    let empty = inspect(&f, p);
    assert!(empty.settings("hub_token_instructions")["text"]
        .as_str()
        .unwrap()
        .starts_with("Enter a token for this Hub."));
}

#[test]
fn hub_page_actions_retain_the_other_tab_documents() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["host_hub"]["enabled"] = json!(true);
    cfg["host_hub"]["running"] = json!(true);
    cfg["host_hub"]["lan_url"] = json!("http://192.0.2.30:4291");
    cfg["host_hub"]["tailscale_url"] = json!("http://100.64.0.30:4291");
    open_settings(&f, p, &cfg, "hubs");
    let baseline = inspect(&f, p);
    let assert_retained = |s: &Value| {
        for tab in ["settings_apps_tab", "settings_channels_tab"] {
            let instance = |snapshot: &Value| {
                snapshot.settings(tab)["children"][0]["children"][0]["instance"].clone()
            };
            assert!(
                instance(&baseline).is_string(),
                "missing document for {tab}"
            );
            assert_eq!(instance(s), instance(&baseline), "{tab} was rebuilt");
        }
        for id in [
            "global_shortcut_row",
            "settings_app:pi",
            "remote_mcp_connectors",
        ] {
            assert!(baseline.settings(id)["instance"].is_string(), "{id}");
            assert_eq!(
                s.settings(id)["instance"],
                baseline.settings(id)["instance"],
                "{id}"
            );
        }
    };
    control(&f, p, "host_hub_addr:lan");
    let address = inspect(&f, p);
    assert_eq!(
        address.settings("host_hub_endpoint")["text"],
        "http://192.0.2.30:4291"
    );
    assert_retained(&address);
    control(&f, p, "open_add_hub");
    assert_retained(&inspect(&f, p));
    control(&f, p, "settings_hub_auth:oidc");
    let oidc = inspect(&f, p);
    assert!(oidc.settings("manual_hub_oidc").is_object());
    assert_retained(&oidc);
    control(&f, p, "manual_hub_oidc");
    let expanded = inspect(&f, p);
    assert!(expanded.settings("settings_hub_issuer").is_object());
    assert_retained(&expanded);
    control(&f, p, "cancel_add_hub");
    let cancelled = inspect(&f, p);
    assert!(cancelled.settings("add_hub_form").is_null());
    assert_retained(&cancelled);
}

#[test]
fn host_name_editor_settles_daemon_projection_and_environment_override() {
    for override_name in [None, Some("Travel Mac")] {
        let mut f = Fixture::new(json!({"host_name":"Studio"}));
        f.env.remove("CITO_HOST_NAME");
        let env: Vec<_> = override_name
            .map(|name| ("CITO_HOST_NAME", name))
            .into_iter()
            .collect();
        let mut cycle = ClosedLoop::with_env(&f, &env);
        cycle.open_panel("settings", None);
        cycle.control("settings_tab:hubs");
        let s = cycle.until(|s| s.settings("host_name_row").is_object());
        assert!(nodes(&s.settings("host_name_row")["children"])
            .iter()
            .any(|row| row["text"] == "This Mac · Host Name"));
        if let Some(name) = override_name {
            assert_eq!(s.settings("host_name_override_value")["text"], name);
            assert_eq!(
                s.settings("host_name_env_override")["text"],
                "CITO_HOST_NAME override"
            );
            assert!(s.settings("host_name").is_null());
            assert!(s.settings("save_host_name").is_null());
        } else {
            assert_eq!(s.settings("host_name")["text"], "Studio");
            assert_eq!(s.settings("save_host_name")["enabled"], false);
            cycle.input("host_name", "  Studio  ");
            assert_eq!(cycle.inspect().settings("save_host_name")["enabled"], true);
            cycle.control("save_host_name");
            let saved = cycle.until(|s| s.settings("save_host_name")["text"] == "✓ Saved");
            assert_eq!(saved.settings("save_host_name")["enabled"], false);
            cycle.send_command(json!({"op":"test_end_editing"}));
            let name = cycle.inspect().settings("host_name");
            assert_eq!(name["editable"], true);
            let configured: Value = serde_json::from_slice(&fs::read(&f.config).unwrap()).unwrap();
            assert_eq!(configured["host_name"], "  Studio  ");
            assert_eq!(
                name["text"], configured["host_name"],
                "mounted editor did not adopt the committed config"
            );
            for spelling in ["Café", "Cafe\u{0301}"] {
                cycle.input("host_name", spelling);
                assert_eq!(cycle.inspect().settings("save_host_name")["enabled"], true);
                cycle.control("save_host_name");
                cycle.until(|s| s.settings("save_host_name")["text"] == "✓ Saved");
                let configured: Value =
                    serde_json::from_slice(&fs::read(&f.config).unwrap()).unwrap();
                assert_eq!(configured["host_name"], spelling);
                assert_eq!(cycle.inspect().settings("host_name")["text"], spelling);
            }
        }
    }
}

#[test]
fn host_name_override_reflows_when_scroller_style_changes() {
    let f = Fixture::new(json!({"hubs":{
        "local":{"url":"local://"},
        "archive":{"url":"https://archive.example.com","enabled":false},
        "sandbox":{"url":"https://sandbox.example.com","enabled":false},
        "shared":{"url":"https://shared.example.com","enabled":false}
    }}));
    let name = "Studio laptop for application work";
    let mut cycle = ClosedLoop::with_env(&f, &[("CITO_HOST_NAME", name)]);
    cycle.send_command(json!({"op":"test_tile_scroll_views","style":"overlay"}));
    cycle.open_panel("settings", None);
    cycle.control("settings_tab:hubs");
    let wide = cycle.until(|s| s.settings("host_name_override_value")["text"] == name);
    let one_line = wide.settings("host_name_override_value");
    assert_eq!(one_line["height"], 14, "{one_line}");

    cycle.send_command(json!({"op":"test_tile_scroll_views","style":"legacy"}));
    let narrow = cycle.inspect_unchecked(None);
    let wrapped = narrow.settings("host_name_override_value");
    assert_eq!(wrapped["text"], name);
    assert!(wrapped["width"].as_f64().unwrap() < one_line["width"].as_f64().unwrap());
    assert_eq!(narrow.settings("host_name_row")["height"], 28);
    assert_eq!(
        narrow["truncated_labels"],
        json!([]),
        "overlay={one_line}; legacy={wrapped}"
    );
    assert_eq!(wrapped["height"], 28, "{wrapped}");
    assert_snapshot_clean(&narrow);

    cycle.send_command(json!({"op":"test_tile_scroll_views","style":"overlay"}));
    let restored = cycle.inspect();
    for key in ["x", "y", "width", "height", "text"] {
        assert_eq!(
            restored.settings("host_name_override_value")[key],
            one_line[key]
        );
    }
}

#[test]
fn host_name_errors_fit_the_inline_row_and_align_with_save() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["host_name"] = json!({"effective":"Studio","configured":"Studio","os_default":"Studio"});
    open_settings(&f, p, &cfg, "hubs");
    for (message, height) in [
        ("Name unavailable", 13),
        (
            "The name is unavailable. Try a different name for this device.",
            26,
        ),
    ] {
        input(&f, p, "host_name", "Office");
        control(&f, p, "save_host_name");
        let request = latest(&f, p, "set_host_name");
        f.send(p, json!({"op":"error","source_op":"set_host_name","request_id":request["request_id"],"error":message}));
        let snapshot = inspect(&f, p);
        let label = snapshot.settings("host_name_error");
        assert_eq!(label["text"], message);
        assert_eq!(label["height"], height, "{label}");
        assert!(
            snapshot.settings("host_name_row")["height"]
                .as_i64()
                .unwrap()
                >= height
        );
    }
}

#[test]
fn host_name_receipts_preserve_a_newer_scalar_distinct_draft() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["host_name"] = json!({"effective":"Studio","configured":"Studio","os_default":"Studio"});
    open_settings(&f, p, &cfg, "hubs");
    input(&f, p, "host_name", "Café");
    control(&f, p, "save_host_name");
    let request = latest(&f, p, "set_host_name");
    input(&f, p, "host_name", "Cafe\u{0301}");
    cfg["host_name"]["configured"] = request["host_name"].clone();
    f.send(p, json!({"op":"settings","source_op":"set_host_name","request_id":request["request_id"],"ok":true,"committed":true,"settings":cfg}));
    let current = inspect(&f, p);
    assert_eq!(current.settings("host_name")["text"], "Cafe\u{0301}");
    assert_eq!(current.settings("save_host_name")["text"], "Save");
    assert_eq!(current.settings("save_host_name")["enabled"], true);
}

#[test]
fn settings_tabs_accept_full_height_press_and_keyboard_navigation() {
    let (f, p) = ui_fixture();
    open_settings(&f, p, &settings(), "apps");
    for (next, edge) in [("hubs", "top"), ("apps", "bottom")] {
        let id = format!("settings_tab:{next}");
        assert_segment_press(&f, p, &id, edge, true);
        let snapshot = inspect(&f, p);
        assert_eq!(snapshot.settings("settings_tab_track")["selected_id"], id);
        assert_eq!(
            snapshot.settings(&id)["height"],
            snapshot.settings("settings_tab_track")["height"]
        );
    }

    f.send(
        p,
        json!({"op":"test_control","id":"settings_tab:channels","pointer":true}),
    );
    assert_eq!(
        inspect(&f, p).settings("settings_tab:channels")["focused"],
        true
    );

    f.send(p, json!({"op":"test_settings_key","key":"command-3"}));
    let hubs = inspect(&f, p);
    assert_eq!(hubs["settings_tab"], "hubs");
    assert_eq!(hubs.settings("settings_tab:channels")["focused"], false);
    assert_eq!(hubs.settings("settings_tab:hubs")["focused"], true);

    control(&f, p, "settings_tab:apps");
    let apps = inspect(&f, p);
    assert_eq!(apps["settings_tab"], "apps");
    assert_eq!(apps.settings("settings_tab:hubs")["focused"], false);
    assert_eq!(apps.settings("settings_tab:apps")["focused"], true);
}

#[test]
fn normal_mode_onboarding_does_not_activate_and_records_only_committed_setup() {
    let _desktop = desktop_serial();
    let _desktop_process = desktop_process_lock();
    let f = Fixture::new(json!({}));
    f.provider("delivered_unconfirmed");
    fs::write(f.state.join("plugins/fixture/disconnected"), "").unwrap();
    f.recording_daemon();
    f.action_ok(json!({"op":"open_settings", "hub":"local"}));
    f.action_ok(json!({"op":"refresh_available"}));
    let mut initial = Value::Null;
    wait(|| {
        initial = ui_frames(&f)
            .into_iter()
            .rev()
            .find(|frame| {
                frame["settings"]["apps"].as_array().is_some_and(|apps| {
                    apps.iter()
                        .any(|app| app["id"] == "fixture" && app["status"] == "not_configured")
                        && apps.iter().all(|app| app["status"] == "not_configured")
                })
            })
            .unwrap_or_default();
        initial.is_object()
    });
    let ui = f.spawn(test_ui_binary(), &[], &[("CITO_UI_HEADLESS", "0")]);
    f.send(ui, initial);
    let mut open = Value::Null;
    wait(|| {
        assert!(!f.exited(ui), "{}", f.output(ui, true));
        open = f.frames_for(ui, "open_settings").next().unwrap_or_default();
        open.is_object()
    });
    // NSWorkspace foreground observation does not require Accessibility or
    // Screen Recording permission, and does not synthesize user input.
    let (ok, stdout, stderr) = f.command(
        "/usr/bin/swift",
        &[
            "-e",
            "import AppKit; print(NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0)",
        ],
        "",
    );
    assert!(ok, "{stderr}");
    let foreground = stdout.trim().parse::<u32>().unwrap();
    assert_ne!(foreground, f.pid(ui), "onboarding activated the companion");
    let marker = f.state.join("onboarding-shown");
    assert!(!marker.exists());
    f.action_ok(open);
    f.action_ok(json!({"op":"setup_apply","harness":"fixture"}));
    let mut committed = Value::Null;
    wait(|| {
        committed = ui_frames(&f)
            .into_iter()
            .rev()
            .find(|frame| {
                frame["settings"]["apps"].as_array().is_some_and(|apps| {
                    apps.iter().any(|app| {
                        app["id"] == "fixture"
                            && app["configured"] == true
                            && app["status"] == "ready"
                    })
                })
            })
            .unwrap_or_default();
        committed.is_object()
    });
    assert!(
        !marker.exists(),
        "only the companion may persist onboarding completion"
    );
    f.send(ui, committed);
    wait(|| marker.is_file());
    assert_eq!(fs::read_to_string(marker).unwrap(), "1\n");
}

#[test]
fn settings_auto_listen_changes_only_the_selected_hub() {
    let remote = Fixture::new(json!({}));
    let (_hub, port) = remote.hub();
    let f = Fixture::new(json!({"default_hub":"local", "hubs": {
        "local": {"url":"local://"},
        "work": {"url":format!("http://127.0.0.1:{port}"), "authMode":"none"}
    }}));
    let mut cycle = ClosedLoop::new(&f);
    cycle.open_panel("settings", None);
    cycle.control("settings_tab:hubs");
    let local = "auto_listen_hub:local";
    let work = "auto_listen_hub:work";
    cycle.until(|snapshot| {
        snapshot.settings(local)["text"] == "Auto-Listen: Off"
            && snapshot.settings(work)["text"] == "Auto-Listen: Off"
    });
    cycle.control(work);
    cycle.until(|snapshot| {
        snapshot.settings(local)["text"] == "Auto-Listen: Off"
            && snapshot.settings(work)["text"] == "Auto-Listen: On"
            && snapshot.settings(work)["enabled"] == true
    });
    let stored: Value = read_json(&f.config);
    assert_eq!(stored["hubs"]["work"]["autoListen"], true);
    assert_ne!(stored["hubs"]["local"]["autoListen"], true);
    cycle.control(work);
    cycle.until(|snapshot| {
        snapshot.settings(local)["text"] == "Auto-Listen: Off"
            && snapshot.settings(work)["text"] == "Auto-Listen: Off"
            && snapshot.settings(work)["enabled"] == true
    });
    let stored: Value = read_json(&f.config);
    assert_ne!(stored["hubs"]["work"]["autoListen"], true);
    assert_ne!(stored["hubs"]["local"]["autoListen"], true);
}

#[test]
fn real_daemon_hub_rows_follow_full_and_state_only_readiness_during_port_composition() {
    let remote = Fixture::new(json!({}));
    let (hub, hub_port) = remote.hub();
    let f = Fixture::new(json!({
        "default_hub": "work", "hubs": {"local": {"url": "local://"},
        "work": {"url": format!("http://127.0.0.1:{hub_port}"), "authMode": "none"}}
    }));
    let mut cycle = RelayLoop::new(&f);
    cycle.until(|s| s.menu("header").is_object());
    f.action_ok(json!({"op":"set_host_hub", "enabled":true, "bind":"127.0.0.1", "port":port()}));
    cycle.control("open_settings");
    cycle.control("settings_tab:hubs");
    let dot = "settings_hub_status_dot:work";
    let status = "settings_hub_status:work";
    cycle.until(|s| {
        s.settings(dot)["matches_live_status"] == true
            && s.settings(status)["text"]
                .as_str()
                .is_some_and(|text| text.contains("@alice"))
    });
    cycle.control("host_hub_options");
    f.send(
        cycle.ui,
        json!({"op":"test_focus_field","id":"host_hub_port"}),
    );
    f.send(
        cycle.ui,
        json!({"op":"test_editor_marked","surface":"settings","value":"5300"}),
    );
    let before = inspect(&f, cycle.ui);
    let editor = &before["field_editors"][0];
    assert_eq!(editor["id"], "host_hub_port");
    assert_eq!(editor["marked"], true);

    // Unsubscribe at the producer without unmounting the consumer. This lets
    // the exact same AppKit tree receive both real wire frame shapes.
    f.action_ok(json!({"op":"close_settings"}));
    let start = ui_frames(&f).len();
    remote.stop(hub);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let state_only_frame = loop {
        if let Some(frame) = ui_frames(&f).into_iter().skip(start).find(|frame| {
            frame["op"] == "state"
                && frame.get("settings").is_none()
                && frame["hubs"].as_array().is_some_and(|hubs| {
                    hubs.iter()
                        .any(|row| row["name"] == "work" && row["status"] != "connected")
                })
        }) {
            break frame;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "Expected changed state-only Hub readiness"
        );
        std::thread::sleep(std::time::Duration::from_millis(30));
    };
    f.send(cycle.ui, state_only_frame);
    let state_only = inspect(&f, cycle.ui);

    let start = ui_frames(&f).len();
    f.action_ok(
        json!({"op":"setup_set_default_hub", "hub":"local", "request_id":"refresh-hub-rows"}),
    );
    let mut full_frame = Value::Null;
    wait(|| {
        full_frame = ui_frames(&f)
            .into_iter()
            .skip(start)
            .find(|frame| {
                frame["op"] == "state"
                    && frame["request_id"] == "refresh-hub-rows"
                    && frame["settings"].is_object()
            })
            .unwrap_or_default();
        full_frame.is_object()
    });
    f.send(cycle.ui, full_frame);
    let full = inspect(&f, cycle.ui);
    assert_eq!(full.settings(dot)["matches_live_status"], true);
    for snapshot in [&state_only, &full] {
        for key in [
            "id",
            "instance",
            "attached",
            "marked",
            "selection_location",
            "selection_length",
            "can_undo",
        ] {
            assert_eq!(snapshot["field_editors"][0][key], editor[key], "{key}");
        }
        assert_eq!(
            snapshot.settings("host_hub_port")["instance"],
            before.settings("host_hub_port")["instance"]
        );
    }
    assert_ne!(
        full.settings(status)["text"],
        before.settings(status)["text"]
    );
    assert_eq!(
        state_only.settings(status)["text"],
        full.settings(status)["text"]
    );
    assert_eq!(state_only.settings(dot)["matches_live_status"], true);
}

#[test]
fn real_daemon_hub_save_does_not_borrow_readiness_from_the_previous_principal() {
    let remote = Fixture::new(json!({}));
    let hub_port = port();
    let url = format!("http://127.0.0.1:{hub_port}");
    let token = "fixture-token";
    let hub = remote.spawn(
        NATIVE,
        &[
            "hub",
            "--bind",
            "127.0.0.1",
            "--port",
            &hub_port.to_string(),
            "--data-dir",
            remote.state.join("hub").to_str().unwrap(),
            "--auth",
            "token",
            "--token",
            token,
        ],
        &[],
    );
    wait(|| std::net::TcpStream::connect(("127.0.0.1", hub_port)).is_ok());
    let f = Fixture::new(json!({"default_hub":"work", "hubs":{
        "local":{"url":"local://"}, "work":{"url":url,"authMode":"token","token":token,"user":"alice"}
    }}));
    let mut cycle = RelayLoop::new(&f);
    cycle.until(|s| s.menu("header").is_object());
    cycle.control("open_settings");
    cycle.control("settings_tab:hubs");
    let work = |rows: &Value| {
        rows.as_array()
            .into_iter()
            .flatten()
            .find(|h| h["name"] == "work")
            .cloned()
            .unwrap_or_default()
    };
    let dot = "settings_hub_status_dot:work";
    let subtitle = "settings_hub_status:work";
    let row_prefix = format!("127.0.0.1:{hub_port} · Shared Token");
    let alice_text = format!("{row_prefix} · Handle: @alice");
    cycle.until(|s| {
        s.settings(subtitle)["text"] == alice_text && s.settings(dot)["matches_live_status"] == true
    });
    let connected = json!([0.04, 0.43, 0.16, 1]);
    assert_eq!(
        inspect_as(&f, cycle.ui, Some("light")).settings(dot)["background"],
        connected
    );
    let alice = work(
        &cycle
            .frames
            .iter()
            .rev()
            .find(|frame| frame["op"] == "state" && frame["hubs"].is_array())
            .unwrap()["hubs"],
    );
    assert_eq!(alice["status"], "connected");
    assert_eq!(alice["user"], "alice");
    assert!(alice["principal_id"].is_string());
    assert!(alice["authority_epoch"].is_u64());

    let wait_for_state = |start: usize, user: &str, status: &str| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            if let Some(frame) = ui_frames(&f).into_iter().skip(start).find(|frame| {
                let row = work(&frame["hubs"]);
                frame["op"] == "state" && row["user"] == user && row["status"] == status
            }) {
                break frame;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "Expected {user} to be {status}"
            );
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
    };
    let save = |ui: usize, user: &str| {
        if inspect(&f, ui).settings("edit_hub:work").is_null() {
            control(&f, ui, "hub_options:work");
        }
        control(&f, ui, "edit_hub:work");
        input(&f, ui, "settings_hub_user", user);
        control(&f, ui, "submit_add_hub");
        let action = latest(&f, ui, "setup_save_hub");
        let request = action["request_id"].clone();
        let start = ui_frames(&f).len();
        let response = f.action_ok(action);
        assert_eq!(response["committed"], true);
        let mut receipt = Value::Null;
        wait(|| {
            receipt = ui_frames(&f)
                .into_iter()
                .skip(start)
                .find(|frame| frame["op"] == "settings" && frame["request_id"] == request)
                .unwrap_or_default();
            receipt.is_object()
        });
        assert_eq!(receipt["source_op"], "setup_save_hub");
        assert_eq!(receipt["committed"], true);
        let row = work(&receipt["settings"]["hubs"]);
        for key in ["url", "auth_mode", "authority_epoch"] {
            assert_eq!(row[key], alice[key], "{key}");
        }
        assert_eq!(row["user"], user);
        let config: Value = serde_json::from_slice(&fs::read(&f.config).unwrap()).unwrap();
        assert_eq!(config["hubs"]["work"]["token"], token);
        (receipt, row)
    };
    // Freeze only the fixture Hub: neither SSE nor RPC can attest Bob's readiness yet.
    let hub_pid = remote.pid(hub) as libc::pid_t;
    assert_eq!(unsafe { libc::kill(hub_pid, libc::SIGSTOP) }, 0);
    let (swap, bob) = save(cycle.ui, "bob");
    assert!(bob["principal_id"].is_string());
    assert_ne!(bob["principal_id"], alice["principal_id"]);
    assert_eq!(bob["status"], "connecting");
    // Deliver the committed receipt alone: the last live row still belongs to Alice.
    f.send(cycle.ui, swap);
    let pending = inspect_as(&f, cycle.ui, Some("light"));
    assert_eq!(
        pending.settings(subtitle)["text"],
        format!("{row_prefix} · Handle: @bob · Connecting…")
    );
    let fill = pending.settings(dot);
    assert_eq!(fill["background"], json!([0.61, 0.26, 0, 1]));
    assert_ne!(fill["background"], connected);
    assert_eq!(unsafe { libc::kill(hub_pid, libc::SIGCONT) }, 0);

    f.send(
        cycle.ui,
        wait_for_state(cycle.frames.len(), "bob", "connected"),
    );
    let bob_text = format!("{row_prefix} · Handle: @bob");
    let live = inspect_as(&f, cycle.ui, Some("light"));
    assert_eq!(live.settings(dot)["background"], connected);
    assert_eq!(live.settings(subtitle)["text"], bob_text);

    // Let the daemon observe the outage, but leave the companion on Bob's last
    // connected frame. A no-op resave must still borrow that same-authority sample.
    let start = ui_frames(&f).len();
    remote.stop(hub);
    wait_for_state(start, "bob", "disconnected");
    let (resave, unchanged) = save(cycle.ui, "bob");
    assert_eq!(unchanged["principal_id"], bob["principal_id"]);
    assert_eq!(unchanged["status"], "disconnected");
    f.send(cycle.ui, resave);
    let same = inspect_as(&f, cycle.ui, Some("light"));
    assert_eq!(same.settings(dot)["background"], connected);
    assert_eq!(same.settings(subtitle)["text"], bob_text);
}

#[test]
fn edit_hub_focus_and_blank_name_match_the_url_derived_save() {
    // Disabled remote profiles exercise URL fallback without network discovery.
    let url = "https://studio.example.com";
    let f = Fixture::new(json!({"hubs":{
        "local":{"url":"local://"},
        "work":{"url":"https://work.example.com","enabled":false},
        "studio":{"url":url,"enabled":false,"user":"alice"}
    }}));
    f.recording_daemon();
    let p = start(&f);
    send_ui_fixture(&f, p, f.snapshot());
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:hubs");
    control(&f, p, "hub_options:local");
    control(&f, p, "edit_hub:local");
    assert_eq!(
        inspect(&f, p)["field_editors"][0]["id"],
        "settings_hub_user"
    );
    control(&f, p, "open_add_hub");
    assert_eq!(inspect(&f, p)["field_editors"][0]["id"], "settings_hub_url");
    control(&f, p, "cancel_add_hub");
    control(&f, p, "hub_options:work");
    control(&f, p, "edit_hub:work");
    let editing = inspect(&f, p);
    assert_eq!(editing["field_editors"][0]["id"], "settings_hub_url");
    assert_eq!(editing.settings("settings_hub_name")["text"], "work");
    input(&f, p, "settings_hub_url", url);
    let preview = latest(&f, p, "paste_hub_invite");
    input(&f, p, "settings_hub_name", "");
    control(&f, p, "submit_add_hub");
    assert_eq!(inspect(&f, p)["pending_hub_save"], "");
    assert_eq!(f.frames_for(p, "setup_save_hub").count(), 0);
    send_ui_fixture(&f, p, hub_form_reply(&f, preview, 200));
    assert_eq!(
        inspect_mounted(&f, p).settings("hub_default_name")["text"],
        "Default: studio-2"
    );
    assert_eq!(
        inspect(&f, p).settings("settings_hub_name")["placeholder"],
        "Default: studio-2"
    );
    control(&f, p, "submit_add_hub");
    let save = latest(&f, p, "setup_save_hub");
    assert_eq!(save["original_name"], "work");
    assert_eq!(save["name"], "studio-2");
    assert_eq!(save["expected_name"], "studio-2");
    assert_eq!(save["reset_name"], true);
    assert!(save.get("name_explicit").is_none());
    input(&f, p, "settings_hub_user", "bob");
    let id = save["request_id"].clone();
    assert_eq!(f.action_ok(save)["committed"], true);
    let hubs = &read_json(&f.config)["hubs"];
    assert!(hubs.get("work").is_none());
    assert_eq!(hubs["studio"]["user"], "alice");
    assert_eq!(hubs["studio-2"]["url"], url);
    assert!(hubs["studio-2"].get("reset_name").is_none());
    let receipt = || {
        ui_frames(&f)
            .into_iter()
            .find(|frame| frame["op"] == "settings" && frame["request_id"] == id)
    };
    wait(|| receipt().is_some());
    let receipt = receipt().unwrap();
    assert_eq!(receipt["hub"], "studio-2");
    send_ui_fixture(&f, p, receipt);
    control(&f, p, "submit_add_hub");
    let follow_up = latest(&f, p, "setup_save_hub");
    assert_eq!(follow_up["original_name"], "studio-2");
    assert_eq!(follow_up["name"], "studio-2");
    assert_eq!(follow_up["user"], "bob");
    assert!(follow_up.get("reset_name").is_none());
}

#[test]
fn hub_order_controls_follow_authoritative_order_and_default_receipts() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    let mut relay = cfg["hubs"][1].clone();
    relay["name"] = json!("relay");
    relay["enabled"] = json!(false);
    cfg["hubs"].as_array_mut().unwrap().push(relay);
    let mut frame = state_with_settings(cfg.clone());
    open_settings(&f, p, &cfg, "hubs");
    let order = |s: &Value| {
        nodes(&s["settings_items"])
            .into_iter()
            .filter_map(|row| {
                Some(
                    row["id"]
                        .as_str()?
                        .strip_prefix("settings_hub:")?
                        .to_owned(),
                )
            })
            .collect::<Vec<_>>()
    };
    let s = inspect(&f, p);
    assert_eq!(order(&s), ["personal", "work", "relay"]);
    control(&f, p, "hub_options:personal");
    let personal = inspect(&f, p);
    assert_eq!(personal.settings("move_hub_up:personal")["enabled"], false);
    assert!(personal.settings("set_default_hub:personal").is_null());
    control(&f, p, "hub_options:relay");
    let relay = inspect(&f, p);
    assert_eq!(relay.settings("move_hub_down:relay")["enabled"], false);
    assert!(relay.settings("set_default_hub:relay").is_null());
    control(&f, p, "hub_options:work");
    control(&f, p, "move_hub_up:work");
    let s = inspect(&f, p);
    assert_eq!(s.settings("move_hub_down:work")["enabled"], false);
    assert_eq!(order(&s), ["personal", "work", "relay"]);
    let reorder = latest(&f, p, "setup_reorder_hub");
    assert_eq!(reorder["hub"], "work");
    assert_eq!(reorder["direction"], "up");
    frame["hubs"].as_array_mut().unwrap().swap(0, 1);
    frame["settings"]["hubs"].as_array_mut().unwrap().swap(0, 1);
    frame["source_op"] = json!("setup_reorder_hub");
    frame["request_id"] = reorder["request_id"].clone();
    send_ui_fixture(&f, p, frame.clone());
    let s = inspect(&f, p);
    assert_eq!(order(&s), ["work", "personal", "relay"]);
    assert_eq!(s.settings("move_hub_up:work")["enabled"], false);
    assert_eq!(s.settings("move_hub_down:work")["enabled"], true);
    assert_eq!(s.menu("menu_hub_picker")["options"][0]["id"], "work");
    let geometry = |snapshot: &Value, title, enabled| {
        let button = snapshot.settings("set_default_hub:work");
        assert_eq!(button["text"], title);
        assert_eq!(button["enabled"], enabled);
        [
            button["width"].as_f64().unwrap(),
            snapshot.settings("move_hub_up:work")["x"].as_f64().unwrap(),
            snapshot.settings("move_hub_down:work")["x"]
                .as_f64()
                .unwrap(),
        ]
    };
    let resting = geometry(&s, "Set Default", true);
    control(&f, p, "set_default_hub:work");
    assert_eq!(geometry(&inspect(&f, p), "Applying…", false), resting);
    let rejected = latest(&f, p, "setup_set_default_hub");
    // Rejection settles to the same row; success removes Set Default by design.
    f.send(p, json!({"op":"error","source_op":"setup_set_default_hub","request_id":rejected["request_id"],"error":"Could not change the default Hub"}));
    assert_eq!(geometry(&inspect(&f, p), "Set Default", true), resting);
    control(&f, p, "set_default_hub:work");
    assert_eq!(geometry(&inspect(&f, p), "Applying…", false), resting);
    let set_default = latest(&f, p, "setup_set_default_hub");
    assert_ne!(set_default["request_id"], rejected["request_id"]);
    assert_eq!(set_default["hub"], "work");
    frame["settings"]["hubs"][0]["is_default"] = json!(true);
    frame["settings"]["hubs"][1]["is_default"] = json!(false);
    frame["source_op"] = json!("setup_set_default_hub");
    frame["request_id"] = set_default["request_id"].clone();
    send_ui_fixture(&f, p, frame);
    let s = inspect(&f, p);
    assert_eq!(order(&s), ["work", "personal", "relay"]);
    assert_eq!(s.settings("default_hub:work")["text"], "Default");
    assert!(s.settings("set_default_hub:work").is_null());
    control(&f, p, "hub_options:personal");
    assert_eq!(
        inspect(&f, p).settings("set_default_hub:personal")["enabled"],
        true
    );
}

#[test]
fn deferred_sharing_controls_send_partial_updates_while_stop_is_pending() {
    let (f, p) = ui_fixture();
    let mut frame = state_with_settings(settings());
    frame["settings"]["host_hub"]["enabled"] = json!(true);
    frame["settings"]["host_hub"]["running"] = json!(true);
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:hubs");
    let collapsed = inspect(&f, p);
    assert!(collapsed.settings("copy_hub_invite").is_object());
    assert!(collapsed.settings("copy_host_hub_mcp_url").is_null());
    assert!(collapsed.settings("host_hub_port").is_null());
    let y = |id: &str| collapsed.settings(id)["y"].as_f64().unwrap();
    assert!(y("connected_hubs_heading") > y("settings_hub:personal"));
    assert!(y("settings_hub:work") > y("host_hub_card"));
    control(&f, p, "host_hub_options");
    let expanded = inspect(&f, p);
    assert_eq!(
        expanded.settings("host_access_help")["text"],
        "Who can connect to this Hub over the network."
    );
    assert_eq!(
        expanded.settings("host_prompt_guard_help")["text"],
        "How Cito treats messages before waking agents."
    );
    f.send(
        p,
        json!({"op":"test_settings_input","id":"host_hub_port","value":"4292"}),
    );
    f.send(p, json!({"op":"test_focus_field","id":"host_hub_port"}));
    control(&f, p, "toggle_host_hub");
    let stale = inspect(&f, p);
    assert_eq!(stale["settings_rebuild_deferred"], true);
    assert_eq!(stale.settings("toggle_host_hub")["text"], "Stop Sharing");
    assert_eq!(stale["pending_controls"].as_array().unwrap().len(), 1);

    control(&f, p, "host_hub_auth:token");
    control(&f, p, "apply_host_hub_port");
    control(&f, p, "host_hub_trust:trusted");
    control(&f, p, "host_hub_trust:trusted");
    inspect(&f, p);
    let updates: Vec<_> = f.frames_for(p, "set_host_hub").collect();
    assert_eq!(updates.len(), 4);
    assert_eq!(updates[0]["enabled"], false);
    assert_eq!(updates[1]["auth_mode"], "token");
    assert_eq!(updates[2]["port"], 4292);
    assert_eq!(updates[3]["trust"], "trusted");
    assert_eq!(updates[3]["target"], "trust");
    let keys = ["enabled", "auth_mode", "port", "trust"];
    for (action, field) in updates.iter().zip(keys) {
        for key in keys {
            assert_eq!(action.get(key).is_some(), key == field, "{key} in {action}");
        }
    }

    // A newer edit remains in the field as all four acknowledgements arrive.
    input(&f, p, "host_hub_port", "4293");
    let mut cfg = settings();
    cfg["host_hub"]["enabled"] = json!(true);
    cfg["host_hub"]["running"] = json!(true);
    for index in [3, 0, 1, 2] {
        let (action, key) = (&updates[index], keys[index]);
        cfg["host_hub"][key] = action[key].clone();
        f.send(p, json!({"op":"settings","source_op":"set_host_hub","request_id":action["request_id"],"ok":true,"settings":cfg}));
        let snapshot = inspect(&f, p);
        assert_eq!(snapshot.settings("host_hub_port")["text"], "4293");
        assert_eq!(snapshot["field_editors"][0]["id"], "host_hub_port");
        assert_eq!(
            snapshot.settings("host_hub_trust_track")["selected_id"],
            "host_hub_trust:trusted"
        );
    }
    let settled = inspect(&f, p);
    assert_eq!(settled["pending_controls"], json!([]));
    assert_eq!(
        settled.settings("apply_host_hub_port")["text"],
        "Apply Port"
    );
    f.send(p, json!({"op":"test_end_editing"}));
    assert!(inspect(&f, p).settings("host_hub_options_pane").is_null());
    control(&f, p, "host_hub_options");
    assert_eq!(inspect(&f, p).settings("host_hub_port")["text"], "4293");
}

#[test]
fn deferred_hub_rows_exclude_duplicate_requests_before_repaint() {
    let (f, p) = ui_fixture();
    let mut frame = state_with_settings(settings());
    frame["settings"]["host_hub"]["enabled"] = json!(true);
    frame["settings"]["hubs"][1]["auth_mode"] = json!("oidc");
    frame["settings"]["hubs"][1]["status"] = json!("auth_required");
    frame["settings"]["hubs"][1]["can_login"] = json!(true);
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:hubs");
    control(&f, p, "host_hub_options");
    control(&f, p, "hub_options:work");
    f.send(p, json!({"op":"test_focus_field","id":"host_hub_port"}));
    for (id, op) in [
        ("login_hub:work", "hub_action"),
        ("toggle_hub:work", "setup_toggle_hub"),
    ] {
        control(&f, p, id);
        let mounted = inspect(&f, p);
        assert_eq!(mounted["settings_rebuild_deferred"], true);
        if op == "hub_action" {
            assert_eq!(mounted.settings(id)["text"], "Signing In…");
            assert_eq!(mounted.settings(id)["enabled"], false);
        } else {
            assert_eq!(mounted.settings(id)["enabled"], true);
        }
        control(&f, p, id);
        inspect(&f, p);
        let actions: Vec<_> = f.frames_for(p, op).collect();
        assert_eq!(actions.len(), 1, "duplicate {op} from the mounted row");
        assert_eq!(actions[0]["hub"], "work");
    }
    f.send(p, json!({"op":"test_end_editing"}));
    let repainted = inspect(&f, p);
    assert_eq!(repainted["settings_rebuild_deferred"], false);
    for id in ["login_hub:work", "toggle_hub:work"] {
        assert_eq!(repainted.settings(id)["enabled"], false);
    }
}

#[test]
fn host_hub_failed_projection_and_trailing_error_have_one_error_surface() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["host_hub"]["enabled"] = json!(true);
    let frame = state_with_settings(cfg.clone());
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:hubs");
    control(&f, p, "host_hub_options");
    f.send(
        p,
        json!({"op":"test_settings_input","id":"host_hub_port","value":"4292"}),
    );
    control(&f, p, "apply_host_hub_port");
    let action = latest(&f, p, "set_host_hub");
    // The failed Settings projection need not duplicate the receipt's diagnostic.
    cfg["host_hub"]["running"] = json!(false);
    f.send(p, json!({"op":"settings","source_op":"set_host_hub","request_id":action["request_id"],"ok":false,"error":"Cannot start sharing: Address already in use","settings":cfg}));
    f.send(p, json!({"op":"error","source_op":"set_host_hub","request_id":action["request_id"],"error":"Cannot start sharing: Address already in use"}));
    let s = inspect(&f, p);
    assert_eq!(s["host_hub_port_pending"], false);
    assert_eq!(s["pending_controls"], json!([]));
    assert_eq!(
        s.settings("host_hub_error")["text"],
        "Cannot start sharing: Address already in use"
    );
    assert!(s.settings("settings_error_banner").is_null());
    assert_eq!(s.settings("host_hub_port")["text"], "4292");

    control(&f, p, "open_add_hub");
    input(&f, p, "settings_hub_name", "studio");
    input(&f, p, "settings_hub_url", "https://work.example.com");
    control(&f, p, "submit_add_hub");
    let join = latest(&f, p, "setup_save_hub");
    f.send(p, json!({"op":"error","source_op":"setup_save_hub","request_id":join["request_id"],"error":"Hub unavailable"}));
    let s = inspect(&f, p);
    assert_eq!(s.settings("add_hub_error")["text"], "Hub unavailable");
    assert_eq!(
        s.settings("host_hub_error")["text"],
        "Cannot start sharing: Address already in use"
    );
    assert!(s.settings("settings_error_banner").is_null());
}

#[test]
fn real_hub_admission_keeps_rejected_drafts_and_settles_unreachable_saves() {
    let remote = Fixture::new(json!({}));
    let hub_port = port();
    remote.spawn(
        NATIVE,
        &[
            "hub",
            "--bind",
            "127.0.0.1",
            "--port",
            &hub_port.to_string(),
            "--data-dir",
            remote.state.to_str().unwrap(),
            "--auth",
            "token",
            "--token",
            "fixture-token",
        ],
        &[],
    );
    wait(|| std::net::TcpStream::connect(("127.0.0.1", hub_port)).is_ok());
    let f = Fixture::new(json!({"hubs":{"local":{"url":"local://"}}}));
    let remote_url = format!("http://127.0.0.1:{hub_port}");
    let non_hub_url = format!("http://127.0.0.1:{}", f.port);
    let mut cycle = ClosedLoop::new(&f);
    cycle.open_panel("settings", None);
    cycle.control("settings_tab:hubs");
    cycle.control("open_add_hub");
    cycle.input("settings_hub_name", "work");
    let initial = read_json(&f.config);
    for (url, mode, error) in [
        (&non_hub_url, "none", "this URL is not a Cito Hub"),
        (
            &remote_url,
            "none",
            "This Hub requires a shared access token",
        ),
        (
            &remote_url,
            "token",
            "Shared access token was rejected by this Hub",
        ),
    ] {
        cycle.input("settings_hub_url", url);
        cycle.control(&format!("settings_hub_auth:{mode}"));
        if mode == "token" {
            cycle.input("settings_hub_token", "wrong-token");
        }
        // A second identical, rejected submission also proves the secure token draft survived.
        for _ in 0..if mode == "token" { 2 } else { 1 } {
            cycle.control("submit_add_hub");
            let rejected = cycle.until(|s| {
                s["pending_hub_save"] == ""
                    && s.settings("add_hub_error")["text"]
                        .as_str()
                        .is_some_and(|t| t.contains(error))
            });
            assert_eq!(rejected.settings("settings_hub_url")["text"], url.as_str());
            assert_eq!(rejected.settings("settings_hub_name")["text"], "work");
            assert_eq!(rejected.settings("submit_add_hub")["enabled"], true);
            assert!(rejected.settings("settings_error_banner").is_null());
            assert_eq!(read_json(&f.config), initial);
        }
    }

    let warning =
        "Hub saved, but it could not be reached right now. Cito will retry automatically.";
    let offline = format!("http://127.0.0.1:{}", port());
    cycle.input("settings_hub_url", &offline);
    cycle.control("settings_hub_auth:none");
    cycle.control("submit_add_hub");
    let saved = cycle.until(|s| {
        s.settings("settings_error_label")["text"] == warning
            && s.settings("add_hub_form").is_null()
            && s.settings("settings_hub:work").is_object()
    });
    assert_eq!(saved["pending_hub_save"], "");
    assert_eq!(read_json(&f.config)["hubs"]["work"]["url"], offline);
    cycle.control("dismiss_settings_error");

    let invite = format!("http://127.0.0.1:{}", port());
    cycle.send_command(json!({"op":"test_clipboard","text":json!({"url":invite,"name":"archive","auth_mode":"none"}).to_string()}));
    cycle.control("paste_hub_invite");
    cycle.until(|s| s.settings("settings_hub_name")["text"] == "archive");
    cycle.control("submit_add_hub");
    let joined = cycle.until(|s| {
        s.settings("settings_error_label")["text"] == warning
            && s.settings("settings_hub:archive").is_object()
    });
    assert_ne!(joined.settings("paste_hub_invite")["text"], "Joining…");
    assert_eq!(read_json(&f.config)["hubs"]["archive"]["url"], invite);
}

#[test]
fn duplicate_endpoint_admission_detail_reaches_settings_and_cli_status() {
    let url = format!("http://127.0.0.1:{}", port());
    let f = Fixture::new(json!({"hubs":{
        "personal":{"url":url,"user":"alice"},
        "work":{"url":format!("{url}/"),"user":"alice"}
    }}));
    let mut cycle = ClosedLoop::new(&f);
    let detail = "Hub URL is already configured under 'personal'";
    let snapshot = f.snapshot();
    let work = snapshot["settings"]["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "work")
        .unwrap();
    assert_eq!(work["status"], "disconnected");
    assert_eq!(work["error"], format!("INVALID_INPUT: {detail}"));
    assert!(!snapshot["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["name"] == "work"));

    cycle.open_panel("settings", None);
    cycle.control("settings_tab:hubs");
    let view = cycle.until(|s| s.settings("settings_hub_status:work").is_object());
    let row = view.settings("settings_hub_status:work");
    for field in ["text", "tooltip"] {
        assert!(
            row[field]
                .as_str()
                .unwrap()
                .ends_with(&format!(" · {detail}")),
            "{row}"
        );
    }
    for args in [&["status"][..], &["status", "--hub", "work"]] {
        let (ok, out, err) = f.command(NATIVE, args, "");
        assert!(
            ok && out.contains(&format!("work · Hub unavailable · {detail}")),
            "{out} {err}"
        );
    }
}

#[test]
fn editing_host_port_retires_saved_feedback_in_place() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["host_hub"]["enabled"] = json!(true);
    let frame = state_with_settings(cfg.clone());
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:hubs");
    control(&f, p, "host_hub_options");
    let input = |value: &str| {
        f.send(
            p,
            json!({"op":"test_settings_input","id":"host_hub_port","value":value}),
        );
    };
    input("4292");
    control(&f, p, "apply_host_hub_port");
    let request = latest(&f, p, "set_host_hub");
    cfg["host_hub"]["port"] = json!(4292);
    f.send(p, json!({"op":"settings","source_op":"set_host_hub","ok":true,"request_id":request["request_id"],"settings":cfg}));
    let button = |snapshot: &Value| snapshot.settings("apply_host_hub_port");
    let saved = button(&inspect(&f, p));
    assert_eq!(saved["text"], "✓ Saved");
    assert_eq!(saved["green"], true);
    assert_eq!(saved["enabled"], false);
    input("4293");
    let edited = button(&inspect(&f, p));
    assert_eq!(edited["instance"], saved["instance"]);
    assert_eq!(edited["enabled"], true);
    assert_eq!(edited["text"], "Apply Port");
    assert_eq!(edited["accessibility_label"], "Apply Port");
    assert_eq!(edited["green"], false);
    input("4292");
    let unchanged = button(&inspect(&f, p));
    assert_eq!(unchanged["enabled"], false);
    assert_eq!(unchanged["text"], "Apply Port");
}

#[test]
fn hub_row_mutations_disable_duplicate_submission_and_settle_correlated_receipts() {
    let (f, p) = ui_fixture();
    let mut frame = state_with_settings(settings());
    frame["settings"]["hubs"][1]["auth_mode"] = json!("oidc");
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:hubs");
    assert_eq!(
        inspect(&f, p).settings("login_hub:work")["text"],
        "Switch Account"
    );
    control(&f, p, "hub_options:work");
    for (id, op) in [
        ("login_hub:work", "hub_action"),
        ("toggle_hub:work", "setup_toggle_hub"),
    ] {
        let before = f.frames(p).len();
        control(&f, p, id);
        let pending = inspect(&f, p);
        assert_eq!(pending.settings(id)["enabled"], false);
        control(&f, p, id);
        inspect(&f, p);
        let actions: Vec<_> = f
            .frames(p)
            .into_iter()
            .skip(before)
            .filter(|a| a["op"] == op)
            .collect();
        assert_eq!(actions.len(), 1);
        let action = &actions[0];
        if op == "hub_action" {
            assert_eq!(action["action"], "switch_account");
        }
        assert!(!action["request_id"].as_str().unwrap().is_empty());
        send_ui_fixture(
            &f,
            p,
            json!({"op":"state","source_op":op,"request_id":"stale","ok":true,"committed":true,"warning":"An older request"}),
        );
        assert_eq!(inspect(&f, p).settings(id)["enabled"], false);
        send_ui_fixture(
            &f,
            p,
            json!({"op":"state","source_op":op,"request_id":action["request_id"],"ok":true,"committed":true,"warning":"Saved; refresh unavailable"}),
        );
        let settled = inspect(&f, p);
        assert_eq!(settled.settings(id)["enabled"], true);
        assert_eq!(settled["pending_controls"], json!([]));
        assert_eq!(
            settled.settings("settings_error_label")["text"],
            "Saved; refresh unavailable"
        );
    }
}

#[test]
fn hub_management_edits_and_revokes_only_the_reviewed_grants_over_real_receipts() {
    let host = Fixture::new(json!({}));
    let (_, port) = host.hub();
    let f = Fixture::new(json!({"default_hub":"work", "hubs":{
        "local":{"url":"local://"}, "work":{"url":format!("http://127.0.0.1:{port}"),"user":"local"}
    }}));
    let rpc = |op, mut input: Value| {
        input["op"] = json!(op);
        let (status, body) = http(port, "/v1/rpc", Some(&input));
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["ok"], true, "{body}");
        body["result"].clone()
    };
    rpc("management_policy", json!({"policy":"ask"}));
    let mut cycle = RelayLoop::new(&f);
    let principal = cito_native::core::identity::principal("local");
    let principal = principal["principal_id"].as_str().unwrap();
    let register = |session: &str| {
        let listener = cito_native::core::identity::listener_id(principal, "agent", session);
        let public = cito_native::core::identity::public_listener_id("local", &listener);
        rpc(
            "kv_create",
            json!({"key":listener,"data":{"listener_id":listener,"public_id":public,"principal_id":principal,"owner_user":"local",
            "harness":"agent","session_id":session,"scope":"workspace","state":"ACTIVE","title":session,
            "about":format!("Review {session}"),"host_id":"desk","host_name":"Desk","channels":{
                "desk:agent":{"state":"ACTIVE","host_id":"desk","host_name":"Desk","owner_token":"fixture-owner","binding_generation":1}
            }}}),
        );
        listener
    };
    let target = register("Worker");
    let grant = |session: &str| {
        let listener = register(session);
        let approval = rpc(
            "node_control",
            json!({"idempotency_key":session,
            "caller":{"kind":"native","listener_id":listener,"host_id":"desk","owner_token":"fixture-owner"},
            "command":{"kind":"node","action":"rename","listener_id":target,"title":session}}),
        );
        assert_eq!(approval["decision_status"], "pending", "{approval}");
        let decision = rpc(
            "approval_decide",
            json!({"approval_id":approval["approval_id"],"decision":"trust"}),
        );
        assert_eq!(decision["grant_status"], "granted", "{decision}");
    };
    grant("First manager");
    grant("Second manager");
    let (p, count, policy, edit, revoke, track) = (
        cycle.ui,
        "hub_grant_count:work",
        "hub_management_policy:work",
        "edit_hub_policy:work",
        "revoke_hub_grants:work",
        "settings_hub_management_track",
    );
    cycle.until(|s| s.menu("header").is_object());
    f.send(p, json!({"op":"test_open_panel","surface":"settings"}));
    cycle.control("settings_tab:hubs");
    cycle.until(|s| s.settings("hub_options:work").is_object());
    cycle.control("hub_options:work");
    f.send(
        p,
        json!({"op":"test_resize_panel","surface":"settings","width":480,"height":360}),
    );
    let drawer = cycle.until(|s| {
        s.settings(count)["text"] == "Active Trusted Managers: 2"
            && s.settings(revoke)["enabled"] == true
    });
    assert_eq!(drawer.settings(policy)["text"], "Agent Management: Ask");
    assert_eq!(drawer.settings(edit)["text"], "Edit Policy…");
    assert!(drawer.settings(track).is_null());
    cycle.control(edit);
    let form = inspect(&f, p);
    let children = &form.settings("add_hub_form")["children"];
    let section = form.settings("hub_management_section");
    assert!(children.as_array().unwrap().contains(&section));
    assert!(
        section["y"].as_f64().unwrap() + section["height"].as_f64().unwrap()
            <= form.settings("settings_hub_trust_track")["y"]
                .as_f64()
                .unwrap()
    );
    assert_eq!(
        form.settings(track)["selected_id"],
        "settings_hub_management:ask"
    );
    assert!(form.settings(edit).is_null());
    cycle.control("settings_hub_trust:trusted");
    assert_eq!(
        inspect(&f, p).settings(track)["selected_id"],
        "settings_hub_management:ask"
    );
    assert_eq!(f.frames_for(p, "management_policy").count(), 0);
    for (choice, committed) in [("off", "ask"), ("allow", "off"), ("ask", "allow")] {
        cycle.control(&format!("settings_hub_management:{choice}"));
        let pending = inspect(&f, p);
        assert_eq!(
            pending.settings(track)["selected_id"],
            format!("settings_hub_management:{committed}")
        );
        assert_eq!(
            pending.settings("settings_hub_management:allow")["enabled"],
            false
        );
        cycle.until(|s| {
            s.settings(track)["selected_id"] == format!("settings_hub_management:{choice}")
        });
        assert_eq!(rpc("management_policy", json!({}))["policy"], choice);
    }
    assert_eq!(f.frames_for(p, "setup_save_hub").count(), 0);
    assert_eq!(
        inspect(&f, p).settings("settings_hub_trust_track")["selected_id"],
        "settings_hub_trust:trusted"
    );
    cycle.control("cancel_add_hub");
    assert_eq!(
        inspect(&f, p).settings(policy)["text"],
        "Agent Management: Ask"
    );
    cycle.control(revoke);
    let sheet = inspect(&f, p).settings("confirmation_sheet");
    assert_eq!(sheet["default_id"], "confirmation_cancel");
    assert_eq!(sheet["message_text"], "Revoke Trusted Managers for work?");
    assert!(sheet["informative_text"]
        .as_str()
        .unwrap()
        .contains("2 active"));
    f.send(p, json!({"op":"test_settings_key","key":"return"}));
    assert!(inspect(&f, p).settings("confirmation_sheet").is_null());
    let writes = || {
        f.frames_for(p, "session_grants")
            .filter_map(|a| a.get("revoke_grant_id").cloned())
            .collect::<Vec<_>>()
    };
    assert!(writes().is_empty());

    cycle.control(revoke);
    let stable = inspect(&f, p).settings("confirmation_sheet")["instance"].clone();
    grant("Third manager");
    cycle.pump();
    assert_eq!(
        inspect(&f, p).settings("confirmation_sheet")["instance"],
        stable
    );
    cycle.control("confirmation_accept");
    let stale = cycle.until(|s| {
        s.settings(count)["text"] == "Active Trusted Managers: 3"
            && s.settings("settings_error_label")["text"].is_string()
    });
    assert!(stale.settings("settings_error_label")["text"]
        .as_str()
        .unwrap()
        .contains("list changed"));
    assert!(writes().is_empty());
    let grants = rpc("session_grants", json!({}))["grants"]
        .as_array()
        .unwrap()
        .clone();
    cycle.control(revoke);
    cycle.control("confirmation_accept");
    let settled = cycle.until(|s| s.settings(count)["text"] == "Active Trusted Managers: 0");
    assert_eq!(settled.settings(revoke)["enabled"], false);
    assert_eq!(settled.settings(policy)["text"], "Agent Management: Ask");
    let mut expected = grants
        .into_iter()
        .map(|grant| grant["grant_id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    expected.sort();
    assert_eq!(
        writes(),
        expected.into_iter().map(|id| json!(id)).collect::<Vec<_>>()
    );
    assert_eq!(rpc("session_grants", json!({}))["grants"], json!([]));

    cycle.control("hub_options:work");
    grant("Fourth manager");
    grant("Fifth manager");
    let db = host.db("hub/hub.sqlite");
    db.execute("CREATE TRIGGER hold_last BEFORE DELETE ON hub_session_grants WHEN (SELECT COUNT(*) FROM hub_session_grants)=1 BEGIN SELECT RAISE(ABORT,'Last revocation unavailable'); END",&[]).unwrap();
    cycle.control("hub_options:work");
    cycle.until(|s| {
        s.settings(revoke)["enabled"] == true
            && s.settings(count)["text"] == "Active Trusted Managers: 2"
    });
    cycle.control(revoke);
    cycle.control("confirmation_accept");
    cycle.until(|s| {
        s.settings("settings_error_label")["text"]
            .as_str()
            .is_some_and(|text| text.contains("Revoked 1. 1 remaining at last confirmation."))
    });
    assert_eq!(
        rpc("session_grants", json!({}))["grants"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(writes().len(), 5);
    cycle.control("open_directory");
    f.send(
        p,
        json!({"op":"test_directory_query","query":"hub:work Worker"}),
    );
    let worker = cito_native::core::identity::public_listener_id("local", &target);
    cycle.until(|s| {
        s["directory_selected_id"]
            .as_str()
            .is_some_and(|id| id.ends_with(&worker))
    });
    cycle.control("directory_inspect");
    let inspected = cycle.until(|s| {
        s.directory("directory_trusted_manager")["text"]
            .as_str()
            .is_some_and(|text| text.contains("Active grants on this Hub: 1"))
    });
    assert!(inspected.directory("directory_trusted_manager")["text"]
        .as_str()
        .unwrap()
        .contains("Effective Hub policy: Ask"));
}

#[test]
fn remove_hub_confirms_local_effects_but_cannot_remove_the_last_enabled_hub() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    open_settings(&f, p, &cfg, "hubs");
    control(&f, p, "hub_options:work");
    control(&f, p, "remove_hub:work");
    let review = inspect(&f, p);
    assert_eq!(f.frames_for(p, "setup_remove_hub").count(), 0);
    let text = review.settings("confirmation_sheet");
    assert_eq!(text["message_text"], "Remove work?");
    assert_eq!(text["default_id"], "confirmation_cancel");
    assert_eq!(review.settings("confirmation_cancel")["focused"], true);
    assert_eq!(review.settings("settings_hub:work")["hidden"], false);
    f.send(p, json!({"op":"test_tab","surface":"settings"}));
    assert_eq!(
        inspect(&f, p).settings("confirmation_accept")["focused"],
        true
    );
    f.send(
        p,
        json!({"op":"test_tab","surface":"settings","backward":true}),
    );
    assert_eq!(
        inspect(&f, p).settings("confirmation_cancel")["focused"],
        true
    );
    assert!(text["informative_text"]
        .as_str()
        .unwrap()
        .contains("Remote Hub data is untouched"));
    f.send(p, json!({"op":"test_settings_key","key":"escape"}));
    let cancelled = inspect(&f, p);
    assert!(cancelled.settings("confirmation_accept").is_null());
    assert_eq!(cancelled.settings("remove_hub:work")["focused"], true);
    assert_eq!(cancelled["settings_tab"], "hubs");
    control(&f, p, "remove_hub:work");
    f.send(p, json!({"op":"test_settings_key","key":"return"}));
    assert!(inspect(&f, p).settings("confirmation_sheet").is_null());
    assert_eq!(f.frames_for(p, "setup_remove_hub").count(), 0);
    control(&f, p, "remove_hub:work");
    cfg["hubs"][1]["authority_epoch"] = json!(2);
    f.send(p, json!({"op":"settings","settings":cfg}));
    let stale = inspect(&f, p);
    assert!(stale.settings("confirmation_accept").is_null());
    assert_eq!(
        stale.settings("settings_error_label")["text"],
        "This Hub changed. Review the current Hub before removing it."
    );
    assert_eq!(f.frames_for(p, "setup_remove_hub").count(), 0);
    control(&f, p, "remove_hub:work");
    control(&f, p, "confirmation_accept");
    assert_eq!(latest(&f, p, "setup_remove_hub")["hub"], "work");
    cfg["hubs"][0]["enabled"] = json!(false);
    f.send(p, json!({"op":"settings","settings":cfg}));
    let last = inspect(&f, p);
    assert!(last.settings("remove_hub:work").is_null());
    assert!(last.settings("toggle_hub:work").is_null());
}

#[test]
fn hub_status_distinguishes_disabled_oidc_and_static_token_states() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    for hub in cfg["hubs"].as_array_mut().unwrap() {
        // A stale connected status or error must not override a disabled profile.
        hub["enabled"] = json!(false);
        hub["error"] = json!("Older diagnostic");
    }
    open_settings(&f, p, &cfg, "hubs");
    let snapshot = inspect(&f, p);
    for name in ["personal", "work"] {
        let status = snapshot.settings(&format!("settings_hub_status:{name}"));
        assert!(status["text"].as_str().unwrap().ends_with(" · Disabled"));
        let dot = snapshot.settings(&format!("settings_hub_status_dot:{name}"));
        assert_eq!(dot["hidden"], false);
        assert!(dot["background"].is_array());
        assert!(snapshot.settings("host_hub_status").is_null());
        assert_eq!(snapshot.settings("host_hub_live_state")["text"], "Stopped");
        assert!(snapshot.settings(&format!("login_hub:{name}")).is_null());
        assert!(snapshot.settings(&format!("recover_hub:{name}")).is_null());
    }

    cfg["hubs"][1]["enabled"] = json!(true);
    cfg["hubs"][1]["status"] = json!("auth_required");
    cfg["hubs"][1]["auth_mode"] = json!("oidc");
    cfg["hubs"][1]["can_login"] = json!(true);
    cfg["hubs"][1]["capabilities"] = json!({"auth_reason":"oidc_sign_in"});
    cfg["hubs"][1]["error"] = json!("Sign in to reconnect");
    f.send(p, json!({"op":"settings","settings":cfg}));
    let snapshot = inspect(&f, p);
    assert!(snapshot.settings("settings_hub_status:work")["text"]
        .as_str()
        .unwrap()
        .ends_with(" · Sign-in required"));
    assert_eq!(snapshot.settings("login_hub:work")["text"], "Sign In…");
    control(&f, p, "login_hub:work");
    let login = latest(&f, p, "hub_action");
    assert_eq!(login["action"], "login");

    cfg["hubs"][1]["auth_mode"] = json!("token");
    cfg["hubs"][1]["can_login"] = json!(false);
    cfg["hubs"][1]["error"] = json!("Authentication failed");
    cfg["hubs"][1]["capabilities"]["auth_reason"] = json!("token_rejected");
    f.send(p, json!({"op":"settings","settings":cfg}));
    let snapshot = inspect(&f, p);
    assert!(snapshot.settings("settings_hub_status:work")["text"]
        .as_str()
        .unwrap()
        .ends_with("Check or replace the shared access token in Edit."));
    assert!(snapshot.settings("login_hub:work").is_null());

    // The row already covers the matching projected auth failure. A stale
    // request must not retire the pending action; the matching receipt does.
    assert_eq!(snapshot.settings("recover_hub:work")["text"], "Edit Hub…");
    assert!(snapshot.settings("edit_hub:work").is_null());
    control(&f, p, "hub_options:work");
    let expanded = inspect(&f, p);
    assert!(expanded.settings("recover_hub:work").is_null());
    assert_eq!(expanded.settings("edit_hub:work")["text"], "Edit…");
    for request in [json!("stale-login"), login["request_id"].clone()] {
        f.send(
            p,
            json!({"op":"error","source_op":"hub_action","hub":"work",
            "request_id":request,"error":"Authentication failed"}),
        );
        let settled = inspect(&f, p);
        assert!(settled.settings("settings_error_banner").is_null());
        if request == login["request_id"] {
            assert_eq!(
                settled.settings("settings_hub_status:work")["text"],
                snapshot.settings("settings_hub_status:work")["text"]
            );
            assert_eq!(settled["pending_controls"], json!([]));
        }
    }
}

#[test]
fn mounted_hub_sign_in_settles_without_replacing_the_host_name_editor() {
    let f = Fixture::new(json!({}));
    // Allow the mounted-tree and editor checks to finish before the test's
    // successful receipt. The second case still exercises the real timer.
    let p = f.spawn(test_ui_binary(), &[], &[("CITO_UI_RECEIPT_TIMEOUT", "3")]);
    let mut cfg = settings();
    cfg["host_name"] = json!({"effective":"Desk","configured":"Desk","os_default":"Desk"});
    for hub in cfg["hubs"].as_array_mut().unwrap() {
        hub["can_login"] = json!(true);
        hub["status"] = json!("disconnected");
    }
    let mut state = state_with_settings(cfg.clone());
    state["hubs"] = cfg["hubs"].clone();
    open_hubs_for_control_timeout(&f, p, state);
    f.send(p, json!({"op":"test_focus_field","id":"host_name"}));
    f.send(
        p,
        json!({"op":"test_editor_marked","surface":"settings","value":"Studio"}),
    );
    let editing = inspect(&f, p);
    assert_eq!(editing["field_editors"][0]["id"], "host_name");
    assert_eq!(editing["field_editors"][0]["marked"], true);
    let check = |s: Value, pending: bool| {
        let editor = &s["field_editors"][0];
        for key in [
            "id",
            "instance",
            "attached",
            "marked",
            "can_undo",
            "selection_length",
            "selection_location",
        ] {
            assert_eq!(editor[key], editing["field_editors"][0][key], "{key}");
        }
        assert_eq!(
            s.settings("host_name")["instance"],
            editing.settings("host_name")["instance"]
        );
        let work = s.settings("login_hub:work");
        assert_eq!(
            work["text"],
            if pending {
                "Signing In…"
            } else {
                "Sign In…"
            }
        );
        assert_eq!(work["enabled"], !pending);
        let other = s.settings("login_hub:personal");
        assert_eq!(other["text"], "Sign In…");
        assert_eq!(other["enabled"], true);
    };
    f.send(p, json!({"op":"test_menu_open"}));
    control(&f, p, "other_hub_attention:work");
    control(&f, p, "reconnect:work");
    let reconnect = latest(&f, p, "hub_action");
    assert_eq!(reconnect["action"], "reconnect");
    check(inspect(&f, p), false);
    f.send(p, json!({"op":"state","source_op":"hub_action","ok":true,"committed":true,"request_id":reconnect["request_id"]}));
    for expire in [false, true] {
        control(&f, p, "login_hub:work");
        let login = latest(&f, p, "hub_action");
        assert_eq!(login["action"], "login");
        check(inspect(&f, p), true);
        if !expire {
            f.send(p, json!({"op":"state","source_op":"hub_action","ok":true,"committed":true,"request_id":login["request_id"]}));
        }
        wait(|| inspect(&f, p)["pending_controls"] == json!([]));
        let settled = inspect(&f, p);
        if expire {
            assert_eq!(
                settled.settings("settings_error_label")["text"],
                "No confirmation was received. Refresh before retrying."
            );
        } else {
            assert!(settled.settings("settings_error_banner").is_null());
        }
        check(settled, false);
    }
}

#[test]
fn passive_hub_readiness_never_claims_an_operation_banner_by_wording() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    open_settings(&f, p, &cfg, "hubs");
    for (auth, reason, label, detail) in [
        (
            "token",
            Some("token_missing"),
            Some("Access token required"),
            "Check or replace the shared access token in Edit.",
        ),
        (
            "token",
            Some("token_rejected"),
            Some("Access token required"),
            "Check or replace the shared access token in Edit.",
        ),
        ("oidc", Some("oidc_sign_in"), None, "Sign-in required"),
        (
            "oidc",
            Some("oidc_role_denied"),
            None,
            "Account lacks required role",
        ),
        (
            "none",
            Some("anonymous_rejected"),
            Some("Authentication required"),
            "This Hub requires authentication — check Access in Edit.",
        ),
        ("none", None, None, "Hub unavailable."),
    ] {
        let work = &mut cfg["hubs"][1];
        work["auth_mode"] = json!(auth);
        work["status"] = json!(if reason.is_some() {
            "auth_required"
        } else {
            "disconnected"
        });
        work["error"] = json!(reason.map(|_| "Access denied"));
        work["capabilities"] = json!({"auth_reason":reason});
        send_ui_fixture(&f, p, json!({"op":"settings","settings":cfg}));
        send_ui_fixture(
            &f,
            p,
            json!({"op":"error","source_op":"hub_action","hub":"work","error":detail}),
        );
        let view = inspect(&f, p);
        let ending = match label {
            Some(label) => format!(" · {label} — {detail}"),
            None => format!(" · {detail}"),
        };
        assert!(view.settings("settings_hub_status:work")["text"]
            .as_str()
            .unwrap()
            .ends_with(&ending));
        if reason == Some("oidc_role_denied") {
            assert_eq!(view.settings("login_hub:work")["text"], "Switch Account");
        }
        assert_eq!(view.settings("settings_error_label")["text"], detail);
    }

    control(&f, p, "open_add_hub");
    let form = inspect(&f, p);
    assert!(form.settings("settings_hub_status:work").is_null());
    assert_eq!(
        form.settings("settings_error_label")["text"],
        "Hub unavailable."
    );
    send_ui_fixture(
        &f,
        p,
        json!({"op":"error","source_op":"setup_save_hub","error":"Hub unavailable."}),
    );
    let failed = inspect(&f, p);
    assert_eq!(failed.settings("add_hub_error")["text"], "Hub unavailable.");
    // Identical form copy does not own the existing hub_action banner.
    assert_eq!(
        failed.settings("settings_error_label")["text"],
        "Hub unavailable."
    );
    control(&f, p, "cancel_add_hub");
    let rows = inspect(&f, p);
    assert!(rows.settings("settings_hub_status:work").is_object());
    assert_eq!(
        rows.settings("settings_error_label")["text"],
        "Hub unavailable."
    );
    control(&f, p, "dismiss_settings_error");
    assert!(inspect(&f, p).settings("settings_error_banner").is_null());
}

#[test]
fn work_sign_in_banner_is_not_owned_by_the_personal_settings_row() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["hubs"][1]["status"] = json!("auth_required");
    cfg["hubs"][1]["auth_mode"] = json!("oidc");
    cfg["hubs"][1]["can_login"] = json!(true);
    open_settings(&f, p, &cfg, "hubs");
    control(&f, p, "login_hub:work");
    let receipt = settlement::rejected_work_sign_in(&f, p);
    let error = receipt["error"].as_str().unwrap();
    let suffix = format!(" · {error}");

    cfg["hubs"][0]["error"] = json!(error);
    send_ui_fixture(&f, p, json!({"op":"settings","settings":cfg}));
    send_ui_fixture(&f, p, receipt.clone());
    let foreign = inspect(&f, p);
    let row_has_error = |view: &Value, hub: &str| {
        view.settings(&format!("settings_hub_status:{hub}"))["text"]
            .as_str()
            .unwrap()
            .ends_with(&suffix)
    };
    assert!(row_has_error(&foreign, "personal"));
    assert!(!row_has_error(&foreign, "work"));
    assert_eq!(foreign["pending_controls"], json!([]));
    assert_eq!(foreign.settings("settings_error_label")["text"], error);

    cfg["hubs"][1]["error"] = json!(error);
    send_ui_fixture(&f, p, json!({"op":"settings","settings":cfg}));
    let blocked = inspect(&f, p);
    assert!(blocked.settings("settings_hub_status:work")["text"]
        .as_str()
        .unwrap()
        .ends_with(" · Sign-in required"));
    assert_eq!(blocked.settings("settings_error_label")["text"], error);
    // A different operation on the same authority refreshes both rows. Neither
    // passive diagnostic can consume the correlated sign-in failure.
    control(&f, p, "auto_listen_hub:work");
    let auto = latest(&f, p, "set_auto_listen");
    assert_eq!(auto["hub"], "work");
    assert_ne!(receipt["request_id"], auto["request_id"]);
    cfg["hubs"][1]["status"] = json!("connected");
    cfg["hubs"][1]["auto_listen"] = auto["enabled"].clone();
    send_ui_fixture(
        &f,
        p,
        json!({"op":"settings","settings":cfg,"hub":"work","source_op":"set_auto_listen",
        "request_id":auto["request_id"],"ok":true,"committed":true}),
    );
    let other = inspect(&f, p);
    assert_eq!(other["pending_controls"], json!([]));
    assert!(row_has_error(&other, "personal"));
    assert!(row_has_error(&other, "work"));
    assert_eq!(other.settings("settings_error_label")["text"], error);
    control(&f, p, "dismiss_settings_error");
    let dismissed = inspect(&f, p);
    assert!(dismissed.settings("settings_error_banner").is_null());
    assert!(row_has_error(&dismissed, "work"));

    // A correlated save failure belongs to the submitted form alone.
    control(&f, p, "hub_options:work");
    control(&f, p, "edit_hub:work");
    control(&f, p, "submit_add_hub");
    let save = latest(&f, p, "setup_save_hub");
    f.send(p, json!({"op":"error","source_op":"setup_save_hub","request_id":save["request_id"],"error":error}));
    let inline = inspect(&f, p);
    assert_eq!(inline.settings("add_hub_error")["text"], error);
    assert!(inline.settings("settings_error_banner").is_null());
}

fn open_hubs_for_control_timeout(f: &Fixture, p: usize, state: Value) {
    let cfg = state["settings"].clone();
    send_ui_fixture(f, p, state);
    control(f, p, "open_settings");
    // Settle the subscription before timing out a different operation with the same message.
    wait(|| f.frames_for(p, "open_settings").next().is_some());
    let request = f.frames_for(p, "open_settings").next().unwrap();
    send_ui_fixture(
        f,
        p,
        json!({"op":"settings","source_op":"open_settings","ok":true,
        "request_id":request["request_id"],"hub":request["hub"],"settings":cfg}),
    );
    control(f, p, "settings_tab:hubs");
    assert!(inspect(f, p).settings("settings_error_banner").is_null());
}

#[test]
fn host_port_timeout_does_not_suppress_an_independent_work_sign_in_timeout() {
    let (f, p) = settlement::ui_with_short_receipt_timeout();
    let mut cfg = settings();
    cfg["host_hub"]["enabled"] = json!(true);
    cfg["hubs"][1]["status"] = json!("auth_required");
    cfg["hubs"][1]["auth_mode"] = json!("oidc");
    cfg["hubs"][1]["can_login"] = json!(true);
    open_hubs_for_control_timeout(&f, p, state_with_settings(cfg));

    control(&f, p, "host_hub_options");
    input(&f, p, "host_hub_port", "4292");
    control(&f, p, "apply_host_hub_port");
    assert_eq!(latest(&f, p, "set_host_hub")["port"], 4292);
    wait(|| inspect(&f, p)["pending_controls"] == json!([]));
    let host_timeout = inspect(&f, p);
    let error = "No confirmation was received. Refresh before retrying.";
    assert_eq!(host_timeout.settings("host_hub_error")["text"], error);
    assert!(host_timeout.settings("settings_error_banner").is_null());

    control(&f, p, "login_hub:work");
    let login = latest(&f, p, "hub_action");
    assert_eq!(login["hub"], "work");
    assert_eq!(login["action"], "login");
    wait(|| inspect(&f, p)["pending_controls"] == json!([]));
    let both = inspect(&f, p);
    assert_eq!(both.settings("host_hub_error")["text"], error);
    assert_eq!(both.settings("settings_error_label")["text"], error);
}

#[test]
fn host_port_and_other_host_targets_keep_independent_timeout_diagnostics() {
    let error = "No confirmation was received. Refresh before retrying.";
    let port_action = "apply_host_hub_port";
    for (peer, patch) in [
        ("host_hub_auth:token", json!({"auth_mode":"token"})),
        ("toggle_host_hub", json!({"enabled":false})),
    ] {
        for order in [[port_action, peer], [peer, port_action]] {
            let (f, p) = settlement::ui_with_short_receipt_timeout();
            let mut cfg = settings();
            cfg["host_hub"]["enabled"] = json!(true);
            open_hubs_for_control_timeout(&f, p, state_with_settings(cfg));
            control(&f, p, "host_hub_options");
            input(&f, p, "host_hub_port", "4292");
            for (index, id) in order.into_iter().enumerate() {
                control(&f, p, id);
                wait(|| f.frames_for(p, "set_host_hub").count() > index);
                let request = latest(&f, p, "set_host_hub");
                let expected = if id == port_action {
                    json!({"port":4292})
                } else {
                    patch.clone()
                };
                for (key, value) in expected.as_object().unwrap() {
                    assert_eq!(request[key], *value);
                }
                wait(|| inspect(&f, p)["pending_controls"] == json!([]));
                let settled = inspect(&f, p);
                let diagnostic = if id == port_action {
                    "host_hub_error"
                } else {
                    "settings_error_label"
                };
                assert_eq!(settled.settings(diagnostic)["text"], error, "{order:?}");
            }
            let both = inspect(&f, p);
            assert_eq!(both.settings("host_hub_error")["text"], error, "{order:?}");
            assert_eq!(
                both.settings("settings_error_label")["text"],
                error,
                "{order:?}"
            );
        }
    }
}

#[test]
fn host_toggle_failures_settle_and_redraw_the_settings_banner() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["host_hub"]["enabled"] = json!(true);
    send_ui_fixture(&f, p, state_with_settings(cfg.clone()));
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:hubs");
    control(&f, p, "host_hub_options");
    for id in ["toggle_host_hub", "host_hub_auth:token"] {
        control(&f, p, id);
        let request = latest(&f, p, "set_host_hub");
        assert_eq!(inspect(&f, p).settings(id)["enabled"], false);
        cfg["host_hub"]["action_error"] = json!("Sharing failed");
        f.send(p, json!({"op":"settings","source_op":"set_host_hub","request_id":request["request_id"],"ok":false,"error":"Sharing failed","settings":cfg}));
        let s = inspect(&f, p);
        assert_eq!(s["pending_controls"], json!([]));
        assert_eq!(s.settings(id)["enabled"], true);
        assert_eq!(s.settings("settings_error_label")["text"], "Sharing failed");
        assert!(s.settings("host_hub_error").is_null());
        control(&f, p, "dismiss_settings_error");
        let dismissed = inspect(&f, p);
        assert!(dismissed.settings("settings_error_banner").is_null());
        assert!(dismissed.settings("host_hub_error").is_null());
    }
    cfg["host_hub"]["action_error"] = Value::Null;
    cfg["host_hub"]["running"] = json!(false);
    cfg["host_hub"]["error"] = json!("Listener stopped unexpectedly");
    f.send(p, json!({"op":"settings","settings":cfg}));
    let stopped = inspect(&f, p);
    assert_eq!(
        stopped.settings("host_hub_error")["text"],
        "Listener stopped unexpectedly"
    );
    assert_eq!(
        stopped.settings("host_hub_live_state")["text"],
        "Unavailable"
    );
    assert_eq!(stopped.settings("copy_hub_invite")["enabled"], false);
    assert_eq!(stopped.settings("copy_host_hub_mcp_url")["enabled"], false);
}

#[test]
fn clipboard_and_url_invites_confirm_only_the_reviewed_profile_over_real_pipes() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    let work = format!("{root}/work");
    let private = format!("{root}/personal");
    let team = format!("{root}/team");
    let token = "saved-private-token";
    let secret = "saved-private-secret";
    let f = Fixture::new(json!({"default_hub":"local","hubs":{
        "local":{"url":"local://"},
        "Work":{"url":work,"authMode":"none","disabled":true,"user":"alice","trust":"trusted"},
        "personal":{"url":private,"authMode":"token","token":token,"user":"alice","enabled":false},
        "team":{"url":team,"authMode":"oidc","issuer":"https://id.example.com","clientId":"desktop",
            "redirectPort":4321,"clientSecret":secret,"enabled":false,"trust":"untrusted"},
        "first":{"url":root,"enabled":false,"user":"alice"},
        "second":{"url":root,"enabled":false,"user":"bob"}
    }}));
    let mut ui = ClosedLoop::new(&f);
    ui.open_panel("settings", None);
    ui.control("settings_tab:hubs");
    let paste = |ui: &mut ClosedLoop, text: &str| {
        ui.send_command(json!({"op":"test_clipboard","text":text}));
        ui.control("paste_hub_invite");
    };
    let confirm = |ui: &mut ClosedLoop| {
        ui.control("submit_add_hub");
        ui.until(|s| s.settings("add_hub_form").is_null());
        read_json(&f.config)
    };
    let before = read_json(&f.config);
    paste(&mut ui, &work);
    let review = ui.until(|s| s.settings("settings_hub_name")["text"] == "Work");
    assert_eq!(review.settings("settings_hub_user")["text"], "alice");
    assert_eq!(
        review.settings("settings_hub_trust_track")["selected_id"],
        "settings_hub_trust:trusted"
    );
    assert!(review.settings("hub_visibility_caption")["text"]
        .as_str()
        .unwrap()
        .contains("Saved Hub · Disabled"));
    assert_eq!(read_json(&f.config), before);
    ui.send_command(json!({"op":"test_clipboard","text":root}));
    let saved = confirm(&mut ui);
    assert_eq!(saved["hubs"]["Work"]["user"], "alice");
    assert_eq!(saved["hubs"]["Work"]["enabled"], false);
    assert_eq!(saved["hubs"]["Work"]["trust"], "trusted");
    assert_eq!(saved["default_hub"], "local");

    ui.control("open_add_hub");
    ui.input(
        "settings_hub_url",
        &json!({"url":private,"token":""}).to_string(),
    );
    let review = ui.until(|s| s.settings("settings_hub_name")["text"] == "personal");
    assert_eq!(review.settings("settings_hub_user")["text"], "alice");
    assert_eq!(review.settings("settings_hub_token")["secure"], true);
    assert!(review.settings("join_hub_set_default").is_object());
    ui.control("settings_hub_trust:trusted");
    let saved = confirm(&mut ui);
    assert_eq!(saved["hubs"]["personal"]["token"], token);
    assert_eq!(saved["hubs"]["personal"]["trust"], "trusted");
    assert_eq!(saved["hubs"]["personal"]["enabled"], false);

    // A URL-only review selects one saved profile, not every name at this URL.
    paste(&mut ui, &private);
    let reviewed = ui.until(|s| s.settings("settings_hub_name")["text"] == "personal");
    let help = |s: &Value| s.settings("hub_token_instructions")["text"].clone();
    assert!(help(&reviewed)
        .as_str()
        .unwrap()
        .starts_with("Leave blank to keep the saved token"));
    ui.input("settings_hub_name", "unused");
    let changed = ui.inspect();
    assert!(help(&changed)
        .as_str()
        .unwrap()
        .starts_with("Enter a token"));
    assert_eq!(
        changed.settings("settings_hub_token")["placeholder"],
        "Paste token from host Mac"
    );
    assert!(!changed.to_string().contains(token));
    ui.input("settings_hub_name", "personal");
    assert_eq!(help(&ui.inspect()), help(&reviewed));
    ui.input("settings_hub_user", "bob");
    assert!(help(&ui.inspect())
        .as_str()
        .unwrap()
        .starts_with("Enter a token"));
    ui.input("settings_hub_user", "alice");
    assert_eq!(help(&ui.inspect()), help(&reviewed));
    // A new endpoint cannot inherit the saved name, handle, shared token or trust.
    ui.control("settings_hub_trust:trusted");
    ui.input("settings_hub_url", &format!("{root}/another"));
    ui.control("submit_add_hub");
    let fresh = ui.until(|s| {
        s.settings("hub_visibility_caption")["text"]
            .as_str()
            .is_some_and(|t| t.contains("New Hub · Enabled"))
    });
    assert_eq!(fresh.settings("settings_hub_name")["text"], "");
    assert_eq!(fresh.settings("settings_hub_user")["text"], "");
    assert_eq!(
        fresh.settings("settings_hub_auth_track")["selected_id"],
        "settings_hub_auth:auto"
    );
    assert_eq!(
        fresh.settings("settings_hub_trust_track")["selected_id"],
        "settings_hub_trust:untrusted"
    );
    ui.control("cancel_add_hub");
    assert_eq!(read_json(&f.config), saved);

    paste(&mut ui, &format!("cito setup --url {team}"));
    let review = ui.until(|s| s.settings("settings_hub_name")["text"] == "team");
    assert_eq!(
        review.settings("settings_hub_issuer")["text"],
        "https://id.example.com"
    );
    assert_eq!(review.settings("settings_hub_client_id")["text"], "desktop");
    assert_eq!(
        review.settings("settings_hub_redirect_port")["text"],
        "4321"
    );
    let saved = confirm(&mut ui);
    assert_eq!(saved["hubs"]["team"], before["hubs"]["team"]);

    for (input, reason) in [
        (root.clone(), "Multiple saved Hub profiles"),
        (
            json!({"url":format!("{root}/new"),"name":"work","token":""}).to_string(),
            "non-empty Hub token",
        ),
    ] {
        paste(&mut ui, &input);
        ui.until(|s| {
            s.settings("add_hub_error")["text"]
                .as_str()
                .is_some_and(|t| t.contains(reason))
        });
        ui.control("cancel_add_hub");
        assert_eq!(read_json(&f.config), saved);
    }
    ui.control("open_add_hub");
    let rejected_invite =
        json!({"url":"ftp://hub.example.com","authMode":"token","token":"discarded-invite-token"});
    ui.input("settings_hub_url", &rejected_invite.to_string());
    let rejected = ui.until(|s| {
        s.settings("add_hub_error")["text"]
            .as_str()
            .is_some_and(|text| !text.is_empty())
    });
    assert_eq!(rejected.settings("settings_hub_url")["text"], "");
    assert!(!rejected.to_string().contains("discarded-invite-token"));
    ui.control("cancel_add_hub");
    assert_eq!(read_json(&f.config), saved);
    let invite = json!({"url":private,"auth_mode":"token","token":"invite-token"});
    paste(&mut ui, &invite.to_string());
    ui.until(|s| s.settings("settings_hub_name")["text"] == "personal");
    ui.input("settings_hub_name", "unused");
    let same = ui.inspect();
    assert!(help(&same)
        .as_str()
        .unwrap()
        .starts_with("Leave blank to use the invite token"));
    assert!(!same["settings_items"].to_string().contains("invite-token"));
    ui.input("settings_hub_url", &format!("{root}/another"));
    assert!(help(&ui.inspect())
        .as_str()
        .unwrap()
        .starts_with("Enter a token"));
    ui.control("cancel_add_hub");
    // Token material on an undetermined invite is a discovery hint, not
    // a selected access mode in the review form.
    let automatic =
        json!({"url":format!("{root}/automatic"),"name":"automatic","token":"invite-token"});
    paste(&mut ui, &automatic.to_string());
    let review = ui.until(|s| s.settings("settings_hub_name")["text"] == "automatic");
    assert_eq!(
        review.settings("settings_hub_auth_track")["selected_id"],
        "settings_hub_auth:auto"
    );
    ui.control("cancel_add_hub");
    assert_eq!(read_json(&f.config), saved);

    let fresh =
        json!({"url":format!("{root}/new"),"name":"work","enabled":false,"auth_mode":"none"});
    paste(&mut ui, &fresh.to_string());
    let review = ui.until(|s| s.settings("settings_hub_name")["text"] == "work-2");
    assert_eq!(review.settings("settings_hub_user")["text"], "");
    assert!(review.settings("hub_visibility_caption")["text"]
        .as_str()
        .unwrap()
        .contains("New Hub · Disabled"));
    let saved = confirm(&mut ui);
    assert_eq!(saved["hubs"]["work-2"]["url"], fresh["url"]);
    assert_eq!(saved["hubs"]["work-2"]["enabled"], false);
    assert_eq!(saved["hubs"]["Work"]["user"], "alice");
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    for log in [
        f.output(ui.daemon, true),
        f.output(ui.daemon, false),
        fs::read_to_string(f.home.join("ui-stderr")).unwrap(),
    ] {
        assert!(!log.contains(token) && !log.contains(secret));
    }
}

#[test]
fn clipboard_oidc_review_follows_account_switch_but_not_bearer_refresh() {
    for change_mode in [false, true] {
        check_oidc_review_switch(change_mode);
    }
}

fn check_oidc_review_switch(change_mode: bool) {
    let f = Fixture::new(json!({}));
    let issuer = renewable_oidc_issuer(&f);
    let url = format!("http://127.0.0.1:{}", port());
    let config = json!({"default_hub":"local","hubs":{"local":{"url":"local://","authMode":"none"},
        "work":{"url":url,"enabled":true,"authMode":"oidc","issuer":issuer,"clientId":"client"}}});
    fs::write(&f.config, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
    let old = format!("oidc:{issuer}|previous");
    let cache = f.state.join("oidc-token-work.json");
    let record = json!({"id_token":"expired","issuer":issuer,"client_id":"client","expires_at":1,
        "verified_user":"alice","verified_principal_id":old,"token_sha256":cito_native::core::identity::hash("expired")});
    cito_native::support::atomic_write_with_mode(
        &cache,
        record.to_string().as_bytes(),
        Some(0o600),
    )
    .unwrap();
    let browser = f.dir.join("browser");
    script(
        &browser,
        "#!/usr/bin/env python3\nimport sys, urllib.parse as u, urllib.request as r\np=u.parse_qs(u.urlparse(sys.argv[1]).query)\nr.urlopen(p['redirect_uri'][0]+'?'+u.urlencode({'state':p['state'][0], 'code':p['nonce'][0]}), timeout=5).read()\n",
    );
    let mut ui = ClosedLoop::with_env(&f, &[("CITO_BROWSER_BIN", browser.to_str().unwrap())]);
    let hub = || {
        f.snapshot()["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["name"] == "work")
            .unwrap()
            .clone()
    };
    wait(|| hub()["principal_id"] == old);
    let before = fs::read(&f.config).unwrap();
    ui.open_panel("settings", None);
    ui.control("settings_tab:hubs");
    let invite = if change_mode {
        format!("cito setup --hub work --url {url}")
    } else {
        url
    };
    ui.send_command(json!({"op":"test_clipboard","text":invite}));
    ui.control("paste_hub_invite");
    ui.until(|s| s.settings("settings_hub_name")["text"] == "work");
    if change_mode {
        ui.control("settings_hub_auth:none");
        ui.control("submit_add_hub");
        ui.until(|s| {
            s.settings("add_hub_error")["text"]
                .as_str()
                .is_some_and(|t| t.contains("updated"))
        });
    }
    f.action_ok(json!({"op":"hub_action","action":"switch_account","hub":"work"}));
    ui.until(|s| {
        s.settings("add_hub_error")["text"]
            .as_str()
            .is_some_and(|t| t.contains("account changed"))
    });
    let switched = read_json(&cache);
    assert_eq!(
        switched["verified_principal_id"],
        format!("oidc:{issuer}|shared")
    );
    assert_eq!(switched["verified_user"], "alice");
    ui.control("submit_add_hub");
    ui.until(|s| {
        s.settings("add_hub_error")["text"]
            .as_str()
            .is_some_and(|t| t.contains("updated"))
    });
    assert_eq!(fs::read(&f.config).unwrap(), before);
    f.action_ok(json!({"op":"hub_action","action":"login","hub":"work"}));
    wait(|| hub()["user"] == "renamed");
    let refreshed = read_json(&cache);
    assert_eq!(
        refreshed["verified_principal_id"],
        switched["verified_principal_id"]
    );
    assert_ne!(refreshed["token_sha256"], switched["token_sha256"]);
    assert_eq!(fs::read(&f.config).unwrap(), before);
    ui.control("submit_add_hub");
    ui.until(|s| s.settings("add_hub_form").is_null());
    assert_eq!(read_json(&f.config)["default_hub"], "work");
    assert_eq!(
        read_json(&f.config)["hubs"]["work"]["authMode"],
        if change_mode { "none" } else { "oidc" }
    );
}

// Relay real replies individually so a typing hint can arrive out of order.
fn hub_form_reply(f: &Fixture, action: Value, status: u16) -> Value {
    let request = action["request_id"].clone();
    assert!(request.is_string());
    let (actual, body) = f.action(action);
    assert_eq!(actual, status, "{body}");
    let mut reply = None;
    wait(|| {
        reply = ui_frames(f)
            .into_iter()
            .find(|frame| frame["request_id"] == request);
        reply.is_some()
    });
    reply.unwrap()
}

#[test]
fn automatic_add_and_reset_reveal_discovery_before_confirmation() {
    let host = Fixture::new(json!({}));
    let hub_port = port();
    let advertised = "application-release-team-hub";
    host.spawn(
        NATIVE,
        &[
            "hub",
            "--bind",
            "127.0.0.1",
            "--port",
            &hub_port.to_string(),
            "--data-dir",
            host.state.to_str().unwrap(),
            "--auth",
            "none",
            "--name",
            advertised,
        ],
        &[],
    );
    wait(|| std::net::TcpStream::connect(("127.0.0.1", hub_port)).is_ok());
    let url = format!("http://127.0.0.1:{hub_port}");
    for reset in [false, true] {
        let mut config = json!({"hubs":{"local":{"url":"local://"}}});
        if reset {
            config["hubs"]["work"] = json!({"url":url});
        }
        let f = Fixture::new(config);
        f.recording_daemon();
        let p = start(&f);
        send_ui_fixture(&f, p, f.snapshot());
        control(&f, p, "open_settings");
        control(&f, p, "settings_tab:hubs");
        f.send(
            p,
            json!({"op":"test_resize_panel","surface":"settings","width":480,"height":360}),
        );
        if reset {
            control(&f, p, "hub_options:work");
            control(&f, p, "edit_hub:work");
            input(&f, p, "settings_hub_name", "");
        } else {
            control(&f, p, "open_add_hub");
            input(&f, p, "settings_hub_url", &url);
        }
        let before = fs::read(&f.config).unwrap();
        let preview = latest(&f, p, "paste_hub_invite");
        assert_eq!(preview["parse_only"], true);
        control(&f, p, "submit_add_hub");
        assert_eq!(inspect_mounted(&f, p)["pending_hub_save"], "");
        assert_eq!(f.frames_for(p, "setup_save_hub").count(), 0);
        f.send(p, hub_form_reply(&f, preview, 200));
        let check_name = |name: &str| {
            let s = inspect_mounted(&f, p);
            let notice = s.settings("hub_default_name");
            assert_eq!(notice["text"], format!("Default: {name}"));
            assert_eq!(notice["hidden"], false);
            let viewport = s.settings("settings_hubs_tab");
            let bottom = viewport["content_y"].as_f64().unwrap();
            let y =
                s.settings("add_hub_form")["y"].as_f64().unwrap() + notice["y"].as_f64().unwrap();
            assert!(
                y >= bottom
                    && y + notice["height"].as_f64().unwrap()
                        <= bottom + viewport["content_height"].as_f64().unwrap()
            );
            assert_eq!(s.settings("settings_hub_name")["text"], "");
            assert_eq!(s["pending_hub_save"], "");
            assert_eq!(fs::read(&f.config).unwrap(), before);
        };
        check_name("remote");
        f.send(p, json!({"op":"test_settings_scroll","offset":0}));
        control(&f, p, "submit_add_hub");
        let save = latest(&f, p, "setup_save_hub");
        assert_eq!(save["expected_name"], "remote");
        let review = hub_form_reply(&f, save, 200);
        assert_eq!(review["committed"], false);
        assert_eq!(review["config"], json!({"resolved_name":advertised}));
        f.send(p, review);
        check_name(advertised);
        assert_eq!(f.frames_for(p, "setup_save_hub").count(), 1);
        control(&f, p, "submit_add_hub");
        let save = latest(&f, p, "setup_save_hub");
        assert_eq!(save["expected_name"], advertised);
        assert!(save.get("name_explicit").is_none());
        assert_eq!(save["reset_name"] == true, reset);
        f.send(p, hub_form_reply(&f, save, 200));
        assert!(inspect_mounted(&f, p).settings("add_hub_form").is_null());
        let hubs = &read_json(&f.config)["hubs"];
        assert_eq!(hubs[advertised]["url"], url);
        assert!(hubs.get("work").is_none());
    }
}

#[test]
fn hub_token_binding_survives_delayed_hints_and_equivalent_edits() {
    let secret = "new-shared-token";
    for (form, url, source) in [
        ("add", format!("http://127.0.0.1:{}/team", port()), None),
        (
            "edit",
            "http://hub.example.com/team".to_owned(),
            Some("http://hub.example.com:80/team/"),
        ),
        (
            "join",
            "https://hub.example.com/team".to_owned(),
            Some("https://hub.example.com:443/team/"),
        ),
    ] {
        let mut config = json!({"default_hub":"local","hubs":{"local":{"url":"local://"}}});
        if form != "add" {
            config["hubs"]["work"] =
                json!({"url":url,"enabled":false,"authMode":"token","token":"saved"});
        }
        let spelling = format!("{url}///");
        let source = source.unwrap_or(&spelling);
        for token_first in [true, false] {
            let f = Fixture::new(config.clone());
            f.recording_daemon();
            let p = start(&f);
            send_ui_fixture(&f, p, f.snapshot());
            control(&f, p, "open_settings");
            control(&f, p, "settings_tab:hubs");
            let hint = |text: &str| {
                input(&f, p, "settings_hub_url", text);
                let action = latest(&f, p, "paste_hub_invite");
                assert_eq!(action["parse_only"], true);
                assert_eq!(action["invite"], text);
                assert!(!action.to_string().contains(secret));
                assert!(action.get("token_url").is_none() && action.get("changes").is_none());
                let reply = hub_form_reply(&f, action, 200);
                assert!(!reply.to_string().contains(secret));
                reply
            };
            match form {
                "add" => {
                    control(&f, p, "open_add_hub");
                    control(&f, p, "settings_hub_auth:token");
                    input(&f, p, "settings_hub_name", "work");
                }
                "edit" => {
                    control(&f, p, "hub_options:work");
                    control(&f, p, "edit_hub:work");
                }
                _ => {
                    f.send(p, json!({"op":"test_clipboard","text":url}));
                    control(&f, p, "paste_hub_invite");
                    f.send(
                        p,
                        hub_form_reply(&f, latest(&f, p, "paste_hub_invite"), 200),
                    );
                }
            }
            assert_eq!(
                inspect(&f, p).settings("settings_hub_token")["secure"],
                true
            );
            if token_first {
                for invalid in [
                    "https://",
                    "https:///team",
                    "http://:443",
                    "ftp://hub.example.com",
                    "https://bad host",
                    "https://host:65536",
                    "https://user@host",
                    "http://alice@0XAC.04000000.:4291",
                ] {
                    input(&f, p, "settings_hub_url", invalid);
                    if invalid == "https:///team" {
                        let action = latest(&f, p, "paste_hub_invite");
                        f.send(p, hub_form_reply(&f, action, 200));
                    }
                    let snapshot = inspect(&f, p);
                    assert_eq!(
                        snapshot.settings("add_hub_error")["hidden"],
                        false,
                        "{form} {invalid}"
                    );
                    assert!(snapshot.settings("add_hub_error")["text"]
                        .as_str()
                        .unwrap()
                        .contains("Hub URL"));
                    assert_eq!(f.frames_for(p, "setup_save_hub").count(), 0);
                }
                input(&f, p, "settings_hub_url", "");
                input(&f, p, "settings_hub_token", secret);
                f.send(p, json!({"op":"test_focus_field","id":"settings_hub_url"}));
                input(&f, p, "settings_hub_url", "h");
                f.send(p, json!({"op":"test_end_editing"}));
                input(&f, p, "settings_hub_url", "https://");
                control(&f, p, "submit_add_hub");
                assert!(inspect(&f, p).settings("add_hub_error").is_object());
                assert_eq!(f.frames_for(p, "setup_save_hub").count(), 0);
                f.send(p, json!({"op":"test_focus_field","id":"settings_hub_url"}));
                f.send(p, hint("http://h"));
            }
            let delayed = hint(source);
            if token_first {
                f.send(p, json!({"op":"test_end_editing"}));
            } else {
                input(&f, p, "settings_hub_token", secret);
            }
            let equivalent = format!("{url}/");
            f.send(p, hint(&equivalent));
            f.send(p, delayed);
            control(&f, p, "settings_hub_auth:none");
            control(&f, p, "settings_hub_auth:token");
            control(&f, p, "submit_add_hub");
            if form == "join" {
                let review = latest(&f, p, "paste_hub_invite");
                assert_eq!(review["changes"]["token"], secret);
                assert_eq!(review["token_url"], source);
                let reply = hub_form_reply(&f, review, 200);
                assert!(!reply.to_string().contains(secret));
                f.send(p, reply);
                control(&f, p, "submit_add_hub");
            }
            let save = latest(&f, p, "setup_save_hub");
            let (binding, fields) = if form == "join" {
                (
                    &save["reviewed_invite"],
                    &save["reviewed_invite"]["changes"],
                )
            } else {
                (&save, &save)
            };
            assert_eq!(binding["token_url"], source);
            assert_eq!(fields["token"], secret);
            assert_eq!(fields["url"], equivalent);
            assert_eq!(f.action_ok(save)["committed"], true);
            let saved = read_json(&f.config);
            assert_eq!(saved["hubs"]["work"]["token"], secret);
            assert_eq!(saved["hubs"]["work"]["url"], equivalent);
            assert!(saved["hubs"]["work"].get("token_url").is_none());
        }
    }
}

#[test]
fn hub_token_binding_blocks_a_new_destination_until_reentry() {
    let f = Fixture::new(
        json!({"default_hub":"local","hubs":{"local":{"url":"local://"},
        "work":{"url":"https://hub.example.com","authMode":"token","token":"saved","enabled":false}}}),
    );
    f.recording_daemon();
    let p = start(&f);
    send_ui_fixture(&f, p, f.snapshot());
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:hubs");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let destination = format!("http://{}", listener.local_addr().unwrap());
    let source = "https://hub.example.com:443";
    let before = fs::read(&f.config).unwrap();
    for resolved in [false, true] {
        if resolved {
            control(&f, p, "hub_options:work");
            control(&f, p, "edit_hub:work");
        } else {
            control(&f, p, "open_add_hub");
            control(&f, p, "settings_hub_auth:token");
            input(&f, p, "settings_hub_name", "personal");
        }
        input(&f, p, "settings_hub_url", source);
        let first = hub_form_reply(&f, latest(&f, p, "paste_hub_invite"), 200);
        if resolved {
            f.send(p, first);
        }
        input(&f, p, "settings_hub_token", "original-token");
        input(&f, p, "settings_hub_url", "");
        input(&f, p, "settings_hub_url", &destination);
        let hint = latest(&f, p, "paste_hub_invite");
        assert!(!hint.to_string().contains("original-token"));
        f.send(p, hub_form_reply(&f, hint, 200));
        let saves = f.frames_for(p, "setup_save_hub").count();
        control(&f, p, "submit_add_hub");
        if resolved {
            inspect(&f, p);
            assert_eq!(f.frames_for(p, "setup_save_hub").count(), saves);
        } else {
            let rejected = latest(&f, p, "setup_save_hub");
            assert_eq!(rejected["token_url"], source);
            assert_eq!(rejected["token"], "original-token");
            f.send(p, hub_form_reply(&f, rejected, 400));
        }
        assert!(inspect(&f, p).settings("add_hub_error")["text"]
            .as_str()
            .unwrap()
            .contains("URL changed"));
        assert_eq!(fs::read(&f.config).unwrap(), before);
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        if !resolved {
            control(&f, p, "cancel_add_hub");
        }
    }
    drop(listener);
    input(&f, p, "settings_hub_token", "replacement-token");
    control(&f, p, "submit_add_hub");
    let save = latest(&f, p, "setup_save_hub");
    assert_eq!(save["token_url"], destination);
    assert_eq!(f.action_ok(save)["committed"], true);
    assert_eq!(
        read_json(&f.config)["hubs"]["work"]["token"],
        "replacement-token"
    );
}

#[test]
fn clipboard_replacement_token_stays_at_its_reviewed_endpoint_over_real_pipes() {
    let original = format!("http://127.0.0.1:{}/work", port());
    let f = Fixture::new(
        json!({"default_hub":"local","hubs":{"local":{"url":"local://"},
        "work":{"url":original,"authMode":"token","token":"saved","enabled":false}}}),
    );
    let mut ui = ClosedLoop::new(&f);
    ui.open_panel("settings", None);
    ui.control("settings_tab:hubs");
    for (name, replacement) in [("personal", None), ("team", Some("team-replacement"))] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let destination = format!("http://{}", listener.local_addr().unwrap());
        ui.send_command(json!({"op":"test_clipboard","text":original}));
        ui.control("paste_hub_invite");
        ui.until(|s| s.settings("settings_hub_name")["text"] == "work");
        ui.input("settings_hub_token", "work-replacement");
        ui.control("submit_add_hub");
        ui.until(|s| {
            s.settings("hub_visibility_caption")["text"]
                .as_str()
                .is_some_and(|t| t.contains("Includes a shared token"))
        });
        ui.input("settings_hub_url", &destination);
        ui.control("submit_add_hub");
        let review = ui.until(|s| {
            s.settings("hub_visibility_caption")["text"]
                .as_str()
                .is_some_and(|t| t.contains("New Hub · Enabled"))
        });
        assert!(!review.settings("hub_visibility_caption")["text"]
            .as_str()
            .unwrap()
            .contains("Includes a shared token"));
        assert_eq!(
            review.settings("settings_hub_auth_track")["selected_id"],
            "settings_hub_auth:auto"
        );
        if let Some(token) = replacement {
            ui.control("settings_hub_auth:token");
            ui.input("settings_hub_token", token);
            ui.input("settings_hub_url", &format!("{destination}/"));
            ui.control("submit_add_hub");
            ui.until(|s| {
                s.settings("hub_visibility_caption")["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("Includes a shared token"))
            });
        }
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        let respond = |line: &str, body: Value| {
            let mut connection = None;
            wait(|| {
                connection = listener.accept().ok();
                connection.is_some()
            });
            let (mut stream, _) = connection.unwrap();
            let request = read_mock_request(&stream).unwrap();
            assert_eq!(request.line, line);
            assert!(!request
                .headers
                .values()
                .any(|value| value.contains("work-replacement")));
            reply_mock_http(
                &mut stream,
                "200 OK",
                "application/json",
                body.to_string().as_bytes(),
            )
            .unwrap();
            request.headers.get("authorization").cloned()
        };
        let mode = if replacement.is_some() {
            "token"
        } else {
            "none"
        };
        let before = read_json(&f.config);
        for confirm in [false, true] {
            ui.control("submit_add_hub");
            assert_eq!(
                respond(
                    "GET /health HTTP/1.1",
                    json!({"ok":true,"auth_mode":mode,"name":name})
                ),
                None
            );
            if let Some(token) = replacement {
                assert_eq!(
                    respond("POST /v1/rpc HTTP/1.1", json!({"ok":true,"result":{}})),
                    Some(format!("Bearer {token}"))
                );
            }
            if !confirm {
                ui.until(|s| s.settings("hub_default_name")["text"] == format!("Default: {name}"));
                assert_eq!(read_json(&f.config), before);
            }
        }
        ui.until(|s| s.settings("add_hub_form").is_null());
        let saved = read_json(&f.config);
        assert_eq!(saved["hubs"]["work"]["token"], "saved");
        assert_eq!(saved["hubs"][name]["authMode"], mode);
        assert_eq!(saved["hubs"][name]["token"].as_str(), replacement);
        assert!(!saved.to_string().contains("work-replacement"));
    }
}

#[test]
fn clipboard_rejoin_rechecks_edits_and_config_drift_before_confirmation() {
    let host = Fixture::new(
        json!({"host_hub":{"enabled":true,"bind":"127.0.0.1","port":0,"auth_mode":"none"}}),
    );
    host.daemon(&[]);
    let hosted = host.snapshot();
    let url = hosted["settings"]["host_hub"]["endpoint_url"]
        .as_str()
        .unwrap();
    let f = Fixture::new(json!({"default_hub":"personal","hubs":{
        "personal":{"url":"http://127.0.0.1:1","autoListen":false},
        "Work":{"url":url,"authMode":"none","user":"alice","autoListen":false}
    }}));
    let mut ui = RelayLoop::new(&f);
    ui.until(|s| s.menu("header").is_object());
    ui.control("open_settings");
    ui.control("settings_tab:hubs");
    let invite = format!("cito setup --hub work --url {url} --default");
    let paste = |ui: &mut RelayLoop| {
        f.send(ui.ui, json!({"op":"test_clipboard","text":invite}));
        ui.control("paste_hub_invite");
        ui.until(|s| s.settings("settings_hub_name")["text"] == "Work")
    };
    let before = read_json(&f.config);
    let review = paste(&mut ui);
    assert_eq!(
        review.settings("join_hub_set_default")["accessibility_value"],
        0
    );
    ui.input("settings_hub_user", "bob");
    ui.control("cancel_add_hub");
    assert_eq!(read_json(&f.config), before);
    paste(&mut ui);
    f.action_ok(json!({"op":"setup_save_hub","edit":true,"original_name":"Work","user":"bob"}));
    let drifted = read_json(&f.config);
    ui.control("submit_add_hub");
    let failed = ui.until(|s| {
        s.settings("add_hub_error")["text"]
            .as_str()
            .is_some_and(|t| t.contains("changed"))
    });
    assert_eq!(failed.settings("settings_hub_user")["text"], "alice");
    assert_eq!(read_json(&f.config), drifted);
    let (_, status, result) = ui
        .results
        .iter()
        .rev()
        .find(|(action, _, _)| action["op"] == "setup_save_hub")
        .expect("the stale review must reach the daemon");
    assert_eq!(*status, 400, "{result}");
    assert!(
        result["error"]
            .as_str()
            .is_some_and(|error| error.contains("Hub configuration or account changed")),
        "{result}"
    );
    // Observe the new authority on the real wire as well as the rejection;
    // the authority change may retire a preview dispatched too early.
    let has_new_account = |frame: &Value| {
        frame["settings"]["hubs"].as_array().is_some_and(|hubs| {
            hubs.iter()
                .any(|hub| hub["name"] == "Work" && hub["user"] == "bob")
        })
    };
    wait(|| ui.frames.iter().any(has_new_account) || ui.pump_through(has_new_account));
    ui.until(|s| s.settings("submit_add_hub")["enabled"] == true);
    let previews = f.frames_for(ui.ui, "paste_hub_invite").count();
    ui.control("submit_add_hub");
    assert_eq!(
        f.frames_for(ui.ui, "paste_hub_invite").count(),
        previews + 1,
        "stale save rejection and the updated account must settle before re-review"
    );
    ui.until(|s| {
        s.settings("settings_hub_user")["text"] == "bob"
            && s.settings("submit_add_hub")["enabled"] == true
    });
    assert_eq!(read_json(&f.config), drifted);
    ui.control("join_hub_set_default");
    ui.control("settings_hub_trust:trusted");
    ui.input("settings_hub_user", "");
    let previews = f.frames_for(ui.ui, "paste_hub_invite").count();
    ui.control("submit_add_hub");
    let preview = latest(&f, ui.ui, "paste_hub_invite");
    assert_eq!(
        f.frames_for(ui.ui, "paste_hub_invite").count(),
        previews + 1
    );
    assert_eq!(preview["parse_only"], true);
    assert_eq!(preview["changes"].get("user"), Some(&Value::Null));
    // The previous review's "updated" notice and the just-edited blank
    // field are already visible while this new review is still in flight.
    let updated = ui.until(|s| {
        s.settings("submit_add_hub")["enabled"] == true
            && s.settings("settings_hub_user")["text"] == ""
            && s.settings("add_hub_error")["text"]
                .as_str()
                .is_some_and(|t| t.contains("updated"))
    });
    assert_eq!(
        updated.settings("join_hub_set_default")["accessibility_value"],
        1
    );
    assert_eq!(read_json(&f.config), drifted);
    assert!(ui.frames.iter().any(|frame| {
        frame["op"] == "hub_invite" && frame["request_id"] == preview["request_id"]
    }));
    let submitted = f.frames_for(ui.ui, "setup_save_hub").count();
    ui.control("submit_add_hub");
    assert_eq!(
        f.frames_for(ui.ui, "setup_save_hub").count(),
        submitted + 1,
        "confirming the updated review must emit a save, not another preview: {}",
        latest(&f, ui.ui, "paste_hub_invite")
    );
    ui.until(|s| s.settings("add_hub_form").is_null());
    let saved = read_json(&f.config);
    assert_eq!(saved["default_hub"], "Work");
    assert_eq!(saved["hubs"]["Work"]["trust"], "trusted");
    assert!(saved["hubs"]["Work"].get("user").is_none());
}

#[test]
fn clipboard_review_owns_only_its_correlated_parse_errors() {
    let (f, p) = ui_fixture();
    let frame = state_with_settings(settings());
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:hubs");
    control(&f, p, "open_add_hub");
    f.send(
        p,
        json!({"op":"test_clipboard","text":"https://hub.example.com"}),
    );
    control(&f, p, "paste_hub_invite");
    let parse = latest(&f, p, "paste_hub_invite");
    assert_eq!(parse["parse_only"], true);
    f.send(p, json!({"op":"error","source_op":"setup_save_hub","request_id":"unrelated","error":"Other request failed"}));
    let reading = inspect(&f, p);
    assert!(reading.settings("add_hub_error").is_null());
    assert!(reading.settings("settings_hub_url").is_null());
    assert_eq!(reading.settings("submit_add_hub")["enabled"], false);
    assert_eq!(reading.settings("paste_hub_invite")["text"], "Reviewing…");
    control(&f, p, "paste_hub_invite");
    assert_eq!(f.frames_for(p, "paste_hub_invite").count(), 1);
    send_ui_fixture(
        &f,
        p,
        json!({"op":"error","source_op":"paste_hub_invite","request_id":parse["request_id"],"error":"Invite could not be read"}),
    );
    let settled = inspect(&f, p);
    assert_eq!(
        settled.settings("add_hub_error")["text"],
        "Invite could not be read"
    );
    f.send(
        p,
        json!({"op":"test_clipboard","text":"https://fixed.example.com"}),
    );
    control(&f, p, "paste_hub_invite");
    wait(|| f.frames_for(p, "paste_hub_invite").count() == 2);
    let retry = latest(&f, p, "paste_hub_invite");
    assert_ne!(retry["request_id"], parse["request_id"]);
    assert_eq!(retry["parse_only"], true);
    assert_eq!(
        serde_json::from_str::<Value>(retry["invite"].as_str().unwrap()).unwrap()["url"],
        "https://fixed.example.com"
    );
    assert_eq!(f.frames_for(p, "setup_save_hub").count(), 0);
}

#[test]
fn clipboard_review_does_not_replace_a_pending_hub_save() {
    let error = "No confirmation was received. Refresh before retrying.";
    let mut cfg = settings();
    cfg["hubs"].as_array_mut().unwrap().pop();
    let (f, p) = settlement::ui_with_short_receipt_timeout();
    open_hubs_for_control_timeout(&f, p, state_with_settings(cfg));
    control(&f, p, "open_add_hub");
    input(&f, p, "settings_hub_url", "https://work.example.com");
    input(&f, p, "settings_hub_name", "work");
    control(&f, p, "submit_add_hub");
    assert_eq!(latest(&f, p, "setup_save_hub")["name"], "work");
    let previews = f.frames_for(p, "paste_hub_invite").count();
    f.send(
        p,
        json!({"op":"test_clipboard","text":"https://other.example.com"}),
    );
    control(&f, p, "paste_hub_invite");
    wait(|| inspect(&f, p).settings("add_hub_error")["text"] == error);
    assert_eq!(f.frames_for(p, "paste_hub_invite").count(), previews);
    assert_eq!(inspect(&f, p).settings("settings_hub_name")["text"], "work");
}

#[test]
fn clipboard_review_does_not_end_marked_text() {
    let (f, p) = settlement::ui_with_short_receipt_timeout();
    open_hubs_for_control_timeout(&f, p, state_with_settings(settings()));
    control(&f, p, "open_add_hub");
    let field = "settings_hub_user";
    f.send(p, json!({"op":"test_focus_field","id":field}));
    f.send(p, json!({"op":"test_editor_marked","value":"composing"}));
    let editing = inspect(&f, p);
    assert_eq!(editing["field_editors"][0]["id"], field);
    assert_eq!(editing["field_editors"][0]["marked"], true);
    let same_editor = |snapshot: &Value| {
        for key in [
            "id",
            "instance",
            "marked",
            "attached",
            "can_undo",
            "selection_length",
            "selection_location",
        ] {
            assert_eq!(
                snapshot["field_editors"][0][key], editing["field_editors"][0][key],
                "{key}"
            );
        }
        assert_eq!(
            snapshot.settings(field)["instance"],
            editing.settings(field)["instance"]
        );
    };

    let button = "paste_hub_invite";
    f.send(
        p,
        json!({"op":"test_clipboard","text":"https://personal.example.com"}),
    );
    control(&f, p, button);
    let blocked = inspect(&f, p);
    assert_eq!(f.frames_for(p, "paste_hub_invite").count(), 0);
    same_editor(&blocked);
    assert_eq!(
        blocked.settings("settings_error_label")["text"],
        "Save or cancel the current Hub draft before reviewing a clipboard invite."
    );
}

#[test]
fn a_late_parse_failure_cannot_consume_the_current_invite() {
    let (f, p) = ui_fixture();
    open_settings(&f, p, &settings(), "hubs");
    control(&f, p, "open_add_hub");
    let paste = |value| {
        input(&f, p, "settings_hub_url", value);
        latest(&f, p, "paste_hub_invite")["request_id"].clone()
    };
    let old = paste("cito setup --url https://old.example.com");
    let current = paste("cito setup --url https://new.example.com");
    assert_ne!(old, current);
    f.send(p,json!({"op":"error","source_op":"paste_hub_invite","request_id":old,"error":"Delayed invalid invite"}));
    f.send(p,json!({"op":"hub_invite","request_id":current,"config":{"name":"corrected","url":"https://new.example.com"}}));
    let parsed = inspect(&f, p);
    assert_eq!(parsed.settings("settings_hub_name")["text"], "corrected");
    assert!(parsed.settings("settings_error_banner").is_null());

    let pending = paste("cito setup --url https://stale.example.com");
    control(&f, p, "settings_hub_auth:token");
    f.send(p,json!({"op":"hub_invite","request_id":pending,"config":{"name":"stale","url":"https://stale.example.com","authMode":"none"}}));
    let edited = inspect(&f, p);
    assert_eq!(edited.settings("settings_hub_name")["text"], "corrected");
    assert_eq!(edited.settings("settings_hub_token")["secure"], true);
    f.send(
        p,
        json!({"op":"test_resize_panel","surface":"settings","width":480,"height":360}),
    );
    let token = "a".repeat(64);
    for style in ["legacy", "overlay"] {
        f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
        input(&f, p, "settings_hub_token", &token);
        f.send(
            p,
            json!({"op":"test_focus_field","id":"settings_hub_token"}),
        );
        let resized = inspect(&f, p);
        assert_eq!(resized.settings("settings_panel")["width"], 480);
        assert_eq!(resized.settings("settings_hub_token")["secure"], true);
        assert!(resized["field_editors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|editor| editor["id"] == "settings_hub_token"));
        assert!(!resized.to_string().contains(&token));
    }
}

#[test]
fn joined_hub_order_sharing_and_removal_preserve_both_stores() {
    let remote = Fixture::new(json!({}));
    let (_, remote_port) = remote.hub();
    let share_port = port();
    let url = format!("http://127.0.0.1:{remote_port}");
    let f = Fixture::new(
        json!({"default_hub":"local","hub_order":["local","archive"],
        "hubs":{"local":{"url":"local://"},"archive":{"url":"https://archive.example.com","enabled":false}},
        "host_hub":{"enabled":false,"bind":"127.0.0.1","port":share_port,"auth_mode":"none"}}),
    );
    let meta = f.provider("delivered_unconfirmed");
    let mut cycle = RelayLoop::new(&f);
    f.tool(
        "cito_listen",
        json!({"hub":"local","title":"Local review","about":"Review locally"}),
        meta.clone(),
    );
    let listeners = || {
        f.rows("SELECT listener_id,binding_generation FROM local_listeners WHERE hub='local' AND status='ACTIVE' ORDER BY listener_id")
    };
    wait(|| listeners().len() == 2);
    let before = listeners();
    cycle.until(|s| s.menu("header").is_object());
    f.send(
        cycle.ui,
        json!({"op":"test_open_panel","surface":"settings"}),
    );
    cycle.until(|s| s.settings("settings_hubs_tab").is_object());
    cycle.control("settings_tab:hubs");
    let committed = read_json(&f.config);
    for cancel in [true, false] {
        f.send(cycle.ui, json!({"op":"test_clipboard","text":format!("cito setup --hub work --url {url} --auth none")}));
        cycle.control("paste_hub_invite");
        let reviewed = cycle.until(|s| s.settings("settings_hub_name")["text"] == "work");
        if reviewed.settings("join_hub_set_default")["accessibility_value"] == 1 {
            cycle.control("join_hub_set_default");
        }
        assert_eq!(read_json(&f.config), committed);
        if cancel {
            cycle.control("cancel_add_hub");
            cycle.until(|s| s.settings("add_hub_form").is_null());
            assert_eq!(f.frames_for(cycle.ui, "setup_save_hub").count(), 0);
        } else {
            cycle.control("submit_add_hub");
            cycle.until(|s| s.settings("settings_hub:work").is_object());
        }
    }
    let order = |s: &Value| {
        nodes(&s["settings_items"])
            .into_iter()
            .filter_map(|row| {
                Some(
                    row["id"]
                        .as_str()?
                        .strip_prefix("settings_hub:")?
                        .to_owned(),
                )
            })
            .collect::<Vec<_>>()
    };
    let inventory = inspect(&f, cycle.ui);
    assert_eq!(order(&inventory), ["local", "archive", "work"]);
    let scroll = inventory.settings("settings_hubs_tab");
    // Native accessibility traversal follows the mounted inventory hierarchy.
    let children = scroll["children"].as_array().unwrap();
    let position = |id| children.iter().position(|view| view["id"] == id).unwrap();
    let sharing = inventory.settings("host_hub_card");
    let sharing_top = sharing["y"].as_f64().unwrap() + sharing["height"].as_f64().unwrap();
    for id in [
        "connected_hubs_heading",
        "settings_hub:local",
        "settings_hub:archive",
        "settings_hub:work",
    ] {
        assert!(
            position(id) < position("host_hub_card"),
            "{id}: {children:?}"
        );
        assert!(
            inventory.settings(id)["y"].as_f64().unwrap() > sharing_top,
            "{id}"
        );
    }
    assert!(inventory.settings("recover_hub:archive").is_null());
    assert_eq!(
        inventory.settings("hub_options:archive")["accessibility_role"],
        "AXButton"
    );
    f.send(
        cycle.ui,
        json!({"op":"test_focus_field","id":"paste_hub_invite"}),
    );
    for id in [
        "open_add_hub",
        "hub_options:local",
        "auto_listen_hub:local",
        "hub_options:archive",
        "hub_options:work",
        "auto_listen_hub:work",
        "copy_hub_mcp_url:work",
        "toggle_host_hub",
    ] {
        f.send(cycle.ui, json!({"op":"test_tab","surface":"settings"}));
        let focused = inspect(&f, cycle.ui);
        assert_eq!(
            focused.settings(id)["focused"],
            true,
            "expected Tab to {id}; got {:?}",
            nodes(&focused["settings_items"])
                .into_iter()
                .filter(|v| v["focused"] == true)
                .map(|v| v["id"].clone())
                .collect::<Vec<_>>()
        );
    }
    f.tool(
        "cito_listen",
        json!({"hub":"work","title":"Remote review","about":"Review remotely"}),
        meta.clone(),
    );
    let sent = f.tool(
        "cito_send",
        json!({"to":"work:@self","message":"Keep remote history"}),
        meta.clone(),
    );
    let remote_db = remote.db("hub/hub.sqlite");
    let signals = || {
        remote_db
            .query(
                "SELECT signal_id,CAST(data AS TEXT) AS data FROM hub_signals ORDER BY seq",
                &[],
            )
            .unwrap()
    };
    let registrations = || {
        remote_db
            .query("SELECT key FROM hub_kv ORDER BY key", &[])
            .unwrap()
    };
    let remote_signals = signals();
    assert_eq!(remote_signals.len(), 1);
    assert_eq!(
        sent["signal_id"],
        format!("work:{}", remote_signals[0]["signal_id"].as_str().unwrap())
    );

    cycle.control("hub_options:archive");
    cycle.control("move_hub_down:archive");
    cycle.until(|s| order(s) == ["local", "work", "archive"]);
    assert_eq!(read_json(&f.config)["default_hub"], "local");
    cycle.control("hub_options:work");
    cycle.control("set_default_hub:work");
    let changed = cycle.until(|s| s.settings("default_hub:work")["text"] == "Default");
    assert_eq!(order(&changed), ["local", "work", "archive"]);
    assert_eq!(read_json(&f.config)["default_hub"], "work");

    cycle.control("host_hub_options");
    cycle.input("host_hub_port", "not-a-port");
    cycle.control("toggle_host_hub");
    cycle.until(|s| s.settings("toggle_host_hub")["text"] == "Stop Sharing");
    let start = latest(&f, cycle.ui, "set_host_hub");
    assert_eq!(start["enabled"], true);
    assert!(start.get("port").is_none());
    assert_eq!(read_json(&f.config)["host_hub"]["port"], share_port);
    assert_eq!(http(share_port, "/health", None).0, 200);
    let copy = |cycle: &mut RelayLoop<'_>, id| {
        cycle.control(id);
        inspect(cycle.f, cycle.ui)["clipboard"].clone()
    };
    let invite = copy(&mut cycle, "copy_hub_invite");
    let mcp = copy(&mut cycle, "copy_host_hub_mcp_url");
    let expected_endpoint = format!("http://127.0.0.1:{share_port}");
    assert!(invite.as_str().unwrap().contains(&expected_endpoint));
    assert_eq!(mcp, format!("{expected_endpoint}/mcp"));
    let sharing_config = fs::read(&f.config).unwrap();
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let occupied_port = occupied.local_addr().unwrap().port();
    cycle.input("host_hub_port", &occupied_port.to_string());
    cycle.control("apply_host_hub_port");
    let apply = latest(&f, cycle.ui, "set_host_hub");
    assert_eq!(apply["port"], occupied_port);
    let rejected = cycle.until(|s| {
        s.settings("host_hub_error")["text"]
            .as_str()
            .is_some_and(|e| e.contains("Address already in use"))
    });
    assert_eq!(
        rejected.settings("host_hub_port")["text"],
        occupied_port.to_string()
    );
    assert!(rejected.settings("settings_error_banner").is_null());
    assert_eq!(rejected.settings("host_hub_live_state")["text"], "Running");
    assert_eq!(
        rejected.settings("host_hub_endpoint")["text"],
        expected_endpoint
    );
    let failure = cycle
        .frames
        .iter()
        .find(|frame| {
            frame["request_id"] == apply["request_id"]
                && frame["settings"]["host_hub"]["action_error"].is_string()
        })
        .unwrap();
    assert_eq!(failure["settings"]["host_hub"]["running"], true);
    assert!(failure["settings"]["host_hub"]["error"].is_null());
    assert_eq!(copy(&mut cycle, "copy_hub_invite"), invite);
    assert_eq!(copy(&mut cycle, "copy_host_hub_mcp_url"), mcp);
    assert_eq!(fs::read(&f.config).unwrap(), sharing_config);
    assert_eq!(http(share_port, "/health", None).0, 200);
    cycle.control("settings_tab:apps");
    let connectors = inspect(&f, cycle.ui);
    let picker = connectors.settings("choose_remote_mcp_hub");
    assert_eq!(picker["kind"], "popup");
    assert_eq!(picker["selected_id"], "work");
    assert_eq!(
        connectors.settings("remote_mcp_endpoint")["text"],
        format!("{url}/mcp")
    );
    f.send(
        cycle.ui,
        json!({"op":"test_pick","id":"choose_remote_mcp_hub","choice":"This Mac (Shared Hub)"}),
    );
    assert_eq!(copy(&mut cycle, "copy_connector_mcp_url"), mcp);
    cycle.control("settings_tab:hubs");
    cycle.control("toggle_host_hub");
    cycle.until(|s| s.settings("toggle_host_hub")["text"] == "Start Sharing");
    assert!(std::net::TcpStream::connect(("127.0.0.1", share_port)).is_err());
    assert_eq!(listeners(), before);
    let sent = f.tool(
        "cito_send",
        json!({"to":"local:@self","message":"Still local"}),
        meta,
    );
    let id = sent["signal_id"]
        .as_str()
        .unwrap()
        .strip_prefix("local:")
        .unwrap();
    wait(|| {
        f.db("state.sqlite")
            .query(
                "SELECT signal_id FROM local_signals WHERE hub='local' AND signal_id=?",
                &[json!(id)],
            )
            .unwrap()
            .len()
            == 1
    });

    let nodes_before = registrations();
    assert!(nodes_before.len() >= 2);
    if inspect(&f, cycle.ui).settings("remove_hub:work").is_null() {
        cycle.control("hub_options:work");
    }
    cycle.control("remove_hub:work");
    assert!(inspect(&f, cycle.ui)
        .settings("confirmation_accept")
        .is_object());
    assert_eq!(f.frames_for(cycle.ui, "setup_remove_hub").count(), 0);
    cycle.control("confirmation_accept");
    cycle.until(|s| s.settings("settings_hub:work").is_null());
    assert!(read_json(&f.config)["hubs"].get("work").is_none());
    assert_eq!(signals(), remote_signals);
    assert_eq!(registrations(), nodes_before);
    assert_eq!(listeners(), before);
    for op in [
        "setup_save_hub",
        "setup_reorder_hub",
        "setup_set_default_hub",
        "set_host_hub",
        "setup_remove_hub",
    ] {
        let requests = f.frames_for(cycle.ui, op).collect::<Vec<_>>();
        assert_eq!(
            requests.len(),
            if op == "set_host_hub" { 3 } else { 1 },
            "{op}"
        );
        for action in requests {
            assert!(action["request_id"].is_string(), "{action}");
            let succeeded = action["request_id"] != apply["request_id"];
            assert!(
                cycle
                    .frames
                    .iter()
                    .any(|frame| frame["request_id"] == action["request_id"]
                        && frame["source_op"] == op
                        && frame["ok"] == succeeded),
                "{action}"
            );
        }
    }
}

#[test]
fn only_apply_validates_the_port_draft_and_start_uses_the_committed_port() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["host_hub"]["port"] = json!(0);
    open_settings(&f, p, &cfg, "hubs");
    let set_host = || f.frames_for(p, "set_host_hub").count();
    control(&f, p, "toggle_host_hub");
    let s = inspect(&f, p);
    assert_eq!(set_host(), 0);
    assert!(s.settings("host_hub_port").is_null());
    control(&f, p, "host_hub_options");
    assert_eq!(inspect(&f, p).settings("host_hub_port")["text"], "0");

    cfg["host_hub"]["port"] = json!(4291);
    f.send(p, json!({"op":"settings","settings":cfg}));
    for bad in ["0", "65536", "not-a-port"] {
        input(&f, p, "host_hub_port", bad);
        control(&f, p, "apply_host_hub_port");
        let s = inspect(&f, p);
        assert!(s.settings("host_hub_error")["text"]
            .as_str()
            .unwrap()
            .contains("1 to 65535"));
        assert_eq!(set_host(), 0);
    }
    control(&f, p, "toggle_host_hub");
    let start = latest(&f, p, "set_host_hub");
    assert_eq!(start["enabled"], true);
    assert!(start.get("port").is_none());
    control(&f, p, "host_hub_auth:token");
    let access = latest(&f, p, "set_host_hub");
    assert_eq!(access["auth_mode"], "token");
    assert!(access.get("port").is_none());
    assert_eq!(
        inspect(&f, p).settings("host_hub_port")["text"],
        "not-a-port"
    );

    for legal in [1, 65535] {
        input(&f, p, "host_hub_port", &format!(" {legal} "));
        control(&f, p, "apply_host_hub_port");
        let apply = latest(&f, p, "set_host_hub");
        assert_eq!(apply["port"], legal);
        cfg["host_hub"]["port"] = json!(legal);
        f.send(p, json!({"op":"settings","source_op":"set_host_hub","request_id":apply["request_id"],"ok":true,"settings":cfg}));
        assert_eq!(
            inspect(&f, p).settings("apply_host_hub_port")["text"],
            "✓ Saved"
        );
    }
}

#[test]
fn v49_hub_save_settles_by_request_even_without_a_matching_projected_name() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    let frame = state_with_settings(cfg.clone());
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:hubs");
    control(&f, p, "open_add_hub");
    for (id, value) in [
        ("settings_hub_name", "shared"),
        ("settings_hub_url", "https://EXAMPLE.COM:443/"),
    ] {
        f.send(p, json!({"op":"test_settings_input","id":id,"value":value}));
    }
    control(&f, p, "submit_add_hub");
    let request = latest(&f, p, "setup_save_hub");
    f.send(p,json!({"op":"settings","ok":true,"source_op":"setup_save_hub","request_id":request["request_id"],"settings":cfg}));
    assert!(
        inspect(&f, p).settings("add_hub_form").is_null(),
        "A matching explicit success settles even when its projection omits the saved Hub"
    );
    cfg["hubs"].as_array_mut().unwrap().push(json!({"name":"shared","url":"https://example.com/","auth_mode":"none","enabled":true,"is_default":false,"status":"connected"}));
    f.send(p,json!({"op":"settings","ok":true,"source_op":"setup_save_hub","request_id":request["request_id"],"settings":cfg}));
    assert!(inspect(&f, p).settings("add_hub_form").is_null());
}

#[test]
fn v39_invite_parse_receipts_stay_in_the_form_and_modal_return_cannot_submit() {
    let (f, p) = ui_fixture();
    let frame = state_with_settings(settings());
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:hubs");
    control(&f, p, "open_add_hub");
    let latest = |op: &str| f.frames_for(p, op).next_back().unwrap();
    let paste = || {
        f.send(p,json!({"op":"test_settings_input","id":"settings_hub_url","value":"cito setup --hub remote --url https://hub.example.com"}));
        inspect(&f, p);
        let request = latest("paste_hub_invite");
        assert_eq!(request["parse_only"], true);
        request
    };
    let request = paste();
    f.send(p,json!({"op":"error","source_op":"paste_hub_invite","request_id":request["request_id"],"error":"Invalid invite draft"}));
    let s = inspect(&f, p);
    assert!(s.settings("settings_error_banner").is_null());
    assert_eq!(s.settings("add_hub_error")["text"], "Invalid invite draft");
    let stale = paste();
    control(&f, p, "cancel_add_hub");
    control(&f, p, "open_add_hub");
    f.send(p,json!({"op":"hub_invite","request_id":stale["request_id"],"config":{"name":"stale","url":"https://stale.example.com"}}));
    assert_eq!(inspect(&f, p).settings("settings_hub_url")["text"], "");
    f.send(p, json!({"op":"test_settings_key","key":"return"}));
    assert!(!inspect(&f, p).settings("add_hub_error").is_null());
    input(&f, p, "settings_hub_url", "https://hub.example.com");
    control(&f, p, "settings_hub_trust:trusted");
    let request = paste();
    assert_eq!(
        inspect(&f, p).settings("settings_hub_trust_track")["selected_id"],
        "settings_hub_trust:trusted"
    );
    f.send(p,json!({"op":"hub_invite","request_id":request["request_id"],"config":{"name":"remote","url":"https://hub.example.com","trust":"trusted"}}));
    let s = inspect(&f, p);
    assert!(s.settings("add_hub_error").is_null());
    assert_eq!(
        s.settings("settings_hub_trust_track")["selected_id"],
        "settings_hub_trust:untrusted"
    );
    assert_eq!(
        s.settings("settings_hub_url")["text"],
        "https://hub.example.com"
    );
    f.send(p,json!({"op":"hub_invite","request_id":"","config":{"name":"stale","url":"https://stale.example.com"}}));
    assert_eq!(
        inspect(&f, p).settings("settings_hub_url")["text"],
        "https://hub.example.com"
    );
    control(&f, p, "settings_tab:apps");
    control(&f, p, "open_uninstall_confirm");
    assert!(inspect(&f, p).settings("confirmation_sheet").is_object());
    let before = f.frames_for(p, "setup_save_hub").count();
    f.send(p, json!({"op":"test_settings_key","key":"return"}));
    inspect(&f, p);
    assert_eq!(f.frames_for(p, "setup_save_hub").count(), before);
    control(&f, p, "confirmation_cancel");
    control(&f, p, "settings_tab:hubs");
    f.send(p, json!({"op":"test_focus_field","id":"settings_hub_url"}));
    f.send(p, json!({"op":"test_settings_key","key":"return"}));
    inspect(&f, p);
    // A legacy preview lacks the reviewed admission and cannot authorize an Add.
    assert_eq!(f.frames_for(p, "setup_save_hub").count(), before);
    assert!(inspect(&f, p).settings("add_hub_error")["text"]
        .as_str()
        .unwrap()
        .contains("cannot confirm"));
}

#[test]
fn hub_trust_follows_the_committed_endpoint_not_intermediate_url_edits() {
    let url = "https://hub.example.com/team";
    let f = Fixture::new(json!({"hubs": {
        "local": {"url":"local://"},
        "work": {"url":url,"enabled":false,"authMode":"none","trust":"trusted"}
    }}));
    f.recording_daemon();
    let p = start(&f);
    let snapshot = f.snapshot();
    let mut cfg = snapshot["settings"].clone();
    send_ui_fixture(&f, p, snapshot);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:hubs");
    let rows = inspect(&f, p);
    assert!(rows.settings("settings_hub_status:work")["text"]
        .as_str()
        .unwrap()
        .contains("Trusted (Unfenced)"));
    cfg["hubs"][1].as_object_mut().unwrap().remove("trust");
    f.send(p, json!({"op":"settings","settings":cfg}));
    assert!(inspect(&f, p).settings("settings_hub_status:work")["text"]
        .as_str()
        .unwrap()
        .ends_with("· No Auth · Disabled"));
    cfg["hubs"][1]["trust"] = json!("trusted");
    f.send(p, json!({"op":"settings","settings":cfg}));
    let track = "settings_hub_trust_track";
    let endpoint = "settings_hub_url";
    let focus_url = || f.send(p, json!({"op":"test_focus_field","id":endpoint}));
    let blur = || f.send(p, json!({"op":"test_end_editing"}));
    let selected = |trust: &str| {
        assert_eq!(
            inspect(&f, p).settings(track)["selected_id"],
            format!("settings_hub_trust:{trust}")
        );
    };

    let preview = |draft: &str| {
        input(&f, p, endpoint, draft);
        let action = latest(&f, p, "paste_hub_invite");
        assert_eq!(action["parse_only"], true);
        assert_eq!(action["invite"], draft);
        let reply = hub_form_reply(&f, action, 200);
        assert_eq!(reply["op"], "hub_invite");
        reply
    };
    control(&f, p, "hub_options:work");
    control(&f, p, "edit_hub:work");
    selected("trusted");
    let form = inspect(&f, p);
    assert_eq!(form.settings("settings_hub_auth:none")["text"], "No Auth");
    assert!(form.settings("settings_hub_auth:auto").is_null());
    control(&f, p, "settings_hub_trust:untrusted");
    focus_url();
    f.send(p, preview("https://hub.example.com/te"));
    let equivalent = "https://hub.example.com/team/sub/%2e%2e/";
    f.send(p, preview(equivalent));
    blur();
    selected("untrusted");
    control(&f, p, "submit_add_hub");
    let save = latest(&f, p, "setup_save_hub");
    assert_eq!(save["url"], equivalent);
    assert_eq!(save["expected_url"], cfg["hubs"][1]["url"]);
    assert_eq!(save["trust"], "untrusted");
    assert_eq!(save["trust_url"], url);
    control(&f, p, "cancel_add_hub");
    send_ui_fixture(
        &f,
        p,
        json!({"op":"error","source_op":"setup_save_hub",
        "request_id":save["request_id"],"error":"Fixture did not commit this save"}),
    );
    assert_eq!(inspect(&f, p)["pending_controls"], json!([]));

    control(&f, p, "edit_hub:work");
    let draft = "https://hub.example.com/team/";
    let pending = preview(draft);
    blur();
    control(&f, p, "settings_hub_trust:trusted");
    selected("trusted");
    f.send(p, pending);
    let invalid = preview("https://hub.example.com/team?query=1");
    assert_eq!(invalid["config"]["endpoint"], "");
    f.send(p, invalid);
    selected("trusted");
    f.send(p, preview("https://hub.example.com/team//"));
    selected("trusted");
    f.send(p, preview("https://hub.example.com/team-other"));
    selected("untrusted");
    f.send(p, preview(url));
    selected("trusted");
    control(&f, p, "submit_add_hub");
    let submitted = latest(&f, p, "setup_save_hub");
    assert_eq!(submitted["url"], url);
    assert!(submitted.get("trust").is_none(), "{submitted}");
    control(&f, p, "cancel_add_hub");

    control(&f, p, "open_add_hub");
    for alias in ["local", "local://"] {
        let receipt = preview(alias);
        assert_eq!(receipt["config"]["endpoint"], "local://");
        f.send(p, receipt);
        assert_eq!(inspect(&f, p).settings(endpoint)["text"], alias);
    }
}

#[test]
fn explicit_hub_name_preserves_underscore_and_rejects_case_folded_collision() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["hubs"][1]["name"] = json!("Work-Internal");
    open_settings(&f, p, &cfg, "hubs");
    control(&f, p, "open_add_hub");
    let url = "https://internal.example.org";
    input(&f, p, "settings_hub_url", url);
    input(&f, p, "settings_hub_name", "Work_Internal");
    control(&f, p, "submit_add_hub");
    assert_eq!(inspect(&f, p).settings("submit_add_hub")["text"], "Adding…");
    let request = latest(&f, p, "setup_save_hub");
    assert_eq!(request["name"], "Work_Internal");
    assert_eq!(request["name_explicit"], true);
    assert_eq!(request["url"], url);

    let mut added = cfg["hubs"][1].clone();
    added["name"] = request["name"].clone();
    added["url"] = request["url"].clone();
    cfg["hubs"].as_array_mut().unwrap().push(added);
    f.send(p, json!({"op":"settings","source_op":"setup_save_hub","request_id":request["request_id"],"hub":request["name"],"ok":true,"settings":cfg}));
    let settled = inspect(&f, p);
    assert!(settled.settings("add_hub_form").is_null());
    for name in ["Work-Internal", "Work_Internal"] {
        assert_eq!(
            settled.settings(&format!("settings_hub_name:{name}"))["text"],
            name
        );
    }

    control(&f, p, "open_add_hub");
    input(&f, p, "settings_hub_url", "https://other.example.org");
    input(&f, p, "settings_hub_name", "work_internal");
    control(&f, p, "submit_add_hub");
    let collision = inspect(&f, p);
    assert_eq!(
        collision.settings("settings_hub_name")["text"],
        "work_internal"
    );
    assert_eq!(
        collision.settings("add_hub_error")["text"],
        "Hub name already exists. Choose a different name."
    );
    assert_eq!(f.frames_for(p, "setup_save_hub").count(), 1);
}

#[test]
fn automatic_hub_name_treats_idna_full_stops_like_ascii_dots() {
    let f = Fixture::new(json!({}));
    f.recording_daemon();
    let p = start(&f);
    send_ui_fixture(&f, p, f.snapshot());
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:hubs");
    for url in [
        "http://10.1。。:4291",
        "http://10.1．｡:4291",
        "http://10.1%E3%80%82.:4291",
        "http://10.1..:4291",
    ] {
        control(&f, p, "open_add_hub");
        input(&f, p, "settings_hub_url", url);
        let preview = latest(&f, p, "paste_hub_invite");
        let preview_id = preview["request_id"].clone();
        assert_eq!(f.action_ok(preview)["ok"], true);
        wait(|| {
            ui_frames(&f)
                .iter()
                .any(|frame| frame["op"] == "hub_invite" && frame["request_id"] == preview_id)
        });
        let invite_frame = ui_frames(&f)
            .into_iter()
            .find(|frame| frame["op"] == "hub_invite" && frame["request_id"] == preview_id)
            .unwrap();
        send_ui_fixture(&f, p, invite_frame);
        assert_eq!(
            inspect(&f, p).settings("settings_hub_name")["placeholder"],
            "Default: 10",
            "{url}"
        );
        let before = f.frames_for(p, "setup_save_hub").count();
        control(&f, p, "submit_add_hub");
        let submitted = inspect(&f, p);
        assert!(
            f.frames_for(p, "setup_save_hub").count() > before,
            "{url}: submit={}, inline error={}, form={}",
            submitted.settings("submit_add_hub"),
            submitted.settings("add_hub_error")["text"],
            submitted["hub_form"]
        );
        let action = latest(&f, p, "setup_save_hub");
        assert_eq!(action["name"], "10", "{url}");
        assert_eq!(action["url"], url);
        assert!(action.get("name_explicit").is_none());
        control(&f, p, "cancel_add_hub");
        // Cancelling the form does not cancel the submitted write. Settle the
        // attempt before testing another spelling of the same automatic name.
        send_ui_fixture(
            &f,
            p,
            json!({"op":"error","source_op":"setup_save_hub",
            "request_id":action["request_id"],"error":"Fixture did not commit this save"}),
        );
        assert_eq!(inspect(&f, p)["pending_controls"], json!([]));
    }
}

#[test]
fn new_automatic_hub_name_stays_in_create_mode_after_previous_draft_commits() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    let frame = state_with_settings(cfg.clone());
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:hubs");
    control(&f, p, "open_add_hub");
    let enter_url = |url| {
        f.send(
            p,
            json!({"op":"test_settings_input","id":"settings_hub_url","value":url}),
        )
    };
    let latest_save = || f.frames_for(p, "setup_save_hub").next_back().unwrap();
    enter_url("https://relay.example.com");
    let preview = latest(&f, p, "paste_hub_invite");
    f.send(p, json!({"op":"hub_invite","request_id":preview["request_id"],"config":{"url":"https://relay.example.com","resolved_name":"relay"}}));
    control(&f, p, "submit_add_hub");
    inspect(&f, p);
    let submitted = latest_save();
    assert_eq!(submitted["name"], "relay");

    enter_url("https://relay.example.org");
    let preview = latest(&f, p, "paste_hub_invite");
    f.send(p, json!({"op":"hub_invite","request_id":preview["request_id"],"config":{"url":"https://relay.example.org","resolved_name":"relay-2"}}));
    control(&f, p, "settings_tab:apps");
    control(&f, p, "settings_tab:hubs");
    assert_eq!(
        inspect(&f, p).settings("settings_hub_url")["text"],
        "https://relay.example.org"
    );
    cfg["hubs"].as_array_mut().unwrap().push(json!({"name":"relay","url":"https://relay.example.com","auth_mode":"none","enabled":true,"is_default":false,"status":"connected"}));
    f.send(p, json!({"op":"settings","settings":cfg,"ok":true,"source_op":"setup_save_hub","request_id":submitted["request_id"]}));
    let draft = inspect(&f, p);
    assert_eq!(draft.settings("submit_add_hub")["text"], "Join Hub");
    control(&f, p, "submit_add_hub");
    inspect(&f, p);
    let next = latest_save();
    assert_ne!(next["request_id"], submitted["request_id"]);
    assert_eq!(next["name"], "relay-2");
    assert_eq!(next["url"], "https://relay.example.org");
    assert!(next["edit"].is_null());
}

#[test]
fn receipt_without_inventory_keeps_an_automatic_name_under_daemon_ownership() {
    let f = Fixture::new(json!({}));
    f.recording_daemon();
    let p = start(&f);
    open_settings(&f, p, &settings(), "hubs");
    control(&f, p, "open_add_hub");
    control(&f, p, "settings_hub_auth:none");
    let submit = || {
        control(&f, p, "submit_add_hub");
        latest(&f, p, "setup_save_hub")
    };
    input(&f, p, "settings_hub_url", "http://127.1:1");
    assert_eq!(
        inspect(&f, p).settings("settings_hub_name")["placeholder"],
        "From Hub URL"
    );
    let preview = || hub_form_reply(&f, latest(&f, p, "paste_hub_invite"), 200);
    control(&f, p, "submit_add_hub");
    assert_eq!(inspect_mounted(&f, p)["pending_hub_save"], "");
    assert_eq!(f.frames_for(p, "setup_save_hub").count(), 0);
    f.send(p, preview());
    assert_eq!(
        inspect_mounted(&f, p).settings("hub_default_name")["text"],
        "Default: remote"
    );
    let first = submit();
    assert_eq!(first["name"], "remote");
    assert_eq!(first["expected_name"], first["name"]);
    assert!(first.get("name_explicit").is_none());
    assert_eq!(f.action(first.clone()).0, 200);
    input(&f, p, "settings_hub_url", "http://127.0.0.1:2");
    f.send(p, json!({"op":"settings","source_op":"setup_save_hub","request_id":first["request_id"],"ok":true,"committed":true}));
    let form = inspect(&f, p);
    assert_eq!(form.settings("settings_hub_name")["text"], "");
    control(&f, p, "submit_add_hub");
    assert_eq!(inspect_mounted(&f, p)["pending_hub_save"], "");
    assert_eq!(f.frames_for(p, "setup_save_hub").count(), 1);
    f.send(p, preview());
    assert_eq!(
        inspect_mounted(&f, p).settings("hub_default_name")["text"],
        "Default: remote-2"
    );
    let second = submit();
    assert!(second.get("edit").is_none());
    assert_eq!(second["name"], "remote-2");
    assert_eq!(second["expected_name"], second["name"]);
    assert!(second.get("name_explicit").is_none());
    assert_eq!(f.action(second.clone()).0, 200);
    let saved: Value = read_json(&f.config);
    assert_eq!(saved["hubs"]["remote"]["url"], first["url"]);
    assert_eq!(saved["hubs"]["remote-2"]["url"], second["url"]);
}

#[test]
fn hub_save_preserves_newer_drafts_and_rejects_a_late_error_on_retry() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    open_settings(&f, p, &cfg, "hubs");
    control(&f, p, "open_add_hub");
    control(&f, p, "settings_hub_auth:token");
    input(&f, p, "settings_hub_url", "https://studio.example.com");
    let preview = latest(&f, p, "paste_hub_invite");
    f.send(p, json!({"op":"hub_invite","request_id":preview["request_id"],"config":{"url":"https://studio.example.com","resolved_name":"advertised_team"}}));
    input(&f, p, "settings_hub_token", "submitted-token");
    let submit = || {
        control(&f, p, "submit_add_hub");
        latest(&f, p, "setup_save_hub")
    };
    let first = submit();
    assert_eq!(first["name"], "advertised_team");
    assert_eq!(first["expected_name"], first["name"]);
    assert!(first.get("name_explicit").is_none());
    input(&f, p, "settings_hub_token", "new-token");
    cfg["hubs"].as_array_mut().unwrap().push(json!({"name":"studio","url":first["url"],"user":"bob","auth_mode":"token","enabled":true,"is_default":false,"status":"disconnected","error":"Other profile failed"}));
    cfg["hubs"].as_array_mut().unwrap().push(json!({"name":"advertised_team","url":format!("{}/", first["url"].as_str().unwrap()),"auth_mode":"token","enabled":true,"is_default":false,"status":"connected"}));
    f.send(
        p,
        json!({"op":"settings","source_op":"setup_save_hub","ok":true,"settings":cfg}),
    );
    assert_eq!(inspect(&f, p)["pending_hub_save"], first["request_id"]);
    let ack = |id: &Value| {
        f.send(p,json!({"op":"settings","source_op":"setup_save_hub","ok":true,"request_id":id,"hub":"advertised_team","settings":cfg}))
    };
    ack(&first["request_id"]);
    let second = submit();
    assert_eq!(second["edit"], true);
    assert_eq!(second["original_name"], "advertised_team");
    assert_eq!(second["name"], "advertised_team");
    assert!(second.get("reset_name").is_none());
    assert_eq!(second["token"], "new-token");
    assert_ne!(second["request_id"], first["request_id"]);
    f.send(p,json!({"op":"error","source_op":"setup_save_hub","request_id":first["request_id"],"error":"Late error"}));
    let pending = inspect(&f, p);
    assert_eq!(pending["pending_hub_save"], second["request_id"]);
    assert!(pending.settings("add_hub_error").is_null());
    ack(&second["request_id"]);
    assert!(inspect(&f, p).settings("add_hub_form").is_null());
}

#[test]
fn first_signal_guide_waits_for_setup_and_uses_only_the_builtin_hub() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["apps"] = json!([
        {"id":"fixture","display_name":"Fixture","tier":"stable","configured":false,
         "status":"not_configured","detail":"Click Set Up to connect","paths":[]}
    ]);
    cfg["hubs"][0]["is_default"] = json!(false);
    cfg["hubs"][1]["is_default"] = json!(true);
    let projection = |cfg: &Value, listeners: Value| {
        let mut frame = state_with_settings(cfg.clone());
        frame["hubs"] = cfg["hubs"].clone();
        frame["listeners"] = listeners;
        frame["harnesses"][0]["reload_command"] = json!("/reload");
        frame
    };
    send_ui_fixture(&f, p, projection(&cfg, json!([])));
    control(&f, p, "open_settings");
    let setup = inspect(&f, p);
    assert_eq!(
        setup.settings("first_signal_step")["text"],
        "First Signal · Set Up an App"
    );
    assert!(setup.settings("first_signal_continue").is_null());
    control(&f, p, "setup_app:fixture");
    let request = latest(&f, p, "setup_apply");
    f.send(p, json!({"op":"error","source_op":"setup_apply","request_id":request["request_id"],"error":"Setup did not complete"}));
    assert_eq!(
        inspect(&f, p).settings("first_signal_step")["text"],
        setup.settings("first_signal_step")["text"]
    );
    control(&f, p, "setup_app:fixture");
    let retry = latest(&f, p, "setup_apply");
    assert_ne!(retry["request_id"], request["request_id"]);
    cfg["apps"][0]["configured"] = json!(true);
    cfg["apps"][0]["status"] = json!("ready");
    let mut configured = projection(&cfg, json!([]));
    configured["source_op"] = json!("setup_apply");
    configured["request_id"] = retry["request_id"].clone();
    configured["committed"] = json!(true);
    send_ui_fixture(&f, p, configured);
    let listen = inspect(&f, p);
    assert_eq!(
        listen.settings("first_signal_step")["text"],
        "First Signal · Listen Locally"
    );
    assert!(nodes(&listen["settings_items"]).iter().any(|n| {
        n["text"]
            .as_str()
            .is_some_and(|text| text.contains("Run /reload in Fixture"))
    }));
    control(&f, p, "first_signal_continue");
    assert_eq!(latest(&f, p, "open_directory")["hub"], "personal");
    assert_eq!(latest(&f, p, "open_directory")["harness"], "fixture");
    send_ui_fixture(&f, p, projection(&cfg, json!([listener()])));
    assert_eq!(
        inspect(&f, p).settings("first_signal_step")["text"],
        "First Signal · Try the Local Inbox"
    );
    control(&f, p, "copy_first_signal_test");
    assert_eq!(
        inspect(&f, p)["clipboard"],
        "cito send --hub personal --to @self --message 'Hello from Cito'"
    );
    control(&f, p, "first_signal_continue");
    let inbox = latest(&f, p, "open_directory");
    assert_eq!(inbox["mode"], "activity");
    assert_eq!(inbox["hub"], "personal");
    assert_eq!(f.frames_for(p, "send_signal").count(), 0);
    assert_eq!(f.frames_for(p, "hub_action").count(), 0);
    control(&f, p, "dismiss_first_signal");
    assert!(inspect(&f, p).settings("first_signal_step").is_null());
}

#[test]
fn settings_navigation_after_setup_keeps_channel_selection_current() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    for app in cfg["apps"].as_array_mut().unwrap() {
        app["configured"] = json!(false);
    }
    let frame = state_with_settings(cfg);
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    let apps = inspect(&f, p);
    assert!(!nodes(&apps["settings_items"])
        .iter()
        .any(|n| n["text"] == "Click Set Up below, then + Listen in the Cito menu bar."));
    for tab in ["apps", "channels", "hubs"] {
        control(&f, p, &format!("settings_tab:{tab}"));
        let s = inspect(&f, p);
        for id in [
            "toggle_onboarding_guide",
            "onboarding_banner",
            "apps_next_step_callout",
        ] {
            assert!(s.settings(id).is_null());
        }
    }
    control(&f, p, "settings_tab:channels");
    pick(&f, p, "channel_hub_picker", "work");
    let mut disabled = settings();
    disabled["hubs"][1]["enabled"] = json!(false);
    disabled["settings_hub"] = json!("personal");
    f.send(p, json!({"op":"settings","settings":disabled}));
    let channels = inspect(&f, p);
    assert!(channels
        .settings("channel_hub_picker")
        .option("work")
        .is_null());
    assert!(!channels.settings("stratum_user:channel").is_null());
    wait(|| {
        f.frames(p)
            .iter()
            .any(|v| v["op"] == "open_settings" && v["hub"] == "personal")
    });
}

#[test]
fn lifecycle_onboarding_hub_edit_share_controls_disconnect_and_empty_actions() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["apps"][1]["status"] = json!("repair_needed");
    cfg["hubs"][1]["auth_mode"] = json!("oidc");
    cfg["hubs"][1]["issuer"] = json!("https://id.example.com");
    cfg["hubs"][1]["client_id"] = json!("client");
    cfg["host_hub"]["error"] = json!("Port already in use");
    cfg["host_hub"]["auth_mode"] = json!("none");
    let mut frame = state();
    frame["listeners"] = json!([]);
    frame["available"] = json!([]);
    frame["settings"] = cfg.clone();
    frame["hubs"][1]["status"] = json!("disconnected");
    send_ui_fixture(&f, p, frame);
    control(&f, p, "empty_open_setup");
    let s = inspect(&f, p);
    assert_eq!(s["settings_open"], true);
    assert_eq!(s.settings("setup_app:codex")["text"], "Repair");
    control(&f, p, "settings_tab:channels");
    assert_eq!(inspect(&f, p)["settings_tab"], "channels");
    control(&f, p, "settings_tab:hubs");
    assert_eq!(
        inspect(&f, p).settings("host_hub_error")["text"],
        "Port already in use"
    );
    control(&f, p, "host_hub_options");
    f.send(
        p,
        json!({"op":"test_settings_input","id":"host_hub_port","value":"5300"}),
    );
    control(&f, p, "apply_host_hub_port");
    control(&f, p, "host_hub_auth:token");
    let access = latest(&f, p, "set_host_hub");
    assert_eq!(access["auth_mode"], "token");
    assert!(access.get("port").is_none());
    control(&f, p, "hub_options:work");
    control(&f, p, "edit_hub:work");
    let collapsed = inspect(&f, p);
    let management_height = collapsed.settings("hub_management_section")["height"]
        .as_u64()
        .unwrap();
    assert_eq!(
        collapsed.settings("add_hub_form")["height"],
        284 + management_height
    );
    assert_eq!(
        collapsed.settings("hub_oidc_discovery_summary")["text"],
        "OIDC: id.example.com · Auto-discovered"
    );
    control(&f, p, "manual_hub_oidc");
    let s = inspect(&f, p);
    assert_eq!(
        s.settings("add_hub_form")["height"],
        330 + management_height
    );
    assert_eq!(
        s.settings("settings_hub_issuer")["text"],
        "https://id.example.com"
    );
    assert_eq!(s.settings("submit_add_hub")["text"], "Save Hub");
    control(&f, p, "submit_add_hub");
    wait(|| {
        f.frames(p).iter().any(|v| {
            v["op"] == "setup_save_hub"
                && v["edit"] == true
                && v.get("set_default").is_none()
                && v["original_name"] == "work"
                && v["expected_url"] == cfg["hubs"][1]["url"]
                && v.get("url").is_none()
        })
    });
    control(&f, p, "cancel_add_hub");
    for (requested, url, expected) in [
        ("Office Mac", "https://office.example.com", "Office-Mac"),
        ("Work", "http://127.0.0.1:4291", "Work"),
        ("", "https://work.example.com", "work-2"),
        ("", "https://personal.example.com", "personal-2"),
        ("", "http://192.0.2.10:4291", "remote"),
        ("", "http://192.168.1.10:4291", "lan"),
        ("", "http://10.1.2.3:4291", "lan-2"),
        ("", "http://172.31.0.1:4291", "lan-3"),
        ("", "http://10.1..:4291", "10"),
        ("", "http://10.1.2.3..:4291", "10-2"),
        ("", "http://127.1", "remote-2"),
        ("", "http://010.1.2.3", "remote-3"),
        ("", "http://0x", "remote-4"),
        ("", "http://10.16777216", "remote-5"),
        ("", "http://10.1", "lan-4"),
        ("", "http://10.1.", "lan-5"),
        ("", "http://0XAC.04000000.:4291", "lan-6"),
        ("", "http://100.100.0.1:4291", "tailscale"),
        ("", "http://0x64400000", "tailscale-2"),
        ("", "  https://studio.example.com/  ", "studio"),
        ("", "https://cito.internal.acme.example", "acme"),
        ("   ", "https://auth.login.acme.example", "acme-2"),
        ("", "https://cito.example", "cito"),
        ("", "https://sso.studio.local", "sso"),
        ("", "https://www.studio.ts.net", "www"),
        ("", "https://id.sso.example", "sso-2"),
        ("", "https://login.node.ts.net./", "login"),
    ] {
        control(&f, p, "open_add_hub");
        f.send(
            p,
            json!({"op":"test_settings_input","id":"settings_hub_name","value":requested}),
        );
        f.send(
            p,
            json!({"op":"test_settings_input","id":"settings_hub_url","value":url}),
        );
        let explicit = !requested.trim().is_empty();
        if !explicit {
            let preview = latest(&f, p, "paste_hub_invite");
            assert_eq!(preview["parse_only"], true);
            f.send(
                p,
                json!({"op":"hub_invite","request_id":preview["request_id"],"config":{"url":url.trim(),"resolved_name":expected}}),
            );
            assert_eq!(
                inspect(&f, p).settings("settings_hub_name")["placeholder"],
                format!("Default: {expected}")
            );
        }
        let before = f.frames_for(p, "setup_save_hub").count();
        control(&f, p, "submit_add_hub");
        wait(|| f.frames_for(p, "setup_save_hub").count() > before);
        let action = f.frames_for(p, "setup_save_hub").next_back().unwrap();
        assert_eq!(action["name"], expected);
        assert_eq!(
            action.get("name_explicit"),
            explicit.then_some(&Value::Bool(true))
        );
        assert_eq!(action["url"], url.trim());
        assert!(action.get("expected_url").is_none());
        let saved = json!({"name":expected,"url":url.trim().trim_end_matches('/'),"auth_mode":action.get("auth_mode").cloned().unwrap_or(json!("none")),"enabled":true,"is_default":false,"status":"connected","user":"alice","error":null});
        let hubs = cfg["hubs"].as_array_mut().unwrap();
        if let Some(hub) = hubs.iter_mut().find(|hub| hub["name"] == expected) {
            *hub = saved;
        } else {
            hubs.push(saved);
        }
        f.send(p,json!({"op":"settings","ok":true,"source_op":"setup_save_hub","request_id":action["request_id"],"settings":cfg}));
        assert!(inspect(&f, p).settings("add_hub_form").is_null());
    }
    control(&f, p, "open_add_hub");
    f.send(
        p,
        json!({"op":"test_settings_input","id":"settings_hub_name","value":"!!!"}),
    );
    f.send(p,json!({"op":"test_settings_input","id":"settings_hub_url","value":"https://hub.example.com"}));
    inspect(&f, p);
    let before = f.frames(p).len();
    control(&f, p, "submit_add_hub");
    let rejected = inspect(&f, p);
    assert_eq!(f.frames(p).len(), before);
    assert_eq!(
        rejected.settings("add_hub_error")["text"],
        "Hub name must contain a letter or number."
    );
    control(&f, p, "cancel_add_hub");
    control(&f, p, "settings_tab:apps");
    control(&f, p, "open_uninstall_confirm");
    let modal = inspect(&f, p);
    assert_eq!(modal.settings("confirmation_accept")["native_button"], true);
    assert_eq!(
        modal.settings("confirmation_accept")["text"],
        "Disconnect Apps"
    );
    control(&f, p, "confirmation_accept");
    let disconnect = latest(&f, p, "setup_disconnect_all");
    assert_eq!(disconnect["purge_data"], false);
    assert_eq!(
        inspect(&f, p).settings("open_uninstall_confirm")["enabled"],
        false
    );
    control(&f, p, "open_uninstall_confirm");
    assert!(inspect(&f, p).settings("confirmation_sheet").is_null());
    assert_eq!(f.frames_for(p, "setup_disconnect_all").count(), 1);
    send_ui_fixture(
        &f,
        p,
        json!({"op":"state","source_op":"setup_disconnect_all","ok":true,"committed":true,"request_id":disconnect["request_id"]}),
    );
    assert_eq!(
        inspect(&f, p).settings("open_uninstall_confirm")["enabled"],
        true
    );
    control(&f, p, "open_uninstall_confirm");
    control(&f, p, "uninstall_purge_data");
    assert_eq!(
        inspect(&f, p).settings("confirmation_accept")["text"],
        "Disconnect & Delete Data"
    );
    control(&f, p, "confirmation_accept");
    wait(|| {
        f.frames(p)
            .iter()
            .any(|v| v["op"] == "setup_disconnect_all" && v["purge_data"] == true)
    });
    assert!(f.frames_for(p, "setup_uninstall_all").next().is_none());
    assert_eq!(inspect(&f, p)["settings_open"], true);
    control(&f, p, "close_settings");
    f.send(p, json!({"op":"test_menu_open"}));
    pick(&f, p, "menu_hub_picker", "personal");
    control(&f, p, "menu_hub_options");
    control(&f, p, "login:personal");
    assert!(inspect_mounted(&f, p).menu("reconnect:work").is_null());
    control(&f, p, "other_hub_attention:work");
    control(&f, p, "reconnect:work");
    wait(|| f.frames(p).iter().any(|v| v["action"] == "switch_account"));
    wait(|| {
        f.frames(p)
            .iter()
            .any(|v| v["action"] == "reconnect" && v["hub"] == "work")
    });
    control(&f, p, "empty_open_channels");
    assert_eq!(inspect(&f, p)["settings_tab"], "channels");
    control(&f, p, "close_settings");
    f.send(p, json!({"op":"test_menu_open"}));
    control(&f, p, "open_directory");
    control(&f, p, "dir_mode:directory");
    let loading = inspect(&f, p);
    assert_eq!(
        loading.directory("directory_loading")["text"],
        "Loading Directory…"
    );
    assert!(loading.directory("directory_reset_filters").is_null());
    assert!(loading.directory("dir_empty_hub_settings").is_null());
    pick(&f, p, "directory_hub_picker", "work");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","hub":"work","peers":[],"matched_count":0,"online_count":0}),
    );
    let s = inspect(&f, p);
    assert_eq!(s.directory("directory_empty_state")["hidden"], false);
    assert_eq!(
        s.directory("directory_empty_heading")["text"],
        "Hub unavailable"
    );
    assert_eq!(
        s.directory("dir_empty_hub_settings")["text"],
        "Hub Settings…"
    );
    control(&f, p, "dir_empty_hub_settings");
    assert_eq!(inspect(&f, p)["settings_tab"], "hubs");
    control(&f, p, "close_settings");
    send_ui_fixture(&f, p, state());
    f.send(p, json!({"op":"test_menu_open"}));
    control(&f, p, "open_directory");
    pick(&f, p, "directory_hub_picker", "");
    f.send(p, json!({"op":"test_directory_query","query":"missing"}));
    assert!(inspect(&f, p)
        .directory("directory_reset_filters")
        .is_null());
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"matched_count":0,"online_count":0}),
    );
    assert!(!inspect(&f, p)
        .directory("directory_reset_filters")
        .is_null());
    control(&f, p, "directory_reset_filters");
    wait(|| {
        f.frames(p)
            .iter()
            .any(|v| v["op"] == "query_directory" && v["query"] == "")
    });
    control(&f, p, "dir_mode:activity");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":[],"activity_filter":"me","activity_has_any":false,"activity_total":0,"activity_unread_count":0}),
    );
    assert!(!inspect(&f, p)
        .directory("act_empty_open_channels")
        .is_null());
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[peer("one")],"activity":[{"hub":"personal","signal_id":"read","listener_id":"me","from_user":"bob","from_host_name":"laptop","from_title":"Sender","target_harness":"human","target_title":"Me","target_scoped_id":"personal:me","message":"Done","created_at":"2030-01-01T00:00:00Z","unread":false,"for_me":true}]}),
    );
    control(&f, p, "act_filter:unread");
    assert!(inspect(&f, p).directory("act_empty_show_all").is_null());
    // An unread-only total counts only unread rows and can be zero despite read history.
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[peer("one")],"activity":[],"activity_total":0,"activity_unread_count":0,"activity_has_any":true,"activity_filter":"unread"}),
    );
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[peer("one")],"activity_filter":"unread"}),
    );
    assert!(!inspect(&f, p).directory("act_empty_show_all").is_null());
    control(&f, p, "act_empty_show_all");
    assert_eq!(inspect(&f, p)["activity_filter"], "all");
    wait(|| {
        f.frames(p).iter().rev().any(|v| {
            v["op"] == "query_directory" && v["mode"] == "activity" && v["filter"] == "all"
        })
    });
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[peer("one")],"activity":[{"hub":"personal","signal_id":"read","listener_id":"me","from_user":"bob","from_host_name":"laptop","from_title":"Sender","target_harness":"human","target_title":"Me","target_scoped_id":"personal:me","message":"Done","created_at":"2030-01-01T00:00:00Z","unread":false,"for_me":true}],"activity_filter":"all"}),
    );
    let summary = inspect(&f, p);
    assert!(nodes(&summary["directory_items"])
        .iter()
        .any(|n| n["text"] == "1 message · 0 unread"));
    assert_eq!(
        inspect(&f, p).directory("directory_empty_state")["hidden"],
        true
    );
    control(&f, p, "dir_mode:directory");
    assert_eq!(
        inspect(&f, p).directory("directory_empty_state")["hidden"],
        false,
        "Activity results must not populate the Directory cache"
    );
    send_fixture(&f, p, json!({"op":"directory","peers":[peer("one")]}));
    assert_eq!(
        inspect(&f, p).directory("directory_empty_state")["hidden"],
        true
    );
}
#[test]
fn shrinking_settings_keeps_the_hub_inventory_top_anchored() {
    for style in ["overlay", "legacy"] {
        let (f, p) = ui_fixture();
        let mut cfg = settings();
        cfg["host_name"] = json!({"effective":"studio","configured":"studio","os_default":"Mac.local","environment":null});
        cfg["host_hub"]["enabled"] = json!(true);
        cfg["host_hub"]["running"] = json!(true);
        open_settings(&f, p, &cfg, "hubs");
        f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
        assert_eq!(
            inspect(&f, p).settings("settings_hubs_tab")["content_height"],
            368
        );
        f.send(
            p,
            json!({"op":"test_resize_panel","surface":"settings","width":480,"height":360}),
        );
        let snapshot = inspect(&f, p);
        let scroll = snapshot.settings("settings_hubs_tab");
        let n = |key: &str| scroll[key].as_f64().unwrap();
        assert_eq!(scroll["content_height"], 268);
        assert_eq!(scroll["scroll_required"], true);
        assert!(
            (n("document_height") - n("content_height") - n("content_y")).abs() < 1.0,
            "{style}: lost the top anchor"
        );
        let rows = scroll["fully_visible_rows"].as_array().unwrap();
        for id in [
            "host_name_row",
            "connected_hubs_heading",
            "settings_hub:personal",
            "settings_hub:work",
        ] {
            assert!(rows.contains(&json!(id)), "{style}: {id} is clipped");
        }
    }
}

#[test]
fn remote_mcp_instructions_fit_and_disclose_independently_of_first_signal() {
    let shared_port = port();
    let f = Fixture::new(
        json!({"host_hub":{"enabled":true,"bind":"127.0.0.1","port":shared_port,"auth_mode":"none"}}),
    );
    f.provider("delivered_unconfirmed");
    fs::write(f.state.join("plugins/fixture/disconnected"), "").unwrap();
    let mut cycle = RelayLoop::new(&f);
    cycle.until(|s| s.menu("header").is_object());
    cycle.control("open_settings");
    cycle.until(|s| {
        s.settings("setup_app:fixture")["enabled"] == true
            && s.settings("copy_connector_mcp_url")["enabled"] == true
    });
    cycle.control("setup_app:fixture");
    let ready = cycle.until(|s| {
        s.settings("app_maintenance:fixture").is_object()
            && s.settings("first_signal_step")["text"] == "First Signal · Listen Locally"
    });
    let endpoint = format!("http://127.0.0.1:{shared_port}/mcp");
    assert_eq!(ready.settings("remote_mcp_endpoint")["text"], endpoint);
    let n = |view: &Value, name| view[name].as_f64().unwrap();
    let mut narrowest: f64 = f64::INFINITY;
    for (width, height) in [(520, 460), (480, 360), (680, 560)] {
        f.send(
            cycle.ui,
            json!({"op":"test_resize_panel","surface":"settings","width":width,"height":height}),
        );
        for (style, value) in [("overlay", 1), ("legacy", 0)] {
            f.send(
                cycle.ui,
                json!({"op":"test_tile_scroll_views","style":style}),
            );
            f.send(cycle.ui, json!({"op":"test_settings_scroll","offset":0}));
            let s = inspect(&f, cycle.ui);
            assert_eq!(s.settings("settings_panel")["width"], width);
            assert_eq!(s.settings("settings_panel")["height"], height);
            assert_eq!(s.settings("settings_apps_tab")["scroller_style"], value);
            let instructions = s.settings("remote_mcp_instructions");
            let disclosure = s.settings("remote_mcp_disclosure");
            assert_eq!(instructions["font_size"], 11);
            assert_eq!(instructions["maximum_lines"], 0);
            assert_eq!(instructions["wraps"], true);
            let instruction_width = n(&instructions, "width");
            narrowest = narrowest.min(instruction_width);
            if instruction_width <= 397.0 {
                assert!(n(&instructions, "height") >= 56.0, "{instructions}");
            }
            assert_eq!(instructions["hidden"], false);
            for id in [
                "configure_remote_mcp_hub",
                "open_remote_mcp_guide",
                "remote_mcp_disclosure",
            ] {
                let action = s.settings(id);
                assert!(
                    n(&instructions, "y") > n(&action, "y") + n(&action, "height"),
                    "{id}: {s}"
                );
                assert_eq!(action["can_become_key_view"], true, "{id}");
            }
            assert_eq!(disclosure["accessibility_label"], "Hide Instructions");
            if width == 480 && instruction_width <= 397.0 {
                super::oracle_e2e::capture_narrow_remote_mcp(&f, cycle.ui, &s, instruction_width);
            }
        }
    }
    // Legacy scrollbar width varies by AppKit version; exercise at least the
    // 397pt wrapping boundary even when the native scroller is wider.
    assert!(
        narrowest <= 397.0,
        "narrowest instruction width: {narrowest}"
    );
    cycle.control("remote_mcp_disclosure");
    let collapsed = inspect(&f, cycle.ui);
    assert_eq!(
        collapsed.settings("remote_mcp_instructions")["hidden"],
        true
    );
    assert_eq!(
        collapsed.settings("remote_mcp_disclosure")["accessibility_label"],
        "Show Instructions"
    );
    assert_eq!(
        collapsed.settings("first_signal_step")["text"],
        ready.settings("first_signal_step")["text"]
    );
    cycle.control("dismiss_first_signal");
    let dismissed = inspect(&f, cycle.ui);
    assert!(dismissed.settings("first_signal_step").is_null());
    assert_eq!(
        dismissed.settings("remote_mcp_instructions")["hidden"],
        true
    );
    cycle.control("remote_mcp_disclosure");
    cycle.control("copy_connector_mcp_url");
    let reopened = inspect(&f, cycle.ui);
    assert!(reopened.settings("first_signal_step").is_null());
    assert_eq!(
        reopened.settings("remote_mcp_instructions")["hidden"],
        false
    );
    assert_eq!(reopened["clipboard"], endpoint);
}

#[test]
fn settings_four_agent_apps_fit_above_remote_connectors() {
    let (f, p) = ui_fixture();
    let apps = [
        ("pi", "Pi", "stable", "pi CLI"),
        (
            "codex",
            "Codex",
            "stable",
            "codex CLI · Codex.app · ChatGPT.app",
        ),
        (
            "antigravity",
            "Antigravity",
            "stable",
            "agy CLI · Antigravity.app",
        ),
        (
            "claude",
            "Claude Code",
            "experimental",
            "claude CLI · Claude.app",
        ),
    ];
    let mut frame = state();
    frame["harnesses"] = json!(apps
        .iter()
        .enumerate()
        .map(|(order, (id, name, tier, surfaces))| {
            json!({"id":id,"display_name":name,"tier":tier,"surfaces":surfaces,
               "sf_symbol":"terminal","tint":"blue","order":order})
        })
        .collect::<Vec<_>>());
    send_ui_fixture(&f, p, frame);
    f.send(p, json!({"op":"test_tile_scroll_views","style":"legacy"}));
    f.send(p, json!({"op":"test_settings_key","key":"command-comma"}));

    let number = |view: &Value, key: &str| view[key].as_f64().unwrap();
    let top = |view: &Value| number(view, "y") + number(view, "height");
    let mid_y = |view: &Value| number(view, "y") + number(view, "height") / 2.0;
    for ready in [false, true] {
        if ready {
            // While inspection is pending, the checking cards use harness metadata.
            let mut payload = settings();
            payload["apps"] = json!(apps
                .iter()
                .map(|(id, name, tier, surfaces)| {
                    json!({"id":id,"display_name":name,"tier":tier,"surfaces":surfaces,
                       "configured":true,"status":"ready","detail":"Connected","paths":[]})
                })
                .collect::<Vec<_>>());
            f.send(p, json!({"op":"settings","settings":payload}));
        }
        for (style, style_value) in [("legacy", 0), ("overlay", 1)] {
            f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
            // The connector card adds scroll range below the local App cards.
            f.send(p, json!({"op":"test_settings_scroll","offset":1000}));
            for appearance in ["light", "dark"] {
                let snapshot = inspect_as(&f, p, Some(appearance));
                let panel = snapshot.settings("settings_panel");
                assert_eq!(panel["width"], 520);
                assert_eq!(panel["height"], 460);
                let scroll = snapshot.settings("settings_apps_tab");
                assert_eq!(scroll["hidden"], false);
                assert_eq!(scroll["scroller_style"], style_value);
                assert_eq!(scroll["content_height"], 368);
                let document_height = number(&scroll, "document_height");
                assert!(document_height > 368.0);
                assert_eq!(number(&scroll, "content_y"), document_height - 368.0);
                assert_eq!(scroll["scroll_required"], true);
                assert!(scroll["fully_visible_rows"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("global_shortcut_row")));
                let mut previous_y = None;
                for (id, name, tier, surfaces) in apps {
                    let card = snapshot.settings(&format!("settings_app:{id}"));
                    assert_eq!(card["hidden"], false);
                    assert!(scroll["fully_visible_rows"]
                        .as_array()
                        .unwrap()
                        .contains(&json!(format!("settings_app:{id}"))));
                    let y = number(&card, "y");
                    assert!(
                        y > number(&snapshot.settings("remote_mcp_connectors"), "y")
                            && top(&card) <= document_height
                    );
                    if let Some(previous_y) = previous_y {
                        assert_eq!(previous_y - top(&card), 4.0);
                    }
                    previous_y = Some(y);

                    let label = snapshot.settings(&format!("settings_app_surfaces:{id}"));
                    assert_eq!(label["font_size"], 11);
                    assert_eq!(label["hidden"], false);
                    assert_eq!(label["text"], surfaces);
                    assert_eq!(label["tooltip"], surfaces);
                    assert_eq!(label["truncates_tail"], true);
                    assert_eq!(label["maximum_lines"], 1);
                    assert_eq!(label["x"], 50);
                    assert_eq!(number(&label, "width"), number(&card, "width") - 62.0);
                    assert!(
                        number(&label, "label_measured_width") <= number(&label, "label_width")
                    );
                    let status = snapshot.settings(&format!("settings_app_status:{id}"));
                    assert!(snapshot
                        .settings(&format!("settings_app_status_dot:{id}"))
                        .is_null());
                    assert!(top(&status) <= number(&label, "y"));
                    assert!(status["text"].as_str().unwrap().starts_with(if ready {
                        "Connected"
                    } else {
                        "Checking…"
                    }));

                    let title = card["children"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|child| child["text"] == name)
                        .unwrap();
                    let setup = snapshot.settings(&format!("setup_app:{id}"));
                    let maintenance = snapshot.settings(&format!("app_maintenance:{id}"));
                    let action = if ready {
                        assert!(setup.is_null());
                        assert_eq!(
                            maintenance["menu_titles"],
                            json!(["Check & Repair", "Disconnect"])
                        );
                        &maintenance
                    } else {
                        assert_eq!(setup["text"], "Checking…");
                        assert!(maintenance.is_null());
                        &setup
                    };
                    assert!(snapshot.settings(&format!("remove_app:{id}")).is_null());
                    let mut header = vec![title, action];
                    let pill = snapshot.settings(&format!("settings_app_tier:{id}"));
                    if tier == "experimental" {
                        assert_eq!(pill["text"], "Experimental");
                        header.push(&pill);
                    } else {
                        assert!(pill.is_null());
                    }
                    let mut mids: Vec<_> = header.iter().map(|view| mid_y(view)).collect();
                    mids.sort_by(f64::total_cmp);
                    assert!(mids.last().unwrap() - mids[0] <= 1.5);
                    for view in header {
                        assert_eq!(view["hidden"], false);
                        assert!(top(&label) <= number(view, "y"));
                    }
                }
            }
        }
    }
}

#[test]
fn updates_primary_actions_fit_the_viewport_without_crossing_homebrew_ownership() {
    let (f, p) = ui_fixture();
    f.daemon(&[]);
    let base = f.snapshot()["update"].clone();
    open_settings(&f, p, &settings(), "apps");
    for (ownership, available, action) in [
        ("standalone_managed", "available", "install_update"),
        (
            "homebrew_managed",
            "homebrew_available",
            "copy_update_homebrew_command",
        ),
    ] {
        let mut frame = state_with_settings(settings());
        frame["update"] =
            super::capabilities::update_fixture(&base, ownership, available, Some("1.2.3"));
        send_ui_fixture(&f, p, frame);
        for (style, width, height) in [
            ("overlay", 520, 460),
            ("legacy", 480, 360),
            ("overlay", 680, 560),
        ] {
            f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
            f.send(p, json!({"op":"test_resize_panel","surface":"settings","width":width,"height":height}));
            control(&f, p, "open_updates");
            let s = inspect(&f, p);
            let primary = s.settings(action);
            let secondary = s.settings("check_for_updates");
            let scroll = s.settings("updates_details_scroll");
            assert_eq!(s.settings("updates_title")["font_size"], 17);
            assert_eq!(s.settings("update_status")["font_size"], 13);
            assert_eq!(scroll["scroller_style"], i32::from(style == "overlay"));
            assert_eq!(scroll["scroll_required"], false);
            assert!(primary["y"].as_f64().unwrap() > secondary["y"].as_f64().unwrap());
            assert_ne!(primary["background"], secondary["background"]);
            assert_eq!(primary["focused"], true);
            assert_eq!(primary["can_become_key_view"], true);
            if ownership == "homebrew_managed" {
                assert!(s.settings("install_update").is_null());
                assert!(s.settings("download_update_manually").is_null());
            }
            control(&f, p, "close_updates");
        }
    }
}

#[test]
fn settings_app_inspection_repair_and_reload_hint_follow_current_state() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["apps"] = json!([{
        "id":"fixture", "display_name":"External App", "tier":"stable", "configured":null,
        "status":"checking", "detail":"Checking setup…", "paths":[]
    }]);
    open_settings(&f, p, &cfg, "apps");
    let status = "settings_app_status:fixture";
    let setup = "setup_app:fixture";
    for appearance in ["light", "dark"] {
        let snapshot = inspect_as(&f, p, Some(appearance));
        assert_eq!(snapshot.settings(status)["text"], "Checking…");
        assert_eq!(snapshot.settings(setup)["text"], "Checking…");
        assert_eq!(snapshot.settings(setup)["enabled"], false);
    }
    control(&f, p, setup);
    inspect(&f, p);
    assert!(f.frames_for(p, "setup_apply").next().is_none());

    cfg["apps"][0]["configured"] = json!(false);
    cfg["apps"][0]["status"] = json!("repair_needed");
    cfg["apps"][0]["detail"] = json!("Staged Cito files missing — click Repair to restore");
    f.send(p, json!({"op":"settings", "settings":cfg}));
    let snapshot = inspect(&f, p);
    let repair = snapshot.settings(setup);
    assert_eq!(
        snapshot.settings("remove_app:fixture")["text"],
        "Disconnect"
    );
    assert_eq!(snapshot.settings("remove_app:fixture")["enabled"], true);
    assert_eq!(repair["text"], "Repair");
    assert_eq!(repair["enabled"], true);
    control(&f, p, setup);
    let action = latest(&f, p, "setup_apply");
    assert_eq!(action["harness"], "fixture");
    for appearance in ["light", "dark"] {
        let button = inspect_as(&f, p, Some(appearance)).settings(setup);
        assert_eq!(button["text"], "Repairing…");
        assert_eq!(button["enabled"], false);
        assert_eq!(button["width"], repair["width"]);
    }

    cfg["apps"][0]["configured"] = json!(true);
    cfg["apps"][0]["status"] = json!("ready");
    cfg["apps"][0]["detail"] = json!("");
    f.send(
        p,
        json!({"op":"settings", "settings":cfg, "ok":true,
        "request_id":action["request_id"], "source_op":"setup_apply"}),
    );
    let maintenance = "app_maintenance:fixture";
    for appearance in ["light", "dark"] {
        let snapshot = inspect_as(&f, p, Some(appearance));
        assert_eq!(snapshot.settings(status)["text"], "Connected · 1 active");
        assert!(snapshot.settings(setup).is_null());
        assert_eq!(
            snapshot.settings(maintenance)["menu_titles"],
            json!(["Check & Repair", "Disconnect"])
        );
        assert_eq!(snapshot.settings(maintenance)["enabled"], true);
    }
    let mut frame = state();
    // A candidate preview alone cannot claim that the app needs to reload.
    frame["available"] = json!([{
        "harness":"fixture","session_id":"pending","title":"Pending bridge","cwd":"/tmp","needs_reload":true
    }]);
    send_ui_fixture(&f, p, frame);
    let connected = inspect(&f, p).settings(status);
    assert_eq!(connected["text"], "Connected · 1 active");
    cfg["apps"][0]["needs_reload"] = json!(true);
    f.send(p, json!({"op":"settings", "settings":cfg}));
    let pending = inspect(&f, p).settings(status);
    assert_eq!(
        pending["text"],
        "Reload Needed · Reload or restart the app to pick up setup."
    );
    assert_ne!(pending["foreground"], connected["foreground"]);
    cfg["apps"][0]["needs_reload"] = json!(false);
    f.send(p, json!({"op":"settings", "settings":cfg}));
    assert_eq!(inspect(&f, p).settings(status)["text"], connected["text"]);

    f.send(
        p,
        json!({"op":"test_settings_menu_command","id":maintenance,"title":"Check & Repair"}),
    );
    let check = latest(&f, p, "setup_apply");
    cfg["apps"][0]["configured"] = Value::Null;
    cfg["apps"][0]["status"] = json!("error");
    cfg["apps"][0]["detail"] = json!("Inspection timed out");
    f.send(
        p,
        json!({"op":"settings", "settings":cfg, "ok":true,
        "request_id":check["request_id"], "source_op":"setup_apply"}),
    );
    let snapshot = inspect(&f, p);
    assert_eq!(
        snapshot.settings(status)["text"],
        "Inspection failed · Inspection timed out"
    );
    assert_eq!(snapshot.settings(setup)["text"], "Check & Repair");
}

#[test]
fn settings_external_agent_apps_without_surfaces_keep_two_rows() {
    let (f, p) = ui_fixture();
    let mut payload = settings();
    payload["apps"] = json!(["missing", "null", "empty"].map(|id| {
        let mut app = json!({"id":id,"display_name":"External App","tier":"stable",
                             "configured":false,"status":"not_configured","detail":"","paths":[]});
        if id == "null" {
            app["surfaces"] = Value::Null;
        } else if id == "empty" {
            app["surfaces"] = json!("");
        }
        app
    }));
    open_settings(&f, p, &payload, "apps");
    let snapshot = inspect(&f, p);
    for id in ["missing", "null", "empty"] {
        let card = snapshot.settings(&format!("settings_app:{id}"));
        let status = snapshot.settings(&format!("settings_app_status:{id}"));
        let action = snapshot.settings(&format!("setup_app:{id}"));
        assert!(
            status["y"].as_f64().unwrap() + status["height"].as_f64().unwrap()
                < action["y"].as_f64().unwrap()
        );
        assert!(
            action["y"].as_f64().unwrap() + action["height"].as_f64().unwrap()
                < card["height"].as_f64().unwrap()
        );
        assert!(snapshot
            .settings(&format!("settings_app_surfaces:{id}"))
            .is_null());
        assert_eq!(
            snapshot.settings(&format!("settings_app_status:{id}"))["text"],
            "Not Set Up"
        );
    }
}

#[test]
fn appkit_settings_three_tabs_secure_fields_dirty_only_drafts_and_uninstall_overlay() {
    let (f, p) = ui_fixture();
    let initial = state_with_settings(settings());
    send_ui_fixture(&f, p, initial);
    f.send(p, json!({"op":"test_settings_key","key":"command-comma"}));
    let s = inspect(&f, p);
    assert_eq!(s["settings_open"], true);
    assert_eq!(s["settings_tab"], "apps");
    for (id, configured) in [("pi", true), ("codex", false), ("cursor", false)] {
        assert!(!s.settings(&format!("settings_app:{id}")).is_null());
        let status = s.settings(&format!("settings_app_status:{id}"));
        assert_eq!(status["hidden"], false);
        if configured {
            assert_eq!(status["text"], "Connected · 0 active");
        }
        if configured {
            assert!(s.settings(&format!("setup_app:{id}")).is_null());
            f.send(p, json!({"op":"test_settings_menu_command","id":format!("app_maintenance:{id}"),"title":"Check & Repair"}));
        } else {
            assert_eq!(s.settings(&format!("setup_app:{id}"))["text"], "Set Up");
            control(&f, p, &format!("setup_app:{id}"));
        }
        assert!(s.settings(&format!("remove_app:{id}")).is_null());
        wait(|| {
            f.frames(p)
                .iter()
                .any(|v| v["op"] == "setup_apply" && v["harness"] == id)
        });
    }
    assert_eq!(
        inspect(&f, p).settings("app_maintenance_feedback:pi")["text"],
        "Checking…",
        "A click remains pending until its correlated receipt"
    );
    let checked = f
        .frames(p)
        .into_iter()
        .find(|v| v["op"] == "setup_apply" && v["harness"] == "pi")
        .unwrap();
    f.send(p,json!({"op":"settings","ok":true,"source_op":"setup_apply","request_id":checked["request_id"],"settings":settings()}));
    assert_eq!(
        inspect(&f, p).settings("app_maintenance_feedback:pi")["text"],
        "✓ Checked"
    );
    assert!(!s.settings("settings_app_tier:cursor").is_null());
    assert!(s.settings("settings_app_tier:pi").is_null());
    f.send(
        p,
        json!({"op":"test_settings_menu_command","id":"app_maintenance:pi","title":"Disconnect"}),
    );
    wait(|| {
        f.frames(p)
            .iter()
            .any(|v| v["op"] == "setup_remove_app" && v["harness"] == "pi")
    });
    control(&f, p, "settings_tab:channels");
    let s = inspect(&f, p);
    assert_eq!(s["settings_open"], true);
    assert_eq!(s["settings_tab"], "channels");
    assert!(s.settings("channel_field:channel:secret").is_null());
    control(&f, p, "edit_hub_service:channel");
    let s = inspect(&f, p);
    assert_eq!(s.settings("channel_field:channel:secret")["secure"], true);
    assert_eq!(s.settings("channel_field:channel:secret")["text"], "••••");
    pick(&f, p, "channel_hub_picker", "work");
    wait(|| {
        f.frames(p)
            .iter()
            .any(|v| v["op"] == "open_settings" && v["hub"] == "work")
    });
    f.send(
        p,
        json!({"op":"settings","hub":"work","settings":settings()}),
    );
    control(&f, p, "edit_hub_service:channel");
    f.send(p,json!({"op":"test_settings_input","id":"channel_field:channel:secret","value":"new-secret"}));
    control(&f, p, "save_hub_service:channel");
    wait(|| {
        f.frames(p)
            .iter()
            .any(|v| v["op"] == "save_hub_service" && v["values"] == json!({"secret":"new-secret"}))
    });
    let mut paired = settings();
    paired["channels"][0]["fields"][1]["value"] = json!("server-account");
    f.send(p, json!({"op":"settings","hub":"work","settings":paired}));
    assert_eq!(
        inspect(&f, p).settings("channel_field:channel:account")["text"],
        "server-account"
    );
    control(&f, p, "save_channel:channel");
    wait(|| {
        f.frames(p).iter().any(|v| {
            v["op"] == "channel_save" && v["values"] == json!({"account":"server-account"})
        })
    });
    control(&f, p, "settings_tab:apps");
    assert_eq!(
        inspect(&f, p).settings("open_uninstall_confirm")["enabled"],
        false
    );
    for action in f.frames(p).into_iter().filter(|a| {
        matches!(a["op"].as_str(), Some("setup_apply" | "setup_remove_app"))
            && a["request_id"] != checked["request_id"]
    }) {
        f.send(p, json!({"op":"settings","ok":true,"source_op":action["op"],"request_id":action["request_id"],"settings":settings()}));
    }
    control(&f, p, "open_uninstall_confirm");
    let s = inspect(&f, p);
    assert_eq!(s.settings("confirmation_sheet")["on_screen"], false);
    assert_eq!(s.settings("settings_apps_tab")["hidden"], false);
    assert!(f.frames_for(p, "setup_uninstall_all").next().is_none());
    control(&f, p, "settings_tab:hubs");
    let modal = inspect(&f, p);
    assert_eq!(modal["settings_tab"], "apps");
    assert_eq!(modal.settings("settings_tab:hubs")["enabled"], true);
    assert!(!modal.settings("confirmation_sheet").is_null());
    control(&f, p, "confirmation_cancel");
    control(&f, p, "settings_tab:hubs");
    let s = inspect(&f, p);
    assert!(s.settings("confirmation_sheet").is_null());
    assert_eq!(s.settings("settings_hubs_tab")["hidden"], false);
    f.send(
        p,
        json!({"op":"test_clipboard","text":"stale cached invite"}),
    );
    f.send(p,json!({"op":"test_clipboard","system_only":true,"text":"cito setup --hub shared --url http://127.0.0.1:4291 --auth token --token test-token --default"}));
    control(&f, p, "paste_hub_invite");
    wait(|| {
        f.frames(p).iter().any(|v| {
            v["op"] == "paste_hub_invite" && v["invite"] == "cito setup --hub shared --url http://127.0.0.1:4291 --auth token --token test-token --default"
        })
    });
    assert!(!f.state.join("onboarding-shown").exists());
}
#[test]
fn hosted_lan_invite_round_trips_through_desktop_paste_to_authenticated_hub() {
    let host = Fixture::new(json!({"host_hub":{"token":"lan-test-token"}}));
    host.daemon(&[]);
    host.action_ok(json!({"op":"set_host_hub","enabled":true,"port":0,"bind":"127.0.0.1"}));
    let (status, snapshot) = host.action(json!({"op":"get_snapshot"}));
    assert_eq!(status, 200);
    let hosted = &snapshot["settings"]["host_hub"];
    assert_eq!(hosted["running"], true);
    let port = u16::try_from(hosted["port"].as_u64().unwrap()).unwrap();
    assert_ne!(port, 0);
    let configured: Value = read_json(&host.config);
    assert_eq!(configured["host_hub"]["port"], 0);
    let endpoint = hosted["endpoint_url"].as_str().unwrap();
    assert_eq!(endpoint, format!("http://127.0.0.1:{port}"));
    assert_eq!(
        hosted["invite_command"],
        format!(
            "cito setup --hub remote --url {endpoint} --auth token --token lan-test-token --default"
        )
    );
    let page = ureq::get(endpoint)
        .timeout(std::time::Duration::from_secs(2))
        .call()
        .unwrap();
    assert_eq!(page.status(), 200);
    assert_eq!(
        page.header("Content-Type"),
        Some("text/html; charset=utf-8")
    );
    assert!(page.into_string().unwrap().contains("This Hub is running."));
    let anonymous = ureq::get(&format!("{endpoint}/v1/rpc"))
        .timeout(std::time::Duration::from_secs(2))
        .call();
    assert!(
        matches!(anonymous, Err(ureq::Error::Status(401, _))),
        "{endpoint}: {anonymous:?}"
    );

    let committed = fs::read(&host.config).unwrap();
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let occupied_port = occupied.local_addr().unwrap().port();
    for patch in [
        json!({"auth_mode":"invalid"}),
        json!({"auth_mode":"oidc"}),
        json!({"auth_mode":null}),
        json!({"auth_mode":1}),
        json!({"port":70000}),
        json!({"port":-1}),
        json!({"port":1.5}),
        json!({"port":"4291"}),
        json!({"port":null}),
        json!({"enabled":"true"}),
        json!({"enabled":null}),
        json!({"bind":""}),
        json!({"bind":" "}),
        json!({"bind":false}),
        json!({"bind":null}),
        json!({"bind":"127.0.0.1\u{0000}"}),
        json!({"bind":"invalid-bind-host"}),
        json!({"bind":"not:an:ip:address"}),
        json!({"port":occupied_port,"token":"rejected-token"}),
        json!({"token":42}),
        json!({"token":null}),
        json!({"token":" "}),
        json!({"enabled":false,"port":70000}),
        json!({"enabled":false,"auth_mode":"invalid"}),
    ] {
        let mut action = json!({"op":"set_host_hub","enabled":true});
        action
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        let (status, error) = host.action(action.clone());
        assert_eq!(status, 400, "{action}: {error}");
        assert!(
            error["error"]
                .as_str()
                .unwrap()
                .starts_with("INVALID_INPUT:"),
            "{action}: {error}"
        );
        assert_eq!(fs::read(&host.config).unwrap(), committed, "{action}");
        let (status, health) = http(port, "/health", None);
        assert_eq!(status, 200, "{action}: {health}");
        assert_eq!(health["ok"], true);
        assert_eq!(health["auth_mode"], "token");
        let entries: Value = ureq::post(&format!("{endpoint}/v1/rpc"))
            .set("Authorization", "Bearer lan-test-token")
            .timeout(std::time::Duration::from_secs(2))
            .send_json(json!({"op":"kv_snapshot"}))
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(entries["ok"], true, "{action}: {entries}");
        assert!(
            entries["result"]["entries"].is_array(),
            "{action}: {entries}"
        );
    }

    let client = Fixture::new(json!({}));
    client.daemon(&[]);
    let ui = start(&client);
    let mut config = settings();
    config["hubs"][0]["is_default"] = json!(false);
    config["hubs"][1]["is_default"] = json!(true);
    let initial = state_with_settings(config);
    client.send(ui, initial);
    client.send(ui, json!({"op":"test_settings_key","key":"command-comma"}));
    control(&client, ui, "settings_tab:hubs");
    client.send(
        ui,
        json!({"op":"test_clipboard","text":hosted["invite_command"]}),
    );
    control(&client, ui, "paste_hub_invite");
    wait(|| client.frames_for(ui, "paste_hub_invite").next().is_some());
    let action = client.frames_for(ui, "paste_hub_invite").next().unwrap();
    assert_eq!(action["invite"], hosted["invite_command"]);
    assert_eq!(action["parse_only"], true);
    let before = fs::read(&client.config).ok();
    let (status, result) = client.action(action.clone());
    assert_eq!(status, 200, "{result}");
    assert_eq!(
        fs::read(&client.config).ok(),
        before,
        "review must not write config"
    );
    client.send(ui, json!({"op":"hub_invite","source_op":"paste_hub_invite","request_id":action["request_id"],"config":result["config"]}));
    let review = inspect(&client, ui);
    assert_eq!(review.settings("settings_hub_name")["text"], "remote");
    assert_eq!(review.settings("settings_hub_url")["text"], endpoint);
    assert_eq!(
        review.settings("settings_hub_auth_track")["selected_id"],
        "settings_hub_auth:token"
    );
    assert_eq!(
        review.settings("settings_hub_trust_track")["selected_id"],
        "settings_hub_trust:untrusted"
    );
    assert_eq!(client.frames_for(ui, "setup_save_hub").count(), 0);
    // The UI fixture already has a remote default; the user must opt in to replacement.
    assert_eq!(
        review.settings("join_hub_set_default")["accessibility_value"],
        0
    );
    control(&client, ui, "join_hub_set_default");
    control(&client, ui, "submit_add_hub");
    let action = latest(&client, ui, "setup_save_hub");
    assert_eq!(action["set_default"], true);
    let (status, result) = client.action(action.clone());
    assert_eq!(status, 200, "{result}");
    let snapshot = client.snapshot();
    client.send(ui, snapshot.clone());
    client.send(ui,json!({"op":"settings","ok":true,"source_op":"setup_save_hub","request_id":action["request_id"],"settings":snapshot["settings"]}));
    inspect(&client, ui);
    let remote = snapshot["settings"]["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "remote")
        .unwrap();
    let mcp_url = format!("{endpoint}/mcp");
    assert_eq!(remote["mcp_enabled"], true);
    assert_eq!(remote["mcp_url"], mcp_url);
    control(&client, ui, "copy_hub_mcp_url:remote");
    assert_eq!(inspect(&client, ui)["clipboard"], mcp_url);
    // The Apps connector only admits connected Hubs. A committed join can
    // already advertise its MCP URL while its first connection is pending.
    wait(|| {
        let live = client.snapshot();
        if live["settings"]["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|hub| hub["name"] == "remote" && hub["status"] == "connected")
        {
            client.send(ui, live);
            true
        } else {
            false
        }
    });
    control(&client, ui, "settings_tab:apps");
    assert_eq!(
        inspect(&client, ui).settings("remote_mcp_endpoint")["text"],
        mcp_url
    );
    control(&client, ui, "settings_tab:hubs");
    control(&client, ui, "hub_options:remote");
    control(&client, ui, "edit_hub:remote");
    for appearance in ["light", "dark"] {
        let sheet = inspect_as(&client, ui, Some(appearance));
        assert_eq!(sheet.settings("hub_mcp_url")["text"], mcp_url);
        control(&client, ui, "copy_remote_hub_mcp_url");
        assert_eq!(
            inspect_as(&client, ui, Some(appearance))["clipboard"],
            mcp_url
        );
    }
    control(&client, ui, "cancel_add_hub");
    let found = client.tool(
        "cito_find",
        json!({"hub":"remote","user":"alice"}),
        json!({}),
    );
    assert_eq!(found["ok"], true, "{found}");
    let configured: Value = read_json(&client.config);
    assert_eq!(configured["default_hub"], "remote");
    assert_eq!(configured["hubs"]["remote"]["url"], endpoint);
    assert_eq!(configured["hubs"]["remote"]["authMode"], "token");
    assert_eq!(configured["hubs"]["remote"]["token"], "lan-test-token");
    // The host already enrolled this principal on its local Hub with workspace
    // scope. Joining through token auth preserves that existing Node scope.
    wait(|| {
        let snapshot = client.snapshot();
        ["local", "remote"].iter().all(|hub| {
            snapshot["listeners"].as_array().unwrap().iter().any(|row| {
                row["hub"] == *hub && row["harness"] == "human" && row["scope"] == "workspace"
            })
        })
    });
    let mut invite = configured["hubs"]["remote"].clone();
    invite["name"] = json!("remote");
    assert_eq!(invite["trust"], "untrusted");
    let (status, result) =
        client.action(json!({"op":"paste_hub_invite","invite":invite.to_string()}));
    assert_eq!(status, 400, "{result}");
    assert_eq!(result["error"], "INVALID_INPUT: Invalid hub invite");
    invite.as_object_mut().unwrap().remove("trust");
    let prior = client.frames_for(ui, "paste_hub_invite").count();
    client.send(ui, json!({"op":"test_clipboard","text":invite.to_string()}));
    control(&client, ui, "paste_hub_invite");
    wait(|| client.frames_for(ui, "paste_hub_invite").count() > prior);
    let action = client
        .frames_for(ui, "paste_hub_invite")
        .next_back()
        .unwrap();
    let (status, result) = client.action(action);
    assert_eq!(status, 200, "{result}");
    invite.as_object_mut().unwrap().remove("name");
    let (status, result) =
        client.action(json!({"op":"paste_hub_invite","invite":invite.to_string()}));
    assert_eq!(status, 200, "{result}");

    // The client keeps the old token. Rotate it on the real Hub and use the
    // resulting auth-recovery projection, not a hand-built readiness value.
    control(&client, ui, "cancel_add_hub");
    if inspect(&client, ui).settings("edit_hub:remote").is_object() {
        control(&client, ui, "hub_options:remote");
    }
    host.action_ok(
        json!({"op":"set_host_hub","enabled":true,"port":port,"bind":"127.0.0.1",
        "auth_mode":"token","token":"replacement-token"}),
    );
    let mut rejected = Value::Null;
    wait(|| {
        let snapshot = client.snapshot();
        if snapshot["settings"]["hubs"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|row| row["name"] == "remote" && row["status"] == "auth_required")
        }) {
            rejected = snapshot;
        }
        rejected.is_object()
    });
    client.send(ui, rejected);
    let collapsed = inspect(&client, ui);
    assert_eq!(
        collapsed.settings("recover_hub:remote")["text"],
        "Edit Hub…"
    );
    assert!(collapsed.settings("edit_hub:remote").is_null());
    control(&client, ui, "hub_options:remote");
    let expanded = inspect(&client, ui);
    assert!(expanded.settings("recover_hub:remote").is_null());
    assert_eq!(expanded.settings("edit_hub:remote")["text"], "Edit…");

    // Inspect documentation-range binds without opening non-loopback test sockets.
    // Explicit no-auth must override the retained token.
    for (bind, authority) in [
        ("192.0.2.35", "192.0.2.35"),
        ("2001:db8::35", "[2001:db8::35]"),
    ] {
        host.action_ok(
            json!({"op":"set_host_hub","enabled":false,"port":port,"bind":bind,"auth_mode":"none"}),
        );
        let (_, snapshot) = host.action(json!({"op":"get_snapshot"}));
        assert_eq!(
            snapshot["settings"]["host_hub"]["endpoint_url"],
            format!("http://{authority}:{port}")
        );
        assert_eq!(
            snapshot["settings"]["host_hub"]["invite_command"],
            format!("cito setup --hub remote --url http://{authority}:{port} --default")
        );
    }
    // Allocate through the actual wildcard bind, never by reusing a released
    // loopback port. Rotation above retained the original bound listener.
    for bind in ["0.0.0.0", "::"] {
        host.action_ok(json!({"op":"set_host_hub","enabled":true,"port":0,"bind":bind}));
        let snapshot = host.snapshot();
        let hosted = &snapshot["settings"]["host_hub"];
        assert_eq!(hosted["running"], true);
        let bound_port = u16::try_from(hosted["port"].as_u64().unwrap()).unwrap();
        assert_ne!(bound_port, 0);
        let url = url::Url::parse(hosted["endpoint_url"].as_str().unwrap()).unwrap();
        assert!(url
            .host_str()
            .is_some_and(|host| !host.is_empty() && host != "0.0.0.0" && host != "[::]"));
        assert_eq!(url.port_or_known_default(), Some(bound_port));
        let saved = read_json(&host.config);
        assert_eq!(saved["host_hub"]["port"], 0);
    }
}

#[test]
fn changing_default_in_open_settings_refreshes_implicit_channel_hub_without_looping() {
    let (f, p) = ui_fixture();
    let cfg = settings();
    open_settings(&f, p, &cfg, "hubs");
    assert_eq!(
        f.frames_for(p, "open_settings")
            .map(|frame| frame["hub"].clone())
            .collect::<Vec<_>>(),
        vec![json!("personal")]
    );

    control(&f, p, "hub_options:work");
    control(&f, p, "set_default_hub:work");
    let set_default = latest(&f, p, "setup_set_default_hub");
    assert_eq!(set_default["hub"], "work");

    let mut updated_cfg = cfg.clone();
    updated_cfg["hubs"][0]["is_default"] = json!(false);
    updated_cfg["hubs"][1]["is_default"] = json!(true);
    updated_cfg["settings_hub"] = json!("personal");
    let mut updated_state = state_with_settings(updated_cfg.clone());
    updated_state["hub"] = json!("work");
    updated_state["hubs"][0]["is_default"] = json!(false);
    updated_state["hubs"][1]["is_default"] = json!(true);
    updated_state["listeners"][0]["display_address"] = json!("personal:alice/fixture#abcd");
    updated_state["ok"] = json!(true);
    updated_state["committed"] = json!(true);
    updated_state["source_op"] = json!("setup_set_default_hub");
    updated_state["request_id"] = set_default["request_id"].clone();
    send_ui_fixture(&f, p, updated_state);
    inspect(&f, p);
    assert_eq!(
        f.frames_for(p, "open_settings")
            .map(|frame| frame["hub"].clone())
            .collect::<Vec<_>>(),
        vec![json!("personal")],
        "must not eagerly emit open_settings while Human Channels tab is offscreen"
    );

    control(&f, p, "settings_tab:channels");
    inspect(&f, p);
    assert_eq!(
        f.frames_for(p, "open_settings")
            .map(|frame| frame["hub"].clone())
            .collect::<Vec<_>>(),
        vec![json!("personal"), json!("work")]
    );

    // Receiving the refreshed settings for "work" must not emit a duplicate open_settings.
    updated_cfg["settings_hub"] = json!("work");
    f.send(
        p,
        json!({"op": "settings", "hub": "work", "settings": updated_cfg}),
    );
    let channels = inspect(&f, p);
    assert_eq!(channels["settings_channel_hub"], "work");
    assert_eq!(
        f.frames_for(p, "open_settings").count(),
        2,
        "refreshing implicit channel hub must not loop"
    );
}

#[test]
fn same_name_hub_url_save_restores_human_channels_subscription() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    open_settings(&f, p, &cfg, "channels");
    pick(&f, p, "channel_hub_picker", "work");
    inspect(&f, p);
    let before = f
        .frames_for(p, "open_settings")
        .filter(|frame| frame["hub"] == "work")
        .count();
    assert_eq!(before, 1);

    control(&f, p, "settings_tab:hubs");
    control(&f, p, "hub_options:work");
    control(&f, p, "edit_hub:work");
    input(&f, p, "settings_hub_url", "https://new-work.example.com");
    control(&f, p, "submit_add_hub");
    let save = latest(&f, p, "setup_save_hub");
    cfg["hubs"][1]["url"] = json!("https://new-work.example.com");
    f.send(
        p,
        json!({"op":"settings","ok":true,"source_op":"setup_save_hub","request_id":save["request_id"],"settings":cfg}),
    );

    control(&f, p, "settings_tab:channels");
    inspect(&f, p);
    let after = f
        .frames_for(p, "open_settings")
        .filter(|frame| frame["hub"] == "work")
        .count();
    assert_eq!(
        after,
        before + 1,
        "switching to Human Channels after a same-name Hub URL save must re-subscribe"
    );
}

#[test]
fn same_login_oidc_subject_change_refreshes_only_the_current_channel_subscription() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["hubs"][1]["auth_mode"] = json!("oidc");
    cfg["hubs"][1]["principal_id"] = json!("oidc:https://id.example.com|subject-one");
    open_settings(&f, p, &cfg, "channels");
    pick(&f, p, "channel_hub_picker", "work");
    inspect(&f, p);
    let subscriptions = |hub: &str| {
        f.frames_for(p, "open_settings")
            .filter(|frame| frame["hub"] == hub)
            .count()
    };
    let personal = subscriptions("personal");
    assert_eq!(subscriptions("work"), 1);

    cfg["hubs"][1]["principal_id"] = json!("oidc:https://id.example.com|subject-two");
    for _ in 0..2 {
        f.send(
            p,
            json!({"op":"settings","hub":"work","settings":cfg.clone()}),
        );
        let settings = inspect(&f, p);
        assert_eq!(settings["settings_channel_hub"], "work");
        assert_eq!(
            settings.settings("inbox_control_title")["text"],
            "Inbox · @alice"
        );
        assert_eq!(subscriptions("work"), 2);
        assert_eq!(subscriptions("personal"), personal);
    }
}

#[test]
fn host_field_escape_and_checkbox_return_leave_the_hub_draft_alone() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["host_name"] = json!({"effective":"Studio","configured":"Studio","os_default":"Studio"});
    open_settings(&f, p, &cfg, "hubs");
    control(&f, p, "open_add_hub");
    input(&f, p, "settings_hub_name", "studio");
    input(&f, p, "settings_hub_url", "https://draft.example.com");
    control(&f, p, "host_hub_options");
    for (id, draft, committed) in [
        ("host_name", "Draft Host", "Studio"),
        ("host_hub_port", "4700", "4291"),
    ] {
        settlement::input_field_editor(&f, p, id, draft);
        f.send(p, json!({"op":"test_settings_key","key":"escape"}));
        let reverted = inspect(&f, p);
        assert_eq!(reverted.settings(id)["text"], committed);
        assert_eq!(
            reverted.settings("settings_hub_url")["text"],
            "https://draft.example.com"
        );
    }
    f.send(
        p,
        json!({"op":"test_control","id":"settings_launch_at_login","focus_only":true}),
    );
    assert_eq!(
        inspect(&f, p).settings("settings_launch_at_login")["focused"],
        true
    );
    f.send(p, json!({"op":"test_settings_key","key":"return"}));
    inspect(&f, p);
    assert_eq!(f.frames_for(p, "setup_save_hub").count(), 0);
    f.send(p, json!({"op":"test_focus_field","id":"settings_hub_url"}));
    f.send(p, json!({"op":"test_settings_key","key":"return"}));
    assert_eq!(
        latest(&f, p, "setup_save_hub")["url"],
        "https://draft.example.com"
    );
}

#[test]
fn return_on_join_from_clipboard_is_scoped_to_focused_control() {
    let (f, p) = ui_fixture();
    open_settings(&f, p, &settings(), "hubs");
    f.send(
        p,
        json!({"op":"test_clipboard","text":"https://hub.example.com"}),
    );

    // Return when Join from Clipboard is not focused must not trigger paste_hub_invite.
    f.send(p, json!({"op":"test_settings_key","key":"return"}));
    inspect(&f, p);
    assert_eq!(f.frames_for(p, "paste_hub_invite").count(), 0);

    // Even with the Add Hub form open, Return while focused on Join from Clipboard
    // activates Join from Clipboard rather than submitting the form.
    control(&f, p, "open_add_hub");
    f.send(p, json!({"op":"test_end_editing"}));
    f.send(
        p,
        json!({"op":"test_control","id":"paste_hub_invite","drag":[false]}),
    );
    let after_drag = inspect(&f, p);
    assert_eq!(
        f.frames_for(p, "paste_hub_invite").count(),
        0,
        "the outside release must not activate Join"
    );
    assert_eq!(
        after_drag.settings("paste_hub_invite")["focused"],
        true,
        "field editors: {}",
        after_drag["field_editors"]
    );
    f.send(p, json!({"op":"test_settings_key","key":"return"}));
    inspect(&f, p);
    assert_eq!(f.frames_for(p, "paste_hub_invite").count(), 1);
    assert_eq!(f.frames_for(p, "setup_save_hub").count(), 0);
}
