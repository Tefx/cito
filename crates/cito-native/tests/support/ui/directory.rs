use super::lazy_rendering::render_state;
use super::settlement::latest;
use super::*;

#[test]
fn quick_picker_reactivates_the_live_return_app_only_after_copy_succeeds() {
    let (f, ui) = ui_fixture();
    let helper = start(&f);
    let return_pid = f.pid(helper);
    assert!(return_pid > 0);
    render_state(&f, helper); // AppKit is initialized and the helper is still running.

    send_ui_fixture(&f, ui, state());
    f.send(
        ui,
        json!({"op":"test_open_quick_select","return_pid":return_pid}),
    );
    let selected = peer("return-target");
    send_fixture(&f, ui, json!({"op":"directory","peers":[selected]}));
    assert_eq!(render_state(&f, ui)["quick_select_return_pid"], return_pid);
    f.send(ui, json!({"op":"test_clipboard","text":"keep this"}));
    for enabled in [false, true] {
        f.send(ui, json!({"op":"test_clipboard_writes","enabled":enabled}));
        f.send(ui, json!({"op":"test_focus_field","id":"directory_search"}));
        f.send(
            ui,
            json!({"op":"test_key_event","character":"\r","key_code":36,"surface":"directory"}),
        );
        let snapshot = inspect(&f, ui);
        assert_eq!(snapshot["directory_open"], !enabled);
        assert_eq!(
            snapshot["clipboard"],
            if enabled {
                selected["display_address"].clone()
            } else {
                json!("keep this")
            }
        );
        let render = render_state(&f, ui);
        assert_eq!(
            render["last_reactivated_pid"],
            if enabled { return_pid } else { 0 }
        );
        assert_eq!(
            render["quick_select_return_pid"],
            if enabled { 0 } else { return_pid }
        );
        assert_eq!(
            f.frames_for(ui, "record_directory_reference").count(),
            usize::from(enabled)
        );
        assert!(!f.exited(helper));
    }
}

pub(super) fn directory_command(f: &Fixture, ui: usize, id: &str, title: &str) {
    f.send(
        ui,
        json!({"op":"test_directory_menu_command","id":id,"title":title}),
    );
}

pub(super) fn received_key(item: &Value) -> String {
    format!(
        "{}@{}:{}",
        item["hub"].as_str().unwrap(),
        item["seq"].as_i64().unwrap(),
        item["signal_id"].as_str().unwrap()
    )
}

fn list_command(f: &Fixture, ui: usize, title: &str) {
    directory_command(f, ui, "activity_list_actions", title);
}

fn message_command(f: &Fixture, ui: usize, identity: &str, title: &str) {
    directory_command(f, ui, &format!("reader_actions:{identity}"), title);
}

#[track_caller]
pub(super) fn assert_message_actions(reader: &Value, identity: &str, unread_human: bool) {
    let control = reader.directory(&format!("reader_actions:{identity}"));
    assert_eq!(control["hidden"], false, "{identity}");
    let titles: Vec<_> = control["options"]
        .as_array()
        .expect("native Message Actions menu")
        .iter()
        .map(|item| item["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["Details…", "Remove…"], "{identity}");
    let mark = reader.directory(&format!("mark_read_activity:{identity}"));
    if unread_human {
        assert_eq!(mark["hidden"], false, "{identity}");
        assert_eq!(mark["text"], "Mark Read", "{identity}");
    } else {
        assert!(mark.is_null(), "{identity}: {mark}");
    }
}

#[test]
fn real_daemon_empty_search_placeholder_meets_aa_in_both_modes_and_appearances() {
    let f = Fixture::new(json!({}));
    let mut cycle = ClosedLoop::new(&f);
    cycle.until(|s| s.menu("header").is_object());
    for (mode, placeholder) in [
        ("activity", "Search messages, people, or sessions…"),
        ("directory", "Search by user, repo, title, host, or #id…"),
    ] {
        cycle.open_panel("directory", Some(mode));
        cycle.until(|s| s["directory_open"] == true && s["directory_mode"] == mode);
        for appearance in ["light", "dark"] {
            let s = cycle.inspect_unchecked(Some(appearance));
            assert_snapshot_clean(&s);
            let search = s.directory("directory_search");
            assert_eq!(search["text"], "");
            assert_eq!(search["placeholder"], placeholder);
            assert!(
                search["placeholder_contrast"]
                    .as_f64()
                    .is_some_and(|ratio| ratio >= 4.5),
                "{mode} / {appearance}: {search}"
            );
        }
    }
}

pub(super) fn register_search_peer(port: u16, suffix: &str, title: &str, repo: &str, about: &str) {
    let id = format!("c_{suffix}");
    let now = cito_native::plugins::now_ms();
    let (status, receipt) = http(
        port,
        "/v1/rpc",
        Some(&json!({"op":"kv_create","key":id,"data":{
            "listener_id":id,"public_id":format!("bob-{suffix}"),"principal_id":"none#bob",
            "owner_user":"bob","harness":"agent","session_id":suffix,"scope":"workspace",
            "title":title,"repo":repo,"about":about,"state":"ACTIVE","updated_at_ms":now
        }})),
    );
    assert_eq!((status, &receipt["ok"]), (200, &json!(true)), "{receipt}");
}

fn install_directory_provider(f: &Fixture, pid_bound: bool) -> (std::path::PathBuf, Value) {
    let plugin = install_builtin_override(
        f,
        "fixture",
        json!({"id":"fixture","kind":"agent-harness","displayName":"Fixture","tier":"experimental",
            "command":["python3","./driver.py"],"pidBound":pid_bound,"reloadCommand":"/refresh"}),
    );
    fs::write(plugin.join("driver.py"), include_str!("../provider.py")).unwrap();
    let sessions = [
        ("session-1", "Release review", false),
        ("session-2", "Build report", false),
        ("reload", "Reconnect workspace", true),
        ("notes", "Archive notes", false),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (id, title, reload))| {
        json!({
            "harness":"fixture", "session_id":id, "title":title, "needs_reload":reload,
            "cwd":f.home, "repo":"acme/service", "branch":"topic", "updated_at_ms":100-index
        })
    })
    .collect::<Vec<_>>();
    let options = json!({"session_id":"session-1","status":"alive","outcome":"delivered","cwd":f.home,"sessions":sessions});
    let path = plugin.join("options.json");
    fs::write(&path, options.to_string()).unwrap();
    (path, options)
}

#[test]
fn local_candidate_sections_and_actions_render_at_both_widths() {
    let hub = Fixture::new(json!({}));
    let (_, port) = hub.hub();
    register_search_peer(
        port,
        "1000000000000000",
        "Network review",
        "acme/service",
        "Review the release notes",
    );
    register_search_peer(
        port,
        "2000000000000000",
        "Network follow-up",
        "acme/service",
        "Check the build",
    );
    for (compact, width) in [(false, 736), (true, 560)] {
        let f = Fixture::new(json!({"default_hub":"local","hubs":{
            "local":{"url":"local://","auto_listen":false},
            "work":{"url":format!("http://127.0.0.1:{port}"),"authMode":"none","auto_listen":false}
        }}));
        let (options_path, mut options) = install_directory_provider(&f, false);
        let mut cycle = RelayLoop::new(&f);
        f.action_ok(json!({"op":"refresh_available"}));
        cycle.until(|s| s.menu("header").is_object());
        let ui = cycle.ui;
        f.send(
            ui,
            json!({"op":"test_open_panel","surface":"directory","width":if compact { 560 } else { 736 }}),
        );
        let ready = "listen_directory:local:fixture:session-1";
        let reload = "copy_reload:local:fixture:reload";
        // Keep the real human inboxes out of this mixed agent/candidate slice.
        f.send(
            ui,
            json!({"op":"test_directory_query","query":"acme/service"}),
        );
        cycle.until(|s| s["directory_matched_count"] == 2 && s.directory(ready)["enabled"] == true);
        for appearance in ["light", "dark"] {
            let s = inspect_as(&f, ui, Some(appearance));
            assert_eq!(s.directory("directory_panel")["width"], width);
            assert_eq!(s.directory("directory_panel")["height"], 440);
            assert_eq!(s.directory("dir_section:network")["text"], "In Network");
            assert_eq!(
                s.directory("dir_section:local:local")["text"],
                "Available on This Mac · local"
            );
            assert!(s.directory("directory_summary")["text"]
                .as_str()
                .unwrap()
                .ends_with("8 on this Mac"));
            for node in nodes(&s["directory_items"])
                .iter()
                .filter(|node| node["id"] == "directory_section")
            {
                assert_eq!(node["height"], 24, "{node}");
            }
            assert_eq!(s.directory(ready)["text"], "+ Listen");
            assert_eq!(
                s.directory("dir_row:candidate:local:fixture:session-1")["height"],
                52
            );
            assert!(
                s.directory("directory_shortcuts")["width"]
                    .as_f64()
                    .unwrap()
                    <= 272.0
            );
        }
        // The shared screenshot helper asserts the standard Directory width.
        if let Some(dir) = std::env::var_os("CITO_TEST_SNAPSHOT_DIR") {
            for appearance in ["light", "dark"] {
                let path = std::path::Path::new(&dir)
                    .join(format!("directory-candidates-{width}_{appearance}.png"));
                prepare_offscreen(&f, ui);
                f.send(ui, json!({"op":"test_render_png","surface":"directory","path":path,"appearance":appearance}));
                wait(|| {
                    f.output(ui, true)
                        .contains(&format!("rendered {}", path.display()))
                });
            }
        }
        let key = |key| f.send(ui, json!({"op":"test_directory_key","key":key}));
        // One step at either side of the local section lands directly on a result.
        key("up");
        assert_eq!(inspect(&f, ui)["directory_selected_index"], 1);
        key("down");
        let last_network = inspect(&f, ui)["directory_selected_id"].clone();
        key("down");
        let local = inspect(&f, ui);
        assert_eq!(local["directory_selected_index"], 4);
        assert_eq!(
            local.directory("directory_shortcuts")["text"],
            "↵ Listen   ⇧↵ Listen & Message   ⎋ Clear Search"
        );
        key("up");
        assert_eq!(inspect(&f, ui)["directory_selected_id"], last_network);
        for (query, session, action, shortcuts) in [
            (
                "#session-1",
                "session-1",
                ready,
                "↵ Listen   ⇧↵ Listen & Message   ⎋ Clear Search",
            ),
            ("Reconnect", "reload", reload, "⎋ Clear Search"),
        ] {
            f.send(ui, json!({"op":"test_directory_query","query":query}));
            cycle.until(|s| {
                s.directory("dir_section:no_network_matches").is_object()
                    && s.directory(action).is_object()
            });
            f.send(ui, json!({"op":"test_focus_field","id":"directory_table"}));
            f.send(ui, json!({"op":"test_key_event","surface":"directory","character":"\u{f700}","key_code":126}));
            if compact {
                f.send(
                    ui,
                    json!({"op":"test_resize_panel","width":480,"height":440}),
                );
            }
            for appearance in ["light", "dark"] {
                let mut s = inspect_unchecked(&f, ui, Some(appearance));
                let measured_width = s.directory("directory_panel")["width"].as_u64().unwrap();
                assert_eq!(measured_width, if compact { 480 } else { width });
                assert_eq!(s["directory_matched_count"], 0);
                assert_eq!(s["composer_open"], false);
                assert_eq!(
                    s.directory("dir_section:local:work")["text"],
                    "Available on This Mac · work"
                );
                assert_eq!(
                    s.directory("dir_section:no_network_matches")["text"],
                    "No network matches"
                );
                assert_eq!(s.directory("directory_shortcuts")["text"], shortcuts);
                let id = format!("local:fixture:{session}");
                let row = s.directory(&format!("dir_row:candidate:{id}"));
                assert_eq!(row["selected"], true, "{appearance}: {row}");
                assert_eq!(row["selection_emphasized"], true, "{appearance}: {row}");
                assert_eq!(row["background"].as_array().unwrap().len(), 4);
                assert_eq!(s["low_contrast_labels"], json!([]), "{appearance}: {row}");
                if measured_width == 480 {
                    let summary = s.directory("directory_summary");
                    assert_eq!(summary["hidden"], false);
                    assert_eq!(
                        summary["text"],
                        "0 shown · 0 matched · 0 online · 2 on this Mac"
                    );
                    assert_eq!(summary["accessibility_value"], summary["text"]);
                    let hint = s.directory("directory_shortcuts");
                    assert_eq!(hint["tooltip"], shortcuts);
                    assert_eq!(hint["accessibility_value"], shortcuts);
                    // Only the shortcut hint may give up width to the count.
                    let truncated = &mut s["truncated_labels"];
                    assert!(
                        *truncated == json!([]) || *truncated == json!(["directory_shortcuts"]),
                        "{truncated}"
                    );
                    *truncated = json!([]);
                }
                assert_snapshot_clean(&s);
                for part in ["title", "detail"] {
                    let label = s.directory(&format!("dir_candidate_{part}:{id}"));
                    assert!(
                        label["contrast"].as_f64().is_some_and(|value| value >= 4.5),
                        "{appearance}: {label}"
                    );
                }
                if session == "reload" {
                    assert_eq!(
                        s.directory(&format!("dir_candidate_detail:{id}"))["text"],
                        "Run /refresh in Fixture before listening."
                    );
                    assert_eq!(s.directory(reload)["text"], "/refresh");
                    assert_eq!(s.directory(reload)["accessibility_label"], "Copy /refresh");
                } else {
                    assert_eq!(s.directory(ready)["enabled"], true);
                }
            }
            if compact {
                f.send(
                    ui,
                    json!({"op":"test_resize_panel","width":width,"height":440}),
                );
            }
            if session == "session-1" {
                for focus in ["directory_search", "directory_table"] {
                    f.send(ui, json!({"op":"test_focus_field","id":focus}));
                    for (modifiers, repeat) in [
                        (&["option"][..], false),
                        (&["option", "shift"][..], false),
                        (&["shift"][..], true),
                    ] {
                        f.send(ui, json!({"op":"test_key_event","surface":"directory","character":"\r","key_code":36,"modifiers":modifiers,"repeat":repeat}));
                        assert_eq!(
                            inspect(&f, ui)["composer_open"],
                            false,
                            "{focus}: {modifiers:?}, repeat={repeat}"
                        );
                        assert_eq!(
                            f.frames_for(ui, "listen_session").count(),
                            0,
                            "{focus}: {modifiers:?}, repeat={repeat}"
                        );
                    }
                }
            }
        }
        // The same session advances on every eligible Hub without replacing its mounted control.
        let query = latest(&f, ui, "query_directory");
        assert_eq!(query["query"], "Reconnect");
        let previous = cycle
            .frames
            .iter()
            .rev()
            .find(|frame| frame["op"] == "directory" && frame["request_id"] == query["request_id"])
            .unwrap();
        let mut expected = previous.clone();
        let candidates = expected["local_candidates"].as_array_mut().unwrap();
        assert!(!candidates.is_empty());
        let timestamp = candidates[0]["last_active_ms"].as_u64().unwrap() + 1;
        for candidate in candidates {
            assert_eq!(candidate["session_id"], "reload");
            candidate["last_active_ms"] = json!(timestamp);
        }
        options["sessions"][2]["updated_at_ms"] = json!(timestamp);
        fs::write(&options_path, options.to_string()).unwrap();
        let mut refreshed = Value::Null;
        wait(|| {
            f.action_ok(json!({"op":"refresh_available"}));
            f.action_ok(query.clone());
            refreshed = ui_frames(&f)
                .into_iter()
                .rev()
                .find(|frame| {
                    frame["op"] == "directory" && frame["request_id"] == previous["request_id"]
                })
                .unwrap();
            refreshed["local_candidates"][0]["last_active_ms"] == timestamp
        });
        assert_eq!(refreshed, expected);

        let reload_row = "dir_row:candidate:local:fixture:reload";
        f.send(ui, json!({"op":"test_control","id":reload,"pointer":true}));
        let copied = inspect(&f, ui);
        assert_eq!(copied["clipboard"], "/refresh");
        assert_eq!(copied.directory(reload)["text"], "✓ Copied");
        for appearance in ["light", "dark"] {
            let s = inspect_frame(
                &f,
                ui,
                json!({"op":"test_inspect_menu","appearance":appearance}),
            );
            assert_snapshot_clean(&s);
            assert_eq!(s.directory(reload_row)["selection_emphasized"], true);
            let action = s.directory(reload);
            assert_eq!(action["text"], "✓ Copied");
            assert_eq!(action["border_width"], 0);
            assert!(nodes(&action["children"])
                .iter()
                .any(|child| child["text"] == "✓ Copied"
                    && child["contrast"].as_f64().is_some_and(|ratio| ratio >= 4.5)));
        }
        f.send(ui, refreshed);
        let reused = inspect(&f, ui);
        for id in [reload_row, reload] {
            assert_eq!(
                copied.directory(id)["instance"],
                reused.directory(id)["instance"],
                "{id}"
            );
        }
        assert_eq!(reused.directory(reload)["text"], "✓ Copied");
        key("shift-return");
        inspect(&f, ui);
        assert_eq!(f.frames_for(ui, "listen_session").count(), 0);
        f.send(
            ui,
            json!({"op":"test_directory_query","query":"no-such-match"}),
        );
        cycle.until(|s| s.directory("directory_reset_filters").is_object());
        key("shift-return");
        for appearance in ["light", "dark"] {
            let empty = inspect_as(&f, ui, Some(appearance));
            assert_eq!(
                empty.directory("directory_empty_heading")["text"],
                "No matching sessions or people"
            );
            assert!(empty.directory("dir_section:local:local").is_null());
            assert!(empty.directory("dir_section:network").is_null());
            assert_eq!(
                empty.directory("directory_shortcuts")["text"],
                "⎋ Clear Search"
            );
            assert_eq!(empty["composer_open"], false);
        }
        f.send(
            ui,
            json!({"op":"test_directory_query","query":"Network review"}),
        );
        let network = cycle.until(|s| {
            s["directory_matched_count"] == 1 && s.directory("dir_section:local:local").is_null()
        });
        assert_eq!(
            network.directory("dir_section:network")["text"],
            "In Network"
        );
    }
}

#[test]
fn real_daemon_pid_bound_candidate_without_an_endpoint_stays_visible() {
    let f = Fixture::new(
        json!({"default_hub":"local","hubs":{"local":{"url":"local://","auto_listen":false}}}),
    );
    install_directory_provider(&f, true);
    let mut cycle = RelayLoop::new(&f);
    f.action_ok(json!({"op":"refresh_available"}));
    let p = cycle.ui;
    f.send(
        p,
        json!({"op":"test_open_panel","surface":"directory","width":560}),
    );
    f.send(p, json!({"op":"test_directory_query","query":"#session-1"}));
    let detail = "dir_candidate_detail:local:fixture:session-1";
    let s = cycle.until(|s| s.directory(detail).is_object());
    assert_eq!(
        s.directory(detail)["text"],
        "Session endpoint not ready · Fixture · acme/service · topic"
    );
    assert!(s
        .directory("listen_directory:local:fixture:session-1")
        .is_null());
    assert!(s
        .directory("recover_directory:local:fixture:session-1")
        .is_null());
    let receipt = cycle
        .frames
        .iter()
        .rev()
        .find(|frame| {
            frame["query"] == "#session-1"
                && frame["local_candidates"][0]["session_id"] == "session-1"
        })
        .unwrap();
    let row = &receipt["local_candidates"][0];
    assert_eq!(row["hub_ready"], true);
    assert_eq!(row["endpoint_ready"], false);
    assert!(row["endpoint_pid"].is_null());
    assert_eq!(row["ready_to_listen"], false);
}

#[test]
fn directory_login_fences_the_displayed_profile_before_opening_a_browser() {
    for candidate in [false, true] {
        let mut f = Fixture::new(json!({}));
        let browser = oidc_settlement::install_delayed_role_denied_sign_in(&f);
        f.env
            .insert("CITO_BROWSER_BIN".into(), browser.display().to_string());
        if candidate {
            install_directory_provider(&f, false);
        }
        let mut relay = RelayLoop::new(&f);
        if candidate {
            f.action_ok(json!({"op":"refresh_available"}));
        }
        relay.until(|s| s.menu("menu_hub_picker").option("work").is_object());
        relay.control("open_directory");
        pick(&f, relay.ui, "directory_hub_picker", "work");
        let id = if candidate {
            "recover_directory:work:fixture:session-1"
        } else {
            "dir_empty_sign_in"
        };
        relay.until(|s| s.directory(id)["text"] == "Sign In…");
        let generation = relay
            .frames
            .iter()
            .rev()
            .flat_map(|frame| frame["hubs"].as_array().into_iter().flatten())
            .find(|hub| hub["name"] == "work")
            .unwrap()["profile_generation"]
            .clone();
        assert!(generation.is_string());
        relay.control(id);
        let queued = latest(&f, relay.ui, "hub_action");
        assert_eq!(queued["action"], "login");
        assert_eq!(queued["expected_profile_generation"], generation);
        let mut config = read_json(&f.config);
        config["hubs"]["work"]["clientId"] = json!("other-client");
        fs::write(&f.config, config.to_string()).unwrap();
        let (status, error) = f.action(queued);
        assert_eq!(status, 400, "{error}");
        assert!(
            error["error"]
                .as_str()
                .unwrap()
                .starts_with("STALE_GENERATION:"),
            "{error}"
        );
        assert!(!f.home.join("browser-invocations").exists());
    }
}

#[test]
fn local_candidates_recover_their_resolved_hub_without_listening() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["hubs"][1]["url"] = json!("https://cito.example.com");
    let mut frame = state_with_settings(cfg);
    frame["harnesses"][0]["pid_bound"] = json!(true);
    let id = "work:fixture:session-1";
    let detail = format!("dir_candidate_detail:{id}");
    let recovery = format!("recover_directory:{id}");
    let listen = format!("listen_directory:{id}");
    let candidate = json!({"hub":"work","harness":"fixture","harness_label":"Fixture","session_id":"session-1",
        "title":"Release review","cwd":"/workspace","repo":"acme/service","branch":"main",
        "ready_to_listen":true,"needs_reload":false}); // Legacy readiness envelope.
    let publish = |local: &Value| {
        send_fixture(
            &f,
            p,
            json!({"op":"directory","peers":[],"local_candidates":[local]}),
        );
    };
    let open = |style: &str| {
        f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
        f.send(
            p,
            json!({"op":"test_open_panel","surface":"directory","width":560}),
        );
    };
    let key = || {
        f.send(p, json!({"op":"test_focus_field","id":"directory_search"}));
        f.send(p, json!({"op":"test_key_event","surface":"directory","character":"\r","key_code":36,"modifiers":["shift"]}));
        assert_eq!(inspect(&f, p)["composer_open"], false);
        assert_eq!(f.frames_for(p, "listen_session").count(), 0);
    };
    for (style, raw_style) in [("legacy", 0), ("overlay", 1)] {
        for (status, auth, reason, subtitle, button, action) in [
            (
                "auth_required",
                "oidc",
                "oidc_sign_in",
                "Sign-in required",
                "Sign In…",
                Some("login"),
            ),
            (
                "auth_required",
                "oidc",
                "oidc_role_denied",
                "Account lacks required role",
                "Switch Account",
                Some("switch_account"),
            ),
            (
                "auth_required",
                "token",
                "token_rejected",
                "Access token required",
                "Edit Hub…",
                None,
            ),
            (
                "disconnected",
                "none",
                "",
                "Hub unavailable",
                "Hub Settings…",
                None,
            ),
        ] {
            let mut connected = frame.clone();
            connected["settings"]["hubs"][1]["auth_mode"] = json!(auth);
            connected["hubs"][1]["auth_mode"] = json!(auth);
            send_ui_fixture(&f, p, connected.clone());
            open(style);
            publish(&candidate);
            let ready = inspect(&f, p);
            assert_eq!(ready.directory(&listen)["text"], "+ Listen");
            assert_eq!(
                ready.directory("directory_shortcuts")["text"],
                "↵ Listen   ⇧↵ Listen & Message   ⎋ Close"
            );
            let mut blocked = connected;
            let hub = &mut blocked["hubs"][1];
            hub["status"] = json!(status);
            hub["capabilities"] = json!({"auth_reason":reason});
            hub["profile_generation"] = json!("displayed");
            send_ui_fixture(&f, p, blocked);
            // The live Hub transition must repaint before a new Directory receipt arrives.
            let changed = inspect(&f, p);
            assert_eq!(changed.directory(&recovery)["text"], button);
            key();
            let mut unavailable = candidate.clone();
            unavailable["hub_ready"] = json!(false);
            unavailable["endpoint_ready"] = json!(true);
            unavailable["ready_to_listen"] = json!(false);
            publish(&unavailable);
            for appearance in ["light", "dark"] {
                let s = inspect_as(&f, p, Some(appearance));
                assert_eq!(s.directory("directory_scroll")["scroller_style"], raw_style);
                assert_eq!(
                    s.directory("dir_section:local:work")["text"],
                    "Available on This Mac · work"
                );
                assert_eq!(s.directory(&detail)["text"], format!("{subtitle} · work"));
                assert_eq!(s.directory(&recovery)["text"], button);
                assert!(s.directory(&listen).is_null());
                assert_eq!(s.directory("directory_shortcuts")["text"], "⎋ Close");
                let summary = s.directory("directory_summary");
                let shortcuts = s.directory("directory_shortcuts");
                assert_eq!(
                    summary["text"],
                    "0 shown · 0 matched · 0 online · 1 on this Mac"
                );
                assert!(
                    shortcuts["x"].as_f64().unwrap() + shortcuts["width"].as_f64().unwrap()
                        <= summary["x"].as_f64().unwrap()
                );
                assert!(
                    summary["label_measured_width"].as_f64().unwrap()
                        <= summary["label_width"].as_f64().unwrap()
                );
            }
            key();
            let actions = f.frames_for(p, "hub_action").count();
            control(&f, p, &recovery);
            let s = inspect(&f, p);
            assert_eq!(s["directory_hub"], "");
            assert_eq!(s.menu("menu_hub_picker")["selected_id"], "personal");
            if let Some(intent) = action {
                let request = latest(&f, p, "hub_action");
                assert_eq!(f.frames_for(p, "hub_action").count(), actions + 1);
                assert_eq!(request["hub"], "work");
                assert_eq!(request["action"], intent);
                assert_eq!(request["expected_profile_generation"], "displayed");
                assert_eq!(s["directory_open"], true);
                f.send(
                    p,
                    json!({"op":"error","source_op":"hub_action","hub":"work",
                    "request_id":request["request_id"],"error":"Sign-in failed"}),
                );
                control(&f, p, "close_directory");
            } else {
                assert_eq!(f.frames_for(p, "hub_action").count(), actions);
                assert_eq!(s["directory_open"], false);
                assert_eq!(s["settings_tab"], "hubs");
                if auth == "token" {
                    assert_eq!(
                        s.settings("settings_hub_url")["text"],
                        "https://cito.example.com"
                    );
                    assert_eq!(s.settings("settings_hub_token")["hidden"], false);
                    control(&f, p, "cancel_add_hub");
                } else {
                    assert!(s.settings("add_hub_form").is_null());
                    assert!(s.settings("settings_hubs_tab")["fully_visible_rows"]
                        .as_array()
                        .unwrap()
                        .contains(&json!("settings_hub:work")));
                }
                control(&f, p, "close_settings");
            }
        }
        send_ui_fixture(&f, p, frame.clone());
        open(style);
        for (hub_ready, reload, status) in [
            (
                true,
                false,
                "Session endpoint not ready · Fixture · acme/service · main",
            ),
            (true, true, "Run /refresh in Fixture before listening."),
            (false, true, "Hub unavailable · work"),
        ] {
            let mut waiting = candidate.clone();
            waiting["hub_ready"] = json!(hub_ready);
            waiting["endpoint_ready"] = json!(reload);
            waiting["ready_to_listen"] = json!(false);
            waiting["needs_reload"] = json!(reload);
            waiting["reload_command"] = json!(reload.then_some("/refresh"));
            publish(&waiting);
            for appearance in ["light", "dark"] {
                let s = inspect_as(&f, p, Some(appearance));
                assert_eq!(s.directory(&detail)["text"], status);
                assert_eq!(
                    s.directory(&format!("copy_reload:{id}"))["text"].as_str(),
                    (hub_ready && reload).then_some("/refresh")
                );
                assert_eq!(
                    s.directory(&recovery)["text"].as_str(),
                    (!hub_ready).then_some("Hub Settings…")
                );
                assert!(s.directory(&listen).is_null());
                assert_eq!(s.directory("directory_shortcuts")["text"], "⎋ Close");
            }
            key();
        }
        control(&f, p, "close_directory");
    }
}

#[test]
fn local_rows_do_not_turn_incomplete_network_coverage_into_a_no_match() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    send_ui_fixture(&f, p, frame.clone());
    control(&f, p, "open_directory");
    let candidate = |index| {
        json!({"hub":"personal","harness":"fixture","harness_label":"Fixture",
        "session_id":format!("local-{index}"),"title":"Review","cwd":"/tmp","repo":"","branch":"",
        "hub_ready":true,"endpoint_ready":true,"ready_to_listen":true,"needs_reload":false})
    };
    let send = |warnings: Value, shown, total| {
        send_fixture(
            &f,
            p,
            json!({"op":"directory","peers":[],"warnings":warnings,
            "matched_count":0,"online_count":12,"local_candidates":(0..shown).map(candidate).collect::<Vec<_>>(),
            "local_candidate_total":total}),
        );
        inspect(&f, p)
    };
    let initial = send(json!([]), 1, 1);
    let section = "dir_section:network";
    assert!(initial
        .directory("dir_section:no_network_matches")
        .is_object());
    assert_eq!(
        initial.directory("directory_summary")["text"],
        "0 shown · 0 matched · 12 online · 1 on this Mac"
    );

    let warning = send(json!(["work: Unavailable"]), 1, 1);
    assert!(warning
        .directory("dir_section:no_network_matches")
        .is_null());
    assert_eq!(
        warning.directory("dir_section:network_incomplete")["text"],
        "Network results may be incomplete"
    );
    assert_eq!(
        warning.directory(section)["instance"],
        initial.directory(section)["instance"]
    );
    send(json!([]), 1, 1);
    frame["hubs"][1]["status"] = json!("disconnected");
    send_ui_fixture(&f, p, frame);
    let offline = inspect(&f, p);
    assert!(offline
        .directory("dir_section:network_incomplete")
        .is_object());
    let capped = send(json!([]), 50, 57);
    assert_eq!(
        capped.directory("directory_summary")["text"],
        "0 shown · 0 matched · 12 online · 57 on this Mac"
    );
    let new_total = send(json!([]), 50, 58);
    assert_eq!(
        new_total.directory("directory_summary")["text"],
        "0 shown · 0 matched · 12 online · 58 on this Mac"
    );
}

#[test]
fn structured_hub_scope_and_failed_refresh_fence_rows_counts_and_rename() {
    let work = Fixture::new(json!({}));
    let (_, work_port) = work.hub();
    let personal = Fixture::new(json!({}));
    let auth_port = port();
    personal.spawn(
        NATIVE,
        &[
            "hub",
            "--bind",
            "127.0.0.1",
            "--port",
            &auth_port.to_string(),
            "--data-dir",
            personal.state.to_str().unwrap(),
            "--auth",
            "token",
            "--token",
            "fixture-token",
        ],
        &[],
    );
    wait(|| std::net::TcpStream::connect(("127.0.0.1", auth_port)).is_ok());
    let mut f = Fixture::new(json!({"default_hub":"work","hubs":{
        "local":{"url":"local://","enabled":false},
        "work":{"url":format!("http://127.0.0.1:{work_port}"),"authMode":"none"},
        "personal":{"url":format!("http://127.0.0.1:{auth_port}"),"authMode":"none"}
    }}));
    f.env.insert("CITO_UI_RECEIPT_TIMEOUT".into(), "2".into());
    let meta = f.provider("delivered_unconfirmed");
    let mut relay = RelayLoop::new(&f);
    assert_eq!(
        f.tool(
            "cito_listen",
            json!({"hub":"work","title":"Release review","about":"Release review"}),
            meta
        )["ok"],
        true
    );
    relay.until(|s| s.menu("header").is_object());
    relay.control("open_directory");
    let ui = relay.ui;
    relay.until(|s| s.directory("directory_warning_label")["hidden"] == false);
    let search = |text| f.send(ui, json!({"op":"test_directory_query","query":text}));
    search("hub:work no-such-title");
    let empty = relay.until(|s| {
        s.directory("directory_empty_heading")["text"] == "No matching sessions or people"
    });
    assert_eq!(empty["directory_hub"], "");
    assert_eq!(empty.directory("directory_warning_label")["hidden"], true);
    assert!(empty.directory("dir_empty_sign_in").is_null());
    let covered = relay
        .frames
        .iter()
        .rev()
        .find(|frame| frame["query"] == "hub:work no-such-title")
        .unwrap();
    assert_eq!(covered["effective_scope"]["searched_hubs"], json!(["work"]));
    assert_eq!(covered["query_outcome"]["status"], "ok");

    search("hub:work Release review");
    let live = relay.until(|s| {
        s["directory_selected_id"]
            .as_str()
            .is_some_and(|id| id.starts_with("work:"))
    });
    let id = live["directory_selected_id"].as_str().unwrap();
    let copy = format!("copy_dir:{id}");
    let more = format!("more_dir:{id}");
    assert_eq!(live.directory(&copy)["enabled"], true);
    directory_command(&f, ui, &more, "Rename…");
    let rename = "directory_rename_commit";
    let title = "directory_rename_title";
    assert_eq!(
        inspect_unchecked(&f, ui, None).directory(rename)["enabled"],
        true
    );
    super::settlement::input_field_editor(&f, ui, title, "Preserved title");

    let before = f.frames_for(ui, "query_directory").count();
    search("hub:work Release review");
    wait(|| f.frames_for(ui, "query_directory").count() > before);
    let failed = latest(&f, ui, "query_directory");
    let projection = |request: &Value| {
        f.action_ok(request.clone());
        let find = || {
            ui_frames(&f).into_iter().find(|frame| {
                frame["op"] == "directory" && frame["request_id"] == request["request_id"]
            })
        };
        wait(|| find().is_some());
        find().unwrap()
    };
    // Fail Find's real MRU read, leaving Activity readable and the route resolved.
    let db = f.db("state.sqlite");
    db.execute("ALTER TABLE directory_mru RENAME TO saved_mru", &[])
        .unwrap();
    let legacy = f.action_ok(failed.clone());
    db.execute("ALTER TABLE saved_mru RENAME TO directory_mru", &[])
        .unwrap();
    assert_eq!(legacy["op"], "directory");
    assert_eq!(legacy["peers"], json!([]));
    assert_eq!(legacy["matched_count"], 0);
    assert!(legacy["warnings"][0]
        .as_str()
        .unwrap()
        .contains("directory_mru"));
    assert!(legacy.get("query_outcome").is_none());
    let receipt = || {
        ui_frames(&f)
            .into_iter()
            .find(|frame| frame["request_id"] == failed["request_id"])
    };
    wait(|| receipt().is_some());
    let error = receipt().unwrap();
    assert_eq!(error["op"], "error", "{error}");
    assert_eq!(error["source_op"], "query_directory");
    assert_eq!(
        error["effective_scope"],
        json!({"constraint":"resolved","hubs":["work"],"searched_hubs":[]})
    );
    assert!(error.get("peers").is_none());
    assert!(error.get("query_outcome").is_none());
    f.send(ui, error.clone());
    let held = inspect_mounted(&f, ui);
    assert_eq!(held.directory(title)["text"], "Preserved title");
    assert_eq!(held.directory(rename)["enabled"], false);
    control(&f, ui, rename);
    control(&f, ui, "directory_rename_cancel");
    let stale = inspect_mounted(&f, ui);
    assert_eq!(stale["directory_selected_id"], id);
    assert_eq!(stale.directory(&copy)["enabled"], false);
    assert_eq!(stale.directory(&more)["enabled"], false);
    assert_eq!(
        stale.directory("directory_summary")["text"],
        format!(
            "Stale · {}",
            live.directory("directory_summary")["text"]
                .as_str()
                .unwrap()
        )
    );
    let notice = stale.directory("directory_warning_label");
    assert_eq!(
        notice["text"],
        "Cannot refresh Directory. Previous results are stale."
    );
    assert_eq!(notice["tooltip"], error["error"]);
    assert_eq!(stale.directory("directory_query_retry")["enabled"], true);
    assert_eq!(f.frames_for(ui, "rename_session").count(), 0);
    assert_eq!(f.frames_for(ui, "query_directory").count(), before + 1);
    control(&f, ui, "directory_query_retry");
    let fresh = latest(&f, ui, "query_directory");
    f.send(ui, projection(&fresh));
    let recovered = inspect(&f, ui);
    assert_eq!(recovered.directory(&copy)["enabled"], true);
    assert_eq!(
        recovered.directory("directory_summary")["text"],
        live.directory("directory_summary")["text"]
    );
    assert_eq!(
        recovered.directory("directory_warning_label")["hidden"],
        true
    );
    directory_command(&f, ui, &more, "Rename…");
    super::settlement::input_field_editor(&f, ui, title, "Preserved title");
    let before = f.frames_for(ui, "query_directory").count();
    search("hub:work Release review");
    wait(|| f.frames_for(ui, "query_directory").count() > before);
    let late = projection(&latest(&f, ui, "query_directory"));
    let mut malformed = late.clone();
    malformed["peers"] = json!("not an array");
    f.send(ui, malformed);
    wait(|| f.frames_for(ui, "query_directory").count() == before + 2);
    let retry = latest(&f, ui, "query_directory");
    // The retry has no result projection; it must stop instead of looping.
    f.send(
        ui,
        json!({"op":"directory","request_id":retry["request_id"]}),
    );
    f.send(ui, late);
    let held = inspect_unchecked(&f, ui, None);
    assert_eq!(held.directory(title)["text"], "Preserved title");
    assert_eq!(held.directory(rename)["enabled"], false);
    control(&f, ui, rename);
    assert_eq!(f.frames_for(ui, "rename_session").count(), 0);
    assert_eq!(f.frames_for(ui, "query_directory").count(), before + 2);
    control(&f, ui, "directory_rename_cancel");
    let stale = inspect(&f, ui);
    assert_eq!(stale["directory_selected_id"], id);
    assert_eq!(stale.directory(&copy)["enabled"], false);
    assert_eq!(stale.directory("directory_query_retry")["enabled"], true);
    assert!(stale.directory("directory_summary")["text"]
        .as_str()
        .unwrap()
        .starts_with("Stale · "));
    control(&f, ui, "directory_query_retry");
    let fresh = latest(&f, ui, "query_directory");
    f.send(ui, projection(&fresh));
    let recovered = inspect(&f, ui);
    assert_eq!(recovered.directory(&copy)["enabled"], true);
    assert_eq!(
        recovered.directory("directory_summary")["text"],
        live.directory("directory_summary")["text"]
    );
    let before = f.frames_for(ui, "query_directory").count();
    search("hub:work Release review");
    wait(|| {
        f.frames_for(ui, "query_directory").count() == before + 2
            && inspect(&f, ui).directory("directory_query_retry")["enabled"] == true
    });
    let timed_out = inspect(&f, ui);
    assert_eq!(timed_out.directory(&copy)["enabled"], false);
    assert_eq!(timed_out["directory_selected_id"], id);
    assert_eq!(f.frames_for(ui, "query_directory").count(), before + 2);

    for (hub, query, heading, status) in [
        ("", "hub:unconfigured", "Search Hub not resolved", "unknown"),
        (
            "work",
            "hub:personal",
            "Conflicting Hub filters",
            "conflict",
        ),
    ] {
        pick(&f, ui, "directory_hub_picker", hub);
        search(query);
        wait(|| latest(&f, ui, "query_directory")["query"] == query);
        let result = projection(&latest(&f, ui, "query_directory"));
        assert_eq!(result["effective_scope"]["constraint"], status, "{result}");
        f.send(ui, result);
        let distinct = inspect(&f, ui);
        assert_eq!(
            distinct.directory("directory_empty_heading")["text"],
            heading
        );
        assert!(distinct.directory("directory_reset_filters").is_null());
    }
}

#[test]
fn directory_escape_clears_the_focused_search_before_the_draft() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    control(&f, p, "open_directory");
    send_fixture(&f, p, json!({"op":"directory","peers":[peer("review")]}));
    control(&f, p, "msg_dir:personal:review");
    super::settlement::input_field_editor(&f, p, "composer_input", "Draft to keep");
    f.send(p, json!({"op":"test_key_event","surface":"directory","character":"\r","key_code":36,"modifiers":["shift"]}));
    f.send(p, json!({"op":"test_settings_input","id":"composer_input","value":"Second line","via_editor":true}));
    let editing = inspect(&f, p);
    assert_eq!(
        editing.directory("directory_shortcuts")["text"],
        "↵ Send    ⎋ Close Draft"
    );
    let destination = editing.directory("composer_destination");
    let target = editing.directory("composer_target");
    let input = editing.directory("composer_input");
    let send = editing.directory("composer_send");
    let coord = |node: &Value, key: &str| node[key].as_f64().unwrap();
    assert_eq!(input["x"], target["x"]);
    assert!(coord(&destination, "y") > coord(&input, "y") + coord(&input, "height"));
    assert!(coord(&input, "x") + coord(&input, "width") <= coord(&send, "x"));
    assert!(
        coord(&input, "height") > 24.0,
        "{input}; editors: {}",
        editing["field_editors"]
    );

    f.send(p, json!({"op":"test_directory_key","key":"command-f"}));
    f.send(
        p,
        json!({"op":"test_key_event","surface":"directory","character":"r","key_code":15}),
    );
    let searching = inspect(&f, p);
    assert_eq!(searching.directory("directory_search")["text"], "r");
    assert_eq!(
        searching.directory("directory_shortcuts")["text"],
        "⎋ Clear Search"
    );
    f.send(
        p,
        json!({"op":"test_key_event","surface":"directory","character":"\u{1b}","key_code":53}),
    );
    let cleared = inspect(&f, p);
    assert_eq!(latest(&f, p, "query_directory")["query"], "");
    assert_eq!(cleared.directory("directory_search")["text"], "");
    assert_eq!(
        cleared.directory("composer_input")["text"],
        "Draft to keep\nSecond line"
    );
    assert_eq!(
        cleared.directory("directory_shortcuts")["text"],
        "⎋ Close Draft"
    );
    assert_eq!(f.frames_for(p, "send_signal").count(), 0);
}

#[test]
fn empty_healthy_directory_guides_setup_but_filtered_empty_results_offer_reset() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state_with_settings(settings()));
    let publish = || send_fixture(&f, p, json!({"op":"directory","peers":[]}));
    control(&f, p, "open_directory");
    let loading = inspect(&f, p);
    let mounted = [
        "directory_empty_state",
        "directory_empty_heading",
        "directory_empty_detail",
        "directory_type_picker",
        "directory_hub_picker",
    ];
    assert_eq!(loading.directory("directory_loading")["hidden"], false);
    publish();
    for style in ["legacy", "overlay"] {
        f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
        for appearance in ["light", "dark"] {
            let s = inspect_as(&f, p, Some(appearance));
            assert_eq!(
                s.directory("directory_empty_heading")["text"],
                "No sessions or people yet"
            );
            assert_eq!(
                s.directory("directory_empty_detail")["text"],
                "Set up an agent app, then open a session to find it here."
            );
            assert_eq!(
                s.directory("directory_open_apps")["text"],
                "Set Up Agent Apps…"
            );
            assert!(s.directory("directory_reset_filters").is_null());
            assert_eq!(
                s.directory("directory_summary")["text"],
                "0 shown · 0 matched · 0 online"
            );
        }
        f.send(p, json!({"op":"test_directory_query","query":"missing"}));
        publish();
        f.send(
            p,
            json!({"op":"test_control","id":"directory_reset_filters","focus_only":true}),
        );
        let reset = inspect(&f, p).directory("directory_reset_filters");
        f.send(
            p,
            json!({"op":"test_resize_panel","width":480,"height":420}),
        );
        publish();
        for appearance in ["light", "dark"] {
            let s = inspect_as(&f, p, Some(appearance));
            assert_eq!(
                s.directory("directory_empty_heading")["text"],
                "No matching sessions or people"
            );
            assert_eq!(
                s.directory("directory_reset_filters")["text"],
                "Reset Filters"
            );
            assert!(s.directory("directory_open_apps").is_null());
            for id in mounted {
                let prior = loading.directory(id);
                assert!(prior["instance"].is_string(), "{id}: {prior}");
                assert_eq!(s.directory(id)["instance"], prior["instance"], "{id}");
            }
            let button = s.directory("directory_reset_filters");
            assert_eq!(button["instance"], reset["instance"]);
            assert_eq!(button["focused"], true);
            assert_eq!(s.directory("directory_empty_heading")["font_size"], 17);
            assert_eq!(s.directory("directory_empty_detail")["font_size"], 12);
        }
        control(&f, p, "directory_reset_filters");
        publish();
    }
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"warnings":["work: Hub temporarily unavailable"]}),
    );
    let partial = inspect(&f, p);
    assert_eq!(
        partial.directory("directory_empty_heading")["text"],
        "Directory results may be incomplete"
    );
    assert_eq!(partial.directory("dir_empty_retry")["text"], "Retry Search");
    assert!(partial.directory("directory_reset_filters").is_null());
    control(&f, p, "dir_empty_retry");
    publish();
    control(&f, p, "directory_open_apps");
    let s = inspect(&f, p);
    assert_eq!(s["settings_open"], true);
    assert_eq!(s["settings_tab"], "apps");
    assert_eq!(s["directory_open"], false);
}

#[test]
fn settled_directory_watches_only_daemon_resolved_hubs_and_membership() {
    let work = Fixture::new(json!({}));
    let archive = Fixture::new(json!({}));
    let (_, work_port) = work.hub();
    let (_, archive_port) = archive.hub();
    let f = Fixture::new(
        json!({"default_hub":"work","hub_order":["work","archive","local"],"hubs":{
            "local":{"url":"local://","enabled":false},
            "host":{"url":format!("http://127.0.0.1:{}",port()),"authMode":"none","enabled":false},
            "missing":{"url":format!("http://127.0.0.1:{}",port()),"authMode":"none","enabled":false},
            "work":{"url":format!("http://127.0.0.1:{work_port}"),"authMode":"none"},
            "archive":{"url":format!("http://127.0.0.1:{archive_port}"),"authMode":"none","enabled":false}
        }}),
    );
    f.recording_daemon();
    wait(|| f.snapshot()["directory_online_count"] == 1);
    let ui = start(&f);
    let queries = || f.frames_for(ui, "query_directory").count();
    let settle = |op, query: &str| {
        let action = latest(&f, ui, op);
        assert_eq!(action["hub"], inspect_mounted(&f, ui)["directory_hub"]);
        assert_eq!(action["query"], query);
        f.action_ok(action.clone());
        let receipt = || {
            ui_frames(&f).into_iter().find(|frame| {
                frame["op"] == "directory" && frame["request_id"] == action["request_id"]
            })
        };
        wait(|| receipt().is_some());
        let frame = receipt().unwrap();
        f.send(ui, frame.clone());
        inspect_mounted(&f, ui);
        frame["effective_scope"].clone()
    };
    let search = |query: &str| {
        let before = queries();
        f.send(ui, json!({"op":"test_directory_query","query":query}));
        let scope = settle("query_directory", query);
        assert_eq!(queries(), before + 1);
        scope
    };
    let observe = |frame: &Value, refresh: Option<&str>| {
        let before = queries();
        f.send(ui, frame.clone());
        let mounted = inspect_mounted(&f, ui);
        assert_eq!(
            queries(),
            before + usize::from(refresh.is_some()),
            "Expected refresh: {refresh:?}"
        );
        if let Some(query) = refresh {
            settle("query_directory", query);
        }
        mounted
    };
    let toggle = |hub: &str, enabled| {
        f.action_ok(json!({"op":"setup_toggle_hub","hub":hub,"enabled":enabled}));
        f.snapshot()
    };
    let authority = |hub, user, previous: &Value| {
        f.action_ok(
            json!({"op":"setup_save_hub","edit":true,"original_name":hub,"name":hub,"user":user}),
        );
        let mut frame = f.snapshot();
        let owner = |state: &Value| {
            state["hubs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["name"] == hub)
                .unwrap()["action_authority"]
                .clone()
        };
        assert_ne!(owner(&frame), owner(previous));
        // Deliver the real authority transition before its revision, isolating the two triggers.
        frame["directory_revision"] = previous["directory_revision"].clone();
        frame
    };
    let initial = f.snapshot();
    f.send(ui, initial.clone());
    f.send(ui, json!({"op":"test_open_panel","surface":"directory"}));
    assert_eq!(settle("open_directory", "")["all_hubs"], true);
    let typed = "hub:work";
    let scope = search(typed);
    assert_eq!(scope["hubs"], json!(["work"]));
    assert!(scope.get("all_hubs").is_none());
    let mounted = inspect_mounted(&f, ui);
    let copy = format!(
        "copy_dir:{}",
        mounted["directory_selected_id"].as_str().unwrap()
    );
    let check = |s: Value| {
        assert_eq!(s.directory(&copy)["enabled"], true);
        assert_eq!(
            s.directory(&copy)["instance"],
            mounted.directory(&copy)["instance"]
        );
    };
    let both = toggle("archive", true);
    assert_eq!(
        both["directory_revision"]["order"],
        json!(["work", "archive"])
    );
    assert_eq!(
        both["directory_revision"]["by_hub"]["work"],
        initial["directory_revision"]["by_hub"]["work"]
    );
    check(observe(&both, None));
    // The other observer changes only archive. Consume the passive SSE-driven state,
    // not get_snapshot (which would also schedule a Directory read).
    let observer = cito_native::core::transport::HubClient::new(
        "archive".into(),
        json!({"url":format!("http://127.0.0.1:{archive_port}"),"authMode":"none"}),
        "alice",
        None,
    );
    wait(|| {
        ui_frames(&f).iter().any(|frame| {
            frame["hubs"][1]["human_control_revision"] == 1
                && frame["hubs"][1]["capabilities"]["sse_live"] == true
        })
    });
    observer
        .human_request(
            "human_inbox_update",
            &json!({"expected_control_revision":1,"paused":true}),
        )
        .unwrap();
    let paused = || {
        ui_frames(&f).into_iter().find(|frame| {
            frame["hubs"][1]["human_control_revision"] == 2
                && frame["hubs"][1]["human_paused"] == true
        })
    };
    wait(|| paused().is_some());
    let paused = paused().unwrap();
    assert_eq!(
        paused["directory_revision"]["by_hub"]["work"],
        both["directory_revision"]["by_hub"]["work"]
    );
    assert_ne!(
        paused["directory_revision"]["by_hub"]["archive"],
        both["directory_revision"]["by_hub"]["archive"]
    );
    check(observe(&paused, None));
    let archive_changed = authority("archive", "bob", &paused);
    check(observe(&archive_changed, None));
    let revised = f.snapshot();
    assert_ne!(
        revised["directory_revision"]["by_hub"]["archive"],
        both["directory_revision"]["by_hub"]["archive"]
    );
    check(observe(&revised, None));
    let work_changed = authority("work", "bob", &revised);
    observe(&work_changed, Some(typed));
    let revised = f.snapshot();
    assert_ne!(
        revised["directory_revision"]["by_hub"]["work"],
        work_changed["directory_revision"]["by_hub"]["work"]
    );
    observe(&revised, Some(typed));
    assert_eq!(search("hub:archive")["hubs"], json!(["archive"]));
    assert_eq!(search("alice")["all_hubs"], true);
    let changed = authority("archive", "alice", &revised);
    observe(&changed, Some("alice"));
    observe(&f.snapshot(), Some("alice"));
    f.action_ok(json!({"op":"setup_reorder_hub","hub":"archive","direction":"up"}));
    let reordered = f.snapshot();
    assert_eq!(
        reordered["directory_revision"]["order"],
        json!(["archive", "work"])
    );
    observe(&reordered, Some("alice"));
    for (query, constraint) in [
        ("hub:missing", "unknown"),
        ("hub:work hub:archive", "conflict"),
    ] {
        assert_eq!(search(query)["constraint"], constraint);
        if constraint == "unknown" {
            observer
                .human_request(
                    "human_inbox_update",
                    &json!({"expected_control_revision":2,"paused":false}),
                )
                .unwrap();
            let resumed = || {
                ui_frames(&f).into_iter().find(|frame| {
                    frame["hubs"][0]["name"] == "archive"
                        && frame["hubs"][0]["human_control_revision"] == 3
                })
            };
            wait(|| resumed().is_some());
            observe(&resumed().unwrap(), None);
        }
        let previous = f.snapshot();
        let changed = authority(
            "archive",
            if constraint == "unknown" {
                "bob"
            } else {
                "alice"
            },
            &previous,
        );
        observe(&changed, None);
        let revised = f.snapshot();
        assert_ne!(
            revised["directory_revision"]["by_hub"]["archive"],
            previous["directory_revision"]["by_hub"]["archive"]
        );
        observe(&revised, None);
        let refresh = (constraint == "conflict").then_some(query);
        observe(&toggle("archive", false), refresh);
        if constraint == "conflict" {
            assert_eq!(
                inspect_mounted(&f, ui).directory("directory_empty_heading")["text"],
                "Search Hub not resolved"
            );
        }
        observe(&toggle("archive", true), refresh);
        if constraint == "unknown" {
            let before = queries();
            f.send(ui, toggle("missing", true));
            assert_eq!(settle("query_directory", query)["hubs"], json!(["missing"]));
            assert_eq!(queries(), before + 1);
            observe(&toggle("missing", false), Some(query));
        } else {
            observe(&toggle("missing", true), None);
            observe(&toggle("missing", false), None);
        }
    }
    // Existing profiles may collide in case even though Setup disallows creating such names.
    let mut config: Value = serde_json::from_slice(&fs::read(&f.config).unwrap()).unwrap();
    config["hubs"]["Work"] =
        json!({"url":format!("http://127.0.0.1:{}",port()),"authMode":"none","enabled":false});
    fs::write(&f.config, config.to_string()).unwrap();
    let transition = |query: &str, hub: &str, heading: &str| {
        assert_eq!(search(query)["hubs"], json!(["work"]));
        let before = queries();
        f.send(ui, toggle(hub, true));
        let pending = inspect_mounted(&f, ui);
        assert_eq!(queries(), before + 1);
        if hub == "Work" {
            let id = format!(
                "copy_dir:{}",
                pending["directory_selected_id"].as_str().unwrap()
            );
            assert_eq!(pending.directory(&id)["enabled"], false);
        }
        let scope = settle("query_directory", query);
        assert_eq!(
            scope["constraint"],
            if hub == "Work" { "unknown" } else { "conflict" }
        );
        assert_eq!(
            inspect_mounted(&f, ui).directory("directory_empty_heading")["text"],
            heading
        );
        f.send(ui, toggle(hub, false));
        assert_eq!(settle("query_directory", query)["hubs"], json!(["work"]));
        assert_eq!(queries(), before + 2);
    };
    transition("hub:WORK", "Work", "Search Hub not resolved");
    transition("hub:work host:@alice", "host", "Conflicting Hub filters");
    assert_eq!(search("hub:work")["hubs"], json!(["work"]));
    observe(&toggle("Work", true), None);
    observe(&toggle("Work", false), None);
    pick(&f, ui, "directory_hub_picker", "work");
    assert_eq!(
        settle("query_directory", "hub:work")["hubs"],
        json!(["work"])
    );
    transition("host:@alice", "host", "Conflicting Hub filters");
    assert_eq!(search("hub:archive")["constraint"], "conflict");
    observe(&toggle("archive", false), Some("hub:archive"));
    observe(&toggle("archive", true), Some("hub:archive"));
    pick(&f, ui, "directory_hub_picker", "");
    settle("query_directory", "hub:archive");
    assert_eq!(search("")["all_hubs"], true);
}

#[test]
fn scoped_directory_receipts_update_a_mounted_rename_and_same_count_swap() {
    let f = Fixture::new(
        json!({"default_hub":"local","hubs":{"local":{"url":"local://","auto_listen":false}}}),
    );
    let (path, mut options) = install_directory_provider(&f, false);
    f.recording_daemon();
    let ui = start(&f);
    let listen = |session| {
        f.tool(
            "cito_listen",
            json!({"hub":"local", "about":"Directory fixture"}),
            json!({"expected_harness":"fixture","expected_session_id":session}),
        )
    };
    assert_eq!(listen("session-1")["ok"], true);
    let identity = |snapshot: &Value, session: &str| {
        snapshot["listeners"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["session_id"] == session)
            .unwrap_or_else(|| panic!("Missing {session}: {snapshot}"))["scoped_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let initial = f.snapshot();
    let first_id = identity(&initial, "session-1");
    f.send(ui, initial.clone());
    f.send(ui, json!({"op":"test_open_panel","surface":"directory"}));
    f.send(ui, f.action_ok(latest(&f, ui, "open_directory")));
    inspect(&f, ui);
    pick(&f, ui, "directory_type_picker", "dir_harness:fixture");
    f.send(ui, f.action_ok(latest(&f, ui, "query_directory")));
    let before = inspect(&f, ui);
    assert_eq!(before["directory_selected_id"], first_id);
    let title_id = format!("dir_title:{first_id}");
    let title = before.directory(&title_id);
    assert!(title["instance"].is_string(), "{title}");
    assert_eq!(title["font_size"], 13);
    assert_eq!(before.directory("dir_section:network")["font_size"], 13);
    let queries = || f.frames_for(ui, "query_directory").count();
    let before_rename = queries();
    f.action_ok(json!({"op":"rename_session","hub":"local","harness":"fixture","session_id":"session-1","title":"Updated review"}));
    let renamed = f.snapshot();
    assert_eq!(
        renamed["directory_online_count"],
        initial["directory_online_count"]
    );
    f.send(ui, renamed);
    inspect(&f, ui);
    assert_eq!(queries(), before_rename + 1);
    f.send(ui, f.action_ok(latest(&f, ui, "query_directory")));
    let renamed = inspect(&f, ui);
    assert_eq!(renamed.directory(&title_id)["text"], "Updated review");
    assert_eq!(renamed.directory(&title_id)["instance"], title["instance"]);
    assert_eq!(renamed["directory_selected_id"], first_id);

    // Deliver only the final producer snapshot across the same-count swap.
    // Neither the Activity fields nor the network count need to change.
    f.action_ok(
        json!({"op":"unlisten_session","hub":"local","harness":"fixture","session_id":"session-1"}),
    );
    options["session_id"] = json!("session-2");
    fs::write(path, options.to_string()).unwrap();
    assert_eq!(listen("session-2")["ok"], true);
    let swapped = f.snapshot();
    let second_id = identity(&swapped, "session-2");
    assert_ne!(second_id, first_id);
    assert_eq!(
        swapped["directory_online_count"],
        initial["directory_online_count"]
    );
    let before_swap = queries();
    f.send(ui, swapped);
    inspect(&f, ui);
    assert_eq!(queries(), before_swap + 1);
    f.send(ui, f.action_ok(latest(&f, ui, "query_directory")));
    let mounted = inspect(&f, ui);
    assert_eq!(mounted["directory_selected_id"], second_id);
    assert!(mounted.directory(&title_id).is_null());
    assert_eq!(
        mounted.directory("directory_table")["instance"],
        before.directory("directory_table")["instance"]
    );
}

#[test]
fn local_candidate_quick_select_and_correlated_listen_promote_without_sending() {
    let f = Fixture::new(
        json!({"default_hub":"local","hubs":{"local":{"url":"local://","auto_listen":false}}}),
    );
    let (options_path, mut options) = install_directory_provider(&f, false);
    let mut cycle = RelayLoop::new(&f);
    f.action_ok(json!({"op":"refresh_available"}));
    cycle.until(|s| s.menu("header").is_object());
    let ui = cycle.ui;
    let key = |key| f.send(ui, json!({"op":"test_directory_key","key":key}));
    f.send(
        ui,
        json!({"op":"test_open_panel","surface":"directory","quick_select":true}),
    );
    cycle.until(|s| {
        s.directory("directory_type_picker")
            .option("dir_harness:fixture")
            .is_object()
    });
    pick(&f, ui, "directory_type_picker", "dir_harness:fixture");
    f.send(
        ui,
        json!({"op":"test_directory_query","query":"#session-1"}),
    );
    let ready = "listen_directory:local:fixture:session-1";
    let local =
        cycle.until(|s| s.directory(ready).is_object() && s["directory_selected_index"] == 2);
    assert_eq!(
        local.directory("dir_section:local:")["text"],
        "Available on This Mac"
    );
    assert_eq!(
        local.directory("dir_section:no_network_matches")["text"],
        "No network matches"
    );
    f.send(
        ui,
        json!({"op":"test_clipboard","text":"Original clipboard"}),
    );
    key("return");
    let listening = inspect(&f, ui);
    assert_eq!(listening["directory_open"], true);
    assert_eq!(listening["composer_open"], false);
    assert_eq!(listening["clipboard"], "Original clipboard");
    assert_eq!(f.frames_for(ui, "listen_session").count(), 1);
    assert!(f
        .frames_for(ui, "record_directory_reference")
        .next()
        .is_none());
    let listen = latest(&f, ui, "listen_session");
    assert_eq!(listen["session_id"], "session-1");
    assert_eq!(
        listen["expected_authority"],
        f.snapshot()["hubs"][0]["action_authority"]
    );
    assert!(listen["expected_authority"]["instance"].is_string());
    assert!(listen.get("title").is_none());
    let promoted = cycle.until(|s| {
        s["directory_matched_count"] == 1 && !s.directory("dir_section:network").is_null()
    });
    assert_eq!(promoted["composer_open"], false);
    assert_eq!(promoted["directory_selected_index"], 1);
    assert!(promoted.directory(ready).is_null());
    let (_, _, receipt) = cycle.results.iter().find(|(a, _, _)| a == &listen).unwrap();
    assert_eq!(promoted["directory_selected_id"], receipt["scoped_id"]);
    assert!(cycle.frames.iter().any(|frame| frame["op"] == "directory"
        && frame["query"] == "#session-1"
        && frame["peers"][0]["session_id"] == "session-1"));
    f.send(ui, json!({"op":"test_directory_query","query":""}));

    // With another network peer already selected, step to the candidate before
    // enrollment. Keep the composer closed until the actual receipt is relayed.
    options["session_id"] = json!("session-2");
    fs::write(options_path, options.to_string()).unwrap();
    cycle.until(|s| {
        s.directory("listen_directory:local:fixture:session-2")
            .is_object()
    });
    key("down");
    key("shift-return");
    let listen_and_message = latest(&f, ui, "listen_session");
    assert_eq!(listen_and_message["session_id"], "session-2");
    assert!(listen_and_message.get("title").is_none());
    assert_eq!(inspect(&f, ui)["composer_open"], false);
    cycle.pump();
    let (_, status, result) = cycle
        .results
        .iter()
        .find(|(action, _, _)| action == &listen_and_message)
        .unwrap();
    assert_eq!(*status, 200, "{result}");
    let target = result["scoped_id"].clone();
    assert!(target.is_string(), "{result}");
    cycle.until(|s| s["composer_open"] == true && s["directory_selected_id"] == target);
    for appearance in ["light", "dark"] {
        let composed = inspect_as(&f, ui, Some(appearance));
        assert_eq!(composed["composer_target"], target);
        assert_eq!(
            composed.directory("directory_shortcuts")["text"],
            "↵ Send    ⎋ Close Draft"
        );
        assert_eq!(composed.directory("composer_input")["text"], "");
    }
    assert!(f.frames_for(ui, "send_signal").next().is_none());
}

#[test]
fn directory_search_renders_ranked_daemon_snippets_and_pasted_addresses() {
    let hub = Fixture::new(json!({}));
    let (_, port) = hub.hub();
    let f = Fixture::new(json!({"default_hub":"work","hubs":{
        "work":{"url":format!("http://127.0.0.1:{port}"),"authMode":"none"},
        "local":{"url":"local://","enabled":false}
    }}));
    let address = "work:bob/agent#2000";
    let about = format!(
        "{}File the archive by Friday. {}Reference: {address}",
        "It is in a list. ".repeat(8),
        "I will file it. ".repeat(8)
    );
    let ids = ["1000000000000000", "2000000000000000", "0000000000000000"];
    for (suffix, title, repo, prose) in [
        (ids[0], "Archive review", "", ""),
        (ids[1], "Release review", "acme/archive", ""),
        (ids[2], "Notes", "", about.as_str()),
    ] {
        register_search_peer(port, suffix, title, repo, prose);
    }
    let mut cycle = RelayLoop::new(&f);
    cycle.until(|s| s.menu("header").is_object());
    cycle.control("open_directory");
    let ui = cycle.ui;
    let query = |text| f.send(ui, json!({"op":"test_directory_query","query":text}));
    query("archive");
    let scope_ids = ids.map(|suffix| format!("work:bob-{suffix}"));
    let [title_id, repo_id, about_id] = scope_ids.each_ref();
    let initial = cycle
        .until(|s| s["directory_matched_count"] == 3 && s["directory_selected_id"] == *title_id);
    let snippet_id = format!("dir_meta:{about_id}");
    let meta = initial.directory(&snippet_id);
    assert_eq!(meta["hidden"], false);
    let frame = cycle
        .frames
        .iter()
        .rev()
        .find(|frame| frame["op"] == "directory" && frame["query"] == "archive")
        .unwrap();
    let peers = frame["peers"].as_array().unwrap();
    assert_eq!(
        peers
            .iter()
            .map(|p| p["scoped_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        scope_ids
    );
    let snippet = peers[2]["display_about"].as_str().unwrap();
    assert!(
        snippet.starts_with('…') && snippet.contains("File the archive by Friday"),
        "{snippet}"
    );
    assert!(meta["text"].as_str().unwrap().ends_with(snippet), "{meta}");
    assert!(!meta["text"].as_str().unwrap().contains(&about));
    assert!(
        meta["label_measured_width"].as_f64().unwrap() <= meta["label_width"].as_f64().unwrap(),
        "{meta}"
    );

    let key = |key| f.send(ui, json!({"op":"test_directory_key","key":key}));
    key("down");
    let selected = inspect(&f, cycle.ui);
    assert_eq!(selected["directory_selected_id"], *repo_id);
    key("down");
    assert_eq!(inspect(&f, cycle.ui)["directory_selected_id"], *about_id);
    let copy = format!("copy_dir:{repo_id}");
    f.send(
        ui,
        json!({"op":"test_clipboard","text":"Previous clipboard contents"}),
    );
    assert_eq!(inspect(&f, ui)["clipboard"], "Previous clipboard contents");
    assert!(f.rows("SELECT scoped_id FROM directory_mru").is_empty());
    key("up");
    cycle.control(&copy);
    let copied = inspect(&f, cycle.ui);
    assert_eq!(copied["clipboard"], address);
    assert_eq!(copied.directory(&copy)["text"], "✓ Copied");
    cycle.pump();
    let history = f.rows("SELECT scoped_id FROM directory_mru");
    assert_eq!(history, vec![json!({"scoped_id":repo_id})]);

    for gesture in ["command-f", "command-a", "command-v"] {
        key(gesture);
    }
    let exact = cycle
        .until(|s| s["directory_matched_count"] == 1 && s["directory_selected_id"] == *repo_id);
    assert_eq!(exact.directory("directory_search")["text"], address);
    assert!(exact.directory(&snippet_id).is_null());

    query("archive");
    let ranked = cycle
        .until(|s| s["directory_matched_count"] == 3 && s["directory_selected_id"] == *repo_id);
    assert_eq!(ranked["directory_selected_index"], 1);
    key("down");
    assert_eq!(inspect(&f, cycle.ui)["directory_selected_id"], *title_id);
}

#[test]
fn quick_select_resets_on_correlated_rank_inversion_but_not_same_selector_refresh() {
    let hub = Fixture::new(json!({}));
    let (_, port) = hub.hub();
    let f = Fixture::new(json!({"default_hub":"work","hubs":{
        "work":{"url":format!("http://127.0.0.1:{port}"),"authMode":"none"},
        "local":{"url":"local://","enabled":false}
    }}));
    // Enough rows to scroll at the actual Quick-Select viewport size.
    for i in 0..9 {
        register_search_peer(port, &format!("{i:016x}"), "Notes", "", "");
    }
    let previous = "work:bob-a000000000000000";
    let first = "work:bob-b000000000000000";
    register_search_peer(port, "a000000000000000", "Notes", "", "File the archive");
    register_search_peer(port, "b000000000000000", "Archive review", "", "");
    let mut cycle = RelayLoop::new(&f);
    cycle.until(|s| s.menu("header").is_object());
    let ui = cycle.ui;
    let open = || f.send(ui, json!({"op":"test_open_quick_select"}));
    let key = |key| f.send(ui, json!({"op":"test_directory_key","key":key}));
    open();
    let initial = cycle.until(|s| {
        s["directory_matched_count"]
            .as_u64()
            .is_some_and(|n| n >= 11)
    });
    let count = initial["directory_matched_count"].as_u64().unwrap();
    let mut before = initial;
    for _ in 1..count {
        if before["directory_selected_id"] == previous {
            break;
        }
        key("down");
        let after = inspect(&f, ui);
        assert_eq!(
            after["directory_selected_index"].as_u64().unwrap(),
            before["directory_selected_index"].as_u64().unwrap() + 1
        );
        before = after;
    }
    let offset = before.directory("directory_scroll")["content_y"]
        .as_f64()
        .unwrap();
    assert!(offset > 0.0);
    assert_eq!(before["directory_selected_id"], previous);
    assert_eq!(before["directory_selection_visible"], true);

    register_search_peer(port, "f000000000000000", "Notes", "", "");
    open(); // Same-selector request against a changed real daemon inventory.
    let refreshed = cycle.until(|s| s["directory_matched_count"] == count + 1);
    assert_eq!(refreshed["directory_selected_id"], previous);
    assert_eq!(
        refreshed["directory_selected_index"],
        before["directory_selected_index"]
    );
    assert_eq!(refreshed.directory("directory_scroll")["content_y"], offset);

    f.send(ui, json!({"op":"test_directory_query","query":"archive"}));
    let pending = inspect(&f, ui);
    assert_eq!(pending["directory_selected_id"], previous);
    assert_eq!(pending.directory("directory_scroll")["content_y"], offset);
    let settled = cycle.until(|s| s["directory_matched_count"] == 2);
    assert_eq!(settled["directory_selected_id"], first);
    assert_eq!(settled["directory_selected_index"], 1);
    assert_eq!(settled.directory("directory_scroll")["content_y"], 0);
    key("down");
    let survivor = inspect(&f, ui);
    assert_eq!(survivor["directory_selected_id"], previous);
    assert_eq!(survivor["directory_selected_index"], 2);
    assert_eq!(survivor.directory("directory_scroll")["content_y"], 0);
}

#[test]
fn directory_warning_tooltip_keeps_the_hub_name_but_not_raw_auth_diagnostics() {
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
    let f = Fixture::new(json!({"hubs":{"local":{"url":"local://"},
        "work":{"url":format!("http://127.0.0.1:{hub_port}"),"authMode":"none"}}}));
    let mut cycle = RelayLoop::new(&f);
    cycle.until(|s| s.menu("menu_hub_picker").option("work").is_object());
    cycle.control("open_directory");
    let s = cycle.until(|s| s.directory("directory_warning_label")["hidden"] == false);
    assert_eq!(
        s.directory("directory_warning_label")["text"],
        "Some Hubs require authentication. Results may be incomplete."
    );
    let (_, _, result) = cycle
        .results
        .iter()
        .rev()
        .find(|(action, _, result)| {
            matches!(
                action["op"].as_str(),
                Some("open_directory" | "query_directory")
            ) && result["warnings"]
                .as_array()
                .is_some_and(|items| !items.is_empty())
        })
        .unwrap();
    assert_eq!(
        result["warnings"],
        json!(["work: UNAUTHORIZED: bearer token required"])
    );
    assert!(result.get("warning_kinds").is_none());
    assert!(cycle.frames.iter().any(|frame| frame["op"] == "directory"
        && frame["request_id"] == result["request_id"]
        && frame["warning_kinds"] == json!({"work":"auth_required"})));
    assert_eq!(
        s.directory("directory_warning_label")["tooltip"],
        "work: Check the Hub access settings in Settings → Hubs & Network."
    );
}

#[test]
fn directory_role_denial_preserves_healthy_peers_and_names_the_denied_hub() {
    let host = Fixture::new(json!({}));
    let (_, port) = host.hub();
    for suffix in ["a1b2000000000000", "a1b2ffffffffffff"] {
        register_search_peer(
            port,
            suffix,
            "Directory peer",
            "acme/service",
            "Workspace review",
        );
    }
    let remote = host.db("hub/hub.sqlite");
    let mut f = Fixture::new(json!({}));
    let (_, issuer) = spawn_oidc_role_denied_provider(&f, false);
    fs::write(&f.config, json!({"default_hub":"local","hubs":{"local":{"url":"local://"},
        "personal":{"url":format!("http://127.0.0.1:{port}"),"authMode":"none"},
        "work":{"url":issuer,"authMode":"oidc","issuer":issuer,"clientId":"client","redirectPort":0}}}).to_string()).unwrap();
    let browser = f.dir.join("browser");
    script(
        &browser,
        r#"#!/usr/bin/env python3
import sys, urllib.parse as u, urllib.request as r
p = u.parse_qs(u.urlparse(sys.argv[1]).query)
r.urlopen(p['redirect_uri'][0] + '?' + u.urlencode({'state': p['state'][0], 'code': p['nonce'][0]}), timeout=5).read()
"#,
    );
    f.env
        .insert("CITO_BROWSER_BIN".into(), browser.display().to_string());
    let meta = f.provider("delivered_unconfirmed");
    let mut cycle = RelayLoop::new(&f);
    f.tool(
        "cito_listen",
        json!({"hub":"local","title":"Directory peer","about":"Workspace review"}),
        meta.clone(),
    );
    f.action_ok(json!({"op":"hub_action","hub":"work","action":"login"}));
    cycle.until(|s| s.menu("menu_hub_picker").option("work").is_object());
    wait(|| {
        f.snapshot()["hubs"].as_array().unwrap().iter().any(|hub| {
            hub["name"] == "work" && hub["capabilities"]["auth_reason"] == "oidc_role_denied"
        })
    });
    f.send(
        cycle.ui,
        json!({"op":"test_open_panel","surface":"directory","mode":"directory"}),
    );
    cycle.until(|s| s["directory_open"] == true);
    f.send(
        cycle.ui,
        json!({"op":"test_pick","id":"directory_hub_picker","choice":""}),
    );
    let request = latest(&f, cycle.ui, "query_directory");
    f.action_ok(request.clone());
    let projected = || {
        ui_frames(&f).into_iter().find(|frame| {
            frame["op"] == "directory" && frame["request_id"] == request["request_id"]
        })
    };
    wait(|| projected().is_some());
    let frame = projected().unwrap();
    f.send(cycle.ui, frame.clone());
    let s = inspect(&f, cycle.ui);
    assert_eq!(frame["warning_kinds"], json!({"work":"auth_required"}));
    let peer = frame["peers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["hub"] == "local" && p["harness"] == "fixture")
        .unwrap();
    let id = peer["scoped_id"].as_str().unwrap();
    assert_eq!(s.directory(&format!("dir_title:{id}"))["hidden"], false);
    let warning = s.directory("directory_warning_label");
    assert_eq!(
        warning["text"],
        "Some Hubs require authentication. Results may be incomplete."
    );
    assert_eq!(warning["tooltip"], frame["warnings"][0]);
    let tooltip = warning["tooltip"].as_str().unwrap();
    assert!(
        tooltip.starts_with("work: ") && tooltip.contains("required OIDC role"),
        "{tooltip}"
    );
    let id = id.to_owned();
    let local_target = peer["public_id"].clone();
    let peers = frame["peers"].as_array().unwrap();
    assert_eq!(
        peers
            .iter()
            .filter(|p| p["hub"] == "personal" && p["title"] == "Directory peer")
            .count(),
        2
    );
    assert_eq!(peer["title"], "Directory peer");
    assert!(peers.iter().all(|p| p["hub"] != "work"));
    let cache = read_json(f.state.join("oidc-token-work.json"));
    let token = cache["id_token"].as_str().unwrap();
    assert!(!frame.to_string().contains(token));
    assert!(!s.to_string().contains(token));
    let (status, refusal) = f.action(json!({"op":"send_signal","to":"personal:bob/agent#a1b2","message":"Do not guess","request_id":"ambiguous-directory-address"}));
    assert_eq!(status, 400, "{refusal}");
    assert_eq!(
        refusal["error"],
        "INVALID_INPUT: Ambiguous target; use full listener_id"
    );
    cycle.control(&format!("dir_peer:{id}"));
    cycle.control(&format!("msg_dir:{id}"));
    f.send(
        cycle.ui,
        json!({"op":"test_composer_input","value":"Keep this draft"}),
    );
    assert_eq!(
        inspect(&f, cycle.ui).directory("composer_input")["text"],
        "Keep this draft"
    );
    f.tool("cito_unlisten", json!({"hub":"local"}), meta);
    // Deliberately submit against the projection the user selected before revocation.
    cycle.control("composer_send");
    let action = latest(&f, cycle.ui, "send_signal");
    assert_eq!(
        action["to"],
        format!("local:{}", local_target.as_str().unwrap())
    );
    let rejected =
        cycle.until(|s| s.directory("composer_error")["text"] == "Target listener was revoked");
    assert_eq!(
        rejected.directory("composer_input")["text"],
        "Keep this draft"
    );
    assert_eq!(rejected["composer_open"], true);
    assert!(!rejected.to_string().contains(token));
    let receipt = cycle
        .frames
        .iter()
        .find(|r| r["op"] == "composer_result" && r["request_id"] == action["request_id"])
        .unwrap();
    assert_eq!(receipt["committed"], false);
    assert!(receipt["signal_id"].is_null());
    for db in [f.db("hub.sqlite"), remote] {
        assert!(db
            .query("SELECT signal_id FROM hub_signals", &[])
            .unwrap()
            .is_empty());
        assert!(db
            .query("SELECT id FROM hub_audit_log WHERE action='send'", &[])
            .unwrap()
            .is_empty());
    }
    cycle.control("composer_cancel");
    let healthy = cycle.until(|s| s.directory("directory_warning_label")["hidden"] == false);
    assert!(healthy.directory("directory_warning_label")["tooltip"]
        .as_str()
        .unwrap()
        .contains("work: "));
    assert!(nodes(&healthy["directory_items"]).iter().any(|row| {
        row["text"] == "Directory peer"
            && row["id"]
                .as_str()
                .is_some_and(|id| id.starts_with("dir_title:personal:"))
    }));
}

#[test]
fn reply_route_survives_real_hub_membership_changes_and_legacy_spelling() {
    for legacy_page in [true, false] {
        check_reply_route_across_membership(legacy_page);
    }
}

fn check_reply_route_across_membership(legacy_page: bool) {
    let host = Fixture::new(json!({}));
    let (_, port) = host.hub();
    let f = Fixture::new(json!({}));
    let caller = f.provider("delivered_unconfirmed");
    f.recording_daemon();
    f.tool(
        "cito_listen",
        json!({"title":"Review","about":"Review"}),
        caller.clone(),
    );
    f.tool(
        "cito_send",
        json!({"to":"@self","message":"Review?"}),
        caller,
    );
    wait(|| !f.rows("SELECT signal_id FROM local_signals").is_empty());
    let ui = start(&f);
    f.send(ui, f.snapshot());
    f.send(ui, json!({"op":"test_open_panel","mode":"activity"}));
    let local = f.action_ok(latest(&f, ui, "open_directory"));
    let parent = local["activity"][0]["signal_id"].as_str().unwrap();
    let bare = local["activity"][0]["from_scoped_id"].as_str().unwrap();
    assert!(!bare.contains(':'));
    let qualified = format!("local:{bare}");
    // A legacy daemon supplied neither row generations nor page offsets. Keep
    // a second run with modern pages to verify a late legacy receipt cannot
    // acknowledge either an unfenced row or a replacement generation.
    let project = |mut page: Value| {
        assert!(page["activity"][0]["row_generation"].is_string());
        if legacy_page {
            let fields = page.as_object_mut().unwrap();
            fields.remove("activity_offset");
            fields.remove("activity_next_offset");
            fields["activity"][0].as_object_mut().unwrap().remove("seq");
            fields["activity"][0]
                .as_object_mut()
                .unwrap()
                .remove("row_generation");
        }
        f.send(ui, page);
    };
    project(local.clone());
    let membership = |multi: bool| {
        if multi {
            let saved = f.action_ok(json!({"op":"setup_save_hub","name":"work","name_explicit":true,"enabled":true,"url":format!("http://127.0.0.1:{port}"),"auth_mode":"none"}));
            assert_eq!(saved["ok"], true, "{saved}");
        } else {
            f.action_ok(json!({"op":"setup_remove_hub","hub":"work"}));
        }
        let state = f.snapshot();
        assert_eq!(
            state["hubs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|h| h["name"] == "work" && h["enabled"] == true),
            multi
        );
        f.send(ui, state);
        let page = f.action_ok(latest(&f, ui, "query_directory"));
        assert_eq!(
            page["activity"][0]["from_scoped_id"], bare,
            "Current daemon keeps local sender spelling stable"
        );
        assert_eq!(page["activity"][0]["signal_id"], parent);
        assert_eq!(page["activity"][0]["unread"], true);
        page
    };
    // Before c805af50 the producer used scoped(hub, id), qualifying this one
    // field when a second Hub was present. Exercise that legacy wire spelling
    // on the genuine multi-Hub page; all identity and authority data stay real.
    let mut multi = membership(true);
    multi["activity"][0]["from_scoped_id"] = json!(qualified);
    let opened = multi["activity"][0]["row_generation"].clone();
    project(multi);
    let key = if legacy_page {
        format!("local:{parent}")
    } else {
        received_key(&local["activity"][0])
    };
    control(&f, ui, &format!("reader_reply:{key}"));
    f.send(ui, json!({"op":"test_composer_input","value":"Approved"}));
    let single = membership(false);
    assert_ne!(single["activity"][0]["row_generation"], opened);
    project(single);
    let rebased = inspect(&f, ui);
    assert_eq!(rebased["composer_reply_signal_id"], parent);
    assert_eq!(rebased.directory("composer_input")["text"], "Approved");
    control(&f, ui, "composer_send");
    let send = latest(&f, ui, "send_signal");
    assert_eq!(send["to"], qualified);
    assert_eq!(send["in_reply_to"], format!("local:{parent}"));
    assert!(send["idempotency_key"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));
    project(membership(true));
    let refreshed = membership(false);
    assert_ne!(refreshed["activity"][0]["row_generation"], opened);
    project(refreshed);
    assert_eq!(
        inspect(&f, ui).directory("composer_send")["text"],
        "Sending…"
    );
    assert_eq!(f.frames_for(ui, "ack_signals").count(), 0);
    assert_eq!(f.action_ok(send.clone())["committed"], true);
    let receipt = || {
        ui_frames(&f).into_iter().find(|frame| {
            frame["op"] == "composer_result" && frame["request_id"] == send["request_id"]
        })
    };
    wait(|| receipt().is_some());
    // Legacy composer acceptance had no publication reference and left ACK to
    // the UI. Modern acceptance is exercised unchanged in the neighboring test.
    let mut legacy = receipt().unwrap();
    for key in ["hub", "signal_id", "committed"] {
        legacy.as_object_mut().unwrap().remove(key);
    }
    f.send(ui, legacy);
    assert_eq!(inspect(&f, ui)["composer_open"], false);
    assert_eq!(f.frames_for(ui, "ack_signals").count(), 0);
}

#[test]
fn real_reply_commit_and_authority_switch_settle_in_either_pipe_order() {
    for receipt_first in [true, false] {
        let host = Fixture::new(json!({}));
        let (_, hub) = host.hub();
        let proxy = port();
        let f = Fixture::new(json!({"hubs":{"local":{"url":"local://"},
            "work":{"url":format!("http://127.0.0.1:{proxy}"),"authMode":"none"}}}));
        // Gate only the real Hub's already committed publication response.
        let relay = f.spawn("python3", &["-c", r#"
import http.server, json, socketserver, sys, urllib.request
class Relay(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        request = urllib.request.Request('http://127.0.0.1:' + sys.argv[2] + self.path, headers={'X-Cito-User':'alice'})
        with urllib.request.urlopen(request, timeout=10) as response:
            self.send_response(response.status)
            self.send_header('Content-Type', response.headers['Content-Type'])
            self.end_headers()
            for line in response: self.wfile.write(line)
    def do_POST(self):
        data = self.rfile.read(int(self.headers['Content-Length']))
        headers = {k: v for k,v in self.headers.items() if k.lower() in ('content-type','x-cito-user')}
        request = urllib.request.Request('http://127.0.0.1:' + sys.argv[2] + self.path, data=data, headers=headers)
        with urllib.request.urlopen(request, timeout=3) as response: body = response.read()
        if json.loads(data)['op'] == 'send_exact_reply_from_human':
            print(json.dumps({'op':'published','receipt':json.loads(body)['result']}), flush=True)
            sys.stdin.readline()
        self.send_response(200)
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)
server = socketserver.ThreadingTCPServer(('127.0.0.1', int(sys.argv[1])), Relay)
print(json.dumps({'op':'ready'}), flush=True)
server.serve_forever()
"#, &proxy.to_string(), &hub.to_string()], &[]);
        wait(|| f.frames_for(relay, "ready").next().is_some());
        let caller = f.provider("delivered_unconfirmed");
        let daemon = f.recording_daemon();
        f.tool(
            "cito_listen",
            json!({"hub":"work","about":"Review"}),
            caller.clone(),
        );
        f.tool(
            "cito_send",
            json!({"to":"work:@self","message":"Review?"}),
            caller,
        );
        let ui = start(&f);
        wait(|| {
            !f.rows("SELECT signal_id FROM local_signals WHERE hub='work'")
                .is_empty()
        });
        f.send(ui, f.snapshot());
        f.send(ui, json!({"op":"test_open_panel","mode":"activity"}));
        let page = f.action_ok(latest(&f, ui, "open_directory"));
        let parent = page["activity"][0]["signal_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let key = received_key(&page["activity"][0]);
        f.send(ui, page);
        control(&f, ui, &format!("reader_reply:{key}"));
        f.send(ui, json!({"op":"test_composer_input","value":"Approved"}));
        control(&f, ui, "composer_send");
        let action = latest(&f, ui, "send_signal");
        assert_eq!(action["in_reply_to"], format!("work:{parent}"));
        assert!(action["expected_authority"]["epoch"].is_number());
        let request = action["request_id"].clone();
        let client = f.daemon_client();
        let publish = std::thread::spawn(move || client.http("/ui", &action));
        wait(|| f.frames_for(relay, "published").next().is_some());
        let publication = &f.frames_for(relay, "published").next().unwrap()["receipt"];
        assert!(publication["acked_at_ms"].is_number(), "{publication}");
        let disable = || {
            let daemon = f.daemon_client();
            std::thread::spawn(move || {
                daemon.http(
                    "/ui",
                    &json!({"op":"setup_toggle_hub","hub":"work","enabled":false}),
                )
            })
        };
        let switch = if receipt_first {
            // Pin the service inside the switch until send has recorded the Hub commit.
            let guard =
                cito_native::support::FileLock::acquire(&f.state.join("config.json.lock")).unwrap();
            let switch = disable();
            wait(|| {
                f.command(
                    "/usr/sbin/lsof",
                    &["-nP", "-p", &f.pid(daemon).to_string(), "-Fn"],
                    "",
                )
                .1
                .lines()
                .any(|path| path.ends_with("/config.json.lock"))
            });
            f.eof(relay);
            wait(|| {
                f.rows("SELECT signal_id FROM local_sent_idempotency WHERE hub='work' AND status='wake_accepted'").iter().any(|r| r["signal_id"] == publication["signal_id"])
            });
            drop(guard);
            Some(switch)
        } else {
            f.eof(relay);
            None
        };
        let (status, result) = publish.join().unwrap();
        assert_eq!(status, 200, "{result}");
        assert_eq!(result["committed"], true);
        assert_eq!(result["authority_changed"], receipt_first);
        assert_eq!(switch.unwrap_or_else(disable).join().unwrap().0, 200);
        let replacement = f.snapshot();
        assert!(replacement["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|h| h["name"] != "work"));
        let receipt = || {
            ui_frames(&f)
                .into_iter()
                .find(|v| v["op"] == "composer_result" && v["request_id"] == request)
        };
        wait(|| receipt().is_some());
        let receipt = receipt().unwrap();
        assert_eq!(
            receipt["signal_id"],
            format!("work:{}", publication["signal_id"].as_str().unwrap())
        );
        assert_eq!(receipt["committed"], true);
        assert_eq!(receipt["authority_changed"], receipt_first);
        let frames = if receipt_first {
            [receipt, replacement]
        } else {
            [replacement, receipt]
        };
        for frame in frames {
            f.send(ui, frame);
            let s = inspect(&f, ui);
            assert_eq!(s["composer_open"], true);
            assert_eq!(s["composer_reply_signal_id"], parent);
            assert_eq!(s.directory("composer_input")["text"], "Approved");
            assert_eq!(s.directory("composer_send")["text"], "Send ⏎");
            assert_eq!(s.directory("composer_send")["enabled"], false);
            assert_eq!(
                super::lazy_rendering::render_state(&f, ui)["composer_reference"],
                Value::Null
            );
            assert_eq!(f.frames_for(ui, "ack_signals").count(), 0);
        }
    }
}

#[test]
fn receipt_only_authority_rejection_fences_newer_edits_until_live_state() {
    let host = Fixture::new(json!({}));
    let (_, port) = host.hub();
    let f = Fixture::new(json!({"hubs":{"local":{"url":"local://"},
        "work":{"url":format!("http://127.0.0.1:{port}"),"authMode":"none"}}}));
    let suffix = "2000000000000000";
    register_search_peer(port, suffix, "Review", "", "Review the release");
    f.recording_daemon();
    let ui = start(&f);
    f.send(ui, f.snapshot());
    f.send(ui, json!({"op":"test_open_panel","surface":"directory"}));
    f.send(ui, f.action_ok(latest(&f, ui, "open_directory")));
    control(&f, ui, &format!("dir_peer:work:bob-{suffix}"));
    assert_eq!(
        inspect(&f, ui)["directory_selected_id"],
        format!("work:bob-{suffix}")
    );
    control(&f, ui, &format!("msg_dir:work:bob-{suffix}"));
    f.send(ui, json!({"op":"test_composer_input","value":"First"}));
    control(&f, ui, "composer_send");
    let send = latest(&f, ui, "send_signal");
    assert!(send["expected_authority"]["epoch"].is_number());
    f.send(ui, json!({"op":"test_composer_input","value":"New draft"}));
    // Revoke on the daemon while the original send is queued. Deliver only
    // the genuine rejection before exposing the replacement projection.
    f.action_ok(json!({"op":"setup_toggle_hub","hub":"work","enabled":false}));
    f.action(send.clone());
    let receipt = || {
        ui_frames(&f)
            .into_iter()
            .find(|v| v["op"] == "composer_result" && v["request_id"] == send["request_id"])
    };
    wait(|| receipt().is_some());
    let rejected = receipt().unwrap();
    assert_eq!(rejected["authority_changed"], true);
    assert_eq!(rejected["committed"], false);
    for event in [
        rejected.clone(),
        json!({"op":"state","unread_count":1}),
        rejected.clone(),
    ] {
        f.send(ui, event);
        let s = inspect(&f, ui);
        assert_eq!(s.directory("composer_input")["text"], "New draft");
        assert_eq!(s.directory("composer_send")["enabled"], false);
        assert_eq!(s.directory("composer_send")["text"], "Send ⏎");
        assert!(s.directory("composer_error")["text"]
            .as_str()
            .unwrap()
            .contains("Check Hub access"));
        assert_eq!(s.directory("directory_warning_label")["hidden"], true);
        f.send(ui, json!({"op":"test_directory_key","key":"return"}));
    }
    f.send(ui, f.snapshot());
    f.send(ui, rejected);
    let replaced = inspect(&f, ui);
    assert_eq!(replaced.directory("composer_input")["hidden"], true);
    assert_eq!(replaced.directory("composer_input")["text"], "New draft");
    assert_eq!(replaced.directory("composer_send")["enabled"], false);
    assert_eq!(
        replaced.directory("directory_warning_label")["hidden"],
        true
    );
    assert_eq!(f.frames_for(ui, "send_signal").count(), 1);
}

#[test]
fn activity_reply_blocks_cross_recipient_drafts_before_acknowledging() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    frame["activity"] = json!([("one", "alice"), ("two", "bob")].map(|(id, user)| {
        json!({"hub":"personal","signal_id":id,"listener_id":"c_human","from_user":user,"from_host_name":"laptop",
            "from_harness":"fixture","from_title":user,"from_scoped_id":format!("personal:{id}"),
            "target_harness":"human","target_title":"Me","target_scoped_id":"personal:me",
            "message":"Review?","created_at":"2030-01-01T00:00:00Z","unread":true,"for_me":true,"can_reply":true})
    }));
    frame["unread_count"] = json!(2);
    send_ui_fixture(&f, p, state());
    f.send(
        p,
        json!({"op":"test_open_panel","surface":"directory","mode":"activity"}),
    );
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity_hub":"","activity_filter":"me","activity":frame["activity"],"unread_count":2}),
    );
    control(&f, p, "reader_reply:personal:one");
    f.send(
        p,
        json!({"op":"test_composer_input","value":"A draft for Alice"}),
    );
    let draft = inspect(&f, p);
    assert_eq!(draft["composer_target"], "personal:one");
    assert!(draft.directory("reader_reply:personal:one").is_null());
    control(&f, p, "activity_row:personal:two");
    assert_eq!(
        inspect(&f, p).directory("reader_reply:personal:two")["enabled"],
        true
    );
    control(&f, p, "reader_reply:personal:two");
    let blocked = inspect(&f, p);
    assert_eq!(blocked["composer_reply_signal_id"], "one");
    assert_eq!(
        blocked.directory("composer_input")["text"],
        "A draft for Alice"
    );
    assert_eq!(f.frames_for(p, "ack_signals").count(), 0);
    f.send(p, json!({"op":"test_composer_input","value":""}));
    control(&f, p, "composer_cancel");
    assert_eq!(inspect(&f, p)["composer_open"], false);
    assert_eq!(f.frames_for(p, "ack_signals").count(), 0);
    control(&f, p, "reader_reply:personal:two");
    assert_eq!(inspect(&f, p)["composer_target"], "personal:two");
    f.send(
        p,
        json!({"op":"test_composer_input","value":"A draft for Bob"}),
    );
    control(&f, p, "composer_send");
    inspect(&f, p);
    let send = latest(&f, p, "send_signal");
    f.send(
        p,
        json!({"op":"test_composer_input","value":"A newer draft for Bob"}),
    );
    let receipt = json!({"op":"composer_result","request_id":send["request_id"],"ok":true,"committed":true,
        "hub":"personal","signal_id":"published","authority_changed":true});
    for _ in 0..2 {
        f.send(p, receipt.clone());
        let settled = inspect(&f, p);
        assert_eq!(
            settled.directory("composer_input")["text"],
            "A newer draft for Bob"
        );
        assert_eq!(settled.directory("composer_error")["hidden"], false);
        assert!(settled.directory("composer_error")["text"]
            .as_str()
            .unwrap()
            .contains("Check Hub access"));
        assert_eq!(settled.directory("composer_send")["text"], "Send ⏎");
        assert_eq!(settled.directory("composer_send")["enabled"], false);
        f.send(p, json!({"op":"test_directory_key","key":"return"}));
        inspect(&f, p);
        assert_eq!(f.frames_for(p, "send_signal").count(), 1);
        assert_eq!(
            super::lazy_rendering::render_state(&f, p)["composer_reference"],
            Value::Null
        );
        assert_eq!(f.frames_for(p, "ack_signals").count(), 0);
    }
    // A full, matching live snapshot can restore availability. A duplicate
    // receipt no longer owns the editor, even if delivered after that refresh.
    send_ui_fixture(&f, p, state());
    f.send(p, receipt);
    let restored = inspect(&f, p);
    assert_eq!(
        restored.directory("composer_input")["text"],
        "A newer draft for Bob"
    );
    assert_eq!(restored.directory("composer_send")["enabled"], true);
    assert_eq!(restored.directory("composer_error")["hidden"], true);
}

#[test]
fn v41_directory_copy_drafts_and_activity_confirmation_survive_only_valid_transitions() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    send_ui_fixture(&f, p, frame.clone());
    control(&f, p, "open_directory");
    f.send(
        p,
        json!({"op":"test_directory_query","query":"missing-person"}),
    );
    let filtered = inspect(&f, p);
    assert_eq!(filtered["directory_matched_count"], 0);
    frame["unread_count"] = json!(1);
    send_ui_fixture(&f, p, frame.clone());
    assert_eq!(inspect(&f, p)["directory_matched_count"], 0);
    f.send(p, json!({"op":"test_directory_query","query":""}));
    inspect(&f, p);
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[peer("one"),peer("two")],"matched_count":2,"online_count":2}),
    );
    control(&f, p, "copy_dir:personal:one");
    inspect(&f, p);
    frame["harnesses"][0]["tint"] = json!("teal");
    send_ui_fixture(&f, p, frame);
    assert_eq!(
        inspect(&f, p).directory("copy_dir:personal:one")["text"],
        "✓ Copied"
    );
    f.send(p, json!({"op":"test_directory_key","key":"down"}));
    control(&f, p, "copy_dir:personal:two");
    assert_eq!(
        inspect(&f, p).directory("copy_dir:personal:two")["text"],
        "✓ Copied"
    );
    f.send(p, json!({"op":"test_directory_key","key":"up"}));
    f.send(
        p,
        json!({"op":"test_expire_copy_feedback","id":"copy_dir:personal:one"}),
    );
    let expired = inspect(&f, p);
    assert_eq!(
        expired.directory("copy_dir:personal:one")["text"],
        peer("one")["display_address"]
    );
    assert!(expired.directory("copy_dir:personal:two").is_null());
    assert!(expired["directory_copy_remaining"]["personal:one"].is_null());
    assert!(
        expired["directory_copy_remaining"]["personal:two"]
            .as_f64()
            .unwrap()
            > 0.0
    );
    control(&f, p, "msg_dir:personal:one");
    f.send(
        p,
        json!({"op":"test_composer_input","value":"Keep this draft"}),
    );
    f.send(p, json!({"op":"test_directory_key","key":"down"}));
    f.send(p, json!({"op":"test_directory_key","key":"shift-return"}));
    let draft = inspect(&f, p);
    assert_eq!(draft["composer_target"], peer("one")["scoped_id"]);
    assert_eq!(draft.directory("composer_input")["text"], "Keep this draft");
    f.send(p, json!({"op":"test_composer_input","value":""}));
    control(&f, p, "composer_cancel");
    control(&f, p, "dir_mode:activity");
    control(&f, p, "act_filter:all");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity_filter":"all","activity_snapshot":"1:fixture","activity_bulk":{"version":1,"clear_history_snapshot":"protected-clear"},"activity_total":1,"activity":[{"hub":"personal","signal_id":"observed","listener_id":"agent","from_user":"bob","from_host_name":"desktop","from_title":"Build","target_harness":"fixture","target_title":"Session","target_scoped_id":"personal:agent","message":"Build ready","created_at":"2030-01-01T00:00:00Z","unread":true,"for_me":false}]}),
    );
    list_command(&f, p, "Clear History");
    assert!(!inspect(&f, p).directory("confirmation_accept").is_null());
    f.send(p, json!({"op":"test_directory_query","query":"Build"}));
    assert!(inspect(&f, p).directory("confirmation_accept").is_null());
    f.send(p, json!({"op":"test_directory_key","key":"return"}));
    inspect(&f, p);
    assert!(f.frames_for(p, "ack_signals").next().is_none());
}

#[test]
fn directory_rename_retains_the_draft_until_cancel_close_or_authorized_commit() {
    for (transition, pin_refusal) in [
        ("other Hub", false),
        ("replacement authority", false),
        ("disabled Hub", false),
        ("permission revoked", false),
        ("principal changed", false),
        ("target absent", false),
        ("window closed", false),
        ("overlong then correct", false),
        ("overlong then correct", true),
        ("blank then correct", false),
        ("blank then correct", true),
        ("blank then cancel", false),
        ("blank then cancel", true),
        ("blank then revoke", false),
        ("blank then revoke", true),
    ] {
        let (f, p) = ui_fixture();
        let mut frame = state();
        frame["hubs"][0]["authority_epoch"] = json!(1);
        frame["hubs"][1]["authority_epoch"] = json!(1);
        frame["hubs"][1]["auto_listen"] = json!(true);
        send_ui_fixture(&f, p, frame.clone());
        control(&f, p, "open_directory");
        let mut row = peer("review");
        row["hub"] = json!("work");
        row["scoped_id"] = json!("work:review");
        row["copy_address"] = json!(format!("work:{}", row["display_address"].as_str().unwrap()));
        row["session_id"] = json!("review-session");
        row["is_self_principal"] = json!(true);
        row["can_rename"] = json!(true);
        row["can_pin"] = json!(true);
        row["listen_mode"] = json!("auto");
        let publish = |hub: &str, peers: Value| {
            send_fixture(&f, p, json!({"op":"directory","hub":hub,"peers":peers}));
        };
        let initial_hub = if transition == "disabled Hub" {
            "work"
        } else {
            ""
        };
        if !initial_hub.is_empty() {
            f.send(
                p,
                json!({"op":"test_pick","id":"directory_hub_picker","choice":initial_hub}),
            );
        }
        publish(initial_hub, json!([row]));
        assert_eq!(inspect(&f, p)["directory_hub"], initial_hub);
        let menu_command = |title: &str| {
            f.send(p, json!({"op":"test_directory_menu_command","id":"more_dir:work:review","title":title}));
        };
        let pin_error = "This session could not be pinned.";
        if pin_refusal {
            menu_command("Pin");
            let pin = latest(&f, p, "set_listen_mode");
            assert_eq!(pin["hub"], "work");
            assert_eq!(pin["listener_id"], row["listener_id"]);
            assert_eq!(pin["listen_mode"], "manual");
            f.send(p, json!({"op":"error","source_op":pin["op"],"request_id":pin["request_id"],"error":pin_error}));
        }
        let assert_parent_notice = |snapshot: &Value| {
            let notice = snapshot.directory("directory_warning_label");
            assert_eq!(notice["hidden"], !pin_refusal, "{transition}: {notice}");
            if pin_refusal {
                assert_eq!(notice["text"], pin_error, "{transition}");
            }
            assert_eq!(
                snapshot.directory("directory_action_notice")["hidden"],
                true
            );
        };
        assert_parent_notice(&inspect(&f, p));
        menu_command("Rename…");
        let title = "directory_rename_title";
        let rename = "directory_rename_commit";
        let cancel = "directory_rename_cancel";
        let prompt = "Enter a title with 1 to 128 characters.";
        let overlong = "x".repeat(129);
        let invalid = match transition {
            "overlong then correct" => Some(overlong.as_str()),
            "blank then correct" | "blank then cancel" | "blank then revoke" => Some("   "),
            _ => None,
        };
        let draft = invalid.unwrap_or("Preserved title");
        let opened = inspect_unchecked(&f, p, None);
        assert_eq!(opened.directory(title)["text"], "review", "{transition}");
        assert_eq!(opened.directory(rename)["enabled"], true, "{transition}");
        assert_eq!(opened["directory_items"][0]["informative_text"], prompt);
        if invalid.is_some() {
            super::settlement::input_field_editor(&f, p, title, draft);
            control(&f, p, rename);
            let rejected = inspect_unchecked(&f, p, None);
            assert_eq!(rejected.directory(title)["text"], draft, "{transition}");
            assert_eq!(rejected.directory(title)["editable"], true, "{transition}");
            assert_eq!(rejected.directory(rename)["enabled"], true, "{transition}");
            assert_eq!(
                rejected["directory_items"][0]["informative_text"],
                "Title must contain 1 to 128 characters."
            );
            assert_eq!(f.frames_for(p, "rename_session").count(), 0);
        } else {
            super::settlement::input(&f, p, title, draft);
        }

        match transition {
            "overlong then correct" | "blank then correct" => {
                let corrected = if transition == "overlong then correct" {
                    "e\u{301}".repeat(64)
                } else {
                    "A".into()
                };
                super::settlement::input_field_editor(&f, p, title, &corrected);
                let edited = inspect_unchecked(&f, p, None);
                assert_eq!(edited["directory_items"][0]["informative_text"], prompt);
                control(&f, p, rename);
                let dismissed = inspect(&f, p);
                assert!(dismissed.directory(title).is_null());
                assert_parent_notice(&dismissed);
                assert_eq!(f.frames_for(p, "rename_session").count(), 1);
                let action = latest(&f, p, "rename_session");
                assert_eq!(action["hub"], "work");
                assert_eq!(action["session_id"], "review-session");
                assert_eq!(action["title"], corrected);
                f.send(p, json!({"op":"state","ok":true,"committed":true,"source_op":action["op"],"request_id":action["request_id"]}));
                assert_parent_notice(&inspect(&f, p));
                continue;
            }
            "blank then cancel" => {
                super::settlement::input_field_editor(&f, p, title, "Edited but not submitted");
                let edited = inspect_unchecked(&f, p, None);
                assert_eq!(edited["directory_items"][0]["informative_text"], prompt);
                control(&f, p, cancel);
                let dismissed = inspect(&f, p);
                assert!(dismissed.directory(title).is_null());
                assert_parent_notice(&dismissed);
                assert_eq!(f.frames_for(p, "rename_session").count(), 0);
                continue;
            }
            "other Hub" => {
                frame["hubs"][0]["auto_listen"] = json!(true);
                send_ui_fixture(&f, p, frame.clone());
                assert_eq!(
                    inspect_unchecked(&f, p, None).directory(rename)["enabled"],
                    true
                );
                frame["hubs"][0]["authority_epoch"] = json!(2);
                send_ui_fixture(&f, p, frame);
                // A stale projection cannot authorize Rename. A fresh
                // projection of the same destination restores the existing draft.
                let updated = inspect_unchecked(&f, p, None);
                assert_eq!(updated.directory(rename)["enabled"], false);
                assert_eq!(updated.directory(title)["text"], draft);
                publish("", json!([row]));
                assert_eq!(
                    inspect_unchecked(&f, p, None).directory(rename)["enabled"],
                    true
                );
                control(&f, p, rename);
                assert!(inspect(&f, p).directory(title).is_null());
                assert_eq!(f.frames_for(p, "rename_session").count(), 1);
                let action = latest(&f, p, "rename_session");
                assert_eq!(action["hub"], "work");
                assert_eq!(action["session_id"], "review-session");
                assert_eq!(action["title"], draft);
                continue;
            }
            "replacement authority" => {
                frame["hubs"][1]["authority_epoch"] = json!(2);
                send_ui_fixture(&f, p, frame.clone());
            }
            "disabled Hub" => {
                frame["hubs"][1]["enabled"] = json!(false);
                send_ui_fixture(&f, p, frame.clone());
            }
            "permission revoked" | "blank then revoke" | "principal changed" => {
                let key = if transition != "principal changed" {
                    "can_rename"
                } else {
                    "is_self_principal"
                };
                let mut changed = row.clone();
                changed[key] = json!(false);
                publish("", json!([changed]));
            }
            "target absent" => publish("", json!([])),
            "window closed" => {
                control(&f, p, "close_directory");
                control(&f, p, "open_directory");
                publish("", json!([row]));
                assert!(inspect(&f, p).directory(title).is_null());
                assert_eq!(f.frames_for(p, "rename_session").count(), 0);
                continue;
            }
            _ => unreachable!(),
        }
        let assert_refused = |snapshot: &Value| {
            assert_eq!(snapshot.directory(title)["text"], draft, "{transition}");
            assert_eq!(snapshot.directory(rename)["enabled"], false, "{transition}");
            assert_eq!(snapshot.directory(cancel)["enabled"], true, "{transition}");
            assert_eq!(
                snapshot["directory_items"][0]["informative_text"],
                "Rename is unavailable for this session. Copy your title or cancel to discard it.",
                "{transition}"
            );
            assert_eq!(f.frames_for(p, "rename_session").count(), 0, "{transition}");
        };
        assert_refused(&inspect_unchecked(&f, p, None));
        control(&f, p, rename);
        assert_refused(&inspect_unchecked(&f, p, None));

        if transition == "disabled Hub" {
            frame["hubs"][1]["enabled"] = json!(true);
            send_ui_fixture(&f, p, frame);
        }
        if transition == "replacement authority" {
            // A freshly projected peer under a different authority cannot inherit the draft.
            publish("", json!([row]));
            assert_refused(&inspect_unchecked(&f, p, None));
        } else if transition != "principal changed" {
            publish("", json!([row]));
            let restored = inspect_unchecked(&f, p, None);
            assert_eq!(restored.directory(title)["text"], draft, "{transition}");
            assert_eq!(restored.directory(rename)["enabled"], true, "{transition}");
            assert_eq!(
                restored["directory_items"][0]["informative_text"],
                if invalid.is_some() {
                    "Title must contain 1 to 128 characters."
                } else {
                    prompt
                },
                "{transition}"
            );
        }
        control(&f, p, cancel);
        let dismissed = inspect(&f, p);
        assert!(dismissed.directory(title).is_null(), "{transition}");
        assert_eq!(dismissed["directory_open"], true, "{transition}");
        assert_parent_notice(&dismissed);
        assert_eq!(f.frames_for(p, "rename_session").count(), 0, "{transition}");
    }
}

#[test]
fn directory_actions_follow_the_mounted_projection_not_refresh_latency() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    send_ui_fixture(&f, p, frame.clone());
    control(&f, p, "open_directory");
    let mut row = peer("review");
    row["is_self_principal"] = json!(true);
    row["can_rename"] = json!(true);
    row["session_id"] = json!("review");
    let candidate = json!({"hub":"personal","harness":"fixture","harness_label":"Fixture",
        "session_id":"build","title":"Build","cwd":"/workspace","repo":"acme/service","branch":"main","ready_to_listen":true,"needs_reload":false});
    let publish = |peers: Value, candidates: Value| {
        send_fixture(
            &f,
            p,
            json!({"op":"directory","peers":peers,"local_candidates":candidates}),
        )
    };
    publish(json!([row]), json!([candidate]));
    let key = |key: &str| f.send(p, json!({"op":"test_directory_key","key":key}));
    let search = |query: &str| f.send(p, json!({"op":"test_directory_query","query":query}));
    let menu = || {
        f.send(p, json!({"op":"test_directory_menu_command","id":"dir_peer:personal:review","title":"Rename…"}))
    };
    let listen = "listen_directory:personal:fixture:build";
    let copy = "copy_dir:personal:review";

    frame["directory_online_count"] = json!(3);
    frame["directory_revision"] =
        json!({"order":["personal","work"],"by_hub":{"personal":"peer-added","work":"stable"}});
    send_ui_fixture(&f, p, frame);
    let pending = inspect(&f, p);
    let refresh = latest(&f, p, "query_directory");
    assert_eq!(refresh["query"], "");
    assert_eq!(pending.directory(copy)["enabled"], true);
    assert_eq!(pending.directory(listen)["enabled"], true);
    control(&f, p, copy);
    key("return");
    menu();
    assert_eq!(
        inspect_unchecked(&f, p, None).directory("directory_rename_title")["text"],
        "review"
    );
    control(&f, p, "directory_rename_cancel");
    inspect(&f, p);
    assert_eq!(f.frames_for(p, "record_directory_reference").count(), 2);

    for query in ["other", ""] {
        search(query);
        let expired = inspect(&f, p);
        assert_eq!(expired.directory(copy)["enabled"], false, "{query}");
        assert_eq!(expired.directory(listen)["enabled"], false, "{query}");
        control(&f, p, copy);
        control(&f, p, listen);
        key("return");
        key("shift-return");
        menu();
        let expired = inspect(&f, p);
        assert!(expired.directory("directory_rename_title").is_null());
        assert_eq!(expired["composer_open"], false);
        assert_eq!(f.frames_for(p, "record_directory_reference").count(), 2);
        assert_eq!(f.frames_for(p, "listen_session").count(), 0);
    }
    publish(json!([row]), json!([candidate]));
    assert_eq!(inspect(&f, p).directory(listen)["enabled"], true);
    key("down");
    key("return");
    assert_eq!(latest(&f, p, "listen_session")["session_id"], "build");
    publish(json!([]), json!([]));
    control(&f, p, listen);
    key("return");
    let removed = inspect(&f, p);
    assert!(removed.directory(copy).is_null());
    assert!(removed.directory(listen).is_null());
    assert_eq!(f.frames_for(p, "listen_session").count(), 1);
}

#[test]
fn directory_copy_feedback_is_keyed_to_the_latest_successful_route() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    control(&f, p, "open_directory");
    let mut one = peer("one");
    one["display_address"] = json!("@a");
    let mut two = peer("two");
    two["display_address"] = json!(format!("{}/fixture#abcd", "long-account-".repeat(8)));
    send_fixture(&f, p, json!({"op":"directory","peers":[one,two]}));
    let id = "copy_dir:personal:one";
    let before = inspect(&f, p);
    let resting = before.directory(id);
    assert!(before.directory("copy_dir:personal:two").is_null());
    assert_eq!(resting["accessibility_label"], "Copy address");
    control(&f, p, id);
    let feedback = inspect(&f, p).directory(id);
    assert_eq!(feedback["text"], "✓ Copied");
    // Reserve horizontal padding for both captions, but the icon only for the address.
    let measured = |control: &Value| control["label_measured_width"].as_f64().unwrap().ceil();
    assert_eq!(
        feedback["width"].as_f64().unwrap(),
        (measured(&resting) + 17.0).max(measured(&feedback)) + 22.0
    );
    assert_eq!(feedback["width"], resting["width"]);

    let select = |key| f.send(p, json!({"op":"test_directory_key","key":key}));
    select("down");
    let other = inspect(&f, p);
    assert!(other.directory(id).is_null());
    let long = other.directory("copy_dir:personal:two");
    assert!(long["text"].as_str().unwrap().contains('…'));
    assert_eq!(long["tooltip"], two["display_address"]);
    assert!(long["width"].as_f64().unwrap() <= 220.0);
    select("up");
    assert_eq!(inspect(&f, p).directory(id)["text"], "✓ Copied");
    select("down");
    control(&f, p, "copy_dir:personal:two");
    select("up");
    let restored = inspect(&f, p).directory(id);
    assert_eq!(restored["width"], resting["width"]);
    assert_eq!(restored["text"], one["display_address"]);
    assert_eq!(restored["accessibility_label"], "Copy address");
    select("down");
    let other = inspect(&f, p);
    assert_eq!(other["clipboard"], two["display_address"]);
    assert_eq!(other.directory("copy_dir:personal:two")["text"], "✓ Copied");

    f.send(p, json!({"op":"test_clipboard_writes","enabled":false}));
    control(&f, p, "copy_dir:personal:two");
    let fallback = "directory_copy_fallback";
    let failed = inspect(&f, p);
    assert_eq!(failed.directory(fallback)["text"], two["display_address"]);
    assert_eq!(failed.directory(fallback)["can_become_key_view"], true);
    send_ui_fixture(&f, p, state());
    send_fixture(&f, p, json!({"op":"directory","peers":[one,two]}));
    assert_eq!(
        inspect(&f, p).directory(fallback)["instance"],
        failed.directory(fallback)["instance"]
    );
    select("up");
    assert!(inspect(&f, p).directory(fallback).is_null());
    select("down");
    control(&f, p, "copy_dir:personal:two");
    assert!(!inspect(&f, p).directory(fallback).is_null());
    f.send(p, json!({"op":"test_clipboard_writes","enabled":true}));
    control(&f, p, "copy_dir:personal:two");
    assert!(inspect(&f, p).directory(fallback).is_null());
}

#[test]
fn inbox_scope_gating_read_all_search_and_confirmed_empty_directory() {
    let (f, p) = ui_fixture();
    let mut frame = state_with_settings(settings());
    frame["hubs"][0]["human_listener_id"] = json!("inbox");
    frame["hubs"][0]["human_state_status"] = json!("current");
    frame["hubs"][0]["human_scope"] = json!("workspace");
    frame["settings"]["hubs"][0]["human_scope"] = json!("workspace");
    frame["settings"]["hubs"][0]["human_state_status"] = json!("current");
    frame["settings"]["hubs"][0]["human_listener_id"] = json!("inbox");
    let mut human = listener();
    human["harness"] = json!("human");
    human["listener_id"] = json!("inbox");
    human["scoped_id"] = json!("personal:inbox");
    human["public_id"] = json!("inbox");
    human["display_address"] = json!("@alice");
    frame["listeners"].as_array_mut().unwrap().push(human);
    frame["listeners"][0]["scope"] = json!("workspace");
    let agent_id = frame["listeners"][0]["scoped_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let full_address = format!("{}/fixture#abcd", "long-account-".repeat(8));
    frame["listeners"][0]["display_address"] = json!(full_address);
    send_ui_fixture(&f, p, frame.clone());
    let copy_id = format!("copy:{agent_id}");
    assert!(inspect(&f, p).menu(&copy_id).is_null());
    let overflow_id = format!("more:{agent_id}");
    pick(&f, p, &overflow_id, "copy");
    let restored = inspect(&f, p);
    let overflow = restored.menu(&overflow_id);
    assert_eq!(overflow["accessibility_role"], "AXMenuButton");
    assert_eq!(overflow.option("copy")["title"], "Copy Address");
    assert_eq!(overflow.option("copy")["tooltip"], full_address);
    assert_eq!(restored["clipboard"], full_address);
    for mode in ["oidc", "token"] {
        frame["hubs"][0]["auth_mode"] = json!(mode);
        frame["hubs"][0]["supports_workspace_scope"] = json!(mode == "oidc");
        frame["settings"]["hubs"][0]["auth_mode"] = json!(mode);
        frame["settings"]["hubs"][0]["human_can_set_scope"] = json!(mode == "oidc");
        frame["settings"]["hubs"][0]["supports_workspace_scope"] = json!(mode == "oidc");
        send_ui_fixture(&f, p, frame.clone());
        control(&f, p, "open_directory");
        send_fixture(
            &f,
            p,
            json!({"op":"directory","peers":if mode=="token"{vec![peer("other")]}else{vec![]},"matched_count":if mode=="token"{1}else{0},"online_count":1}),
        );
        control(&f, p, "open_settings");
        control(&f, p, "settings_tab:channels");
        let s = inspect(&f, p);
        let inbox = s.settings("scope:inbox");
        let agent = s.menu(&overflow_id);
        if mode == "oidc" {
            assert_eq!(inbox["text"], "Everyone");
            assert_eq!(inbox["symbol"], "person.2");
            assert!(inbox["tooltip"]
                .as_str()
                .unwrap()
                .contains("Any signed-in member"));
            assert_eq!(agent["kind"], "popup");
            assert_eq!(agent.option("self")["title"], "Scope: Only Me");
            assert_eq!(agent.option("workspace")["title"], "Scope: Everyone");
            assert_eq!(agent.option("workspace")["state"], 1);
            assert_eq!(agent.option("self")["state"], 0);
        } else {
            assert!(inbox.is_null());
            assert!(agent.option("self").is_null());
            assert!(agent.option("workspace").is_null());
        }
    }
    // A confirmed empty reply owns the result even when state contains listeners.
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"matched_count":0,"online_count":0}),
    );
    control(&f, p, "close_directory");
    control(&f, p, "open_directory");
    send_ui_fixture(&f, p, frame.clone());
    let empty = inspect(&f, p);
    assert_eq!(empty["directory_selected_id"], "");
    assert_eq!(empty["directory_matched_count"], 0);

    frame["unread_count"] = json!(2);
    frame["activity"] = json!([("review","Review ready"),("build","Build passed")].into_iter().map(|(id,message)| json!({"hub":"personal","signal_id":id,"listener_id":"inbox","from_user":"bob","from_host_name":"desktop","from_title":"Sender","target_harness":"human","target_title":"Human","target_scoped_id":"personal:inbox","message":message,"created_at":"2030-01-01T00:00:00Z","unread":true,"for_me":true})).collect::<Vec<_>>());
    send_ui_fixture(&f, p, frame.clone());
    assert_eq!(inspect(&f, p)["unread_count"], 2);
    control(&f, p, "dir_mode:activity");
    control(&f, p, "act_filter:all");
    f.send(
        p,
        json!({"op":"test_directory_query","query":"Review ready"}),
    );
    // The server counted both matching messages, even though only one row is cached.
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":[frame["activity"][0]],"activity_filter":"all","activity_query":"Review ready","activity_total":2,"activity_unread_count":2,"activity_bulk":{"version":1,"mark_read_snapshot":"query-read-fence"},"unread_count":3}),
    );
    list_command(&f, p, "Mark All Read");
    let confirmation = inspect(&f, p).directory("confirmation_sheet");
    assert!(confirmation["informative_text"]
        .as_str()
        .unwrap()
        .contains("Review ready"));
    assert!(confirmation["informative_text"]
        .as_str()
        .unwrap()
        .contains("2 unread"));
    control(&f, p, "confirmation_accept");
    let ack = latest(&f, p, "mark_activity_read");
    assert_eq!(ack["activity_snapshot"], "query-read-fence");
    assert_eq!(ack["query"], "Review ready");
    f.send(p, json!({"op":"error","source_op":"mark_activity_read","request_id":ack["request_id"],"error":"Hub unavailable"}));
    let failed = inspect(&f, p);
    assert_eq!(
        failed.directory("directory_warning_label")["tooltip"],
        "Hub unavailable"
    );
    assert_eq!(failed["unread_count"], 3);
    assert_eq!(
        failed.directory("directory_summary")["text"],
        "2 messages · 2 unread"
    );
    assert_eq!(
        failed.directory("act_msg:personal:review")["text"],
        "Review ready"
    );
    assert_eq!(failed.directory("activity_list_actions")["enabled"], true);
    f.send(
        p,
        json!({"op":"test_directory_query","query":"Build passed"}),
    );
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":[frame["activity"][1]],"activity_filter":"all","activity_query":"Build passed","activity_total":1,"activity_unread_count":1,"activity_bulk":{"version":1,"mark_read_snapshot":"build-read-fence"}}),
    );
    let remaining = inspect(&f, p);
    assert_eq!(
        remaining.directory("activity_list_actions")["enabled"],
        true
    );

    let mut cfg = settings();
    cfg["hubs"][0]["human_paused"] = json!(true);
    cfg["hubs"][0]["human_state_status"] = json!("current");
    cfg["hubs"][0]["status"] = json!("disconnected");
    f.send(p, json!({"op":"settings","settings":cfg}));
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");
    let paused = inspect(&f, p);
    assert!(paused.settings("inbox_control_bar").is_object());
    assert_eq!(paused.settings("toggle_inbox")["enabled"], false);
    control(&f, p, "settings_tab:apps");
    control(&f, p, "open_uninstall_confirm");
    control(&f, p, "uninstall_purge_data");
    let purge = inspect(&f, p);
    assert!(purge.settings("confirmation_accept")["tooltip"]
        .as_str()
        .unwrap()
        .contains("delete local data and Hub settings"));
}

#[test]
fn fitting_reload_hint_has_no_tooltip_and_activity_reset_requeries() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    frame["available"] = json!([{"harness":"fixture","session_id":"reload","title":"Review","cwd":"/tmp","needs_reload":true,"reload_hint":"Restart the session to connect"}]);
    frame["activity_has_any"] = json!(true);
    send_ui_fixture(&f, p, frame);
    control(&f, p, "toggle_available");
    let snapshot = inspect(&f, p);
    assert!(snapshot.menu("reload:fixture:reload").is_null());
    assert!(snapshot.menu("listen:fixture:reload").is_null());
    let hint = snapshot.menu("candidate_hint:fixture:reload");
    assert_eq!(hint["text"], "Restart the session to connect");
    assert_eq!(hint["tooltip"], "");
    assert_eq!(
        hint["x"],
        snapshot.menu("candidate_title:fixture:reload")["x"]
    );
    assert!(
        hint["label_measured_width"].as_f64().unwrap() <= hint["label_width"].as_f64().unwrap()
    );
    control(&f, p, "open_activity");
    f.send(p, json!({"op":"test_directory_query","query":"missing"}));
    assert!(inspect(&f, p).directory("act_reset_search").is_null());
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":[],"activity_filter":"me","activity_query":"missing","activity_has_any":true,"activity_total":0,"activity_unread_count":0}),
    );
    assert!(!inspect(&f, p).directory("act_reset_search").is_null());
    control(&f, p, "act_reset_search");
    let s = inspect(&f, p);
    assert_eq!(s.directory("directory_search")["text"], "");
    let query = f.frames_for(p, "query_directory").next_back().unwrap();
    assert_eq!(query["query"], "");
    assert_eq!(query["mode"], "activity");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":[],"activity_filter":"me","activity_query":"","activity_has_any":true,"activity_total":0,"activity_unread_count":0}),
    );
    assert!(!inspect(&f, p).directory("act_empty_show_all").is_null());
    control(&f, p, "act_empty_show_all");
    let s = inspect(&f, p);
    assert_eq!(s["activity_filter"], "all");
    let query = f.frames_for(p, "query_directory").next_back().unwrap();
    assert_eq!(query["filter"], "all");
    f.send(
        p,
        json!({"op":"test_pick","id":"directory_hub_picker","choice":"work"}),
    );
    control(&f, p, "act_filter:unread");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","hub":"work","peers":[],"activity_hub":"work","activity":[],"activity_filter":"unread","activity_has_any":false,"activity_total":0,"activity_unread_count":0}),
    );
    let empty_hub = inspect(&f, p);
    assert_eq!(
        empty_hub.directory("directory_empty_heading")["text"],
        "No matching messages on work"
    );
    assert_eq!(
        empty_hub.directory("act_empty_show_all_hubs")["text"],
        "Show All Hubs"
    );
    control(&f, p, "act_empty_show_all_hubs");
    assert_eq!(latest(&f, p, "query_directory")["hub"], "");

    let key = |key| f.send(p, json!({"op":"test_directory_key","key":key}));
    let pick_hub = |hub| {
        f.send(
            p,
            json!({"op":"test_pick","id":"directory_hub_picker","choice":hub}),
        )
    };
    let search = |query| f.send(p, json!({"op":"test_directory_query","query":query}));
    let check = |mode, hub, query, op| {
        let action = latest(&f, p, op);
        assert_eq!(action["mode"], mode);
        assert_eq!(action["hub"], hub);
        assert_eq!(action["query"], query);
        assert_eq!(inspect(&f, p).directory("directory_search")["text"], query);
    };
    pick_hub("work");
    search("No matching messages");
    control(&f, p, "open_directory");
    check("directory", "", "", "open_directory");
    pick_hub("personal");
    search("Review sessions");
    key("command-2");
    check(
        "activity",
        "work",
        "No matching messages",
        "query_directory",
    );
    key("command-1");
    check(
        "directory",
        "personal",
        "Review sessions",
        "query_directory",
    );
    key("command-k");
    check(
        "directory",
        "personal",
        "Review sessions",
        "query_directory",
    );

    key("command-2");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","hub":"work","peers":[],"activity":[],
        "activity_total":0,"activity_unread_count":0,"unread_count":1}),
    );
    let missing = inspect(&f, p);
    assert_eq!(
        missing.directory("act_empty_show_all_hubs")["text"],
        "Show All Hubs"
    );
    assert!(missing.directory("directory_empty_detail")["text"]
        .as_str()
        .unwrap()
        .contains("unread messages outside"));
    control(&f, p, "open_activity");
    check("activity", "", "", "open_directory");
    let inbox = latest(&f, p, "open_directory");
    assert_eq!(inbox["filter"], "unread");
    assert!(inbox.get("activity_offset").is_none());

    pick_hub("work");
    key("command-1");
    let mut single = state();
    single["hubs"][1]["enabled"] = json!(false);
    send_ui_fixture(&f, p, single);
    check("directory", "", "Review sessions", "query_directory");
    assert_eq!(
        inspect(&f, p).directory("directory_hub_picker")["hidden"],
        true
    );
    key("command-2");
    check("activity", "", "", "query_directory");
}

#[test]
fn appkit_directory_human_labels_normalize_legacy_defaults_and_preserve_custom_details() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    control(&f, p, "open_directory");
    for (title, about, expected_title, expected_about) in [
        ("", "Human", "@bob", ""),
        ("Human", "Human", "@bob", ""),
        ("@bob", "@bob", "@bob", ""),
        ("@bob (Me)", "@bob (Me)", "@bob", ""),
        ("Human Node (@old)", "Human Node (@old)", "@bob", ""),
        ("Review desk", "Review desk", "Review desk", ""),
        (
            "Review desk",
            "Release approvals",
            "Review desk",
            "Release approvals",
        ),
    ] {
        let mut human = peer("human");
        human["harness"] = json!("human");
        human["display_address"] = json!("@bob");
        human["title"] = json!(title);
        human["custom_title"] = json!(title == "Review desk");
        human["about"] = json!(about);
        human["attachments"] = json!([{"channel_id":"remote:human","location":"device","host_id":"remote","display_name":"laptop","availability":"ACTIVE","is_local":false}]);
        let mut agent = peer("agent");
        agent["title"] = json!("Human");
        agent["about"] = json!("Human");
        send_fixture(&f, p, json!({"op":"directory","peers":[human,agent]}));
        let s = inspect(&f, p);
        assert_eq!(
            s.directory("dir_title:personal:human")["text"],
            expected_title
        );
        assert_eq!(
            s.directory("dir_meta:personal:human")["text"],
            if expected_about.is_empty() {
                "@bob · Human · personal · laptop · acme/service · main".into()
            } else {
                format!("@bob · Human · personal · laptop · acme/service · main · {expected_about}")
            }
        );
        assert_eq!(s.directory("dir_title:personal:agent")["text"], "Fixture");
        assert_eq!(
            s.directory("dir_meta:personal:agent")["text"],
            "@bob · Fixture · personal · laptop · acme/service · main"
        );
    }
    let mut frame = state();
    frame["hubs"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"local","status":"connected","auth_mode":"none","user":"bob"}));
    send_ui_fixture(&f, p, frame.clone());
    let mut agent = peer("home");
    agent["session_id"] = json!("home-session");
    agent["title"] = json!("bob");
    agent["about"] = json!("Release audit");
    agent["cwd"] = json!("~");
    agent["repo"] = json!("");
    agent["branch"] = json!("");
    agent["host_name"] = json!("laptop.LOCAL");
    agent["attachments"] = json!([
        {"channel_id":"laptop:fixture","location":"device","host_id":"laptop","display_name":"laptop.local","availability":"ACTIVE","is_local":false},
        {"channel_id":"studio:fixture","location":"device","host_id":"studio","display_name":"studio.local","availability":"ACTIVE","is_local":false}
    ]);
    let mut remote_agent = agent.clone();
    remote_agent["is_self_principal"] = json!(true);
    frame["remote_fleet_fixture"] = json!([remote_agent]);
    send_ui_fixture(&f, p, frame);
    let remote_snap = inspect(&f, p);
    let remote_detail = remote_snap.menu("session_detail:remote:personal:home");
    assert_eq!(remote_detail["text"], "laptop — ~");
    assert_eq!(
        remote_snap.menu("session_title:remote:personal:home")["text"],
        "Release audit"
    );
    assert!(!remote_detail["tooltip"]
        .as_str()
        .unwrap()
        .contains(agent["display_address"].as_str().unwrap()));
    assert_eq!(
        remote_snap.menu("more:remote:personal:home").option("copy")["tooltip"],
        agent["display_address"]
    );
    let mut shadow = agent.clone();
    shadow["hub"] = json!("local");
    shadow["scoped_id"] = json!("local:home");
    shadow["display_address"] = json!(format!(
        "local:{}",
        shadow["display_address"].as_str().unwrap()
    ));
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[shadow,agent.clone()]}),
    );
    let s = inspect(&f, p);
    assert_eq!(
        s.directory("dir_title:personal:home")["text"],
        "Release audit"
    );
    assert_eq!(
        s.directory("dir_meta:personal:home")["text"],
        "@bob · Fixture · personal · laptop, studio · ~"
    );
    assert!(!s.directory("dir_title:local:home").is_null());
    assert_eq!(s["directory_matched_count"], 2);
    assert_eq!(s["directory_online_count"], 2);
    agent["about"] = json!("");
    send_fixture(&f, p, json!({"op":"directory","peers":[agent.clone()]}));
    assert_eq!(
        inspect(&f, p).directory("dir_title:personal:home")["text"],
        "Fixture"
    );
    // Foundation resolves the account home independently of the fixture's HOME.
    let home_basename = inspect(&f, p)["home_basename"].as_str().unwrap().to_owned();
    let at_home_basename = format!("@{home_basename}");
    // Description aliases share the daemon/UI process HOME, not the account database.
    let description_home = f.home.file_name().unwrap().to_str().unwrap();
    let at_description_home = format!("@{description_home}");
    for raw in [
        "bob",
        "@bob",
        home_basename.as_str(),
        at_home_basename.as_str(),
        "Fixture",
        "",
        "Agent",
        "Agent session",
        "Session",
        "CLI session",
        "Human",
        "Human node",
        "Human channel",
    ] {
        for (about, expected) in [
            ("CLI session", "Fixture"),
            ("bob", "Fixture"),
            ("@bob", "Fixture"),
            (description_home, "Fixture"),
            (at_description_home.as_str(), "Fixture"),
            (
                "account",
                if description_home.eq_ignore_ascii_case("account") {
                    "Fixture"
                } else {
                    "account"
                },
            ),
            (
                "@account",
                if description_home.eq_ignore_ascii_case("account") {
                    "Fixture"
                } else {
                    "@account"
                },
            ),
        ] {
            let expected = if raw == "Fixture" {
                raw
            } else if about.to_lowercase() == raw.to_lowercase() {
                "Fixture"
            } else {
                expected
            };
            agent["title"] = json!(raw);
            agent["about"] = json!(about);
            agent["cwd"] = json!(f.home);
            send_fixture(&f, p, json!({"op":"directory","peers":[agent.clone()]}));
            assert_eq!(
                inspect(&f, p).directory("dir_title:personal:home")["text"],
                expected,
                "raw={raw}, about={about}"
            );
            if about == description_home || about == at_description_home {
                assert_eq!(
                    inspect(&f, p).directory("dir_meta:personal:home")["tooltip"],
                    format!(
                        "@bob · Fixture · personal · laptop, studio · {}",
                        f.home.display()
                    )
                );
            }
        }
    }
    if home_basename.to_lowercase() != description_home.to_lowercase()
        && ![
            "bob",
            "@bob",
            "you (@bob)",
            "fixture",
            "human",
            "human node",
            "human channel",
            "human receiver",
            "you",
            "session",
            "coding session",
            "default",
            "agent",
            "agent session",
            "cli session",
        ]
        .contains(&home_basename.to_lowercase().as_str())
    {
        agent["title"] = json!("bob");
        agent["about"] = json!(home_basename);
        send_fixture(&f, p, json!({"op":"directory","peers":[agent.clone()]}));
        assert_eq!(
            inspect(&f, p).directory("dir_title:personal:home")["text"],
            home_basename,
            "A name outside this process's HOME and identity aliases remains distinct"
        );
    }
    agent["title"] = json!("Auth refactor");
    agent["custom_title"] = json!(false);
    for cwd in [json!("~"), json!(f.home)] {
        agent["cwd"] = cwd;
        for about in ["Auth refactor", "", "CLI session"] {
            agent["about"] = json!(about);
            send_fixture(&f, p, json!({"op":"directory","peers":[agent.clone()]}));
            let s = inspect(&f, p);
            assert_eq!(
                s.directory("dir_title:personal:home")["text"],
                "Auth refactor"
            );
            assert!(!s.directory("dir_meta:personal:home")["tooltip"]
                .as_str()
                .unwrap()
                .contains("Auth refactor"));
        }
    }
    agent["custom_title"] = json!(true);
    for title in ["bob", "Human"] {
        agent["title"] = json!(title);
        send_fixture(&f, p, json!({"op":"directory","peers":[agent.clone()]}));
        assert_eq!(
            inspect(&f, p).directory("dir_title:personal:home")["text"],
            title
        );
    }
    control(&f, p, "open_activity");
    control(&f, p, "act_filter:all");
    for (title, expected) in [
        ("@bob (Me)", "@bob → Agent"),
        (" @BOB (mE) ", "@bob → Agent"),
        ("Release review", "Release review · @bob → Agent"),
    ] {
        let activity = json!([{"hub":"personal","signal_id":"legacy-human","listener_id":"target","from_user":"bob","from_host_name":"laptop","from_harness":"human","from_title":title,"target_harness":"fixture","target_title":"Agent","target_scoped_id":"personal:target","message":"Review complete","created_at":"2030-01-01T00:00:00Z","unread":false,"for_me":false}]);
        send_fixture(
            &f,
            p,
            json!({"op":"directory","peers":[],"activity":activity,"activity_filter":"all"}),
        );
        let act = inspect(&f, p);
        assert_eq!(
            act.directory("act_title:personal:legacy-human")["text"],
            format!("{expected} · personal")
        );
        assert_eq!(
            act.directory("act_msg:personal:legacy-human")["tooltip"],
            "Review complete"
        );
    }
}

#[test]
fn real_daemon_activity_hides_opaque_human_routes_on_both_sides_of_a_send() {
    let personal = Fixture::new(json!({}));
    let work = Fixture::new(json!({}));
    let (_, personal_port) = personal.hub();
    let (_, work_port) = work.hub();
    let client = |user: &str| {
        let f = Fixture::new(json!({"default_hub":"personal","hubs":{
            "personal":{"url":format!("http://127.0.0.1:{personal_port}"),"authMode":"none"},
            "work":{"url":format!("http://127.0.0.1:{work_port}"),"authMode":"none","user":user}
        }}));
        f.daemon(&[("CITO_USER", user)]);
        f
    };
    let recipient = client("self.");
    let human = "SELECT owner_user, listener_id FROM local_listeners WHERE hub='work' AND harness='human' AND status='ACTIVE'";
    wait(|| recipient.rows(human).len() == 1);
    let target = &recipient.rows(human)[0];
    assert_eq!(target["owner_user"], "self.");
    let id = target["listener_id"].as_str().unwrap();
    let route = format!("work:self-{}", id.strip_prefix("c_").unwrap());
    let sender = client("alice");
    wait(|| sender.rows(human).len() == 1);
    let body = (1..=24)
        .map(|i| format!("**Review note {i:02}**: check the release checklist before publishing."))
        .collect::<Vec<_>>()
        .join("\n");
    let sent = sender.action_ok(json!({"op":"send_signal","hub":"work","to":id,"message":body}));
    let key = sent["signal_id"].as_str().unwrap();
    let signal = key.strip_prefix("work:").unwrap();
    wait(|| {
        recipient
            .rows("SELECT signal_id FROM local_signals WHERE hub='work'")
            .iter()
            .any(|row| row["signal_id"] == signal)
    });

    for (f, outbound, destination) in [(&recipient, false, "You"), (&sender, true, "Human")] {
        let ui = start(f);
        f.send(ui, f.snapshot());
        f.send(
            ui,
            json!({"op":"test_open_panel","surface":"directory","mode":"activity"}),
        );
        control(f, ui, "act_filter:all");
        let page = f.action_ok(latest(f, ui, "query_directory"));
        let item = &page["activity"][0];
        assert_eq!(item["signal_id"], signal, "{page}");
        assert_eq!(item["outbound"], outbound);
        assert_eq!(item["target_harness"], "human");
        assert_eq!(item["target_display_address"], route);
        assert_eq!(item["target_scoped_id"], route);
        assert_eq!(item["message_truncated"], true, "{item}");
        let key = if outbound {
            key.to_owned()
        } else {
            received_key(item)
        };
        f.send(ui, page);
        control(f, ui, &format!("activity_row:{key}"));
        let snapshot = inspect(f, ui);
        for (view, expected) in [
            (
                format!("act_title:{key}"),
                format!(" → {destination} · work"),
            ),
            (
                "reader_text".to_owned(),
                format!(" → {destination}\nwork · "),
            ),
        ] {
            let node = snapshot.directory(&view);
            let text = node["text"].as_str().unwrap();
            assert!(text.contains(&expected) && !text.contains(&route), "{text}");
        }
        message_command(f, ui, &key, "Details…");
        let details = inspect(f, ui).directory("details_text");
        assert!(details["text"]
            .as_str()
            .unwrap()
            .lines()
            .any(|line| line == format!("To: {route}")));
        control(f, ui, "details_done");
        if outbound {
            continue;
        }

        f.send(
            ui,
            json!({"op":"test_resize_panel","surface":"directory","width":480,"height":420}),
        );
        let before = inspect(f, ui);
        assert_eq!(before["composer_open"], false);
        assert_eq!(before.directory("reader_back")["hidden"], false);
        let request = latest(f, ui, "read_activity_message");
        f.send(ui, f.action_ok(request));
        for style in ["legacy", "overlay"] {
            f.send(ui, json!({"op":"test_tile_scroll_views","style":style}));
            let compact = inspect(f, ui);
            assert_eq!(
                compact["directory_selected_activity"],
                before["directory_selected_activity"]
            );
            assert_eq!(compact.directory("reader_back")["hidden"], false);
            assert_eq!(
                compact.directory("reader_body_scroll")["scroll_required"],
                true
            );
            let reader = compact.directory("reader_text");
            assert!(reader["text"].as_str().unwrap().contains("Review note 24"));
            assert!(reader["runs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|run| run["text"] == "Review note 24" && run["bold"] == true));
            f.send(
                ui,
                json!({"op":"test_scroll","id":"reader_body_scroll","offset":10000}),
            );
            let scrolled = inspect(f, ui);
            assert!(scrolled.directory("reader_text")["visible_text"]
                .as_str()
                .unwrap()
                .contains("Review note 24"));
        }
        assert_eq!(f.frames_for(ui, "ack_signals").count(), 0);
        control(f, ui, &format!("reader_reply:{key}"));
        f.send(
            ui,
            json!({"op":"test_composer_input","value":"A draft to keep"}),
        );
        control(f, ui, "composer_send");
        let send = latest(f, ui, "send_signal");
        let diagnostic = (1..=24)
            .map(|i| format!("Diagnostic line {i:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        // Inject a failed transport receipt, not a replacement inbox projection.
        f.send(ui, json!({"op":"composer_result","request_id":send["request_id"],"ok":false,"committed":false,
            "outcome_unknown":false,"hub":"work","error":diagnostic}));
        let rejected = inspect(f, ui);
        assert_eq!(rejected.directory("reader_back")["hidden"], false);
        assert!(
            rejected.directory("reader_body_scroll")["content_height"]
                .as_f64()
                .unwrap()
                > 100.0
        );
        assert_eq!(
            rejected.directory("composer_error_details")["enabled"],
            true
        );
        if let Some(dir) = std::env::var_os("CITO_TEST_SNAPSHOT_DIR") {
            let dir = std::path::PathBuf::from(dir);
            for style in ["overlay", "legacy"] {
                f.send(ui, json!({"op":"test_tile_scroll_views","style":style}));
                for (width, height) in [(736, 440), (480, 420)] {
                    f.send(ui, json!({"op":"test_resize_panel","surface":"directory","width":width,"height":height}));
                    for appearance in ["light", "dark"] {
                        let path = dir.join(format!(
                            "activity-diagnostic-{width}x{height}-{style}-{appearance}.png"
                        ));
                        capture_png(
                            f,
                            ui,
                            "directory",
                            &path,
                            Some(appearance),
                            Some((2 * width, 2 * height)),
                        );
                    }
                }
            }
        }
        control(f, ui, "composer_error_details");
        let details = inspect_unchecked(f, ui, None);
        assert_eq!(details.directory("details_text")["text"], diagnostic);
        assert_eq!(
            details.directory("workspace_details_scroll")["scroll_required"],
            true
        );
        if let Some(dir) = std::env::var_os("CITO_TEST_SNAPSHOT_DIR") {
            let sheet = &details["directory_items"][0];
            let pixels = |axis| (sheet[axis].as_f64().unwrap() * 2.0) as u32;
            for appearance in ["light", "dark"] {
                let path = std::path::Path::new(&dir)
                    .join(format!("activity-diagnostic-details-{appearance}.png"));
                capture_png(
                    f,
                    ui,
                    "directory",
                    &path,
                    Some(appearance),
                    Some((pixels("width"), pixels("height"))),
                );
            }
        }
        control(f, ui, "details_done");
        control(f, ui, "reader_back");
        let list = inspect(f, ui);
        assert_eq!(
            list["directory_selected_activity"],
            before["directory_selected_activity"]
        );
        assert_eq!(list.directory("composer_input")["text"], "A draft to keep");
        assert_eq!(list.directory("directory_scroll")["hidden"], false);
        assert_eq!(f.frames_for(ui, "send_signal").count(), 1);
        assert_eq!(f.frames_for(ui, "ack_signals").count(), 0);
    }
}

#[test]
fn activity_destinations_keep_routes_in_details_and_actions_bound_to_the_selection() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    f.send(
        p,
        json!({"op":"test_open_panel","surface":"directory","mode":"activity"}),
    );
    control(&f, p, "act_filter:all");
    let title = "Review #issue-123";
    let collision = "self-0123456789abcdef";
    let scoped = format!("{collision}:target");
    let cases = [
        (
            collision,
            "scoped",
            "fixture",
            "Review self-0123456789abcdef",
            "bob/fixture#abcd",
            collision,
            "Review self-0123456789abcdef",
        ),
        (
            collision, "handle", "human", "Inbox", "@alice", collision, "@alice",
        ),
        (
            collision,
            "named",
            "fixture",
            "Build",
            collision,
            scoped.as_str(),
            "Build",
        ),
        (
            collision,
            "fallback",
            "fixture",
            "",
            collision,
            scoped.as_str(),
            "Agent",
        ),
        (
            "personal",
            "first",
            "fixture",
            "\n Review #issue-123 \r\nsecond line",
            "bob/fixture#abcd",
            "personal:bob-1234",
            title,
        ),
        (
            "personal",
            "second",
            "fixture",
            title,
            "bob/fixture#5678",
            "personal:bob-5678",
            title,
        ),
        (
            "personal",
            "sent",
            "fixture",
            "#feed",
            "personal:bob/fixture#cafe",
            " \t",
            "#feed",
        ),
        (
            "personal",
            "empty",
            "fixture",
            " \n\t",
            "bob/fixture#9876",
            "bob/fixture#9876",
            "Agent",
        ),
        (
            "personal",
            "human",
            "human",
            "Inbox",
            "@alice",
            "personal:alice",
            "@alice",
        ),
        (
            "personal",
            "blank",
            "human",
            "Inbox",
            " \t",
            "personal:person",
            "You",
        ),
        ("personal", "missing", "", "", "", "", "Agent"),
        (
            "work",
            "sent-handle",
            "human",
            "Inbox",
            "work:@alice",
            "work:alice",
            "work:@alice",
        ),
        (
            "personal",
            "sent-named",
            "human",
            "\n Alice \nInbox",
            collision,
            scoped.as_str(),
            "Alice",
        ),
        (
            "personal",
            "sent-scoped",
            "human",
            scoped.as_str(),
            collision,
            scoped.as_str(),
            "Human",
        ),
        (
            "personal",
            "sent-address",
            "human",
            collision,
            collision,
            scoped.as_str(),
            "Human",
        ),
        ("personal", "sent-missing", "human", "", "", "", "Human"),
        (
            "personal", "same", "human", "Inbox", "@alice", "@alice", "You",
        ),
    ];
    let activity = cases.map(|(hub, id, harness, name, address, scoped, _)| {
        let mut item = json!({"hub":hub,"signal_id":id,"listener_id":id,
            "from_user":"alice","from_host_name":if scoped == collision { "" } else { "laptop" },"from_title":"Checks #1234",
            "target_harness":harness,"target_title":name,"outbound":id.starts_with("sent"),
            "message":format!("{id} #issue-123\nKeep #dead {collision}"),"reply_preview":format!("See #beef {collision}"),
            "created_at":"2030-01-01T00:00:00Z","unread":false});
        if !address.is_empty() {
            item["target_display_address"] = json!(address);
            item["target_scoped_id"] = json!(scoped);
        }
        item
    });
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":activity}),
    );
    for (hub, id, _, _, address, scoped, destination) in cases {
        let key = format!("{hub}:{id}");
        control(&f, p, &format!("activity_row:{key}"));
        // Selection can recycle offscreen rows; materialize them after the click.
        let snapshot = inspect(&f, p);
        assert_eq!(snapshot["directory_selected_activity"]["hub"], hub);
        assert_eq!(snapshot["directory_selected_activity"]["signal_id"], id);
        let row = snapshot.directory(&format!("act_title:{key}"));
        let reader = snapshot.directory("reader_text");
        let sender = if id.starts_with("sent") {
            "You"
        } else {
            "Checks #1234 · @alice"
        };
        assert_eq!(row["text"], format!("{sender} → {destination} · {hub}"));
        assert_eq!(row["tooltip"], row["text"]);
        assert_eq!(reader["accessibility_label"], "Message content");
        let text = reader["text"].as_str().unwrap();
        let metadata = if scoped == collision {
            format!("{hub} · ")
        } else {
            format!("{hub} · laptop · ")
        };
        assert!(text.starts_with(&format!("{sender} → {destination}\n{metadata}")));
        assert!(text.contains(&format!("In reply to: See #beef {collision}")));
        assert!(!text.contains("From device: "));
        let message = format!("{id} #issue-123\nKeep #dead {collision}");
        assert!(text.ends_with(&message));
        for view in [&row, &reader] {
            assert_eq!(view["hidden"], false);
            assert_eq!(view["accessibility_value"], view["text"]);
            for field in [
                "text",
                "accessibility_value",
                "accessibility_label",
                "tooltip",
            ] {
                let value = view[field].as_str().unwrap();
                assert!(
                    !value.contains("/fixture") && !value.contains("personal:bob"),
                    "{field}: {value}"
                );
            }
        }
        control(&f, p, &format!("reader_copy:{key}"));
        assert_eq!(inspect(&f, p)["clipboard"], message);
        message_command(&f, p, &key, "Details…");
        let details = inspect(&f, p).directory("details_text");
        assert_eq!(details["selectable"], true);
        let routes = match (address.trim(), scoped.trim()) {
            ("", "") => format!("To: {destination}"),
            ("", _) => format!("To: {scoped}"),
            (_, "") => format!("To: {address}"),
            _ if address == scoped => format!("To: {address}"),
            _ => format!("To: {address}\nTarget ID: {scoped}"),
        };
        let device = if scoped == collision {
            ""
        } else {
            "\nFrom device: laptop"
        };
        assert_eq!(
            details["text"],
            format!(
                "Hub: {hub}\nSignal ID: {id}\nFrom: {sender}\n{routes}{device}\nTime: 2030-01-01T00:00:00Z\n\nOriginal message:\n{message}"
            )
        );
        control(&f, p, "details_done");
    }
}

#[test]
fn activity_projection_is_atomic_and_only_unread_human_replies_acknowledge() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    frame["activity_has_any"] = json!(true);
    send_ui_fixture(&f, p, frame.clone());
    control(&f, p, "open_activity");
    control(&f, p, "act_filter:all");
    let item = |id, target, unread| {
        json!({"hub":"personal","signal_id":id,"listener_id":"c_target","from_user":"bob",
            "from_host_name":"laptop","from_harness":"fixture","from_title":"Schema work",
            "from_scoped_id":"personal:sender","target_harness":target,"target_title":"Review",
            "target_scoped_id":"personal:target","message":"Approve?","created_at":"2030-01-01T00:00:00Z",
            "unread":unread,"for_me":true,"can_reply":true,"row_generation":format!("generation-{id}")})
    };
    let mut outbound = item("outbound", "human", true);
    outbound["outbound"] = json!(true);
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":[
        item("agent-unread", "fixture", true), outbound, item("human-read", "human", false),
        item("human-unread", "human", true)], "activity_total":18,"activity_unread_count":9,"activity_filter":"all"}),
    );
    let summary = |snapshot: &Value| snapshot.directory("directory_summary")["text"].clone();
    assert_eq!(summary(&inspect(&f, p)), "18 messages · 9 unread");

    frame["unread_count"] = json!(4);
    send_ui_fixture(&f, p, frame);
    let preserved = inspect(&f, p);
    assert_eq!(preserved["unread_count"], 4);
    assert_eq!(summary(&preserved), "18 messages · 9 unread");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity_total":55,"activity_filter":"me","activity_query":"foreign slice"}),
    );
    assert_eq!(summary(&inspect(&f, p)), "18 messages · 9 unread");

    for id in ["agent-unread", "outbound"] {
        control(&f, p, &format!("activity_row:personal:{id}"));
        let reader = inspect(&f, p);
        assert_eq!(
            reader.directory(&format!("reader_copy:personal:{id}"))["enabled"],
            true
        );
        assert!(reader
            .directory(&format!("reader_reply:personal:{id}"))
            .is_null());
        assert_message_actions(&reader, &format!("personal:{id}"), false);
    }
    for id in ["human-read", "human-unread"] {
        control(&f, p, &format!("activity_row:personal:{id}"));
        assert_message_actions(
            &inspect(&f, p),
            &format!("personal:{id}"),
            id == "human-unread",
        );
        control(&f, p, &format!("reader_reply:personal:{id}"));
        assert_eq!(inspect(&f, p)["composer_reply_signal_id"], id);
        f.send(p, json!({"op":"test_composer_input","value":"Reply"}));
        control(&f, p, "composer_send");
        let send = latest(&f, p, "send_signal");
        assert_eq!(f.frames_for(p, "ack_signals").count(), 0);
        f.send(
            p,
            json!({"op":"composer_result","ok":true,"request_id":send["request_id"]}),
        );
        assert_eq!(inspect(&f, p)["composer_open"], false);
    }
    for (flag, sender) in [
        (json!(false), json!("personal:sender")),
        (json!(true), Value::Null),
        (Value::Null, json!("personal:sender")),
    ] {
        let mut denied = item("denied", "human", true);
        denied["can_reply"] = flag;
        denied["from_scoped_id"] = sender;
        send_fixture(
            &f,
            p,
            json!({"op":"directory","peers":[],"activity":[denied],"activity_filter":"all"}),
        );
        let reader = inspect(&f, p);
        assert!(reader.directory("reader_text")["text"]
            .as_str()
            .unwrap()
            .contains("Check Hub access in Details"));
        let reply = reader.directory("reader_reply:personal:denied");
        assert_eq!(reply["enabled"], false);
        f.send(p, json!({"op":"test_directory_key","key":"return"}));
        assert_eq!(
            inspect(&f, p).directory("directory_composer")["hidden"],
            true
        );
    }
    let acks: Vec<_> = f.frames_for(p, "ack_signals").collect();
    assert_eq!(acks.len(), 1);
    assert_eq!(acks[0]["signal_id"], "human-unread");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":[item("manual", "human", true)],"activity_filter":"all"}),
    );
    control(&f, p, "mark_read_activity:personal:manual");
    inspect(&f, p);
    assert_eq!(f.frames_for(p, "ack_signals").count(), 2);
    assert_eq!(latest(&f, p, "ack_signals")["signal_id"], "manual");
}

#[test]
fn retained_activity_details_recover_disabled_and_missing_hubs_only_for_the_current_selection() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["hubs"][1]["enabled"] = json!(false);
    let mut frame = state_with_settings(cfg.clone());
    frame["hubs"].as_array_mut().unwrap().pop();
    send_ui_fixture(&f, p, frame);
    f.send(
        p,
        json!({"op":"test_open_panel","surface":"directory","mode":"activity"}),
    );
    control(&f, p, "act_filter:all");
    let item = |hub, id, target, outbound| {
        json!({"hub":hub,"signal_id":id,"listener_id":"inbox",
        "from_user":"bob","from_host_name":"laptop","from_title":"Review","target_harness":target,
        "target_title":"Inbox","message":"Ready for review?","created_at":"2030-01-01T00:00:00Z",
        "unread":true,"can_reply":false,"outbound":outbound})
    };
    let disabled = item("work", "retained", "human", false);
    let missing = item("cloud", "retained", "human", false);
    let mut held = item("personal", "held", "human", false);
    held["held_reason"] = json!("unlistened");
    held["can_reply"] = json!(true);
    held["from_scoped_id"] = json!("personal:sender");
    let page = json!({"op":"directory","peers":[],"activity_unread_count":3,"activity":[disabled,missing,held,
        item("work","sent","human",true),item("work","agent","fixture",false)]});
    send_fixture(&f, p, page.clone());
    let recover = "details_hub_settings";
    let details = |hub: &str| {
        control(&f, p, &format!("activity_row:{hub}:retained"));
        message_command(&f, p, &format!("{hub}:retained"), "Details…");
        assert_eq!(inspect(&f, p).directory(recover)["enabled"], true);
    };
    for appearance in ["light", "dark"] {
        f.send(p, json!({"op":"test_appearance","appearance":appearance}));
        for id in ["agent", "sent"] {
            control(&f, p, &format!("activity_row:work:{id}"));
            let s = inspect(&f, p);
            assert_eq!(
                s.directory(&format!("reader_actions:work:{id}"))["options"][0]["enabled"],
                true
            );
            assert!(s.directory(&format!("reader_reply:work:{id}")).is_null());
            assert_message_actions(&s, &format!("work:{id}"), false);
        }
        for hub in ["work", "cloud"] {
            control(&f, p, &format!("activity_row:{hub}:retained"));
            let reader = inspect(&f, p);
            assert!(reader.directory("reader_text")["text"]
                .as_str()
                .unwrap()
                .contains("Check Hub access in Details"));
            assert_eq!(
                reader.directory(&format!("reader_reply:{hub}:retained"))["enabled"],
                false
            );
            if hub == "work" {
                render_png_as(
                    &f,
                    p,
                    "directory",
                    &format!("disabled-hub-reader-{appearance}.png"),
                    Some(appearance),
                );
            }
            message_command(&f, p, &format!("{hub}:retained"), "Details…");
            let sheet = inspect(&f, p);
            assert!(sheet.directory("details_text")["text"]
                .as_str()
                .unwrap()
                .starts_with(&format!("Hub: {hub}\n")));
            let button = sheet.directory(recover);
            assert_eq!(button["text"], "Open Hub Settings");
            assert_eq!(button["enabled"], true);
            if hub == "work" {
                if let Some(dir) = std::env::var_os("CITO_TEST_SNAPSHOT_DIR") {
                    let root = &sheet["directory_items"][0];
                    let size = |axis: &str| (root[axis].as_f64().unwrap() * 2.0) as u32;
                    capture_png(
                        &f,
                        p,
                        "directory",
                        &std::path::Path::new(&dir)
                            .join(format!("disabled-hub-details-{appearance}.png")),
                        Some(appearance),
                        Some((size("width"), size("height"))),
                    );
                }
            }
            control(&f, p, recover);
            let opened = inspect(&f, p);
            assert_eq!(opened["settings_open"], true);
            assert_eq!(opened["settings_tab"], "hubs");
            if hub == "work" {
                let enable = opened.settings("toggle_hub:work");
                assert_eq!(enable["text"], "Enable");
                assert_eq!(enable["focused"], true);
                assert_eq!(enable["enabled"], true);
            } else {
                assert!(opened.settings("settings_hub:cloud").is_null());
                assert_eq!(opened.settings("open_add_hub")["enabled"], true);
            }
            control(&f, p, "close_settings");
        }
        control(&f, p, "activity_row:personal:held");
        message_command(&f, p, "personal:held", "Details…");
        assert_eq!(inspect(&f, p).directory(recover)["enabled"], true);
        control(&f, p, "details_done");
        assert_eq!(inspect(&f, p)["settings_open"], false);
    }
    // The live principal can change before the next Settings frame arrives.
    message_command(&f, p, "personal:held", "Details…");
    let mut changed_live = state();
    changed_live["hubs"].as_array_mut().unwrap().pop();
    changed_live["hubs"][0]["principal_id"] = json!("new-account");
    send_ui_fixture(&f, p, changed_live);
    assert_eq!(inspect(&f, p).directory(recover)["enabled"], true);
    control(&f, p, recover);
    assert_eq!(inspect(&f, p)["settings_open"], false);
    // A refresh can select the same signal ID on a different Hub underneath the sheet.
    details("work");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":[missing]}),
    );
    control(&f, p, recover);
    let changed = inspect(&f, p);
    assert_eq!(changed["directory_selected_activity"]["hub"], "cloud");
    assert_eq!(changed["settings_open"], false);
    // A newly configured Hub must not inherit an old sheet's recovery.
    details("cloud");
    let mut added = cfg["hubs"][1].clone();
    added["name"] = json!("cloud");
    cfg["hubs"].as_array_mut().unwrap().push(added);
    send_ui_fixture(&f, p, json!({"op":"settings","settings":cfg}));
    control(&f, p, recover);
    assert_eq!(inspect(&f, p)["settings_open"], false);
    send_fixture(&f, p, page);
    details("work");
    cfg["hubs"][1]["enabled"] = json!(true);
    send_ui_fixture(&f, p, json!({"op":"settings","settings":cfg}));
    control(&f, p, recover);
    assert_eq!(inspect(&f, p)["settings_open"], false);
    assert_eq!(f.frames_for(p, "setup_toggle_hub").count(), 0);
}

#[test]
fn appkit_activity_copy_cancels_a_press_when_a_correlated_refresh_reuses_the_row() {
    tracked_reader_refresh("reader_copy", None);
}

#[test]
fn activity_context_menu_routes_the_clicked_row_and_fences_stale_projection() {
    let (f, ui) = ui_fixture();
    let mut snapshot = state();
    snapshot["hubs"][0]["url"] = json!("https://id.example.com");
    snapshot["hubs"][0]["principal_id"] = json!("alice-id");
    send_ui_fixture(&f, ui, snapshot.clone());
    control(&f, ui, "open_activity");
    let items = ["one", "two"].map(|id| json!({"hub":"personal","signal_id":id,"listener_id":"inbox","from_user":"alice","from_host_name":"desktop","from_scoped_id":"personal:alice","can_reply":id == "one","target_harness":"human","target_title":"Inbox","message":format!("Message {id}"),"created_at":"2030-01-01T00:00:00Z","unread":id == "one","row_generation":format!("generation-{id}")}));
    let page =
        json!({"op":"directory","peers":[],"activity":items,"activity_snapshot":"1:fixture"});
    send_fixture(&f, ui, page.clone());
    let original = inspect(&f, ui);
    let row = |id: &str| format!("activity_row:personal:{id}");
    assert_eq!(original["directory_selected_id"], "one");
    assert_message_actions(&original, "personal:one", true);
    for (id, titles) in [
        (
            "one",
            &["Reply", "Mark Read", "Copy", "Details…", "Remove…"][..],
        ),
        ("two", &["Copy", "Details…", "Remove…"][..]),
    ] {
        let activity = original.directory(&row(id));
        let commands = activity["options"].as_array().unwrap();
        assert!(commands.iter().all(|item| item["enabled"] == true));
        assert_eq!(
            commands
                .iter()
                .map(|item| item["title"].as_str().unwrap())
                .collect::<Vec<_>>(),
            titles
        );
    }
    let keyboard_menu = || {
        f.send(ui, json!({"op":"test_focus_field","id":"directory_table"}));
        f.send(ui, json!({"op":"test_key_event","surface":"directory","character":"\u{f70d}","modifiers":["shift"],"key_code":109}));
        inspect(&f, ui);
    };
    keyboard_menu();
    let shown = "directory-selection-menu personal:one Reply, Mark Read, Copy, Details…, Remove…";
    assert!(f.output(ui, true).contains(shown));
    directory_command(&f, ui, &row("two"), "Copy");
    let copied = inspect(&f, ui);
    assert_eq!(copied["directory_selected_id"], "two");
    assert_eq!(copied["clipboard"], "Message two");
    directory_command(&f, ui, &row("one"), "Mark Read");
    assert_eq!(latest(&f, ui, "ack_signals")["signal_id"], "one");

    f.send(
        ui,
        json!({"op":"test_directory_query","query":"Different scope"}),
    );
    keyboard_menu();
    directory_command(&f, ui, &row("one"), "Mark Read");
    let stale = inspect(&f, ui);
    assert_eq!(f.output(ui, true).matches(shown).count(), 1);
    assert_eq!(f.frames_for(ui, "ack_signals").count(), 1);
    assert!(stale.directory(&row("one"))["options"].is_null());

    f.send(ui, json!({"op":"test_directory_query","query":""}));
    send_fixture(&f, ui, page);
    keyboard_menu();
    assert_eq!(f.output(ui, true).matches(shown).count(), 2);
    snapshot["hubs"][0]["principal_id"] = json!("bob-id");
    send_ui_fixture(&f, ui, snapshot);
    keyboard_menu();
    directory_command(&f, ui, &row("one"), "Mark Read");
    let revoked = inspect(&f, ui);
    assert_eq!(f.output(ui, true).matches(shown).count(), 2);
    assert_eq!(f.frames_for(ui, "ack_signals").count(), 1);
    assert!(revoked.directory(&row("one"))["options"].is_null());
}

#[test]
fn appkit_activity_remove_cannot_retarget_a_native_menu_across_a_correlated_refresh() {
    tracked_reader_refresh("reader_actions", Some("Remove…"));
}

fn tracked_reader_refresh(command: &str, title: Option<&str>) {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    control(&f, p, "open_activity");
    control(&f, p, "act_filter:all");
    let activity = |ids: [&str; 3]| {
        ids.map(|id| json!({"hub":"personal","signal_id":id,
        "listener_id":"c_target","from_user":"bob","from_host_name":"laptop","from_harness":"fixture",
        "from_title":"Schema work","target_harness":"human","target_title":"Review","message":"Approve?",
        "created_at":"2030-01-01T00:00:00Z","unread":false,"for_me":true,"can_reply":true}))
    };
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":activity(["a", "b", "c"]),"activity_filter":"all","activity_snapshot":"3:fixture"}),
    );
    f.send(p, json!({"op":"test_clipboard","text":"Unchanged"}));
    control(&f, p, "activity_row:personal:a");
    let original = inspect(&f, p);
    assert_eq!(original["directory_selected_index"], 0);
    assert_eq!(
        original.directory("reader_copy:personal:a")["hidden"],
        false
    );
    assert_message_actions(&original, "personal:a", false);
    assert_eq!(
        original.directory("reader_actions:personal:a")["options"][1]["enabled"],
        true
    );
    let request = latest(&f, p, "query_directory");
    let mut refresh = json!({"op":"directory","peers":[],"activity":activity(["b", "c", "d"]),"activity_filter":"all","activity_snapshot":"4:fixture"});
    for key in ["request_id", "query", "scope", "harness"] {
        refresh[key] = request[key].clone();
    }
    f.send(
        p,
        json!({"op":"test_tracked_row_press","id":format!("{command}:personal:a"),"title":title,"refresh":refresh}),
    );
    wait(|| f.output(p, true).contains("tracked-row-release"));
    if let Some(title) = title {
        assert!(f
            .output(p, true)
            .contains(&format!("tracked-menu-release {title} true")));
    }
    let refreshed = inspect(&f, p);
    assert!(refreshed.directory("reader_copy:personal:a").is_null());
    assert_eq!(
        refreshed.directory("reader_copy:personal:b")["enabled"],
        true
    );
    assert_eq!(refreshed["clipboard"], "Unchanged");
    assert!(
        f.output(p, true)
            .contains("tracked-row-press true false personal:b"),
        "{}",
        f.output(p, true)
            .lines()
            .find(|line| line.contains("tracked-row-press"))
            .unwrap_or("no tracked press")
    );
    assert_eq!(f.frames_for(p, "clear_activity_history").count(), 0);
    // Exercise the incremental keyboard path after the replacement, then release inside B normally.
    let reloads = super::lazy_rendering::render_state(&f, p)["directory_reloads"].clone();
    f.send(p, json!({"op":"test_directory_key","key":"down"}));
    assert_eq!(inspect(&f, p)["directory_selected_index"], 1);
    assert_eq!(
        super::lazy_rendering::render_state(&f, p)["directory_reloads"],
        reloads
    );
    control(&f, p, "activity_row:personal:b");
    f.send(
        p,
        json!({"op":"test_tracked_row_press","id":"reader_copy:personal:b"}),
    );
    assert_eq!(inspect(&f, p)["clipboard"], "Approve?");
    message_command(&f, p, "personal:b", "Remove…");
    let remove = latest(&f, p, "clear_activity_history");
    assert_eq!(remove["signal_id"], "b");
    assert_eq!(remove["hub"], "personal");
    assert_eq!(remove["activity_snapshot"], "4:fixture");
    assert_eq!(f.frames_for(p, "clear_activity_history").count(), 1);
}

#[test]
fn activity_search_and_table_return_read_and_shift_return_replies_only_to_a_current_result() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    control(&f, p, "open_activity");
    let mut item = json!({"hub":"personal","signal_id":"message","listener_id":"c_human","from_user":"bob","from_host_name":"laptop","from_scoped_id":"personal:one","target_harness":"human","target_title":"You","message":"Approve?","created_at":"2030-01-01T00:00:00Z","unread":true,"can_reply":false});
    let project = |item: &Value| {
        send_fixture(
            &f,
            p,
            json!({"op":"directory","peers":[],"activity":[item],"activity_filter":"me"}),
        );
        assert_eq!(inspect(&f, p)["directory_selected_id"], item["signal_id"]);
    };
    let focus = |id| f.send(p, json!({"op":"test_focus_field","id":id}));
    let press_return = |modifiers: &[&str], repeat: bool| {
        f.send(
            p,
            json!({"op":"test_key_event","surface":"directory","character":"\r","key_code":36,"modifiers":modifiers,"repeat":repeat}),
        )
    };

    project(&item);
    focus("directory_search");
    press_return(&[], false);
    assert_eq!(inspect(&f, p)["composer_open"], false);

    item["can_reply"] = json!(true);
    project(&item);
    f.send(p, json!({"op":"test_directory_query","query":"Approve"}));
    for id in ["directory_search", "directory_table"] {
        focus(id);
        press_return(&[], false);
        let pending = inspect(&f, p);
        assert_eq!(pending["directory_selected_id"], "message");
        assert_eq!(pending["composer_open"], false, "{id}");
        assert_eq!(f.frames_for(p, "ack_signals").count(), 0, "{id}");
    }

    project(&item);
    focus("directory_search");
    f.send(
        p,
        json!({"op":"test_editor_marked","surface":"directory","value":"x"}),
    );
    assert!(inspect(&f, p)["field_editors"]
        .as_array()
        .unwrap()
        .iter()
        .any(|editor| editor["id"] == "directory_search" && editor["marked"] == true));
    press_return(&[], false);
    assert_eq!(inspect(&f, p)["composer_open"], false);

    f.send(p, json!({"op":"test_focus_field","id":"directory_table"}));
    f.send(p, json!({"op":"test_directory_query","query":""}));
    for (i, id) in ["directory_search", "directory_table"]
        .into_iter()
        .enumerate()
    {
        item["signal_id"] = json!(format!("message-{i}"));
        project(&item);
        focus(id);
        for (modifiers, repeat) in [
            (&["option"][..], false),
            (&["option", "shift"][..], false),
            (&[][..], true),
        ] {
            press_return(modifiers, repeat);
            assert_eq!(
                inspect(&f, p)["composer_open"],
                false,
                "{id}: {modifiers:?}, repeat={repeat}"
            );
            assert_eq!(f.frames_for(p, "ack_signals").count(), 0);
        }
        press_return(&[], false);
        assert_eq!(
            inspect(&f, p)["composer_open"],
            false,
            "Return must only read"
        );
        focus(id);
        press_return(&["shift"], false);
        let reply = inspect(&f, p);
        assert_eq!(reply["composer_open"], true, "{id}");
        assert_eq!(reply["composer_target"], "personal:one");
        assert_eq!(reply["composer_reply_signal_id"], item["signal_id"]);
        assert_eq!(f.frames_for(p, "ack_signals").count(), 0);
        focus("composer_cancel");
        assert_eq!(inspect(&f, p).directory("composer_cancel")["focused"], true);
        press_return(&["option", "shift"], false);
        assert_eq!(inspect(&f, p)["composer_open"], true);
        press_return(&[], false);
        assert_eq!(inspect(&f, p)["composer_open"], false);
    }
}

#[test]
fn appkit_activity_reply_filters_navigation_and_read_all() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    let activity = json!([{"hub":"personal","signal_id":"personal:sig_unread","listener_id":"c_human","from_user":"bob","from_host_name":"laptop","from_harness":"fixture","from_title":"Schema work","from_scoped_id":"personal:one","target_harness":"human","target_title":"Me","target_scoped_id":"personal:me","message":"Approve?","held_reason":null,"in_reply_to":null,"created_at":"2030-01-01T00:00:00Z","unread":true,"for_me":true,"can_reply":true},{"hub":"personal","signal_id":"personal:sig_read","listener_id":"c_other","from_user":"alice","from_host_name":"desktop","from_harness":"fixture","from_title":"Other","from_scoped_id":"personal:two","target_harness":"fixture","target_title":"Other","target_scoped_id":"personal:other","message":"Done","held_reason":null,"in_reply_to":null,"created_at":"2030-01-01T00:00:00Z","unread":false,"for_me":false}]);
    let mut activity = activity;
    activity[1]["message"] =
        json!("First line\nSecond line\nThird line\nFourth line\nFifth line\nSixth line");
    frame["activity"] = activity.clone();
    frame["activity_filter"] = json!("me");
    frame["activity_snapshot"] = json!("2:fixture");
    frame["unread_count"] = json!(1);
    send_ui_fixture(&f, p, frame.clone());
    control(&f, p, "open_activity");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":[activity[0]],"activity_filter":"me","activity_snapshot":"2:fixture"}),
    );
    let s = inspect(&f, p);
    assert_eq!(s["directory_mode"], "activity");
    assert_eq!(
        s.directory("activity_filter_track")["selected_id"],
        "act_filter:me"
    );
    let preview = s.directory("act_msg:personal:personal:sig_unread");
    assert_eq!(preview["text"], "Approve?");
    assert_eq!(preview["tooltip"], "Approve?");
    assert_eq!(
        s.directory("act_unread:personal:personal:sig_unread")["hidden"],
        false
    );
    assert_eq!(preview["maximum_lines"], 1);
    assert_eq!(s.directory("act_filter:unread")["border_width"], 0);
    assert_eq!(s.directory("act_filter:me")["border_width"], 0);
    assert_eq!(s.directory("activity_list_actions")["enabled"], false);
    assert_eq!(
        s.directory("directory_shortcuts")["text"],
        "↵ Read    ⎋ Close"
    );
    let row = s.directory("activity_row:personal:personal:sig_unread");
    assert_eq!(row["height"], 52);
    let children = nodes(&row["children"]);
    assert!(!children
        .iter()
        .any(|n| n["id"].as_str().unwrap_or_default().starts_with("reader_")));
    assert!(!children.iter().any(|n| n["id"] == "online_presence_dot"));
    assert!(s.directory("act_time:personal:personal:sig_unread")["text"]
        .as_str()
        .unwrap()
        .contains("Just now"));
    assert_eq!(s.directory("message_reader")["hidden"], false);
    message_command(&f, p, "personal:personal:sig_unread", "Remove…");
    let confirmation = inspect(&f, p).directory("confirmation_sheet");
    assert_eq!(confirmation["default_id"], "confirmation_cancel");
    assert!(confirmation["informative_text"]
        .as_str()
        .unwrap()
        .contains("mark it read across devices on personal"));
    assert_eq!(f.frames_for(p, "clear_activity_history").count(), 0);
    control(&f, p, "confirmation_cancel");
    assert!(inspect(&f, p).directory("confirmation_sheet").is_null());
    assert_eq!(f.frames_for(p, "clear_activity_history").count(), 0);
    message_command(&f, p, "personal:personal:sig_unread", "Remove…");
    let mut replacement = activity[0].clone();
    replacement["listener_id"] = json!("replacement");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":[replacement],"activity_filter":"me","activity_snapshot":"3:fixture"}),
    );
    control(&f, p, "confirmation_accept");
    assert_eq!(
        inspect(&f, p).directory("directory_warning_label")["text"],
        "The message changed. Review it and try again."
    );
    assert_eq!(f.frames_for(p, "clear_activity_history").count(), 0);
    message_command(&f, p, "personal:personal:sig_unread", "Remove…");
    control(&f, p, "confirmation_accept");
    wait(|| {
        f.frames(p).iter().any(|v| {
            v["op"] == "clear_activity_history"
                && v["hub"] == "personal"
                && v["signal_id"] == "personal:sig_unread"
                && v["activity_snapshot"] == "3:fixture"
        })
    });
    let deletions = f.frames_for(p, "clear_activity_history").count();
    let reply = s.directory("reader_reply:personal:personal:sig_unread");
    let copy = s.directory("reader_copy:personal:personal:sig_unread");
    assert!(reply["background"].is_array() && reply["background"] != copy["background"]);
    assert!(reply["x"].as_f64().unwrap() < copy["x"].as_f64().unwrap());
    f.send(p, json!({"op":"test_focus_field","id":"directory_search"}));
    f.send(p, json!({"op":"test_directory_key","key":"delete"}));
    inspect(&f, p);
    assert_eq!(
        f.frames_for(p, "clear_activity_history").count(),
        deletions,
        "Delete must keep normal text editing semantics"
    );
    control(&f, p, "act_filter:all");
    let short_row = "activity_row:personal:personal:sig_unread";
    let long_row = "activity_row:personal:personal:sig_read";
    let long_message = "act_msg:personal:personal:sig_read";
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":activity,"activity_filter":"all","activity_snapshot":"2:fixture"}),
    );
    let before = inspect(&f, p);
    assert_eq!(before.directory(short_row)["selected"], true);
    assert_eq!(before.directory(long_row)["selected"], false);
    assert_eq!(before.directory(long_row)["row_height"], 52);
    assert_eq!(before.directory(long_message)["maximum_lines"], 1);
    f.send(p, json!({"op":"test_directory_key","key":"down"}));
    let s = inspect(&f, p);
    assert_eq!(s["directory_selected_id"], "personal:sig_read");
    assert_eq!(s.directory(short_row)["selected"], false);
    assert_eq!(s.directory(long_row)["selected"], true);
    assert_eq!(
        s.directory(long_row)["row_height"],
        before.directory(long_row)["row_height"]
    );
    assert_eq!(s.directory(long_message)["maximum_lines"], 1);
    assert_eq!(s.directory(long_message)["text"], "First line");
    for (style, raw_style) in [("overlay", 1), ("legacy", 0)] {
        f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
        let tiled = inspect(&f, p);
        let scroll = tiled.directory("directory_scroll");
        assert_eq!(scroll["scroller_style"], raw_style);
        let preview = tiled.directory(long_message);
        assert_eq!(
            preview["width"].as_f64().unwrap(),
            scroll["content_width"].as_f64().unwrap() - 64.0
        );
        assert_eq!(tiled.directory(long_row)["row_height"], 52);
        assert_eq!(preview["maximum_lines"], 1);
        assert_eq!(preview["tooltip"], activity[1]["message"]);
        assert_eq!(
            tiled.directory("act_unread:personal:personal:sig_read")["hidden"],
            true
        );
    }
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":activity,"activity_filter":"all","activity_snapshot":"2:fixture"}),
    );
    control(&f, p, "reader_copy:personal:personal:sig_read");
    let full = inspect(&f, p);
    assert_eq!(full["clipboard"], activity[1]["message"]);
    assert_eq!(full.directory(long_message)["maximum_lines"], 1);
    if let Some(dir) = std::env::var_os("CITO_TEST_SNAPSHOT_DIR") {
        for appearance in ["light", "dark"] {
            let path = std::path::Path::new(&dir).join(format!("activity-reader-{appearance}.png"));
            capture_png(&f, p, "directory", &path, Some(appearance), None);
        }
    }
    // Updating the state listeners must not change Activity selection.
    frame["listeners"] = json!([]);
    send_ui_fixture(&f, p, frame);
    let seeded = inspect(&f, p);
    assert_eq!(seeded["directory_selected_id"], "personal:sig_read");
    assert_eq!(seeded.directory(long_row)["selected"], true);

    let mut inserted = activity.clone();
    let mut newer = activity[0].clone();
    newer["signal_id"] = json!("newer");
    inserted.as_array_mut().unwrap().insert(0, newer);
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[peer("one")],"activity":inserted,"activity_filter":"all","activity_snapshot":"3:fixture"}),
    );
    let refreshed = inspect(&f, p);
    assert_eq!(refreshed["directory_selected_id"], "personal:sig_read");
    assert_eq!(refreshed["directory_selected_index"], 2);
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[peer("one")],"activity":activity,"activity_filter":"all","activity_snapshot":"3:fixture"}),
    );
    assert_eq!(inspect(&f, p)["directory_selected_index"], 1);
    f.send(p, json!({"op":"test_focus_field","id":"directory_table"}));
    f.send(p, json!({"op":"test_key_event","surface":"directory","character":"\u{7f}","key_code":51,"repeat":true}));
    inspect(&f, p);
    assert_eq!(f.frames_for(p, "clear_activity_history").count(), deletions);
    f.send(
        p,
        json!({"op":"test_key_event","surface":"directory","character":"\u{7f}","key_code":51}),
    );
    wait(|| {
        f.frames(p).iter().any(|v| {
            v["op"] == "clear_activity_history"
                && v["hub"] == "personal"
                && v["signal_id"] == "personal:sig_read"
        })
    });
    let agent_reader = inspect(&f, p);
    assert!(agent_reader
        .directory("reader_reply:personal:personal:sig_read")
        .is_null());
    assert_message_actions(&agent_reader, "personal:personal:sig_read", false);
    control(&f, p, "reader_reply:personal:personal:sig_read");
    f.send(p, json!({"op":"test_directory_key","key":"return"}));
    assert_eq!(inspect(&f, p)["composer_open"], false);
    f.send(p, json!({"op":"test_directory_key","key":"up"}));
    let collapsed = inspect(&f, p);
    assert_eq!(collapsed["directory_selected_id"], "personal:sig_unread");
    assert_eq!(collapsed.directory(short_row)["selected"], true);
    assert_eq!(collapsed.directory(long_row)["selected"], false);
    assert_eq!(collapsed.directory(long_row)["row_height"], 52);
    assert_eq!(collapsed.directory(long_row)["height"], 52);
    assert_eq!(collapsed.directory(long_message)["maximum_lines"], 1);
    control(&f, p, "act_filter:unread");
    let pending = inspect(&f, p);
    assert!(!pending.directory(long_row).is_null());
    assert_eq!(pending.directory("activity_list_actions")["enabled"], false);
    for title in ["Mark All Read", "Clear History"] {
        list_command(&f, p, title);
    }
    assert_eq!(f.frames_for(p, "ack_signals").count(), 0);
    assert!(inspect(&f, p).directory("confirmation_accept").is_null());
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[peer("one")],"activity":[activity[0]],"activity_filter":"unread","activity_snapshot":"3:fixture","activity_total":1,"activity_unread_count":1,"activity_bulk":{"version":1,"mark_read_snapshot":"unread-read-fence","clear_history_snapshot":"unread-clear-fence"}}),
    );
    let unread = inspect(&f, p);
    assert!(unread.directory(long_row).is_null());
    assert_eq!(unread.directory("activity_list_actions")["enabled"], true);
    control(&f, p, "reader_reply:personal:personal:sig_unread");
    let s = inspect(&f, p);
    assert_eq!(s["composer_target"], "personal:one");
    assert_eq!(s["composer_reply_signal_id"], "personal:sig_unread");
    assert_eq!(
        s.directory("directory_shortcuts")["text"],
        "↵ Send    ⎋ Cancel Reply"
    );
    f.send(p, json!({"op":"test_composer_input","value":"Approved"}));
    control(&f, p, "composer_send");
    wait(|| {
        f.frames(p).iter().any(|v| {
            v["op"] == "send_signal"
                && v["in_reply_to"] == "personal:personal:sig_unread"
                && v["message"] == "Approved"
        })
    });
    let send = latest(&f, p, "send_signal");
    f.send(p, json!({"op":"composer_result","ok":true,"request_id":send["request_id"],"hub":"personal","signal_id":"personal:reply"}));
    let queries = f.frames_for(p, "query_directory").count();
    list_command(&f, p, "Mark All Read");
    control(&f, p, "confirmation_accept");
    let pending = inspect(&f, p);
    assert_eq!(pending["unread_count"], 1);
    assert_eq!(
        pending.directory("directory_summary")["text"],
        "1 message · 1 unread"
    );
    assert_eq!(f.frames_for(p, "query_directory").count(), queries);
    let mark = latest(&f, p, "mark_activity_read");
    assert_eq!(mark["activity_snapshot"], "unread-read-fence");
    f.send(p, json!({"op":"state","ok":true,"committed":true,"source_op":"mark_activity_read","request_id":mark["request_id"]}));
    wait(|| f.frames_for(p, "query_directory").count() > queries);
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":[],"activity_filter":"unread","activity_total":0,"activity_unread_count":0,"unread_count":0}),
    );
    let confirmed = inspect(&f, p);
    assert_eq!(confirmed["unread_count"], 0);
    assert_eq!(
        confirmed.directory("directory_summary")["text"],
        "0 messages · 0 unread"
    );
    assert!(confirmed.directory(short_row).is_null());
    control(&f, p, "act_filter:all");
    for (reason, label) in [
        ("stale_generation", "App reloaded"),
        ("driver_unavailable", "App unavailable"),
        ("session_switched", "Conversation changed"),
        ("unlistened", "Listening paused"),
        ("unlistened_before_dispatch", "Listening paused"),
        ("fenced_before_dispatch", "Connection changed"),
        ("sender_ack_timeout", "Awaiting acknowledgment"),
        ("card_oversize", "Message too large"),
        ("authority_mismatch", "Sender authority changed"),
        ("future_reason", "Delivery delayed"),
    ] {
        let mut item = activity[0].clone();
        item["held_reason"] = json!(reason);
        send_fixture(
            &f,
            p,
            json!({"op":"directory","peers":[],"activity":[item],"activity_filter":"all"}),
        );
        let snapshot = inspect(&f, p);
        let reader = snapshot.directory("message_reader");
        assert_eq!(reader["tooltip"], format!("Held: {label}"));
        assert_eq!(reader["hidden"], false);
    }
    let many: Vec<_> = (0..10)
        .map(|i| {
            let mut item = activity[0].clone();
            item["signal_id"] = json!(format!("row-{i}"));
            item
        })
        .collect();
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":many,"activity_filter":"all"}),
    );
    for _ in 0..9 {
        f.send(p, json!({"op":"test_directory_key","key":"down"}));
    }
    assert_eq!(inspect(&f, p)["directory_selection_visible"], true);
    control(&f, p, "reader_reply:personal:row-9");
    let reply = inspect(&f, p);
    assert_eq!(reply["composer_open"], true);
    assert_eq!(reply["directory_selected_id"], "row-9");
    assert_eq!(reply["directory_selection_visible"], true);
}
#[test]
fn r1_passive_refresh_preserves_viewports_errors_and_pending_composer() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    frame["listeners"] = json!((0..12)
        .map(|i| {
            let mut row = listener();
            row["listener_id"] = json!(format!("row-{i}"));
            row["public_id"] = row["listener_id"].clone();
            row["scoped_id"] = json!(format!("personal:row-{i}"));
            row["session_id"] = row["listener_id"].clone();
            row["display_address"] = json!(format!("alice/fixture#{i:04x}"));
            row
        })
        .collect::<Vec<_>>());
    frame["remote_fleet_fixture"] = json!((0..12)
        .map(|i| {
            let mut row = peer(&format!("remote-{i}"));
            row["is_self_principal"] = json!(true);
            row
        })
        .collect::<Vec<_>>());
    frame["available"] = json!((0..6).map(|i|json!({"harness":"fixture","session_id":format!("candidate-{i}"),"title":"Review","cwd":"/tmp","endpoint_pid":4242})).collect::<Vec<_>>());
    send_ui_fixture(&f, p, frame.clone());
    control(&f, p, "toggle_available");
    let available = inspect(&f, p).menu("available_scroll");
    assert_eq!(available["scroll_required"], true, "{available}");
    // The available document starts with a 28pt group header. Scroll into its first candidate.
    let scrolls = [("active_scroll", 35), ("available_scroll", 48)];
    for (id, offset) in scrolls {
        f.send(p, json!({"op":"test_scroll","id":id,"offset":offset}));
    }
    let scrolled = inspect(&f, p);
    for (id, offset) in scrolls {
        assert_eq!(scrolled.menu(id)["content_y"], offset, "{id}");
    }
    frame["unread_count"] = json!(1);
    send_ui_fixture(&f, p, frame.clone());
    let refreshed = inspect(&f, p);
    for (id, offset) in scrolls {
        assert_eq!(
            refreshed.menu(id)["content_y"],
            offset,
            "{id} must survive a rebuild"
        );
    }
    let session_delta = refreshed.menu("session:personal:row-0")["height"]
        .as_f64()
        .unwrap();
    let mut local_inserted = frame["listeners"][0].clone();
    local_inserted["scoped_id"] = json!("personal:inserted");
    local_inserted["public_id"] = json!("inserted");
    local_inserted["session_id"] = json!("inserted");
    local_inserted["listener_id"] = json!("before-local");
    local_inserted["mru_rank"] = json!(1);
    frame["listeners"]
        .as_array_mut()
        .unwrap()
        .insert(0, local_inserted);
    send_ui_fixture(&f, p, frame.clone());
    assert_eq!(
        inspect(&f, p).menu("active_scroll")["content_y"]
            .as_f64()
            .unwrap(),
        35.0 + session_delta,
        "active_scroll preserves its viewed local row after insertion"
    );
    frame["listeners"].as_array_mut().unwrap().remove(0);
    send_ui_fixture(&f, p, frame.clone());
    assert_eq!(inspect(&f, p).menu("active_scroll")["content_y"], 35);

    let remote_y = refreshed.menu("session:remote:personal:remote-2")["y"]
        .as_f64()
        .unwrap();
    f.send(
        p,
        json!({"op":"test_scroll","id":"active_scroll","offset":remote_y}),
    );
    assert_eq!(
        inspect(&f, p).menu("active_scroll")["content_y"]
            .as_f64()
            .unwrap(),
        remote_y
    );
    let mut remote_inserted = frame["remote_fleet_fixture"][0].clone();
    remote_inserted["scoped_id"] = json!("personal:remote-inserted");
    remote_inserted["public_id"] = json!("remote-inserted");
    remote_inserted["session_id"] = json!("remote-inserted");
    remote_inserted["listener_id"] = json!("before-remote");
    remote_inserted["mru_rank"] = json!(1);
    frame["remote_fleet_fixture"]
        .as_array_mut()
        .unwrap()
        .insert(0, remote_inserted);
    send_ui_fixture(&f, p, frame.clone());
    assert_eq!(
        inspect(&f, p).menu("active_scroll")["content_y"]
            .as_f64()
            .unwrap(),
        remote_y + session_delta,
        "active_scroll preserves its viewed remote row after insertion"
    );
    frame["remote_fleet_fixture"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    send_ui_fixture(&f, p, frame.clone());
    assert_eq!(
        inspect(&f, p).menu("active_scroll")["content_y"]
            .as_f64()
            .unwrap(),
        remote_y
    );
    // A second expanded harness shares the same viewport and does not move the anchor.
    let mut expanded = frame.clone();
    for i in 0..2 {
        expanded["available"].as_array_mut().unwrap().push(json!({"harness":"second","session_id":format!("other-{i}"),"title":"Review","cwd":"/tmp","endpoint_pid":4242}));
    }
    send_ui_fixture(&f, p, expanded);
    let snapshot = inspect(&f, p);
    let available_scroll = snapshot.menu("available_scroll");
    assert_eq!(available_scroll["height"], 200);
    assert_eq!(available_scroll["content_y"], 48);
    let available_rows = nodes(&available_scroll["children"]);
    for id in [
        "toggle_group:fixture",
        "candidate:fixture:candidate-0",
        "toggle_group:second",
        "candidate:second:other-0",
    ] {
        assert!(available_rows.iter().any(|node| node["id"] == id), "{id}");
    }
    assert_eq!(
        nodes(&snapshot["items"])
            .iter()
            .filter(|node| node["id"]
                .as_str()
                .is_some_and(|id| id.starts_with("available_scroll")))
            .count(),
        1
    );
    control(&f, p, "toggle_group:second");
    let grouped = inspect(&f, p);
    assert!(grouped.menu("candidate:second:other-0").is_null());
    assert_eq!(grouped.menu("available_scroll")["content_y"], 48);
    control(&f, p, "toggle_available");
    assert!(inspect(&f, p).menu("available_scroll").is_null());
    control(&f, p, "toggle_available");
    let reopened = inspect(&f, p);
    assert_eq!(reopened.menu("available_scroll")["content_y"], 48);
    assert_eq!(
        reopened.menu("toggle_group:second")["symbol"],
        "chevron.right"
    );
    let mut inserted = frame["available"][0].clone();
    inserted["session_id"] = json!("inserted");
    frame["available"]
        .as_array_mut()
        .unwrap()
        .insert(0, inserted);
    send_ui_fixture(&f, p, frame.clone());
    assert_eq!(
        inspect(&f, p).menu("available_scroll")["content_y"],
        92,
        "Keep candidate-0 at the same screen position after an insertion"
    );
    frame["available"][0]["needs_reload"] = json!(true);
    send_ui_fixture(&f, p, frame.clone());
    assert_eq!(
        inspect(&f, p).menu("available_scroll")["content_y"],
        120,
        "Keep the anchor after a row above it grows"
    );
    frame["available"].as_array_mut().unwrap().remove(0);
    send_ui_fixture(&f, p, frame.clone());
    assert_eq!(inspect(&f, p).menu("available_scroll")["content_y"], 48);
    control(&f, p, "open_directory");
    send_ui_fixture(
        &f,
        p,
        json!({"op":"error","source_op":"listen_session","error":"BRIDGE_UNAVAILABLE: Retry listening"}),
    );
    f.send(p, json!({"op":"test_directory_query","query":""}));
    f.send(p, json!({"op":"test_menu_open"}));
    assert!(!inspect(&f, p).menu("menu_error_row").is_null());
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[peer("one")],"warnings":["work: Hub temporarily unavailable"]}),
    );
    let warned = inspect(&f, p);
    assert_eq!(warned.directory("directory_warning_label")["hidden"], false);
    assert!(warned.directory("directory_warning_label")["tooltip"]
        .as_str()
        .unwrap()
        .contains("work"));
    assert_eq!(warned.directory("directory_scroll")["height"], 270);
    send_ui_fixture(
        &f,
        p,
        json!({"op":"error","source_op":"query_directory","error":"CONNECTION_FAILED: Remote Hub unavailable (os error 61)"}),
    );
    let failed = inspect(&f, p);
    assert!(failed.directory("directory_warning_label")["text"]
        .as_str()
        .unwrap()
        .starts_with("Cannot refresh"));
    assert!(
        !failed.directory("dir_peer:personal:one").is_null(),
        "A failed query must preserve usable rows"
    );
    assert!(!failed.menu("menu_error_row").is_null());
    let retry = failed.directory("directory_query_retry");
    assert_eq!(retry["accessibility_label"], "Retry search");
    assert_eq!(retry["hidden"], false);
    let previous = latest(&f, p, "query_directory");
    f.send(
        p,
        json!({"op":"test_control","id":"directory_query_retry","pointer":true}),
    );
    inspect(&f, p);
    let retried = latest(&f, p, "query_directory");
    assert_ne!(retried["request_id"], previous["request_id"]);
    for key in ["query", "scope", "harness"] {
        assert_eq!(retried[key], previous[key], "Retry changed {key}");
    }
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[peer("one")],"warnings":[]}),
    );
    assert_eq!(
        inspect(&f, p).directory("directory_warning_label")["hidden"],
        true
    );
    control(&f, p, "open_settings");
    f.send(
        p,
        json!({"op":"error","source_op":"hub_action","error":"Hub temporarily unavailable"}),
    );
    f.send(p, json!({"op":"test_directory_query","query":""}));
    f.send(p, json!({"op":"test_menu_open"}));
    assert!(!inspect(&f, p).settings("settings_error_banner").is_null());
    control(&f, p, "dismiss_settings_error");
    assert!(inspect(&f, p).settings("settings_error_banner").is_null());
    control(&f, p, "close_settings");
    let peers = (0..12)
        .map(|i| peer(&format!("view-{i}")))
        .collect::<Vec<_>>();
    send_fixture(&f, p, json!({"op":"directory","peers":peers}));
    f.send(
        p,
        json!({"op":"test_scroll","id":"directory_scroll","offset":120}),
    );
    let mut more = peers.clone();
    more.insert(0, peer("inserted"));
    send_fixture(&f, p, json!({"op":"directory","peers":more}));
    assert_eq!(
        inspect(&f, p).directory("directory_scroll")["content_y"],
        172,
        "Directory insertion preserves the viewed peer"
    );
    send_fixture(&f, p, json!({"op":"directory","peers":peers}));
    assert_eq!(
        inspect(&f, p).directory("directory_scroll")["content_y"],
        120
    );
    send_fixture(&f, p, json!({"op":"directory","peers":[peer("one")]}));
    frame["activity_filter"] = json!("me");
    frame["activity_snapshot"] = json!("12:fixture");
    frame["activity"]=json!((0..12).map(|i|json!({"hub":"personal","signal_id":format!("sig-{i}"),"listener_id":"me","from_user":"bob","from_host_name":"laptop","from_title":"Review","from_scoped_id":"personal:one","target_harness":"human","target_title":"Me","target_scoped_id":"personal:me","message":"Review ready","created_at":"2030-01-01T00:00:00Z","unread":true,"for_me":true,"can_reply":true})).collect::<Vec<_>>());
    send_ui_fixture(&f, p, frame.clone());
    control(&f, p, "open_activity");
    let project_activity = |rows: &Value| {
        send_fixture(
            &f,
            p,
            json!({"op":"directory","peers":[],"activity":rows,"activity_filter":"me","activity_snapshot":"12:fixture"}),
        )
    };
    project_activity(&frame["activity"]);
    f.send(
        p,
        json!({"op":"test_scroll","id":"directory_scroll","offset":120}),
    );
    assert_eq!(
        inspect(&f, p).directory("directory_scroll")["content_y"],
        120
    );
    frame["activity"][11]["message"] = json!("New details");
    project_activity(&frame["activity"]);
    let refreshed = inspect(&f, p);
    assert_eq!(refreshed["directory_selected_id"], "sig-0");
    assert_eq!(
        refreshed.directory("directory_scroll")["content_y"],
        120,
        "Passive refresh must not reveal an unchanged selection"
    );
    let mut inserted = frame["activity"][0].clone();
    inserted["signal_id"] = json!("inserted");
    frame["activity"]
        .as_array_mut()
        .unwrap()
        .insert(0, inserted);
    project_activity(&frame["activity"]);
    assert_eq!(
        inspect(&f, p).directory("directory_scroll")["content_y"],
        120 + 52,
        "Insertion above the viewport preserves the viewed Activity row"
    );
    frame["activity"].as_array_mut().unwrap().remove(0);
    project_activity(&frame["activity"]);
    assert_eq!(
        inspect(&f, p).directory("directory_scroll")["content_y"],
        120,
        "Removing the inserted row restores the same anchor"
    );
    control(&f, p, "reader_reply:personal:sig-0");
    assert_eq!(
        inspect(&f, p).directory("directory_scroll")["content_y"],
        0,
        "Opening the composer must reveal the selected row"
    );
    f.send(
        p,
        json!({"op":"test_composer_input","value":"Review reply"}),
    );
    control(&f, p, "composer_send");
    f.send(p, json!({"op":"test_composer_input","value":""}));
    control(&f, p, "composer_cancel");
    control(&f, p, "reader_reply:personal:sig-0");
    assert!(
        nodes(&inspect(&f, p)["directory_items"])
            .iter()
            .any(|n| n["text"] == "Sending…"),
        "Reopening must retain pending-send status"
    );
    control(&f, p, "open_settings");
    let request = || {
        message_command(&f, p, "personal:sig-0", "Remove…");
        control(&f, p, "confirmation_accept");
        inspect(&f, p);
        f.frames_for(p, "clear_activity_history")
            .next_back()
            .unwrap()["request_id"]
            .clone()
    };
    let stale = request();
    let current = request();
    assert_ne!(stale, current);
    let warning = || inspect(&f, p).directory("directory_warning_label");
    f.send(p, json!({"op":"error","source_op":"clear_activity_history","request_id":stale,"error":"Superseded"}));
    assert_eq!(warning()["hidden"], true);
    send_ui_fixture(
        &f,
        p,
        json!({"op":"state","ok":false,"source_op":"clear_activity_history","request_id":current,"error":"Current failure"}),
    );
    assert_eq!(warning()["tooltip"], "Current failure");
    f.send(p, json!({"op":"directory","ok":true,"committed":true,"source_op":"clear_activity_history","request_id":current,"warning":"Stale completion"}));
    assert_eq!(warning()["tooltip"], "Current failure");
    let retry = request();
    f.send(p, json!({"op":"directory","ok":true,"committed":true,"source_op":"clear_activity_history","request_id":retry,"warning":"History cleared. Refresh will retry."}));
    assert_eq!(warning()["tooltip"], "History cleared. Refresh will retry.");
}

#[test]
fn directory_recovery_and_peer_actions_follow_the_selected_hub_and_peer_authority() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    send_ui_fixture(&f, p, frame.clone());
    control(&f, p, "open_directory");
    let mut own = peer("own");
    own["is_self_principal"] = json!(true);
    let mut own_human = peer("own-human");
    own_human["harness"] = json!("human");
    own_human["display_address"] = json!("@bob");
    own_human["is_self_principal"] = json!(true);
    let mut partial = json!({"op":"directory","peers":[own, own_human],"warnings":["work: Check Hub access."],
        "warning_kinds":{"work":"unavailable"}});
    send_fixture(&f, p, partial.clone());
    let all = inspect(&f, p);
    let tooltip = all.directory("dir_title:personal:own")["tooltip"].clone();
    assert!(tooltip.as_str().unwrap().contains("acme/service"));
    assert!(tooltip.as_str().unwrap().contains("main"));
    let agent_msg = all.directory("msg_dir:personal:own");
    assert_eq!(agent_msg["hidden"], false);
    assert_eq!(agent_msg["enabled"], true);
    f.send(p, json!({"op":"test_directory_key","key":"shift-return"}));
    let opened = inspect(&f, p);
    assert_eq!(opened["composer_open"], true);
    assert_eq!(opened["composer_target"], "personal:own");
    control(&f, p, "composer_cancel");

    f.send(p, json!({"op":"test_directory_key","key":"down"}));
    let human_snap = inspect(&f, p);
    assert_eq!(human_snap["directory_selected_id"], "personal:own-human");
    let human_msg = human_snap.directory("msg_dir:personal:own-human");
    assert!(human_msg.is_null() || human_msg["hidden"] == true);
    f.send(p, json!({"op":"test_directory_key","key":"shift-return"}));
    assert_eq!(inspect(&f, p)["composer_open"], false);
    assert_eq!(all.directory("directory_warning_label")["hidden"], false);
    assert_eq!(
        all.directory("directory_warning_label")["text"],
        "Some Hubs are unavailable. Results may be incomplete."
    );

    // The Directory reply can arrive before a Hub's connected snapshot catches up.
    for (kind, expected) in [
        (
            Some("auth_required"),
            "Some Hubs require authentication. Results may be incomplete.",
        ),
        (
            None,
            "Some Hubs could not be searched. Results may be incomplete.",
        ),
    ] {
        if let Some(kind) = kind {
            partial["warning_kinds"]["work"] = json!(kind);
        } else {
            partial.as_object_mut().unwrap().remove("warning_kinds");
        }
        send_fixture(&f, p, partial.clone());
        let partial = inspect(&f, p);
        assert_eq!(
            partial.directory("directory_warning_label")["text"],
            expected
        );
        assert!(partial.directory("dir_title:personal:own").is_object());
    }

    let query = latest(&f, p, "open_directory");
    f.send(p, json!({"op":"error","source_op":"open_directory","request_id":query["request_id"],"error":"Hub unavailable"}));
    assert_eq!(
        inspect(&f, p).directory("directory_query_retry")["hidden"],
        false
    );
    control(&f, p, "dir_mode:activity");
    let activity = inspect(&f, p);
    assert_eq!(
        activity.directory("directory_warning_label")["hidden"],
        true
    );
    assert_eq!(activity.directory("directory_query_retry")["hidden"], true);

    control(&f, p, "dir_mode:directory");
    frame["hubs"][1]["status"] = json!("auth_required");
    frame["hubs"][1]["auth_mode"] = json!("oidc");
    frame["hubs"][1]["can_login"] = json!(true);
    let mut mixed = frame.clone();
    mixed["hubs"][0]["status"] = json!("disconnected");
    send_ui_fixture(&f, p, mixed);
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"warnings":["work: Sign-in required", "personal: Hub unavailable."]}),
    );
    assert_eq!(
        inspect(&f, p).directory("directory_warning_label")["text"],
        "Some Hubs are unavailable or require authentication. Results may be incomplete."
    );
    f.send(
        p,
        json!({"op":"test_pick","id":"directory_hub_picker","choice":"work"}),
    );
    let submit = |action: &str| {
        control(&f, p, "dir_empty_sign_in");
        let view = inspect(&f, p);
        let pending = view.directory("dir_empty_sign_in");
        assert_eq!(pending["text"], "Signing In…");
        assert_eq!(pending["enabled"], false);
        assert_eq!(pending["width"], 188);
        assert_eq!(view.directory("directory_warning_label")["hidden"], true);
        let login = latest(&f, p, "hub_action");
        assert_eq!(login["hub"], "work");
        assert_eq!(login["action"], action);
        login
    };
    for (reason, title, action) in [
        ("oidc_sign_in", "Sign In…", "login"),
        ("oidc_role_denied", "Switch Account", "switch_account"),
    ] {
        frame["hubs"][1]["capabilities"] = json!({"auth_reason":reason});
        send_ui_fixture(&f, p, frame.clone());
        let request = submit(action);
        let failure = if action == "login" {
            settlement::rejected_hub_action(&f, &request)
        } else {
            json!({"op":"settings","ok":false,"source_op":"hub_action","request_id":request["request_id"],"error":"The account request did not finish."})
        };
        let error = failure["error"].as_str().unwrap().to_owned();
        // Editing the search is not a new visit for a Hub action.
        f.send(p, json!({"op":"test_directory_query","query":action}));
        f.send(p, failure);
        let failed = inspect(&f, p);
        let retry = failed.directory("dir_empty_sign_in");
        assert_eq!(retry["text"], title);
        assert_eq!(retry["enabled"], true);
        assert_eq!(retry["width"], 188);
        assert_eq!(failed.directory("directory_warning_label")["text"], error);
        assert_eq!(failed.directory("directory_warning_label")["hidden"], false);
        assert_eq!(
            nodes(&failed["directory_items"])
                .iter()
                .filter(|n| n["text"] == error)
                .count(),
            1
        );
        assert_eq!(failed["settings_open"], false);
        assert!(failed.menu("menu_error_row").is_null());
        let request = submit(action);
        f.send(p, json!({"op":"state","source_op":"hub_action","request_id":request["request_id"],"ok":true,"committed":true}));
        let settled = inspect(&f, p);
        assert_eq!(settled.directory("dir_empty_sign_in")["enabled"], true);
        assert_eq!(settled.directory("directory_warning_label")["hidden"], true);

        for (leave, field, away, back) in [
            (
                json!({"op":"test_control","id":"dir_mode:activity"}),
                "directory_mode",
                json!("activity"),
                json!({"op":"test_control","id":"dir_mode:directory"}),
            ),
            (
                json!({"op":"test_pick","id":"directory_hub_picker","choice":"personal"}),
                "directory_hub",
                json!("personal"),
                json!({"op":"test_pick","id":"directory_hub_picker","choice":"work"}),
            ),
            (
                json!({"op":"test_directory_key","key":"command-w"}),
                "directory_open",
                json!(false),
                json!({"op":"test_open_panel","surface":"directory","mode":"directory"}),
            ),
        ] {
            let request = submit(action);
            f.send(p, leave);
            assert_eq!(inspect(&f, p)[field], away);
            f.send(p, back);
            let returned = inspect(&f, p);
            assert_eq!(returned["directory_open"], true);
            assert_eq!(returned["directory_mode"], "directory");
            assert_eq!(returned["directory_hub"], "work");
            assert_eq!(returned.directory("dir_empty_sign_in")["enabled"], false);
            assert_eq!(returned["pending_controls"], json!([request["request_id"]]));
            f.send(p, json!({"op":"error","source_op":"hub_action","request_id":request["request_id"],"error":"Previous Directory visit."}));
            let settled = inspect(&f, p);
            assert_eq!(settled["pending_controls"], json!([]));
            // Recovery for the current visit must be projected, not repaired by inspection.
            send_fixture(&f, p, json!({"op":"directory","hub":"work","peers":[]}));
            let settled = inspect(&f, p);
            let button = settled.directory("dir_empty_sign_in");
            assert_eq!(button["enabled"], true, "{reason} / {field}: {button}");
            assert_eq!(button["text"], title);
            assert_eq!(button["width"], 188);
            assert_eq!(settled.directory("directory_warning_label")["hidden"], true);
        }
    }
    for change in [
        json!({"op":"test_control","id":"dir_mode:activity"}),
        json!({"op":"test_pick","id":"directory_hub_picker","choice":"personal"}),
    ] {
        let request = submit("switch_account");
        f.send(p, change);
        f.send(p, json!({"op":"error","source_op":"hub_action","request_id":request["request_id"],"error":"Previous Directory scope."}));
        assert_eq!(
            inspect(&f, p).directory("directory_warning_label")["hidden"],
            true
        );
        control(&f, p, "dir_mode:directory");
        f.send(
            p,
            json!({"op":"test_pick","id":"directory_hub_picker","choice":"work"}),
        );
    }
    frame["hubs"][1]["status"] = json!("disconnected");
    send_ui_fixture(&f, p, frame);
    let offline = inspect(&f, p);
    assert_eq!(
        offline.directory("dir_empty_hub_settings")["text"],
        "Hub Settings…"
    );
    assert!(offline.directory("dir_empty_sign_in").is_null());

    let mut cfg = settings();
    cfg["hubs"][1]["status"] = json!("auth_required");
    cfg["hubs"][1]["capabilities"] = json!({"auth_reason":"anonymous_rejected"});
    let mut denied = state_with_settings(cfg);
    denied["hubs"][1] = denied["settings"]["hubs"][1].clone();
    send_ui_fixture(&f, p, denied);
    let rejected = inspect(&f, p);
    assert_eq!(
        rejected.directory("dir_empty_hub_settings")["text"],
        "Edit Hub…"
    );
    assert!(
        nodes(&rejected.directory("directory_empty_state")["children"])
            .iter()
            .any(|n| n["text"] == "Authentication required")
    );
    control(&f, p, "dir_empty_hub_settings");
    let edit = inspect(&f, p);
    assert_eq!(edit["directory_open"], false);
    assert_eq!(edit["settings_tab"], "hubs");
    assert_eq!(edit["field_editors"][0]["id"], "settings_hub_url");
}

#[test]
fn unicode_query_bytes_are_preserved_and_stale_receipts_are_rejected_in_both_modes() {
    let host = Fixture::new(json!({}));
    let (_, port) = host.hub();
    let f = Fixture::new(
        json!({"hubs":{"local":{"url":"local://"},"work":{"url":format!("http://127.0.0.1:{port}"),"authMode":"none"}}}),
    );
    let forms = ["café", "cafe\u{301}", "İ", "I\u{307}"];
    for (i, form) in forms.iter().enumerate() {
        register_search_peer(
            port,
            &format!("{i:016x}"),
            &format!("Result {form}"),
            "",
            "",
        );
    }
    let caller = f.provider("delivered_unconfirmed");
    f.recording_daemon();
    f.tool(
        "cito_listen",
        json!({"hub":"local","title":"Search","about":"Search"}),
        caller.clone(),
    );
    for form in forms {
        f.tool(
            "cito_send",
            json!({"to":"local:@self","message":format!("Result {form}")}),
            caller.clone(),
        );
    }
    wait(|| f.rows("SELECT signal_id FROM local_signals").len() >= forms.len());
    let ui = start(&f);
    f.send(ui, f.snapshot());
    for mode in ["directory", "activity"] {
        f.send(ui, json!({"op":"test_open_panel","mode":mode}));
        f.send(ui, f.action_ok(latest(&f, ui, "open_directory")));
        let mut previous_query = None;
        for index in [0, 1, 0, 2, 3, 2] {
            let form = forms[index];
            let count = f.frames_for(ui, "query_directory").count();
            f.send(ui, json!({"op":"test_directory_query","query":form}));
            let request = latest(&f, ui, "query_directory");
            assert_eq!(f.frames_for(ui, "query_directory").count(), count + 1);
            assert_eq!(request["query"], form);
            if let Some(previous) = previous_query {
                let mut stale_request = request.clone();
                // Keep the current request ID to discriminate the byte guard
                // from the ordinary rejection of out-of-order request IDs.
                stale_request["query"] = json!(previous);
                f.send(ui, f.action_ok(stale_request));
                let unsettled = inspect(&f, ui);
                assert_eq!(unsettled["directory_query"], form);
                assert_eq!(
                    unsettled.directory(if mode == "activity" {
                        "message_reader"
                    } else {
                        "directory_scroll"
                    })["hidden"],
                    mode == "activity"
                );
                assert!(!unsettled.directory("directory_shortcuts")["text"]
                    .as_str()
                    .unwrap()
                    .contains('↵'));
            }
            let page = f.action_ok(request);
            let found = if mode == "activity" {
                &page["activity"]
            } else {
                &page["peers"]
            };
            let matches = found.as_array().unwrap().len();
            assert_eq!(
                matches,
                if index < 2 { 1 } else { 2 },
                "{mode} {form}: {found}"
            );
            if index < 2 {
                assert_eq!(
                    found[0][if mode == "activity" {
                        "message"
                    } else {
                        "title"
                    }],
                    format!("Result {form}")
                );
            }
            f.send(ui, page);
            let settled = inspect(&f, ui);
            if mode == "activity" {
                assert_eq!(settled.directory("message_reader")["hidden"], false);
                assert!(settled.directory("reader_text")["text"]
                    .as_str()
                    .unwrap()
                    .contains(if index < 2 { form } else { "Result" }));
            } else {
                assert_eq!(settled["directory_matched_count"], matches);
                assert!(settled.directory("directory_shortcuts")["text"]
                    .as_str()
                    .unwrap()
                    .contains('↵'));
            }
            previous_query = Some(form);
        }
    }
}

#[test]
fn in_flight_directory_query_keeps_daemon_rows_until_correlated_reply() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    control(&f, p, "open_directory");
    let mut mine = peer("mine");
    mine["is_self_principal"] = json!(true);
    let mut other_app = peer("other-app");
    other_app["is_self_principal"] = json!(true);
    other_app["harness"] = json!("custom");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[peer("other-owner"), mine, other_app],"matched_count":7,"online_count":7}),
    );
    let initial = inspect(&f, p);
    assert_eq!(initial["directory_matched_count"], 7);
    let previous = latest(&f, p, "open_directory");
    control(&f, p, "dir_scope:mine");
    pick(&f, p, "directory_type_picker", "dir_harness:fixture");
    f.send(p, json!({"op":"test_directory_query","query":"missing"}));
    f.send(p, json!({"op":"directory","request_id":previous["request_id"],"query":"","scope":"all","harness":"all","peers":[],"matched_count":0,"online_count":7}));
    let searching = inspect(&f, p);
    assert_eq!(searching["directory_matched_count"], 7);
    assert_eq!(searching["directory_selected_id"], "personal:other-owner");
    assert!(!searching
        .directory("dir_peer:personal:other-owner")
        .is_null());
    assert!(searching.directory("directory_reset_filters").is_null());
    let mut result = peer("canonical");
    result["is_self_principal"] = json!(true);
    // The server can match fields omitted from the cached projection.
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[result],"matched_count":3,"online_count":7}),
    );
    let replied = inspect(&f, p);
    assert_eq!(replied["directory_matched_count"], 3);
    assert_eq!(replied["directory_selected_id"], "personal:canonical");
}

#[test]
fn directory_facets_distinguish_display_names_containing_separators() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    let mut first = frame["harnesses"][0].clone();
    first["display_name"] = json!("First|other:Second");
    frame["harnesses"] = json!([first]);
    send_ui_fixture(&f, p, frame.clone());
    control(&f, p, "open_directory");
    assert_eq!(
        inspect(&f, p)
            .directory("directory_type_picker")
            .option("dir_harness:fixture")["title"],
        "First|other:Second"
    );
    first["display_name"] = json!("First");
    let mut other = first.clone();
    other["id"] = json!("other");
    other["display_name"] = json!("Second");
    frame["harnesses"] = json!([first, other]);
    send_ui_fixture(&f, p, frame);
    let two = inspect(&f, p);
    assert_eq!(
        two.directory("directory_type_picker")
            .option("dir_harness:fixture")["title"],
        "First"
    );
    assert_eq!(
        two.directory("directory_type_picker")
            .option("dir_harness:other")["title"],
        "Second"
    );
}

#[test]
fn directory_stock_facets_fit_and_people_requests_human_rows() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    frame["harnesses"] = stock_directory_harnesses();
    send_ui_fixture(&f, p, frame.clone());
    control(&f, p, "open_directory");
    let initial = inspect(&f, p);
    let track = initial.directory("directory_type_picker");
    assert_eq!(track["kind"], "popup");
    assert_eq!(track.option("dir_harness:all")["title"], "All Types");
    assert_eq!(track.option("dir_harness:human")["title"], "People");
    for app in frame["harnesses"].as_array().unwrap() {
        let id = format!("dir_harness:{}", app["id"].as_str().unwrap());
        assert_eq!(track.option(&id)["title"], app["display_name"]);
    }
    let hub = initial.directory("directory_hub_picker");
    assert_eq!(hub["text"], "All Hubs");
    assert!(
        track["x"].as_f64().unwrap() + track["width"].as_f64().unwrap()
            < hub["x"].as_f64().unwrap()
    );
    pick(&f, p, "directory_type_picker", "dir_harness:human");
    assert_eq!(
        inspect(&f, p).directory("directory_type_picker")["selected_id"],
        "dir_harness:human"
    );
    assert_eq!(
        f.frames_for(p, "query_directory").next_back().unwrap()["harness"],
        "human"
    );
    let mut person = peer("person");
    person["harness"] = json!("human");
    person["display_address"] = json!("@bob");
    person["availability"] = json!("DISCONNECTED_RETAINED");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[person],"matched_count":2,"online_count":0}),
    );
    let result = inspect(&f, p);
    assert!(result.directory("dir_peer:personal:person").is_object());
    assert_eq!(
        result.directory("directory_summary")["text"],
        "1 shown · 2 matched · 0 online"
    );
}

#[test]
fn directory_copies_projected_all_hubs_address_without_expanding_row_title() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    control(&f, p, "open_directory");
    let mut row = peer("same-peer");
    let display = row["display_address"].as_str().unwrap().to_owned();
    let qualified = format!("personal:{display}");
    row["copy_address"] = json!(qualified);
    send_fixture(&f, p, json!({"op":"directory","peers":[row.clone()]}));
    assert!(display.contains('#'));
    let id = "copy_dir:personal:same-peer";
    let check_copy = |address: &str| {
        let check_resting = || {
            let copy = inspect(&f, p).directory(id);
            assert_eq!(copy["accessibility_label"], "Copy address");
            assert_eq!(copy["text"], address);
            assert_eq!(copy["tooltip"], address);
        };
        check_resting();
        f.send(p, json!({"op":"test_directory_key","key":"return"}));
        let copied = inspect(&f, p);
        assert_eq!(copied["directory_open"], true);
        assert_eq!(copied["clipboard"], address);
        assert_eq!(copied.directory(id)["text"], "✓ Copied");
        assert_eq!(copied.directory(id)["accessibility_label"], "✓ Copied");
        f.send(p, json!({"op":"test_expire_copy_feedback","id":id}));
        check_resting();
    };
    check_copy(&qualified);

    // Changing Hub scope must not carry over feedback for the qualified route.
    control(&f, p, id);
    f.send(
        p,
        json!({"op":"test_pick","id":"directory_hub_picker","choice":"personal"}),
    );
    inspect(&f, p);
    row.as_object_mut().unwrap().remove("copy_address");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","hub":"personal","peers":[row]}),
    );
    check_copy(&display);
}

#[test]
fn directory_type_picker_retains_long_titles_at_minimum_width() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    let title = "Application for ".to_owned() + &"design and development ".repeat(12);
    frame["harnesses"][0]["display_name"] = json!(title);
    send_ui_fixture(&f, p, frame);
    f.send(
        p,
        json!({"op":"test_open_panel","surface":"directory","width":490}),
    );
    let picker = inspect(&f, p).directory("directory_type_picker");
    assert_eq!(picker.option("dir_harness:fixture")["title"], title);
    pick(&f, p, "directory_type_picker", "dir_harness:fixture");
    assert_eq!(
        inspect(&f, p).directory("directory_type_picker")["selected_id"],
        "dir_harness:fixture"
    );
}

#[test]
fn menu_navigation_revalidates_the_destination_during_a_deferred_refresh() {
    for id in ["message:remote:personal:review", "menu_human_channels"] {
        for replaced in [false, true] {
            let (f, ui) = ui_fixture();
            let mut frame = state();
            let mut remote = peer("review");
            remote["is_self_principal"] = json!(true);
            frame["remote_fleet_fixture"] = json!([remote]);
            send_ui_fixture(&f, ui, frame.clone());
            f.send(ui, json!({"op":"test_menu_open"}));
            f.send(ui, json!({"op":"test_hover","id":id,"hovered":true}));
            let before = inspect_mounted(&f, ui).menu(id);
            assert_eq!(before["hovered"], true);
            frame["hubs"][1]["status"] = json!("disconnected");
            if replaced {
                if id == "menu_human_channels" {
                    frame["hubs"][0]["authority_epoch"] = json!(2);
                } else {
                    frame["remote_fleet_fixture"][0]["can_message"] = json!(false);
                }
            }
            send_ui_fixture(&f, ui, frame);
            assert_eq!(
                inspect_mounted(&f, ui).menu(id)["instance"],
                before["instance"]
            );
            control(&f, ui, id);
            let after = inspect(&f, ui);
            assert_eq!(after["popover_shown"], replaced);
            if id == "menu_human_channels" {
                assert_eq!(
                    f.frames_for(ui, "open_settings").count(),
                    usize::from(!replaced)
                );
                if !replaced {
                    assert_eq!(latest(&f, ui, "open_settings")["hub"], "personal");
                }
            } else {
                assert_eq!(after["composer_open"], !replaced);
                if !replaced {
                    assert_eq!(after["composer_target"], remote["scoped_id"]);
                }
            }
        }
    }
}

#[test]
fn inbox_channel_navigation_preserves_byte_distinct_edits_across_receipts() {
    use super::{settings_channels::channel_menu, settlement::input};
    let (f, ui) = ui_fixture();
    let mut cfg = settings();
    cfg["channels"][0]["configured"] = json!(true);
    cfg["channels"][0]["status"] = json!("ready");
    send_ui_fixture(&f, ui, state_with_settings(cfg));
    control(&f, ui, "menu_human_channels");
    let (sent, edited) = ("café", "cafe\u{301}");
    let secret = "channel_field:channel:secret";
    control(&f, ui, "edit_hub_service:channel");
    input(&f, ui, secret, sent);
    control(&f, ui, "save_hub_service:channel");
    assert_eq!(latest(&f, ui, "save_hub_service")["values"]["secret"], sent);
    input(&f, ui, secret, edited);
    confirm_channel_action(&f, ui, "save_hub_service");
    control(&f, ui, "save_hub_service:channel");
    assert_eq!(
        latest(&f, ui, "save_hub_service")["values"]["secret"],
        edited
    );
    confirm_channel_action(&f, ui, "save_hub_service");

    let account = "channel_field:channel:account";
    control(&f, ui, "edit_user_channel:channel");
    input(&f, ui, account, sent);
    channel_menu(&f, ui, "more_channel:channel", "Unpair");
    control(&f, ui, "confirmation_accept");
    input(&f, ui, account, edited);
    confirm_channel_action(&f, ui, "channel_unpair");
    assert_eq!(inspect(&f, ui).settings(account)["text"], edited);
    control(&f, ui, "save_channel:channel");
    assert_eq!(latest(&f, ui, "channel_save")["values"]["account"], edited);
}

#[test]
fn reopened_composer_does_not_recover_a_timed_out_draft_with_identical_text() {
    let (f, ui) = super::settlement::ui_with_short_receipt_timeout();
    let mut live = state();
    live["composer_reconcile_only"] = json!(true);
    live["hubs"][0]["authority_epoch"] = json!(1);
    live["hubs"][0]["principal_id"] = json!("alice-id");
    send_ui_fixture(&f, ui, live);
    control(&f, ui, "open_directory");
    send_fixture(&f, ui, json!({"op":"directory","peers":[peer("one")]}));
    let edit = |text: &str| f.send(ui, json!({"op":"test_composer_input","value":text}));
    control(&f, ui, "msg_dir:personal:one");
    edit("Identical draft");
    control(&f, ui, "composer_send");
    let first = latest(&f, ui, "send_signal");
    wait(|| inspect(&f, ui).directory("composer_send")["text"] == "Check Send Status");
    edit("Another payload");
    edit("Identical draft");
    assert_eq!(
        inspect(&f, ui).directory("composer_send")["text"],
        "Check Send Status"
    );
    edit("");
    control(&f, ui, "composer_cancel");
    control(&f, ui, "msg_dir:personal:one");
    edit("Identical draft");
    control(&f, ui, "composer_send");
    let second = latest(&f, ui, "send_signal");
    assert_ne!(first["idempotency_key"], second["idempotency_key"]);
    assert!(second.get("reconcile_only").is_none());
    f.send(
        ui,
        json!({"op":"composer_result","ok":true,"committed":true,"hub":"personal",
        "signal_id":"personal:first","request_id":first["request_id"]}),
    );
    let pending = inspect(&f, ui);
    assert_eq!(pending.directory("composer_send")["text"], "Sending…");
    assert_eq!(
        pending.directory("composer_input")["text"],
        second["message"]
    );
    assert_eq!(
        render_state(&f, ui)["composer_reference"]["signal_id"],
        "personal:first"
    );
    f.send(
        ui,
        json!({"op":"composer_result","ok":true,"request_id":second["request_id"]}),
    );
    assert_eq!(inspect(&f, ui)["composer_open"], false);
}

#[test]
fn appkit_directory_keyboard_navigation_shortcuts_and_preserved_peers() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    control(&f, p, "open_directory");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[peer("one"),peer("two")],"matched_count":2,"online_count":5,"unread_count":0,"activity":[]}),
    );
    let s = inspect(&f, p);
    assert_eq!(s["directory_open"], true);
    assert_eq!(s["directory_selected_id"], "personal:one");
    assert_eq!(s.directory("dir_scope:mine")["border_width"], 0);
    assert!(s.directory("dir_meta:personal:one")["tooltip"]
        .as_str()
        .unwrap()
        .starts_with("@bob · "));
    assert_eq!(s.directory("dir_scope:all")["border_width"], 0);
    assert_eq!(s.directory("directory_panel")["width"], 736);
    assert_eq!(
        s.directory("directory_mode_track")["selected_id"],
        "dir_mode:directory"
    );
    assert_eq!(
        s.directory("directory_scope_track")["selected_id"],
        "dir_scope:all"
    );
    assert_eq!(s.directory("directory_type_picker")["kind"], "popup");
    for membership in ["listeners", "hubs"] {
        let queries = f.frames_for(p, "query_directory").count();
        let mut changed = state();
        if membership == "listeners" {
            changed["listeners"] = json!([]);
            changed["directory_revision"] = json!({"order":["personal","work"],"by_hub":{"personal":"stopped","work":"stable"}});
        } else {
            changed["hubs"][0]["enabled"] = json!(false);
            changed["directory_revision"] = json!({"order":["work"],"by_hub":{"work":"stable"}});
        }
        send_ui_fixture(&f, p, changed);
        inspect(&f, p);
        assert_eq!(
            f.frames_for(p, "query_directory").count(),
            queries + 1,
            "{membership}"
        );
        send_fixture(
            &f,
            p,
            json!({"op":"directory","peers":[peer("one"),peer("two")],"matched_count":2,"online_count":5}),
        );
        send_ui_fixture(&f, p, state());
        inspect(&f, p);
    }
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[peer("one"),peer("two")],"matched_count":2,"online_count":5}),
    );
    f.send(p, json!({"op":"test_directory_key","key":"down"}));
    assert_eq!(inspect(&f, p)["directory_selected_id"], "personal:two");
    f.send(p, json!({"op":"test_directory_key","key":"return"}));
    assert_eq!(inspect(&f, p)["clipboard"], peer("two")["display_address"]);
    control(&f, p, "copy_dir:personal:two");
    assert_eq!(inspect(&f, p)["clipboard"], peer("two")["display_address"]);
    f.send(p, json!({"op":"test_directory_key","key":"up"}));
    assert_eq!(inspect(&f, p)["directory_selected_id"], "personal:one");
    control(&f, p, "msg_dir:personal:one");
    let before = f.frames(p).len();
    for oversized in ["x".repeat(65_537), "e\u{301}".repeat(32_769)] {
        f.send(p, json!({"op":"test_composer_input","value":oversized}));
        control(&f, p, "composer_send");
        let s = inspect(&f, p);
        assert_eq!(s.directory("composer_input")["text"], oversized);
        assert_eq!(
            s.directory("composer_error")["text"],
            "Message exceeds maximum length"
        );
        assert_eq!(
            f.frames(p).len(),
            before,
            "Oversized input must not be emitted"
        );
    }
    // Word breaks keep native text layout bounded while testing 65,536 Unicode scalars.
    let maximum = "😀 ".repeat(32_767) + "😀x";
    f.send(p, json!({"op":"test_composer_input","value":maximum}));
    control(&f, p, "composer_send");
    inspect(&f, p);
    let submitted = f.frames(p)[before..]
        .iter()
        .find(|v| v["op"] == "send_signal")
        .unwrap()
        .clone();
    assert_eq!(
        submitted["message"], maximum,
        "Local rejection must not leave the composer pending"
    );
    assert!(serde_json::to_vec(&submitted).unwrap().len() <= 1_048_576);
    f.send(
        p,
        json!({"op":"composer_result","ok":true,"request_id":submitted["request_id"]}),
    );
    assert_eq!(inspect(&f, p)["composer_open"], false);
    control(&f, p, "msg_dir:personal:one");
    f.send(
        p,
        json!({"op":"test_composer_input","value":"Draft preserved"}),
    );
    control(&f, p, "composer_send");
    wait(|| {
        f.frames(p)
            .iter()
            .any(|v| v["op"] == "send_signal" && v["message"] == "Draft preserved")
    });
    f.send(
        p,
        json!({"op":"error","source_op":"hub_action","error":"OIDC cancelled"}),
    );
    let s = inspect(&f, p);
    assert_eq!(s["composer_open"], true);
    assert_eq!(s.directory("composer_send")["text"], "Sending…");
    control(&f, p, "composer_send");
    inspect(&f, p);
    assert_eq!(
        f.frames(p)
            .iter()
            .filter(|v| v["op"] == "send_signal" && v["message"] == "Draft preserved")
            .count(),
        1,
        "Unrelated errors must not permit a duplicate send"
    );
    let submitted = f.frames_for(p, "send_signal").next_back().unwrap();
    f.send(
        p,
        json!({"op":"composer_result","ok":true,"request_id":submitted["request_id"]}),
    );
    let s = inspect(&f, p);
    assert_eq!(s["composer_open"], false);
    assert_eq!(s.directory("composer_input")["text"], "");
    control(&f, p, "msg_dir:personal:one");
    f.send(
        p,
        json!({"op":"test_composer_input","value":"Draft preserved"}),
    );
    control(&f, p, "composer_send");
    inspect(&f, p);
    assert_eq!(
        f.frames(p)
            .iter()
            .filter(|v| v["op"] == "send_signal" && v["message"] == "Draft preserved")
            .count(),
        2,
        "The composer result must settle the send and allow a new one"
    );
    let failed = f.frames_for(p, "send_signal").next_back().unwrap();
    assert!(!failed["request_id"].as_str().unwrap().is_empty());
    f.send(
        p,
        json!({"op":"composer_result","ok":false,"committed":false,"outcome_unknown":false,"error":"Hub unavailable. Retry.","request_id":failed["request_id"]}),
    );
    let s = inspect(&f, p);
    assert_eq!(s["composer_open"], true);
    assert_eq!(s.directory("composer_input")["text"], "Draft preserved");
    assert_eq!(
        s.directory("composer_error")["text"],
        "Hub unavailable. Retry."
    );
    // A's trailing generic error can arrive after B has already been submitted.
    control(&f, p, "composer_send");
    let retry = latest(&f, p, "send_signal");
    assert_ne!(retry["request_id"], failed["request_id"]);
    f.send(p, json!({"op":"error","source_op":"send_signal","request_id":failed["request_id"],"error":"Late send error"}));
    f.send(p, json!({"op":"composer_result","ok":false,"request_id":failed["request_id"],"error":"Late result"}));
    for frame in [
        json!({"op":"composer_result","ok":true}),
        json!({"op":"composer_result","ok":false,"error":"Untagged result"}),
        json!({"op":"error","error":"Message is too large to send"}),
        json!({"op":"error","source_op":"send_signal","error":"Untagged send error"}),
    ] {
        send_ui_fixture(&f, p, frame);
    }
    let s = inspect(&f, p);
    assert_eq!(s["composer_open"], true);
    assert_eq!(s.directory("composer_send")["text"], "Sending…");
    control(&f, p, "composer_send");
    inspect(&f, p);
    assert_eq!(
        f.frames(p)
            .iter()
            .filter(|v| v["op"] == "send_signal" && v["message"] == "Draft preserved")
            .count(),
        3,
        "A's late error must not permit a duplicate of B"
    );
    f.send(
        p,
        json!({"op":"composer_result","ok":true,"request_id":retry["request_id"]}),
    );
    assert_eq!(inspect(&f, p)["composer_open"], false);
    control(&f, p, "msg_dir:personal:one");
    f.send(p, json!({"op":"test_composer_input","value":"Next draft"}));
    f.send(p, json!({"op":"error","source_op":"send_signal","request_id":retry["request_id"],"error":"Already settled"}));
    let s = inspect(&f, p);
    assert_eq!(s.directory("composer_input")["text"], "Next draft");
    assert_eq!(s.directory("composer_error")["text"], "");
    f.send(p, json!({"op":"test_composer_input","value":""}));
    control(&f, p, "composer_cancel");
    assert_eq!(
        inspect(&f, p).directory("directory_shortcuts")["text"],
        "↵ Copy   ⇧↵ Message   ⎋ Close"
    );
    control(&f, p, "dir_mode:activity");
    let activity: Vec<_> = ["reply_a", "reply_b"]
        .into_iter()
        .map(|id| {
            json!({"hub":"personal","signal_id":format!("personal:{id}"),
                "listener_id":"c_human","from_user":"bob","from_host_name":"laptop",
                "from_harness":"fixture","from_title":"Schema work","from_scoped_id":"personal:one",
                "target_harness":"human","target_title":"Me","target_scoped_id":"personal:me",
                "message":"Approve?","created_at":"2030-01-01T00:00:00Z","unread":true,"for_me":true,"can_reply":true})
        })
        .collect();
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity_hub":"","activity_filter":"me","activity":activity,"unread_count":2}),
    );
    control(&f, p, "reader_reply:personal:personal:reply_a");
    f.send(
        p,
        json!({"op":"test_composer_input","value":"Same reply text"}),
    );
    control(&f, p, "composer_send");
    inspect(&f, p);
    let replies: Vec<_> = f
        .frames(p)
        .into_iter()
        .filter(|v| v["op"] == "send_signal" && v["message"] == "Same reply text")
        .collect();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["to"], "personal:one");
    assert_eq!(replies[0]["hub"], "personal");
    assert_eq!(replies[0]["in_reply_to"], "personal:personal:reply_a");
    control(&f, p, "activity_row:personal:personal:reply_b");
    control(&f, p, "reader_reply:personal:personal:reply_b");
    let blocked = inspect(&f, p);
    assert_eq!(blocked["composer_reply_signal_id"], "personal:reply_a");
    assert_eq!(
        blocked.directory("composer_input")["text"],
        "Same reply text"
    );
    assert_eq!(
        blocked.directory("composer_error")["text"],
        "Send or press Esc to discard your current draft first."
    );
    f.send(p, json!({"op":"test_composer_input","value":""}));
    control(&f, p, "composer_cancel");
    control(&f, p, "reader_reply:personal:personal:reply_b");
    f.send(
        p,
        json!({"op":"test_composer_input","value":"Same reply text"}),
    );
    assert_eq!(
        inspect(&f, p)["composer_reply_signal_id"],
        "personal:reply_b"
    );
    f.send(
        p,
        json!({"op":"composer_result","ok":true,"error":null,"warning":"Message sent. Activity could not refresh.","request_id":replies[0]["request_id"]}),
    );
    let s = inspect(&f, p);
    assert_eq!(s["composer_open"], true);
    assert_eq!(s["composer_target"], "personal:one");
    assert_eq!(s["composer_reply_signal_id"], "personal:reply_b");
    assert_eq!(s.directory("composer_input")["text"], "Same reply text");
    assert_eq!(s.directory("composer_send")["text"], "Send ⏎");
    let warning = s.directory("directory_warning_label");
    assert_eq!(warning["hidden"], false);
    assert_eq!(
        warning["tooltip"],
        "Message sent. Activity could not refresh."
    );
    control(&f, p, "composer_send");
    inspect(&f, p);
    let replies: Vec<_> = f
        .frames(p)
        .into_iter()
        .filter(|v| v["op"] == "send_signal" && v["message"] == "Same reply text")
        .collect();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[1]["to"], "personal:one");
    assert_eq!(replies[1]["hub"], "personal");
    assert_eq!(replies[1]["in_reply_to"], "personal:personal:reply_b");
    // Closing an empty editor cannot cancel the frozen submitted attempt.
    f.send(p, json!({"op":"test_composer_input","value":""}));
    control(&f, p, "composer_cancel");
    control(&f, p, "dir_mode:directory");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[peer("one"),peer("two")]}),
    );
    control(&f, p, "msg_dir:personal:one");
    f.send(
        p,
        json!({"op":"test_composer_input","value":"Same reply text"}),
    );
    control(&f, p, "composer_send");
    inspect(&f, p);
    assert_eq!(
        f.frames(p)
            .iter()
            .filter(|v| v["op"] == "send_signal" && v["message"] == "Same reply text")
            .count(),
        2,
        "Cancel must not allow a second send before the first result"
    );
    f.send(
        p,
        json!({"op":"composer_result","ok":true,"request_id":replies[1]["request_id"]}),
    );
    let s = inspect(&f, p);
    assert_eq!(s["composer_open"], true);
    assert_eq!(s["composer_reply_signal_id"], "");
    assert_eq!(s.directory("composer_input")["text"], "Same reply text");
    control(&f, p, "composer_send");
    inspect(&f, p);
    let replies: Vec<_> = f
        .frames(p)
        .into_iter()
        .filter(|v| v["op"] == "send_signal" && v["message"] == "Same reply text")
        .collect();
    assert_eq!(replies.len(), 3);
    assert!(replies[2]["in_reply_to"].is_null());
    f.send(
        p,
        json!({"op":"composer_result","ok":true,"request_id":replies[2]["request_id"]}),
    );
    assert_eq!(inspect(&f, p)["composer_open"], false);

    // Recreating the same visible draft gives it a different send identity.
    let submit_again = || {
        control(&f, p, "msg_dir:personal:one");
        f.send(
            p,
            json!({"op":"test_composer_input","value":"Identical draft"}),
        );
        control(&f, p, "composer_send");
        inspect(&f, p);
        f.frames_for(p, "send_signal").next_back().unwrap()
    };
    let prior = submit_again();
    f.send(p, json!({"op":"test_composer_input","value":""}));
    control(&f, p, "composer_cancel");
    control(&f, p, "msg_dir:personal:one");
    f.send(
        p,
        json!({"op":"test_composer_input","value":"Identical draft"}),
    );
    f.send(
        p,
        json!({"op":"composer_result","ok":true,"request_id":prior["request_id"]}),
    );
    let reopened = inspect(&f, p);
    assert_eq!(reopened["composer_open"], true);
    assert_eq!(
        reopened.directory("composer_input")["text"],
        prior["message"]
    );
    control(&f, p, "composer_send");
    inspect(&f, p);
    let current = f.frames_for(p, "send_signal").next_back().unwrap();
    assert_eq!(current["to"], prior["to"]);
    assert_eq!(current["message"], prior["message"]);
    assert_ne!(current["idempotency_key"], prior["idempotency_key"]);
    f.send(
        p,
        json!({"op":"composer_result","ok":true,"request_id":current["request_id"]}),
    );
    assert_eq!(inspect(&f, p)["composer_open"], false);

    send_ui_fixture(&f, p, state());
    assert!(!inspect(&f, p).directory("msg_dir:personal:one").is_null());
    f.send(p, json!({"op":"test_directory_key","key":"escape"}));
    assert_eq!(inspect(&f, p)["directory_open"], false);
}
#[test]
fn composer_settles_empty_errors_and_surfaces_late_failures_after_close() {
    let (f, p) = ui_fixture();
    let mut initial = state();
    initial["composer_reconcile_only"] = json!(true);
    initial["hubs"][0]["authority_epoch"] = json!(1);
    initial["hubs"][0]["principal_id"] = json!("alice-id");
    send_ui_fixture(&f, p, initial);
    control(&f, p, "open_directory");
    send_fixture(&f, p, json!({"op":"directory","peers":[peer("one")]}));
    let submit = |draft: &str| {
        control(&f, p, "msg_dir:personal:one");
        f.send(p, json!({"op":"test_composer_input","value":draft}));
        control(&f, p, "composer_send");
        let submitted = inspect(&f, p);
        assert_eq!(submitted.directory("composer_send")["text"], "Sending…");
        f.frames(p)
            .into_iter()
            .find(|v| v["op"] == "send_signal" && v["message"] == draft)
            .unwrap()["request_id"]
            .clone()
    };
    let empty_error = submit("First draft");
    f.send(
        p,
        json!({"op":"error","source_op":"send_signal","error":"","request_id":empty_error}),
    );
    let settled = inspect(&f, p);
    assert_eq!(settled.directory("composer_send")["enabled"], true);
    assert_eq!(settled.directory("composer_input")["text"], "First draft");
    assert_eq!(settled.directory("directory_warning_label")["hidden"], true);

    for (draft, mut receipt) in [
        (
            "Second draft",
            json!({"op":"composer_result","ok":false,"error":"The Hub cannot deliver this message."}),
        ),
        (
            "Third draft",
            json!({"op":"error","source_op":"send_signal","error":"The connection closed during send."}),
        ),
    ] {
        receipt["request_id"] = submit(draft);
        f.send(p, json!({"op":"test_composer_input","value":""}));
        control(&f, p, "composer_cancel");
        let message = receipt["error"].clone();
        send_ui_fixture(&f, p, receipt);
        let closed = inspect(&f, p);
        assert_eq!(closed["composer_open"], false);
        let warning = closed.directory("directory_warning_label");
        assert_eq!(warning["hidden"], false);
        assert_eq!(warning["tooltip"], message);
    }
    let success = submit("Fourth draft");
    f.send(p, json!({"op":"test_composer_input","value":""}));
    control(&f, p, "composer_cancel");
    f.send(
        p,
        json!({"op":"composer_result","ok":true,"error":null,"warning":"","request_id":success}),
    );
    let final_state = inspect(&f, p);
    assert_eq!(
        final_state.directory("directory_warning_label")["tooltip"],
        "The connection closed during send."
    );

    let mut frame = state();
    frame["hubs"][0]["url"] = json!("https://work.example.com");
    frame["hubs"][0]["principal_id"] = json!("alice-id");
    send_ui_fixture(&f, p, frame.clone());
    send_fixture(&f, p, json!({"op":"directory","peers":[peer("one")]}));
    let request = submit("Keep this draft");
    frame["hubs"][0]["status"] = json!("auth_required");
    send_ui_fixture(&f, p, frame.clone());
    f.send(
        p,
        json!({"op":"composer_result","ok":true,"request_id":request}),
    );
    assert_eq!(
        inspect(&f, p)["composer_open"],
        false,
        "Legacy acceptance also settles while offline"
    );
    frame["hubs"][0]["status"] = json!("connected");
    send_ui_fixture(&f, p, frame.clone());
    send_fixture(&f, p, json!({"op":"directory","peers":[peer("one")]}));
    // An explicit new draft, unlike the accepted one, remains editable after reconnect.
    control(&f, p, "msg_dir:personal:one");
    f.send(
        p,
        json!({"op":"test_composer_input","value":"Keep this draft"}),
    );
    frame["hubs"][0]["status"] = json!("auth_required");
    send_ui_fixture(&f, p, frame.clone());
    let signed_out = inspect(&f, p);
    assert_eq!(
        signed_out.directory("composer_input")["text"],
        "Keep this draft"
    );
    assert_eq!(signed_out.directory("composer_send")["enabled"], false);
    assert!(signed_out.directory("composer_error")["text"]
        .as_str()
        .unwrap()
        .contains("Restore access"));
    frame["hubs"][0]["status"] = json!("connected");
    send_ui_fixture(&f, p, frame.clone());
    let reconnected = inspect(&f, p);
    assert_eq!(
        reconnected.directory("composer_input")["text"],
        "Keep this draft"
    );
    assert_eq!(reconnected.directory("composer_send")["enabled"], true);
    assert_eq!(reconnected.directory("composer_error")["hidden"], true);
    for (url, principal) in [
        ("https://work.example.com", "bob-id"),
        ("https://other.example.com", "alice-id"),
    ] {
        frame["hubs"][0]["url"] = json!(url);
        frame["hubs"][0]["principal_id"] = json!(principal);
        send_ui_fixture(&f, p, frame.clone());
        let switched = inspect(&f, p);
        assert_eq!(
            switched.directory("composer_input")["text"],
            "Keep this draft"
        );
        assert_eq!(switched.directory("composer_send")["enabled"], false);
        assert!(switched.directory("composer_error")["text"]
            .as_str()
            .unwrap()
            .contains("account changed"));
    }
    frame["hubs"][0]["url"] = json!("https://work.example.com");
    send_ui_fixture(&f, p, frame);
    // Returning to matching metadata must not reauthorize a draft after a switch.
    let fenced = inspect(&f, p);
    assert_eq!(
        fenced.directory("composer_input")["text"],
        "Keep this draft"
    );
    assert_eq!(fenced.directory("composer_input")["hidden"], true);
    assert_eq!(fenced.directory("composer_send")["enabled"], false);
    assert!(fenced.directory("composer_error")["text"]
        .as_str()
        .unwrap()
        .contains("account changed"));
}

#[test]
fn v29_full_message_copy_is_correlated_and_never_copies_a_preview() {
    let f = Fixture::new(json!({}));
    let meta = f.provider("delivered_unconfirmed");
    let mut l = RelayLoop::new(&f);
    l.until(|s| s.menu("header").is_object());
    let listening = f.tool("cito_listen", json!({"about":"Copy fixture"}), meta.clone());
    assert_eq!(listening["ok"], true, "{listening}");
    let disclosure = |s: &Value| {
        nodes(&s["items"]).into_iter().find_map(|n| {
            n["id"]
                .as_str()
                .filter(|id| id.starts_with("more:"))
                .map(str::to_owned)
        })
    };
    let mounted = l.until(|s| disclosure(s).is_some());
    let overflow = mounted.menu(&disclosure(&mounted).unwrap());
    assert_eq!(overflow.option("copy")["enabled"], true);
    let message = "**`Release`**\n\n".to_owned() + &"😀 ".repeat(32_760) + ".";
    let sent = f.tool("cito_send", json!({"to":"@self","message":message}), meta);
    assert_eq!(sent["ok"], true, "{sent}");
    wait(|| !f.rows("SELECT signal_id FROM local_signals").is_empty());
    l.control("open_activity");
    // Drive each real action separately so the eager body receipt cannot
    // settle ahead of the independent pre-settlement copy being tested.
    let ui = l.ui;
    let project = |op| f.send(ui, f.action_ok(latest(&f, ui, op)));
    project("open_directory");
    let s = inspect(&f, l.ui);
    let control_id = nodes(&s["directory_items"])
        .into_iter()
        .find_map(|n| {
            n["id"]
                .as_str()
                .filter(|id| id.starts_with("reader_copy:"))
                .map(str::to_owned)
        })
        .unwrap();
    let identity = control_id.strip_prefix("reader_copy:").unwrap();
    let resting = s.directory(&control_id);
    assert_eq!(resting["text"], "Copy");
    let geometry = |snapshot: &Value| {
        [
            control_id.clone(),
            format!("act_title:{identity}"),
            format!("act_msg:{identity}"),
        ]
        .map(|id| {
            let node = snapshot.directory(&id);
            assert!(node.is_object(), "Missing {id}");
            ["x", "y", "width", "height"].map(|key| node[key].clone())
        })
    };
    let resting_geometry = geometry(&s);
    let begin_copy = || {
        let before = f.frames_for(ui, "copy_activity_message").count();
        control(&f, ui, &control_id);
        inspect(&f, ui);
        assert_eq!(
            f.frames_for(ui, "copy_activity_message").count(),
            before + 1
        );
        latest(&f, ui, "copy_activity_message")
    };
    let copy_receipt = |request: Value| {
        f.action_ok(request.clone());
        let receipt = || {
            ui_frames(&f).into_iter().find(|frame| {
                frame["op"] == "activity_message" && frame["request_id"] == request["request_id"]
            })
        };
        wait(|| receipt().is_some());
        let frame = receipt().unwrap();
        assert_eq!(
            frame,
            json!({"op":"activity_message","request_id":request["request_id"],"message":message.trim()})
        );
        frame
    };
    f.send(l.ui, json!({"op":"test_clipboard","text":"old clipboard"}));
    let first = begin_copy();
    assert_eq!(inspect(&f, l.ui)["clipboard"], "old clipboard");
    f.send(l.ui, copy_receipt(first));
    let copied = inspect(&f, l.ui);
    assert_eq!(copied["clipboard"], message.trim());
    let feedback = copied.directory(&control_id);
    assert_eq!(feedback["text"], "✓ Copied");
    assert_eq!(
        geometry(&copied),
        resting_geometry,
        "Copy feedback does not move the reader action or the list"
    );
    f.send(l.ui, copy_receipt(begin_copy()));
    f.send(
        l.ui,
        json!({"op":"test_expire_copy_feedback","id":control_id}),
    );
    let restored = inspect(&f, l.ui);
    let button = restored.directory(&control_id);
    assert_eq!(button["text"], "Copy");
    assert_eq!(button["accessibility_label"], "Copy message");
    assert_eq!(geometry(&restored), resting_geometry);
    let in_flight = copy_receipt(begin_copy());
    let address = nodes(&restored["items"])
        .into_iter()
        .find(|n| n["id"].as_str().is_some_and(|id| id.starts_with("more:")))
        .unwrap();
    let copy = address.option("copy");
    let expected = copy["tooltip"].clone();
    assert_eq!(copy["title"], "Copy Address");
    assert!(expected.is_string());
    pick(&f, l.ui, address["id"].as_str().unwrap(), "copy");
    f.send(l.ui, in_flight);
    assert_eq!(
        inspect(&f, l.ui)["clipboard"],
        expected,
        "A newer clipboard action supersedes an in-flight copy receipt"
    );
    assert_eq!(inspect(&f, l.ui)["composer_open"], false);
    let in_flight = copy_receipt(begin_copy());
    l.control("dir_mode:directory");
    f.send(l.ui, in_flight);
    let switched = inspect(&f, l.ui);
    assert_eq!(
        switched["clipboard"], expected,
        "Leaving Activity cancels an in-flight clipboard write"
    );
    let addresses = |s: &Value| {
        nodes(&s["directory_items"])
            .into_iter()
            .filter(|n| {
                n["id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("copy_dir:"))
            })
            .collect::<Vec<_>>()
    };
    project("query_directory");
    let directory = inspect(&f, l.ui);
    let addresses = addresses(&directory);
    assert!(!addresses.is_empty());
    assert!(
        addresses.iter().all(|n| n["text"] != "✓ Copied"),
        "An Activity completion must not decorate reused Directory cells"
    );
    pick(&f, l.ui, address["id"].as_str().unwrap(), "copy");
    l.control("dir_mode:activity");
    project("query_directory");
    for invalid_receipt in [false, true] {
        let request = begin_copy();
        let delayed = copy_receipt(request.clone());
        send_ui_fixture(
            &f,
            l.ui,
            if invalid_receipt {
                json!({"op":"activity_message","request_id":request["request_id"],"error":"COPY_FAILED: Message unavailable"})
            } else {
                json!({"op":"error","source_op":"copy_activity_message","request_id":request["request_id"],"error":"COPY_FAILED: Message unavailable"})
            },
        );
        let failed = inspect(&f, l.ui);
        assert_eq!(failed["clipboard"], expected);
        let status = failed.directory("directory_summary");
        assert!(status["text"].as_str().unwrap().contains("unread"));
        assert_eq!(status["tooltip"], "");
        assert!(failed.directory("reader_text")["text"]
            .as_str()
            .unwrap()
            .contains("Message unavailable"));
        assert_eq!(failed.directory("directory_warning_label")["hidden"], true);
        assert_eq!(status["hidden"], false);
        f.send(l.ui, delayed);
        assert_eq!(inspect(&f, l.ui)["clipboard"], expected);
        let query = f
            .frames(l.ui)
            .into_iter()
            .rev()
            .find(|action| action["op"] == "query_directory" || action["op"] == "open_directory")
            .unwrap();
        f.send(l.ui,json!({"op":"directory","request_id":query["request_id"],"query":query["query"],"scope":query["scope"],"harness":query["harness"],"peers":[],"warnings":[]}));
        let reader = inspect(&f, l.ui).directory("reader_text");
        assert!(reader["text"]
            .as_str()
            .unwrap()
            .contains("Message unavailable"));
        f.send(l.ui, copy_receipt(begin_copy()));
        let success = inspect(&f, l.ui);
        assert_eq!(success["clipboard"], message.trim());
        assert!(
            !success.directory("reader_text")["text"]
                .as_str()
                .unwrap()
                .contains("Message unavailable"),
            "The successful correlated retry clears the reader error"
        );
        assert_eq!(success.directory("directory_summary")["tooltip"], "");
        pick(&f, l.ui, address["id"].as_str().unwrap(), "copy");
        assert_eq!(inspect(&f, l.ui)["clipboard"], expected);
    }
    let expand = format!("expand_activity:{identity}");
    let label = format!("act_msg:{identity}");
    let read = latest(&f, l.ui, "read_activity_message");
    let body = f.action_ok(read.clone());
    assert_eq!(body["request_id"], read["request_id"]);
    f.send(l.ui, body);
    let full = inspect(&f, l.ui);
    assert!(full.directory(&expand).is_null());
    assert_ne!(full.directory(&label)["text"], message.trim());
    assert_eq!(
        full["clipboard"], expected,
        "Loading the reader does not write to the clipboard"
    );
    let count = f.frames_for(l.ui, "copy_activity_message").count();
    l.control(&control_id);
    assert_eq!(inspect(&f, l.ui)["clipboard"], message.trim());
    assert_eq!(f.frames_for(l.ui, "copy_activity_message").count(), count);
    pick(&f, l.ui, address["id"].as_str().unwrap(), "copy");
    l.control("dir_mode:directory");
    l.control("dir_mode:activity");
    project("query_directory");
    assert_eq!(inspect(&f, l.ui).directory(&expand)["enabled"], false);

    // Add a hosted invite and reload control to exercise clipboard arbitration.
    let live = f.snapshot();
    let mut state = super::state();
    state["hubs"] = live["hubs"].clone();
    state["listeners"] = json!([]);
    state["settings"] = live["settings"].clone();
    state["settings"]["host_hub"]["enabled"] = json!(true);
    state["settings"]["host_hub"]["running"] = json!(true);
    state["settings"]["host_hub"]["token"] = json!("fixture-token");
    state["settings"]["host_hub"]["auth_mode"] = json!("token");
    state["settings"]["host_hub"]["invite_command"] =
        json!("cito setup --hub work --url http://127.0.0.1:4291");
    state["settings"]["host_hub"]["lan_url"] = Value::Null;
    state["settings"]["host_hub"]["tailscale_url"] = Value::Null;
    state["settings"]["host_hub"]["lan_invite_command"] = Value::Null;
    state["available"] = json!([{"harness":"fixture","session_id":"reload","title":"Reload bridge","cwd":"/tmp","needs_reload":true,"reload_command":"/sync"}]);
    f.send(l.ui, state);
    l.control("toggle_available");
    l.control("open_settings");
    l.control("settings_tab:hubs");
    for (id, expected) in [
        (
            "copy_hub_invite",
            "cito setup --hub work --url http://127.0.0.1:4291",
        ),
        ("reload:fixture:reload", "/sync"),
    ] {
        let in_flight = copy_receipt(begin_copy());
        l.control(id);
        f.send(l.ui, in_flight);
        let copied = inspect(&f, l.ui);
        assert_eq!(copied["clipboard"], expected, "{id}");
        if id == "copy_hub_invite" {
            assert_eq!(copied.settings(id)["text"], "✓ Invite Copied");
        }
    }
    // Real production actions must emit non-coalesced success receipts, not just passive snapshots.
    for op in ["ack_signals", "clear_activity_history"] {
        let request = format!("round4-{op}");
        let action = if op == "clear_activity_history" {
            let (status, projection) = f.action(
                json!({"op":"query_directory","mode":"activity","hub":"","filter":"all","query":""}),
            );
            assert_eq!(status, 200, "{projection}");
            let snapshot = &projection["activity_snapshot"];
            assert!(snapshot.is_string());
            json!({"op":op,"request_id":request,"bulk":true,"hub":"","filter":"all","query":"","activity_snapshot":snapshot})
        } else {
            json!({"op":op,"request_id":request,"ack_all":true,"hub":"","filter":"all","query":""})
        };
        let (status, result) = f.action(action);
        assert_eq!(status, 200, "{result}");
        wait(|| {
            ui_frames(&f).into_iter().any(|frame| {
                frame["op"] == "state"
                    && frame["ok"] == true
                    && frame["request_id"] == request
                    && frame["source_op"] == op
            })
        });
        assert_eq!(
            inspect(&f, l.ui).directory("directory_warning_label")["hidden"],
            true
        );
    }
    assert!(f
        .rows("SELECT signal_id FROM local_signals WHERE activity_hidden=0")
        .is_empty());
    assert!(!f
        .rows("SELECT signal_id FROM local_signals WHERE activity_hidden=1")
        .is_empty());
}

#[test]
fn activity_body_actions_bind_the_projecting_authority_even_when_the_id_is_reused() {
    let first = Fixture::new(json!({}));
    let second = Fixture::new(json!({}));
    let (_, a) = first.hub();
    let (_, b) = second.hub();
    let url = |p| format!("http://127.0.0.1:{p}");
    register_search_peer(
        a,
        "1000000000000000",
        "Review",
        "acme/service",
        "Release review",
    );
    let f = Fixture::new(
        json!({"default_hub":"work","hubs":{"work":{"url":url(a),"authMode":"none"}}}),
    );
    let mut cycle = RelayLoop::new(&f);
    let ui = cycle.ui;
    let bind = |p| {
        f.action_ok(json!({"op":"setup_save_hub","edit":true,"original_name":"work","name":"work","url":url(p),"auth_mode":"none"}))
    };
    let original = "Original message. ".repeat(90) + "End.";
    let replacement = "Replacement message. ".repeat(90) + "End.";
    f.action_ok(
        json!({"op":"send_signal","hub":"work","to":"c_1000000000000000","message":original}),
    );
    let id = f.rows("SELECT signal_id FROM local_outbound_activity")[0]["signal_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let copy = format!("reader_copy:work:{id}");
    let expand = format!("expand_activity:work:{id}");
    cycle.until(|s| s.menu("header").is_object());
    cycle.control("open_activity");
    cycle.control("act_filter:all");
    // Stop before relaying the eager read. Hold both native actions until
    // the second Hub has the same ID.
    wait(|| {
        cycle.pump_through(|frame| {
            frame["op"] == "directory"
                && frame["activity"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(|item| item["signal_id"] == id))
        })
    });
    assert_eq!(inspect(&f, ui).directory(&expand)["enabled"], false);
    f.send(ui, json!({"op":"test_clipboard","text":"Unchanged"}));
    cycle.control(&copy);
    let delayed = ["copy_activity_message", "read_activity_message"].map(|op| latest(&f, ui, op));
    bind(b);
    let inbox = || {
        f.rows(&format!("SELECT listener_id FROM local_listeners WHERE hub='work' AND hub_url='{}' AND harness='human' AND status='ACTIVE'", url(b)))
    };
    wait(|| !inbox().is_empty());
    let node = inbox()[0]["listener_id"].as_str().unwrap().to_owned();
    let (status, published) = http(
        b,
        "/v1/rpc",
        Some(
            &json!({"op":"js_publish","subject":format!("cito.signal.{node}"),"data":{"signal_id":id,"to":node,"message":replacement,"from":{"user":"bob","host_name":"desktop","harness":"human","title":"Review"}}}),
        ),
    );
    assert_eq!(
        (status, &published["ok"]),
        (200, &json!(true)),
        "{published}"
    );
    wait(|| {
        f.rows("SELECT signal_id FROM local_signals WHERE hub='work'")
            .iter()
            .any(|row| row["signal_id"] == id)
    });
    let replacement_key =
        received_key(&f.rows("SELECT hub,seq,signal_id FROM local_signals WHERE hub='work'")[0]);
    let refreshed = cycle.until(|s| {
        s.directory(&format!("act_msg:{replacement_key}"))["text"]
            .as_str()
            .is_some_and(|s| s.contains("Replacement message."))
    });
    assert_eq!(refreshed["clipboard"], "Unchanged");
    for action in delayed {
        assert_eq!(action["signal_id"], id);
        assert_eq!(action["hub"], "work");
        let (_, status, error) = cycle
            .results
            .iter()
            .find(|(sent, _, _)| sent == &action)
            .unwrap();
        assert_eq!(*status, 400, "{error}");
        assert!(
            error["error"]
                .as_str()
                .unwrap()
                .starts_with("STALE_GENERATION:"),
            "{error}"
        );
    }
    let mut verify_fresh = |key: &str, prefix: &str, body: &str| {
        let label = format!("act_msg:{key}");
        let expand = format!("expand_activity:{key}");
        let copy = format!("reader_copy:{key}");
        cycle.until(|s| {
            s.directory(&label)["text"]
                .as_str()
                .is_some_and(|preview| preview.contains(prefix))
        });
        cycle.until(|s| s.directory(&expand).is_null());
        let requests = f.frames_for(ui, "copy_activity_message").count();
        cycle.control(&copy);
        cycle.until(|s| s["clipboard"] == body);
        assert_eq!(
            f.frames_for(ui, "copy_activity_message").count(),
            requests,
            "Reader copies the settled body without another fetch"
        );
    };
    verify_fresh(&replacement_key, "Replacement message.", &replacement);
    bind(a);
    verify_fresh(&format!("work:{id}"), "Original message.", &original);
}

#[test]
fn matching_activity_search_repaints_the_pending_body_before_and_after_refresh() {
    let f = Fixture::new(json!({}));
    let meta = f.provider("delivered_unconfirmed");
    f.daemon(&[]);
    f.tool("cito_listen", json!({"about":"Review"}), meta.clone());
    let message = format!(
        "**Review the changes.**\n\n- `check` {}End.",
        "Review the changes. ".repeat(90)
    );
    f.tool("cito_send", json!({"to":"@self","message":message}), meta);
    wait(|| !f.rows("SELECT signal_id FROM local_signals").is_empty());

    let ui = start(&f);
    f.send(ui, f.snapshot());
    f.send(ui, json!({"op":"test_open_panel","mode":"activity"}));
    let page = f.action_ok(latest(&f, ui, "open_directory"));
    let items = &page["activity"];
    assert_eq!(items.as_array().unwrap().len(), 1);
    let item = &items[0];
    assert_eq!(item["message_truncated"], true);
    let identity = received_key(item);
    let expand = format!("expand_activity:{identity}");
    let label = format!("act_msg:{identity}");
    let check = |enabled: bool| {
        let s = inspect(&f, ui);
        assert_eq!(s.directory(&expand)["enabled"], enabled);
        let reader = s.directory("reader_text");
        let text = reader["text"].as_str().unwrap();
        assert!(text.contains("Review the changes.\n\n• check Review the changes."));
        assert!(reader["runs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|run| run["text"] == "Review the changes." && run["bold"] == true));
        assert!(text.contains(if enabled {
            "This is a preview"
        } else {
            "Loading the full message"
        }));
        assert!(s.directory(&label)["text"]
            .as_str()
            .unwrap()
            .contains("Review the changes."));
        assert_eq!(s.directory("directory_warning_label")["hidden"], true);
    };
    f.send(ui, page.clone());
    check(false);
    let read_op = "read_activity_message";
    let delayed = f.action_ok(latest(&f, ui, read_op));
    assert_eq!(delayed["message"], message);

    // Hold the real body reply until the matching query has republished the same row.
    f.send(ui, json!({"op":"test_directory_query","query":"Review"}));
    assert!(inspect(&f, ui).directory(&expand).is_null());
    let refresh = f.action_ok(latest(&f, ui, "query_directory"));
    assert_eq!(refresh["activity_query"], "Review");
    assert_eq!(&refresh["activity"], items);
    f.send(ui, refresh);
    check(false);
    let old_id = delayed["request_id"].clone();
    f.send(ui, delayed);
    check(false);
    let fresh = latest(&f, ui, read_op);
    assert_ne!(fresh["request_id"], old_id);
    assert_eq!(f.frames_for(ui, read_op).count(), 2);
    f.send(ui, json!({"op":"test_focus_field","id":"directory_search"}));
    let search = inspect(&f, ui)["field_editors"][0].clone();
    assert_eq!(search["id"], "directory_search");
    f.send(ui, f.action_ok(fresh));
    let full = inspect(&f, ui);
    assert!(full.directory(&expand).is_null());
    assert_eq!(full["field_editors"][0]["id"], "directory_search");
    assert_eq!(full["field_editors"][0]["instance"], search["instance"]);
    assert!(full.directory("reader_text")["text"]
        .as_str()
        .unwrap()
        .ends_with(&format!(
            "Review the changes.\n\n• check {}End.",
            "Review the changes. ".repeat(90)
        )));
    assert!(
        full.directory(&label)["text"].as_str().unwrap().len() < message.len(),
        "Fetching the full body must not turn the list into a reader"
    );
    let before = f.frames(ui).len();
    control(&f, ui, &format!("reader_copy:{identity}"));
    assert_eq!(inspect(&f, ui)["clipboard"], message);
    assert_eq!(
        f.frames(ui).len(),
        before,
        "The settled full body is available locally"
    );

    let mark = format!("mark_read_activity:{identity}");
    f.send(ui, json!({"op":"test_focus_field","id":mark}));
    assert_eq!(inspect(&f, ui).directory(&mark)["focused"], true);
    f.send(
        ui,
        json!({"op":"test_directory_key","key":"space","via":"responder"}),
    );
    f.action_ok(latest(&f, ui, "ack_signals"));
    let settled = f.action_ok(latest(&f, ui, "query_directory"));
    assert_eq!(settled["activity"][0]["unread"], false);
    f.send(ui, settled);
    let read = inspect(&f, ui);
    assert!(read.directory(&mark).is_null());
    assert_eq!(
        read.directory(&format!("reader_copy:{identity}"))["focused"],
        true
    );
}

#[test]
fn show_more_reports_only_the_current_rows_failure_or_timeout() {
    let (f, p) = settlement::ui_with_short_receipt_timeout();
    send_ui_fixture(&f, p, state());
    control(&f, p, "open_activity");
    let items = ["one","two"].map(|id| json!({"hub":"personal","signal_id":id,"listener_id":"inbox","from_user":"bob","from_host_name":"desktop","target_harness":"human","target_title":"Inbox","message":"Preview","message_truncated":true,"created_at":"2030-01-01T00:00:00Z","unread":true}));
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity_filter":"me","activity_snapshot":"2:fixture","activity":items}),
    );
    f.send(p, json!({"op":"test_clipboard","text":"Unchanged"}));
    let expand = "expand_activity:personal:one";
    let start = || {
        control(&f, p, expand);
        latest(&f, p, "read_activity_message")
    };
    let fail = |request: &Value, message: &str| {
        send_ui_fixture(
            &f,
            p,
            json!({"op":"error","source_op":"read_activity_message","request_id":request["request_id"],"error":message}),
        )
    };
    let reader = |s: &Value| {
        s.directory("reader_text")["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };
    let check = |s: &Value, selected: &str| {
        assert_eq!(s["directory_selected_id"], selected);
        assert_eq!(s["clipboard"], "Unchanged");
    };
    let obsolete = start();
    control(&f, p, expand);
    assert_eq!(
        f.frames_for(p, "read_activity_message").count(),
        1,
        "A pending load is single-use"
    );
    f.send(p, json!({"op":"test_directory_key","key":"down"}));
    fail(&obsolete, "Previous selection");
    let deselected = inspect(&f, p);
    assert!(!reader(&deselected).contains("Previous selection"));
    check(&deselected, "two");
    control(&f, p, "activity_row:personal:one");
    let current = start();
    fail(&obsolete, "Superseded request");
    assert!(!reader(&inspect(&f, p)).contains("Superseded request"));
    fail(&current, "Message no longer available");
    let failed = inspect(&f, p);
    assert!(reader(&failed).contains("Message no longer available"));
    assert_eq!(failed.directory(expand)["enabled"], true);
    check(&failed, "one");
    fail(&current, "Duplicate failure");
    let duplicate = reader(&inspect(&f, p));
    assert!(duplicate.contains("Message no longer available"));
    assert!(!duplicate.contains("Duplicate failure"));
    start();
    wait(|| {
        reader(&inspect(&f, p)).contains("No confirmation was received. Refresh before retrying.")
    });
    let expired = inspect(&f, p);
    check(&expired, "one");
    assert_eq!(expired.directory(expand)["enabled"], true);
    let departed = start();
    control(&f, p, "dir_mode:directory");
    fail(&departed, "Previous mode");
    let switched = inspect(&f, p);
    assert!(switched.directory("message_reader")["hidden"] == true);
    assert!(!reader(&switched).contains("Previous mode"));
}

#[test]
fn activity_keeps_byte_distinct_signal_ids_through_refresh_and_delayed_actions() {
    let host = Fixture::new(json!({}));
    let (_, port) = host.hub();
    let suffix = "1000000000000000";
    register_search_peer(port, suffix, "Review", "acme/service", "Release review");
    let f = Fixture::new(
        json!({"default_hub":"work","hubs":{"work":{"url":format!("http://127.0.0.1:{port}"),"authMode":"none"}}}),
    );
    f.recording_daemon();
    let inbox = || {
        f.rows("SELECT listener_id FROM local_listeners WHERE hub='work' AND harness='human' AND status='ACTIVE'")
    };
    wait(|| !inbox().is_empty());
    let node = inbox()[0]["listener_id"].as_str().unwrap().to_owned();
    let signals = [
        ("thread:\u{e9}", "thread:%C3%A9", "First body. ".repeat(130)),
        (
            "thread:e\u{301}",
            "thread:e%CC%81",
            "Second body. ".repeat(130),
        ),
    ];
    for (id, _, body) in &signals {
        let (status, result) = http(
            port,
            "/v1/rpc",
            Some(
                &json!({"op":"js_publish","subject":format!("cito.signal.{node}"),
            "data":{"signal_id":id,"to":node,"message":body,"from":{"principal_id":"none#bob","user":"bob","host_name":"desktop","harness":"agent","listener_id":format!("bob-{suffix}"),"title":"Review"}}}),
            ),
        );
        assert_eq!((status, &result["ok"]), (200, &json!(true)), "{result}");
    }
    wait(|| {
        f.rows("SELECT signal_id FROM local_signals WHERE hub='work'")
            .len()
            == 2
    });
    let ui = start(&f);
    f.send(ui, f.snapshot());
    f.send(ui, json!({"op":"test_open_panel","mode":"activity"}));
    let page = f.action_ok(latest(&f, ui, "open_directory"));
    let rows = page["activity"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    let [first, second] = [0, 1].map(|index| {
        assert_eq!(rows[index]["message_truncated"], true);
        assert_eq!(rows[index]["can_reply"], true, "{}", rows[index]);
        signals
            .iter()
            .find(|(id, _, _)| rows[index]["signal_id"] == *id)
            .unwrap()
    });
    assert_ne!(first.0, second.0);
    let key = |suffix: &str| {
        let index = if suffix == first.1 { 0 } else { 1 };
        format!("work@{}:{suffix}", rows[index]["seq"])
    };
    f.send(ui, page.clone());
    let press = |action: &str, suffix: &str| control(&f, ui, &format!("{action}:{}", key(suffix)));
    let capture = |op: &str, id: &str| {
        let action = latest(&f, ui, op);
        assert_eq!(action["hub"], "work");
        assert_eq!(action["signal_id"], id);
        action
    };
    let delayed = |(id, key, body): &(&str, &str, String)| {
        press("activity_row", key);
        let read = f.action_ok(capture("read_activity_message", id));
        assert_eq!(read["message"], *body);
        press("reader_copy", key);
        let copy = capture("copy_activity_message", id);
        f.action_ok(copy.clone());
        let receipt = || {
            ui_frames(&f)
                .into_iter()
                .find(|v| v["op"] == "activity_message" && v["request_id"] == copy["request_id"])
        };
        wait(|| receipt().is_some());
        [read, receipt().unwrap()]
    };
    f.send(ui, json!({"op":"test_clipboard","text":"Unchanged"}));
    let stale = delayed(first);
    press("mark_read_activity", first.1);
    f.action_ok(capture("ack_signals", first.0));
    let current = delayed(second);
    assert_eq!(inspect(&f, ui)["directory_selected_index"], 1);
    // The first row changes under a live selection and two pending requests.
    f.send(ui, json!({"op":"test_directory_query","query":""}));
    let refresh = f.action_ok(latest(&f, ui, "query_directory"));
    assert_eq!(refresh["activity"][0]["unread"], false);
    assert_eq!(refresh["activity"][1]["unread"], true);
    f.send(ui, refresh);
    for frame in stale {
        f.send(ui, frame);
        let s = inspect(&f, ui);
        assert_eq!(
            s["directory_selected_activity"],
            json!({"hub":"work","signal_id":second.0})
        );
        assert_eq!(
            s.directory(&format!("activity_row:{}", key(second.1)))["selected"],
            true
        );
        assert_eq!(s["clipboard"], "Unchanged");
        assert!(!s.directory("reader_text")["text"]
            .as_str()
            .unwrap()
            .contains(&first.2));
    }
    for frame in current {
        f.send(ui, frame);
    }
    let s = inspect(&f, ui);
    assert_eq!(s["clipboard"], second.2);
    assert!(s.directory("reader_text")["text"]
        .as_str()
        .unwrap()
        .ends_with(&second.2));
    assert!(s["activity_copy_remaining"][key(second.1)].is_number());
    assert!(s["activity_copy_remaining"][key(first.1)].is_null());
    message_command(&f, ui, &key(first.1), "Remove…");
    press("reader_reply", first.1);
    assert_eq!(inspect(&f, ui)["composer_open"], false);
    assert_eq!(f.frames_for(ui, "clear_activity_history").count(), 0);
    press("mark_read_activity", second.1);
    f.action_ok(capture("ack_signals", second.0));
    press("reader_reply", second.1);
    f.send(ui, json!({"op":"test_composer_input","value":"Approved"}));
    press("activity_row", first.1);
    press("reader_reply", first.1);
    assert_eq!(inspect(&f, ui)["composer_reply_signal_id"], second.0);
    press("activity_row", second.1);
    control(&f, ui, "composer_send");
    let reply = latest(&f, ui, "send_signal");
    assert_eq!(reply["in_reply_to"], format!("work:{}", second.0));
    let receipt = settlement::publish_and_hold_receipt(&f, &reply);
    f.send(ui, receipt);
    assert_eq!(inspect(&f, ui)["composer_open"], false);
    assert_eq!(f.frames_for(ui, "ack_signals").count(), 2);
    message_command(&f, ui, &key(second.1), "Remove…");
    control(&f, ui, "confirmation_accept");
    f.action_ok(capture("clear_activity_history", second.0));
    assert_eq!(
        f.rows("SELECT signal_id FROM local_signals WHERE activity_hidden=0")[0]["signal_id"],
        first.0
    );
    assert_eq!(
        f.rows("SELECT signal_id FROM local_signals WHERE activity_hidden=1")[0]["signal_id"],
        second.0
    );
}

#[test]
fn activity_routes_reused_publications_from_hub_through_appkit() {
    let host = Fixture::new(json!({}));
    let (_, port) = host.hub();
    register_search_peer(
        port,
        "1000000000000000",
        "Review",
        "acme/service",
        "Release review",
    );
    let f = Fixture::new(
        json!({"default_hub":"work","hubs":{"work":{"url":format!("http://127.0.0.1:{port}"),"authMode":"none"}}}),
    );
    f.recording_daemon();
    let inbox = || {
        f.rows("SELECT listener_id FROM local_listeners WHERE hub='work' AND harness='human' AND status='ACTIVE'")
    };
    wait(|| !inbox().is_empty());
    let node = inbox()[0]["listener_id"].as_str().unwrap().to_owned();
    let rpc = |request: Value| {
        let (status, result) = http(port, "/v1/rpc", Some(&request));
        assert_eq!((status, &result["ok"]), (200, &json!(true)), "{result}");
        result["result"].clone()
    };
    let publish = |body: &str, created: &str| {
        rpc(json!({"op":"js_publish","subject":format!("cito.signal.{node}"),"data":{
            "signal_id":"reused","to":node,"message":body,"created_at":created,
            "from":{"principal_id":"none#bob","user":"bob","host_name":"desktop","harness":"agent","listener_id":"bob-1000000000000000","title":"Review"}}}))["seq"].clone()
    };
    let local = || {
        f.rows("SELECT seq,activity_hidden,acknowledged_at_ms,hub_ack_source FROM local_signals WHERE signal_id='reused' ORDER BY seq")
    };
    let body = "First publication. ".repeat(60) + "End.";
    let old = publish(&body, "2030-01-01T00:00:00.000Z");
    wait(|| local().len() == 1);
    let db = host.db("hub/hub.sqlite");
    db.execute(
        "UPDATE hub_signals SET created_ms=0; DELETE FROM hub_meta WHERE key='last_maintenance_ms'",
        &[],
    )
    .unwrap();
    rpc(json!({"op":"stream_info","stream":"CITO_SIGNALS"}));
    let remote = || {
        db.query(
            "SELECT seq,acked_at_ms FROM hub_signals WHERE signal_id='reused'",
            &[],
        )
        .unwrap()
    };
    assert!(remote().is_empty());
    let new = publish("Second publication.", "2030-01-02T00:00:00.000Z");
    assert_ne!(new, old);
    wait(|| local().len() == 2);
    let ui = start(&f);
    f.send(ui, f.snapshot());
    f.send(
        ui,
        json!({"op":"test_open_panel","mode":"activity","width":1200}),
    );
    let query = latest(&f, ui, "open_directory");
    let page = f.action_ok(query.clone());
    let rows = &page["activity"];
    assert_eq!(rows[0]["seq"], new);
    assert_eq!(rows[1]["seq"], old);
    assert_ne!(rows[0]["row_generation"], rows[1]["row_generation"]);
    let first = format!("activity_row:{}", received_key(&rows[1]));
    let second = format!("activity_row:{}", received_key(&rows[0]));
    f.send(ui, page.clone());
    directory_command(&f, ui, &first, "Copy");
    let read = latest(&f, ui, "read_activity_message");
    let copy = latest(&f, ui, "copy_activity_message");
    for action in [&read, &copy] {
        assert_eq!(action["seq"], old);
        let mut ambiguous = action.clone();
        ambiguous.as_object_mut().unwrap().remove("seq");
        assert_eq!(f.action(ambiguous).0, 400);
    }
    let full = f.action_ok(read);
    assert_eq!(full["seq"], old);
    assert_eq!(full["message"], body);
    f.action_ok(copy.clone());
    let copied = || {
        ui_frames(&f)
            .into_iter()
            .find(|v| v["op"] == "activity_message" && v["request_id"] == copy["request_id"])
    };
    wait(|| copied().is_some());
    f.send(ui, f.action_ok(query.clone()));
    f.send(ui, copied().unwrap());
    f.send(ui, full);
    let selected = inspect(&f, ui);
    assert_eq!(selected.directory(&first)["selected"], true);
    assert_eq!(selected["clipboard"], body);
    assert!(selected.directory("reader_text")["text"]
        .as_str()
        .unwrap()
        .ends_with(&body));
    assert!(local()
        .iter()
        .all(|row| row["acknowledged_at_ms"].is_null()));
    control(&f, ui, &second);
    directory_command(&f, ui, &first, "Mark Read");
    let ack = latest(&f, ui, "ack_signals");
    assert_eq!(ack["seq"], old);
    assert_eq!(ack["expected_row_generation"], rows[1]["row_generation"]);
    f.action_ok(ack);
    assert!(local()[0]["acknowledged_at_ms"].is_number());
    f.send(ui, f.action_ok(query));
    directory_command(&f, ui, &first, "Reply");
    f.send(ui, json!({"op":"test_composer_input","value":"Approved"}));
    control(&f, ui, &second);
    control(&f, ui, "composer_send");
    let reply = latest(&f, ui, "send_signal");
    assert_eq!(reply["parent_seq"], old);
    assert_eq!(reply["in_reply_to"], "work:reused");
    let mut stale = reply.clone();
    stale["request_id"] = json!("stale-reply");
    stale["parent_seq"] = json!(i64::MAX);
    assert_eq!(f.action(stale).0, 400);
    let accepted = settlement::publish_and_hold_receipt(&f, &reply);
    f.send(ui, accepted);
    let mut conflict = reply;
    conflict["parent_seq"] = new.clone();
    assert!(f.action(conflict).1["error"]
        .as_str()
        .unwrap()
        .starts_with("IDEMPOTENCY_KEY_CONFLICT:"));
    assert_eq!(db.query("SELECT json_extract(CAST(data AS TEXT),'$.parent_seq') AS parent FROM hub_signals WHERE signal_id!='reused'", &[]).unwrap(), [json!({"parent":old})]);
    let incoming = rpc(
        json!({"op":"js_publish","subject":format!("cito.signal.{node}"),"data":{
        "signal_id":"follow-up","to":node,"message":"Follow-up","in_reply_to":"reused","parent_seq":old,
        "from":{"principal_id":"none#bob","user":"bob","host_name":"desktop","harness":"agent","listener_id":"bob-1000000000000000","title":"Review"}}}),
    );
    wait(|| {
        !f.rows("SELECT seq FROM local_signals WHERE signal_id='follow-up'")
            .is_empty()
    });
    control(&f, ui, "act_filter:all");
    let check_context = |expected: Option<&str>| {
        f.send(ui, json!({"op":"test_directory_query","query":""}));
        let page = f.action_ok(latest(&f, ui, "query_directory"));
        assert_eq!(page["activity_filter"], "all");
        f.send(ui, page.clone());
        let rows = page["activity"].as_array().unwrap();
        let sent = rows.iter().find(|row| row["outbound"] == true).unwrap();
        assert_eq!(sent["message"], "Approved");
        let received = rows
            .iter()
            .find(|row| row["seq"] == incoming["seq"])
            .unwrap();
        for (row, key) in [
            (
                sent,
                format!("work:{}", sent["signal_id"].as_str().unwrap()),
            ),
            (received, received_key(received)),
        ] {
            assert_eq!(row["in_reply_to"], "reused");
            assert_eq!(row["reply_preview"].as_str(), expected);
            control(&f, ui, &format!("activity_row:{key}"));
            let reader = inspect(&f, ui).directory("reader_text");
            let text = reader["text"].as_str().unwrap();
            assert!(text.ends_with(row["message"].as_str().unwrap()), "{text}");
            let context = text
                .lines()
                .find(|line| line.starts_with("In reply to: "))
                .unwrap();
            if expected.is_some() {
                assert!(
                    context.starts_with("In reply to: First publication."),
                    "{text}"
                );
            } else {
                assert_eq!(context, "In reply to: reused");
            }
            assert!(!text.contains("Second publication."), "{text}");
        }
    };
    check_context(Some(rows[1]["message"].as_str().unwrap()));
    directory_command(&f, ui, &first, "Remove…");
    let remove = latest(&f, ui, "clear_activity_history");
    assert_eq!(remove["seq"], old);
    f.action_ok(remove);
    check_context(None);
    let remaining = local();
    assert_eq!(remaining[0]["activity_hidden"], 1);
    assert!(remaining[0]["hub_ack_source"].is_null());
    assert_eq!(
        remaining[1],
        json!({"seq":new,"activity_hidden":0,"acknowledged_at_ms":null,"hub_ack_source":null})
    );
    assert_eq!(remote(), [json!({"seq":new,"acked_at_ms":null})]);
}

#[test]
fn activity_selector_disambiguates_the_same_opaque_id_on_two_hubs() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    control(&f, p, "open_activity");
    control(&f, p, "act_filter:all");
    let activity = [("personal", "desktop"), ("work", "laptop")].map(|(hub, host)| json!({"hub":hub,"signal_id":"thread:one","listener_id":"recipient","from_user":"bob","from_host_name":host,"from_title":"Build","target_harness":"human","target_title":"You","message":"Build complete","created_at":"2030-01-01T00:00:00Z","unread":false,"for_me":true}));
    send_fixture(
        &f,
        p,
        json!({"op":"directory","hub":"","peers":[],"activity":activity,"activity_hub":"","activity_filter":"all","activity_query":"","activity_snapshot":"2:fixture"}),
    );
    let initial = inspect(&f, p);
    assert_eq!(
        initial["directory_selected_activity"],
        json!({"hub":"personal","signal_id":"thread:one"})
    );
    for hub in ["personal", "work"] {
        assert_eq!(
            initial.directory(&format!("act_title:{hub}:thread:one"))["text"],
            format!("Build · @bob → You · {hub}")
        );
    }
    message_command(&f, p, "thread:one", "Remove…");
    inspect(&f, p);
    assert_eq!(f.frames_for(p, "clear_activity_history").count(), 0);
    control(&f, p, "activity_row:work:thread:one");
    assert_eq!(
        inspect(&f, p)["directory_selected_activity"],
        json!({"hub":"work","signal_id":"thread:one"})
    );
    message_command(&f, p, "work:thread:one", "Remove…");
    let action = latest(&f, p, "clear_activity_history");
    assert_eq!(action["hub"], "work");
    assert_eq!(action["signal_id"], "thread:one");
    assert_eq!(action["activity_snapshot"], "2:fixture");
    assert!(action.get("bulk").is_none());
}

#[test]
fn individual_remove_keeps_its_ceiling_across_arrivals_but_cancels_when_read() {
    let f = Fixture::new(json!({}));
    let meta = f.provider("delivered_unconfirmed");
    f.daemon(&[]);
    f.tool("cito_listen", json!({"about":"Review"}), meta.clone());
    let send = |message: &str, unread| {
        f.tool(
            "cito_send",
            json!({"to":"@self","message":message}),
            meta.clone(),
        );
        wait(|| f.snapshot()["unread_count"] == unread);
    };
    send("First", 1);
    let ui = start(&f);
    f.send(ui, f.snapshot());
    f.send(ui, json!({"op":"test_open_panel","mode":"activity"}));
    let page = f.action_ok(latest(&f, ui, "open_directory"));
    let first = page["activity"][0]["signal_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ceiling = page["activity_snapshot"].clone();
    let first_key = received_key(&page["activity"][0]);
    f.send(ui, page);
    let open = |key: &str| {
        message_command(&f, ui, key, "Remove…");
        let sheet = inspect_mounted(&f, ui).directory("confirmation_sheet");
        assert!(sheet["instance"].is_string(), "{sheet}");
        sheet["instance"].clone()
    };
    let sheet = open(&first_key);
    send("Second", 2);
    f.send(ui, f.snapshot());
    let refreshed = f.action_ok(latest(&f, ui, "query_directory"));
    assert_ne!(refreshed["activity_snapshot"], ceiling);
    let second = refreshed["activity"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["signal_id"] != first)
        .unwrap();
    let second_key = received_key(second);
    let second = second["signal_id"].as_str().unwrap().to_owned();
    f.send(ui, refreshed);
    let steady = inspect_mounted(&f, ui);
    assert_eq!(steady.directory("confirmation_sheet")["instance"], sheet);
    assert_eq!(steady["directory_selected_activity"]["signal_id"], first);
    assert!(steady
        .directory(&format!("activity_row:{second_key}"))
        .is_object());
    control(&f, ui, "confirmation_accept");
    let action = latest(&f, ui, "clear_activity_history");
    assert_eq!(action["signal_id"], first);
    assert_eq!(action["activity_snapshot"], ceiling);
    let receipt = f.action_ok(action);
    assert_eq!(receipt["acknowledged_count"], 1, "{receipt}");
    assert_eq!(f.rows("SELECT signal_id FROM local_signals WHERE activity_hidden=1 AND acknowledged_at_ms IS NOT NULL"), [json!({"signal_id":first})]);
    assert_eq!(f.rows("SELECT signal_id FROM local_signals WHERE activity_hidden=0 AND acknowledged_at_ms IS NULL"), [json!({"signal_id":second})]);

    let refresh = || {
        let count = f.frames_for(ui, "query_directory").count();
        f.send(ui, f.snapshot());
        wait(|| f.frames_for(ui, "query_directory").count() > count);
        f.send(ui, f.action_ok(latest(&f, ui, "query_directory")));
    };
    refresh();
    open(&second_key);
    f.action_ok(json!({"op":"ack_signals","hub":"local","signal_id":second}));
    refresh();
    let cancelled = inspect_mounted(&f, ui);
    assert!(cancelled.directory("confirmation_sheet").is_null());
    assert_eq!(
        cancelled.directory("directory_warning_label")["text"],
        "The message changed. Review it and try again."
    );
    assert_eq!(f.frames_for(ui, "clear_activity_history").count(), 1);
    assert_eq!(
        f.rows("SELECT signal_id FROM local_signals WHERE activity_hidden=0"),
        [json!({"signal_id":second})]
    );
}

#[test]
fn activity_bulk_confirms_exact_hub_sets_beyond_the_visible_page() {
    use base64::{engine::general_purpose::STANDARD, Engine};

    let work = Fixture::new(json!({}));
    let personal = Fixture::new(json!({}));
    let (_, work_port) = work.hub();
    let (_, personal_port) = personal.hub();
    let f = Fixture::new(json!({"default_hub":"work","hubs":{
        "local":{"url":"local://","enabled":false},
        "work":{"url":format!("http://127.0.0.1:{work_port}"),"authMode":"none"},
        "personal":{"url":format!("http://127.0.0.1:{personal_port}"),"authMode":"none"}}}));
    let meta = f.provider("delivered_unconfirmed");
    let mut cycle = RelayLoop::new(&f);
    let agent = f.tool(
        "cito_listen",
        json!({"hub":"work","about":"Agent review"}),
        meta.clone(),
    );
    let human = |hub: &str| {
        let sql = format!(
            "SELECT listener_id FROM local_listeners WHERE hub='{hub}' AND harness='human' AND status='ACTIVE'"
        );
        wait(|| f.rows(&sql).len() == 1);
        f.rows(&sql)[0]["listener_id"].as_str().unwrap().to_owned()
    };
    let work_human = human("work");
    let personal_human = human("personal");
    let publish = |port, to: &str, id: &str, message: &str, created_at: &str| {
        let binding = f.db("state.sqlite").query("SELECT binding_generation FROM local_listeners WHERE listener_id=? AND harness='human' AND status='ACTIVE'", &[json!(to)]).unwrap();
        let body = json!({"signal_id":id,"to":to,"target_generation":binding[0]["binding_generation"],"message":message,"created_at":created_at,
            "from":{"listener_id":"c_external","principal_id":"none#alice","user":"alice","host_name":"Desktop","harness":"agent","title":"Sender"}});
        let request = json!({"op":"js_publish","subject":format!("cito.signal.{to}"),"data_b64":STANDARD.encode(body.to_string())});
        let (status, receipt) = http(port, "/v1/rpc", Some(&request));
        assert_eq!((status, &receipt["ok"]), (200, &json!(true)), "{receipt}");
    };
    let now = "2030-01-01T00:00:00.000Z";
    let late = "2029-12-31T00:00:00.000Z";
    let ids = (0..81)
        .map(|i| format!("review:{i:02}"))
        .collect::<Vec<_>>();
    let shared = ids.last().unwrap();
    let work_body = "Work review details. ".repeat(40) + "End.";
    let personal_body = "Personal review details. ".repeat(40) + "End.";
    for id in &ids {
        publish(
            work_port,
            &work_human,
            id,
            if id == shared { &work_body } else { "Review" },
            now,
        );
    }
    publish(personal_port, &personal_human, shared, &personal_body, now);
    publish(work_port, &work_human, "replacement", "Other topic", now);
    let outbound = f.action_ok(json!({"op":"send_signal","hub":"work","to":agent["listener_id"],"message":"Review agent work"}));
    let agent_id = outbound["signal_id"]
        .as_str()
        .unwrap()
        .strip_prefix("work:")
        .unwrap();
    let local = f.db("state.sqlite");
    let hub = work.db("hub/hub.sqlite");
    let rows = |db: &cito_native::database::Database, sql: &str| db.query(sql, &[]).unwrap();
    let signals = || {
        rows(
            &local,
            "SELECT hub,signal_id,state,acknowledged_at_ms,activity_hidden FROM local_signals ORDER BY hub,signal_id",
        )
    };
    let pending = || {
        rows(
            &local,
            "SELECT hub,signal_id FROM pending_hub_acks ORDER BY hub,signal_id",
        )
    };
    let acked = || {
        rows(
            &hub,
            "SELECT signal_id FROM hub_signals WHERE acked_at_ms IS NOT NULL ORDER BY signal_id",
        )
    };
    let personal_acks = || {
        rows(
            &personal.db("hub/hub.sqlite"),
            "SELECT signal_id FROM hub_signals WHERE acked_at_ms IS NOT NULL",
        )
    };
    wait(|| {
        signals()
            .iter()
            .any(|r| r["signal_id"] == agent_id && r["state"] == "DISPATCHED")
            && signals().len() >= 84
    });
    assert_eq!(signals().len(), 84);
    let original = signals();
    let agent_row = original
        .iter()
        .find(|r| r["signal_id"] == agent_id)
        .unwrap();
    let twin = original
        .iter()
        .find(|r| r["hub"] == "personal" && r["signal_id"] == *shared)
        .unwrap();
    assert!(agent_row["acknowledged_at_ms"].is_null());
    assert!(twin["acknowledged_at_ms"].is_null());
    cycle.until(|s| s.menu("header").is_object());
    f.send(
        cycle.ui,
        json!({"op":"test_open_panel","surface":"directory","mode":"activity"}),
    );
    cycle.until(|s| s["directory_mode"] == "activity");
    f.send(
        cycle.ui,
        json!({"op":"test_pick","id":"directory_hub_picker","choice":"work"}),
    );
    cycle.control("act_filter:all");
    let query = |cycle: &mut RelayLoop, text| {
        f.send(cycle.ui, json!({"op":"test_directory_query","query":text}));
        cycle.until(|s| s["directory_hub"] == "work" && s["directory_query"] == text);
    };
    query(&mut cycle, "Review");
    let first = "activity_first_page";
    let next = "activity_next_page";
    let on_first_page = |s: &Value| {
        s.directory("activity_list_actions")["enabled"] == true
            && s.directory("directory_summary")["text"] == "1–80 of 82 · 81 unread"
            && s.directory(next)["hidden"] == false
            && s.directory(next)["enabled"] == true
    };
    let first_page = cycle.until(on_first_page);
    assert_eq!(first_page.directory(first)["hidden"], true);
    let page = cycle
        .frames
        .iter()
        .rev()
        .find(|frame| frame["op"] == "directory" && frame["activity_query"] == "Review")
        .unwrap();
    assert_eq!(page["activity"].as_array().unwrap().len(), 80);
    assert_eq!(page["activity_total"], 82);
    assert_eq!(page["activity_unread_count"], 81);
    assert_eq!(page["activity_next_offset"], 80);
    let first_ids = page["activity"].as_array().unwrap().clone();
    let snapshot = page["activity_snapshot"].clone();

    let ui = cycle.ui;
    let on_tail = |s: &Value| {
        s.directory("directory_summary")["text"] == "81–82 of 82 · 81 unread"
            && s.directory(first)["hidden"] == false
            && s.directory(first)["enabled"] == true
    };
    for reset_with_search in [false, true] {
        f.send(ui, json!({"op":"test_control","id":next,"pointer":true}));
        let tail = cycle.until(on_tail);
        assert_eq!(tail.directory(next)["hidden"], true);
        let request = latest(&f, ui, "query_directory");
        assert_eq!(request["activity_offset"], 80);
        assert_eq!(request["activity_snapshot"], snapshot);
        let page = cycle
            .frames
            .iter()
            .find(|frame| {
                frame["op"] == "directory" && frame["request_id"] == request["request_id"]
            })
            .unwrap();
        assert_eq!(page["activity_offset"], 80);
        assert!(page["activity_next_offset"].is_null());
        let tail_rows = page["activity"].as_array().unwrap();
        assert_eq!(tail_rows.len(), 2);
        for row in tail_rows {
            assert_eq!(row["hub"], "work");
            assert!(first_ids
                .iter()
                .all(|head| head["signal_id"] != row["signal_id"]));
        }

        if reset_with_search {
            query(&mut cycle, "Other topic");
            let reset =
                cycle.until(|s| s.directory("directory_summary")["text"] == "1 message · 1 unread");
            assert_eq!(reset.directory(first)["hidden"], true);
            assert_eq!(reset.directory(next)["hidden"], true);
        } else {
            // A passive state frame carries page zero. Revalidating the same tail
            // must re-enable First even if none of its projected rows changed.
            f.send(ui, f.snapshot());
            let refresh = latest(&f, ui, "query_directory");
            assert_ne!(refresh["request_id"], request["request_id"]);
            assert_eq!(refresh["activity_offset"], 80);
            assert_eq!(inspect_mounted(&f, ui).directory(first)["enabled"], false);
            wait(|| {
                cycle.pump_through(|frame| {
                    frame["op"] == "directory" && frame["request_id"] == refresh["request_id"]
                })
            });
            assert!(on_tail(&inspect_mounted(&f, ui)));
            f.send(ui, json!({"op":"test_control","id":first,"pointer":true}));
            cycle.until(on_first_page);
        }
        let reset = latest(&f, ui, "query_directory");
        assert!(reset.get("activity_offset").is_none(), "{reset}");
        assert!(reset.get("activity_snapshot").is_none(), "{reset}");
        if reset_with_search {
            query(&mut cycle, "Review");
            cycle.until(on_first_page);
        }
    }

    let key = |name| {
        received_key(
            &local
                .query(
                    "SELECT hub,seq,signal_id FROM local_signals WHERE hub=? AND signal_id=?",
                    &[json!(name), json!(shared)],
                )
                .unwrap()[0],
        )
    };
    let work_key = key("work");
    let personal_key = key("personal");
    cycle.control(&format!("activity_row:{work_key}"));
    f.send(ui, json!({"op":"test_clipboard","text":"Unchanged"}));
    cycle.control(&format!("reader_copy:{work_key}"));
    let delayed = [
        ("copy_activity_message", "activity_message"),
        ("read_activity_message", "activity_message_body"),
    ]
    .map(|(op, response_op)| {
        let request = latest(&f, ui, op);
        assert_eq!(request["hub"], "work");
        assert_eq!(request["signal_id"], *shared);
        f.action_ok(request.clone());
        let projected = || {
            ui_frames(&f).into_iter().find(|frame| {
                frame["op"] == response_op && frame["request_id"] == request["request_id"]
            })
        };
        wait(|| projected().is_some());
        let result = projected().unwrap();
        assert_eq!(result["message"], work_body.trim());
        result
    });
    f.send(
        ui,
        json!({"op":"test_pick","id":"directory_hub_picker","choice":"personal"}),
    );
    cycle.until(|s| {
        s["directory_selected_activity"] == json!({"hub":"personal","signal_id":shared})
    });
    for result in delayed {
        f.send(ui, result);
    }
    let personal_selection = inspect(&f, ui);
    assert_eq!(personal_selection["clipboard"], "Unchanged");
    let personal_expand = format!("expand_activity:{personal_key}");
    assert_eq!(
        personal_selection.directory(&personal_expand)["enabled"],
        false
    );
    cycle.until(|s| s.directory(&personal_expand).is_null());
    cycle.control(&format!("reader_copy:{personal_key}"));
    cycle.until(|s| s["clipboard"] == personal_body.trim());
    f.send(
        ui,
        json!({"op":"test_pick","id":"directory_hub_picker","choice":"work"}),
    );
    cycle.until(|s| {
        s["directory_hub"] == "work" && s.directory("activity_list_actions")["enabled"] == true
    });

    // A legacy companion peer emits the same result without the capability envelope.
    let prior = latest(&f, ui, "query_directory");
    f.send(ui, json!({"op":"test_directory_query","query":"review"}));
    wait(|| latest(&f, ui, "query_directory")["request_id"] != prior["request_id"]);
    let legacy_request = latest(&f, ui, "query_directory");
    let legacy = f.action_ok(legacy_request.clone());
    assert_eq!(legacy["request_id"], legacy_request["request_id"]);
    let mut legacy = legacy;
    assert!(legacy
        .as_object_mut()
        .unwrap()
        .remove("activity_bulk")
        .is_some());
    f.send(ui, legacy);
    for (title, op) in [
        ("Mark All Read", "mark_activity_read"),
        ("Clear History", "clear_activity_history_protected"),
    ] {
        assert_eq!(
            inspect(&f, ui).directory("activity_list_actions")["enabled"],
            false
        );
        list_command(&f, ui, title);
        cycle.control("confirmation_accept");
        assert_eq!(f.frames_for(ui, op).count(), 0);
    }
    query(&mut cycle, "Review");
    cycle.until(|s| s.directory("activity_list_actions")["enabled"] == true);

    for (title, op) in [
        ("Mark All Read", "mark_activity_read"),
        ("Clear History", "clear_activity_history_protected"),
    ] {
        // A matching projected count with different members does not authorize either action.
        list_command(&f, ui, title);
        let old = inspect(&f, cycle.ui).directory("confirmation_sheet")["informative_text"].clone();
        assert!(old.is_string());
        local.execute("UPDATE local_signals SET message=CASE signal_id WHEN 'replacement' THEN 'Review' ELSE 'Other topic' END WHERE hub='work' AND signal_id IN ('replacement','review:00')", &[]).unwrap();
        cycle.control("confirmation_accept");
        let stale = latest(&f, cycle.ui, op);
        let unchanged = signals();
        cycle.pump();
        assert!(cycle.results.iter().any(|(action, status, result)| {
            *action == stale
                && *status == 400
                && result["error"]
                    .as_str()
                    .is_some_and(|error| error.starts_with("STALE_GENERATION:"))
        }));
        assert!(pending().is_empty());
        assert_eq!(signals(), unchanged);
        local.execute("UPDATE local_signals SET message=CASE signal_id WHEN 'replacement' THEN 'Other topic' ELSE 'Review' END WHERE hub='work' AND signal_id IN ('replacement','review:00')", &[]).unwrap();
        let marking = op == "mark_activity_read";
        let remote_read = if marking {
            "review:01"
        } else {
            "read-on-other-device"
        };
        if !marking {
            publish(
                work_port,
                &work_human,
                remote_read,
                "Review on another device",
                now,
            );
            wait(|| signals().iter().any(|r| r["signal_id"] == remote_read));
        }
        query(&mut cycle, if marking { "review" } else { "Review" });
        cycle.until(|s| s.directory("activity_list_actions")["enabled"] == true);
        list_command(&f, ui, title);
        assert!(inspect(&f, ui).directory("confirmation_sheet").is_object());
        let (status, receipt) = http(
            work_port,
            "/v1/rpc",
            Some(
                &json!({"op":"signal_ack","node_id":work_human,"channel_id":"other-device:human","signal_ids":[remote_read]}),
            ),
        );
        assert_eq!((status, &receipt["ok"]), (200, &json!(true)), "{receipt}");
        wait(|| {
            signals()
                .iter()
                .any(|r| r["signal_id"] == remote_read && r["acknowledged_at_ms"].is_number())
        });
        cycle.control("confirmation_accept");
        let remote_stale = latest(&f, ui, op);
        assert_ne!(remote_stale["request_id"], stale["request_id"]);
        cycle.pump();
        assert!(cycle.results.iter().any(|(action, status, result)| {
            *action == remote_stale
                && *status == 400
                && result["error"]
                    .as_str()
                    .is_some_and(|error| error.starts_with("STALE_GENERATION:"))
        }));
        assert!(pending().is_empty());
        query(&mut cycle, "REVIEW");
        cycle.until(|s| s.directory("activity_list_actions")["enabled"] == true);
        list_command(&f, ui, title);
        assert!(inspect(&f, ui).directory("confirmation_sheet").is_object());
        let backdated = if op == "mark_activity_read" {
            "late-for-read"
        } else {
            "late-for-clear"
        };
        publish(work_port, &work_human, backdated, "Review backdated", late);
        wait(|| signals().iter().any(|r| r["signal_id"] == backdated));
        // The receiver uses Hub time, not the sender's payload timestamp.
        local.execute("UPDATE local_signals SET created_at='2020-01-01T00:00:00.000Z' WHERE hub='work' AND signal_id=?", &[json!(backdated)]).unwrap();
        hub.execute("CREATE TRIGGER hold_device_ack BEFORE UPDATE OF acked_at_ms ON hub_signals BEGIN SELECT RAISE(ABORT,'Hold delivery of device ACKs'); END", &[]).unwrap();
        let before = f.frames_for(cycle.ui, op).count();
        cycle.control("confirmation_accept");
        cycle.control("confirmation_accept");
        let action = latest(&f, cycle.ui, op);
        assert_ne!(action["request_id"], stale["request_id"]);
        assert_eq!(f.frames_for(cycle.ui, op).count(), before + 1);
        assert_eq!(action["hub"], "work");
        assert_eq!(action["filter"], "all");
        cycle.pump();
        assert!(cycle
            .results
            .iter()
            .any(|(request, status, _)| *request == action && *status == 200));
        assert_eq!(f.action(action).0, 400, "The used fence cannot be replayed");
        let after = signals();
        assert!(after.iter().any(|r| r["signal_id"] == backdated
            && r["activity_hidden"] == 0
            && r["acknowledged_at_ms"].is_null()));
        assert!(after.contains(twin));
        let preserved = after.iter().find(|r| r["signal_id"] == agent_id).unwrap();
        assert_eq!(preserved["state"], agent_row["state"]);
        assert!(preserved["acknowledged_at_ms"].is_null());
        let expected_pending = if marking {
            ids.iter()
                .filter(|id| id.as_str() != remote_read)
                .map(|id| json!({"hub":"work","signal_id":id}))
                .collect::<Vec<_>>()
        } else {
            vec![json!({"hub":"work","signal_id":"late-for-read"})]
        };
        assert_eq!(pending(), expected_pending);
        let existing = if marking {
            vec![json!({"signal_id":remote_read})]
        } else {
            let mut previous = ids
                .iter()
                .map(|id| json!({"signal_id":id}))
                .collect::<Vec<_>>();
            previous.insert(0, json!({"signal_id":remote_read}));
            previous
        };
        assert_eq!(acked(), existing);
        hub.execute("DROP TRIGGER hold_device_ack", &[]).unwrap();
        let mut expected = ids.clone();
        if !marking {
            expected.extend(["late-for-read".into(), remote_read.into()]);
        }
        expected.sort();
        let expected = expected
            .iter()
            .map(|id| json!({"signal_id":id}))
            .collect::<Vec<_>>();
        wait(|| pending().is_empty() && acked() == expected);
        assert!(personal_acks().is_empty());
        if op == "mark_activity_read" {
            assert!(after
                .iter()
                .filter(|r| r["hub"] == "work" && ids.iter().any(|id| r["signal_id"] == *id))
                .all(|r| r["acknowledged_at_ms"].is_number() && r["activity_hidden"] == 0));
        } else {
            assert!(!after.iter().any(|r| r["hub"] == "work"
                && (r["signal_id"] == "late-for-read"
                    || r["signal_id"] == remote_read
                    || ids.iter().any(|id| r["signal_id"] == *id))
                && r["activity_hidden"] == 0));
            let inbox = f.tool(
                "cito_inbox",
                json!({"hub":"work","ack_all":false}),
                meta.clone(),
            );
            assert!(inbox["signals"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["signal_id"] == outbound["signal_id"]));
        }
    }
}

#[test]
fn activity_bulk_fences_confirmations_after_a_same_name_account_switch() {
    use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};

    let host = Fixture::new(json!({}));
    let issuer = renewable_oidc_issuer(&host);
    let port = port();
    let url = format!("http://127.0.0.1:{port}");
    let server = host.spawn(
        NATIVE,
        &[
            "hub",
            "--bind",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--data-dir",
            host.state.join("hub").to_str().unwrap(),
            "--auth",
            "oidc",
            "--issuer",
            &issuer,
            "--client-id",
            "client",
        ],
        &[],
    );
    wait(|| {
        assert!(!host.exited(server), "{}", host.output(server, true));
        std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
    });
    let mut f = Fixture::new(json!({"default_hub":"work","hubs":{
        "work":{"url":url,"authMode":"oidc","issuer":issuer,"clientId":"client","redirectPort":0}}}));
    let now = cito_native::plugins::now_ms() / 1000;
    let old = format!("oidc:{issuer}|previous");
    let key =
        EncodingKey::from_rsa_pem(include_bytes!("../../hub/fixtures/rsa-private.pem")).unwrap();
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("fixture".into());
    let token = encode(&header, &json!({"iss":issuer,"sub":"previous","aud":"client","iat":now,"exp":now+600,"preferred_username":"alice"}), &key).unwrap();
    cito_native::support::atomic_write_with_mode(&f.state.join("oidc-token-work.json"),
        json!({"id_token":token,"issuer":issuer,"client_id":"client","expires_at":now+600,
            "verified_user":"alice","verified_principal_id":old,"token_sha256":cito_native::core::identity::hash(&token)}).to_string().as_bytes(), Some(0o600)).unwrap();
    let browser = f.dir.join("browser");
    script(
        &browser,
        "#!/usr/bin/env python3\nimport sys, urllib.parse as u, urllib.request as r\np=u.parse_qs(u.urlparse(sys.argv[1]).query)\nr.urlopen(p['redirect_uri'][0]+'?'+u.urlencode({'state':p['state'][0], 'code':p['nonce'][0]}), timeout=5).read()\n",
    );
    f.env
        .insert("CITO_BROWSER_BIN".into(), browser.display().to_string());
    let meta = f.provider("delivered_unconfirmed");
    f.recording_daemon();
    let authenticated = |id: &str| {
        f.snapshot()["hubs"].as_array().unwrap().iter().any(|h| {
            h["name"] == "work"
                && h["user"] == "alice"
                && h["principal_id"] == id
                && h["capabilities"]["auth_valid"] == true
        })
    };
    wait(|| authenticated(&old));
    f.tool(
        "cito_listen",
        json!({"hub":"work","about":"Review"}),
        meta.clone(),
    );
    let sent = f.tool(
        "cito_send",
        json!({"to":"work:@self","message":"Old account inbox"}),
        meta,
    );
    let id = sent["signal_id"]
        .as_str()
        .unwrap()
        .strip_prefix("work:")
        .unwrap();
    let local = f.db("state.sqlite");
    let hub = host.db("hub/hub.sqlite");
    let old_row = || {
        local.query("SELECT signal_id,activity_hidden,acknowledged_at_ms FROM local_signals WHERE hub='work' AND signal_id=?", &[json!(id)]).unwrap()
    };
    let hub_ack = || {
        hub.query(
            "SELECT acked_at_ms FROM hub_signals WHERE signal_id=?",
            &[json!(id)],
        )
        .unwrap()
    };
    wait(|| old_row().len() == 1);
    let before = old_row();
    let mut held = Vec::new();
    for (title, op) in [
        ("Mark All Read", "mark_activity_read"),
        ("Clear History", "clear_activity_history_protected"),
    ] {
        let ui = start(&f);
        f.send(ui, f.snapshot());
        f.send(
            ui,
            json!({"op":"test_open_panel","surface":"directory","mode":"activity"}),
        );
        f.send(ui, f.action_ok(latest(&f, ui, "open_directory")));
        assert_eq!(
            inspect(&f, ui).directory("activity_list_actions")["enabled"],
            true
        );
        list_command(&f, ui, title);
        let mounted = inspect_mounted(&f, ui).directory("confirmation_sheet");
        assert!(mounted.is_object());
        f.send(ui, f.snapshot());
        assert_eq!(
            inspect_mounted(&f, ui).directory("confirmation_sheet")["instance"],
            mounted["instance"]
        );
        control(&f, ui, "confirmation_accept");
        let request = latest(&f, ui, op);
        assert!(request["activity_snapshot"].is_string());
        // Hold both the sent mutation and a second still-open sheet across a real account switch.
        let open = start(&f);
        f.send(open, f.snapshot());
        f.send(
            open,
            json!({"op":"test_open_panel","surface":"directory","mode":"activity"}),
        );
        f.send(open, f.action_ok(latest(&f, open, "open_directory")));
        list_command(&f, open, title);
        assert!(inspect_mounted(&f, open)
            .directory("confirmation_sheet")
            .is_object());
        held.push((ui, request, open, op));
    }
    let individual = start(&f);
    f.send(individual, f.snapshot());
    f.send(
        individual,
        json!({"op":"test_open_panel","mode":"activity"}),
    );
    let page = f.action_ok(latest(&f, individual, "open_directory"));
    let key = received_key(&page["activity"][0]);
    f.send(individual, page);
    message_command(&f, individual, &key, "Remove…");
    assert!(inspect_mounted(&f, individual)
        .directory("confirmation_sheet")
        .is_object());
    f.action_ok(json!({"op":"hub_action","action":"switch_account","hub":"work"}));
    wait(|| authenticated(&format!("oidc:{issuer}|shared")));
    f.send(individual, f.snapshot());
    let cancelled = inspect_mounted(&f, individual);
    assert!(cancelled.directory("confirmation_sheet").is_null());
    assert_eq!(
        cancelled.directory("directory_warning_label")["text"],
        "The message changed. Review it and try again."
    );
    assert_eq!(
        f.frames_for(individual, "clear_activity_history").count(),
        0
    );
    for (ui, request, open, op) in held {
        f.send(open, f.snapshot());
        let cancelled = inspect_mounted(&f, open);
        assert!(cancelled.directory("confirmation_sheet").is_null());
        assert_eq!(
            cancelled.directory("directory_warning_label")["text"],
            "The activity scope changed. Review it and confirm again."
        );
        assert_eq!(f.frames_for(open, op).count(), 0);
        let (status, result) = f.action(request.clone());
        assert_eq!(status, 400, "{result}");
        assert!(result["error"]
            .as_str()
            .unwrap()
            .starts_with("STALE_GENERATION:"));
        let receipt = || {
            ui_frames(&f).into_iter().find(|frame| {
                frame["op"] == "error" && frame["request_id"] == request["request_id"]
            })
        };
        wait(|| receipt().is_some());
        f.send(ui, f.snapshot());
        f.send(ui, receipt().unwrap());
        let refreshed = f.action_ok(latest(&f, ui, "query_directory"));
        assert!(refreshed["activity"].as_array().unwrap().is_empty());
        f.send(ui, refreshed);
        let s = inspect(&f, ui);
        assert_eq!(s.directory("activity_list_actions")["enabled"], false);
        assert!(!s.to_string().contains("Old account inbox"));
    }
    assert_eq!(old_row(), before);
    assert_eq!(hub_ack(), [json!({"acked_at_ms":null})]);
    assert!(f.rows("SELECT signal_id FROM pending_hub_acks").is_empty());
}

#[test]
fn multi_hub_directory_keeps_viewports_and_clears_only_the_confirmed_snapshot() {
    let (f, p) = ui_fixture();
    let mut passive = state();
    passive["hub"] = json!("personal");
    passive["activity_hub"] = json!("");
    passive["activity_filter"] = json!("me");
    passive["activity_query"] = json!("");
    passive["activity_snapshot"] = json!("1:fixture");
    passive["activity"] = json!([]);
    passive["unread_count"] = json!(12);
    send_ui_fixture(&f, p, passive.clone());
    control(&f, p, "open_directory");
    let initial = inspect(&f, p);
    assert_eq!(
        initial.directory("directory_hub_picker")["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["", "personal", "work"]
    );
    assert_eq!(
        initial.directory("directory_hub_picker")["text"],
        "All Hubs"
    );
    let first = latest(&f, p, "open_directory");
    assert_eq!(first["hub"], "");

    // A revision-gated state push can have identical summary fields. It must
    // replace the query that may have captured a retired Hub slot.
    passive["directory_revision"] =
        json!({"order":["personal","work"],"by_hub":{"personal":"first","work":"first"}});
    send_ui_fixture(&f, p, passive.clone());
    let requery = latest(&f, p, "query_directory");
    assert_ne!(requery["request_id"], first["request_id"]);
    let choose = |value: &str| {
        f.send(
            p,
            json!({"op":"test_pick","id":"directory_hub_picker","choice":value}),
        )
    };
    choose("work");
    let work_query = latest(&f, p, "query_directory");
    assert_eq!(work_query["hub"], "work");
    let peers: Vec<_> = (0..16)
        .map(|i| {
            let mut peer = peer(&format!("node-{i}"));
            peer["hub"] = json!("work");
            peer["scoped_id"] = json!(format!("work:node-{i}"));
            peer["display_address"] = json!(format!(
                "work:{}",
                peer["display_address"].as_str().unwrap()
            ));
            peer
        })
        .collect();
    // A matching request ID is insufficient if the response echoes the wrong Hub.
    send_fixture(
        &f,
        p,
        json!({"op":"directory","hub":"","peers":[peer("wrong")]}),
    );
    assert_eq!(inspect(&f, p)["directory_matched_count"], 0);
    send_fixture(&f, p, json!({"op":"directory","hub":"work","peers":peers}));
    control(&f, p, "dir_peer:work:node-3");
    f.send(
        p,
        json!({"op":"test_scroll","id":"directory_scroll","offset":136}),
    );
    assert_eq!(inspect(&f, p)["directory_selected_id"], "work:node-3");
    assert_eq!(
        inspect(&f, p).directory("directory_scroll")["content_y"],
        136
    );

    control(&f, p, "dir_mode:activity");
    assert_eq!(latest(&f, p, "query_directory")["hub"], "");
    choose("work");
    assert_eq!(latest(&f, p, "query_directory")["hub"], "work");
    let item = json!({"hub":"work","signal_id":"thread:one","listener_id":"me","from_user":"bob","from_host_name":"laptop","from_title":"Review","target_harness":"human","target_title":"Me","message":"Ready","created_at":"2030-01-01T00:00:00Z","unread":true,"for_me":true});
    send_fixture(
        &f,
        p,
        json!({"op":"directory","hub":"work","peers":[],"activity_hub":"work","activity_filter":"me","activity_query":"","activity_snapshot":"2:fixture","activity":[item],"activity_total":1,"activity_unread_count":1,"unread_count":12}),
    );
    let scoped = inspect(&f, p);
    assert_eq!(scoped["directory_hub"], "work");
    assert_eq!(scoped["directory_selected_index"], 0);
    assert_eq!(scoped.directory("dir_mode:activity")["text"], "Inbox · 12");
    assert_eq!(
        scoped.directory("directory_summary")["text"],
        "1 message · 1 unread"
    );
    // A legacy snapshot is not authorization to use the protected actions.
    assert_eq!(scoped.directory("activity_list_actions")["enabled"], false);
    send_fixture(
        &f,
        p,
        json!({"op":"directory","hub":"work","peers":[],"activity_hub":"work","activity_filter":"me","activity_query":"","activity_snapshot":"2:fixture","activity":[item],"activity_total":1,"activity_unread_count":1,"activity_bulk":{"version":1,"mark_read_snapshot":"read-fence","clear_history_snapshot":"clear-fence"}}),
    );
    list_command(&f, p, "Mark All Read");
    assert!(
        inspect(&f, p).directory("confirmation_sheet")["informative_text"]
            .as_str()
            .unwrap()
            .contains("1 unread")
    );
    control(&f, p, "confirmation_accept");
    let ack = latest(&f, p, "mark_activity_read");
    assert_eq!(ack["activity_snapshot"], "read-fence");
    assert_eq!(ack["ack_all"], Value::Null);
    assert_eq!(ack["hub"], "work");
    assert_eq!(ack["filter"], "me");
    let stale_action = ack["request_id"].clone();
    assert_eq!(
        inspect(&f, p).directory("activity_list_actions")["enabled"],
        false
    );
    send_ui_fixture(
        &f,
        p,
        json!({"op":"state","ok":true,"committed":true,"source_op":"mark_activity_read","request_id":stale_action}),
    );

    // While confirmation is open, a new page must not expand the captured set.
    list_command(&f, p, "Clear History");
    let confirmation = inspect(&f, p).directory("confirmation_sheet")["informative_text"].clone();
    let description = confirmation.as_str().unwrap();
    for expected in ["work", "For Me", "1 local", "1 unread"] {
        assert!(description.contains(expected), "{description}");
    }
    passive["activity_hub"] = json!("work");
    passive["activity_total"] = json!(2);
    passive["activity_unread_count"] = json!(0);
    passive["activity_snapshot"] = json!("3:fixture");
    passive["activity_bulk"] = json!({"version":1,"clear_history_snapshot":"new-clear-fence"});
    passive["activity"] = json!([item]);
    // An uncorrelated passive projection cannot replace the authorized page.
    send_ui_fixture(&f, p, passive.clone());
    assert_eq!(
        inspect(&f, p).directory("directory_summary")["text"],
        "1 message · 1 unread"
    );
    send_fixture(
        &f,
        p,
        json!({"op":"directory","hub":"work","peers":[],"activity":passive["activity"],"activity_hub":"work","activity_filter":"me","activity_query":"","activity_total":2,"activity_unread_count":0,"activity_snapshot":"3:fixture","activity_bulk":passive["activity_bulk"]}),
    );
    let tracking = inspect(&f, p);
    assert_eq!(
        tracking.directory("directory_summary")["text"],
        "2 messages · 0 unread"
    );
    assert_eq!(
        tracking.directory("confirmation_sheet")["informative_text"],
        confirmation
    );
    control(&f, p, "confirmation_accept");
    let cleared = latest(&f, p, "clear_activity_history_protected");
    assert_eq!(cleared["bulk"], Value::Null);
    assert_eq!(cleared["hub"], "work");
    assert_eq!(cleared["filter"], "me");
    assert_eq!(cleared["query"], "");
    assert_eq!(cleared["activity_snapshot"], "clear-fence");

    control(&f, p, "dir_mode:directory");
    let restored = inspect(&f, p);
    assert_eq!(restored["directory_selected_id"], "work:node-3");
    assert_eq!(restored.directory("directory_scroll")["content_y"], 136);
    f.send(p, json!({"op":"error","source_op":"mark_activity_read","request_id":stale_action,"error":"Stale read receipt"}));
    f.send(p, json!({"op":"error","source_op":"clear_activity_history_protected","request_id":cleared["request_id"],"error":"Stale clear receipt"}));
    assert_eq!(
        inspect(&f, p).directory("directory_warning_label")["hidden"],
        true
    );
    passive["hubs"][1]["enabled"] = json!(false);
    send_ui_fixture(&f, p, passive);
    let reset = inspect(&f, p);
    assert_eq!(reset["directory_hub"], "");
    assert_eq!(reset.directory("directory_hub_picker")["hidden"], true);
    assert_eq!(latest(&f, p, "query_directory")["hub"], "");
}

#[test]
fn directory_2a_composer_binding_validation_delete_guards_facets_and_attachments() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    let mut extra_harness = frame["harnesses"][0].clone();
    extra_harness["id"] = json!("external-app");
    extra_harness["display_name"] = json!("External App");
    frame["harnesses"] = json!([frame["harnesses"][0].clone(), extra_harness]);
    send_ui_fixture(&f, p, frame.clone());
    control(&f, p, "open_directory");

    // 1. Address chip copy-action AX label and DISCONNECTED_RETAINED attachment filtering.
    let mut human_one = peer("alice-one");
    human_one["harness"] = json!("human");
    human_one["user"] = json!("alice");
    human_one["display_address"] = json!("@alice");
    human_one["attachments"] = json!([
        {"channel_id":"dev:active","location":"device","host_id":"h1","display_name":"laptop","availability":"ACTIVE","is_local":false},
        {"channel_id":"dev:stale","location":"device","host_id":"h2","display_name":"desktop","availability":"DISCONNECTED_RETAINED","is_local":true}
    ]);
    let mut human_two = peer("alice-two");
    human_two["scoped_id"] = json!("personal:alice-two");
    human_two["harness"] = json!("human");
    human_two["user"] = json!("alice");
    human_two["display_address"] = json!("@alice");
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[human_one, human_two],"matched_count":2,"online_count":2}),
    );
    let initial = inspect(&f, p);
    assert_eq!(
        initial.directory("copy_dir:personal:alice-one")["accessibility_label"],
        "Copy address"
    );
    let context = initial.directory("dir_meta:personal:alice-one");
    assert!(context["text"]
        .as_str()
        .unwrap()
        .starts_with("@alice · Human · personal · desktop, laptop"));
    assert!(context["text"].as_str().unwrap().ends_with("Schema work"));

    // 2. Removed external App facet resets to "all".
    pick(&f, p, "directory_type_picker", "dir_harness:external-app");
    assert_eq!(inspect(&f, p)["directory_harness"], "external-app");
    frame["harnesses"] = json!([frame["harnesses"][0].clone()]);
    send_ui_fixture(&f, p, frame.clone());
    let reset_facet = inspect(&f, p);
    assert_eq!(reset_facet["directory_harness"], "all");
    assert_eq!(
        reset_facet.directory("directory_type_picker")["selected_id"],
        "dir_harness:all"
    );

    // 3. Composer binds @alice target to stable scoped_id, shares blank validation,
    // and ignores Search Return while Search is focused.
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[human_one,human_two]}),
    );
    f.send(p, json!({"op":"test_directory_key","key":"down"}));
    control(&f, p, "msg_dir:personal:alice-two");
    let opened = inspect(&f, p);
    assert_eq!(opened["composer_target"], "personal:alice-two");
    assert_eq!(
        opened.directory("composer_target")["text"],
        "To: personal: @alice"
    );

    f.send(p, json!({"op":"test_composer_input","value":"   "}));
    control(&f, p, "composer_send");
    let blank_send = inspect(&f, p);
    assert_eq!(
        blank_send.directory("composer_error")["text"],
        "Enter a message to send."
    );
    assert_eq!(f.frames_for(p, "send_signal").count(), 0);

    f.send(
        p,
        json!({"op":"test_composer_input","value":"Ready to send"}),
    );
    f.send(p, json!({"op":"test_focus_field","id":"directory_search"}));
    f.send(
        p,
        json!({"op":"test_directory_key","key":"return","via":"field"}),
    );
    inspect(&f, p);
    assert_eq!(f.frames_for(p, "send_signal").count(), 0);

    f.send(p, json!({"op":"test_focus_field","id":"composer_input"}));
    let resting_height = inspect(&f, p).directory("composer_input")["height"].clone();
    for modifier in ["shift", "option"] {
        f.send(p, json!({"op":"test_key_event","surface":"directory","character":"\r","key_code":36,"modifiers":[modifier]}));
    }
    let multiline = inspect(&f, p);
    assert_eq!(f.frames_for(p, "send_signal").count(), 0);
    let input = multiline.directory("composer_input");
    assert!(
        input["height"].as_f64().unwrap() > resting_height.as_f64().unwrap(),
        "{input}"
    );
    f.send(p, json!({"op":"test_end_editing"}));
    let edited = inspect(&f, p).directory("composer_input");
    assert_eq!(
        edited["text"].as_str().unwrap().matches('\n').count(),
        2,
        "{edited}"
    );
    f.send(
        p,
        json!({"op":"test_composer_input","value":"Ready to send\nSecond line"}),
    );
    f.send(p, json!({"op":"test_focus_field","id":"composer_input"}));
    f.send(
        p,
        json!({"op":"test_directory_key","key":"return","via":"field"}),
    );
    let sent = latest(&f, p, "send_signal");
    assert_eq!(sent["to"], "personal:alice-two");
    assert_eq!(sent["hub"], "personal");
    assert_eq!(sent["message"], "Ready to send\nSecond line");
    f.send(
        p,
        json!({"op":"composer_result","ok":true,"request_id":sent["request_id"]}),
    );

    // 4. Reply binds to from_scoped_id and scopes colon-bearing signal_id for in_reply_to.
    control(&f, p, "dir_mode:activity");
    control(&f, p, "act_filter:all");
    let item = |id: &str, msg: &str| json!({"hub":"work","signal_id":id,"listener_id":"c_human","from_user":"alice","from_host_name":"laptop","from_harness":"human","from_title":"Alice","from_scoped_id":"work:c_alice","from_display_address":"@alice","target_harness":"human","target_title":"You","target_scoped_id":"work:me","message":msg,"created_at":"2030-01-01T00:00:00Z","unread":false,"for_me":true,"can_reply":true});
    send_fixture(
        &f,
        p,
        json!({"op":"directory","peers":[],"activity":[item("thread:source", "Hello"), item("sibling", "Other")],"activity_filter":"all","activity_snapshot":"2:fixture","activity_total":2,"activity_bulk":{"version":1,"clear_history_snapshot":"protected-clear"}}),
    );
    control(&f, p, "activity_row:work:thread:source");
    control(&f, p, "reader_reply:work:thread:source");
    f.send(p, json!({"op":"test_composer_input","value":"Reply body"}));
    control(&f, p, "composer_send");
    let reply = latest(&f, p, "send_signal");
    assert_eq!(reply["to"], "work:c_alice");
    assert_eq!(reply["hub"], "work");
    assert_eq!(reply["in_reply_to"], "work:thread:source");
    f.send(
        p,
        json!({"op":"composer_result","ok":true,"request_id":reply["request_id"]}),
    );

    // 5. Suspend an open composer during confirmation, restore it on Cancel,
    // then preserve an unchanged reader press across a correlated sibling update.
    control(&f, p, "reader_reply:work:thread:source");
    f.send(
        p,
        json!({"op":"test_composer_input","value":"Keep this reply"}),
    );
    assert_eq!(inspect(&f, p).directory("composer_send")["enabled"], true);
    list_command(&f, p, "Clear History");
    let confirming = inspect(&f, p);
    assert_eq!(
        confirming.directory("composer_input")["text"],
        "Keep this reply"
    );
    assert_eq!(confirming.directory("directory_scroll")["hidden"], false);
    control(&f, p, "composer_send");
    control(&f, p, "composer_cancel");
    inspect(&f, p);
    assert_eq!(f.frames_for(p, "send_signal").count(), 2);
    message_command(&f, p, "work:thread:source", "Remove…");
    inspect(&f, p);
    assert_eq!(f.frames_for(p, "clear_activity_history").count(), 0);
    assert_eq!(
        inspect(&f, p).directory("confirmation_cancel")["focused"],
        true
    );
    f.send(p, json!({"op":"test_directory_key","key":"return"}));
    assert!(inspect(&f, p).directory("confirmation_sheet").is_null());
    assert_eq!(
        f.frames_for(p, "clear_activity_history_protected").count(),
        0
    );
    list_command(&f, p, "Clear History");
    f.send(p, json!({"op":"test_directory_key","key":"escape"}));
    let restored = inspect(&f, p);
    assert_eq!(restored.directory("activity_list_actions")["focused"], true);
    assert_eq!(restored.directory("composer_send")["enabled"], true);
    assert_eq!(restored.directory("composer_cancel")["enabled"], true);
    assert_eq!(
        restored.directory("composer_input")["text"],
        "Keep this reply"
    );
    f.send(p, json!({"op":"test_composer_input","value":""}));
    control(&f, p, "composer_cancel");
    control(&f, p, "activity_row:work:thread:source");
    let cancelled = inspect(&f, p);
    assert_eq!(cancelled["composer_open"], false);
    assert_eq!(
        cancelled.directory("reader_actions:work:thread:source")["enabled"],
        true
    );
    assert_eq!(f.frames_for(p, "ack_signals").count(), 0);
    assert_eq!(f.frames_for(p, "clear_activity_history").count(), 0);

    let request = latest(&f, p, "query_directory");
    let mut sibling_update = json!({"op":"directory","peers":[],"activity":[item("thread:source", "Hello"), item("sibling", "Updated sibling")],"activity_filter":"all","activity_snapshot":"2:fixture","activity_total":2});
    for key in ["request_id", "query", "scope", "harness"] {
        sibling_update[key] = request[key].clone();
    }
    f.send(
        p,
        json!({"op":"test_tracked_row_press","id":"reader_copy:work:thread:source","refresh":sibling_update}),
    );
    assert_eq!(inspect(&f, p)["clipboard"], "Hello");
    message_command(&f, p, "work:thread:source", "Remove…");
    assert_eq!(
        latest(&f, p, "clear_activity_history")["signal_id"],
        "thread:source"
    );
}

#[test]
fn inbox_markdown_reader_keeps_raw_copy_and_a_single_reply_editor_across_resizes() {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    f.send(
        p,
        json!({"op":"test_open_panel","mode":"activity","width":736}),
    );
    let cjk = "更新已完成，请检查版本号和会话切换是否正常。\n".repeat(30);
    let raw = format!(
        "**`package@^0.10.0` update and `session_switch` completed**\n\n- **Version**: `0.10.0`\n\n{cjk}End."
    );
    let rows = [("update", "bob", &raw[..]), ("review", "alice", "## Release review"), ("notes", "bob", "- **Checks** passed")]
        .map(|(id, user, body)| json!({"hub":"personal","signal_id":id,"listener_id":"inbox","from_user":user,
            "from_host_name":"laptop","from_harness":"fixture","from_scoped_id":format!("personal:{user}"),"from_display_address":format!("@{user}"),
            "target_harness":"human","target_title":"Inbox","message":body,"created_at":"2030-01-01T00:00:00Z","unread":id == "update","can_reply":true}));
    let page = json!({"op":"directory","peers":[],"activity":rows,"activity_unread_count":1,"activity_snapshot":"3:fixture",
        "activity_bulk":{"version":1,"mark_read_snapshot":"fixture-read","clear_history_snapshot":"fixture-clear"}});
    send_fixture(&f, p, page.clone());
    f.send(p, json!({"op":"test_directory_key","key":"return"}));
    let reading = inspect(&f, p);
    assert_eq!(reading["composer_open"], false);
    control(&f, p, "reader_reply:personal:update");
    let s = inspect(&f, p);
    let reader = s.directory("reader_text");
    assert_eq!(reader["selectable"], true);
    assert_eq!(reader["editable"], false);
    assert_eq!(reader["rich_text"], true);
    assert!(reader["text"].as_str().unwrap().ends_with(&format!(
        "package@^0.10.0 update and session_switch completed\n\n• Version: 0.10.0\n\n{cjk}End."
    )));
    let runs = reader["runs"].as_array().unwrap();
    for (text, mono, bold) in [
        ("package@^0.10.0", true, true),
        ("session_switch", true, true),
        (" update and ", false, true),
        ("Version", false, true),
        ("0.10.0", true, false),
    ] {
        assert!(
            runs.iter()
                .any(|r| r["text"] == text && r["bold"] == bold && r["monospace"] == mono),
            "{text}: {runs:?}"
        );
    }
    for (id, expected) in [
        (
            "update",
            "package@^0.10.0 update and session_switch completed",
        ),
        ("review", "Release review"),
        ("notes", "Checks passed"),
    ] {
        assert_eq!(
            s.directory(&format!("act_msg:personal:{id}"))["text"],
            expected
        );
    }
    assert_eq!(s.directory("act_msg:personal:update")["tooltip"], raw);
    let pane = s.directory("message_reader");
    assert!((0.56..=0.60).contains(&(pane["width"].as_f64().unwrap() / 736.0)));
    assert_eq!(s.directory("directory_composer")["width"], pane["width"]);
    assert_eq!(s.directory("composer_send")["enabled"], true);
    assert_eq!(s.directory("reader_body_scroll")["scroll_required"], true);
    assert!(s.directory("reader_reply:personal:update").is_null());
    assert_eq!(s.directory("act_title:personal:update")["font_size"], 13);
    assert_eq!(s.directory("act_msg:personal:update")["font_size"], 11);
    assert_eq!(s.directory("composer_input")["font_size"], 13);
    assert_eq!(runs[0]["size"], 17);
    for appearance in ["light", "dark"] {
        render_png_as(
            &f,
            p,
            "directory",
            &format!("cito-inbox-reader-{appearance}-736x440.png"),
            Some(appearance),
        );
    }
    super::settlement::input_field_editor(&f, p, "composer_input", "Keep this reply");
    f.send(
        p,
        json!({"op":"test_editor_marked","surface":"directory","value":"Draft"}),
    );
    let editing = inspect(&f, p);
    let editor = &editing["field_editors"][0];
    assert_eq!(editor["can_undo"], true);
    let mut refreshed = page;
    refreshed["activity"][1]["message"] = json!("Review finished");
    send_fixture(&f, p, refreshed.clone());
    for (width, height, style) in [
        (480, 420, "legacy"),
        (720, 440, "overlay"),
        (1024, 560, "legacy"),
        (736, 440, "overlay"),
    ] {
        f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
        f.send(
            p,
            json!({"op":"test_resize_panel","width":width,"height":height}),
        );
        let resized = inspect(&f, p);
        assert_eq!(resized.directory("directory_scroll")["hidden"], width < 720);
        assert_eq!(resized.directory("reader_back")["hidden"], width >= 720);
        assert_eq!(resized.directory("message_reader")["hidden"], false);
        assert_eq!(
            resized.directory("reader_text")["instance"],
            reader["instance"]
        );
        for key in [
            "id",
            "instance",
            "marked",
            "attached",
            "can_undo",
            "selection_location",
            "selection_length",
        ] {
            assert_eq!(
                resized["field_editors"][0][key], editor[key],
                "{width} × {height}, {style}, {key}"
            );
        }
        assert_eq!(
            resized.directory("composer_input")["instance"],
            editing.directory("composer_input")["instance"]
        );
        let compose = resized.directory("directory_composer");
        let destination = resized.directory("composer_destination");
        let input = resized.directory("composer_input");
        let send = resized.directory("composer_send");
        let n = |node: &Value, key: &str| node[key].as_f64().unwrap();
        assert!(n(&destination, "y") >= n(&input, "y") + n(&input, "height") + 8.0);
        assert!(n(&send, "x") + n(&send, "width") <= n(&compose, "width"));
        assert!(n(&resized.directory("reader_body_scroll"), "height") > 0.0);
        assert_eq!(resized["composer_reply_signal_id"], "update");
        assert!(resized.directory("reader_reply:personal:update").is_null());
    }
    f.send(p, json!({"op":"test_cancel_marked"}));
    assert_eq!(
        inspect(&f, p).directory("composer_input")["text"],
        "Keep this reply"
    );
    f.send(p, json!({"op":"test_composer_input","value":""}));
    control(&f, p, "composer_cancel");
    assert_eq!(
        inspect(&f, p).directory("reader_reply:personal:update")["enabled"],
        true
    );
    f.send(p, json!({"op":"test_focus_field","id":"reader_text"}));
    f.send(
        p,
        json!({"op":"test_scroll","id":"reader_body_scroll","offset":100}),
    );
    let selected = inspect(&f, p);
    assert!(
        selected.directory("reader_body_scroll")["content_y"]
            .as_f64()
            .unwrap()
            > 0.0
    );
    refreshed["activity"][1]["message"] = json!("Review approved");
    send_fixture(&f, p, refreshed);
    control(&f, p, "reader_copy:personal:update");
    let copied = inspect(&f, p);
    assert_eq!(copied["clipboard"], raw);
    assert_eq!(
        copied.directory("reader_text")["selection_length"],
        reader["text"].as_str().unwrap().encode_utf16().count()
    );
    assert_eq!(
        copied.directory("reader_body_scroll")["content_y"],
        selected.directory("reader_body_scroll")["content_y"]
    );
    message_command(&f, p, "personal:update", "Details…");
    assert!(inspect(&f, p).directory("details_text")["text"]
        .as_str()
        .unwrap()
        .ends_with(&raw));
}

#[derive(Clone, Copy)]
enum MarkdownCases {
    Links,
    LiteralSpans,
    BlockBoundaries,
}

#[test]
fn inbox_markdown_blocks_and_links_are_selectable_and_inert() {
    check_inbox_markdown_cases(MarkdownCases::Links);
}

#[test]
fn inbox_markdown_literal_spans_and_inline_fallbacks_are_selectable_and_inert() {
    check_inbox_markdown_cases(MarkdownCases::LiteralSpans);
}

#[test]
fn inbox_markdown_block_boundaries_and_literal_fallbacks_are_selectable_and_inert() {
    check_inbox_markdown_cases(MarkdownCases::BlockBoundaries);
}

fn check_inbox_markdown_cases(cases: MarkdownCases) {
    let (f, p) = ui_fixture();
    send_ui_fixture(&f, p, state());
    control(&f, p, "open_activity");
    let show = |message: &str| {
        send_fixture(
            &f,
            p,
            json!({"op":"directory","peers":[],"activity":[{"hub":"personal","signal_id":"one","listener_id":"inbox","from_user":"alice","from_host_name":"desktop","from_scoped_id":"personal:sender","can_reply":true,"target_harness":"human","target_title":"Inbox","message":message,"created_at":"2030-01-01T00:00:00Z","unread":true}],"activity_unread_count":1}),
        );
        inspect(&f, p).directory("reader_text")
    };
    let check_body = |source: &str, rendered: &str| {
        let body = show(source);
        let (_, text) = body["text"].as_str().unwrap().split_once("\n\n").unwrap();
        assert_eq!(text, rendered, "{source:?}");
        assert!(body["runs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|run| run["attachment"] == false));
        control(&f, p, "reader_copy:personal:one");
        assert_eq!(inspect(&f, p)["clipboard"], source);
        message_command(&f, p, "personal:one", "Details…");
        assert!(inspect(&f, p).directory("details_text")["text"]
            .as_str()
            .unwrap()
            .ends_with(&format!("\nOriginal message:\n{source}")));
        control(&f, p, "details_done");
        body
    };
    let check_inert = |source: &str, rendered: &str| {
        let body = check_body(source, rendered);
        assert!(body["runs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["link"] == ""));
        body
    };
    let url = "https://id.example.com/x";
    let check_tail = |source: &str, rendered: &str, label: &str, target: &str| {
        let body = check_body(source, rendered);
        let runs = body["runs"].as_array().unwrap();
        let linked: String = runs
            .iter()
            .filter(|r| r["link"] != "")
            .map(|r| {
                assert_eq!(r["link"], target, "{source:?}");
                assert_eq!(r["size"], 16);
                assert_eq!(r["bold"], false);
                assert_eq!(r["monospace"], false);
                r["text"].as_str().unwrap()
            })
            .collect();
        assert_eq!(linked, label, "{source:?}");
        assert_eq!(
            inspect(&f, p).directory("act_msg:personal:one")["text"],
            rendered.lines().next().unwrap().trim(),
            "{source:?}"
        );
        body
    };
    match cases {
        MarkdownCases::Links => {
            let check_link = |source: &str, label: &str, suffix: &str| {
                check_tail(source, &format!("{label}\n\n⸻{suffix}"), label, url);
            };
            let docs = format!("[Docs]({url})");
            let image = format!("![alt]({url})");
            let check_followed =
                |source: &str, rendered: &str, excerpt: &str, label: &str, bold: &str| {
                    let body = check_body(source, rendered);
                    let runs = body["runs"].as_array().unwrap();
                    let links: Vec<_> = runs.iter().filter(|r| r["link"] != "").collect();
                    assert_eq!(links.len(), usize::from(!label.is_empty()), "{source:?}");
                    if let Some(link) = links.first() {
                        assert_eq!(link["link"], url);
                        assert_eq!(link["text"], label);
                        assert_eq!(link["bold"], source.contains("**[Docs]"));
                    }
                    assert!(runs.iter().any(|r| r["text"] == bold && r["bold"] == true));
                    if source.contains("`code`") {
                        assert!(runs
                            .iter()
                            .any(|r| r["text"] == "code" && r["monospace"] == true));
                    }
                    assert_eq!(
                        inspect(&f, p).directory("act_msg:personal:one")["text"],
                        excerpt
                    );
                };
            let raw = "Ordinary first line\nsoft  \nhard\n\n# Heading\n\n3. first\n4. second\n\n> quoted\n\n```swift\nlet token = `x`\n  **literal**\n```\n\n    indented\n    again\n\n[docs](https://id.example.com) [file](file:///tmp/example) [custom](example:open) [script](javascript:void(0))";
            let body = show(raw);
            let actual = body["text"].as_str().unwrap();
            assert!(actual.ends_with("Ordinary first line\nsoft\nhard\n\nHeading\n\n3. first\n4. second\n\n▎ quoted\n\nlet token = `x`\n  **literal**\n\nindented\nagain\n\ndocs file custom script"),"{actual}");
            let runs = body["runs"].as_array().unwrap();
            let style = |part: &str| {
                runs.iter()
                    .find(|r| r["text"].as_str().unwrap().contains(part))
                    .unwrap()
            };
            assert_eq!(style("Ordinary")["size"], 16);
            assert!(style("Heading")["size"].as_f64().unwrap() > 16.0);
            let question = show("## Ready for review?\n\nPlease check the notes.");
            let typography = question["runs"].as_array().unwrap();
            assert_eq!(typography[0]["size"], 17);
            for (text, size) in [("Ready for review?", 20), ("Please check the notes.", 16)] {
                assert!(typography
                    .iter()
                    .any(|run| run["text"] == text && run["size"] == size));
            }
            assert_eq!(style("**literal**")["monospace"], true);
            assert_eq!(style("indented")["monospace"], true);
            assert_eq!(style("docs")["link"], "https://id.example.com");
            assert_eq!(runs.iter().filter(|r| r["link"] != "").count(), 1);
            assert!(runs.iter().all(|r| r["attachment"] == false));
            let alternate = show(
                "Heading\n=======\n\nLine one\\\nLine two\n\n- item\n  - nested\n\n> first\n>\n> second",
            );
            assert!(
                alternate["text"].as_str().unwrap().ends_with(
                    "Heading\n\nLine one\nLine two\n\n• item\n  • nested\n\n▎ first\n\n▎ second"
                ),
                "{alternate}"
            );
            for message in [
                "**unterminated [text](link",
                "  plain\n  whitespace\n",
                "```swift\nline\nnot closed ```",
                "```swift\nline\n```not-a-close",
                "````swift\nline\n```",
                "~~~swift\nline\n```",
                "```swift\nline\n    ```",
                "```swift\nlet x = **unfinished**",
                "[reference]: https://id.example.com\n\nKeep this",
                "x\0y",
                "a_b #dead <plain> 👩‍💻",
            ] {
                let literal = show(message);
                assert!(
                    literal["text"].as_str().unwrap().ends_with(message),
                    "{literal}"
                );
                control(&f, p, "reader_copy:personal:one");
                let snapshot = inspect(&f, p);
                assert_eq!(snapshot["clipboard"], message);
                assert_eq!(
                    snapshot.directory("act_msg:personal:one")["text"],
                    message.lines().next().unwrap().trim()
                );
            }
            for (prefix, continuation, marker, rule) in [
                ("", "", "", "\n\n***"),
                ("> ", "> ", "▎ ", "\n>\n> ***"),
                ("- ", "  ", "• ", "\n\n  ***"),
            ] {
                check_followed(
                    &format!("{prefix}Line\\\n{continuation}{docs} **after**{rule}"),
                    &format!("{marker}Line\nDocs after\n\n⸻"),
                    "Line",
                    "Docs",
                    "after",
                );
                check_followed(
                    &format!("{prefix}{url} **now**{rule}"),
                    &format!("{marker}{url} now\n\n⸻"),
                    &format!("{url} now"),
                    url,
                    "now",
                );
            }
            for (token, visible, label) in [
                (format!("**{docs}**"), "Docs".into(), "Docs"),
                (format!("`code` {docs}"), "code Docs".into(), "Docs"),
                (
                    format!("``one\ntwo`` `code` {docs}"),
                    "one two code Docs".into(),
                    "Docs",
                ),
                (
                    format!("<span\n a='x'>`code`</span> {docs}"),
                    "<span\n a='x'>code</span> Docs".into(),
                    "Docs",
                ),
                (format!("<{url}>"), url.into(), url),
                (image.clone(), image.clone(), ""),
                (format!("Before {image}"), format!("Before {image}"), ""),
            ] {
                check_followed(
                    &format!("Line\\\n{token} **after**"),
                    &format!("Line\n{visible} after"),
                    "Line",
                    label,
                    "after",
                );
            }
            check_followed(
                &format!("Line  \n{docs} **after**"),
                "Line\nDocs after",
                "Line",
                "Docs",
                "after",
            );
            for text in [format!("Go to {url}"), format!("({url})")] {
                check_followed(
                    &format!("{text} **now**\n\n***"),
                    &format!("{text} now\n\n⸻"),
                    &format!("{text} now"),
                    url,
                    "now",
                );
            }
            check_tail(
                &format!("Line1\\\nLine2\\\n{docs}"),
                "Line1\nLine2\nDocs",
                "Docs",
                url,
            );
            check_link(&format!("{url}\n\n***"), url, "");
            for separator in ["\n", "\n\n"] {
                let first = "https://id.example.com/1";
                let second = "https://id.example.com/2";
                let pair = format!("{first}{separator}{second}");
                let body = check_body(&format!("{pair}\n\n***"), &format!("{pair}\n\n⸻"));
                let links: Vec<_> = body["runs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|r| r["link"] != "")
                    .map(|r| {
                        assert_eq!(r["text"], r["link"]);
                        r["link"].as_str().unwrap()
                    })
                    .collect();
                assert_eq!(links, [first, second]);
                assert_eq!(
                    inspect(&f, p).directory("act_msg:personal:one")["text"],
                    first
                );
            }
            for source in [
                format!("Line\\\n[Docs]({url} \"a\n    ---\nb\") **after**\n\n***"),
                format!("[{url}]({url} \"a\n    ---\nb\") after"),
                format!("[\n{url}\n]({url})\n\n***"),
                format!("[\n{url}]({url})\n\n***"),
                format!("[ref]: {url}\n\n{url}\n\n***"),
            ] {
                check_tail(&source, &source, "", "");
            }
            check_tail("See []()\n\n***", "See []()\n\n⸻", "", "");
            check_tail(
                &format!("{docs} `[]()` <span title=\"[]\">body</span> <!--cito-fence-->\n\n***"),
                "Docs []() <span title=\"[]\">body</span> <!--cito-fence-->\n\n⸻",
                "Docs",
                url,
            );
            for (token, text, label) in [(&docs, "Docs", "Docs"), (&image, image.as_str(), "")] {
                for foreign in ["<span title=\"[draft](\">body</span>", "then [draft]("] {
                    for (raw, visible) in [
                        (format!("{token} {foreign}"), format!("{text} {foreign}")),
                        (format!("{foreign} {token}"), format!("{foreign} {text}")),
                    ] {
                        check_tail(
                            &format!("{raw}\n\n***"),
                            &format!("{visible}\n\n⸻"),
                            label,
                            url,
                        );
                    }
                }
                check_tail(
                    &format!("{token} <!-- [draft]( -->\n\n***"),
                    &format!("{text} <!-- [draft]( -->\n\n⸻"),
                    label,
                    url,
                );
            }
            for (source, rendered, code) in [
                (
                    format!("{docs} `[draft](\n`"),
                    "Docs [draft]( ",
                    "[draft]( ",
                ),
                (
                    format!("`[draft](\n[inner](` {docs}"),
                    "[draft]( [inner]( Docs",
                    "[draft]( [inner](",
                ),
                (
                    format!("``[draft](\n`` {docs}"),
                    "[draft](  Docs",
                    "[draft]( ",
                ),
                (format!("``ab\ncd`` `xyz` {docs}"), "ab cd xyz Docs", "xyz"),
            ] {
                let body = check_tail(
                    &format!("{source}\n\n***"),
                    &format!("{rendered}\n\n⸻"),
                    "Docs",
                    url,
                );
                assert!(body["runs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|r| r["text"] == code && r["monospace"] == true && r["link"] == ""));
            }
            let unicode = format!("{url}/a\u{00a0}b");
            let encoded = format!("{url}/a%C2%A0b");
            for (raw, label) in [
                (format!("[Docs]({unicode})"), "Docs"),
                (format!("[Docs](<{unicode}>)"), "Docs"),
                (format!("<{unicode}>"), unicode.as_str()),
            ] {
                check_tail(
                    &format!("{raw}\n\n***"),
                    &format!("{label}\n\n⸻"),
                    label,
                    &encoded,
                );
            }
            for raw in [
                format!("![alt]({unicode})"),
                format!("![]({unicode})"),
                format!("[]({url})"),
                format!("\\![]({url})"),
                format!("See []({url})"),
                format!("{docs}[]({url})"),
            ] {
                check_tail(&format!("{raw}\n\n***"), &format!("{raw}\n\n⸻"), "", "");
            }
            for raw in [
                format!("[Docs]({unicode} \"a\n    ---\nb\")"),
                format!("See []({url} \"a\n    ---\nb\")"),
                format!("{docs}[]({url} \"a\n    ---\nb\")"),
            ] {
                let source = format!("{raw}\n\n***");
                check_tail(&source, &source, "", "");
            }
            for (label, rendered) in [
                ("`code`", "code"),
                ("*a* `b` plain", "a b plain"),
                ("plain `code`", "plain code"),
                ("unmatched `", "unmatched `"),
                ("`a]b`", "a]b"),
                ("``a`](`b``", "a`](`b"),
                ("multi\nline", "multiline"),
                ("multi\n    ***\nline", "multi***line"),
            ] {
                check_link(&format!("[{label}]({url})\n\n***"), rendered, "");
            }
            check_link(&format!("[Read]({url} (a < b))\n\n***"), "Read", "");
            for reference in ["release < draft", "a \"b\" 'c'", "a \"draft", "a 'draft"] {
                let suffix = format!("\n\n[{reference}]: {url}");
                check_link(
                    &format!("[Read][{reference}]\n\n***{suffix}"),
                    "Read",
                    &suffix,
                );
                let image = format!("![][{reference}]");
                check_inert(
                    &format!("{image}\n\n***{suffix}"),
                    &format!("{image}\n\n⸻{suffix}"),
                );
                assert_eq!(
                    inspect(&f, p).directory("act_msg:personal:one")["text"],
                    image
                );
            }
        }
        MarkdownCases::LiteralSpans => {
            let docs = format!("[Docs]({url})");
            for (source, rendered) in [
                ("A `code\nline 2` B\n\nNext", "A code line 2 B\n\nNext"),
                (
                    "Hello <span\nclass='x'>world</span>\n\nNext",
                    "Hello <span\nclass='x'>world</span>\n\nNext",
                ),
                (
                    "Hello <!-- line 1\nline 2 --> world",
                    "Hello <!-- line 1\nline 2 --> world",
                ),
                (
                    "A ``x\n`\ny`` `<img>`\r\nB\n\n## Next",
                    "A x ` y <img>\nB\n\nNext",
                ),
                (
                    "A <span\n class='x'>`one\ntwo`</span>\n\n**Next**",
                    "A <span\n class='x'>one two</span>\n\nNext",
                ),
                (
                    "Intro\n  A `one\n two` B\n\n## Next",
                    "Intro\nA one two B\n\nNext",
                ),
                (
                    "A `one\ntwo` ![diagram](https://id.example.com/image)",
                    "A `one\ntwo` ![diagram](https://id.example.com/image)",
                ),
            ] {
                check_inert(source, rendered);
            }
            for (source, rendered, title, size) in [
                (
                    "> Chapter\n> ---\n>\n> ***",
                    "▎ Chapter\n\n⸻",
                    "Chapter",
                    20,
                ),
                (
                    "> Chapter\n> ---\n>\n> Next",
                    "▎ Chapter\n\n▎ Next",
                    "Chapter",
                    20,
                ),
                (
                    "> > Chapter\n> > ===\n>\n> ---",
                    "▎ Chapter\n\n⸻",
                    "Chapter",
                    21,
                ),
                (
                    "- > Chapter\n  > ---\n\n  ***",
                    "▎ • Chapter\n\n⸻",
                    "Chapter",
                    20,
                ),
                (
                    "**Bold** Chapter\n---\n---\n\nNext",
                    "Bold Chapter\n⸻\n\nNext",
                    "Bold Chapter",
                    20,
                ),
                (
                    "Issue #1 *Note*\n---\n\n***",
                    "Issue #1 Note\n\n⸻",
                    "Issue #1 Note",
                    20,
                ),
                ("## A *note*\n---", "A note\n⸻", "A note", 20),
                (">\t*#tag*\n> ---\n>\n> ***", "▎ #tag\n\n⸻", "#tag", 20),
            ] {
                let body = check_inert(source, rendered);
                let runs = body["runs"].as_array().unwrap();
                let heading: String = runs
                    .iter()
                    .filter(|r| r["size"] == size && r["bold"] == true)
                    .map(|r| r["text"].as_str().unwrap())
                    .collect();
                assert_eq!(heading, title, "{source:?}");
                if rendered.ends_with("Next") {
                    let next = runs.last().unwrap();
                    assert!(next["text"].as_str().unwrap().ends_with("Next"), "{runs:?}");
                    assert_eq!(next["size"], 16);
                    assert_eq!(next["bold"], false);
                }
                assert_eq!(
                    inspect(&f, p).directory("act_msg:personal:one")["text"],
                    title
                );
            }
            // Without a proven paragraph extent, keep the entire gap literal rather
            // than guessing which marker belongs to the positionless rule.
            let check_literal_lines = |body: &Value, text: &str| {
                let runs = body["runs"].as_array().unwrap();
                for line in text.lines().filter(|line| !line.is_empty()) {
                    assert!(
                        runs.iter().any(|r| r["text"].as_str().unwrap() == line
                            && r["size"] == 16
                            && r["bold"] == false
                            && r["monospace"] == false),
                        "{text:?}: {runs:?}"
                    );
                }
            };
            let check_gap = |heading: &str, literal: &str, rule: &str| {
                let body = check_inert(
                    &format!("# {heading}\n\n{literal}\n\n{rule}\n\n**Next**"),
                    &format!("{heading}\n\n{literal}\n\n{rule}\n\nNext"),
                );
                check_literal_lines(&body, literal);
                for (part, size) in [(heading, 21), ("Next", 16)] {
                    assert!(body["runs"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|r| r["text"] == part && r["size"] == size && r["bold"] == true));
                }
                assert_eq!(
                    inspect(&f, p).directory("act_msg:personal:one")["text"],
                    heading
                );
            };
            let other = "https://id.example.com/y";
            for label in ["[Docs]", "![alt]", "[*Docs* **label**]"] {
                for follower in ["after", "**after**", "<span>after</span>"] {
                    check_gap(
                        "Heading",
                        &format!("{label}({url} \"a\n    ---\nb\") {follower}"),
                        "***",
                    );
                }
            }
            check_gap(
                "Heading",
                &format!("{docs} [Other]({other} \"a\n    ---\nb\") after"),
                "***",
            );
            check_tail(
                &format!("# Heading\n\n[Docs]({url} \"a\") after\n\n***\n\n**Next**"),
                "Heading\n\nDocs after\n\n⸻\n\nNext",
                "Docs",
                url,
            );
            check_tail(
                &format!("{docs}[Other]({url}) after\n\n***"),
                "DocsOther after\n\n⸻",
                "DocsOther",
                url,
            );
            let pair = check_body(
                &format!("{docs} [Other]({other})\n\n***"),
                "Docs Other\n\n⸻",
            );
            let links: Vec<_> = pair["runs"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["link"] != "")
                .map(|r| (r["text"].as_str().unwrap(), r["link"].as_str().unwrap()))
                .collect();
            assert_eq!(links, [("Docs", url), ("Other", other)]);
            check_gap("H", "[\n    ***\n](https://id.example.com/x)", "***");
            check_gap(
                "H",
                "Intro\n\t<!-- line 1\nline 2 -->\n![](https://id.example.com/x)",
                "***",
            );
            check_gap("Heading", "![\n    ***\n](https://id.example.com/x)", "***");
            check_gap(
                "Heading",
                &format!("\\![\n]({url} \"a\n    ---\nb\")"),
                "***",
            );
            for marker in ["---", "***", "___"] {
                for (literal, separator) in [
                    (format!("[\n]({url} \"a\n    {marker}\nb\")"), "\n\n"),
                    (format!("[ref]: {url} \"a\n    {marker}\nb\""), "\n\n"),
                    (
                        format!("- [\n  ]({url} \"a\n      {marker}\n  b\")"),
                        "\n\n  ",
                    ),
                    (
                        format!("> [\n> ]({url} \"a\n>     {marker}\n> b\")"),
                        "\n>\n> ",
                    ),
                ] {
                    let body = check_tail(
                        &format!("# Heading\n\n{literal}{separator}***\n\n**Next**"),
                        &format!("Heading\n\n{literal}\n\n⸻\n\nNext"),
                        "",
                        "",
                    );
                    check_literal_lines(&body, &literal);
                    for (part, size) in [("Heading", 21), ("Next", 16)] {
                        assert!(body["runs"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|r| r["text"] == part && r["size"] == size && r["bold"] == true));
                    }
                }
            }
            for rule in ["***", "---", "___"] {
                let unresolved = format!("![\n]({url} \"a\n    {rule}\nb\")");
                check_gap("Heading", &format!("![](x)\n\n{unresolved}"), rule);
                check_gap("Heading", &format!("{unresolved}\n\n![](x)"), rule);
            }
            // Bounded literal headings own their underline. An unresolved image or
            // multiline tail instead keeps the whole gap (including the rule) raw.
            for (source, rendered) in [
                (
                    "> ![alt](https://id.example.com/x)\n> ---\n>\n> ***",
                    "> ![alt](https://id.example.com/x)\n> ---\n\n⸻",
                ),
                (
                    "- ![alt](https://id.example.com/x)\n  ---\n\n  ***",
                    "- ![alt](https://id.example.com/x)\n  ---\n\n⸻",
                ),
                (
                    "Intro `a\nb` ![alt](https://id.example.com/x)\n---\n\n***",
                    "Intro `a\nb` ![alt](https://id.example.com/x)\n---\n\n⸻",
                ),
                (
                    "# ![alt](https://id.example.com/x)\n\n***",
                    "# ![alt](https://id.example.com/x)\n\n⸻",
                ),
                ("![](x)\n\n![](y)\n\n***", "![](x)\n\n![](y)\n\n⸻"),
                (
                    "![](https://id.example.com/x)\n\n***",
                    "![](https://id.example.com/x)\n\n⸻",
                ),
                (
                    "![](<https://id.example.com/(x> \"a ) b\")\n\n***",
                    "![](<https://id.example.com/(x> \"a ) b\")\n\n⸻",
                ),
            ] {
                check_literal_lines(&check_inert(source, rendered), rendered);
                assert_eq!(
                    inspect(&f, p).directory("act_msg:personal:one")["text"],
                    rendered.lines().next().unwrap()
                );
            }
            for source in [
                "![](https://id.example.com/x)\n---\n\n***",
                "[link](https://id.example.com/x \"a\n    ***\nb\")\n\n***",
                "[`code`](https://id.example.com/1) [`code`](https://id.example.com/2 \"a\n    ***\nb\")\n\n***",
                "![alt](https://id.example.com/x \"a\n    ***\nb\")\n\n***",
                "![](https://id.example.com/x \"a\n    ***\nb\")\n\n***",
                "| ![](https://id.example.com/x) |\n| --- |\n\n***",
                "[link][one\n    ***\ntwo]\n\n***\n\n[one *** two]: https://id.example.com/x",
                "- a\n\t[link](x) [link](https://id.example.com/x 'a )\n      ***\n  b')\n\n  ***",
                "![](x)\n\n![](https://id.example.com/x\\) \"a\n    ***\nb\")\n\n***",
            ] {
                check_literal_lines(&check_inert(source, source), source);
                assert_eq!(
                    inspect(&f, p).directory("act_msg:personal:one")["text"],
                    source.lines().next().unwrap()
                );
            }
        }
        MarkdownCases::BlockBoundaries => {
            let deep_rule = format!("{}***", "- ".repeat(36));
            for (literal, expected, rule) in [
                (
                    "A `one\ntwo` ![diagram](https://id.example.com/image)",
                    None,
                    false,
                ),
                (
                    "A <span\nclass='x'>text</span> ![diagram](https://id.example.com/image)",
                    None,
                    false,
                ),
                ("Intro\n\t<!-- line 1\nline 2 -->", None, false),
                (
                    "Intro\n\t<!-- line 1\nline 2 --> ![diagram](https://id.example.com/image)",
                    None,
                    false,
                ),
                (
                    "A `one\n    ***\ntwo` ![diagram](https://id.example.com/image)",
                    None,
                    true,
                ),
                ("Intro\n\t<!-- line 1\n    ***\nline 2 -->", None, true),
                ("Intro\n\t<!-- line 1\nline 2 -->\n    ***", None, true),
                ("Intro\n\t<!-- line 1\nline 2 -->\n    ---", None, true),
                ("Intro\n\t<!-- line 1\nline 2 -->\n    ___", None, true),
                (
                    "Intro\n\t<!-- line 1\nline 2 -->\n\t***\ntrailing text",
                    None,
                    true,
                ),
                (
                    "Intro\n\t<!-- line 1\nline 2 --> `code`\n    ***",
                    None,
                    true,
                ),
                (
                    "A `one\ntwo` ![diagram](https://id.example.com/image)\n    ***",
                    None,
                    true,
                ),
                ("![](https://id.example.com/x)", None, true),
                ("![alt](https://id.example.com/x)\n---", None, true),
                (">\t***", Some("⸻"), true),
                (">  \t***", Some("⸻"), true),
                (">>\t***", Some("⸻"), true),
                (">   \t***", Some("▎   ***"), true),
                (">     ***", Some("▎ ***"), true),
                (">\t\t***", Some("▎   ***"), true),
                ("- ***", Some("⸻"), true),
                ("* ---", Some("⸻"), true),
                ("1. ***", Some("⸻"), true),
                ("1.  item\n\n    ***", Some("1. item\n\n⸻"), true),
                ("- >\t***", Some("⸻"), true),
                ("-\titem\n\n\t***", Some("• item\n\n⸻"), true),
                ("-\n- ***", Some("-\n⸻"), true),
                ("-\n  ***", Some("-\n⸻"), true),
                ("-\n\n     ***", Some("-\n\n ***"), true),
                ("-\n\n  - ---", Some("-\n\n⸻"), true),
                (
                    "-\n\n  - item\n\n       ***",
                    Some("-\n\n• item\n\n⸻"),
                    true,
                ),
                (
                    "1.\n\n   2. item\n\n         ***",
                    Some("1.\n\n2. item\n\n⸻"),
                    true,
                ),
                ("-\n\n  - ***", Some("-\n\n⸻"), true),
                ("-\n\n  - ***\n\n     ***", Some("-\n\n⸻\n\n⸻"), true),
                ("1.\n\n   2. ***", Some("1.\n\n⸻"), true),
                ("> -\n>\n>   - ***", Some("> -\n\n⸻"), true),
                ("1. **Next**\n2. ***", Some("1. Next\n⸻"), true),
                ("1. first\n1. ***", Some("1. first\n⸻"), true),
                ("1) first\n7) _ _ _", Some("1. first\n⸻"), true),
                (deep_rule.as_str(), Some("⸻"), true),
                (
                    "- [ref]: https://id.example.com\n  - * * *",
                    Some("- [ref]: https://id.example.com\n⸻"),
                    true,
                ),
                ("-\t\n  ***", Some("-\t\n⸻"), true),
                (
                    "1) [ref]: https://id.example.com\n2) ***\n\n      ___",
                    Some("1) [ref]: https://id.example.com\n⸻\n\n⸻"),
                    true,
                ),
                (
                    "- - [ref]: https://id.example.com\n- [other]: https://id.example.com\n    - ***",
                    Some("- - [ref]: https://id.example.com\n- [other]: https://id.example.com\n⸻"),
                    true,
                ),
                (
                    "- [ref]: https://id.example.com\n- ***",
                    Some("- [ref]: https://id.example.com\n⸻"),
                    true,
                ),
                (
                    "> - [ref]: https://id.example.com\n> - ***",
                    Some("> - [ref]: https://id.example.com\n⸻"),
                    true,
                ),
                (
                    "- [ref]: https://id.example.com\n1. ***",
                    Some("- [ref]: https://id.example.com\n⸻"),
                    true,
                ),
                (
                    "- [ref]: https://id.example.com\n\n  paragraph\n\n     ***",
                    Some("- [ref]: https://id.example.com\n\n• paragraph\n\n⸻"),
                    true,
                ),
                (
                    "- [ref]: https://id.example.com\n\n     ***",
                    Some("- [ref]: https://id.example.com\n\n⸻"),
                    true,
                ),
                (
                    "- [ref]: https://id.example.com\n-   [other]: https://id.example.com\n\n       ***",
                    Some("- [ref]: https://id.example.com\n-   [other]: https://id.example.com\n\n⸻"),
                    true,
                ),
            ] {
                let (suffix, rendered) = if rule {
                    ("***\n\n**Next**", "⸻\n\nNext")
                } else {
                    ("**Next** `code`", "Next code")
                };
                let source = format!("# Heading\n\n{literal}\n\n{suffix}");
                let text = expected.unwrap_or(literal);
                let body = check_inert(&source, &format!("Heading\n\n{text}\n\n{rendered}"));
                let runs = body["runs"].as_array().unwrap();
                if expected.is_some_and(|text| text.ends_with("***")) {
                    assert!(runs
                        .iter()
                        .any(|r| r["monospace"] == true && r["text"].as_str().unwrap().trim() == "***"));
                }
                if expected.is_none() {
                    for line in literal.lines().filter(|line| !line.trim().is_empty()) {
                        assert!(
                            runs.iter()
                                .any(|r| r["text"].as_str().unwrap().contains(line)
                                    && r["monospace"] == false
                                    && r["bold"] == false
                                    && r["size"] == 16),
                            "{line:?}: {runs:?}"
                        );
                    }
                }
                for (part, size, bold, monospace) in [
                    ("Heading", 21, true, false),
                    ("Next", 16, true, false),
                    ("code", 15, false, true),
                ] {
                    if rule && part == "code" {
                        continue;
                    }
                    let run = runs.iter().find(|r| r["text"] == part).unwrap();
                    assert_eq!(run["size"], size);
                    assert_eq!(run["bold"], bold);
                    assert_eq!(run["monospace"], monospace);
                }
                assert_eq!(
                    inspect(&f, p).directory("act_msg:personal:one")["text"],
                    "Heading"
                );
            }
            let mixed = "**Title** <placeholder> *emphasis* ~~deleted~~\n\n---\n\n| A | B |\n| --- | --- |\n| **literal** | value |\n\n[1]: https://id.example.com\n\n<div>\n**raw HTML**\n</div>\n\n![diagram](https://id.example.com/image)\n\n**Before** ![diagram](https://id.example.com/image) **After**\n\n## Next\n\n[Docs][1]\n\n~~~swift\n**unfinished**";
            let body = show(mixed);
            let rendered = "Title <placeholder> emphasis deleted\n\n⸻\n\n| A | B |\n| --- | --- |\n| **literal** | value |\n\n[1]: https://id.example.com\n\n<div>\n**raw HTML**\n</div>\n\n![diagram](https://id.example.com/image)\n\nBefore ![diagram](https://id.example.com/image) After\n\nNext\n\nDocs\n\n~~~swift\n**unfinished**";
            assert!(body["text"].as_str().unwrap().ends_with(rendered), "{body}");
            let runs = body["runs"].as_array().unwrap();
            assert!(runs.iter().all(|r| r["attachment"] == false));
            for bold in ["Title", "Before", "After", "Next"] {
                assert!(
                    runs.iter().any(|r| r["text"] == bold && r["bold"] == true),
                    "{bold}: {runs:?}"
                );
            }
            assert!(runs
                .iter()
                .any(|r| r["text"] == "Docs" && r["link"] == "https://id.example.com"));
            assert_eq!(runs.iter().filter(|r| r["link"] != "").count(), 1);
            control(&f, p, "reader_copy:personal:one");
            assert_eq!(inspect(&f, p)["clipboard"], mixed);
            message_command(&f, p, "personal:one", "Details…");
            assert!(inspect(&f, p).directory("details_text")["text"]
                .as_str()
                .unwrap()
                .ends_with(mixed));
            control(&f, p, "details_done");

            for (source, excerpt) in [
                ("3. **First**\n4. Next", "First"),
                ("- **First** <placeholder>\n- Next", "First <placeholder>"),
                (
                    "[1]: https://id.example.com\n\n**Next**",
                    "[1]: https://id.example.com",
                ),
                (
                    "| A | B |\n| --- | --- |\n| C | D |\n\n**Next**",
                    "| A | B |",
                ),
                ("> quoted `word`", "quoted word"),
                (">\t***", "⸻"),
                ("1. ***", "⸻"),
                ("```swift\nfirst()\nsecond()\n```", "first()"),
                ("    **code**\n    next", "**code**"),
                ("    ```\n    literal", "```"),
                ("[Docs](https://id.example.com)", "Docs"),
            ] {
                show(source);
                assert_eq!(
                    inspect(&f, p).directory("act_msg:personal:one")["text"],
                    excerpt
                );
            }
        }
    }
    assert_eq!(f.frames_for(p, "ack_signals").count(), 0);
}

#[test]
fn real_daemon_inbox_preserves_decoded_text_and_empty_images_before_rules() {
    let url = "https://id.example.com/x";
    let image = format!("![]({url})");
    let pair = "![](https://id.example.com/1) ![](https://id.example.com/2)";
    let mut cases = vec![
        (
            format!("Before {image} [Docs]({url})\n\n***"),
            format!("Before {image} Docs\n\n⸻"),
        ),
        (
            format!("[Docs]({url}) <!--cito-fence--> &lt;!--cito-fence-1--&gt; **tail**\n\n***"),
            "Docs <!--cito-fence--> <!--cito-fence-1--> tail\n\n⸻".into(),
        ),
    ];
    for unbounded in [
        format!("![]({url} \"a\n    ***\nb\") **after**\n\n***"),
        format!("[Docs]({url} \"a\n![fake](x)\nb\")![](y \"a\n    ***\nb\") **after**\n\n***"),
        "**Before** ![\n](x \"a\n    ***\nb\") **After**\n\n***".into(),
        "![\n](y) **After**\n\n***".into(),
        "**Before**\n![\n](y)![](z) **After**\n\n***".into(),
        "**Before**\n![\n](y)![](y) **After**\n\n***".into(),
    ] {
        cases.push((unbounded.clone(), unbounded));
    }
    for (prefix, continuation, visible, rule) in [
        ("", "", "", "\n\n***"),
        ("> ", "> ", "▎ ", "\n>\n> ***"),
        ("- ", "  ", "• ", "\n\n  ***"),
    ] {
        for (suffix, rendered) in [
            ("**after**".into(), "after"),
            (format!("[Docs]({url})"), "Docs"),
        ] {
            cases.push((
                format!("{prefix}{pair} {suffix}{rule}"),
                format!("{visible}{pair} {rendered}\n\n⸻"),
            ));
        }
        for (left, right) in [
            ("![](x)![](y)", ""),
            ("![alt](x)![](y)", ""),
            ("![](x)", "![](y)"),
        ] {
            cases.push((
                format!("{prefix}{left}[Docs]({url}){right} **after**{rule}"),
                format!("{visible}{left}Docs{right} after\n\n⸻"),
            ));
        }
        let middle = format!("\n{continuation}![](x)\n");
        for (raw, rendered) in [
            ("`![](fake)`", "![](fake)"),
            (
                "<span title='![](fake)'>text</span>",
                "<span title='![](fake)'>text</span>",
            ),
        ] {
            cases.push((
                format!("{prefix}**Before** {raw}{middle}{continuation}**After**{rule}"),
                format!("{visible}Before {rendered}{middle}After\n\n⸻"),
            ));
            cases.push((
                format!("{prefix}**Before**{middle}{continuation}{raw} **After**{rule}"),
                format!("{visible}Before{middle}{rendered} After\n\n⸻"),
            ));
        }
        cases.push((
            format!("{prefix}![alt](x)\n{continuation}![](y)\n{continuation}**After**{rule}"),
            format!("{prefix}![alt](x)\n{continuation}![](y)\n{visible}After\n\n⸻"),
        ));
    }
    check_daemon_inbox_images(cases, url);
}

#[test]
fn real_daemon_inbox_preserves_empty_images_adjacent_to_inline_markup() {
    let url = "https://id.example.com/x";
    let mut cases = Vec::new();
    for images in [
        "![](x)![](y)",
        "![alt](x)![](y)",
        "![](x)![alt](y)",
        "![](x)![](x)",
        "![alt](x)![](x)",
    ] {
        cases.push((
            format!("{images} **after**\n\n***"),
            format!("{images} after\n\n⸻"),
        ));
    }
    for images in [
        "![](y)",
        "![](x)![](y)",
        "![alt](x)![](y)",
        "![alt](x)![](x)",
        "![alt](y)",
        "![](y \"![nested](y)\")",
    ] {
        cases.push((
            format!("[Docs]({url} \"reference ![fake](x)\"){images} **after**\n\n***"),
            format!("Docs{images} after\n\n⸻"),
        ));
    }
    for (inline, visible) in [
        (
            format!("[Docs]({url} \"![fake](x)\")![](x)"),
            "Docs![](x)".into(),
        ),
        (
            format!("[**Docs**]({url} \"![fake](x)\")![](y)"),
            "Docs![](y)".into(),
        ),
        (format!("![](x)[**Docs**]({url})"), "![](x)Docs".into()),
        (format!("**[Docs]({url})**![](y)"), "Docs![](y)".into()),
        (format!("<{url}>![](y)"), format!("{url}![](y)")),
        (format!("![](x)<{url}>"), format!("![](x){url}")),
        ("`code`![](x)`code2`".into(), "code![](x)code2".into()),
    ] {
        cases.push((
            format!("{inline} **after**\n\n***"),
            format!("{visible} after\n\n⸻"),
        ));
    }
    check_daemon_inbox_images(cases, url);
}

#[test]
fn real_daemon_inbox_preserves_decoded_markers_and_reference_images() {
    let url = "https://id.example.com/x";
    let image = format!("![]({url})");
    let mut cases = Vec::new();
    for (inline, visible) in [
        ("[Docs][r]![](y)", "Docs![](y)"),
        ("![](x)[Docs][r]", "![](x)Docs"),
        ("[Docs][r]![][r]![](y)", "Docs![][r]![](y)"),
    ] {
        cases.push((
            format!("{inline} **after**\n\n***\n\n[r]: {url}"),
            format!("{visible} after\n\n⸻\n\n[r]: {url}"),
        ));
    }
    cases.extend([
        (
            "**Before** ![](x)![](y) **after**\n\n***".into(),
            "Before ![](x)![](y) after\n\n⸻".into(),
        ),
        (
            format!("![](x)![](y) [Docs]({url})\n\n***"),
            "![](x)![](y) Docs\n\n⸻".into(),
        ),
        (
            "**Before** `![](fake)`  \n![](x)  \n`![](fake)` **After**\n\n***".into(),
            // The standalone image owns its whole literal line, including the hard break.
            "Before ![](fake)\n![](x)  \n![](fake) After\n\n⸻".into(),
        ),
    ]);
    for marker in [
        "&lt;!--cito-fence--&gt;",
        "&#60;!--cito-fence--&#62;",
        r"<\!--cito-fence-->",
    ] {
        cases.push((
            format!("[Docs]({url}) {marker} **tail**\n\n***"),
            "Docs <!--cito-fence--> tail\n\n⸻".into(),
        ));
    }
    for (prefix, visible, space, rule) in [
        ("", "", " ", "\n\n***"),
        ("# Heading\n\n", "Heading\n\n", " ", "\n\n***"),
        ("> ", "▎ ", " ", "\n>\n> ***"),
        ("- ", "• ", " ", "\n\n  ***"),
        ("Before\n", "Before\n", " ", "\n\n***"),
        ("Before ", "Before ", "\n", "\n\n***"),
    ] {
        cases.push((
            format!("{prefix}{image}{space}**after**{rule}"),
            format!("{visible}{image}{space}after\n\n⸻"),
        ));
    }
    check_daemon_inbox_images(cases, url);
}

#[test]
fn real_daemon_inbox_resolves_reference_images_in_their_document() {
    let url = "https://id.example.com/x";
    let decoy = "[r]: https://id.example.com/y";
    let mut cases = vec![
        (
            format!("[Docs]({url} \"![fake][r]\")![alt][r] **after**\n\n***\n\n[r]: {url}"),
            format!("Docs![alt][r] after\n\n⸻\n\n[r]: {url}"),
        ),
        (
            format!("![alt][r]![](y) **after**\n\n***\n\n[r]: {url}"),
            format!("![alt][r]![](y) after\n\n⸻\n\n[r]: {url}"),
        ),
        (
            format!(",citoimg![alt][r]0, ![alt][r] **after**\n\n***\n\n[r]: {url}"),
            format!(",citoimg![alt][r]0, ![alt][r] after\n\n⸻\n\n[r]: {url}"),
        ),
        (
            format!(",citoimg0, &#44;citoimg1, ![alt][r] ![][r] **after**\n\n***\n\n[r]: {url}"),
            format!(",citoimg0, ,citoimg1, ![alt][r] ![][r] after\n\n⸻\n\n[r]: {url}"),
        ),
    ];
    let fence = format!("```\n{decoy}\n```");
    let pre = format!("<pre>\n{decoy}\n</pre>");
    let div = format!("<div>\n{decoy}\n</div>");
    for (prefix, visible, rule) in [
        ("", "", "\n\n***"),
        ("> ", "▎ ", "\n>\n> ***"),
        ("- ", "• ", "\n\n  ***"),
    ] {
        for link in [format!("[Docs]({url})"), "[Docs][r]".into()] {
            cases.push((
                format!("{prefix}{link}![alt][r] **after**{rule}\n\n[r]:\n  {url}"),
                format!("{visible}Docs![alt][r] after\n\n⸻\n\n[r]:\n  {url}"),
            ));
        }
        for (inline, rendered) in [
            ("[Docs][r]![alt][r] **after**", "Docs![alt][r] after"),
            ("_a_![alt][r]_b_", "a![alt][r]b"),
            ("**![alt][r]** **after**", "![alt][r] after"),
            ("_![alt][r]_ **after**", "![alt][r] after"),
        ] {
            cases.push((
                format!("{prefix}{inline}{rule}\n\n[r]: {url}"),
                format!("{visible}{rendered}\n\n⸻\n\n[r]: {url}"),
            ));
        }
        // The sender trims outer whitespace, so keep the indentation inside the message.
        cases.push((
            format!("[Docs][r]\n\n{prefix}   ![alt][r] _b_{rule}\n\n[r]: {url}"),
            format!("Docs\n\n{visible}![alt][r] b\n\n⸻\n\n[r]: {url}"),
        ));
        for (image, block, literal) in [
            ("![alt][r]", &fence, decoy),
            ("![][r]", &fence, decoy),
            ("![alt][r]", &pre, &pre),
            ("![][r]", &div, &div),
        ] {
            cases.push((
                format!("{prefix}[Docs][r]{image} **after**{rule}\n\n{block}\n\n[r]: {url}"),
                format!("{visible}Docs{image} after\n\n⸻\n\n{literal}\n\n[r]: {url}"),
            ));
        }
    }
    check_daemon_inbox_images(cases, url);
}

fn check_daemon_inbox_images(cases: Vec<(String, String)>, url: &str) {
    let f = Fixture::new(json!({}));
    let sender = f.provider("delivered_unconfirmed");
    f.daemon(&[]);
    f.tool("cito_listen", json!({"about":"Review"}), sender.clone());
    for (source, _) in &cases {
        let sent = f.tool(
            "cito_send",
            json!({"to":"@self","message":source}),
            sender.clone(),
        );
        assert_eq!(sent["ok"], true, "{sent}");
    }
    wait(|| f.snapshot()["unread_count"] == cases.len());
    let ui = start(&f);
    f.send(ui, f.snapshot());
    f.send(ui, json!({"op":"test_open_panel","mode":"activity"}));
    let page = f.action_ok(latest(&f, ui, "open_directory"));
    f.send(ui, page.clone());
    for (source, expected) in cases {
        let item = page["activity"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["message"] == source && row["unread"] == true)
            .unwrap_or_else(|| panic!("missing unread message: {source:?}"));
        let id = received_key(item);
        control(&f, ui, &format!("activity_row:{id}"));
        let snapshot = inspect(&f, ui);
        let reader = snapshot.directory("reader_text");
        let (_, body) = reader["text"].as_str().unwrap().split_once("\n\n").unwrap();
        assert_eq!(body, expected, "{source:?}");
        let runs = reader["runs"].as_array().unwrap();
        assert!(runs.iter().all(|run| run["attachment"] == false));
        let links: Vec<_> = runs.iter().filter(|r| r["link"] != "").collect();
        let label = if source.contains(&format!("<{url}>")) {
            Some(url)
        } else if expected.contains("Docs") && expected != source {
            Some("Docs")
        } else {
            None
        };
        assert_eq!(links.len(), usize::from(label.is_some()), "{source:?}");
        if let Some(label) = label {
            assert_eq!(links[0]["text"], label);
            assert_eq!(links[0]["link"], url);
            // Foundation keeps emphasis around a link, but flattens its label.
            assert_eq!(links[0]["bold"], source.contains("**[Docs]"), "{source:?}");
        }
        for code in ["code", "code2"] {
            assert_eq!(
                runs.iter()
                    .any(|r| r["text"] == code && r["monospace"] == true),
                source.contains(&format!("`{code}`")),
                "{source:?}"
            );
        }
        // The oracle enumerates effective attribute ranges. Emphasis must
        // stay distinct from the adjoining regular image text and spaces.
        for letter in ["a", "b"] {
            if source.contains(&format!("_{letter}_")) {
                assert!(
                    runs.iter().any(|r| r["text"] == letter
                        && r["bold"] == false
                        && r["monospace"] == false),
                    "{source:?}: {runs:?}"
                );
            }
        }
        for word in ["Before", "After", "after", "tail"] {
            assert_eq!(
                runs.iter().any(|r| r["text"] == word && r["bold"] == true),
                source.contains(&format!("**{word}**")) && expected != source,
                "{source:?}"
            );
        }
        assert_eq!(
            runs.iter()
                .filter(|r| r["text"] == "![](fake)" && r["monospace"] == true)
                .count(),
            source.matches("`![](fake)`").count(),
            "{source:?}"
        );
        let first = expected.lines().next().unwrap();
        assert_eq!(
            snapshot.directory(&format!("act_msg:{id}"))["text"],
            first
                .strip_prefix("▎ ")
                .or_else(|| first.strip_prefix("• "))
                .unwrap_or(first)
        );
        control(&f, ui, &format!("reader_copy:{id}"));
        assert_eq!(inspect(&f, ui)["clipboard"], source);
        message_command(&f, ui, &id, "Details…");
        assert!(inspect(&f, ui).directory("details_text")["text"]
            .as_str()
            .unwrap()
            .ends_with(&format!("\nOriginal message:\n{source}")));
        control(&f, ui, "details_done");
    }
    assert_eq!(f.frames_for(ui, "ack_signals").count(), 0);
}

#[test]
fn inbox_keeps_the_reader_reachable_under_long_metadata_at_compact_and_split_widths() {
    for (compact, expected_width) in [(true, 480.0), (false, 736.0)] {
        let (f, p) = ui_fixture();
        send_ui_fixture(&f, p, state());
        f.send(
            p,
            json!({"op":"test_open_panel","surface":"directory","mode":"activity","width":expected_width}),
        );
        send_fixture(
            &f,
            p,
            json!({
                "op": "directory",
                "peers": [],
                "activity": [{
                    "hub": "personal",
                    "signal_id": "stress",
                    "listener_id": "c_target",
                    "from_user": "bob",
                    "from_host_name": "very-long-workstation-hostname.local",
                    "from_harness": "fixture",
                    "from_title": "Long Orchestration Session Title For L1 Floor",
                    "from_scoped_id": "personal:sender",
                    "target_harness": "human",
                    "target_title": "Target Review Session",
                    "target_scoped_id": "personal:target",
                    "message": "Check L1 width floor under stress metadata",
                    "held_reason": "authority_mismatch",
                    "created_at": "2030-01-01T00:00:00Z",
                    "unread": true,
                    "for_me": true,
                    "can_reply": false
                }],
                "activity_hub": "",
                "activity_filter": "me",
                "activity_snapshot": "1:fixture",
                "activity_total": 1,
                "activity_unread_count": 1,
                "activity_bulk": {"version":1,"mark_read_snapshot":"fixture-read","clear_history_snapshot":"fixture-clear"}
            }),
        );
        if compact {
            f.send(
                p,
                json!({"op":"test_resize_panel","surface":"directory","width":480,"height":420}),
            );
            for style in ["legacy", "overlay"] {
                f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
                let chrome = inspect(&f, p);
                for id in [
                    "act_filter:me",
                    "act_filter:unread",
                    "act_filter:all",
                    "directory_hub_picker",
                    "activity_list_actions",
                ] {
                    assert_eq!(chrome.directory(id)["enabled"], true, "{style}: {id}");
                    assert_eq!(
                        chrome.directory(id)["can_become_key_view"],
                        true,
                        "{style}: {id}"
                    );
                }
            }
        }
        let s = inspect(&f, p);
        assert_eq!(s.directory("directory_panel")["width"], expected_width);
        assert_eq!(s.directory("message_reader")["hidden"], compact);
        assert_eq!(s.directory("act_title:personal:stress")["maximum_lines"], 1);
        let preview = s.directory("act_msg:personal:stress");
        let title = s.directory("act_title:personal:stress");
        let time = s.directory("act_time:personal:stress");
        let dot = s.directory("act_unread:personal:stress");
        let held = s.directory("act_held:personal:stress");
        assert_eq!(held["hidden"], false);
        assert_eq!(held["text"], "Held: Sender authority changed");
        assert_eq!(held["accessibility_label"], held["text"]);
        assert_eq!(held["tooltip"], held["text"]);
        let x = |node: &Value| node["x"].as_f64().unwrap();
        let right = |node: &Value| x(node) + node["width"].as_f64().unwrap();
        assert_eq!(preview["maximum_lines"], 1);
        assert!(
            held["label_width"].as_f64().unwrap() >= held["label_measured_width"].as_f64().unwrap()
        );
        assert!(right(&title) < x(&time) && right(&dot) < x(&held) && right(&held) < x(&preview));
        assert_eq!(title["y"], time["y"]);
        f.send(p, json!({"op":"test_directory_key","key":"return"}));
        let reader = inspect(&f, p);
        assert_eq!(reader.directory("message_reader")["hidden"], false);
        assert!(
            reader.directory("reader_body_scroll")["document_height"]
                .as_f64()
                .unwrap()
                > 0.0
        );
        assert_eq!(
            reader.directory("message_reader")["tooltip"],
            "Held: Sender authority changed"
        );
        let text = reader.directory("reader_text")["text"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(text
            .lines()
            .nth(1)
            .unwrap()
            .starts_with("personal · very-long-workstation-hostname.local · "));
        assert!(text.contains("Check the destination and connection before retrying."));
        assert_eq!(reader.directory("directory_scroll")["hidden"], compact);
        if compact {
            assert_eq!(
                reader.directory("directory_shortcuts")["text"],
                "⎋ Back to Inbox"
            );
            f.send(p, json!({"op":"test_directory_key","key":"escape"}));
            let list = inspect(&f, p);
            assert_eq!(list.directory("directory_shortcuts")["text"], "⎋ Close");
            assert_eq!(list.directory("message_reader")["hidden"], true);
            f.send(p, json!({"op":"test_directory_key","key":"return"}));
            control(&f, p, "reader_back");
            let restored = inspect(&f, p);
            assert_eq!(restored.directory("message_reader")["hidden"], true);
            assert_eq!(restored.directory("directory_scroll")["hidden"], false);
            assert_eq!(
                restored["directory_selected_activity"],
                json!({"hub":"personal","signal_id":"stress"})
            );

            let replyable = |id: &str| {
                json!({"hub":"personal","signal_id":id,"listener_id":"c_target","from_user":"bob",
                "from_host_name":"desktop","from_scoped_id":"personal:sender","target_harness":"human","target_title":"You",
                "message":"Review?","created_at":"2030-01-01T00:00:00Z","unread":true,"can_reply":true})
            };
            send_fixture(
                &f,
                p,
                json!({"op":"directory","peers":[],"activity":[replyable("stress"),replyable("other")]}),
            );
            let clean = inspect(&f, p).directory("act_held:personal:stress");
            assert_eq!(
                clean["instance"], held["instance"],
                "The held cell must be reused"
            );
            assert_eq!(clean["hidden"], true);
            for key in ["text", "tooltip", "accessibility_label"] {
                assert_eq!(clean[key], "", "Reused row retained {key}");
            }
            let click = |id: &str| f.send(p, json!({"op":"test_control","id":id,"pointer":true}));
            let enter = || {
                f.send(p, json!({"op":"test_key_event","surface":"directory","character":"\r","key_code":36}))
            };
            let check_editor = || {
                let s = inspect(&f, p);
                assert_eq!(s.directory("message_reader")["hidden"], false);
                assert_eq!(s["composer_reply_signal_id"], "stress");
                assert!(s["field_editors"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|e| e["id"] == "composer_input" && e["attached"] == true));
                assert_eq!(f.frames_for(p, "send_signal").count(), 0);
                s
            };
            click("activity_row:personal:stress");
            assert_eq!(inspect(&f, p)["composer_open"], false);
            click("reader_reply:personal:stress");
            check_editor();
            f.send(p, json!({"op":"test_key_event","surface":"directory","character":"k","key_code":40,"modifiers":["command"]}));
            let search = inspect(&f, p);
            assert_eq!(search.directory("message_reader")["hidden"], true);
            assert_eq!(search["composer_open"], false);
            assert_eq!(
                search.directory("activity_row:personal:stress")["selected"],
                true
            );
            enter();
            click("reader_reply:personal:stress");
            check_editor();
            click("reader_back");
            let list = inspect(&f, p);
            assert_eq!(list.directory("message_reader")["hidden"], true);
            assert_eq!(
                list.directory("activity_row:personal:stress")["selected"],
                true
            );
            assert_eq!(list["composer_open"], true);
            enter();
            check_editor();
            f.send(
                p,
                json!({"op":"test_editor_marked","surface":"directory","value":"Draft"}),
            );
            click("reader_back");
            assert_eq!(check_editor()["field_editors"][0]["marked"], true);
            f.send(p, json!({"op":"test_end_editing"}));
            f.send(p, json!({"op":"test_composer_input","value":"Approved"}));
            click("reader_back");
            inspect(&f, p);
            click("activity_row:personal:other");
            let draft = inspect(&f, p);
            assert_eq!(draft["composer_reply_signal_id"], "stress");
            assert_eq!(draft.directory("composer_input")["text"], "Approved");
            assert_eq!(f.frames_for(p, "send_signal").count(), 0);
            control(&f, p, "composer_send");
            assert_eq!(
                latest(&f, p, "send_signal")["in_reply_to"],
                "personal:stress"
            );
            f.send(p, json!({"op":"test_composer_input","value":""}));
            click("reader_back");
            inspect(&f, p);
            enter();
            let pending = inspect(&f, p);
            assert_eq!(pending["composer_reply_signal_id"], "stress");
            assert_eq!(pending.directory("composer_send")["enabled"], false);
            assert_eq!(f.frames_for(p, "send_signal").count(), 1);
        }
    }
}
