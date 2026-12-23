use super::settlement::latest;
use super::*;

#[test]
fn single_line_entrances_and_available_updates_fit_the_menu_in_both_appearances() {
    let (f, p) = ui_fixture();
    f.daemon(&[]);
    let daemon = f.snapshot();
    let base = &daemon["update"];
    assert!(base["current_version"].is_string());
    let mut frame = state();
    frame["global_shortcut"] = daemon["global_shortcut"].clone();
    frame["update"] = base.clone();
    send_ui_fixture(&f, p, frame.clone());
    let baseline = inspect(&f, p);
    assert!(baseline.menu("menu_update_row").is_null());
    for appearance in ["light", "dark"] {
        let s = inspect_as(&f, p, Some(appearance));
        for (id, title, symbol, help) in [
            (
                "open_activity",
                "Inbox",
                "tray",
                "Inbox across All Hubs (⌘2 in the Cito menu)",
            ),
            (
                "open_directory",
                "Quick Search",
                "magnifyingglass",
                "Quick Search (⌘K in Cito · ⌃⌥K anywhere)",
            ),
            (
                "open_settings",
                "Settings",
                "gearshape",
                "Settings (⌘, in Cito)",
            ),
        ] {
            let button = s.menu(id);
            let label = s.menu(&format!("{id}_title"));
            assert_eq!(button["text"], title);
            assert_eq!(button["accessibility_role"], "AXButton");
            assert_eq!(
                button["accessibility_label"],
                if id == "open_activity" {
                    "Inbox, 0 unread"
                } else {
                    title
                }
            );
            assert!(
                button["label_measured_width"].as_f64().unwrap()
                    <= button["label_width"].as_f64().unwrap()
            );
            assert_eq!(button["symbol"], symbol);
            assert_eq!(button["tooltip"], help);
            assert_eq!(button["can_become_key_view"], true);
            assert_eq!(label["maximum_lines"], 1);
            assert!(
                (2.0 * label["y"].as_f64().unwrap() + label["height"].as_f64().unwrap()
                    - button["height"].as_f64().unwrap())
                .abs()
                    <= 1.0,
                "{id}"
            );
        }
        assert_eq!(s.menu("activity_unread_badge")["hidden"], true);
        for id in [
            "directory_online_badge",
            "directory_global_shortcut_badge",
            "settings_shortcut_badge",
        ] {
            assert!(s.menu(id).is_null(), "{id}");
        }
    }
    for (owner, status, release, action) in [
        ("unmanaged", "unmanaged", None, None),
        ("standalone_managed", "unchecked", None, None),
        ("standalone_managed", "current", Some("0.30.0"), None),
        (
            "standalone_managed",
            "available",
            Some("0.30.1"),
            Some("Update & Restart"),
        ),
        (
            "homebrew_managed",
            "homebrew_available",
            Some("0.30.1"),
            Some("Update…"),
        ),
        (
            "standalone_managed",
            "confirmation_required",
            Some("1.0.0"),
            Some("Update…"),
        ),
        ("standalone_managed", "current", Some("0.30.0"), None),
    ] {
        frame["update"] = super::capabilities::update_fixture(base, owner, status, release);
        send_ui_fixture(&f, p, frame.clone());
        for appearance in ["light", "dark"] {
            let s = inspect_as(&f, p, Some(appearance));
            let ids = |snapshot: &Value| {
                snapshot["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|node| node["id"].as_str().unwrap().to_owned())
                    .collect::<Vec<_>>()
            };
            if let Some(action) = action {
                let ids = ids(&s);
                let footer = ids.iter().position(|id| id == "footer").unwrap();
                assert_eq!(ids[footer - 1], "menu_update_row");
                assert_eq!(s.menu("menu_update_row")["height"], 32);
                let label = s.menu("menu_update_label");
                assert_eq!(
                    label["text"],
                    format!("Update Available (v{})", release.unwrap())
                );
                assert!(label["contrast"].as_f64().unwrap() >= 4.5);
                assert_eq!(s.menu("menu_update_action")["text"], action);
                if status == "available" {
                    render_png_as(
                        &f,
                        p,
                        "menu",
                        &format!("v97_update_menu_{appearance}.png"),
                        Some(appearance),
                    );
                }
            } else {
                assert_eq!(ids(&s), ids(&baseline));
                assert!(s.menu("menu_update_row").is_null());
            }
        }
    }
    frame["update"] = super::capabilities::update_fixture(
        base,
        "standalone_managed",
        "available",
        Some("0.30.1"),
    );
    send_ui_fixture(&f, p, frame);
    control(&f, p, "menu_update_action");
    let install = latest(&f, p, "install_update");
    assert_eq!(install["version"], "0.30.1");
    assert_eq!(install["confirm_major"], false);
    assert_eq!(inspect(&f, p)["settings_open"], false);

    // A rejection without an update projection belongs to the menu only until
    // Updates is mounted; closing it restores the still-current fallback.
    let error = "Update could not start.";
    f.send(p, json!({"op":"error","source_op":"install_update","request_id":install["request_id"],"error":error}));
    assert!(nodes(&inspect(&f, p).menu("menu_error_row")["children"])
        .iter()
        .any(|row| row["text"] == error));
    control(&f, p, "open_settings");
    control(&f, p, "open_updates");
    let mounted = inspect(&f, p);
    assert!(mounted.menu("menu_error_row").is_null());
    assert_eq!(mounted.settings("update_error")["text"], error);
    control(&f, p, "close_updates");
    assert!(inspect(&f, p).menu("menu_error_row").is_object());
    control(&f, p, "open_updates");
    assert_eq!(
        inspect(&f, p).settings("retry_update")["text"],
        "Retry Install"
    );
    control(&f, p, "retry_update");
    let installing = inspect(&f, p);
    assert_eq!(
        installing.settings("update_status")["text"],
        "Downloading and installing…"
    );
    assert!(installing.settings("update_error").is_null());
    // A successful retry without a fresh projection must not resurrect the
    // previous install diagnostic when the Updates surface closes.
    let retry = latest(&f, p, "install_update");
    assert_eq!(retry["version"], install["version"]);
    assert_ne!(retry["request_id"], install["request_id"]);
    f.send(p, json!({"op":"state","source_op":"install_update","request_id":retry["request_id"],"ok":true}));
    assert!(inspect(&f, p).settings("update_error").is_null());
    control(&f, p, "close_updates");
    assert!(inspect(&f, p).menu("menu_error_row").is_null());
}

#[test]
fn appearance_overrides_are_scoped_to_one_observation() {
    let (f, p) = ui_fixture();
    f.send(p, json!({"op":"test_appearance","appearance":"light"}));
    settlement::open_settings(&f, p, &settings(), "apps");

    let track = |snapshot: Value| snapshot.settings("settings_panel");
    let baseline = track(inspect(&f, p));
    let png = |name: &str, appearance| {
        let path = f.home.join(name);
        capture_png(&f, p, "settings", &path, appearance, None);
        fs::read(path).unwrap()
    };
    let light = png("light.png", None);
    for op in ["test_inspect", "test_inspect_menu"] {
        let dark = track(inspect_command(&f, p, op, Some("dark")));
        assert_eq!(dark["instance"], baseline["instance"], "{op}");
        assert_eq!(dark["instance"], baseline["instance"], "{op}");
        let after = track(inspect(&f, p));
        assert_eq!(after["instance"], baseline["instance"], "{op}");
        assert_eq!(after["background"], baseline["background"], "{op}");
        assert!(png(&format!("after_{op}.png"), None) == light, "{op}");
    }

    let dark = png("dark_observation.png", Some("dark"));
    assert!(dark != light, "The PNG override must be visible");
    assert!(png("after_png.png", None) == light, "PNG override leaked");
    f.send(p, json!({"op":"test_appearance","appearance":"dark"}));
    assert!(png("dark_baseline.png", None) == dark);
}

#[test]
fn pin_states_follow_hub_mode_and_idle_capability_without_squeezing_the_title() {
    let (f, p) = ui_fixture();
    let id = "personal:repo-abcdefghijkl";
    let title_text = "A deliberately long conversation title";
    for appearance in ["light", "dark"] {
        for hub_auto in [false, true] {
            for mode in ["auto", "manual"] {
                for timed in [false, true] {
                    let mut frame = state();
                    frame["hubs"][0]["auto_listen"] = json!(hub_auto);
                    frame["listeners"][0]["listen_mode"] = json!(mode);
                    frame["listeners"][0]["title"] = json!(title_text);
                    // Deliberately disagree with pid_bound to prove capability is independent.
                    frame["harnesses"][0]["pid_bound"] = json!(timed);
                    frame["harnesses"][0]["idle_timeout_ms"] =
                        if timed { json!(3_600_000) } else { Value::Null };
                    send_ui_fixture(&f, p, frame);
                    let resting = inspect_as(&f, p, Some(appearance));
                    assert_eq!(resting.menu(&format!("session:{id}"))["height"], 46);
                    assert!(resting.menu(&format!("session_card:{id}")).is_null());
                    let marker = resting.menu(&format!("session_pinned:{id}"));
                    assert_eq!(marker.is_null(), !hub_auto || mode != "manual");
                    let overflow = resting.menu(&format!("more:{id}"));
                    assert_eq!(overflow["accessibility_role"], "AXMenuButton");
                    assert!(overflow["accessibility_label"]
                        .as_str()
                        .unwrap()
                        .contains(title_text));
                    assert_eq!(overflow.option("rename")["title"], "Rename…");
                    assert_eq!(overflow.option("stop")["title"], "Stop");
                    assert_eq!(overflow.option("Visibility")["title"], "Visibility");
                    let message = resting.menu(&format!("message:{id}"));
                    assert_eq!(message["text"], "Message");
                    let title = resting.menu(&format!("session_title:{id}"));
                    assert!(title["width"].as_f64().unwrap() >= 150.0, "{title}");
                    assert_eq!(title["tooltip"], title_text);
                    let pin = overflow.option("pin");
                    assert_eq!(pin["title"], if mode == "auto" { "Pin" } else { "Unpin" });
                    let tooltip = pin["tooltip"].as_str().unwrap();
                    assert!(tooltip.contains(
                        "Pinned sessions stay listening when Auto-Listen is turned off."
                    ));
                    assert!(tooltip.contains(if timed {
                        "auto-retire after the idle timeout"
                    } else {
                        "endpoint is available; no idle timeout applies"
                    }));
                    pick(&f, p, &format!("more:{id}"), "pin");
                    assert_eq!(inspect(&f, p).menu(&format!("session:{id}"))["height"], 46);
                    let action = f.frames_for(p, "set_listen_mode").next_back().unwrap();
                    assert_eq!(action["hub"], "personal");
                    assert_eq!(action["listener_id"], "c_abcdefghijkl");
                    assert_eq!(
                        action["listen_mode"],
                        if mode == "auto" { "manual" } else { "auto" }
                    );
                    f.send(
                        p,
                        json!({"op":"state", "source_op":"set_listen_mode", "hub":action["hub"],
                        "request_id":action["request_id"], "ok":true}),
                    );
                    assert_eq!(inspect(&f, p)["pending_controls"], json!([]));
                }
            }
        }
    }
}

#[test]
fn compact_session_shows_passive_indicators_and_tooltips_only_for_hidden_text() {
    let (f, p) = ui_fixture();
    let id = "personal:repo-abcdefghijkl";
    let mut frame = state();
    frame["hubs"][0]["auto_listen"] = json!(true);
    frame["listeners"][0]["listen_mode"] = json!("manual");
    frame["listeners"][0]["scope"] = json!("workspace");
    frame["listeners"][0]["title"] = json!("Fix");
    frame["listeners"][0]["branch"] = json!("main");
    frame["listeners"][0]["display_about"] = json!("Schema work");
    send_ui_fixture(&f, p, frame.clone());
    let s = inspect(&f, p);
    let title = s.menu(&format!("session_title:{id}"));
    let badge = s.menu(&format!("session_badge:{id}"));
    assert_eq!(
        [&badge["x"], &badge["y"], &badge["width"], &badge["height"]],
        [&json!(19), &json!(11), &json!(24), &json!(24)]
    );
    assert_eq!(title["x"], 51);
    let pin = s.menu(&format!("session_pinned:{id}"));
    let workspace = s.menu(&format!("session_workspace:{id}"));
    assert_eq!(
        pin["x"].as_f64().unwrap(),
        55.0 + title["width"].as_f64().unwrap()
    );
    assert_eq!(
        workspace["x"].as_f64().unwrap(),
        pin["x"].as_f64().unwrap() + 14.0
    );
    for marker in [pin, workspace] {
        assert_eq!(
            [&marker["width"], &marker["height"]],
            [&json!(10), &json!(10)]
        );
        assert!(
            marker["accessibility_role"] != "AXButton" && marker["can_become_key_view"] != true,
            "The indicator must not act like a button: {marker}"
        );
    }
    let detail = s.menu(&format!("session_detail:{id}"));
    assert_eq!(detail["text"], "This Mac — /tmp · main — Schema work");
    let clipped =
        detail["label_measured_width"].as_f64().unwrap() > detail["label_width"].as_f64().unwrap();
    assert_eq!(
        detail["tooltip"],
        if clipped {
            detail["text"].as_str().unwrap()
        } else {
            ""
        }
    );
    assert_eq!(title["tooltip"], "");
    assert_eq!(detail["maximum_lines"], 1);
    assert_eq!(detail["truncates_tail"], true);
    let more = s.menu(&format!("more:{id}"));
    assert_eq!(more["kind"], "popup");
    assert_eq!(more["text"], "…");

    let long_title = "A conversational title that cannot fit in this card ".repeat(3);
    frame["listeners"][0]["title"] = json!(long_title.trim());
    let long_about = "Detailed work on the schema ".repeat(5);
    frame["listeners"][0]["display_about"] = json!(long_about.trim());
    send_ui_fixture(&f, p, frame.clone());
    let hidden = inspect_unchecked(&f, p, None);
    assert_eq!(
        hidden.menu(&format!("session_title:{id}"))["tooltip"],
        long_title.trim()
    );
    let detail = hidden.menu(&format!("session_detail:{id}"));
    assert_eq!(
        detail["tooltip"],
        format!("This Mac — /tmp · main — {}", long_about.trim())
    );
    assert_eq!(hidden["clipped_views"], json!([]));

    frame["hubs"][0]["auth_mode"] = json!("token");
    frame["listeners"][0]["can_set_scope"] = json!(false);
    frame["listeners"][0]["scope"] = json!("self");
    frame["listeners"][0]["title"] = json!("Fix");
    frame["listeners"][0]["display_about"] = json!("Schema work");
    frame["listeners"][0]["branch"] = json!("HEAD");
    send_ui_fixture(&f, p, frame);
    let token = inspect(&f, p);
    assert!(token.menu(&format!("session_workspace:{id}")).is_null());
    assert!(token
        .menu(&format!("more:{id}"))
        .option("Visibility")
        .is_null());
    assert_eq!(
        token.menu(&format!("session_detail:{id}"))["text"],
        "This Mac — /tmp — Schema work"
    );
}

#[test]
fn errors_unwrap_protocol_diagnostics_preserve_word_boundaries_and_expand_discovery() {
    let (f, p) = ui_fixture();
    for (raw, expected) in [
        (
            "ACTIVE / UNLISTENED / DISCONNECTED_RETAINED / EXPIRED; INACTIVE / UNEXPIRED",
            "Active / Not listening / Temporarily offline / Offline; INACTIVE / UNEXPIRED",
        ),
        (
            "personal: fixture_plugin: Discovery rejected: 10071: Cannot scan; BADGE_ERROR: Retry (os error 13)",
            "Cannot scan; Retry",
        ),
        (
            "Badge rejected: 10037: Missing endpoint",
            "Missing endpoint",
        ),
        (
            "Refresh failed: 10059: Not available; PLUGIN_EXEC_FAILED: Retry",
            "Refresh failed: Not available; Retry",
        ),
        (
            r#"Discovery rejected: {"error_code":"PLUGIN_EXEC_FAILED","message":"10071: Cannot scan"}"#,
            "Cannot scan",
        ),
        (
            r#"{"error":{"code":"FAILED","message":"Badge rejected: Cannot scan"}}"#,
            "Cannot scan",
        ),
        (
            r#"{"error_code":"FAILED"}"#,
            "The request failed. Try again.",
        ),
        (r#"{"error_code": broken"#, "The request failed. Try again."),
        (
            "fixture: SQLITE_CANTOPEN: cannot open",
            "App database is unavailable. Check the app and its data location.",
        ),
        (
            "Discovery rejected: unable to open database file (SQLite 14)",
            "App database is unavailable. Check the app and its data location.",
        ),
        (
            "fixture: sqlite3 failed",
            "App database is unavailable. Check the app and its data location.",
        ),
        (
            "fixture: database is locked",
            "App database is unavailable. Check the app and its data location.",
        ),
    ] {
        let mut frame = state();
        frame["hubs"][0]["error"] = json!(raw);
        send_ui_fixture(&f, p, frame);
        let s = inspect(&f, p);
        assert_eq!(
            s.menu("hub_error:personal")["text"],
            format!("personal · {expected}"),
            "{raw}"
        );
    }
    let vectors: Vec<[String; 2]> =
        serde_json::from_str(include_str!("../diagnostics.json")).unwrap();
    for [raw, expected] in vectors {
        let mut frame = state();
        frame["hubs"][0]["error"] = json!(raw);
        send_ui_fixture(&f, p, frame);
        let s = inspect(&f, p);
        if expected.trim().is_empty() {
            assert!(s.menu("drawer:personal").is_null(), "{raw}");
        } else {
            assert_eq!(
                s.menu("hub_error:personal")["text"],
                format!("personal · {}", expected.trim()),
                "{raw}"
            );
        }
    }
    let clean = "Cannot scan the session directory. Check the app data location and permissions, then refresh discovery to try again. ".repeat(4);
    for appearance in ["light", "dark"] {
        let mut frame = state();
        frame["discovery"] = json!([{"harness":"fixture","status":"error","error":format!("fixture: Discovery rejected: 10071: {clean}")}]);
        send_ui_fixture(&f, p, frame);
        let s = inspect_as(&f, p, Some(appearance));
        let row = s.menu("discovery:fixture");
        let label = nodes(&row["children"])
            .into_iter()
            .find(|n| {
                n["text"]
                    .as_str()
                    .is_some_and(|text| text.starts_with("Fixture · Cannot scan"))
            })
            .unwrap();
        assert_eq!(label["width"], 282);
        assert_eq!(
            label["tooltip"], "",
            "Fully wrapped diagnostics do not need an echo"
        );
        assert!(label["height"].as_f64().unwrap() > 26.0);
        assert!(row["height"].as_f64().unwrap() >= label["height"].as_f64().unwrap() + 8.0);
    }
}

#[test]
fn hub_drawer_renders_the_presented_error_as_visible_text() {
    let (f, ui) = ui_fixture();
    let mut frame = state();
    frame["hubs"][0]["error"] = json!("personal: FAILED: Port already in use (os error 48)");
    send_ui_fixture(&f, ui, frame);
    let snapshot = inspect(&f, ui);
    let drawer = snapshot.menu("drawer:personal");
    assert_eq!(drawer["hidden"], false);
    assert!(nodes(&drawer["children"])
        .iter()
        .any(|n| n["text"] == "personal · Port already in use" && n["hidden"] != true));
    let mut frame = state();
    frame["hubs"][0]["error"] = json!("INVALID_INPUT: Hub URL must use HTTP or HTTPS");
    send_ui_fixture(&f, ui, frame);
    let snapshot = inspect(&f, ui);
    assert_eq!(
        snapshot.menu("hub_error:personal")["text"],
        "personal · Enter a Hub URL using HTTP or HTTPS, without credentials, query, or fragment."
    );
}
#[test]
fn unrelated_operation_with_matching_copy_is_not_owned_by_the_recovery_drawer() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    frame["hubs"][1]["status"] = json!("disconnected");
    send_ui_fixture(&f, p, frame.clone());
    pick(&f, p, "menu_hub_picker", "work");
    let guidance = "Check the Hub access settings in Settings → Hubs & Network.";
    for (status, error, expected) in [
        ("disconnected", None, "Hub unavailable."),
        ("connected", Some("bearer token required"), guidance),
    ] {
        frame["hubs"][1]["status"] = json!(status);
        frame["hubs"][1]["error"] = json!(error);
        send_ui_fixture(&f, p, frame.clone());
        send_ui_fixture(
            &f,
            p,
            json!({"op":"error","source_op":"set_auto_listen","error":error.unwrap_or(expected)}),
        );
        let s = inspect(&f, p);
        let drawer = s.menu("drawer:work");
        assert_eq!(drawer["hidden"], false);
        assert!(nodes(&drawer["children"])
            .iter()
            .any(|n| n["text"] == format!("work · {expected}")));
        assert!(nodes(&s.menu("menu_error_row")["children"])
            .iter()
            .any(|node| node["text"] == expected));
        assert!(s.menu("menu_recovery_error:work").is_null());
    }
    control(&f, p, "dismiss_hub_attention:work");
    send_ui_fixture(
        &f,
        p,
        json!({"op":"error","source_op":"set_auto_listen","error":"bearer token required"}),
    );
    let closed = inspect(&f, p);
    assert!(closed.menu("drawer:work").is_null());
    assert!(nodes(&closed.menu("menu_error_row")["children"])
        .iter()
        .any(|n| n["text"] == guidance));
    control(&f, p, "menu_hub_options");
    assert!(inspect(&f, p).menu("menu_error_row").is_object());
}

#[test]
fn work_sign_in_banner_is_not_owned_by_the_personal_drawer() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    frame["hubs"][1]["status"] = json!("auth_required");
    frame["hubs"][1]["auth_mode"] = json!("oidc");
    frame["hubs"][1]["can_login"] = json!(true);
    send_ui_fixture(&f, p, frame.clone());
    pick(&f, p, "menu_hub_picker", "work");
    control(&f, p, "login:work");
    let receipt = settlement::rejected_work_sign_in(&f, p);
    let error = receipt["error"].as_str().unwrap();

    frame["hubs"][0]["error"] = json!(error);
    send_ui_fixture(&f, p, frame.clone());
    send_ui_fixture(&f, p, receipt.clone());
    inspect(&f, p);
    control(&f, p, "other_hub_attention:personal");
    let drawer_has_error = |view: &Value, hub: &str| {
        view.menu(&format!("drawer:{hub}"))["hidden"] == false
            && view.menu(&format!("hub_error:{hub}"))["text"] == format!("{hub} · {error}")
    };
    let banner_has_error = |view: &Value| {
        nodes(&view.menu("menu_error_row")["children"])
            .iter()
            .any(|node| node["text"] == error && node["hidden"] != true)
    };
    let foreign = inspect(&f, p);
    assert!(drawer_has_error(&foreign, "personal"));
    assert!(!drawer_has_error(&foreign, "work"));
    assert_eq!(foreign["pending_controls"], json!([]));
    assert!(foreign.menu("menu_error_row").is_null());
    assert!(nodes(&foreign.menu("menu_recovery_error:work")["children"])
        .iter()
        .any(|node| node["text"] == format!("Sign-in failed: {error}")));
    assert!(foreign.menu("menu_recovery_error:personal").is_null());

    frame["hubs"][1]["error"] = json!(error);
    send_ui_fixture(&f, p, frame.clone());
    let blocked = inspect(&f, p);
    assert!(nodes(&blocked.menu("drawer:work")["children"])
        .iter()
        .any(|node| node["text"] == "work · Sign-in required"));
    assert!(blocked.menu("menu_recovery_error:work").is_object());
    // The matching readiness copy is not a sign-in receipt. Once the sign-in
    // control is absent, the operation failure moves back to the banner.
    frame["hubs"][1]["status"] = json!("connected");
    send_ui_fixture(&f, p, frame);
    let own = inspect(&f, p);
    assert!(drawer_has_error(&own, "personal"));
    assert!(drawer_has_error(&own, "work"));
    assert!(banner_has_error(&own));
    assert!(own.menu("menu_recovery_error:work").is_null());

    control(&f, p, "dismiss_hub_attention:work");
    let closed = inspect(&f, p);
    assert!(closed.menu("drawer:work").is_null());
    assert!(drawer_has_error(&closed, "personal"));
    assert!(banner_has_error(&closed));
    control(&f, p, "login:work");
    inspect(&f, p);
    assert_eq!(
        f.frames_for(p, "hub_action").count(),
        1,
        "hidden drawer action must not dispatch"
    );

    let mut recovered = state();
    recovered["hubs"][0]["error"] = json!(error);
    recovered["hubs"][1]["auth_mode"] = json!("oidc");
    send_ui_fixture(&f, p, recovered.clone());
    assert!(inspect(&f, p).menu("drawer:work").is_null());
    recovered["hubs"][1]["status"] = json!("auth_required");
    recovered["hubs"][1]["error"] = json!(error);
    recovered["hubs"][1]["can_login"] = json!(true);
    send_ui_fixture(&f, p, recovered);
    assert!(
        nodes(&inspect(&f, p).menu("drawer:work")["children"])
            .iter()
            .any(|node| node["text"] == "work · Sign-in required"),
        "recovery must re-arm Work's attention drawer"
    );
    control(&f, p, "login:work");
    inspect(&f, p);
    assert_eq!(
        f.frames_for(p, "hub_action").count(),
        2,
        "visible drawer action must dispatch"
    );
}

