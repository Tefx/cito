use super::settlement::{assert_compact_checkbox, input, latest, open_settings};
use super::*;

pub(super) fn channel_menu(f: &Fixture, p: usize, id: &str, title: &str) {
    f.send(
        p,
        json!({"op":"test_settings_menu_command","id":id,"title":title}),
    );
}

#[test]
fn retiring_the_rendered_hub_detaches_its_editor_on_passive_reselection() {
    let (f, p) = ui_fixture();
    let field = "channel_field:channel:account";
    let mut personal = settings();
    personal["channels"][0]["fields"][1]["value"] = json!("Personal account");
    personal["hubs"][0]["human_state_status"] = json!("current");
    let mut frame = state();
    frame["settings"] = personal.clone();
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");
    pick(&f, p, "channel_hub_picker", "personal");
    let input = |value: &str| {
        f.send(
            p,
            json!({"op":"test_settings_input","id":field,"value":value}),
        )
    };
    input("Personal draft");
    f.send(p, json!({"op":"test_focus_field","id":field}));
    let before = inspect(&f, p);
    assert_eq!(before["field_editors"][0]["id"], field);
    let ack = "inbox_ack_on_delivery";
    assert_eq!(before.settings(ack)["enabled"], true);

    let mut work = personal;
    work["hubs"][0]["enabled"] = json!(false);
    work["channels"][0]["fields"][1]["value"] = json!("Work account");
    f.send(p, json!({"op":"settings","hub":"work","settings":work}));
    let deferred = inspect(&f, p);
    assert_eq!(deferred["settings_rebuild_deferred"], false);
    assert_eq!(deferred["settings_channel_hub"], "work");
    assert_ne!(
        deferred.settings(field)["instance"],
        before.settings(field)["instance"]
    );
    assert!(deferred["field_editors"].as_array().unwrap().is_empty());
    assert!(f
        .frames(p)
        .iter()
        .any(|a| a["op"] == "open_settings" && a["hub"] == "work"));

    assert!(f.frames_for(p, "channel_save").next().is_none());
    assert_eq!(deferred.settings(field)["text"], "Work account");
    assert_eq!(deferred.settings("save_channel:channel")["enabled"], true);
}

fn install_test_channel(directory: &std::path::Path) {
    let plugin = directory.join("plugins/channel");
    fs::create_dir_all(&plugin).unwrap();
    fs::write(plugin.join("plugin.json"), json!({
        "id":"channel", "kind":"human-channel", "scope":"hub", "displayName":"Messenger",
        "command":["python3", root().join("crates/cito-native/tests/hub/channel.py")],
        "fields":[
            {"key":"credential","label":"Service Token","scope":"hub","type":"secret","required":true},
            {"key":"address","label":"Personal Address","scope":"user","type":"string","required":true}
        ]
    }).to_string()).unwrap();
}

#[test]
fn hub_commit_rejects_a_second_macs_destination_replacement_after_preflight() {
    let host = Fixture::new(json!({}));
    install_test_channel(&host.state.join("hub"));
    let (_, hub_port) = host.hub();
    let proxy = port();
    host.inventory_proxy(proxy, hub_port);
    let client = |port| {
        let f = Fixture::new(
            json!({"hubs":{"work":{"url":format!("http://127.0.0.1:{port}"),"autoListen":false}}}),
        );
        f.daemon(&[]);
        f
    };
    let first = client(proxy);
    let second = client(hub_port);
    let save = |address| {
        second.action_ok(json!({"op":"channel_save","hub":"work","channel_id":"channel","enabled":true,"values":{"address":address}}))
    };
    save("original");
    for (op, replacement) in [
        ("channel_unpair", "new-room"),
        ("channel_toggle", "other-room"),
        ("channel_save", "final-room"),
    ] {
        first.action_ok(json!({"op":"open_settings","hub":"work"}));
        let channel = &first.snapshot()["settings"]["channels"][0];
        assert!(channel["channel_binding_revision"].is_string(), "{channel}");
        let mut action = json!({"op":op,"hub":"work","channel_id":"channel","expected_authority":channel["channel_authority"],
            "expected_channel_binding":channel["channel_binding_revision"]});
        if op == "channel_unpair" {
            action["expected_service_identity"] = channel["service_identity"].clone();
        }
        if op == "channel_save" {
            action["values"] = json!({"address":"stale"});
        }
        if op == "channel_toggle" {
            action["enabled"] = json!(false);
        }
        assert_eq!(http(proxy, "/gate", Some(&json!({"name":op}))).0, 200);
        let daemon = first.daemon_client();
        std::thread::scope(|scope| {
            let mutation = scope.spawn(move || daemon.http("/ui", &action));
            wait(|| http(proxy, "/status", None).1["waiting"] == json!([op]));
            save(replacement);
            assert_eq!(http(proxy, &format!("/release/{op}"), None).0, 200);
            let (status, result) = mutation.join().unwrap();
            assert_ne!(status, 200, "{result}");
            assert!(
                result.to_string().contains("CHANNEL_AUTHORITY_MISMATCH"),
                "{result}"
            );
        });
        second.action_ok(json!({"op":"open_settings","hub":"work"}));
        let current = &second.snapshot()["settings"]["channels"][0];
        assert_eq!(current["enabled"], true);
        assert_eq!(
            current["fields"]
                .as_array()
                .unwrap()
                .iter()
                .find(|field| field["key"] == "address")
                .unwrap()["value"],
            replacement
        );
        assert_ne!(
            current["channel_binding_revision"],
            channel["channel_binding_revision"]
        );
    }
}

#[test]
fn committed_channel_save_recovers_after_reload_without_a_projection() {
    let host = Fixture::new(json!({}));
    install_test_channel(&host.state.join("hub"));
    let (_, hub_port) = host.hub();
    let proxy = port();
    host.inventory_proxy(proxy, hub_port);
    let f = Fixture::new(
        json!({"default_hub":"work","hubs":{"work":{"url":format!("http://127.0.0.1:{proxy}"),"authMode":"none"}}}),
    );
    let mut relay = RelayLoop::new(&f);
    f.action_ok(json!({"op":"save_hub_service","hub":"work","channel_id":"channel","values":{"credential":"valid"}}));
    f.action_ok(json!({"op":"channel_save","hub":"work","channel_id":"channel","enabled":true,"values":{"address":"original"}}));
    relay.until(|s| s.menu("header").is_object());
    relay.control("open_settings");
    relay.control("settings_tab:channels");
    relay.until(|s| s.settings("edit_user_channel:channel")["enabled"] == true);
    relay.control("edit_user_channel:channel");
    let field = "channel_field:channel:address";
    relay.input(field, "new-room");
    relay.control("save_channel:channel");
    let save = latest(&f, relay.ui, "channel_save");
    assert_eq!(save["values"]["address"], "new-room");
    let config = fs::read(&f.config).unwrap();
    assert_eq!(http(proxy, "/gate", Some(&json!({"name":"save"}))).0, 200);
    let daemon = f.daemon_client();
    std::thread::scope(|scope| {
        let mutation = scope.spawn(|| daemon.http("/ui", &save));
        wait(|| http(proxy, "/status", None).1["waiting"] == json!(["save"]));
        fs::write(&f.config, "{").unwrap();
        assert_eq!(http(proxy, "/release/save", None).0, 200);
        let (status, result) = mutation.join().unwrap();
        fs::write(&f.config, config).unwrap();
        assert_eq!(status, 200, "{result}");
        assert_eq!(result["committed"], true, "{result}");
    });
    let receipt = || {
        ui_frames(&f)
            .into_iter()
            .find(|frame| frame["request_id"] == save["request_id"])
    };
    wait(|| receipt().is_some());
    let receipt = receipt().unwrap();
    assert_eq!(receipt["committed"], true);
    assert_eq!(receipt["authority_changed"], false);
    assert!(receipt["settings"].is_null());
    f.send(relay.ui, receipt);
    let settled = inspect_mounted(&f, relay.ui);
    assert_eq!(settled["pending_channel_saves"], json!([]));
    assert_eq!(settled.settings(field)["text"], "new-room");
    f.action_ok(json!({"op":"open_settings","hub":"work"}));
    let recovered = f.snapshot();
    assert_eq!(recovered["settings"]["channel_inventory_status"], "current");
    assert!(recovered["settings"]["channels"][0]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .any(|field| field["key"] == "address" && field["value"] == "new-room"));
    send_ui_fixture(&f, relay.ui, recovered);
    let fresh = inspect_mounted(&f, relay.ui);
    assert!(fresh.settings(field).is_null());
    assert_eq!(fresh.settings("edit_user_channel:channel")["enabled"], true);
}

#[test]
fn same_id_daemon_receipt_does_not_interrupt_the_other_hubs_editor() {
    let remote = Fixture::new(json!({}));
    install_test_channel(&remote.state.join("hub"));
    let (server, port) = remote.hub();
    let f = Fixture::new(
        json!({"default_hub":"local","hubs":{"local":{"url":"local://"},
        "work":{"url":format!("http://127.0.0.1:{port}"),"autoListen":false}}}),
    );
    install_test_channel(&f.state);
    let mut relay = RelayLoop::new(&f);
    for (hub, credential) in [("local", "invalid"), ("work", "valid")] {
        f.action_ok(json!({"op":"save_hub_service","hub":hub,"channel_id":"channel","values":{"credential":credential}}));
    }
    // Settle the live transport before mounting the measured editor, so its
    // initial HTTP-only capability projection cannot straddle the test phase.
    wait(|| {
        f.snapshot()["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["name"] == "work" && row["capabilities"]["sse_live"] == true)
    });
    relay.until(|s| s.menu("header").is_object());
    relay.control("open_settings");
    relay.control("settings_tab:channels");
    let picker = "channel_hub_picker";
    let field = "channel_field:channel:address";
    let test = "test_channel:channel";
    pick(&f, relay.ui, picker, "work");
    // Settle the remote Inbox before measuring which frames preserve the editor.
    relay.until(|s| {
        let summary = s.settings("inbox_control_summary");
        s.settings(field).is_object()
            && summary["foreground"].is_array()
            && is_green(&summary, "foreground")
    });
    pick(&f, relay.ui, picker, "local");
    relay.until(|s| s.settings(field).is_object());
    relay.input(field, "local-draft");
    f.send(relay.ui, json!({"op":"test_focus_field","id":field}));
    let local = inspect(&f, relay.ui);
    relay.control(test); // Leave the action queued until the work editor is active.
    let pending = inspect_mounted(&f, relay.ui);
    assert_snapshot_clean(&pending);
    assert_eq!(pending.settings(test)["text"], "Testing…");
    assert_eq!(pending.settings(test)["enabled"], false);
    assert_eq!(
        pending["field_editors"][0]["instance"],
        local["field_editors"][0]["instance"]
    );
    let sent = latest(&f, relay.ui, "channel_test");
    assert_eq!(sent["hub"], "local");
    pick(&f, relay.ui, picker, "work");
    relay.input(field, "work-draft");
    f.send(relay.ui, json!({"op":"test_focus_field","id":field}));
    f.send(
        relay.ui,
        json!({"op":"test_editor_marked","value":"work-draft"}),
    );
    let before = inspect(&f, relay.ui);
    assert_eq!(before.settings(test)["enabled"], true);
    assert_eq!(before["field_editors"][0]["marked"], true);
    assert_ne!(
        before.settings(field)["instance"],
        local.settings(field)["instance"]
    );
    let ui = relay.ui;
    let stable = |sample: &Value| {
        assert_snapshot_clean(sample);
        for id in [field, test, picker, "toggle_inbox"] {
            let actual = sample.settings(id);
            let original = before.settings(id);
            assert!(original.is_object(), "{id}");
            for key in [
                "instance", "x", "y", "width", "height", "enabled", "focused",
            ] {
                assert_eq!(actual[key], original[key], "{id}: {key}");
            }
        }
        for key in [
            "instance",
            "marked",
            "can_undo",
            "selection_location",
            "selection_length",
        ] {
            assert_eq!(
                sample["field_editors"][0][key], before["field_editors"][0][key],
                "{key}"
            );
        }
    };
    // Change the real Hub Directory after its SSE reader is live. Hold companion
    // delivery after the correlated receipt, then inspect every intervening frame.
    let directory_revision = |frame: &Value| frame["directory_revision"]["by_hub"]["work"].clone();
    let prior_revision = directory_revision(&f.snapshot());
    assert!(prior_revision.is_string());
    super::directory::register_search_peer(
        port,
        "new-peer",
        "New peer",
        "acme/service",
        "Available",
    );
    // Wait for the daemon to publish, not for a synchronous snapshot request
    // that could itself refresh the Directory cache.
    wait(|| {
        ui_frames(&f).iter().skip(relay.frames.len()).any(|frame| {
            let revision = directory_revision(frame);
            revision.is_string() && revision != prior_revision
        })
    });
    let mut saw_directory_before_receipt = false;
    wait(|| {
        relay.relay_through(|frame| {
            stable(&inspect_mounted(&f, ui));
            let revision = directory_revision(frame);
            saw_directory_before_receipt |= revision.is_string() && revision != prior_revision;
            frame["op"] == "channel_test_result"
                && frame["request_id"] == sent["request_id"]
                && frame["ok"] == false
        })
    });
    assert!(saw_directory_before_receipt);
    wait(|| {
        relay.relay_through(|_| {
            stable(&inspect_mounted(&f, ui));
            false
        });
        inspect_mounted(&f, ui)["pending_controls"] == json!([])
    });
    let settled = inspect_mounted(&f, ui);
    assert!(settled
        .settings("settings_channel_detail:channel")
        .is_null());
    assert!(settled.settings("settings_error_banner").is_null());

    // Unlike a Directory hint or a receipt from the other Hub, losing this
    // transport must eventually revoke the selected Hub's enabled action.
    remote.stop(server);
    let offline = relay.until(|s| s.settings(test)["enabled"] == false);
    assert_eq!(offline["settings_channel_hub"], "work");
    remote.hub_on(port);
    let recovered = relay.until(|s| s.settings(test)["enabled"] == true);
    assert_eq!(recovered["settings_channel_hub"], "work");
    assert!(recovered.settings("settings_error_banner").is_null());
    f.send(ui, json!({"op":"test_end_editing"}));
    assert_eq!(inspect_mounted(&f, ui)["field_editors"], json!([]));

    let save_destination = |address| {
        f.action_ok(json!({"op":"channel_save","hub":"work","channel_id":"channel","enabled":true,"values":{"address":address}}))
    };
    save_destination("alice-room");
    let more = "more_channel:channel";
    // The destination inventory can enable Unpair before the independent
    // Inbox attachment projection arrives. The sheet retains its parent
    // document, so establish both parts of the baseline before opening it.
    relay.until(|s| {
        s.settings(more)["enabled"] == true
            && s.settings("inbox_control_summary")["text"] == "Messenger · Activity on this Mac"
    });
    channel_menu(&f, ui, more, "Unpair");
    let original = inspect_mounted(&f, ui);
    let accept = "confirmation_accept";
    assert_eq!(original.settings(accept)["text"], "Unpair");
    let prior_revision = directory_revision(&f.snapshot());
    super::directory::register_search_peer(
        port,
        "other-peer",
        "Other peer",
        "acme/service",
        "Available",
    );
    wait(|| {
        relay.relay_through(|frame| {
            let mounted = inspect_mounted(&f, ui);
            assert_snapshot_clean(&mounted);
            for id in [more, accept] {
                for key in ["instance", "x", "y", "width", "height", "enabled"] {
                    assert_eq!(
                        mounted.settings(id)[key],
                        original.settings(id)[key],
                        "{id}: {key}"
                    );
                }
            }
            let revision = directory_revision(frame);
            revision.is_string() && revision != prior_revision
        })
    });

    save_destination("new-room");
    let stale = relay.until(|s| s.settings(accept).is_null());
    assert!(stale.settings("settings_error_label")["text"]
        .as_str()
        .unwrap()
        .contains("channel changed"));
    assert_eq!(f.frames_for(ui, "channel_unpair").count(), 0);
}

/// Standalone shared channel with independent admin and member clients.
pub(super) fn shared_channel_clients() -> (Fixture, Fixture, Fixture) {
    use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
    use std::os::unix::fs::PermissionsExt;

    let host = Fixture::new(json!({}));
    let issuer = renewable_oidc_issuer(&host);
    let hub_dir = host.state.join("hub");
    install_test_channel(&hub_dir);
    let hub_port = port();
    let server = host.spawn(
        NATIVE,
        &[
            "hub",
            "--bind",
            "127.0.0.1",
            "--port",
            &hub_port.to_string(),
            "--data-dir",
            hub_dir.to_str().unwrap(),
            "--auth",
            "oidc",
            "--issuer",
            &issuer,
            "--client-id",
            "client",
        ],
        &[("CITO_OIDC_ADMIN_USERS", "alice")],
    );
    wait(|| {
        assert!(!host.exited(server), "{}", host.output(server, true));
        std::net::TcpStream::connect(("127.0.0.1", hub_port)).is_ok()
    });
    let client = |subject: &str| {
        let f = Fixture::new(json!({"default_hub":"work","hubs":{"work":{
            "url":format!("http://127.0.0.1:{hub_port}"),"authMode":"oidc",
            "issuer":issuer,"clientId":"client","autoListen":false}}}));
        let now = cito_native::plugins::now_ms() / 1000;
        let key = EncodingKey::from_rsa_pem(include_bytes!("../../hub/fixtures/rsa-private.pem"))
            .unwrap();
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("fixture".into());
        let token = encode(
            &header,
            &json!({"iss":issuer,"sub":subject,"aud":"client",
            "iat":now,"exp":now+600,"preferred_username":subject}),
            &key,
        )
        .unwrap();
        let cache = f.state.join("oidc-token-work.json");
        fs::write(
            &cache,
            json!({"id_token":token,"issuer":issuer,"client_id":"client","expires_at":now+600,
            "verified_user":subject,"verified_principal_id":format!("oidc:{issuer}|{subject}"),
            "token_sha256":cito_native::core::identity::hash(&token)})
            .to_string(),
        )
        .unwrap();
        fs::set_permissions(cache, fs::Permissions::from_mode(0o600)).unwrap();
        f
    };
    let admin = client("alice");
    let member = client("bob");
    (host, admin, member)
}

#[test]
fn shared_channel_settings_keep_member_controls_above_service_at_both_widths() {
    let (_host, admin, member) = shared_channel_clients();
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
        for (width, height, style, raw) in [
            (520, 460, "overlay", 1),
            (480, 360, "overlay", 1),
            (480, 360, "legacy", 0),
            (520, 460, "legacy", 0),
        ] {
            relay.f.send(relay.ui, json!({"op":"test_resize_panel","surface":"settings","width":width,"height":height}));
            relay.f.send(
                relay.ui,
                json!({"op":"test_tile_scroll_views","style":style}),
            );
            let mounted = inspect_mounted(relay.f, relay.ui);
            assert_snapshot_clean(&mounted);
            let scroll = mounted.settings("settings_channels_tab");
            assert_eq!(scroll["width"], width);
            let hub_bar = if mounted.settings("channel_hub_picker").is_null() {
                0
            } else {
                38
            };
            assert_eq!(scroll["height"], height - 92 - hub_bar);
            assert_eq!(scroll["scroller_style"], raw);
            assert_eq!(scroll["content_width"], scroll["document_width"]);
            let inbox = mounted.settings("inbox_control_bar");
            let destination = mounted.settings("settings_channel:channel");
            let service = mounted.settings("stratum_hub:channel");
            let y = |node: &Value| node["y"].as_f64().unwrap();
            assert!(y(&inbox) > y(&destination) && y(&destination) > y(&service));
        }
    }
}

#[test]
fn connected_unfetched_inventory_becomes_current_empty_without_claiming_the_hub_is_offline() {
    use cito_native::core::{auth::HubAuth, hub::HubEngine};

    let remote = Fixture::new(json!({}));
    let engine = HubEngine::open(&remote.state.join("hub")).unwrap();
    engine.set_plugin_roots(&[]).unwrap();
    let hub = engine
        .start_server(
            "127.0.0.1",
            0,
            HubAuth::new("none", None, None, None).unwrap(),
        )
        .unwrap();
    let proxy = port();
    remote.inventory_proxy(proxy, hub.port());
    assert_eq!(
        http(proxy, "/gate", Some(&json!({"name":"inventory"}))).0,
        200
    );
    let f = Fixture::new(
        json!({"default_hub":"local","hubs":{"local":{"url":"local://"},
        "work":{"url":format!("http://127.0.0.1:{proxy}"),"autoListen":false}}}),
    );
    let mut relay = RelayLoop::new(&f);
    relay.until(|s| s.menu("header").is_object());
    relay.control("open_settings");
    relay.control("settings_tab:channels");
    let notice = "channels_managed_notice";
    let empty_text = "No external channel plugins are available on this Hub.";
    relay.pump();
    std::thread::scope(|scope| {
        // Start the owning read separately so the relay can deliver the second,
        // nonblocking subscription and observe the pending projection.
        let daemon = f.daemon_client();
        let owning_read =
            scope.spawn(move || daemon.http("/ui", &json!({"op":"open_settings","hub":"work"})));
        wait(|| http(proxy, "/status", None).1["waiting"] == json!(["inventory"]));
        let in_flight = f.snapshot();
        assert_eq!(in_flight["settings"]["settings_hub"], "work");
        assert_eq!(
            in_flight["settings"]["channel_inventory_status"],
            "unfetched"
        );
        pick(&f, relay.ui, "channel_hub_picker", "work");
        f.send(relay.ui, in_flight);
        let unknown = inspect_mounted(&f, relay.ui);
        assert_snapshot_clean(&unknown);
        assert_eq!(
            unknown.settings(notice)["text"],
            "Loading external channels…"
        );
        assert_ne!(
            unknown.settings("inbox_control_summary")["text"],
            "Hub unavailable"
        );
        relay.pump();
        let subscription = latest(&f, relay.ui, "open_settings");
        assert_eq!(subscription["hub"], "work");
        let busy = relay
            .results
            .iter()
            .find(|(action, _, _)| *action == subscription)
            .unwrap();
        assert_eq!(busy.2["request_id"], subscription["request_id"]);
        assert_eq!(busy.2["source_op"], "open_settings");
        assert_eq!(busy.2["hub"], "work");
        assert_eq!(http(proxy, "/release/inventory", None).0, 200);
        assert_eq!(owning_read.join().unwrap().0, 200);
    });
    let mut fresh = Value::Null;
    wait(|| {
        fresh = f.snapshot();
        fresh["settings"]["channel_inventory_status"] == "current"
    });
    assert_eq!(fresh["settings"]["channels"], json!([]));
    f.send(relay.ui, fresh.clone());
    assert_eq!(
        inspect_mounted(&f, relay.ui).settings(notice)["text"],
        empty_text
    );
    relay.pump();
    pick(&f, relay.ui, "channel_hub_picker", "local");
    relay.pump();
    pick(&f, relay.ui, "channel_hub_picker", "work");
    let pending = latest(&f, relay.ui, "open_settings");
    assert_eq!(pending["hub"], "work");
    f.send(relay.ui, fresh);
    assert_eq!(
        inspect_mounted(&f, relay.ui).settings(notice)["text"],
        empty_text
    );
    hub.shutdown();
    wait(|| {
        relay.pump_through(|frame| {
            frame["source_op"] == "open_settings" && frame["request_id"] == pending["request_id"]
        })
    });
    let failed = relay.frames.last().unwrap();
    assert_eq!(failed["ok"], false, "{failed}");
    assert_eq!(failed["hub"], "work");
    assert_eq!(
        inspect_mounted(&f, relay.ui).settings("retry_channel_inventory")["enabled"],
        true
    );
    let _ = f.action(json!({"op":"hub_action","action":"reconnect","hub":"work"}));
    let offline = relay.until(|s| s.settings("inbox_control_summary")["text"] == "Hub unavailable");
    assert_eq!(offline.settings("toggle_inbox")["enabled"], false);
}

