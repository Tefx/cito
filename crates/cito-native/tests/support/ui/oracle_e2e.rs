use super::settlement::{latest, open_settings};
use super::*;

#[test]
fn sharing_mcp_copy_keeps_the_address_bar_geometry_and_copies_the_selected_url() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    let default_url = "http://127.0.0.1:4291";
    let lan_url = "http://198.51.100.200:4291";
    let tailscale_url = "http://studio-development-laptop.tail.example.net:4291";
    let copy_id = "copy_host_hub_mcp_url";
    let projected_default = "http://127.0.0.1:4291/default/mcp";
    let projected_lan = "http://198.51.100.200:4291/lan/mcp";
    let projected_tailscale = "http://studio-development-laptop.tail.example.net:4291/tail/mcp";
    cfg["host_hub"] = json!({
        "enabled":true,"running":true,"port":4291,"endpoint_url":default_url,
        "token":"not-in-the-url","auth_mode":"token",
        "invite_command":format!("cito setup --url {default_url} --auth token --token not-in-the-url")
    });
    open_settings(&f, p, &cfg, "hubs");
    assert!(inspect(&f, p).settings("host_hub_options_pane").is_null());
    control(&f, p, "host_hub_options");
    let number = |view: &Value, key: &str| view[key].as_f64().unwrap();
    let right = |view: &Value| number(view, "x") + number(view, "width");
    let mid_y = |view: &Value| number(view, "y") + number(view, "height") / 2.0;
    let snapshot_for = |appearance: &str| inspect_as(&f, p, Some(appearance));
    for (appearance, style) in ["light", "dark"]
        .into_iter()
        .flat_map(|appearance| ["legacy", "overlay"].map(|style| (appearance, style)))
    {
        f.send(p, json!({"op":"test_appearance","appearance":appearance}));
        f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
        for (selection, expected, projected) in [
            ("", default_url, projected_default),
            ("lan", lan_url, projected_lan),
            ("tailscale", tailscale_url, projected_tailscale),
        ] {
            let host = cfg["host_hub"].as_object_mut().unwrap();
            host.remove("lan_url");
            host.remove("tailscale_url");
            host.remove("lan_mcp_url");
            host.remove("tailscale_mcp_url");
            host.insert("mcp_url".into(), json!(projected_default));
            host.insert("running".into(), json!(true));
            if !selection.is_empty() {
                host.insert("lan_url".into(), json!(lan_url));
                host.insert("tailscale_url".into(), json!(tailscale_url));
                host.insert("lan_mcp_url".into(), json!(projected_lan));
                host.insert("tailscale_mcp_url".into(), json!(projected_tailscale));
            }
            f.send(p, json!({"op":"settings","settings":cfg}));
            if !selection.is_empty() {
                control(&f, p, &format!("host_hub_addr:{selection}"));
            }
            let width = if selection.is_empty() { 520 } else { 490 };
            f.send(p, json!({"op":"test_resize_settings_scroll","width":width}));
            let s = snapshot_for(appearance);
            let card = s.settings("host_hub_card");
            let endpoint = s.settings("host_hub_endpoint");
            let copy = s.settings(copy_id);
            let invite = s.settings("copy_hub_invite");
            assert_eq!(endpoint["text"], expected);
            assert_eq!(endpoint["tooltip"], expected);
            assert_eq!(copy["text"], "Copy MCP URL");
            assert_eq!(copy["accessibility_role"], "AXButton");
            assert_eq!(copy["accessibility_label"], "Copy MCP URL");
            assert_eq!(copy["enabled"], true);
            assert_eq!(invite["text"], "Copy Invite Code");
            assert!(right(&endpoint) < number(&invite, "x"));
            assert_eq!(number(&card, "width") - right(&invite), 14.0);
            assert_eq!(mid_y(&endpoint), mid_y(&invite));
            let options = s.settings("host_hub_options_pane");
            let address = s.settings("host_hub_address_bar");
            assert!(number(&options, "y") + number(&options, "height") < number(&address, "y"));
            assert_eq!(number(&options, "width") - right(&copy), 14.0);
            assert_eq!(mid_y(&copy), mid_y(&s.settings("copy_host_hub_token")));
            assert!(nodes(&copy["children"]).iter().any(|label| {
                label["text"] == "Copy MCP URL" && number(label, "contrast") >= 4.5
            }));
            f.send(p, json!({"op":"test_focus_field","id":copy_id}));
            f.send(
                p,
                json!({"op":"test_settings_key","key":"space","via":"responder"}),
            );
            let copied = snapshot_for(appearance);
            assert_eq!(copied["clipboard"], projected);
            let feedback = copied.settings(copy_id);
            assert_eq!(feedback["text"], "✓ MCP URL Copied");
            assert_eq!(feedback["width"], copy["width"]);
            if selection != "lan" {
                render_png_as(
                    &f,
                    p,
                    "settings",
                    &format!("mcp_share_{selection}_{appearance}_{style}.png"),
                    Some(appearance),
                );
            }
        }
        cfg["host_hub"]["running"] = json!(false);
        f.send(p, json!({"op":"settings","settings":cfg}));
        assert_eq!(snapshot_for(appearance).settings(copy_id)["enabled"], false);
        f.send(p, json!({"op":"test_clipboard","text":"sentinel"}));
        control(&f, p, copy_id);
        assert_eq!(snapshot_for(appearance)["clipboard"], "sentinel");

        cfg["host_hub"]["running"] = json!(true);
        for key in ["mcp_url", "lan_mcp_url", "tailscale_mcp_url"] {
            cfg["host_hub"].as_object_mut().unwrap().remove(key);
        }
        f.send(p, json!({"op":"settings","settings":cfg}));
        assert_eq!(snapshot_for(appearance).settings(copy_id)["enabled"], false);
        control(&f, p, copy_id);
        assert_eq!(snapshot_for(appearance)["clipboard"], "sentinel");

        cfg["hubs"][1]["mcp_enabled"] = json!(true);
        cfg["hubs"][1]["mcp_url"] = json!("https://studio-development-laptop.example.net/team/mcp");
        f.send(p, json!({"op":"settings","settings":cfg}));
        control(&f, p, "hub_options:work");
        control(&f, p, "edit_hub:work");
        render_png_as(
            &f,
            p,
            "settings",
            &format!("mcp_remote_{appearance}_{style}.png"),
            Some(appearance),
        );
        control(&f, p, "cancel_add_hub");
        control(&f, p, "hub_options:work");
    }
}

#[test]
fn settings_remote_mcp_connectors_onboarding_uses_the_first_usable_hub() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["apps"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"extra","display_name":"Extra App",
        "tier":"stable","configured":true,"status":"configured","detail":"Connected","paths":[]}));
    let first_url = "https://first.example.com/team/mcp";
    let second_url = "https://second.example.com/mcp";
    let host_url = "https://shared.example.com/mcp";
    cfg["host_hub"]["enabled"] = json!(true);
    cfg["host_hub"]["mcp_url"] = json!(host_url);
    cfg["hubs"][1]["auth_mode"] = json!("oidc");
    cfg["hubs"].as_array_mut().unwrap().push(json!({"name":"second","url":"https://second.example.com",
        "auth_mode":"token","status":"connected","enabled":true,"is_builtin":false,"mcp_url":second_url}));
    open_settings(&f, p, &cfg, "apps");
    for (appearance, style) in ["light", "dark"]
        .into_iter()
        .flat_map(|appearance| ["legacy", "overlay"].map(|style| (appearance, style)))
    {
        f.send(p, json!({"op":"test_appearance","appearance":appearance}));
        f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
        f.send(p, json!({"op":"test_settings_scroll","offset":0}));
        for (name, flag, url, status, second, shared, expected) in [
            (
                "unavailable",
                Some(true),
                None,
                "connected",
                false,
                false,
                None,
            ),
            (
                "probing",
                None,
                Some(first_url),
                "connecting",
                false,
                false,
                None,
            ),
            (
                "shared",
                Some(false),
                Some(first_url),
                "connected",
                false,
                true,
                Some(host_url),
            ),
            (
                "second",
                Some(true),
                Some(first_url),
                "offline",
                true,
                true,
                Some(second_url),
            ),
            (
                "preferred",
                Some(true),
                Some(first_url),
                "connected",
                true,
                true,
                Some(first_url),
            ),
        ] {
            cfg["hubs"][1]["mcp_enabled"] = json!(flag);
            cfg["hubs"][1]["mcp_url"] = json!(url);
            cfg["hubs"][1]["status"] = json!(status);
            cfg["hubs"][2]["mcp_enabled"] = json!(second);
            cfg["host_hub"]["running"] = json!(shared);
            f.send(p, json!({"op":"settings","settings":cfg}));
            let s = inspect_as(&f, p, Some(appearance));
            let card = s.settings("remote_mcp_connectors");
            let title = s.settings("remote_mcp_title");
            let instructions = s.settings("remote_mcp_instructions");
            let copy = s.settings("copy_connector_mcp_url");
            let endpoint = s.settings("remote_mcp_endpoint");
            let configure = s.settings("configure_remote_mcp_hub");
            let guide = s.settings("open_remote_mcp_guide");
            assert_eq!(title["text"], "Remote MCP Connectors");
            assert_eq!(
                s.settings("settings_apps_tab")["scroller_style"],
                i32::from(style == "overlay")
            );
            assert!(s.settings("settings_apps_tab")["fully_visible_rows"]
                .as_array()
                .unwrap()
                .contains(&json!("remote_mcp_connectors")));
            assert!(
                card["y"].as_f64().unwrap() + card["height"].as_f64().unwrap()
                    < s.settings("settings_app:extra")["y"].as_f64().unwrap()
            );
            assert_eq!(configure["accessibility_role"], "AXButton");
            assert_eq!(guide["accessibility_role"], "AXLink");
            assert_eq!(guide["accessibility_label"], "Setup Guide ↗");
            assert_eq!(guide["opens_external_url"], false);
            assert_eq!(copy["hidden"], expected.is_none());
            assert_eq!(endpoint["hidden"], expected.is_none());
            for label in [&title, &instructions] {
                assert!(label["contrast"].as_f64().unwrap() >= 4.5);
            }
            let before_guide = f.frames(p).len();
            control(&f, p, "open_remote_mcp_guide");
            assert_eq!(inspect(&f, p)["settings_tab"], "apps");
            assert_eq!(f.frames(p).len(), before_guide);
            if let Some(expected) = expected {
                assert_eq!(endpoint["text"], expected);
                assert_eq!(endpoint["tooltip"], expected);
                assert_eq!(copy["accessibility_role"], "AXButton");
                assert_eq!(configure["text"], "Hubs & Network…");
                let steps = instructions["text"].as_str().unwrap();
                for text in [
                    "custom HTTP MCP connector",
                    "OAuth on Team Sign-In Hubs",
                    "Bearer token on Token Hubs",
                    "Run cito_listen",
                ] {
                    assert!(steps.contains(text), "{steps}");
                }
                control(&f, p, "copy_connector_mcp_url");
                let copied = inspect_as(&f, p, Some(appearance));
                assert_eq!(copied["clipboard"], expected);
                assert_eq!(
                    copied.settings("copy_connector_mcp_url")["text"],
                    "✓ MCP URL Copied"
                );
                assert_eq!(
                    copied.settings("copy_connector_mcp_url")["width"],
                    copy["width"]
                );
            } else {
                assert_eq!(configure["text"], "Configure Hub…");
                assert!(instructions["text"]
                    .as_str()
                    .unwrap()
                    .contains("reachable Hub /mcp endpoint"));
            }
            if ["unavailable", "preferred"].contains(&name) {
                render_png_as(
                    &f,
                    p,
                    "settings",
                    &format!("mcp_apps_{name}_{appearance}_{style}.png"),
                    Some(appearance),
                );
                control(&f, p, "configure_remote_mcp_hub");
                assert_eq!(inspect(&f, p)["settings_tab"], "hubs");
                control(&f, p, "settings_tab:apps");
                f.send(p, json!({"op":"test_settings_scroll","offset":0}));
            }
        }
    }
}

#[test]
fn global_shortcut_stays_above_the_fold_with_settings_banner() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    let apps = cfg["apps"].as_array_mut().unwrap();
    apps.push(json!({"id":"claude","display_name":"Claude","tier":"stable","configured":true,"status":"configured","detail":"Connected","paths":[]}));
    for app in apps {
        app["surfaces"] = json!("Terminal · Desktop");
    }
    open_settings(&f, p, &cfg, "apps");
    assert_eq!(
        inspect(&f, p).settings("settings_apps_tab")["scroll_required"],
        true
    );
    f.send(
        p,
        json!({"op":"error","source_op":"hub_action","error":"Connection unavailable"}),
    );
    for appearance in ["light", "dark"] {
        let s = inspect_as(&f, p, Some(appearance));
        assert_eq!(s.settings("settings_error_banner")["height"], 36);
        let apps = s.settings("settings_apps_tab");
        assert_eq!(apps["scroll_required"], true);
        assert!(apps["fully_visible_rows"]
            .as_array()
            .unwrap()
            .contains(&json!("global_shortcut_row")));
        let shortcut = s.settings("global_shortcut_row");
        assert!(
            shortcut["y"].as_f64().unwrap() > s.settings("settings_app:pi")["y"].as_f64().unwrap()
        );
        assert!(
            s.settings("global_shortcut_status")["contrast"]
                .as_f64()
                .unwrap()
                >= 4.5
        );
        assert_eq!(s.settings("settings_footer")["height"], 44);
        for id in [
            "settings_launch_at_login",
            "open_updates",
            "open_uninstall_confirm",
        ] {
            assert_eq!(s.settings(id)["hidden"], false, "{id}");
        }
        render_png_as(
            &f,
            p,
            "settings",
            &format!("v97_shortcut_banner_{appearance}.png"),
            Some(appearance),
        );
    }
}

#[test]
fn updates_in_settings_settle_progress_and_confirm_major_and_unsaved_drafts() {
    let (f, p) = ui_fixture();
    f.daemon(&[]);
    let base = f.snapshot()["update"].clone();
    let push = |update: &Value| {
        let mut frame = state();
        frame["update"] = update.clone();
        send_ui_fixture(&f, p, frame);
    };
    let install_count = || f.frames_for(p, "install_update").count();
    let variant =
        |owner, state, release| super::capabilities::update_fixture(&base, owner, state, release);
    let current = variant(
        "standalone_managed",
        "current",
        base["current_version"].as_str(),
    );
    open_settings(&f, p, &settings(), "apps");
    push(&current);
    control(&f, p, "open_updates");
    let mounted = inspect(&f, p);
    assert_eq!(
        mounted.settings("updates_installed_version")["text"],
        format!(
            "Installed version: v{}",
            base["current_version"].as_str().unwrap()
        )
    );
    assert_eq!(
        mounted.settings("update_status")["text"],
        "Cito is up to date."
    );
    let apps_instance = mounted.settings("settings_apps_tab")["instance"].clone();
    assert_eq!(mounted.settings("settings_apps_tab")["hidden"], true);
    for tab in ["apps", "channels", "hubs"] {
        assert_eq!(
            mounted.settings(&format!("settings_tab:{tab}"))["hidden"],
            false
        );
    }
    control(&f, p, "check_for_updates");
    let request = latest(&f, p, "check_for_updates");
    let mut checking = current.clone();
    checking["progress"] = json!("checking");
    push(&checking);
    let busy = inspect(&f, p);
    assert_eq!(
        busy.settings("update_status")["text"],
        "Checking for updates…"
    );
    assert_eq!(busy.settings("check_for_updates")["enabled"], false);
    let mut failed = current.clone();
    failed["progress"] = json!("failed");
    failed["error"] = json!("Could not verify the latest release.");
    f.send(p, json!({"op":"error","source_op":"check_for_updates","request_id":request["request_id"],"error":failed["error"],"update":failed}));
    for appearance in ["light", "dark"] {
        let s = inspect_as(&f, p, Some(appearance));
        let error = s.settings("update_error");
        assert_eq!(error["text"], "Could not verify the latest release.");
        assert!(error["contrast"].as_f64().unwrap() >= 4.5);
        assert!(s.menu("menu_error_row").is_null());
        assert_eq!(s.settings("retry_update")["enabled"], true);
        assert!(s.settings("download_update_manually")["tooltip"]
            .as_str()
            .unwrap()
            .ends_with("Cito-macos-arm64.dmg"));
    }
    // Even when Updates is closed, the mirrored diagnostic belongs to its
    // projected state and must not also become a generic menu error.
    control(&f, p, "close_updates");
    assert!(inspect(&f, p).menu("menu_error_row").is_null());
    control(&f, p, "open_updates");
    control(&f, p, "retry_update");
    let retry = latest(&f, p, "check_for_updates");
    assert_ne!(request["request_id"], retry["request_id"]);
    let homebrew = variant("homebrew_managed", "homebrew_available", Some("0.30.1"));
    let mut settle = state();
    settle["ok"] = json!(true);
    settle["source_op"] = retry["op"].clone();
    settle["request_id"] = retry["request_id"].clone();
    settle["update"] = homebrew.clone();
    send_ui_fixture(&f, p, settle);
    control(&f, p, "close_updates");
    let returned = inspect(&f, p);
    assert_eq!(
        returned.settings("settings_apps_tab")["instance"],
        apps_instance
    );
    assert_eq!(returned.settings("settings_apps_tab")["hidden"], false);
    control(&f, p, "menu_update_action");
    for appearance in ["light", "dark"] {
        let s = inspect_as(&f, p, Some(appearance));
        assert_eq!(
            s.settings("update_homebrew_title")["text"],
            "Update Cito with Homebrew"
        );
        assert!(s.settings("install_update").is_null());
        render_png_as(
            &f,
            p,
            "settings",
            &format!("v97_updates_homebrew_{appearance}.png"),
            Some(appearance),
        );
    }
    control(&f, p, "copy_update_homebrew_command");
    assert_eq!(
        inspect(&f, p)["clipboard"],
        "brew upgrade --cask tefx/tap/cito"
    );
    assert_eq!(install_count(), 0);

    control(&f, p, "settings_tab:hubs");
    control(&f, p, "open_add_hub");
    super::settlement::input(&f, p, "settings_hub_url", "https://draft.example.com");
    let draft = inspect(&f, p);
    assert_eq!(
        draft.settings("settings_hub_url")["text"],
        "https://draft.example.com"
    );
    let same_major = variant("standalone_managed", "available", Some("0.30.1"));
    push(&same_major);
    control(&f, p, "menu_update_action");
    assert!(inspect(&f, p).settings("update_confirmation")["text"]
        .as_str()
        .unwrap()
        .contains("unsaved drafts"));
    control(&f, p, "cancel_update_confirmation");
    assert_eq!(install_count(), 0);

    let major = variant("standalone_managed", "confirmation_required", Some("1.0.0"));
    push(&major);
    control(&f, p, "install_update");
    assert!(inspect(&f, p).settings("update_confirmation")["text"]
        .as_str()
        .unwrap()
        .contains("major update"));
    control(&f, p, "confirm_update");
    assert_eq!(install_count(), 0);
    for appearance in ["light", "dark"] {
        let s = inspect_as(&f, p, Some(appearance));
        assert!(s.settings("update_confirmation")["text"]
            .as_str()
            .unwrap()
            .contains("unsaved drafts"));
        assert_eq!(s.settings("cancel_update_confirmation")["focused"], true);
        render_png_as(
            &f,
            p,
            "settings",
            &format!("v97_updates_draft_confirmation_{appearance}.png"),
            Some(appearance),
        );
    }
    control(&f, p, "confirm_update");
    let install = latest(&f, p, "install_update");
    assert_eq!(install["version"], "1.0.0");
    assert_eq!(install["confirm_major"], true);
    assert_eq!(install_count(), 1);
    assert_eq!(
        inspect(&f, p).settings("update_status")["text"],
        "Downloading and installing…"
    );
    let mut staged = major;
    staged["progress"] = json!("verifying");
    push(&staged);
    let verifying = inspect(&f, p);
    assert_eq!(
        verifying.settings("update_status")["text"],
        "Verifying update…"
    );
    assert_eq!(verifying.settings("check_for_updates")["enabled"], false);
    staged["progress"] = json!("staged");
    push(&staged);
    let ready = inspect(&f, p);
    assert_eq!(
        ready.settings("update_status")["text"],
        "Update staged. Cito is preparing to restart…"
    );
    assert_eq!(ready.settings("check_for_updates")["enabled"], false);
    control(&f, p, "close_updates");
    assert_eq!(
        inspect(&f, p).settings("settings_hub_url")["text"],
        "https://draft.example.com"
    );
    control(&f, p, "settings_tab:channels");
    let channels = inspect(&f, p).settings("settings_channel_hub_bar");
    assert_eq!(channels["hidden"], false);
    control(&f, p, "open_updates");
    assert_eq!(
        inspect(&f, p).settings("settings_channel_hub_bar")["hidden"],
        true
    );
    control(&f, p, "close_updates");
    let restored = inspect(&f, p).settings("settings_channel_hub_bar");
    assert_eq!(restored["hidden"], false);
    assert_eq!(restored["instance"], channels["instance"]);
}

const SESSION_MORE: &str = "more:personal:repo-abcdefghijkl";
const RENAME_FIELD: &str = "rename_field:personal:repo-abcdefghijkl";

#[test]
fn staged_update_keeps_the_menu_rename_across_both_confirmation_prompts() {
    let (f, p) = ui_fixture();
    f.daemon(&[]);
    let mut update = super::capabilities::update_fixture(
        &f.snapshot()["update"],
        "standalone_managed",
        "available",
        Some("0.30.1"),
    );
    let push = |update: &Value| {
        let mut frame = state();
        complete_fixture_fleet(&mut frame);
        // Fleet can project only an app title, even when the local Listener has a title.
        frame["fleet"][0]["title"] = Value::Null;
        frame["fleet"][0]["use_app_title"] = json!(true);
        frame["update"] = update.clone();
        send_ui_fixture(&f, p, frame);
    };
    push(&update);
    f.send(p, json!({"op":"test_menu_open"}));
    pick(&f, p, SESSION_MORE, "rename");
    assert_eq!(inspect(&f, p).menu(RENAME_FIELD)["text"], "Fixture");
    // Opening Rename (or reverting an edit to the actual field seed) is not a draft.
    super::settlement::input(&f, p, RENAME_FIELD, "temporary");
    super::settlement::input(&f, p, RENAME_FIELD, "Fixture");
    update["progress"] = json!("staged");
    update["restart_request"] = json!("first");
    push(&update);
    assert_eq!(latest(&f, p, "confirm_staged_restart")["confirm"], true);
    update["progress"] = json!("idle");
    update["restart_request"] = Value::Null;
    push(&update);
    super::settlement::input(&f, p, RENAME_FIELD, "Keep my title");
    control(&f, p, "menu_update_action");
    for install in [true, false] {
        if !install {
            update["progress"] = json!("staged");
            update["restart_request"] = json!("second");
            push(&update);
        }
        f.send(p, json!({"op":"test_menu_close"}));
        let prompt = inspect(&f, p);
        assert_eq!(
            prompt.settings("update_confirmation")["text"],
            "You have unsaved drafts. Updating will restart Cito and may discard them."
        );
        assert_eq!(f.frames_for(p, "install_update").count(), 0);
        assert_eq!(f.frames_for(p, "confirm_staged_restart").count(), 1);
        control(&f, p, "cancel_update_confirmation");
        control(&f, p, "close_updates");
        f.send(p, json!({"op":"test_menu_open"}));
        let field = inspect(&f, p).menu(RENAME_FIELD);
        assert_eq!(field["text"], "Keep my title");
        assert_eq!(field["editable"], true);
    }
    let cancelled = latest(&f, p, "confirm_staged_restart");
    assert_eq!(cancelled["restart_request"], "second");
    assert_eq!(cancelled["confirm"], false);
    f.send(
        p,
        json!({"op":"test_focus_field","id":RENAME_FIELD,"caret_only":true}),
    );
    f.send(p, json!({"op":"test_menu_key","key":"return"}));
    assert_eq!(latest(&f, p, "rename_session")["title"], "Keep my title");
    assert!(inspect(&f, p).menu(RENAME_FIELD).is_null());
}

#[test]
fn staged_update_observes_live_composition_before_editor_detachment() {
    for (field, surface, entry) in [
        (RENAME_FIELD, "menu", "menu_update_action"),
        (RENAME_FIELD, "menu", "staged"),
        ("host_name", "settings", "install_update"),
        ("host_name", "settings", "staged"),
        ("host_name", "settings", "end_editing"),
        ("host_name", "settings", "rejected"),
        (RENAME_FIELD, "menu", "rejected"),
        ("host_hub_port", "settings", "menu_update_action"),
        ("host_hub_port", "settings", "rejected"),
        ("settings_hub_name", "settings", "staged"),
        ("channel_field:channel:account", "settings", "staged"),
        ("composer_input", "directory", "rejected"),
        ("directory_search", "directory", "staged"),
    ] {
        let (f, p) = ui_fixture();
        f.daemon(&[]);
        let mut cfg = settings();
        cfg["host_name"] =
            json!({"effective":"Studio","configured":"Studio","os_default":"Studio"});
        cfg["host_hub"]["enabled"] = json!(true);
        cfg["channels"][0]["pairing_manual_disclosure"] = json!(true);
        open_settings(&f, p, &cfg, "hubs");
        let mut update = super::capabilities::update_fixture(
            &f.snapshot()["update"],
            "standalone_managed",
            "available",
            Some("0.30.1"),
        );
        let push = |update: &Value| {
            let mut frame = state();
            frame["update"] = update.clone();
            send_ui_fixture(&f, p, frame);
        };
        push(&update);
        match field {
            RENAME_FIELD => {
                f.send(p, json!({"op":"test_menu_open"}));
                pick(&f, p, SESSION_MORE, "rename");
            }
            "settings_hub_name" => control(&f, p, "open_add_hub"),
            "host_hub_port" => control(&f, p, "host_hub_options"),
            "channel_field:channel:account" => {
                control(&f, p, "settings_tab:channels");
                control(&f, p, "manual_channel:channel");
            }
            "directory_search" | "composer_input" => {
                f.send(p, json!({"op":"test_open_panel","surface":"directory"}));
                if field == "composer_input" {
                    send_fixture(
                        &f,
                        p,
                        json!({"op":"directory","peers":[peer("one")],"matched_count":1,"online_count":1}),
                    );
                    control(&f, p, "msg_dir:personal:one");
                }
            }
            _ => {}
        }
        // Marking the unchanged port must prompt even though the text matches its baseline.
        let text = if field == "host_hub_port" && entry == "menu_update_action" {
            "4291"
        } else {
            "Composing"
        };
        f.send(p, json!({"op":"test_focus_field","id":field}));
        f.send(
            p,
            json!({"op":"test_editor_marked","surface":surface,"value":text}),
        );
        assert!(
            inspect(&f, p)["field_editors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["id"] == field && e["attached"] == true && e["marked"] == true),
            "{field}: marked editor not attached"
        );
        match entry {
            "staged" | "rejected" | "end_editing" => {
                if entry == "end_editing" {
                    f.send(p, json!({"op":"test_end_editing"}));
                }
                update["progress"] = json!("staged");
                update["restart_request"] = json!("restart");
                push(&update);
            }
            "install_update" => {
                control(&f, p, "open_updates");
                control(&f, p, entry);
            }
            _ => control(&f, p, entry),
        }
        if field == "directory_search" {
            assert_eq!(latest(&f, p, "confirm_staged_restart")["confirm"], true);
            assert!(inspect(&f, p).settings("update_confirmation").is_null());
            continue;
        }
        if surface == "menu" {
            f.send(p, json!({"op":"test_menu_close"}));
        }
        let prompt = inspect(&f, p);
        assert_eq!(
            prompt.settings("update_confirmation")["text"],
            "You have unsaved drafts. Updating will restart Cito and may discard them.",
            "{field}: {entry}"
        );
        assert_eq!(f.frames_for(p, "confirm_staged_restart").count(), 0);
        assert_eq!(f.frames_for(p, "install_update").count(), 0);
        if entry == "rejected" {
            control(&f, p, "confirm_update");
            let decision = latest(&f, p, "confirm_staged_restart");
            assert_eq!(decision["confirm"], true);
            f.send(p, json!({"op":"error","source_op":decision["op"],"request_id":decision["request_id"],"error":"Restart was rejected"}));
        } else {
            control(&f, p, "cancel_update_confirmation");
            if entry == "staged" {
                assert_eq!(latest(&f, p, "confirm_staged_restart")["confirm"], false);
            }
        }
        control(&f, p, "close_updates");
        f.send(p, json!({"op":"test_end_editing"}));
        if surface == "menu" {
            f.send(p, json!({"op":"test_menu_open"}));
        }
        let restored = inspect(&f, p);
        let control = match surface {
            "menu" => restored.menu(field),
            "settings" => restored.settings(field),
            _ => restored.directory(field),
        };
        assert_eq!(control["text"], text, "{field}: {entry}");
        assert_eq!(control["editable"], true, "{field}: {entry}");
    }
}

#[test]
fn staged_update_fences_the_latest_composition_and_restores_it_on_rejection() {
    let (f, p) = ui_fixture();
    f.daemon(&[]);
    let mut cfg = settings();
    cfg["host_name"] = json!({"effective":"Studio","configured":"Studio","os_default":"Studio"});
    open_settings(&f, p, &cfg, "hubs");
    f.send(p, json!({"op":"test_menu_open"}));
    pick(&f, p, SESSION_MORE, "rename");
    let compose = |field, surface, text| {
        f.send(p, json!({"op":"test_focus_field","id":field}));
        f.send(
            p,
            json!({"op":"test_editor_marked","surface":surface,"value":text}),
        );
        assert!(
            inspect(&f, p)["field_editors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["id"] == field && e["attached"] == true && e["marked"] == true),
            "{field}"
        );
    };
    compose(RENAME_FIELD, "menu", "First title");
    let mut frame = state();
    frame["update"] = super::capabilities::update_fixture(
        &f.snapshot()["update"],
        "standalone_managed",
        "available",
        Some("0.30.1"),
    );
    frame["update"]["progress"] = json!("staged");
    frame["update"]["restart_request"] = json!("late-edit");
    send_ui_fixture(&f, p, frame);
    f.send(p, json!({"op":"test_menu_close"}));
    f.send(p, json!({"op":"test_menu_open"}));
    let prompt = inspect(&f, p);
    assert_eq!(
        prompt.settings("confirm_update")["text"],
        "Update & Restart Anyway"
    );
    assert_eq!(prompt.menu(RENAME_FIELD)["text"], "First title");
    assert_eq!(f.frames_for(p, "confirm_staged_restart").count(), 0);

    // Updates covers the Hubs tab. Go back to edit the host without cancelling the request.
    control(&f, p, "close_updates");
    compose("host_name", "settings", "Second host");
    control(&f, p, "open_updates");
    compose(RENAME_FIELD, "menu", "Second title");
    control(&f, p, "confirm_update");
    let decision = latest(&f, p, "confirm_staged_restart");
    assert_eq!(decision["restart_request"], "late-edit");
    assert_eq!(decision["confirm"], true);
    for editable in [false, true] {
        if editable {
            f.send(p, json!({"op":"error","source_op":decision["op"],"request_id":decision["request_id"],"error":"Restart was rejected"}));
        }
        let view = inspect(&f, p);
        for (field, text) in [
            (view.menu(RENAME_FIELD), "Second title"),
            (view.settings("host_name"), "Second host"),
        ] {
            assert_eq!(field["text"], text);
            assert_eq!(field["editable"], editable);
        }
    }
}

#[test]
fn updates_prompt_for_directory_rename_drafts_and_fence_restart_approval() {
    let title = "directory_rename_title";
    let rename = "directory_rename_commit";
    let warning = "You have unsaved drafts. Updating will restart Cito and may discard them.";
    for entry in ["staged", "ordinary", "major"] {
        for draft in ["unchanged", "edited", "marked"] {
            let (f, p) = ui_fixture();
            f.daemon(&[]);
            open_settings(&f, p, &settings(), "apps");
            control(&f, p, "open_updates");
            f.send(p, json!({"op":"test_open_panel","surface":"directory"}));
            let mut row = peer("review");
            row["session_id"] = json!("review-session");
            row["is_self_principal"] = json!(true);
            row["can_rename"] = json!(true);
            send_fixture(&f, p, json!({"op":"directory","peers":[row]}));
            f.send(p, json!({"op":"test_directory_pointer_menu","id":"dir_peer:personal:review","title":"Rename…"}));
            let view = || inspect_unchecked(&f, p, None);
            assert_eq!(view().directory(title)["text"], "review");
            let focus = || f.send(p, json!({"op":"test_focus_field","id":title}));
            let marked = |snapshot: &Value| {
                snapshot["field_editors"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|editor| {
                        editor["id"] == title
                            && editor["attached"] == true
                            && editor["marked"] == true
                    })
            };
            let text = if draft == "edited" {
                super::settlement::input_field_editor(&f, p, title, "Keep my title");
                "Keep my title"
            } else {
                focus();
                if draft == "marked" {
                    // Same bytes as the baseline: only the IME state can trigger the prompt.
                    f.send(
                        p,
                        json!({"op":"test_editor_marked","surface":"directory","value":"review"}),
                    );
                    assert!(marked(&view()));
                }
                "review"
            };
            let major = entry == "major";
            let version = if major { "1.0.0" } else { "0.32.1" };
            let mut update = super::capabilities::update_fixture(
                &f.snapshot()["update"],
                "standalone_managed",
                if major {
                    "confirmation_required"
                } else {
                    "available"
                },
                Some(version),
            );
            let push = |update: &Value| {
                let mut frame = state();
                frame["update"] = update.clone();
                send_ui_fixture(&f, p, frame);
            };
            let check_prompt = || {
                assert_eq!(
                    view().settings("update_confirmation")["text"],
                    warning,
                    "{entry}: {draft}"
                );
            };
            let cancel = || {
                control(&f, p, "cancel_update_confirmation");
                let preserved = view();
                assert!(preserved.settings("update_confirmation").is_null());
                assert_eq!(preserved.directory(title)["text"], text);
                assert_eq!(preserved.directory(title)["editable"], true);
                assert_eq!(preserved.directory(rename)["enabled"], true);
                assert_eq!(marked(&preserved), draft == "marked");
            };
            if entry != "staged" {
                push(&update);
                let request_install = || {
                    control(&f, p, "install_update");
                    if major {
                        assert_eq!(
                            view().settings("confirm_update")["text"],
                            "Continue with Major Update"
                        );
                        control(&f, p, "confirm_update");
                    }
                };
                request_install();
                if draft != "unchanged" {
                    check_prompt();
                    assert_eq!(f.frames_for(p, "install_update").count(), 0);
                    cancel();
                    assert_eq!(f.frames_for(p, "install_update").count(), 0);
                    request_install();
                    check_prompt();
                    control(&f, p, "confirm_update");
                } else {
                    assert!(view().settings("update_confirmation").is_null());
                }
                let install = latest(&f, p, "install_update");
                assert_eq!(install["version"], version);
                assert_eq!(install["confirm_major"], major);
                assert_eq!(f.frames_for(p, "install_update").count(), 1);
                assert_eq!(view().directory(title)["editable"], true);
            }

            update["progress"] = json!("staged");
            if entry == "staged" && draft != "unchanged" {
                update["restart_request"] = json!("cancel-restart");
                push(&update);
                check_prompt();
                assert_eq!(f.frames_for(p, "confirm_staged_restart").count(), 0);
                cancel();
                let cancelled = latest(&f, p, "confirm_staged_restart");
                assert_eq!(cancelled["restart_request"], "cancel-restart");
                assert_eq!(cancelled["confirm"], false);
            }
            update["restart_request"] = json!("approve-restart");
            push(&update);
            if draft == "unchanged" {
                assert!(view().settings("update_confirmation").is_null());
            } else {
                check_prompt();
                control(&f, p, "confirm_update");
                control(&f, p, "confirm_update");
            }
            let decision = latest(&f, p, "confirm_staged_restart");
            assert_eq!(decision["restart_request"], "approve-restart");
            assert_eq!(decision["confirm"], true);
            for consumed in [false, true] {
                if consumed {
                    update["restart_request"] = Value::Null;
                    push(&update);
                }
                let frozen = view();
                assert_eq!(frozen.directory(title)["editable"], false);
                assert_eq!(frozen.directory(rename)["enabled"], false);
                assert_eq!(
                    frozen.directory(rename)["accessibility_help"],
                    "Rename is unavailable while Cito prepares to restart."
                );
                if !consumed {
                    assert!(frozen["field_editors"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|editor| editor["id"] != title || editor["attached"] == false));
                }
                super::settlement::input_field_editor(&f, p, title, "Too late");
                control(&f, p, rename);
                let unchanged = view();
                assert_eq!(unchanged.directory(title)["text"], text);
                assert!(!unchanged["field_editors"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|editor| {
                        editor["id"] == title
                            && editor["attached"] == true
                            && editor["editable"] == true
                    }));
                assert_eq!(f.frames_for(p, "rename_session").count(), 0);
            }
            if draft == "unchanged" {
                update["progress"] = json!("idle");
                push(&update);
            } else {
                f.send(p, json!({"op":"error","source_op":decision["op"],"request_id":decision["request_id"],"error":"Restart was rejected"}));
            }
            let restored = view();
            assert_eq!(restored.directory(title)["text"], text);
            assert_eq!(restored.directory(title)["editable"], true);
            assert_eq!(restored.directory(rename)["enabled"], true);
            super::settlement::input_field_editor(&f, p, title, "Renamed again");
            control(&f, p, rename);
            assert_eq!(latest(&f, p, "rename_session")["title"], "Renamed again");
            assert_eq!(f.frames_for(p, "rename_session").count(), 1);
            assert_eq!(
                f.frames_for(p, "confirm_staged_restart")
                    .filter(|frame| frame["confirm"] == true)
                    .count(),
                1
            );
        }
    }
}

#[test]
fn staged_update_rechecks_directory_and_settings_drafts_after_admission() {
    for (entry, draft, confirm) in [
        ("menu", "directory", false),
        ("settings", "settings", true),
        ("menu", "none", true),
        ("settings", "none", true),
    ] {
        let (f, p) = ui_fixture();
        f.daemon(&[]);
        let mut update = super::capabilities::update_fixture(
            &f.snapshot()["update"],
            "standalone_managed",
            "available",
            Some("0.30.1"),
        );
        let push = |update: &Value| {
            let mut frame = state();
            frame["update"] = update.clone();
            send_ui_fixture(&f, p, frame);
        };
        let mut cfg = settings();
        cfg["host_hub"]["enabled"] = json!(true);
        cfg["channels"][0]["pairing_manual_disclosure"] = json!(true);
        open_settings(&f, p, &cfg, "apps");
        push(&update);
        if entry == "menu" {
            control(&f, p, "menu_update_action");
        } else {
            control(&f, p, "open_updates");
            control(&f, p, "install_update");
            control(&f, p, "close_updates");
        }
        let install = latest(&f, p, "install_update");
        assert_eq!(install["version"], "0.30.1");
        update["progress"] = json!(if draft == "settings" {
            "verifying"
        } else {
            "installing"
        });
        push(&update);
        control(&f, p, "settings_tab:hubs");
        control(&f, p, "host_hub_options");
        control(&f, p, "settings_tab:apps");
        f.send(p, json!({"op":"test_open_panel","surface":"directory"}));
        send_fixture(
            &f,
            p,
            json!({"op":"directory","peers":[peer("one"),peer("two")],"matched_count":2,"online_count":2}),
        );
        control(&f, p, "msg_dir:personal:one");
        let dock = inspect(&f, p);
        assert_idle_directory_composer(&dock);
        assert_eq!(dock["directory_selected_id"], "personal:one");
        assert_eq!(dock.directory("msg_dir:personal:one")["enabled"], true);
        match draft {
            "directory" => {
                f.send(
                    p,
                    json!({"op":"test_composer_input","value":"Keep this message"}),
                );
                let edited = inspect(&f, p);
                assert_eq!(edited["composer_target"], "personal:one");
                assert_eq!(
                    edited.directory("composer_input")["text"],
                    "Keep this message"
                );
            }
            "settings" => {
                control(&f, p, "settings_tab:hubs");
                control(&f, p, "open_add_hub");
                super::settlement::input(&f, p, "settings_hub_url", "https://draft.example.com");
                assert_eq!(
                    inspect(&f, p).settings("settings_hub_url")["text"],
                    "https://draft.example.com"
                );
            }
            _ => {
                control(&f, p, "settings_tab:channels");
                control(&f, p, "manual_channel:channel");
                assert_eq!(
                    inspect(&f, p).settings("channel_field:channel:account")["editable"],
                    true
                );
                f.send(p, json!({"op":"test_focus_field","id":"composer_input"}));
                f.send(
                    p,
                    json!({"op":"test_focus_field","id":"channel_field:channel:account"}),
                );
                let editing = inspect(&f, p);
                for id in ["composer_input", "channel_field:channel:account"] {
                    assert!(editing["field_editors"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|e| e["id"] == id && e["attached"] == true));
                }
            }
        }
        f.send(p, json!({"op":"test_menu_open"}));
        assert_eq!(
            inspect(&f, p).menu(SESSION_MORE).option("rename")["enabled"],
            true
        );
        if draft == "none" {
            pick(&f, p, SESSION_MORE, "rename");
            assert_eq!(
                inspect(&f, p).menu(RENAME_FIELD)["text"],
                listener()["title"]
            );
            f.send(p, json!({"op":"test_focus_field","id":RENAME_FIELD}));
        }
        update["progress"] = json!("staged");
        update["restart_request"] = json!("final-decision");
        let mut staged = state();
        staged["update"] = update.clone();
        staged["source_op"] = install["op"].clone();
        staged["request_id"] = install["request_id"].clone();
        staged["ok"] = json!(true);
        send_ui_fixture(&f, p, staged);
        let ready = inspect(&f, p);
        if draft != "none" {
            assert_eq!(f.frames_for(p, "confirm_staged_restart").count(), 0);
            assert_eq!(
                ready.settings("update_confirmation")["text"],
                "You have unsaved drafts. Updating will restart Cito and may discard them."
            );
            assert_eq!(
                ready.settings("cancel_update_confirmation")["text"],
                "Cancel Update"
            );
            control(
                &f,
                p,
                if confirm {
                    "confirm_update"
                } else {
                    "cancel_update_confirmation"
                },
            );
        }
        let decision = latest(&f, p, "confirm_staged_restart");
        assert_eq!(decision["restart_request"], "final-decision");
        assert_eq!(decision["confirm"], confirm);
        let composer_input = |value| f.send(p, json!({"op":"test_composer_input","value":value}));
        if confirm {
            let approved = inspect(&f, p);
            assert_eq!(approved.directory("composer_input")["editable"], false);
            assert_eq!(approved["field_editors"], json!([]));
            // Consuming the request is not a terminal handover outcome.
            update["restart_request"] = Value::Null;
            push(&update);
            f.send(p, json!({"op":"settings","source_op":"channel_toggle","request_id":"toggle","channel_id":"channel","hub":"personal","committed":true,"authority_changed":true}));
            let frozen = inspect(&f, p);
            assert_eq!(frozen.menu(SESSION_MORE).option("rename")["enabled"], false);
            assert_eq!(frozen.settings("record_global_shortcut")["enabled"], false);
            pick(&f, p, SESSION_MORE, "rename");
            if draft == "none" {
                assert_eq!(frozen.menu(RENAME_FIELD)["editable"], false);
                f.send(p, json!({"op":"test_focus_field","id":RENAME_FIELD}));
                super::settlement::input(&f, p, RENAME_FIELD, "Too late");
                f.send(p, json!({"op":"test_menu_key","key":"return"}));
                let unchanged = inspect(&f, p);
                assert_eq!(unchanged.menu(RENAME_FIELD)["text"], listener()["title"]);
                assert_eq!(unchanged["field_editors"], json!([]));
                assert_eq!(f.frames_for(p, "rename_session").count(), 0);
            } else {
                assert!(inspect(&f, p).menu(RENAME_FIELD).is_null());
            }
            control(&f, p, "msg_dir:personal:two");
            composer_input("Too late");
            control(&f, p, "settings_tab:hubs");
            control(&f, p, "open_add_hub");
            super::settlement::input(&f, p, "host_hub_port", "5432");
            let frozen = inspect(&f, p);
            assert_idle_directory_composer(&frozen);
            assert_eq!(frozen["directory_selected_id"], "personal:one");
            assert_eq!(frozen.directory("msg_dir:personal:one")["enabled"], false);
            assert_eq!(
                frozen.directory("composer_target")["text"],
                dock.directory("composer_target")["text"]
            );
            assert_eq!(frozen.settings("open_add_hub")["enabled"], false);
            assert_eq!(frozen.settings("host_hub_port")["editable"], false);
            assert_eq!(frozen.settings("host_hub_port")["text"], "4291");
            if draft == "none" {
                assert!(frozen.settings("add_hub_form").is_null());
                control(&f, p, "settings_tab:channels");
                super::settlement::input(&f, p, "channel_field:channel:account", "late-account");
                let channels = inspect(&f, p);
                assert_eq!(
                    channels.settings("manual_channel:channel")["enabled"],
                    false
                );
                assert_eq!(
                    channels.settings("channel_field:channel:account")["editable"],
                    false
                );
                assert_eq!(
                    channels.settings("channel_field:channel:account")["text"],
                    ""
                );
                update["progress"] = json!(if entry == "menu" { "idle" } else { "failed" });
                push(&update);
            } else {
                assert_eq!(
                    frozen.settings("settings_hub_url")["text"],
                    "https://draft.example.com"
                );
                assert_eq!(frozen.settings("settings_hub_url")["editable"], false);
                f.send(p, json!({"op":"error","source_op":decision["op"],"request_id":decision["request_id"],"error":"Restart was rejected"}));
            }
        } else {
            assert_eq!(
                inspect(&f, p).directory("composer_input")["text"],
                "Keep this message"
            );
        }
        composer_input("Editing again");
        control(&f, p, "settings_tab:hubs");
        if draft != "settings" {
            control(&f, p, "open_add_hub");
        }
        super::settlement::input(&f, p, "settings_hub_name", "work-again");
        let restored = inspect(&f, p);
        assert_eq!(restored.settings("record_global_shortcut")["enabled"], true);
        if draft != "none" {
            assert_eq!(
                restored.menu(SESSION_MORE).option("rename")["enabled"],
                true
            );
            pick(&f, p, SESSION_MORE, "rename");
        }
        assert_eq!(inspect(&f, p).menu(RENAME_FIELD)["editable"], true);
        f.send(p, json!({"op":"test_menu_open"}));
        f.send(p, json!({"op":"test_focus_field","id":RENAME_FIELD}));
        super::settlement::input(&f, p, RENAME_FIELD, "Renamed again");
        f.send(p, json!({"op":"test_menu_key","key":"return"}));
        assert_eq!(latest(&f, p, "rename_session")["title"], "Renamed again");
        assert_eq!(restored.directory("composer_input")["editable"], true);
        assert_eq!(
            restored.directory("composer_input")["text"],
            "Editing again"
        );
        assert_eq!(restored.settings("settings_hub_name")["editable"], true);
        assert_eq!(restored.settings("settings_hub_name")["text"], "work-again");
        assert_eq!(f.frames_for(p, "install_update").count(), 1);
        assert_eq!(f.frames_for(p, "confirm_staged_restart").count(), 1);
    }
}

#[test]
fn pair_code_reveals_the_whole_card_from_either_scroll_direction() {
    assert_pair_code_reveal(
        "Send /start cito-abc123def4 to your account provider.",
        false,
    );
}

#[test]
fn pair_code_reveals_instructions_and_copy_on_an_oversized_card() {
    assert_pair_code_reveal(&oversized_pairing_instruction(), true);
}

fn oversized_pairing_instruction() -> String {
    let steps = (1..=19)
        .map(|i| format!("Step {i}: Follow the prompts in your account provider."))
        .collect::<Vec<_>>()
        .join("\n");
    format!("Send /start cito-abc123def4 to your account provider.\n{steps}")
}

#[test]
fn change_token_reveals_gateway_editor_over_an_oversized_pairing_receipt() {
    let (f, p) = ui_fixture();
    let cfg = settings();
    open_settings(&f, p, &cfg, "channels");
    control(&f, p, "pair_channel:channel");
    let request = latest(&f, p, "channel_pair");
    let instruction = oversized_pairing_instruction();
    f.send(
        p,
        json!({"op":"pair_code","source_op":"channel_pair","hub":request["hub"],
        "channel_id":request["channel_id"],"request_id":request["request_id"],
        "instruction":instruction}),
    );
    assert_eq!(
        inspect(&f, p).settings("pairing_instruction:channel")["text"],
        instruction
    );
    f.send(p, json!({"op":"test_settings_scroll","offset":0}));
    let before = inspect(&f, p);
    let number = |node: &Value, key: &str| node[key].as_f64().unwrap();
    assert!(
        number(&before.settings("settings_channel:channel"), "height")
            > number(&before.settings("settings_channels_tab"), "height")
    );
    assert_eq!(
        before.settings("pairing_instruction:channel")["text"],
        instruction
    );
    assert!(before.settings("channel_field:channel:secret").is_null());
    let change = "edit_hub_service:channel";
    assert_eq!(before.settings(change)["enabled"], true);
    assert_channel_view_visible(&before, "stratum_hub:channel", change);

    control(&f, p, change);
    let after = inspect(&f, p);
    assert_eq!(
        after.settings("pairing_instruction:channel")["text"],
        instruction
    );
    for id in ["channel_field:channel:secret", "save_hub_service:channel"] {
        assert_channel_view_visible(&after, "stratum_hub:channel", id);
    }
}

#[test]
fn manual_disclosure_keeps_pairing_actions_visible_on_collapse() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["channels"][0]["pairing_manual_disclosure"] = json!(true);
    open_settings(&f, p, &cfg, "channels");
    control(&f, p, "pair_channel:channel");
    let request = latest(&f, p, "channel_pair");
    assert!(request["request_id"].is_string());
    let instruction = oversized_pairing_instruction();
    f.send(
        p,
        json!({"op":"pair_code","source_op":"channel_pair","hub":request["hub"],
            "channel_id":request["channel_id"],"request_id":request["request_id"],
            "instruction":instruction,"pairing_command":"/start cito-abc123def4"}),
    );

    let manual = "manual_channel:channel";
    let user = "stratum_user:channel";
    let field = "channel_field:channel:account";
    let save = "save_channel:channel";
    let before = inspect(&f, p);
    assert_eq!(
        before.settings("pairing_instruction:channel")["text"],
        instruction
    );
    assert!(
        before.settings("settings_channel:channel")["height"]
            .as_f64()
            .unwrap()
            > before.settings("settings_channels_tab")["height"]
                .as_f64()
                .unwrap()
    );
    assert!(before.settings(field).is_null());
    assert!(before.settings(save).is_null());
    assert_channel_view_visible(&before, user, manual);

    control(&f, p, manual);
    let expanded = inspect(&f, p);
    for id in [field, save, manual] {
        assert_channel_view_visible(&expanded, user, id);
    }

    control(&f, p, manual);
    let collapsed = inspect(&f, p);
    assert!(collapsed.settings(field).is_null());
    assert!(collapsed.settings(save).is_null());
    for id in [manual, "copy_pair_command:channel"] {
        assert_eq!(collapsed.settings(id)["enabled"], true);
        assert_channel_view_visible(&collapsed, user, id);
    }
}

#[track_caller]
fn assert_channel_view_visible(s: &Value, parent: &str, id: &str) {
    let number = |node: &Value, key: &str| node[key].as_f64().unwrap();
    let clip = s.settings("settings_channels_tab");
    let card = s.settings("settings_channel:channel");
    let container = s.settings(parent);
    let view = s.settings(id);
    for (node, name) in [
        (&clip, "channels tab"),
        (&card, "channel card"),
        (&container, parent),
        (&view, id),
    ] {
        assert_eq!(node["hidden"], false, "{name} must be mounted and visible");
    }
    for (axis, origin, length) in [("x", "content_x", "width"), ("y", "content_y", "height")] {
        // Personal controls live inside their card; secondary services are sibling document rows.
        let card_offset = if parent.starts_with("stratum_hub:") {
            0.0
        } else {
            number(&card, axis)
        };
        let start = card_offset + number(&container, axis) + number(&view, axis);
        let end = start + number(&view, length);
        let clip_start = number(&clip, origin);
        let clip_end = clip_start + number(&clip, length);
        assert!(
            clip_start <= start && end <= clip_end,
            "{id} is clipped on {axis}: {start}..{end}, viewport {clip_start}..{clip_end}"
        );
    }
}

fn assert_pair_code_reveal(instruction: &str, oversized: bool) {
    let mut cfg = settings();
    let target = cfg["channels"][0].clone();
    cfg["channels"] = json!((0..7)
        .map(|i| {
            let mut channel = target.clone();
            if i != 3 {
                channel["id"] = json!(format!("neighbor-{i}"));
                channel["configured"] = json!(true);
                channel["status"] = json!("ready");
            }
            channel
        })
        .collect::<Vec<_>>());
    let number = |node: &Value, key: &str| node[key].as_f64().unwrap();
    let viewport = |s: &Value| {
        let scroll = s.settings("settings_channels_tab");
        let bottom = number(&scroll, "content_y");
        (bottom, bottom + number(&scroll, "height"))
    };
    for (direction, offset) in [("above", 100_000.0), ("below", 0.0)] {
        let (f, p) = ui_fixture();
        open_settings(&f, p, &cfg, "channels");
        let scroll_to = |offset| f.send(p, json!({"op":"test_settings_scroll","offset":offset}));
        let card = inspect(&f, p).settings("settings_channel:channel");
        let card_y = number(&card, "y");
        scroll_to(card_y);
        control(&f, p, "pair_channel:channel");
        let request = latest(&f, p, "channel_pair");
        assert!(request["request_id"].is_string());
        let receipt = json!({"op":"pair_code","source_op":"channel_pair","hub":request["hub"],
            "channel_id":request["channel_id"],"request_id":request["request_id"],
            "instruction":instruction,
            "pairing_command":"/start cito-abc123def4"});

        scroll_to(offset);
        let before = inspect(&f, p);
        let clip = viewport(&before);
        assert!(
            if direction == "above" {
                card_y + number(&card, "height") <= clip.0
            } else {
                clip.1 <= card_y
            },
            "Fixture must start with the viewport {direction} the card: {clip:?}, card y={card_y}"
        );
        for (key, value) in [
            ("request_id", "unrelated-request"),
            ("hub", "work"),
            ("channel_id", "neighbor-2"),
        ] {
            assert_ne!(receipt[key], value);
            let mut mismatched = receipt.clone();
            mismatched[key] = json!(value);
            send_ui_fixture(&f, p, mismatched);
            let ignored = inspect(&f, p);
            assert_eq!(
                viewport(&ignored),
                clip,
                "Receipt with mismatched {key} scrolled from {direction}"
            );
            assert!(ignored.settings("pairing_instruction:channel").is_null());
        }

        send_ui_fixture(&f, p, receipt);
        let revealed = inspect(&f, p);
        let (bottom, top) = viewport(&revealed);
        let card = revealed.settings("settings_channel:channel");
        let card_y = number(&card, "y");
        let card_height = number(&card, "height");
        assert_eq!(
            card_height > top - bottom,
            oversized,
            "Unexpected card size: card height {card_height}, viewport height {}",
            top - bottom
        );
        if !oversized {
            assert!(
                card_y >= bottom && card_y + card_height <= top,
                "Receipt from {direction} must reveal the entire card: viewport {bottom}..{top}, card {card_y}..{}",
                card_y + card_height
            );
        }
        let user_y = card_y + number(&revealed.settings("stratum_user:channel"), "y");
        let instructions = revealed.settings("pairing_instruction:channel");
        assert_eq!(instructions["text"], instruction);
        let copy = revealed.settings("copy_pair_command:channel");
        assert_eq!(copy["enabled"], true);
        for view in [instructions, copy] {
            let y = user_y + number(&view, "y");
            assert_eq!(view["hidden"], false);
            assert!(
                y >= bottom && y + number(&view, "height") <= top,
                "{} is clipped after pairing from {direction}: viewport {bottom}..{top}, view {y}..{}",
                view["id"],
                y + number(&view, "height")
            );
        }
    }
}

#[test]
fn panel_presentation_restores_missing_focus_and_preserves_an_active_field_editor() {
    let (f, p) = ui_fixture();
    open_settings(&f, p, &settings(), "hubs");
    control(&f, p, "open_add_hub");
    f.send(
        p,
        json!({"op":"test_settings_input","id":"settings_hub_name","value":"work"}),
    );
    assert_eq!(inspect(&f, p).settings("settings_hub_name")["text"], "work");
    let prefix = "cito-ui: present-panel-focus ";
    for (i, preserve_editor) in [false, true].into_iter().enumerate() {
        f.send(
            p,
            json!({"op":"test_present_panel_focus","preserve_editor":preserve_editor}),
        );
        wait(|| {
            f.output(p, true)
                .lines()
                .filter(|line| line.starts_with(prefix))
                .count()
                > i
        });
        let output = f.output(p, true);
        let observed = output
            .lines()
            .filter_map(|line| line.strip_prefix(prefix))
            .nth(i)
            .unwrap();
        assert_eq!(
            observed,
            format!("{preserve_editor} true true true"),
            "Expected initial focus, prepared responder, and deferred focus postcondition"
        );
    }
    f.send(p, json!({"op":"test_focus_field","id":"settings_hub_name"}));
    f.send(p, json!({"op":"test_clipboard","text":"draft"}));
    f.send(
        p,
        json!({"op":"test_settings_key","key":"command-v","via":"panel"}),
    );
    let before = inspect(&f, p);
    assert_eq!(before["field_editors"][0]["can_undo"], true);
    f.send(
        p,
        json!({"op":"test_editor_marked","surface":"settings","value":"中"}),
    );
    let composing = inspect(&f, p);
    assert_eq!(composing["field_editors"][0]["marked"], true);
    f.send(p, json!({"op":"test_open_panel","surface":"settings"}));
    f.send(
        p,
        json!({"op":"error","source_op":"open_settings","error":"Unable to refresh settings."}),
    );
    let reopened = inspect(&f, p);
    for key in [
        "instance",
        "id",
        "attached",
        "can_undo",
        "marked",
        "selection_location",
        "selection_length",
    ] {
        assert_eq!(
            reopened["field_editors"][0][key], composing["field_editors"][0][key],
            "{key}"
        );
    }
    assert_eq!(
        reopened.settings("settings_hub_name")["instance"],
        composing.settings("settings_hub_name")["instance"]
    );
}

#[test]
fn saved_panel_placement_is_constrained_and_reopen_preserves_editing() {
    let (f, p) = ui_fixture();
    open_settings(&f, p, &settings(), "hubs");
    control(&f, p, "open_add_hub");
    for (index, surface, field) in [
        (0, "settings", "settings_hub_url"),
        (1, "directory", "directory_search"),
    ] {
        if surface == "directory" {
            control(&f, p, "open_directory");
        }
        for (coverage, expected) in [
            ("full", "true true true true"),
            ("partial", "true true true false"),
            ("none", "true false true false"),
        ] {
            f.send(
                p,
                json!({"op":"test_restore_placement","surface":surface,"coverage":coverage}),
            );
            inspect(&f, p);
            let output = f.output(p, true);
            assert_eq!(
                output
                    .lines()
                    .filter_map(|line| line.strip_prefix("cito-ui: restore-placement "))
                    .next_back(),
                Some(expected),
                "{surface}: {coverage}"
            );
        }
        f.send(p, json!({"op":"test_focus_field","id":field}));
        f.send(p, json!({"op":"test_clipboard","text":"draft"}));
        let op = if surface == "settings" {
            "test_settings_key"
        } else {
            "test_directory_key"
        };
        f.send(p, json!({"op":op,"key":"command-v","via":"panel"}));
        f.send(
            p,
            json!({"op":"test_editor_marked","surface":surface,"value":"中"}),
        );
        let find_editor = |snapshot: &Value| {
            snapshot["field_editors"]
                .as_array()
                .unwrap()
                .iter()
                .find(|editor| editor["id"] == field)
                .unwrap()
                .clone()
        };
        let before = inspect(&f, p);
        let editor = find_editor(&before);
        assert_eq!(editor["marked"], true);
        assert_eq!(editor["can_undo"], true);
        f.send(p, json!({"op":"test_open_panel","surface":surface}));
        let reopened = inspect(&f, p);
        assert_eq!(
            reopened["window_frames"][index],
            before["window_frames"][index]
        );
        for key in [
            "instance",
            "attached",
            "marked",
            "can_undo",
            "selection_location",
            "selection_length",
        ] {
            assert_eq!(find_editor(&reopened)[key], editor[key], "{surface}: {key}");
        }
    }
}

#[test]
fn daemon_projects_distinct_clear_and_unpair_permissions_when_service_is_removed() {
    let (_host, admin, member) = super::settings_channels::shared_channel_clients();
    let mut administrator = RelayLoop::new(&admin);
    let mut personal = RelayLoop::new(&member);
    for client in [&admin, &member] {
        wait(|| {
            client.snapshot()["hubs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|hub| hub["name"] == "work" && hub["status"] == "connected")
        });
    }
    admin.action_ok(json!({"op":"save_hub_service","hub":"work","channel_id":"channel","values":{"credential":"saved"}}));
    member.action_ok(json!({"op":"channel_save","hub":"work","channel_id":"channel","enabled":true,"values":{"address":"member-room"}}));
    for relay in [&mut administrator, &mut personal] {
        relay.until(|s| s.menu("header").is_object());
        relay.control("open_settings");
        relay.control("settings_tab:channels");
        relay.until(|s| s.settings("settings_channel:channel").is_object());
    }
    administrator.control("edit_hub_service:channel");
    super::settings_channels::channel_menu(
        &admin,
        administrator.ui,
        "more_channel_service:channel",
        "Clear Service",
    );
    let clear = inspect_mounted(&admin, administrator.ui);
    assert_eq!(
        clear.settings("confirmation_accept")["text"],
        "Clear Service"
    );
    assert!(clear.settings("confirmation_sheet")["informative_text"]
        .as_str()
        .unwrap()
        .contains("Personal bindings are kept"));
    administrator.control("confirmation_accept");
    administrator
        .until(|s| s.settings("stratum_hub_status:channel")["text"] == "Service Token Required");
    let clear = latest(&admin, administrator.ui, "disconnect_human_channel");
    assert_eq!(clear["reset_user"], false);
    assert_eq!(clear["reset_hub"], true);

    member.action_ok(json!({"op":"open_settings","hub":"work"}));
    let unpair = "more_channel:channel";
    let retained = personal.until(|s| {
        s.settings(unpair)["enabled"] == true && s.settings("stratum_hub:channel").is_null()
    });
    assert!(retained.settings("more_channel_service:channel").is_null());
    assert!(personal
        .frames
        .iter()
        .any(
            |frame| frame["settings"]["channel_inventory_status"] == "current"
                && frame["settings"]["channels"]
                    .as_array()
                    .is_some_and(|channels| channels.iter().any(|row| row["id"] == "channel"
                        && row["hub_ready"] == false
                        && row["can_configure_hub"] == false
                        && row["can_unpair"] == true))
        ));
    super::settings_channels::channel_menu(&member, personal.ui, unpair, "Unpair");
    let confirm = inspect_mounted(&member, personal.ui);
    assert_eq!(confirm.settings("confirmation_accept")["text"], "Unpair");
    assert!(confirm.settings("confirmation_sheet")["informative_text"]
        .as_str()
        .unwrap()
        .contains("other accounts are not changed"));
    personal.control("confirmation_accept");
    personal.until(|s| s.settings("settings_channel:channel").is_null());
    let unpaired = latest(&member, personal.ui, "channel_unpair");
    assert_eq!(unpaired["reset_hub"], false);
    assert_eq!(unpaired["reset_user"], true);
    assert_eq!(
        member
            .frames_for(personal.ui, "disconnect_human_channel")
            .count(),
        0
    );
}

#[test]
fn daemon_directory_fences_stale_rename_and_routes_search_keys_to_the_current_row() {
    let f = Fixture::new(json!({}));
    let caller = f.provider("delivered_unconfirmed");
    f.recording_daemon();
    f.tool(
        "cito_listen",
        json!({"title":"Release review","about":"Review"}),
        caller,
    );
    let ui = start(&f);
    f.send(ui, f.snapshot());
    control(&f, ui, "open_directory");
    let query = "hub:local Release review";
    let search = || f.send(ui, json!({"op":"test_directory_query","query":query}));
    let key = |character: &str, key_code: u16, modifiers: &[&str]| {
        f.send(ui, json!({"op":"test_key_event","surface":"directory","character":character,"key_code":key_code,"modifiers":modifiers}));
        inspect_mounted(&f, ui)
    };
    search();
    wait(|| {
        f.frames_for(ui, "query_directory")
            .any(|request| request["query"] == query)
    });
    let projection = |request: Value| {
        f.action_ok(request.clone());
        let find = || {
            ui_frames(&f).into_iter().find(|frame| {
                frame["op"] == "directory" && frame["request_id"] == request["request_id"]
            })
        };
        wait(|| find().is_some());
        find().unwrap()
    };
    let page = projection(latest(&f, ui, "query_directory"));
    assert_eq!(page["query_outcome"]["status"], "ok", "{page}");
    assert_eq!(page["matched_count"], 1);
    let id = page["peers"][0]["scoped_id"].as_str().unwrap();
    let address = page["peers"][0]["copy_address"].as_str().unwrap();
    f.send(ui, page.clone());
    assert_eq!(inspect_mounted(&f, ui)["directory_selected_id"], id);
    key("f", 3, &["command"]);
    f.send(
        ui,
        json!({"op":"test_clipboard","text":"Existing clipboard"}),
    );
    f.send(ui, json!({"op":"test_clipboard_writes","enabled":false}));
    let fallback = "directory_copy_fallback";
    let failed = key("\r", 36, &[]);
    assert_eq!(failed.directory(fallback)["text"], address);
    assert_eq!(failed["clipboard"], "Existing clipboard");
    let escaped = key("\u{1b}", 53, &[]);
    assert_eq!(escaped.directory(fallback)["hidden"], true);
    assert_eq!(escaped["directory_query"], query);
    assert_eq!(key("\u{1b}", 53, &[])["directory_query"], "");
    search();
    inspect_mounted(&f, ui);
    f.send(ui, projection(latest(&f, ui, "query_directory")));
    f.send(ui, json!({"op":"test_clipboard_writes","enabled":true}));
    assert_eq!(key("\r", 36, &[])["clipboard"], address);
    key("f", 3, &["command"]);
    f.send(
        ui,
        json!({"op":"test_editor_marked","surface":"directory","value":"中"}),
    );
    assert_eq!(inspect_mounted(&f, ui)["field_editors"][0]["marked"], true);
    // AppKit may commit marked text on Return, but it must not also compose a message.
    let committed = key("\r", 36, &["shift"]);
    assert_eq!(committed["composer_target"], "");
    assert!(!committed["field_editors"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["id"] == "composer_input" && e["attached"] == true));
    f.send(ui, json!({"op":"test_end_editing","surface":"directory"}));
    search();
    inspect_mounted(&f, ui);
    f.send(ui, projection(latest(&f, ui, "query_directory")));
    let focused = key("f", 3, &["command"]);
    assert_eq!(focused["directory_selected_id"], id);
    assert_eq!(focused["field_editors"][0]["id"], "directory_search");
    assert_eq!(focused.directory("directory_search")["text"], query);
    let focused = key("\r", 36, &["shift"]);
    assert_idle_directory_composer(&focused);
    assert_eq!(focused["field_editors"][0]["id"], "composer_input");
    assert_eq!(f.frames_for(ui, "send_signal").count(), 0);

    f.send(
        ui,
        json!({"op":"test_directory_pointer_menu","id":format!("dir_peer:{id}"),"title":"Rename…"}),
    );
    let title = "directory_rename_title";
    let commit = "directory_rename_commit";
    super::settlement::input_field_editor(&f, ui, title, "Draft review title");
    assert_eq!(inspect_mounted(&f, ui).directory(commit)["enabled"], true);
    search();
    inspect_mounted(&f, ui);
    let current = latest(&f, ui, "query_directory");
    let late = projection(current.clone());
    f.send(
        ui,
        json!({"op":"directory","request_id":current["request_id"]}),
    );
    wait(|| latest(&f, ui, "query_directory")["request_id"] != current["request_id"]);
    let retry = latest(&f, ui, "query_directory");
    f.send(
        ui,
        json!({"op":"directory","request_id":retry["request_id"]}),
    );
    f.send(ui, late);
    let stale = inspect_mounted(&f, ui);
    assert_eq!(stale.directory(title)["text"], "Draft review title");
    assert_eq!(stale.directory(commit)["enabled"], false);
    control(&f, ui, commit);
    assert_eq!(f.frames_for(ui, "rename_session").count(), 0);
    assert_eq!(f.frames_for(ui, "control").count(), 0);
    control(&f, ui, "directory_query_retry");
    let recovery = latest(&f, ui, "query_directory");
    assert_ne!(recovery["request_id"], retry["request_id"]);
    f.send(ui, projection(recovery));
    let recovered = inspect_mounted(&f, ui);
    assert_eq!(
        recovered.directory(&format!("copy_dir:{id}"))["enabled"],
        true
    );
    assert_eq!(recovered.directory(fallback)["hidden"], true);
}

#[test]
fn daemon_inbox_bulk_confirmation_preserves_history_and_rejects_a_stale_clear() {
    let f = Fixture::new(json!({}));
    let caller = f.provider("delivered_unconfirmed");
    let mut relay = RelayLoop::new(&f);
    f.tool(
        "cito_listen",
        json!({"title":"Review","about":"Review"}),
        caller.clone(),
    );
    let send = |message: &str| {
        f.tool(
            "cito_send",
            json!({"to":"@self","message":message}),
            caller.clone(),
        );
    };
    send("First review");
    relay.until(|s| s.menu("open_activity")["accessibility_label"] == "Inbox, 1 unread");
    relay.control("open_activity");
    let ui = relay.ui;
    let menu = |title: &str| {
        f.send(
            ui,
            json!({"op":"test_directory_menu_command","id":"activity_list_actions","title":title}),
        );
        let sheet = inspect_mounted(&f, ui).directory("confirmation_sheet");
        assert_eq!(sheet["message_text"], format!("{title}?"));
        assert_eq!(
            sheet["alert_style"],
            if title == "Mark All Read" {
                "informational"
            } else {
                "warning"
            }
        );
        sheet["informative_text"].as_str().unwrap().to_owned()
    };
    let ready = |s: &Value| s.directory("activity_list_actions")["enabled"] == true;
    relay.until(ready);
    let first = f.rows("SELECT signal_id FROM local_signals");
    assert_eq!(first.len(), 1);
    assert!(menu("Mark All Read").contains("No history will be removed"));
    assert_eq!(f.frames_for(ui, "mark_activity_read").count(), 0);
    control(&f, ui, "confirmation_accept");
    inspect_mounted(&f, ui);
    relay.until(|s| s.menu("open_activity")["accessibility_label"] == "Inbox, 0 unread");
    assert_eq!(f.rows("SELECT signal_id FROM local_signals"), first);
    assert_eq!(
        f.frames_for(ui, "clear_activity_history_protected").count(),
        0
    );

    assert!(menu("Clear History").contains("Remove 1 local history record"));
    // Keep the reviewed projection mounted while the real producer adds a row.
    // Accept must carry the old token, and the daemon must leave both rows intact.
    send("Late review");
    wait(|| f.rows("SELECT signal_id FROM local_signals").len() == 2);
    control(&f, ui, "confirmation_accept");
    inspect_mounted(&f, ui);
    relay.until(|_| f.frames_for(ui, "clear_activity_history_protected").count() == 1);
    let (stale, _, rejection) = relay
        .results
        .iter()
        .find(|(action, _, _)| action["op"] == "clear_activity_history_protected")
        .unwrap();
    assert!(rejection["error"]
        .as_str()
        .unwrap()
        .starts_with("STALE_GENERATION:"));
    let stale_token = stale["activity_snapshot"].clone();
    let visible_rows = || f.rows("SELECT signal_id FROM local_signals WHERE activity_hidden=0");
    assert_eq!(visible_rows().len(), 2);
    let recovered = relay.until(ready);
    assert_eq!(
        recovered.directory("directory_warning_label")["text"],
        "Activity selection has changed. Confirm the updated selection."
    );
    assert!(menu("Clear History").contains("Remove 2 local history records"));
    control(&f, ui, "confirmation_accept");
    inspect_mounted(&f, ui);
    relay.until(|s| !ready(s) && visible_rows().is_empty());
    assert_eq!(
        f.rows("SELECT signal_id FROM local_signals WHERE activity_hidden=1")
            .len(),
        2
    );
    let (fresh, _, applied) = relay
        .results
        .iter()
        .rev()
        .find(|(action, _, _)| action["op"] == "clear_activity_history_protected")
        .unwrap();
    assert_ne!(fresh["activity_snapshot"], stale_token);
    assert_eq!(applied["committed"], true);
}

#[test]
fn daemon_inbox_bulk_leaves_disabled_hub_rows_unread_and_visible() {
    let work = Fixture::new(json!({}));
    let (_, port) = work.hub();
    let f = Fixture::new(json!({"default_hub":"local","hubs":{
        "local":{"url":"local://"}, "work":{"url":format!("http://127.0.0.1:{port}"),"authMode":"none"}
    }}));
    let caller = f.provider("delivered_unconfirmed");
    let mut relay = RelayLoop::new(&f);
    for hub in ["local", "work"] {
        f.tool(
            "cito_listen",
            json!({"hub":hub,"about":"Review"}),
            caller.clone(),
        );
        let sent = f.tool(
            "cito_send",
            json!({"to":format!("{hub}:@self"),"message":format!("Review on {hub}")}),
            caller.clone(),
        );
        assert_eq!(sent["ok"], true, "{sent}");
    }
    let rows =
        || f.rows("SELECT hub,acknowledged_at_ms,activity_hidden FROM local_signals ORDER BY hub");
    wait(|| rows().len() == 2);
    f.action_ok(json!({"op":"setup_toggle_hub","hub":"work","enabled":false}));
    relay.until(|s| s.menu("header").is_object());
    relay.control("open_activity");
    relay.control("act_filter:all");
    let summary =
        relay.until(|s| s.directory("directory_summary")["text"] == "2 messages · 2 unread");
    let list = summary.directory("activity_list_actions");
    assert_eq!(list["options"][0]["enabled"], true);
    assert_eq!(list["options"][1]["enabled"], false);
    let ui = relay.ui;
    f.send(ui, json!({"op":"test_directory_menu_command","id":"activity_list_actions","title":"Mark All Read"}));
    let sheet = inspect(&f, ui).directory("confirmation_sheet");
    assert_eq!(sheet["alert_style"], "informational");
    let detail = sheet["informative_text"].as_str().unwrap();
    assert!(
        detail.contains("Mark 1 unread") && detail.contains("Skipped: 1 unread"),
        "{detail}"
    );
    control(&f, ui, "confirmation_accept");
    let unavailable = relay.until(|s| {
        s.directory("directory_summary")["text"] == "2 messages · 1 unread"
            && s.directory("activity_list_actions")["enabled"] == false
    });
    let list = unavailable.directory("activity_list_actions");
    assert_eq!(list["options"][0]["enabled"], false);
    assert_eq!(list["options"][1]["enabled"], false);
    for help in [&list["tooltip"], &list["options"][0]["accessibility_help"]] {
        assert!(help.as_str().unwrap().contains("1 unread on inactive Hubs"));
        assert!(help
            .as_str()
            .unwrap()
            .contains("mark retained messages read individually"));
    }
    let help = &list["options"][1]["accessibility_help"];
    assert!(help
        .as_str()
        .unwrap()
        .contains("Select an active Hub or remove retained messages individually"));
    let guidance = "activity_history_help";
    let control_view = unavailable.directory(guidance);
    assert_eq!(control_view["accessibility_element"], true);
    assert_eq!(control_view["accessibility_role"], "AXButton");
    assert!(help
        .as_str()
        .unwrap()
        .ends_with(control_view["accessibility_help"].as_str().unwrap()));
    assert_eq!(control_view["hidden"], false);
    assert_eq!(control_view["can_become_key_view"], true);
    f.send(ui, json!({"op":"test_focus_field","id":"directory_table"}));
    assert!(
        (0..16).any(|_| {
            f.send(ui, json!({"op":"test_tab","surface":"directory"}));
            inspect_mounted(&f, ui).directory(guidance)["focused"] == true
        }),
        "History Help must be in the native key-view loop"
    );
    f.send(
        ui,
        json!({"op":"test_directory_key","key":"space","via":"responder"}),
    );
    assert_eq!(
        inspect(&f, ui).directory("details_text")["text"],
        control_view["accessibility_help"]
    );
    control(&f, ui, "details_done");
    let settled = rows();
    assert_eq!(settled[0]["hub"], "local");
    assert!(settled[0]["acknowledged_at_ms"].is_number());
    assert_eq!(settled[1]["hub"], "work");
    assert!(settled[1]["acknowledged_at_ms"].is_null());
    assert!(settled.iter().all(|row| row["activity_hidden"] == 0));

    relay.control("act_filter:unread");
    let selected =
        relay.until(|s| s.directory("directory_summary")["text"] == "1 message · 1 unread");
    let page = relay
        .frames
        .iter()
        .rev()
        .find(|frame| frame["op"] == "directory" && frame["activity_filter"] == "unread")
        .unwrap();
    assert_eq!(page["activity_offset"], 0);
    let retained = &page["activity"][0];
    assert_eq!(retained["hub"], "work");
    assert!(retained["row_generation"].is_string());
    let mark = format!(
        "mark_read_activity:{}",
        super::directory::received_key(retained)
    );
    assert_eq!(selected.directory(&mark)["enabled"], true);
    control(&f, ui, &mark);
    let ack = settlement::latest(&f, ui, "ack_signals");
    assert_eq!(ack["hub"], "work");
    assert_eq!(ack["signal_id"], retained["signal_id"]);
    assert_eq!(ack["expected_row_generation"], retained["row_generation"]);
    assert!(ack.get("ack_all").is_none());
    relay.until(|s| s.directory("directory_summary")["text"] == "0 messages · 0 unread");
    assert!(rows()[1]["acknowledged_at_ms"].is_number());
    assert_eq!(
        f.rows("SELECT hub FROM pending_hub_acks WHERE hub='work'"),
        [json!({"hub":"work"})]
    );
}

#[test]
fn daemon_inbox_reader_does_not_copy_across_an_authority_change_during_a_press() {
    let host = Fixture::new(json!({}));
    let (_, hub) = host.hub();
    let f = Fixture::new(
        json!({"default_hub":"work","hubs":{"local":{"url":"local://"},
        "work":{"url":format!("http://127.0.0.1:{hub}"),"authMode":"none"}}}),
    );
    let caller = f.provider("delivered_unconfirmed");
    let mut relay = RelayLoop::new(&f);
    f.tool(
        "cito_listen",
        json!({"hub":"work","about":"Review"}),
        caller.clone(),
    );
    f.tool(
        "cito_send",
        json!({"to":"work:@self","message":"Review ready"}),
        caller,
    );
    relay.until(|s| s.menu("open_activity")["accessibility_label"] == "Inbox, 1 unread");
    relay.control("open_activity");
    let rows = f.rows("SELECT hub,seq,signal_id FROM local_signals WHERE hub='work'");
    let identity = super::directory::received_key(&rows[0]);
    let row = format!("activity_row:{identity}");
    let copy = format!("reader_copy:{identity}");
    relay.until(|s| s.directory(&row)["hidden"] == false);
    relay.control(&row);
    let ui = relay.ui;
    f.send(ui, json!({"op":"test_clipboard","text":"Unchanged"}));
    assert_eq!(inspect_mounted(&f, ui).directory(&copy)["enabled"], true);

    f.action_ok(json!({"op":"setup_toggle_hub","hub":"work","enabled":false}));
    let changed = f.snapshot();
    assert!(!changed["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|hub| hub["name"] == "work"));
    f.send(
        ui,
        json!({"op":"test_tracked_row_press","id":copy,"refresh":changed}),
    );
    wait(|| f.output(ui, true).contains("tracked-row-release"));
    let revoked = inspect_mounted(&f, ui);
    assert_eq!(revoked["clipboard"], "Unchanged");
    assert_eq!(f.frames_for(ui, "copy_activity_message").count(), 0);
    assert_eq!(f.frames_for(ui, "ack_signals").count(), 0);
}

#[test]
fn daemon_inbox_reader_reaches_the_full_message_in_both_scroller_styles() {
    let f = Fixture::new(json!({}));
    let caller = f.provider("delivered_unconfirmed");
    f.recording_daemon();
    f.tool(
        "cito_listen",
        json!({"title":"Review","about":"Review"}),
        caller.clone(),
    );
    let tail = "TERMINAL-SENTINEL";
    let url = "https://id.example.com/review";
    let raw = format!(
        "**Review** `build`\n\n[Release notes]({url})\n\n{}\n\n{tail}",
        "- 更新已完成，请检查版本号和会话切换是否正常。\n".repeat(120)
    );
    f.tool("cito_send", json!({"to":"@self","message":raw}), caller);
    wait(|| !f.rows("SELECT signal_id FROM local_signals").is_empty());
    let ui = start(&f);
    f.send(ui, f.snapshot());
    f.send(
        ui,
        json!({"op":"test_open_panel","mode":"activity","width":1200}),
    );
    let page = f.action_ok(latest(&f, ui, "open_directory"));
    let item = &page["activity"][0];
    let parent = item["signal_id"].as_str().unwrap();
    let target = &item["from_scoped_id"];
    assert_eq!(item["message_truncated"], true);
    let excerpt = item["message"].as_str().unwrap();
    assert!(excerpt.len() <= 512, "{} UTF-8 bytes", excerpt.len());
    assert!(
        excerpt.contains(url),
        "The link is wholly inside the preview"
    );
    assert_eq!(item["unread"], true);
    let key = super::directory::received_key(item);
    let button = |action: &str| format!("{action}:{key}");
    f.send(ui, page.clone());
    let pending = inspect(&f, ui);
    assert_eq!(
        pending.directory(&button("expand_activity"))["enabled"],
        false
    );
    let preview = pending.directory("reader_text");
    assert!(preview["text"]
        .as_str()
        .unwrap()
        .ends_with("Loading the full message…"));
    assert!(!preview["text"].as_str().unwrap().contains(tail));
    assert!(preview["runs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|run| run["text"] == "Review" && run["bold"] == true));
    assert!(preview["runs"]
        .as_array()
        .unwrap()
        .iter()
        .all(|run| run["link"] == ""));
    let mut rejected = latest(&f, ui, "read_activity_message");
    rejected["activity_snapshot"] = json!("stale");
    assert_eq!(f.action(rejected.clone()).0, 400);
    let failure = || {
        ui_frames(&f)
            .into_iter()
            .find(|frame| frame["op"] == "error" && frame["request_id"] == rejected["request_id"])
    };
    wait(|| failure().is_some());
    f.send(ui, failure().unwrap());
    let expand = button("expand_activity");
    assert_eq!(inspect(&f, ui).directory(&expand)["enabled"], true);
    f.send(ui, json!({"op":"test_focus_field","id":expand}));
    assert_eq!(inspect(&f, ui).directory(&expand)["focused"], true);
    f.send(
        ui,
        json!({"op":"test_directory_key","key":"space","via":"responder"}),
    );
    let retry = latest(&f, ui, "read_activity_message");
    assert_ne!(retry["request_id"], rejected["request_id"]);
    let retrying = inspect(&f, ui);
    assert_eq!(retrying.directory(&expand)["enabled"], false);
    assert_eq!(retrying.directory(&button("reader_copy"))["focused"], true);
    let body = f.action_ok(retry);
    assert_eq!(body["message"], raw);
    f.send(ui, body);
    let full = inspect(&f, ui);
    assert_eq!(full.directory(&button("reader_copy"))["focused"], true);
    let reader = full.directory("reader_text");
    assert_eq!(reader["instance"], preview["instance"]);
    assert!(reader["text"]
        .as_str()
        .unwrap()
        .contains("Review build\n\nRelease notes\n\n• 更新"));
    assert!(reader["runs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|run| run["text"] == "Release notes" && run["link"] == url));
    assert!(full.directory(&button("expand_activity")).is_null());
    control(&f, ui, &button("reader_reply"));
    let draft = "Approved\nSecond line";
    f.send(ui, json!({"op":"test_composer_input","value":draft}));
    let editor = inspect(&f, ui)["field_editors"][0]["instance"]
        .as_str()
        .unwrap()
        .to_owned();
    for (style, native_style) in [("overlay", 1), ("legacy", 0)] {
        f.send(ui, json!({"op":"test_tile_scroll_views","style":style}));
        for width in [1200, 480, 1024, 736, 719, 736] {
            f.send(
                ui,
                json!({"op":"test_resize_panel","width":width,"height":440}),
            );
            f.send(
                ui,
                json!({"op":"test_scroll","id":"reader_body_scroll","offset":0}),
            );
            let top = inspect(&f, ui);
            let scroll = top.directory("reader_body_scroll");
            assert_eq!(scroll["scroller_style"], native_style);
            assert_eq!(scroll["scroll_required"], true);
            assert!(!top.directory("reader_text")["visible_text"]
                .as_str()
                .unwrap()
                .contains(tail));
            f.send(ui, json!({"op":"test_scroll","id":"reader_body_scroll","offset":scroll["document_height"]}));
            let bottom = inspect(&f, ui);
            let text = bottom.directory("reader_text");
            assert!(
                text["visible_text"].as_str().unwrap().ends_with(tail),
                "{style} at {width}"
            );
            assert_eq!(text["instance"], reader["instance"]);
            assert_eq!(bottom.directory("directory_panel")["width"], width);
            assert_eq!(bottom.directory("directory_scroll")["hidden"], width < 720);
            assert_eq!(bottom.directory("reader_back")["hidden"], width >= 720);
            assert_eq!(
                bottom["directory_selected_activity"],
                json!({"hub":"local","signal_id":parent})
            );
            assert_eq!(bottom["composer_reply_signal_id"], parent);
            assert_eq!(bottom.directory("composer_input")["text"], draft);
            assert_eq!(bottom["field_editors"][0]["id"], "composer_input");
            assert_eq!(bottom["field_editors"][0]["attached"], true);
            assert_eq!(bottom["field_editors"][0]["instance"], editor);
            assert!(bottom.directory(&button("reader_reply")).is_null());
            for id in [
                "composer_send".into(),
                button("reader_copy"),
                button("mark_read_activity"),
                button("reader_actions"),
            ] {
                let control = bottom.directory(&id);
                assert_eq!(control["enabled"], true, "{style} {width}: {id}");
                assert_eq!(
                    control["can_become_key_view"], true,
                    "{style} {width}: {id}"
                );
            }
            let actions = bottom.directory(&button("reader_actions"));
            let options = actions["options"]
                .as_array()
                .expect("native Message Actions menu");
            for title in ["Details…", "Remove…"] {
                assert!(
                    options
                        .iter()
                        .any(|option| option["title"] == title && option["enabled"] == true),
                    "{style} {width}: {title}: {options:?}"
                );
            }
            assert_eq!(options.len(), 2);
        }
    }
    control(&f, ui, &button("reader_copy"));
    let copied = inspect(&f, ui);
    assert_eq!(copied["clipboard"], raw);
    assert_eq!(copied.directory(&button("reader_copy"))["text"], "✓ Copied");
    assert_eq!(f.frames_for(ui, "copy_activity_message").count(), 0);
    f.send(ui, json!({"op":"test_menu_open"}));
    let menu = inspect_mounted(&f, ui);
    let address = &item["from_display_address"];
    let more = nodes(&menu["items"])
        .into_iter()
        .find(|view| {
            view["id"]
                .as_str()
                .is_some_and(|id| id.starts_with("more:"))
                && view.option("copy")["tooltip"] == *address
        })
        .expect("real sender’s Menu Copy Address action");
    pick(&f, ui, more["id"].as_str().unwrap(), "copy");
    let latest_copy = inspect_mounted(&f, ui);
    assert_eq!(&latest_copy["clipboard"], address);
    assert_eq!(
        latest_copy.directory(&button("reader_copy"))["text"],
        "Copy"
    );
    f.send(ui, json!({"op":"test_directory_menu_command","id":button("reader_actions"),"title":"Details…"}));
    assert!(inspect(&f, ui).directory("details_text")["text"]
        .as_str()
        .unwrap()
        .ends_with(&format!("\nOriginal message:\n{raw}")));
    control(&f, ui, "details_done");
    assert_eq!(f.frames_for(ui, "ack_signals").count(), 0);
    control(&f, ui, "composer_send");
    let reply = latest(&f, ui, "send_signal");
    assert_eq!(&reply["to"], target);
    assert_eq!(reply["in_reply_to"], format!("local:{parent}"));
    assert_eq!(reply["message"], draft);
    assert_eq!(f.action_ok(reply.clone())["committed"], true);
    let receipt = || {
        ui_frames(&f).into_iter().find(|frame| {
            frame["op"] == "composer_result" && frame["request_id"] == reply["request_id"]
        })
    };
    wait(|| receipt().is_some());
    f.send(ui, receipt().unwrap());
    let accepted = inspect(&f, ui);
    assert_eq!(accepted["composer_open"], false);
    assert_eq!(accepted.directory(&button("reader_reply"))["enabled"], true);
    assert_eq!(
        f.frames_for(ui, "ack_signals").count(),
        0,
        "The daemon already ACKed the reply"
    );
}

#[test]
fn scroller_style_retiles_expanded_oidc_while_composing() {
    assert_settings_retile("hubs", "settings_hub_url");
}

#[test]
fn scroller_style_retiles_channel_strata_and_inbox_while_composing() {
    assert_settings_retile("channels", "channel_field:channel:account");
}

fn assert_settings_retile(tab: &str, field: &str) {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["hubs"][0]["supports_workspace_scope"] = json!(true);
    cfg["hubs"][0]["human_can_set_scope"] = json!(true);
    cfg["hubs"][0]["human_listener_id"] = json!("c_alice");
    cfg["hubs"][0]["human_state_status"] = json!("current");
    open_settings(&f, p, &cfg, tab);
    if tab == "hubs" {
        control(&f, p, "open_add_hub");
        control(&f, p, "settings_hub_auth:oidc");
        control(&f, p, "manual_hub_oidc");
        f.send(p, json!({"op":"test_end_editing"}));
    } else {
        control(&f, p, "edit_hub_service:channel");
    }
    let number = |view: &Value, key: &str| view[key].as_f64().unwrap();
    let right = |view: &Value| number(view, "x") + number(view, "width");
    f.send(p, json!({"op":"test_tile_scroll_views","style":"overlay"}));
    f.send(p, json!({"op":"test_focus_field","id":field}));
    f.send(
        p,
        json!({"op":"test_clipboard","text":"http://example.com"}),
    );
    f.send(
        p,
        json!({"op":"test_settings_key","key":"command-v","via":"panel"}),
    );
    f.send(p, json!({"op":"test_editor_marked","value":"中"}));
    let before = inspect(&f, p);
    let editor = &before["field_editors"][0];
    assert_eq!(editor["id"], field);
    assert_eq!(editor["marked"], true);
    assert_eq!(editor["attached"], true);
    assert_eq!(editor["can_undo"], true);
    let scroll_id = format!("settings_{tab}_tab");
    let overlay = number(&before.settings(&scroll_id), "content_width");
    let rebuilds = super::lazy_rendering::render_state(&f, p)["settings_rebuilds"].clone();
    for (style, native_style, resize) in [
        ("legacy", 0, None),
        ("overlay", 1, None),
        ("overlay", 1, Some(overlay - 11.0)),
        ("overlay", 1, Some(overlay)),
    ] {
        if let Some(width) = resize {
            f.send(p, json!({"op":"test_resize_settings_scroll","width":width}));
        } else {
            f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
        }
        let after = inspect(&f, p);
        for key in [
            "id",
            "instance",
            "attached",
            "marked",
            "can_undo",
            "selection_location",
            "selection_length",
        ] {
            assert_eq!(
                after["field_editors"][0][key], editor[key],
                "{style}: {key}"
            );
        }
        let scroll = after.settings(&scroll_id);
        let width = number(&scroll, "content_width");
        assert_eq!(scroll["scroller_style"], native_style);
        if style == "legacy" {
            assert!(width < overlay);
        } else {
            assert_eq!(width, resize.unwrap_or(overlay));
        }
        assert_eq!(scroll["document_width"], width);
        let mounted_field = after.settings(field);
        assert_eq!(
            mounted_field["instance"],
            before.settings(field)["instance"]
        );
        let cards = if tab == "hubs" {
            ["add_hub_form", "host_hub_card"]
        } else {
            ["settings_channel:channel", "inbox_control_bar"]
        };
        for id in cards {
            assert_eq!(after.settings(id)["width"], width - 40.0, "{style}: {id}");
        }
        if tab == "hubs" {
            assert_eq!(mounted_field["width"], width - 222.0);
            for suffix in ["", "_label"] {
                let left = after.settings(&format!("settings_hub_client_id{suffix}"));
                let right_column = after.settings(&format!("settings_hub_redirect_port{suffix}"));
                let left_width = number(&left, "width");
                let right_width = number(&right_column, "width");
                assert!((left_width - right_width).abs() <= 1.0);
                assert_eq!(number(&right_column, "x") - right(&left), 8.0);
                assert_eq!(left_width + right_width, width - 76.0);
                assert_eq!(right(&right_column), width - 54.0);
            }
        } else {
            for id in ["stratum_hub:channel", "stratum_user:channel"] {
                let stratum = after.settings(id);
                assert_eq!(number(&stratum, "width"), width - 64.0, "{style}: {id}");
                let parent_x = if id.starts_with("stratum_hub:") {
                    0.0
                } else {
                    number(&after.settings("settings_channel:channel"), "x")
                };
                assert_eq!(parent_x + right(&stratum), width - 32.0);
            }
            assert_eq!(right(&mounted_field), width - 76.0);
            let toggle = after.settings("toggle_inbox");
            let scope = after.settings("scope:c_alice");
            assert_eq!(right(&toggle), width - 52.0);
            assert!(right(&scope) < number(&toggle, "x"));
            let inbox = after.settings("inbox_control_bar");
            let actions_left = inbox["children"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|view| {
                    view["hidden"] == false
                        && matches!(
                            view["id"].as_str(),
                            Some("toggle_inbox" | "scope:c_alice" | "edit_inbox_handle")
                        )
                })
                .map(|view| number(view, "x"))
                .reduce(f64::min)
                .unwrap();
            for id in ["inbox_control_title", "inbox_control_summary"] {
                let text = after.settings(id);
                assert_eq!(right(&text) + 8.0, actions_left, "{style}: {id}");
            }
        }
    }
    assert_eq!(
        super::lazy_rendering::render_state(&f, p)["settings_rebuilds"],
        rebuilds
    );
}

#[test]
fn main_menu_key_equivalents_reach_the_key_windows_appkit_responder_chain() {
    let (f, p) = ui_fixture();
    open_settings(&f, p, &settings(), "apps");
    f.send(
        p,
        json!({"op":"test_main_menu_shortcuts","replacement":"Replacement"}),
    );
    let snapshot = inspect_unchecked(&f, p, None);
    let output = f.output(p, true);
    assert_eq!(
        output
            .lines()
            .filter_map(|line| line.strip_prefix("cito-ui: main-menu-key "))
            .collect::<Vec<_>>(),
        [
            "a true true 8 Original",
            "c true true 8 Original",
            "v true true 0 Replacement",
            "z true true 8 Original",
            "w true true -1 Original"
        ]
    );
    assert_eq!(snapshot["settings_open"], false);
}

#[test]
fn failed_state_and_directory_receipts_route_errors_before_projection_guards() {
    let (f, p) = ui_fixture();
    let mut frame = state_with_settings(settings());
    frame["settings"]["hubs"][0]["human_state_status"] = json!("current");
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");
    {
        let operation = "human_inbox_update";
        control(&f, p, "toggle_inbox");
        let request = latest(&f, p, operation);
        send_ui_fixture(
            &f,
            p,
            json!({"op":"state","ok":false,"source_op":operation,"request_id":request["request_id"],"error":"Mutation failed"}),
        );
        let s = inspect(&f, p);
        assert_eq!(s["pending_controls"], json!([]));
        let label = s.settings("settings_error_label");
        assert_eq!(label["text"], "Mutation failed");
        assert_eq!(label["wraps"], true);
        assert_eq!(label["maximum_lines"], 2);
        assert_eq!(label["height"], 15);
    }
    control(&f, p, "toggle_inbox");
    let request = latest(&f, p, "human_inbox_update");
    let long =
        "This change could not be saved. Check the connection to the Hub and try again.".repeat(2);
    f.send(p, json!({"op":"state","ok":false,"source_op":"human_inbox_update","request_id":request["request_id"],"error":long}));
    let wrapped = inspect(&f, p);
    let label = wrapped.settings("settings_error_label");
    assert_eq!(label["text"], long);
    assert_eq!(label["height"], 30, "{label}");
    let banner = wrapped.settings("settings_error_banner");
    assert!(label["y"].as_i64().unwrap() >= 0);
    assert!(label["y"].as_i64().unwrap() + 30 <= banner["height"].as_i64().unwrap());
    control(&f, p, "open_directory");
    for (index, (op, source)) in [
        ("directory", "open_directory"),
        ("error", "directory"),
        ("directory", "directory"),
        ("directory", ""),
    ]
    .into_iter()
    .enumerate()
    {
        let query = if index == 0 {
            latest(&f, p, "open_directory")
        } else {
            control(&f, p, "directory_query_retry");
            latest(&f, p, "query_directory")
        };
        let error = format!("Directory unavailable: {op}/{source}");
        let mut receipt =
            json!({"op":op,"ok":false,"request_id":query["request_id"],"error":error});
        if !source.is_empty() {
            receipt["source_op"] = json!(source);
        }
        f.send(p, receipt);
        let s = inspect(&f, p);
        let warning = s.directory("directory_warning_label");
        assert_eq!(warning["hidden"], false);
        assert_eq!(
            warning["text"],
            "Cannot refresh Directory. Previous results are stale."
        );
        assert_eq!(warning["tooltip"], error);
        assert_eq!(
            s.settings("settings_error_label")["text"],
            long,
            "Directory failures must not replace the Settings banner"
        );
    }

    // Stop All now belongs to the device menu, and requires a complete stop snapshot.
    let caller = f.provider("delivered");
    f.daemon(&[]);
    f.tool("cito_listen", json!({"about":"Review"}), caller);
    let ui = start(&f);
    f.send(ui, f.snapshot());
    super::menu::open_local_stop_sheet(&f, ui);
    control(&f, ui, "confirmation_accept");
    let stop = latest(&f, ui, "unlisten_all");
    f.send(ui, json!({"op":"state","ok":false,"source_op":"unlisten_all","request_id":stop["request_id"],"error":"Mutation failed"}));
    let failed = inspect(&f, ui);
    assert_eq!(failed["pending_controls"], json!([]));
    let banner = failed.menu("menu_error_row");
    let label = &banner["children"][0];
    assert_eq!(label["text"], "Mutation failed");
    assert_eq!(label["wraps"], true);
    assert_eq!(label["height"], 14);
    assert!(failed.settings("settings_error_label").is_null());
}

#[test]
fn partial_settings_keep_channels_and_actions_use_saved_values_and_drafts() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    let mut cfg = settings();
    let channel = &mut cfg["channels"][0];
    channel["configured"] = json!(true);
    channel["status"] = json!("ready");
    channel["warning"] = json!(true);
    channel["fields"][1]["value"] = json!("saved-account");
    channel["fields"].as_array_mut().unwrap().push(json!({
        "key":"gateway", "scope":"hub", "label":"Gateway", "type":"string",
        "required":false, "placeholder":"Gateway", "value":"saved-gateway", "configured":true
    }));
    frame["settings"] = cfg.clone();
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");
    cfg.as_object_mut().unwrap().remove("channels");
    f.send(p, json!({"op":"settings","settings":cfg}));
    let s = inspect(&f, p);
    assert_eq!(s.settings("test_channel:channel")["enabled"], true);
    control(&f, p, "test_channel:channel");
    inspect(&f, p);
    let action = f.frames_for(p, "channel_test").next_back().unwrap();
    assert_eq!(
        action["values"],
        json!({"account":"saved-account","gateway":"saved-gateway"})
    );
    f.send(p, json!({"op":"channel_test_result","request_id":action["request_id"],"channel_id":"channel","ok":true}));
    control(&f, p, "edit_user_channel:channel");
    f.send(p, json!({"op":"test_settings_input","id":"channel_field:channel:account","value":"draft-account"}));
    control(&f, p, "test_channel:channel");
    inspect(&f, p);
    let action = f.frames_for(p, "channel_test").next_back().unwrap();
    assert_eq!(
        action["values"],
        json!({"account":"draft-account","gateway":"saved-gateway"})
    );
    super::settings_channels::channel_menu(&f, p, "more_channel:channel", "Unpair");
    control(&f, p, "confirmation_accept");
    let s = inspect(&f, p);
    let action = f.frames_for(p, "channel_unpair").next_back().unwrap();
    assert_eq!(s["pending_channel_resets"], json!([action["request_id"]]));
    f.send(
        p,
        json!({"op":"error","request_id":action["request_id"],"error":"Try again"}),
    );
    let s = inspect(&f, p);
    assert_eq!(s["pending_channel_resets"], json!([]));
    assert_eq!(
        s.settings("channel_field:channel:account")["text"],
        "draft-account"
    );
}

#[test]
fn daemon_oidc_sign_in_rejection_stays_with_the_origin_after_switching_hubs() {
    let f = Fixture::new(json!({}));
    let browser = super::oidc_settlement::install_delayed_role_denied_sign_in(&f);
    let mut cycle = ClosedLoop::with_env(&f, &[("CITO_BROWSER_BIN", browser.to_str().unwrap())]);
    cycle.until(|s| {
        s.menu("other_hub_attention:work")["enabled"] == true
            || s.menu("login:work")["enabled"] == true
    });
    if cycle.inspect().menu("login:work").is_null() {
        cycle.pick("menu_hub_picker", "work");
    }
    cycle.until(|s| s.menu("login:work")["text"] == "Sign In…");
    cycle.control("login:work");
    wait(|| f.home.join("browser-invocations").exists());
    cycle.control("open_settings");
    cycle.control("settings_tab:channels");
    let pending = cycle.until(|s| s.settings("sign_in_inbox")["text"] == "Signing In…");
    assert_eq!(pending.menu("login:work")["enabled"], false);
    assert_eq!(pending.settings("sign_in_inbox")["enabled"], false);
    cycle.control("sign_in_inbox");
    cycle.pick("channel_hub_picker", "local");
    // Settings closed the popover. Only a mounted picker follows slot replacements
    // between inspection and selection, even when the readiness text is unchanged.
    cycle.send_command(json!({"op":"test_menu_open"}));
    cycle.until(|s| s["popover_shown"] == true);
    cycle.pick("menu_hub_picker", "local");
    let away = cycle.inspect();
    assert_eq!(away["settings_channel_hub"], "local");
    assert_eq!(away.menu("menu_hub_picker")["selected_id"], "local");
    assert!(away.settings("sign_in_inbox").is_null());
    assert_ne!(away["pending_controls"], json!([]));

    fs::write(f.home.join("complete-sign-in"), "").unwrap();
    // Credential publication can settle before the new slot reports Hub authorization.
    let settled = cycle.until(|s| {
        s["pending_controls"] == json!([])
            && s.menu("other_hub_attention:work")["text"] == "work · Account lacks required role"
    });
    assert_eq!(settled["popover_shown"], true);
    assert_eq!(settled.menu("menu_hub_picker")["selected_id"], "local");
    assert_eq!(settled["settings_channel_hub"], "local");
    assert!(settled.menu("menu_error_row").is_null());
    assert!(settled.settings("settings_error_banner").is_null());
    cycle.pick("menu_hub_picker", "work");
    assert_eq!(
        cycle.inspect().menu("menu_hub_picker")["selected_id"],
        "work"
    );
    cycle.pick("channel_hub_picker", "work");
    let origin = cycle.until(|s| {
        s.menu("hub_error:work")["text"] == "work · Account lacks required role"
            && s.settings("sign_in_inbox")["text"] == "Switch Account"
    });
    assert_eq!(origin.menu("login:work")["text"], "Switch Account");
    assert_eq!(origin.menu("login:work")["enabled"], true);
    assert_eq!(
        fs::read_to_string(f.home.join("browser-invocations")).unwrap(),
        "opened\n"
    );
}

#[test]
fn daemon_late_sign_in_rejection_cannot_settle_the_pending_retry() {
    let mut f = Fixture::new(json!({}));
    super::oidc_settlement::install_delayed_role_denied_sign_in(&f);
    f.env.insert("CITO_UI_RECEIPT_TIMEOUT".into(), "2".into());
    f.recording_daemon();
    let ui = start(&f);
    let initial = f.snapshot();
    f.send(ui, initial);
    f.send(ui, json!({"op":"test_menu_open"}));
    pick(&f, ui, "menu_hub_picker", "work");
    assert_eq!(inspect_mounted(&f, ui).menu("login:work")["enabled"], true);
    let attempt = || {
        control(&f, ui, "login:work");
        latest(&f, ui, "hub_action")
    };
    let first = attempt();
    // The UI retains the reviewed Hub until the state projection is delivered.
    // Both actual requests reach a daemon that has already removed that Hub.
    f.action_ok(json!({"op":"setup_remove_hub","hub":"work"}));
    let reject = |action: &Value| {
        let (status, body) = f.action(action.clone());
        assert_eq!(status, 400, "{body}");
        let find = || {
            ui_frames(&f).into_iter().find(|frame| {
                frame["op"] == "error"
                    && frame["source_op"] == "hub_action"
                    && frame["request_id"] == action["request_id"]
            })
        };
        wait(|| find().is_some());
        find().unwrap()
    };
    let late = reject(&first);
    wait(|| inspect_mounted(&f, ui)["pending_controls"] == json!([]));
    let second = attempt();
    assert_ne!(first["request_id"], second["request_id"]);
    f.send(ui, late);
    let pending = inspect_mounted(&f, ui);
    assert_eq!(pending["pending_controls"], json!([second["request_id"]]));
    assert_eq!(pending.menu("login:work")["enabled"], false);
    assert!(pending.menu("menu_error_row").is_null());
    f.send(ui, reject(&second));
    let settled = inspect_mounted(&f, ui);
    assert_eq!(settled["pending_controls"], json!([]));
    assert_eq!(settled["popover_shown"], true);
    assert_eq!(settled.menu("login:work")["enabled"], true);
    assert!(!settled.menu("menu_recovery_error:work").is_null());
}

#[test]
fn daemon_menu_keeps_entrances_while_exact_ack_clears_the_badge() {
    let remote = Fixture::new(json!({}));
    let (_, port) = remote.hub();
    let f = Fixture::new(
        json!({"default_hub":"local","hubs":{"local":{"url":"local://"},
        "work":{"url":format!("http://127.0.0.1:{port}"),"autoListen":false}}}),
    );
    let caller = f.provider("delivered_unconfirmed");
    let mut cycle = ClosedLoop::new(&f);
    cycle.until(|s| s.menu("menu_hub_picker").option("work").is_object());
    cycle.send_command(json!({"op":"test_menu_open"}));
    let initial = cycle.until(|s| s["popover_shown"] == true && s["unread_count"] == 0);
    let check = |s: &Value, count: u64, badge: &str| {
        assert_eq!(s["unread_count"], count);
        assert_eq!(s.menu("activity_unread_badge")["hidden"], count == 0);
        assert_eq!(s.menu("activity_unread_badge")["text"], badge);
        assert_eq!(
            s.menu("open_activity")["accessibility_label"],
            format!("Inbox, {count} unread")
        );
        for id in ["open_activity", "open_directory", "open_settings"] {
            assert!(initial.menu(id)["instance"].is_string());
            assert_eq!(s.menu(id)["instance"], initial.menu(id)["instance"], "{id}");
        }
    };
    check(&initial, 0, "");
    let delivery = f.tool(
        "cito_send",
        json!({"hub":"local","to":"@self","message":"Review ready"}),
        caller,
    );
    let scoped = delivery["signal_id"].as_str().unwrap();
    assert!(scoped.starts_with("local:"));
    let unread = cycle.until(|s| s["unread_count"] == 1);
    check(&unread, 1, "1");
    // An explicit Hub pairs with an opaque raw ID, not an MCP qualified reference.
    f.action_ok(json!({"op":"ack_signals","hub":"local","signal_id":scoped}));
    assert_eq!(f.snapshot()["unread_count"], 1);
    f.action_ok(json!({"op":"ack_signals","signal_ids":[scoped]}));
    assert_eq!(f.snapshot()["unread_count"], 0);
    check(&cycle.until(|s| s["unread_count"] == 0), 0, "");
}

#[test]
fn daemon_unread_projection_keeps_exact_accessibility_counts_while_hovered() {
    let f = Fixture::new(json!({}));
    let caller = f.provider("delivered_unconfirmed");
    let mut cycle = ClosedLoop::new(&f);
    cycle.until(|s| s.menu("header_subtitle")["text"] == "Personal inbox active");
    cycle.send_command(json!({"op":"test_menu_open"}));
    let id = "open_activity";
    cycle.send_command(json!({"op":"test_hover","id":id,"hovered":true}));
    let initial = cycle.until(|s| s.menu(id)["hovered"] == true);
    assert_eq!(initial.menu(id)["accessibility_label"], "Inbox, 0 unread");
    assert_eq!(initial.menu("activity_unread_badge")["hidden"], true);

    let delivery = f.tool(
        "cito_send",
        json!({"to":"@self","message":"Review ready"}),
        caller,
    );
    assert_eq!(delivery["ok"], true);
    let first = cycle.until(|s| s["unread_count"] == 1);
    assert_eq!(first.menu(id)["accessibility_label"], "Inbox, 1 unread");
    assert_eq!(first.menu("activity_unread_badge")["text"], "1");
    assert_eq!(first.menu(id)["instance"], initial.menu(id)["instance"]);

    let db = f.db("state.sqlite");
    let expires = cito_native::plugins::now_ms() + 120_000;
    let mut previous = 1;
    for (count, badge) in [(99, "99"), (100, "99+")] {
        // Seed the larger batches at the durable input; the daemon still owns
        // aggregation, scheduling and AppKit delivery.
        db.execute("WITH RECURSIVE deliveries(n) AS (SELECT ? UNION ALL SELECT n+1 FROM deliveries WHERE n<?) INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,hub_url,principal_id) SELECT hub,'unread-'||n,listener_id,1000+n,1,'bob','desktop','Review','Ready','now',?,'RECEIVED',hub_url,principal_id FROM local_listeners CROSS JOIN deliveries WHERE hub='local' AND harness='human' AND status='ACTIVE'", &[json!(previous + 1),json!(count),json!(expires)]).unwrap();
        let view = cycle.until(|s| s["unread_count"] == count);
        assert_eq!(
            view.menu(id)["accessibility_label"],
            format!("Inbox, {count} unread")
        );
        assert_eq!(view.menu("activity_unread_badge")["text"], badge);
        assert_eq!(view.menu(id)["instance"], initial.menu(id)["instance"]);
        previous = count;
    }
    cycle.send_command(json!({"op":"test_hover_exit"}));
    let settled = cycle.until(|s| s.menu(id)["hovered"] == false);
    assert_eq!(settled.menu(id)["instance"], initial.menu(id)["instance"]);
    assert_eq!(settled.menu(id)["accessibility_label"], "Inbox, 100 unread");
}

#[test]
fn pin_stop_and_auto_listen_settle_through_the_real_daemon_with_semantic_a() {
    let f = Fixture::new(json!({}));
    let meta = f.provider("delivered");
    let mut cycle = RelayLoop::new(&f);
    f.tool(
        "cito_listen",
        json!({"about":"Lifecycle check"}),
        meta.clone(),
    );
    let auto = "fleet_device_auto:this_mac";
    let s = cycle.until(super::menu::local_stop_available);
    let more_id = nodes(&s["items"])
        .into_iter()
        .find_map(|n| {
            n["id"]
                .as_str()
                .filter(|id| id.starts_with("more:"))
                .map(str::to_owned)
        })
        .unwrap();
    let stop_id = more_id.replacen("more:", "stop:", 1);
    let session_id = more_id.replacen("more:", "session:", 1);
    assert!(s.menu(&stop_id).is_null());
    assert_eq!(s.menu(&more_id).option("stop")["title"], "Stop");
    assert_eq!(s.menu(auto)["text"], "Auto: Off");
    assert_eq!(s.menu(&more_id).option("pin")["title"], "Unpin");
    let marker = more_id.replacen("more:", "session_pinned:", 1);
    assert!(s.menu(&marker).is_null());
    let pin_title = |s: &Value| s.menu(&more_id).option("pin")["title"].clone();

    cycle.control(auto);
    let s = cycle.until(|s| pin_title(s) == "Unpin" && s.menu(&marker).is_object());
    assert_eq!(s.menu(auto)["text"], "Auto: On");
    assert!(s.menu(auto)["tooltip"]
        .as_str()
        .unwrap()
        .contains("keeps pinned sessions listening"));
    cycle.control(auto);
    let s = cycle.until(|s| s.menu(auto)["text"] == "Auto: Off");
    assert!(
        !s.menu(&session_id).is_null(),
        "Turning Auto-Listen off preserves pinned listeners"
    );
    assert_eq!(pin_title(&s), "Unpin");
    assert!(s.menu(&marker).is_null());

    cycle.control(auto);
    cycle.until(|s| pin_title(s) == "Unpin" && s.menu(&marker).is_object());
    pick(&f, cycle.ui, &more_id, "pin");
    cycle.until(|s| pin_title(s) == "Pin");
    assert!(cycle
        .results
        .iter()
        .any(|(a, status, _)| a["op"] == "set_listen_mode"
            && a["listen_mode"] == "auto"
            && *status == 200));
    pick(&f, cycle.ui, &more_id, "pin");
    cycle.until(|s| pin_title(s) == "Unpin");
    pick(&f, cycle.ui, &more_id, "pin");
    cycle.until(|s| pin_title(s) == "Pin");
    cycle.control(auto);
    cycle.until(|s| s.menu(&session_id).is_null() && s.menu(auto)["text"] == "Auto: Off");

    f.tool("cito_listen", json!({"about":"Stop only me"}), meta.clone());
    let s = cycle.until(|s| !s.menu(&session_id).is_null());
    assert!(
        s.menu(&stop_id).is_null(),
        "Re-listening does not restore the action strip"
    );
    cycle.control(auto);
    cycle.until(|s| pin_title(s) == "Unpin" && s.menu(&marker).is_object());
    pick(&f, cycle.ui, &more_id, "stop");
    let s = cycle.until(|s| s.menu(&session_id).is_null());
    assert_eq!(s.menu(auto)["text"], "Auto: On");
    assert_eq!(f.snapshot()["hubs"][0]["auto_listen"], true);

    f.tool("cito_listen", json!({"about":"Stop all agents"}), meta);
    cycle.until(|s| super::menu::local_stop_available(s) && s.menu(&session_id).is_object());
    super::menu::open_local_stop_sheet(&f, cycle.ui);
    cycle.control("confirmation_accept");
    cycle.until(|s| s.menu(&session_id).is_null() && s.menu(auto)["text"] == "Auto: Off");
    assert_eq!(f.snapshot()["hubs"][0]["auto_listen"], false);
    let (status, _) = f.action(json!({"op":"unlisten_all","hub":"local"}));
    assert_eq!(
        status, 200,
        "Bulk stop remains idempotent with no active agents"
    );
}

#[test]
fn inbox_summary_truncates_while_channel_diagnostics_wrap_without_displacing_controls() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["hubs"][0]["human_state_status"] = json!("current");
    cfg["hubs"][0]["attachments"] = json!((0..8).map(|index| json!({
        "channel_id":format!("channel-{index}"),"location":"hub",
        "display_name":format!("Alerts for the engineering workgroup {index}"),"availability":"ACTIVE","is_local":false
    })).collect::<Vec<_>>());
    let detail =
        "Please check the account and review the delivery settings before trying again. ".repeat(4);
    send_ui_fixture(&f, p, state_with_settings(cfg.clone()));
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");
    let ready = inspect_as(&f, p, Some("dark"));
    assert_eq!(ready.settings("inbox_control_bar")["height"], 50);
    assert_eq!(
        ready.settings("settings_channels_tab")["scroll_required"],
        false
    );
    let ack = ready.settings("inbox_ack_on_delivery");
    let title = "Mark read when delivered to an external channel";
    assert_eq!(ack["native_button"], true);
    assert_eq!(ack["hidden"], false);
    assert_eq!(ack["accessibility_role"], "AXCheckBox");
    assert_eq!(ack["accessibility_label"], title);
    assert_eq!(ack["text"], title);
    assert_eq!(
        ack["tooltip"],
        "Mark an inbox message read after all eligible external deliveries settle and at least one succeeds. This does not mark earlier messages read."
    );
    cfg["channels"][0]["warning"] = json!(true);
    cfg["channels"][0]["detail"] = json!(detail.trim());
    send_ui_fixture(&f, p, state_with_settings(cfg));
    for appearance in ["light", "dark"] {
        let s = inspect_as(&f, p, Some(appearance));
        let bar = s.settings("inbox_control_bar");
        let height = bar["height"].as_f64().unwrap();
        let action = s.settings("toggle_inbox");
        let summary = s.settings("inbox_control_summary");
        assert_eq!(height, 50.0);
        assert_eq!(
            action["y"].as_f64().unwrap(),
            (height - action["height"].as_f64().unwrap()) / 2.0
        );
        assert_eq!(summary["wraps"], false);
        assert_eq!(summary["maximum_lines"], 1);
        assert!(summary["tooltip"].as_str().unwrap().contains("workgroup 7"));
        assert_eq!(
            s.settings("channel_hub_picker")["window_y"],
            ready.settings("channel_hub_picker")["window_y"]
        );
        let diagnostic = s.settings("settings_channel_detail:channel");
        assert_eq!(diagnostic["wraps"], true);
        assert!(diagnostic["height"].as_f64().unwrap() > 24.0);
        assert_eq!(diagnostic["text"], detail.trim());
    }
}

#[test]
fn ink_oracle_rejects_bad_label_geometry_at_an_unchanged_frame_center() {
    let (f, p) = ui_fixture();
    super::settlement::open_settings(&f, p, &settings(), "apps");
    let id = "global_shortcut_status";
    let baseline = inspect(&f, p).settings(id);
    assert_eq!(baseline["height"], 14);
    let changed = inspect_frame(
        &f,
        p,
        json!({"op":"test_inspect_label_height","id":id,"height":21}),
    );
    let center =
        |node: &Value| node["y"].as_f64().unwrap() + node["height"].as_f64().unwrap() / 2.0;
    assert_eq!(center(&changed.settings(id)), center(&baseline));
    assert!(changed["non_anchored_action_bars"].as_array().unwrap().iter().any(|issue| {
        issue.as_str().unwrap().starts_with("global_shortcut_row > global_shortcut_status / Global Shortcut: rendered centers")
    }), "{}", changed["non_anchored_action_bars"]);
    for height in [0, 11] {
        let crushed = inspect_frame(
            &f,
            p,
            json!({"op":"test_inspect_label_height","id":id,"height":height}),
        );
        assert!(crushed["clipped_views"].as_array().unwrap().iter().any(|issue| {
            issue.as_str().is_some_and(|s| s.starts_with("global_shortcut_row > global_shortcut_status: zero-area or crushed view"))
        }), "{}", crushed["clipped_views"]);
    }
    let restored = inspect_mounted(&f, p).settings(id);
    assert_eq!(restored["instance"], baseline["instance"]);
    assert_eq!(restored["y"], baseline["y"]);
    assert_eq!(restored["height"], baseline["height"]);

    f.send(p, json!({"op":"test_resize_settings_scroll","width":480}));
    control(&f, p, "record_global_shortcut");
    f.send(p, json!({"op":"test_key_event","surface":"settings","character":"k","key_code":40,"modifiers":["command"]}));
    let snapshot = inspect(&f, p);
    let wrapped = snapshot.settings(id);
    assert_eq!(wrapped["height"], 42, "{wrapped}");
    assert_eq!(snapshot.settings("global_shortcut_row")["height"], 42);
    assert_eq!(wrapped["maximum_lines"], 0);
    assert_eq!(wrapped["truncates_last_visible_line"], false);
    assert_eq!(wrapped["tooltip"], wrapped["text"]);
    let clipped = inspect_frame(
        &f,
        p,
        json!({"op":"test_inspect_label_height","id":id,"height":13}),
    );
    assert_eq!(center(&clipped.settings(id)), center(&wrapped));
    assert_eq!(clipped["truncated_labels"], json!([id]));
    let restored = inspect(&f, p).settings(id);
    assert_eq!(restored["y"], wrapped["y"]);
    assert_eq!(restored["height"], wrapped["height"]);
}

#[test]
fn oracle_detects_fixed_height_native_field_clipping_above_the_crush_threshold() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    f.send(p, json!({"op":"test_menu_open"}));
    pick(&f, p, "more:personal:repo-abcdefghijkl", "rename");
    let id = "rename_field:personal:repo-abcdefghijkl";
    let before = inspect_mounted(&f, p);
    assert_snapshot_clean(&before);
    let field = before.menu(id);
    let line = field["line_height"].as_f64().expect("native rename field");
    assert!(field["drawing_height"].as_f64().unwrap() >= line);
    assert!(field["height"].as_f64().unwrap() > line);

    // The frame is still nonempty and above the generic 12pt crush threshold.
    // Only the native cell's drawing rect is too small for its single line.
    let height = 13;
    let clipped = inspect_frame(
        &f,
        p,
        json!({"op":"test_inspect_label_height","surface":"menu","id":id,"height":height}),
    );
    let short = clipped.menu(id);
    assert_eq!(short["height"], height);
    assert_eq!(short["instance"], field["instance"]);
    assert_eq!(short["width"], field["width"]);
    assert!(short["drawing_height"].as_f64().unwrap() < line);
    assert!(
        clipped["clipped_views"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| {
                issue
                    .as_str()
                    .unwrap()
                    .starts_with(&format!("{id}: cell clips single-line text"))
            }),
        "{}",
        clipped["clipped_views"]
    );

    let after = inspect_mounted(&f, p);
    assert_snapshot_clean(&after);
    let restored = after.menu(id);
    for key in [
        "instance",
        "text",
        "x",
        "y",
        "width",
        "height",
        "drawing_height",
        "enabled",
    ] {
        assert_eq!(restored[key], field[key], "{id}: {key}");
    }
}

#[test]
fn add_hub_errors_wrap_below_fields_and_above_actions() {
    let (f, p) = ui_fixture();
    let frame = state_with_settings(settings());
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:hubs");
    control(&f, p, "open_add_hub");
    super::settlement::input(&f, p, "settings_hub_name", "studio");
    super::settlement::input(&f, p, "settings_hub_url", "https://hub.example.com");
    control(&f, p, "submit_add_hub");
    let submitted = latest(&f, p, "setup_save_hub");
    let clean =
        "The Hub is unavailable. Check its address and network connection before trying again. "
            .repeat(3);
    send_ui_fixture(
        &f,
        p,
        json!({"op":"error","source_op":"setup_save_hub","request_id":submitted["request_id"],"error":format!("10071: {clean}")}),
    );
    let editing = inspect(&f, p);
    assert_eq!(editing["field_editors"][0]["id"], "settings_hub_url");
    assert_eq!(editing["settings_rebuild_deferred"], true);
    let inline = editing.settings("add_hub_error");
    assert_eq!(inline["tooltip"], clean.trim());
    assert_eq!(inline["text"], clean.trim());
    assert_eq!(inline["maximum_lines"], 0);
    let form = editing.settings("add_hub_form");
    assert!(inline["y"].as_i64().unwrap() >= 0);
    assert!(
        inline["y"].as_i64().unwrap() + inline["height"].as_i64().unwrap()
            <= form["height"].as_i64().unwrap()
    );
    f.send(p, json!({"op":"test_end_editing"}));
    for appearance in ["light", "dark"] {
        let s = inspect_as(&f, p, Some(appearance));
        let error = s.settings("add_hub_error");
        assert_eq!(error["text"], clean.trim());
        assert_eq!(error["tooltip"], clean.trim());
        assert_eq!(
            error["width"].as_f64().unwrap(),
            s.settings("add_hub_form")["width"].as_f64().unwrap() - 28.0
        );
        assert!(error["height"].as_f64().unwrap() >= 26.0);
        let submit = s.settings("submit_add_hub");
        assert!(
            submit["y"].as_f64().unwrap() + submit["height"].as_f64().unwrap()
                <= error["y"].as_f64().unwrap()
        );
    }
}

#[test]
fn menu_rail_keeps_fixed_controls_and_drives_nested_visibility() {
    for (style, raw_style, from, to, title) in [
        ("overlay", 1, "self", "workspace", "Everyone"),
        ("legacy", 0, "workspace", "self", "Only Me"),
    ] {
        let (f, p) = ui_fixture();
        let mut frame = state();
        frame["listeners"][0]["scope"] = json!(from);
        let name = "A long device hostname ".repeat(12).trim().to_owned();
        let mut remote = peer("long-host");
        remote["host_id"] = json!("long-host");
        remote["host_name"] = json!(name);
        remote["is_self_principal"] = json!(true);
        frame["remote_fleet_fixture"] = json!([remote]);
        send_ui_fixture(&f, p, frame.clone());
        f.send(p, json!({"op":"test_menu_open"}));
        f.send(
            p,
            json!({"op":"test_tile_scroll_views","surface":"menu","style":style}),
        );
        let width = |view: &Value, key: &str| view[key].as_f64().unwrap();
        for appearance in ["light", "dark"] {
            let screen = inspect_as(&f, p, Some(appearance));
            assert_eq!(screen["menu_scroll"]["width"], 340);
            assert_eq!(screen["menu_scroll"]["scroller_style"], raw_style);
            let label = screen.menu("fleet_device_name:long-host");
            assert_eq!(label["tooltip"], name);
            assert!(width(&label, "label_measured_width") > width(&label, "label_width"));
            let mut right = width(&label, "x") + width(&label, "width");
            for control in ["count", "status", "auto", "options"] {
                let view = screen.menu(&format!("fleet_device_{control}:long-host"));
                assert!(width(&view, "x") > right, "{style} {appearance} {control}");
                if control != "options" {
                    assert!(width(&view, "label_measured_width") <= width(&view, "label_width"));
                }
                right = width(&view, "x") + width(&view, "width");
            }
            assert_eq!(right, 328.0);
        }
        let mut reached = false;
        for _ in 0..20 {
            f.send(p, json!({"op":"test_tab","surface":"menu"}));
            if inspect_mounted(&f, p)["menu_responder"] == "fleet_device_picker" {
                reached = true;
                break;
            }
        }
        assert!(
            reached,
            "Device picker not in the native key loop ({style})"
        );
        let visibility = inspect(&f, p).menu(SESSION_MORE).option("Visibility");
        for (id, label) in [("self", "Only Me"), ("workspace", "Everyone")] {
            let choice = visibility.option(id);
            assert_eq!(choice["title"], label);
            assert_eq!(choice["state"], i32::from(id == from));
        }
        f.send(
            p,
            json!({"op":"test_menu_command","id":SESSION_MORE,"path":["Visibility",title]}),
        );
        let change = latest(&f, p, "set_scope");
        assert_eq!(change["scope"], to);
        assert_eq!(change["listener_id"], frame["listeners"][0]["listener_id"]);

        // Force vertical overflow, then retile the mounted document in both directions.
        let sessions: Vec<_> = (0..64)
            .map(|i| {
                let mut row = listener();
                row["session_id"] = json!(format!("session-{i}"));
                row["listener_id"] = json!(format!("c_session-{i}"));
                row["scoped_id"] = json!(format!("personal:session-{i}"));
                row["title"] = json!("Review the proposed session management changes");
                row["scope"] = json!("workspace");
                row
            })
            .collect();
        frame["listeners"] = json!(sessions);
        frame["discovery"] = json!([{"harness":"fixture","status":"error","error":"Cannot scan the session directory. Check the app data location and permissions, then refresh discovery to try again. ".repeat(4)}]);
        send_ui_fixture(&f, p, frame);
        for (style, raw_style) in [
            (style, raw_style),
            (
                if raw_style == 1 { "legacy" } else { "overlay" },
                1 - raw_style,
            ),
        ] {
            f.send(
                p,
                json!({"op":"test_tile_scroll_views","surface":"menu","style":style}),
            );
            for appearance in ["light", "dark"] {
                let screen = inspect_as(&f, p, Some(appearance));
                let scroll = &screen["menu_scroll"];
                assert_eq!(scroll["width"], 340);
                assert_eq!(scroll["scroller_style"], raw_style);
                assert_eq!(scroll["scroll_required"], true);
                let content = width(scroll, "content_width");
                assert_eq!(content < 340.0, style == "legacy");
                assert_eq!(width(scroll, "document_width"), content);
                for device in ["this_mac", "long-host"] {
                    let options = screen.menu(&format!("fleet_device_options:{device}"));
                    assert_eq!(
                        width(&options, "x") + width(&options, "width"),
                        content - 12.0,
                        "{device} {style} {appearance}"
                    );
                }
            }
        }
    }
}

fn approval_workspace_fixture() -> (Fixture, usize) {
    let (f, p) = ui_fixture();
    let mut frame = state();
    let authority = json!({"hub":"personal","instance":"slot-1","endpoint":"local://",
        "epoch":1,"principal_id":"alice","auth_mode":"none"});
    frame["hubs"][0]["action_authority"] = authority.clone();
    frame["hubs"][0]["can_manage_trust"] = json!(true);
    frame["hubs"][0]["established"] = json!(true);
    let expires = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + 55_000;
    frame["pending_approvals"] = json!([{"hub":"personal","hub_authority":authority,
        "command":{"kind":"node","action":"rename","listener_id":"review","title":"Review"},
        "target":{"kind":"node","listener_id":"review","revision":1},"consequence":"Rename the selected agent.",
        "settlement":{"approval_id":"review-approval","decision_status":"pending","execution_status":"not_executed",
            "grant_status":"unchanged","expires_at_ms":expires}}]);
    send_ui_fixture(&f, p, frame);
    (f, p)
}

fn open_approval_inbox(f: &Fixture, p: usize) {
    control(f, p, "open_activity");
    send_fixture(
        f,
        p,
        json!({"op":"directory","peers":[],"activity":[{
        "hub":"personal","signal_id":"message","listener_id":"inbox","from_user":"bob","from_host_name":"Desktop",
        "target_harness":"human","target_title":"Inbox","message":"Review the draft.",
        "created_at":"2030-01-01T00:00:00Z","unread":true}]}),
    );
}

#[test]
fn workspace_keyboard_breakpoints_and_approval_geometry_matrix() {
    let (f, p) = approval_workspace_fixture();
    control(&f, p, "open_directory");
    let mut row = peer("review");
    row["copy_address"] = json!("personal:bob/review#abcd");
    let resize = |width| {
        f.send(
            p,
            json!({"op":"test_resize_panel","width":width,"height":560}),
        )
    };
    let key = |character, key_code, modifiers: &[&str]| {
        f.send(
            p,
            json!({"op":"test_key_event",
        "surface":"directory","character":character,"key_code":key_code,"modifiers":modifiers}),
        )
    };
    let focus = |id| f.send(p, json!({"op":"test_focus_field","id":id}));
    let appearances = ["light", "dark"];
    for (style, raw_style) in [("overlay", 1), ("legacy", 0)] {
        f.send(
            p,
            json!({"op":"test_tile_scroll_views","surface":"directory","style":style}),
        );
        control(&f, p, "dir_mode:directory");
        send_fixture(&f, p, json!({"op":"directory","peers":[row]}));
        for width in [480, 600, 720, 760] {
            resize(width);
            control(&f, p, "dir_peer:personal:review");
            let list = inspect(&f, p);
            assert_eq!(list.directory("directory_panel")["width"], width);
            assert_eq!(list.directory("directory_inspector")["hidden"], width < 600);
            for field in ["directory_search", "directory_table"] {
                focus(field);
                f.send(p, json!({"op":"test_clipboard","text":"Before Copy"}));
                key("\r", 36, &[]);
                assert_eq!(inspect(&f, p)["clipboard"], row["copy_address"]);
            }
            key("i", 34, &["command"]);
            for appearance in appearances {
                let detail = inspect_as(&f, p, Some(appearance));
                assert_eq!(detail.directory("directory_scroll")["hidden"], width < 600);
                assert_eq!(detail.directory("directory_inspector")["hidden"], false);
                assert_eq!(
                    detail.directory("directory_inspector")["scroller_style"],
                    raw_style
                );
            }
            if width < 600 {
                control(&f, p, "directory_inspector_back");
                control(&f, p, "directory_inspect");
                assert_eq!(inspect(&f, p).directory("directory_scroll")["hidden"], true);
                control(&f, p, "directory_inspector_back");
            }
            focus("directory_table");
            key("\r", 36, &["shift"]);
            let composed = inspect(&f, p);
            assert!(composed["field_editors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|editor| editor["id"] == "composer_input"));
            assert_eq!(composed.directory("composer_send")["enabled"], false);
            f.send(p, json!({"op":"test_clipboard","text":"Keep clipboard"}));
            key("\r", 36, &[]);
            assert_eq!(inspect_mounted(&f, p)["clipboard"], "Keep clipboard");
            assert_eq!(f.frames_for(p, "send_signal").count(), 0);
            f.send(p, json!({"op":"test_end_editing"}));
        }
        open_approval_inbox(&f, p);
        for appearance in appearances {
            f.send(p, json!({"op":"test_appearance","appearance":appearance}));
            for action in ["approval_approve", "approval_deny", "approval_trust"] {
                resize(760);
                focus(action);
                assert_eq!(inspect_mounted(&f, p).directory(action)["focused"], true);
                resize(480);
                let resized = inspect_mounted(&f, p);
                assert_eq!(resized.directory("directory_panel")["width"], 480);
                assert_eq!(
                    resized.directory(action)["focused"],
                    true,
                    "{action} {style} {appearance}"
                );
            }
            focus("directory_search");
            resize(760);
            assert_eq!(
                inspect_mounted(&f, p)["field_editors"][0]["id"],
                "directory_search"
            );
        }
        for width in [480, 600, 720, 760] {
            resize(width);
            control(&f, p, "activity_row:personal:message");
            focus("approval_approve");
            for appearance in appearances {
                let detail = inspect_as(&f, p, Some(appearance));
                let card = detail.directory("approval_card");
                let approval_pane = detail.directory("inbox_approvals");
                let reader = detail.directory("message_reader");
                assert_eq!(detail.directory("directory_scroll")["hidden"], width < 720);
                assert_eq!(reader["hidden"], false, "{width} {style} {appearance}");
                assert_eq!(approval_pane["scroller_style"], raw_style);
                assert!(nodes(&approval_pane["children"]).contains(&card));
                assert!(!nodes(&reader["children"])
                    .iter()
                    .any(|view| view["id"] == "approval_card"));
                assert!(nodes(&card["children"])
                    .iter()
                    .any(|view| view["text"] == "Session: review"));
                let clock = detail.directory("approval_countdown");
                assert!(clock["text"].as_str().unwrap().starts_with("Expiring soon"));
                assert!(
                    clock["contrast"].as_f64().unwrap() >= 4.5,
                    "{width} {style} {appearance}"
                );
                let button = detail.directory("approval_approve");
                assert_eq!(button["focused"], true);
                for metric in ["focus_contrast", "control_border_contrast"] {
                    assert!(
                        button[metric].as_f64().is_some_and(|ratio| ratio >= 3.0),
                        "{metric}: {width} {style} {appearance} {button}"
                    );
                }
            }
        }
    }
    assert_hidden_approval_clock(&f, p);
}

fn assert_hidden_approval_clock(f: &Fixture, p: usize) {
    f.send(
        p,
        json!({"op":"test_workspace_window_visibility","visible":false}),
    );
    let hidden = inspect_mounted(f, p);
    let initial = hidden.directory("approval_countdown");
    assert_eq!(hidden.directory("approval_card")["window_visible"], false);
    assert!(initial["text"]
        .as_str()
        .unwrap()
        .starts_with("Expiring soon"));
    // Allow two clock intervals to pass without rebuilding or preparing offscreen.
    std::thread::sleep(std::time::Duration::from_millis(2100));
    let after = inspect_mounted(f, p).directory("approval_countdown");
    for key in ["instance", "text"] {
        assert_eq!(initial[key], after[key], "{key}");
    }
}

#[test]
#[ignore = "Requires an unlocked Mac desktop for AppKit window occlusion"]
fn visible_approval_clock_ticks_in_place_and_stops_when_the_window_hides() {
    let _desktop = desktop_serial();
    let _process = desktop_process_lock();
    let (f, p) = approval_workspace_fixture();
    open_approval_inbox(&f, p);
    // Exercise the live one-second timer, not a direct countdown refresh. Keep
    // the card in the visible scroll slice and retain its focused action.
    f.send(
        p,
        json!({"op":"test_scroll","id":"inbox_approvals","offset":1000}),
    );
    f.send(
        p,
        json!({"op":"test_workspace_window_visibility","visible":true}),
    );
    f.send(p, json!({"op":"test_focus_field","id":"approval_approve"}));
    let shown = inspect_mounted(&f, p);
    assert_eq!(shown.directory("approval_card")["window_visible"], true);
    assert_eq!(shown.directory("approval_card")["in_viewport"], true);
    let initial_label = shown.directory("approval_countdown");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
    let ticked = loop {
        let sample = inspect_mounted(&f, p);
        if sample.directory("approval_countdown")["text"] != initial_label["text"] {
            break sample;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "Native countdown stalled: {}",
            sample.directory("approval_card")
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    assert_eq!(ticked.directory("approval_card")["window_unoccluded"], true);
    for id in [
        "approval_card",
        "approval_countdown",
        "approval_status",
        "approval_approve",
    ] {
        for key in ["instance", "x", "y", "width", "height"] {
            assert_eq!(
                shown.directory(id)[key],
                ticked.directory(id)[key],
                "{id}.{key}"
            );
        }
    }
    assert_eq!(ticked.directory("approval_approve")["focused"], true);
    assert_hidden_approval_clock(&f, p);
}

#[test]
fn settings_hub_management_drawer_and_form_stay_in_the_keyboard_matrix() {
    let host = Fixture::new(json!({}));
    let (_, port) = host.hub();
    let f = Fixture::new(json!({"default_hub":"work","hubs":{
        "local":{"url":"local://"},"work":{"url":format!("http://127.0.0.1:{port}"),"user":"local"}
    }}));
    let rpc = |op, mut input: Value| {
        input["op"] = json!(op);
        let (status, body) = http(port, "/v1/rpc", Some(&input));
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["ok"], true, "{body}");
        body["result"].clone()
    };
    rpc("management_policy", json!({"policy":"ask"}));
    let principal = cito_native::core::identity::principal("local");
    let principal = principal["principal_id"].as_str().unwrap();
    let register = |session| {
        let listener = cito_native::core::identity::listener_id(principal, "agent", session);
        let public = cito_native::core::identity::public_listener_id("local", &listener);
        rpc(
            "kv_create",
            json!({"key":listener,"data":{"listener_id":listener,"public_id":public,"principal_id":principal,
            "owner_user":"local","harness":"agent","session_id":session,"scope":"workspace","state":"ACTIVE",
            "channels":{"desk:agent":{"state":"ACTIVE","host_id":"desk","host_name":"Desk","owner_token":"fixture-owner","binding_generation":1}}}}),
        );
        listener
    };
    let target = register("target");
    let requester = register("manager");
    let approval = rpc(
        "node_control",
        json!({"idempotency_key":"review",
        "caller":{"kind":"native","listener_id":requester,"host_id":"desk","owner_token":"fixture-owner"},
        "command":{"kind":"node","action":"rename","listener_id":target,"title":"Review"}}),
    );
    let grant = rpc(
        "approval_decide",
        json!({"approval_id":approval["approval_id"],"decision":"trust"}),
    );
    assert_eq!(grant["grant_status"], "granted");
    let mut relay = RelayLoop::new(&f);
    let p = relay.ui;
    f.send(p, json!({"op":"test_open_panel","surface":"settings"}));
    relay.control("settings_tab:hubs");
    relay.until(|s| s.settings("hub_options:work").is_object());
    let count = "hub_grant_count:work";
    let edit = "edit_hub_policy:work";
    let revoke = "revoke_hub_grants:work";
    let track = "settings_hub_management_track";
    let selected = "settings_hub_management:ask";
    for (style, raw_style) in [("legacy", 0), ("overlay", 1)] {
        f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
        for width in [480, 600, 720, 760] {
            f.send(
                p,
                json!({"op":"test_resize_panel","surface":"settings","width":width,"height":420}),
            );
            relay.control("hub_options:work");
            // A previous count can remain visible while this opening refreshes the grants.
            relay.until(|s| {
                s.settings(count)["text"] == "Active Trusted Managers: 1"
                    && s["pending_controls"] == json!([])
            });
            f.send(p, json!({"op":"test_focus_field","id":edit}));
            if width == 760 {
                let mounted = inspect(&f, p).settings(edit);
                f.send(
                    p,
                    json!({"op":"test_resize_panel","surface":"settings","width":480,"height":420}),
                );
                for appearance in ["light", "dark"] {
                    let shrunk = inspect_as(&f, p, Some(appearance));
                    assert_eq!(shrunk.settings("settings_panel")["width"], 480);
                    assert_eq!(shrunk.settings(edit)["instance"], mounted["instance"]);
                    assert_eq!(shrunk.settings(edit)["focused"], true);
                    assert_eq!(
                        shrunk.settings("settings_hubs_tab")["scroller_style"],
                        raw_style
                    );
                    for id in ["hub_management_policy:work", count] {
                        let label = shrunk.settings(id);
                        assert!(
                            label["label_measured_width"].as_f64().unwrap()
                                <= label["label_width"].as_f64().unwrap(),
                            "{style} {appearance}: {label}"
                        );
                    }
                }
                f.send(p, json!({"op":"test_resize_panel","surface":"settings","width":width,"height":420}));
            }
            for appearance in ["light", "dark"] {
                let drawer = inspect_as(&f, p, Some(appearance));
                assert_eq!(
                    drawer.settings("settings_hubs_tab")["scroller_style"],
                    raw_style
                );
                assert_eq!(
                    drawer.settings("hub_management_policy:work")["text"],
                    "Agent Management: Ask"
                );
                assert_eq!(drawer.settings(count)["text"], "Active Trusted Managers: 1");
                assert_eq!(drawer.settings(revoke)["text"], "Revoke All…");
                assert_eq!(drawer.settings(revoke)["can_become_key_view"], true);
                let editing = drawer.settings(edit);
                assert_eq!(editing["text"], "Edit Policy…");
                assert_eq!(editing["focused"], true);
                assert!(editing["focus_contrast"]
                    .as_f64()
                    .is_some_and(|ratio| ratio >= 3.0));
            }
            f.send(
                p,
                json!({"op":"test_settings_key","key":"space","via":"responder"}),
            );
            for appearance in ["light", "dark"] {
                let form = inspect_as(&f, p, Some(appearance));
                let section = form.settings("hub_management_section");
                assert!(form.settings("add_hub_form")["children"]
                    .as_array()
                    .unwrap()
                    .contains(&section));
                assert!(
                    section["y"].as_f64().unwrap() + section["height"].as_f64().unwrap()
                        <= form.settings("settings_hub_trust_track")["y"]
                            .as_f64()
                            .unwrap()
                );
                assert_eq!(form.settings(track)["selected_id"], selected);
                let ask = form.settings(selected);
                assert_eq!(ask["focused"], true);
                assert!(ask["focus_contrast"]
                    .as_f64()
                    .is_some_and(|ratio| ratio >= 3.0));
            }
            relay.control("cancel_add_hub");
            relay.control("hub_options:work");
        }
    }
}

#[test]
fn text_and_exterior_keyboard_focus_keep_contrast_in_both_appearances() {
    let (f, p) = ui_fixture();
    let mut frame = state_with_settings(settings());
    let mut remote = peer("Review");
    remote["is_self_principal"] = json!(true);
    frame["remote_fleet_fixture"] = json!([remote]);
    send_ui_fixture(&f, p, frame);
    let capture = |surface: &str, name: &str, size| {
        if let Some(dir) = std::env::var_os("CITO_TEST_SNAPSHOT_DIR") {
            for appearance in ["light", "dark"] {
                let path = std::path::Path::new(&dir).join(format!("{name}-{appearance}.png"));
                capture_png(&f, p, surface, &path, Some(appearance), size);
            }
        }
    };
    let check = |id: &str, segment: bool| {
        for appearance in ["light", "dark"] {
            let sample = |focused| {
                f.send(p,json!({"op":if focused {"test_focus_field"} else {"test_end_editing"}, "id":id,"caret_only":true}));
                let s = inspect_frame(
                    &f,
                    p,
                    json!({"op":"test_inspect_menu","appearance":appearance}),
                );
                assert_snapshot_clean(&s);
                let view = [s.menu(id), s.directory(id), s.settings(id)]
                    .into_iter()
                    .find(Value::is_object)
                    .unwrap();
                if let Some(title) = match id {
                    "composer_input" => Some("Write a message…"),
                    "settings_hub_name" => Some("e.g. studio or work"),
                    "channel_field:channel:account" => Some("Account"),
                    _ if id.starts_with("rename_field:") => Some("Conversation title"),
                    _ => None,
                } {
                    assert_eq!(view["placeholder"], title);
                    assert_eq!(view["text"], "");
                    assert!(
                        view["placeholder_contrast"]
                            .as_f64()
                            .is_some_and(|ratio| ratio >= 4.5),
                        "{appearance}: {view}"
                    );
                }
                if segment {
                    assert_eq!(view["focused"], focused);
                    assert_eq!(view["accessibility_value"], 1);
                } else {
                    assert_eq!(
                        s["field_editors"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|e| e["id"] == id && e["attached"] == true),
                        focused,
                        "{id}"
                    );
                }
                view
            };
            let idle = sample(false);
            let focused = sample(true);
            if segment {
                assert!(idle["focus_contrast"].is_null(), "{appearance} {id}");
                assert!(
                    focused["focus_contrast"]
                        .as_f64()
                        .is_some_and(|ratio| ratio >= 3.0),
                    "{appearance} {id}: {focused}"
                );
                assert_eq!(
                    idle["background"], focused["background"],
                    "focus must not replace selection"
                );
            }
        }
    };
    f.send(p, json!({"op":"test_menu_open"}));
    capture("menu", "menu-popover", None);
    pick(&f, p, SESSION_MORE, "rename");
    capture("menu", "menu-actions", None);
    super::settlement::input(&f, p, "rename_field:personal:repo-abcdefghijkl", "");
    inspect_mounted(&f, p);
    check("rename_field:personal:repo-abcdefghijkl", false);
    f.send(p, json!({"op":"test_menu_key","key":"escape"}));
    f.send(
        p,
        json!({"op":"test_open_panel","surface":"directory","mode":"activity","width":480}),
    );
    f.send(
        p,
        json!({"op":"test_resize_panel","surface":"directory","width":480,"height":420}),
    );
    let compact = Some((960, 840));
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":[{
        "hub":"personal","signal_id":"review","listener_id":"inbox","from_user":"bob","from_host_name":"laptop",
        "from_scoped_id":"personal:review","from_display_address":"bob/fixture#abcd","from_title":"Release review",
        "target_harness":"human","target_title":"Inbox","message":"The rollback test is still running.\n\nShould we wait for the result?",
        "created_at":"2030-01-01T00:00:00Z","unread":true,"can_reply":true}]}),
    );
    check("dir_mode:activity", true);
    capture("directory", "focused-inbox", compact);
    check("directory_search", false);
    capture("directory", "compact-inbox", compact);
    f.send(p, json!({"op":"test_end_editing"}));
    control(&f, p, "activity_row:personal:review");
    capture("directory", "compact-reader", compact);
    control(&f, p, "reader_reply:personal:review");
    check("composer_input", false);
    capture("directory", "compact-composer", compact);
    control(&f, p, "composer_cancel");
    control(&f, p, "dir_mode:directory");
    send_fixture(&f, p, json!({"op":"directory","peers":[peer("review")]}));
    f.send(p, json!({"op":"test_clipboard_writes","enabled":false}));
    control(&f, p, "directory_inspect");
    control(&f, p, "copy_dir:personal:review");
    assert_eq!(
        inspect(&f, p).directory("directory_copy_fallback")["hidden"],
        false
    );
    check("directory_copy_fallback", false);
    capture("directory", "copy-fallback", compact);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");
    check("settings_tab:channels", true);
    capture("settings", "focused-channels", None);
    assert_eq!(
        inspect(&f, p).settings("channel_hub_picker")["accessibility_role"],
        "AXPopUpButton"
    );
    capture("settings", "focused-channel-hub", None);
    check("channel_field:channel:account", false);
    control(&f, p, "edit_hub_service:channel");
    check("channel_field:channel:secret", false);
    control(&f, p, "settings_tab:hubs");
    control(&f, p, "open_add_hub");
    control(&f, p, "settings_hub_auth:token");
    check("settings_hub_trust:untrusted", true);
    capture("settings", "focused-trust", None);
    check("settings_hub_name", false);
    super::settlement::input(&f, p, "settings_hub_token", &"a".repeat(64));
    check("settings_hub_token", false);
    capture("settings", "settings-masked-token", None);
}

#[test]
fn empty_secure_and_dynamic_placeholders_are_checked_for_contrast_and_width() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["host_name"] = json!({"effective":"Studio", "os_default":"Studio"});
    send_ui_fixture(&f, p, state_with_settings(cfg));
    for id in [
        "open_settings",
        "settings_tab:hubs",
        "open_add_hub",
        "settings_hub_auth:token",
    ] {
        control(&f, p, id);
    }
    let token = "settings_hub_token";
    super::settlement::input(&f, p, "settings_hub_url", "https://work.example.com");
    let parse = super::settlement::latest(&f, p, "paste_hub_invite");
    f.send(p, json!({"op":"hub_invite","request_id":parse["request_id"],"config":{"resolved_name":"work-2"}}));
    f.send(p, json!({"op":"test_focus_field","id":token}));
    for appearance in ["light", "dark"] {
        let s = inspect_as(&f, p, Some(appearance));
        assert_eq!(s["field_editors"][0]["id"], token);
        assert_eq!(s.settings(token)["secure"], true);
        for (id, title) in [
            (token, "Paste token from host Mac"),
            ("settings_hub_name", "Default: work-2"),
            ("host_name", "Studio"),
        ] {
            let field = s.settings(id);
            assert_eq!(field["placeholder"], title);
            assert!(
                field["placeholder_contrast"]
                    .as_f64()
                    .is_some_and(|ratio| ratio >= 4.5),
                "{appearance}: {field}"
            );
        }
        for (faint, reason) in [(false, "missing explicit foreground"), (true, "1.00")] {
            let bad = inspect_frame(
                &f,
                p,
                json!({"op":"test_inspect_placeholder","id":token,"appearance":appearance,"faint":faint}),
            );
            assert_eq!(
                bad["low_contrast_labels"],
                json!([format!("{token} placeholder: {reason}")])
            );
            assert_eq!(bad["truncated_labels"], json!([token]));
        }
    }
    super::settlement::input(&f, p, token, "private");
    let filled = inspect(&f, p).settings(token);
    assert_eq!(filled["text"], "••••");
    assert!(filled["placeholder_contrast"].is_null());
}

#[test]
fn segment_and_confirmation_controls_keep_pressed_label_contrast() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["hubs"][1]["name"] = json!("Work-Internal");
    let mut frame = state_with_settings(cfg);
    frame["hubs"][1]["name"] = json!("Work-Internal");
    frame["hubs"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"ACTIVE","status":"connected","user":"bob","auth_mode":"none"}));
    let activity = json!([{"hub":"personal","signal_id":"review","listener_id":"me","from_user":"bob","from_host_name":"laptop","from_title":"Review","target_harness":"human","target_title":"Me","message":"Ready","created_at":"2030-01-01T00:00:00Z","unread":true,"for_me":true}]);
    send_ui_fixture(&f, p, frame);
    let initial = inspect(&f, p);
    assert_eq!(
        initial.menu("menu_hub_picker").option("Work-Internal")["title"],
        "Work-Internal"
    );
    assert_eq!(
        initial.menu("menu_hub_picker").option("ACTIVE")["title"],
        "ACTIVE"
    );
    control(&f, p, "open_directory");
    for (id, edge) in [
        ("dir_mode:activity", "bottom"),
        ("dir_mode:directory", "top"),
    ] {
        assert_segment_press(&f, p, id, edge, true);
        assert_eq!(
            inspect(&f, p).directory("directory_mode_track")["selected_id"],
            id
        );
    }
    control(&f, p, "dir_mode:activity");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":activity,"activity_filter":"me","activity_total":1,"activity_bulk":{"version":1,"clear_history_snapshot":"1:fixture"}}),
    );
    f.send(p, json!({"op":"test_directory_key","key":"cmd-f","via":"panel","characters":"f","key_code":3}));
    assert!(inspect(&f, p)["field_editors"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["id"] == "directory_search" && e["attached"] == true));
    for style in ["overlay", "legacy"] {
        f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
        for appearance in ["light", "dark"] {
            inspect_as(&f, p, Some(appearance));
            let pressed = inspect_frame(
                &f,
                p,
                json!({"op":"test_control","id":"dir_mode:activity","inspect_pressed":true,"appearance":appearance}),
            );
            assert_eq!(pressed.directory("dir_mode:activity")["pressed"], true);
            assert_eq!(pressed["low_contrast_labels"], json!([]));
        }
    }
    assert_eq!(f.frames_for(p, "clear_activity_history").count(), 0);
}

#[test]
fn activity_clear_confirmation_and_dynamic_accessibility() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    let inventory = builtin_inventory(&f);
    let agent_id = inventory["harnesses"][0]["id"].as_str().unwrap();
    let mut cfg = builtin_settings_fixture(&inventory);
    let channel = &cfg["channels"][0];
    let channel_id = channel["id"].as_str().unwrap();
    let attachment = json!({"channel_id":format!("hub:{channel_id}"),"location":"hub","plugin_id":channel_id,"display_name":channel["display_name"],"availability":"ACTIVE","is_local":false});
    cfg["host_hub"] = json!({"enabled":true,"running":true,"port":4291,"endpoint_url":"http://192.0.2.10:4291","lan_url":"http://192.0.2.10:4291","token":"example-token","auth_mode":"token","invite_command":"cito setup --hub work --url http://192.0.2.10:4291 --default"});
    frame["settings"] = cfg;
    frame["harnesses"] = inventory["harnesses"].clone();
    frame["listeners"][0]["harness"] = json!(agent_id);
    frame["listeners"][0]["display_address"] = json!(format!("alice/{agent_id}#abcd"));
    frame["listeners"][0]["title"] = json!("Release review");
    frame["listeners"][0]["listen_mode"] = json!("manual");
    frame["hubs"][0]["auto_listen"] = json!(true);
    frame["listeners"][0]["cwd"] = json!("~/work/service");
    frame["directory_online_count"] = json!(3);
    frame["hubs"][0]["human_listener_id"] = json!("human-node");
    frame["hubs"][0]["human_control_revision"] = json!(4);
    frame["hubs"][0]["human_state_status"] = json!("current");
    frame["hubs"][0]["human_paused"] = json!(false);
    frame["hubs"][0]["attachments"] = json!([attachment,{"channel_id":"here:human","location":"device","host_id":"here","display_name":"laptop","availability":"ACTIVE","is_local":true}]);
    frame["unread_count"] = json!(2);
    frame["activity"]=json!([("review","The review is ready. Can you check the final changes?",true,true),("build","Build passed. All checks are green.",false,false),("reply","Approved. Please continue with the next step.",true,true)].into_iter().map(|(id,message,unread,for_me)|json!({"hub":"personal","signal_id":id,"listener_id":"human-node","from_user":"bob","from_host_name":"desktop","from_harness":agent_id,"from_title":"Release review","from_scoped_id":"personal:sender","from_display_address":format!("bob/{agent_id}#abcd"),"target_harness":if for_me{"human"}else{agent_id},"target_title":"Build session","target_scoped_id":"personal:receiver","message":message,"created_at":"2030-01-01T00:00:00Z","unread":unread,"for_me":for_me,"can_reply":for_me})).collect::<Vec<_>>());
    let activity_items = frame["activity"].clone();
    frame["activity_filter"] = json!("all");
    frame["activity_total"] = json!(3);
    frame["activity_snapshot"] = json!("3:fixture");
    send_ui_fixture(&f, p, frame);
    let s = inspect(&f, p);
    assert!(s["button_tooltip"].as_str().unwrap().contains("unread"));
    let activity = s.menu("open_activity");
    assert_eq!(activity["accessibility_label"], "Inbox, 2 unread");
    assert_eq!(
        activity["tooltip"],
        "Inbox across All Hubs (⌘2 in the Cito menu)"
    );
    assert_eq!(s.menu("activity_unread_badge")["text"], "2");
    assert!(s["button_accessibility_label"]
        .as_str()
        .unwrap()
        .ends_with("3 online across Hubs"));
    assert!(nodes(&activity["children"])
        .iter()
        .all(|child| child["tooltip"].as_str().unwrap_or("").is_empty()));
    control(&f, p, "open_directory");
    let mut schema = peer("schema");
    schema["harness"] = json!(agent_id);
    schema["display_address"] = json!(format!("bob/{agent_id}#df0a"));
    let mut review = peer("review");
    review["harness"] = json!(agent_id);
    review["display_address"] = json!(format!("bob/{agent_id}#c97a"));
    let mut inbox = peer("inbox");
    inbox["harness"] = json!("human");
    inbox["title"] = json!("Human");
    inbox["about"] = json!("Human");
    inbox["repo"] = Value::Null;
    inbox["branch"] = Value::Null;
    inbox["display_address"] = json!("@bob");
    inbox["attachments"] = json!([attachment]);
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[schema,review,inbox],"matched_count":3,"online_count":3}),
    );
    let directory = inspect(&f, p);
    let scope = directory.directory("directory_scope_track");
    let separator = directory.directory("directory_facet_separator");
    assert!(
        separator["x"].as_f64().unwrap()
            > scope["x"].as_f64().unwrap() + scope["width"].as_f64().unwrap()
    );
    control(&f, p, "copy_dir:personal:schema");
    let copied = inspect(&f, p);
    assert_eq!(
        copied.directory("copy_dir:personal:schema")["accessibility_label"],
        "✓ Copied"
    );
    control(&f, p, "dir_mode:activity");
    control(&f, p, "act_filter:all");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":activity_items,"activity_total":3,"activity_bulk":{"version":1,"clear_history_snapshot":"3:fixture"}}),
    );
    control(&f, p, "activity_row:personal:review");
    control(&f, p, "reader_reply:personal:review");
    f.send(
        p,
        json!({"op":"test_composer_input","value":"Approved. Please continue."}),
    );
    let reply = inspect(&f, p);
    assert_eq!(reply["composer_open"], true);
    assert_eq!(f.frames_for(p, "ack_signals").count(), 0);
    // The destructive Activity sheet cannot replace a pending Composer discard sheet.
    f.send(p, json!({"op":"test_composer_input","value":""}));
    control(&f, p, "composer_cancel");
    inspect(&f, p);
    assert_eq!(f.frames_for(p, "ack_signals").count(), 0);
    let clear = || {
        f.send(p, json!({"op":"test_directory_menu_command","id":"activity_list_actions","title":"Clear History"}))
    };
    clear();
    let confirm = inspect(&f, p);
    let text = confirm.directory("confirmation_sheet");
    let text = text["informative_text"].as_str().unwrap();
    assert!(text.contains("Filter: All Activity · Search: None"));
    assert!(text.contains("Remove 3 local history records"));
    assert!(!confirm.directory("confirmation_accept").is_null());
    control(&f, p, "confirmation_cancel");
    inspect(&f, p);
    assert!(f
        .frames_for(p, "clear_activity_history_protected")
        .next()
        .is_none());
    f.send(
        p,
        json!({"op":"test_directory_query","query":"Build passed"}),
    );
    let cached = inspect(&f, p);
    assert!(!cached.directory("activity_row:personal:build").is_null());
    assert_eq!(cached.directory("activity_list_actions")["enabled"], false);
    clear();
    assert!(inspect(&f, p).directory("confirmation_sheet").is_null());
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":[activity_items[1]],"activity_total":2,"activity_filter":"all","activity_query":"Build passed","activity_bulk":{"version":1,"clear_history_snapshot":"3:fixture"}}),
    );
    clear();
    let text = inspect(&f, p).directory("confirmation_sheet");
    let text = text["informative_text"].as_str().unwrap();
    assert!(text.contains("Search: Build passed"));
    assert!(text.contains("Remove 2 local history records"));
    control(&f, p, "confirmation_cancel");
    f.send(
        p,
        json!({"op":"test_directory_query","query":"Build passed on"}),
    );
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":[activity_items[1]],"activity_total":1,"activity_filter":"all","activity_query":"Build passed on","activity_bulk":{"version":1,"clear_history_snapshot":"3:fixture"}}),
    );
    clear();
    let text = inspect(&f, p).directory("confirmation_sheet");
    let text = text["informative_text"].as_str().unwrap();
    assert!(text.contains("Search: Build passed on"));
    assert!(text.contains("Remove 1 local history record"));
    control(&f, p, "confirmation_cancel");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":[],"activity_total":0,"activity_filter":"all","activity_query":"Build passed on","unread_count":0}),
    );
    control(&f, p, "act_reset_search");
    let reset = inspect(&f, p);
    assert_eq!(reset["directory_query"], "");
    assert!(reset.directory("confirmation_accept").is_null());
    assert_eq!(reset.directory("activity_list_actions")["enabled"], false);
    assert!(f
        .frames_for(p, "clear_activity_history_protected")
        .next()
        .is_none());
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":activity_items,"activity_total":3,"activity_filter":"all","activity_query":"","activity_bulk":{"version":1,"clear_history_snapshot":"3:fixture"}}),
    );
    clear();
    f.send(p, json!({"op":"test_directory_key","key":"escape"}));
    let cancelled = inspect(&f, p);
    assert_eq!(cancelled["directory_open"], true);
    assert!(cancelled.directory("confirmation_accept").is_null());
    clear();
    control(&f, p, "confirmation_accept");
    inspect(&f, p);
    let cleared = f
        .frames_for(p, "clear_activity_history_protected")
        .next()
        .unwrap();
    assert_eq!(cleared["activity_snapshot"], "3:fixture");
    assert_eq!(cleared["filter"], "all");
    assert_eq!(cleared["query"], "");
}

#[test]
fn expanding_channel_gateway_reveals_the_card_action_edge() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    let mut first = cfg["channels"][0].clone();
    first["id"] = json!("other");
    first["hub_ready"] = json!(false);
    first["setup_guide"] =
        json!(["Read the service setup instructions before entering a token. ".repeat(25)]);
    cfg["channels"].as_array_mut().unwrap().insert(0, first);
    open_settings(&f, p, &cfg, "channels");
    let start = inspect(&f, p);
    let service = start.settings("stratum_hub:channel");
    let top = service["y"].as_f64().unwrap() + service["height"].as_f64().unwrap();
    let viewport = start.settings("settings_channels_tab")["height"]
        .as_f64()
        .unwrap();
    f.send(
        p,
        json!({"op":"test_settings_scroll","offset":(top - viewport + 8.0).max(0.0)}),
    );
    let before = inspect(&f, p);
    assert_channel_view_visible(&before, "stratum_hub:channel", "edit_hub_service:channel");
    control(&f, p, "edit_hub_service:channel");
    let after = inspect(&f, p);
    assert_eq!(after.settings("save_hub_service:channel")["enabled"], true);
    assert_channel_view_visible(&after, "stratum_hub:channel", "save_hub_service:channel");
    assert_channel_view_visible(
        &after,
        "stratum_hub:channel",
        "channel_field:channel:secret",
    );
}

#[test]
fn native_panel_navigation_accepts_ime_keys_without_editing_marked_text() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state_with_settings(settings()));
    control(&f, p, "open_settings");
    let key = |surface: &str, command: &str, characters: &str, code: u16| {
        f.send(
            p,
            json!({"op":format!("test_{surface}_key"),"key":command,"via":"panel",
            "characters":characters,"key_code":code}),
        );
        inspect(&f, p)
    };
    assert_eq!(
        key("settings", "command-3", "界", 20)["settings_tab"],
        "hubs"
    );
    control(&f, p, "open_add_hub");
    assert_eq!(inspect(&f, p)["field_editors"][0]["id"], "settings_hub_url");
    f.send(p, json!({"op":"test_clipboard","text":"must not paste"}));
    f.send(p, json!({"op":"test_editor_marked","value":"中"}));
    assert_eq!(
        key("settings", "command-v", "界", 9)["field_editors"][0]["marked"],
        true
    );
    let composing = key("settings", "command-1", "界", 18);
    assert_eq!(composing["settings_tab"], "hubs");
    assert_eq!(composing["field_editors"][0]["marked"], true);
    f.send(p, json!({"op":"test_end_editing"}));
    assert_eq!(
        key("settings", "command-1", "界", 18)["settings_tab"],
        "apps"
    );
    control(&f, p, "open_uninstall_confirm");
    assert_eq!(
        key("settings", "command-2", "界", 19)["settings_tab"],
        "apps"
    );
    assert_eq!(
        key("settings", "command-k", "界", 40)["directory_open"],
        false
    );
    f.send(
        p,
        json!({"op":"test_key_event","character":"界","key_code":40,"modifiers":["command"]}),
    );
    assert_eq!(inspect(&f, p)["directory_open"], false);
    control(&f, p, "confirmation_cancel");
    assert_eq!(
        key("settings", "command-2", "界", 19)["settings_tab"],
        "channels"
    );
    assert_eq!(
        key("settings", "command-k", "界", 40)["directory_open"],
        true
    );
    f.send(
        p,
        json!({"op":"test_directory_query","query":"select this"}),
    );
    let directory = key("directory", "command-k", "界", 40);
    let search = directory["field_editors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|editor| editor["id"] == "directory_search")
        .unwrap();
    assert_eq!(search["selection_length"], "select this".len());
    f.send(
        p,
        json!({"op":"test_editor_marked","surface":"directory","value":"中"}),
    );
    let unchanged = key("directory", "command-3", "界", 20);
    assert!(unchanged["field_editors"]
        .as_array()
        .unwrap()
        .iter()
        .any(|editor| editor["id"] == "directory_search" && editor["marked"] == true));
    let composing = key("directory", "command-2", "界", 19);
    assert_eq!(composing["directory_mode"], "directory");
    assert!(composing["field_editors"]
        .as_array()
        .unwrap()
        .iter()
        .any(|editor| editor["id"] == "directory_search" && editor["marked"] == true));
    f.send(p, json!({"op":"test_end_editing","surface":"directory"}));
    assert_eq!(
        key("directory", "command-2", "界", 19)["directory_mode"],
        "activity"
    );
    assert_eq!(
        key("directory", "command-1", "界", 18)["directory_mode"],
        "directory"
    );
    control(&f, p, "close_settings");
    assert_eq!(
        key("directory", "command-comma", "，", u16::MAX)["settings_open"],
        true
    );
    assert_eq!(
        key("directory", "command-w", "界", 13)["directory_open"],
        false
    );
    assert_eq!(
        key("settings", "command-w", "界", 13)["settings_open"],
        false
    );
    assert_eq!(f.frames_for(p, "close_settings").count(), 2);
    assert_eq!(f.frames_for(p, "close_directory").count(), 1);
}

#[test]
fn native_edit_shortcuts_use_real_field_editors_for_secure_text_search_and_composer() {
    let (f, p) = ui_fixture();
    let frame = state_with_settings(settings());
    send_ui_fixture(&f, p, frame);
    f.send(
        p,
        json!({"op":"test_settings_key","key":"command-comma","via":"panel"}),
    );
    assert_eq!(
        inspect(&f, p)["settings_open"],
        false,
        "A missing panel must not fall through to the direct Settings handler"
    );
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");
    control(&f, p, "edit_hub_service:channel");
    control(&f, p, "open_directory");
    let peers = std::iter::once(peer("one"))
        .chain((0..8).map(|i| peer(&format!("example-{i}"))))
        .collect::<Vec<_>>();
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":peers,"matched_count":peers.len()}),
    );
    let mut overlay_widths = None;
    for (style, native_style) in [("overlay", 1), ("legacy", 0), ("overlay", 1)] {
        f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
        let s = inspect(&f, p);
        assert_eq!(s["clipped_views"], json!([]), "{style}");
        assert_eq!(s["overlapping_siblings"], json!([]), "{style}");
        let directory = s.directory("directory_scroll");
        let settings = s.settings("settings_channels_tab");
        assert_eq!(directory["scroller_style"], native_style);
        assert_eq!(settings["scroller_style"], native_style);
        let directory_width = directory["content_width"].as_f64().unwrap();
        let settings_width = settings["content_width"].as_f64().unwrap();
        if style == "legacy" {
            let (overlay_directory, overlay_settings) = overlay_widths.unwrap();
            assert!(directory_width < overlay_directory);
            assert!(settings_width < overlay_settings);
        } else if let Some(widths) = overlay_widths {
            assert_eq!((directory_width, settings_width), widths);
        } else {
            overlay_widths = Some((directory_width, settings_width));
        }
        let card = s.settings("settings_channel:channel");
        assert_eq!(card["x"], 20);
        assert_eq!(card["width"].as_f64().unwrap(), settings_width - 40.0);
        let table = s.directory("directory_table");
        assert_eq!(table["column_width"], directory["content_width"]);
        let message = s.directory("msg_dir:personal:one");
        let copy = s.directory("copy_dir:personal:one");
        let inspector = s.directory("directory_inspector");
        let dock = s.directory("directory_composer");
        assert!(
            dock["y"].as_f64().unwrap() + dock["height"].as_f64().unwrap()
                <= inspector["y"].as_f64().unwrap()
        );
        assert_eq!(copy["x"], 16);
        assert!(
            copy["x"].as_f64().unwrap() + copy["width"].as_f64().unwrap()
                <= inspector["content_width"].as_f64().unwrap() - 16.0
        );
        let target = s.directory("composer_target");
        assert!(
            target["x"].as_f64().unwrap() + target["width"].as_f64().unwrap()
                < message["x"].as_f64().unwrap()
        );
        assert_eq!(
            message["x"].as_f64().unwrap() + message["width"].as_f64().unwrap(),
            dock["content_width"].as_f64().unwrap() - 12.0
        );
        for panel in [s.settings("settings_panel"), s.directory("directory_panel")] {
            assert_eq!(panel["radius"], 0);
            assert_eq!(panel["border_width"], 0);
        }
    }
    let s = inspect(&f, p);
    assert_eq!(
        s["key_panels"],
        json!([{
            "titled":true,"full_size_content":true,"hidden_title":true,"transparent_titlebar":true,"automatic_key_view_loop":true,
            "closable":true,"miniaturizable":true,"visible_window_buttons":true,"close_enabled":true,"miniaturize_enabled":true,"zoom_disabled":false,
            "close_and_minimize_hit_test":true,"window_button_positions":[[14,24],[34,24],[54,24]]
        }, {
            "titled":true,"full_size_content":true,"hidden_title":true,"transparent_titlebar":true,"automatic_key_view_loop":true,
            "closable":true,"miniaturizable":true,"visible_window_buttons":true,"close_enabled":true,"miniaturize_enabled":true,"zoom_disabled":false,
            "close_and_minimize_hit_test":true,"window_button_positions":[[14,23],[34,23],[54,23]]
        }])
    );
    assert!(s.settings("close_settings").is_null());
    assert!(s.directory("close_directory").is_null());
    let tabs = s.settings("settings_tab_track");
    let x = tabs["x"].as_f64().unwrap();
    assert!(x >= 78.0);
    let content_width = s.settings("settings_footer")["width"].as_f64().unwrap();
    let width = tabs["width"].as_f64().unwrap();
    assert_eq!(x, ((content_width - width) / 2.0).floor().max(78.0));
    assert!(x + width <= content_width);
    assert_eq!(s.directory("directory_mode_track")["x"], 78);
    let mode = s.directory("directory_mode_track");
    let search = s.directory("directory_search");
    assert!(
        search["x"].as_f64().unwrap()
            > mode["x"].as_f64().unwrap() + mode["width"].as_f64().unwrap()
    );
    assert_eq!(
        search["x"].as_f64().unwrap() + search["width"].as_f64().unwrap(),
        s.directory("directory_panel")["width"].as_f64().unwrap() - 14.0
    );
    assert_eq!(
        json!(&s["edit_menu"].as_array().unwrap()[..6]),
        json!([
            {"title":"Undo","key":"z","action":"undo:","shift":false},
            {"title":"Redo","key":"Z","action":"redo:","shift":true},
            {"title":"Cut","key":"x","action":"cut:","shift":false},
            {"title":"Copy","key":"c","action":"copy:","shift":false},
            {"title":"Paste","key":"v","action":"paste:","shift":false},
            {"title":"Select All","key":"a","action":"selectAll:","shift":false}
        ])
    );
    let focus = |id: &str| {
        f.send(p, json!({"op":"test_focus_field","id":id}));
        assert!(
            inspect(&f, p)["field_editors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|editor| editor["id"] == id),
            "{id} must own a native field editor"
        );
    };
    let key = |op: &str, key: &str, via: &str| {
        f.send(p, json!({"op":op,"key":key,"via":via}));
        let snapshot = inspect(&f, p);
        for editor in snapshot["field_editors"].as_array().unwrap() {
            assert_eq!(editor["attached"], true, "{key}: {editor}");
            assert_eq!(editor["automatic_groups"], true, "{key}: {editor}");
        }
        snapshot
    };
    let save_secret = |expected: &str, settle: bool| {
        let before = f.frames(p).len();
        control(&f, p, "save_hub_service:channel");
        let mut saved = Value::Null;
        wait(|| {
            saved = f
                .frames(p)
                .into_iter()
                .skip(before)
                .find(|a| a["op"] == "save_hub_service")
                .unwrap_or(Value::Null);
            saved.is_object()
        });
        assert_eq!(saved["values"]["secret"], expected);
        if settle {
            f.send(p, json!({"op":"error","source_op":"save_hub_service","request_id":saved["request_id"],"hub":saved["hub"],"channel_id":saved["channel_id"],"error":"Service could not save the credential."}));
            assert_eq!(
                inspect(&f, p).settings("save_hub_service:channel")["enabled"],
                true
            );
        }
    };
    focus("channel_field:channel:secret");
    f.send(
        p,
        json!({"op":"test_clipboard","text":"opaque secure value / keep spaces"}),
    );
    key("test_settings_key", "command-v", "panel");
    save_secret("opaque secure value / keep spaces", true);
    key("test_settings_key", "command-a", "direct");
    f.send(
        p,
        json!({"op":"test_clipboard","text":"replacement secure value + punctuation"}),
    );
    key("test_settings_key", "command-v", "panel");
    save_secret("replacement secure value + punctuation", true);
    key("test_settings_key", "command-z", "direct");
    save_secret("opaque secure value / keep spaces", true);
    key("test_settings_key", "shift-command-z", "panel");
    save_secret("replacement secure value + punctuation", false);
    key("test_settings_key", "command-a", "panel");
    f.send(p, json!({"op":"test_clipboard","text":"public clipboard"}));
    for command in ["command-c", "command-x"] {
        assert_eq!(
            key("test_settings_key", command, "panel")["clipboard"],
            "public clipboard"
        );
    }
    let unchanged = inspect(&f, p);
    assert_eq!(
        unchanged.settings("save_hub_service:channel")["enabled"],
        false,
        "Clipboard shortcuts cannot resubmit an unchanged pending secret"
    );
    assert_eq!(
        unchanged.settings("channel_field:channel:secret")["text"],
        "••••"
    );

    for (id, op, surface) in [
        (
            "channel_field:channel:account",
            "test_settings_key",
            "settings_items",
        ),
        ("directory_search", "test_directory_key", "directory_items"),
        ("composer_input", "test_directory_key", "directory_items"),
    ] {
        if id == "composer_input" {
            send_fixture(&f, p, json!({"op":"directory","peers":[peer("one")]}));
            control(&f, p, "dir_peer:personal:one");
            control(&f, p, "msg_dir:personal:one");
        }
        focus(id);
        let text = "café / ordinary text";
        f.send(p, json!({"op":"test_clipboard","text":"stale cached text"}));
        f.send(
            p,
            json!({"op":"test_clipboard","system_only":true,"text":text}),
        );
        assert_eq!(
            node(&key(op, "command-v", "panel"), surface, id)["text"],
            text
        );
        let selected = key(op, "command-a", "direct");
        let editor = selected["field_editors"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == id)
            .unwrap();
        assert_eq!(
            editor["selection_length"],
            text.encode_utf16().count(),
            "{id}: {editor}"
        );
        assert_eq!(editor["editable"], true, "{id}: {editor}");
        f.send(
            p,
            json!({"op":"test_clipboard","text":"copy must replace this sentinel"}),
        );
        let copied = key(op, "command-c", "panel");
        assert_eq!(copied["clipboard"], text);
        let editor = copied["field_editors"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == id)
            .unwrap();
        assert_eq!(
            editor["selection_length"],
            text.encode_utf16().count(),
            "{id}: {editor}"
        );
        assert_eq!(
            node(&key(op, "command-x", "panel"), surface, id)["text"],
            "",
            "{id}"
        );
        assert_eq!(
            node(&key(op, "command-z", "direct"), surface, id)["text"],
            text,
            "{id}"
        );
        assert_eq!(
            node(&key(op, "shift-command-z", "panel"), surface, id)["text"],
            ""
        );
    }
    f.send(
        p,
        json!({"op":"test_clipboard","text":"Final café message"}),
    );
    key("test_directory_key", "command-v", "panel");
    let before = f.frames(p).len();
    // A panel key-equivalent miss must not fall through to the direct Return handler.
    key("test_directory_key", "return", "panel");
    assert!(!f
        .frames(p)
        .iter()
        .skip(before)
        .any(|a| a["op"] == "send_signal"));
    control(&f, p, "composer_send");
    wait(|| {
        f.frames(p)
            .iter()
            .skip(before)
            .any(|a| a["op"] == "send_signal" && a["message"] == "Final café message")
    });
    assert_eq!(
        key("test_settings_key", "command-w", "panel")["settings_open"],
        false
    );
    assert_eq!(
        key("test_directory_key", "command-comma", "panel")["settings_open"],
        true
    );
}

#[test]
fn edit_hub_trust_settles_in_appkit_config_and_daemon_projection() {
    let f = Fixture::new(json!({"hubs": {
        "local": {"url": "local://"},
        "work": {"url": "https://hub.example.com/team", "enabled": false, "authMode": "none", "trust": "trusted"}
    }}));
    let mut l = RelayLoop::new(&f);
    l.until(|s| s.menu("header").is_object());
    l.control("open_settings");
    l.control("settings_tab:hubs");
    l.until(|s| !s.settings("hub_options:work").is_null());
    l.control("hub_options:work");
    let ui = l.ui;
    let selected = |trust: &str| {
        assert_eq!(
            inspect(&f, ui).settings("settings_hub_trust_track")["selected_id"],
            format!("settings_hub_trust:{trust}")
        );
    };
    for (saved, draft, endpoint, equivalent) in [
        (
            "http://[::1]/team",
            "http://[0:0:0:0:0:0:0:1]/team",
            "http://[::1]/team",
            true,
        ),
        (
            "https://hub.example.com/team",
            "https://hub.example.com/team/sub/%2e%2e/",
            "https://hub.example.com/team",
            true,
        ),
        (
            "https://hub.example.com/team//",
            "https://hub.example.com/team//.",
            "https://hub.example.com/team//.",
            false,
        ),
        (
            "https://hub.example.com/team",
            "HTTPS://HUB.EXAMPLE.COM:443/team/",
            "https://hub.example.com/team",
            true,
        ),
        (
            "https://hub.example.com/team",
            "https://hub.example.com/team-other",
            "https://hub.example.com/team-other",
            false,
        ),
    ] {
        for settled in [true, false] {
            let start = l.frames.len();
            f.action_ok(
                json!({"op":"setup_save_hub","edit":true,"original_name":"work",
                "url":saved,"auth_mode":"none","trust":"trusted","request_id":"restore-baseline"}),
            );
            f.action_ok(json!({"op":"open_settings","hub":"work"}));
            wait(|| {
                l.pump();
                let frames = &l.frames[start..];
                frames.iter().any(|frame| {
                    frame["op"] == "settings" && frame["request_id"] == "restore-baseline"
                }) && frames.iter().any(|frame| {
                    frame["op"] == "settings"
                        && frame["request_id"].is_null()
                        && frame["settings"]["hubs"].as_array().is_some_and(|hubs| {
                            hubs.iter()
                                .any(|hub| hub["name"] == "work" && hub["url"] == saved)
                        })
                })
            });
            if inspect(&f, ui).settings("edit_hub:work").is_null() {
                l.control("hub_options:work");
            }
            l.control("edit_hub:work");
            assert_eq!(inspect(&f, ui).settings("settings_hub_url")["text"], saved);
            selected("trusted");
            let choice = if equivalent { "untrusted" } else { "trusted" };
            l.control(&format!("settings_hub_trust:{choice}"));
            let before = l.frames.len();
            f.send(
                ui,
                json!({"op":"test_settings_input","id":"settings_hub_url","value":draft}),
            );
            if settled {
                f.send(ui, json!({"op":"test_end_editing"}));
                wait(|| {
                    l.pump();
                    l.frames[before..]
                        .iter()
                        .any(|frame| frame["op"] == "hub_invite" && frame["config"]["url"] == draft)
                });
                selected("untrusted");
            }
            // With no relay pump before this click, not even a ready preview can
            // reach the Swift form before submission.
            control(&f, ui, "submit_add_hub");
            let newer_choice = !equivalent && !settled;
            assert_eq!(
                inspect(&f, ui).settings("submit_add_hub")["text"],
                "Saving…"
            );
            if newer_choice {
                l.control("settings_hub_trust:trusted");
            }
            l.until(|s| s["pending_hub_save"] == "");
            let (action, status, _) = l
                .results
                .iter()
                .rev()
                .find(|(action, _, _)| action["op"] == "setup_save_hub")
                .unwrap();
            let case = format!("{saved} → {draft}, settled={settled}");
            let preview = l.frames[before..]
                .iter()
                .find(|frame| frame["op"] == "hub_invite" && frame["config"]["url"] == draft)
                .expect("Missing daemon endpoint preview");
            assert_eq!(preview["config"]["endpoint"], endpoint, "{case}");
            assert_eq!(*status, 200, "{case}");
            assert_eq!(action["edit"], true);
            assert_eq!(action["url"], draft);
            assert_eq!(
                action.get("trust").and_then(Value::as_str),
                (!settled || equivalent).then_some(choice),
                "{case}"
            );
            assert_eq!(
                action.get("trust_url").and_then(Value::as_str),
                (!settled || equivalent).then_some(saved),
                "{case}"
            );
            let persisted = read_json(&f.config);
            assert_eq!(persisted["hubs"]["work"]["url"], draft, "{case}");
            assert_eq!(persisted["hubs"]["work"]["trust"], "untrusted", "{case}");
            assert!(persisted["hubs"]["work"].get("trust_url").is_none());
            let receipt = l.frames[before..]
                .iter()
                .find(|frame| {
                    frame["op"] == "settings"
                        && frame["source_op"] == "setup_save_hub"
                        && frame["request_id"] == action["request_id"]
                        && frame["ok"] == true
                })
                .expect("Missing correlated Hub save receipt");
            let live_hub = receipt["settings"]["hubs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|hub| hub["name"] == "work")
                .expect("Saved Hub missing from live settings");
            assert_eq!(live_hub["endpoint"], endpoint, "{case}");
            assert_eq!(live_hub["trust"], "untrusted", "{case}");
            if newer_choice {
                assert_eq!(
                    inspect(&f, ui).settings("submit_add_hub")["text"],
                    "Save Hub"
                );
                selected("trusted");
            } else {
                assert!(inspect(&f, ui).settings("add_hub_form").is_null(), "{case}");
                if inspect(&f, ui).settings("edit_hub:work").is_null() {
                    l.control("hub_options:work");
                }
                l.control("edit_hub:work");
                selected("untrusted");
            }
            l.control("cancel_add_hub");
        }
    }
}

fn stale_hub_save(l: &mut RelayLoop<'_>, expected_url: &str) -> (Value, Value) {
    let settled = l.until(|s| s["pending_hub_save"] == "");
    let (save, status, response) = l
        .results
        .iter()
        .rev()
        .find(|(action, _, _)| action["op"] == "setup_save_hub")
        .unwrap();
    assert_eq!(*status, 400, "{response}");
    assert_eq!(response["ok"], false);
    assert_eq!(response["committed"], false);
    assert_eq!(response["error_code"], "STALE_GENERATION");
    assert_eq!(save["expected_url"], expected_url);
    assert!(save["expected_profile_generation"].is_string());
    assert!(save.get("url").is_none());
    assert!(settled.settings("add_hub_form").is_object());
    assert_eq!(settled.settings("settings_hub_url")["text"], expected_url);
    (save.clone(), settled)
}

fn submit_reviewed_hub(l: &mut RelayLoop<'_>, stale: &Value, url: &str) -> Value {
    l.control("submit_add_hub");
    l.until(|s| s.settings("add_hub_form").is_null());
    let (save, status, response) = l
        .results
        .iter()
        .rev()
        .find(|(action, _, _)| action["op"] == "setup_save_hub")
        .unwrap();
    assert_eq!(*status, 200, "{response}");
    assert_eq!(save["expected_url"], url);
    assert!(save.get("url").is_none());
    assert!(save["expected_profile_generation"].is_string());
    assert_ne!(
        save["expected_profile_generation"],
        stale["expected_profile_generation"]
    );
    save.clone()
}

#[test]
fn trust_only_edit_stays_bound_to_the_displayed_endpoint_across_settings_refresh() {
    let original = "http://127.0.0.1:1/team/ ";
    for (updated, equivalent) in [
        ("http://127.0.0.1:1/team/%20", true),
        ("http://127.0.0.1:1/team", false),
    ] {
        let f = Fixture::new(
            json!({"hubs":{"local":{"url":"local://"}, "work":{"url":original,"enabled":false,"authMode":"none","trust":"untrusted"}}}),
        );
        let mut l = RelayLoop::new(&f);
        l.until(|s| s.menu("header").is_object());
        l.control("open_settings");
        l.control("settings_tab:hubs");
        l.until(|s| s.settings("hub_options:work").is_object());
        l.control("hub_options:work");
        l.control("edit_hub:work");
        let form = inspect(&f, l.ui);
        assert_eq!(form.settings("settings_hub_url")["text"], original);
        assert_eq!(
            form.settings("settings_hub_trust_track")["selected_id"],
            "settings_hub_trust:untrusted"
        );
        l.control("settings_hub_trust:trusted");
        let start = l.frames.len();
        f.action_ok(json!({"op":"setup_save_hub","edit":true,"original_name":"work","url":updated,"request_id":"background-edit"}));
        f.action_ok(json!({"op":"open_settings","hub":"work"}));
        wait(|| {
            l.pump();
            let frames = &l.frames[start..];
            frames
                .iter()
                .any(|frame| frame["op"] == "settings" && frame["request_id"] == "background-edit")
                && frames.iter().any(|frame| {
                    frame["op"] == "settings"
                        && frame["request_id"].is_null()
                        && frame["settings"]["hubs"].as_array().is_some_and(|hubs| {
                            hubs.iter()
                                .any(|hub| hub["name"] == "work" && hub["url"] == updated)
                        })
                })
        });
        // Canonical endpoint equivalence is not permission to advance a draft's generation.
        let form = inspect(&f, l.ui);
        assert_eq!(form.settings("settings_hub_url")["text"], original);
        assert_eq!(
            form.settings("settings_hub_trust_track")["selected_id"],
            "settings_hub_trust:trusted"
        );
        l.control("submit_add_hub");
        let (save, settled) = stale_hub_save(&mut l, original);
        assert_eq!(save["trust_url"], original);
        assert_eq!(save["trust"], "trusted");
        assert_eq!(read_json(&f.config)["hubs"]["work"]["trust"], "untrusted");
        if equivalent {
            assert!(settled.settings("add_hub_error")["text"]
                .as_str()
                .unwrap()
                .contains("Hub settings changed while editing"));
            l.control("cancel_add_hub");
            l.control("edit_hub:work");
            assert_eq!(
                inspect(&f, l.ui).settings("settings_hub_url")["text"],
                updated
            );
            l.control("settings_hub_trust:trusted");
            let reviewed = submit_reviewed_hub(&mut l, &save, updated);
            assert_eq!(reviewed["trust_url"], updated);
            assert_eq!(reviewed["trust"], "trusted");
            assert!(reviewed.get("user").is_none());
        } else {
            assert!(settled.settings("add_hub_error")["text"]
                .as_str()
                .unwrap()
                .contains("Hub URL changed while editing"));
        }
        let saved = &read_json(&f.config)["hubs"]["work"];
        assert_eq!(saved["url"], updated);
        assert_eq!(
            saved["trust"],
            if equivalent { "trusted" } else { "untrusted" }
        );
    }
}

#[test]
fn remote_trust_choice_does_not_cross_into_embedded_hub_save() {
    let remote = "http://127.0.0.1:1";
    let f = Fixture::new(json!({"default_hub":"work","hubs": {
        "work": {"url":remote,"authMode":"none","trust":"trusted"}
    }}));
    let mut l = RelayLoop::new(&f);
    l.until(|s| s.menu("header").is_object());
    l.control("open_settings");
    l.control("settings_tab:hubs");
    l.until(|s| !s.settings("hub_options:work").is_null());
    l.control("hub_options:work");
    for (draft, settled) in [("local", false), ("local://", true)] {
        if inspect(&f, l.ui).settings("edit_hub:work").is_null() {
            l.control("hub_options:work");
        }
        l.control("edit_hub:work");
        assert_eq!(
            inspect(&f, l.ui).settings("settings_hub_trust_track")["selected_id"],
            "settings_hub_trust:trusted"
        );
        l.control("settings_hub_trust:untrusted");
        let before = l.frames.len();
        f.send(
            l.ui,
            json!({"op":"test_settings_input","id":"settings_hub_url","value":draft}),
        );
        if settled {
            f.send(l.ui, json!({"op":"test_end_editing"}));
            wait(|| {
                l.pump();
                l.frames[before..].iter().any(|frame| {
                    frame["op"] == "hub_invite" && frame["config"]["endpoint"] == "local://"
                })
            });
        }
        // Do not relay the preview before submission in the fast case.
        control(&f, l.ui, "submit_add_hub");
        l.until(|s| s["pending_hub_save"] == "");
        let (save, status, receipt) = l
            .results
            .iter()
            .rev()
            .find(|(a, _, _)| a["op"] == "setup_save_hub")
            .unwrap();
        assert_eq!(*status, 200, "settled={settled}: {receipt}");
        assert_eq!(
            save.get("trust").and_then(Value::as_str),
            (!settled).then_some("untrusted")
        );
        assert_eq!(
            save.get("trust_url").and_then(Value::as_str),
            (!settled).then_some(remote)
        );
        let persisted = read_json(&f.config);
        assert_eq!(persisted["hubs"]["work"]["url"], "local://");
        assert_eq!(persisted["hubs"]["work"]["trust"], "trusted");
        for bound in [None, Some("local://")] {
            let mut action = json!({"op":"setup_save_hub","edit":true,"original_name":"work","trust":"untrusted"});
            if let Some(url) = bound {
                action["trust_url"] = json!(url);
            }
            let (status, receipt) = f.action(action);
            assert_eq!(status, 400, "{receipt}");
            assert!(
                receipt.to_string().contains("local:// must be trusted"),
                "{receipt}"
            );
            assert_eq!(read_json(&f.config), persisted);
        }
        if !settled {
            let start = l.frames.len();
            f.action_ok(json!({"op":"setup_save_hub","edit":true,"original_name":"work","url":remote,"trust":"trusted","request_id":"restore-remote"}));
            f.action_ok(json!({"op":"open_settings","hub":"local"}));
            wait(|| {
                l.pump();
                let frames = &l.frames[start..];
                frames.iter().any(|frame| {
                    frame["op"] == "settings" && frame["request_id"] == "restore-remote"
                }) && frames.iter().any(|frame| {
                    frame["op"] == "settings"
                        && frame["request_id"].is_null()
                        && frame["settings"]["hubs"].as_array().is_some_and(|hubs| {
                            hubs.iter()
                                .any(|hub| hub["name"] == "work" && hub["url"] == remote)
                        })
                })
            });
        }
    }
}

fn recording_hub_mounts(f: &Fixture, mount_port: u16, token: &str, control_token: &str) -> usize {
    let hub = |dir: &str, token: &str| {
        let upstream = port();
        f.spawn(
            NATIVE,
            &[
                "hub",
                "--bind",
                "127.0.0.1",
                "--port",
                &upstream.to_string(),
                "--data-dir",
                f.dir.join(dir).to_str().unwrap(),
                "--auth",
                "token",
                "--token",
                token,
            ],
            &[],
        );
        wait(|| std::net::TcpStream::connect(("127.0.0.1", upstream)).is_ok());
        upstream
    };
    let upstream = hub("hub-a", token);
    let control_upstream = hub("hub-b", control_token);
    // Route each mount to its own Hub. Record the credential class, never the header value.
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
   if not line.lower().startswith(b'host:'):
    headers.append(line)
   if line.lower().startswith(b'content-length:'):
    length = int(line.split(b':', 1)[1])
  if not 0 <= length <= 65536: return
  request_body = self.rfile.read(length)
  if len(request_body) != length: return
  for prefix, backend in ((b'/team/%20', sys.argv[2]), (b'/team', sys.argv[3])):
   if path.startswith(prefix + b'/'):
    suffix = path[len(prefix):]
    break
  else:
   self.wfile.write(b'HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n')
   return
  auth = [h.split(b':', 1)[1].strip() for h in headers if h.lower().startswith(b'authorization:')]
  # Emit the record and newline in one pipe write; other requests run concurrently.
  sys.stdout.write(json.dumps(dict(op='request', path=path.decode('ascii'), mount=prefix.decode(),
                        auth='none' if not auth else 'control' if auth == [b'Bearer ' + sys.argv[4].encode()] else 'other')) + '\n')
  headers.append(b'Host: 127.0.0.1:' + backend.encode('ascii') + b'\r\n')
  with socket.create_connection(('127.0.0.1', int(backend)), timeout=5) as remote:
   remote.settimeout(None)  # An idle SSE stream is still connected.
   remote.sendall(b' '.join((method, suffix, protocol)) + b'\r\n' + b''.join(headers) + b'\r\n' + request_body)
   with remote.makefile('rb', buffering=0) as source:
    try:
     shutil.copyfileobj(source, self.wfile)
    except OSError:
     pass
class Server(socketserver.ThreadingTCPServer):
 daemon_threads = True
with Server(('127.0.0.1', int(sys.argv[1])), Mount) as server:
 print('{"op":"ready"}', flush=True)
 server.serve_forever()
"#, &mount_port.to_string(), &upstream.to_string(), &control_upstream.to_string(), control_token], &[]);
    wait(|| f.frames_for(mount, "ready").next().is_some());
    mount
}

#[test]
fn stale_token_edit_is_rejected_before_contacting_the_replacement_hub() {
    let mount_port = port();
    let b = format!("http://127.0.0.1:{mount_port}/team");
    let a = format!("{b}/%20");
    let token_a = "fixture-a";
    let token_b = "fixture-b";
    let f = Fixture::new(json!({"hubs":{"work":{"url":a,"authMode":"token","token":token_a}}}));
    let mount = recording_hub_mounts(&f, mount_port, token_a, token_b);
    let mut l = RelayLoop::new(&f);
    l.until(|s| s.menu("header").is_object());
    l.control("open_settings");
    l.control("settings_tab:hubs");
    l.until(|s| s.settings("hub_options:work").is_object());
    l.control("hub_options:work");
    l.control("edit_hub:work");
    assert_eq!(inspect(&f, l.ui).settings("settings_hub_url")["text"], a);
    let draft = "fixture-replacement-a";
    l.input("settings_hub_token", draft);
    f.action_ok(
        json!({"op":"setup_save_hub","edit":true,"original_name":"work","url":b,"token":token_b}),
    );
    let before = read_json(&f.config);
    assert_eq!(before["hubs"]["work"]["token"], token_b);
    assert_eq!(before["hubs"]["work"]["trust"], "untrusted");
    // Deliberately submit before the background edit's receipt reaches the open form.
    l.control("submit_add_hub");
    let submitted = inspect(&f, l.ui);
    assert_ne!(
        submitted["pending_hub_save"],
        "",
        "{}",
        submitted.settings("add_hub_error")
    );
    let (save, settled) = stale_hub_save(&mut l, &a);
    assert_eq!(save["token"], draft);
    let error = settled.settings("add_hub_error");
    assert!(
        error["text"]
            .as_str()
            .is_some_and(|text| text.contains("Hub URL changed while editing")),
        "{error}"
    );
    assert_eq!(read_json(&f.config), before);
    wait(|| {
        f.frames_for(mount, "request")
            .any(|r| r["path"] == "/team/v1/events" && r["auth"] == "control")
    });

    // Reopen on B and deliberately retarget the profile to A with A's credentials.
    l.control("cancel_add_hub");
    let start = l.frames.len();
    f.action_ok(json!({"op":"open_settings","hub":"work"}));
    wait(|| {
        l.pump();
        l.frames[start..].iter().any(|frame| {
            frame["op"] == "settings"
                && frame["request_id"].is_null()
                && frame["settings"]["hubs"].as_array().is_some_and(|hubs| {
                    hubs.iter()
                        .any(|hub| hub["name"] == "work" && hub["url"] == b)
                })
        })
    });
    if inspect(&f, l.ui).settings("edit_hub:work").is_null() {
        l.control("hub_options:work");
    }
    l.control("edit_hub:work");
    assert_eq!(inspect(&f, l.ui).settings("settings_hub_url")["text"], b);
    l.input("settings_hub_url", &a);
    l.input("settings_hub_token", token_a);
    let retarget = l.frames.len();
    l.control("submit_add_hub");
    l.until(|s| s.settings("add_hub_form").is_null());
    let (save, status, _) = l
        .results
        .iter()
        .rev()
        .find(|(action, _, _)| action["op"] == "setup_save_hub")
        .unwrap();
    assert_eq!(*status, 200);
    assert_eq!(save["expected_url"], b);
    let saved = &read_json(&f.config)["hubs"]["work"];
    assert_eq!(saved["url"], a);
    assert_eq!(saved["token"], token_a);

    // Retargeting commits before the replacement transport is live. Finish
    // that independent authority transition before opening a new editor for
    // the equivalent-URL case, which must not retire the pending save.
    let live_a = |frame: &Value| {
        frame["hubs"].as_array().is_some_and(|hubs| {
            hubs.iter().any(|hub| {
                hub["name"] == "work"
                    && hub["endpoint"] == a
                    && hub["capabilities"]["sse_live"] == true
            })
        })
    };
    wait(|| l.frames[retarget..].iter().any(live_a) || l.pump_through(live_a));
    if inspect(&f, l.ui).settings("edit_hub:work").is_null() {
        l.control("hub_options:work");
    }
    l.control("edit_hub:work");
    // The fixture inherits alice; use a distinct handle to exercise an actual patch.
    assert_eq!(
        inspect(&f, l.ui).settings("settings_hub_user")["text"],
        "alice"
    );
    l.input("settings_hub_user", "bob");
    let equivalent = format!("{a}/");
    f.action_ok(json!({"op":"setup_save_hub","edit":true,"original_name":"work","url":equivalent}));
    let saves = f.frames_for(l.ui, "setup_save_hub").count();
    l.control("submit_add_hub");
    assert_eq!(f.frames_for(l.ui, "setup_save_hub").count(), saves + 1);
    let (stale, held) = stale_hub_save(&mut l, &a);
    assert_eq!(held.settings("settings_hub_user")["text"], "bob");
    assert_eq!(stale["user"], "bob");
    let unchanged = &read_json(&f.config)["hubs"]["work"];
    assert_eq!(unchanged["url"], equivalent);
    assert!(unchanged.get("user").is_none());
    l.control("cancel_add_hub");
    l.control("edit_hub:work");
    assert_eq!(
        inspect(&f, l.ui).settings("settings_hub_url")["text"],
        equivalent
    );
    l.input("settings_hub_user", "bob");
    let reviewed = submit_reviewed_hub(&mut l, &stale, &equivalent);
    assert_eq!(reviewed["user"], "bob");
    assert!(reviewed.get("token").is_none());
    let saved = &read_json(&f.config)["hubs"]["work"];
    assert_eq!(saved["url"], equivalent);
    assert_eq!(saved["user"], "bob");
    assert!(saved.get("expected_url").is_none());
    assert!(!f
        .frames_for(mount, "request")
        .any(|r| r["mount"] == "/team" && r["auth"] == "other"));
}

#[test]
fn edit_live_token_hub_keeps_stream_and_listener_only_at_the_same_endpoint() {
    let token = "fixture-token";
    let mount_port = port();
    let team = format!("http://127.0.0.1:{mount_port}/team");
    let endpoint = format!("{team}/%20");
    let saved_url = format!("{team}/ ");
    let f = Fixture::new(json!({"default_hub":"work","hubs":{
        "local":{"url":"local://"},
        "work":{"url":saved_url,"authMode":"token","token":token,"trust":"untrusted"}
    }}));
    let mount = recording_hub_mounts(&f, mount_port, token, "control-token");
    let (status, health) = http(mount_port, "/team/health", None);
    assert_eq!(status, 200, "negative control: {health}");
    let requests = |path: &str| {
        f.frames_for(mount, "request")
            .filter(|request| request["path"] == path)
            .count()
    };
    assert_eq!(requests("/team/health"), 1);
    let meta = f.provider("delivered_unconfirmed");
    let mut l = RelayLoop::new(&f);
    let target = f.tool(
        "cito_listen",
        json!({"hub":"work","scope":"workspace","about":"Review requests"}),
        meta,
    );
    let node = target["canonical_listener_id"].as_str().unwrap();
    let db = f.db("state.sqlite");
    let listener = || {
        db.query("SELECT status,binding_generation,hub_url FROM local_listeners WHERE hub='work' AND listener_id=?", &[json!(node)]).unwrap()[0].clone()
    };
    let work = |rows: &Value| {
        rows.as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "work")
            .unwrap()
            .clone()
    };
    wait(|| {
        requests("/team/%20/v1/events") > 0
            && work(&f.snapshot()["hubs"])["capabilities"]["sse_live"] == true
    });
    let binding = listener();
    assert_eq!(binding["status"], "ACTIVE");
    assert_eq!(binding["hub_url"], saved_url);
    let stream_count = requests("/team/%20/v1/events");
    l.until(|s| s.menu("header").is_object());
    l.control("open_settings");
    l.control("settings_tab:hubs");
    l.until(|s| !s.settings("hub_options:work").is_null());
    l.control("hub_options:work");
    f.send(l.ui, json!({"op":"test_settings_scroll","offset":0}));
    let click = |id: &str| {
        f.send(l.ui, json!({"op":"test_control","id":id,"pointer":true}));
        inspect(&f, l.ui)
    };
    let form = click("edit_hub:work");
    assert_eq!(form.settings("settings_hub_url")["text"], saved_url);
    assert_eq!(
        form.settings("settings_hub_trust_track")["selected_id"],
        "settings_hub_trust:untrusted"
    );
    let form = click("settings_hub_trust:trusted");
    assert_eq!(
        form.settings("settings_hub_trust_track")["selected_id"],
        "settings_hub_trust:trusted"
    );
    let health_count = requests("/team/%20/health");
    assert_ne!(click("submit_add_hub")["pending_hub_save"], "");
    let settled = l.until(|s| s["pending_hub_save"] == "");
    let (save, status, response) = l
        .results
        .iter()
        .find(|(action, _, _)| action["op"] == "setup_save_hub")
        .unwrap();
    assert_eq!(*status, 200, "{response}");
    assert!(settled.settings("add_hub_form").is_null());
    assert!(
        save.get("url").is_none(),
        "trust-only save included URL: {save}"
    );
    assert_eq!(save["trust_url"], saved_url);
    assert_eq!(save["trust"], "trusted");
    let saved = &read_json(&f.config)["hubs"]["work"];
    assert_eq!(
        saved["url"].as_str().unwrap().as_bytes(),
        saved_url.as_bytes()
    );
    assert_eq!(saved["authMode"], "token");
    assert_eq!(saved["token"], token);
    assert_eq!(saved["trust"], "trusted");
    let snapshot = f.snapshot();
    for hub in [work(&snapshot["hubs"]), work(&snapshot["settings"]["hubs"])] {
        assert_eq!(hub["url"], saved_url);
        assert_eq!(hub["endpoint"], endpoint);
        assert_eq!(hub["trust"], "trusted");
        assert_eq!(hub["capabilities"]["sse_live"], true);
    }
    assert_eq!(listener(), binding);
    // A metadata-only edit reuses the admitted credentials and live stream.
    assert_eq!(requests("/team/%20/health"), health_count);
    assert_eq!(requests("/team/%20/v1/events"), stream_count);
    assert_eq!(requests("/team/health"), 1);
    assert_eq!(requests("/team/v1/events"), 0);
    assert_eq!(requests("/team/v1/rpc"), 0);

    l.control("edit_hub:work");
    let previews = f.frames_for(l.ui, "paste_hub_invite").count();
    l.input("settings_hub_name", "");
    assert_eq!(f.frames_for(l.ui, "paste_hub_invite").count(), previews + 1);
    let hint = latest(&f, l.ui, "paste_hub_invite");
    assert_eq!(hint["invite"], endpoint);
    assert_eq!(hint["original_name"], "work");
    assert_eq!(hint["parse_only"], true);
    let form = l.until(|s| s.settings("hub_default_name")["hidden"] == false);
    assert_eq!(requests("/team/health"), 1);
    assert_eq!(requests("/team/%20/v1/events"), stream_count);
    assert_eq!(form.settings("settings_hub_url")["text"], saved_url);
    assert_eq!(
        form.settings("settings_hub_trust_track")["selected_id"],
        "settings_hub_trust:trusted"
    );
    l.control("cancel_add_hub");

    // The submitted URL is normalized before the trust binding is compared.
    f.action_ok(json!({"op":"setup_save_hub","edit":true,"original_name":"work","url":format!("{endpoint}/ "),"trust":"trusted","trust_url":endpoint}));
    let saved = &read_json(&f.config)["hubs"]["work"];
    assert_eq!(saved["url"], format!("{endpoint}/"));
    assert_eq!(saved["token"], token);
    assert_eq!(saved["trust"], "trusted");
    l.until(|s| {
        s.settings("edit_hub:work").is_object()
            && work(&f.snapshot()["settings"]["hubs"])["trust"] == "trusted"
    });
    let equivalent = format!("{endpoint}//");
    // A reachable 404 is a rejected non-Hub, not an admissible replacement.
    // An unreachable endpoint still commits, and must fence the old binding.
    let distinct = format!("http://127.0.0.1:{}/team-other", port());
    for (url, same) in [(&equivalent, true), (&distinct, false)] {
        l.control("edit_hub:work");
        let form = inspect(&f, l.ui);
        assert_eq!(
            form.settings("settings_hub_auth_track")["selected_id"],
            "settings_hub_auth:token"
        );
        assert_eq!(form.settings("settings_hub_token")["secure"], true);
        l.input("settings_hub_token", "");
        assert_eq!(
            form.settings("settings_hub_trust_track")["selected_id"],
            "settings_hub_trust:trusted"
        );
        if !same {
            l.control("settings_hub_trust:trusted");
        }
        l.input("settings_hub_url", url);
        l.control("submit_add_hub");
        let settled = l.until(|s| s["pending_hub_save"] == "");
        let (save, status, response) = l
            .results
            .iter()
            .rev()
            .find(|(a, _, _)| a["op"] == "setup_save_hub")
            .unwrap();
        assert_eq!(*status, 200, "{response}");
        assert!(settled.settings("add_hub_form").is_null());
        assert_eq!(save["url"], *url);
        assert!(save.get("token").is_none());
        assert!(save.get("auth_mode").is_none());
        assert_eq!(
            save.get("trust").and_then(Value::as_str),
            (!same).then_some("trusted")
        );
        assert_eq!(
            save.get("trust_url").and_then(Value::as_str),
            (!same).then_some(equivalent.as_str())
        );
        let saved = &read_json(&f.config)["hubs"]["work"];
        assert_eq!(saved["url"], *url);
        assert_eq!(saved["authMode"], if same { "token" } else { "none" });
        assert_eq!(saved["trust"], if same { "trusted" } else { "untrusted" });
        assert_eq!(
            saved.get("token").and_then(Value::as_str),
            same.then_some(token)
        );
        let snapshot = f.snapshot();
        for hub in [work(&snapshot["hubs"]), work(&snapshot["settings"]["hubs"])] {
            assert_eq!(hub["url"], *url);
            assert_eq!(
                hub["endpoint"],
                if same { &endpoint } else { &distinct }.as_str()
            );
            assert_eq!(hub["capabilities"]["sse_live"], same);
        }
        if same {
            let mut expected = binding.clone();
            expected["hub_url"] = saved["url"].clone();
            assert_eq!(listener(), expected);
            assert_eq!(requests("/team/%20/v1/events"), stream_count);
        } else {
            let row = listener();
            assert_eq!(row["status"], "FENCED_INACTIVE");
            assert_eq!(row["hub_url"], equivalent);
        }
    }
}

#[test]
fn r1_real_daemon_gateway_and_personal_settings_settle_independently() {
    let f = Fixture::new(json!({}));
    f.provider("delivered_unconfirmed");
    let plugin = f.state.join("plugins/channel");
    fs::create_dir_all(&plugin).unwrap();
    fs::write(plugin.join("plugin.json"),json!({"id":"channel","kind":"human-channel","scope":"hub","displayName":"Messenger","setupGuide":["Create a gateway credential with your provider.","Save it once, then pair your personal account."],
        "command":["python3",root().join("crates/cito-native/tests/hub/channel.py")],"pairing":{"supported":true},"fields":[
        {"key":"credential","label":"Gateway Token","scope":"hub","type":"secret","required":true},
        {"key":"address","label":"Personal Address","scope":"user","type":"string","required":true}]}).to_string()).unwrap();
    let mut l = RelayLoop::new(&f);
    l.until(|s| s.menu("header").is_object());
    l.control("open_settings");
    l.until(|s| s["settings_open"] == true);
    l.control("settings_tab:channels");
    let s = l.until(|s| !s.settings("save_hub_service:channel").is_null());
    assert!(s.settings("stratum_user:channel").is_null());
    for id in [
        "channel_field:channel:address",
        "pair_channel:channel",
        "test_channel:channel",
        "save_channel:channel",
    ] {
        assert!(s.settings(id).is_null(), "{id}");
    }
    let before = f.frames(l.ui).len();
    for id in [
        "pair_channel:channel",
        "test_channel:channel",
        "save_channel:channel",
    ] {
        l.control(id);
    }
    inspect(&f, l.ui);
    assert_eq!(
        f.frames(l.ui).len(),
        before,
        "Disabled controls cannot emit actions"
    );
    l.snapshot("settings", "r1_gateway_unconfigured.png");
    l.input("channel_field:channel:credential", "gateway-one");
    l.control("save_hub_service:channel");
    l.until(|s| s.settings("edit_hub_service:channel")["text"] == "Manage Service…");
    assert!(f
        .db("hub.sqlite")
        .query(
            "SELECT * FROM hub_human_channels WHERE plugin_id='channel'",
            &[]
        )
        .unwrap()
        .is_empty());
    assert_eq!(f.db("hub.sqlite").query("SELECT json_extract(config_json,'$.credential') AS credential FROM hub_plugin_services WHERE plugin_id='channel'",&[]).unwrap()[0]["credential"],"gateway-one");
    l.snapshot("settings", "r1_gateway_active_collapsed.png");
    l.control("edit_hub_service:channel");
    l.until(|s| !s.settings("channel_field:channel:credential").is_null());
    l.snapshot("settings", "r1_gateway_active_expanded.png");
    l.control("save_hub_service:channel");
    l.until(|s| s.settings("edit_hub_service:channel")["text"] == "Manage Service…");
    assert_eq!(
        l.results
            .iter()
            .rev()
            .find(|(a, _, _)| a["op"] == "save_hub_service")
            .unwrap()
            .0["values"],
        json!({}),
        "Acknowledged secrets must not be resubmitted"
    );
    // Submit both scopes before pumping the daemon, then request a background
    // settings snapshot. Both request acknowledgements must reach the real UI.
    let frame_start = l.frames.len();
    l.control("edit_hub_service:channel");
    l.input("channel_field:channel:credential", "gateway-overlap");
    l.control("save_hub_service:channel");
    l.input("channel_field:channel:address", "personal-room");
    l.control("save_channel:channel");
    let mut saves = Vec::new();
    wait(|| {
        saves = f
            .frames(l.ui)
            .into_iter()
            .filter(|a| {
                (a["op"] == "save_hub_service"
                    && a["values"] == json!({"credential":"gateway-overlap"}))
                    || (a["op"] == "channel_save" && a["values"]["address"] == "personal-room")
            })
            .collect();
        saves.len() == 2
    });
    assert_ne!(saves[0]["request_id"], saves[1]["request_id"]);
    l.control("open_settings");
    let refresh = latest(&f, l.ui, "open_settings");
    assert!(refresh["request_id"].is_string());
    wait(|| {
        l.pump();
        let frames = &l.frames[frame_start..];
        frames.iter().enumerate().any(|(index, frame)| {
            frame["op"] == "settings"
                && frame["hub"] == "local"
                && frame["request_id"] == refresh["request_id"]
                && frame["source_op"] == "open_settings"
                && frame["ok"] == true
                && saves.iter().all(|save| {
                    frames[..index].iter().any(|ack| {
                        ack["op"] == "settings" && ack["request_id"] == save["request_id"]
                    })
                })
        })
    });
    let s = inspect(&f, l.ui);
    assert_eq!(s.settings("toggle_channel:channel")["text"], "Pause");
    assert_eq!(
        s.settings("toggle_channel:channel")["accessibility_label"],
        "Pause Messenger"
    );
    assert_eq!(
        s.settings("edit_hub_service:channel")["text"],
        "Manage Service…"
    );
    l.control("toggle_channel:channel");
    let resumed = l.until(|s| s.settings("toggle_channel:channel")["text"] == "Resume");
    assert_eq!(
        resumed.settings("toggle_channel:channel")["accessibility_label"],
        "Resume Messenger"
    );
    let paused = f
        .db("hub.sqlite")
        .query(
            "SELECT * FROM hub_human_channels WHERE plugin_id='channel'",
            &[],
        )
        .unwrap();
    l.control("edit_hub_service:channel");
    l.until(|s| !s.settings("channel_field:channel:credential").is_null());
    l.input("channel_field:channel:credential", "gateway-two");
    l.control("save_hub_service:channel");
    l.until(|s| s.settings("edit_hub_service:channel")["text"] == "Manage Service…");
    assert_eq!(
        f.db("hub.sqlite")
            .query(
                "SELECT * FROM hub_human_channels WHERE plugin_id='channel'",
                &[]
            )
            .unwrap(),
        paused,
        "Gateway rotation cannot change/resume the personal binding"
    );
    l.control("edit_user_channel:channel");
    l.control("pair_channel:channel");
    l.until(|s| !s.settings("pairing_instruction:channel").is_null());
    l.snapshot("settings", "r1_pairing_real_code.png");
    l.control("test_channel:channel");
    l.until(|s| s.settings("settings_channel_detail:channel")["text"] == "Fixture test succeeded");
    for op in ["state", "settings", "pair_code", "channel_test_result"] {
        assert!(
            l.frames.iter().any(|frame| frame["op"] == op),
            "Missing real daemon frame: {op}"
        );
    }
}

#[test]
fn r3_r5_real_daemon_hub_and_composer_errors_and_retina_states() {
    let f = Fixture::new(json!({"host_hub":{"bind":"127.0.0.1","port":port()}}));
    f.provider("delivered_unconfirmed");
    let fixture_manifest = f.state.join("plugins/fixture/plugin.json");
    let mut descriptor: Value =
        serde_json::from_slice(&fs::read(&fixture_manifest).unwrap()).unwrap();
    descriptor["reloadCommand"] = json!("/refresh");
    fs::write(fixture_manifest, descriptor.to_string()).unwrap();
    let mut l = RelayLoop::new(&f);
    l.until(|s| s.menu("header").is_object());
    l.control("open_settings");
    l.until(|s| s["settings_open"] == true);
    l.control("settings_tab:hubs");
    l.control("open_add_hub");
    l.control("submit_add_hub");
    l.until(|s| {
        s.settings("add_hub_error")["text"] == "Hub URL must start with http:// or https://."
    });
    l.snapshot("settings", "r3_add_hub_validation.png");
    l.input("settings_hub_name", "Office Mac");
    l.input("settings_hub_url", "http://");
    l.until(|s| {
        s.settings("add_hub_error")["text"]
            == "Enter a Hub URL using HTTP or HTTPS, without credentials, query, or fragment."
    });
    l.control("submit_add_hub");
    assert_eq!(f.frames_for(l.ui, "setup_save_hub").count(), 0);
    l.snapshot("settings", "r3_add_hub_invalid_url.png");
    // Exercise a daemon-owned rejection too: invalid URLs no longer reach save.
    l.input("settings_hub_url", &format!("http://127.0.0.1:{}", port()));
    l.input("settings_hub_user", "invalid user");
    l.control("submit_add_hub");
    l.until(|s| {
        s.settings("add_hub_error")["text"]
            .as_str()
            .is_some_and(|message| message.to_lowercase().contains("user"))
    });
    l.snapshot("settings", "r3_add_hub_daemon_error.png");
    l.input("settings_hub_user", "");
    let persisted = || serde_json::from_slice::<Value>(&fs::read(&f.config).unwrap()).unwrap();
    for (name, url, canonical) in [
        (
            "Office Mac",
            format!("http://127.0.0.1:{}/", port()).as_str(),
            "Office-Mac",
        ),
        ("", "  https://studio.example.com/  ", "studio"),
    ] {
        if name.is_empty() {
            l.control("open_add_hub");
        }
        l.input("settings_hub_name", name);
        l.input("settings_hub_url", url);
        if name.is_empty() {
            l.until(|s| s.settings("hub_default_name")["text"] == format!("Default: {canonical}"));
        } else {
            l.control("settings_hub_auth:none");
            l.control("settings_hub_trust:trusted");
        }
        l.control("submit_add_hub");
        l.until(|s| {
            s.settings("add_hub_form").is_null()
                && !s.settings(&format!("settings_hub:{canonical}")).is_null()
        });
        let (action, status, _) = l
            .results
            .iter()
            .rev()
            .find(|(action, _, _)| action["op"] == "setup_save_hub" && action["name"] == canonical)
            .unwrap();
        assert_eq!(*status, 200);
        assert!(action["request_id"].is_string());
        let (auth, trust) = if name.is_empty() {
            assert_eq!(action["expected_name"], canonical);
            (None, None)
        } else {
            (Some("none"), Some("trusted"))
        };
        assert_eq!(action.get("auth_mode").and_then(Value::as_str), auth);
        assert_eq!(action.get("trust").and_then(Value::as_str), trust);
        let expected_trust = trust.unwrap_or("untrusted");
        assert_eq!(persisted()["hubs"][canonical]["trust"], expected_trust);
        let receipt = l
            .frames
            .iter()
            .find(|frame| {
                frame["op"] == "settings"
                    && frame["ok"] == true
                    && frame["hub"] == canonical
                    && frame["source_op"] == action["op"]
                    && frame["request_id"] == action["request_id"]
            })
            .expect("Missing correlated Hub save receipt");
        let projected_hub = receipt["settings"]["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|hub| hub["name"] == canonical)
            .expect("Saved Hub missing from settings projection");
        assert_eq!(projected_hub["trust"], expected_trust);
        l.control(&format!("hub_options:{canonical}"));
        l.control(&format!("edit_hub:{canonical}"));
        assert_eq!(
            inspect(&f, l.ui).settings("settings_hub_trust_track")["selected_id"],
            format!("settings_hub_trust:{expected_trust}")
        );
        l.control("cancel_add_hub");
        l.control(&format!("remove_hub:{canonical}"));
        l.control("confirmation_accept");
        l.until(|s| s.settings(&format!("settings_hub:{canonical}")).is_null());
        let removal = latest(&f, l.ui, "setup_remove_hub");
        assert!(persisted()["hubs"][canonical].is_null());
        let receipt = l
            .frames
            .iter()
            .find(|frame| frame["request_id"] == removal["request_id"])
            .expect("Correlated Hub removal receipt");
        assert_eq!(receipt["target"]["hub"], canonical);
        assert_eq!(receipt["committed"], true);
        assert!(receipt["receipt_authority"].is_null());
        assert!(receipt["settings"]["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["name"] != canonical));
    }
    l.control("open_add_hub");
    l.input("settings_hub_name", "scratch");
    l.input("settings_hub_url", &format!("http://127.0.0.1:{}", port()));
    l.control("submit_add_hub");
    let saved = l.until(|s| {
        s.settings("add_hub_form").is_null() && !s.settings("settings_hub:scratch").is_null()
    });
    let advisory = saved.settings("settings_error_label");
    assert_eq!(advisory["diagnostic_tone"], "advisory");
    assert_eq!(
        advisory["text"],
        "Hub saved, but it could not be reached right now. Cito will retry automatically."
    );
    l.control("dismiss_settings_error");
    // The same form remains open through validation and daemon errors, and closes
    // only on a real settings/state acknowledgement of the saved Hub.
    let hubs = inspect_mounted(&f, l.ui);
    assert_eq!(
        hubs.settings("connected_hubs_heading")["text"],
        "Connected Hubs"
    );
    assert!(
        hubs.settings("settings_hub:scratch")["y"].as_f64().unwrap()
            > hubs.settings("host_hub_card")["y"].as_f64().unwrap()
    );
    l.control("toggle_host_hub");
    l.until(|s| s.settings("toggle_host_hub")["text"] == "Stop Sharing");
    l.control("host_hub_options");
    let sharing = inspect(&f, l.ui);
    assert_eq!(
        sharing.settings("host_hub_trust_track")["selected_id"],
        "host_hub_trust:untrusted"
    );
    let committed_port = persisted()["host_hub"]["port"].clone();
    let reserved = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let draft_port = reserved.local_addr().unwrap().port();
    l.input("host_hub_port", &draft_port.to_string());
    let diagnostic_before_trust =
        inspect(&f, l.ui).settings("settings_error_label")["text"].clone();
    l.control("host_hub_trust:trusted");
    let settled = l.until(|s| {
        s["pending_controls"] == json!([])
            && s.settings("host_hub_trust_track")["selected_id"] == "host_hub_trust:trusted"
    });
    assert!(settled.settings("host_hub_error").is_null());
    assert_eq!(
        settled.settings("settings_error_label")["text"],
        diagnostic_before_trust
    );
    assert_eq!(
        settled.settings("host_hub_port")["text"],
        draft_port.to_string()
    );
    assert_eq!(persisted()["host_hub"]["trust"], "trusted");
    assert_eq!(persisted()["host_hub"]["port"], committed_port);
    let (action, status, _) = l
        .results
        .iter()
        .rev()
        .find(|(action, _, _)| action["op"] == "set_host_hub")
        .unwrap();
    assert_eq!(*status, 200);
    assert_eq!(action["target"], "trust");
    assert_eq!(action["trust"], "trusted");
    for field in ["auth_mode", "enabled", "port"] {
        assert!(action.get(field).is_none());
    }
    let receipt = l
        .frames
        .iter()
        .find(|frame| {
            frame["op"] == "settings"
                && frame["source_op"] == action["op"]
                && frame["request_id"] == action["request_id"]
                && frame["ok"] == true
        })
        .expect("Missing correlated host trust receipt");
    assert_eq!(receipt["settings"]["host_hub"]["trust"], "trusted");
    let (results_before_apply, frames_before_apply) = (l.results.len(), l.frames.len());
    // Keep this port reserved through the trust round-trip, then let the daemon bind it.
    drop(reserved);
    l.control("apply_host_hub_port");
    let healthy = l.until_frame(|s| s.settings("apply_host_hub_port")["text"] == "✓ Saved");
    let (action, status, _) = l.results[results_before_apply..]
        .iter()
        .find(|(action, _, _)| action["op"] == "set_host_hub")
        .expect("Missing Apply port action");
    assert_eq!(*status, 200);
    assert_eq!(action["port"], draft_port);
    assert!(action["request_id"].is_string());
    let receipt = l.frames[frames_before_apply..]
        .iter()
        .find(|frame| {
            frame["op"] == "settings"
                && frame["source_op"] == action["op"]
                && frame["request_id"] == action["request_id"]
        })
        .expect("Missing correlated Apply port receipt");
    assert_eq!(receipt["ok"], true);
    assert_eq!(receipt["committed"], true);
    assert_eq!(receipt["settings"]["host_hub"]["port"], draft_port);
    assert_eq!(receipt["settings"]["host_hub"]["running"], true);
    assert_eq!(persisted()["host_hub"]["port"], draft_port);
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let busy = occupied.local_addr().unwrap().port().to_string();
    l.input("host_hub_port", &busy);
    l.control("apply_host_hub_port");
    let failed_port = l.until(|s| !s.settings("host_hub_error").is_null());
    assert_eq!(
        failed_port.settings("settings_error_label")["text"],
        healthy.settings("settings_error_label")["text"]
    );
    assert_eq!(
        failed_port.settings("host_hub_endpoint")["text"],
        healthy.settings("host_hub_endpoint")["text"]
    );
    assert_eq!(failed_port.settings("copy_hub_invite")["enabled"], true);
    assert_eq!(
        failed_port.settings("host_hub_error")["text"],
        "Cannot start sharing: Address already in use"
    );
    assert!(failed_port.settings("host_hub_error")["tooltip"]
        .as_str()
        .unwrap()
        .contains("Cannot start sharing:"));
    l.snapshot("settings", "r3_host_hub_error.png");
    l.control("settings_tab:apps");
    l.control("settings_tab:hubs");
    let s = l.until(|s| s.settings("host_hub_port")["text"] == busy);
    assert_eq!(s.settings("host_hub_port")["text"], busy);
    assert_eq!(
        s.settings("host_hub_trust_track")["selected_id"],
        "host_hub_trust:trusted"
    );
    l.control("dismiss_settings_error");
    l.until(|s| s.settings("settings_error_banner").is_null());
    l.control("paste_hub_invite");
    l.until(|s| {
        s.settings("settings_error_label")["text"]
            .as_str()
            .is_some_and(|t| t.contains("Clipboard"))
    });
    l.control("dismiss_settings_error");
    // JSON invites use the daemon parser. CLI/URL formats are also exercised by
    // the invite round-trip and parser tests, without connecting to real services.
    f.send(l.ui,json!({"op":"test_clipboard","text":json!({"name":"pasted","url":format!("http://127.0.0.1:{}",port())}).to_string()}));
    l.control("paste_hub_invite");
    let review = l.until(|s| s.settings("settings_hub_name")["text"] == "pasted");
    assert_eq!(review.settings("submit_add_hub")["text"], "Join Hub");
    assert!(persisted()["hubs"]["pasted"].is_null());
    l.control("submit_add_hub");
    l.until(|s| !s.settings("settings_hub:pasted").is_null());
    for hub in ["pasted", "scratch"] {
        l.control(&format!("hub_options:{hub}"));
        l.control(&format!("remove_hub:{hub}"));
        l.control("confirmation_accept");
        l.until(|s| s.settings(&format!("settings_hub:{hub}")).is_null());
    }
    l.control("close_settings");
    l.until(|s| s["settings_open"] == false);

    // A real plugin discovery response travels through SessionActivity, snapshot,
    // and the UI, including Listen and command-copy rows in the unified scroll document.
    let options = f.state.join("plugins/fixture/options.json");
    let sessions:Vec<Value>=(0..5).map(|i|json!({"harness":"fixture","session_id":format!("reload-{i}"),"title":"Work session","cwd":"/tmp","endpoint_pid":std::process::id(),"needs_reload":i%2==0,"reload_command":descriptor["reloadCommand"],"reload_hint":"Run /refresh in Fixture to enable 1-click listen"})).collect();
    fs::write(&options,json!({"session_id":"session-1","status":"alive","outcome":"delivered_unconfirmed","sessions":sessions}).to_string()).unwrap();
    f.action_ok(json!({"op":"setup_apply","harness":"fixture"}));
    f.send(l.ui, json!({"op":"test_menu_open"}));
    l.until(|s| s.menu("toggle_available").is_object());
    l.control("toggle_available");
    l.until(|s| !s.menu("reload:fixture:reload-0").is_null());
    l.snapshot("menu", "r4_needs_reload_candidates.png");
    l.control("open_settings");
    let pending = l.until(|s| {
        s.settings("settings_app_status:fixture")["text"]
            .as_str()
            .is_some_and(|text| text.starts_with("Reload Needed"))
    });
    assert_eq!(
        pending.settings("app_maintenance:fixture")["menu_titles"],
        json!(["Check & Repair", "Disconnect"])
    );
    l.control("close_settings");
    f.send(l.ui, json!({"op":"test_menu_open"}));
    l.until(|s| s["popover_shown"] == true);
    l.control("reload:fixture:reload-0");
    l.until(|s| s["clipboard"] == "/refresh");
    l.until(|s| s.menu("listen:fixture:reload-1")["enabled"] == true);
    l.control("listen:fixture:reload-1");
    l.until(|s| !s.menu("menu_error_row").is_null());
    l.snapshot("menu", "r3_menu_error.png");
    l.control("dismiss_menu_error");
    l.until(|s| s.menu("menu_error_row").is_null());

    // Own rows intentionally have no Message action. Use a second principal
    // on the real shared Hub for both the rejected and accepted send paths.
    f.action_ok(json!({"op":"set_host_hub","enabled":true,"port":0,"auth_mode":"none"}));
    let shared = f.snapshot()["settings"]["host_hub"]["port"]
        .as_u64()
        .unwrap();
    let remote = Fixture::new(
        json!({"hubs":{"work":{"url":format!("http://127.0.0.1:{shared}"),"user":"bob"}}}),
    );
    let caller = remote.provider("delivered");
    remote.daemon(&[]);
    remote.tool(
        "cito_listen",
        json!({"hub":"work","about":"Send target","scope":"workspace"}),
        caller,
    );
    let target = remote
        .rows("SELECT public_id FROM local_listeners WHERE hub='work' AND harness='fixture'")[0]
        ["public_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let msg = format!("msg_dir:{target}");
    l.control("open_directory");
    l.until(|s| {
        s["directory_open"] == true && s.directory(&format!("dir_title:{target}")).is_object()
    });
    l.control(&format!("dir_peer:{target}"));
    assert_eq!(inspect(&f, l.ui).directory(&msg)["hidden"], false);
    l.snapshot("directory", "r5_real_directory.png");
    let db = f.db("hub.sqlite");
    db.execute("CREATE TRIGGER reject_send BEFORE INSERT ON hub_signals BEGIN SELECT RAISE(ABORT,'message storage unavailable'); END", &[]).unwrap();
    l.control(&msg);
    l.until(|s| s["composer_open"] == true);
    f.send(
        l.ui,
        json!({"op":"test_composer_input","value":"Closed-loop message"}),
    );
    l.control("composer_send");
    let s = l.until(|s| {
        s.directory("composer_error")["text"]
            .as_str()
            .is_some_and(|text| !text.is_empty())
    });
    assert_eq!(s.directory("composer_input")["text"], "Closed-loop message");
    l.snapshot("directory", "r3_real_composer_error.png");
    l.control("composer_cancel");
    l.until(|s| s.directory("confirmation_accept")["text"] == "Discard Draft");
    l.control("confirmation_accept");
    assert_idle_directory_composer(&l.until(|s| s["composer_target"] == ""));
    db.execute("DROP TRIGGER reject_send", &[]).unwrap();
    l.control(&msg);
    l.until(|s| s["composer_open"] == true);
    f.send(
        l.ui,
        json!({"op":"test_composer_input","value":"Closed-loop delivery"}),
    );
    l.control("composer_send");
    assert_idle_directory_composer(&l.until(|s| s["composer_target"] == ""));
    l.snapshot("directory", "r5_real_composer_acknowledged.png");
    for op in ["state", "settings", "directory", "composer_result", "error"] {
        assert!(
            l.frames.iter().any(|frame| frame["op"] == op),
            "Missing real daemon frame: {op}"
        );
    }
    // Both Apply submissions, the sharing toggle and inbound trust own correlated receipts.
    assert_eq!(
        l.results
            .iter()
            .filter(
                |(action, _, _)| action["op"] == "set_host_hub" && action["request_id"].is_string()
            )
            .count(),
        4
    );
    // Composer failures settle on their result frame; host errors retain the action tag.
    for (action, status, _) in &l.results {
        let result_op = match action["op"].as_str() {
            Some("send_signal") => "composer_result",
            Some("set_host_hub") if action["request_id"].is_string() => "settings",
            _ => continue,
        };
        assert!(!action["request_id"].as_str().unwrap().is_empty());
        assert!(l
            .frames
            .iter()
            .any(|frame| frame["op"] == result_op && frame["request_id"] == action["request_id"]));
        if *status >= 400 {
            let matching = l
                .frames
                .iter()
                .filter(|frame| frame["request_id"] == action["request_id"]);
            if result_op == "composer_result" {
                let receipts: Vec<_> = matching.collect();
                assert_eq!(
                    receipts.len(),
                    1,
                    "Composer failure owns one result: {receipts:?}"
                );
                assert_eq!(receipts[0]["op"], "composer_result");
                assert_eq!(receipts[0]["ok"], false);
                assert!(receipts[0]["error"]
                    .as_str()
                    .is_some_and(|error| !error.is_empty()));
                continue;
            }
            assert!(
                matching
                    .clone()
                    .any(|frame| (frame["ok"] == false || frame["op"] == "error")
                        && frame["source_op"] == action["op"]
                        && (frame["error"].is_string()
                            || frame["settings"]["host_hub"]["error"].is_string())),
                "Missing failure receipt for {action}: {:?}",
                matching.collect::<Vec<_>>()
            );
        }
    }
    for (name, success) in [("Office-Mac", false), ("scratch", true)] {
        let (action, _, _) = l
            .results
            .iter()
            .find(|(action, _, _)| action["op"] == "setup_save_hub" && action["name"] == name)
            .unwrap();
        assert!(!action["request_id"].as_str().unwrap().is_empty());
        let receipts: Vec<_> = l
            .frames
            .iter()
            .filter(|frame| {
                // Successful saves also publish the refreshed state projection.
                frame["source_op"] == action["op"]
                    && frame["request_id"] == action["request_id"]
                    && !(success && frame["op"] == "state")
            })
            .collect();
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0]["op"], "settings");
        assert_eq!(receipts[0]["ok"], success);
    }
}

#[test]
fn u3_u11_visual_states_strata_navigation_labels_and_retina_snapshots() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["settings_hub"] = json!("local");
    cfg["hubs"][1]["url"] = json!("https://cito.example.com");
    cfg["hubs"][1]["auth_mode"] = json!("oidc");
    cfg["channels"][0]["status"] = json!("not_configured");
    cfg["channels"][0]["hub_ready"] = json!(false);
    cfg["channels"][0]["fields"][0]["configured"] = json!(false);
    cfg["channels"][0]["fields"][0]["value"] = json!("");
    cfg["channels"][0]["setup_guide"] = json!([
        "1. Create a gateway credential with your provider.",
        "2. Save it once for everyone on this Hub."
    ]);
    cfg["hubs"][0]["name"] = json!("local");
    let mut frame = state();
    frame["hubs"][0]["name"] = json!("local");
    frame["listeners"] = json!([]);
    for hub in cfg["hubs"].as_array_mut().unwrap() {
        hub["human_paused"] = json!(true);
        hub["human_state_status"] = json!("current");
        hub["human_control_revision"] = json!(7);
    }
    frame["settings"] = cfg.clone();
    for hub in frame["hubs"].as_array_mut().unwrap() {
        hub["human_paused"] = json!(true);
        hub["human_state_status"] = json!("current");
        hub["human_control_revision"] = json!(7);
        hub["human_availability"] = json!("UNLISTENED");
    }
    frame["available"] =
        json!([{"harness":"fixture","session_id":"s1","title":"Work session","cwd":"/tmp"}]);
    send_ui_fixture(&f, p, frame.clone());
    assert_eq!(
        inspect(&f, p).menu("inbox_paused_notice")["text"],
        "Inbox paused"
    );
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");
    let s = inspect(&f, p);
    assert!(s.settings("inbox_control_bar")["height"].as_f64().unwrap() >= 48.0);
    assert_eq!(s.settings("toggle_inbox")["text"], "Resume Inbox");
    assert_eq!(s.settings("toggle_inbox")["enabled"], true);
    if std::env::var_os("CITO_TEST_SNAPSHOT_DIR").is_some() {
        render_png(&f, p, "menu", "menu_human_paused.png");
    } else {
        capture_png(
            &f,
            p,
            "menu",
            &f.home.join("menu_human_paused.png"),
            None,
            None,
        );
    }
    let rendered = inspect(&f, p);
    for item in nodes(&s["items"]) {
        if let Some(id) = item["id"].as_str().filter(|id| !id.is_empty()) {
            let restored = rendered.menu(id);
            for coordinate in ["x", "y", "width", "height"] {
                assert_eq!(
                    restored[coordinate], item[coordinate],
                    "Rendering must restore {id}.{coordinate}"
                );
            }
        }
    }
    for (status, expected) in [
        ("auth_required", "Sign-in required"),
        ("connecting", "Connecting…"),
        ("unreachable", "Hub unavailable"),
        ("error", "Hub unavailable"),
    ] {
        let mut unavailable = frame.clone();
        unavailable["hubs"][0]["status"] = json!(status);
        unavailable["settings"]["hubs"][0]["status"] = json!(status);
        send_ui_fixture(&f, p, unavailable);
        pick(&f, p, "menu_hub_picker", "local");
        let snapshot = inspect(&f, p);
        assert_eq!(snapshot.menu("header_subtitle")["text"], expected);
        assert_eq!(snapshot.settings("toggle_inbox")["enabled"], false);
        assert_eq!(snapshot.menu("inbox_notice_row")["height"], 30);
        render_png(&f, p, "menu", &format!("inbox_{status}.png"));
    }
    // Resume uses shared policy CAS and never sends a replacement description.
    for about in [
        Value::Null,
        json!("Human"),
        json!("You (@alice)"),
        json!("Release approvals"),
        json!("café notes"),
    ] {
        let mut paused = frame.clone();
        paused["hubs"][0]["human_about"] = about;
        send_ui_fixture(&f, p, paused.clone());
        assert_eq!(inspect(&f, p).menu("inbox_notice_row")["height"], 30);
        control(&f, p, "toggle_inbox");
        let resume = latest(&f, p, "human_inbox_update");
        assert_eq!(resume["hub"], "local");
        assert_eq!(resume["paused"], false);
        assert_eq!(resume["expected_control_revision"], 7);
        assert!(resume.get("about").is_none());
        paused["hubs"][0]["human_paused"] = json!(false);
        paused["hubs"][0]["human_control_revision"] = json!(8);
        paused["hubs"][0]["human_availability"] = json!("ACTIVE");
        paused["settings"]["hubs"][0]["human_paused"] = json!(false);
        paused["settings"]["hubs"][0]["human_control_revision"] = json!(8);
        paused["source_op"] = json!("human_inbox_update");
        paused["request_id"] = resume["request_id"].clone();
        send_ui_fixture(&f, p, paused);
        assert!(
            inspect(&f, p).settings("inbox_control_bar")["height"]
                .as_f64()
                .unwrap()
                >= 48.0
        );
    }
    send_ui_fixture(&f, p, frame.clone());
    control(&f, p, "open_settings");
    pick(&f, p, "channel_hub_picker", "local");
    control(&f, p, "settings_tab:apps");
    let s = inspect(&f, p);
    assert!(s.settings("onboarding_banner").is_null());
    assert!(s.settings("apps_next_step_callout").is_null());
    let tier = s.settings("settings_app_tier:cursor");
    assert_eq!(tier["text"], "Experimental");
    assert!(tier["width"].as_f64().unwrap() < 88.0);
    render_png(&f, p, "settings", "settings_apps.png");
    for tab in ["apps", "channels", "hubs"] {
        control(&f, p, &format!("settings_tab:{tab}"));
        let s = inspect(&f, p);
        assert!(s.settings("onboarding_banner").is_null());
        let height = if tab == "channels" { 330 } else { 368 };
        assert_eq!(s.settings(&format!("settings_{tab}_tab"))["height"], height);
    }
    control(&f, p, "settings_tab:channels");
    let s = inspect(&f, p);
    assert!(s.settings("onboarding_banner").is_null());
    assert_eq!(
        s.settings("settings_channel_status:channel")["text"],
        "Service Not Ready"
    );
    let hub = s.settings("stratum_hub:channel");
    assert!(s.settings("stratum_user:channel").is_null());
    assert!(nodes(&hub["children"])
        .iter()
        .any(|n| n["id"] == "channel_field:channel:secret"));
    assert!(!nodes(&hub["children"])
        .iter()
        .any(|n| n["id"] == "channel_field:channel:account"));
    assert_eq!(
        s.settings("stratum_hub_title:channel")["text"],
        "Human Channel Service"
    );
    assert!(s.settings("stratum_user_title:channel").is_null());
    render_png(&f, p, "settings", "settings_channels_unconfigured.png");
    f.send(p, json!({"op":"test_settings_scroll","offset":0}));
    render_png(&f, p, "settings", "settings_channels_unconfigured_node.png");
    f.send(p, json!({"op":"test_settings_scroll","offset":100000}));
    let before = f.frames(p).len();
    control(&f, p, "skip_channel:channel");
    assert_eq!(inspect(&f, p)["settings_tab"], "channels");
    assert_eq!(
        f.frames(p).len(),
        before,
        "Hidden prerequisite actions cannot mutate Hub state"
    );
    control(&f, p, "settings_tab:apps");
    assert!(inspect(&f, p).settings("apps_next_step_callout").is_null());
    cfg["channels"][0]["status"] = json!("pairing_pending");
    cfg["channels"][0]["hub_ready"] = json!(true);
    cfg["channels"][0]["fields"][0]["configured"] = json!(true);
    cfg["channels"][0]["pairing_instruction"] =
        json!("Send /start cito-abc123def4 to your account provider.");
    cfg["channels"][0]["pairing_command"] = json!("/start cito-abc123def4");
    f.send(p, json!({"op":"settings","settings":cfg}));
    control(&f, p, "settings_tab:channels");
    let s = inspect(&f, p);
    assert_eq!(s.settings("stratum_hub_status:channel")["hidden"], true);
    assert_eq!(
        s.settings("edit_hub_service:channel")["text"],
        "Manage Service…"
    );
    assert!(s.settings("clear_channel_service:channel").is_null());
    assert!(nodes(&s.settings("stratum_user:channel")["children"])
        .iter()
        .any(|n| n["id"] == "pairing_instruction:channel"));
    let copy = s.settings("copy_pair_command:channel");
    assert!(
        copy["label_measured_width"].as_f64().unwrap() <= copy["label_width"].as_f64().unwrap()
    );
    render_png(&f, p, "settings", "settings_channels_pairing.png");
    f.send(p, json!({"op":"test_settings_scroll","offset":0}));
    render_png(&f, p, "settings", "settings_channels_pairing_node.png");
    f.send(p, json!({"op":"test_settings_scroll","offset":100000}));
    control(&f, p, "copy_pair_command:channel");
    assert_eq!(inspect(&f, p)["clipboard"], "/start cito-abc123def4");
    cfg["channels"][0]["configured"] = json!(true);
    cfg["channels"][0]["status"] = json!("ready");
    cfg["channels"][0]["pairing_instruction"] = json!("");
    cfg["channels"][0]["pairing_command"] = json!("");
    cfg["channels"][0]["fields"][1]["configured"] = json!(true);
    cfg["channels"][0]["fields"][1]["value"] = json!("account-42");
    f.send(p, json!({"op":"settings","settings":cfg}));
    let paired = inspect(&f, p);
    assert!(
        paired.settings("stratum_user:channel")["height"]
            .as_f64()
            .unwrap()
            < 60.0
    );
    assert!(paired.settings("channel_field:channel:account").is_null());
    assert_eq!(
        paired.settings("channel_summary:channel")["text"],
        "account-42"
    );
    control(&f, p, "edit_user_channel:channel");
    assert!(!inspect(&f, p)
        .settings("channel_field:channel:account")
        .is_null());
    control(&f, p, "save_channel:channel");
    wait(|| f.frames_for(p, "channel_save").next().is_some());
    let save = f.frames_for(p, "channel_save").next_back().unwrap();
    assert!(!inspect(&f, p).settings("save_channel:channel").is_null());
    f.send(p,json!({"op":"settings","ok":true,"source_op":"channel_save","channel_id":"channel","hub":save["hub"],"request_id":save["request_id"],"settings":cfg}));
    let saved = inspect(&f, p);
    assert_eq!(
        saved.settings("stratum_hub_title:channel")["text"],
        "Human Channel · Replies enabled"
    );
    assert_eq!(saved.settings("stratum_hub_status:channel")["hidden"], true);
    for id in [
        "edit_hub_service",
        "test_channel",
        "toggle_channel",
        "edit_user_channel",
        "more_channel",
    ] {
        let button = saved.settings(&format!("{id}:channel"));
        assert!(
            button["label_width"].as_f64().unwrap()
                >= button["label_measured_width"].as_f64().unwrap(),
            "{id}: {button}"
        );
    }
    assert!(saved.settings("clear_channel_service:channel").is_null());
    assert_eq!(
        saved.settings("channel_summary:channel")["text"],
        "account-42 · ✓ Saved"
    );
    assert!(saved.settings("save_channel:channel").is_null());
    let reserved_toggle = saved.settings("toggle_channel:channel");
    for enabled in [false, true] {
        cfg["channels"][0]["enabled"] = json!(enabled);
        f.send(p, json!({"op":"settings","settings":cfg}));
        let toggled = inspect(&f, p).settings("toggle_channel:channel");
        let verb = if enabled { "Pause" } else { "Resume" };
        assert_eq!(toggled["text"], verb);
        assert_eq!(
            toggled["accessibility_label"],
            format!("{verb} Human Channel")
        );
        for dimension in ["x", "width"] {
            assert_eq!(
                toggled[dimension], reserved_toggle[dimension],
                "{dimension}"
            );
        }
        control(&f, p, "toggle_channel:channel");
        let pending = inspect(&f, p).settings("toggle_channel:channel");
        assert_eq!(
            pending["text"],
            if enabled { "Pausing…" } else { "Resuming…" }
        );
        assert_eq!(pending["width"], toggled["width"]);
        confirm_channel_action(&f, p, "channel_toggle");
    }
    render_png(&f, p, "settings", "settings_channels_paired.png");
    // An active pairing command always expands even an already configured account.
    cfg["channels"][0]["pairing_instruction"] = json!("Send /start cito-abc123def4 to @bot");
    cfg["channels"][0]["pairing_command"] = json!("/start cito-abc123def4");
    f.send(p, json!({"op":"settings","settings":cfg}));
    assert!(!inspect(&f, p)
        .settings("pairing_instruction:channel")
        .is_null());
    // Non-admins see their personal account without a shared-service wizard.
    cfg["channels"][0]["hub_provided"] = json!(true);
    cfg["channels"][0]["can_configure_hub"] = json!(false);
    cfg["channels"][0]["can_clear_hub"] = json!(false);
    cfg["channels"][0]["fields"][0]["hidden"] = json!(true);
    f.send(p, json!({"op":"settings","settings":cfg}));
    let s = inspect(&f, p);
    assert!(s.settings("channel_field:channel:secret").is_null());
    assert!(s.settings("clear_channel_service:channel").is_null());
    assert_eq!(s.settings("stratum_hub:channel")["height"], 36);
    assert!(s.settings("edit_hub_service:channel").is_null());
    render_png(&f, p, "settings", "r1_gateway_non_admin.png");
    cfg["channel_inventory_error"] = json!("Unable to load channel settings.");
    cfg["channels"] = Value::Null;
    f.send(p, json!({"op":"settings","settings":cfg}));
    let unavailable = inspect(&f, p);
    assert!(unavailable.settings("edit_hub_service:channel").is_null());
    assert_eq!(
        unavailable.settings("channel_inventory_error")["text"],
        "Unable to load channel settings."
    );
    assert!(
        !unavailable.settings("settings_channel:channel").is_null(),
        "retain the last inventory"
    );
    cfg["channel_inventory_error"] = Value::Null;
    cfg["host_hub"]["auth_mode"] = json!("token");
    cfg["host_hub"]["token"] = json!("12345678abcdef0123456789");
    cfg["host_hub"]["enabled"] = json!(true);
    cfg["host_hub"]["endpoint_url"] = json!("http://mac-studio.tailnet.ts.net:4291");
    cfg["host_hub"]["tailscale_url"] = cfg["host_hub"]["endpoint_url"].clone();
    cfg["host_hub"]["tailscale_invite_command"] =
        json!("cito setup --hub mac-studio --url http://mac-studio.tailnet.ts.net:4291");
    cfg["host_hub"]["invite_command"] = cfg["host_hub"]["tailscale_invite_command"].clone();
    cfg["host_hub"]["lan_url"] = json!("http://192.168.1.10:4291");
    cfg["host_hub"]["lan_invite_command"] =
        json!("cito setup --hub mac-studio --url http://192.168.1.10:4291");
    cfg["hubs"][1]["auth_mode"] = json!("oidc");
    cfg["hubs"][1]["status"] = json!("auth_required");
    cfg["hubs"][1]["can_login"] = json!(true);
    f.send(p, json!({"op":"settings","settings":cfg}));
    control(&f, p, "settings_tab:hubs");
    let sharing_toggle = inspect(&f, p).settings("toggle_host_hub");
    control(&f, p, "host_hub_options");
    for (running, error) in [
        (false, None),
        (false, Some("Address already in use")),
        (
            false,
            Some(
                "The port is already in use.\nStop the other service or choose a different port.\nThen apply the new port to resume sharing.",
            ),
        ),
        (false, Some("")),
        (true, Some("")),
        (true, Some("Hub listener failed")),
        (true, None),
    ] {
        let failure = error.filter(|message| !message.is_empty());
        cfg["host_hub"]["running"] = json!(running);
        cfg["host_hub"]["error"] = json!(error);
        f.send(p, json!({"op":"settings","settings":cfg}));
        let status = inspect(&f, p);
        let toggle = status.settings("toggle_host_hub");
        assert_eq!(toggle["text"], "Stop Sharing");
        let listener = status.settings("host_hub_live_state");
        if !running && failure.is_none() {
            assert_eq!(listener["hidden"], true);
            assert!(status.settings("host_hub_title")["text"].as_str().unwrap().ends_with("Starting…"));
        } else {
            assert_eq!(listener["hidden"], false);
            assert_eq!(listener["text"], if running { "Running" } else { "Unavailable" });
            assert!(listener["contrast"].as_f64().unwrap() >= 4.5);
        }
        assert_eq!(toggle["width"], sharing_toggle["width"]);
        assert_eq!(
            toggle["x"].as_f64().unwrap() + toggle["width"].as_f64().unwrap(),
            status.settings("host_hub_header")["width"]
                .as_f64()
                .unwrap()
                - 14.0
        );
        let prominent = status.settings("settings_tab:hubs")["background"].clone();
        let invite = status.settings("copy_hub_invite");
        if running && failure.is_none() {
            assert_ne!(toggle["background"], prominent);
            assert_eq!(invite["background"], prominent);
        } else {
            assert_ne!(invite["background"], prominent);
            if failure.is_none() {
                assert_ne!(toggle["background"], prominent);
            }
        }
        let warning = status.settings("host_hub_error");
        if !running && error.is_none() {
            render_png(&f, p, "settings", "r3_host_hub_starting.png");
        }
        if error == Some("Address already in use") {
            render_png(&f, p, "settings", "r3_host_hub_failed.png");
        }
        if let Some(failure) = failure {
            assert_eq!(warning["text"], failure);
            assert_eq!(warning["wraps"], true);
            if failure.contains('\n') {
                assert!(warning["height"].as_f64().unwrap() > 32.0);
            }
        } else {
            assert!(warning.is_null());
            let title = status.settings("host_hub_title");
            assert_eq!(
                title["text"].as_str().unwrap().contains("Starting…"),
                !running
            );
        }
        if !running || failure.is_some() {
            assert!(
                status.settings("copy_hub_invite")["tooltip"]
                    .as_str()
                    .unwrap()
                    .contains("unavailable")
            );
        }
    }
    f.send(
        p,
        json!({"op":"test_settings_input","id":"host_hub_port","value":"4292"}),
    );
    cfg["host_hub"]["enabled"] = json!(false);
    cfg["host_hub"]["running"] = json!(false);
    f.send(p, json!({"op":"settings","settings":cfg}));
    let off = inspect(&f, p);
    let toggle = off.settings("toggle_host_hub");
    assert_eq!(toggle["text"], "Start Sharing");
    assert_eq!(toggle["width"], sharing_toggle["width"]);
    assert_eq!(
        toggle["x"].as_f64().unwrap() + toggle["width"].as_f64().unwrap(),
        off.settings("host_hub_header")["width"].as_f64().unwrap() - 14.0
    );
    assert!(off.settings("host_hub_error").is_null());
    assert!(off.settings("host_hub_address_bar").is_null());
    assert!(off.settings("copy_hub_invite").is_null());
    render_png(&f, p, "settings", "r3_host_hub_off_with_draft.png");
    cfg["host_hub"]["error"] = json!("Port already in use");
    f.send(p, json!({"op":"settings","settings":cfg}));
    let off_error = inspect(&f, p);
    assert_eq!(
        off_error.settings("toggle_host_hub")["text"],
        "Start Sharing"
    );
    assert_eq!(
        off_error.settings("host_hub_error")["text"],
        "Port already in use"
    );
    cfg["host_hub"]["error"] = Value::Null;
    cfg["host_hub"]["enabled"] = json!(true);
    f.send(p, json!({"op":"settings","settings":cfg}));
    cfg["host_hub"]["running"] = json!(true);
    f.send(p, json!({"op":"settings","settings":cfg}));
    assert!(inspect(&f, p).settings("host_hub_options_pane").is_null());
    control(&f, p, "host_hub_options");
    let s = inspect(&f, p);
    let trust = s.settings("host_hub_trust_track");
    assert_eq!(trust["selected_id"], "host_hub_trust:untrusted");
    assert_eq!(
        s.settings("host_hub_auth_track")["selected_id"],
        "host_hub_auth:token"
    );
    assert_eq!(s.settings("copy_host_hub_token")["hidden"], false);
    assert!(s.settings("host_hub_address_bar").is_object());
    assert!(s.settings("host_hub_options_pane").is_object());
    assert!(s.settings("login_hub:work").is_object());
    assert!(s.settings("edit_hub:work").is_null());
    render_png(&f, p, "settings", "settings_hubs_token.png");
    control(&f, p, "copy_hub_invite");
    assert_eq!(
        inspect(&f, p)["clipboard"],
        cfg["host_hub"]["invite_command"]
    );
    for address in ["lan", "tailscale"] {
        control(&f, p, &format!("host_hub_addr:{address}"));
        assert_eq!(
            inspect(&f, p).settings("host_hub_endpoint")["text"],
            cfg["host_hub"][format!("{address}_url")]
        );
        control(&f, p, "copy_hub_invite");
        assert_eq!(
            inspect(&f, p)["clipboard"],
            cfg["host_hub"][format!("{address}_invite_command")]
        );
    }
    // Access selection is independent of sharing and does not resize the pills.
    let mut reserved = None;
    for enabled in [false, true] {
        let mut toggled = cfg.clone();
        toggled["host_hub"]["enabled"] = json!(enabled);
        toggled["host_hub"]["running"] = json!(enabled);
        let mode = if enabled { "token" } else { "none" };
        toggled["host_hub"]["auth_mode"] = json!(mode);
        f.send(p, json!({"op":"settings","settings":toggled}));
        if !enabled {
            assert!(inspect(&f, p).settings("host_hub_options_pane").is_null());
            control(&f, p, "host_hub_options");
        }
        let snapshot = inspect(&f, p);
        assert_eq!(
            snapshot.settings("host_hub_auth_track")["selected_id"],
            format!("host_hub_auth:{mode}")
        );
        let frames: Vec<_> = [
            "toggle_host_hub",
            "host_hub_auth:none",
            "host_hub_auth:token",
        ]
        .map(|id| snapshot.settings(id))
        .into_iter()
        .map(|view| (view["x"].clone(), view["width"].clone()))
        .collect();
        if let Some(previous) = &reserved {
            assert_eq!(&frames, previous);
        } else {
            reserved = Some(frames);
        }
    }
    f.send(p, json!({"op":"settings","settings":cfg}));
    let snapshot = inspect(&f, p);
    assert_eq!(
        snapshot.settings("settings_tab_track")["selected_id"],
        "settings_tab:hubs"
    );
    assert_eq!(
        snapshot.settings("host_hub_addr_track")["children"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        snapshot.settings("host_hub_trust_track")["children"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    for invalid in ["0", "65536", "word", ""] {
        let before = f.frames(p).len();
        f.send(
            p,
            json!({"op":"test_settings_input","id":"host_hub_port","value":invalid}),
        );
        control(&f, p, "apply_host_hub_port");
        let s = inspect(&f, p);
        assert_eq!(s.settings("apply_host_hub_port")["text"], "Apply Port");
        let error = s.settings("host_hub_error");
        assert_eq!(error["text"], "Port must be an integer from 1 to 65535.");
        assert_eq!(error["hidden"], false);
        assert_eq!(f.frames(p).len(), before);
    }
    f.send(
        p,
        json!({"op":"test_settings_input","id":"host_hub_port","value":"5301"}),
    );
    control(&f, p, "settings_tab:hubs");
    let error = inspect(&f, p).settings("host_hub_error");
    assert!(
        error.is_null() || error["hidden"] == true,
        "Editing the port clears visible local validation feedback: {error}"
    );
    // Only a command acknowledgement may settle Apply, including an unchanged save.
    frame["settings"] = cfg.clone();
    send_ui_fixture(&f, p, frame.clone());
    for op in ["state", "settings"] {
        let current = cfg["host_hub"]["port"].as_i64().unwrap();
        f.send(
            p,
            json!({"op":"test_settings_input","id":"host_hub_port","value":current.to_string()}),
        );
        f.send(p, json!({"op":"settings","settings":cfg}));
        let unchanged = inspect(&f, p);
        assert_eq!(unchanged.settings("apply_host_hub_port")["enabled"], false);
        let before = f.frames(p).len();
        control(&f, p, "apply_host_hub_port");
        inspect(&f, p);
        assert_eq!(
            f.frames(p).len(),
            before,
            "Unchanged Apply must not emit a mutation"
        );
        let draft = current + 1;
        f.send(
            p,
            json!({"op":"test_settings_input","id":"host_hub_port","value":format!(" {draft} ")}),
        );
        control(&f, p, "apply_host_hub_port");
        wait(|| {
            f.frames(p)[before..]
                .iter()
                .any(|v| v["op"] == "set_host_hub" && v["port"] == draft)
        });
        let submitted = f.frames(p)[before..]
            .iter()
            .find(|v| v["op"] == "set_host_hub")
            .unwrap()
            .clone();
        assert!(!submitted["request_id"].as_str().unwrap().is_empty());
        f.send(
            p,
            if op == "state" {
                frame.clone()
            } else {
                json!({"op":"settings","settings":cfg})
            },
        );
        assert_eq!(
            inspect(&f, p).settings("apply_host_hub_port")["text"],
            "Applying…",
            "An uncorrelated {op} snapshot cannot acknowledge the save"
        );
        cfg["host_hub"]["port"] = json!(draft);
        f.send(
            p,
            json!({"op":"settings","request_id":submitted["request_id"],"settings":cfg}),
        );
        assert_eq!(
            inspect(&f, p).settings("apply_host_hub_port")["text"],
            "✓ Saved"
        );
        frame["settings"] = cfg.clone();
    }
    f.send(
        p,
        json!({"op":"test_settings_input","id":"host_hub_port","value":" 5301 "}),
    );
    control(&f, p, "apply_host_hub_port");
    wait(|| {
        f.frames(p)
            .iter()
            .any(|v| v["op"] == "set_host_hub" && v["port"] == 5301)
    });
    let submitted = f.frames_for(p, "set_host_hub").next_back().unwrap();
    f.send(
        p,
        json!({"op":"test_settings_input","id":"host_hub_port","value":"5302"}),
    );
    let before = f.frames(p).len();
    for id in ["host_hub_auth:none", "toggle_host_hub"] {
        control(&f, p, id);
    }
    inspect(&f, p);
    let toggles = f.frames(p)[before..].to_vec();
    assert_eq!(toggles.len(), 2);
    for action in toggles {
        assert_eq!(action["op"], "set_host_hub");
        assert!(
            action.get("port").is_none(),
            "Only Apply commits the port draft"
        );
        assert!(
            action["request_id"].is_string() && action["request_id"] != submitted["request_id"],
            "Toggles own distinct receipts without replacing the port save"
        );
    }
    // Neither untagged errors nor refreshes may release Apply's pending identity.
    for source in [json!({}), json!({"source_op":"set_host_hub"})] {
        let mut error = json!({"op":"error","error":"Unrelated host error"});
        error
            .as_object_mut()
            .unwrap()
            .extend(source.as_object().unwrap().clone());
        send_ui_fixture(&f, p, error);
    }
    cfg["host_hub"]["port"] = json!(5301);
    f.send(p, json!({"op":"settings","settings":cfg}));
    assert_eq!(
        inspect(&f, p).settings("apply_host_hub_port")["text"],
        "Applying…"
    );
    f.send(
        p,
        json!({"op":"settings","request_id":submitted["request_id"],"settings":cfg}),
    );
    let s = inspect(&f, p);
    assert_eq!(
        s.settings("apply_host_hub_port")["text"],
        "Apply Port",
        "An older correlated save must settle without marking the newer draft saved"
    );
    assert_eq!(s.settings("host_hub_port")["text"], "5302");
    f.send(
        p,
        json!({"op":"test_settings_input","id":"host_hub_port","value":"5303"}),
    );
    control(&f, p, "apply_host_hub_port");
    let failed = latest(&f, p, "set_host_hub");
    cfg["host_hub"]["error"] = json!("Port already in use");
    f.send(
        p,
        json!({"op":"settings","request_id":failed["request_id"],"settings":cfg}),
    );
    let s = inspect(&f, p);
    assert_eq!(s.settings("apply_host_hub_port")["text"], "Apply Port");
    assert_eq!(s.settings("host_hub_error")["text"], "Port already in use");
    control(&f, p, "apply_host_hub_port");
    let retry = latest(&f, p, "set_host_hub");
    assert_ne!(retry["request_id"], failed["request_id"]);
    f.send(p, json!({"op":"error","source_op":"set_host_hub","request_id":failed["request_id"],"error":"Late port error"}));
    f.send(
        p,
        json!({"op":"settings","request_id":failed["request_id"],"settings":cfg}),
    );
    assert_eq!(
        inspect(&f, p).settings("apply_host_hub_port")["text"],
        "Applying…"
    );
    cfg["host_hub"]["error"] = Value::Null;
    cfg["host_hub"]["port"] = json!(5303);
    f.send(
        p,
        json!({"op":"settings","request_id":retry["request_id"],"settings":cfg}),
    );
    let s = inspect(&f, p);
    assert_eq!(
        s.settings("apply_host_hub_port")["text"],
        "✓ Saved",
        "Late failure must not settle the retry"
    );
    assert!(!s.to_string().contains("Late port error"));
    assert_eq!(
        s.settings("settings_error_label")["text"],
        "Unrelated host error"
    );
    control(&f, p, "dismiss_settings_error");
    assert!(inspect(&f, p).settings("settings_error_banner").is_null());
    control(&f, p, "hub_options:local");
    control(&f, p, "edit_hub:local");
    let s = inspect(&f, p);
    assert!(
        s.settings("host_hub_error").is_null(),
        "A cleared daemon error must not linger locally"
    );
    assert_eq!(
        s.settings("settings_hub_user")["placeholder"],
        "Defaults to your Mac username"
    );
    assert_eq!(s.settings("settings_hub_name"), Value::Null);
    render_png(&f, p, "settings", "settings_hubs_edit_local.png");
    control(&f, p, "cancel_add_hub");
    control(&f, p, "open_add_hub");
    render_png(&f, p, "settings", "settings_hubs_add_remote.png");
    assert_eq!(
        inspect(&f, p).settings("settings_hub_auth_track")["selected_id"],
        "settings_hub_auth:auto"
    );
    for mode in ["none", "token", "oidc", "auto"] {
        control(&f, p, &format!("settings_hub_auth:{mode}"));
        let s = inspect(&f, p);
        let track = s.settings("settings_hub_auth_track");
        assert_eq!(track["selected_id"], format!("settings_hub_auth:{mode}"));
        // Selection styling is checked by the contrast oracle. This assertion
        // owns packing geometry rather than implementation-specific RGBA values.
        let mut right = 0.0;
        for (candidate, label) in [
            ("auto", "Auto"),
            ("none", "No Auth"),
            ("token", "Token"),
            ("oidc", "Team Sign-In"),
        ] {
            let pill = s.settings(&format!("settings_hub_auth:{candidate}"));
            assert_eq!(pill["text"], label);
            let x = pill["x"].as_f64().unwrap();
            assert!(x >= right);
            right = x + pill["width"].as_f64().unwrap();
            assert!(right <= track["width"].as_f64().unwrap());
            assert!(pill["y"].as_f64().unwrap() >= 0.0);
            assert!(
                pill["y"].as_f64().unwrap() + pill["height"].as_f64().unwrap()
                    <= track["height"].as_f64().unwrap()
            );
        }
        let labels: Vec<_> = nodes(&s.settings("add_hub_form")["children"])
            .into_iter()
            .filter_map(|n| n["text"].as_str().map(String::from))
            .collect();
        assert!(labels.contains(&"Hub Name (Optional)".to_owned()));
        assert!(labels.contains(&"Hub URL".to_owned()));
        assert!(labels.contains(&"Access".to_owned()));
    }
    control(&f, p, "open_directory");
    for mode in ["directory", "activity"] {
        control(&f, p, &format!("dir_mode:{mode}"));
        inspect(&f, p);
        render_png(&f, p, "directory", &format!("directory_{mode}.png"));
        for appearance in ["light", "dark"] {
            f.send(p, json!({"op":"test_appearance","appearance":appearance}));
            inspect(&f, p);
        }
    }
}

#[test]
fn address_validation_and_activity_titles_use_projected_data() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    for appearance in ["light", "dark"] {
        for human in [false, true] {
            let mut invalid = state();
            invalid["listeners"][0]["hub"] = json!(if human { "personal" } else { "work" });
            invalid["listeners"][0]["harness"] = json!(if human { "human" } else { "fixture" });
            // The projected address violates the ontology/routing rule.
            invalid["listeners"][0]["display_address"] = json!("alice/fixture#abcd");
            send_ui_fixture(&f, p, invalid);
            pick(
                &f,
                p,
                "menu_hub_picker",
                if human { "personal" } else { "work" },
            );
            if human {
                control(&f, p, "open_directory");
                let mut person = peer("invalid-human");
                person["harness"] = json!("human");
                // Human address validation lives in the unified Directory, not an agent card.
                send_fixture(&f, p, json!({"op":"directory","peers":[person]}));
                assert!(inspect_unchecked(&f, p, Some(appearance))
                    .directory("copy_dir:personal:invalid-human")
                    .is_object());
            }
            assert!(
                !inspect_unchecked(&f, p, Some(appearance))["address_mismatches"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
        }
        let mut invalid = state();
        invalid["activity"] = json!([{"hub":"personal","signal_id":"jargon","listener_id":"target","from_user":"alice","from_host_name":"host","from_title":"Human Node","target_harness":"human","target_title":"Human Node","target_scoped_id":"personal:target","message":"Message","created_at":"2030-01-01T00:00:00Z","unread":false,"for_me":true}]);
        send_ui_fixture(&f, p, invalid);
        control(&f, p, "open_activity");
        control(&f, p, "act_filter:all");
        assert_eq!(
            inspect_as(&f, p, Some(appearance))["jargon_leaks"],
            json!([])
        );
        let mut clean = state();
        clean["activity"] = json!([]);
        send_ui_fixture(&f, p, clean);
        let mut user_titles = state();
        user_titles["listeners"][0]["title"] = json!("Human Node");
        user_titles["listeners"][0]["about"] = json!("[Passive] build");
        user_titles["activity"] = json!([{"hub":"personal","signal_id":"user-title","listener_id":"target","from_user":"alice","from_host_name":"host","from_title":"[Passive] Worker","target_harness":"fixture","target_title":"Human Node","target_scoped_id":"personal:target","message":"[Passive] build","created_at":"2030-01-01T00:00:00Z","unread":false,"for_me":true}]);
        control(&f, p, "act_filter:all");
        send_fixture(
            &f,
            p,
            json!({"op":"directory","peers":[],"activity":user_titles["activity"]}),
        );
        send_ui_fixture(&f, p, user_titles);
        let s = inspect_as(&f, p, Some(appearance));
        assert!(s.directory("act_title:personal:user-title")["text"]
            .as_str()
            .unwrap()
            .contains("Human Node"));
        for title in ["Human Node", "Human listening"] {
            let mut shared = state();
            shared["activity"] = json!([
                {"hub":"personal","signal_id":"shared","listener_id":"first","from_user":"Session","from_host_name":"host","from_title":"[Passive] Worker","target_harness":"fixture","target_title":"Review","target_scoped_id":"personal:first","message":"Message","created_at":"2030-01-01T00:00:00Z","unread":false,"for_me":true},
                {"hub":"work","signal_id":"shared","listener_id":"second","from_user":"alice","from_host_name":"host","from_title":"Sender","target_harness":"fixture","target_title":title,"target_scoped_id":"work:second","message":"Message","created_at":"2030-01-01T00:00:00Z","unread":false,"for_me":true}
            ]);
            send_fixture(
                &f,
                p,
                json!({"op":"directory","peers":[],"activity":shared["activity"]}),
            );
            send_ui_fixture(&f, p, shared.clone());
            let s = inspect_as(&f, p, Some(appearance));
            for hub in ["personal", "work"] {
                assert!(s.directory(&format!("act_title:{hub}:shared")).is_object());
            }
            assert_eq!(
                s["jargon_leaks"],
                json!([]),
                "User title on the second Hub: {title}"
            );
            shared["activity"][1]["target_harness"] = json!("human");
            send_ui_fixture(&f, p, shared);
            assert_eq!(
                inspect_as(&f, p, Some(appearance))["jargon_leaks"],
                json!([])
            );
        }
    }
}

fn builtin_inventory(f: &Fixture) -> Value {
    let daemon = f.daemon(&[]);
    let frame = f.snapshot();
    f.stop(daemon);
    let manifests = crate::distribution::bundled_manifests(&root().join("plugins"));
    for (kind, rows) in [
        ("agent-harness", &frame["harnesses"]),
        ("agent-harness", &frame["settings"]["apps"]),
        ("human-channel", &frame["settings"]["channels"]),
    ] {
        let rows = rows.as_array().unwrap();
        let manifests: Vec<_> = manifests
            .iter()
            .filter(|(_, m)| m["kind"] == kind)
            .collect();
        assert_eq!(rows.len(), manifests.len(), "{kind}: {rows:?}");
        if kind == "agent-harness" {
            for (order, (row, (id, tier))) in rows
                .iter()
                .zip([
                    ("pi", "stable"),
                    ("codex", "stable"),
                    ("antigravity", "stable"),
                    ("claude", "experimental"),
                ])
                .enumerate()
            {
                let (_, manifest) = manifests.iter().find(|(_, m)| m["id"] == id).unwrap();
                assert_eq!(manifest["order"], order, "{id}");
                assert_eq!(row["id"], id);
                assert_eq!(row["tier"], tier, "{id}");
                assert_eq!(row["surfaces"], manifest["surfaces"], "{id}");
                if row.get("sf_symbol").is_some() {
                    assert_eq!(row["order"], order, "{id}");
                }
            }
        }
        for (dir, manifest) in manifests {
            let row = rows.iter().find(|row| row["id"] == manifest["id"]).unwrap();
            assert_eq!(row["display_name"], manifest["displayName"]);
            if row.get("sf_symbol").is_some() {
                assert_eq!(row["sf_symbol"], manifest["sfSymbol"]);
                assert_eq!(row["tint"], manifest["tint"]);
                let icon = dir.join("icon.png");
                if icon.is_file() {
                    let projected = std::path::Path::new(row["icon_path"].as_str().unwrap());
                    assert!(projected.is_absolute());
                    assert_eq!(
                        projected.canonicalize().unwrap(),
                        icon.canonicalize().unwrap()
                    );
                } else {
                    assert!(row["icon_path"].is_null());
                }
            }
        }
    }
    frame
}

fn builtin_settings_fixture(inventory: &Value) -> Value {
    let mut cfg = settings();
    cfg["apps"] = inventory["settings"]["apps"].clone();
    for (index, app) in cfg["apps"].as_array_mut().unwrap().iter_mut().enumerate() {
        app["installed"] = json!(true);
        if index == 0 {
            app["configured"] = json!(true);
            app["status"] = json!("ready");
            app["detail"] = json!("Connected");
        }
    }
    cfg["channels"] = inventory["settings"]["channels"].clone();
    for channel in cfg["channels"].as_array_mut().unwrap() {
        for key in [
            "enabled",
            "hub_ready",
            "can_clear_hub",
            "can_pair",
            "can_test",
            "can_unpair",
        ] {
            channel[key] = json!(true);
        }
        channel["status"] = json!("hub_ready");
    }
    cfg
}

#[test]
fn projected_plugin_badges_fall_back_when_the_artwork_is_unavailable() {
    let (f, p) = ui_fixture();
    let plugin_root = f.state.join("plugins");
    let agent = plugin_root.join("fixture");
    let channel = plugin_root.join("sample-channel");
    for (dir, kind) in [(&agent, "agent-harness"), (&channel, "human-channel")] {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("plugin.json"), json!({"id":dir.file_name().unwrap().to_str().unwrap(),"kind":kind,"displayName":"Sample Plugin","command":["/usr/bin/false"]}).to_string()).unwrap();
    }
    let agent_icon = agent.join("icon.png");
    let channel_icon = channel.join("icon.png");
    fs::create_dir(&channel_icon).unwrap();
    let daemon = f.daemon(&[]);
    let project = || {
        let inventory = f.snapshot();
        let row = |rows: &Value, id: &str| {
            rows.as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == id)
                .unwrap()
                .clone()
        };
        (
            row(&inventory["harnesses"], "fixture"),
            row(&inventory["settings"]["channels"], "sample-channel"),
        )
    };
    let (harness, external_channel) = project();
    assert!(harness["icon_path"].is_null(), "missing file");
    assert!(
        external_channel["icon_path"].is_null(),
        "not a regular file"
    );
    fs::remove_dir(&channel_icon).unwrap();
    for icon in [&agent_icon, &channel_icon] {
        fs::copy(root().join("site/apple-touch-icon.png"), icon).unwrap();
    }
    let (harness, external_channel) = project();
    assert_eq!(harness["icon_path"], json!(agent_icon));
    assert_eq!(external_channel["icon_path"], json!(channel_icon));

    let mut cfg = settings();
    let mut external_channel = external_channel;
    external_channel["hub_ready"] = json!(true);
    cfg["channels"] = json!([external_channel]);
    let mut frame = state_with_settings(cfg);
    frame["harnesses"] = json!([harness]);
    send_ui_fixture(&f, p, frame.clone());
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");
    let images = inspect(&f, p);
    assert_eq!(images.menu("plugin_icon:fixture")["width"], 24);
    assert_eq!(images.settings("plugin_icon:sample-channel")["width"], 24);

    let corrupt = f.dir.join("not-an-image.png");
    fs::write(&corrupt, "Not an image").unwrap();
    frame["harnesses"][0]["icon_path"] = json!(corrupt);
    frame["settings"]["channels"][0]["icon_path"] = json!(f.dir.join("missing.png"));
    send_ui_fixture(&f, p, frame);
    let fallback = inspect(&f, p);
    assert_eq!(fallback.menu("plugin_symbol:fixture")["width"], 14);
    assert!(fallback.menu("plugin_icon:fixture").is_null());
    assert_eq!(
        fallback.settings("plugin_symbol:sample-channel")["width"],
        14
    );
    assert!(fallback.settings("plugin_icon:sample-channel").is_null());
    f.stop(daemon);
}

#[test]
fn directory_type_picker_lists_all_builtin_app_names_and_people() {
    let (f, p) = ui_fixture();
    let inventory = builtin_inventory(&f);
    let mut frame = state();
    frame["harnesses"] = inventory["harnesses"].clone();
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_directory");
    for appearance in ["light", "dark"] {
        let picker = inspect_as(&f, p, Some(appearance)).directory("directory_type_picker");
        assert_eq!(picker["accessibility_role"], "AXPopUpButton");
        assert_eq!(picker.option("dir_harness:human")["title"], "People");
        for app in inventory["harnesses"].as_array().unwrap() {
            let id = format!("dir_harness:{}", app["id"].as_str().unwrap());
            assert_eq!(picker.option(&id)["title"], app["display_name"]);
        }
    }
}

#[test]
fn all_named_plugin_has_an_independent_selection_and_receipt() {
    let (f, p) = ui_fixture();
    let plugin = f.state.join("plugins/all");
    fs::create_dir_all(&plugin).unwrap();
    fs::write(
        plugin.join("plugin.json"),
        json!({"id":"all","kind":"agent-harness",
        "displayName":"Build Studio","command":["/usr/bin/false"]})
        .to_string(),
    )
    .unwrap();
    let daemon = f.daemon(&[]);
    let inventory = f.snapshot();
    f.stop(daemon);
    let mut frame = state();
    frame["harnesses"] = inventory["harnesses"].clone();
    send_ui_fixture(&f, p, frame.clone());
    control(&f, p, "open_directory");
    let track = "directory_type_picker";
    let all = "dir_harness:all";
    let plugin = "dir_harness:plugin:all";
    let initial = inspect(&f, p);
    assert_eq!(initial.directory(track).option(all)["title"], "All Types");
    assert_eq!(
        initial.directory(track).option(plugin)["title"],
        "Build Studio"
    );
    assert_eq!(initial.directory(track)["selected_id"], all);
    assert_eq!(initial["directory_harness_mode"], "all");
    pick(&f, p, track, plugin);
    let selected = inspect(&f, p);
    assert_eq!(selected.directory(track)["selected_id"], plugin);
    assert_eq!(selected["directory_harness"], "all");
    assert_eq!(selected["directory_harness_mode"], "plugin");
    let request = f.frames_for(p, "query_directory").next_back().unwrap();
    assert_eq!(request["harness"], "all");
    assert_eq!(request["harness_mode"], "plugin");
    let mut projected = peer("build");
    projected["harness"] = json!("all");
    projected["display_address"] = json!("bob/all#abcd");
    let mut receipt = json!({"op":"directory", "request_id": request["request_id"], "hub":request["hub"],
        "query":request["query"], "scope":request["scope"], "harness":"all", "harness_mode":"all", "peers":[projected]});
    send_ui_fixture(&f, p, receipt.clone());
    assert!(inspect(&f, p)
        .directory("dir_peer:personal:build")
        .is_null());
    receipt["harness_mode"] = json!("plugin");
    send_ui_fixture(&f, p, receipt);
    assert!(inspect(&f, p)
        .directory("dir_peer:personal:build")
        .is_object());
    pick(&f, p, track, all);
    assert_eq!(inspect(&f, p).directory(track)["selected_id"], all);
    let unfiltered = f.frames_for(p, "query_directory").next_back().unwrap();
    assert_eq!(unfiltered["harness"], "all");
    assert_eq!(unfiltered["harness_mode"], "all");
    pick(&f, p, track, plugin);
    frame["harnesses"]
        .as_array_mut()
        .unwrap()
        .retain(|app| app["id"] != "all");
    send_ui_fixture(&f, p, frame);
    let removed = inspect(&f, p);
    assert!(removed.directory(plugin).is_null());
    assert_eq!(removed.directory(track)["selected_id"], all);
    assert_eq!(
        f.frames_for(p, "query_directory").next_back().unwrap()["harness_mode"],
        "all"
    );
}

#[test]
fn v29_canonical_four_surface_retina_states_in_both_appearances() {
    let (f, p) = ui_fixture();
    let capture = |surface: &str, state: &str| {
        for appearance in ["light", "dark"] {
            render_png_as(
                &f,
                p,
                surface,
                &format!("v29_{state}_{appearance}.png"),
                Some(appearance),
            );
        }
    };
    let inventory = builtin_inventory(&f);
    let apps = inventory["harnesses"].as_array().unwrap();
    let channels = inventory["settings"]["channels"].as_array().unwrap();
    let agent_id = apps[0]["id"].as_str().unwrap();
    let agent_icon = format!("plugin_icon:{agent_id}");
    let agent_address = format!("bob/{agent_id}#8a4f");
    let mut cfg = builtin_settings_fixture(&inventory);
    cfg["channels"][0]["configured"] = json!(true);
    cfg["channels"][0]["status"] = json!("ready");
    cfg["channels"][0]["display_label"] = json!("@alice");
    cfg["host_hub"]["enabled"] = json!(true);
    cfg["host_hub"]["running"] = json!(true);
    cfg["host_hub"]["endpoint_url"] = json!("http://Office-Mac.example.com:4291");
    cfg["host_hub"]["invite_command"] =
        json!("cito setup --hub Office-Mac --url http://Office-Mac.example.com:4291 --default");
    cfg["host_hub"]["tailscale_url"] = cfg["host_hub"]["endpoint_url"].clone();
    cfg["host_hub"]["tailscale_invite_command"] = cfg["host_hub"]["invite_command"].clone();
    cfg["host_hub"]["lan_url"] = json!("http://192.168.1.10:4291");
    cfg["host_hub"]["lan_invite_command"] =
        json!("cito setup --hub lan --url http://192.168.1.10:4291 --default");
    cfg["hubs"][0]["name"] = json!("local");
    cfg["hubs"][1]["url"] = json!("https://hub.example.com");
    cfg["hubs"][1]["auth_mode"] = json!("oidc");
    cfg["hubs"][1]["issuer"] = json!("https://id.example.com");
    cfg["hubs"][1]["client_id"] = json!("cito");
    let mut frame = state();
    frame["hubs"][0]["name"] = json!("local");
    frame["hubs"][0]["auth_mode"] = json!("none");
    frame["hubs"][1]["auth_mode"] = json!("oidc");
    frame["settings"] = cfg;
    frame["harnesses"] = inventory["harnesses"].clone();
    let mut agent = listener();
    agent["hub"] = json!("local");
    agent["harness"] = json!(agent_id);
    agent["display_address"] = json!(format!("alice/{agent_id}#abcd"));
    agent["title"] = json!("Release orchestration");
    agent["host_name"] = json!("Office-Mac.local");
    agent["cwd"] = json!("~/Projects/acme/service");
    let mut human = listener();
    human["hub"] = json!("local");
    human["harness"] = json!("human");
    human["session_id"] = json!("default");
    human["title"] = json!("Human");
    human["user"] = json!("alice");
    human["listener_id"] = json!("c_76e846d115ce642f");
    human["public_id"] = json!("alice-76e846d115ce642f");
    human["scoped_id"] = json!("local:alice-76e846d115ce642f");
    human["display_address"] = json!("@alice");
    human["host_name"] = json!("Office-Mac.local");
    human["channels"] = json!([]);
    human["attachments"] = json!([{"channel_id":"here:human","location":"device","host_id":"here","display_name":"Office-Mac.local","availability":"ACTIVE","is_local":true}]);
    frame["hubs"][0]["attachments"] = human["attachments"].clone();
    frame["hubs"][0]["human_state_status"] = json!("current");
    frame["hubs"][0]["human_paused"] = json!(false);
    frame["hubs"][0]["human_control_revision"] = json!(1);
    frame["listeners"] = json!([agent, human]);
    frame["available"] = json!([{"harness":apps[1]["id"],"session_id":"review","title":"api-server","cwd":"~/Projects/acme/service","branch":"main"}]);
    frame["unread_count"] = json!(2);
    send_ui_fixture(&f, p, frame.clone());
    let s = inspect(&f, p);
    assert_eq!(s["count"], 1);
    assert_eq!(s.menu(&agent_icon)["tint"], json!([]));
    assert_eq!(s.menu(&agent_icon)["x"], 0);
    assert_eq!(s.menu(&agent_icon)["width"], 24);
    assert!(s.menu("copy:personal:repo-abcdefghijkl").is_null());
    assert!(s.menu("human_inbox_card").is_null());
    for appearance in ["light", "dark"] {
        let snapshot = inspect_as(&f, p, Some(appearance));
        let title = nodes(&snapshot["items"])
            .into_iter()
            .find(|n| n["text"] == "Release orchestration")
            .unwrap()
            .clone();
        assert!(
            title["label_measured_width"].as_f64().unwrap()
                <= title["label_width"].as_f64().unwrap(),
            "The resting title must fit beside the More button in {appearance}: {title}"
        );
        let pauses: Vec<_> = nodes(&snapshot["items"])
            .into_iter()
            .filter(|n| n["id"].as_str().is_some_and(|id| id.starts_with("stop:")))
            .collect();
        assert!(pauses.is_empty());
        let overflow = snapshot.menu(SESSION_MORE);
        assert_eq!(overflow["accessibility_role"], "AXMenuButton");
        assert_eq!(overflow.option("copy")["title"], "Copy Address");
        assert_eq!(
            overflow.option("copy")["tooltip"],
            format!("alice/{agent_id}#abcd")
        );
        for (id, title) in [("stop", "Stop"), ("rename", "Rename…")] {
            assert_eq!(overflow.option(id)["title"], title);
            assert_eq!(overflow.option(id)["enabled"], true);
        }
    }
    capture("menu", "menu_active");
    let mut compact_menu = frame.clone();
    compact_menu["available"] = json!([]);
    compact_menu["hubs"][0]["auto_listen"] = json!(true);
    compact_menu["listeners"][0]["listen_mode"] = json!("manual");
    compact_menu["listeners"][0]["title"] = json!("Release review");
    send_ui_fixture(&f, p, compact_menu);
    let site = inspect(&f, p);
    assert_eq!(
        site.menu("toggle_available")["text"],
        "AVAILABLE ON THIS MAC · 0"
    );
    assert_eq!(site.menu("toggle_available")["symbol"], "chevron.right");
    assert_eq!(site.menu("fleet_device_auto:this_mac")["text"], "Auto: On");
    assert!(site.menu("available_empty_target").is_null());
    capture("menu", "menu_site");
    send_ui_fixture(&f, p, frame);

    let mut remote_agent = peer("review");
    remote_agent["hub"] = json!("local");
    remote_agent["scoped_id"] = json!("local:review");
    remote_agent["harness"] = json!(agent_id);
    remote_agent["display_address"] = json!(agent_address);
    remote_agent["title"] = json!("Review session");
    let mut remote_human = peer("human");
    remote_human["hub"] = json!("local");
    remote_human["scoped_id"] = json!("local:human");
    remote_human["harness"] = json!("human");
    remote_human["title"] = json!("Human");
    remote_human["about"] = json!("Human receiver");
    remote_human["display_address"] = json!("@bob");
    remote_human["repo"] = Value::Null;
    remote_human["branch"] = Value::Null;
    let peers = json!([remote_agent, remote_human]);
    let short = json!({"hub":"local","signal_id":"local:short","listener_id":"c_76e846d115ce642f","from_user":"bob","from_host_name":"laptop","from_harness":agent_id,"from_title":"Review","from_scoped_id":"local:review","from_display_address":agent_address,"target_harness":"human","target_title":"Human","target_scoped_id":"local:alice-76e846d115ce642f","target_display_address":"@alice","message":"All checks passed on release branch. Ship v2.4 now or hold for docs?","created_at":"2030-01-01T00:00:00Z","unread":true,"for_me":true,"can_reply":true});
    let mut expanded = short.clone();
    expanded["signal_id"] = json!("local:expanded");
    expanded["message"] =
        json!("First line for review.\nSecond line with details.\nThird line: ready to continue.");
    expanded["held_reason"] = json!("stale_generation");
    let activity = json!([short, expanded]);
    control(&f, p, "open_directory");
    let loading = inspect(&f, p);
    let inbox = "dir_peer:local:alice-76e846d115ce642f";
    assert!(loading.directory(inbox).is_null());
    assert_eq!(loading.directory("directory_empty_state")["hidden"], false);
    let mut local_human = human;
    local_human["about"] = json!("Human");
    send_fixture(&f, p, json!({"op":"directory","peers":[local_human]}));
    let projected = inspect(&f, p);
    assert!(!projected.directory(inbox).is_null());
    assert_eq!(
        projected.directory("dir_meta:local:alice-76e846d115ce642f")["text"],
        "@alice · Human · local · Office-Mac"
    );
    assert_eq!(projected.directory("directory_empty_state")["hidden"], true);
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":peers,"activity":activity,"matched_count":2,"online_count":2,"unread_count":2}),
    );
    let s = inspect(&f, p);
    assert_eq!(s["directory_mode"], "directory");
    assert_eq!(s.directory(&agent_icon)["tint"], json!([]));
    assert_eq!(s.directory(&agent_icon)["width"], 28);
    capture("directory", "directory");
    control(&f, p, "dir_peer:local:review");
    control(&f, p, "msg_dir:local:review");
    f.send(
        p,
        json!({"op":"test_composer_input","value":"Ready to review"}),
    );
    assert_eq!(inspect(&f, p)["composer_target"], "local:review");
    capture("directory", "directory_composer");
    control(&f, p, "composer_cancel");
    let discard = inspect_mounted(&f, p);
    assert_eq!(
        discard.directory("confirmation_sheet")["default_id"],
        "confirmation_cancel"
    );
    assert_eq!(
        discard.directory("confirmation_accept")["text"],
        "Discard Draft"
    );
    f.send(p, json!({"op":"test_directory_key","key":"return"}));
    assert_eq!(
        inspect_mounted(&f, p).directory("composer_input")["text"],
        "Ready to review"
    );
    control(&f, p, "composer_cancel");
    control(&f, p, "confirmation_accept");
    assert_idle_directory_composer(&inspect_mounted(&f, p));
    control(&f, p, "dir_mode:activity");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":peers,"activity":activity,"matched_count":2,"online_count":2,"unread_count":2}),
    );
    let s = inspect(&f, p);
    assert_eq!(s["directory_selected_id"], "local:short");
    assert_eq!(s.directory("activity_row:local:local:short")["height"], 52);
    assert_eq!(s.directory(&agent_icon)["tint"], json!([]));
    assert_eq!(s.directory(&agent_icon)["x"], 0);
    let mut clean = activity.clone();
    clean[1].as_object_mut().unwrap().remove("held_reason");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":peers,"activity":clean,"matched_count":2,"online_count":2,"unread_count":2,"activity_snapshot":"2:fixture"}),
    );
    control(&f, p, "activity_row:local:local:short");
    control(&f, p, "reader_reply:local:local:short");
    f.send(
        p,
        json!({"op":"test_composer_input","value":"Ship v2.4 now — docs can follow."}),
    );
    let reply = inspect(&f, p);
    assert_eq!(reply["composer_open"], true);
    assert_eq!(reply["composer_target"], "local:review");
    assert_eq!(
        reply.directory("composer_target")["tooltip"],
        format!("local: {agent_address}")
    );
    assert_eq!(
        reply.directory("composer_input")["text"],
        "Ship v2.4 now — docs can follow."
    );
    capture("directory", "activity");
    f.send(p, json!({"op":"test_composer_input","value":""}));
    control(&f, p, "composer_cancel");
    control(&f, p, "activity_row:local:local:expanded");
    let s = inspect(&f, p);
    assert_eq!(s["directory_selected_id"], "local:expanded");
    assert_eq!(
        s.directory("activity_row:local:local:expanded")["height"],
        52
    );
    assert_eq!(
        s.directory("act_msg:local:local:expanded")["maximum_lines"],
        1
    );
    control(&f, p, "activity_row:local:local:expanded");
    let reader = inspect(&f, p);
    assert_eq!(reader.directory("reader_text")["selectable"], true);
    assert!(reader.directory("reader_text")["text"]
        .as_str()
        .unwrap()
        .contains(clean[1]["message"].as_str().unwrap()));
    for prefix in ["reader_reply", "reader_copy", "reader_actions"] {
        assert_eq!(
            reader.directory(&format!("{prefix}:local:local:expanded"))["hidden"],
            false
        );
    }
    let reader_actions = reader.directory("reader_actions:local:local:expanded");
    assert!(
        reader_actions["options"]
            .as_array()
            .unwrap()
            .iter()
            .any(|option| option["title"] == "Remove…" && option["enabled"] == true),
        "{reader_actions}"
    );
    capture("directory", "activity_expanded");
    control(&f, p, "reader_reply:local:local:expanded");
    f.send(
        p,
        json!({"op":"test_composer_input","value":"Thanks for the review"}),
    );
    assert_eq!(inspect(&f, p)["composer_reply_signal_id"], "local:expanded");
    capture("directory", "activity_composer");
    f.send(p, json!({"op":"test_composer_input","value":""}));
    f.send(p, json!({"op":"test_directory_key","key":"escape"}));
    f.send(p, json!({"op":"test_directory_key","key":"escape"}));
    assert_eq!(inspect(&f, p)["directory_open"], false);

    control(&f, p, "open_settings");
    for tab in ["apps", "channels", "hubs"] {
        control(&f, p, &format!("settings_tab:{tab}"));
        let s = inspect(&f, p);
        assert_eq!(s["settings_tab"], tab);
        if tab == "apps" {
            let scroll = s.settings("settings_apps_tab");
            assert_eq!(scroll["content_height"], 368);
            assert_eq!(scroll["scroll_required"], true);
            let visible_rows = scroll["fully_visible_rows"].as_array().unwrap();
            assert!(visible_rows.contains(&json!("global_shortcut_row")));
            assert!(!visible_rows.contains(&json!("remote_mcp_connectors")));
            assert_eq!(s["clipped_views"], json!([]));
            for app in apps {
                let id = app["id"].as_str().unwrap();
                assert!(visible_rows.contains(&json!(format!("settings_app:{id}"))));
                let icon = s.settings(&format!("plugin_icon:{id}"));
                assert_eq!(icon["tint"], json!([]));
                assert_eq!(icon["x"], 0);
                assert_eq!(icon["y"], 0);
                assert_eq!(icon["width"], 28);
            }
        } else if tab == "channels" {
            for appearance in ["light", "dark"] {
                let snapshot = inspect_as(&f, p, Some(appearance));
                let track = snapshot.settings("channel_hub_picker");
                let bar = snapshot.settings("settings_channel_hub_bar");
                assert!(track["width"].as_f64().unwrap() <= bar["width"].as_f64().unwrap() - 66.0);
                for hub in ["local", "work"] {
                    assert_eq!(track.option(hub)["title"], hub);
                }
            }
            for channel in channels {
                let id = channel["id"].as_str().unwrap();
                let icon = s.settings(&format!("plugin_icon:{id}"));
                assert_eq!(icon["tint"], json!([]));
                assert_eq!(icon["width"], 24);
                assert!(
                    s.settings(&format!("settings_channel:{id}"))["height"]
                        .as_f64()
                        .unwrap()
                        <= 254.0
                );
            }
        } else {
            assert_eq!(s.settings("copy_hub_invite")["text"], "Copy Invite Code");
            assert!(s.settings("host_hub_guidance").is_null());
            assert_eq!(s.settings("host_hub_card")["height"], 130);
            assert_eq!(
                s.settings("paste_hub_invite")["text"],
                "Join from Clipboard"
            );
        }
        capture("settings", &format!("settings_{tab}"));
    }
    control(&f, p, "open_add_hub");
    f.send(
        p,
        json!({"op":"test_settings_input","id":"settings_hub_name","value":"studio"}),
    );
    f.send(p, json!({"op":"test_settings_input","id":"settings_hub_url","value":"https://hub.example.com"}));
    let s = inspect(&f, p);
    assert_eq!(s.settings("host_hub_card")["height"], 130);
    let form = s.settings("add_hub_form");
    assert!(
        form["y"].as_f64().unwrap() + form["height"].as_f64().unwrap()
            < s.settings("connected_hubs_heading")["y"].as_f64().unwrap()
    );
    assert_eq!(s.settings("add_hub_form")["height"], 284);
    assert_eq!(
        s.settings("hub_visibility_caption")["text"],
        "Personal Hubs connect your Macs automatically; Team Sign-In (OIDC) Hubs start private to your account (@user) until shared with Everyone."
    );
    assert!(s.settings("host_hub_guidance").is_null());
    capture("settings", "settings_add_hub");
    let scroll_to_top = || f.send(p, json!({"op":"test_settings_scroll","offset":10000}));
    let coord = |view: &Value, key: &str| view[key].as_f64().unwrap();
    let assert_action_bar_visible = |s: &Value, height| {
        let form = s.settings("add_hub_form");
        let scroll = s.settings("settings_hubs_tab");
        let bottom = coord(&form, "y");
        let clip_bottom = coord(&scroll, "content_y");
        assert_eq!(coord(&form, "height"), height);
        assert!(clip_bottom <= bottom && clip_bottom + coord(&scroll, "height") >= bottom + 44.0);
    };
    scroll_to_top();
    control(&f, p, "settings_hub_auth:oidc");
    let collapsed = inspect(&f, p);
    assert_action_bar_visible(&collapsed, 284.0);
    assert_eq!(
        collapsed.settings("manual_hub_oidc")["text"],
        "▸ Configure OIDC settings manually…"
    );
    assert_eq!(
        collapsed.settings("hub_oidc_discovery_summary")["text"],
        "Sign-in settings (issuer, client ID, port) are auto-discovered from the Hub URL."
    );
    assert!(collapsed.settings("settings_hub_issuer").is_null());
    scroll_to_top();
    control(&f, p, "manual_hub_oidc");
    let expanded = inspect(&f, p);
    assert_action_bar_visible(&expanded, 330.0);
    assert!(expanded.settings("hub_oidc_discovery_summary").is_null());
    let caption = expanded.settings("hub_visibility_caption");
    assert_eq!(caption["y"], 40);
    assert_eq!(caption["height"], 28);
    let form = expanded.settings("add_hub_form");
    let children = form["children"].as_array().unwrap();
    for (i, child) in children.iter().enumerate() {
        let (x, y) = (coord(child, "x"), coord(child, "y"));
        let (right, top) = (x + coord(child, "width"), y + coord(child, "height"));
        assert!(
            x >= 6.0 && y >= 6.0 && right <= 474.0 && top <= 324.0,
            "{child}"
        );
        for other in &children[i + 1..] {
            let (ox, oy) = (coord(other, "x"), coord(other, "y"));
            assert!(
                right <= ox
                    || top <= oy
                    || ox + coord(other, "width") <= x
                    || oy + coord(other, "height") <= y,
                "{child} overlaps {other}"
            );
        }
    }
    capture("settings", "settings_add_hub_manual_oidc");
    control(&f, p, "cancel_add_hub");
    control(&f, p, "hub_options:local");
    control(&f, p, "edit_hub:local");
    let local = inspect(&f, p);
    assert!(!local.settings("settings_hub_user").is_null());
    let local_form_height = local.settings("add_hub_form")["height"].as_f64().unwrap();
    capture("settings", "settings_edit_local");
    super::settlement::input(&f, p, "settings_hub_user", "bob");
    control(&f, p, "submit_add_hub");
    let request = latest(&f, p, "setup_save_hub");
    send_ui_fixture(
        &f,
        p,
        json!({"op":"error","source_op":"setup_save_hub","request_id":request["request_id"],"error":"INVALID_INPUT: Username is invalid"}),
    );
    let mounted_error = inspect(&f, p);
    assert_eq!(mounted_error["settings_rebuild_deferred"], true);
    assert_eq!(
        mounted_error.settings("add_hub_error")["text"],
        "Username is invalid"
    );
    assert!(
        mounted_error.settings("add_hub_form")["height"]
            .as_f64()
            .unwrap()
            > local_form_height
    );
    f.send(p, json!({"op":"test_end_editing"}));
    let local_error = inspect(&f, p);
    let error = local_error.settings("add_hub_error");
    let user = local_error.settings("settings_hub_user");
    assert_eq!(
        local_error.settings("add_hub_form")["height"]
            .as_f64()
            .unwrap(),
        local_form_height + error["height"].as_f64().unwrap() + 8.0
    );
    assert!(
        user["y"].as_f64().unwrap()
            >= error["y"].as_f64().unwrap() + error["height"].as_f64().unwrap() + 8.0
    );
    control(&f, p, "cancel_add_hub");
    control(&f, p, "hub_options:work");
    control(&f, p, "edit_hub:work");
    let remote = inspect(&f, p);
    let management = remote.settings("hub_management_section");
    assert_eq!(management["height"], 66);
    assert_action_bar_visible(&remote, 284.0 + coord(&management, "height"));
    assert_eq!(
        remote.settings("hub_oidc_discovery_summary")["text"],
        "OIDC: id.example.com · Auto-discovered"
    );
    let form = remote.settings("add_hub_form");
    assert!(
        coord(&form, "y") + coord(&form, "height")
            < coord(&remote.settings("connected_hubs_heading"), "y")
    );
    capture("settings", "settings_edit_remote");
    control(&f, p, "cancel_add_hub");
    control(&f, p, "settings_tab:apps");
    control(&f, p, "open_uninstall_confirm");
    let s = inspect(&f, p);
    let sheet = s.settings("confirmation_sheet");
    assert!(sheet["width"].as_f64().unwrap() > 0.0);
    assert_eq!(sheet["on_screen"], false);
    assert_eq!(sheet["attached"], false);
    assert_eq!(s.settings("settings_footer")["hidden"], false);
    capture("settings", "settings_uninstall_modal");
    control(&f, p, "confirmation_cancel");
    control(&f, p, "close_settings");
    assert_eq!(inspect(&f, p)["settings_open"], false);
}

// The isolated runner forwards only explicit screenshot opt-ins.
#[test]
#[ignore = "writes website assets when CITO_UPDATE_SCREENSHOTS=1"]
fn generate_site_screenshots() {
    let update_screenshots = std::env::var("CITO_UPDATE_SCREENSHOTS").as_deref() == Ok("1");
    if !update_screenshots {
        return;
    }
    let f = Fixture::new(json!({}));
    let p = f.spawn(test_ui_binary(), &[], &[("TZ", "UTC")]);
    let inventory = builtin_inventory(&f);
    let apps = inventory["harnesses"].as_array().unwrap();
    assert_eq!(apps.len(), 4);
    // Keep these example session roles independent of display order.
    let (build, review, listening, reload) = ("antigravity", "claude", "codex", "pi");
    let output = match std::env::var_os("CITO_SCREENSHOT_DIR") {
        Some(dir) => std::path::absolute(dir).unwrap(),
        None => root().join("site/assets/screenshots"),
    };
    fs::create_dir_all(&output).unwrap();
    let capture = |surface: &str, name: &str, export: bool| {
        if export {
            let path = output.join(format!("{name}-dark.png"));
            capture_png(&f, p, surface, &path, Some("dark"), None);
        }
        let Some(matrix) = std::env::var_os("CITO_TEST_SNAPSHOT_DIR") else {
            return;
        };
        let matrix = std::path::PathBuf::from(matrix);
        let sizes: &[(u32, u32)] = match surface {
            "menu" => &[(340, 0)],
            "directory" => &[(736, 440), (480, 420), (900, 560)],
            "settings" => &[(520, 460), (480, 360), (680, 560)],
            _ => unreachable!(),
        };
        let resize = |width, height| {
            if height > 0 {
                f.send(p, json!({"op":"test_resize_panel","surface":surface,"width":width,"height":height}));
            }
        };
        for style in ["overlay", "legacy"] {
            f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
            for &(width, height) in sizes {
                resize(width, height);
                if name.starts_with("settings-hubs-") {
                    let snapshot = inspect(&f, p);
                    let viewport = snapshot.settings("settings_hubs_tab");
                    let top = viewport["document_height"].as_f64().unwrap()
                        - viewport["content_height"].as_f64().unwrap();
                    f.send(
                        p,
                        json!({"op":"test_settings_scroll","offset":top.max(0.0)}),
                    );
                }
                if height == 360 && matches!(name, "settings-channels" | "settings-hubs") {
                    let s = inspect(&f, p);
                    let (tab, rows): (&str, &[&str]) = if name == "settings-channels" {
                        (
                            "settings_channels_tab",
                            &[
                                "inbox_control_bar",
                                "inbox_ack_on_delivery",
                                "external_channels_heading",
                                "settings_channel:telegram",
                                "hub_services_heading",
                            ],
                        )
                    } else {
                        (
                            "settings_hubs_tab",
                            &["host_name_row", "connected_hubs_heading"],
                        )
                    };
                    let scroll = s.settings(tab);
                    let n = |key: &str| scroll[key].as_f64().unwrap();
                    assert!(
                        (n("document_height") - n("content_height") - n("content_y")).abs() < 1.0,
                        "{name}/{style}: lost the top anchor"
                    );
                    let visible = scroll["fully_visible_rows"].as_array().unwrap();
                    for id in rows {
                        assert!(
                            visible.contains(&json!(id)),
                            "{name}/{style}: {id} is clipped"
                        );
                    }
                    if name == "settings-channels" {
                        // At compact height the secondary service can extend below the fold.
                        f.send(p, json!({"op":"test_settings_scroll","offset":0}));
                        let scrolled = inspect(&f, p).settings(tab);
                        assert!(scrolled["fully_visible_rows"]
                            .as_array()
                            .unwrap()
                            .contains(&json!("stratum_hub:telegram")));
                        f.send(
                            p,
                            json!({"op":"test_settings_scroll","offset":n("content_y")}),
                        );
                    }
                }
                for appearance in ["light", "dark"] {
                    let path =
                        matrix.join(format!("{name}-{width}x{height}-{style}-{appearance}.png"));
                    let snapshot = inspect_as(&f, p, Some(appearance));
                    let sheet = snapshot.settings("confirmation_sheet");
                    let pixels = if surface == "settings" && sheet.is_object() {
                        Some((
                            (sheet["width"].as_f64().unwrap() * 2.0) as u32,
                            (sheet["height"].as_f64().unwrap() * 2.0) as u32,
                        ))
                    } else {
                        (height > 0).then_some((2 * width, 2 * height))
                    };
                    capture_png(&f, p, surface, &path, Some(appearance), pixels);
                }
            }
        }
        resize(sizes[0].0, sizes[0].1);
        f.send(p, json!({"op":"test_tile_scroll_views","style":"legacy"}));
        f.send(p, json!({"op":"test_appearance","appearance":"dark"}));
    };

    let manifests = crate::distribution::bundled_manifests(&root().join("plugins"));
    let manifest = |id: &str| {
        manifests
            .iter()
            .find(|(_, m)| m["id"] == id)
            .map(|(_, m)| m)
            .unwrap()
    };
    let reload_hint = manifest(reload)["reloadHint"].as_str().unwrap();
    let mut cfg = builtin_settings_fixture(&inventory);
    cfg["global_shortcut"] = json!("default");
    for app in cfg["apps"].as_array_mut().unwrap() {
        let id = app["id"].as_str().unwrap();
        let configured = [review, listening, reload].contains(&id);
        app["needs_reload"] = json!(id == reload);
        app["detail"] = if app["needs_reload"] == true {
            json!(reload_hint)
        } else if configured {
            json!("Connected")
        } else {
            json!("Click Set Up to connect")
        };
        assert!(app["detail"].is_string());
        app["configured"] = json!(configured);
        app["status"] = json!(if configured {
            "ready"
        } else {
            "not_configured"
        });
    }
    cfg["hubs"][0]["human_state_status"] = json!("current");
    cfg["hubs"][1]["user"] = json!("bob");
    cfg["hubs"][1]["url"] = json!("https://cito.example.com");
    cfg["hubs"][1]["mcp_enabled"] = json!(true);
    cfg["hubs"][1]["mcp_url"] = json!("https://cito.example.com/mcp");
    cfg["hubs"][1]["auth_mode"] = json!("oidc");
    cfg["hubs"][1]["issuer"] = json!("https://id.example.com");
    cfg["hubs"][1]["client_id"] = json!("cito");
    cfg["host_hub"]["enabled"] = json!(true);
    cfg["host_hub"]["running"] = json!(true);
    cfg["host_hub"]["endpoint_url"] = json!("https://mac.test");
    cfg["host_hub"]["lan_url"] = json!("https://mac.test");
    cfg["host_hub"]["tailscale_url"] = json!("https://mesh.test");
    cfg["host_hub"]["mcp_url"] = json!("https://mac.test/mcp");
    cfg["host_hub"]["lan_mcp_url"] = json!("https://mac.test/mcp");
    cfg["host_hub"]["tailscale_mcp_url"] = json!("https://mesh.test/mcp");
    cfg["host_hub"]["invite_command"] =
        json!("cito setup --hub personal --url https://mac.test --default");
    cfg["host_name"] = json!({
        "effective": "studio",
        "configured": "studio",
        "os_default": "Studio-Mac.local",
        "environment": null
    });
    // Configure a real shared inbox destination through the daemon, with the Bot API confined to loopback.
    let api = root().join("crates/cito-native/tests/support/telegram-api.py");
    let server = f.spawn("python3", &[api.to_str().unwrap()], &[]);
    wait(|| !f.frames(server).is_empty());
    let endpoint = format!("http://127.0.0.1:{}", f.frames(server)[0]["port"]);
    let mut telegram = manifest("telegram").clone();
    telegram["command"] = json!([TELEGRAM]);
    telegram["fields"]
        .as_array_mut()
        .unwrap()
        .push(json!({"key":"apiBaseUrl","label":"Test API URL","scope":"hub","type":"string"}));
    install_builtin_override(&f, "telegram", telegram);
    let daemon = f.daemon(&[]);
    f.action_ok(json!({"op":"save_hub_service","channel_id":"telegram","values":{"botToken":"123:test","apiBaseUrl":endpoint}}));
    f.action_ok(json!({"op":"channel_save","channel_id":"telegram","enabled":true,"display_label":"@alice","values":{"chatId":"123"}}));
    f.action_ok(json!({"op":"channel_test","channel_id":"telegram"}));
    let paired = f.snapshot();
    let channel = &paired["settings"]["channels"][0];
    assert_eq!(channel["id"], "telegram");
    assert_eq!(channel["configured"], true, "{channel}");
    assert_eq!(channel["service_label"], "@example_bot");
    assert_eq!(channel["display_label"], "@alice");
    cfg["channels"] = paired["settings"]["channels"].clone();
    cfg["hubs"][0]["attachments"] = paired["hubs"][0]["attachments"].clone();
    let channel_states = std::env::var_os("CITO_TEST_SNAPSHOT_DIR").map(|_| {
        f.action_ok(json!({"op":"set_human_device","hub":"local","attach":false,
            "expected_authority":paired["hubs"][0]["action_authority"],"expected_binding":paired["hubs"][0]["this_mac_human"]["binding"]}));
        let detached = f.snapshot();
        f.action_ok(json!({"op":"human_inbox_update","hub":"local","paused":true,
            "expected_control_revision":detached["hubs"][0]["human_control_revision"]}));
        let paused = f.snapshot();
        f.action_ok(json!({"op":"channel_toggle","hub":"local","channel_id":"telegram","enabled":false}));
        [detached, paused, f.snapshot()]
    });
    f.stop(daemon);
    let mut frame = state_with_settings(cfg);
    frame["hubs"][0]["human_state_status"] = json!("current");
    frame["hubs"][0]["attachments"] = frame["settings"]["hubs"][0]["attachments"].clone();
    frame["hubs"][1]["user"] = json!("bob");
    frame["hubs"][1]["auth_mode"] = json!("oidc");
    frame["harnesses"] = inventory["harnesses"].clone();
    frame["listeners"][0]["harness"] = json!(listening);
    frame["listeners"][0]["display_address"] = json!(format!("alice/{listening}#abcd"));
    frame["listeners"][0]["title"] = json!("Release review");
    frame["listeners"][0]["cwd"] = json!("~/Projects/acme/service");
    frame["listeners"][0]["host_name"] = json!("studio");
    frame["unread_count"] = json!(2);
    frame["directory_online_count"] = json!(5);
    frame["available"] = json!([
        {"harness":review,"session_id":"design","title":"Design review","cwd":"~/Projects/acme/service","endpoint_pid":1},
        {"harness":reload,"session_id":"build","title":"Build checks","cwd":"~/Projects/acme/service","needs_reload":true,"reload_hint":reload_hint,"reload_command":manifest(reload)["reloadCommand"]}
    ]);
    let mut remote_fleet = peer("laptop-work");
    remote_fleet["hub"] = json!("personal");
    remote_fleet["user"] = json!("alice");
    remote_fleet["harness"] = json!(build);
    remote_fleet["display_address"] = json!(format!("alice/{build}#ef01"));
    remote_fleet["title"] = json!("API migration");
    remote_fleet["host_id"] = json!("laptop");
    remote_fleet["host_name"] = json!("laptop");
    remote_fleet["is_self_principal"] = json!(true);
    remote_fleet["cwd"] = json!("~/Projects/acme/service");
    remote_fleet["about"] = Value::Null;
    frame["remote_fleet_fixture"] = json!([remote_fleet]);
    f.send(p, json!({"op":"test_tile_scroll_views","style":"legacy"}));
    f.send(p, json!({"op":"test_appearance","appearance":"dark"}));
    send_ui_fixture(&f, p, frame.clone());
    f.send(p, json!({"op":"test_status_click"}));
    control(&f, p, "toggle_available");
    let menu = inspect_as(&f, p, Some("dark"));
    assert_eq!(menu["popover_shown"], true);
    assert_eq!(menu.menu("menu_hub_picker")["kind"], "popup");
    assert_eq!(
        menu.menu("menu_hub_picker").option("personal")["title"],
        "personal"
    );
    assert_eq!(menu.menu("menu_hub_picker").option("work")["title"], "work");
    assert_eq!(menu.menu("fleet_device_picker")["text"], "All Devices");
    assert_eq!(
        menu.menu("open_directory")["tooltip"],
        "Quick Search (⌘K in Cito · ⌃⌥K anywhere)"
    );
    assert!(menu.menu("directory_global_shortcut_badge").is_null());
    for id in [
        "open_activity",
        "open_directory",
        "open_settings",
        "fleet_host_filter",
        "more:personal:repo-abcdefghijkl",
        "more:laptop:personal:laptop-work",
        &format!("candidate_title:{review}:design"),
        &format!("listen:{review}:design"),
        &format!("reload:{reload}:build"),
    ] {
        assert_eq!(menu.menu(id)["hidden"], false, "Menu: {id}");
    }
    assert_eq!(
        menu.menu("toggle_available")["text"],
        "AVAILABLE ON THIS MAC · 2"
    );
    assert_eq!(
        menu.menu(&format!("candidate_hint:{reload}:build"))["text"],
        reload_hint
    );
    // Keep the published aspect ratio while showing both enrollment examples.
    // The matrix below still captures the complete unfiltered fleet.
    pick(&f, p, "fleet_device_picker", "this-mac");
    let exported = inspect(&f, p);
    assert_eq!(
        exported.menu("fleet_device_picker")["selected_id"],
        "this-mac"
    );
    capture_png(
        &f,
        p,
        "menu",
        &output.join("menu-dark.png"),
        Some("dark"),
        Some((680, 992)),
    );
    pick(&f, p, "fleet_device_picker", "");
    capture("menu", "menu", false);
    render_png(&f, p, "menu", "menu-popover.png");
    f.send(p, json!({"op":"test_status_click"}));
    if std::env::var_os("CITO_TEST_SNAPSHOT_DIR").is_some() {
        let mut overflow = frame.clone();
        let rows: Vec<_> = [
            "Release review",
            "Review notes",
            "Preview build",
            "Test run",
            "Packaging",
            "Follow-up",
        ]
        .into_iter()
        .enumerate()
        .map(|(i, title)| {
            let mut row = frame["listeners"][0].clone();
            row["session_id"] = json!(format!("session-{i}"));
            row["listener_id"] = json!(format!("c_session-{i}"));
            row["scoped_id"] = json!(format!("personal:session-{i}"));
            row["display_address"] = json!(format!("alice/{listening}#{i:04x}"));
            row["title"] = json!(title);
            row
        })
        .collect();
        overflow["listeners"] = json!(rows);
        overflow["remote_fleet_fixture"] = json!([]);
        for (style, width) in [("overlay", 302.0), ("legacy", 287.0)] {
            f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
            for (count, name, text) in [(100, "99-plus", "99+"), (0, "zero", "")] {
                overflow["unread_count"] = json!(count);
                send_ui_fixture(&f, p, overflow.clone());
                let s = inspect(&f, p);
                let badge = s.menu("activity_unread_badge");
                assert_eq!(badge["text"], text);
                assert_eq!(badge["hidden"], count == 0);
                assert_eq!(s.menu("active_scroll")["scroll_required"], true);
                let more = s.menu("more:personal:session-0");
                let app = s.menu("session_badge:personal:session-0");
                assert_eq!(
                    more["x"].as_f64().unwrap() + more["width"].as_f64().unwrap()
                        - app["x"].as_f64().unwrap(),
                    width
                );
                render_png(
                    &f,
                    p,
                    "menu",
                    &format!("menu-overflow-rail-{width}-{name}.png"),
                );
            }
        }
        send_ui_fixture(&f, p, frame.clone());
    }

    let peers: Vec<_> = [
        ("personal", "alice", "human", "Inbox"),
        ("work", "bob", "human", "Inbox"),
        ("personal", "bob", review, "Design"),
        ("work", "bob", build, "Build"),
        ("work", "alice", listening, "Release"),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (hub, user, harness, title))| {
        let id = format!("example-{i}");
        let mut row = peer(&id);
        let address = if harness == "human" {
            format!("@{user}")
        } else {
            format!("{user}/{harness}#{:04x}", i + 256)
        };
        let display = if hub == "personal" {
            address.clone()
        } else {
            format!("{hub}:{address}")
        };
        row["hub"] = json!(hub);
        row["user"] = json!(user);
        row["harness"] = json!(harness);
        row["is_self_principal"] =
            json!(hub == "personal" && user == "alice" && harness == "human");
        row["scoped_id"] = json!(format!("{hub}:{id}"));
        row["display_address"] = json!(display);
        row["copy_address"] = json!(format!("{hub}:{address}"));
        row["title"] = json!(title);
        row["about"] = Value::String(String::new());
        row["repo"] = if harness == "human" {
            Value::Null
        } else {
            json!("acme/service")
        };
        row["branch"] = Value::Null;
        row
    })
    .collect();
    f.send(p, json!({"op":"test_open_panel","surface":"directory"}));
    let shown_peers = [&peers[0], &peers[2], &peers[4]];
    let local_candidates = [(review, "design", "Design review", false), (reload, "build", "Build checks", true)]
        .map(|(harness, session, title, needs_reload)| {
            let label = apps.iter().find(|app| app["id"] == harness).unwrap()["display_name"].clone();
            json!({"hub":"personal","harness":harness,"harness_label":label,"session_id":session,
                "title":title,"cwd":"~/Projects/acme/service","repo":"acme/service","branch":"main",
                "hub_ready":true,"endpoint_ready":true,"endpoint_pid":1,"ready_to_listen":!needs_reload,
                "needs_reload":needs_reload,"reload_command":needs_reload.then(|| manifest(harness)["reloadCommand"].clone())})
        });
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":shown_peers,"matched_count":5,"online_count":5,"local_candidates":local_candidates,"local_candidate_total":2}),
    );
    let directory = inspect_as(&f, p, Some("dark"));
    assert_eq!(
        directory.directory("directory_summary")["text"],
        "3 shown · 5 matched · 5 online · 2 on this Mac"
    );
    assert_eq!(
        directory.directory("dir_section:local:personal")["text"],
        "Available on This Mac · personal"
    );
    assert_eq!(
        directory.directory(&format!("listen_directory:personal:{review}:design@1"))["text"],
        "+ Listen"
    );
    assert_eq!(
        directory.directory(&format!("copy_reload:personal:{reload}:build@1"))["text"],
        manifest(reload)["reloadCommand"]
    );
    assert_eq!(
        directory.directory("directory_hub_picker")["text"],
        "All Hubs"
    );
    assert_eq!(
        directory
            .directory("directory_type_picker")
            .option("dir_harness:human")["title"],
        "People"
    );
    for app in apps {
        let option = directory
            .directory("directory_type_picker")
            .option(&format!("dir_harness:{}", app["id"].as_str().unwrap()));
        assert_eq!(option["title"], app["display_name"]);
    }
    assert_eq!(
        directory
            .directory("directory_type_picker")
            .option("dir_harness:pi")["title"],
        "Pi"
    );
    assert_eq!(
        directory.directory("directory_type_picker")["kind"],
        "popup"
    );
    for row in shown_peers {
        assert_eq!(
            directory.directory(&format!("dir_peer:{}", row["scoped_id"].as_str().unwrap()))
                ["hidden"],
            false
        );
    }
    assert_eq!(
        directory.directory("dir_title:personal:example-0")["text"],
        "@alice (You)"
    );
    capture("directory", "directory", true);
    if std::env::var_os("CITO_TEST_SNAPSHOT_DIR").is_some() {
        control(&f, p, "dir_peer:personal:example-2");
        assert_eq!(
            inspect(&f, p).directory("directory_selection_actions")["hidden"],
            false
        );
        control(&f, p, "msg_dir:personal:example-2");
        let composing = inspect(&f, p);
        assert_eq!(composing["composer_target"], "personal:example-2");
        assert_eq!(
            composing.directory("directory_selection_actions")["hidden"],
            true
        );
        f.send(p, json!({"op":"test_composer_input","value":"Please check the release notes before approval."}));
        capture("directory", "directory-composing", false);
        f.send(p, json!({"op":"test_composer_input","value":""}));
        control(&f, p, "composer_cancel");
        control(&f, p, "close_directory");
        f.send(
            p,
            json!({"op":"test_open_panel","surface":"directory","quick_select":true}),
        );
        send_fixture(
            &f,
            p,
            json!({"op":"directory","peers":shown_peers,"matched_count":5,"online_count":5,"local_candidates":local_candidates,"local_candidate_total":2}),
        );
        capture("directory", "quick-search", false);
        control(&f, p, "close_directory");
        f.send(p, json!({"op":"test_open_panel","surface":"directory"}));
    }

    control(&f, p, "dir_mode:activity");
    control(&f, p, "act_filter:all");
    // Freeze both the reader's timestamp and the list's relative-time origin.
    let snapshot_time = (std::env::var_os("CITO_TEST_SNAPSHOT_DIR").is_some()
        || update_screenshots)
        .then_some(1_735_812_000_000);
    let now = snapshot_time.unwrap_or_else(cito_native::plugins::now_ms);
    if snapshot_time.is_some() {
        f.send(
            p,
            json!({"op":"test_activity_time","timestamp":cito_native::core::identity::iso(now)}),
        );
    }
    let activity: Vec<_> = [
        (4, "## Hold the release?\n\nThe **rollback test** is missing. Should I wait for it before approving the release?", true, true),
        (2, "Design ready for review.", true, true),
        (3, "Build checks passed on main.", true, false),
        (4, "Please share the build log.", false, false),
        (0, "I’ll review the design today.", false, false),
    ].into_iter().enumerate().map(|(i, (sender, message, for_me, unread))| {
        let row = &peers[sender];
        let human_target = if row["hub"] == "personal" { "@alice" } else { "@bob" };
        json!({"hub":row["hub"],"signal_id":format!("example-{i}"),"listener_id":if for_me { "c_inbox" } else { "c_build" },
            "from_user":row["user"],"from_host_name":"studio","from_harness":row["harness"],"from_title":row["title"],
            "from_scoped_id":row["scoped_id"],"from_display_address":row["display_address"],
            "target_harness":if for_me { "human" } else if i == 4 { review } else { build },
            "target_title":if for_me { "Inbox" } else if i == 4 { "Design" } else { "Build" },
            "target_display_address":if for_me { json!(human_target) } else if i == 4 { peers[2]["copy_address"].clone() } else { peers[3]["display_address"].clone() },
            "outbound":i == 4,"reply_preview":(i == 4).then_some("Can you review the design?"),
            "acknowledged_at_ms":(!unread && for_me).then_some(now),
            "message":message,"created_at":cito_native::core::identity::iso(now - i as u64 * 60_000),
            "unread":unread,"for_me":for_me,"can_reply":for_me})
    }).collect();
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":peers,"activity":activity,"activity_filter":"all",
        "activity_total":activity.len(),"activity_unread_count":2,"unread_count":2,"activity_snapshot":"1:example",
        "activity_bulk":{"version":1,"mark_read_snapshot":"example-read","clear_history_snapshot":"example-clear"}}),
    );
    let stream = inspect_as(&f, p, Some("dark"));
    assert_eq!(stream.menu("activity_unread_badge")["text"], "2");
    assert_eq!(
        stream.menu("open_activity")["accessibility_label"],
        "Inbox, 2 unread"
    );
    assert_eq!(
        stream.directory("directory_summary")["text"],
        "5 messages · 2 unread"
    );
    assert_eq!(stream.directory("act_filter:all")["text"], "All Activity");
    assert!(stream.directory("act_title:personal:example-4")["text"]
        .as_str()
        .unwrap()
        .starts_with("You → "));
    // Leave the unread release question selected for the capture.
    for (minutes, item) in activity.iter().enumerate().rev() {
        let hub = item["hub"].as_str().unwrap();
        let row = format!("{hub}:{}", item["signal_id"].as_str().unwrap());
        let message = item["message"].as_str().unwrap();
        let preview = stream.directory(&format!("act_msg:{row}"));
        let dot = stream.directory(&format!("act_unread:{row}"));
        assert_eq!(dot["hidden"], item["unread"] != true);
        assert_eq!(preview["hidden"], false);
        let first_line = message.lines().next().unwrap();
        assert_eq!(preview["text"], first_line.trim_start_matches("## "));
        assert!(
            preview["label_measured_width"].as_f64().unwrap()
                <= preview["label_width"].as_f64().unwrap(),
            "Activity excerpt would truncate: {row}: {}",
            preview["text"]
        );
        // Default surfaces share a readable destination; routes belong in Details.
        let sender = if item["outbound"] == true {
            "You".to_owned()
        } else {
            format!(
                "{} · @{}",
                item["from_title"].as_str().unwrap(),
                item["from_user"].as_str().unwrap()
            )
        };
        let address = item["target_display_address"].as_str().unwrap();
        let to = if item["target_harness"] == "human" {
            address
        } else {
            item["target_title"].as_str().unwrap()
        };
        let title = stream.directory(&format!("act_title:{row}"));
        assert_eq!(title["hidden"], false);
        assert_eq!(title["text"], format!("{sender} → {to} · {hub}"));
        assert_eq!(title["tooltip"], title["text"]);
        let time = stream.directory(&format!("act_time:{row}"));
        let right_edge =
            |node: &Value| node["x"].as_f64().unwrap() + node["width"].as_f64().unwrap();
        assert_eq!(time["hidden"], false);
        assert_eq!(time["y"], title["y"]);
        assert!(right_edge(&title) < time["x"].as_f64().unwrap());
        assert_eq!(right_edge(&time), right_edge(&preview));
        assert!(!time["text"].as_str().unwrap().is_empty());
        if snapshot_time.is_some() {
            let expected = if minutes == 0 {
                "Just now".to_owned()
            } else {
                format!("{minutes}m ago")
            };
            assert_eq!(time["text"], expected);
        }
        control(&f, p, &format!("activity_row:{row}"));
        let reader = inspect_as(&f, p, Some("dark"));
        let reply = reader.directory(&format!("reader_reply:{row}"));
        if item["target_harness"] == "human" && item["outbound"] != true {
            assert_eq!(
                reply["enabled"],
                item["can_reply"] == true && item["from_scoped_id"].is_string()
            );
        } else {
            assert!(reply.is_null());
        }
        directory::assert_message_actions(
            &reader,
            &row,
            item["target_harness"] == "human" && item["outbound"] != true && item["unread"] == true,
        );
        assert_eq!(
            reader.directory(&format!("reader_copy:{row}"))["enabled"],
            true
        );
        let body = reader.directory("reader_text");
        assert_eq!(body["hidden"], false);
        assert_eq!(body["selectable"], true);
        let text = body["text"].as_str().unwrap();
        assert!(text.starts_with(&format!("{sender} → {to}\n{hub} · studio · ")));
        if first_line.starts_with("## ") {
            assert!(text.ends_with("\n\nHold the release?\n\nThe rollback test is missing. Should I wait for it before approving the release?"));
            let runs = body["runs"].as_array().unwrap();
            assert_eq!(runs[0]["size"], 17);
            for (text, size) in [("Hold the release?", 20), ("rollback test", 16)] {
                assert!(
                    runs.iter().any(|run| run["text"] == text
                        && run["bold"] == true
                        && run["size"] == size),
                    "{runs:?}"
                );
            }
        } else {
            assert!(text.ends_with(&format!("\n\n{message}")));
        }
        for view in [&title, &body] {
            assert_eq!(view["accessibility_value"], view["text"]);
            for field in [
                "text",
                "accessibility_value",
                "accessibility_label",
                "tooltip",
            ] {
                assert!(
                    !view[field].as_str().unwrap().contains('#'),
                    "{row}: {field}"
                );
            }
        }
        if let Some(quote) = item["reply_preview"].as_str() {
            assert!(text.contains(&format!("In reply to: {quote}\n")));
        }
        assert_eq!(
            reader.directory("reader_body_scroll")["scroll_required"],
            false,
            "{row}"
        );
        f.send(p, json!({"op":"test_directory_menu_command","id":format!("reader_actions:{row}"),"title":"Details…"}));
        let details = inspect(&f, p).directory("details_text");
        assert_eq!(details["selectable"], true);
        assert!(details["text"]
            .as_str()
            .unwrap()
            .contains(&format!("\nTo: {address}\n")));
        control(&f, p, "details_done");
    }
    // Verify the selected message can be marked read without changing the capture's unread state.
    let selected = inspect_as(&f, p, Some("dark"));
    assert_eq!(
        selected.directory("mark_read_activity:work:example-0")["enabled"],
        true
    );
    capture("directory", "activity", true);
    if std::env::var_os("CITO_TEST_SNAPSHOT_DIR").is_some() {
        control(&f, p, "reader_reply:work:example-0");
        let reply = inspect(&f, p);
        assert!(reply.directory("reader_reply:work:example-0").is_null());
        assert_eq!(reply.directory("composer_send")["text"], "Send ⏎");
        f.send(
            p,
            json!({"op":"test_composer_input","value":"Please wait for the rollback test."}),
        );
        capture("directory", "inbox-reply", false);
        f.send(p, json!({"op":"test_composer_input","value":""}));
    }
    control(&f, p, "close_directory");
    control(&f, p, "open_settings");
    for tab in ["apps", "channels", "hubs"] {
        if tab == "apps" {
            // Make Settings key once so native checkboxes keep their active tint.
            f.send(
                p,
                json!({"op":"test_control","id":"settings_tab:apps","pointer":true}),
            );
        } else {
            control(&f, p, &format!("settings_tab:{tab}"));
        }
        f.send(p, json!({"op":"test_end_editing"}));
        let snapshot = inspect_as(&f, p, Some("dark"));
        assert_eq!(snapshot["settings_tab"], tab);
        for tab in ["apps", "channels", "hubs"] {
            assert_eq!(
                snapshot.settings(&format!("settings_tab:{tab}"))["focused"],
                false
            );
        }
        match tab {
            "apps" => {
                assert_eq!(
                    snapshot.settings("remote_mcp_title")["text"],
                    "Remote MCP Connectors"
                );
                assert_eq!(
                    snapshot.settings("remote_mcp_endpoint")["text"],
                    "https://cito.example.com/mcp"
                );
                assert_eq!(snapshot.settings("remote_mcp_hub")["text"], "Hub: work");
                assert_eq!(
                    snapshot.settings("copy_connector_mcp_url")["text"],
                    "Copy MCP URL"
                );
                for app in apps {
                    let id = app["id"].as_str().unwrap();
                    assert_eq!(
                        snapshot.settings(&format!("settings_app:{id}"))["hidden"],
                        false
                    );
                    assert_eq!(
                        snapshot.settings(&format!("settings_app_surfaces:{id}"))["text"],
                        manifest(id)["surfaces"],
                        "Agent Apps surfaces: {id}"
                    );
                    let status = if id == reload {
                        format!(
                            "Reload Needed · Run {} in {}, or restart the app.",
                            manifest(id)["reloadCommand"].as_str().unwrap(),
                            app["display_name"].as_str().unwrap()
                        )
                    } else if id == build {
                        "Not Set Up · Click Set Up to connect".to_owned()
                    } else {
                        format!("Connected · {} active", usize::from(id == listening))
                    };
                    assert_eq!(
                        snapshot.settings(&format!("settings_app_status:{id}"))["text"],
                        status
                    );
                }
                assert_eq!(snapshot.settings("global_shortcut_row")["hidden"], false);
                assert_eq!(
                    snapshot.settings("global_shortcut_status")["text"],
                    "Default · ⌃⌥K"
                );
            }
            "channels" => {
                assert_eq!(
                    snapshot.settings("inbox_control_title")["text"],
                    "Inbox · @alice"
                );
                assert_eq!(
                    snapshot.settings("inbox_control_summary")["text"],
                    "Telegram · Activity on this Mac"
                );
                assert_eq!(snapshot.settings("toggle_inbox")["enabled"], true);
                let ack = snapshot.settings("inbox_ack_on_delivery");
                assert_eq!(ack["enabled"], true);
                assert_eq!(ack["accessibility_value"], 1);
                assert_eq!(snapshot.settings("test_channel:telegram")["enabled"], true);
                for channel in inventory["settings"]["channels"].as_array().unwrap() {
                    assert_eq!(
                        snapshot.settings(&format!(
                            "edit_hub_service:{}",
                            channel["id"].as_str().unwrap()
                        ))["text"],
                        "Manage Service…"
                    );
                }
            }
            "hubs" => {
                for id in [
                    "host_hub_card",
                    "host_name_row",
                    "settings_hub:personal",
                    "settings_hub:work",
                ] {
                    assert_eq!(snapshot.settings(id)["hidden"], false);
                }
                assert_eq!(snapshot.settings("host_name")["text"], "studio");
                let heading = snapshot.settings("connected_hubs_heading");
                assert_eq!(heading["text"], "Connected Hubs");
                assert!(
                    heading["y"].as_f64().unwrap()
                        > snapshot.settings("host_hub_card")["y"].as_f64().unwrap()
                );
                assert!(snapshot.settings("host_hub_options_pane").is_null());
                assert_eq!(
                    snapshot.settings("copy_hub_mcp_url:work")["text"],
                    "Copy MCP URL"
                );
                assert_eq!(
                    snapshot.settings("copy_hub_invite")["text"],
                    "Copy Invite Code"
                );
            }
            _ => unreachable!(),
        }
        capture("settings", &format!("settings-{tab}"), true);
    }
    if std::env::var_os("CITO_TEST_SNAPSHOT_DIR").is_some() {
        control(&f, p, "host_hub_options");
        f.send(
            p,
            json!({"op":"test_settings_input","id":"host_hub_port","value":"5303"}),
        );
        control(&f, p, "apply_host_hub_port");
        let apply = latest(&f, p, "set_host_hub");
        assert_eq!(apply["port"], 5303);
        f.send(p, json!({"op":"error","source_op":"set_host_hub","request_id":apply["request_id"],"error":"Port already in use"}));
        let failed = inspect(&f, p);
        assert_eq!(failed.settings("host_hub_live_state")["text"], "Running");
        assert_eq!(
            failed.settings("host_hub_error")["text"],
            "Port already in use"
        );
        for (id, title) in [
            ("apply_host_hub_port", "Apply Port"),
            ("copy_hub_invite", "Copy Invite Code"),
            ("copy_host_hub_mcp_url", "Copy MCP URL"),
        ] {
            let control = failed.settings(id);
            assert_eq!(control["enabled"], true, "{id}");
            assert_eq!(control["text"], title);
        }
        let card = failed.settings("host_hub_card");
        let viewport = failed.settings("settings_hubs_tab");
        let offset = card["y"].as_f64().unwrap() + card["height"].as_f64().unwrap()
            - viewport["content_height"].as_f64().unwrap();
        f.send(p, json!({"op":"test_settings_scroll","offset":offset}));
        assert!(
            inspect(&f, p).settings("settings_hubs_tab")["fully_visible_rows"]
                .as_array()
                .unwrap()
                .contains(&json!("host_hub_card"))
        );
        render_png(&f, p, "settings", "settings-apply-port-failed-running.png");
        control(&f, p, "host_hub_options");
        control(&f, p, "open_add_hub");
        let host = "review-and-release-coordination.example.com";
        let url = format!("https://{host}");
        super::settlement::input(&f, p, "settings_hub_url", &url);
        let preview = latest(&f, p, "paste_hub_invite");
        // This fixture hosts no remote service; supply the reviewed display name without I/O.
        let name = "review-and-release-coordination";
        f.send(p, json!({"op":"hub_invite","request_id":preview["request_id"],"config":{"url":url,"resolved_name":name}}));
        f.send(p, json!({"op":"test_end_editing"}));
        assert_eq!(
            inspect(&f, p).settings("hub_default_name")["text"],
            format!("Default: {name}")
        );
        capture("settings", "settings-hubs-add", false);
        control(&f, p, "cancel_add_hub");

        let mut edit = frame.clone();
        for path in ["/hubs/1", "/settings/hubs/1"] {
            let hub = edit.pointer_mut(path).unwrap();
            hub["auth_mode"] = json!("token");
            hub["has_saved_token"] = json!(true);
            hub["endpoint"] = json!("https://cito.example.com");
        }
        send_ui_fixture(&f, p, edit);
        control(&f, p, "hub_options:work");
        control(&f, p, "edit_hub:work");
        let help = || inspect(&f, p).settings("hub_token_instructions")["text"].clone();
        assert!(help().as_str().unwrap().starts_with("Leave blank"));
        capture("settings", "settings-hubs-edit-token", false);
        super::settlement::input(&f, p, "settings_hub_url", "https://team.example.com");
        assert!(help().as_str().unwrap().starts_with("Enter a token"));
        capture("settings", "settings-hubs-token-change", false);
        super::settlement::input(&f, p, "settings_hub_url", "https://");
        assert_eq!(inspect(&f, p).settings("add_hub_error")["hidden"], false);
        capture("settings", "settings-hubs-invalid-url", false);
        control(&f, p, "cancel_add_hub");

        for (ownership, status, action, name) in [
            (
                "standalone_managed",
                "available",
                "install_update",
                "settings-updates",
            ),
            (
                "homebrew_managed",
                "homebrew_available",
                "copy_update_homebrew_command",
                "settings-updates-homebrew",
            ),
        ] {
            let mut update = state_with_settings(builtin_settings_fixture(&inventory));
            update["update"] = super::capabilities::update_fixture(
                &paired["update"],
                ownership,
                status,
                Some("1.2.3"),
            );
            send_ui_fixture(&f, p, update);
            control(&f, p, "open_updates");
            assert_eq!(inspect(&f, p).settings(action)["enabled"], true);
            capture("settings", name, false);
            control(&f, p, "close_updates");
        }
        let mut signed_out = frame.clone();
        signed_out["hubs"][1]["status"] = json!("auth_required");
        signed_out["hubs"][1]["can_login"] = json!(true);
        send_ui_fixture(&f, p, signed_out);
        control(&f, p, "settings_tab:channels");
        pick(&f, p, "channel_hub_picker", "work");
        assert_eq!(inspect(&f, p).settings("sign_in_inbox")["enabled"], true);
        capture("settings", "settings-channels-oidc-recovery", false);

        // Use the daemon's local Hub frames for device, policy and destination states.
        send_ui_fixture(&f, p, paired);
        control(&f, p, "settings_tab:channels");
        assert_eq!(
            inspect(&f, p).settings("this_mac_attachment")["text"],
            "Attached"
        );
        capture("settings", "settings-channels-attached", false);
        // Native tracking windows aren't part of the offscreen Settings view.
        // Check the mounted overflow item, then capture its actual sheet.
        let overflow = inspect_mounted(&f, p).settings("more_channel:telegram");
        assert_eq!(overflow["enabled"], true);
        assert!(overflow["options"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["title"] == "Unpair" && item["enabled"] == true));
        super::settings_channels::channel_menu(&f, p, "more_channel:telegram", "Unpair");
        assert_eq!(
            inspect(&f, p).settings("confirmation_accept")["text"],
            "Unpair"
        );
        capture("settings", "settings-channels-unpair", false);
        control(&f, p, "confirmation_cancel");
        control(&f, p, "toggle_this_mac");
        assert_eq!(
            inspect(&f, p).settings("confirmation_accept")["text"],
            "Detach This Mac"
        );
        capture("settings", "settings-channels-confirmation", false);
        control(&f, p, "confirmation_cancel");
        for (state, (name, id, text)) in channel_states.unwrap().into_iter().zip([
            (
                "settings-channels-detached",
                "this_mac_attachment",
                "Detached",
            ),
            (
                "settings-channels-inbox-paused",
                "toggle_inbox",
                "Resume Inbox",
            ),
            (
                "settings-channels-destination-paused",
                "toggle_channel:telegram",
                "Resume",
            ),
        ]) {
            send_ui_fixture(&f, p, state);
            assert_eq!(inspect(&f, p).settings(id)["text"], text);
            capture("settings", name, false);
        }
    }
}

pub(super) fn capture_narrow_remote_mcp(f: &Fixture, ui: usize, narrow: &Value, width: f64) {
    let Some(dir) = std::env::var_os("CITO_TEST_SNAPSHOT_DIR") else {
        return;
    };
    let number = |view: &Value, key: &str| view[key].as_f64().unwrap();
    let guide = narrow.settings("first_signal_guide");
    let mcp = narrow.settings("remote_mcp_connectors");
    let bottom = number(&mcp, "y") - 6.0;
    let region = number(&guide, "y") + number(&guide, "height") + 6.0 - bottom;
    let chrome = 360.0 - number(&narrow.settings("settings_apps_tab"), "content_height");
    let height = (region + chrome).ceil() as u32;
    let resize = |width, height| {
        f.send(
            ui,
            json!({"op":"test_resize_panel","surface":"settings","width":width,"height":height}),
        )
    };
    let scroll_to = |offset| f.send(ui, json!({"op":"test_settings_scroll","offset":offset}));

    // AppKit legacy scroller widths vary. Target the instruction rail, not the
    // window width, and reveal both cards without clipping either end.
    let panel_width = 480 + (397.0 - width) as u32;
    resize(panel_width, height);
    scroll_to(bottom);
    let scrolled = inspect(f, ui);
    let scroll = scrolled.settings("settings_apps_tab");
    let rows = scroll["fully_visible_rows"].as_array().unwrap();
    assert!(
        rows.contains(&json!("remote_mcp_connectors"))
            && rows.contains(&json!("first_signal_guide")),
        "visible rows: {rows:?}"
    );
    assert!(!rows.contains(&json!("global_shortcut_row")));
    assert_eq!(
        number(&scrolled.settings("remote_mcp_instructions"), "width"),
        397.0
    );
    for appearance in ["light", "dark"] {
        capture_png(
            f,
            ui,
            "settings",
            &std::path::Path::new(&dir).join(format!(
                "settings-remote-mcp-first-signal-397-{appearance}.png"
            )),
            Some(appearance),
            Some((panel_width * 2, height * 2)),
        );
    }
    resize(480, 360);
    scroll_to(0.0);
}

#[test]
fn directory_escape_clears_search_before_closing() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    control(&f, p, "open_directory");
    f.send(p, json!({"op":"test_directory_query","query":"absent"}));
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"matched_count":0,"online_count":2}),
    );
    f.send(p, json!({"op":"test_focus_field","id":"directory_search"}));
    let filtered = inspect(&f, p);
    assert_eq!(filtered["directory_matched_count"], 0);
    assert_eq!(filtered["field_editors"][0]["id"], "directory_search");
    assert_eq!(
        filtered.directory("directory_shortcuts")["text"],
        "⎋ Clear Search"
    );
    let escape = json!({"op":"test_directory_key","key":"escape","via":"field"});
    send_ui_fixture(&f, p, escape.clone());
    let cleared = inspect(&f, p);
    assert_eq!(cleared["directory_open"], true);
    assert_eq!(cleared["directory_query"], "");
    assert_eq!(cleared.directory("directory_search")["text"], "");
    assert_eq!(cleared.directory("directory_shortcuts")["text"], "⎋ Close");
    assert_eq!(
        cleared["field_editors"][0]["instance"],
        filtered["field_editors"][0]["instance"]
    );
    assert_eq!(latest(&f, p, "query_directory")["query"], "");
    assert_eq!(f.frames_for(p, "close_directory").count(), 0);

    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[peer("one"),peer("two")],"matched_count":2}),
    );
    let results = inspect(&f, p);
    assert_eq!(results["directory_matched_count"], 2);
    assert_eq!(
        results.directory("directory_shortcuts")["text"],
        "↵ Copy   ⇧↵ Message   ⎋ Close"
    );
    send_ui_fixture(&f, p, escape);
    assert_eq!(inspect(&f, p)["directory_open"], false);
    assert_eq!(f.frames_for(p, "close_directory").count(), 1);
}

#[test]
fn correlation_editor_keys_and_modal_escape() {
    let (f, p) = ui_fixture();
    let mut frame = state_with_settings(settings());
    frame["harnesses"] = json!((0..6).map(|i| json!({"id":format!("agent-{i}"),"display_name":format!("Agent {i}"),"kind":"agent","sf_symbol":"terminal","tint":"blue","tier":"stable","order":i})).collect::<Vec<_>>());
    let mut remote = peer("remote");
    remote["is_self_principal"] = json!(true);
    frame["remote_fleet_fixture"] = json!([remote]);
    send_ui_fixture(&f, p, frame);
    let remote_menu = "more:remote:personal:remote";
    let fleet = inspect(&f, p);
    assert!(fleet.menu("copy:remote:personal:remote").is_null());
    assert_eq!(
        fleet.menu(remote_menu).option("copy")["title"],
        "Copy Address"
    );
    assert_eq!(fleet.menu(remote_menu).option("rename")["enabled"], false);
    pick(&f, p, remote_menu, "rename");
    assert!(inspect(&f, p)
        .menu("rename_field:remote:personal:remote")
        .is_null());
    pick(&f, p, "fleet_device_picker", "this-mac");
    assert!(inspect(&f, p).menu(remote_menu).is_null());
    pick(&f, p, "fleet_device_picker", "remote");
    pick(&f, p, remote_menu, "copy");
    assert_eq!(
        inspect(&f, p)["clipboard"],
        peer("remote")["display_address"]
    );
    control(&f, p, "open_directory");
    pick(&f, p, "directory_type_picker", "dir_harness:agent-5");
    let overflow = inspect(&f, p);
    assert_eq!(overflow["directory_harness"], "agent-5");
    assert!(!overflow.directory("directory_type_picker").is_null());
    pick(&f, p, "directory_type_picker", "dir_harness:all");
    let mut canonical = peer("one");
    canonical["listener_id"] = json!("c_abcd123456789012");
    canonical["public_id"] = json!("bob-abcd123456789012");
    canonical["display_address"] = json!("bob/fixture#abcd");
    send_fixture(&f, p, json!({"op":"directory","peers":[canonical]}));
    for prefix in ["abcd1234", "abcd12345678", "abcd123456789012"] {
        f.send(
            p,
            json!({"op":"test_directory_query","query":format!("bob/fixture#{prefix}")}),
        );
        assert_eq!(inspect(&f, p)["directory_selected_id"], "personal:one");
    }
    f.send(p, json!({"op":"test_directory_query","query":""}));
    let before = inspect(&f, p);
    f.send(p,json!({"op":"directory","request_id":"stale","query":"","scope":"all","harness":"all","peers":[peer("two")],"online_count":0}));
    assert_eq!(
        inspect(&f, p)["directory_selected_id"],
        before["directory_selected_id"]
    );
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[peer("one"),peer("two")]}),
    );
    control(&f, p, "dir_peer:personal:one");
    f.send(p, json!({"op":"test_focus_field","id":"directory_table"}));
    f.send(
        p,
        json!({"op":"test_directory_key","key":"down","via":"field"}),
    );
    assert_eq!(inspect(&f, p)["directory_selected_id"], "personal:one");
    assert!(f.output(p, true).contains(r#"field-key {"handled":false}"#));
    control(&f, p, "msg_dir:personal:one");
    f.send(p, json!({"op":"test_focus_field","id":"composer_input"}));
    let selected = inspect(&f, p);
    assert!(selected["field_editors"]
        .as_array()
        .unwrap()
        .iter()
        .any(|editor| editor["id"] == "composer_input"));
    for via in ["field", "handler"] {
        f.send(p, json!({"op":"test_directory_key","key":"down","via":via}));
        assert_eq!(inspect(&f, p)["directory_selected_id"], "personal:one");
    }
    f.send(
        p,
        json!({"op":"test_directory_key","key":"command-w","via":"field"}),
    );
    assert_eq!(inspect(&f, p)["directory_open"], true);
    f.send(
        p,
        json!({"op":"test_directory_key","key":"return","via":"field"}),
    );
    assert_eq!(
        inspect(&f, p)["clipboard"],
        peer("remote")["display_address"]
    );
    assert_eq!(f.frames_for(p, "send_signal").count(), 0);
    f.send(p, json!({"op":"test_focus_field","id":"directory_search"}));
    f.send(
        p,
        json!({"op":"test_directory_key","key":"return","via":"field"}),
    );
    assert_eq!(inspect(&f, p)["clipboard"], peer("one")["display_address"]);
    f.send(p, json!({"op":"test_focus_field","id":"composer_input"}));
    f.send(p, json!({"op":"test_composer_input","value":" "}));
    control(&f, p, "composer_send");
    assert_eq!(
        inspect(&f, p).directory("composer_error")["text"],
        "Enter a message to send."
    );
    assert_eq!(f.frames_for(p, "send_signal").count(), 0);
    f.send(p, json!({"op":"test_directory_key","key":"escape"}));
    assert_eq!(
        inspect(&f, p).directory("confirmation_accept")["text"],
        "Discard Draft"
    );
    control(&f, p, "confirmation_accept");
    assert_idle_directory_composer(&inspect(&f, p));
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:hubs");
    control(&f, p, "hub_options:personal");
    control(&f, p, "edit_hub:personal");
    assert_eq!(inspect(&f, p).settings("submit_add_hub")["text"], "Save");
    f.send(p, json!({"op":"test_settings_key","key":"escape"}));
    let s = inspect(&f, p);
    assert_eq!(s["settings_open"], true);
    assert!(s.settings("add_hub_form").is_null());

    control(&f, p, "open_add_hub");
    f.send(p, json!({"op":"test_settings_key","key":"escape"}));
    let clean = inspect(&f, p);
    assert!(clean.settings("confirmation_sheet").is_null());
    assert!(clean.settings("add_hub_form").is_null());
    control(&f, p, "open_add_hub");
    f.send(p, json!({"op":"test_settings_input","id":"settings_hub_url","value":"https://id.example.com"}));
    f.send(p, json!({"op":"test_focus_field","id":"settings_hub_url"}));
    let s = inspect(&f, p);
    assert_eq!(s.settings("submit_add_hub")["text"], "Join Hub");
    assert!(s["field_editors"]
        .as_array()
        .unwrap()
        .iter()
        .any(|editor| editor["id"] == "settings_hub_url"));
    control(&f, p, "settings_tab:apps");
    control(&f, p, "open_uninstall_confirm");
    let modal = inspect(&f, p);
    assert_eq!(modal.settings("settings_tab:apps")["enabled"], true);
    assert_eq!(modal.settings("confirmation_cancel")["native_button"], true);
    assert!(!modal["field_editors"]
        .as_array()
        .unwrap()
        .iter()
        .any(|editor| editor["id"] == "settings_hub_url"));
    f.send(
        p,
        json!({"op":"test_clipboard","text":"https://changed.example.com"}),
    );
    f.send(p, json!({"op":"test_tab","surface":"settings"}));
    f.send(
        p,
        json!({"op":"test_settings_key","key":"command-v","via":"panel"}),
    );
    control(&f, p, "settings_tab:hubs");
    let s = inspect(&f, p);
    assert_eq!(s["settings_tab"], "apps");
    assert_eq!(modal.settings("confirmation_sheet")["on_screen"], false);
    assert_eq!(modal.settings("settings_footer")["hidden"], false);
    f.send(p, json!({"op":"test_settings_key","key":"escape"}));
    let s = inspect(&f, p);
    assert_eq!(s["settings_open"], true);
    assert!(s.settings("confirmation_sheet").is_null());
    assert_eq!(f.frames_for(p, "setup_disconnect_all").count(), 0);
    control(&f, p, "settings_tab:hubs");
    let s = inspect(&f, p);
    assert_eq!(s.settings("settings_hub_url")["enabled"], true);
    assert_eq!(
        s.settings("settings_hub_url")["text"],
        "https://id.example.com"
    );
    f.send(p, json!({"op":"test_focus_field","id":"settings_hub_url"}));
    f.send(p, json!({"op":"test_settings_key","key":"escape"}));
    let dirty = inspect(&f, p);
    assert_eq!(
        dirty.settings("confirmation_accept")["text"],
        "Discard Draft"
    );
    assert_eq!(
        dirty.settings("settings_hub_url")["text"],
        "https://id.example.com"
    );
    control(&f, p, "confirmation_accept");
    let cancelled = inspect(&f, p);
    assert_eq!(cancelled["settings_open"], true);
    assert!(cancelled.settings("confirmation_sheet").is_null());
    assert!(cancelled.settings("add_hub_form").is_null());
}

#[test]
fn appkit_fragmented_utf8_invalid_frames_activity_and_eof() {
    let (f, p) = ui_fixture();
    let bytes = format!("{}\n", state()).into_bytes();
    let split = bytes.iter().position(|b| *b == 0xc3).unwrap() + 1;
    f.send_raw(p, &bytes[..split]);
    f.send_raw(p, &bytes[split..]);
    wait(|| f.output(p, true).contains("state hubs=2 listeners=1"));
    f.send_raw(p, b"bad json\n");
    // A valid projection larger than the former frame cap still reaches the UI.
    // Padding is an ignored extension field, so this tests transport, not text layout.
    let mut large = state();
    large["extension_data"] = json!("x".repeat(1_048_577));
    large["unread_count"] = json!(7);
    send_ui_fixture(&f, p, large);
    assert_eq!(inspect(&f, p)["unread_count"], 7);
    assert!(!f.exited(p));
    assert!(f.output(p, true).contains("invalid frame"));
    control(&f, p, "open_activity");
    wait(|| {
        f.frames(p)
            .iter()
            .any(|v| v["op"] == "open_directory" && v["mode"] == "activity")
    });
    assert_eq!(inspect(&f, p)["directory_mode"], "activity");
    f.eof(p);
    wait(|| f.exited(p));
    assert_eq!(f.frames_for(p, "quit").count(), 0);
}

#[test]
fn native_quit_sends_one_request_and_exits_if_the_daemon_does_not_close_the_pipe() {
    let (f, p) = ui_fixture();
    f.send(p, json!({"op":"test_terminate"}));
    f.send(p, json!({"op":"test_terminate"}));
    // Leave stdin open to exercise the fallback, not the EOF path.
    wait(|| f.exited(p));
    f.stop(p);
    assert_eq!(
        f.frames_for(p, "quit").collect::<Vec<_>>(),
        vec![json!({"op":"quit"})]
    );
}

#[test]
fn native_quit_shuts_down_the_supervising_daemon_without_respawn() {
    use std::io::Write;
    use std::os::unix::{ffi::OsStrExt, fs::OpenOptionsExt};

    let f = Fixture::new(json!({}));
    let commands = f.home.join("ui-commands");
    let path = std::ffi::CString::new(commands.as_os_str().as_bytes()).unwrap();
    // Inject a menu gesture into the real headless child. Its stdout remains
    // attached directly to the daemon, and exec preserves the supervised PID.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let launcher = f.dir.join("native-ui.sh");
    script(
        &launcher,
        "#!/bin/sh\necho $$ >> \"$HOME/ui-pids\"\nexec 3<&0\nexec \"$TEST_UI\" < \"$HOME/ui-commands\"\n",
    );
    let daemon = f.daemon(&[
        ("CITO_DISABLE_UI", "0"),
        ("CITO_UI_BINARY", launcher.to_str().unwrap()),
        ("TEST_UI", test_ui_binary()),
    ]);
    let mut injection = None;
    wait(|| {
        injection = fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&commands)
            .ok();
        injection.is_some()
    });
    let mut injection = injection.unwrap();
    writeln!(injection, "{}", json!({"op":"test_terminate"})).unwrap();
    // Keep the test input open; exit must come from the daemon or the fallback.
    wait(|| f.exited(daemon));
    let launches = fs::read_to_string(f.home.join("ui-pids")).unwrap();
    let pids: Vec<i32> = launches.lines().map(|line| line.parse().unwrap()).collect();
    assert_eq!(pids.len(), 1, "ordinary Quit must not respawn the UI");
    assert_ne!(
        unsafe { libc::kill(pids[0], 0) },
        0,
        "daemon left its UI running"
    );
}

#[test]
fn daemon_ui_action_stream_accepts_full_messages_and_recovers_after_oversized_lines() {
    let f = Fixture::new(json!({}));
    let meta = f.provider("delivered_unconfirmed");
    let ui = f.dir.join("action-ui.py");
    script(
        &ui,
        r#"#!/usr/bin/env python3
import json, os, sys
sent = False
with open(os.environ['HOME'] + '/ui-frames', 'a') as out:
    for line in sys.stdin:
        out.write(line)
        out.flush()
        frame = json.loads(line)
        target = next((row['listener_id'] for row in frame.get('listeners', [])
                       if row.get('harness') == 'fixture'), None)
        if sent or not target:
            continue
        sent = True
        def action(message):
            return json.dumps({'op': 'send_signal', 'to': target, 'message': message},
                              ensure_ascii=False).encode('utf-8')
        output = sys.stdout.buffer
        output.write(action('😀' * 65_536) + b'\n')
        output.write(action('After maximum-size message') + b'\n')
        exact = action('Exact action limit')
        output.write(exact + b' ' * (1_048_576 - len(exact)) + b'\n')
        oversized = action('😀' * 262_144)
        # Force the bounded read to end inside a UTF-8 sequence.
        padding = (2 - oversized.index('😀'.encode('utf-8'))) % 4
        output.write(b' ' * padding + oversized + b'\n')
        output.write(action('After oversized action') + b'\n')
        output.flush()
"#,
    );
    let daemon = f.daemon(&[
        ("CITO_DISABLE_UI", "0"),
        ("CITO_UI_BINARY", ui.to_str().unwrap()),
    ]);
    f.tool(
        "cito_listen",
        json!({"about":"UI action receiver","scope":"workspace"}),
        meta,
    );
    let frames = || -> Vec<Value> {
        fs::read_to_string(f.home.join("ui-frames"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    };
    wait(|| {
        frames()
            .iter()
            .filter(|frame| frame["op"] == "composer_result")
            .count()
            == 4
    });
    let frames = frames();
    let listeners =
        f.rows("SELECT listener_id FROM local_listeners WHERE hub='local' AND harness='fixture'");
    assert_eq!(listeners.len(), 1);
    let authority = f.snapshot()["hubs"][0]["action_authority"].clone();
    assert_eq!(authority["hub"], "local");
    assert_eq!(authority["endpoint"], "local://");
    assert_eq!(authority["principal_id"], "none#alice");
    assert_eq!(
        frames
            .iter()
            .filter(|frame| frame["op"] == "composer_result")
            .cloned()
            .collect::<Vec<_>>(),
        f.db("hub.sqlite")
            .query("SELECT signal_id FROM hub_signals ORDER BY seq", &[])
            .unwrap()
            .iter()
            .map(
                |row| json!({"op":"composer_result","ok":true,"request_id":null,
                "hub":"local","signal_id":format!("local:{}", row["signal_id"].as_str().unwrap()),
                "maintenance_warning":null,"operation":"send_signal",
                "receipt_authority":authority,
                "target":{"hub":"local","to":listeners[0]["listener_id"]}})
            )
            .collect::<Vec<_>>()
    );
    assert_eq!(
        frames
            .iter()
            .filter(|frame| frame["op"] == "error")
            .cloned()
            .collect::<Vec<_>>(),
        vec![json!({"op":"error","ok":false,"committed":false,
            "error_code":"RESOURCE_LIMIT","error":"Message is too large to send"})]
    );
    assert_eq!(
        f.db("hub.sqlite")
            .query(
                "SELECT json_extract(CAST(data AS TEXT),'$.message') AS message FROM hub_signals ORDER BY seq",
                &[],
            )
            .unwrap(),
        vec![
            json!({"message":"😀".repeat(65_536)}),
            json!({"message":"After maximum-size message"}),
            json!({"message":"Exact action limit"}),
            json!({"message":"After oversized action"}),
        ]
    );
    assert!(!f.exited(daemon));
}
#[test]
fn daemon_owns_headless_ui_child_and_reaps_it_on_shutdown() {
    let f = Fixture::new(json!({"hubs":{"local":{"url":"local://","autoListen":false}}}));
    let daemon = f.recording_daemon();
    wait(|| f.home.join("ui-pid").exists());
    f.action(json!({"op":"open_settings"}));
    wait(|| {
        fs::read_to_string(f.home.join("ui-frames"))
            .unwrap_or_default()
            .contains("settings")
    });
    let pid = fs::read_to_string(f.home.join("ui-pid"))
        .unwrap()
        .parse::<i32>()
        .unwrap();
    f.action(json!({"op":"open_menu"}));
    f.action(json!({"op":"open_directory"}));
    // A crash closes the connection and replacement starts with every surface
    // closed. An external mutation then emits status, never a full inventory.
    unsafe {
        libc::kill(pid, libc::SIGKILL);
    }
    let mut replacement = pid;
    wait(|| {
        replacement = fs::read_to_string(f.home.join("ui-pid"))
            .ok()
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(pid);
        replacement != pid
    });
    wait(|| {
        !fs::read_to_string(f.home.join("ui-frames"))
            .unwrap_or_default()
            .is_empty()
    });
    f.db("state.sqlite").execute("INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,hub_url,principal_id) SELECT hub,'crash-state',listener_id,1,1,'bob','host','Sender','Work','now',?,'RECEIVED',hub_url,principal_id FROM local_listeners WHERE hub='local' AND harness='human' AND status='ACTIVE'", &[json!(cito_native::plugins::now_ms()+60_000)]).unwrap();
    let mut frame = Value::Null;
    wait(|| {
        frame = fs::read_to_string(f.home.join("ui-frames"))
            .unwrap_or_default()
            .lines()
            .filter_map(|s| serde_json::from_str::<Value>(s).ok())
            .rfind(|v| v["op"] == "state" && v["unread_count"] == 1)
            .unwrap_or(Value::Null);
        !frame.is_null()
    });
    assert!(frame.get("settings").is_none(), "{frame}");
    assert!(frame.get("activity").is_none(), "{frame}");
    f.stop(daemon);
    wait(|| unsafe { libc::kill(replacement, 0) } != 0);
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum HubMatrixState {
    Connected,
    OidcMissing,
    OidcRoleForbidden,
    StaticInvalid,
    AnonymousRejected,
    Offline,
    Disabled,
}

#[track_caller]
fn assert_row(cycle: &mut ClosedLoop<'_>, state: HubMatrixState) {
    let enabled = state != HubMatrixState::Disabled;
    let (label, detail, action) = match state {
        HubMatrixState::Connected => ("Connected", "@alice", ""),
        HubMatrixState::OidcMissing => ("Sign-in required", "Sign-in required", "Sign In…"),
        HubMatrixState::OidcRoleForbidden => (
            "Account lacks required role",
            "Account lacks required role",
            "Switch Account",
        ),
        HubMatrixState::StaticInvalid => (
            "Access token required",
            "Check or replace the shared access token in Edit.",
            "Edit Hub…",
        ),
        HubMatrixState::AnonymousRejected => (
            "Authentication required",
            "This Hub requires authentication — check Access in Edit.",
            "Edit Hub…",
        ),
        HubMatrixState::Offline => ("Offline", "Hub unavailable.", "Hub Settings…"),
        HubMatrixState::Disabled => ("Disabled", "Disabled", "Hub Settings…"),
    };
    let oidc = matches!(
        state,
        HubMatrixState::OidcMissing | HubMatrixState::OidcRoleForbidden
    );
    if enabled {
        let initial = cycle.until(|s| !s.menu("menu_hub_picker").option("work").is_null());
        if initial.menu("menu_hub_picker")["selected_id"] != "work" {
            cycle.pick("menu_hub_picker", "work");
        }
        let menu = cycle.until(|s| match state {
            HubMatrixState::Connected => {
                s.menu("menu_hub_picker").option("work")["tooltip"] == "work · Connected"
                    && s.menu("drawer:work").is_null()
            }
            HubMatrixState::OidcMissing | HubMatrixState::OidcRoleForbidden => {
                s.menu("login:work")["text"] == action
            }
            HubMatrixState::StaticInvalid
            | HubMatrixState::AnonymousRejected
            | HubMatrixState::Offline => {
                s.menu("open_hub_settings:work")["text"] == action
                    && s.menu("menu_hub_picker").option("work")["tooltip"]
                        == format!("work · {label}")
            }
            HubMatrixState::Disabled => unreachable!(),
        });
        assert_eq!(menu["semantic_violations"], json!([]));
        if state != HubMatrixState::Connected {
            assert_eq!(
                menu.menu("menu_hub_picker").option("work")["tooltip"],
                format!("work · {label}")
            );
        }
        if state != HubMatrixState::Connected {
            assert!(nodes(&menu.menu("drawer:work")["children"])
                .iter()
                .any(|n| n["text"] == format!("work · {detail}")));
        }
        if state == HubMatrixState::Offline {
            assert_eq!(menu.menu("reconnect:work")["text"], "Connect");
        }
        assert_eq!(!menu.menu("login:work").is_null(), oidc);
    } else {
        let menu = cycle.until(|s| s.menu("menu_hub_picker").option("work").is_null());
        assert_eq!(menu["semantic_violations"], json!([]));
    }

    cycle.open_panel("directory", Some("directory"));
    if enabled {
        cycle.send_command(json!({"op":"test_pick","id":"directory_hub_picker","choice":"work"}));
        let dir = cycle.until(|s| {
            s["directory_mode"] == "directory"
                && s["directory_hub"] == "work"
                && match state {
                    HubMatrixState::Connected => {
                        s["directory_selected_id"]
                            .as_str()
                            .is_some_and(|id| id.starts_with("work:"))
                            && nodes(&s["directory_items"]).iter().any(|n| {
                                n["text"]
                                    .as_str()
                                    .is_some_and(|t| t.contains("Matrix connected listener"))
                            })
                    }
                    HubMatrixState::OidcMissing | HubMatrixState::OidcRoleForbidden => {
                        s.directory("dir_empty_sign_in")["text"] == action
                    }
                    HubMatrixState::StaticInvalid
                    | HubMatrixState::AnonymousRejected
                    | HubMatrixState::Offline => {
                        s.directory("dir_empty_hub_settings")["text"] == action
                            && nodes(&s["directory_items"]).iter().any(|n| {
                                n["text"]
                                    == if state == HubMatrixState::Offline {
                                        "Hub unavailable"
                                    } else {
                                        label
                                    }
                            })
                    }
                    HubMatrixState::Disabled => unreachable!(),
                }
        });
        assert_eq!(dir["semantic_violations"], json!([]));
        assert_eq!(!dir.directory("dir_empty_sign_in").is_null(), oidc);
        assert_eq!(
            !dir.directory("dir_empty_hub_settings").is_null(),
            !oidc && state != HubMatrixState::Connected
        );
    } else {
        let dir = cycle.until(|s| s["directory_mode"] == "directory");
        assert_eq!(dir["semantic_violations"], json!([]));
        assert!(dir
            .directory("directory_hub_picker")
            .option("work")
            .is_null());
    }

    cycle.open_panel("directory", Some("activity"));
    if enabled {
        cycle.send_command(json!({"op":"test_pick","id":"directory_hub_picker","choice":"work"}));
        let act = cycle.until(|s| {
            s["directory_mode"] == "activity"
                && s["directory_hub"] == "work"
                && s["directory_open"] == true
                && if state == HubMatrixState::Connected {
                    s["directory_selected_activity"]["hub"] == "work"
                } else {
                    s.directory("act_empty_show_all_hubs")["text"] == "Show All Hubs"
                }
        });
        assert_eq!(act["semantic_violations"], json!([]));
        assert_eq!(act.directory("directory_warning")["hidden"], true);
        if state == HubMatrixState::Connected {
            assert!(nodes(&act["directory_items"]).iter().any(|n| {
                n["id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("reader_copy:"))
            }));
        } else {
            assert!(act["directory_selected_activity"].is_null());
        }
    } else {
        let act = cycle.until(|s| s["directory_mode"] == "activity");
        assert_eq!(act["semantic_violations"], json!([]));
        assert!(act
            .directory("directory_hub_picker")
            .option("work")
            .is_null());
    }

    let edit_recovery = action == "Edit Hub…";
    let guidance = if edit_recovery {
        format!("{label} — {detail}")
    } else {
        detail.to_owned()
    };
    cycle.control("open_settings");
    cycle.control("settings_tab:hubs");
    let hubs_tab = cycle.until(|s| {
        s.settings("settings_hub_status:work")["text"]
            .as_str()
            .is_some_and(|t| t.contains(&guidance))
    });
    assert!(hubs_tab.settings("settings_hub_status:work")["tooltip"]
        .as_str()
        .is_some_and(|t| t.contains(&guidance)));
    assert_eq!(hubs_tab["semantic_violations"], json!([]));
    let row_dot = hubs_tab.settings("settings_hub_status_dot:work");
    if oidc {
        assert_eq!(hubs_tab.settings("login_hub:work")["text"], action);
    } else {
        assert!(hubs_tab.settings("login_hub:work").is_null());
    }
    if !enabled {
        assert!(hubs_tab.settings("set_default_hub:work").is_null());
    } else {
        assert_eq!(row_dot["matches_live_status"], true);
    }
    if edit_recovery {
        assert_eq!(hubs_tab.settings("recover_hub:work")["text"], action);
    }

    cycle.control("settings_tab:channels");
    if enabled {
        cycle.pick("channel_hub_picker", "work");
        let ch = cycle.until(|s| {
            s["settings_channel_hub"] == "work"
                && s.settings("toggle_inbox")["enabled"] == (state == HubMatrixState::Connected)
        });
        assert_eq!(ch["semantic_violations"], json!([]));
        if state != HubMatrixState::Connected {
            let summary = ch.settings("inbox_control_summary");
            let recovery = if oidc {
                "sign_in_inbox"
            } else if state == HubMatrixState::Offline {
                "open_inbox_hub_settings"
            } else {
                "edit_inbox_hub"
            };
            assert_eq!(ch.settings(recovery)["text"], action);
            assert_eq!(
                summary["text"],
                if state == HubMatrixState::Offline {
                    "Hub unavailable"
                } else {
                    label
                }
            );
            if edit_recovery {
                assert_eq!(summary["tooltip"], guidance);
                assert_eq!(summary["accessibility_label"], guidance);
            }
            assert_eq!(summary["maximum_lines"], 1);
            assert_eq!(summary["wraps"], false);
            assert_eq!(ch.settings("inbox_control_bar")["height"], 50);
            assert!(!is_green(&summary, "foreground"));
            for theme in ["light", "dark"] {
                let probe = cycle.inspect_unchecked(Some(theme));
                assert_eq!(probe["semantic_violations"], json!([]));
                assert!(
                    probe.settings("inbox_control_summary")["contrast"]
                        .as_f64()
                        .unwrap()
                        >= 4.5
                );
            }
        }
        assert_eq!(!ch.settings("sign_in_inbox").is_null(), oidc);
    } else {
        let ch = cycle.inspect();
        assert_eq!(ch["semantic_violations"], json!([]));
        assert!(ch.settings("channel_hub_picker").option("work").is_null());
    }
}

#[test]
fn closed_loop_matrix_connected_covers_menu_directory_activity_and_settings() {
    let remote = Fixture::new(json!({}));
    let (_hub, hub_port) = remote.hub();
    let f = Fixture::new(json!({
        "default_hub": "work",
        "hubs": {"local": {"url": "local://"}, "work": {"url": format!("http://127.0.0.1:{hub_port}"), "authMode": "none"}}
    }));
    let meta = f.provider("delivered_unconfirmed");
    let mut cycle = ClosedLoop::new(&f);
    assert_eq!(cycle.pids().len(), 1);
    f.tool(
        "cito_listen",
        json!({"hub":"work","about":"Matrix connected listener"}),
        meta.clone(),
    );
    let message = "Review invalid_grant and bearer token required in the logs";
    f.tool(
        "cito_send",
        json!({"hub":"work","to":"@self","message":message}),
        meta,
    );
    wait(|| !f.rows("SELECT signal_id FROM local_signals").is_empty());

    assert_row(&mut cycle, HubMatrixState::Connected);
    cycle.control("toggle_inbox");
    cycle.until(|s| s.settings("toggle_inbox")["text"] == "Resume Inbox");
    cycle.open_panel("directory", Some("activity"));
    cycle.send_command(json!({"op":"test_pick","id":"directory_hub_picker","choice":"work"}));
    let act = cycle.until(|s| s["directory_selected_activity"]["hub"] == "work");
    let copy_id = nodes(&act["directory_items"])
        .into_iter()
        .find_map(|n| {
            n["id"]
                .as_str()
                .filter(|id| id.starts_with("reader_copy:"))
                .map(str::to_owned)
        })
        .unwrap();
    cycle.send_command(json!({"op":"test_clipboard","text":"stale clipboard"}));
    cycle.control(&copy_id);
    cycle.until(|s| s["clipboard"] == message);
}

#[test]
fn closed_loop_matrix_oidc_missing_and_role_forbidden_cover_four_surfaces() {
    let f = Fixture::new(json!({}));
    let (provider, issuer) = spawn_oidc_role_denied_provider(&f, false);
    fs::write(
        &f.config,
        json!({"default_hub":"work","hubs":{"local":{"url":"local://"},"work":{"url":issuer,"authMode":"oidc","issuer":issuer,"clientId":"client","redirectPort":0}}}).to_string(),
    ).unwrap();
    let opener = f.dir.join("browser");
    script(
        &opener,
        "#!/usr/bin/env python3\nimport pathlib,sys,urllib.parse as u,urllib.request as r\nrecord=pathlib.Path.home()/'authorization-url'\nif record.exists(): record.with_suffix('.retry').write_text(sys.argv[1])\nelse:\n record.write_text(sys.argv[1]); p=u.parse_qs(u.urlparse(sys.argv[1]).query)\n r.urlopen(p['redirect_uri'][0]+'?'+u.urlencode({'state':p['state'][0],'code':p['nonce'][0]}),timeout=5).read()\n",
    );
    let mut cycle = ClosedLoop::with_env(&f, &[("CITO_BROWSER_BIN", opener.to_str().unwrap())]);

    assert_row(&mut cycle, HubMatrixState::OidcMissing);
    // The control can already have the right label while a Settings refresh
    // still fences interaction. A test_control dispatched then is a no-op.
    cycle.until(|s| {
        let sign_in = s.settings("sign_in_inbox");
        sign_in["text"] == "Sign In…" && sign_in["enabled"] == true && sign_in["hidden"] == false
    });
    cycle.control("sign_in_inbox");
    wait(|| {
        f.home.join("authorization-url").exists() && f.frames(provider).contains(&json!("denied"))
    });
    assert_row(&mut cycle, HubMatrixState::OidcRoleForbidden);
    cycle.control("settings_tab:hubs");
    cycle.until(|s| {
        let switch = s.settings("login_hub:work");
        switch["text"] == "Switch Account" && switch["enabled"] == true && switch["hidden"] == false
    });
    cycle.control("login_hub:work");
    wait(|| f.home.join("authorization-url.retry").exists());
}

#[test]
fn closed_loop_matrix_token_and_anonymous_rejections_cover_four_surfaces_and_recover() {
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
            "expected-token",
        ],
        &[],
    );
    wait(|| std::net::TcpStream::connect(("127.0.0.1", hub_port)).is_ok());
    let url = format!("http://127.0.0.1:{hub_port}");
    for (profile, state, reason, focus) in [
        (
            json!({"url":url,"authMode":"token","token":"old-token"}),
            HubMatrixState::StaticInvalid,
            "token_rejected",
            "settings_hub_token",
        ),
        (
            json!({"url":url,"authMode":"none"}),
            HubMatrixState::AnonymousRejected,
            "anonymous_rejected",
            "settings_hub_url",
        ),
    ] {
        let f = Fixture::new(
            json!({"default_hub":"work","hubs":{"local":{"url":"local://"},"work":profile}}),
        );
        let mut cycle = ClosedLoop::new(&f);
        wait(|| {
            f.snapshot()["hubs"].as_array().is_some_and(|rows| {
                rows.iter().any(|hub| {
                    hub["name"] == "work" && hub["capabilities"]["auth_reason"] == reason
                })
            })
        });
        assert_row(&mut cycle, state);
        cycle.control("edit_inbox_hub");
        let form = cycle.inspect();
        assert_eq!(form["field_editors"][0]["id"], focus);
        assert_eq!(form.settings("settings_hub_url")["text"], url);
        if state == HubMatrixState::AnonymousRejected {
            cycle.control("settings_hub_auth:token");
        }
        cycle.input("settings_hub_token", "expected-token");
        cycle.control("submit_add_hub");
        cycle.until(|s| {
            s.settings("add_hub_form").is_null()
                && s.menu("menu_hub_picker").option("work")["tooltip"] == "work · Connected"
                && s.settings("settings_hub_status_dot:work")["matches_live_status"] == true
        });
        assert_eq!(
            read_json(&f.config)["hubs"]["work"]["token"],
            "expected-token"
        );
    }
}

#[test]
fn closed_loop_matrix_offline_and_disabled_cover_four_surfaces_and_toggle() {
    let f = Fixture::new(json!({
        "default_hub": "work",
        "hubs": {"local": {"url": "local://"}, "work": {"url": format!("http://127.0.0.1:{}", port()), "authMode": "none"}}
    }));
    let mut cycle = ClosedLoop::new(&f);

    assert_row(&mut cycle, HubMatrixState::Offline);
    cycle.control("settings_tab:hubs");
    cycle.control("hub_options:work");
    cycle.control("toggle_hub:work");
    assert_row(&mut cycle, HubMatrixState::Disabled);

    cycle.control("settings_tab:hubs");
    if cycle.inspect().settings("toggle_hub:work").is_null() {
        cycle.control("hub_options:work");
    }
    cycle.control("toggle_hub:work");
    let reenabled =
        cycle.until(|s| s.menu("menu_hub_picker").option("work")["tooltip"] == "work · Offline");
    assert_eq!(
        reenabled.settings("settings_hub_status_dot:work")["matches_live_status"],
        true
    );
    if reenabled.settings("toggle_hub:work").is_null() {
        cycle.control("hub_options:work");
    }
    assert_eq!(
        cycle.inspect().settings("toggle_hub:work")["text"],
        "Disable"
    );
}

#[test]
fn channel_readiness_oracle_checks_mounted_text_and_effective_foregrounds() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["settings_hub"] = json!("personal");
    cfg["hubs"][0]["human_state_status"] = json!("current");
    cfg["channels"][0]["status"] = json!("ready");
    cfg["channels"][0]["configured"] = json!(true);
    settlement::open_settings(&f, p, &cfg, "channels");
    let inbox = "inbox_control_summary";
    let personal = "settings_channel_status:channel";
    let service = "stratum_hub_status:channel";
    for (status, freshness, summary, destination) in [
        ("connected", "current", "Activity", "Connected"),
        ("connected", "stale", "Activity", "Status Unknown"),
        ("connecting", "current", "Connecting…", "Connecting…"),
        (
            "disconnected",
            "current",
            "Hub unavailable",
            "Hub unavailable",
        ),
    ] {
        cfg["hubs"][0]["status"] = json!(status);
        cfg["channel_inventory_status"] = json!(freshness);
        let mut frame = state_with_settings(cfg.clone());
        frame["hubs"] = cfg["hubs"].clone();
        send_ui_fixture(&f, p, frame);
        for appearance in ["light", "dark"] {
            let s = inspect_as(&f, p, Some(appearance));
            assert_eq!(s.settings(inbox)["text"], summary);
            assert_eq!(
                is_green(&s.settings(inbox), "foreground"),
                status == "connected"
            );
            assert_eq!(s.settings(personal)["text"], destination);
            assert_eq!(
                is_green(&s.settings(personal), "foreground"),
                destination == "Connected"
            );
            assert_eq!(s.settings(service)["hidden"], true);
            if destination != "Connected" {
                // Mutate just one mounted property. Correct text cannot mask false healthy ink, or vice versa.
                for (id, text) in [
                    (personal, None),
                    (personal, Some("Connected")),
                    (inbox, None),
                ] {
                    if id == inbox && status == "connected" {
                        continue;
                    }
                    let probe = inspect_frame(
                        &f,
                        p,
                        json!({"op":"test_inspect_status","id":id,"appearance":appearance,
                        "text":text,"green":text.is_none()}),
                    );
                    assert_eq!(
                        probe["semantic_violations"],
                        json!([format!("channel_status: {id}(personal)")])
                    );
                }
                assert_eq!(inspect_mounted(&f, p)["semantic_violations"], json!([]));
            }
        }
    }
    cfg["hubs"][0]["status"] = json!("connected");
    cfg["channels"][0]["error_origin"] = json!("hub");
    let mut frame = state_with_settings(cfg.clone());
    frame["hubs"] = cfg["hubs"].clone();
    send_ui_fixture(&f, p, frame);
    for appearance in ["light", "dark"] {
        let label = inspect_as(&f, p, Some(appearance)).settings(service);
        assert_eq!(label["hidden"], false);
        assert_eq!(label["text"], "Service needs attention");
        assert!(!is_green(&label, "foreground"));
        let probe = inspect_frame(
            &f,
            p,
            json!({"op":"test_inspect_status","id":service,"appearance":appearance,"green":true}),
        );
        assert_eq!(
            probe["semantic_violations"],
            json!([format!("channel_status: {service}(personal)")])
        );
    }
}

#[test]
fn headless_oracle_enforces_semantic_invariants_without_user_data_false_positives() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    frame["hubs"][0]["status"] = json!("auth_required");
    frame["hubs"][0]["error"] = json!("Sign in to reconnect.");
    frame["hubs"][1]["status"] = json!("disconnected");
    frame["harnesses"][0]["display_name"] = json!("Example Editor");
    frame["harnesses"][0]["icon_path"] = json!(root().join("site/apple-touch-icon.png"));
    frame["listeners"][0]["title"] = json!("Fix invalid_grant and bearer token required");
    frame["listeners"][0]["about"] = json!("bearer token required in log");
    frame["activity"] = json!([{
        "hub":"personal","signal_id":"user-auth-text","listener_id":"target",
        "from_user":"alice","from_host_name":"host","from_title":"Worker",
        "target_harness":"fixture","target_title":"invalid_grant",
        "target_scoped_id":"personal:target",
        "message":"👩‍💻 Saw invalid_grant and bearer token required in server logs\n\nIn reply to: personal:target #cafe\n\nHeld: Delivery delayed\nCheck the destination and connection before retrying.",
        "reply_preview":"**personal:target** `#cafe`",
        "held_reason":"delayed",
        "created_at":"2030-01-01T00:00:00Z","unread":false,"for_me":true
    }]);
    let mut cfg = settings();
    cfg["hubs"][0]["status"] = json!("auth_required");
    cfg["hubs"][0]["error"] = json!("Sign in to reconnect.");
    cfg["hubs"][1]["status"] = json!("disconnected");
    cfg["host_hub"]["enabled"] = json!(true);
    cfg["host_hub"]["running"] = json!(true);
    frame["settings"] = cfg;
    send_ui_fixture(&f, p, frame.clone());
    control(&f, p, "open_activity");
    control(&f, p, "act_filter:all");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":frame["activity"]}),
    );
    control(&f, p, "activity_row:personal:user-auth-text");
    let violations = |s: &Value| s["semantic_violations"].as_array().unwrap().clone();
    let clean = inspect(&f, p);
    assert!(violations(&clean).is_empty());
    assert!(clean.menu("plugin_icon:fixture").is_object());
    assert_eq!(
        clean.menu("session_title:personal:repo-abcdefghijkl")["accessibility_label"],
        frame["harnesses"][0]["display_name"]
    );
    let text = clean.directory("reader_text")["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        text.matches("In reply to: personal:target #cafe").count(),
        2
    );
    assert_eq!(text.matches("Held: Delivery delayed").count(), 2);

    // The same route-like bytes already occur in both user ranges. Only the
    // occurrence in chrome should count, and only on the reader surface.
    let request = latest(&f, p, "query_directory");
    let publish = |activity: Value| {
        send_fixture(
            &f,
            p,
            json!({"op":"directory","peers":[],"activity":activity,
            "request_id":request["request_id"],"query":request["query"],"scope":request["scope"],
            "harness":request["harness"],"harness_mode":request["harness_mode"],
            "activity_query":request["query"],"activity_filter":request["filter"],"activity_hub":request["hub"]}),
        );
    };
    let mut leaky = frame["activity"].clone();
    leaky[0]["from_host_name"] = json!("personal:target #cafe");
    publish(leaky);
    assert_eq!(
        violations(&inspect_unchecked(&f, p, None)),
        vec![json!("activity_route_leak: reader_text")]
    );
    publish(frame["activity"].clone());
    assert!(violations(&inspect(&f, p)).is_empty());
    control(&f, p, "open_settings");

    // Local App status remains green even when all Hubs are non-connected.
    control(&f, p, "settings_tab:apps");
    let apps_snapshot = inspect_as(&f, p, Some("dark"));
    assert_eq!(apps_snapshot["semantic_violations"], json!([]));
    assert!(is_green(
        &apps_snapshot.settings("settings_app_status:pi"),
        "foreground"
    ));
    let more = apps_snapshot.menu(SESSION_MORE);
    assert_eq!(more["accessibility_role"], "AXMenuButton");
    for command in ["copy", "rename", "stop"] {
        assert_eq!(more.option(command)["enabled"], true, "{command}");
    }
    assert_eq!(
        more.option("copy")["tooltip"],
        frame["listeners"][0]["display_address"]
    );
    let mut limited = frame.clone();
    limited["listeners"][0]["can_rename"] = json!(false);
    limited["listeners"][0]["can_stop"] = json!(false);
    send_ui_fixture(&f, p, limited);
    let menu = inspect(&f, p).menu(SESSION_MORE);
    assert!(menu.option("rename").is_null());
    assert!(menu.option("stop").is_null());
    assert_eq!(menu.option("copy")["enabled"], true);
    pick(&f, p, SESSION_MORE, "copy");
    assert_eq!(
        inspect(&f, p)["clipboard"],
        frame["listeners"][0]["display_address"]
    );
    send_ui_fixture(&f, p, frame.clone());

    control(&f, p, "settings_tab:hubs");
    for appearance in ["light", "dark"] {
        let s = inspect_as(&f, p, Some(appearance));
        assert_eq!(s["semantic_violations"], json!([]));
        assert!(!is_green(
            &s.settings("settings_hub_status_dot:personal"),
            "background"
        ));
        assert!(!is_green(
            &s.settings("settings_hub_status_dot:work"),
            "background"
        ));
    }

    control(&f, p, "settings_tab:channels");
    for appearance in ["light", "dark"] {
        let s = inspect_as(&f, p, Some(appearance));
        assert_eq!(s["semantic_violations"], json!([]));
        assert!(!is_green(
            &s.settings("inbox_control_summary"),
            "foreground"
        ));
        let channel = s.settings("settings_channel_status:channel");
        assert_eq!(channel["text"], "Sign-in required");
        assert!(!is_green(&channel, "foreground"));
    }

    // Simultaneous independent inline errors on Hubs (Add Hub + Share This Mac) are allowed,
    // as is a distinct non-duplicate top banner.
    control(&f, p, "settings_tab:hubs");
    control(&f, p, "host_hub_options");
    control(&f, p, "open_add_hub");
    f.send(
        p,
        json!({"op":"test_settings_input","id":"settings_hub_url","value":"not-a-url"}),
    );
    control(&f, p, "submit_add_hub");
    f.send(
        p,
        json!({"op":"test_settings_input","id":"host_hub_port","value":"0"}),
    );
    control(&f, p, "apply_host_hub_port");
    let hubs_snapshot = inspect_as(&f, p, Some("dark"));
    assert_eq!(hubs_snapshot["semantic_violations"], json!([]));
    assert!(!hubs_snapshot.settings("add_hub_error").is_null());
    assert!(!hubs_snapshot.settings("host_hub_error").is_null());
    assert!(hubs_snapshot.settings("settings_error_banner").is_null());

    f.send(p, json!({"op":"test_clipboard","text":"not-an-invite"}));
    control(&f, p, "paste_hub_invite");
    let with_banner = inspect_as(&f, p, Some("dark"));
    assert_eq!(with_banner["semantic_violations"], json!([]));
    assert!(!with_banner.settings("settings_error_banner").is_null());

    // Auth copy follows the structured projection, not the authored session
    // and activity data that contain the same phrases.
    assert_eq!(
        with_banner.menu("session_title:personal:repo-abcdefghijkl")["text"],
        frame["listeners"][0]["title"]
    );
    let message = frame["activity"][0]["message"].as_str().unwrap();
    let excerpt = with_banner.directory("act_msg:personal:user-auth-text");
    assert_eq!(excerpt["text"], message.lines().next().unwrap());
    assert_eq!(excerpt["tooltip"], message);
    assert!(with_banner.directory("reader_text")["text"]
        .as_str()
        .unwrap()
        .ends_with(message));
    for (reason, projected_error, presented) in [
        (
            "oidc_sign_in",
            "Sign in to this Hub again in Cito.",
            "Sign-in required",
        ),
        (
            "oidc_role_denied",
            "Account lacks the required Hub role. Choose Switch Account in Cito.",
            "Account lacks required role",
        ),
    ] {
        let mut sample = frame.clone();
        sample["hubs"][0]["capabilities"] = json!({"auth_reason":reason});
        sample["hubs"][0]["error"] = json!(projected_error);
        send_ui_fixture(&f, p, sample);
        let s = inspect_as(&f, p, Some("dark"));
        let presented = format!("personal · {presented}");
        let drawer = s.menu("drawer:personal");
        let detail = nodes(&drawer["children"])
            .into_iter()
            .find(|view| view["text"] == presented)
            .expect("attention drawer presents the structured auth status");
        assert_eq!(detail["tooltip"], "");
    }
}