#[test]
fn real_anonymous_denial_keeps_menu_diagnostic_and_status_button_actionable() {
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
    let f = Fixture::new(
        json!({"default_hub":"work","hubs":{"local":{"url":"local://"},
        "work":{"url":format!("http://127.0.0.1:{hub_port}"),"authMode":"none"}}}),
    );
    let mut cycle = ClosedLoop::new(&f);
    cycle.until(|s| s.menu("menu_hub_picker").option("work").is_object());
    cycle.pick("menu_hub_picker", "work");
    let denied = cycle.until(|s| s.menu("header_subtitle")["text"] == "Authentication required");
    let drawer = denied.menu("drawer:work");
    assert_eq!(drawer["hidden"], false);
    assert!(
        nodes(&drawer["children"]).iter().any(|node| {
            node["text"].as_str().is_some_and(|text| {
                text.contains("This Hub requires authentication — check Access in Edit.")
            })
        }),
        "{drawer}"
    );
    assert!(denied.menu("login:work").is_null());
    assert_eq!(
        denied.menu("menu_hub_picker").option("work")["tooltip"],
        "work · Authentication required"
    );
    assert_eq!(denied.menu("open_hub_settings:work")["text"], "Edit Hub…");
    assert_eq!(denied.menu("open_hub_settings:work")["enabled"], true);
    cycle.control("open_hub_settings:work");
    let edit = cycle.inspect();
    assert_eq!(edit["settings_tab"], "hubs");
    assert_eq!(edit["field_editors"][0]["id"], "settings_hub_url");
    assert_eq!(
        denied["button_tooltip"],
        format!(
            "Cito · Hub connection needs attention · Personal inbox active · {} online across Hubs",
            denied["network_online_count"]
        )
    );
    assert_eq!(
        denied["button_accessibility_label"],
        denied["button_tooltip"]
    );
}