#[test]
fn failed_initial_inventory_can_be_retried_and_partial_settings_keep_the_result() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["settings_hub"] = json!("personal");
    let mut initial = cfg.clone();
    initial["channels"] = json!([]);
    initial["channel_inventory_status"] = json!("unfetched");
    open_settings(&f, p, &initial, "channels");
    let unknown = inspect(&f, p);
    assert_eq!(
        unknown.settings("channels_managed_notice")["text"],
        "Loading external channels…"
    );
    assert_eq!(
        unknown.settings("inbox_control_summary")["text"],
        "Waiting for inbox status…"
    );
    let mut failed = initial.clone();
    failed["channel_inventory_status"] = json!("error");
    failed["channel_inventory_error"] = json!("Inventory unavailable");
    // Inspect uses stderr; wait for the initial subscription on stdout.
    let subscriptions = || f.frames_for(p, "open_settings").count();
    wait(|| subscriptions() > 0);
    let count = subscriptions();
    f.send(
        p,
        json!({"op":"settings","hub":"personal","settings":failed}),
    );
    assert_eq!(
        inspect(&f, p).settings("retry_channel_inventory")["enabled"],
        false
    );
    f.send(p, json!({"op":"settings","ok":false,"source_op":"open_settings","hub":"personal",
        "request_id":latest(&f,p,"open_settings")["request_id"],"error":failed["channel_inventory_error"],"settings":failed}));
    let unavailable = inspect(&f, p);
    assert!(unavailable.settings("settings_channel:channel").is_null());
    assert_eq!(
        unavailable.settings("channel_inventory_error")["text"],
        "Inventory unavailable"
    );
    assert_eq!(subscriptions(), count);
    let mut unrelated = cfg.clone();
    unrelated["settings_hub"] = json!("work");
    unrelated["launch_at_login"] = json!(true);
    f.send(
        p,
        json!({"op":"settings","hub":"work","settings":unrelated}),
    );
    let unchanged = inspect(&f, p);
    assert_eq!(
        unchanged.settings("channel_inventory_error")["text"],
        "Inventory unavailable"
    );
    assert_eq!(
        unchanged.settings("retry_channel_inventory")["enabled"],
        true
    );
    assert_eq!(subscriptions(), count);
    let retry_key = json!({"op":"test_settings_key","key":"command-2"});
    control(&f, p, "retry_channel_inventory");
    wait(|| subscriptions() > count);
    assert_eq!(subscriptions(), count + 1);

    // The reader can deliver the failed receipt and shortcut in the same batch.
    let mut failed = initial;
    failed["channel_inventory_status"] = json!("error");
    failed["channel_inventory_error"] = json!("Inventory still unavailable");
    let receipt = json!({"op":"settings","ok":false,"source_op":"open_settings","hub":"personal",
        "request_id":latest(&f,p,"open_settings")["request_id"],"error":failed["channel_inventory_error"],"settings":failed});
    f.send_raw(p, format!("{receipt}\n{retry_key}\n").as_bytes());
    wait(|| subscriptions() > count + 1);
    assert_eq!(subscriptions(), count + 2);

    let request = latest(&f, p, "open_settings");
    assert!(request["request_id"].is_string());
    f.send(p, json!({"op":"error","source_op":"open_settings","request_id":"obsolete","error":"Do not release the active subscription"}));
    f.send(p, retry_key.clone());
    inspect(&f, p);
    assert_eq!(subscriptions(), count + 2);
    let receipt = json!({"op":"error","source_op":"open_settings","hub":"personal","request_id":request["request_id"],"error":"Cannot open Settings"});
    f.send_raw(p, format!("{receipt}\n{retry_key}\n").as_bytes());
    wait(|| subscriptions() == count + 3);
    assert_eq!(
        inspect(&f, p).settings("channel_inventory_error")["text"],
        "Cannot open Settings"
    );

    cfg["channel_inventory_status"] = json!("stale");
    f.send(p, json!({"op":"settings","source_op":"open_settings","request_id":latest(&f,p,"open_settings")["request_id"],"ok":true,"hub":"personal","settings":cfg}));
    let stale = inspect(&f, p);
    assert_eq!(
        stale.settings("settings_channel_status:channel")["text"],
        "Status Unknown"
    );
    assert_eq!(stale.settings("more_channel:channel")["enabled"], false);
    cfg["channel_inventory_status"] = json!("current");
    f.send(p, json!({"op":"settings","hub":"personal","settings":cfg}));
    assert_eq!(
        inspect(&f, p).settings("more_channel:channel")["enabled"],
        true
    );
    cfg.as_object_mut().unwrap().remove("channels");
    cfg.as_object_mut()
        .unwrap()
        .remove("channel_inventory_status");
    cfg["launch_at_login"] = json!(true);
    f.send(p, json!({"op":"settings","settings":cfg}));
    let partial = inspect(&f, p);
    assert_eq!(partial["settings_launch_at_login"], true);
    assert!(partial.settings("settings_channel:channel").is_object());
    cfg["channels"] = json!([]);
    cfg["channel_inventory_status"] = json!("current");
    f.send(p, json!({"op":"settings","settings":cfg}));
    let empty = inspect(&f, p);
    assert!(empty.settings("settings_channel:channel").is_null());
    assert_eq!(
        empty.settings("channels_managed_notice")["text"],
        "No external channel plugins are available on this Hub."
    );
}

#[test]
fn work_banner_is_not_owned_by_the_personal_channel_diagnostic() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    open_settings(&f, p, &cfg, "channels");
    let receipt = settlement::rejected_hub_action(
        &f,
        &json!({"op":"hub_action","hub":"work","action":"login"}),
    );
    let error = receipt["error"].as_str().unwrap().to_owned();
    let inventory_error = "channel_inventory_error";
    let banner = "settings_error_label";

    cfg["channel_inventory_error"] = json!(error);
    cfg["settings_hub"] = json!("personal");
    send_ui_fixture(&f, p, json!({"op":"settings","settings":cfg}));
    let personal = inspect(&f, p);
    assert_eq!(personal["settings_channel_hub"], "personal");
    assert_eq!(personal.settings(inventory_error)["text"], error);
    assert!(personal.settings(banner).is_null());

    send_ui_fixture(&f, p, receipt.clone());
    let foreign = inspect(&f, p);
    assert_eq!(foreign["settings_channel_hub"], "personal");
    assert_eq!(foreign.settings(inventory_error)["text"], error);
    assert_eq!(foreign.settings(banner)["text"], error);

    send_ui_fixture(&f, p, json!({"op":"error","error":error}));
    let unscoped = inspect(&f, p);
    assert_eq!(unscoped.settings(inventory_error)["text"], error);
    assert_eq!(unscoped.settings(banner)["text"], error);

    pick(&f, p, "channel_hub_picker", "work");
    cfg["settings_hub"] = json!("work");
    send_ui_fixture(&f, p, json!({"op":"settings","settings":cfg}));
    send_ui_fixture(&f, p, receipt);
    let own = inspect(&f, p);
    assert_eq!(own["settings_channel_hub"], "work");
    assert_eq!(own.settings(inventory_error)["text"], error);
    // Equal text alone does not prove that an unscoped diagnostic belongs to a row.
    assert_eq!(own.settings(banner)["text"], error);
}

#[test]
fn pinned_hub_picker_keeps_its_window_y_and_isolates_each_hubs_scroll_offset() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["hubs"][0]["human_state_status"] = json!("current");
    cfg["hubs"][1]["human_state_status"] = json!("current");
    cfg["hubs"][0]["auth_mode"] = json!("oidc");
    cfg["hubs"][0]["principal_id"] = json!("oidc:https://id.example.com|subject-one");
    let channel = cfg["channels"][0].clone();
    cfg["channels"] = json!([channel.clone(), channel.clone(), channel]);
    cfg["channels"][1]["id"] = json!("alerts");
    cfg["channels"][2]["id"] = json!("updates");
    open_settings(&f, p, &cfg, "channels");
    let before = inspect(&f, p);
    let track = before.settings("channel_hub_picker");
    let bar = before.settings("settings_channel_hub_bar");
    assert_eq!(bar["height"], 38);
    assert_eq!(before.settings("settings_channel_hub_label")["text"], "Hub");
    let y = track["window_y"].as_f64().unwrap();
    assert_eq!(y, 381.0);
    let number = |node: &Value, key: &str| node[key].as_f64().unwrap();
    let assert_pinned = |snapshot: &Value| {
        let bar = snapshot.settings("settings_channel_hub_bar");
        let strip = snapshot.settings("channel_hub_picker");
        let scroll = snapshot.settings("settings_channels_tab");
        assert!(nodes(&bar["children"])
            .iter()
            .any(|n| n["id"] == "channel_hub_picker"));
        assert!(!nodes(&scroll["children"])
            .iter()
            .any(|n| n["id"] == "channel_hub_picker"));
        assert_eq!(number(&strip, "window_y") - y, 0.0);
        assert_eq!(
            number(&scroll, "y") + number(&scroll, "height"),
            number(&bar, "y")
        );
    };
    let offset = |snapshot: &Value| {
        let scroll = snapshot.settings("settings_channels_tab");
        number(&scroll, "document_height")
            - number(&scroll, "content_height")
            - number(&scroll, "content_y")
    };
    let scroll_from_top = |distance: f64| {
        let snapshot = inspect(&f, p);
        let scroll = snapshot.settings("settings_channels_tab");
        let top = number(&scroll, "document_height") - number(&scroll, "content_height");
        assert!(top >= distance);
        f.send(
            p,
            json!({"op":"test_settings_scroll","offset":top - distance}),
        );
    };
    assert_pinned(&before);
    let inbox = before.settings("inbox_control_bar");
    let checkbox = before.settings("inbox_ack_on_delivery");
    let heading = before.settings("external_channels_heading");
    let card = before.settings("settings_channel:channel");
    let gap = |upper: &Value, lower: &Value| {
        number(upper, "y") - number(lower, "y") - number(lower, "height")
    };
    let inbox_gap = gap(&inbox, &checkbox);
    let section_gap = gap(&checkbox, &heading);
    assert!(inbox_gap >= 2.0);
    assert!(section_gap > inbox_gap);
    assert_eq!(heading["font_size"], 13);
    assert!(heading["height"].as_f64().unwrap() >= 16.0);
    assert!(gap(&heading, &card) >= 4.0);
    control(&f, p, "edit_hub_service:channel");
    assert!(inspect(&f, p)
        .settings("save_hub_service:channel")
        .is_object());
    assert_pinned(&inspect(&f, p));
    scroll_from_top(40.0);
    assert_eq!(offset(&inspect(&f, p)), 40.0);
    pick(&f, p, "channel_hub_picker", "work");
    f.send(
        p,
        json!({"op":"settings","hub":"work","settings":cfg.clone()}),
    );
    let work = inspect(&f, p);
    assert_eq!(work["settings_channel_hub"], "work");
    assert_eq!(offset(&work), 0.0);
    assert_pinned(&work);
    scroll_from_top(70.0);
    assert_eq!(offset(&inspect(&f, p)), 70.0);
    pick(&f, p, "channel_hub_picker", "personal");
    let personal = inspect(&f, p);
    assert_eq!(offset(&personal), 40.0);
    assert_pinned(&personal);
    pick(&f, p, "channel_hub_picker", "work");
    let work = inspect(&f, p);
    assert_eq!(offset(&work), 70.0);
    assert_pinned(&work);

    // A same-login OIDC switch on a non-mounted Hub must discard its saved anchor.
    cfg["hubs"][0]["principal_id"] = json!("oidc:https://id.example.com|subject-two");
    f.send(
        p,
        json!({"op":"settings","hub":"work","settings":cfg.clone()}),
    );
    assert_eq!(offset(&inspect(&f, p)), 70.0);
    pick(&f, p, "channel_hub_picker", "personal");
    f.send(
        p,
        json!({"op":"settings","hub":"personal","settings":cfg.clone()}),
    );
    let personal = inspect(&f, p);
    assert_eq!(offset(&personal), 0.0);
    assert_eq!(
        personal.settings("inbox_control_title")["text"],
        "Inbox · @alice"
    );
    assert_eq!(personal.settings("inbox_control_bar")["height"], 50);
    assert_pinned(&personal);

    // The old mounted document must not reintroduce the previous account's offset.
    scroll_from_top(40.0);
    cfg["hubs"][0]["principal_id"] = json!("oidc:https://id.example.com|subject-three");
    f.send(p, json!({"op":"settings","hub":"personal","settings":cfg}));
    assert_eq!(offset(&inspect(&f, p)), 0.0);
    pick(&f, p, "channel_hub_picker", "work");
    assert_eq!(offset(&inspect(&f, p)), 70.0);

    scroll_from_top(0.0);
    let pill = "channel_hub_picker";
    f.send(p, json!({"op":"test_control","id":pill,"focus_only":true}));
    assert_eq!(inspect(&f, p).settings(pill)["focused"], true);
    f.send(p, json!({"op":"test_tab","surface":"settings"}));
    assert_eq!(
        inspect(&f, p).settings("edit_inbox_handle")["focused"],
        true
    );
    f.send(p, json!({"op":"test_tab","surface":"settings"}));
    assert_eq!(inspect(&f, p).settings("toggle_inbox")["focused"], true);
    f.send(p, json!({"op":"test_tab","surface":"settings"}));
    assert_eq!(
        inspect(&f, p).settings("inbox_ack_on_delivery")["focused"],
        true
    );
    for expected in ["toggle_inbox", "edit_inbox_handle", pill] {
        f.send(
            p,
            json!({"op":"test_tab","surface":"settings","backward":true}),
        );
        assert_eq!(inspect(&f, p).settings(expected)["focused"], true);
    }
    f.send(
        p,
        json!({"op":"test_control","id":"inbox_ack_on_delivery","focus_only":true}),
    );
    let mut reached_personal = false;
    let mut reached_service = false;
    for _ in 0..12 {
        f.send(p, json!({"op":"test_tab","surface":"settings"}));
        let s = inspect_mounted(&f, p);
        reached_personal |= s["field_editors"][0]["id"] == "channel_field:channel:account";
        if s.settings("edit_hub_service:channel")["focused"] == true {
            assert!(
                reached_personal,
                "Tab reached the shared service before the personal editor"
            );
            reached_service = true;
            break;
        }
    }
    assert!(reached_personal && reached_service);
}

#[test]
fn inbox_acknowledgement_uses_committed_value_and_serializes_inbox_cas() {
    let (f, p) = ui_fixture();
    let id = "inbox_ack_on_delivery";
    let mut cfg = settings();
    cfg["hubs"][0]["human_state_status"] = json!("stale");
    cfg["hubs"][0]["principal_id"] = json!("oidc:https://id.example.com|alice");
    cfg["hubs"][0]["human_control_revision"] = json!(4);
    cfg["hubs"][0]["human_listener_id"] = json!("inbox");
    cfg["hubs"][0]["human_can_set_scope"] = json!(true);
    cfg["hubs"][0]["supports_workspace_scope"] = json!(true);
    open_settings(&f, p, &cfg, "channels");
    let assert_checkbox = |snapshot: &Value, enabled: bool, checked: bool| {
        let checkbox = snapshot.settings(id);
        assert_compact_checkbox(&checkbox);
        assert_eq!(checkbox["enabled"], enabled);
        assert_eq!(checkbox["can_become_key_view"], enabled);
        assert_eq!(checkbox["accessibility_value"], u8::from(checked));
    };
    assert_checkbox(&inspect(&f, p), false, true);
    control(&f, p, id);
    inspect(&f, p);
    assert_eq!(f.frames_for(p, "human_inbox_update").count(), 0);

    cfg["hubs"][0]["human_state_status"] = json!("current");
    let mut live = state_with_settings(cfg.clone());
    live["hubs"][0]["human_ack_on_delivery"] = json!(false);
    send_ui_fixture(&f, p, live);
    assert_checkbox(&inspect(&f, p), true, false);
    cfg["hubs"][0]["human_ack_on_delivery"] = json!(true);
    f.send(p, json!({"op":"settings","settings":cfg}));
    assert_checkbox(&inspect(&f, p), true, true);
    for (index, enabled) in [false, true].into_iter().enumerate() {
        control(&f, p, id);
        let pending = inspect(&f, p);
        assert_checkbox(&pending, false, !enabled);
        for sibling in ["toggle_inbox", "scope:inbox"] {
            assert_eq!(pending.settings(sibling)["enabled"], false);
            control(&f, p, sibling);
        }
        control(&f, p, id);
        inspect(&f, p);
        assert_eq!(f.frames_for(p, "human_inbox_update").count(), index + 1);
        let action = latest(&f, p, "human_inbox_update");
        assert_eq!(action["hub"], "personal");
        assert_eq!(action["principal_id"], cfg["hubs"][0]["principal_id"]);
        assert_eq!(action["expected_control_revision"], 4 + index);
        assert_eq!(action["ack_on_delivery"], enabled);
        assert!(action.get("scope").is_none());
        assert!(action.get("paused").is_none());
        assert_eq!(pending["pending_controls"], json!([action["request_id"]]));

        cfg["hubs"][0]["human_ack_on_delivery"] = json!(enabled);
        cfg["hubs"][0]["human_control_revision"] = json!(5 + index);
        f.send(p, json!({"op":"settings","source_op":"human_inbox_update","request_id":action["request_id"],"ok":true,"settings":cfg}));
        assert_checkbox(&inspect(&f, p), true, enabled);
    }

    control(&f, p, "toggle_inbox");
    assert_checkbox(&inspect(&f, p), false, true);
    control(&f, p, id);
    inspect(&f, p);
    assert_eq!(f.frames_for(p, "human_inbox_update").count(), 3);
    cfg["hubs"][0]["principal_id"] = json!("oidc:https://id.example.com|another-account");
    f.send(p, json!({"op":"settings","settings":cfg}));
    let switched = inspect(&f, p);
    assert_checkbox(&switched, true, true);
    assert_eq!(switched["pending_controls"], json!([]));
}

#[test]
fn real_daemon_failed_channel_test_projects_settings_without_a_duplicate_banner() {
    let f = Fixture::new(json!({}));
    let plugin = f.state.join("plugins/channel");
    fs::create_dir_all(&plugin).unwrap();
    fs::write(
        plugin.join("driver.py"),
        r#"
import json, sys
for line in sys.stdin:
    request = json.loads(line)
    if request['op'] == 'shutdown':
        break
    if request['op'] != 'test':
        continue
    credential = request['hub_config']['credential']
    failure = {'rejected': 'invalid_grant', 'missing': 'bearer token required'}.get(credential)
    reply = {'op': 'rpc_result', 'req_id': request['req_id'], 'ok': failure is None}
    if failure is not None:
        reply['error'] = failure
    else:
        reply.update(detail='Fixture test succeeded', service_label='@fixture')
    print(json.dumps(reply), flush=True)
"#,
    )
    .unwrap();
    fs::write(plugin.join("plugin.json"), json!({
        "id":"channel", "kind":"human-channel", "scope":"hub", "displayName":"Messenger",
        "command":["python3","./driver.py"],
        "pairing":{"supported":true},
        "fields":[
            {"key":"credential","label":"Gateway Token","scope":"hub","type":"secret","required":true},
            {"key":"address","label":"Personal Address","scope":"user","type":"string","required":true}
        ]
    }).to_string()).unwrap();
    let mut cycle = RelayLoop::new(&f);
    cycle.until(|s| s.menu("header").is_object());
    cycle.control("open_settings");
    cycle.control("settings_tab:channels");
    cycle.until(|s| !s.settings("save_hub_service:channel").is_null());
    cycle.input("channel_field:channel:credential", "valid");
    cycle.control("save_hub_service:channel");
    cycle.until(|s| !s.settings("channel_field:channel:address").is_null());
    cycle.input("channel_field:channel:address", "personal-room");
    cycle.control("save_channel:channel");
    cycle.until(|s| !s.settings("channel_summary:channel").is_null());
    cycle.control("test_channel:channel");
    cycle.until(|s| {
        s.settings("settings_channel_detail:channel")["text"] == "Fixture test succeeded"
    });
    let old_result = cycle
        .frames
        .iter()
        .rev()
        .find(|frame| frame["op"] == "channel_test_result")
        .unwrap()
        .clone();
    for (credential, message) in [
        ("rejected", "Sign in to this Hub again in Cito."),
        (
            "missing",
            "Check the Hub access settings in Settings → Hubs & Network.",
        ),
    ] {
        cycle.control("edit_hub_service:channel");
        cycle.input("channel_field:channel:credential", credential);
        cycle.control("save_hub_service:channel");
        cycle.until(|s| s.settings("edit_hub_service:channel")["text"] == "Manage Service…");
        cycle.control("test_channel:channel");
        let failed =
            cycle.until(|s| s.settings("settings_channel_detail:channel")["text"] == message);
        assert_eq!(
            failed.settings("settings_channel_detail:channel")["tooltip"],
            message
        );
        assert!(failed.settings("settings_error_banner").is_null());
        assert_eq!(failed["pending_controls"], json!([]));
    }
    let request_id = cycle
        .results
        .iter()
        .rev()
        .find(|(a, _, _)| a["op"] == "channel_test")
        .unwrap()
        .0["request_id"]
        .clone();
    wait(|| {
        cycle.pump();
        cycle
            .frames
            .iter()
            .any(|frame| frame["request_id"] == request_id && frame["op"] == "settings")
    });
    let frames: Vec<_> = cycle
        .frames
        .iter()
        .filter(|frame| frame["request_id"] == request_id)
        .collect();
    assert_eq!(frames[0]["op"], "channel_test_result");
    assert_eq!(frames[0]["ok"], false);
    assert!(frames.iter().skip(1).any(|frame| frame["op"] == "settings"
        && frame["committed"] == false
        && frame["settings"].is_object()));
    // Replay an actual daemon receipt into a fresh UI process. Its canonical
    // settings remain authoritative because it owns no request from the old UI.
    let fresh_ui = start(&f);
    let mut fresh_state = cycle
        .frames
        .iter()
        .rev()
        .find(|frame| frame["op"] == "state")
        .unwrap()
        .clone();
    fresh_state["settings"] = frames
        .iter()
        .find(|frame| frame["op"] == "settings")
        .unwrap()["settings"]
        .clone();
    f.send(fresh_ui, fresh_state);
    control(&f, fresh_ui, "open_settings");
    control(&f, fresh_ui, "settings_tab:channels");
    let baseline = inspect(&f, fresh_ui).settings("settings_channel_detail:channel");
    f.send(fresh_ui, old_result);
    let stale = inspect(&f, fresh_ui);
    assert_eq!(
        stale.settings("settings_channel_detail:channel")["text"],
        baseline["text"]
    );
    assert_ne!(
        stale.settings("settings_channel_detail:channel")["text"],
        "Fixture test succeeded"
    );
    f.action_ok(json!({"op":"setup_save_hub","name":"work","url":format!("http://127.0.0.1:{}",port()),"set_default":false}));
    f.action_ok(json!({"op":"setup_toggle_hub","hub":"local","enabled":false}));
    // Dispatch from the still-mounted old generation before pumping its refresh.
    channel_menu(&f, cycle.ui, "more_channel:channel", "Unpair");
    cycle.control("confirmation_accept");
    let removed = cycle.until(|s| {
        s.settings("settings_channel:channel").is_null() && s["pending_controls"] == json!([])
    });
    assert_eq!(removed["pending_controls"], json!([]));
    let (action, _, rejected) = cycle
        .results
        .iter()
        .rev()
        .find(|(a, _, _)| a["op"] == "channel_unpair")
        .unwrap();
    assert_eq!(rejected["error_code"], "CHANNEL_AUTHORITY_MISMATCH");
    assert_eq!(rejected["committed"], false);
    assert!(cycle
        .frames
        .iter()
        .any(|frame| frame["request_id"] == action["request_id"]
            && frame["op"] == "settings"
            && frame["ok"] == false
            && frame["settings"].is_object()));
}

#[test]
fn real_daemon_channel_test_owns_only_its_matching_inventory_warning() {
    for (editor, expand_target) in [("channel", true), ("sibling", true), ("sibling", false)] {
        check_mounted_test_warning(editor, expand_target);
    }
}

fn check_mounted_test_warning(editor: &str, expand_target: bool) {
    let host = Fixture::new(json!({}));
    for id in ["channel", "sibling"] {
        let plugin = host.state.join("hub/plugins").join(id);
        fs::create_dir_all(&plugin).unwrap();
        fs::write(plugin.join("plugin.json"), json!({
            "id":id, "kind":"human-channel", "scope":"hub", "displayName":id,
            "command":["python3",root().join("crates/cito-native/tests/hub/channel.py")],
            "fields":[
                {"key":"credential","label":"Gateway Token","scope":"hub","type":"secret","required":true},
                {"key":"address","label":"Personal Address","scope":"user","type":"string","required":true}
            ]
        }).to_string()).unwrap();
    }
    let (_, hub_port) = host.hub();
    let proxy_port = port();
    let f = Fixture::new(json!({
        "hubs":{"local":{"url":"local://"},"work":{"url":format!("http://127.0.0.1:{proxy_port}"),"user":"alice"}},
        "default_hub":"work"
    }));
    let fault = f.dir.join("inventory-fault");
    // Forward real Hub RPCs, then fail only the inventory reads after the test commits.
    let proxy = f.spawn("python3", &[
        "-c",
        r#"
import http.server, json, pathlib, socketserver, sys, urllib.request
fault = pathlib.Path(sys.argv[3])
class Proxy(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def do_POST(self):
        body = self.rfile.read(int(self.headers['Content-Length']))
        op = json.loads(body)['op']
        if op == 'human_channels_list' and fault.exists():
            result = json.dumps({'ok': False, 'error': {'code': 'INVALID_INPUT', 'message': fault.read_text()}}).encode()
        else:
            request = urllib.request.Request('http://127.0.0.1:' + sys.argv[2] + '/v1/rpc', data=body,
                headers={'Content-Type': 'application/json', 'X-Cito-User': self.headers['X-Cito-User']})
            with urllib.request.urlopen(request, timeout=3) as response: result = response.read()
            if op == 'human_channels_test': fault.write_text('Inventory refresh failed.')
        self.send_response(200)
        self.send_header('Content-Length', str(len(result)))
        self.end_headers()
        self.wfile.write(result)
# Bind loopback without HTTPServer's reverse DNS lookup.
class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True
server = Server(('127.0.0.1', int(sys.argv[1])), Proxy)
print(json.dumps({'op': 'ready'}), flush=True)
server.serve_forever()
"#,
        &proxy_port.to_string(), &hub_port.to_string(), fault.to_str().unwrap()
    ], &[]);
    wait(|| f.frames_for(proxy, "ready").next().is_some());
    let mut cycle = RelayLoop::new(&f);
    cycle.until(|s| s.menu("header").is_object());
    for id in ["channel", "sibling"] {
        f.action_ok(
            json!({"op":"channel_save","hub":"work","channel_id":id,"enabled":true,
            "values":{"credential":"valid","address":"personal-room"}}),
        );
    }
    cycle.control("open_settings");
    cycle.control("settings_tab:channels");
    let test_id = "test_channel:channel";
    let detail_id = "settings_channel_detail:channel";
    let error_id = "channel_inventory_error";
    cycle.until(|s| s.settings(test_id)["enabled"] == true);
    if expand_target {
        cycle.control("edit_user_channel:channel");
    }
    if editor != "channel" {
        cycle.control("edit_user_channel:sibling");
    }
    let field = format!("channel_field:{editor}:address");
    f.send(cycle.ui, json!({"op":"test_focus_field","id":field}));
    let before = inspect(&f, cycle.ui);
    let field_editor = &before["field_editors"][0];
    assert_eq!(field_editor["id"], field);
    assert_eq!(field_editor["attached"], true);
    assert!(before.settings(detail_id).is_null());
    assert_eq!(
        before.settings("channel_field:channel:address").is_object(),
        expand_target
    );
    let assert_still_editing = |s: &Value, initial: &Value, stage: &str| {
        let field_editor = &initial["field_editors"][0];
        assert_eq!(
            s["settings_rebuild_deferred"], true,
            "{editor}/{expand_target}: {stage}"
        );
        assert_eq!(
            s.settings(&field)["instance"],
            initial.settings(&field)["instance"]
        );
        for key in [
            "id",
            "instance",
            "attached",
            "selection_location",
            "selection_length",
        ] {
            assert_eq!(s["field_editors"][0][key], field_editor[key], "{key}");
        }
    };
    cycle.control(test_id);
    let request = latest(&f, cycle.ui, "channel_test");
    let expected = ["state", "channel_test_result", "settings"];
    let matches_request = |frame: &Value, op: &str| {
        let request_id = if op == "state" {
            &frame["settings"]["channel_inventory_test_request_id"]
        } else {
            &frame["request_id"]
        };
        frame["op"] == op && request_id == &request["request_id"]
    };
    // The projection and receipts can arrive separately. Stop at the last
    // matching frame without relaying later, independent inventory updates.
    wait(|| {
        cycle.pump_through(|frame| expected.iter().any(|op| matches_request(frame, op)));
        expected
            .iter()
            .all(|op| cycle.frames.iter().any(|frame| matches_request(frame, op)))
    });
    let matched = inspect(&f, cycle.ui);
    let receipts: Vec<_> = cycle
        .frames
        .iter()
        .filter(|frame| frame["request_id"] == request["request_id"])
        .collect();
    assert_eq!(receipts[0]["op"], "channel_test_result");
    assert_eq!(receipts[0]["ok"], true);
    let warning = receipts[0]["maintenance_warning"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(warning.contains("Inventory refresh failed."));
    assert_eq!(receipts[1]["op"], "settings");
    assert_eq!(receipts[1]["source_op"], "channel_test");
    assert_eq!(receipts[1]["settings"]["channel_inventory_error"], warning);
    assert_eq!(
        receipts[1]["settings"]["channel_inventory_test_request_id"],
        request["request_id"]
    );
    assert_eq!(receipts[1]["settings"]["channels"][0]["status"], "ready");
    let detail = receipts[0]["detail"].clone();
    let assert_advisory = |s: &Value, stage: &str| {
        let label = s.settings(detail_id);
        assert_eq!(label["text"], detail);
        assert_eq!(label["tooltip"], detail);
        assert_eq!(label["diagnostic_tone"], "advisory");
        assert_eq!(label["hidden"], false);
        assert!(label["height"].as_f64().unwrap() >= 14.0);
        let personal = s.settings("stratum_user:channel");
        assert!(
            label["y"].as_f64().unwrap()
                >= personal["y"].as_f64().unwrap() + personal["height"].as_f64().unwrap()
        );
        let service = s.settings("stratum_hub:channel");
        let card = s.settings("settings_channel:channel");
        assert!(
            card["y"].as_f64().unwrap()
                >= service["y"].as_f64().unwrap() + service["height"].as_f64().unwrap()
        );
        assert!(s.settings("settings_error_banner").is_null());
        assert_eq!(
            s.settings(test_id)["enabled"],
            false,
            "{editor}/{expand_target}: {stage}: {}",
            s.settings(test_id)
        );
    };
    assert_advisory(&matched, "matched");
    assert!(matched.settings(error_id).is_null());
    assert_still_editing(&matched, &before, "matched");
    let card = "settings_channel:channel";
    let growth = matched.settings("settings_channel_detail:channel")["height"]
        .as_f64()
        .unwrap();
    assert!(growth >= 13.0);
    assert_eq!(
        matched.settings(card)["height"].as_f64().unwrap(),
        before.settings(card)["height"].as_f64().unwrap() + growth
    );
    let scroll = "settings_channels_tab";
    assert_eq!(
        matched.settings(scroll)["document_height"]
            .as_f64()
            .unwrap(),
        before.settings(scroll)["document_height"].as_f64().unwrap() + growth
    );
    assert_eq!(matched.settings(test_id)["text"], "Send Test");
    assert_eq!(matched.settings("test_channel:sibling")["enabled"], false);
    assert_eq!(matched.settings("more_channel:channel")["enabled"], false);
    assert_eq!(matched["pending_controls"], json!([]));

    // Rebuilding the document without another read must not lose ownership.
    let initial = if editor == "channel" {
        f.send(cycle.ui, json!({"op":"test_end_editing"}));
        let flushed = inspect(&f, cycle.ui);
        assert_eq!(flushed["settings_rebuild_deferred"], false);
        assert_advisory(&flushed, "matched after editor flush");
        assert!(flushed.settings(error_id).is_null());
        // Failed inventory retained the rows but withdrew the editing grant.
        // A mounted editor can finish; a rebuilt row cannot start another.
        f.send(cycle.ui, json!({"op":"test_focus_field","id":field}));
        let denied = inspect(&f, cycle.ui);
        assert_ne!(denied.settings(&field)["editable"], true);
        assert!(denied["field_editors"].as_array().unwrap().is_empty());
        None
    } else {
        Some(before)
    };
    let assert_editor_lifecycle = |s: &Value, stage: &str| {
        if let Some(initial) = &initial {
            assert_still_editing(s, initial, stage);
        } else {
            assert_eq!(s["settings_rebuild_deferred"], false, "{stage}");
            assert!(s["field_editors"].as_array().unwrap().is_empty(), "{stage}");
        }
    };
    // The first autonomous retry changes only provenance, not the diagnostic or rows.
    let assert_independent = |s: &Value| {
        assert_advisory(s, "independent inventory error");
        assert_eq!(s.settings(error_id)["text"], warning);
        assert_eq!(s.settings(error_id)["diagnostic_tone"], "error");
        assert_eq!(s.settings(error_id)["hidden"], false);
    };
    let repeated = cycle.until(|s| s.settings(error_id)["text"] == warning);
    assert_independent(&repeated);
    assert_editor_lifecycle(&repeated, "independent retry");
    let independent = cycle
        .frames
        .iter()
        .rev()
        .find(|frame| {
            frame["settings"]["channel_inventory_error"] == warning && frame["request_id"].is_null()
        })
        .unwrap();
    assert!(independent["settings"]["channel_inventory_test_request_id"].is_null());

    let distinct = "Another inventory check failed.";
    let replacement = f.dir.join("next-inventory-fault");
    fs::write(&replacement, distinct).unwrap();
    fs::rename(replacement, &fault).unwrap();
    let unmatched = cycle.until(|s| {
        s.settings(error_id)["text"]
            .as_str()
            .is_some_and(|text| text.contains(distinct))
    });
    assert_editor_lifecycle(&unmatched, "distinct failure");
    let error = unmatched.settings(error_id);
    let card = unmatched.settings("settings_channel:channel");
    assert_eq!(error["diagnostic_tone"], "error");
    assert!(
        error["y"].as_f64().unwrap()
            >= card["y"].as_f64().unwrap() + card["height"].as_f64().unwrap()
    );
    assert_eq!(unmatched.settings(detail_id)["diagnostic_tone"], "advisory");
    assert_eq!(unmatched.settings(test_id)["enabled"], false);

    fs::write(&fault, "Inventory refresh failed.").unwrap();
    let restored = cycle.until(|s| s.settings(error_id)["text"] == warning);
    assert_independent(&restored);
    assert_editor_lifecycle(&restored, "restored failure");
    f.send(cycle.ui, json!({"op":"test_end_editing"}));
    let flushed = inspect(&f, cycle.ui);
    assert_eq!(flushed["settings_rebuild_deferred"], false);
    assert_independent(&flushed);
    assert_eq!(f.frames_for(cycle.ui, "channel_test").count(), 1);
    fs::remove_file(&fault).unwrap();
    let recovered = cycle.until(|s| s.settings(test_id)["enabled"] == true);
    assert!(recovered.settings(error_id).is_null());
}

#[test]
fn multi_frame_channel_receipts_preserve_pairing_and_latest_test_feedback() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    let frame = state_with_settings(cfg.clone());
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");
    control(&f, p, "pair_channel:channel");
    let pair = latest(&f, p, "channel_pair");
    f.send(p, json!({"op":"pair_code","hub":"personal","channel_id":"channel","request_id":pair["request_id"],"instruction":"Send the pairing command","pairing_command":"/start example-code","pairing_url":"https://example.com/pair"}));
    let first = inspect(&f, p);
    let copy = first.settings("copy_pair_command:channel");
    assert_eq!(copy["text"], "✓ Copied");
    let mut warning = json!({"op":"settings","source_op":"channel_pair","hub":"work","channel_id":"channel","request_id":pair["request_id"],"ok":true,"committed":true,"warning":"Pairing started. Refresh is temporarily unavailable."});
    send_ui_fixture(&f, p, warning.clone());
    assert!(inspect(&f, p).settings("settings_error_banner").is_null());
    warning["hub"] = json!("personal");
    send_ui_fixture(&f, p, warning.clone());
    let settled = inspect(&f, p);
    assert_eq!(
        settled.settings("settings_error_label")["text"],
        warning["warning"]
    );
    assert_eq!(
        settled.settings("pairing_instruction:channel")["text"],
        "Send the pairing command"
    );
    assert_eq!(settled["pending_controls"], json!([]));
    f.send(p, json!({"op":"test_settings_key","key":"escape"}));
    warning["warning"] = json!("Duplicate pairing receipt");
    send_ui_fixture(&f, p, warning);
    assert!(inspect(&f, p).menu("menu_error_row").is_null());
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:apps");
    control(&f, p, "settings_tab:channels");
    control(&f, p, "copy_pair_command:channel");
    cfg["channels"][0]["configured"] = json!(true);
    cfg["channels"][0]["status"] = json!("ready");
    cfg["channels"][0]["fields"][1]["value"] = json!("account");
    for degraded in [false, true] {
        cfg["channel_inventory_status"] = json!(if degraded { "error" } else { "current" });
        cfg["channel_inventory_error"] = if degraded {
            json!("Refresh temporarily unavailable")
        } else {
            Value::Null
        };
        let request = if degraded {
            latest(&f, p, "open_settings")["request_id"].clone()
        } else {
            pair["request_id"].clone()
        };
        f.send(p, json!({"op":"settings","hub":"personal","source_op":if degraded { "open_settings" } else { "channel_pair" },"request_id":request,"settings":cfg,"ok":true}));
        let second = inspect(&f, p);
        assert_eq!(
            second.settings("pairing_instruction:channel")["text"],
            "Send the pairing command"
        );
        assert_eq!(
            second.settings("copy_pair_command:channel")["text"],
            "✓ Copied"
        );
        control(&f, p, "copy_pair_command:channel");
        assert_eq!(inspect(&f, p)["clipboard"], "/start example-code");
    }
    let disabled = inspect(&f, p).settings("test_channel:channel");
    assert_eq!(disabled["enabled"], false);
    assert_eq!(
        disabled["tooltip"],
        "Reload the channel settings before sending a test."
    );
    cfg["channel_inventory_error"] = Value::Null;
    cfg["channel_inventory_status"] = json!("current");
    f.send(p, json!({"op":"settings","settings":cfg}));
    control(&f, p, "test_channel:channel");
    let test = latest(&f, p, "channel_test");
    let testing = inspect(&f, p).settings("test_channel:channel");
    assert_eq!(testing["enabled"], false);
    assert_eq!(
        testing["tooltip"],
        "A test is already in progress for this channel."
    );
    f.send(p, json!({"op":"channel_test_result","hub":"personal","channel_id":"channel","request_id":test["request_id"],"ok":false,"detail":"Current test failed"}));
    cfg["channels"][0]["warning"] = json!(true);
    cfg["channels"][0]["detail"] = json!("Older health observation");
    cfg["launch_at_login"] = json!(true);
    f.send(p, json!({"op":"settings","source_op":"channel_test","request_id":test["request_id"],"channel_id":"channel","settings":cfg,"ok":false}));
    let second = inspect(&f, p);
    // The terminal test result already consumed this request; its late
    // correlated Settings frame cannot overwrite the current projection.
    assert_eq!(second["settings_launch_at_login"], false);
    assert_eq!(
        second.settings("settings_channel_detail:channel")["text"],
        "Current test failed"
    );
    assert_eq!(
        second.settings("settings_error_label")["text"],
        "Pairing started. Refresh is temporarily unavailable."
    );
    f.send(p, json!({"op":"channel_test_result","hub":"personal","channel_id":"channel","request_id":"previous-ui-generation","ok":true,"detail":"Stale test succeeded"}));
    let stale = inspect(&f, p);
    assert_eq!(
        stale.settings("settings_channel_detail:channel")["text"],
        "Current test failed"
    );
    assert_eq!(stale["pending_controls"], json!([]));
}

#[test]
fn committed_channel_test_warnings_stay_advisory_with_or_without_detail() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    open_settings(&f, p, &cfg, "channels");
    let field = "channel_field:channel:account";
    input(&f, p, field, "account");
    control(&f, p, "test_channel:channel");
    let test = latest(&f, p, "channel_test");
    let warning = "History refresh failed.";
    send_fixture(
        &f,
        p,
        json!({"op":"settings","source_op":"channel_test","hub":"personal","channel_id":"channel","request_id":test["request_id"],"ok":true,"committed":true,"warning":warning}),
    );
    let receipt = inspect(&f, p);
    assert_eq!(receipt.settings("settings_error_label")["text"], warning);
    assert_eq!(
        receipt.settings("settings_error_label")["diagnostic_tone"],
        "advisory"
    );
    assert!(receipt
        .settings("settings_channel_detail:channel")
        .is_null());

    control(&f, p, "test_channel:channel");
    let test = latest(&f, p, "channel_test");
    // An existing inventory diagnostic cannot belong to a subsequent test.
    cfg["channel_inventory_status"] = json!("error");
    cfg["channel_inventory_error"] = json!(format!("  {warning}  "));
    f.send(p, json!({"op":"settings","hub":"personal","settings":cfg}));
    assert_eq!(
        inspect(&f, p).settings("channel_inventory_error")["diagnostic_tone"],
        "error"
    );
    f.send(p, json!({"op":"test_focus_field","id":field}));
    let before = inspect(&f, p);
    let focused = |snapshot: &Value| {
        snapshot["field_editors"]
            .as_array()
            .unwrap()
            .iter()
            .find(|editor| editor["id"] == field)
            .unwrap()["instance"]
            .clone()
    };
    let result = json!({"op":"channel_test_result","source_op":"channel_test","hub":"personal","channel_id":"channel","request_id":test["request_id"],"ok":true,"detail":"Test sent","maintenance_warning":format!("  {warning}\n")});
    f.send(p, result);
    let mounted = inspect(&f, p);
    assert_eq!(focused(&mounted), focused(&before));
    let assert_advisory = |snapshot: &Value| {
        let detail = snapshot.settings("settings_channel_detail:channel");
        assert_eq!(detail["text"], format!("Test sent; {warning}"));
        assert_eq!(detail["diagnostic_tone"], "advisory");
        assert_ne!(
            snapshot.settings("settings_channel_status:channel")["tooltip"],
            "Error"
        );
        assert!(snapshot.settings("settings_error_banner").is_null());
        assert_eq!(
            snapshot.settings("channel_inventory_error")["text"],
            cfg["channel_inventory_error"]
        );
        assert_eq!(
            snapshot.settings("channel_inventory_error")["diagnostic_tone"],
            "error"
        );
        assert_eq!(snapshot.settings("test_channel:channel")["enabled"], false);
    };
    assert_advisory(&mounted);
    f.send(p, json!({"op":"test_end_editing"}));
    control(&f, p, "settings_tab:apps");
    control(&f, p, "settings_tab:channels");
    assert_advisory(&inspect(&f, p));
}

#[test]
fn same_name_channel_authority_change_discards_edits_pairing_and_test_receipts() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["hubs"][0]["auth_mode"] = json!("oidc");
    cfg["hubs"][0]["principal_id"] = json!("oidc:https://id.example.com|subject-one");
    open_settings(&f, p, &cfg, "channels");
    let field = "channel_field:channel:account";
    for (key, next) in [
        ("url", "https://hub.example.com"),
        ("principal_id", "oidc:https://id.example.com|subject-two"),
        ("principal_id", ""),
        ("auth_mode", "token"),
        ("user", "bob"),
    ] {
        input(&f, p, field, "previous account");
        control(&f, p, "pair_channel:channel");
        let pair = latest(&f, p, "channel_pair");
        let command = "/start previous-account";
        f.send(p, json!({"op":"pair_code","hub":"personal","channel_id":"channel","request_id":pair["request_id"],"instruction":"Previous account pairing code","pairing_command":command}));
        control(&f, p, "test_channel:channel");
        let request = latest(&f, p, "channel_test");
        let result = json!({"op":"channel_test_result","hub":"personal","channel_id":"channel","request_id":request["request_id"],"ok":true,"detail":"Previous account test"});
        send_ui_fixture(&f, p, result.clone());
        control(&f, p, "test_channel:channel");
        let pending = latest(&f, p, "channel_test");
        f.send(p, json!({"op":"test_focus_field","id":field}));
        let before = inspect(&f, p);
        assert_eq!(before.settings(field)["text"], "previous account");
        assert_eq!(
            before.settings("settings_channel_detail:channel")["text"],
            result["detail"]
        );
        assert_eq!(
            before.settings("pairing_instruction:channel")["text"],
            "Previous account pairing code"
        );
        assert_eq!(before["clipboard"], command);
        // An unrelated user copy wins, even if it contains exactly the same text.
        let user_replaced_clipboard = key == "url";
        if user_replaced_clipboard {
            f.send(p, json!({"op":"test_clipboard","text":command}));
        }
        cfg["hubs"][0][key] = json!(next);
        if key == "auth_mode" {
            cfg["hubs"][0]
                .as_object_mut()
                .unwrap()
                .remove("principal_id");
        }
        if key == "user" {
            let mut empty_inventory = cfg.clone();
            empty_inventory["channels"] = json!([]);
            f.send(p, json!({"op":"settings","settings":empty_inventory}));
            let switched = inspect(&f, p);
            assert_eq!(
                switched.settings("inbox_control_title")["text"],
                "Inbox · @bob"
            );
            assert!(switched.settings("settings_channel:channel").is_null());
        }
        f.send(p, json!({"op":"settings","settings":cfg}));
        let mut late = result;
        late["request_id"] = pending["request_id"].clone();
        late["maintenance_warning"] = json!("Previous account inventory failed.");
        send_ui_fixture(&f, p, late);
        let fresh = inspect(&f, p);
        assert_eq!(fresh.settings(field)["text"], "");
        assert!(fresh.settings("pairing_instruction:channel").is_null());
        assert!(fresh.settings("settings_channel_detail:channel").is_null());
        assert!(fresh.settings("settings_error_banner").is_null());
        assert_eq!(
            fresh["clipboard"],
            if user_replaced_clipboard { command } else { "" }
        );
        assert_eq!(fresh["pending_controls"], json!([]));
    }
}

#[test]
fn oidc_username_rename_keeps_channel_drafts_pairing_and_test_receipts() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["hubs"][0]["auth_mode"] = json!("oidc");
    cfg["hubs"][0]["principal_id"] = json!("oidc:https://id.example.com|subject-one");
    cfg["channels"][0]["status"] = json!("pairing_pending");
    open_settings(&f, p, &cfg, "channels");
    let field = "channel_field:channel:account";
    input(&f, p, field, "account draft");
    control(&f, p, "pair_channel:channel");
    let pair = latest(&f, p, "channel_pair");
    let instruction = "Send the pairing command";
    f.send(p, json!({"op":"pair_code","hub":"personal","channel_id":"channel","request_id":pair["request_id"],"instruction":instruction}));
    control(&f, p, "test_channel:channel");
    let send_result = |request: &Value, detail: &str| {
        f.send(p, json!({"op":"channel_test_result","hub":"personal","channel_id":"channel","request_id":request["request_id"],"ok":true,"detail":detail}));
    };
    send_result(&latest(&f, p, "channel_test"), "First test sent");
    let assert_editor = |snapshot: &Value, detail: &str| {
        assert_eq!(snapshot.settings(field)["text"], "account draft");
        assert_eq!(
            snapshot.settings("pairing_instruction:channel")["text"],
            instruction
        );
        assert_eq!(
            snapshot.settings("settings_channel_detail:channel")["text"],
            detail
        );
    };
    assert_editor(&inspect(&f, p), "First test sent");
    control(&f, p, "test_channel:channel");
    let pending = latest(&f, p, "channel_test");
    cfg["hubs"][0]["user"] = json!("alice-renamed");
    f.send(p, json!({"op":"settings","settings":cfg}));
    let renamed = inspect(&f, p);
    assert_eq!(
        renamed.settings("inbox_control_title")["text"],
        "Inbox · @alice-renamed"
    );
    assert_editor(&renamed, "First test sent");
    send_result(&pending, "Second test sent");
    assert_editor(&inspect(&f, p), "Second test sent");
}

#[test]
fn personal_save_that_configures_channel_preserves_a_newer_draft() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    open_settings(&f, p, &cfg, "channels");
    let field = "channel_field:channel:account";
    input(&f, p, field, "submitted");
    control(&f, p, "save_channel:channel");
    let request = latest(&f, p, "channel_save");
    input(&f, p, field, "newer");
    cfg["channels"][0]["configured"] = json!(true);
    cfg["channels"][0]["fields"][1]["value"] = json!("submitted");
    f.send(p, json!({"op":"settings","settings":cfg,"source_op":"channel_save","request_id":request["request_id"],"ok":true}));
    assert_eq!(inspect(&f, p).settings(field)["text"], "newer");
    control(&f, p, "save_channel:channel");
    let request = latest(&f, p, "channel_save");
    assert_eq!(request["values"]["account"], "newer");
    cfg["channels"][0]["fields"][1]["value"] = json!("newer");
    f.send(p, json!({"op":"settings","settings":cfg,"source_op":"channel_save","request_id":request["request_id"],"ok":true}));
    assert_eq!(
        inspect(&f, p).settings("channel_summary:channel")["text"],
        "newer · ✓ Saved"
    );
}

#[test]
fn oversized_channel_submission_preserves_drafts_without_pending_or_transport_effects() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    let mut second = cfg["channels"][0]["fields"][1].clone();
    second["key"] = json!("second");
    second["label"] = json!("Second address");
    cfg["channels"][0]["fields"]
        .as_array_mut()
        .unwrap()
        .push(second);
    let frame = state_with_settings(cfg);
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");
    let draft = "a".repeat(530_000);
    for key in ["account", "second"] {
        f.send(p, json!({"op":"test_settings_input","id":format!("channel_field:channel:{key}"),"value":draft}));
    }
    let before = f.frames(p).len();
    control(&f, p, "save_channel:channel");
    let s = inspect(&f, p);
    assert!(!f
        .frames(p)
        .iter()
        .skip(before)
        .any(|a| a["op"] == "channel_save"));
    assert_eq!(s["pending_controls"], json!([]));
    assert_eq!(s["pending_channel_saves"], json!([]));
    assert_eq!(s.settings("channel_field:channel:account")["text"], draft);
    assert_eq!(s.settings("channel_field:channel:second")["text"], draft);
    assert!(s.settings("settings_error_label")["text"]
        .as_str()
        .unwrap()
        .contains("too large"));
}