#[test]
fn verified_oidc_session_controls_follow_projected_connectivity_and_authority() {
    let remote = Fixture::new(json!({}));
    let issuer = renewable_oidc_issuer(&remote);
    let hub_port = port();
    let start_hub = |auth: &[&str]| {
        let port = hub_port.to_string();
        let mut args = vec![
            "hub",
            "--bind",
            "127.0.0.1",
            "--port",
            &port,
            "--data-dir",
            remote.state.to_str().unwrap(),
        ];
        args.extend_from_slice(auth);
        let child = remote.spawn(NATIVE, &args, &[]);
        wait(|| std::net::TcpStream::connect(("127.0.0.1", hub_port)).is_ok());
        child
    };
    let hub = start_hub(&[
        "--auth",
        "oidc",
        "--issuer",
        &issuer,
        "--client-id",
        "client",
    ]);
    let f = Fixture::new(
        json!({"default_hub":"work","hubs":{"local":{"url":"local://"},
        "work":{"url":format!("http://127.0.0.1:{hub_port}"),"authMode":"oidc",
                "issuer":issuer,"clientId":"client","redirectPort":0,"autoListen":false}}}),
    );
    let meta = f.provider("delivered_unconfirmed");
    let opener = f.dir.join("browser");
    script(
        &opener,
        "#!/usr/bin/env python3\nimport os, sys, urllib.parse as u, urllib.request as r\na=u.urlparse(sys.argv[1])\np=u.parse_qs(a.query)\nwith open(os.path.join(os.environ['HOME'], 'browser-attempts'), 'a') as log:\n log.write(a.netloc+'\\n')\nr.urlopen(p['redirect_uri'][0]+'?'+u.urlencode({'state':p['state'][0],'code':p['nonce'][0]}),timeout=5).read()\n",
    );
    let mut cycle = ClosedLoop::with_env(&f, &[("CITO_BROWSER_BIN", opener.to_str().unwrap())]);
    cycle.until(|s| s.menu("menu_hub_picker").option("work").is_object());
    cycle.pick("menu_hub_picker", "work");
    let wait_for_sign_in =
        |cycle: &mut ClosedLoop<'_>, issuer: &str, retired: Option<(&str, &str)>| {
            wait(|| {
                f.snapshot()["hubs"].as_array().unwrap().iter().any(|h| {
                    h["name"] == "work"
                        && h["issuer"] == issuer
                        && h["status"] == "auth_required"
                        && h["capabilities"]["auth_reason"] == "oidc_sign_in"
                        && h["action_authority"]["instance"]
                            .as_str()
                            .is_some_and(|instance| {
                                retired.is_none_or(|(_, old_instance)| instance != old_instance)
                            })
                })
            });
            cycle.until(|s| {
                let login = s.menu("login:work");
                s["popover_shown"] == true
                    && s.menu("header_subtitle")["text"] == "Sign-in required"
                    && login["text"] == "Sign In…"
                    && login["enabled"] == true
                    && login["hidden"] == false
                    && retired.is_none_or(|(id, _)| s.menu(&format!("session:{id}")).is_null())
            });
        };
    cycle.send_command(json!({"op":"test_menu_open"}));
    wait_for_sign_in(&mut cycle, &issuer, None);
    cycle.control("login:work");
    cycle.send_command(json!({"op":"test_menu_close"}));
    wait(|| {
        f.snapshot()["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["name"] == "work" && h["status"] == "connected")
    });
    f.tool(
        "cito_listen",
        json!({"hub":"work","about":"Scope witness"}),
        meta,
    );
    let project = |status: &str, allowed: bool| {
        let mut scoped_id = None;
        wait(|| {
            let frame = f.snapshot();
            if !frame["hubs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|h| h["name"] == "work" && h["status"] == status)
            {
                return false;
            }
            let Some(session) = frame["listeners"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["hub"] == "work" && row["harness"] == "fixture")
            else {
                return false;
            };
            assert_eq!(session["can_set_scope"], allowed, "{session}");
            scoped_id = session["scoped_id"].as_str().map(str::to_owned);
            scoped_id.is_some()
        });
        scoped_id.unwrap()
    };
    let id = project("connected", true);
    cycle.control("open_settings");
    cycle.control("settings_tab:channels");
    cycle.pick("channel_hub_picker", "work");
    cycle.until(|s| s.settings("inbox_control_title")["text"] == "Inbox · @alice");
    cycle.open_panel("directory", None);
    cycle.until(|s| s.directory(&format!("dir_title:{id}")).is_object());
    cycle.control(&format!("dir_peer:{id}"));
    let message = format!("msg_dir:{id}");
    cycle.until(|s| s.directory(&message)["hidden"] == false);
    cycle.control(&message);
    cycle.send_command(json!({"op":"test_composer_input","value":"Keep this message"}));
    let scope = format!("more:{id}");
    cycle.until(|s| s.menu(&scope).option("Visibility").is_object());
    let current_scope = f.snapshot()["listeners"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["scoped_id"] == id)
        .unwrap()["scope"]
        .clone();
    let other_scope = if current_scope == "self" {
        "workspace"
    } else {
        "self"
    };
    // [DEFER_TO_CONSOLIDATE] The current oracle cannot invoke a nested menu item.
    let snapshot = f.snapshot();
    let row = snapshot["fleet"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["scoped_id"] == id)
        .unwrap();
    let work = snapshot["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "work")
        .unwrap();
    f.action_ok(
        json!({"op":"set_scope","hub":"work","listener_id":row["listener_id"],"scope":other_scope,
        "expected_authority":work["action_authority"],"expected_binding":row["local_binding"]}),
    );
    let selected = if other_scope == "self" {
        "Only Me"
    } else {
        "Everyone"
    };
    cycle.until(|s| {
        s.menu(&scope)["tooltip"]
            .as_str()
            .is_some_and(|help| help.ends_with(selected))
    });
    assert_eq!(
        f.snapshot()["listeners"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["scoped_id"] == id)
            .unwrap()["scope"],
        other_scope
    );
    f.action_ok(json!({"op":"hub_action","action":"login","hub":"work"}));
    let renewed = cycle.until(|s| {
        s.settings("inbox_control_title")["text"] == "Inbox · @renamed"
            && s.directory("composer_send")["enabled"] == true
            && s.menu(&scope).option("Visibility").is_object()
    });
    assert_eq!(
        renewed.directory("composer_input")["text"],
        "Keep this message"
    );
    assert_eq!(renewed.directory("composer_send")["enabled"], true);
    remote.stop(hub);
    assert_eq!(project("disconnected", false), id);
    let offline = cycle.until(|s| {
        s.menu("header_subtitle")["text"] == "Hub unavailable"
            && s.menu(&scope).option("Visibility").is_null()
            && s.menu(&scope).option("rename").is_null()
    });
    for action in ["stop", "copy"] {
        assert!(offline.menu(&scope).option(action).is_object());
    }
    assert!(offline.menu(&format!("message:{id}")).is_null());

    // Same URL and local session; this endpoint no longer accepts the OIDC token.
    let rejecting = start_hub(&["--auth", "token", "--token", "different-token"]);
    assert_eq!(project("auth_required", false), id);
    let denied = cycle.until(|s| s.menu("header_subtitle")["text"] == "Sign-in required");
    assert!(denied.menu(&format!("session:{id}")).is_object());
    assert!(denied.menu(&scope).option("Visibility").is_null());
    let rejected_snapshot = f.snapshot();
    let rejected_instance = rejected_snapshot["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["name"] == "work")
        .unwrap()["action_authority"]["instance"]
        .as_str()
        .unwrap();

    // A second issuer verifies a different principal.
    // A profile authority change fences the prior session, not just its button.
    let (_, other_issuer) = spawn_oidc_role_denied_provider(&remote, false);
    remote.stop(rejecting);
    // The old endpoint also displayed an enabled Sign In button. Observe
    // its retirement before waiting for the new endpoint's sign-in state.
    cycle.until(|s| s.menu("header_subtitle")["text"] == "Hub unavailable");
    f.action_ok(
        json!({"op":"setup_save_hub","name":"work","edit":true,"original_name":"work",
        "url":format!("http://127.0.0.1:{hub_port}"),"authMode":"oidc",
        "issuer":other_issuer,"clientId":"client","redirectPort":0}),
    );
    start_hub(&[
        "--auth",
        "oidc",
        "--issuer",
        &other_issuer,
        "--client-id",
        "client",
    ]);
    // The old authority can render identical sign-in copy. Require the new
    // daemon authority and let the open popover follow the live projection
    // through the click, rather than leaving a closed offscreen copy mounted.
    cycle.send_command(json!({"op":"test_menu_open"}));
    wait_for_sign_in(&mut cycle, &other_issuer, Some((&id, rejected_instance)));
    cycle.control("login:work");
    let principal = format!("oidc:{other_issuer}|alice");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    cycle.until(|mounted| {
        let snapshot = f.snapshot();
        let hub = snapshot["hubs"].as_array().unwrap().iter().find(|h| h["name"] == "work").unwrap();
        if hub["status"] == "connected" && hub["principal_id"] == principal {
            return true;
        }
        assert!(std::time::Instant::now() < deadline,
            "Second sign-in did not settle: work={hub}; browser attempts={:?}; menu error={}; recovery error={}; pending={}",
            fs::read_to_string(f.home.join("browser-attempts")),
            mounted.menu("menu_error_row"), mounted.menu("menu_recovery_error:work"),
            mounted["pending_controls"]);
        false
    });
    assert!(f.snapshot()["listeners"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["scoped_id"] != id));
    let switched = cycle.until(|s| s.menu(&format!("session:{id}")).is_null());
    assert!(switched.menu(&scope).is_null());
}

#[test]
fn stop_all_real_daemon_receipts_settle_mutation_and_idempotent_success() {
    let f = Fixture::new(json!({}));
    let meta = f.provider("delivered");
    let mut cycle = RelayLoop::new(&f);
    f.tool("cito_listen", json!({"about":"Stop this session"}), meta);
    cycle.until(local_stop_available);
    let displayed_authority = f.snapshot()["hubs"][0]["action_authority"].clone();
    open_local_stop_sheet(&f, cycle.ui);
    assert_eq!(f.frames_for(cycle.ui, "unlisten_all").count(), 0);
    f.action_ok(json!({"op":"set_auto_listen","hub":"local","enabled":true}));
    cycle.until(|s| {
        s.menu("fleet_device_auto:this_mac")["text"] == "Auto: On"
            && s.directory("confirmation_sheet").is_null()
    });
    cycle.control("confirmation_accept");
    inspect(&f, cycle.ui);
    assert_eq!(
        f.frames_for(cycle.ui, "unlisten_all").count(),
        0,
        "Retired preview must not execute"
    );
    open_local_stop_sheet(&f, cycle.ui);
    cycle.control("confirmation_accept");
    wait(|| {
        cycle.pump();
        cycle.frames.iter().any(|v| {
            v["source_op"] == "unlisten_all" && v["ok"] == true && v["request_id"].is_string()
        })
    });
    let action = cycle
        .results
        .iter()
        .find(|(a, _, _)| a["op"] == "unlisten_all")
        .unwrap();
    assert_eq!(action.0["hub"], "local");
    assert_eq!(action.0["expected_authority"], displayed_authority);
    assert!(action.0.get("expected_binding").is_none());
    assert_eq!(action.1, 200);
    assert_eq!(action.2["removed"], 1);
    assert!(cycle
        .frames
        .iter()
        .any(|frame| frame["source_op"] == "unlisten_all"
            && frame["request_id"] == action.0["request_id"]));
    let (status, result) =
        f.action(json!({"op":"unlisten_all","hub":"local","request_id":"stop-noop"}));
    assert_eq!(status, 200);
    assert_eq!(result["ok"], true);
    assert_eq!(result["removed"], 0);
    assert_eq!(result["committed"], true);
    assert_eq!(result["local_errors"], json!([]));
    assert_eq!(result["policy_errors"], json!([]));
    wait(|| {
        cycle.pump();
        cycle.frames.iter().any(|v| {
            v["source_op"] == "unlisten_all" && v["ok"] == true && v["request_id"] == "stop-noop"
        })
    });
}
#[test]
fn stop_all_preserves_local_retirement_and_reports_only_pending_remote_targets() {
    stop_two_sessions(false);
}

#[test]
fn stop_all_drains_exact_targets_even_when_auto_listen_publication_fails() {
    stop_two_sessions(true);
}

pub(super) fn local_stop_available(view: &Value) -> bool {
    view.menu("fleet_device_options:this_mac")
        .option("stop_all")["enabled"]
        == true
}

pub(super) fn open_local_stop_sheet(f: &Fixture, ui: usize) {
    pick(f, ui, "fleet_device_options:this_mac", "stop_all");
    let sheet = inspect(f, ui).directory("confirmation_sheet");
    assert_eq!(sheet["message_text"], "Stop All Sessions on This Mac?");
    assert_eq!(sheet["default_id"], "confirmation_cancel");
}

fn stop_fixture() -> Fixture {
    let mut f = Fixture::new(json!({"hubs":{"local":{"url":"local://","autoListen":true}}}));
    let profile = f.dir.join("profile");
    fs::create_dir(&profile).unwrap();
    let path = profile.join("config.json");
    fs::rename(&f.config, &path).unwrap();
    f.config = path;
    f.env
        .insert("CITO_CONFIG_PATH".into(), f.config.display().to_string());
    fs::File::create(profile.join("config.json.lock")).unwrap();
    f
}

#[test]
fn stop_all_rejects_zero_durable_changes_and_preserves_active_listener() {
    use std::os::unix::fs::PermissionsExt;
    let f = stop_fixture();
    let meta = f.provider("delivered");
    let mut cycle = RelayLoop::new(&f);
    f.tool("cito_listen", json!({"about":"Review"}), meta);
    cycle.until(local_stop_available);
    let before = fs::read(&f.config).unwrap();
    let profile = f.config.parent().unwrap();
    f.db("state.sqlite").execute("CREATE TRIGGER reject_stop BEFORE UPDATE OF status ON local_listeners WHEN OLD.harness='fixture' AND OLD.status='ACTIVE' AND NEW.status='UNLISTENED' BEGIN SELECT RAISE(ABORT,'Retirement blocked'); END", &[]).unwrap();
    fs::set_permissions(profile, fs::Permissions::from_mode(0o500)).unwrap();
    open_local_stop_sheet(&f, cycle.ui);
    cycle.control("confirmation_accept");
    wait(|| cycle.pump_through(|frame| frame["source_op"] == "unlisten_all"));
    let cli = f.command(NATIVE, &["unlisten", "--all", "--hub", "local"], "");
    let uninstall = f.command(NATIVE, &["setup", "--uninstall", "--json"], "");
    fs::set_permissions(profile, fs::Permissions::from_mode(0o700)).unwrap();

    let receipt = cycle.frames.last().unwrap();
    let (action, status, result) = cycle
        .results
        .iter()
        .find(|(a, _, _)| a["op"] == "unlisten_all")
        .unwrap();
    assert_eq!(*status, 500, "{result}");
    assert_eq!(result["ok"], false);
    assert_eq!(result["committed"], false);
    assert_eq!(result["removed"], 0);
    assert_eq!(result["outcomes"], json!([]));
    assert_eq!(result["local_errors"].as_array().unwrap().len(), 1);
    assert_eq!(result["policy_errors"].as_array().unwrap().len(), 1);
    assert_eq!(receipt["op"], "error");
    assert!(receipt["error"]
        .as_str()
        .unwrap()
        .contains("Retirement blocked"));
    assert!(receipt["error"]
        .as_str()
        .unwrap()
        .contains("Auto-Listen could not be turned off"));
    assert_eq!(receipt["request_id"], action["request_id"]);
    assert_eq!(receipt["receipt_authority"], action["expected_authority"]);
    for key in ["ok", "committed", "local_errors", "policy_errors"] {
        assert_eq!(receipt[key], result[key], "{key}");
    }
    let settled = inspect(&f, cycle.ui);
    assert_eq!(settled["pending_controls"], json!([]));
    assert!(local_stop_available(&settled));
    assert!(nodes(&settled.menu("menu_error_row")["children"])
        .iter()
        .any(|row| row["text"] == receipt["error"]));
    for (ok, out, err) in [cli, uninstall] {
        assert!(!ok, "{out} {err}");
        assert!(
            err.contains("Retirement blocked")
                && err.contains("Auto-Listen could not be turned off"),
            "{out} {err}"
        );
    }
    assert_eq!(fs::read(&f.config).unwrap(), before);
    assert_eq!(
        f.rows("SELECT status,user_stopped FROM local_listeners WHERE harness='fixture'"),
        vec![json!({"status":"ACTIVE","user_stopped":0})]
    );
    assert!(f.rows("SELECT * FROM pending_hub_detaches").is_empty());

    // Restoring just the policy writer now yields a partial commit, not a failure.
    let saved = f.action_ok(json!({"op":"unlisten_all","hub":"local"}));
    assert_eq!(saved["committed"], true);
    assert_eq!(saved["removed"], 0);
    assert_eq!(saved["local_errors"], result["local_errors"]);
    assert_eq!(saved["policy_errors"], json!([]));
    assert_eq!(read_json(&f.config)["hubs"]["local"]["autoListen"], false);
}

fn stop_two_sessions(read_only: bool) {
    use std::os::unix::fs::PermissionsExt;
    let f = stop_fixture();
    let profile = f.config.parent().unwrap();
    let meta = f.provider("delivered");
    let mut cycle = RelayLoop::new(&f);
    f.tool("cito_listen", json!({"about":"First session"}), meta);
    fs::write(f.state.join("plugins/fixture/options.json"),json!({"session_id":"session-2","status":"alive","outcome":"delivered","endpoint_pid":std::process::id()}).to_string()).unwrap();
    f.action_ok(
        json!({"op":"listen_session","hub":"local","harness":"fixture","session_id":"session-2"}),
    );
    cycle.until(local_stop_available);
    let backend = f.db("hub.sqlite");
    backend.execute("CREATE TRIGGER reject_one_detach BEFORE UPDATE ON hub_kv WHEN json_extract(CAST(OLD.value AS TEXT),'$.session_id')='session-1' BEGIN SELECT RAISE(ABORT,'Target unavailable'); END", &[]).unwrap();
    if read_only {
        fs::set_permissions(profile, fs::Permissions::from_mode(0o500)).unwrap();
    }
    open_local_stop_sheet(&f, cycle.ui);
    cycle.control("confirmation_accept");
    wait(|| cycle.pump_through(|frame| frame["source_op"] == "unlisten_all"));
    if read_only {
        fs::set_permissions(profile, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let receipt = cycle.frames.last().unwrap();
    let (action, status, result) = cycle
        .results
        .iter()
        .find(|(a, _, _)| a["op"] == "unlisten_all")
        .unwrap();
    assert_eq!(*status, 200, "{result}");
    assert_eq!(receipt["request_id"], action["request_id"]);
    for key in [
        "ok",
        "committed",
        "removed",
        "detach_status",
        "outcomes",
        "local_errors",
        "policy_errors",
        "warnings",
    ] {
        assert_eq!(receipt[key], result[key], "{key}");
    }
    assert_eq!(result["ok"], true);
    assert_eq!(result["committed"], true);
    assert_eq!(result["removed"], 2);
    assert_eq!(result["detach_status"], "pending");
    assert_eq!(result["warnings"].as_array().unwrap().len(), 1);
    assert_eq!(result["local_errors"], json!([]));
    assert_eq!(
        result["policy_errors"].as_array().unwrap().len(),
        usize::from(read_only)
    );
    let warning = result["warning"].as_str().unwrap();
    assert!(
        warning.contains("Remote cleanup is pending for 1 session"),
        "{warning}"
    );
    assert_eq!(
        warning.contains("Auto-Listen could not be turned off"),
        read_only
    );
    assert_eq!(
        read_json(&f.config)["hubs"]["local"]["autoListen"],
        read_only
    );
    assert_eq!(f.snapshot()["hubs"][0]["auto_listen"], read_only);
    let listeners = || {
        f.rows(
            "SELECT listener_id,session_id,status,user_stopped,retirement_reason
                FROM local_listeners WHERE harness='fixture' ORDER BY session_id",
        )
    };
    let rows = listeners();
    assert_eq!(rows.len(), 2);
    let queue = f.rows("SELECT listener_id FROM pending_hub_detaches WHERE hub='local'");
    assert_eq!(queue.len(), 1);
    for row in &rows {
        let pending = row["session_id"] == "session-1";
        assert_eq!(queue[0]["listener_id"] == row["listener_id"], pending);
        assert_eq!(row["status"], "UNLISTENED");
        assert_eq!(row["user_stopped"], 1);
        assert_eq!(row["retirement_reason"], Value::Null);
        let outcome = result["outcomes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|target| target["listener_id"] == row["listener_id"])
            .unwrap();
        assert_eq!(outcome["hub"], "local");
        assert_eq!(outcome["removed"], true);
        assert_eq!(
            outcome["detach_status"],
            if pending { "pending" } else { "complete" }
        );
        assert_eq!(outcome["error"].is_string(), pending);
        let remote = backend.query("SELECT json_extract(CAST(value AS TEXT),'$.state') AS state FROM hub_kv WHERE key=?", &[row["listener_id"].clone()]).unwrap();
        assert_eq!(
            remote[0]["state"],
            if pending { "ACTIVE" } else { "UNLISTENED" }
        );
    }
    let settled = inspect(&f, cycle.ui);
    assert_eq!(settled["pending_controls"], json!([]));
    assert!(
        nodes(&settled.menu("menu_error_row")["children"])
            .iter()
            .any(|row| row["text"] == result["warning"]),
        "{receipt}"
    );
    if read_only {
        let stop = || f.command(NATIVE, &["unlisten", "--all", "--hub", "local"], "");
        let uninstall = || f.command(NATIVE, &["setup", "--uninstall", "--json"], "");
        let before = fs::read(&f.config).unwrap();
        fs::set_permissions(profile, fs::Permissions::from_mode(0o500)).unwrap();
        let (status, retry) = f.action(json!({"op":"unlisten_all","hub":"local"}));
        let (stopped, out, err) = stop();
        let (ok, setup, error) = uninstall();
        fs::set_permissions(profile, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(status, 500, "{retry}");
        assert_eq!(retry["ok"], false);
        assert_eq!(retry["committed"], false);
        assert_eq!(retry["removed"], 0);
        assert_eq!(retry["outcomes"], json!([]));
        assert_eq!(retry["local_errors"], json!([]));
        assert_eq!(retry["policy_errors"].as_array().unwrap().len(), 1);
        assert!(!stopped, "{out} {err}");
        assert!(!ok, "{setup} {error}");
        assert!(error.contains("Uninstall aborted"), "{error}");
        for diagnostic in [err, error] {
            assert!(
                diagnostic.contains("Auto-Listen could not be turned off"),
                "{diagnostic}"
            );
        }
        assert_eq!(fs::read(&f.config).unwrap(), before);
        assert_eq!(listeners(), rows);
        assert_eq!(
            f.rows("SELECT listener_id FROM pending_hub_detaches WHERE hub='local'"),
            queue
        );
        assert_eq!(f.snapshot()["hubs"][0]["auto_listen"], true);

        // Either inactive field can independently make the stop durable.
        let db = f.db("state.sqlite");
        db.execute(
            "UPDATE local_listeners SET user_stopped=0 WHERE listener_id=?",
            &[rows[0]["listener_id"].clone()],
        )
        .unwrap();
        fs::set_permissions(profile, fs::Permissions::from_mode(0o500)).unwrap();
        let (stopped, out, err) = stop();
        fs::set_permissions(profile, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(stopped, "{out} {err}");
        assert!(out.contains("Removed: 0"), "{out}");
        assert!(
            out.contains("Local Auto-Listen update incomplete"),
            "{out} {err}"
        );
        assert!(!out.contains("Auto-Listen turned off"));
        assert!(err.contains("Auto-Listen could not be turned off"), "{err}");
        assert_eq!(listeners(), rows);

        db.execute(
            "UPDATE local_listeners SET retirement_reason='user' WHERE listener_id=?",
            &[rows[0]["listener_id"].clone()],
        )
        .unwrap();
        fs::set_permissions(profile, fs::Permissions::from_mode(0o500)).unwrap();
        let (ok, setup, error) = uninstall();
        fs::set_permissions(profile, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(ok, "{setup} {error}");
        let report: Value = serde_json::from_str(&setup).unwrap();
        assert!(
            report["actions"].as_array().unwrap().iter().any(|a| {
                a["target"] == "cito"
                    && a["status"] == "warning"
                    && a["detail"].as_str().is_some_and(|detail| {
                        detail.contains("Auto-Listen could not be turned off")
                    })
            }),
            "{report}"
        );
        assert_eq!(listeners(), rows);
        assert_eq!(fs::read(&f.config).unwrap(), before);

        backend
            .execute("DROP TRIGGER reject_one_detach", &[])
            .unwrap();
        f.daemon(&[]);
        let (stopped, out, err) = stop();
        assert!(
            stopped && out.contains("Auto-Listen turned off") && err.is_empty(),
            "{out} {err}"
        );
        assert_eq!(read_json(&f.config)["hubs"]["local"]["autoListen"], false);
        let (ok, setup, error) = uninstall();
        assert!(ok, "{setup} {error}");
        let report: Value = serde_json::from_str(&setup).unwrap();
        assert!(
            report["actions"]
                .as_array()
                .unwrap()
                .iter()
                .all(|a| a["status"] != "warning"),
            "{report}"
        );
    }
}

#[test]
fn menu_stop_and_detach_keep_hub_device_and_session_scopes_distinct() {
    let host = Fixture::new(json!({}));
    let (_, port) = host.hub();
    let work = format!("http://127.0.0.1:{port}");
    let remote = Fixture::new(json!({"hubs":{"work":{"url":work,"autoListen":false}}}));
    let remote_meta = remote.provider("delivered");
    remote.daemon(&[]);
    remote.tool(
        "cito_listen",
        json!({"hub":"work","title":"Remote review","about":"Review requests"}),
        remote_meta,
    );

    let f = Fixture::new(json!({"default_hub":"local","hubs":{
        "local":{"url":"local://","autoListen":false},"work":{"url":work,"autoListen":false}
    }}));
    let meta = f.provider("delivered");
    let mut ui = ClosedLoop::new(&f);
    for hub in ["local", "work"] {
        f.tool(
            "cito_listen",
            json!({"hub":hub,"title":"Review","about":"Review requests"}),
            meta.clone(),
        );
    }
    let agents = || {
        f.rows("SELECT hub,listen_mode,user_stopped FROM local_listeners WHERE harness='fixture' AND status='ACTIVE' ORDER BY hub")
    };
    let pinned = json!({"hub":"local","listen_mode":"manual","user_stopped":0});
    let auto_listen = |hub: &str| {
        f.snapshot()["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == hub)
            .unwrap()["auto_listen"]
            .as_bool()
            .unwrap()
    };
    let id = f.snapshot()["listeners"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["hub"] == "work" && row["harness"] == "fixture")
        .unwrap()["scoped_id"]
        .as_str()
        .unwrap()
        .to_owned();
    ui.until(|s| s.menu("menu_hub_picker").option("work").is_object());
    ui.pick("menu_hub_picker", "work");
    ui.until(|s| listening_header(s) == "LISTENING SESSIONS · 2");
    ui.control("fleet_device_auto:this_mac");
    ui.until(|s| s.menu("fleet_device_auto:this_mac")["text"] == "Auto: On");
    ui.pick(&format!("more:{id}"), "pin");
    wait(|| {
        agents()
            .get(1)
            .is_some_and(|work| work["listen_mode"] == "auto")
    });
    ui.pick(&format!("more:{id}"), "stop");
    ui.until(|s| s.menu(&format!("session:{id}")).is_null());
    assert_eq!(agents(), std::slice::from_ref(&pinned));
    assert!(auto_listen("work"));
    for (enabled, label) in [(false, "Auto: Off"), (true, "Auto: On")] {
        ui.control("fleet_device_auto:this_mac");
        ui.until(|s| s.menu("fleet_device_auto:this_mac")["text"] == label);
        assert_eq!(auto_listen("work"), enabled);
        assert_eq!(agents(), std::slice::from_ref(&pinned));
    }
    ui.control("toggle_available");
    ui.until(|s| s.menu("listen:fixture:session-1")["enabled"] == true);
    ui.control("listen:fixture:session-1");
    ui.until(|s| s.menu(&format!("session:{id}")).is_object());
    assert_eq!(agents()[1]["listen_mode"], "manual");
    ui.pick(&format!("more:{id}"), "pin");
    wait(|| {
        agents()
            .get(1)
            .is_some_and(|work| work["listen_mode"] == "auto")
    });

    let device = f.snapshot()["fleet"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["hub"] == "work" && row["is_local"] == false && row["harness"] == "fixture")
        .unwrap()["host_id"]
        .as_str()
        .unwrap()
        .to_owned();
    ui.pick("fleet_device_picker", &device);
    let filtered = ui.inspect();
    assert_eq!(filtered.menu("fleet_device_picker")["selected_id"], device);
    assert_eq!(listening_header(&filtered), "LISTENING SESSIONS · 1");
    assert!(filtered.menu(&format!("session:{id}")).is_null());
    let detach = filtered.menu("detach_inbox_device");
    assert!(local_stop_available(&filtered));
    // This second daemon advertises a complete, reviewable remote binding.
    // Cancelling its preview must leave both devices untouched.
    let remote_options = format!("fleet_device_options:{device}");
    ui.until(|s| s.menu(&remote_options).option("stop_all")["enabled"] == true);
    ui.pick(&remote_options, "stop_all");
    let review = ui.inspect().directory("confirmation_sheet");
    assert!(review["informative_text"]
        .as_str()
        .unwrap()
        .contains("stops 1 session on that device"));
    ui.control("confirmation_cancel");
    assert_eq!(agents().len(), 2);
    assert!(auto_listen("work"));
    assert_eq!(detach["symbol"], "rectangle.portrait.and.arrow.right");
    assert!(detach["tooltip"]
        .as_str()
        .unwrap()
        .contains("Agent sessions, other devices, and channels stay attached."));
    ui.pick("fleet_device_options:this_mac", "stop_all");
    assert_eq!(
        ui.inspect().directory("confirmation_sheet")["default_id"],
        "confirmation_cancel"
    );
    ui.control("confirmation_accept");
    ui.until(|s| s.menu("fleet_device_auto:this_mac")["text"] == "Auto: Off");
    wait(|| agents() == std::slice::from_ref(&pinned));
    assert!(!auto_listen("work"));
    assert_eq!(
        remote.rows("SELECT status FROM local_listeners WHERE harness='fixture'"),
        [json!({"status":"ACTIVE"})]
    );

    let work_inbox = || {
        f.snapshot()["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "work")
            .unwrap()
            .clone()
    };
    assert_eq!(work_inbox()["human_paused"], false);
    ui.control("detach_inbox_device");
    ui.until(|s| s.menu("detach_inbox_device").is_null());
    let inbox = work_inbox();
    assert_eq!(inbox["human_paused"], false);
    assert_eq!(inbox["human_availability"], "ACTIVE");
    assert_eq!(inbox["this_mac_human"]["state"], "detached");
    assert_eq!(agents(), [pinned]);
    // The other Hub keeps its own attachment; returning to work must restore
    // the detached control, not a stale copy of the personal Hub's controls.
    ui.pick("menu_hub_picker", "local");
    assert_eq!(
        ui.inspect().menu("menu_device_status")["text"],
        "This Mac · Inbox attached"
    );
    ui.pick("menu_hub_picker", "work");
    let detached = ui.inspect();
    assert_eq!(
        detached.menu("menu_device_status")["text"],
        "This Mac · Inbox detached"
    );
    assert!(detached.menu("detach_inbox_device").is_null());
    ui.control("menu_human_channels");
    ui.until(|s| {
        s["settings_tab"] == "channels" && s.settings("channel_hub_picker")["selected_id"] == "work"
    });
}

#[test]
fn menu_device_generation_is_bound_independently_of_shared_pause() {
    let (f, p) = ui_fixture();
    f.recording_daemon();
    let project = || {
        let state = f.snapshot();
        let hub = state["hubs"][0].clone();
        assert_eq!(hub["name"], "local");
        f.send(p, state);
        (hub, inspect(&f, p))
    };
    let device = |attach: bool| {
        let hub = f.snapshot()["hubs"][0].clone();
        f.action_ok(json!({"op":"set_human_device","hub":"local","attach":attach,
            "expected_authority":hub["action_authority"], "expected_binding":hub["this_mac_human"]["binding"]}));
    };
    let (attached, view) = project();
    assert_eq!(
        view.menu("menu_device_status")["text"],
        "This Mac · Inbox attached"
    );
    assert!(view.menu("resume_inbox").is_null());
    f.action_ok(json!({"op":"human_inbox_update","hub":"local","paused":true,
        "principal_id":attached["principal_id"],"expected_control_revision":attached["human_control_revision"]}));
    let (paused, view) = project();
    assert_eq!(view.menu("resume_inbox")["enabled"], true);
    assert_eq!(view.menu("detach_inbox_device")["enabled"], true);

    control(&f, p, "detach_inbox_device");
    let submitted = super::settlement::latest(&f, p, "set_human_device");
    assert_eq!(submitted["attach"], false);
    assert_eq!(submitted["expected_authority"], paused["action_authority"]);
    assert_eq!(
        submitted["expected_binding"],
        paused["this_mac_human"]["binding"]
    );
    assert_eq!(
        inspect(&f, p)["pending_controls"],
        json!([submitted["request_id"]])
    );
    control(&f, p, "detach_inbox_device");
    inspect(&f, p);
    assert_eq!(f.frames_for(p, "set_human_device").count(), 1);

    // Delay delivery while another local action detaches and reattaches the
    // same device. The queued action must not detach the replacement binding.
    device(false);
    assert_eq!(f.snapshot()["hubs"][0]["human_paused"], true);
    device(true);
    let replacement = f.snapshot()["hubs"][0].clone();
    assert_eq!(
        replacement["action_authority"],
        submitted["expected_authority"]
    );
    assert_ne!(
        replacement["this_mac_human"]["binding"],
        submitted["expected_binding"]
    );
    let (status, result) = f.action(submitted.clone());
    assert_ne!(status, 200, "{result}");
    let mut receipt = None;
    wait(|| {
        receipt = ui_frames(&f)
            .into_iter()
            .find(|v| v["request_id"] == submitted["request_id"] && v["op"] == "error");
        receipt.is_some()
    });
    let (_, view) = project();
    assert_eq!(
        view.menu("menu_device_status")["text"],
        "This Mac · Inbox attached"
    );
    f.send(p, receipt.unwrap());
    assert_eq!(inspect(&f, p)["pending_controls"], json!([]));
    assert_eq!(
        f.snapshot()["hubs"][0]["this_mac_human"],
        replacement["this_mac_human"]
    );

    device(false);
    let (_, detached) = project();
    assert_eq!(
        detached.menu("menu_device_status")["text"],
        "This Mac · Inbox detached"
    );
    assert_eq!(detached.menu("attach_inbox_device")["enabled"], true);
    assert_eq!(detached.menu("resume_inbox")["enabled"], true);
    control(&f, p, "resume_inbox");
    let resume = super::settlement::latest(&f, p, "human_inbox_update");
    assert_eq!(resume["paused"], false);
    assert_eq!(resume["expected_node_id"], paused["human_listener_id"]);
    f.action_ok(resume);
    let (_, detached) = project();
    assert!(detached.menu("resume_inbox").is_null());
    assert!(detached.menu("attach_inbox_device").is_object());
}

#[test]
fn menu_orders_unknown_harness_after_all_lower_explicit_orders() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    let mut late = frame["harnesses"][0].clone();
    late["id"] = json!("workbench");
    late["display_name"] = json!("Workbench");
    late["order"] = json!(i64::MAX - 1);
    frame["harnesses"][0]["order"] = json!(3);
    frame["harnesses"].as_array_mut().unwrap().push(late);
    frame["available"] = json!(["custom", "workbench", "fixture"]
        .map(|harness| json!({"harness":harness,"session_id":harness,"title":"Project Notes","cwd":"/tmp"})));
    send_ui_fixture(&f, p, frame);
    control(&f, p, "toggle_available");
    let snapshot = inspect(&f, p);
    let views = nodes(&snapshot["items"]);
    let groups: Vec<_> = views
        .iter()
        .filter_map(|view| view["id"].as_str()?.strip_prefix("toggle_group:"))
        .collect();
    // "custom" sorts first on a tie, so only Int.max puts it after Workbench.
    assert_eq!(groups, ["fixture", "workbench", "custom"]);
}

#[test]
fn menu_pid_bound_group_counts_and_discovery() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    frame["hubs"][0]["auto_listen"] = json!(true);
    frame["harnesses"][0]["pid_bound"] = json!(false);
    frame["available"] =
        json!([{"harness":"fixture","session_id":"recent","title":"Recent session","cwd":"/tmp"}]);
    send_ui_fixture(&f, p, frame.clone());
    control(&f, p, "toggle_available");
    let s = inspect(&f, p);
    assert_eq!(s.menu("toggle_group:fixture")["text"], "Fixture · 1 open");
    assert!(!s.menu("candidate:fixture:recent").is_null());
    control(&f, p, "toggle_group:fixture");
    pick(&f, p, "menu_hub_picker", "work");
    assert!(!inspect(&f, p).menu("candidate:fixture:recent").is_null());
    pick(&f, p, "menu_hub_picker", "personal");
    assert!(inspect(&f, p).menu("candidate:fixture:recent").is_null());
    frame["harnesses"][0]["pid_bound"] = json!(true);
    frame["available"][0]["endpoint_pid"] = json!(123);
    frame["available"].as_array_mut().unwrap().push(
        json!({"harness":"fixture","session_id":"older","title":"Older session","cwd":"/tmp"}),
    );
    frame["discovery"] = json!([{"harness":"fixture","status":"scanning"}]);
    send_ui_fixture(&f, p, frame.clone());
    let s = inspect(&f, p);
    assert_eq!(
        s.menu("toggle_group:fixture")["text"],
        "Fixture · 2 sessions"
    );
    assert!(nodes(&s.menu("discovery:fixture")["children"])
        .iter()
        .any(|n| n["text"] == "Fixture · Scanning sessions…"));
    frame["available"] = json!([]);
    frame["discovery"] = json!([{"harness":"fixture","status":"error","error":"personal: PLUGIN_EXEC_FAILED: Cannot scan (os error 13)"}]);
    send_ui_fixture(&f, p, frame.clone());
    let s = inspect(&f, p);
    assert!(s.menu("available_empty_target").is_null());
    assert!(nodes(&s.menu("discovery:fixture")["children"])
        .iter()
        .any(|n| n["text"] == "Fixture · Cannot scan"));
    // This fixture has no exact device binding. The menu cannot submit a bulk stop.
    assert!(!local_stop_available(&s));
}

#[test]
fn c1_c2_human_only_counter_and_real_disable_enable_normalize_title() {
    let f = Fixture::new(json!({}));
    let mut l = RelayLoop::new(&f);
    let s = l.until(|s| {
        nodes(&s["items"])
            .iter()
            .any(|n| n["text"] == "Personal inbox active")
    });
    assert_eq!(s["count"], 0);
    assert_eq!(s["button_title"], "");
    assert_eq!(s.menu("header_subtitle")["text"], "Personal inbox active");
    assert!(s.menu("menu_hub_picker").is_null());
    assert!(s.menu("drawer:local").is_null());
    assert!(s.menu("stop_all").is_null());
    assert_eq!(s.menu("menu_hub_options")["can_become_key_view"], true);
    l.control("menu_hub_options");
    assert!(l
        .until(|s| s.menu("account_drawer:local").is_object())
        .menu("open_hub_settings:local")
        .is_object());
    assert_eq!(s.menu("open_settings")["text"], "Settings");
    assert_eq!(
        s.menu("detach_inbox_device")["text"],
        "Detach This Mac from Inbox"
    );
    let quit = s.menu("quit");
    assert_eq!(
        quit["x"].as_f64().unwrap() + quit["width"].as_f64().unwrap(),
        328.0
    );
    assert_eq!(
        f.rows("SELECT title, about FROM local_listeners WHERE harness='human'"),
        vec![json!({"title":"Human","about":"Human"})]
    );
    let id = f.rows("SELECT public_id FROM local_listeners WHERE harness='human'")[0]["public_id"]
        .as_str()
        .unwrap()
        .to_string();
    l.control("open_settings");
    l.control("settings_tab:channels");
    let s = inspect(&f, l.ui);
    let row_id = "inbox_control_bar";
    let resting_height = s.settings(row_id)["height"].as_f64().unwrap();
    assert!(resting_height >= 48.0);
    let ready = l.until(|s| s.settings("toggle_inbox")["enabled"] == true);
    let pause = ready.settings("toggle_inbox");
    assert_eq!(pause["text"], "Pause Inbox");
    assert_eq!(
        pause["tooltip"],
        "Pause Inbox on local across all devices and external channels. Individual destinations stay paired."
    );
    assert!(s.menu(&format!("switch_hub:{id}")).is_null());
    l.control("toggle_inbox");
    l.until(|s| s.menu("resume_inbox")["enabled"] == true);
    l.control("paused_inbox_channels");
    let channels = inspect(&f, l.ui);
    assert_eq!(channels["settings_tab"], "channels");
    assert_eq!(
        channels.settings("inbox_control_title")["text"],
        "Inbox · @alice on local"
    );
    assert_eq!(channels.settings("toggle_inbox")["text"], "Resume Inbox");
    l.control("resume_inbox");
    let s = l.until(|s| {
        s.settings("toggle_inbox")["text"] == "Pause Inbox" && s.menu("resume_inbox").is_null()
    });
    assert_eq!(s.settings(row_id)["height"], resting_height);
    assert!(nodes(&s["settings_items"])
        .iter()
        .any(|n| n["text"] == "Inbox · @alice on local"));
    assert_eq!(
        f.rows("SELECT title FROM local_listeners WHERE harness='human'")[0]["title"],
        "Human"
    );
    f.action_ok(json!({"op":"setup_save_hub","name":"archive","name_explicit":true,"url":format!("http://127.0.0.1:{}", port()),"auth_mode":"none","enabled":false}));
    l.control("open_settings");
    l.control("settings_tab:hubs");
    l.until(|s| !s.settings("settings_hub:archive").is_null());
    l.control("hub_options:archive");
    let archive = inspect(&f, l.ui);
    assert_eq!(archive.settings("toggle_hub:archive")["text"], "Enable");
    assert!(archive.menu("menu_hub_picker").option("archive").is_null());
    l.control("hub_options:local");
    let local = inspect(&f, l.ui);
    assert!(local.settings("toggle_hub:local").is_null());
    assert_eq!(local.settings("edit_hub:local")["x"], 12);
    l.control("edit_hub:local");
    assert_eq!(inspect(&f, l.ui).settings("submit_add_hub")["text"], "Save");
    l.control("cancel_add_hub");
    l.control("settings_tab:channels");
    let channels = inspect(&f, l.ui);
    assert!(channels
        .settings("channel_hub_picker")
        .option("archive")
        .is_null());
    l.control("close_settings");
    for appearance in ["light", "dark"] {
        let s = inspect_as(&f, l.ui, Some(appearance));
        assert_eq!(s["low_contrast_labels"], json!([]), "{appearance}");
        render_png_as(
            &f,
            l.ui,
            "menu",
            &format!("c2_human_reenabled_{appearance}.png"),
            Some(appearance),
        );
    }
    let denied = f.tool_result(
        "cito_listen",
        json!({"about":"Human receiver"}),
        serde_json::from_str(HUMAN).unwrap(),
    );
    assert_eq!(denied["isError"], true);
    let denied: Value =
        serde_json::from_str(denied["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(denied["error"]["code"], "FORBIDDEN");
    l.control("open_directory");
    let s = l.until(|s| !s.directory(&format!("dir_title:{id}")).is_null());
    assert_eq!(
        s.directory(&format!("dir_title:{id}"))["text"],
        "@alice (You)"
    );
    let meta = s.directory(&format!("dir_meta:{id}"));
    let host = meta["text"]
        .as_str()
        .unwrap()
        .strip_prefix("@alice · Human · ")
        .unwrap();
    assert!(!host.is_empty());
    f.action_ok(json!({"op":"human_inbox_update","hub":"local","about":"Release approvals"}));
    let revision = f.snapshot()["hubs"][0]["human_control_revision"].clone();
    wait(|| {
        l.pump();
        l.frames
            .iter()
            .rev()
            .find(|frame| frame["op"] == "state")
            .is_some_and(|frame| frame["hubs"][0]["human_control_revision"] == revision)
    });
    l.control("open_settings");
    l.control("settings_tab:channels");
    l.control("toggle_inbox");
    let paused = l.until(|s| s.settings("toggle_inbox")["text"] == "Resume Inbox");
    assert_eq!(paused.menu("inbox_paused_notice")["text"], "Inbox paused");
    assert_eq!(paused.menu("resume_inbox")["text"], "Resume");
    assert_eq!(paused.menu("resume_inbox")["enabled"], true);
    let snapshot = f.snapshot();
    assert_eq!(snapshot["hubs"][0]["human_paused"], true);
    assert_eq!(snapshot["hubs"][0]["human_about"], "Release approvals");
    l.control("open_settings");
    l.control("settings_tab:channels");
    let paused_settings = l.until(|s| !s.settings("inbox_control_bar").is_null());
    assert_eq!(paused_settings["low_contrast_labels"], json!([]));
    l.control("resume_inbox");
    let resumed = l.until(|s| {
        let toggle = s.settings("toggle_inbox");
        toggle["text"] == "Pause Inbox" && toggle["enabled"] == true
    });
    assert!(resumed.menu("inbox_paused_notice").is_null());
    assert_eq!(resumed.settings(row_id)["height"], resting_height);
    l.control("close_settings");
    assert_eq!(f.snapshot()["hubs"][0]["human_about"], "Release approvals");
}

#[test]
fn c1_c3_c5_agent_counter_semantic_contrast_and_explicit_entries_in_both_appearances() {
    let (f, p) = ui_fixture();
    let mut human = listener();
    human["harness"] = json!("human");
    human["session_id"] = json!("default");
    human["listener_id"] = json!("h_alice");
    human["title"] = json!(" ");
    human["about"] = json!("Human receiver");
    human["scoped_id"] = json!("personal:human");
    human["user"] = json!("bob");
    human["display_address"] = json!("@bob");
    let mut frame = state_with_settings(settings());
    frame["listeners"] = json!([]);
    send_ui_fixture(&f, p, frame.clone());
    let idle = inspect(&f, p);
    assert_eq!(idle["button_title"], "");
    assert!(idle.menu("header_subtitle").is_null());
    assert_eq!(listening_header(&idle), "LISTENING SESSIONS");
    for user in ["alice", "bob"] {
        human["user"] = json!(user);
        human["display_address"] = json!(format!("@{user}"));
        frame["listeners"] = json!([human.clone()]);
        frame["hubs"][0]["user"] = json!(user);
        frame["settings"]["hubs"][0]["user"] = json!(user);
        frame["hubs"][0]["human_paused"] = json!(false);
        frame["hubs"][0]["human_availability"] = json!("ACTIVE");
        frame["hubs"][0]["human_state_status"] = json!("current");
        frame["hubs"][0]["human_control_revision"] = json!(1);
        send_ui_fixture(&f, p, frame.clone());
        let s = inspect(&f, p);
        assert_eq!(s["count"], 0);
        assert_eq!(s["button_title"], "");
        assert!(s.menu("human_inbox_card").is_null());
        control(&f, p, "open_settings");
        control(&f, p, "settings_tab:channels");
        let s = inspect(&f, p);
        let row = s.settings("inbox_control_bar");
        assert!(row["height"].as_f64().unwrap() >= 48.0);
        let title = nodes(&row["children"])
            .into_iter()
            .find(|n| n["text"] == format!("Inbox · @{user}"))
            .unwrap();
        assert_eq!(title["hidden"], false);
    }
    frame["unread_count"] = json!(3);
    send_ui_fixture(&f, p, frame.clone());
    assert_eq!(inspect(&f, p)["button_title"], " 3");
    let mut second = listener();
    second["hub"] = json!("work");
    second["scoped_id"] = json!("work:copy");
    second["display_address"] = json!("work:alice/fixture#abcd");
    frame["listeners"] = json!([human, listener(), second]);
    send_ui_fixture(&f, p, frame.clone());
    let s = inspect(&f, p);
    assert_eq!(s["count"], 1);
    assert_eq!(s["button_title"], " 3");
    assert!(s.menu("header_subtitle").is_null());
    assert_eq!(listening_header(&s), "LISTENING SESSIONS · 1");
    let picker = s.menu("menu_hub_picker");
    for hub in ["personal", "work"] {
        assert_eq!(picker.option(hub)["title"], hub);
    }
    frame["unread_count"] = json!(0);
    send_ui_fixture(&f, p, frame.clone());
    assert_eq!(inspect(&f, p)["button_title"], "");
    assert_eq!(inspect(&f, p).menu("activity_unread_badge")["hidden"], true);
    frame["unread_count"] = json!(125);
    frame["available"] = json!([{"harness":"fixture","session_id":"pending","title":"Pending bridge","cwd":"/tmp","needs_reload":true}]);
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_directory");
    assert_eq!(
        inspect(&f, p)["directory_mode"],
        "directory",
        "Unread signals cannot hijack Directory entry"
    );
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[peer("one")],"online_count":2}),
    );
    for appearance in ["light", "dark"] {
        pick(&f, p, "more:personal:repo-abcdefghijkl", "copy");
        let s = inspect_as(&f, p, Some(appearance));
        assert_eq!(
            s["low_contrast_labels"],
            json!([]),
            "menu/directory {appearance}"
        );
        assert_eq!(s["clipboard"], "alice/fixture#abcd");
        let dir = s.menu("open_directory");
        let act = s.menu("open_activity");
        let settings = s.menu("open_settings");
        assert_eq!(s["button_title"], " 99+");
        assert_eq!(s.menu("activity_unread_badge")["text"], "99+");
        assert_eq!(act["accessibility_label"], "Inbox, 125 unread");
        assert_eq!(dir["text"], "Quick Search");
        assert_eq!(act["text"], "Inbox");
        assert_eq!(settings["text"], "Settings");
        for (left, right) in [(&act, &dir), (&dir, &settings)] {
            assert!(
                left["x"].as_f64().unwrap() + left["width"].as_f64().unwrap()
                    <= right["x"].as_f64().unwrap()
            );
        }
        let rows = s["items"].as_array().unwrap();
        let position = |id| rows.iter().position(|row| row["id"] == id).unwrap();
        assert!(position("directory_row") < position("listening_sessions_header"));
        render_png_as(
            &f,
            p,
            "menu",
            &format!("c3_menu_{appearance}.png"),
            Some(appearance),
        );
        render_png_as(
            &f,
            p,
            "directory",
            &format!("c3_directory_{appearance}.png"),
            Some(appearance),
        );
        control(&f, p, "open_settings");
        for tab in ["apps", "channels", "hubs"] {
            control(&f, p, &format!("settings_tab:{tab}"));
            let s = inspect_as(&f, p, Some(appearance));
            assert_eq!(
                s["low_contrast_labels"],
                json!([]),
                "settings/{tab} {appearance}"
            );
            render_png_as(
                &f,
                p,
                "settings",
                &format!("c3_settings_{tab}_{appearance}.png"),
                Some(appearance),
            );
        }
        f.send(
            p,
            json!({"op":"error","source_op":"hub_action","error":"Connection unavailable"}),
        );
        let s = inspect_as(&f, p, Some(appearance));
        assert!(!s.settings("settings_error_banner").is_null());
        assert_eq!(
            s["low_contrast_labels"],
            json!([]),
            "settings error {appearance}"
        );
        control(&f, p, "dismiss_settings_error");
        control(&f, p, "close_settings");
        f.send(
            p,
            json!({"op":"error","source_op":"hub_action","error":"Connection unavailable"}),
        );
        let s = inspect_as(&f, p, Some(appearance));
        assert_eq!(s["settings_open"], false);
        assert!(s.settings("settings_error_banner").is_null());
        let row = s.menu("menu_error_row");
        let label = &row["children"][0];
        assert_eq!(label["text"], "Connection unavailable");
        assert_eq!(label["wraps"], true);
        assert_eq!(label["maximum_lines"], 0);
        assert_eq!(
            s["low_contrast_labels"],
            json!([]),
            "menu error {appearance}"
        );
        control(&f, p, "dismiss_menu_error");
        assert!(inspect(&f, p).menu("menu_error_row").is_null());
    }
    control(&f, p, "open_activity");
    assert_eq!(inspect(&f, p)["directory_mode"], "activity");
    assert!(f
        .frames(p)
        .iter()
        .any(|v| v["op"] == "open_directory" && v["mode"] == "activity"));
    assert!(f
        .frames(p)
        .iter()
        .any(|v| v["op"] == "open_directory" && v["mode"] == "directory"));
}

#[test]
fn dynamic_identity_and_error_labels_keep_full_tooltips_without_layout_overflow() {
    for length in [40, 64] {
        let (f, p) = ui_fixture();
        let handle = "w".repeat(length);
        let hub = "h".repeat(40);
        let display_name = "W".repeat(length);
        let clean_error = "Long diagnostic with recovery context. "
            .repeat(10)
            .trim_end()
            .to_owned();
        let error = format!("INVALID_INPUT: {clean_error} (os error 13)");
        let mut cfg = settings();
        cfg["settings_hub"] = json!(hub);
        cfg["hubs"][0]["name"] = json!(hub);
        cfg["hubs"][0]["user"] = json!(handle);
        cfg["channels"][0]["display_name"] = json!(display_name);
        cfg["channels"][0]["display_label"] = json!(handle);
        cfg["channels"][0]["fields"][1]["value"] = json!(handle);
        cfg["channels"][0]["fields"][1]["configured"] = json!(true);
        cfg["channels"][0]["configured"] = json!(true);
        cfg["channels"][0]["status"] = json!("ready");
        for app in cfg["apps"].as_array_mut().unwrap() {
            app["display_name"] = json!(display_name);
            app["detail"] = json!(error);
            app["paths"] = json!([]);
        }
        let mut frame = state();
        frame["hubs"][0]["name"] = json!(hub);
        frame["hubs"][0]["user"] = json!(handle);
        frame["listeners"] = json!([]);
        frame["settings"] = cfg;
        frame["harnesses"][0]["display_name"] = json!(display_name);
        frame["available"] =
            json!([{"harness":"fixture","session_id":"s2","title":"Session","cwd":"/tmp"}]);
        send_ui_fixture(&f, p, frame.clone());
        control(&f, p, "toggle_available");
        // Check recoverability through the specific full-text tooltips below;
        // the renderer may fit or wrap more text as layout changes.
        let stress_inspect = || {
            let snapshot = inspect_unchecked(&f, p, None);
            for key in [
                "overlapping_siblings",
                "clipped_views",
                "low_contrast_labels",
                "jargon_leaks",
                "address_mismatches",
            ] {
                assert_eq!(snapshot[key], json!([]), "{length}-character stress: {key}");
            }
            snapshot
        };
        let tooltip = |snapshot: &Value, surface: &str, text: &str| {
            assert!(
                nodes(&snapshot[surface])
                    .iter()
                    .any(|n| n["text"] == text && n["tooltip"] == text),
                "Missing full text/tooltip on {surface}: {text}"
            );
        };
        stress_inspect();
        let mut active = listener();
        active["hub"] = json!(hub);
        frame["listeners"] = json!([active]);
        send_ui_fixture(&f, p, frame.clone());
        send_ui_fixture(&f, p, json!({"op":"error","error":error}));
        let s = stress_inspect();
        assert!(nodes(&s.menu("menu_error_row")["children"])
            .iter()
            .any(|n| n["text"] == clean_error && n["tooltip"] == ""));
        assert!(s.menu("switch_hub:personal:repo-abcdefghijkl").is_null());
        let pill = s.menu("menu_hub_picker").option(&hub);
        assert!(pill["tooltip"].as_str().unwrap().contains(&hub));
        assert!(pill["tooltip"].as_str().unwrap().contains("Connected"));
        control(&f, p, "open_settings");
        let s = stress_inspect();
        tooltip(&s, "settings_items", &display_name);
        let app_status = s.settings("settings_app_status:pi");
        assert_eq!(app_status["tooltip"], "0 active");
        assert_eq!(app_status["text"], "Connected · 0 active");
        control(&f, p, "settings_tab:channels");
        let s = stress_inspect();
        let title = s.settings("inbox_control_title");
        assert_eq!(title["text"], format!("Inbox · @{handle}"));
        assert_eq!(title["tooltip"], format!("Inbox · @{handle} on {hub}"));
        assert_eq!(title["accessibility_label"], title["tooltip"]);
        tooltip(&s, "settings_items", &display_name);
        assert_eq!(s.settings("channel_summary:channel")["text"], handle);
        let summary = s.settings("channel_summary:channel");
        assert_eq!(summary["tooltip"], handle);
        assert_eq!(
            s.settings("settings_channel_status:channel")["text"],
            "Connected"
        );
        control(&f, p, "edit_user_channel:channel");
        let expanded = stress_inspect();
        let title = expanded.settings("stratum_user_title:channel");
        assert_eq!(title["text"], format!("Personal Account (@{handle})"));
        assert_eq!(title["tooltip"], title["text"]);
        send_ui_fixture(&f, p, json!({"op":"error","error":error}));
        let s = stress_inspect();
        tooltip(&s, "settings_items", &clean_error);
        control(&f, p, "open_directory");
        // Echo the current real request without invoking the normal no-truncation
        // fixture inspector: this test deliberately keeps overflowing chrome visible.
        stress_inspect();
        let request = f
            .frames(p)
            .into_iter()
            .rev()
            .find(|a| matches!(a["op"].as_str(), Some("query_directory" | "open_directory")))
            .unwrap();
        let mut remote = peer("one");
        remote["hub"] = json!(hub);
        remote["scoped_id"] = json!(format!("{hub}:one"));
        remote["display_address"] = json!(format!(
            "{hub}:{}",
            remote["display_address"].as_str().unwrap()
        ));
        send_ui_fixture(
            &f,
            p,
            json!({"op":"directory","request_id":request["request_id"],"query":request["query"],"scope":request["scope"],"harness":request["harness"],"peers":[remote]}),
        );
        control(&f, p, &format!("msg_dir:{hub}:one"));
        f.send(
            p,
            json!({"op":"test_composer_input","value":"Keep this draft"}),
        );
        control(&f, p, "composer_send");
        stress_inspect();
        let submitted = f.frames_for(p, "send_signal").next().unwrap();
        send_ui_fixture(
            &f,
            p,
            json!({"op":"composer_result","ok":false,"committed":false,"outcome_unknown":false,"request_id":submitted["request_id"],"error":error}),
        );
        let s = stress_inspect();
        assert_eq!(s.directory("composer_input")["text"], "Keep this draft");
        assert_eq!(s.directory("composer_error")["tooltip"], clean_error);
        assert_eq!(s.directory("composer_error_details")["enabled"], true);
        control(&f, p, "composer_error_details");
        assert_eq!(
            stress_inspect().directory("details_text")["text"],
            clean_error
        );
        control(&f, p, "details_done");
        assert_eq!(
            stress_inspect().directory("composer_input")["text"],
            "Keep this draft"
        );
    }
}

#[test]
fn hub_popup_preserves_full_names_and_pairing_warning_wraps() {
    let (f, p) = ui_fixture();
    let wide = format!("{}{}", "m".repeat(15), "w".repeat(16));
    let max_length = "w".repeat(32);
    let names = [wide.as_str(), max_length.as_str()];
    let mut frame = state();
    let mut cfg = settings();
    for (index, name) in names.iter().enumerate() {
        frame["hubs"][index]["name"] = json!(name);
        cfg["hubs"][index]["name"] = json!(format!("{name}-working-group"));
    }
    frame["listeners"] = json!([]);
    frame["settings"] = cfg;
    send_ui_fixture(&f, p, frame);
    for name in names {
        pick(&f, p, "menu_hub_picker", name);
        let snapshot = inspect(&f, p);
        let picker = snapshot.menu("menu_hub_picker");
        assert!(snapshot.menu("header_subtitle").is_null());
        assert_eq!(picker["selected_id"], name);
        assert_eq!(picker["accessibility_role"], "AXPopUpButton");
        for name in names {
            let option = picker.option(name);
            assert_eq!(option["title"], name);
            assert!(option["tooltip"].as_str().unwrap().starts_with(name));
        }
    }
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:hubs");
    let settings_snapshot = inspect(&f, p);
    for name in names.map(|name| format!("{name}-working-group")) {
        let label = settings_snapshot.settings(&format!("settings_hub_name:{name}"));
        assert_eq!(label["tooltip"], name);
        assert!(label["label_measured_width"].as_f64() > label["label_width"].as_f64());
    }
    control(&f, p, "close_settings");
    let frame = state_with_settings(settings());
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");
    control(&f, p, "pair_channel:channel");
    inspect(&f, p);
    let pair = f.frames_for(p, "channel_pair").next_back().unwrap();
    f.send(p, json!({"op":"pair_code","hub":pair["hub"],"channel_id":"channel","request_id":pair["request_id"],"instruction":"Send the pairing command"}));
    control(&f, p, "close_settings");
    let warning = "Pairing started.\nThe provider accepted the pairing request.\nSettings could not refresh.\nOpen Settings again to see the latest status.";
    f.send(p, json!({"op":"settings","source_op":"channel_pair","hub":pair["hub"],"channel_id":"channel","request_id":pair["request_id"],"ok":true,"committed":true,"warning":warning}));
    let snapshot = inspect(&f, p);
    assert_eq!(snapshot["settings_open"], false);
    // The passive oracle may still inspect the closed Settings view tree;
    // presentation authority here is the open-state and menu advisory.
    let row = snapshot.menu("menu_error_row");
    assert!(
        row.is_object(),
        "A committed action advisory must reach the menu after Settings closes"
    );
    let label = nodes(&row["children"])
        .into_iter()
        .find(|child| child["text"] == warning)
        .unwrap();
    assert_eq!(label["wraps"], true);
    assert_eq!(label["diagnostic_tone"], "advisory");
    assert!(row["height"].as_f64().unwrap() > 36.0);
}

#[test]
fn status_button_toggles_transient_popover_and_native_key_loop() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    let click = || f.send(p, json!({"op":"test_status_click"}));
    let key = |character, key_code, modifiers| {
        f.send(p, json!({"op":"test_key_event","surface":"menu","character":character,"key_code":key_code,"modifiers":modifiers}));
        inspect(&f, p)
    };
    f.send(p, json!({"op":"test_status_click","deactivate":true}));
    let shown = inspect(&f, p);
    assert_eq!(shown["popover_shown"], true);
    assert_eq!(shown["popover_behavior"], 1);
    assert_eq!(shown["menu_responder"], "open_activity");
    assert_eq!(key("\t", 48, json!([]))["menu_responder"], "open_directory");
    assert_eq!(
        key("\t", 48, json!(["shift"]))["menu_responder"],
        "open_activity"
    );
    assert_eq!(key("\u{1b}", 53, json!([]))["popover_shown"], false);
    click();
    assert_eq!(inspect(&f, p)["popover_shown"], true);
    click();
    assert_eq!(inspect(&f, p)["popover_shown"], false);
    assert_eq!(f.frames_for(p, "open_menu").count(), 2);
    assert_eq!(f.frames_for(p, "close_menu").count(), 2);
    click();
    let inbox = key("2", 19, json!(["command"]));
    assert_eq!(inbox["directory_mode"], "activity");
    assert_eq!(inbox["popover_shown"], false);
    click();
    let directory = key("1", 18, json!(["command"]));
    assert_eq!(directory["directory_mode"], "directory");
    assert_eq!(directory["popover_shown"], false);
}

#[test]
fn menu_hub_shortcuts_reach_every_option_without_closing_the_menu_or_stealing_rename() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    send_ui_fixture(&f, p, frame.clone());
    f.send(p, json!({"op":"test_menu_open"}));
    let hubs = frame["hubs"].as_array_mut().unwrap();
    let template = hubs[1].clone();
    for index in 3..=8 {
        let mut hub = template.clone();
        hub["name"] = json!(format!("workspace-{index}"));
        hubs.push(hub);
    }
    let ids: Vec<_> = hubs
        .iter()
        .map(|hub| hub["name"].as_str().unwrap().to_owned())
        .collect();
    send_ui_fixture(&f, p, frame);
    let initial = inspect(&f, p);
    let track = initial.menu("menu_hub_picker");
    assert_eq!(track["selected_id"], ids[0]);
    assert_eq!(track["options"].as_array().unwrap().len(), ids.len());
    assert_eq!(track.option(&ids[7])["title"], ids[7]);

    let key = |character, key_code| {
        f.send(
            p,
            json!({"op":"test_key_event","surface":"menu","character":character,
                   "key_code":key_code,"modifiers":["command"]}),
        );
        inspect(&f, p) // Also checks clipped_views and address_mismatches.
    };
    let session = "personal:repo-abcdefghijkl";
    pick(&f, p, &format!("more:{session}"), "rename");
    let editing = inspect(&f, p);
    assert!(!editing.menu(&format!("rename_field:{session}")).is_null());
    assert_eq!(editing["popover_shown"], true);
    for (character, code) in [("[", 33), ("]", 30)] {
        let after = key(character, code);
        assert_eq!(after.menu("menu_hub_picker")["selected_id"], ids[0]);
        assert_eq!(
            after["rename_field_identity"],
            editing["rename_field_identity"]
        );
    }
    f.send(p, json!({"op":"test_menu_key","key":"escape"}));

    for id in &ids[1..] {
        let after = key("]", 30);
        let track = after.menu("menu_hub_picker");
        assert_eq!(track["selected_id"], *id);
        assert_eq!(track.option(id)["title"], *id);
        assert_eq!(after["popover_shown"], true);
    }
    let back = key("[", 33);
    let track = back.menu("menu_hub_picker");
    assert_eq!(track["selected_id"], ids[6]);
    assert_eq!(back["popover_shown"], true);
    assert_eq!(f.frames_for(p, "close_menu").count(), 0);
}

#[test]
fn attention_drawers_identify_the_hub_even_with_only_one_hub() {
    let (f, p) = ui_fixture();
    for (mode, status, detail) in [
        ("none", "disconnected", "Hub unavailable."),
        ("token", "disconnected", "Hub unavailable."),
        ("oidc", "auth_required", "Sign-in required"),
    ] {
        for multiple in [true, false] {
            let mut frame = state();
            frame["hubs"][0]["status"] = json!(status);
            frame["hubs"][0]["auth_mode"] = json!(mode);
            if !multiple {
                frame["hubs"].as_array_mut().unwrap().truncate(1);
            }
            send_ui_fixture(&f, p, frame);
            if multiple && inspect(&f, p).menu("menu_hub_picker")["selected_id"] != "personal" {
                pick(&f, p, "menu_hub_picker", "personal");
            }
            let expected = format!("personal · {detail}");
            for appearance in ["light", "dark"] {
                let snapshot = inspect_as(&f, p, Some(appearance));
                let drawer = snapshot.menu("drawer:personal");
                assert_eq!(drawer["hidden"], false);
                assert!(
                    nodes(&drawer["children"])
                        .iter()
                        .any(|node| node["text"] == expected),
                    "{expected}: {drawer}"
                );
                if status == "auth_required" && !snapshot.menu("header_subtitle").is_null() {
                    assert_eq!(snapshot.menu("header_subtitle")["text"], detail);
                }
            }
        }
    }
}

#[test]
fn fleet_host_labels_reserve_all_and_literal_suffixes() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    let hosts = [
        ("all", "aLl dEViCeS", "aLl dEViCeS (1)"),
        ("first", "laptop", "laptop (2)"),
        ("second", "laptop", "laptop (3)"),
        ("literal", "laptop (1)", "laptop (1)"),
    ];
    frame["listeners"] = json!([]);
    frame["remote_fleet_fixture"] = json!(hosts.map(|(id, name, _)| {
        let mut row = peer(id);
        row["host_id"] = json!(id);
        row["host_name"] = json!(name);
        row["is_self_principal"] = json!(true);
        row
    }));
    send_ui_fixture(&f, p, frame);
    let initial = inspect(&f, p);
    assert_eq!(
        initial.menu("fleet_device_picker").option("")["title"],
        "All Devices"
    );
    for (id, _, label) in hosts {
        let detail = format!("session_detail:{id}:personal:{id}");
        assert_eq!(
            initial.menu("fleet_device_picker").option(id)["title"],
            label
        );
        assert!(
            initial.menu(&detail).is_null(),
            "large fleets start with remotes folded"
        );
        pick(&f, p, "fleet_device_picker", id);
        let filtered = inspect(&f, p);
        assert_eq!(filtered.menu("fleet_device_picker")["selected_id"], id);
        assert!(filtered.menu(&detail)["text"]
            .as_str()
            .unwrap()
            .starts_with(label));
        assert_eq!(listening_header(&filtered), "LISTENING SESSIONS · 1");
    }
}

#[test]
fn fleet_device_filter_preserves_recency_while_tracking() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    let local = |id: &str, mode: &str, rank: Option<u32>| {
        let mut row = listener();
        row["listener_id"] = json!(format!("c_{id}"));
        row["session_id"] = json!(id);
        row["scoped_id"] = json!(format!("personal:{id}"));
        row["title"] = json!(id);
        row["listen_mode"] = json!(mode);
        row["mru_rank"] = json!(rank);
        row
    };
    let local_rows = [
        local("pin-a", "manual", Some(2)),
        local("pin-b", "manual", None),
        local("auto", "auto", Some(1)),
    ];
    frame["listeners"] = json!(local_rows);
    frame["remote_fleet_fixture"] = json!([("z", "Zeta"), ("a", "Alpha")].map(|(id, name)| {
        let mut row = peer(id);
        row["host_id"] = json!(id);
        row["host_name"] = json!(name);
        row["is_self_principal"] = json!(true);
        if id == "a" {
            row["availability"] = json!("DISCONNECTED_RETAINED");
        }
        row
    }));
    complete_fixture_fleet(&mut frame);
    send_ui_fixture(&f, p, frame.clone());
    f.send(p, json!({"op":"test_menu_open"}));
    let start = inspect(&f, p);
    let order = |snapshot: &Value, prefix: &str| {
        nodes(&snapshot["items"])
            .iter()
            .filter_map(|row| row["id"].as_str()?.strip_prefix(prefix).map(str::to_owned))
            .collect::<Vec<_>>()
    };
    let flat_order = order(&start, "session:");
    assert_eq!(flat_order.len(), 4);
    assert!(start.menu("session:a:personal:a").is_null());
    assert!(start.menu("session:z:personal:z").is_object());
    assert_eq!(
        start.menu("fleet_device_picker")["can_become_key_view"],
        true
    );
    let mut reached = false;
    for _ in 0..16 {
        f.send(
            p,
            json!({"op":"test_key_event","character":"\t","key_code":48,"surface":"menu"}),
        );
        if inspect_mounted(&f, p)["menu_responder"] == "fleet_device_picker" {
            reached = true;
            break;
        }
    }
    assert!(reached, "Tab never reached the Fleet device picker");
    assert_eq!(
        listening_header(&start),
        "LISTENING SESSIONS · 4 · 1 Offline"
    );
    // A count-only receipt must redraw the Hub summary without changing the device rows.
    frame["hubs"][0]["fleet_active_count"] = json!(6);
    frame["hubs"][0]["fleet_offline_count"] = json!(2);
    f.send(p, frame.clone());
    let counted = inspect(&f, p);
    assert_eq!(order(&counted, "session:"), flat_order);
    assert_eq!(
        listening_header(&counted),
        "LISTENING SESSIONS · 6 · 2 Offline"
    );
    assert_eq!(
        start.menu("fleet_device_picker").option("this-mac")["title"],
        "This Mac"
    );
    pick(&f, p, "fleet_device_picker", "a");
    let filtered = inspect(&f, p);
    assert_eq!(filtered.menu("fleet_device_picker")["selected_id"], "a");
    assert_eq!(order(&filtered, "session:"), ["a:personal:a"]);
    assert_eq!(
        listening_header(&filtered),
        "LISTENING SESSIONS · 0 · 1 Offline"
    );
    let offline = filtered.menu("session_detail:a:personal:a");
    assert!(offline["text"]
        .as_str()
        .unwrap()
        .starts_with("Alpha · Offline"));
    pick(&f, p, "fleet_device_picker", "this-mac");
    let filtered = inspect(&f, p);
    assert_eq!(
        order(&filtered, "session_title:personal:"),
        ["pin-a", "pin-b", "auto"]
    );
    frame["fleet"][0]["mru_rank"] = json!(3);
    frame["fleet"][1]["mru_rank"] = json!(2);
    frame["fleet"][1]["last_referenced_at_ms"] = json!(42);
    f.send(p, frame.clone());
    let held = inspect(&f, p);
    assert_eq!(held["rebuilds"], filtered["rebuilds"]);
    assert_eq!(
        order(&held, "session_title:personal:"),
        ["pin-a", "pin-b", "auto"]
    );
    frame["fleet"][1]["title"] = json!("New title");
    f.send(p, frame.clone());
    let live = inspect(&f, p);
    assert_eq!(
        live.menu("session_title:personal:pin-b")["text"],
        "New title"
    );
    assert_eq!(
        order(&live, "session_title:personal:"),
        ["pin-a", "pin-b", "auto"]
    );
    // Adding a warning above a hovered fleet action must not move the action.
    frame["hubs"][0]["auto_listen"] = json!(false);
    f.send(p, frame.clone());
    let hovered = "fleet_device_auto:this_mac";
    let live = inspect(&f, p);
    f.send(p, json!({"op":"test_hover","id":hovered,"hovered":true}));
    let tracking = inspect_mounted(&f, p);
    assert_eq!(tracking["popover_shown"], true);
    assert_eq!(tracking.menu(hovered)["hovered"], true);
    let mut warning = frame.clone();
    warning["hubs"][1]["status"] = json!("disconnected");
    warning["unread_count"] = json!(103);
    f.send(p, warning);
    let held = inspect(&f, p);
    assert_eq!(
        held.menu(hovered)["instance"],
        live.menu(hovered)["instance"]
    );
    assert!(held.menu("drawer:work").is_null());
    assert_eq!(held["button_title"], " 99+");
    assert_eq!(held.menu("activity_unread_badge")["text"], "99+");
    control(&f, p, hovered);
    let stale_click = inspect(&f, p);
    assert_eq!(
        f.frames_for(p, "set_auto_listen").count(),
        0,
        "Stale Auto-Listen control must not dispatch"
    );
    assert!(stale_click.menu("other_hub_attention:work").is_null());
    f.send(p, json!({"op":"test_hover_exit"}));
    let refreshed = inspect_mounted(&f, p);
    assert!(refreshed.menu("other_hub_attention:work").is_object());
    assert!(refreshed.menu("session:personal:pin-a").is_object());

    f.send(p, frame);
    f.send(p, json!({"op":"test_menu_close"}));
    f.send(p, json!({"op":"test_menu_open"}));
    assert_eq!(
        order(&inspect(&f, p), "session_title:personal:"),
        ["pin-b", "pin-a", "auto"]
    );
}

#[test]
fn hub_drawer_wraps_status_when_packed_actions_need_the_width() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    send_ui_fixture(&f, p, frame.clone());
    control(&f, p, "menu_hub_options");
    let short = inspect(&f, p);
    assert_eq!(short.menu("account_drawer:personal")["height"], 54);
    assert_eq!(short.menu("menu_account_status")["wraps"], true);
    assert_eq!(short.menu("login:personal")["text"], "Switch Account");
    let detail =
        "This Hub cannot reach its identity provider. Try again once the network is available.";
    frame["hubs"][0]["error"] = json!(detail);
    send_ui_fixture(&f, p, frame);
    let snapshot = inspect(&f, p);
    let status = snapshot.menu("hub_error:personal");
    assert_eq!(status["text"], format!("personal · {detail}"));
    assert_eq!(status["wraps"], true);
    assert!(snapshot.menu("drawer:personal")["height"].as_f64().unwrap() > 32.0);
}

#[test]
fn available_menu_counts_full_daemon_inventory_before_preview() {
    let remote = Fixture::new(json!({}));
    let (_, port) = remote.hub();
    let f = Fixture::new(json!({"default_hub":"local","hubs":{
        "local":{"url":"local://","auto_listen":false},
        "work":{"url":format!("http://127.0.0.1:{port}"),"auto_listen":false}
    }}));
    let caller = f.provider("delivered");
    let mut ui = ClosedLoop::new(&f);
    ui.send_command(json!({"op":"test_menu_open"}));
    let check = |ui: &mut ClosedLoop, total: usize| {
        let header = format!("AVAILABLE ON THIS MAC · {total}");
        let snapshot = ui.until(|s| s.menu("toggle_available")["text"] == header);
        let overflow = snapshot.menu("show_all_available");
        if total > 50 {
            assert_eq!(
                overflow["text"],
                format!("Browse in Directory… (up to 50 of {total})")
            );
        } else if total > 8 {
            assert_eq!(overflow["text"], format!("Show all {total} in Directory…"));
        } else {
            assert!(overflow.is_null());
        }
    };
    for total in [8, 50, 60, 0, 9] {
        let sessions: Vec<_> = (1..=total).map(|i| json!({"harness":"fixture","session_id":format!("session-{i}"),"title":format!("Review {i}"),"cwd":f.home})).collect();
        fs::write(f.state.join("plugins/fixture/options.json"), json!({"session_id":"session-1","status":"alive","outcome":"delivered","sessions":sessions}).to_string()).unwrap();
        f.action_ok(json!({"op":"refresh_available"}));
        check(&mut ui, total);
        if total == 8 {
            let mounted = ui.inspect();
            assert!(mounted.menu("available_scroll").is_null());
            assert_eq!(
                mounted.menu("toggle_group:fixture")["text"],
                "Fixture · 8 recent"
            );
        }
        if total >= 50 {
            let page = f.action_ok(json!({"op":"query_directory","hub":"local","query":"","scope":"all","harness":"all"}));
            assert_eq!(page["local_candidate_total"], total);
            assert_eq!(page["local_candidates"].as_array().unwrap().len(), 50);
            if total > 50 {
                ui.control("show_all_available");
                ui.until(|s| {
                    s["directory_hub"] == "local"
                        && s.directory("directory_summary")["text"]
                            .as_str()
                            .is_some_and(|text| text.ends_with(&format!(" · {total} on this Mac")))
                });
                ui.control("close_directory");
                ui.send_command(json!({"op":"test_menu_open"}));
            }
        }
        let frame = f.snapshot();
        assert_eq!(frame["available"].as_array().unwrap().len(), total.min(8));
        assert!(frame["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|h| h["available_count"] == total));
    }
    f.tool(
        "cito_listen",
        json!({"hub":"local","about":"Review"}),
        caller,
    );
    check(&mut ui, 8);
    ui.pick("menu_hub_picker", "work");
    check(&mut ui, 9);
}

#[test]
fn available_rows_share_the_popover_and_follow_hub_selection() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    frame["harnesses"].as_array_mut().unwrap().push(json!({
        "id":"second","display_name":"Second","sf_symbol":"terminal","tint":"blue","tier":"stable","order":1
    }));
    frame["available"] = json!([
        ("fixture", "personal", "work"),
        ("second", "work", "personal")
    ]
    .into_iter()
    .flat_map(|(harness, hub, other_hub)| (0..9).map(move |i| json!({
        "harness":harness,"session_id":format!("{hub}-{i}"),"title":format!("Review {i}"),
        "cwd":"/tmp","endpoint_pid":4242,"listening_hubs":[other_hub]
    })))
    .collect::<Vec<_>>());
    send_ui_fixture(&f, p, frame);
    f.send(p, json!({"op":"test_menu_open"}));
    control(&f, p, "toggle_available");

    let inspect_rows = |harness: &str, other_harness: &str| {
        let snapshot = inspect(&f, p);
        assert!(snapshot
            .menu(&format!("toggle_group:{harness}"))
            .is_object());
        assert!(snapshot
            .menu(&format!("toggle_group:{other_harness}"))
            .is_null());
        assert!(snapshot.menu("active_scroll").is_null());
        assert!(snapshot.menu("available_scroll").is_null());
        assert_eq!(
            snapshot.menu("toggle_available")["text"],
            "AVAILABLE ON THIS MAC · 9"
        );
        assert_eq!(
            snapshot.menu("show_all_available")["text"],
            "Show all 9 in Directory…"
        );
        let hub = if harness == "fixture" {
            "personal"
        } else {
            "work"
        };
        assert!(snapshot
            .menu(&format!("candidate:{harness}:{hub}-7"))
            .is_object());
        assert!(snapshot
            .menu(&format!("candidate:{harness}:{hub}-8"))
            .is_null());
    };
    // [DEFER_TO_CONSOLIDATE] Observe scroll offsets on the outer popover scroll view.
    inspect_rows("fixture", "second");
    pick(&f, p, "menu_hub_picker", "work");
    inspect_rows("second", "fixture");
    pick(&f, p, "menu_hub_picker", "personal");
    inspect_rows("fixture", "second");
}

#[test]
fn appkit_available_scroll_hub_selector_and_noop_state_diff() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    frame["hubs"][1]["action_authority"] = json!({"hub":"work","instance":"displayed","epoch":3,"endpoint":"https://example.com","principal_id":"none#alice","auth_mode":"none"});
    frame["hubs"][1]["auto_listen"] = json!(false);
    frame["available"]=json!((0..5).map(|i|json!({"harness":"fixture","session_id":format!("candidate-{i}"),"title":format!("Candidate {i}"),"cwd":if i == 1 { "~/Documents/A-very-long-ancestor/Projects/service" } else if i == 2 { "~/Documents/Projects/VeryLongParentDirectory/project-directory-with-long-name" } else if i == 3 { "/srv/Documents/A-very-long-ancestor/Projects/service" } else if i == 4 { "/srv/Documents/Projects/VeryLongParentDirectory/project-directory-with-long-name" } else { "/tmp/work" },"branch":"main","endpoint_pid":4242,"listening_hubs":["personal"]})).collect::<Vec<_>>());
    send_ui_fixture(&f, p, frame.clone());
    assert_eq!(
        inspect(&f, p).menu("toggle_available")["text"],
        "AVAILABLE ON THIS MAC · 0"
    );
    pick(&f, p, "menu_hub_picker", "work");
    let expanded = inspect(&f, p);
    assert_eq!(expanded.menu("available_header")["height"], 40);
    assert_eq!(
        expanded.menu("toggle_available")["text"],
        "AVAILABLE ON THIS MAC · 5"
    );
    assert_eq!(expanded.menu("toggle_available")["symbol"], "chevron.down");
    assert!(expanded.menu("empty_listen_guidance").is_object());
    assert!(expanded.menu("empty_open_setup").is_null());
    assert!(expanded.menu("available_scroll").is_null());
    for id in ["toggle_group:fixture", "listen:fixture:candidate-0"] {
        assert!(expanded.menu(id).is_object(), "{id}");
    }
    let s = expanded;
    let action = s.menu("listen:fixture:candidate-0");
    assert_eq!(
        action["x"].as_f64().unwrap() + action["width"].as_f64().unwrap(),
        328.0
    );
    let candidate = s.menu("candidate:fixture:candidate-0");
    assert_eq!(candidate["height"], 44);
    let title = s.menu("candidate_title:fixture:candidate-0");
    let path = s.menu("candidate_cwd:fixture:candidate-0");
    assert_eq!(title["width"], 205);
    assert_eq!(title["x"], 46);
    assert_eq!(path["width"], title["width"]);
    assert_eq!(path["x"], 46);
    assert_eq!(title["font_size"], 13);
    assert_eq!(path["font_size"], 11);
    assert_eq!(
        title["y"].as_f64().unwrap()
            - path["y"].as_f64().unwrap()
            - path["height"].as_f64().unwrap(),
        4.0
    );
    assert_eq!(path["text"], "/tmp/work · main");
    assert_eq!(
        s.menu("candidate_cwd:fixture:candidate-1")["text"],
        "~/Documents/A-very-long-ancestor/Projects/service · main"
    );
    let leaf = s.menu("candidate_cwd:fixture:candidate-2");
    assert_eq!(leaf["truncates_tail"], false);
    assert!(leaf["label_measured_width"].as_f64().unwrap() > leaf["label_width"].as_f64().unwrap());
    assert_eq!(
        leaf["tooltip"],
        "~/Documents/Projects/VeryLongParentDirectory/project-directory-with-long-name · main"
    );
    assert_eq!(
        s.menu("candidate_cwd:fixture:candidate-3")["text"],
        "/srv/Documents/A-very-long-ancestor/Projects/service · main"
    );
    assert_eq!(
        s.menu("candidate_cwd:fixture:candidate-4")["text"],
        "/srv/Documents/Projects/VeryLongParentDirectory/project-directory-with-long-name · main"
    );
    assert_eq!(s["count"], 0);
    assert!(s.menu("header_subtitle").is_null());
    assert_eq!(listening_header(&s), "LISTENING SESSIONS");
    assert_eq!(s["available_count"], 5);
    assert_eq!(s.menu("menu_hub_picker").option("work")["title"], "work");
    assert!(s.menu("toggle_auto_listen").is_null());
    let auto = s.menu("fleet_device_auto:this_mac");
    assert_eq!(auto["text"], "Auto: Off");
    assert_eq!(auto["can_become_key_view"], true);
    control(&f, p, "fleet_device_auto:this_mac");
    assert_eq!(
        inspect(&f, p).menu("fleet_device_auto:this_mac")["text"],
        "Auto: Off"
    );
    wait(|| {
        f.frames(p)
            .iter()
            .any(|v| v["op"] == "set_auto_listen" && v["hub"] == "work" && v["enabled"] == true)
    });
    control(&f, p, "listen:fixture:candidate-0");
    wait(|| {
        f.frames(p).iter().any(|v| {
            v["op"] == "listen_session" && v["hub"] == "work" && v["session_id"] == "candidate-0"
        })
    });
    assert_eq!(
        latest(&f, p, "listen_session")["expected_authority"],
        frame["hubs"][1]["action_authority"]
    );
    for appearance in ["dark", "light"] {
        let picker = inspect_as(&f, p, Some(appearance)).menu("menu_hub_picker");
        assert_eq!(picker["kind"], "popup");
        assert_eq!(picker["selected_id"], "work");
    }
    pick(&f, p, "menu_hub_picker", "personal");
    control(&f, p, "toggle_available");
    assert!(!inspect(&f, p).menu("available_empty_target").is_null());
    control(&f, p, "toggle_available");
    f.send(
        p,
        json!({"op":"error","source_op":"hub_action","error":"OIDC cancelled"}),
    );
    let before = inspect(&f, p)["rebuilds"].as_u64().unwrap();
    // An unrelated error must not settle Listen or force an unchanged state to redraw.
    send_ui_fixture(&f, p, frame.clone());
    let after = inspect(&f, p)["rebuilds"].as_u64().unwrap();
    assert_eq!(after, before);
    // The next identical state is also idle.
    let before = json!(after);
    send_ui_fixture(&f, p, frame.clone());
    assert_eq!(inspect(&f, p)["rebuilds"], before);
    assert!(inspect(&f, p)
        .menu("switch_hub:personal:repo-abcdefghijkl")
        .is_null());
    pick(&f, p, "menu_hub_picker", "work");
    assert!(inspect(&f, p)
        .menu("session:personal:repo-abcdefghijkl")
        .is_null());
    let original_available = frame["available"].clone();
    let available = inspect(&f, p);
    assert!(available.menu("auto_listen_reload_status").is_null());
    let auto_before = available.menu("fleet_device_auto:this_mac");
    assert_eq!(auto_before["text"], "Auto: Off");
    // The auto-expanded inventory and the Auto-Listen notice agree on reload blockers.
    frame["hubs"][1]["auto_listen"] = json!(true);
    frame["available"] = json!([
        {"harness":"fixture","session_id":"reload","title":"Reload","cwd":"/tmp","endpoint_pid":4242,"needs_reload":true,"reload_command":"/refresh"}
    ]);
    send_ui_fixture(&f, p, frame.clone());
    for appearance in ["light", "dark"] {
        let s = inspect_as(&f, p, Some(appearance));
        let toggle = s.menu("toggle_available");
        let auto_after = s.menu("fleet_device_auto:this_mac");
        assert_eq!(toggle["symbol"], "chevron.down");
        assert_eq!(auto_after["text"], "Auto: On");
        assert_eq!(auto_after["width"], auto_before["width"]);
        assert_eq!(auto_after["x"], auto_before["x"]);
        assert!(
            auto_after["label_measured_width"].as_f64().unwrap()
                <= auto_after["label_width"].as_f64().unwrap()
        );
        assert!(
            toggle["label_measured_width"].as_f64().unwrap()
                <= toggle["label_width"].as_f64().unwrap()
        );
        assert_eq!(s["clipped_views"], json!([]), "{appearance}");
        assert_eq!(s["overlapping_siblings"], json!([]), "{appearance}");
        assert_eq!(s.menu("reload:fixture:reload")["text"], "/refresh");
        let banner = s.menu("auto_listen_reload_status");
        assert_eq!(banner["hidden"], false);
        assert!(nodes(&banner["children"]).iter().any(
            |n| n["text"] == "Run /refresh in 1 session to finish connecting with Auto-Listen."
        ));
    }
    control(&f, p, "toggle_available");
    let expanded = inspect(&f, p);
    assert_eq!(expanded.menu("reload:fixture:reload")["text"], "/refresh");
    assert!(expanded.menu("auto_listen_reload_status").is_object());
    assert!(expanded.menu("available_scroll").is_null());
    frame["available"] = json!([
        {"harness":"fixture","session_id":"recent","title":"History","cwd":"/tmp"}
    ]);
    send_ui_fixture(&f, p, frame.clone());
    let s = inspect(&f, p);
    assert!(s.menu("auto_listen_reload_status").is_null());
    assert_eq!(s.menu("toggle_group:fixture")["symbol"], "chevron.down");
    assert_eq!(s.menu("toggle_group:fixture")["text"], "Fixture · 1 recent");
    assert_eq!(s.menu("toggle_group:fixture")["tooltip"], "");
    let recent = s.menu("listen:fixture:recent");
    assert_eq!(recent["enabled"], false);
    assert_eq!(recent["tooltip"], "Open this session to listen");
    control(&f, p, "listen:fixture:recent");
    inspect(&f, p);
    assert!(!f
        .frames_for(p, "listen_session")
        .any(|frame| frame["session_id"] == "recent"));
    frame["unread_count"] = json!(1);
    send_ui_fixture(&f, p, frame.clone());
    assert!(!inspect(&f, p).menu("candidate:fixture:recent").is_null());
    frame["available"] = json!([]);
    send_ui_fixture(&f, p, frame.clone());
    assert!(inspect(&f, p).menu("available_empty_target").is_null());
    // The sole enabled Hub can differ from the configured default. Listen must
    // still carry the selected network rather than relying on daemon fallback.
    frame["hubs"] = json!([hubs()[1].clone()]);
    frame["available"] = original_available;
    frame["listeners"] = json!([]);
    send_ui_fixture(&f, p, frame.clone());
    inspect(&f, p);
    control(&f, p, "listen:fixture:candidate-1");
    wait(|| {
        f.frames(p).iter().any(|v| {
            v["op"] == "listen_session" && v["hub"] == "work" && v["session_id"] == "candidate-1"
        })
    });
    // No enabled networks leaves discovery visible, but cannot issue a Listen.
    frame["hubs"] = json!([]);
    send_ui_fixture(&f, p, frame);
    inspect(&f, p);
    control(&f, p, "listen:fixture:candidate-2");
    inspect(&f, p);
    assert!(!f
        .frames(p)
        .iter()
        .any(|v| { v["op"] == "listen_session" && v["session_id"] == "candidate-2" }));
}
#[test]
fn auto_listen_reload_notice_uses_full_count_for_the_selected_hub() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    for (hub, count) in frame["hubs"].as_array_mut().unwrap().iter_mut().zip([9, 3]) {
        hub["auto_listen"] = json!(true);
        hub["needs_reload_count"] = json!(count);
    }
    frame["harnesses"][0]["reload_command"] = json!("/restart");
    // Even without the projected count, all eligible candidates contribute.
    frame["available"] = json!((0..9).map(|i| json!({"harness":"fixture","session_id":format!("session-{i}"),"title":"Pending","cwd":"/tmp","needs_reload":true})).collect::<Vec<_>>());
    let caption = |snapshot: &Value| {
        snapshot.menu("auto_listen_reload_status")["children"][0]["text"].clone()
    };
    send_ui_fixture(&f, p, frame.clone());
    assert_eq!(
        caption(&inspect(&f, p)),
        "Run /restart in 9 sessions to finish connecting with Auto-Listen."
    );
    pick(&f, p, "menu_hub_picker", "work");
    assert_eq!(
        caption(&inspect(&f, p)),
        "Reload 3 sessions to finish connecting with Auto-Listen."
    );
    frame["hubs"][1]["needs_reload_count"] = json!(0);
    send_ui_fixture(&f, p, frame.clone());
    assert!(inspect(&f, p).menu("auto_listen_reload_status").is_null());
    frame["hubs"][1]["needs_reload_count"] = Value::Null;
    send_ui_fixture(&f, p, frame.clone());
    assert_eq!(
        caption(&inspect(&f, p)),
        "Run /restart in 9 sessions to finish connecting with Auto-Listen."
    );
    frame["available"][8]["reload_command"] = json!("/refresh");
    send_ui_fixture(&f, p, frame.clone());
    assert_eq!(
        caption(&inspect(&f, p)),
        "Reload 9 sessions to finish connecting with Auto-Listen."
    );
    for status in ["connecting", "disconnected", "auth_required"] {
        frame["hubs"][1]["status"] = json!(status);
        send_ui_fixture(&f, p, frame.clone());
        assert!(inspect(&f, p).menu("auto_listen_reload_status").is_null());
    }
}

#[test]
fn available_preview_interleaves_after_scoping_and_routes_empty_channels_to_that_hub() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    frame["listeners"] = json!([]);
    frame["available"] = json!((0..9).map(|i| json!({
        "harness":"fixture","session_id":format!("session-{i}"),"title":"Review","cwd":"/tmp","endpoint_pid":42,
        "listening_hubs":if i == 0 { json!(["work"]) } else { json!([]) }
    })).collect::<Vec<_>>());
    frame["available"].as_array_mut().unwrap().push(json!({
        "harness":"second","session_id":"second","title":"Test","cwd":"/tmp","endpoint_pid":43
    }));
    send_ui_fixture(&f, p, frame.clone());
    pick(&f, p, "menu_hub_picker", "work");
    control(&f, p, "toggle_available");
    let preview = inspect(&f, p);
    assert!(preview.menu("candidate:fixture:session-0").is_null());
    assert!(preview.menu("candidate:fixture:session-7").is_object());
    assert!(preview.menu("candidate:fixture:session-8").is_null());
    assert!(preview.menu("candidate:second:second").is_object());
    assert_eq!(preview.menu("listen:fixture:session-1")["enabled"], true);
    frame["hubs"][1]["status"] = json!("disconnected");
    send_ui_fixture(&f, p, frame.clone());
    assert_eq!(
        inspect(&f, p).menu("listen:fixture:session-1")["enabled"],
        false
    );
    frame["available"] = json!([]);
    send_ui_fixture(&f, p, frame);
    control(&f, p, "empty_open_channels");
    inspect(&f, p);
    assert_eq!(latest(&f, p, "open_settings")["hub"], "work");
}

#[test]
fn badge_artwork_uses_projected_icon_path() {
    let (f, p) = ui_fixture();
    let icon = f.home.join("custom plugins/fixture/icon.png");
    fs::create_dir_all(icon.parent().unwrap()).unwrap();
    fs::copy(root().join("site/apple-touch-icon.png"), &icon).unwrap();
    let mut frame = state();
    frame["harnesses"][0]["icon_path"] = json!(icon);
    send_ui_fixture(&f, p, frame);
    let snapshot = inspect(&f, p);
    assert!(!snapshot.menu("plugin_icon:fixture").is_null());
    assert!(snapshot.menu("plugin_symbol:fixture").is_null());
}

#[test]
fn appkit_card_tree_geometry_icon_hover_copy_and_multi_hub_identity() {
    let (f, p) = ui_fixture();
    let icon = f.home.join("fixture/icon.png");
    fs::create_dir_all(icon.parent().unwrap()).unwrap();
    fs::copy(root().join("site/apple-touch-icon.png"), &icon).unwrap();
    let mut initial = state();
    initial["harnesses"][0]["icon_path"] = json!(icon);
    let mut other_network = peer("work-peer");
    other_network["hub"] = json!("work");
    other_network["scoped_id"] = json!("work:work-peer");
    other_network["display_address"] = json!("work:bob/fixture#1234");
    other_network["is_self_principal"] = json!(true);
    let mut remote = peer("remote");
    remote["is_self_principal"] = json!(true);
    initial["remote_fleet_fixture"] = json!([remote, other_network]);
    initial["available"] = json!([{"harness":"fixture","session_id":"candidate","title":"alice","cwd":"/tmp","endpoint_pid":4242}]);
    send_ui_fixture(&f, p, initial);
    let flat = inspect(&f, p);
    assert!(flat.menu("toggle_fleet_host:remote").is_null());
    assert!(flat.menu("session:remote:personal:remote").is_object());
    pick(&f, p, "fleet_device_picker", "this-mac");
    assert!(inspect(&f, p)
        .menu("session:remote:personal:remote")
        .is_null());
    pick(&f, p, "fleet_device_picker", "");
    control(&f, p, "toggle_available");
    let s = inspect(&f, p);
    assert_eq!(s["count"], 1);
    assert!(s.menu("session:remote:work:work-peer").is_null());
    assert!(!s.menu("session:remote:personal:remote").is_null());
    assert_eq!(s["icon_template"], true);
    assert_eq!(s["icon_width"], 20);
    assert_eq!(s["button_title"], "");
    let candidate = s.menu("candidate_title:fixture:candidate");
    assert_eq!(candidate["text"], "Fixture");
    assert_eq!(candidate["tooltip"], "");
    assert_eq!(s.menu("candidate_cwd:fixture:candidate")["tooltip"], "");
    assert_eq!(
        s.menu("listen:fixture:candidate")["tooltip"],
        "Start listening in Fixture"
    );
    control(&f, p, "listen:fixture:candidate");
    let listen = latest(&f, p, "listen_session");
    assert_eq!(listen["harness"], "fixture");
    assert_eq!(listen["session_id"], "candidate");
    assert!(
        listen.get("title").is_none(),
        "Listen cannot author a title"
    );
    initial = state();
    initial["source_op"] = json!("listen_session");
    initial["ok"] = json!(true);
    initial["committed"] = json!(true);
    initial["request_id"] = listen["request_id"].clone();
    initial["available"] = json!([{"harness":"fixture","session_id":"candidate","title":"alice","custom_title":true,"cwd":"/tmp","endpoint_pid":4242}]);
    send_ui_fixture(&f, p, initial);
    let custom = inspect(&f, p);
    assert_eq!(
        custom.menu("candidate_title:fixture:candidate")["text"],
        "alice"
    );
    control(&f, p, "listen:fixture:candidate");
    let custom_listen = latest(&f, p, "listen_session");
    assert_ne!(custom_listen["request_id"], listen["request_id"]);
    assert_eq!(custom_listen["session_id"], "candidate");
    assert!(
        custom_listen.get("title").is_none(),
        "Custom titles are also display-only"
    );
    assert!(s["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|v| v["width"] == 340));
    assert_eq!(s.menu("plugin_icon:fixture")["tint"], json!([]));
    assert_eq!(s.menu("header")["height"], 40);
    assert_eq!(s.menu("footer")["height"], 36);
    assert!(s.menu("account_drawer:personal").is_null());
    control(&f, p, "menu_hub_options");
    assert_eq!(
        inspect(&f, p).menu("account_drawer:personal")["hidden"],
        false,
        "The selected healthy Hub must expose its account drawer"
    );
    control(&f, p, "menu_hub_options");
    assert!(inspect(&f, p).menu("account_drawer:personal").is_null());
    f.send(p, json!({"op":"test_menu_open"}));
    f.send(
        p,
        json!({"op":"test_control","id":"more:personal:repo-abcdefghijkl","focus_only":true}),
    );
    assert_eq!(
        inspect(&f, p)["menu_responder"],
        "more:personal:repo-abcdefghijkl"
    );
    pick(&f, p, "more:personal:repo-abcdefghijkl", "copy");
    let copied = inspect(&f, p);
    assert_eq!(copied["clipboard"], "alice/fixture#abcd");
    assert_eq!(copied["truncated_labels"], json!([]));
    for appearance in ["dark", "light"] {
        f.send(p, json!({"op":"test_appearance","appearance":appearance}));
        f.send(p, json!({"op":"test_menu_open"}));
        f.send(p, json!({"op":"test_hover","id":"quit","hovered":true}));
        let s = inspect(&f, p);
        assert_eq!(s.menu("quit")["hovered"], true);
        f.send(p, json!({"op":"test_menu_close"}));
        assert!(nodes(&inspect(&f, p)["items"])
            .iter()
            .all(|v| v["hovered"] != true));
    }
    let mut next = state();
    next["hubs"][1]["status"] = json!("disconnected");
    let mut second = listener();
    second["hub"] = json!("work");
    second["scoped_id"] = json!("work:repo-workabcdefgh");
    second["listener_id"] = json!("c_workabcdefgh");
    second["display_address"] = json!("work:alice/fixture#abcd");
    next["listeners"] = json!([listener(), second]);
    f.send(p, json!({"op":"test_menu_open"}));
    let local_overflow = "more:personal:repo-abcdefghijkl";
    pick(&f, p, local_overflow, "copy");
    let before_rebuild = inspect(&f, p);
    send_ui_fixture(&f, p, next.clone());
    let s = inspect(&f, p);
    assert_ne!(
        s.menu(local_overflow)["instance"],
        before_rebuild.menu(local_overflow)["instance"]
    );
    assert_eq!(s["clipboard"], "alice/fixture#abcd");
    assert_eq!(s["count"], 1);
    assert!(s.menu("session:work:repo-workabcdefgh").is_null());
    assert!(!s.menu("session:personal:repo-abcdefghijkl").is_null());
    pick(&f, p, "menu_hub_picker", "work");
    let switched = inspect(&f, p);
    assert!(!switched.menu("session:work:repo-workabcdefgh").is_null());
    assert!(switched
        .menu("session:personal:repo-abcdefghijkl")
        .is_null());
    let scope_id = "more:work:repo-workabcdefgh";
    pick(&f, p, scope_id, "copy");
    assert_eq!(inspect(&f, p)["clipboard"], "work:alice/fixture#abcd");
    pick(&f, p, "menu_hub_picker", "personal");
    assert!(!inspect(&f, p)
        .menu("session:personal:repo-abcdefghijkl")
        .is_null());
    pick(&f, p, local_overflow, "copy");
    assert_eq!(inspect(&f, p)["clipboard"], "alice/fixture#abcd");
    next["hubs"][1]["supports_workspace_scope"] = json!(false);
    next["listeners"][1]["can_set_scope"] = json!(false);
    send_ui_fixture(&f, p, next.clone());
    pick(&f, p, "menu_hub_picker", "work");
    assert!(!inspect(&f, p)
        .menu("session:work:repo-workabcdefgh")
        .is_null());
    let actions = inspect(&f, p).menu(scope_id);
    assert!(
        actions.option("Visibility").is_null(),
        "Personal networks hide redundant visibility controls"
    );
    let pause = actions.option("stop");
    assert_eq!(pause["title"], "Stop");
    assert_eq!(
        pause["tooltip"],
        "Stop only this session and keep it stopped. Auto-Listen on work stays unchanged."
    );
    next["hubs"][1]["auth_mode"] = json!("token");
    send_ui_fixture(&f, p, next.clone());
    assert!(inspect(&f, p).menu(scope_id).option("Visibility").is_null());
    let mut other = next["listeners"][1].clone();
    other["user"] = json!("bob");
    other["listener_id"] = json!("c_other");
    other["scoped_id"] = json!("work:other");
    next["listeners"].as_array_mut().unwrap().push(other);
    send_ui_fixture(&f, p, next.clone());
    assert!(
        inspect(&f, p).menu(scope_id).option("Visibility").is_null(),
        "Other users cannot grant a Hub capability"
    );
    next["listeners"].as_array_mut().unwrap().pop();
    next["hubs"][1]["auth_mode"] = json!("oidc");
    next["hubs"][1]["supports_workspace_scope"] = json!(true);
    next["listeners"][1]["can_set_scope"] = json!(true);
    send_ui_fixture(&f, p, next.clone());
    let before = inspect(&f, p).menu(scope_id);
    assert_eq!(before["kind"], "popup");
    assert!(before["tooltip"]
        .as_str()
        .unwrap()
        .ends_with("Visibility: Only Me"));
    assert_eq!(before.option("Visibility")["title"], "Visibility");
    // [DEFER_TO_CONSOLIDATE] Invoke Only Me / Everyone inside the native submenu.
    next["listeners"][1]["scope"] = json!("workspace");
    send_ui_fixture(&f, p, next.clone());
    let shared = inspect(&f, p).menu(scope_id);
    assert!(shared["tooltip"]
        .as_str()
        .unwrap()
        .ends_with("Visibility: Everyone"));
    assert_eq!(shared["text"], "…");
    assert_eq!(shared["width"], before["width"]);
    assert_eq!(shared["x"], before["x"]);
    pick(&f, p, scope_id, "rename");
    assert!(!inspect(&f, p)
        .menu("rename_field:work:repo-workabcdefgh")
        .is_null());
    f.send(p, json!({"op":"test_settings_input","id":"rename_field:work:repo-workabcdefgh","value":"Backend API"}));
    f.send(p, json!({"op":"test_menu_key","key":"escape"}));
    assert!(inspect(&f, p)
        .menu("rename_field:work:repo-workabcdefgh")
        .is_null());
    pick(&f, p, scope_id, "rename");
    let field = "rename_field:work:repo-workabcdefgh";
    f.send(p, json!({"op":"test_focus_field","id":field}));
    f.send(
        p,
        json!({"op":"test_editor_marked","surface":"menu","value":"編集中"}),
    );
    let editing = inspect(&f, p);
    assert_eq!(editing["field_editors"][0]["attached"], true);
    assert_eq!(editing["field_editors"][0]["marked"], true);
    let mut sibling = next["listeners"][1].clone();
    sibling["listener_id"] = json!("c_sibling");
    sibling["session_id"] = json!("sibling");
    sibling["scoped_id"] = json!("work:sibling");
    next["listeners"].as_array_mut().unwrap().push(sibling);
    next["available"] = json!([{"harness":"fixture","session_id":"rename-candidate","title":"Other session","cwd":"/tmp","endpoint_pid":4242}]);
    next["unread_count"] = json!(1);
    send_ui_fixture(&f, p, next);
    let refreshed = inspect(&f, p);
    assert_eq!(refreshed.menu("activity_unread_badge")["text"], "1");
    // AppKit may close its automatic undo group between command deliveries.
    for property in [
        "id",
        "instance",
        "attached",
        "marked",
        "selection_location",
        "selection_length",
        "can_undo",
    ] {
        assert_eq!(
            refreshed["field_editors"][0][property], editing["field_editors"][0][property],
            "{property}"
        );
    }
    assert_eq!(
        refreshed["rename_field_identity"], editing["rename_field_identity"],
        "A background refresh must retain the native rename field and its editor"
    );
    for (toggle, row) in [
        ("toggle_available", "group:fixture"),
        ("toggle_group:fixture", "candidate:fixture:rename-candidate"),
    ] {
        let visible_before = inspect(&f, p).menu(row).is_object();
        for visible in [!visible_before, visible_before] {
            control(&f, p, toggle);
            let toggled = inspect(&f, p);
            assert_eq!(toggled.menu(row).is_object(), visible, "{toggle}");
            assert_eq!(
                toggled["rename_field_identity"], editing["rename_field_identity"],
                "{toggle}"
            );
            for property in [
                "instance",
                "attached",
                "marked",
                "selection_location",
                "selection_length",
            ] {
                assert_eq!(
                    toggled["field_editors"][0][property], editing["field_editors"][0][property],
                    "{toggle}: {property}"
                );
            }
        }
        if toggle == "toggle_available" && !visible_before {
            control(&f, p, toggle);
        }
    }
    f.send(
        p,
        json!({"op":"test_settings_input","id":field,"value":"Backend API","via_editor":true}),
    );
    assert_eq!(inspect(&f, p)["field_editors"][0]["marked"], false);
    f.send(p, json!({"op":"test_menu_key","key":"return"}));
    wait(|| f.frames_for(p, "rename_session").next().is_some());
    let renamed = f.frames_for(p, "rename_session").next().unwrap();
    assert_eq!(renamed["harness"], "fixture");
    assert_eq!(renamed["session_id"], "s1");
    assert_eq!(renamed["title"], "Backend API");
    let after = inspect(&f, p);
    assert!(after.menu("rename_field:work:repo-workabcdefgh").is_null());
    assert_eq!(after["overlapping_siblings"], json!([]));
    pick(&f, p, scope_id, "stop");
    wait(|| f.frames_for(p, "unlisten_session").next().is_some());
    let stop = f.frames_for(p, "unlisten_session").next().unwrap();
    assert_eq!(stop["session_id"], "s1");
    assert_eq!(stop["hub"], "work");

    let mut human = listener();
    human["hub"] = json!("local");
    human["harness"] = json!("human");
    human["session_id"] = json!("default");
    human["listener_id"] = json!("human:default");
    human["public_id"] = json!("human:default");
    human["scoped_id"] = json!("local:human:default");
    human["title"] = json!("Human");
    human["user"] = json!("a");
    human["display_address"] = json!("@a");
    let mut short_addresses = state();
    short_addresses["hubs"] =
        json!([{"name":"local","status":"connected","auth_mode":"none","user":"a"}]);
    short_addresses["listeners"] = json!([human]);
    short_addresses["settings"] = settings();
    short_addresses["settings"]["hubs"][0]["name"] = json!("local");
    send_ui_fixture(&f, p, short_addresses);
    assert!(inspect(&f, p).menu("session:local:human:default").is_null());
    control(&f, p, "open_directory");
    let mut person = peer("human:default");
    person["hub"] = json!("local");
    person["scoped_id"] = json!("local:human:default");
    person["user"] = json!("a");
    person["harness"] = json!("human");
    person["display_address"] = json!("@a");
    send_fixture(&f, p, json!({"op":"directory","peers":[person]}));
    let before = inspect(&f, p);
    let id = "copy_dir:local:human:default";
    assert_eq!(before.directory(id)["text"], "@a");
    for appearance in ["light", "dark"] {
        control(&f, p, id);
        let copied = inspect_as(&f, p, Some(appearance));
        assert_eq!(copied["clipboard"], "@a");
        assert_eq!(copied.directory(id)["text"], "✓ Copied");
        assert_eq!(copied.directory(id)["width"], before.directory(id)["width"]);
        assert_eq!(copied["clipped_views"], json!([]));
        assert_eq!(copied["truncated_labels"], json!([]));
    }
    f.send(p, json!({"op":"test_directory_key","key":"escape"}));
    send_fixture(&f, p, json!({"op":"directory","peers":[]}));
    inspect(&f, p);
    // Isolate the address projection while keeping unrelated identity captions short.
    let full = format!("work:{}/fixture#abcd", "a".repeat(64));
    let mut long = listener();
    long["hub"] = json!("work");
    long["scoped_id"] = json!("work:long");
    long["display_address"] = json!(full);
    long["title"] = json!("Review");
    let mut remote = peer("long-remote");
    remote["hub"] = json!("work");
    remote["scoped_id"] = json!("work:long-remote");
    remote["display_address"] = json!(full);
    remote["is_self_principal"] = json!(true);
    let mut addresses = state_with_settings(settings());
    addresses["listeners"] = json!([long]);
    addresses["remote_fleet_fixture"] = json!([remote.clone()]);
    send_ui_fixture(&f, p, addresses);
    pick(&f, p, "menu_hub_picker", "work");
    render_png(&f, p, "menu", "r2_long_address_menu.png");
    for id in ["more:work:long", "more:remote:work:long-remote"] {
        let overflow = inspect(&f, p).menu(id);
        assert!(overflow["width"].as_f64().unwrap() <= 80.0, "{overflow}");
        assert_eq!(overflow.option("copy")["tooltip"], full);
        pick(&f, p, id, "copy");
        assert_eq!(inspect(&f, p)["clipboard"], full);
    }
    control(&f, p, "open_directory");
    send_fixture(&f, p, json!({"op":"directory","peers":[remote]}));
    for appearance in ["light", "dark"] {
        let s = inspect_as(&f, p, Some(appearance));
        let chip = s.directory("copy_dir:work:long-remote");
        let shown = chip["text"].as_str().unwrap();
        assert!(shown.contains('…') && shown.starts_with("work:") && shown.ends_with("#abcd"));
        assert_eq!(chip["tooltip"], full);
        assert!(
            chip["label_measured_width"].as_f64().unwrap() <= chip["label_width"].as_f64().unwrap()
        );
        render_png_as(
            &f,
            p,
            "directory",
            &format!("r2_long_address_directory_{appearance}.png"),
            Some(appearance),
        );
    }
    control(&f, p, "copy_dir:work:long-remote");
    assert_eq!(inspect(&f, p)["clipboard"], full);
}

#[test]
fn menu_discloses_named_copy_actions_with_exact_local_and_remote_clipboard_values() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    let mut other = listener();
    other["scoped_id"] = json!("personal:other");
    other["display_address"] = json!("personal:bob/pi#954c");
    other["is_self_principal"] = json!(false);
    let mut no_fingerprint = listener();
    no_fingerprint["scoped_id"] = json!("personal:address-without-fingerprint");
    no_fingerprint["listener_id"] = json!("c_other_self");
    no_fingerprint["display_address"] = json!("personal:alice/pi");
    let mut remote = peer("remote");
    remote["display_address"] = json!("personal:alice/pi#954c");
    remote["is_self_principal"] = json!(true);
    let mut qualified_remote = peer("qualified");
    qualified_remote["display_address"] = json!("personal:alice/pi#abcd");
    qualified_remote["is_self_principal"] = json!(true);
    frame["listeners"] = json!([listener(), other, no_fingerprint]);
    frame["remote_fleet_fixture"] = json!([remote, qualified_remote]);
    send_ui_fixture(&f, p, frame);
    f.send(p, json!({"op":"test_menu_open"}));
    let before = inspect(&f, p);
    assert!(before.menu("copy:personal:other").is_null());
    assert!(before.menu("more:personal:other").is_null());
    for (id, canonical) in [
        ("copy:personal:repo-abcdefghijkl", "alice/fixture#abcd"),
        (
            "copy:personal:address-without-fingerprint",
            "personal:alice/pi",
        ),
        ("copy:remote:personal:remote", "personal:alice/pi#954c"),
        ("copy:remote:personal:qualified", "personal:alice/pi#abcd"),
    ] {
        let more = id.replacen("copy:", "more:", 1);
        assert!(before.menu(id).is_null());
        let overflow = before.menu(&more);
        assert!(overflow["accessibility_label"]
            .as_str()
            .unwrap()
            .starts_with("Manage "));
        assert_eq!(overflow.option("copy")["title"], "Copy Address", "{id}");
        assert_eq!(overflow.option("copy")["tooltip"], canonical, "{id}");
        pick(&f, p, &more, "copy");
        let copied = inspect(&f, p);
        assert_eq!(copied["clipboard"], canonical, "{id}");
        assert_eq!(copied.menu(&more)["width"], overflow["width"], "{id}");
    }
}

#[test]
fn listening_rows_fit_native_actions_in_the_single_popover_viewport() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    let rows: Vec<_> = (0..6)
        .map(|i| {
            let mut row = listener();
            row["session_id"] = json!(format!("session-{i}"));
            row["listener_id"] = json!(format!("c_session-{i}"));
            row["scoped_id"] = json!(format!("personal:session-{i}"));
            row
        })
        .collect();
    frame["listeners"] = json!(rows[..4]);
    send_ui_fixture(&f, p, frame.clone());
    let inline = inspect(&f, p);
    assert_eq!(listening_header(&inline), "LISTENING SESSIONS · 4");
    assert!(inline.menu("active_scroll").is_null());
    f.send(p, json!({"op":"test_menu_open"}));
    assert!(inspect_mounted(&f, p)
        .menu("session:personal:session-3")
        .is_object());
    frame["listeners"] = json!(rows);
    send_ui_fixture(&f, p, frame);
    let id = "personal:session-0";
    {
        let mounted = inspect_mounted(&f, p);
        assert_eq!(listening_header(&mounted), "LISTENING SESSIONS · 6");
        assert!(mounted.menu("active_scroll").is_null());
        assert_eq!(mounted.menu("session:personal:session-5")["width"], 340);
        let badge = mounted.menu(&format!("session_badge:{id}"));
        let actions = mounted.menu(&format!("more:{id}"));
        let message = mounted.menu(&format!("message:{id}"));
        let title = mounted.menu(&format!("session_title:{id}"));
        let detail = mounted.menu(&format!("session_detail:{id}"));
        let metric = |node: &Value, field: &str| node[field].as_f64().unwrap();
        assert_eq!(title["font_size"], 13);
        assert_eq!(detail["font_size"], 11);
        assert_eq!(
            metric(&title, "y") - metric(&detail, "y") - metric(&detail, "height"),
            4.0
        );
        assert_eq!(
            metric(&actions, "x") + metric(&actions, "width") - metric(&badge, "x"),
            302.0
        );
        assert!(metric(&message, "label_measured_width") <= metric(&message, "label_width"));
        assert_eq!(message["text"], "Message");
        assert!(metric(&message, "x") + metric(&message, "width") < metric(&actions, "x"));
        assert_eq!(mounted["clipped_views"], json!([]));
        assert_eq!(mounted["overlapping_siblings"], json!([]));
    }
    pick(&f, p, &format!("more:{id}"), "rename");
    // MenuSurface schedules focus on the next AppKit run-loop turn, after mounting the field.
    let field = format!("rename_field:{id}");
    wait(|| {
        let edited = inspect_mounted(&f, p);
        assert!(edited.menu(&field).is_object());
        let editor = &edited["field_editors"][0];
        editor["id"] == field && editor["attached"] == true
    });
}

#[test]
fn hovered_entrances_keep_hit_targets_while_unread_and_online_counts_change() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    send_ui_fixture(&f, p, frame.clone());
    f.send(p, json!({"op":"test_menu_open"}));
    let id = "open_activity";
    f.send(p, json!({"op":"test_hover","id":id,"hovered":true}));
    let before = inspect(&f, p);
    assert_eq!(before.menu(id)["hovered"], true);
    // Also request a structural change: the warning above the entrances must wait.
    frame["hubs"][1]["status"] = json!("disconnected");
    for (count, text, online) in [(1, "1", 3), (99, "99", 3), (100, "99+", 0), (0, "", 5)] {
        frame["unread_count"] = json!(count);
        frame["directory_online_count"] = json!(online);
        f.send(p, frame.clone());
        let current = inspect(&f, p);
        assert_eq!(current["popover_shown"], true);
        assert!(current.menu("drawer:work").is_null());
        assert_eq!(current["rebuilds"], before["rebuilds"]);
        for key in ["instance", "x", "y", "width", "height", "hovered"] {
            assert_eq!(
                current.menu(id)[key],
                before.menu(id)[key],
                "{count}: {key}"
            );
        }
        let badge = current.menu("activity_unread_badge");
        assert_eq!(badge["hidden"], count == 0);
        assert_eq!(badge["text"], text);
        let title = current.menu("open_activity_title");
        assert_eq!(title["x"], before.menu("open_activity_title")["x"]);
        let number = |node: &Value, key: &str| node[key].as_f64().unwrap();
        assert!(number(&title, "x") + number(&title, "width") <= number(&badge, "x"));
        let twice_mid_y = |node: &Value| 2.0 * number(node, "y") + number(node, "height");
        assert!((twice_mid_y(&title) - twice_mid_y(&badge)).abs() <= 1.0);
        if count > 0 {
            assert!(number(&badge, "contrast") >= 4.5);
            assert_eq!(
                current.menu(id)["accessibility_label"],
                format!("Inbox, {count} unread")
            );
        } else {
            assert_eq!(current.menu(id)["accessibility_label"], "Inbox, 0 unread");
        }
        assert!(current["button_tooltip"]
            .as_str()
            .unwrap()
            .ends_with(&format!("{online} online across Hubs")));
        assert_eq!(
            current["button_accessibility_label"],
            current["button_tooltip"]
        );
    }
    f.send(p, json!({"op":"test_hover_exit"}));
    let refreshed = inspect(&f, p);
    assert!(refreshed.menu("other_hub_attention:work").is_object());
    assert!(refreshed.menu("drawer:work").is_null());
    control(&f, p, "other_hub_attention:work");
    let disclosed = inspect(&f, p);
    assert!(disclosed.menu("drawer:work").is_object());
    assert_eq!(disclosed.menu("menu_hub_picker")["selected_id"], "personal");
}