#[test]
fn v41_inbox_bar_deduplicates_attachments_and_fits_paused_remote_defaults() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    let mut cfg = settings();
    cfg["settings_hub"] = json!("personal");
    frame["hubs"][0]["human_state_status"] = json!("current");
    frame["hubs"][0]["human_listener_id"] = json!("inbox");
    frame["hubs"][0]["human_control_revision"] = json!(4);
    let mut human = listener();
    human["harness"] = json!("human");
    human["listener_id"] = json!("inbox");
    human["scoped_id"] = json!("personal:inbox");
    human["public_id"] = json!("inbox");
    human["display_address"] = json!("@alice");
    frame["listeners"].as_array_mut().unwrap().push(human);
    frame["hubs"][0]["auth_mode"] = json!("oidc");
    cfg["hubs"][0]["human_state_status"] = json!("current");
    cfg["hubs"][0]["human_listener_id"] = json!("inbox");
    cfg["hubs"][0]["human_can_set_scope"] = json!(true);
    cfg["hubs"][0]["supports_workspace_scope"] = json!(true);
    cfg["hubs"][0]["human_control_revision"] = json!(4);
    cfg["hubs"][0]["auth_mode"] = json!("oidc");
    let device = json!({"channel_id":"here:human","location":"device","display_name":"Studio.local","availability":"ACTIVE","is_local":true});
    let external = json!({"channel_id":"hub:channel","location":"hub","display_name":"Messenger","availability":"ACTIVE","is_local":false});
    for (local, remotes, multi_hub, expected) in [
        (true, 0, false, "Messenger · Activity on this Mac"),
        (
            true,
            1,
            true,
            "Messenger · Activity · This Mac + 1 other Mac",
        ),
        (
            true,
            2,
            true,
            "Messenger · Activity · This Mac + 2 other Macs",
        ),
        (false, 2, false, "Messenger · Activity · 2 Macs"),
    ] {
        cfg["hubs"][1]["enabled"] = json!(multi_hub);
        for paused in [false, true] {
            let mut retained = device.clone();
            retained["availability"] = json!("DISCONNECTED_RETAINED");
            retained["display_name"] = json!("Former Studio");
            retained["is_local"] = json!(false);
            let mut expired = device.clone();
            expired["display_name"] = json!("Old Mac");
            expired["availability"] = json!("EXPIRED");
            let mut detached = external.clone();
            detached["display_name"] = json!("Retired Channel");
            detached["availability"] = json!("UNLISTENED");
            let mut attachments = vec![external.clone(), expired, detached];
            if local {
                attachments.extend([device.clone(), retained.clone()]);
            }
            for i in 0..remotes {
                retained["channel_id"] = json!(format!("remote-{i}:human"));
                retained["display_name"] = if i == 0 {
                    json!("Studio")
                } else {
                    json!(format!("Remote Mac {i}.local"))
                };
                attachments.push(retained.clone());
            }
            frame["hubs"][0]["attachments"] = json!(attachments);
            frame["hubs"][0]["human_paused"] = json!(paused);
            cfg["hubs"][0]["human_paused"] = json!(paused);
            cfg["hubs"][0]["attachments"] = frame["hubs"][0]["attachments"].clone();
            cfg["channels"][0]["inbox_paused"] = json!(paused);
            frame["settings"] = cfg.clone();
            send_ui_fixture(&f, p, frame.clone());
            control(&f, p, "open_settings");
            control(&f, p, "settings_tab:channels");
            for appearance in ["light", "dark"] {
                let s = inspect_as(&f, p, Some(appearance));
                assert!(s.menu("human_inbox_card").is_null());
                assert!(s.menu("inbox_header").is_null());
                assert_eq!(s.menu("inbox_paused_notice").is_null(), !paused);
                let bar = s.settings("inbox_control_bar");
                let bar_height = bar["height"].as_f64().unwrap();
                let title = s.settings("inbox_control_title");
                assert_eq!(title["font_size"], 17);
                assert!(bar_height >= title["height"].as_f64().unwrap() + 24.0);
                assert_eq!(bar["border_width"], 1);
                assert_eq!(
                    is_green(&s.settings("inbox_control_summary"), "foreground"),
                    !paused
                );
                let toggle = s.settings("toggle_inbox");
                assert_eq!(
                    toggle["y"].as_f64().unwrap() + toggle["height"].as_f64().unwrap() / 2.0,
                    bar_height / 2.0
                );
                let scroll = s.settings("settings_channels_tab");
                assert_eq!(scroll["height"], if multi_hub { 330 } else { 368 });
                assert_eq!(
                    scroll["scroll_required"], false,
                    "{local}/{remotes}/{paused}"
                );
                let track = s.settings("channel_hub_picker");
                if multi_hub {
                    assert_eq!(track["window_y"], 381.0);
                } else {
                    assert!(track.is_null());
                }
                let summary = s.settings("inbox_control_summary");
                assert_eq!(summary["text"], expected);
                assert_eq!(summary["maximum_lines"], 1);
                assert_eq!(summary["truncates_tail"], true);
                assert_eq!(summary["font_size"], 11);
                let tip = summary["tooltip"].as_str().unwrap();
                assert!(
                    tip.contains("External channels deliver alerts even when this Mac is offline.")
                );
                let (devices, _) = tip.split_once('\n').unwrap();
                let devices: Vec<_> = devices.split(" · ").skip(2).collect();
                let mut expected_devices = Vec::new();
                if local {
                    expected_devices.push("Studio.local".to_owned());
                }
                for i in 1..remotes {
                    expected_devices.push(format!("Remote Mac {i}.local"));
                }
                if remotes > 0 {
                    expected_devices.push("Studio".to_owned());
                }
                assert_eq!(devices, expected_devices);
                for excluded in [
                    "Former Studio",
                    "ACTIVE",
                    "UNLISTENED",
                    "EXPIRED",
                    "Old Mac",
                    "Retired Channel",
                ] {
                    assert!(!tip.contains(excluded));
                }
                assert_eq!(
                    s.settings("toggle_inbox")["text"],
                    if paused {
                        "Resume Inbox"
                    } else {
                        "Pause Inbox"
                    }
                );
                assert_eq!(s.settings("scope:inbox")["text"], "Only Me");
                render_png_as(
                    &f,
                    p,
                    "settings",
                    &format!("inbox_{local}_{remotes}_{paused}_{appearance}.png"),
                    Some(appearance),
                );
            }
        }
    }
    control(&f, p, "toggle_inbox");
    let pending = inspect(&f, p);
    assert_eq!(pending.settings("toggle_inbox")["enabled"], false);
    let action = f.frames_for(p, "human_inbox_update").next_back().unwrap();
    frame["source_op"] = json!("human_inbox_update");
    frame["request_id"] = json!("older-request");
    send_ui_fixture(&f, p, frame.clone());
    assert_eq!(inspect(&f, p).settings("toggle_inbox")["enabled"], false);
    frame["request_id"] = action["request_id"].clone();
    send_ui_fixture(&f, p, frame);
    assert_eq!(inspect(&f, p).settings("toggle_inbox")["enabled"], true);
}

#[test]
fn service_action_titles_follow_the_inventory_with_neutral_fallbacks() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    open_settings(&f, p, &cfg, "channels");
    for (custom, change, clear, save) in [
        (false, "Change Service…", "Clear Service", "Save Service"),
        (true, "Change Endpoint…", "Clear Endpoint", "Save Endpoint"),
    ] {
        if custom {
            cfg["channels"][0]["service_change_label"] = json!(change);
            cfg["channels"][0]["service_clear_label"] = json!(clear);
            cfg["channels"][0]["service_save_label"] = json!(save);
            f.send(p, json!({"op":"settings","settings":cfg.clone()}));
        }
        let ready = inspect(&f, p);
        assert_eq!(
            ready.settings("edit_hub_service:channel")["text"],
            "Manage Service…"
        );
        let more = "more_channel_service:channel";
        assert_eq!(ready.settings(more)["text"], "More");
        assert_eq!(ready.settings(more)["can_become_key_view"], true);
        channel_menu(&f, p, more, clear);
        assert_eq!(
            inspect(&f, p).settings("confirmation_accept")["text"],
            clear
        );
        control(&f, p, "confirmation_cancel");
        control(&f, p, "edit_hub_service:channel");
        let editing = inspect(&f, p);
        channel_menu(&f, p, more, clear);
        assert_eq!(
            inspect(&f, p).settings("confirmation_accept")["text"],
            clear
        );
        control(&f, p, "confirmation_cancel");
        assert_eq!(editing.settings("save_hub_service:channel")["text"], save);
        input(&f, p, "channel_field:channel:secret", "updated-service");
        let live = inspect(&f, p);
        assert_eq!(live.settings("save_hub_service:channel")["text"], save);
        assert_eq!(
            live.settings("save_hub_service:channel")["accessibility_label"],
            save
        );
        control(&f, p, "cancel_edit_hub_service:channel");
        control(&f, p, "confirmation_accept");
    }
}

#[test]
fn long_manifest_actions_fit_gateway_and_pairing_rows() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    let long = |prefix: &str| format!("{prefix} {}", "Wide Service Name ".repeat(14).trim());
    let change = long("Change");
    let clear = long("Clear");
    let save = long("Save");
    let pair_label = long("Pair");
    let open = long("Open");
    let channel = &mut cfg["channels"][0];
    channel["service_change_label"] = json!(change);
    channel["service_clear_label"] = json!(clear);
    channel["service_save_label"] = json!(save);
    channel["supports_outbound_only"] = json!(true);
    channel["inbound_mode"] = json!("primary");
    channel["pairing_action_label"] = json!(pair_label);
    channel["pairing_open_url_label"] = json!(open);
    send_ui_fixture(&f, p, state_with_settings(cfg));
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");

    let num = |node: &Value, key: &str| {
        node[key]
            .as_f64()
            .unwrap_or_else(|| panic!("{key}: {node}"))
    };
    let bounds = |node: &Value| {
        let (x, y) = (num(node, "x"), num(node, "y"));
        (x, y, x + num(node, "width"), y + num(node, "height"))
    };
    let check_stratum = |snapshot: &Value, stratum: &str, ids: &[&str]| {
        let container = snapshot.settings(stratum);
        let service = stratum.starts_with("stratum_hub:");
        let parent = snapshot.settings(if service {
            "settings_channels_tab"
        } else {
            "settings_channel:channel"
        });
        let (x, y, right, top) = bounds(&container);
        assert!(
            x >= 0.0
                && y >= 0.0
                && right <= num(&parent, "width")
                && top <= num(&parent, if service { "document_height" } else { "height" })
        );
        let children = container["children"].as_array().unwrap();
        for id in ids {
            let control = snapshot.settings(id);
            assert_eq!(control["hidden"], false, "{id}");
            let (x, y, right, top) = bounds(&control);
            assert!(
                x >= 12.0
                    && y >= 0.0
                    && right <= num(&container, "width") - 12.0
                    && top <= num(&container, "height"),
                "{id}: {control}"
            );
            for other in children
                .iter()
                .filter(|node| node["id"] != *id && node["hidden"] != true)
            {
                let (ox, oy, oright, otop) = bounds(other);
                assert!(
                    right <= ox || oright <= x || top <= oy || otop <= y,
                    "{id} overlaps {other}"
                );
            }
        }
    };
    let check_long = |snapshot: &Value, id: &str, title: &str| {
        let action = snapshot.settings(id);
        assert_eq!(action["accessibility_label"], title);
        assert_eq!(action["tooltip"], title);
        assert!(
            num(&action, "label_measured_width") <= num(&action, "label_width"),
            "{action}"
        );
    };
    let ready = inspect_unchecked(&f, p, None);
    let hub = "stratum_hub:channel";
    let user = "stratum_user:channel";
    let edit = "edit_hub_service:channel";
    let more = "more_channel_service:channel";
    let pair = "pair_channel:channel";
    assert_eq!(ready.settings(more)["text"], "More");
    check_stratum(&ready, hub, &[edit, more]);
    check_stratum(
        &ready,
        user,
        &[pair, "save_channel:channel", "test_channel:channel"],
    );
    check_long(&ready, pair, &pair_label);

    control(&f, p, edit);
    let expanded = inspect_unchecked(&f, p, None);
    let save_action = "save_hub_service:channel";
    let cancel = "cancel_edit_hub_service:channel";
    check_stratum(&expanded, hub, &[more, cancel, save_action]);
    channel_menu(&f, p, more, &clear);
    assert_eq!(
        inspect_unchecked(&f, p, None).settings("confirmation_accept")["text"],
        clear
    );
    control(&f, p, "confirmation_cancel");
    check_long(&expanded, save_action, &save);
    control(&f, p, cancel);
    control(&f, p, pair);
    inspect_unchecked(&f, p, None);
    let request = f.frames_for(p, "channel_pair").next_back().unwrap();
    f.send(p, json!({"op":"pair_code","hub":"personal","channel_id":"channel","request_id":request["request_id"],"instruction":"Follow the pairing link","pairing_url":"https://example.com/pair"}));
    let pairing = inspect_unchecked(&f, p, None);
    let open_action = "open_pair_url:channel";
    check_stratum(
        &pairing,
        user,
        &[
            open_action,
            "copy_pair_command:channel",
            "cancel_pair_channel:channel",
        ],
    );
    check_long(&pairing, open_action, &open);
}

#[test]
fn channel_hub_picker_reaches_every_hub_and_passes_vertical_wheel_events() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    open_settings(&f, p, &cfg, "channels");
    let track = "channel_hub_picker";
    let names: Vec<_> = (0..9)
        .map(|index| format!("workspace-{index:02}"))
        .collect();
    let mut hubs = cfg["hubs"].as_array().unwrap().clone();
    hubs.extend(names.iter().map(|name| {
        let mut hub = cfg["hubs"][1].clone();
        hub["name"] = json!(name);
        hub
    }));
    cfg["hubs"] = json!(hubs);
    f.send(p, json!({"op":"settings","settings":cfg}));
    control(&f, p, "edit_hub_service:channel");
    // Revealing the editor may leave the viewport at its lower bound. Start
    // at the top so the downward wheel event has room to move it.
    f.send(p, json!({"op":"test_settings_scroll","offset":10000}));
    let start = inspect(&f, p);
    let picker = start.settings(track);
    assert_eq!(picker["accessibility_role"], "AXPopUpButton");
    assert_eq!(picker["options"].as_array().unwrap().len(), 11);
    let last = names.last().unwrap();
    assert_eq!(picker.option(last)["title"], *last);

    let origin = start.settings("settings_channels_tab")["content_y"]
        .as_f64()
        .unwrap();
    assert!(origin > 0.0, "the fixture must have vertical scroll room");
    f.send(p, json!({"op":"test_picker_wheel","id":track,"dy":-6}));
    wait(|| {
        inspect(&f, p).settings("settings_channels_tab")["content_y"]
            .as_f64()
            .unwrap()
            < origin
    });
    assert_eq!(
        inspect(&f, p).settings(track)["selected_id"],
        picker["selected_id"]
    );
    pick(&f, p, track, last);
    let selected = inspect(&f, p);
    assert_eq!(selected.settings(track)["selected_id"], *last);
    assert_eq!(selected["settings_channel_hub"], *last);
}

#[test]
fn inbox_recovery_keeps_compact_geometry_and_reveals_the_affected_hub() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    let mut frame = state();
    for (mode, reason, label, guidance, field) in [
        (
            "token",
            Some("token_missing"),
            "Access token required",
            "Access token required — Check or replace the shared access token in Edit.",
            Some("settings_hub_token"),
        ),
        (
            "token",
            Some("token_rejected"),
            "Access token required",
            "Access token required — Check or replace the shared access token in Edit.",
            Some("settings_hub_token"),
        ),
        (
            "none",
            Some("anonymous_rejected"),
            "Authentication required",
            "Authentication required — This Hub requires authentication — check Access in Edit.",
            Some("settings_hub_url"),
        ),
        ("none", None, "Hub unavailable", "Hub unavailable.", None),
    ] {
        for hub in [&mut cfg["hubs"][1], &mut frame["hubs"][1]] {
            hub["auth_mode"] = json!(mode);
            hub["status"] = json!(if reason.is_some() {
                "auth_required"
            } else {
                "disconnected"
            });
            hub["capabilities"] = json!({"auth_reason":reason});
        }
        if reason.is_none() {
            // The target is below the initial Settings viewport.
            let rows = cfg["hubs"].as_array_mut().unwrap();
            for index in 0..5 {
                let mut row = rows[1].clone();
                row["enabled"] = json!(false);
                row["name"] = json!(format!("archive-{index}"));
                rows.insert(1, row);
            }
        }
        frame["settings"] = cfg.clone();
        send_ui_fixture(&f, p, frame.clone());
        control(&f, p, "open_settings");
        control(&f, p, "settings_tab:channels");
        pick(&f, p, "channel_hub_picker", "work");
        let inbox = inspect_as(&f, p, Some("dark"));
        let summary = inbox.settings("inbox_control_summary");
        assert_eq!(summary["text"], label);
        assert_eq!(summary["tooltip"], guidance);
        assert_eq!(
            summary["accessibility_label"],
            if field.is_some() { guidance } else { label }
        );
        assert!(
            summary["label_measured_width"].as_f64().unwrap()
                <= summary["label_width"].as_f64().unwrap(),
            "The reason must fit without truncation: {summary}"
        );
        assert_eq!(summary["maximum_lines"], 1);
        assert_eq!(summary["wraps"], false);
        assert_eq!(inbox.settings("inbox_control_bar")["height"], 50);
        assert_eq!(inbox.settings("toggle_inbox")["enabled"], false);
        assert!(inbox.settings("sign_in_inbox").is_null());
        let (id, title) = if field.is_some() {
            ("edit_inbox_hub", "Edit Hub…")
        } else {
            ("open_inbox_hub_settings", "Hub Settings…")
        };
        assert_eq!(inbox.settings(id)["text"], title);
        let action = inbox.settings(id);
        assert_eq!(
            action["y"].as_f64().unwrap() + action["height"].as_f64().unwrap() / 2.0,
            25.0
        );
        control(&f, p, id);
        let target = inspect_as(&f, p, Some("dark"));
        assert_eq!(target["settings_tab"], "hubs");
        if let Some(field) = field {
            assert_eq!(target["field_editors"][0]["id"], field);
            assert_eq!(target.settings("submit_add_hub")["text"], "Save Hub");
            control(&f, p, "cancel_add_hub");
        } else {
            let scroll = target.settings("settings_hubs_tab");
            let row = target.settings("settings_hub:work");
            let y = row["y"].as_f64().unwrap();
            let visible = scroll["content_y"].as_f64().unwrap();
            assert!(
                y >= visible
                    && y + row["height"].as_f64().unwrap()
                        <= visible + scroll["content_height"].as_f64().unwrap()
            );
            assert!(target.settings("add_hub_form").is_null());
            assert!(!is_green(&summary, "foreground"));
        }
    }
}

#[test]
fn inbox_recovery_preserves_an_unsaved_add_or_edit_draft_on_another_tab() {
    let (f, p) = ui_fixture();
    let project = |status| {
        let mut frame = state_with_settings(settings());
        frame["settings"]["hubs"][1]["status"] = json!(status);
        frame["hubs"][1] = frame["settings"]["hubs"][1].clone();
        send_ui_fixture(&f, p, frame);
    };

    for (open, field, value, submit) in [
        (
            "open_add_hub",
            "settings_hub_url",
            "https://draft.example.com",
            "Join Hub",
        ),
        (
            "edit_hub:personal",
            "settings_hub_user",
            "draft-user",
            "Save",
        ),
    ] {
        project("disconnected");
        control(&f, p, "open_settings");
        control(&f, p, "settings_tab:hubs");
        if open == "edit_hub:personal" {
            control(&f, p, "hub_options:personal");
        }
        control(&f, p, open);
        input(&f, p, field, value);
        control(&f, p, "settings_tab:channels");
        pick(&f, p, "channel_hub_picker", "work");
        control(&f, p, "open_inbox_hub_settings");
        let settings = inspect(&f, p);
        assert_eq!(settings["settings_tab"], "hubs");
        assert_eq!(settings.settings("add_hub_form")["hidden"], false);
        assert_eq!(settings.settings(field)["text"], value);
        assert_eq!(settings.settings("submit_add_hub")["text"], submit);
        assert_eq!(
            settings.settings("add_hub_error")["text"],
            "Save or cancel the current Hub draft before opening settings for work."
        );

        project("auth_required");
        control(&f, p, "settings_tab:channels");
        control(&f, p, "edit_inbox_hub");
        let blocked = inspect(&f, p);
        assert_eq!(blocked["settings_tab"], "hubs");
        assert_eq!(blocked.settings(field)["text"], value);
        assert_eq!(blocked.settings("submit_add_hub")["text"], submit);
        assert_eq!(blocked.settings("add_hub_error")["hidden"], false);
        assert_eq!(
            blocked.settings("add_hub_error")["text"],
            "Save or cancel the current Hub draft before opening settings for work."
        );
        control(&f, p, "cancel_add_hub");
    }

    control(&f, p, "settings_tab:channels");
    control(&f, p, "edit_inbox_hub");
    let edit = inspect(&f, p);
    assert_eq!(edit["settings_tab"], "hubs");
    assert_eq!(edit.settings("settings_hub_name")["text"], "work");
    assert!(edit.settings("add_hub_error").is_null());
}

#[test]
fn hub_token_save_invalidates_surfaces_only_when_authority_changes() {
    let remote = Fixture::new(json!({}));
    let plugin = remote.state.join("hub/plugins/channel");
    fs::create_dir_all(&plugin).unwrap();
    fs::write(plugin.join("plugin.json"), json!({
        "id":"channel", "kind":"human-channel", "scope":"hub", "displayName":"Messenger",
        "command":["python3",root().join("crates/cito-native/tests/hub/channel.py")],
        "fields":[
            {"key":"credential","label":"Service Token","scope":"hub","type":"secret","required":true},
            {"key":"address","label":"Personal Address","scope":"user","type":"string","required":true}
        ]
    }).to_string()).unwrap();
    let (hub_process, hub_port) = remote.hub();
    let url = format!("http://127.0.0.1:{hub_port}");
    let f = Fixture::new(
        json!({"default_hub":"work","hubs":{"local":{"url":"local://"},
        "work":{"url":url,"authMode":"token","token":"fixture-token"}}}),
    );
    let meta = f.provider("delivered");
    let mut cycle = RelayLoop::new(&f);
    f.action_ok(json!({"op":"save_hub_service","hub":"work","channel_id":"channel","values":{"credential":"saved"}}));
    cycle.until(|s| s.menu("header").is_object());
    cycle.control("open_settings");
    cycle.control("settings_tab:channels");
    let badge = "stratum_hub_status:channel";
    let field = "channel_field:channel:address";
    cycle.until(|s| {
        s.settings("stratum_hub_title:channel")["text"]
            .as_str()
            .is_some_and(|s| s.ends_with("Replies enabled"))
            && s.settings(badge)["hidden"] == true
    });
    cycle.control("edit_hub_service:channel");
    cycle.until(|s| s.settings(field).is_object());
    f.send(cycle.ui, json!({"op":"test_focus_field","id":field}));
    f.send(
        cycle.ui,
        json!({"op":"test_editor_marked","surface":"settings","value":"room"}),
    );
    let before = inspect(&f, cycle.ui);
    assert_eq!(before["field_editors"][0]["id"], field);
    assert_eq!(before["field_editors"][0]["marked"], true);
    assert_eq!(before.settings(badge)["hidden"], true);
    let start = cycle.frames.len();
    remote.stop(hub_process);
    let rejecting = remote.spawn(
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
            "different-server-token",
        ],
        &[],
    );
    wait(|| std::net::TcpStream::connect(("127.0.0.1", hub_port)).is_ok());
    // Use a read on the same slot to isolate a health-only change.
    let before_authority = cycle.frames[..start]
        .iter()
        .rev()
        .find_map(|frame| {
            frame["hubs"]
                .as_array()?
                .iter()
                .find(|hub| hub["name"] == "work")
                .map(|hub| hub["action_authority"].clone())
        })
        .unwrap();
    let _ = f.action(json!({"op":"open_settings","hub":"work"}));
    let offline =
        cycle.until(|s| s.settings("inbox_control_summary")["text"] == "Access token required");
    let rejected = cycle.frames[start..]
        .iter()
        .rev()
        .find_map(|frame| {
            frame["settings"]["hubs"]
                .as_array()?
                .iter()
                .find(|hub| hub["name"] == "work" && hub["status"] == "auth_required")
        })
        .unwrap();
    assert_eq!(rejected["action_authority"], before_authority);
    assert_eq!(offline.settings(badge)["hidden"], true);
    assert_eq!(offline.settings("test_channel:channel")["enabled"], false);
    let assert_same_composition = |snapshot: &Value| {
        for key in [
            "instance",
            "id",
            "marked",
            "selection_location",
            "selection_length",
        ] {
            assert_eq!(
                snapshot["field_editors"][0][key], before["field_editors"][0][key],
                "{key}"
            );
        }
    };
    assert_same_composition(&offline);
    assert_eq!(offline["settings_rebuild_deferred"], true);
    remote.stop(rejecting);
    remote.hub_on(hub_port);
    f.action_ok(json!({"op":"hub_action","action":"reconnect","hub":"work"}));
    f.action_ok(json!({"op":"open_settings","hub":"work"}));
    let recovered_hub = f.snapshot()["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|hub| hub["name"] == "work")
        .unwrap()
        .clone();
    assert_eq!(
        recovered_hub["action_authority"]["epoch"],
        before_authority["epoch"]
    );
    assert_ne!(
        recovered_hub["action_authority"]["instance"],
        before_authority["instance"]
    );
    // Reconnect replaces the action instance, not the logical editor owner.
    // Relay the replacement before checking that composition survives it.
    wait(|| {
        cycle.pump_through(|frame| {
            [&frame["hubs"], &frame["settings"]["hubs"]]
                .iter()
                .any(|rows| {
                    rows.as_array().is_some_and(|rows| {
                        rows.iter().any(|row| {
                            row["name"] == "work"
                                && row["action_authority"] == recovered_hub["action_authority"]
                        })
                    })
                })
        })
    });
    let recovered = cycle.until(|s| {
        s.settings(field).is_object()
            && s.settings("inbox_control_summary")["text"] != "Access token required"
    });
    assert_eq!(recovered.settings(badge)["hidden"], true);
    assert_same_composition(&recovered);

    // Both credentials reach the same Hub and user. Only the client's epoch changes.
    f.send(cycle.ui, json!({"op":"test_end_editing"}));
    cycle.input(field, "old account draft");
    f.tool(
        "cito_listen",
        json!({"hub":"work","about":"Authority witness"}),
        meta,
    );
    let snapshot = f.snapshot();
    let row = snapshot["listeners"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["hub"] == "work" && row["harness"] == "fixture")
        .unwrap();
    let id = row["scoped_id"].as_str().unwrap();
    let more = format!("more:{id}");
    let message = format!("msg_dir:{id}");
    f.send(
        cycle.ui,
        json!({"op":"test_open_panel","surface":"directory"}),
    );
    cycle.until(|s| {
        s.directory(&format!("dir_title:{id}")).is_object() && s.menu(&more).is_object()
    });
    cycle.control(&format!("dir_peer:{id}"));
    assert_eq!(inspect(&f, cycle.ui).directory(&message)["hidden"], false);
    cycle.control(&message);
    f.send(
        cycle.ui,
        json!({"op":"test_composer_input","value":"old message draft"}),
    );
    let before = inspect(&f, cycle.ui);
    assert_eq!(before["directory_hub"], "");
    assert_eq!(before.menu(&more).option("rename")["enabled"], true);
    assert_eq!(before.directory("composer_send")["enabled"], true);
    assert_eq!(before.settings(field)["text"], "old account draft");

    let work_epoch = |projection: &Value| {
        projection["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["name"] == "work")
            .unwrap()["authority_epoch"]
            .as_u64()
            .unwrap()
    };
    let first = work_epoch(&snapshot);
    let save_token = |cycle: &mut RelayLoop<'_>, token: &str| {
        cycle.control("settings_tab:hubs");
        if inspect(&f, cycle.ui).settings("edit_hub:work").is_null() {
            cycle.control("hub_options:work");
        }
        cycle.control("edit_hub:work");
        cycle.input("settings_hub_token", token);
        cycle.control("submit_add_hub");
        let action = latest(&f, cycle.ui, "setup_save_hub");
        assert_eq!(action["original_name"], "work");
        assert_eq!(action["token"], token);
        wait(|| {
            cycle.pump_through(|frame| {
                frame["op"] == "settings" && frame["request_id"] == action["request_id"]
            })
        });
        assert!(inspect(&f, cycle.ui).settings("add_hub_form").is_null());
        let receipt = cycle
            .frames
            .iter()
            .find(|frame| frame["op"] == "settings" && frame["request_id"] == action["request_id"])
            .expect("daemon settings receipt");
        assert_eq!(receipt["committed"], true, "{receipt}");
        work_epoch(&receipt["settings"])
    };
    assert_eq!(save_token(&mut cycle, "fixture-token"), first);
    cycle.control("settings_tab:channels");
    let unchanged = inspect(&f, cycle.ui);
    assert_eq!(unchanged.directory("composer_send")["enabled"], true);
    // The Message shortcut belongs to the idle dock, not to an active draft.
    assert_eq!(unchanged["composer_target"], id);
    assert_eq!(
        unchanged.directory("composer_input")["text"],
        "old message draft"
    );
    assert_eq!(unchanged.directory("composer_input")["hidden"], false);
    assert!(unchanged.directory(&format!("dir_title:{id}")).is_object());
    assert_eq!(unchanged.menu(&more).option("rename")["enabled"], true);
    assert_eq!(unchanged.settings(field)["text"], "old account draft");
    assert_eq!(unchanged.settings(badge)["hidden"], true);

    let replacement_epoch = save_token(&mut cycle, "replacement");
    assert!(replacement_epoch > first);
    // Inspect the new authority before relaying the new Directory/Channels queries.
    let changed = inspect(&f, cycle.ui);
    assert_eq!(changed["directory_hub"], "");
    assert!(changed.directory(&format!("dir_title:{id}")).is_null());
    assert_eq!(changed["composer_target"], id);
    assert_eq!(changed.directory("composer_input")["hidden"], true);
    assert_eq!(
        changed.directory("composer_input")["text"],
        "old message draft"
    );
    assert_eq!(changed.directory("composer_send")["enabled"], false);
    assert!(changed.directory("composer_error")["text"]
        .as_str()
        .unwrap()
        .contains("account changed"));
    assert!(changed.menu(&more).option("rename").is_null());
    cycle.control("settings_tab:channels");
    let fresh = cycle.until(|s| {
        s.settings(field).is_object() && s.directory(&format!("dir_title:{id}")).is_object()
    });
    cycle.control(&format!("dir_peer:{id}"));
    let fenced = inspect(&f, cycle.ui);
    assert_eq!(fenced.directory("composer_send")["enabled"], false);
    assert_eq!(fenced.directory("composer_input")["hidden"], true);
    assert_eq!(
        fenced.directory("composer_input")["text"],
        "old message draft"
    );
    cycle.control("composer_cancel");
    assert_eq!(
        inspect(&f, cycle.ui).directory("confirmation_sheet")["default_id"],
        "confirmation_cancel"
    );
    cycle.control("confirmation_accept");
    let idle = inspect(&f, cycle.ui);
    assert_idle_directory_composer(&idle);
    assert_eq!(idle.directory(&message)["hidden"], false);
    assert_eq!(fresh.settings(field)["text"], "");
    let fresh_badge = fresh.settings(badge);
    assert_eq!(fresh_badge["hidden"], true, "{fresh_badge}");
    // The daemon reprojects this Mac’s retained session under the new epoch.
    // Restoration comes from that fresh authority, not the discarded menu control.
    let projected = cycle
        .frames
        .iter()
        .rev()
        .find_map(|frame| {
            let hub = frame["hubs"]
                .as_array()?
                .iter()
                .find(|hub| hub["name"] == "work")?;
            let route = frame["fleet"]
                .as_array()?
                .iter()
                .find(|row| row["scoped_id"] == id && row["is_local"] == true)?;
            Some((hub, route))
        })
        .expect("missing current local Fleet route and its Hub authority");
    assert_eq!(projected.1["can_rename"], true);
    assert_eq!(fresh.menu(&more).option("rename")["enabled"], true);
    // The retired menu was absent before the fresh projection. Check its new
    // authority rather than comparing addresses that AppKit can reuse.
    assert_eq!(projected.0["action_authority"]["epoch"], replacement_epoch);
}

#[test]
fn personal_only_channel_shows_committed_delivery_without_service_controls() {
    use cito_native::core::{auth::HubAuth, hub::HubEngine};

    let host = Fixture::new(json!({}));
    let plugins = host.state.join("plugins");
    let plugin = plugins.join("channel");
    fs::create_dir_all(&plugin).unwrap();
    fs::write(plugin.join("plugin.json"), json!({
        "id":"channel", "kind":"human-channel", "scope":"hub", "displayName":"Messenger",
        "command":["python3", root().join("crates/cito-native/tests/hub/channel.py")],
        "supportsOutboundOnly":true,
        "fields":[{"key":"address","label":"Personal Address","scope":"user","type":"string","required":true}]
    }).to_string()).unwrap();
    let engine = HubEngine::open(&host.state.join("hub")).unwrap();
    engine.set_plugin_roots(&[plugins]).unwrap();
    let hub = engine
        .start_server(
            "127.0.0.1",
            0,
            HubAuth::new("none", None, None, None).unwrap(),
        )
        .unwrap();
    let f = Fixture::new(json!({"default_hub":"work","hubs":{
        "local":{"url":"local://"},
        "work":{"url":format!("http://127.0.0.1:{}", hub.port()),"autoListen":false}
    }}));
    f.daemon(&[]);
    let ui = start(&f);
    f.action_ok(json!({"op":"channel_save","hub":"work","channel_id":"channel","enabled":true,"values":{"address":"room"}}));
    f.action_ok(json!({"op":"open_settings","hub":"work"}));
    let project = |mode: &str| {
        f.action_ok(json!({"op":"save_hub_service","hub":"work","channel_id":"channel","inbound_mode":mode}));
        let snapshot = f.snapshot();
        let channels = snapshot["settings"]["channels"].as_array().unwrap();
        assert_eq!(channels.len(), 1);
        let row = &channels[0];
        assert_eq!(row["id"], "channel");
        assert_eq!(row["has_hub_service"], false);
        assert_eq!(row["can_configure_hub"], false);
        assert_eq!(row["supports_outbound_only"], true);
        assert_eq!(row["hub_ready"], true);
        assert_eq!(row["inbound_mode"], mode);
        assert_eq!(row["status"], "ready");
        f.send(ui, snapshot);
    };
    let heading = "stratum_hub_title:channel";
    let check = |mode: &str, status: &str| {
        let s = inspect_mounted(&f, ui);
        assert_snapshot_clean(&s);
        assert_eq!(
            s.settings("settings_channel_status:channel")["text"],
            status
        );
        let title = s.settings(heading);
        assert_eq!(title["text"], format!("Messenger · {mode}"));
        assert_eq!(title["hidden"], false);
        assert_eq!(title["tooltip"], title["text"]);
        assert_eq!(title["accessibility_role"], "AXStaticText");
        assert_eq!(title["accessibility_label"], title["text"]);
        let items = nodes(&s["settings_items"]);
        assert_eq!(
            items.iter().filter(|n| n["text"] == title["text"]).count(),
            1
        );
        assert!(!nodes(&s.settings("stratum_hub:channel")["children"])
            .iter()
            .any(|n| n["editable"] == true || n["secure"] == true));
        for id in [
            "edit_hub_service",
            "save_hub_service",
            "cancel_edit_hub_service",
            "clear_channel_service",
            "channel_delivery_mode",
        ] {
            assert!(s.settings(&format!("{id}:channel")).is_null(), "{id}");
        }
        s
    };
    let check_resting = |mode: &str| {
        for (width, height) in [(480, 360), (520, 460)] {
            f.send(ui, json!({"op":"test_resize_panel","surface":"settings","width":width,"height":height}));
            let s = check(mode, "Connected");
            let viewport = s.settings("settings_channels_tab");
            assert_eq!(viewport["width"], width);
            if width == 520 {
                assert_eq!(viewport["scroll_required"], false);
            }
            if viewport["scroll_required"] == true {
                f.send(ui, json!({"op":"test_settings_scroll","offset":0}));
            }
            let bottom = check(mode, "Connected").settings("settings_channels_tab");
            assert!(bottom["fully_visible_rows"]
                .as_array()
                .unwrap()
                .contains(&json!("stratum_hub:channel")));
            f.send(ui, json!({"op":"test_settings_scroll","offset":1000}));
            assert!(
                s.settings("channel_field:channel:address").is_null(),
                "Resting {mode}: confirmation {:?}, cancel {:?}",
                s.settings("confirmation_sheet")["message_text"],
                s.settings("cancel_edit_user_channel:channel")["enabled"]
            );
        }
    };
    project("outbound_only");
    control(&f, ui, "open_settings");
    control(&f, ui, "settings_tab:channels");
    check_resting("Alerts only");
    for text in ["Messenger", "Messenger · Replies enabled"] {
        let probe = inspect_frame(
            &f,
            ui,
            json!({"op":"test_inspect_status","id":heading,"text":text}),
        );
        assert_eq!(
            probe["semantic_violations"],
            json!(["channel_delivery: channel(work)"])
        );
    }
    control(&f, ui, "edit_user_channel:channel");
    let field = "channel_field:channel:address";
    f.send(ui, json!({"op":"test_focus_field","id":field}));
    let before = check("Alerts only", "Connected");
    assert_eq!(before["field_editors"][0]["id"], field);
    project("primary");
    let after = check("Replies enabled", "Connected");
    assert_eq!(after["settings_rebuild_deferred"], true);
    assert_eq!(
        after["field_editors"][0]["instance"],
        before["field_editors"][0]["instance"]
    );
    assert_eq!(
        after.settings(heading)["instance"],
        before.settings(heading)["instance"]
    );
    f.send(ui, json!({"op":"test_end_editing"}));
    control(&f, ui, "cancel_edit_user_channel:channel");
    check_resting("Replies enabled");
    f.action_ok(json!({"op":"channel_toggle","hub":"work","channel_id":"channel","enabled":false}));
    f.send(ui, f.snapshot());
    check("Replies enabled", "Paused");
}

fn assert_delivery_picker(s: &Value, selected: &str) {
    let picker = s.settings("channel_delivery_mode:channel");
    let title = match selected {
        "primary" => "Replies & Alerts (Primary)",
        "outbound_only" => "Alerts Only (Shared Bot)",
        _ => panic!("Unexpected selection: {selected}"),
    };
    assert_eq!(picker["hidden"], false);
    assert_eq!(picker["selected_id"], selected);
    assert_eq!(picker["text"], title);
    assert_eq!(picker["accessibility_value"], title);
    assert_eq!(picker["tooltip"], title);
}

fn focused_delivery_flip(initial: &str, draft: Option<&str>) {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    let channel = &mut cfg["channels"][0];
    channel["supports_outbound_only"] = json!(true);
    channel["inbound_mode"] = json!(initial);
    channel["service_label"] = json!("@studio_bot");
    channel["configured"] = json!(true);
    channel["status"] = json!("ready");
    channel["can_pair"] = json!(false);
    open_settings(&f, p, &cfg, "channels");
    control(&f, p, "edit_hub_service:channel");
    let mode = "channel_delivery_mode:channel";
    let secret = "channel_field:channel:secret";
    if let Some(choice) = draft {
        pick(&f, p, mode, choice);
    }
    f.send(p, json!({"op":"test_focus_field","id":secret}));
    let before = inspect_mounted(&f, p);
    assert_snapshot_clean(&before);
    assert_eq!(before["field_editors"][0]["id"], secret);
    assert_delivery_picker(&before, draft.unwrap_or(initial));
    let selected = draft.unwrap_or("primary");
    let check = |committed: &str| {
        let s = inspect_mounted(&f, p);
        assert_snapshot_clean(&s);
        assert_eq!(s["settings_rebuild_deferred"], true);
        assert_eq!(s["field_editors"][0]["id"], secret);
        assert_eq!(s["field_editors"][0]["attached"], true);
        assert_eq!(
            s["field_editors"][0]["instance"],
            before["field_editors"][0]["instance"]
        );
        for id in [secret, mode] {
            assert_eq!(s.settings(id)["instance"], before.settings(id)["instance"]);
        }
        assert_eq!(
            s.settings("stratum_hub_title:channel")["text"],
            format!("@studio_bot · Current: {committed}")
        );
        assert_eq!(
            s.settings("settings_channel_status:channel")["text"],
            "Connected"
        );
        assert_delivery_picker(&s, selected);
    };
    // Matching a draft is not an acknowledgement. Flip back to expose a lost draft.
    if let Some(choice) = draft {
        cfg["channels"][0]["inbound_mode"] = json!(choice);
        f.send(p, json!({"op":"settings","hub":"personal","settings":cfg}));
        check("Alerts only");
    }
    cfg["channels"][0]["inbound_mode"] = json!("primary");
    f.send(p, json!({"op":"settings","hub":"personal","settings":cfg}));
    check("Replies enabled");
    let stale = inspect_frame(
        &f,
        p,
        json!({"op":"test_inspect_status","id":mode,"choice":initial}),
    );
    assert_eq!(
        stale["semantic_violations"],
        json!(["channel_delivery_picker: channel(personal)"])
    );
    assert_eq!(f.frames_for(p, "save_hub_service").count(), 0);
    control(&f, p, "save_hub_service:channel");
    check("Replies enabled");
    let saved = latest(&f, p, "save_hub_service");
    assert_eq!(saved["hub"], "personal");
    assert_eq!(saved["channel_id"], "channel");
    assert_eq!(saved["inbound_mode"], selected);
    assert_eq!(saved["values"], json!({}));
}

#[test]
fn focused_secret_follows_passive_delivery_flip_without_draft() {
    focused_delivery_flip("outbound_only", None);
}

#[test]
fn focused_secret_preserves_delivery_draft_across_passive_flips() {
    focused_delivery_flip("primary", Some("outbound_only"));
}

#[test]
fn shared_service_mode_and_reuse_emit_scoped_actions_and_follow_projection() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    let source_authority = json!({"hub":"work","endpoint":"http://127.0.0.1:4291","epoch":1,"principal_id":"alice","auth_mode":"none"});
    let reuse = json!({"source_hub":"work","source_authority":source_authority,"display_label":"@alice","values":{"account":"subscriber-42"}});
    let channel = &mut cfg["channels"][0];
    channel["supports_outbound_only"] = json!(true);
    channel["inbound_mode"] = json!("primary");
    channel["service_identity"] = json!("service-42");
    channel["service_label"] = json!("@studio_bot");
    channel["pairing_manual_disclosure"] = json!(true);
    channel["reusable_binding"] = reuse.clone();
    open_settings(&f, p, &cfg, "channels");
    let s = inspect(&f, p);
    assert_eq!(
        s.settings("edit_hub_service:channel")["text"],
        "Manage Service…"
    );
    assert_eq!(
        s.settings("stratum_hub_title:channel")["text"],
        "@studio_bot · Replies enabled"
    );
    let edit = "edit_hub_service:channel";
    let save_service = "save_hub_service:channel";
    let mode = "channel_delivery_mode:channel";
    let heading = "stratum_hub_title:channel";
    let assert_mode = |committed: &str, draft: Option<&str>| {
        let mounted = inspect_mounted(&f, p);
        assert_snapshot_clean(&mounted);
        let status = mounted.settings("settings_channel_status:channel");
        assert_eq!(status["text"], "Connected");
        assert!(is_green(&status, "foreground"));
        let title = mounted.settings(heading);
        assert_eq!(title["hidden"], false);
        let prefix = if draft.is_some() { "Current: " } else { "" };
        let (expected, opposite) = match committed {
            "primary" => ("Replies enabled", "Alerts only"),
            "outbound_only" => ("Alerts only", "Replies enabled"),
            _ => panic!("Unexpected delivery mode: {committed}"),
        };
        assert_eq!(title["text"], format!("@studio_bot · {prefix}{expected}"));
        assert_eq!(title["tooltip"], title["text"]);
        if let Some(selected) = draft {
            assert_delivery_picker(&mounted, selected);
        } else {
            assert!(mounted.settings(mode).is_null());
        }
        let probe = inspect_frame(
            &f,
            p,
            json!({"op":"test_inspect_status","id":heading,
            "text":format!("@studio_bot · {prefix}{opposite}")}),
        );
        assert_eq!(
            probe["semantic_violations"],
            json!(["channel_delivery: channel(personal)"])
        );
    };
    let capture_mode = |name: &str, selected: Option<&str>| {
        let Some(dir) = std::env::var_os("CITO_TEST_SNAPSHOT_DIR") else {
            return;
        };
        for (style, raw) in [("overlay", 1), ("legacy", 0)] {
            f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
            for (width, height) in [(480, 360), (520, 460)] {
                f.send(p, json!({"op":"test_resize_panel","surface":"settings","width":width,"height":height}));
                f.send(p, json!({"op":"test_settings_scroll","offset":0}));
                for appearance in ["light", "dark"] {
                    let s = inspect_unchecked(&f, p, Some(appearance));
                    assert_snapshot_clean(&s);
                    let viewport = s.settings("settings_channels_tab");
                    assert_eq!(viewport["scroller_style"], raw);
                    assert!(viewport["fully_visible_rows"]
                        .as_array()
                        .unwrap()
                        .contains(&json!("stratum_hub:channel")));
                    assert_eq!(
                        s.settings(heading)["text"],
                        if selected.is_some() {
                            "@studio_bot · Current: Alerts only"
                        } else {
                            "@studio_bot · Alerts only"
                        }
                    );
                    if let Some(selected) = selected {
                        assert_delivery_picker(&s, selected);
                    } else {
                        assert!(s.settings(mode).is_null());
                    }
                    if name == "mode-save-failed" {
                        assert_eq!(
                            s.settings("settings_error_label")["text"],
                            "Service save failed."
                        );
                    }
                    let path = std::path::Path::new(&dir).join(format!(
                        "settings-channels-{name}-{width}x{height}-{style}-{appearance}.png"
                    ));
                    capture_png(
                        &f,
                        p,
                        "settings",
                        &path,
                        Some(appearance),
                        Some((width * 2, height * 2)),
                    );
                }
            }
        }
    };
    let link = "reuse_channel_binding:channel";
    assert_eq!(s.settings(link)["tooltip"], "Link @alice (from 'work')");
    let mut source = cfg.clone();
    source["settings_hub"] = json!("work");
    source["channels"][0]["reusable_binding"] = Value::Null;
    for (status, allowed) in [("stale", false), ("error", false)] {
        source["channel_inventory_status"] = json!(status);
        f.send(p, json!({"op":"settings","hub":"work","settings":source}));
        assert_eq!(
            inspect_mounted(&f, p).settings(link)["enabled"],
            allowed,
            "{status}"
        );
        if !allowed {
            control(&f, p, link);
        }
    }
    assert_eq!(f.frames_for(p, "channel_save").count(), 0);
    // A fresh authorized target read proves that its stamped source recovered,
    // without rewriting the source tab's own failed read.
    cfg["settings_hub"] = json!("personal");
    cfg["channel_inventory_status"] = json!("current");
    f.send(p, json!({"op":"settings","hub":"personal","settings":cfg}));
    assert_eq!(inspect_mounted(&f, p).settings(link)["enabled"], true);
    assert_eq!(
        super::lazy_rendering::render_state(&f, p)["channel_inventory_status"]["work"],
        "error"
    );
    f.send(p, json!({"op":"settings","hub":"work","settings":source}));
    assert_eq!(inspect_mounted(&f, p).settings(link)["enabled"], false);
    source["channel_inventory_status"] = json!("current");
    f.send(p, json!({"op":"settings","hub":"work","settings":source}));
    assert_eq!(inspect_mounted(&f, p).settings(link)["enabled"], true);
    let mut live = state();
    for index in [0, 1] {
        live["hubs"][index]["status"] = json!("disconnected");
        send_ui_fixture(&f, p, live.clone());
        assert_eq!(inspect(&f, p).settings(link)["enabled"], false);
        control(&f, p, link);
        assert_eq!(f.frames_for(p, "channel_save").count(), 0);
        live["hubs"][index]["status"] = json!("connected");
        send_ui_fixture(&f, p, live.clone());
        assert_eq!(inspect(&f, p).settings(link)["enabled"], true);
    }
    control(&f, p, "manual_channel:channel");
    assert!(inspect(&f, p).settings(link).is_null());
    control(&f, p, "manual_channel:channel");
    control(&f, p, link);
    assert_eq!(inspect(&f, p).settings(link)["enabled"], false);
    let save = latest(&f, p, "channel_save");
    assert_eq!(save["hub"], "personal");
    assert_eq!(save["channel_id"], "channel");
    assert_eq!(
        save["expected_service_identity"],
        cfg["channels"][0]["service_identity"]
    );
    assert_eq!(save["values"], reuse["values"]);
    assert_eq!(save["expected_reuse_source"], source_authority);
    assert_eq!(save["display_label"], reuse["display_label"]);
    cfg["channels"][0]["configured"] = json!(true);
    cfg["channels"][0]["status"] = json!("ready");
    cfg["channels"][0]["display_label"] = reuse["display_label"].clone();
    cfg["channels"][0]["fields"][1]["value"] = reuse["values"]["account"].clone();
    cfg["channels"][0]["fields"][1]["configured"] = json!(true);
    cfg["channels"][0]["reusable_binding"] = Value::Null;
    f.send(p, json!({"op":"settings","hub":"personal","request_id":save["request_id"],"source_op":"channel_save","ok":true,"settings":cfg}));
    let s = inspect(&f, p);
    assert!(s.settings(link).is_null());
    assert_mode("primary", None);
    control(&f, p, edit);
    assert_mode("primary", Some("primary"));
    pick(&f, p, mode, "outbound_only");
    assert_mode("primary", Some("outbound_only"));
    assert_eq!(f.frames_for(p, "save_hub_service").count(), 0);
    control(&f, p, "settings_tab:apps");
    control(&f, p, "settings_tab:channels");
    assert_eq!(
        inspect(&f, p).settings(mode)["selected_id"],
        "outbound_only"
    );
    control(&f, p, save_service);
    let change = latest(&f, p, "save_hub_service");
    assert_eq!(change["hub"], "personal");
    assert_eq!(change["channel_id"], "channel");
    assert_eq!(change["inbound_mode"], "outbound_only");
    assert_eq!(change["values"], json!({}));
    cfg["channels"][0]["inbound_mode"] = json!("outbound_only");
    cfg["channels"][0]["can_pair"] = json!(false);
    f.send(p, json!({"op":"settings","hub":"personal","request_id":change["request_id"],"source_op":"save_hub_service","ok":true,"settings":cfg}));
    assert_mode("outbound_only", None);
    if std::env::var_os("CITO_TEST_SNAPSHOT_DIR").is_some() {
        // Let the earlier personal Save confirmation expire before the resting capture.
        wait(|| inspect_mounted(&f, p).settings("channel_summary:channel")["text"] == "@alice");
    }
    capture_mode("outbound-only-summary", None);
    control(&f, p, edit);
    assert_mode("outbound_only", Some("outbound_only"));
    capture_mode("outbound-only-editor", Some("outbound_only"));
    pick(&f, p, mode, "primary");
    assert_mode("outbound_only", Some("primary"));
    render_png(&f, p, "settings", "settings-channels-primary-draft.png");
    capture_mode("primary-draft", Some("primary"));
    control(&f, p, save_service);
    let attempted = latest(&f, p, "save_hub_service");
    assert_eq!(attempted["inbound_mode"], "primary");
    f.send(p, json!({"op":"settings","hub":"personal","request_id":attempted["request_id"],
        "source_op":"save_hub_service","channel_id":"channel","ok":false,"error":"Service save failed.","settings":cfg}));
    assert_mode("outbound_only", Some("primary"));
    let failed = inspect(&f, p);
    assert_eq!(
        failed.settings("settings_error_label")["text"],
        "Service save failed."
    );
    assert_eq!(failed.settings(save_service)["enabled"], true);
    render_png(&f, p, "settings", "settings-channels-mode-save-failed.png");
    capture_mode("mode-save-failed", Some("primary"));

    // A passive commit must update the mounted heading without replacing the editor.
    let secret = "channel_field:channel:secret";
    f.send(p, json!({"op":"test_focus_field","id":secret}));
    let before = inspect_mounted(&f, p);
    cfg["channels"][0]["inbound_mode"] = json!("primary");
    f.send(p, json!({"op":"settings","hub":"personal","settings":cfg}));
    assert_mode("primary", Some("primary"));
    let deferred = inspect_mounted(&f, p);
    assert_eq!(deferred["settings_rebuild_deferred"], true);
    assert_eq!(deferred["field_editors"][0]["id"], secret);
    assert_eq!(
        deferred["field_editors"][0]["instance"],
        before["field_editors"][0]["instance"]
    );
    f.send(p, json!({"op":"test_end_editing"}));
    assert_mode("primary", Some("primary"));
}