#[test]
fn unchanged_menu_button_accepts_a_click_across_a_hover_deferred_refresh() {
    for refresh in [false, true] {
        let (f, ui) = ui_fixture();
        let mut frame = state();
        send_ui_fixture(&f, ui, frame.clone());
        f.send(ui, json!({"op":"test_menu_open"}));
        let id = "menu_hub_options";
        f.send(ui, json!({"op":"test_hover","id":id,"hovered":true}));
        let before = inspect_mounted(&f, ui);
        assert_eq!(before.menu(id)["hovered"], true);
        assert_eq!(before.menu(id)["enabled"], true);
        assert!(before.menu("account_drawer:personal").is_null());
        // The unrelated Hub needs a new attention control, not a new binding
        // or geometry for the currently selected Hub's account options.
        frame["hubs"][1]["status"] = json!("disconnected");
        let mut press = json!({"op":"test_tracked_row_press","surface":"menu","id":id});
        if refresh {
            press["refresh"] = frame;
        }
        f.send(ui, press);
        wait(|| f.output(ui, true).contains("tracked-row-release"));
        if refresh {
            let trace = f.output(ui, true);
            assert!(
                trace.contains("tracked-menu-press menu_hub_options true true true true true"),
                "No hit-target stability evidence after hover-deferred refresh"
            );
        }
        let after = inspect_mounted(&f, ui);
        assert_eq!(
            after.menu("account_drawer:personal")["hidden"],
            false,
            "The same pointer click must open the account options (refresh={refresh}); {}",
            f.output(ui, true)
                .lines()
                .filter(|line| line.starts_with("cito-ui: tracked-"))
                .collect::<Vec<_>>()
                .join("; ")
        );
    }
}

#[test]
fn menu_navigation_and_folds_survive_only_current_tracked_presses() {
    for (id, revoked) in [
        ("other_hub_attention:work", false),
        ("open_hub_settings:work", false),
        ("open_hub_settings:personal", false),
        ("empty_open_setup", false),
        ("toggle_available", false),
        ("toggle_group:fixture", false),
        ("show_all_available", false),
        ("listen:fixture:open", false),
        ("open_hub_settings:work", true),
        ("show_all_available", true),
    ] {
        let (f, ui) = ui_fixture();
        let mut frame = state_with_settings(settings());
        if id.ends_with(":work") {
            frame["hubs"][1]["status"] = json!("disconnected");
        }
        if id == "empty_open_setup" {
            frame["listeners"] = json!([]);
        } else {
            frame["available"] = json!([{"harness":"fixture","session_id":"open","title":"Review","cwd":"/tmp","endpoint_pid":4242}]);
            frame["hubs"][0]["available_count"] = json!(60);
        }
        send_ui_fixture(&f, ui, frame.clone());
        f.send(ui, json!({"op":"test_menu_open"}));
        match id {
            "open_hub_settings:work" => control(&f, ui, "other_hub_attention:work"),
            "open_hub_settings:personal" => control(&f, ui, "menu_hub_options"),
            "toggle_group:fixture" | "show_all_available" | "listen:fixture:open" => {
                control(&f, ui, "toggle_available")
            }
            _ => (),
        }
        f.send(ui, json!({"op":"test_hover","id":id,"hovered":true}));
        assert_eq!(inspect_mounted(&f, ui).menu(id)["hovered"], true, "{id}");
        frame["hubs"][0]["fleet_offline_count"] = json!(1);
        if revoked {
            frame["hubs"][1]["status"] = json!("connected");
            frame["hubs"][0]["available_count"] = json!(1);
        }
        complete_fixture_fleet(&mut frame);
        cito_native::daemon::project_companion_frame(&mut frame, &f.home);
        f.send(
            ui,
            json!({"op":"test_tracked_row_press","surface":"menu","id":id,"refresh":frame}),
        );
        let after = inspect_mounted(&f, ui);
        let trace = f.output(ui, true);
        let survives = !revoked && id != "listen:fixture:open";
        assert!(
            trace.contains(&format!(
                "tracked-menu-press {id} true true true true true {survives}"
            )),
            "{id}: {:?}",
            trace
                .lines()
                .filter(|l| l.contains("tracked-"))
                .collect::<Vec<_>>()
        );
        if revoked {
            assert_eq!(f.frames_for(ui, "open_settings").count(), 0);
            assert_eq!(f.frames_for(ui, "open_directory").count(), 0);
            continue;
        }
        match id {
            "other_hub_attention:work" => assert_eq!(after.menu("drawer:work")["hidden"], false),
            "toggle_available" => assert_eq!(after.menu("toggle_group:fixture")["hidden"], false),
            "toggle_group:fixture" => assert!(after.menu("listen:fixture:open").is_null()),
            "show_all_available" => {
                assert_eq!(after["directory_hub"], "personal");
                assert_eq!(f.frames_for(ui, "open_directory").count(), 1);
            }
            "listen:fixture:open" => assert_eq!(f.frames_for(ui, "listen_session").count(), 0),
            _ => {
                assert_eq!(
                    after["settings_tab"],
                    if id == "empty_open_setup" {
                        "apps"
                    } else {
                        "hubs"
                    }
                );
                assert_eq!(f.frames_for(ui, "open_settings").count(), 1);
            }
        }
    }
}