#[test]
fn initial_service_save_carries_the_selected_delivery_mode_and_credentials() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    let channel = &mut cfg["channels"][0];
    channel["hub_ready"] = json!(false);
    channel["status"] = json!("not_configured");
    channel["supports_outbound_only"] = json!(true);
    channel["setup_guide"] = json!(["Create a shared service credential."]);
    channel["setup_guide_url"] = json!("https://example.com/guide");
    channel["fields"][0]["configured"] = json!(false);
    channel["fields"][0]["value"] = Value::Null;
    open_settings(&f, p, &cfg, "channels");
    let mode = "channel_delivery_mode:channel";
    let save = "save_hub_service:channel";
    let ready = inspect(&f, p);
    assert_eq!(
        ready.settings("open_channel_setup_guide:channel")["tooltip"],
        "https://example.com/guide"
    );
    assert_eq!(ready.settings(mode)["text"], "Replies & Alerts (Primary)");
    assert_eq!(ready.settings(save)["enabled"], false);
    pick(&f, p, mode, "outbound_only");
    input(&f, p, "channel_field:channel:secret", "service-credential");
    assert_eq!(f.frames_for(p, "save_hub_service").count(), 0);
    control(&f, p, save);
    let request = latest(&f, p, "save_hub_service");
    assert_eq!(request["scope"], "hub");
    assert_eq!(request["inbound_mode"], "outbound_only");
    assert_eq!(request["values"]["secret"], "service-credential");
}

#[test]
fn long_reusable_binding_shares_the_visible_action_bar_with_manual_controls() {
    let source = "w".repeat(63);
    let account = format!("@{}", "W".repeat(31));
    let service = format!("@{}", "m".repeat(31));
    let layouts = [("overlay", 1), ("legacy", 0)]
        .into_iter()
        .flat_map(|style| {
            [("outbound_only", false), ("primary", true)]
                .into_iter()
                .map(move |mode| (style, mode))
        });
    for ((style, raw_style), (mode, can_pair)) in layouts {
        let (f, p) = ui_fixture();
        let mut cfg = settings();
        cfg["hubs"][1]["name"] = json!(source);
        let ch = &mut cfg["channels"][0];
        ch["hub_provided"] = json!(true);
        ch["supports_outbound_only"] = json!(true);
        ch["service_identity"] = json!("service-42");
        ch["inbound_mode"] = json!(mode);
        ch["can_pair"] = json!(can_pair);
        ch["can_unpair"] = json!(false);
        ch["pairing_manual_disclosure"] = json!(!can_pair);
        ch["service_label"] = json!(service);
        ch["reusable_binding"] = json!({"source_hub":source,"display_label":account,"values":{"account":"subscriber-42"},
            "source_authority":{"hub":source,"endpoint":"http://127.0.0.1:4291","epoch":1,"principal_id":"alice","auth_mode":"none"}});
        if style == "overlay" {
            f.send(p, json!({"op":"test_tile_scroll_views","style":"legacy"}));
        }
        f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
        open_settings(&f, p, &cfg, "channels");
        input(&f, p, "channel_field:channel:account", "typed-account");
        let s = inspect(&f, p); // Includes AppKit hit-testing of enabled controls in the viewport.
        let link = "reuse_channel_binding:channel";
        assert_eq!(
            s.settings(link)["tooltip"],
            format!("Link {account} (from '{source}')")
        );
        assert_eq!(
            s.settings("stratum_hub_title:channel")["tooltip"],
            format!(
                "{service} · {}",
                if mode == "outbound_only" {
                    "Alerts only"
                } else {
                    "Replies enabled"
                }
            )
        );
        assert_eq!(s.settings("pair_channel:channel").is_null(), !can_pair);
        for tab in ["apps", "channels", "hubs"] {
            let scroll = s.settings(&format!("settings_{tab}_tab"));
            assert_eq!(scroll["scroller_style"], raw_style, "{style}/{mode}/{tab}");
            let width = scroll["width"].as_f64().unwrap();
            let content_width = scroll["content_width"].as_f64().unwrap();
            if style == "legacy" && scroll["scroll_required"] == true {
                assert!(content_width < width, "{style}/{mode}/{tab}");
            } else {
                assert_eq!(content_width, width, "{style}/{mode}/{tab}");
            }
            assert_eq!(
                scroll["document_width"], content_width,
                "{style}/{mode}/{tab}"
            );
        }
        let viewport = s.settings("settings_channels_tab");
        assert_eq!(viewport["height"], 330, "{style}/{mode}");
        let card = s.settings("settings_channel:channel");
        assert_eq!(
            card["width"],
            viewport["content_width"].as_f64().unwrap() - 40.0,
            "{style}/{mode}"
        );
        let bar = s.settings("stratum_user:channel");
        for id in [link, "test_channel:channel", "save_channel:channel"] {
            let control = s.settings(id);
            assert_eq!(control["hidden"], false, "{style}/{mode}: {id}");
            assert_eq!(control["enabled"], true, "{style}/{mode}: {id}");
            for (axis, extent, origin, viewport_extent) in [
                ("x", "width", "content_x", "content_width"),
                ("y", "height", "content_y", "content_height"),
            ] {
                let start = card[axis].as_f64().unwrap()
                    + bar[axis].as_f64().unwrap()
                    + control[axis].as_f64().unwrap()
                    - viewport[origin].as_f64().unwrap();
                assert!(
                    start >= 0.
                        && start + control[extent].as_f64().unwrap()
                            <= viewport[viewport_extent].as_f64().unwrap(),
                    "{style}/{mode}: {id} starts at {start} outside {axis} viewport ({}pt)",
                    viewport[viewport_extent]
                );
            }
        }
    }
}

#[test]
fn v41_new_test_receipts_override_health_until_the_next_changed_health_frame() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["channels"][0]["warning"] = json!(true);
    cfg["channels"][0]["detail"] = json!("Credentials rejected. Update your token.");
    let frame = state_with_settings(cfg.clone());
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");
    f.send(p,json!({"op":"channel_test_result","channel_id":"channel","ok":true,"detail":"Test accepted"}));
    assert_eq!(
        inspect(&f, p).settings("settings_channel_detail:channel")["text"],
        "Test accepted"
    );
    f.send(p, json!({"op":"settings","settings":cfg}));
    assert_eq!(
        inspect(&f, p).settings("settings_channel_detail:channel")["text"],
        "Test accepted",
        "An unchanged health tick cannot displace the newer test receipt"
    );
    cfg["launch_at_login"] = json!(true);
    f.send(p, json!({"op":"settings","settings":cfg}));
    assert_eq!(
        inspect(&f, p).settings("settings_channel_detail:channel")["text"],
        "Test accepted",
        "An unrelated settings change cannot displace the newer test receipt"
    );
    cfg["channels"][0]["detail"] = json!("New gateway failure. Update your token.");
    f.send(p, json!({"op":"settings","settings":cfg}));
    assert_eq!(
        inspect(&f, p).settings("settings_channel_detail:channel")["text"],
        "New gateway failure. Update your token."
    );
    cfg["channels"][0]["warning"] = json!(false);
    cfg["channels"][0]["status"] = json!("ready");
    f.send(p, json!({"op":"settings","settings":cfg}));
    assert!(inspect(&f, p)
        .settings("settings_channel_detail:channel")
        .is_null());
    control(&f, p, "settings_tab:hubs");
    control(&f, p, "open_add_hub");
    control(&f, p, "settings_tab:channels");
    f.send(p, json!({"op":"test_settings_key","key":"return"}));
    inspect(&f, p);
    assert!(f.frames_for(p, "setup_save_hub").next().is_none());
    f.send(p, json!({"op":"test_settings_key","key":"escape"}));
    assert_eq!(inspect(&f, p)["settings_open"], false);
}

#[test]
fn v39_manifest_pairing_first_correlates_copy_and_preserves_feedback_on_refresh() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["channels"][0]["pairing_manual_disclosure"] = json!(true);
    cfg["channels"][0]["pairing_open_url_label"] = json!("Open Pairing Link ↗");
    let frame = state_with_settings(cfg.clone());
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");
    let s = inspect(&f, p);
    assert!(s.settings("channel_field:channel:account").is_null());
    assert!(s.settings("save_channel:channel").is_null());
    assert_eq!(s.settings("test_channel:channel")["hidden"], true);
    control(&f, p, "manual_channel:channel");
    let s = inspect(&f, p);
    assert_eq!(s.settings("test_channel:channel")["enabled"], false);
    assert_eq!(s.settings("save_channel:channel")["enabled"], false);
    f.send(
        p,
        json!({"op":"test_settings_input","id":"channel_field:channel:account","value":"42"}),
    );
    let complete = inspect(&f, p);
    assert_eq!(complete.settings("test_channel:channel")["enabled"], true);
    assert_eq!(complete.settings("save_channel:channel")["enabled"], true);
    f.send(
        p,
        json!({"op":"test_settings_input","id":"channel_field:channel:account","value":""}),
    );
    assert_eq!(
        inspect(&f, p).settings("test_channel:channel")["enabled"],
        false
    );
    control(&f, p, "manual_channel:channel");
    control(&f, p, "pair_channel:channel");
    let request = latest(&f, p, "channel_pair");
    let mut pair = json!({"op":"pair_code","hub":request["hub"],"channel_id":"channel","request_id":"unrelated","code":"cito-example","instruction":"Send /start cito-example","pairing_command":"/start cito-example","pairing_url":"https://example.com/pair"});
    send_ui_fixture(&f, p, pair.clone());
    assert_ne!(inspect(&f, p)["clipboard"], "/start cito-example");
    pair["request_id"] = request["request_id"].clone();
    send_ui_fixture(&f, p, pair);
    let s = inspect(&f, p);
    assert_eq!(s["clipboard"], "/start cito-example");
    assert_eq!(s.settings("copy_pair_command:channel")["text"], "✓ Copied");
    assert_eq!(
        s.settings("open_pair_url:channel")["text"],
        "Open Pairing Link ↗"
    );
    assert!(s.settings("pair_channel:channel").is_null());
    cfg["channels"][0]["pairing_instruction"] = json!("Send /start cito-example");
    cfg["channels"][0]["pairing_command"] = json!("/start cito-example");
    cfg["channels"][0]["pairing_url"] = json!("https://example.com/pair");
    f.send(p, json!({"op":"settings","settings":cfg}));
    assert_eq!(
        inspect(&f, p).settings("copy_pair_command:channel")["text"],
        "✓ Copied"
    );

    cfg["settings_hub"] = json!("work");
    cfg["channels"][0]["pairing_instruction"] = json!("Send the work command");
    cfg["channels"][0]["pairing_command"] = json!("/start work-code");
    f.send(p, json!({"op":"settings","settings":cfg}));
    pick(&f, p, "channel_hub_picker", "work");
    assert_eq!(
        inspect(&f, p).settings("copy_pair_command:channel")["text"],
        "Copy Command"
    );
    control(&f, p, "copy_pair_command:channel");
    assert_eq!(inspect(&f, p)["clipboard"], "/start work-code");
    pick(&f, p, "channel_hub_picker", "personal");
    control(&f, p, "copy_pair_command:channel");
    assert_eq!(inspect(&f, p)["clipboard"], "/start cito-example");
}
#[test]
fn inbox_attachments_pause_agents_and_unavailable_details_follow_live_state() {
    // Stop requires the daemon's exact device and session bindings even as attachments change.
    let f = Fixture::new(json!({"hubs":{"local":{"url":"local://","autoListen":true}}}));
    let meta = f.provider("delivered");
    f.daemon(&[]);
    f.tool("cito_listen", json!({"hub":"local","about":"Review"}), meta);
    let p = start(&f);
    let mut frame = f.snapshot();
    let mut cfg = settings();
    cfg["hubs"] = frame["hubs"].clone();
    cfg["settings_hub"] = json!("local");
    frame["settings"] = cfg.clone();
    send_ui_fixture(&f, p, frame.clone());
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");
    frame["hubs"][0]["human_control_revision"] = json!(7);
    frame["hubs"][0]["human_state_status"] = json!("current");
    frame["hubs"][0]["human_paused"] = json!(false);
    cfg["hubs"][0]["human_control_revision"] = json!(7);
    cfg["hubs"][0]["human_state_status"] = json!("current");
    let local = json!({"channel_id":"here:human","location":"device","host_id":"here","display_name":"laptop.local","availability":"ACTIVE","is_local":true});
    let other = json!({"channel_id":"other:human","location":"device","host_id":"other","display_name":"desktop.local","availability":"ACTIVE","is_local":false});
    let external = json!({"channel_id":"hub:channel","location":"hub","plugin_id":"channel","display_name":"Messenger","availability":"ACTIVE","is_local":false});
    for (attachments, summary) in [
        (json!([]), "Activity"),
        (json!([local.clone()]), "Activity on this Mac"),
        (
            json!([local.clone(), other.clone()]),
            "Activity · This Mac + 1 other Mac",
        ),
        (
            json!([external.clone(), other.clone()]),
            "Messenger · Activity · 1 Mac",
        ),
        (json!([external, local]), "Messenger · Activity on this Mac"),
    ] {
        frame["hubs"][0]["attachments"] = attachments.clone();
        cfg["hubs"][0]["attachments"] = attachments;
        frame["settings"] = cfg.clone();
        send_ui_fixture(&f, p, frame.clone());
        let snapshot = inspect(&f, p);
        assert!(
            nodes(&snapshot["settings_items"])
                .iter()
                .any(|n| n["text"] == summary),
            "{summary}"
        );
        assert_eq!(
            snapshot
                .menu("fleet_device_options:this_mac")
                .option("stop_all")["title"],
            "Stop All Sessions on This Mac…"
        );
        assert!(super::menu::local_stop_available(&snapshot));
        assert_eq!(snapshot.settings("toggle_inbox")["enabled"], true);
    }
    control(&f, p, "toggle_inbox");
    let update = latest(&f, p, "human_inbox_update");
    assert_eq!(update["expected_control_revision"], 7);
    assert_eq!(update["paused"], true);
    super::menu::open_local_stop_sheet(&f, p);
    assert_eq!(f.frames_for(p, "unlisten_all").count(), 0);
    control(&f, p, "confirmation_accept");
    let stop = latest(&f, p, "unlisten_all");
    assert_eq!(stop["hub"], "local");
    assert_eq!(
        stop["expected_authority"],
        frame["hubs"][0]["action_authority"]
    );
    cfg["channels"][0]["warning"] = json!(true);
    cfg["channels"][0]["error_origin"] = json!("user");
    cfg["channels"][0]["status"] = json!("ready");
    cfg["channels"][0]["configured"] = json!(true);
    cfg["channels"][0]["detail"] = json!(
        "Connection unavailable.\nThe remote gateway rejected the request.\nCheck credentials and try again."
    );
    f.send(p, json!({"op":"settings","settings":cfg}));
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");
    let s = inspect(&f, p);
    let detail = s.settings("settings_channel_detail:channel");
    let card = s.settings("settings_channel:channel");
    assert!(detail["height"].as_f64().unwrap() > 28.0);
    assert!(card["height"].as_f64().unwrap() >= detail["height"].as_f64().unwrap() + 46.0);
    assert!(detail["y"].as_f64().unwrap() >= 8.0);
    for appearance in ["light", "dark"] {
        inspect_as(&f, p, Some(appearance));
    }
}

#[test]
fn v39_personal_edit_unpair_repair_and_cancel_reset_transient_ui() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["channels"][0]["configured"] = json!(true);
    cfg["channels"][0]["status"] = json!("ready");
    cfg["channels"][0]["fields"][1]["configured"] = json!(true);
    cfg["channels"][0]["fields"][1]["value"] = json!("42");
    cfg["channels"][0]["pairing_manual_disclosure"] = json!(true);
    let frame = state_with_settings(cfg.clone());
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");
    for cancel in ["cancel_edit_user_channel:channel", "escape"] {
        control(&f, p, "edit_user_channel:channel");
        f.send(p,json!({"op":"test_settings_input","id":"channel_field:channel:account","value":"discard"}));
        if cancel == "escape" {
            f.send(
                p,
                json!({"op":"test_focus_field","id":"channel_field:channel:account"}),
            );
            f.send(p, json!({"op":"test_settings_key","key":"escape"}));
        } else {
            control(&f, p, cancel);
        }
        assert_eq!(
            inspect(&f, p).settings("confirmation_accept")["text"],
            "Discard Draft"
        );
        control(&f, p, "confirmation_cancel");
        assert_eq!(
            inspect(&f, p).settings("channel_field:channel:account")["text"],
            "discard"
        );
        control(&f, p, "cancel_edit_user_channel:channel");
        control(&f, p, "confirmation_accept");
        let s = inspect(&f, p);
        assert!(!s.settings("channel_summary:channel").is_null());
        control(&f, p, "edit_user_channel:channel");
        assert_eq!(
            inspect(&f, p).settings("channel_field:channel:account")["text"],
            "42"
        );
        control(&f, p, "cancel_edit_user_channel:channel");
    }
    control(&f, p, "edit_user_channel:channel");
    channel_menu(&f, p, "more_channel:channel", "Unpair");
    control(&f, p, "confirmation_accept");
    confirm_channel_action(&f, p, "channel_unpair");
    cfg["channels"][0]["configured"] = json!(false);
    cfg["channels"][0]["status"] = json!("hub_ready");
    cfg["channels"][0]["fields"][1]["configured"] = json!(false);
    cfg["channels"][0]["fields"][1]["value"] = json!("");
    f.send(p, json!({"op":"settings","settings":cfg}));
    let s = inspect(&f, p);
    assert!(s.settings("channel_field:channel:account").is_null());
    let manual = s.settings("manual_channel:channel");
    assert_eq!(manual["x"], 12);
    assert_eq!(manual["children"][0]["x"], 0);
    let width = manual["width"].as_f64().unwrap();
    assert!(width >= manual["label_measured_width"].as_f64().unwrap());
    assert!(
        width < 190.0,
        "short disclosure text should not reserve a fixed width"
    );
    for round in 0..2 {
        control(&f, p, "pair_channel:channel");
        let request = latest(&f, p, "channel_pair");
        f.send(p,json!({"op":"pair_code","hub":request["hub"],"channel_id":"channel","request_id":request["request_id"],"instruction":"Send /start cito-example","pairing_command":"/start cito-example"}));
        assert_eq!(
            inspect(&f, p).settings("copy_pair_command:channel")["text"],
            "✓ Copied"
        );
        f.send(p, json!({"op":"settings","source_op":"channel_pair","hub":request["hub"],"channel_id":"channel","request_id":request["request_id"],"ok":true,"committed":true}));
        if round == 0 {
            control(&f, p, "cancel_pair_channel:channel");
            confirm_channel_action(&f, p, "channel_cancel_pair");
            f.send(p, json!({"op":"settings","settings":cfg}));
            let s = inspect(&f, p);
            assert!(s.settings("copy_pair_command:channel").is_null());
        }
    }
    cfg["channels"][0]["configured"] = json!(true);
    cfg["channels"][0]["status"] = json!("ready");
    cfg["channels"][0]["fields"][1]["configured"] = json!(true);
    cfg["channels"][0]["fields"][1]["value"] = json!("42");
    f.send(p, json!({"op":"settings","settings":cfg}));
    let s = inspect(&f, p);
    assert!(!s.settings("channel_summary:channel").is_null());
    assert!(s.settings("channel_field:channel:account").is_null());
    control(&f, p, "edit_user_channel:channel");
    control(&f, p, "pair_channel:channel");
    let request = latest(&f, p, "channel_pair");
    f.send(p,json!({"op":"pair_code","hub":request["hub"],"channel_id":"channel","request_id":request["request_id"],"instruction":"Send /start cito-again","pairing_command":"/start cito-again"}));
    assert!(!inspect(&f, p)
        .settings("copy_pair_command:channel")
        .is_null());
    f.send(p, json!({"op":"settings","settings":cfg}));
    let s = inspect(&f, p);
    assert!(!s.settings("channel_summary:channel").is_null());
    assert!(s.settings("channel_field:channel:account").is_null());
}

#[test]
fn a_pending_pair_survives_a_refresh_and_a_committed_cancel_rejects_late_codes() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    open_settings(&f, p, &cfg, "channels");
    control(&f, p, "pair_channel:channel");
    let pair = latest(&f, p, "channel_pair");
    cfg["channels"][0]["configured"] = json!(true);
    cfg["channels"][0]["status"] = json!("ready");
    f.send(p, json!({"op":"settings","settings":cfg}));
    let code = json!({"op":"pair_code","hub":pair["hub"],"channel_id":"channel","request_id":pair["request_id"],"instruction":"Link your account","pairing_command":"/link example"});
    pick(&f, p, "channel_hub_picker", "work");
    f.send(p, json!({"op":"test_clipboard","text":"Work draft"}));
    send_ui_fixture(&f, p, code.clone());
    assert_eq!(inspect(&f, p)["clipboard"], "Work draft");
    pick(&f, p, "channel_hub_picker", "personal");
    control(&f, p, "copy_pair_command:channel");
    assert_eq!(inspect(&f, p)["clipboard"], "/link example");
    control(&f, p, "cancel_pair_channel:channel");
    confirm_channel_action(&f, p, "channel_cancel_pair");
    f.send(p, json!({"op":"test_clipboard","text":"Keep this"}));
    send_ui_fixture(&f, p, code);
    let settled = inspect(&f, p);
    assert_eq!(settled["clipboard"], "Keep this");
    assert!(settled.settings("pairing_instruction:channel").is_null());
}

#[test]
fn v39_live_channel_health_overrides_stored_test_success_and_recovers() {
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
    control(&f, p, "test_channel:channel");
    inspect(&f, p);
    assert!(f.frames_for(p, "channel_test").next().is_some());
    let tested = "Test message accepted by the channel";
    send_ui_fixture(
        &f,
        p,
        json!({"op":"channel_test_result","channel_id":"channel","ok":true,"detail":tested}),
    );
    assert_eq!(
        inspect(&f, p).settings("settings_channel_detail:channel")["text"],
        tested
    );
    for (detail, presented) in [
        (
            "HTTP 409: another polling request is active. Stop the other poller.",
            "HTTP another polling request is active. Stop the other poller.",
        ),
        (
            "Delivery outcome unknown. Check the destination before retrying.",
            "Delivery outcome unknown. Check the destination before retrying.",
        ),
        (
            "HTTP 401: credentials rejected. Update the gateway token.",
            "HTTP credentials rejected. Update the gateway token.",
        ),
    ] {
        cfg["channels"][0]["warning"] = json!(true);
        cfg["channels"][0]["detail"] = json!(detail);
        send_ui_fixture(&f, p, json!({"op":"settings","settings":cfg}));
        let s = inspect(&f, p);
        assert_eq!(
            s.settings("settings_channel_detail:channel")["text"],
            presented
        );
        assert_eq!(
            s.settings("settings_channel_detail:channel")["tooltip"],
            presented
        );
        assert_eq!(
            s.settings("settings_channel_status:channel")["text"],
            "Connected"
        );
        cfg["channels"][0]["status"] = json!("ready");
        cfg["channels"][0]["warning"] = json!(false);
        cfg["channels"][0]["detail"] = json!("Connected");
        send_ui_fixture(&f, p, json!({"op":"settings","settings":cfg}));
        let s = inspect(&f, p);
        assert_eq!(
            s.settings("settings_channel_status:channel")["text"],
            "Connected"
        );
        assert!(s.settings("settings_channel_detail:channel").is_null());
    }
}