#[test]
fn dismissed_attention_rearms_across_daemon_recovery_during_hover() {
    let remote = Fixture::new(json!({}));
    let hub_port = port();
    let f = Fixture::new(
        json!({"default_hub":"work","hubs":{"local":{"url":"local://"},
        "work":{"url":format!("http://127.0.0.1:{hub_port}"),"authMode":"none"}}}),
    );
    let mut cycle = ClosedLoop::new(&f);
    cycle.until(|s| s.menu("menu_hub_picker").option("work").is_object());
    cycle.pick("menu_hub_picker", "work");
    cycle.until(|s| s.menu("drawer:work").is_object());
    cycle.send_command(json!({"op":"test_menu_open"}));
    cycle.control("dismiss_hub_attention:work");
    let id = "open_activity";
    cycle.send_command(json!({"op":"test_hover","id":id,"hovered":true}));
    let baseline = cycle.until(|s| s.menu(id)["hovered"] == true);
    assert!(baseline.menu("drawer:work").is_null());
    let hub = remote.spawn(
        NATIVE,
        &[
            "hub",
            "--bind",
            "127.0.0.1",
            "--port",
            &hub_port.to_string(),
            "--data-dir",
            remote.state.to_str().unwrap(),
        ],
        &[],
    );
    wait(|| std::net::TcpStream::connect(("127.0.0.1", hub_port)).is_ok());
    f.action_ok(json!({"op":"hub_action","hub":"work","action":"reconnect"}));
    // Distinguish daemon health from mounted geometry using status-item output.
    let healthy = cycle.until(|s| {
        !s["button_tooltip"]
            .as_str()
            .unwrap()
            .contains("needs attention")
    });
    assert_eq!(healthy.menu(id)["instance"], baseline.menu(id)["instance"]);
    remote.stop(hub);
    f.action_ok(json!({"op":"hub_action","hub":"work","action":"reconnect"}));
    let failed = cycle.until(|s| {
        s["button_tooltip"]
            .as_str()
            .unwrap()
            .contains("needs attention")
    });
    assert!(failed.menu("drawer:work").is_null());
    assert_eq!(failed.menu(id)["instance"], baseline.menu(id)["instance"]);
    cycle.send_command(json!({"op":"test_hover_exit"}));
    let settled = cycle.inspect();
    assert!(settled.menu("drawer:work").is_object());
    assert_eq!(settled.menu("menu_hub_picker")["selected_id"], "work");
}