#[test]
fn resting_telegram_fits_the_two_hub_viewport_after_resize() {
    for style in ["overlay", "legacy"] {
        let (f, p) = ui_fixture();
        let mut cfg = settings();
        let channel = &mut cfg["channels"][0];
        channel["id"] = json!("telegram");
        channel["display_name"] = json!("Telegram");
        channel["configured"] = json!(true);
        channel["status"] = json!("ready");
        channel["display_label"] = json!("@alice");
        channel["service_label"] = json!("@example_bot");
        let mut frame = state_with_settings(cfg);
        frame["hubs"][0]["this_mac_human"] =
            json!({"state":"detached","can_attach":true,"can_detach":false});
        send_ui_fixture(&f, p, frame.clone());
        control(&f, p, "open_settings");
        control(&f, p, "settings_tab:channels");
        f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
        for (width, height) in [(520, 460), (480, 360), (640, 540)] {
            f.send(p, json!({"op":"test_resize_panel","surface":"settings","width":width,"height":height}));
            f.send(p, json!({"op":"test_settings_scroll","offset":1000}));
            let snapshot = inspect_unchecked(&f, p, None);
            assert_snapshot_clean(&snapshot);
            let viewport = snapshot.settings("settings_channels_tab");
            assert_eq!(viewport["content_height"], height - 130);
            assert_eq!(viewport["document_width"], viewport["content_width"]);
            let scrolls = width == 480;
            assert_eq!(viewport["scroll_required"], scrolls, "{style}/{width}");
            assert_eq!(
                snapshot.settings("inbox_control_title")["text"],
                "Inbox · @alice"
            );
            let visible = |view: &Value, id: &str| {
                view["fully_visible_rows"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(id))
            };
            for id in [
                "inbox_control_bar",
                "this_mac_row",
                "inbox_ack_on_delivery",
                "external_channels_heading",
            ] {
                assert!(visible(&viewport, id), "{style}/{width}: {id}");
            }
            if scrolls {
                f.send(p, json!({"op":"test_settings_scroll","offset":0}));
            }
            let bottom = inspect_unchecked(&f, p, None);
            assert_snapshot_clean(&bottom);
            let bottom = bottom.settings("settings_channels_tab");
            for id in [
                "settings_channel:telegram",
                "hub_services_heading",
                "stratum_hub:telegram",
            ] {
                assert!(visible(&bottom, id), "{style}/{width}: {id}");
            }
        }

        // Force a resting document taller than the stock viewport to exercise both size guards.
        frame["settings"]["channels"][0]["display_label"] = json!("Personal account ".repeat(32));
        send_ui_fixture(&f, p, frame);
        for (width, height) in [(480, 460), (520, 360), (520, 460)] {
            f.send(p, json!({"op":"test_resize_panel","surface":"settings","width":width,"height":height}));
            let s = inspect_unchecked(&f, p, None);
            assert_eq!(s.settings("settings_channels_tab")["scroll_required"], true);
            if (width, height) == (520, 460) {
                assert!(s["clipped_views"].as_array().unwrap().iter().any(|issue| {
                    issue.as_str().is_some_and(|s| {
                        s.starts_with("settings_channels_tab: default viewport needs scrolling")
                    })
                }));
            } else {
                assert_snapshot_clean(&s);
            }
        }
    }
}

#[test]
fn delivery_uncertainty_wraps_at_the_default_channel_width() {
    let detail = "Delivery outcome unknown; automatic replay stopped to avoid duplicates. Telegram sendMessage request failed";
    let id = "settings_channel_detail:channel";
    for (style, raw_style) in [("overlay", 1), ("legacy", 0)] {
        let (f, p) = ui_fixture();
        let mut cfg = settings();
        send_ui_fixture(&f, p, state_with_settings(cfg.clone()));
        control(&f, p, "open_settings");
        control(&f, p, "settings_tab:channels");
        f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
        let tab = "settings_channels_tab";
        let check_resting_viewport = |snapshot: &Value, height| {
            let viewport = snapshot.settings(tab);
            assert_eq!(viewport["height"], height, "{style}");
            assert_eq!(viewport["content_height"], height, "{style}");
            assert_eq!(viewport["scroller_style"], raw_style);
            assert_eq!(viewport["scroll_required"], false);
            assert_eq!(viewport["document_width"], viewport["content_width"]);
            // The scroller should not claim width when the document fits.
            assert_eq!(viewport["width"], viewport["content_width"]);
            for id in ["inbox_ack_on_delivery", "settings_launch_at_login"] {
                let checkbox = snapshot.settings(id);
                assert_compact_checkbox(&checkbox);
                let right = checkbox["x"].as_f64().unwrap() + checkbox["width"].as_f64().unwrap();
                let available = if id == "inbox_ack_on_delivery" {
                    "content_width"
                } else {
                    "width"
                };
                assert!(
                    right <= viewport[available].as_f64().unwrap(),
                    "{style}: {id}"
                );
            }
        };
        check_resting_viewport(&inspect(&f, p), 330);
        cfg["hubs"][1]["enabled"] = json!(false);
        send_ui_fixture(&f, p, state_with_settings(cfg.clone()));
        check_resting_viewport(&inspect(&f, p), 368);
        send_ui_fixture(
            &f,
            p,
            json!({"op":"error","source_op":"set_launch_at_login","error":"Could not update login preference."}),
        );
        let banner = inspect(&f, p);
        assert!(banner.settings("settings_error_banner").is_object());
        let banner_height = banner.settings("settings_error_banner")["height"]
            .as_i64()
            .unwrap();
        check_resting_viewport(&banner, 368 - banner_height - 8);
        control(&f, p, "dismiss_settings_error");
        check_resting_viewport(&inspect(&f, p), 368);

        cfg["channels"][0]["warning"] = json!(true);
        cfg["channels"][0]["detail"] = json!(detail);
        send_ui_fixture(&f, p, json!({"op":"settings","settings":cfg}));
        let s = inspect(&f, p);
        assert_eq!(s.settings(tab)["scroller_style"], raw_style);
        let label = s.settings(id);
        assert_eq!(label["text"], detail);
        assert_eq!(label["tooltip"], detail);
        assert_eq!(label["maximum_lines"], 0);
        assert!(
            label["height"].as_f64().unwrap() >= 26.0,
            "{style}: {label}"
        );
        assert_eq!(s["truncated_labels"], json!([]));

        // A growing diagnostic measures its full height without replacing the editor.
        let field = "channel_field:channel:account";
        f.send(p, json!({"op":"test_focus_field","id":field}));
        let before = inspect(&f, p);
        assert_eq!(before["field_editors"][0]["id"], field);
        let longer = format!("{detail}. {detail}. {detail}.");
        cfg["channels"][0]["detail"] = json!(longer);
        send_ui_fixture(&f, p, json!({"op":"settings","settings":cfg}));
        let mounted = inspect(&f, p);
        let preview = mounted.settings(id);
        assert_eq!(preview["instance"], label["instance"]);
        assert_eq!(preview["maximum_lines"], 0);
        assert!(preview["height"].as_f64().unwrap() > label["height"].as_f64().unwrap());
        assert_eq!(preview["tooltip"], longer);
        assert_eq!(
            mounted["field_editors"][0]["instance"],
            before["field_editors"][0]["instance"]
        );
        f.send(p, json!({"op":"test_end_editing"}));
        let label = inspect(&f, p).settings(id);
        assert_eq!(label["maximum_lines"], 0);

        // Resizing to the admitted minimum keeps the mounted wrapping label complete.
        f.send(
            p,
            json!({"op":"test_resize_panel","surface":"settings","width":480,"height":360}),
        );
        let narrow = inspect_unchecked(&f, p, None);
        let resized = narrow.settings(id);
        assert_eq!(resized["instance"], label["instance"]);
        assert_eq!(resized["height"], label["height"]);
        assert!(resized["width"].as_f64().unwrap() < label["width"].as_f64().unwrap());
        assert!(
            !narrow["truncated_labels"]
                .as_array()
                .unwrap()
                .contains(&json!(id)),
            "{style}: {}",
            narrow["truncated_labels"]
        );
    }
}

#[test]
fn sibling_channel_diagnostic_retiles_document_without_replacing_the_editor() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    let mut sibling = cfg["channels"][0].clone();
    sibling["id"] = json!("alerts");
    sibling["configured"] = json!(true);
    sibling["status"] = json!("ready");
    sibling["fields"][1]["configured"] = json!(true);
    sibling["fields"][1]["value"] = json!("42");
    cfg["channels"].as_array_mut().unwrap().push(sibling);
    open_settings(&f, p, &cfg, "channels");
    f.send(p, json!({"op":"test_tile_scroll_views","style":"legacy"}));
    let field = "channel_field:channel:account";
    f.send(p, json!({"op":"test_focus_field","id":field}));
    f.send(p, json!({"op":"test_editor_marked","value":"draft"}));
    let before = inspect(&f, p);
    let scroll = "settings_channels_tab";
    let card = "settings_channel:alerts";
    let detail = "settings_channel_detail:alerts";
    let height = |node: Value, key: &str| node[key].as_f64().unwrap();
    assert_eq!(before["field_editors"][0]["id"], field);
    assert_eq!(before["field_editors"][0]["marked"], true);
    assert_eq!(before.settings(scroll)["scroll_required"], true);
    assert!(before.settings(detail).is_null());
    for warning in [true, false] {
        cfg["channels"][1]["warning"] = json!(warning);
        cfg["channels"][1]["detail"] = json!("Check the destination before sending another alert.");
        send_ui_fixture(&f, p, json!({"op":"settings","settings":cfg}));
        let mounted = inspect(&f, p);
        assert_eq!(mounted["settings_rebuild_deferred"], true);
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
                mounted["field_editors"][0][key], before["field_editors"][0][key],
                "{key}"
            );
        }
        assert_eq!(
            mounted.settings(field)["instance"],
            before.settings(field)["instance"]
        );
        assert_eq!(
            mounted.settings(card)["instance"],
            before.settings(card)["instance"]
        );
        assert_eq!(mounted.settings(detail).is_object(), warning);
        let delta = if warning { 14.0 } else { 0.0 };
        assert_eq!(
            height(mounted.settings(card), "height") - height(before.settings(card), "height"),
            delta
        );
        assert_eq!(
            height(mounted.settings(scroll), "document_height")
                - height(before.settings(scroll), "document_height"),
            delta
        );
    }
}

#[test]
fn deferred_channel_save_retires_only_confirmed_draft_bytes() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    let channel = &mut cfg["channels"][0];
    channel["configured"] = json!(true);
    channel["status"] = json!("ready");
    channel["fields"][1]["value"] = json!("original");
    let mut second = channel["fields"][1].clone();
    second["key"] = json!("second");
    channel["fields"].as_array_mut().unwrap().push(second);
    open_settings(&f, p, &cfg, "channels");
    control(&f, p, "edit_user_channel:channel");
    control(&f, p, "edit_hub_service:channel");
    let account = "channel_field:channel:account";
    let second = "channel_field:channel:second";
    input(&f, p, "channel_field:channel:secret", "sibling");
    input(&f, p, account, "first");
    input(&f, p, second, "caf\u{e9}");
    control(&f, p, "save_channel:channel");
    let action = latest(&f, p, "channel_save");
    input(&f, p, second, "cafe\u{301}");
    cfg["channels"][0]["fields"][1]["value"] = json!("first");
    cfg["channels"][0]["fields"][2]["value"] = json!("caf\u{e9}");
    let publish = |cfg: &Value| send_ui_fixture(&f, p, state_with_settings(cfg.clone()));
    publish(&cfg);
    let mut changed = cfg.clone();
    changed["channels"][0]["fields"][1]["value"] = json!("changed");
    changed["channels"][0]["fields"][2]["value"] = json!("changed");
    publish(&changed);
    assert_eq!(inspect(&f, p).settings(account)["text"], "first");
    publish(&cfg);
    f.send(p, json!({"op":"settings","hub":action["hub"],"source_op":"channel_save","request_id":action["request_id"],"committed":true}));
    // An identical authoritative projection still owes reconciliation.
    publish(&cfg);
    publish(&changed);
    let fresh = inspect(&f, p);
    assert_eq!(fresh.settings(account)["text"], "changed");
    assert_eq!(fresh.settings(second)["text"], "cafe\u{301}");
    control(&f, p, "save_hub_service:channel");
    assert_eq!(
        latest(&f, p, "save_hub_service")["values"]["secret"],
        "sibling"
    );
}

#[test]
fn overlapping_channel_receipts_acknowledge_only_the_matching_scope_and_draft() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["channels"][0]["fields"][0]["value"] = json!("");
    cfg["channels"][0]["fields"][1]["type"] = json!("secret");
    cfg["channels"][0]["fields"][1]["configured"] = json!(true);
    open_settings(&f, p, &cfg, "channels");
    control(&f, p, "edit_hub_service:channel");
    let save = |field: &str, value: &str, button: &str, op: &str| {
        input(&f, p, &format!("channel_field:channel:{field}"), value);
        control(&f, p, button);
        latest(&f, p, op)
    };
    let gateway = |v| save("secret", v, "save_hub_service:channel", "save_hub_service");
    let composed = "caf\u{00e9}";
    let decomposed = "cafe\u{0301}";
    let old = gateway(composed);
    assert_eq!(
        old["values"]["secret"].as_str().unwrap().as_bytes(),
        composed.as_bytes()
    );
    // Swift's String equality equates these spellings; a credential receipt
    // must compare the submitted UTF-8 bytes without clearing the newer draft.
    assert_eq!(gateway(decomposed)["request_id"], old["request_id"]);
    assert_eq!(f.frames_for(p, "save_hub_service").count(), 1);
    let personal = save(
        "account",
        "personal-token",
        "save_channel:channel",
        "channel_save",
    );
    let ack = |action: &Value| {
        f.send(p, json!({"op":"settings","ok":true,"source_op":action["op"],"channel_id":"channel","request_id":action["request_id"],"settings":cfg}))
    };
    ack(&personal);
    ack(&old);
    let partial = inspect(&f, p);
    assert!(!partial.settings("channel_field:channel:secret").is_null());
    assert_eq!(partial["pending_channel_saves"], json!([]));
    control(&f, p, "save_hub_service:channel");
    let newer = latest(&f, p, "save_hub_service");
    assert_ne!(newer["request_id"], old["request_id"]);
    assert_eq!(
        newer["values"]["secret"].as_str().unwrap().as_bytes(),
        decomposed.as_bytes()
    );
    control(&f, p, "save_channel:channel");
    assert_eq!(latest(&f, p, "channel_save")["values"], json!({}));
    input(&f, p, "channel_field:channel:secret", "edited-after-submit");
    ack(&newer);
    control(&f, p, "save_hub_service:channel");
    let retry = latest(&f, p, "save_hub_service");
    assert_eq!(retry["values"], json!({"secret":"edited-after-submit"}));
    ack(&retry);
    control(&f, p, "edit_hub_service:channel");
    control(&f, p, "save_hub_service:channel");
    assert_eq!(latest(&f, p, "save_hub_service")["values"], json!({}));
}

#[test]
fn shared_human_inbox_survives_local_detach_and_disables_mutations_while_offline() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    frame["listeners"] = json!([]);
    frame["settings"] = settings();
    for hub in frame["hubs"].as_array_mut().unwrap() {
        hub["human_state_status"] = json!("current");
        hub["human_control_revision"] = json!(3);
    }
    frame["hubs"][0]["human_paused"] = json!(false);
    frame["hubs"][0]["human_availability"] = json!("ACTIVE");
    frame["hubs"][1]["human_paused"] = json!(true);
    frame["settings"]["hubs"][1]["human_paused"] = json!(true);
    frame["settings"]["hubs"][1]["human_control_revision"] = json!(3);
    frame["settings"]["hubs"][1]["human_state_status"] = json!("current");
    frame["settings"]["hubs"][1]["principal_id"] = json!("principal-work");
    frame["hubs"][1]["principal_id"] = json!("principal-work");
    frame["available"] =
        json!([{"harness":"fixture","session_id":"s2","title":"Session","cwd":"/tmp"}]);
    send_ui_fixture(&f, p, frame.clone());
    let active = inspect(&f, p);
    assert!(active.menu("human_inbox_card").is_null());
    assert!(active.menu("inbox_paused_notice").is_null());
    pick(&f, p, "menu_hub_picker", "work");
    let remote = inspect(&f, p);
    assert_eq!(remote.menu("header_subtitle")["text"], "Inbox paused");
    assert_eq!(remote.menu("inbox_paused_notice")["text"], "Inbox paused");
    assert_eq!(remote["count"], 0);
    assert!(!super::menu::local_stop_available(&remote));
    assert_eq!(remote.menu("resume_inbox")["enabled"], true);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");
    pick(&f, p, "channel_hub_picker", "work");
    let selected = inspect(&f, p);
    assert_eq!(selected["settings_channel_hub"], "work");
    assert_eq!(selected.settings("toggle_inbox")["text"], "Resume Inbox");
    frame["hubs"][1]["status"] = json!("disconnected");
    frame["settings"]["hubs"][1]["status"] = json!("disconnected");
    send_ui_fixture(&f, p, frame.clone());
    let offline = inspect(&f, p);
    assert_eq!(offline.settings("toggle_inbox")["enabled"], false);
    assert_eq!(offline.menu("header_subtitle")["text"], "Hub unavailable");
    let before = f.frames_for(p, "human_inbox_update").count();
    control(&f, p, "toggle_inbox");
    inspect(&f, p);
    assert_eq!(f.frames_for(p, "human_inbox_update").count(), before);
    frame["hubs"][1]["status"] = json!("connected");
    frame["settings"]["hubs"][1]["status"] = json!("connected");
    send_ui_fixture(&f, p, frame);
    control(&f, p, "toggle_inbox");
    let pending = inspect(&f, p);
    assert_eq!(pending.settings("toggle_inbox")["text"], "Resuming…");
    assert_eq!(pending.settings("toggle_inbox")["enabled"], false);
    let update = f.frames_for(p, "human_inbox_update").next_back().unwrap();
    assert_eq!(update["hub"], "work");
    assert_eq!(update["paused"], false);
    assert_eq!(update["expected_control_revision"], 3);
    assert_eq!(update["principal_id"], "principal-work");
    assert!(update.get("about").is_none());
}

#[test]
fn inbox_projection_survives_channels_menu_round_trip_before_delayed_sse() {
    let host = Fixture::new(json!({}));
    install_test_channel(&host.state.join("hub"));
    let (_, port_hub) = host.hub();
    let proxy = port();
    host.inventory_proxy(proxy, port_hub);
    assert_eq!(http(proxy, "/gate", Some(&json!({"name":"events"}))).0, 200);
    let client = |port| {
        Fixture::new(json!({"default_hub":"work","hubs":{
        "local":{"url":"local://","enabled":false},
        "work":{"url":format!("http://127.0.0.1:{port}"),"authMode":"none"}}}))
    };
    let other = client(port_hub);
    other.daemon(&[]);
    other.action_ok(json!({"op":"save_hub_service","hub":"work","channel_id":"channel","values":{"credential":"valid"}}));
    other.action_ok(json!({"op":"channel_save","hub":"work","channel_id":"channel","enabled":true,"values":{"address":"alice-room"}}));
    let f = client(proxy);
    let mut relay = RelayLoop::new(&f);
    relay.until(|s| s.menu("header").is_object());
    relay.control("open_settings");
    relay.control("settings_tab:channels");
    relay.until(|s| {
        s.settings("toggle_inbox")["enabled"] == true
            && s.settings("toggle_channel:channel")["text"] == "Pause"
    });
    let initial = &relay
        .frames
        .iter()
        .rev()
        .find(|frame| frame["op"] == "state" && frame["hubs"][0]["human_state_status"] == "current")
        .unwrap()["hubs"][0];
    assert_eq!(initial["human_control_revision"], 1);
    assert_eq!(initial["human_paused"], false);
    let authority = initial["action_authority"].clone();
    other.action_ok(
        json!({"op":"human_inbox_update","hub":"work","expected_control_revision":1,"paused":true}),
    );
    wait(|| http(proxy, "/status", None).1["waiting"] == json!(["events"]));
    wait(|| relay.pump_through(|frame| frame["settings"]["channels"][0]["inbox_paused"] == true));
    let first = relay.frames.len() - 1;
    assert_eq!(
        relay.frames[first]["settings"]["channels"][0]["delivery_enabled"],
        false
    );
    let fail_refresh = |relay: &mut RelayLoop<'_>, name: &str| {
        assert_eq!(
            http(proxy, "/gate", Some(&json!({"name":name,"fail":true}))).0,
            200
        );
        wait(|| {
            http(proxy, "/status", None).1["waiting"]
                .as_array()
                .unwrap()
                .iter()
                .any(|n| n == name)
        });
        assert_eq!(http(proxy, &format!("/release/{name}"), None).0, 200);
        wait(|| {
            relay.pump_through(|frame| frame["settings"]["channel_inventory_status"] == "error")
        });
        let settings = &relay.frames.last().unwrap()["settings"];
        assert_eq!(settings["channels"][0]["delivery_enabled"], false);
        assert_eq!(settings["channels"][0]["can_test"], false);
        let mounted = inspect_mounted(&f, relay.ui);
        assert_eq!(mounted.settings("toggle_inbox")["enabled"], false);
        assert_ne!(mounted.settings("toggle_channel:channel")["enabled"], true);
    };
    fail_refresh(&mut relay, "pause");
    relay.control("close_settings");
    f.send(relay.ui, json!({"op":"test_status_click"}));
    wait(|| relay.pump_through(|frame| frame["source_op"] == "open_menu"));
    let mounted = inspect_mounted(&f, relay.ui);
    assert_eq!(mounted.menu("inbox_paused_notice")["text"], "Inbox paused");
    assert_eq!(mounted.menu("resume_inbox")["enabled"], false);
    relay.control("paused_inbox_channels");
    wait(|| {
        relay.pump_through(|frame| {
            frame["source_op"] == "open_settings" && frame["settings"]["channels"].is_array()
        })
    });
    assert_eq!(
        inspect_mounted(&f, relay.ui).settings("toggle_inbox")["enabled"],
        false
    );
    assert!(relay
        .results
        .iter()
        .any(|(action, status, _)| action["op"] == "close_settings" && *status == 200));
    for frame in &relay.frames[first..] {
        for hubs in [&frame["hubs"], &frame["settings"]["hubs"]] {
            for row in hubs
                .as_array()
                .into_iter()
                .flatten()
                .filter(|row| row["name"] == "work")
            {
                assert_eq!(row["action_authority"], authority);
                assert_eq!(row["human_paused"], true);
                assert_eq!(row["human_control_revision"], Value::Null);
                assert_eq!(row["human_state_status"], "stale");
            }
        }
        if let Some(channel) = frame["settings"]["channels"].get(0) {
            assert_eq!(channel["inbox_paused"], true);
            assert_eq!(channel["delivery_enabled"], false);
        }
    }
    // Return to the original value before the Directory stream catches up.
    other.action_ok(json!({"op":"human_inbox_update","hub":"work","expected_control_revision":2,"paused":false}));
    wait(|| relay.pump_through(|frame| frame["settings"]["channels"][0]["inbox_paused"] == false));
    fail_refresh(&mut relay, "resume");
    let resumed = relay.frames.last().unwrap();
    for hubs in [&resumed["hubs"], &resumed["settings"]["hubs"]] {
        assert_eq!(hubs[0]["human_paused"], false);
        assert_eq!(hubs[0]["human_control_revision"], Value::Null);
        assert_eq!(hubs[0]["human_state_status"], "stale");
    }
    assert!(inspect_mounted(&f, relay.ui).menu("resume_inbox").is_null());
    other.action_ok(
        json!({"op":"human_inbox_update","hub":"work","expected_control_revision":3,"paused":true}),
    );
    wait(|| {
        relay.pump_through(|frame| {
            frame["settings"]["channels"][0]["inbox_paused"] == true
                && frame["settings"]["channel_inventory_status"] == "current"
        })
    });
    assert_eq!(http(proxy, "/release/events", None).0, 200);
    wait(|| relay.pump_through(|frame| frame["hubs"][0]["human_control_revision"] == 4));
    let current = &relay.frames.last().unwrap()["hubs"][0];
    assert_eq!(current["action_authority"], authority);
    assert_eq!(current["human_state_status"], "current");
    assert_eq!(current["human_paused"], true);
    relay.control("close_settings");
    f.send(relay.ui, json!({"op":"test_status_click"}));
    relay.until(|s| s.menu("resume_inbox")["enabled"] == true);
    relay.control("resume_inbox");
    assert_eq!(
        latest(&f, relay.ui, "human_inbox_update")["expected_control_revision"],
        4
    );
    relay.until(|s| s.menu("inbox_paused_notice").is_null());
}