#[test]
fn connection_status_ignores_search_counts_and_reports_nonselected_listeners() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    frame["directory_online_count"] = json!(7);
    frame["listeners"][0]["hub"] = json!("work");
    send_ui_fixture(&f, p, frame.clone());
    let active = inspect(&f, p);
    assert_eq!(active["count"], 0);
    assert_eq!(
        active["button_tooltip"],
        "Cito · 1 session listening · 7 online across Hubs"
    );
    assert_eq!(
        active["button_accessibility_label"],
        active["button_tooltip"]
    );
    assert!(active["icon_alpha"]["core"].as_f64().unwrap() > 0.9);

    control(&f, p, "open_directory");
    f.send(
        p,
        json!({"op":"test_directory_query","query":"missing-person"}),
    );
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"online_count":0,"matched_count":0}),
    );
    let filtered = inspect(&f, p);
    assert_eq!(filtered["network_online_count"], 7);
    assert_eq!(filtered["directory_matched_count"], 0);
    assert_eq!(filtered["directory_online_count"], 0);
    assert_eq!(
        filtered.directory("directory_summary")["text"],
        "0 shown · 0 matched · 0 online"
    );
    assert_eq!(filtered["button_tooltip"], active["button_tooltip"]);

    frame["directory_online_count"] = json!(5);
    frame["listeners"] = json!([]);
    send_ui_fixture(&f, p, frame.clone());
    let idle = inspect(&f, p);
    assert_eq!(
        idle["button_tooltip"],
        "Cito · Not listening · 5 online across Hubs"
    );
    assert_eq!(idle["button_accessibility_label"], idle["button_tooltip"]);
    assert!(idle["icon_alpha"]["core"].as_f64().unwrap() < 0.5);
    assert_eq!(
        idle.directory("directory_summary")["text"],
        "0 shown · 0 matched · 0 online"
    );

    frame["hubs"][0]["human_paused"] = json!(true);
    frame["hubs"][1]["human_availability"] = json!("ACTIVE");
    send_ui_fixture(&f, p, frame.clone());
    let mixed = inspect(&f, p);
    let entrance = mixed.menu("open_activity");
    assert_eq!(
        entrance["tooltip"],
        "Inbox across All Hubs (⌘2 in the Cito menu)"
    );
    assert_eq!(entrance["accessibility_help"], entrance["tooltip"]);
    assert_eq!(
        mixed["button_tooltip"],
        "Cito · Inbox paused on some Hubs · Personal inbox active · 5 online across Hubs"
    );
    for hub in ["work", "personal"] {
        f.send(
            p,
            json!({"op":"test_pick","id":"menu_hub_picker","choice":hub}),
        );
        let selected = inspect(&f, p);
        assert_eq!(selected.menu("menu_hub_picker")["selected_id"], hub);
        assert_eq!(selected["button_tooltip"], mixed["button_tooltip"]);
    }
    frame["hubs"][1]["human_availability"] = json!("OFFLINE");
    send_ui_fixture(&f, p, frame);
    assert_eq!(
        inspect(&f, p)["button_tooltip"],
        "Cito · Inbox paused · 5 online across Hubs"
    );
}

#[test]
fn this_mac_management_survives_empty_offline_and_remote_filtered_fleet() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    frame["listeners"] = json!([]);
    frame["hubs"][0]["auto_listen"] = json!(true);
    frame["hubs"][0]["status"] = json!("disconnected");
    let mut remote = peer("remote");
    remote["host_id"] = json!("remote");
    remote["is_self_principal"] = json!(true);
    frame["remote_fleet_fixture"] = json!([remote]);
    send_ui_fixture(&f, p, frame.clone());
    pick(&f, p, "menu_hub_picker", "personal");
    for selected in ["", "remote"] {
        pick(&f, p, "fleet_device_picker", selected);
        let menu = inspect(&f, p);
        assert_eq!(menu.menu("fleet_device_name:this_mac")["text"], "THIS MAC");
        assert_eq!(menu.menu("fleet_device_count:this_mac")["text"], "0");
        assert_eq!(menu.menu("fleet_device_status:this_mac")["text"], "Offline");
        assert_eq!(menu.menu("fleet_device_auto:this_mac")["text"], "Auto: On");
        assert_eq!(
            menu.menu("fleet_device_auto:this_mac")["can_become_key_view"],
            true
        );
        assert_eq!(
            menu.menu("fleet_device_options:this_mac")["can_become_key_view"],
            true
        );
        assert!(
            !local_stop_available(&menu),
            "Never stop without a complete pre-image"
        );
        assert_eq!(
            menu.menu("menu_device_status")["text"],
            "This Mac · Inbox attachment unavailable"
        );
        assert!(menu.menu("attach_inbox_device").is_null());
        assert_eq!(menu.menu("footer")["children"].as_array().unwrap().len(), 1);
        assert_eq!(menu.menu("quit")["text"], "Quit Cito ⌘Q");
    }
    frame["hubs"][0]["this_mac_human"] =
        json!({"state":"detached","can_attach":false,"can_detach":false});
    send_ui_fixture(&f, p, frame);
    let detached = inspect(&f, p);
    assert_eq!(
        detached.menu("menu_device_status")["text"],
        "This Mac · Inbox detached"
    );
    assert_eq!(detached.menu("attach_inbox_device")["enabled"], false);
    assert_eq!(f.frames_for(p, "unlisten_all").count(), 0);
}

#[test]
fn fleet_reserves_status_and_action_rail_before_truncating_hostname() {
    let (f, p) = ui_fixture();
    let name = "A long device hostname ".repeat(12).trim().to_owned();
    let mut frame = state();
    let mut remote = peer("long-host");
    remote["host_id"] = json!("long-host");
    remote["host_name"] = json!(name);
    remote["is_self_principal"] = json!(true);
    frame["remote_fleet_fixture"] = json!([remote]);
    send_ui_fixture(&f, p, frame);
    for appearance in ["light", "dark"] {
        let menu = inspect_unchecked(&f, p, Some(appearance));
        let name_view = menu.menu("fleet_device_name:long-host");
        let count = menu.menu("fleet_device_count:long-host");
        let status = menu.menu("fleet_device_status:long-host");
        let auto = menu.menu("fleet_device_auto:long-host");
        let options = menu.menu("fleet_device_options:long-host");
        assert_eq!(name_view["tooltip"], name);
        assert_eq!(auto["text"], "Auto: —");
        assert_eq!(options["can_become_key_view"], true);
        let n = |view: &Value, key: &str| view[key].as_f64().unwrap();
        assert!(n(&name_view, "label_measured_width") > n(&name_view, "label_width"));
        for view in [&count, &status, &auto] {
            assert!(n(view, "label_measured_width") <= n(view, "label_width"));
        }
        for (left, right) in [
            (&name_view, &count),
            (&count, &status),
            (&status, &auto),
            (&auto, &options),
        ] {
            assert!(n(left, "x") + n(left, "width") < n(right, "x"));
        }
        assert_eq!(n(&options, "x") + n(&options, "width"), 328.0);
        assert_eq!(menu["clipped_views"], json!([]));
        assert_eq!(menu["overlapping_siblings"], json!([]));
        // [DEFER_TO_CONSOLIDATE] Teach the oracle that this host label has an
        // intentional overflow tooltip; all non-host rail content must fit.
        assert!(menu["truncated_labels"]
            .as_array()
            .unwrap()
            .iter()
            .all(|id| id == "fleet_device_name:long-host"));
    }
}

#[test]
fn fleet_message_uses_projected_reachability_for_local_and_remote_routes() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    let mut remote = peer("remote");
    remote["host_id"] = json!("remote");
    remote["is_self_principal"] = json!(true);
    frame["remote_fleet_fixture"] = json!([remote]);
    for (id, destination) in [
        ("personal:repo-abcdefghijkl", "personal:repo-abcdefghijkl"),
        ("remote:personal:remote", "personal:remote"),
    ] {
        send_ui_fixture(&f, p, frame.clone());
        let message = format!("message:{id}");
        assert_eq!(inspect(&f, p).menu(&message)["enabled"], true);
        control(&f, p, &message);
        let composed = inspect(&f, p);
        assert_eq!(composed["composer_open"], true);
        assert_eq!(composed["composer_target"], destination);
        control(&f, p, "close_directory");
    }
    frame["listeners"][0]["can_message"] = json!(false);
    frame["remote_fleet_fixture"][0]["can_message"] = json!(false);
    send_ui_fixture(&f, p, frame);
    let unavailable = inspect(&f, p);
    for id in ["personal:repo-abcdefghijkl", "remote:personal:remote"] {
        assert!(unavailable.menu(&format!("message:{id}")).is_null());
        assert!(unavailable
            .menu(&format!("more:{id}"))
            .option("message")
            .is_null());
    }
}

#[test]
fn remote_stop_uses_the_reviewed_hub_device_and_exact_enrollments() {
    let host = Fixture::new(json!({}));
    let (_, port) = host.hub();
    let f = Fixture::new(
        json!({"default_hub":"work","hubs":{"work":{"url":format!("http://127.0.0.1:{port}"),"user":"local"}}}),
    );
    let rpc = |body: Value| {
        let (status, response) = http(port, "/v1/rpc", Some(&body));
        assert_eq!(status, 200, "{response}");
        response["result"].clone()
    };
    rpc(
        json!({"op":"human_device_attach","channel_id":"desk:human","host_id":"desk","host_name":"Desk","binding_generation":1,"owner_token":"human-owner","remote_management_v1":true,"auto_listen":true}),
    );
    let id = cito_native::core::identity::listener_id("none#local", "agent", "worker");
    let enroll = |owner: &str| {
        rpc(
            json!({"op":"kv_put","key":id,"data":{"listener_id":id,"public_id":"worker","principal_id":"none#local","owner_user":"local","harness":"agent","session_id":"worker","title":"Work","scope":"self","state":"ACTIVE","binding_generation":1,"channels":{"desk:agent":{"host_id":"desk","host_name":"Desk","owner_token":owner,"state":"ACTIVE","listen_mode":"manual","binding_generation":1}}}}),
        )
    };
    enroll("first");
    let mut relay = RelayLoop::new(&f);
    let ui = relay.ui;
    let options = "fleet_device_options:desk";
    let ready = |s: &Value| s.menu(options).option("stop_all")["enabled"] == true;
    relay.until(ready);
    let open = || {
        pick(&f, ui, options, "stop_all");
        let sheet = inspect(&f, ui).directory("confirmation_sheet");
        assert_eq!(sheet["message_text"], "Stop All Sessions on Desk?");
        assert!(sheet["informative_text"]
            .as_str()
            .unwrap()
            .contains("turns off Auto-Listen on Desk and stops 1 session"));
    };
    open();
    enroll("replacement");
    relay.until(|s| s.directory("confirmation_sheet").is_null() && ready(s));
    assert_eq!(f.frames_for(ui, "control").count(), 0);
    let status = || rpc(json!({"op":"device_control_get","host_id":"desk"}));
    let before = status();
    open();
    relay.control("confirmation_accept");
    let action = latest(&f, ui, "control");
    assert_eq!(action["hub"], "work");
    assert_eq!(
        action["command"],
        json!({"kind":"device","host_id":"desk","action":"stop_all"})
    );
    for field in [
        "device_incarnation",
        "affected_enrollments",
        "desired_revision",
        "stop_all_revision",
    ] {
        assert_eq!(action["expected_stop"][field], before[field]);
    }
    relay.until(|s| s.menu("fleet_device_auto:desk")["text"] == "Auto: Off" && !ready(s));
    let after = status();
    assert_eq!(after["desired_auto_listen"], false);
    assert_eq!(after["affected_enrollments"], json!([]));
    assert_eq!(f.frames_for(ui, "unlisten_all").count(), 0);
    // Replay the real projection with each piece of new evidence independently absent.
    let projected = relay
        .frames
        .iter()
        .find(|frame| {
            frame["fleet"].as_array().is_some_and(|rows| {
                rows.iter().any(|row| {
                    row["host_id"] == "desk"
                        && row["device_control"]["affected_enrollments"][0]["listener_id"] == id
                })
            })
        })
        .unwrap();
    for key in ["device_incarnation", "affected_enrollments"] {
        let mut legacy = projected.clone();
        for row in legacy["fleet"].as_array_mut().unwrap() {
            if let Some(status) = row["device_control"].as_object_mut() {
                status.remove(key);
            }
        }
        f.send(ui, legacy);
        let view = inspect(&f, ui);
        assert_eq!(view.menu("fleet_device_auto:desk")["text"], "Auto: On");
        assert_eq!(view.menu(options).option("stop_all")["enabled"], false);
    }
}