#[test]
fn this_mac_and_destination_pause_are_independent_of_the_shared_inbox() {
    let remote = Fixture::new(json!({}));
    let (_, port) = remote.hub();
    let f = Fixture::new(
        json!({"default_hub":"local","hubs":{"local":{"url":"local://"},
        "work":{"url":format!("http://127.0.0.1:{port}"),"autoListen":false}}}),
    );
    install_test_channel(&f.state);
    let mut relay = RelayLoop::new(&f);
    f.action_ok(json!({"op":"save_hub_service","hub":"local","channel_id":"channel","values":{"credential":"valid"}}));
    f.action_ok(json!({"op":"channel_save","hub":"local","channel_id":"channel","enabled":true,"values":{"address":"alice-room"}}));
    relay.until(|s| s.menu("header").is_object());
    relay.control("open_settings");
    relay.control("settings_tab:channels");
    let settle =
        |relay: &mut RelayLoop<'_>, attached: bool, paused: bool, personal_paused: bool| {
            let snapshot = relay.until(|s| {
                s.settings("toggle_this_mac")["enabled"] == true
                    && s.settings("toggle_this_mac")["text"]
                        == if attached {
                            "Detach This Mac…"
                        } else {
                            "Attach This Mac"
                        }
                    && s.settings("toggle_inbox")["enabled"] == true
                    && s.settings("toggle_inbox")["text"]
                        == if paused {
                            "Resume Inbox"
                        } else {
                            "Pause Inbox"
                        }
                    && s.settings("toggle_channel:channel")["text"]
                        == if personal_paused { "Resume" } else { "Pause" }
            });
            assert_eq!(
                snapshot.settings("this_mac_attachment")["text"],
                if attached { "Attached" } else { "Detached" }
            );
            let projected = f.snapshot();
            let hub = &projected["hubs"][0];
            let destination = &projected["settings"]["channels"][0];
            assert_eq!(
                hub["this_mac_human"]["state"],
                if attached { "attached" } else { "detached" }
            );
            assert_eq!(hub["human_paused"], paused);
            assert_eq!(destination["enabled"], !personal_paused);
            (hub.clone(), destination.clone())
        };
    let (mounted, _) = settle(&mut relay, true, false, false);
    let before = inspect_mounted(&f, relay.ui);
    for (paused, status) in [(true, "Paused"), (false, "Connected")] {
        relay.control("toggle_channel:channel");
        settle(&mut relay, true, false, paused);
        let after = inspect_mounted(&f, relay.ui);
        assert_eq!(
            after.settings("settings_channel_status:channel")["text"],
            status
        );
        assert_eq!(after.settings("toggle_channel:channel")["enabled"], true);
        if paused {
            relay.control("edit_user_channel:channel");
            relay.input("channel_field:channel:address", "alice-other-room");
            relay.control("save_channel:channel");
            let save = latest(&f, relay.ui, "channel_save");
            assert_eq!(save["values"]["address"], "alice-other-room");
            assert!(
                save.get("enabled").is_none(),
                "Manual Save must not change pause state: {save}"
            );
            relay.until(|s| {
                s.settings("edit_user_channel:channel")["enabled"] == true
                    && s.settings("channel_field:channel:address").is_null()
            });
            let (_, saved) = settle(&mut relay, true, false, true);
            assert!(
                saved["fields"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|field| field["key"] == "address" && field["value"] == "alice-other-room"),
                "{saved}"
            );
        }
        for id in [
            "toggle_inbox",
            "toggle_this_mac",
            "channel_hub_picker",
            "settings_apps_tab",
            "settings_channels_tab",
            "settings_hubs_tab",
        ] {
            assert!(before.settings(id)["instance"].is_string(), "{id}");
            assert_eq!(
                after.settings(id)["instance"],
                before.settings(id)["instance"],
                "{id}"
            );
        }
    }
    relay.control("toggle_this_mac");
    assert_eq!(
        inspect(&f, relay.ui).settings("confirmation_accept")["text"],
        "Detach This Mac"
    );
    relay.control("confirmation_accept");
    let (detached, _) = settle(&mut relay, false, false, false);
    let detach = latest(&f, relay.ui, "set_human_device");
    assert_eq!(detach["attach"], false);
    assert_eq!(detach["expected_authority"], mounted["action_authority"]);
    assert_eq!(
        detach["expected_binding"],
        mounted["this_mac_human"]["binding"]
    );
    relay.control("toggle_inbox");
    let (_, destination) = settle(&mut relay, false, true, false);
    let pause = latest(&f, relay.ui, "human_inbox_update");
    assert_eq!(pause["expected_authority"], detached["action_authority"]);
    assert_eq!(pause["expected_node_id"], detached["human_listener_id"]);
    relay.control("toggle_channel:channel");
    settle(&mut relay, false, true, true);
    let toggle = latest(&f, relay.ui, "channel_toggle");
    assert_eq!(
        toggle["expected_authority"],
        destination["channel_authority"]
    );
    assert_eq!(
        toggle["expected_channel_binding"],
        destination["channel_binding_revision"]
    );
    relay.control("toggle_this_mac");
    let (reattached, _) = settle(&mut relay, true, true, true);
    let attach = latest(&f, relay.ui, "set_human_device");
    assert_eq!(attach["attach"], true);
    assert_eq!(
        attach["expected_binding"],
        detached["this_mac_human"]["binding"]
    );
    assert_ne!(
        reattached["this_mac_human"]["binding"],
        mounted["this_mac_human"]["binding"]
    );
    relay.control("toggle_inbox");
    settle(&mut relay, true, false, true);
}

#[test]
fn reset_overflow_keeps_focus_and_revalidates_the_displayed_binding() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["channels"][0]["configured"] = json!(true);
    cfg["channels"][0]["status"] = json!("ready");
    cfg["channels"][0]["channel_binding_revision"] = json!("binding-a");
    cfg["channels"][0]["channel_authority"]["hub"] = json!("personal");
    cfg["channels"][0]["channel_authority"]["instance"] = json!("slot-a");
    cfg["channels"][0]["service_identity"] = json!("service-a");
    open_settings(&f, p, &cfg, "channels");
    let more = "more_channel:channel";
    let mut unrelated = cfg.clone();
    unrelated["settings_hub"] = json!("work");
    unrelated["launch_at_login"] = json!(true);
    for service_ready in [true, false] {
        cfg["channels"][0]["hub_ready"] = json!(service_ready);
        f.send(p, json!({"op":"settings","hub":"personal","settings":cfg}));
        f.send(
            p,
            json!({"op":"test_control","id":"settings_tab:channels","focus_only":true}),
        );
        let mut before = inspect_mounted(&f, p);
        for _ in 0..nodes(&before["settings_items"]).len() {
            if before.settings(more)["focused"] == true {
                break;
            }
            f.send(p, json!({"op":"test_tab","surface":"settings"}));
            before = inspect_mounted(&f, p);
        }
        assert_eq!(before.settings(more)["can_become_key_view"], true);
        assert_eq!(
            before.settings(more)["focused"],
            true,
            "More must be reachable by Tab (service ready: {service_ready})"
        );
        channel_menu(&f, p, more, "Unpair");
        let sheet = inspect(&f, p).settings("confirmation_accept");
        assert_eq!(sheet["text"], "Unpair");
        f.send(
            p,
            json!({"op":"settings","hub":"work","settings":unrelated}),
        );
        let unchanged = inspect_mounted(&f, p);
        assert_eq!(
            unchanged.settings("confirmation_accept")["instance"],
            sheet["instance"]
        );
        for id in [
            more,
            "channel_hub_picker",
            "toggle_inbox",
            "settings_apps_tab",
            "settings_hubs_tab",
        ] {
            assert_eq!(
                unchanged.settings(id)["instance"],
                before.settings(id)["instance"],
                "{id}"
            );
        }
        f.send(p, json!({"op":"test_settings_key","key":"escape"}));
        let cancelled = inspect(&f, p);
        assert!(cancelled.settings("confirmation_accept").is_null());
        assert_eq!(cancelled.settings(more)["focused"], true);
        assert_eq!(f.frames_for(p, "channel_unpair").count(), 0);
    }
    channel_menu(&f, p, more, "Unpair");
    assert_eq!(
        inspect(&f, p).settings("confirmation_accept")["text"],
        "Unpair"
    );
    cfg["channels"][0]["channel_binding_revision"] = json!("binding-b");
    f.send(p, json!({"op":"settings","hub":"personal","settings":cfg}));
    let stale = inspect(&f, p);
    assert!(stale.settings("confirmation_accept").is_null());
    assert!(stale.settings("settings_error_label")["text"]
        .as_str()
        .unwrap()
        .contains("channel changed"));
    control(&f, p, "confirmation_accept");
    assert_eq!(f.frames_for(p, "channel_unpair").count(), 0);
    channel_menu(&f, p, more, "Unpair");
    control(&f, p, "confirmation_accept");
    let fresh = latest(&f, p, "channel_unpair");
    assert_eq!(fresh["expected_channel_binding"], "binding-b");
    assert_eq!(fresh["expected_service_identity"], "service-a");
    let origin = fresh["expected_authority"].clone();
    let mut replacement = origin.clone();
    replacement["instance"] = json!("slot-b");
    let mut receipt = json!({"op":"error","source_op":"channel_unpair","hub":"personal","request_id":fresh["request_id"],
        "authority_changed":true,"origin_authority":replacement,"receipt_authority":replacement,
        "target":{"hub":"personal","channel_id":"channel"}, "error":"The Hub authority changed."});
    f.send(p, receipt.clone());
    assert_eq!(
        inspect_mounted(&f, p)["pending_controls"],
        json!([fresh["request_id"]])
    );
    receipt["origin_authority"] = origin;
    f.send(p, receipt);
    assert_eq!(inspect_mounted(&f, p)["pending_controls"], json!([]));
}

#[test]
fn a_channel_mutation_retires_test_feedback_that_survived_a_passive_refresh() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["channels"][0]["configured"] = json!(true);
    cfg["channels"][0]["status"] = json!("ready");
    cfg["channels"][0]["fields"][1]["value"] = json!("saved-account");
    open_settings(&f, p, &cfg, "channels");
    control(&f, p, "edit_user_channel:channel");
    control(&f, p, "test_channel:channel");
    let test = latest(&f, p, "channel_test");
    f.send(p, json!({"op":"channel_test_result","hub":"personal","channel_id":"channel","request_id":test["request_id"],"ok":false,"detail":"Invalid token"}));
    f.send(p, json!({"op":"settings","hub":"personal","settings":cfg}));
    assert_eq!(
        inspect(&f, p).settings("settings_channel_detail:channel")["text"],
        "Invalid token"
    );
    control(&f, p, "save_channel:channel");
    assert!(inspect(&f, p)
        .settings("settings_channel_detail:channel")
        .is_null());
}

#[test]
fn personal_setup_guide_can_scroll_without_clipping_the_channel_layout() {
    let guide = [
        "Create a shared service credential, or reuse the credential from your existing service.",
        "Choose Primary on one Hub to pair your account and receive replies. Choose Alerts Only before saving the same credential on another Hub.",
        "Pair on the Primary Hub. On another Hub, link that account or enter its destination manually, then choose Send Test.",
    ];
    let url = "https://example.com/guide";
    let tab = "settings_channels_tab";
    let guide_id = "channel_setup_guide:channel";
    let link_id = "open_channel_setup_guide:channel";
    let number = |node: &Value, key: &str| node[key].as_f64().unwrap();
    for (style, raw_style) in [("overlay", 1), ("legacy", 0)] {
        let (f, p) = ui_fixture();
        f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
        let mut cfg = settings();
        open_settings(&f, p, &cfg, "channels");
        let resting = inspect(&f, p);
        let scroll = resting.settings(tab);
        assert_eq!(scroll["scroller_style"], raw_style, "{style}");
        assert_eq!(scroll["scroll_required"], false, "{style}");
        assert!(resting.settings(guide_id).is_null());
        assert!(resting.settings(link_id).is_null());

        cfg["channels"][0]["setup_guide"] = json!(guide);
        cfg["channels"][0]["setup_guide_url"] = json!(url);
        f.send(p, json!({"op":"settings","settings":cfg}));
        // inspect also requires no clipping, overlap, tight padding or truncated labels.
        let guided = inspect(&f, p);
        let scroll = guided.settings(tab);
        assert_eq!(scroll["scroller_style"], raw_style, "{style}");
        assert_eq!(scroll["scroll_required"], true, "{style}");
        assert_eq!(scroll["document_width"], scroll["content_width"], "{style}");
        let top = number(&scroll, "document_height") - number(&scroll, "content_height");
        assert_eq!(number(&scroll, "content_y"), top, "{style}");
        f.send(p, json!({"op":"test_settings_scroll","offset":0}));
        let scrolled = inspect(&f, p);
        let scroll = scrolled.settings(tab);
        assert_eq!(scroll["content_y"], 0, "{style}");
        let card = scrolled.settings("settings_channel:channel");
        let personal = scrolled.settings("stratum_user:channel");
        for id in [guide_id, link_id] {
            let view = scrolled.settings(id);
            assert_eq!(view["hidden"], false, "{style}: {id}");
            for (axis, extent, origin, viewport_extent) in [
                ("x", "width", "content_x", "content_width"),
                ("y", "height", "content_y", "content_height"),
            ] {
                let start = number(&card, axis) + number(&personal, axis) + number(&view, axis)
                    - number(&scroll, origin);
                assert!(
                    start >= 0.0
                        && start + number(&view, extent) <= number(&scroll, viewport_extent),
                    "{style}: {id} is clipped on {axis}"
                );
            }
        }
        assert_eq!(scrolled.settings(guide_id)["text"], guide.join("\n"));
        assert_eq!(scrolled.settings(link_id)["tooltip"], url);
        render_png(
            &f,
            p,
            "settings",
            &format!("personal-setup-guide-{style}.png"),
        );
        f.send(p, json!({"op":"test_settings_scroll","offset":top}));
        assert_eq!(number(&inspect(&f, p).settings(tab), "content_y"), top);

        cfg["channels"][0]["configured"] = json!(true);
        cfg["channels"][0]["status"] = json!("ready");
        cfg["channels"][0]["display_label"] = json!("Saved account");
        f.send(p, json!({"op":"settings","settings":cfg}));
        let configured = inspect(&f, p);
        assert_eq!(
            configured.settings(tab)["scroll_required"],
            false,
            "{style}"
        );
        assert!(configured.settings(guide_id).is_null());
        assert!(configured.settings(link_id).is_null());
    }
}

#[test]
fn lifecycle_channel_ui_retains_redacted_secret_and_preserves_pairing_on_refresh() {
    for (style, raw_style) in [("overlay", 1), ("legacy", 0)] {
        assert_channel_lifecycle(style, raw_style);
    }
}

fn assert_channel_lifecycle(style: &str, scroller_style: u8) {
    let (f, p) = ui_fixture();
    f.send(p, json!({"op":"test_tile_scroll_views","style":style}));
    let mut cfg = settings();
    cfg["settings_hub"] = json!("personal");
    let ch = &mut cfg["channels"][0];
    ch["enabled"] = json!(false);
    ch["status"] = json!("hub_ready");
    ch["setup_guide"] = json!(["Create a service credential.", "Pair your private account."]);
    ch["fields"][0]["value"] = json!("");
    ch["fields"][0]["hidden"] = json!(false);
    ch["fields"][0]["redacted"] = json!(true);
    ch["fields"][0]["configured_placeholder"] = json!("Saved — enter replacement");
    let frame = state_with_settings(cfg.clone());
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");
    let s = inspect(&f, p);
    assert_eq!(
        s.settings("settings_channels_tab")["scroller_style"],
        scroller_style,
        "{style}"
    );
    assert_eq!(
        s.settings("edit_hub_service:channel")["text"],
        "Manage Service…"
    );
    assert!(s.settings("channel_field:channel:secret").is_null());
    assert_eq!(s.settings("channel_setup_guide:channel")["hidden"], false);
    control(&f, p, "edit_hub_service:channel");
    let s = inspect(&f, p);
    assert_eq!(s.settings("channel_field:channel:secret")["secure"], true);
    assert_eq!(
        s.settings("channel_field:channel:secret")["placeholder"],
        "Saved — enter replacement"
    );
    assert_eq!(
        s.settings("channel_setup_guide:channel")["text"],
        "Create a service credential.\nPair your private account."
    );
    f.send(
        p,
        json!({"op":"test_settings_input","id":"channel_field:channel:account","value":"42"}),
    );
    for (button, op) in [
        ("save_channel:channel", "channel_save"),
        ("test_channel:channel", "channel_test"),
        ("pair_channel:channel", "channel_pair"),
    ] {
        control(&f, p, button);
        wait(|| f.frames_for(p, op).next().is_some());
        let action = f.frames_for(p, op).next_back().unwrap();
        assert!(action["values"].get("secret").is_none(), "{action}");
    }
    cfg["channels"][0]["pairing_code"] = json!("cito-ABCDEFGHIJ");
    cfg["channels"][0]["pairing_command"] = json!("/start cito-ABCDEFGHIJ");
    cfg["channels"][0]["pairing_instruction"] =
        json!("Send /start cito-ABCDEFGHIJ to your account");
    cfg["channels"][0]["status"] = json!("pairing_pending");
    f.send(p, json!({"op":"settings","settings":cfg}));
    let s = inspect(&f, p);
    assert_eq!(
        s.settings("settings_channel_status:channel")["text"],
        "Pairing…"
    );
    assert!(!s.settings("pairing_instruction:channel").is_null());
    control(&f, p, "copy_pair_command:channel");
    assert_eq!(inspect(&f, p)["clipboard"], "/start cito-ABCDEFGHIJ");
    control(&f, p, "cancel_pair_channel:channel");
    wait(|| f.frames_for(p, "channel_cancel_pair").next().is_some());
    cfg["channels"][0]["configured"] = json!(true);
    cfg["channels"][0]["status"] = json!("paused");
    cfg["channels"][0]["pairing_instruction"] = Value::Null;
    cfg["channels"][0]["pairing_code"] = Value::Null;
    f.send(p, json!({"op":"settings","settings":cfg}));
    let s = inspect(&f, p);
    assert_eq!(
        s.settings("settings_channel_status:channel")["text"],
        "Paused"
    );
    assert_eq!(s.settings("toggle_channel:channel")["text"], "Resume");
    control(&f, p, "toggle_channel:channel");
    channel_menu(&f, p, "more_channel:channel", "Unpair");
    control(&f, p, "confirmation_accept");
    wait(|| {
        f.frames(p)
            .iter()
            .any(|v| v["op"] == "channel_toggle" && v["enabled"] == true)
    });
    wait(|| {
        f.frames(p)
            .iter()
            .any(|v| v["op"] == "channel_unpair" && v["reset_user"] == true)
    });
}
#[test]
fn channel_cancel_unpair_and_clear_discard_only_their_scope_drafts() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["settings_hub"] = json!("personal");
    cfg["channels"][0]["configured"] = json!(true);
    cfg["channels"][0]["status"] = json!("ready");
    cfg["channels"][0]["fields"][1]["configured"] = json!(true);
    cfg["channels"][0]["fields"][1]["value"] = json!("saved-account");
    cfg["channels"][0]["fields"][0]["value"] = json!("");
    let frame = state_with_settings(cfg.clone());
    send_ui_fixture(&f, p, frame);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:channels");
    control(&f, p, "edit_hub_service:channel");
    control(&f, p, "edit_user_channel:channel");
    for (field, value) in [("secret", "discard-gateway"), ("account", "keep-personal")] {
        f.send(p, json!({"op":"test_settings_input","id":format!("channel_field:channel:{field}"),"value":value}));
    }
    control(&f, p, "cancel_edit_hub_service:channel");
    control(&f, p, "confirmation_accept");
    control(&f, p, "edit_hub_service:channel");
    control(&f, p, "save_hub_service:channel");
    inspect(&f, p);
    let latest = |op: &str| f.frames_for(p, op).next_back().unwrap();
    assert_eq!(latest("save_hub_service")["values"], json!({}));
    f.send(p, json!({"op":"test_settings_input","id":"channel_field:channel:secret","value":"escape-discard"}));
    let mut remote = cfg.clone();
    remote["settings_hub"] = json!("work");
    f.send(p, json!({"op":"settings","hub":"work","settings":remote}));
    pick(&f, p, "channel_hub_picker", "work");
    control(&f, p, "edit_hub_service:channel");
    control(&f, p, "edit_user_channel:channel");
    for (field, value) in [("secret", "escape-work"), ("account", "keep-work")] {
        f.send(p, json!({"op":"test_settings_input","id":format!("channel_field:channel:{field}"),"value":value}));
    }
    f.send(
        p,
        json!({"op":"test_focus_field","id":"channel_field:channel:secret"}),
    );
    f.send(p, json!({"op":"test_settings_key","key":"escape"}));
    assert_eq!(
        inspect(&f, p).settings("confirmation_accept")["text"],
        "Discard Draft"
    );
    control(&f, p, "confirmation_accept");
    for hub in ["work", "personal"] {
        pick(&f, p, "channel_hub_picker", hub);
        control(&f, p, "edit_hub_service:channel");
        control(&f, p, "save_hub_service:channel");
        inspect(&f, p);
        assert_eq!(
            latest("save_hub_service")["values"],
            json!({}),
            "Neither the discarded work secret nor the retired personal secret may leave its editor: {hub}"
        );
        control(&f, p, "save_channel:channel");
        inspect(&f, p);
        assert_eq!(
            latest("channel_save")["values"],
            json!({"account":if hub == "work" { "keep-work" } else { "keep-personal" }})
        );
    }
    control(&f, p, "save_channel:channel");
    inspect(&f, p);
    assert_eq!(
        latest("channel_save")["values"],
        json!({"account":"keep-personal"})
    );
    channel_menu(&f, p, "more_channel:channel", "Unpair");
    control(&f, p, "confirmation_accept");
    confirm_channel_action(&f, p, "channel_unpair");
    f.send(p, json!({"op":"settings","settings":cfg}));
    assert!(inspect(&f, p)
        .settings("channel_field:channel:account")
        .is_null());
    control(&f, p, "edit_user_channel:channel");
    assert_eq!(
        inspect(&f, p).settings("channel_field:channel:account")["text"],
        cfg["channels"][0]["fields"][1]["value"]
    );
    for (field, value) in [("secret", "discard-token"), ("account", "discard-account")] {
        f.send(p, json!({"op":"test_settings_input","id":format!("channel_field:channel:{field}"),"value":value}));
    }
    channel_menu(&f, p, "more_channel_service:channel", "Clear Service");
    control(&f, p, "confirmation_accept");
    inspect(&f, p);
    let clear = latest("disconnect_human_channel");
    assert_eq!(
        clear["expected_authority"],
        cfg["channels"][0]["channel_authority"]
    );
    assert_eq!(clear.get("expected_service_identity"), Some(&Value::Null));
    confirm_channel_action(&f, p, "disconnect_human_channel");
    cfg["channels"][0]["hub_ready"] = json!(false);
    cfg["channels"][0]["configured"] = json!(false);
    cfg["channels"][0]["status"] = json!("not_configured");
    for field in cfg["channels"][0]["fields"].as_array_mut().unwrap() {
        field["configured"] = json!(false);
        field["value"] = json!("");
    }
    f.send(p, json!({"op":"settings","settings":cfg}));
    let s = inspect(&f, p);
    assert_eq!(s.settings("channel_field:channel:account"), Value::Null);
    assert_eq!(s.settings("save_hub_service:channel")["enabled"], false);
    let saves = f.frames_for(p, "save_hub_service").count();
    control(&f, p, "save_hub_service:channel");
    inspect(&f, p);
    assert_eq!(f.frames_for(p, "save_hub_service").count(), saves);
    cfg["channels"][0]["fields"][0]["configured"] = json!(true);
    cfg["channels"][0]["hub_ready"] = json!(true);
    cfg["channels"][0]["status"] = json!("hub_ready");
    f.send(p, json!({"op":"settings","settings":cfg}));
    assert_eq!(
        inspect(&f, p).settings("edit_hub_service:channel")["text"],
        "Manage Service…",
        "Clearing a gateway also leaves its old edit mode"
    );
    control(&f, p, "pair_channel:channel");
    inspect(&f, p);
    let request = latest("channel_pair");
    f.send(p, json!({"op":"pair_code","hub":"personal","channel_id":"channel","request_id":request["request_id"],"instruction":"Send the link command below","pairing_command":"/link 123456"}));
    control(&f, p, "copy_pair_command:channel");
    assert_eq!(inspect(&f, p)["clipboard"], "/link 123456");
}

#[test]
fn channel_test_excludes_collapsed_shared_drafts_and_personal_save_sends_boolean_and_cas() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["settings_hub"] = json!("personal");
    let ch = &mut cfg["channels"][0];
    ch["service_identity"] = json!("service-cas-1");
    ch["hub_ready"] = json!(false);
    ch["fields"][0]["value"] = json!("hub-saved");
    ch["fields"][1]["value"] = json!("user-saved");
    let mut bool_field = ch["fields"][1].clone();
    bool_field["key"] = json!("notify_replies");
    bool_field["label"] = json!("Notify Replies");
    bool_field["type"] = json!("boolean");
    bool_field["required"] = json!(false);
    bool_field["value"] = json!("false");
    bool_field["configured"] = json!(true);
    ch["fields"].as_array_mut().unwrap().push(bool_field);
    open_settings(&f, p, &cfg, "channels");

    // The unconfigured gateway exposes the shared field without explicitly opening its editor.
    assert!(inspect(&f, p)
        .settings("channel_field:channel:secret")
        .is_object());
    input(&f, p, "channel_field:channel:secret", "hidden-hub-draft");
    cfg["channels"][0]["hub_ready"] = json!(true);
    f.send(p, json!({"op":"settings","settings":cfg}));
    assert!(inspect(&f, p)
        .settings("channel_field:channel:secret")
        .is_null());
    // Tab from the adjacent field to the titleless native checkbox.
    let checkbox = "channel_field:channel:notify_replies";
    f.send(
        p,
        json!({"op":"test_focus_field","id":"channel_field:channel:account"}),
    );
    f.send(p, json!({"op":"test_tab","surface":"settings"}));
    let focused = inspect(&f, p).settings(checkbox);
    assert_compact_checkbox(&focused);
    assert_eq!(focused["height"], 18);
    assert_eq!(focused["text"], "");
    assert_eq!(focused["accessibility_label"], "Notify Replies");
    assert_eq!(focused["accessibility_value"], 0);
    assert_eq!(focused["focused"], true);
    control(&f, p, checkbox);
    assert_eq!(inspect(&f, p).settings(checkbox)["accessibility_value"], 1);
    // Manual personal Save includes CAS expected_service_identity and JSON boolean true.
    control(&f, p, "save_channel:channel");
    let save = latest(&f, p, "channel_save");
    assert_eq!(save["expected_service_identity"], "service-cas-1");
    assert_eq!(save["values"]["notify_replies"], json!(true));
    assert_eq!(save["values"]["account"], json!("user-saved"));

    // A passive refresh collapsed the gateway editor without discarding its draft.
    control(&f, p, "test_channel:channel");
    let test = latest(&f, p, "channel_test");
    assert_eq!(test["values"]["account"], json!("user-saved"));
    assert_eq!(test["values"]["notify_replies"], json!(true));
    assert!(test["values"].get("secret").is_none());
    control(&f, p, "edit_hub_service:channel");
    control(&f, p, "save_hub_service:channel");
    let gateway = latest(&f, p, "save_hub_service");
    assert_eq!(gateway["values"]["secret"], "hidden-hub-draft");
}