fn approval_hubs() -> (Fixture, Fixture, impl Fn(&str, Value) -> Value) {
    let remote = Fixture::new(json!({}));
    let (_, port) = remote.hub();
    let f = Fixture::new(json!({"default_hub":"local","hubs":{
        "local":{"url":"local://"},"work":{"url":format!("http://127.0.0.1:{port}"),"user":"local"}
    }}));
    let rpc = move |op: &str, mut args: Value| {
        args["op"] = json!(op);
        let (status, receipt) = http(port, "/v1/rpc", Some(&args));
        assert_eq!((status, &receipt["ok"]), (200, &json!(true)), "{receipt}");
        receipt["result"].clone()
    };
    (remote, f, rpc)
}

fn register_approval_session(rpc: &impl Fn(&str, Value) -> Value, session: &str) -> String {
    let principal = "none#local";
    let id = cito_native::core::identity::listener_id(principal, "agent", session);
    rpc(
        "kv_create",
        json!({"key":id,"data":{
            "listener_id":id,"public_id":cito_native::core::identity::public_listener_id("local", &id),"principal_id":principal,"owner_user":"local",
            "harness":"agent","session_id":session,"scope":"workspace","state":"ACTIVE",
            "title":if session == "manager" { "Review\nteam\u{202e}" } else { session },"channels":{
                "desk:agent":{"host_id":"desk","host_name":"Desk","owner_token":"fixture-owner","state":"ACTIVE","listen_mode":"auto","binding_generation":1,"updated_at_ms":cito_native::plugins::now_ms()}
            }
        }}),
    );
    id
}

#[test]
fn approval_strip_reviews_and_denies_the_exact_request_from_another_hub() {
    let (_remote, f, rpc) = approval_hubs();
    let mut ui = RelayLoop::new(&f);
    let baseline = ui.until(|s| s.menu("menu_hub_picker")["selected_id"] == "local");
    let register = |session| register_approval_session(&rpc, session);
    let manager = register("manager");
    let worker = register("worker");
    rpc("management_policy", json!({"policy":"ask"}));
    let result = rpc(
        "agent_control",
        json!({
            "reason":"Check\nthis\u{202e} request",
            "caller":{"kind":"native","listener_id":manager,"host_id":"desk","owner_token":"fixture-owner"},
            "idempotency_key":"review-request","command":{"kind":"node","listener_id":worker,"action":"rename","title":"New title"}
        }),
    );
    assert_eq!(result["decision_status"], "pending");
    let mounted = ui.until(|s| s.menu("menu_approval_review")["enabled"] == true);
    assert_eq!(mounted.menu("menu_hub_picker")["selected_id"], "local");
    let strip = mounted.menu("pending_approval_strip");
    assert_eq!(mounted.menu("menu_approval_picker")["text"], "work");
    assert!(nodes(&strip["children"])
        .iter()
        .all(|n| n["text"] != "Approve" && n["text"] != "Approve Once"));
    assert_eq!(mounted.menu("menu_approval_review")["text"], "Review");
    assert_eq!(mounted.menu("menu_approval_deny")["text"], "Deny");
    for field in ["unread_count", "button_title"] {
        assert_eq!(mounted[field], baseline[field]);
    }
    assert_eq!(mounted.menu("activity_unread_badge")["hidden"], true);
    control(&f, ui.ui, "menu_approval_review");
    let review = inspect(&f, ui.ui);
    for surface in ["confirmation_sheet", "inbox_approvals"] {
        let root = review.directory(surface);
        let fields = nodes(&root["children"]);
        assert!(
            fields.iter().any(|n| n["text"] == "Requester: Review team"),
            "{surface}"
        );
        assert!(fields
            .iter()
            .any(|n| n["text"] == format!("Requester ID: {manager} · desk")));
        let note = fields
            .iter()
            .find(|n| n["id"] == "approval_untrusted_note")
            .unwrap();
        assert_eq!(
            note["children"][0]["text"],
            "Untrusted note from the requester"
        );
        assert_eq!(note["children"][1]["text"], "Check this request");
    }
    assert_eq!(review["clipped_views"], json!([]));
    assert_eq!(review["overlapping_siblings"], json!([]));
    assert_eq!(review["jargon_leaks"], json!([]));
    assert_eq!(
        review.directory("confirmation_sheet")["message_text"],
        "Review Management Request"
    );
    assert!(nodes(&review.directory("confirmation_sheet")["children"])
        .iter()
        .any(|n| n["text"] == "New title: New title"));
    assert_eq!(f.frames_for(ui.ui, "approval_decide").count(), 0);
    ui.control("confirmation_cancel");
    ui.control("menu_approval_deny");
    ui.until(|s| s.menu("pending_approval_strip").is_null());
    let submitted = latest(&f, ui.ui, "approval_decide");
    assert_eq!(submitted["approval_id"], result["approval_id"]);
    assert_eq!(submitted["decision"], "deny");
    assert_eq!(submitted["hub"], "work");
    let snapshot = f.snapshot();
    let work = snapshot["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["name"] == "work")
        .unwrap();
    assert_eq!(submitted["expected_authority"], work["action_authority"]);
    assert_eq!(
        rpc("approvals", json!({"approval_id":result["approval_id"]}))["settlement"]
            ["decision_status"],
        "denied"
    );
    assert_eq!(snapshot["unread_count"], baseline["unread_count"]);

    // Deliver the daemon's correlated decisions before their Hub readback.
    // An unrelated settlement on this same authority must not re-arm the first.
    for session in ["first", "second"] {
        let pending = rpc(
            "node_control",
            json!({
                "caller":{"kind":"native","listener_id":manager,"host_id":"desk","owner_token":"fixture-owner"},
                "idempotency_key":session,"command":{"kind":"node","listener_id":register(session),"action":"rename","title":"New title"}
            }),
        );
        assert_eq!(pending["decision_status"], "pending");
    }
    ui.until(|s| s.menu("menu_approval_picker")["enabled"] == true);
    let stale = ui
        .frames
        .iter()
        .rev()
        .find(|frame| {
            frame["pending_approvals"]
                .as_array()
                .is_some_and(|rows| rows.len() == 2)
        })
        .unwrap()
        .clone();
    f.send(ui.ui, json!({"op":"test_menu_open"}));
    let p = ui.ui;
    let settle = |action: &Value, decision: &str, execution: &str| {
        f.action_ok(action.clone());
        let mut receipt = super::settlement::recorded_frame(&f, "state", &action["request_id"]);
        assert_eq!(receipt["settlement"]["decision_status"], decision);
        assert_eq!(receipt["settlement"]["execution_status"], execution);
        if action["decision"] == "trust" {
            assert_eq!(receipt["settlement"]["grant_status"], "granted");
        }
        // Omit the optional projection to observe the receipt independently.
        for field in [
            "hubs",
            "listeners",
            "approvals_observed_authorities",
            "pending_approvals",
            "recent_approvals",
        ] {
            receipt.as_object_mut().unwrap().remove(field);
        }
        f.send(p, receipt);
    };
    let assert_approved_card = |view: &Value| {
        let cards: Vec<_> = nodes(&view.directory("inbox_approvals")["children"])
            .into_iter()
            .filter(|node| node["id"] == "approval_card")
            .filter(|node| {
                nodes(&node["children"])
                    .iter()
                    .any(|n| n["text"] == "Decision: Approved")
            })
            .collect();
        assert_eq!(cards.len(), 1, "expected exactly one approved card");
        let fields = nodes(&cards[0]["children"]);
        assert!(fields
            .iter()
            .any(|n| n["text"] == "Change applied · Trust granted"));
        assert!(fields.iter().any(|n| n["text"] == "Requester: Review team"));
        assert!(fields.iter().all(|n| !matches!(
            n["id"].as_str(),
            Some("approval_approve" | "approval_deny" | "approval_trust")
        ) || n["enabled"] == false));
        assert_eq!(view["unread_count"], baseline["unread_count"]);
    };
    ui.control("menu_approval_review");
    ui.control("approval_trust");
    let approved = latest(&f, ui.ui, "approval_decide");
    assert_eq!(approved["decision"], "trust");
    settle(&approved, "approved", "committed");
    f.send(p, json!({"op":"test_menu_open"}));
    let remaining = inspect_mounted(&f, p);
    assert_approved_card(&remaining);
    assert_eq!(remaining.menu("menu_approval_picker")["enabled"], false);
    assert_eq!(
        nodes(&remaining.directory("inbox_approvals")["children"])
            .iter()
            .filter(|node| node["id"] == "approval_deny" && node["enabled"] == true)
            .count(),
        1
    );
    let mut first_only = stale.clone();
    first_only["pending_approvals"]
        .as_array_mut()
        .unwrap()
        .retain(|row| row["settlement"]["approval_id"] == approved["approval_id"]);
    assert_eq!(first_only["pending_approvals"].as_array().unwrap().len(), 1);
    let mut no_pending = first_only.clone();
    no_pending["pending_approvals"] = json!([]);
    f.send(p, no_pending);
    assert_approved_card(&inspect_mounted(&f, p));
    f.send(p, first_only);
    let replayed = inspect_mounted(&f, p);
    assert_approved_card(&replayed);
    assert!(replayed.menu("pending_approval_strip").is_null());
    if let Some(dir) = std::env::var_os("CITO_TEST_SNAPSHOT_DIR") {
        for (width, height) in [(736, 440), (480, 560)] {
            f.send(
                p,
                json!({"op":"test_resize_panel","width":width,"height":height}),
            );
            f.send(
                p,
                json!({"op":"test_scroll","id":"inbox_approvals","offset":1000}),
            );
            capture_png(
                &f,
                p,
                "directory",
                &std::path::Path::new(&dir).join(format!("approval-{width}.png")),
                Some("light"),
                Some((2 * width, 2 * height)),
            );
        }
    }
    ui.control("approval_deny");
    ui.control("menu_approval_deny");
    assert_eq!(f.frames_for(p, "approval_decide").count(), 2);
    f.send(p, stale.clone());
    ui.control("menu_approval_deny");
    let denied = latest(&f, ui.ui, "approval_decide");
    assert_ne!(approved["approval_id"], denied["approval_id"]);
    assert_eq!(denied["decision"], "deny");
    settle(&denied, "denied", "not_executed");
    f.send(p, stale.clone());
    let retired = inspect_mounted(&f, p);
    assert_approved_card(&retired);
    assert!(retired.menu("pending_approval_strip").is_null());
    assert!(nodes(&retired.directory("inbox_approvals")["children"])
        .iter()
        .any(|n| n["id"] == "approval_status" && n["text"] == "Not executed"));
    ui.control("approval_deny");
    ui.control("menu_approval_deny");
    assert_eq!(f.frames_for(p, "approval_decide").count(), 3);

    let mut readback = f.snapshot();
    let rows = readback["recent_approvals"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    f.send(p, readback.clone());
    let caught_up = inspect_mounted(&f, p);
    assert_approved_card(&caught_up);
    assert_eq!(
        nodes(&caught_up.directory("inbox_approvals")["children"])
            .iter()
            .filter(|n| n["id"] == "approval_card")
            .count(),
        3
    );
    assert!(caught_up.menu("pending_approval_strip").is_null());

    // Once readback owns the rows, removing them must not resurrect receipt
    // cards or turn old pending rows back into actionable requests.
    readback["recent_approvals"] = json!([]);
    readback["pending_approvals"] = stale["pending_approvals"].clone();
    f.send(p, readback);
    let pruned = inspect_mounted(&f, p);
    assert!(pruned.directory("approval_card").is_null());
    assert!(pruned.menu("pending_approval_strip").is_null());
}

#[derive(Clone, Copy, Debug)]
enum ApprovalReceiptOrder {
    ReceiptOnly,
    SameFrame,
    DeadlineThenSameFrame,
    OmissionThenReceipt,
}

#[test]
fn approval_deadlines_and_omitted_streams_do_not_settle_or_prune_decisions() {
    use ApprovalReceiptOrder::*;
    approval_receipt_orders(&[ReceiptOnly, SameFrame, DeadlineThenSameFrame]);
}

#[test]
fn approval_receipt_materializes_after_same_authority_stream_omission() {
    approval_receipt_orders(&[ApprovalReceiptOrder::OmissionThenReceipt]);
}

fn approval_receipt_orders(cases: &[ApprovalReceiptOrder]) {
    use ApprovalReceiptOrder::*;
    for &order in cases {
        let decision = if matches!(order, DeadlineThenSameFrame) {
            "deny"
        } else {
            "trust"
        };
        let (_remote, f, rpc) = approval_hubs();
        let mut ui = RelayLoop::new(&f);
        let baseline = ui.until(|s| s.menu("menu_hub_picker")["selected_id"] == "local");
        let manager = register_approval_session(&rpc, "manager");
        let worker = register_approval_session(&rpc, "worker");
        rpc("management_policy", json!({"policy":"ask"}));
        let result = rpc(
            "node_control",
            json!({"idempotency_key":"deadline-crossing",
                "caller":{"kind":"native","listener_id":manager,"host_id":"desk","owner_token":"fixture-owner"},
                "command":{"kind":"node","listener_id":worker,"action":"rename","title":"New title"}}),
        );
        assert_eq!(result["decision_status"], "pending");
        ui.until(|s| s.menu("menu_approval_review")["enabled"] == true);
        let p = ui.ui;
        let mut stale = f.snapshot();
        let row = &mut stale["pending_approvals"][0];
        assert_eq!(row["settlement"]["approval_id"], result["approval_id"]);
        assert_eq!(row["settlement"]["decision_status"], "pending");
        ui.control("menu_approval_review");
        ui.control(if decision == "trust" {
            "approval_trust"
        } else {
            "approval_deny"
        });
        let submitted = latest(&f, p, "approval_decide");
        assert_eq!(submitted["decision"], decision);
        f.action_ok(submitted.clone());
        let mut receipt = settlement::recorded_frame(&f, "state", &submitted["request_id"]);
        let mut catch_up = Value::Null;
        wait(|| {
            catch_up = f.snapshot();
            catch_up["recent_approvals"][0]["settlement"] == receipt["settlement"]
        });

        if !matches!(order, OmissionThenReceipt) {
            // Advance the local deadline without changing any Hub decision.
            let past_deadline = json!(cito_native::plugins::now_ms().saturating_sub(1_000));
            row["settlement"]["expires_at_ms"] = past_deadline.clone();
            receipt["settlement"]["expires_at_ms"] = past_deadline.clone();
            catch_up["recent_approvals"][0]["settlement"]["expires_at_ms"] = past_deadline;
        }
        for field in [
            "hubs",
            "listeners",
            "approvals_observed_authorities",
            "pending_approvals",
            "recent_approvals",
        ] {
            if matches!(order, SameFrame | DeadlineThenSameFrame) {
                receipt[field] = stale[field].clone();
            } else {
                receipt.as_object_mut().unwrap().remove(field);
            }
        }
        f.send(p, json!({"op":"test_menu_open"}));
        let assert_card = |title: &str, status: &str| {
            let view = inspect_mounted(&f, p);
            let cards: Vec<_> = nodes(&view.directory("inbox_approvals")["children"])
                .into_iter()
                .filter(|node| node["id"] == "approval_card")
                .collect();
            assert_eq!(cards.len(), 1, "{order:?}");
            assert!(nodes(&view.directory("inbox_approvals")["children"])
                .iter()
                .any(|n| n["text"] == "Management Approvals · 0 pending"));
            let fields = nodes(&cards[0]["children"]);
            for (id, text) in [("approval_countdown", title), ("approval_status", status)] {
                assert!(
                    fields.iter().any(|n| n["id"] == id && n["text"] == text),
                    "{order:?}: expected {text}, got {fields:?}"
                );
            }
            assert!(fields.iter().all(|n| !matches!(
                n["id"].as_str(),
                Some("approval_approve" | "approval_deny" | "approval_trust")
            ) || n["enabled"] == false));
            assert!(view.menu("pending_approval_strip").is_null());
            assert_eq!(view["unread_count"], baseline["unread_count"]);
        };
        let (title, status) = if decision == "trust" {
            ("Decision: Approved", "Change applied · Trust granted")
        } else {
            ("Decision: Denied", "Not executed")
        };
        if matches!(order, DeadlineThenSameFrame) {
            // Cross the deadline with the views mounted and no further frames.
            let mut ticking = stale.clone();
            ticking["pending_approvals"][0]["settlement"]["expires_at_ms"] =
                json!(cito_native::plugins::now_ms() + 1_000);
            f.send(p, ticking);
            let active = inspect_mounted(&f, p);
            assert!(!active.menu("pending_approval_strip").is_null());
            assert!(nodes(&active.directory("inbox_approvals")["children"])
                .iter()
                .any(|n| n["text"] == "Management Approvals · 1 pending"));
            wait(|| {
                inspect_mounted(&f, p)
                    .menu("pending_approval_strip")
                    .is_null()
            });
            assert_card(
                "Time to decide has ended",
                "Waiting for decision confirmation…",
            );
            f.send(p, stale.clone());
            assert_card(
                "Time to decide has ended",
                "Waiting for decision confirmation…",
            );
            let waiting = inspect_mounted(&f, p);
            for id in ["approval_approve", "approval_deny", "approval_trust"] {
                assert_eq!(waiting.directory(id)["enabled"], false, "{id}");
            }
        }
        // Model the producer's auth-invalid sample: the authority is unchanged,
        // but only the local Hub contributes approval rows.
        let mut omitted = catch_up.clone();
        omitted["recent_approvals"] = json!([]);
        let authorities = omitted["approvals_observed_authorities"]
            .as_array_mut()
            .unwrap();
        authorities.retain(|authority| authority["hub"] != "work");
        assert_eq!(authorities.len(), 1);
        assert_eq!(authorities[0]["hub"], "local");
        if matches!(order, OmissionThenReceipt) {
            assert_eq!(receipt["committed"], true);
            assert_eq!(
                receipt["settlement"]["approval_id"],
                submitted["approval_id"]
            );
            assert_eq!(receipt["settlement"]["decision_status"], "approved");
            assert_eq!(receipt["settlement"]["execution_status"], "committed");
            assert_eq!(receipt["settlement"]["grant_status"], "granted");
            let work = omitted["hubs"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|hub| hub["name"] == "work")
                .unwrap();
            assert_eq!(work["action_authority"], submitted["expected_authority"]);
            work["status"] = json!("auth_required");
            work["capabilities"]["status"] = json!("auth_required");
            work["capabilities"]["auth_valid"] = json!(false);
            assert_eq!(omitted["pending_approvals"], json!([]));
            f.send(p, omitted.clone());
            let view = inspect_mounted(&f, p);
            assert!(view.directory("approval_card").is_null());
            assert!(view.menu("pending_approval_strip").is_null());
            assert_eq!(view["unread_count"], baseline["unread_count"]);
        }
        f.send(p, receipt);
        assert_card(title, status);
        if matches!(order, ReceiptOnly | OmissionThenReceipt) {
            f.send(p, stale);
            assert_card(title, status);
        }
        let mut legacy = omitted.clone();
        legacy
            .as_object_mut()
            .unwrap()
            .remove("approvals_observed_authorities");
        for frame in [&omitted, &legacy, &catch_up, &omitted, &legacy] {
            f.send(p, frame.clone());
            assert_card(title, status);
        }
        // Only a covered empty readback can prune the confirmed card.
        catch_up["recent_approvals"] = json!([]);
        f.send(p, catch_up);
        let pruned = inspect_mounted(&f, p);
        assert!(pruned.directory("approval_card").is_null());
        assert!(pruned.menu("pending_approval_strip").is_null());
        assert_eq!(pruned["unread_count"], baseline["unread_count"]);
    }
}

#[test]
fn status_only_frame_uses_live_non_first_default_hub_without_refreshed_settings() {
    let (f, p) = ui_fixture();
    let mut work_listener = listener();
    work_listener["hub"] = json!("work");
    work_listener["scoped_id"] = json!("work:repo-abcdefghijkl");
    work_listener["display_address"] = json!("alice/fixture#abcd");

    let mut frame = state();
    frame["hubs"][0]["is_default"] = json!(false);
    frame["hubs"][1]["is_default"] = json!(true);
    frame["listeners"] = json!([work_listener.clone()]);
    send_ui_fixture(&f, p, frame.clone());

    let s = inspect(&f, p);
    assert!(!s.menu("session:work:repo-abcdefghijkl").is_null());
    assert!(s.menu("header_subtitle").is_null());
    assert_eq!(listening_header(&s), "LISTENING SESSIONS · 1");

    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:hubs");
    let hubs_tab = inspect(&f, p);
    assert!(!hubs_tab.settings("default_hub:work").is_null());
    assert!(hubs_tab.settings("set_default_hub:personal").is_null());
    control(&f, p, "hub_options:work");
    assert!(inspect(&f, p).settings("set_default_hub:work").is_null());
    control(&f, p, "hub_options:personal");
    assert!(!inspect(&f, p)
        .settings("set_default_hub:personal")
        .is_null());
    control(&f, p, "close_settings");

    // Stale settings with personal as default must not override live status-only hubs.
    let mut stale = state_with_settings(settings());
    stale["hubs"][0]["is_default"] = json!(true);
    stale["hubs"][1]["is_default"] = json!(false);
    send_ui_fixture(&f, p, stale);
    assert!(!inspect(&f, p)
        .menu("session:personal:repo-abcdefghijkl")
        .is_null());

    send_ui_fixture(&f, p, frame.clone());
    let updated = inspect(&f, p);
    assert!(!updated.menu("session:work:repo-abcdefghijkl").is_null());
    assert!(updated.menu("header_subtitle").is_null());
    assert_eq!(listening_header(&updated), "LISTENING SESSIONS · 1");

    // Explicit user selection must still be preserved across status-only updates.
    pick(&f, p, "menu_hub_picker", "personal");
    send_ui_fixture(&f, p, frame);
    let selected = inspect(&f, p);
    assert!(selected.menu("session:work:repo-abcdefghijkl").is_null());
    assert!(selected.menu("header_subtitle").is_null());
    assert_eq!(listening_header(&selected), "LISTENING SESSIONS");
}

#[test]
fn state_frame_reconciles_default_from_root_hub() {
    let (f, p) = ui_fixture();
    let mut initial = state();
    initial["hub"] = json!("personal");
    initial["hubs"][0]["is_default"] = json!(true);
    initial["hubs"][1]["is_default"] = json!(false);
    send_ui_fixture(&f, p, initial);
    assert!(!inspect(&f, p)
        .menu("session:personal:repo-abcdefghijkl")
        .is_null());

    let mut work_listener = listener();
    work_listener["hub"] = json!("work");
    work_listener["scoped_id"] = json!("work:repo-abcdefghijkl");
    work_listener["display_address"] = json!("alice/fixture#abcd");

    let mut update = state();
    update["hub"] = json!("work");
    update["hubs"][0]["is_default"] = json!(true);
    update["hubs"][1]["is_default"] = json!(false);
    update["listeners"] = json!([work_listener]);
    send_ui_fixture(&f, p, update);

    let updated = inspect(&f, p);
    assert!(!updated.menu("session:work:repo-abcdefghijkl").is_null());
    assert!(updated.menu("header_subtitle").is_null());
    assert_eq!(listening_header(&updated), "LISTENING SESSIONS · 1");
}
