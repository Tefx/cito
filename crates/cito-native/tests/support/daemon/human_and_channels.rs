use super::*;

#[test]
fn listen_preflight_preserves_sibling_titles_and_blank_descriptions_use_defaults() {
    let f = Fixture::new(json!({}));
    // Two names for local:// share one device-generation fence, not two Hubs.
    let (_, port) = f.hub();
    fs::write(&f.config, json!({"hubs":{"local":{"url":"local://"},"work":{"url":format!("http://127.0.0.1:{port}")}}}).to_string()).unwrap();
    let meta = f.provider("delivered_unconfirmed");
    f.daemon(&[]);
    for hub in ["local", "work"] {
        assert_eq!(
            f.tool(
                "cito_listen",
                json!({"hub":hub,"about":"Original"}),
                meta.clone()
            )["ok"],
            true
        );
    }
    let before =
        f.rows("SELECT hub,title,about FROM local_listeners WHERE harness='fixture' ORDER BY hub");
    let (status,error) = f.action(json!({"op":"listen_session","hub":"local","harness":"fixture","session_id":"session-1","title":"Uncommitted title","scope":"invalid"}));
    assert_eq!(status, 400, "{error}");
    assert_eq!(
        f.rows("SELECT hub,title,about FROM local_listeners WHERE harness='fixture' ORDER BY hub"),
        before
    );
    assert!(f.rows("SELECT * FROM session_custom_titles").is_empty());
    let (status,result) = f.action(json!({"op":"listen_session","hub":"local","harness":"fixture","session_id":"session-1","title":"Useful title","about":"   ","scope":"self"}));
    assert_eq!(status, 200, "{result}");
    assert_eq!(
        f.rows("SELECT about FROM local_listeners WHERE hub='local' AND harness='fixture'")[0]
            ["about"],
        "Useful title"
    );
    let state = f.db("state.sqlite");
    state.execute("CREATE TRIGGER reject_title BEFORE INSERT ON session_custom_titles BEGIN SELECT RAISE(ABORT,'title maintenance unavailable'); END", &[]).unwrap();
    let (status,result)=f.action(json!({"op":"listen_session","hub":"local","harness":"fixture","session_id":"session-1","title":"Failed title maintenance","about":"Committed enrollment","scope":"self"}));
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["ok"], true);
    assert_eq!(result["committed"], true);
    assert!(result["maintenance_warning"].is_string());
    assert_eq!(
        f.rows("SELECT status,about FROM local_listeners WHERE hub='local' AND harness='fixture'")
            [0],
        json!({"status":"ACTIVE","about":"Committed enrollment"})
    );
    assert_eq!(
        f.rows("SELECT title FROM session_custom_titles WHERE harness='fixture'")[0]["title"],
        "Useful title"
    );
    state.execute("DROP TRIGGER reject_title", &[]).unwrap();
    let (status, result) = f.action(
        json!({"op":"listen_session","hub":"local","harness":"human","about":"   ","scope":"self"}),
    );
    assert_eq!(status, 200, "{result}");
    assert_eq!(
        f.rows("SELECT about FROM local_listeners WHERE hub='local' AND harness='human'")[0]
            ["about"],
        "Human"
    );
    let bytes = fs::read(&f.config).unwrap();
    let (status,result)=f.action(json!({"op":"setup_save_hub","name":"local","name_explicit":true,"url":"https://hub.example.com","auth_mode":"none"}));
    assert_eq!(status, 400, "{result}");
    assert_eq!(fs::read(&f.config).unwrap(), bytes);
    for args in [
        vec![
            "setup",
            "--hub",
            "local",
            "--url",
            "https://hub.example.com",
        ],
        vec![
            "setup",
            "--hub",
            "work",
            "--url",
            "https://hub.example.com",
            "--user",
            "invalid user",
        ],
    ] {
        let (ok, out, error) = f.command(NATIVE, &args, "");
        assert!(!ok, "{out} {error}");
        assert_eq!(fs::read(&f.config).unwrap(), bytes);
    }
}

#[test]
fn control_routes_preserve_an_implicit_last_enabled_hub() {
    let f = Fixture::new(json!({}));
    f.daemon(&[]);
    let before = fs::read(&f.config).ok();
    for action in [
        json!({"op":"setup_toggle_hub","hub":"local","enabled":false}),
        json!({"op":"hub_action","hub":"local","action":"disconnect"}),
        json!({"op":"setup_save_hub","edit":true,"original_name":"local","url":"local://","enabled":false}),
    ] {
        let (status, result) = f.action(action);
        assert_eq!(status, 400, "{result}");
        assert_eq!(
            result["error"],
            "INVALID_INPUT: At least one Hub must remain enabled"
        );
        assert_eq!(fs::read(&f.config).ok(), before);
    }
    assert_eq!(f.snapshot()["hubs"][0]["enabled"], true);
}

#[test]
fn title_bearing_cli_and_mcp_enrollment_preserves_siblings_on_remote_failure() {
    let f = Fixture::new(json!({}));
    let (_, port) = f.hub();
    fs::write(&f.config, json!({"hubs":{"local":{"url":"local://"},"work":{"url":format!("http://127.0.0.1:{port}")}}}).to_string()).unwrap();
    let meta = f.provider("accepted");
    f.daemon(&[]);
    for hub in ["local", "work"] {
        f.tool(
            "cito_listen",
            json!({"hub":hub,"about":"Original","title":"Original title"}),
            meta.clone(),
        );
    }
    let local = f.db("hub.sqlite");
    let remote = f.db("hub/hub.sqlite");
    let titles =
        || f.rows("SELECT hub,title FROM local_listeners WHERE harness='fixture' ORDER BY hub");
    let customs = || f.rows("SELECT * FROM session_custom_titles");
    let hub_title = |db: &cito_native::database::Database| {
        let rows = db.query("SELECT CAST(value AS TEXT) AS value FROM hub_kv WHERE json_extract(CAST(value AS TEXT),'$.harness')='fixture'", &[]).unwrap();
        let row: Value = serde_json::from_str(rows[0]["value"].as_str().unwrap()).unwrap();
        (row["title"].clone(), row["custom_title"].clone())
    };
    let before = (titles(), customs(), hub_title(&local), hub_title(&remote));
    for fault in ["cas", "read"] {
        if fault == "cas" {
            remote.execute("CREATE TRIGGER reject_registration BEFORE UPDATE ON hub_kv BEGIN SELECT RAISE(ABORT,'registration unavailable'); END", &[]).unwrap();
        } else {
            // A visible row with invalid wire bytes makes the real remote kv_get fail.
            remote
                .execute("UPDATE hub_kv SET value=CAST('invalid-json' AS BLOB)", &[])
                .unwrap();
        }
        let message = if fault == "cas" {
            "Hub internal error"
        } else {
            "expected value at line 1 column 1"
        };
        for route in ["mcp", "cli"] {
            if route == "mcp" {
                let result = f.tool_result("cito_listen", json!({"hub":"work","about":"Attempted enrollment","title":"Uncommitted title"}), meta.clone());
                assert_eq!(result["isError"], true, "{result}");
                let payload: Value =
                    serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
                assert_eq!(payload["error"]["code"], "INTERNAL_ERROR", "{payload}");
                assert_eq!(payload["error"]["message"], message);
            } else {
                let (ok, out, err) = f.command(
                    NATIVE,
                    &[
                        "listen",
                        "--hub",
                        "work",
                        "--harness",
                        "fixture",
                        "--session",
                        "session-1",
                        "--title",
                        "Uncommitted title",
                        "Attempted enrollment",
                        "--json",
                    ],
                    "",
                );
                assert!(!ok, "{out} {err}");
                assert!(err.contains(message), "{err}");
            }
            assert_eq!(titles(), before.0);
            assert_eq!(customs(), before.1);
            assert_eq!(hub_title(&local), before.2);
            if fault == "cas" {
                assert_eq!(hub_title(&remote), before.3);
            } else {
                assert_eq!(
                    remote
                        .query("SELECT CAST(value AS TEXT) AS value FROM hub_kv", &[])
                        .unwrap()[0]["value"],
                    "invalid-json"
                );
            }
        }
        if fault == "cas" {
            remote
                .execute("DROP TRIGGER reject_registration", &[])
                .unwrap();
        }
    }
}

#[test]
fn cli_and_mcp_enrollment_report_post_commit_title_failures() {
    let f = Fixture::new(json!({}));
    let (_, port) = f.hub();
    fs::write(&f.config, json!({"hubs":{"local":{"url":"local://"},"work":{"url":format!("http://127.0.0.1:{port}")}}}).to_string()).unwrap();
    let meta = f.provider("accepted");
    f.daemon(&[]);
    f.tool(
        "cito_listen",
        json!({"hub":"work","about":"Sibling","title":"Original title"}),
        meta.clone(),
    );
    let db = f.db("state.sqlite");
    let remote = f.db("hub/hub.sqlite");
    for fault in ["persistence", "propagation"] {
        if fault == "persistence" {
            db.execute("CREATE TRIGGER reject_title BEFORE INSERT ON session_custom_titles BEGIN SELECT RAISE(ABORT,'title maintenance unavailable'); END", &[]).unwrap();
        } else {
            db.execute("DROP TRIGGER reject_title", &[]).unwrap();
            remote.execute("CREATE TRIGGER reject_title BEFORE UPDATE ON hub_kv BEGIN SELECT RAISE(ABORT,'title propagation unavailable'); END", &[]).unwrap();
        }
        for route in ["mcp", "cli"] {
            let result = if route == "mcp" {
                f.tool(
                    "cito_listen",
                    json!({"about":"Committed enrollment","title":"New title"}),
                    meta.clone(),
                )
            } else {
                let (ok, out, err) = f.command(
                    NATIVE,
                    &[
                        "listen",
                        "--harness",
                        "fixture",
                        "--session",
                        "session-1",
                        "--title",
                        "New title",
                        "Committed enrollment",
                        "--json",
                    ],
                    "",
                );
                assert!(ok, "{out} {err}");
                serde_json::from_str(&out).unwrap()
            };
            assert_eq!(result["ok"], true, "{result}");
            assert_eq!(result["committed"], true, "{result}");
            assert!(result["warning"].is_string(), "{result}");
            assert!(result["maintenance_warning"].is_string(), "{result}");
            assert_eq!(result["title"], "New title");
            assert_eq!(f.rows("SELECT title,status,about FROM local_listeners WHERE hub='local' AND harness='fixture'")[0], json!({"title":"New title","status":"ACTIVE","about":"Committed enrollment"}));
            assert_eq!(
                f.rows("SELECT title FROM local_listeners WHERE hub='work' AND harness='fixture'")
                    [0]["title"],
                if fault == "persistence" {
                    "Original title"
                } else {
                    "New title"
                }
            );
            assert_eq!(
                f.rows("SELECT title FROM session_custom_titles WHERE harness='fixture'")[0]
                    ["title"],
                if fault == "persistence" {
                    "Original title"
                } else {
                    "New title"
                }
            );
            let local = f.db("hub.sqlite");
            let query = "SELECT json_extract(CAST(value AS TEXT),'$.title') AS title,json_extract(CAST(value AS TEXT),'$.custom_title') AS custom_title FROM hub_kv WHERE json_extract(CAST(value AS TEXT),'$.harness')='fixture'";
            assert_eq!(
                local.query(query, &[]).unwrap()[0],
                json!({"title":"New title","custom_title":1})
            );
            assert_eq!(
                remote.query(query, &[]).unwrap()[0],
                json!({"title":"Original title","custom_title":1})
            );
        }
    }
}

#[test]
fn disabled_hub_retirement_reaches_durable_agent_and_human_bindings() {
    for route in [
        "mcp",
        "cli-agent",
        "set_human_device",
        "this-mac-offline",
        "cli-human",
        "unlisten_session",
        "unlisten_session-hub",
        "disconnect-apps",
        "disconnect-and-delete",
        "disconnect-unreachable",
    ] {
        let f = Fixture::new(json!({}));
        let (peer, port) = f.hub();
        fs::write(&f.config, json!({"hubs":{"local":{"url":"local://"},"work":{"url":format!("http://127.0.0.1:{port}")}}}).to_string()).unwrap();
        let meta = f.provider("accepted");
        f.daemon(&[]);
        let disconnect = route.starts_with("disconnect-");
        let purge = route == "disconnect-and-delete";
        let agent = disconnect || matches!(route, "mcp" | "cli-agent");
        let harness = if agent { "fixture" } else { "human" };
        let registration = if agent {
            f.tool(
                "cito_listen",
                json!({"hub":"work","about":"Receiver"}),
                meta.clone(),
            )
        } else {
            let (status, result) =
                f.action(json!({"op":"set_human_device","hub":"work","attach":true}));
            assert_eq!(status, 200, "{result}");
            result
        };
        assert!(registration["listener_id"].is_string());
        let before = f.rows(&format!(
            "SELECT * FROM local_listeners WHERE hub='work' AND harness='{harness}'"
        ))[0]
            .clone();
        let id = before["listener_id"].as_str().unwrap();
        let snapshot = f.snapshot();
        let work = snapshot["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|hub| hub["name"] == "work")
            .unwrap();
        if matches!(route, "disconnect-unreachable" | "this-mac-offline") {
            f.stop(peer);
        } else {
            f.action_ok(json!({"op":"setup_toggle_hub","hub":"work","enabled":false}));
        }
        match route {
            "disconnect-apps" | "disconnect-and-delete" | "disconnect-unreachable" => {
                let eligible = f.rows("SELECT hub, listener_id, harness FROM local_listeners WHERE status='ACTIVE' ORDER BY hub, listener_id");
                let key = |row: &Value| {
                    (
                        row["hub"].as_str().unwrap().to_owned(),
                        row["listener_id"].as_str().unwrap().to_owned(),
                    )
                };
                let expected: std::collections::BTreeSet<_> = eligible
                    .iter()
                    .filter(|row| purge || row["harness"] != "human")
                    .map(key)
                    .collect();
                assert!(
                    expected.contains(&("work".into(), id.into())),
                    "{route}: missing enrolled Work binding"
                );
                let (status, result) =
                    f.action(json!({"op":"setup_disconnect_all","purge_data":purge}));
                assert_eq!(status, 200, "{route}: {result}");
                assert_eq!(result["ok"], true, "{route}: {result}");
                assert_eq!(result["committed"], true, "{route}: {result}");
                assert_eq!(result["detach_status"], "pending", "{route}: {result}");
                assert_eq!(result["local_errors"], json!([]), "{route}: {result}");
                assert!(result.get("outcome_unknown").is_none(), "{route}: {result}");
                let outcomes = result["outcomes"].as_array().unwrap();
                assert_eq!(result["removed"], expected.len(), "{route}: {result}");
                assert_eq!(outcomes.len(), expected.len(), "{route}: {result}");
                assert_eq!(
                    outcomes
                        .iter()
                        .map(key)
                        .collect::<std::collections::BTreeSet<_>>(),
                    expected,
                    "{route}: {result}"
                );
                let mut warnings = Vec::new();
                for outcome in outcomes {
                    let (hub, listener) = key(outcome);
                    if hub == "local" {
                        assert_eq!(
                            *outcome,
                            json!({"hub":hub,"listener_id":listener,"removed":true,"detach_status":"complete"}),
                            "{route}"
                        );
                    } else {
                        assert_eq!(hub, "work", "{route}");
                        let detail = outcome["error"].as_str().unwrap_or_default();
                        let code = if route == "disconnect-unreachable" {
                            "HUB_UNAVAILABLE"
                        } else {
                            "INVALID_INPUT"
                        };
                        assert!(
                            detail
                                .split_once(':')
                                .is_some_and(|(reason, message)| reason == code
                                    && !message.trim().is_empty()),
                            "{route}: {result}"
                        );
                        assert_eq!(
                            *outcome,
                            json!({"hub":hub,"listener_id":listener,"removed":true,"detach_status":"pending","error":detail}),
                            "{route}"
                        );
                        warnings.push(format!("{hub} ({listener}): {detail}"));
                    }
                }
                assert_eq!(result["warnings"], json!(warnings), "{route}: {result}");
                assert!(
                    result["warning"]
                        .as_str()
                        .is_some_and(|warning| !warning.trim().is_empty()),
                    "{route}: {result}"
                );
                assert!(f.state.join("plugins/fixture/disconnected").is_file());
                let config: Value = read_json(&f.config);
                assert_eq!(config["hubs"].get("work").is_none(), purge);
                assert!(!f.rows("SELECT * FROM local_listeners WHERE hub='local' AND harness='human' AND status='ACTIVE'").is_empty());
            }
            "this-mac-offline" => {
                let result = f.action_ok(json!({"op":"set_human_device","hub":"work","attach":false,
                    "expected_authority":work["action_authority"],"expected_binding":work["this_mac_human"]["binding"]}));
                assert_eq!(result["committed"], true);
                assert_eq!(result["detach_status"], "pending");
                let detached = f.snapshot();
                let work = detached["hubs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|hub| hub["name"] == "work")
                    .unwrap();
                assert_eq!(work["this_mac_human"]["state"], "detached");
                assert_eq!(work["this_mac_human"]["cleanup_pending"], true);
            }
            "mcp" => {
                let result = f.tool_result("cito_unlisten", json!({"hub":"work"}), meta);
                assert_eq!(result["isError"], true, "{result}");
                assert!(result.to_string().contains("DETACH_PENDING"), "{result}");
            }
            "cli-agent" | "cli-human" => {
                let mut args = vec!["unlisten", "--hub", "work", "--harness", harness, "--json"];
                if agent {
                    args.extend(["--session", "session-1"]);
                }
                let (ok, out, err) = f.command(NATIVE, &args, "");
                assert!(!ok, "{out} {err}");
                assert!(
                    format!("{out} {err}").contains("DETACH_PENDING"),
                    "{out} {err}"
                );
            }
            _ => {
                let action = if route == "set_human_device" {
                    json!({"op":route,"hub":"work","attach":false})
                } else if route == "unlisten_session-hub" {
                    json!({"op":"unlisten_session","hub":"work","harness":"human","session_id":"default"})
                } else {
                    json!({"op":"unlisten_session","harness":"human","session_id":"default"})
                };
                let (status, result) = f.action(action);
                assert_eq!(status, 400, "{result}");
                let expected = if route == "unlisten_session-hub" {
                    "INVALID_INPUT: Unknown or disabled hub"
                } else {
                    "DETACH_PENDING"
                };
                assert!(result.to_string().contains(expected), "{result}");
                assert_ne!(result["committed"], true);
            }
        }
        let after = f.rows(&format!(
            "SELECT * FROM local_listeners WHERE hub='work' AND listener_id='{id}'"
        ));
        let denied = route == "unlisten_session-hub";
        if purge {
            assert!(after.is_empty());
        } else {
            assert_eq!(after.len(), 1);
            assert_eq!(
                after[0]["status"],
                if denied { "ACTIVE" } else { "UNLISTENED" }
            );
            if denied {
                assert_eq!(after[0]["user_stopped"], before["user_stopped"]);
            }
            assert_eq!(after[0]["hub_url"], before["hub_url"]);
        }
        assert_eq!(
            f.rows(&format!(
                "SELECT * FROM pending_hub_detaches WHERE hub='work' AND listener_id='{id}'"
            ))
            .len(),
            usize::from(!denied && !purge)
        );
        let remote = f
            .db("hub/hub.sqlite")
            .query("SELECT value FROM hub_kv WHERE key=?", &[json!(id)])
            .unwrap();
        let remote: Value = serde_json::from_str(remote[0]["value"].as_str().unwrap()).unwrap();
        assert_eq!(remote["state"], "ACTIVE");
        if !agent {
            assert_ne!(
                remote["human_paused"], true,
                "Detaching a device must not change inbox policy"
            );
        }
    }
}

#[test]
fn large_committed_channel_values_get_complete_settings_receipts() {
    let f = Fixture::new(json!({}));
    let mut fields = vec![json!({"key":"address","scope":"user","type":"string","required":true})];
    let mut values = json!({"address":"room"});
    // The saved config fits the Hub limit, but the complete settings frame
    // exceeds the retired 256 KiB UI limit. Each field must fit 64 KiB.
    let keys = ["first", "second", "third", "fourth"];
    for key in keys {
        fields.push(json!({"key":key,"scope":"hub","type":"string","required":true}));
        values[key] = json!(key.repeat((64 * 1024 - 32) / key.len()));
    }
    channel_provider(&f, "channel", json!(fields));
    f.recording_daemon();
    for (op, request) in [
        ("channel_save", "large-save"),
        ("save_hub_service", "large-service"),
        ("channel_toggle", "large-toggle"),
    ] {
        let mut action = json!({"op":op,"hub":"local","channel_id":"channel",
            "enabled":op != "channel_toggle","request_id":request});
        if op == "save_hub_service" {
            let first = values["first"].as_str().unwrap().to_ascii_uppercase();
            values["first"] = json!(first);
        }
        if op != "channel_toggle" {
            action["values"] = values.clone();
        }
        let (status, response) = f.action(action);
        assert_eq!(status, 200, "{response}");
        wait(|| {
            ui_frames(&f)
                .into_iter()
                .any(|frame| frame["request_id"] == request && frame["op"] == "settings")
        });
        let receipt: Value = ui_frames(&f)
            .into_iter()
            .find(|frame| frame["request_id"] == request && frame["op"] == "settings")
            .unwrap();
        assert_eq!(receipt["ok"], true, "{receipt}");
        assert_eq!(receipt["committed"], true);
        assert_eq!(receipt["hub"], "local");
        assert_eq!(receipt["channel_id"], "channel");
        assert_eq!(receipt["action"], op);
        assert_eq!(receipt["source_op"], op);
        assert_eq!(receipt["authority_changed"], false);
        assert_eq!(receipt["operation"], op);
        assert_eq!(
            receipt["target"],
            json!({"hub":"local","channel_id":"channel"})
        );
        assert_eq!(receipt["receipt_authority"]["hub"], "local");
        assert_eq!(receipt["receipt_authority"]["endpoint"], "local://");
        assert!(receipt["receipt_authority"]["principal_id"].is_string());
        assert!(response.get("receipt_authority").is_none());
        assert!(receipt.get("warning").is_none(), "{op}");
        assert!(receipt.get("maintenance_warning").is_none(), "{op}");
        let settings = &receipt["settings"];
        assert!(settings.to_string().len() > 256 * 1024);
        let channel = settings["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|channel| channel["id"] == "channel")
            .unwrap();
        let fields = channel["fields"].as_array().unwrap();
        for key in keys {
            let field = fields.iter().find(|field| field["key"] == key).unwrap();
            assert_eq!(field["value"], values[key], "{op}: {key}");
        }
        let rows = f
            .db("hub.sqlite")
            .query(
                "SELECT config_json FROM hub_plugin_services WHERE plugin_id='channel'",
                &[],
            )
            .unwrap();
        let saved: Value = serde_json::from_str(rows[0]["config_json"].as_str().unwrap()).unwrap();
        for key in keys {
            assert_eq!(saved[key], values[key], "{op}: {key}");
        }
    }
}

#[test]
fn lifecycle_channel_test_failures_emit_results_before_configured_refresh() {
    let f = Fixture::new(json!({}));
    channel_provider(
        &f,
        "channel",
        json!([{"key":"credential","scope":"hub","type":"secret","required":true},{"key":"address","scope":"user","type":"string","required":true}]),
    );
    f.recording_daemon();
    f.action_ok(json!({"op":"channel_save","channel_id":"channel","enabled":true,"values":{"credential":"saved","address":"room"}}));
    f.action_ok(json!({"op":"open_settings","hub":"local"}));
    let frames = || ui_frames(&f);
    for (id, expected_error, expected_status) in [
        ("channel", "Invalid token", 200),
        (
            "missing",
            "INVALID_INPUT: Unknown human channel plugin: missing",
            400,
        ),
    ] {
        let before = frames().len();
        let request_id = format!("test-{id}");
        let action = json!({"op":"channel_test","channel_id":id,"request_id":request_id,"values":if id == "channel" {
            json!({"credential":"invalid"})
        } else {
            json!({"botToken":"x"})
        }});
        let (status, result) = f.action(action);
        assert_eq!(status, expected_status, "{result}");
        assert_eq!(result["ok"], false);
        assert_eq!(result["error"], expected_error);
        wait(|| {
            let frames = frames();
            let Some(index) = frames.iter().enumerate().skip(before).find_map(|(i, v)| {
                (v["op"] == "channel_test_result" && v["channel_id"] == id).then_some(i)
            }) else {
                return false;
            };
            assert_eq!(frames[index]["ok"], false);
            assert_eq!(frames[index]["error"], expected_error);
            assert_eq!(
                frames[index]["detail"],
                expected_error.trim_start_matches("INVALID_INPUT: ")
            );
            assert_eq!(frames[index]["hub"], "local");
            assert_eq!(frames[index]["request_id"], request_id);
            assert_eq!(frames[index]["source_op"], "channel_test");
            let mut subsequent = frames[index + 1..].iter();
            for op in ["settings", "state"] {
                let Some(refresh) = subsequent.find(|v| {
                    v["op"] == op
                        && if op == "settings" {
                            v["request_id"] == request_id
                        } else {
                            v.get("request_id").is_none()
                        }
                }) else {
                    return false;
                };
                if op == "settings" {
                    assert_eq!(refresh["ok"], false);
                    assert_ne!(refresh["committed"], true);
                    assert_eq!(refresh["error"], frames[index]["detail"]);
                }
                let channel = refresh["settings"]["channels"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|ch| ch["id"] == "channel")
                    .unwrap();
                assert_eq!(channel["configured"], true);
                assert_eq!(channel["status"], "ready");
            }
            true
        });
    }
}

#[test]
fn authenticated_channel_diagnostics_mask_the_bearer_in_receipts_and_frames() {
    // A synthetic bearer that is also a real inventory-query column name.
    let token = "instruction";
    let host = Fixture::new(json!({}));
    let plugin = host.state.join("hub/plugins/channel");
    fs::create_dir_all(&plugin).unwrap();
    let driver = plugin.join("driver.py");
    fs::write(
        &driver,
        r#"import json, sys
for line in sys.stdin:
    req = json.loads(line)
    if req['op'] == 'shutdown':
        break
    if req['op'] == 'test':
        assert req['hub_config']['credential'] == 'configured-fixture-service'
        token = sys.argv[1]
        print(json.dumps(dict(op='health', error=f'Polling rejected {token}; check the service')), flush=True)
        print(json.dumps(dict(op='rpc_result', req_id=req['req_id'], ok=False, effect_unknown=True,
            error=f'Test rejected {token}; check the destination',
            detail=f'Delivery for {token} is unconfirmed')), flush=True)
"#,
    )
    .unwrap();
    fs::write(
        plugin.join("plugin.json"),
        json!({"id":"channel","kind":"human-channel","scope":"hub",
        "displayName":"Fixture Channel","command":["python3",driver,token],"fields":[
            {"key":"credential","scope":"hub","type":"secret","required":true},
            {"key":"address","scope":"user","type":"string","required":true}
        ]})
        .to_string(),
    )
    .unwrap();
    let hub_port = port();
    let hub = host.spawn(
        NATIVE,
        &[
            "hub",
            "--bind",
            "127.0.0.1",
            "--port",
            &hub_port.to_string(),
            "--data-dir",
            host.state.join("hub").to_str().unwrap(),
            "--auth",
            "token",
        ],
        &[("CITO_HUB_TOKEN", token)],
    );
    wait(|| {
        assert!(!host.exited(hub), "{}", host.output(hub, true));
        try_http(hub_port, "/health", None).is_ok_and(|(status, health)| {
            status == 200 && health["pid"] == host.pid(hub) && health["auth_mode"] == "token"
        })
    });
    let url = format!("http://127.0.0.1:{hub_port}");
    let f = Fixture::new(json!({"default_hub":"shared","hubs":{"shared":{
        "url":url,"authMode":"token","token":token,"autoListen":false
    }}}));
    f.recording_daemon();
    f.action_ok(
        json!({"op":"channel_save","hub":"shared","channel_id":"channel","enabled":true,
        "values":{"credential":"configured-fixture-service","address":"room"}}),
    );
    let frames = |request, ops: &[&str]| {
        let mut matched = Vec::new();
        wait(|| {
            let frames = ui_frames(&f);
            matched = frames
                .into_iter()
                .filter(|frame| frame["request_id"] == request)
                .collect();
            matched.len() >= ops.len()
        });
        assert_eq!(
            matched
                .iter()
                .map(|frame| frame["op"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ops
        );
        matched
    };
    let test_op = "channel_test";
    let (test_status, test) = f.action(
        json!({"op":test_op,"hub":"shared","channel_id":"channel","request_id":"test-diagnostic"}),
    );
    let tested = frames("test-diagnostic", &["channel_test_result", "settings"]);

    // Break only the post-commit inventory read. The toggle has no values or
    // binding fence that would require an inventory read before its write.
    let db = host.db("hub/hub.sqlite");
    db.execute(
        "ALTER TABLE hub_pairing_codes RENAME COLUMN instruction TO fixture_instruction",
        &[],
    )
    .unwrap();
    let raw = ureq::post(&format!("{url}/v1/rpc"))
        .timeout(std::time::Duration::from_secs(10))
        .set("Authorization", &format!("Bearer {token}"))
        .set("X-Cito-User", "alice")
        .send_json(json!({"op":"human_channels_configure","params":{"plugin_id":"channel","enabled":true}}))
        .unwrap();
    assert_eq!(raw.status(), 200);
    let raw: Value = raw.into_json().unwrap();
    assert_eq!(raw["ok"], true);
    assert_eq!(raw["result"]["committed"], true);
    assert!(raw["result"].get("maintenance_warning").is_none());
    let warning = raw["result"]["inventory_warning"].as_str().unwrap();
    assert!(warning.contains("no such column: instruction"));
    let configure_op = "channel_toggle";
    let (configure_status, configured) = f.action(json!({"op":configure_op,"hub":"shared",
        "channel_id":"channel","enabled":false,"request_id":"configure-diagnostic"}));
    let settled = frames("configure-diagnostic", &["settings"]);
    assert_eq!(
        db.query(
            "SELECT enabled FROM hub_human_channels WHERE plugin_id='channel'",
            &[]
        )
        .unwrap(),
        vec![json!({"enabled":0})]
    );

    // Report the observed surfaces without logging even the synthetic bearer.
    let diagnostics = [
        (
            "test HTTP error",
            &test["error"],
            "Test rejected [redacted]; check the destination",
        ),
        (
            "test HTTP detail",
            &test["detail"],
            "Delivery for [redacted] is unconfirmed",
        ),
        (
            "test-result frame error",
            &tested[0]["error"],
            "Test rejected [redacted]; check the destination",
        ),
        (
            "test-result frame detail",
            &tested[0]["detail"],
            "Delivery for [redacted] is unconfirmed",
        ),
        (
            "test settings error",
            &tested[1]["error"],
            "Test rejected [redacted]; check the destination",
        ),
        (
            "test settings channel detail",
            &tested[1]["settings"]["channels"][0]["detail"],
            "Polling rejected [redacted]; check the service",
        ),
    ];
    let observe = |surface, diagnostic: &Value| {
        let text = diagnostic.as_str().unwrap();
        eprintln!(
            "{surface}: echoed={} {}",
            text.contains(token),
            text.replace(token, "[redacted]")
        );
        text.contains(token)
    };
    let mut echoed = Vec::new();
    for (surface, diagnostic, _) in diagnostics {
        if observe(surface, diagnostic) {
            echoed.push(surface);
        }
    }
    if observe(
        "configure HTTP inventory_warning",
        &configured["inventory_warning"],
    ) {
        echoed.push("configure HTTP inventory_warning");
    }
    assert!(!observe(
        "configure settings maintenance_warning",
        &settled[0]["maintenance_warning"]
    ));
    assert!(!observe(
        "configure settings channel_inventory_error",
        &settled[0]["settings"]["channel_inventory_error"]
    ));
    assert_eq!(test_status, 200);
    assert_eq!(configure_status, 200);
    for (receipt, op, request, ok) in [
        (&test, test_op, "test-diagnostic", false),
        (&configured, configure_op, "configure-diagnostic", true),
    ] {
        assert_eq!(receipt["ok"], ok);
        assert_eq!(receipt["action"], op);
        assert_eq!(receipt["request_id"], request);
        assert_eq!(receipt["authority_changed"], false);
    }
    for (frame, op, ok) in [
        (&tested[0], test_op, false),
        (&tested[1], test_op, false),
        (&settled[0], configure_op, true),
    ] {
        assert_eq!(frame["operation"], op);
        assert_eq!(frame["source_op"], op);
        assert_eq!(
            frame["target"],
            json!({"hub":"shared","channel_id":"channel"})
        );
        assert_eq!(frame["ok"], ok);
    }
    assert_eq!(test["effect_unknown"], true);
    assert_eq!(tested[0]["effect_unknown"], true);
    assert!(test.get("committed").is_none());
    assert_eq!(tested[1]["committed"], false);
    assert_eq!(tested[1]["settings"]["channels"][0]["warning"], true);
    assert_eq!(configured["committed"], true);
    assert_eq!(settled[0]["committed"], true);
    assert!(settled[0].get("inventory_warning").is_none());
    assert_eq!(settled[0]["warning"], settled[0]["maintenance_warning"]);
    assert!(echoed.is_empty(), "Bearer reached: {echoed:?}");
    for (surface, diagnostic, expected) in diagnostics {
        assert_eq!(diagnostic, expected, "{surface}");
    }
    assert_eq!(
        configured["inventory_warning"],
        warning.replace(token, "[redacted]")
    );
}

#[test]
fn channel_test_timeout_reports_unknown_and_replaces_hung_worker() {
    let f = Fixture::new(json!({}));
    let driver = f.home.join("channel.py");
    let submitted = f.home.join("submitted-test");
    fs::write(
        &driver,
        r#"import json, os, pathlib, signal, sys
submitted = pathlib.Path(sys.argv[1])
for line in sys.stdin:
    req = json.loads(line)
    if req['op'] == 'test':
        if not submitted.exists():
            submitted.write_text(str(os.getpid()))
            signal.pause()
        print(json.dumps(dict(op='rpc_result', req_id=req['req_id'], ok=True, pid=os.getpid())), flush=True)
    elif req['op'] == 'shutdown':
        break
"#,
    )
    .unwrap();
    install_builtin_override(
        &f,
        "channel",
        json!({"id":"channel","kind":"human-channel","scope":"hub","displayName":"Fixture Channel",
            "command":["python3",driver,submitted]}),
    );
    f.recording_daemon();
    let response = f
        .daemon_client()
        .post("/ui")
        .timeout(std::time::Duration::from_secs(20))
        .send_json(json!({"op":"channel_test","channel_id":"channel","request_id":"hung-test"}))
        .unwrap();
    let status = response.status();
    let uncertain: Value = response.into_json().unwrap();
    let old_pid: u32 = fs::read_to_string(&submitted).unwrap().parse().unwrap();
    assert_eq!(status, 200, "{uncertain}");
    assert_eq!(uncertain["ok"], false);
    assert_eq!(uncertain["effect_unknown"], true);
    assert!(uncertain["error"].as_str().unwrap().contains("timed out"));
    wait(|| {
        ui_frames(&f).iter().any(|frame| {
            frame["op"] == "channel_test_result"
                && frame["request_id"] == "hung-test"
                && frame["ok"] == false
                && frame["effect_unknown"] == true
        })
    });
    let replacement = f.action_ok(json!({"op":"channel_test","channel_id":"channel"}));
    assert_eq!(replacement["ok"], true, "{replacement}");
    assert!(replacement["pid"].as_u64().is_some());
    assert_ne!(replacement["pid"], old_pid);
}

#[test]
fn role_denied_login_selects_account_and_fences_a_changed_hub() {
    let f = Fixture::new(json!({}));
    let (provider, issuer) = spawn_oidc_role_denied_provider(&f, true);
    let mut config = json!({"hubs":{"local":{"url":"local://"},"work":{"url":issuer,"authMode":"oidc","issuer":issuer,"clientId":"client","redirectPort":0}}});
    fs::write(&f.config, config.to_string()).unwrap();
    let opener = f.dir.join("browser");
    script(
        &opener,
        r#"#!/usr/bin/env python3
import pathlib, sys, urllib.parse as u, urllib.request as r
record = pathlib.Path.home() / 'authorization-url'
if record.exists():
    record.with_suffix('.retry').write_text(sys.argv[1])
else:
    record.write_text(sys.argv[1])
    p = u.parse_qs(u.urlparse(sys.argv[1]).query)
    r.urlopen(p['redirect_uri'][0]+'?'+u.urlencode({'state':p['state'][0], 'code':p['nonce'][0]}), timeout=5).read()
"#,
    );
    f.daemon(&[("CITO_BROWSER_BIN", opener.to_str().unwrap())]);
    let login = json!({"op":"hub_action","action":"login","hub":"work"});
    f.action_ok(login.clone());
    wait(|| {
        f.frames(provider).contains(&json!("denied"))
            && f.snapshot()["hubs"].as_array().unwrap().iter().any(|h| {
                h["name"] == "work"
                    && h["capabilities"]["auth_valid"] == false
                    && h["capabilities"]["auth_reason"] == "oidc_role_denied"
            })
    });
    let cache = f.state.join("oidc-token-work.json");
    let before = fs::read(&cache).unwrap();
    let daemon = f.daemon_client();
    let pending = std::thread::spawn(move || daemon.http("/control", &login));
    let retry = f.home.join("authorization-url.retry");
    wait(|| fs::metadata(&retry).is_ok_and(|m| m.len() > 0));
    let url = url::Url::parse(&fs::read_to_string(retry).unwrap()).unwrap();
    let pairs: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(pairs["prompt"], "select_account");
    let mut callback = url::Url::parse(&pairs["redirect_uri"]).unwrap();
    callback
        .query_pairs_mut()
        .append_pair("state", &pairs["state"])
        .append_pair("code", &pairs["nonce"]);
    ureq::get(callback.as_str())
        .timeout(std::time::Duration::from_secs(2))
        .call()
        .unwrap();
    wait(|| f.frames(provider).contains(&json!("exchanging")));
    config["hubs"]["work"]["url"] = json!("http://127.0.0.1:1");
    fs::write(&f.config, config.to_string()).unwrap();
    ureq::get(&format!("{issuer}/release")).call().unwrap();
    let (status, result) = pending.join().unwrap();
    assert_eq!(status, 400, "{result}");
    assert!(
        result["error"]
            .as_str()
            .unwrap()
            .contains("Hub changed during login"),
        "{result}"
    );
    assert_eq!(fs::read(cache).unwrap(), before);
}

#[test]
fn hub_seeds_the_first_channel_configure_frame_atomically() {
    let mut host = Fixture::new(json!({}));
    let data = host.state.join("hub");
    let plugin = data.join("plugins/sample");
    fs::create_dir_all(&plugin).unwrap();
    fs::write(plugin.join("plugin.json"), json!({"id":"sample","kind":"human-channel","displayName":"Sample",
        "command":["python3",root().join("crates/cito-native/tests/hub/channel.py")],"supportsOutboundOnly":true,"inboundModeEnv":"SAMPLE_MODE",
        "fields":[{"key":"credential","scope":"hub","type":"secret","required":true}]}).to_string()).unwrap();
    host.env
        .insert("CITO_PLUGIN_SAMPLE_CREDENTIAL".into(), "seeded".into());
    let failed = host.spawn(
        NATIVE,
        &[
            "hub",
            "--bind",
            "127.0.0.1",
            "--port",
            &port().to_string(),
            "--data-dir",
            data.to_str().unwrap(),
            "--auth",
            "none",
        ],
        &[("SAMPLE_MODE", "invalid")],
    );
    wait(|| host.exited(failed));
    host.stop(failed);
    assert!(host
        .output(failed, true)
        .contains("Unsupported inbound_mode"));
    let db = cito_native::database::Database::open(&data.join("hub.sqlite")).unwrap();
    assert!(db
        .query(
            "SELECT 1 FROM hub_plugin_services WHERE plugin_id='sample'",
            &[]
        )
        .unwrap()
        .is_empty());
    host.env
        .insert("SAMPLE_MODE".into(), "outbound_only".into());
    host.hub();
    let first = || {
        fs::read_to_string(plugin.join("frames.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|frame| frame["op"] == "configure")
    };
    wait(|| first().is_some());
    let frame = first().unwrap();
    assert_eq!(frame["hub_config"]["credential"], "seeded");
    assert_eq!(frame["inbound_mode"], "outbound_only");
}

#[test]
fn lifecycle_remote_only_channel_schema_and_selected_settings_hub() {
    let host = Fixture::new(json!({}));
    let plugin = host.state.join("hub/plugins/remote-channel");
    fs::create_dir_all(&plugin).unwrap();
    fs::write(plugin.join("plugin.json"),json!({"id":"remote-channel","kind":"human-channel","displayName":"Remote channel","scope":"hub",
        "command":["python3",root().join("crates/cito-native/tests/hub/channel.py")],"setupGuide":["Configure service, then pair."],"setupGuideUrl":"https://example.org/guide","pairing":{"supported":true},"serviceIdentity":{"field":"credential","separator":":"},
        "fields":[{"key":"credential","scope":"hub","type":"secret","required":true},{"key":"address","scope":"user","type":"string","required":true}]}).to_string()).unwrap();
    let (_, port) = host.hub();
    let f = Fixture::new(
        json!({"hubs":{"local":{"url":"local://"},"shared":{"url":format!("http://127.0.0.1:{port}"),"autoListen":false}},"default_hub":"local"}),
    );
    f.recording_daemon();
    f.action_ok(json!({"op":"set_human_device","hub":"shared","attach":true}));
    f.action_ok(json!({"op":"set_human_device","hub":"shared","attach":false}));
    assert!(!f.state.join("plugins/remote-channel").exists());
    let (status,result)=f.action(json!({"op":"channel_save","hub":"shared","channel_id":"remote-channel","enabled":true,"values":{"credential":"initial:saved","address":"room"}}));
    assert_eq!(status, 200, "{result}");
    let db = cito_native::database::Database::open(&host.state.join("hub/hub.sqlite")).unwrap();
    let before = db.query("SELECT * FROM hub_plugin_services", &[]).unwrap();
    f.action_ok(json!({"op":"channel_test","hub":"shared","channel_id":"remote-channel","values":{"credential":"candidate","address":"test-room"}}));
    assert_eq!(
        db.query("SELECT * FROM hub_plugin_services", &[]).unwrap(),
        before
    );
    let found = f.tool(
        "cito_find",
        json!({"hub":"shared","harness":"human"}),
        json!({}),
    );
    let peer = &found["listeners"][0];
    assert_eq!(found["matched_count"], 1);
    assert_eq!(found["matched_count"], found["online_count"]);
    assert!(f
        .rows("SELECT * FROM local_listeners WHERE hub='shared' AND harness='human' AND status='ACTIVE'")
        .is_empty());
    assert_eq!(f.snapshot()["settings"]["settings_hub"], "local");
    f.action_ok(json!({"op":"open_settings","hub":"shared"}));
    let snapshot = f.snapshot();
    let projected = snapshot["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["name"] == "shared")
        .unwrap();
    let settings = snapshot["settings"]["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["name"] == "shared")
        .unwrap();
    assert_eq!(projected["human_availability"], "ACTIVE");
    assert_eq!(projected["human_state_status"], "current");
    for key in [
        "human_listener_id",
        "human_paused",
        "human_about",
        "human_control_revision",
        "human_availability",
        "human_scope",
        "human_state_status",
        "attachments",
    ] {
        assert_eq!(projected[key], settings[key], "settings projection: {key}");
        assert_eq!(projected[key], peer[key], "directory projection: {key}");
    }
    let attachment = projected["attachments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["location"] == "hub")
        .unwrap();
    assert_eq!(attachment["location"], "hub");
    assert_eq!(attachment["plugin_id"], "remote-channel");
    assert_eq!(attachment["availability"], "ACTIVE");
    assert_eq!(attachment["is_local"], false);
    assert!(attachment.get("owner_token").is_none());
    assert_eq!(snapshot["settings"]["settings_hub"], "shared");
    let ch = &snapshot["settings"]["channels"][0];
    assert_eq!(ch["status"], "ready");
    assert_eq!(ch["fields"][0]["hidden"], false);
    assert_eq!(ch["setup_guide"], json!(["Configure service, then pair."]));
    assert_eq!(ch["setup_guide_url"], "https://example.org/guide");
    let capture = |mut action: Value| {
        let snapshot = f.snapshot();
        let channel = &snapshot["settings"]["channels"][0];
        action["hub"] = json!("shared");
        action["channel_id"] = json!("remote-channel");
        action["expected_authority"] = channel["channel_authority"].clone();
        action["expected_service_identity"] = channel["service_identity"].clone();
        action["expected_channel_binding"] = channel["channel_binding_revision"].clone();
        action["expected_service_config_generation"] = channel["service_config_generation"].clone();
        action
    };
    assert_eq!(ch["channel_authority"]["endpoint"], projected["endpoint"]);
    assert_eq!(
        ch["channel_authority"]["epoch"],
        projected["authority_epoch"]
    );
    assert_eq!(ch["service_identity"], "initial");
    let bindings = db.query("SELECT * FROM hub_human_channels", &[]).unwrap();
    let (status, error) =
        f.action(json!({"op":"channel_unpair","hub":"shared","channel_id":"remote-channel"}));
    assert_eq!(status, 400, "{error}");
    assert_eq!(error["error_code"], "INVALID_INPUT");
    f.action_ok(json!({"op":"human_inbox_update","hub":"shared","expected_control_revision":projected["human_control_revision"],"paused":true}));
    let paused = f.snapshot();
    assert_eq!(paused["settings"]["channels"][0]["inbox_paused"], true);
    assert_eq!(paused["settings"]["channels"][0]["delivery_enabled"], false);
    let hub_row = |state: &Value| {
        state["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|hub| hub["name"] == "shared")
            .unwrap()
            .clone()
    };
    let edit_device = |row: &Value, attach| {
        json!({"op":"set_human_device","hub":"shared","attach":attach,
        "expected_authority":row["action_authority"],"expected_binding":row["this_mac_human"]["binding"]})
    };
    // The earlier CLI detach left a shared destination but no This Mac attachment.
    let detached = hub_row(&paused);
    assert_eq!(detached["this_mac_human"]["state"], "detached");
    assert_eq!(detached["human_paused"], true);
    f.action_ok(edit_device(&detached, true));
    let attached = hub_row(&f.snapshot());
    assert_eq!(attached["this_mac_human"]["state"], "attached");
    assert_eq!(attached["human_paused"], true);
    assert!(
        attached["this_mac_human"]["binding"]["generation"].as_u64()
            > detached["this_mac_human"]["binding"]["generation"].as_u64()
    );
    let (status, stale) = f.action(edit_device(&detached, false));
    assert_ne!(
        status, 200,
        "Old binding must not detach the newly attached Mac: {stale}"
    );
    f.action_ok(json!({"op":"human_inbox_update","hub":"shared","paused":false}));
    let resumed = hub_row(&f.snapshot());
    assert_eq!(resumed["this_mac_human"]["state"], "attached");
    assert_eq!(resumed["human_paused"], false);
    assert_eq!(
        f.snapshot()["settings"]["channels"][0]["delivery_enabled"],
        true
    );
    assert_eq!(
        db.query("SELECT * FROM hub_human_channels", &[]).unwrap(),
        bindings
    );
    assert_eq!(f.action(json!({"op":"channel_toggle","hub":"shared","channel_id":"remote-channel","enabled":false})).1["channels"][0]["status"],"paused");
    let toggled = hub_row(&f.snapshot());
    assert_eq!(toggled["this_mac_human"]["state"], "attached");
    assert_eq!(toggled["human_paused"], false);
    f.action_ok(edit_device(&toggled, false));
    let detached = hub_row(&f.snapshot());
    assert_eq!(detached["this_mac_human"]["state"], "detached");
    assert_eq!(detached["human_paused"], false);
    f.action_ok(json!({"op":"channel_pair","hub":"shared","channel_id":"remote-channel"}));
    f.action_ok(json!({"op":"channel_cancel_pair","hub":"shared","channel_id":"remote-channel"}));
    assert!(db
        .query(
            "SELECT code FROM hub_pairing_codes WHERE consumed_ms IS NULL",
            &[]
        )
        .unwrap()
        .is_empty());
    assert_eq!(
        f.action_ok(capture(json!({"op":"channel_unpair"})))["channels"][0]["status"],
        "hub_ready"
    );
    let paired = f.action(json!({"op":"channel_pair","hub":"shared","channel_id":"remote-channel","request_id":"pair-for-restore"}));
    assert_eq!(paired.0, 200, "{paired:?}");
    let pair_frames = || {
        ui_frames(&f)
            .into_iter()
            .filter(|frame| frame["request_id"] == "pair-for-restore")
            .collect::<Vec<_>>()
    };
    wait(|| pair_frames().len() >= 2);
    let frames = pair_frames();
    assert_eq!(
        frames
            .iter()
            .map(|frame| frame["op"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["pair_code", "settings"]
    );
    assert_eq!(frames[0]["pairing_phase"], "preview");
    assert_eq!(frames[1]["pairing_phase"], "final");
    for frame in &frames {
        assert_eq!(frame["scope"], "user");
        assert_eq!(frame["hub"], "shared");
        assert_eq!(frame["channel_id"], "remote-channel");
        assert_eq!(frame["committed"], true);
    }
    assert_eq!(
        frames[0]["code"],
        frames[1]["settings"]["channels"][0]["pairing_code"]
    );
    assert!(frames[1].get("code").is_none());
    assert_eq!(
        f.snapshot()["settings"]["channels"][0]["status"],
        "pairing_pending"
    );
    let code = db
        .query(
            "SELECT code FROM hub_pairing_codes WHERE consumed_ms IS NULL",
            &[],
        )
        .unwrap()[0]["code"]
        .clone();
    // The plugin redeems on the remote Hub, outside the daemon's action path.
    rpc(
        port,
        "human_channels_test",
        json!({"plugin_id":"remote-channel","user_config":{"address":format!("redeem:{}", code.as_str().unwrap())}}),
    );
    wait(|| {
        db.query(
            "SELECT code FROM hub_pairing_codes WHERE consumed_ms IS NULL",
            &[],
        )
        .unwrap()
        .is_empty()
    });
    wait(|| f.snapshot()["settings"]["channels"][0]["status"] == "ready");
    let as_peer = |op, params: Value| -> Value {
        ureq::post(&format!("http://127.0.0.1:{port}/v1/rpc"))
            .timeout(std::time::Duration::from_secs(5))
            .set("X-Cito-User", "bob")
            .send_json(json!({"op":op,"params":params}))
            .unwrap()
            .into_json()
            .unwrap()
    };
    let peer_setup = as_peer(
        "human_channels_configure",
        json!({"plugin_id":"remote-channel","enabled":true,"user_config":{"address":"peer-room"}}),
    );
    assert_eq!(peer_setup["ok"], true);
    assert_eq!(peer_setup["result"]["channels"][0]["status"], "ready");
    let personal = || {
        db.query("SELECT principal_id, enabled, user_config_json, binding_generation FROM hub_human_channels ORDER BY principal_id", &[]).unwrap()
    };
    let before_clear = personal();
    assert_eq!(before_clear.len(), 2);
    let reset =
        json!({"op":"disconnect_human_channel","scope":"hub","reset_hub":true,"reset_user":false});
    let save = |credential| json!({"op":"save_hub_service","scope":"hub","values":{"credential":credential}});
    let stale_clear = capture(reset.clone());
    let stale_save = capture(save("unexpected:saved"));
    // Rotate only the secret: public service identity stays the same, but the reviewed generation must fail.
    f.action_ok(capture(save("initial:rotated")));
    let services = || {
        db.query(
            "SELECT config_json,config_generation FROM hub_plugin_services",
            &[],
        )
        .unwrap()
    };
    let before_stale = services();
    let mut wrong_identity = capture(save("unexpected:saved"));
    wrong_identity["expected_service_identity"] = json!("different");
    for stale in [stale_clear, stale_save, wrong_identity] {
        let (status, denied) = f.action(stale);
        assert_eq!(status, 409, "{denied}");
        assert_eq!(denied["error_code"], "CHANNEL_AUTHORITY_MISMATCH");
        assert_eq!(denied["committed"], false);
        assert_eq!(services(), before_stale);
        assert_eq!(personal(), before_clear);
    }
    let cleared = f.action_ok(capture(reset));
    assert_eq!(cleared["channels"][0]["hub_ready"], false);
    assert_eq!(
        as_peer("human_channels_list", json!({}))["result"]["channels"][0]["hub_ready"],
        false
    );
    assert_eq!(personal(), before_clear);
    assert_eq!(
        f.action_ok(capture(save("initial:restored")))["channels"][0]["status"],
        "ready"
    );
    assert_eq!(
        as_peer("human_channels_list", json!({}))["result"]["channels"][0]["status"],
        "ready"
    );
    assert_eq!(personal(), before_clear);
    assert_eq!(
        f.action_ok(json!({"op":"channel_test","hub":"shared","channel_id":"remote-channel"}))
            ["ok"],
        true
    );
    assert_eq!(
        as_peer("human_channels_test", json!({"plugin_id":"remote-channel"}))["result"]["ok"],
        true
    );
    let delivered_tests: Vec<Value> = fs::read_to_string(plugin.join("frames.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .filter(|frame: &Value| {
            frame["op"] == "test" && frame["hub_config"]["credential"] == "initial:restored"
        })
        .collect();
    assert_eq!(delivered_tests.len(), 2, "{delivered_tests:?}");
    assert_eq!(delivered_tests[0]["user_config"]["address"], "paired-room");
    assert_eq!(delivered_tests[1]["user_config"]["address"], "peer-room");
    let legacy = f.action_ok(capture(
        json!({"op":"disconnect_human_channel","reset_hub":true}),
    ));
    assert_eq!(legacy["channels"][0]["status"], "not_configured");
    assert_eq!(personal()[0]["user_config_json"], "{}");
    assert_eq!(personal()[1], before_clear[1]);
}
#[test]
fn same_name_oidc_switch_fences_in_flight_pair_test_and_save_but_keeps_the_service() {
    use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
    use std::os::unix::fs::PermissionsExt;

    let host = Fixture::new(json!({}));
    let issuer = renewable_oidc_issuer(&host);
    let plugin = host.state.join("hub/plugins/channel");
    fs::create_dir_all(&plugin).unwrap();
    fs::write(plugin.join("plugin.json"), json!({"id":"channel","kind":"human-channel","displayName":"Channel",
        "command":["python3",root().join("crates/cito-native/tests/hub/channel.py")],"pairing":{"supported":true},
        "fields":[{"key":"credential","scope":"hub","type":"secret","required":true},
                  {"key":"address","scope":"user","type":"string","required":true}]}).to_string()).unwrap();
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
            host.state.join("hub").to_str().unwrap(),
            "--auth",
            "oidc",
            "--issuer",
            &issuer,
            "--client-id",
            "client",
        ],
        &[(
            "CITO_OIDC_ADMIN_USERS",
            "channel_pair,channel_test,channel_save",
        )],
    );
    wait(|| {
        assert!(!host.exited(server), "{}", host.output(server, true));
        try_http(hub_port, "/health", None)
            .is_ok_and(|(status, health)| status == 200 && health["oidc"]["issuer"] == issuer)
    });
    let hub = host.db("hub/hub.sqlite");
    let proxy = port();
    host.inventory_proxy(proxy, hub_port);
    let key =
        EncodingKey::from_rsa_pem(include_bytes!("../../hub/fixtures/rsa-private.pem")).unwrap();
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("fixture".into());
    for op in ["channel_pair", "channel_test", "channel_save"] {
        let endpoint = format!("http://127.0.0.1:{proxy}");
        let mut f = Fixture::new(json!({"hubs":{"work":{"url":endpoint,
            "authMode":"oidc","issuer":issuer,"clientId":"client","redirectPort":0,"autoListen":false}},"default_hub":"local"}));
        // Both the daemon and the standalone Hub verify this first identity
        // against the same signing key as the interactive replacement login.
        let now = cito_native::plugins::now_ms() / 1000;
        let token = encode(&header, &json!({"iss":issuer,"sub":op,"aud":"client","iat":now,"exp":now+600,"preferred_username":"alice"}), &key).unwrap();
        let old = format!("oidc:{issuer}|{op}");
        let cache = f.state.join("oidc-token-work.json");
        fs::write(&cache, json!({"id_token":token,"issuer":issuer,"client_id":"client","hub_endpoint":endpoint,"expires_at":now+600,
            "verified_user":"alice","verified_principal_id":old,"token_sha256":cito_native::core::identity::hash(&token)}).to_string()).unwrap();
        fs::set_permissions(cache, fs::Permissions::from_mode(0o600)).unwrap();
        let browser = f.dir.join("browser");
        script(&browser, "#!/usr/bin/env python3\nimport sys, urllib.parse as u, urllib.request as r\np=u.parse_qs(u.urlparse(sys.argv[1]).query)\nassert p['prompt']==['select_account']\nr.urlopen(p['redirect_uri'][0]+'?'+u.urlencode({'state':p['state'][0], 'code':p['nonce'][0]}), timeout=5).read()\n");
        f.env
            .insert("CITO_BROWSER_BIN".into(), browser.display().to_string());
        f.recording_daemon();
        let authenticated = |subject: &str| {
            f.snapshot()["hubs"].as_array().unwrap().iter().any(|h| {
                h["name"] == "work"
                    && h["user"] == "alice"
                    && h["principal_id"] == subject
                    && h["capabilities"]["auth_valid"] == true
            })
        };
        wait(|| authenticated(&old));
        f.action_ok(json!({"op":"save_hub_service","hub":"work","channel_id":"channel","values":{"credential":"saved"}}));
        let probe = || {
            f.action_ok(json!({"op":"channel_test","hub":"work","channel_id":"channel","values":{"address":"probe"}}))
        };
        let pid = probe()["pid"].clone();
        assert!(pid.is_number());
        // Gate the real post-commit inventory, not the action's schema lookup.
        assert_eq!(
            http(
                proxy,
                "/gate",
                Some(&json!({"name":op,"token":token,"configured":op == "channel_save"}))
            )
            .0,
            200
        );
        let mut action = json!({"op":op,"hub":"work","channel_id":"channel","request_id":op});
        if op == "channel_save" {
            action["values"] = json!({"address":"old-room"});
        }
        let (status, result) = std::thread::scope(|scope| {
            let daemon = f.daemon_client();
            let pending = scope.spawn(move || daemon.http("/ui", &action));
            wait(|| http(proxy, "/status", None).1["waiting"] == json!([op]));
            assert!(!pending.is_finished());
            let switched =
                f.action_ok(json!({"op":"hub_action","action":"switch_account","hub":"work"}));
            assert_eq!(switched["user"], "alice");
            pending.join().unwrap()
        });
        assert_eq!(status, 200, "{result}");
        assert_eq!(result["committed"], true, "{result}");
        assert_eq!(result["authority_changed"], true, "{result}");
        wait(|| authenticated(&format!("oidc:{issuer}|shared")));
        f.action_ok(json!({"op":"open_settings","hub":"work"}));
        assert_eq!(probe()["pid"], pid);
        assert_eq!(http(proxy, &format!("/release/{op}"), None).0, 200);
        wait(|| {
            http(proxy, "/status", None).1["completed"]
                .as_array()
                .unwrap()
                .contains(&json!(op))
        });
        wait(|| ui_frames(&f).iter().any(|frame| frame["request_id"] == op));
        let frames: Vec<_> = ui_frames(&f)
            .into_iter()
            .filter(|frame| frame["request_id"] == op)
            .collect();
        assert_eq!(frames.len(), 1, "{frames:?}");
        assert_eq!(frames[0]["op"], "settings");
        assert_eq!(frames[0]["hub"], "work");
        assert_eq!(frames[0]["action"], op);
        assert_eq!(frames[0]["committed"], true);
        assert_eq!(frames[0]["authority_changed"], true);
        assert!(frames[0].get("settings").is_none());
        assert!(frames[0].get("code").is_none());
        assert!(frames[0].get("detail").is_none());
        let current = f.snapshot()["settings"]["channels"][0].clone();
        assert_eq!(current["status"], "hub_ready", "{current}");
        assert_eq!(current["configured"], false);
        match op {
            "channel_pair" => {
                let code = hub.query("SELECT code FROM hub_pairing_codes WHERE principal_id=? AND consumed_ms IS NULL", &[json!(old)]).unwrap();
                assert_eq!(code[0]["code"], result["code"]);
                assert!(!current
                    .to_string()
                    .contains(result["code"].as_str().unwrap()));
            }
            "channel_test" => assert_eq!(result["pid"], pid),
            _ => {
                let rows = hub.query("SELECT principal_id FROM hub_human_channels WHERE json_extract(user_config_json,'$.address')='old-room'", &[]).unwrap();
                assert_eq!(rows, [json!({"principal_id":old})]);
                assert!(!current.to_string().contains("old-room"));
            }
        }
    }
}

#[test]
fn selected_remote_channel_refresh_is_nonblocking_and_recovers_invalidated_slots() {
    let host = Fixture::new(json!({}));
    let plugin = host.state.join("hub/plugins/remote-channel");
    fs::create_dir_all(&plugin).unwrap();
    fs::write(plugin.join("plugin.json"), json!({"id":"remote-channel","kind":"human-channel","displayName":"Remote channel","scope":"hub",
        "command":["python3",root().join("crates/cito-native/tests/hub/channel.py")],
        "fields":[{"key":"credential","scope":"hub","type":"secret","required":true},{"key":"address","scope":"user","type":"string","required":true}]}).to_string()).unwrap();
    let (_, hub_port) = host.hub();
    let proxy_port = port();
    let f = Fixture::new(
        json!({"hubs":{"local":{"url":"local://"},"shared":{"url":format!("http://127.0.0.1:{proxy_port}"),"user":"alice"}},"default_hub":"local"}),
    );
    f.inventory_proxy(proxy_port, hub_port);
    f.recording_daemon();
    assert_eq!(f.action(json!({"op":"channel_save","hub":"shared","channel_id":"remote-channel","enabled":true,"values":{"credential":"saved","address":"room"}})).1["channels"][0]["status"], "ready");
    f.action_ok(json!({"op":"open_settings","hub":"shared"}));
    let hub_db = host.db("hub/hub.sqlite");
    let current_channel = || f.snapshot()["settings"]["channels"][0].clone();
    wait(|| current_channel()["status"] == "ready");
    hub_db
        .execute(
            "UPDATE hub_plugin_services SET service_state_json=? WHERE plugin_id='remote-channel'",
            &[json!(
                json!({"poll_error":"HTTP 409: another getUpdates request"}).to_string()
            )],
        )
        .unwrap();
    wait(|| current_channel()["warning"] == true);
    assert!(current_channel()["detail"]
        .as_str()
        .unwrap()
        .contains("409"));
    hub_db.execute("UPDATE hub_plugin_services SET service_state_json='{}' WHERE plugin_id='remote-channel'", &[]).unwrap();
    wait(|| current_channel()["warning"] == false);
    hub_db.execute("INSERT INTO hub_channel_deliveries(plugin_id,principal_id,signal_id,seq,status,delivered_ms,last_error) VALUES('remote-channel','none#alice','unknown-effect',1,'effect_unknown',CAST(strftime('%s','now') AS INTEGER)*1000,'Response lost')", &[]).unwrap();
    wait(|| current_channel()["warning"] == true);
    assert!(current_channel()["detail"]
        .as_str()
        .unwrap()
        .contains("outcome unknown"));
    hub_db.execute("UPDATE hub_channel_deliveries SET status='delivered',last_error=NULL WHERE signal_id='unknown-effect'", &[]).unwrap();
    wait(|| current_channel()["warning"] == false);
    let query = "  remote-mac-42  ";
    let (status, response) = f.action(
        json!({"op":"query_directory","mode":"activity","query":query,"request_id":"padded-query"}),
    );
    assert_eq!(status, 200);
    assert_eq!(response["query"], query);
    assert_eq!(response["request_id"], "padded-query");
    let gate = |name: &str, user: &str, token: &str, configured: bool| {
        assert_eq!(
            http(
                proxy_port,
                "/gate",
                Some(&json!({"name":name,"user":user,"token":token,"configured":configured}))
            )
            .0,
            200
        );
    };
    let seen = |name: &str| {
        http(proxy_port, "/status", None).1["started"]
            .as_array()
            .is_some_and(|names| names.contains(&json!(name)))
    };
    let release =
        |name: &str| assert_eq!(http(proxy_port, &format!("/release/{name}"), None).0, 200);
    gate("alice-old", "alice", "rotated-credential", true);
    gate("bob-current", "bob", "rotated-credential", false);
    gate("bob-periodic", "bob", "rotated-credential", false);
    let mut config: Value = read_json(&f.config);
    config["hubs"]["shared"]["authMode"] = json!("token");
    config["hubs"]["shared"]["token"] = json!("rotated-credential");
    fs::write(&f.config, config.to_string()).unwrap();
    wait(|| seen("alice-old"));
    // The server has accepted the RPC and holds its response until explicit release.
    let local = |path: &str| -> Value {
        ureq::get(&format!("http://127.0.0.1:{}{path}", f.port))
            .timeout(std::time::Duration::from_millis(750))
            .call()
            .unwrap()
            .into_json()
            .unwrap()
    };
    assert_eq!(local("/health")["ok"], true);
    let client = f.daemon_client();
    let opened: Value = client
        .post("/ui")
        .timeout(std::time::Duration::from_millis(750))
        .send_json(json!({"op":"open_settings","hub":"shared"}))
        .unwrap()
        .into_json()
        .unwrap();
    assert_eq!(opened["ok"], true);
    assert_eq!(
        http(proxy_port, "/status", None).1["waiting"],
        json!(["alice-old"]),
        "open_settings must share the held inventory request"
    );
    assert_eq!(local("/health")["ok"], true);
    let snapshot: Value = client
        .post("/ui")
        .timeout(std::time::Duration::from_millis(750))
        .send_json(json!({"op":"get_snapshot"}))
        .unwrap()
        .into_json()
        .unwrap();
    assert_eq!(snapshot["settings"]["settings_hub"], "shared");
    // Switching from trusted-network to token auth creates a new authority,
    // even when the displayed username is unchanged. Its list is still held.
    assert_eq!(snapshot["settings"]["channels"], json!([]));
    assert_eq!(
        snapshot["settings"]["channel_inventory_status"],
        "unfetched"
    );
    assert!(snapshot["settings"]["channel_inventory_error"].is_null());
    // Replace the slot again while Alice's response is in flight. Bob must never
    // receive Alice's configured personal binding, including after its late reply.
    config["hubs"]["shared"]["user"] = json!("bob");
    fs::write(&f.config, config.to_string()).unwrap();
    wait(|| seen("bob-current"));
    assert_eq!(local("/health")["ok"], true);
    release("bob-current");
    wait(|| f.snapshot()["settings"]["channels"][0]["status"] == "hub_ready");
    release("alice-old");
    wait(|| {
        http(proxy_port, "/status", None).1["completed"]
            .as_array()
            .is_some_and(|ids| ids.contains(&json!("alice-old")))
    });
    let snapshot = f.snapshot();
    assert_eq!(snapshot["settings"]["channels"][0]["configured"], false);
    assert_eq!(snapshot["settings"]["channels"][0]["status"], "hub_ready");

    // A mutation queued behind an old inventory must await its own schema and
    // post-mutation inventory before acknowledging, without retaining service.
    // Exercise a real extra periodic response; it cannot consume a later profile's gates.
    wait(|| seen("bob-periodic"));
    release("bob-periodic");
    gate("save-inventory", "bob", "next-credential", false);
    gate("save-schema", "bob", "next-credential", false);
    gate("save-post", "bob", "next-credential", true);
    config["hubs"]["shared"]["token"] = json!("next-credential");
    fs::write(&f.config, config.to_string()).unwrap();
    wait(|| seen("save-inventory"));
    f.action_ok(json!({"op":"open_settings","hub":"local"}));
    std::thread::scope(|scope| {
        let saved = scope.spawn(|| {
            client.post("/ui")
                .timeout(std::time::Duration::from_secs(8))
                .send_json(json!({"op":"channel_save","hub":"shared","channel_id":"remote-channel","enabled":true,"values":{"address":"bob-room"}}))
                .map_err(|error|error.to_string())
                .and_then(|response| response.into_json::<Value>().map_err(|error|error.to_string()))
        });
        // A background mutation cannot change the explicit local selection.
        assert_eq!(local("/health")["ok"], true);
        assert!(!seen("save-schema"));
        release("save-inventory");
        wait(|| seen("save-schema"));
        assert_eq!(f.snapshot()["settings"]["settings_hub"], "local");
        // Only the dispatched mutation can now own this RPC. Restore the remote
        // selection while its schema is held, before checking the remaining flow.
        f.action_ok(json!({"op":"open_settings","hub":"shared"}));
        assert_eq!(
            local("/health")["ok"],
            true,
            "Schema lookup must release service"
        );
        release("save-schema");
        wait(|| seen("save-post"));
        assert!(
            !saved.is_finished(),
            "The acknowledgement must await post-mutation inventory"
        );
        assert_eq!(
            local("/health")["ok"],
            true,
            "Post-mutation inventory must release service"
        );
        assert_eq!(f.snapshot()["settings"]["channels"][0]["configured"], false);
        release("save-post");
        let result = saved.join().unwrap().unwrap();
        assert_eq!(result["channels"][0]["status"], "ready");
    });
    let snapshot = f.snapshot();
    assert_eq!(snapshot["settings"]["channels"][0]["status"], "ready");
    assert_eq!(snapshot["settings"]["channels"][0]["configured"], true);

    // Preserve a committed receipt under its original authority without applying
    // its personal inventory or UI completion to the replacement identity.
    gate("unpair-post", "bob", "next-credential", false);
    gate("replacement", "charlie", "replacement-credential", false);
    let channel = &snapshot["settings"]["channels"][0];
    let unpair = json!({"op":"channel_unpair","hub":"shared","channel_id":"remote-channel","request_id":"stale-unpair",
        "expected_authority":channel["channel_authority"],"expected_service_identity":channel["service_identity"]});
    std::thread::scope(|scope| {
        let request = unpair.clone();
        let client = &client;
        let changed = scope.spawn(move || {
            client
                .post("/ui")
                .timeout(std::time::Duration::from_secs(8))
                .send_json(request)
                .map_err(Box::new)
        });
        wait(|| seen("unpair-post"));
        config["hubs"]["shared"]["token"] = json!("replacement-credential");
        config["hubs"]["shared"]["user"] = json!("charlie");
        fs::write(&f.config, config.to_string()).unwrap();
        wait(|| seen("replacement"));
        let receipt: Value = changed.join().unwrap().unwrap().into_json().unwrap();
        assert_eq!(receipt["committed"], true);
        assert_eq!(receipt["authority_changed"], true);
        assert_eq!(receipt["hub"], "shared");
        assert_eq!(receipt["channel_id"], "remote-channel");
        assert!(receipt["maintenance_warning"]
            .as_str()
            .unwrap()
            .contains("authority changed"));
    });
    let receipt = || {
        ui_frames(&f)
            .into_iter()
            .find(|frame| frame["op"] == "settings" && frame["request_id"] == "stale-unpair")
    };
    wait(|| receipt().is_some());
    let receipt = receipt().unwrap();
    assert_eq!(
        receipt["target"],
        json!({"hub":"shared","channel_id":"remote-channel"})
    );
    assert_eq!(receipt["operation"], "channel_unpair");
    assert_eq!(receipt["committed"], true);
    assert_eq!(receipt["authority_changed"], true);
    assert!(receipt["receipt_authority"].is_null());
    assert_eq!(receipt["origin_authority"], unpair["expected_authority"]);
    assert!(receipt["settings"].is_null());
    assert!(receipt["error"].is_null());
    assert!(receipt["maintenance_warning"].is_string());
    assert_eq!(local("/health")["ok"], true);
    release("replacement");
    wait(|| f.snapshot()["settings"]["channels"][0]["status"] == "hub_ready");
    let before = hub_db
        .query(
            "SELECT * FROM hub_human_channels ORDER BY principal_id",
            &[],
        )
        .unwrap();
    let (status, denied) = f.action(unpair);
    assert_eq!(status, 409, "{denied}");
    assert_eq!(denied["error_code"], "CHANNEL_AUTHORITY_MISMATCH");
    assert_eq!(denied["committed"], false);
    assert_eq!(
        hub_db
            .query(
                "SELECT * FROM hub_human_channels ORDER BY principal_id",
                &[]
            )
            .unwrap(),
        before
    );
    release("unpair-post");
    wait(|| {
        http(proxy_port, "/status", None).1["completed"]
            .as_array()
            .is_some_and(|ids| ids.contains(&json!("unpair-post")))
    });
    assert_eq!(f.snapshot()["settings"]["channels"][0]["configured"], false);
    config["hubs"]["shared"]["enabled"] = json!(false);
    fs::write(&f.config, config.to_string()).unwrap();
    assert_eq!(
        f.action(json!({"op":"open_settings","hub":"shared"})).0,
        200,
        "Disabled hubs must remain configurable"
    );
}

#[test]
fn standalone_hub_rejects_explicit_invalid_admission_settings_before_open() {
    let f = Fixture::new(json!({}));
    let dir = f.dir.join("unopened");
    for (key, raw) in [
        ("CITO_AUTH_MODE", ""),
        ("CITO_AUTH_MODE", "  "),
        ("CITO_OIDC_REQUIRED_ROLE", ""),
        ("CITO_OIDC_REQUIRED_ROLE", " \t"),
        ("CITO_OIDC_REDIRECT_PORT", ""),
        ("CITO_OIDC_REDIRECT_PORT", "65536"),
    ] {
        let child = f.spawn(
            NATIVE,
            &[
                "hub",
                "--bind",
                "0.0.0.0",
                "--port",
                "0",
                "--data-dir",
                dir.to_str().unwrap(),
            ],
            &[
                ("CITO_AUTH_MODE", "oidc"),
                ("CITO_OIDC_ISSUER", "https://id.example.com"),
                ("CITO_OIDC_CLIENT_ID", "client"),
                (key, raw),
            ],
        );
        wait(|| f.exited(child) || f.output(child, true).contains("ready on"));
        assert!(f.exited(child), "unexpected startup with {key}");
        f.stop(child); // Reap the child and drain stderr before inspecting the diagnostic.
        assert!(
            f.output(child, true).contains(key),
            "{}",
            f.output(child, true)
        );
        assert!(!dir.exists());
    }
}

#[test]
fn telegram_restarts_resume_the_confirmed_hub_partition_across_sender_versions() {
    // Supply an independently built da9d3856 plugin at compile time for the
    // upgrade and rollback legs. Ordinary builds always exercise cold restart.
    let mut legs = vec![(TELEGRAM, TELEGRAM)];
    if let Some(old) = option_env!("CITO_TEST_TELEGRAM_V0320") {
        legs.extend([(old, TELEGRAM), (TELEGRAM, old)]);
    }
    for (producer, consumer) in legs {
        for (units, prefix) in [
            (4095, 1),
            (4096, 2),
            (4097, 1),
            (4097, 2),
            (8194, 1),
            (8194, 3),
        ] {
            let f = Fixture::new(json!({}));
            let api = root().join("crates/cito-native/tests/support/telegram-api.py");
            let server = f.spawn("python3", &[api.to_str().unwrap()], &[]);
            wait(|| !f.frames(server).is_empty());
            let endpoint = format!("http://127.0.0.1:{}", f.frames(server)[0]["port"]);
            let plugin = f.state.join("hub/plugins/telegram");
            fs::create_dir_all(&plugin).unwrap();
            let start = |binary: &str| {
                let mut manifest = read_json(root().join("plugins/telegram/plugin.json"));
                manifest["command"] = json!([binary]);
                manifest["fields"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"key":"apiBaseUrl","scope":"hub","type":"string"}));
                fs::write(plugin.join("plugin.json"), manifest.to_string()).unwrap();
                f.hub()
            };
            let (first, port) = start(producer);
            let db = f.db("hub/hub.sqlite");
            let chat = format!("reject-once:408:{prefix}");
            rpc(
                port,
                "human_channels_configure",
                json!({"plugin_id":"telegram","inbound_mode":"outbound_only",
                "hub_config":{"botToken":"123:test","apiBaseUrl":endpoint},"user_config":{"chatId":chat},"enabled":true}),
            );
            let target = db.query("SELECT key FROM hub_kv WHERE json_extract(CAST(value AS TEXT),'$.harness')='human'", &[]).unwrap()[0]["key"].clone();
            db.execute("CREATE TRIGGER hold_retry AFTER UPDATE OF status ON hub_channel_deliveries WHEN NEW.status='failed' BEGIN UPDATE hub_channel_deliveries SET next_retry_ms=9223372036854775807 WHERE rowid=NEW.rowid; END", &[]).unwrap();
            let title = if units == 8194 {
                format!("{}😀{}", "x".repeat(4088), "x".repeat(4097))
            } else {
                "x".repeat(units - 7)
            };
            let legacy = format!("Cito · {title}");
            assert_eq!(legacy.encode_utf16().count(), units);
            let body = format!(
                "{}😀🚀{}\n{}",
                "a".repeat(4091),
                "b".repeat(2100),
                "c".repeat(2300)
            );
            // A one-unit header tail and the separator leave exactly 4093
            // body units before a full blank slice, which owns no message ID.
            let markdown = if units == 4097 {
                body.replace('🚀', &format!("{}🚀", " ".repeat(4096)))
            } else {
                body.clone()
            };
            rpc(
                port,
                "js_publish",
                json!({"subject":format!("cito.signal.{}",target.as_str().unwrap()),
                "data":{"signal_id":"review","from":{"title":title,"listener_id":"alice-0123456789abcdef"},"message":format!("**{markdown}**")}}),
            );
            let row = || {
                db.query("SELECT status,last_error,attempts FROM hub_channel_deliveries WHERE signal_id='review'",&[]).unwrap().pop().unwrap_or(Value::Null)
            };
            let ids = || {
                db.query("SELECT external_msg_id FROM hub_channel_delivery_msgs WHERE signal_id='review' AND from_listener_id='alice-0123456789abcdef' ORDER BY rowid",&[]).unwrap()
            };
            wait(|| row()["status"] == "failed");
            assert!(row()["last_error"].as_str().unwrap().contains("408"));
            assert_eq!(ids().len(), prefix);
            f.stop(first);
            db.execute("DROP TRIGGER hold_retry", &[]).unwrap();
            db.execute("UPDATE hub_channel_deliveries SET next_retry_ms=0", &[])
                .unwrap();
            let (second, _) = start(consumer);
            wait(|| row()["status"] == "delivered");
            assert_eq!(row()["attempts"], 2);
            f.stop(second);
            let sends = fs::read_to_string(f.home.join("api-sends.jsonl"))
                .unwrap()
                .lines()
                .map(|s| serde_json::from_str::<Value>(s).unwrap())
                .collect::<Vec<_>>();
            let count = if units == 8194 { 5 } else { 4 };
            assert_eq!(sends.len(), count);
            assert_eq!(
                ids(),
                (1..=count)
                    .map(|i| json!({"external_msg_id":(100+i).to_string()}))
                    .collect::<Vec<_>>()
            );
            assert_eq!(
                fs::read_to_string(f.home.join("api-methods.jsonl"))
                    .unwrap()
                    .lines()
                    .filter(|l| *l == "\"sendMessage\"")
                    .count(),
                count + 1
            );
            let mut received = String::new();
            for (i, send) in sends.iter().enumerate() {
                let new = (if i < prefix { producer } else { consumer }) == TELEGRAM;
                let text = send["text"].as_str().unwrap();
                assert_eq!(send["chat_id"], chat);
                assert!(!text.trim().is_empty() && text.encode_utf16().count() <= 4096);
                let header = match (i, units, new) {
                    (0, _, true) => format!("{}…", "x".repeat(55)),
                    (1, 8194, true) => format!("{}… (cont. 2)", "x".repeat(55)),
                    (0, 8194, false) => format!("Cito · {}", "x".repeat(4088)),
                    (0, _, false) => legacy.chars().take(4096).collect(),
                    (1, 8194, false) => format!("😀{}", "x".repeat(4094)),
                    (2, 8194, false) => "xxx".into(),
                    (1, 4097, false) => "x".into(),
                    _ => String::new(),
                };
                let rest = text.strip_prefix(&header).unwrap();
                let mut expected = Vec::new();
                let length = header.encode_utf16().count();
                if length > 0 {
                    expected.push(json!({"type":"bold","offset":0,"length":length}));
                }
                let separator = (2usize.saturating_sub(received.len())).min(rest.len());
                if rest.len() > separator {
                    expected.push(json!({"type":"bold","offset":length+separator,"length":rest.encode_utf16().count()-separator}));
                }
                assert_eq!(send["entities"], json!(expected));
                if i == count - 2 {
                    assert!(rest.ends_with('\n'), "Must break at the eligible line");
                }
                received.push_str(rest);
            }
            assert_eq!(received, format!("\n\n{body}"));
        }
    }
}

#[test]
fn hub_settles_telegram_transport_loss_and_resumes_confirmed_prefixes() {
    let f = Fixture::new(json!({}));
    let api = root().join("crates/cito-native/tests/support/telegram-api.py");
    let server = f.spawn("python3", &[api.to_str().unwrap()], &[]);
    wait(|| !f.frames(server).is_empty());
    let endpoint = format!("http://127.0.0.1:{}", f.frames(server)[0]["port"]);
    let mut manifest = read_json(root().join("plugins/telegram/plugin.json"));
    // The relay passes worker stdout directly to the Hub. It can delay one
    // real Hub receipt until after the next delivery has entered worker stdin.
    let relay = f.dir.join("settlement-relay.py");
    script(
        &relay,
        r#"import json, os, pathlib, subprocess, sys
arm = pathlib.Path(os.environ['HOME']) / 'delay-settlement'
held = None
with subprocess.Popen([sys.argv[1]], stdin=subprocess.PIPE) as worker:
    with worker.stdin:
        for line in sys.stdin.buffer:
            op = json.loads(line)['op']
            if op == 'delivery_settled' and arm.exists():
                held = line
                arm.unlink()
                continue
            worker.stdin.write(line)
            if op == 'deliver' and held is not None:
                worker.stdin.write(held)
                held = None
            worker.stdin.flush()
            if op == 'shutdown':
                break
sys.exit(worker.returncode)
"#,
    );
    manifest["command"] = json!(["python3", relay, TELEGRAM]);
    manifest["fields"]
        .as_array_mut()
        .unwrap()
        .push(json!({"key":"apiBaseUrl","scope":"hub","type":"string"}));
    install_builtin_override(&f, "telegram", manifest);
    let sender = f.provider("delivered");
    let daemon = f.daemon(&[]);
    enroll(&f, sender.clone());
    let target = enroll(&f, human());
    f.action_ok(json!({"op":"human_inbox_update","ack_on_delivery":false}));
    f.action_ok(json!({"op":"save_hub_service","channel_id":"telegram","inbound_mode":"outbound_only","values":{"botToken":"123:test","apiBaseUrl":endpoint}}));
    let hub = f.db("hub.sqlite");
    let binding = || {
        hub.query("SELECT display_label,json_extract(user_config_json,'$.chatId') AS destination,json_extract(user_config_json,'$._external_chat_id') AS chat,json_extract(user_config_json,'$._external_user_id') AS user FROM hub_human_channels WHERE plugin_id='telegram'", &[]).unwrap()
    };
    f.action_ok(json!({"op":"channel_save","channel_id":"telegram","enabled":true,"values":{"chatId":" 00123 "}}));
    assert_eq!(
        binding(),
        [json!({"display_label":"Outbound only","destination":"00123","chat":null,"user":null})]
    );
    f.action_ok(json!({"op":"channel_save","channel_id":"telegram","enabled":true,"values":{"chatId":"uncertain"}}));
    assert_eq!(
        binding(),
        [
            json!({"display_label":"Outbound only","destination":"uncertain","chat":null,"user":null})
        ]
    );
    f.tool(
        "cito_send",
        json!({"to":target["listener_id"],"message":"Unknown send outcome"}),
        sender.clone(),
    );
    let count = || {
        fs::read_to_string(f.home.join("api-methods.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter(|line| *line == "\"sendMessage\"")
            .count()
    };
    wait(|| {
        assert!(
            count() <= 1,
            "Unknown send outcome repeated the external POST"
        );
        hub.query("SELECT status FROM hub_channel_deliveries", &[])
            .unwrap()
            .first()
            .is_some_and(|r| r["status"] == "effect_unknown")
    });
    let row = &hub.query("SELECT attempts,last_error,external_msg_id,acked_at_ms FROM hub_channel_deliveries JOIN hub_signals USING(signal_id)", &[]).unwrap()[0];
    assert_eq!(row["attempts"], 1);
    assert!(
        row["last_error"]
            .as_str()
            .unwrap()
            .contains("request failed"),
        "{row}"
    );
    assert!(row["external_msg_id"].is_null() && row["acked_at_ms"].is_null());
    assert_eq!(count(), 1);

    // Explicitly re-admit the same signal as a probe: this fake API dropped the
    // request. Only delivery_settled (not a business ack or a different key)
    // can have released the running plugin's unknown-effect snapshot.
    hub.execute(
        "UPDATE hub_channel_deliveries SET status='failed' WHERE status='effect_unknown'",
        &[],
    )
    .unwrap();
    // The fixture's separate SQLite connection does not notify the Hub worker.
    enroll(&f, sender.clone());
    wait(|| {
        hub.query("SELECT status,attempts FROM hub_channel_deliveries", &[])
            .unwrap()
            .iter()
            .any(|r| r["status"] == "effect_unknown" && r["attempts"] == 2)
    });
    assert_eq!(count(), 2);

    // The fixture explicitly rejects the second chunk with HTTP 408. The real
    // Hub retries from the prefix stored in hub_channel_delivery_msgs.
    f.action_ok(json!({"op":"channel_save","channel_id":"telegram","enabled":true,"values":{"chatId":"partial"}}));
    // Then lose the terminal transaction after Telegram accepted the suffix.
    hub.execute("CREATE TRIGGER reject_terminal BEFORE UPDATE OF status ON hub_channel_deliveries WHEN NEW.status='delivered' BEGIN SELECT RAISE(ABORT,'test terminal rollback'); END", &[]).unwrap();
    let body = format!("{}{}", "a".repeat(4000), "😀".repeat(300));
    f.tool(
        "cito_send",
        json!({"to":target["listener_id"],"message":body}),
        sender.clone(),
    );
    wait(|| f.output(daemon, true).contains("test terminal rollback"));
    assert_eq!(
        hub.query("SELECT external_msg_id FROM hub_channel_delivery_msgs", &[])
            .unwrap()
            .len(),
        1
    );
    hub.transaction(|db| {
        db.execute("DROP TRIGGER reject_terminal", &[])?;
        db.execute(
            "UPDATE hub_channel_deliveries SET delivered_ms=0 WHERE status='in_flight'",
            &[],
        )?;
        Ok(())
    })
    .unwrap();
    enroll(&f, sender.clone());
    wait(|| {
        hub.query(
            "SELECT attempts FROM hub_channel_deliveries WHERE status='delivered'",
            &[],
        )
        .unwrap()
        .iter()
        .any(|row| row["attempts"] == 2)
    });
    let sends: Vec<Value> = fs::read_to_string(f.home.join("api-sends.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|send| send["chat_id"] == "partial")
        .collect();
    assert_eq!(sends.len(), 2);
    let text: String = sends
        .iter()
        .map(|send| {
            let text = send["text"].as_str().unwrap();
            assert!(text.encode_utf16().count() <= 4096);
            text
        })
        .collect();
    assert_eq!(text.split_once("\n\n").unwrap().1, body);
    assert_eq!(
        hub.query("SELECT external_msg_id FROM hub_channel_delivery_msgs", &[])
            .unwrap()
            .len(),
        2
    );

    let deliver = |body: &str| {
        let receipt = f.tool(
            "cito_send",
            json!({"to":target["listener_id"],"message":body}),
            sender.clone(),
        );
        json!(receipt["signal_id"]
            .as_str()
            .unwrap()
            .rsplit(':')
            .next()
            .unwrap())
    };
    let row = |id: &Value| {
        hub.query(
            "SELECT * FROM hub_channel_deliveries WHERE signal_id=?",
            std::slice::from_ref(id),
        )
        .unwrap()
        .into_iter()
        .next()
        .unwrap_or(Value::Null)
    };
    let confirmed_ids = |id: &Value| {
        hub.query("SELECT external_msg_id FROM hub_channel_delivery_msgs WHERE signal_id=? ORDER BY rowid", std::slice::from_ref(id)).unwrap()
    };
    // A bare HTTP error is not a Telegram rejection and must not authorize
    // an entity fallback or a Hub retry. A sibling proves the worker moves on.
    for status in [400, 408] {
        let start = count();
        let chat = format!("bare-{status}");
        f.action_ok(json!({"op":"channel_save","channel_id":"telegram","enabled":true,"values":{"chatId":chat}}));
        let uncertain = deliver("**No matching Telegram rejection**");
        wait(|| row(&uncertain)["status"] == "effect_unknown");
        assert_eq!(row(&uncertain)["attempts"], 1);
        assert!(row(&uncertain)["last_error"]
            .as_str()
            .unwrap()
            .contains(&format!("HTTP {status}")));
        assert!(confirmed_ids(&uncertain).is_empty());
        f.action_ok(json!({"op":"channel_save","channel_id":"telegram","enabled":true,"values":{"chatId":"sibling"}}));
        let sibling = deliver("Accepted after the uncertain outcome");
        wait(|| row(&sibling)["status"] == "delivered");
        assert_eq!(row(&uncertain)["status"], "effect_unknown");
        assert_eq!(count(), start + 2, "Bare HTTP {status} repeated a POST");
    }
    for (case, a_body, chunks) in [("single", "One chunk", 1), ("multi", body.as_str(), 2)] {
        f.action_ok(json!({"op":"channel_save","channel_id":"telegram","enabled":true,"values":{"chatId":case}}));
        let start = count();
        let error = format!("test {case} commit rollback");
        hub.execute(&format!("CREATE TRIGGER reject_terminal BEFORE UPDATE OF status ON hub_channel_deliveries WHEN NEW.status='delivered' BEGIN SELECT RAISE(ABORT,'{error}'); END"), &[]).unwrap();
        let a = deliver(a_body);
        wait(|| f.output(daemon, true).contains(&error));
        assert_eq!(row(&a)["status"], "in_flight");
        let prefix = confirmed_ids(&a);
        assert_eq!(prefix.len(), chunks - 1);
        hub.execute("DROP TRIGGER reject_terminal", &[]).unwrap();
        let b = deliver("Sibling notification");
        wait(|| row(&b)["status"] == "delivered");
        assert_eq!(count(), start + chunks + 1);
        hub.execute(
            "UPDATE hub_channel_deliveries SET delivered_ms=0 WHERE signal_id=?",
            std::slice::from_ref(&a),
        )
        .unwrap();
        enroll(&f, sender.clone());
        wait(|| row(&a)["status"] == "effect_unknown");
        assert_eq!(
            count(),
            start + chunks + 1,
            "{case}: duplicate external POST"
        );
        assert_eq!(confirmed_ids(&a), prefix);
        assert_eq!(row(&b)["status"], "delivered");
        assert_eq!(row(&b)["attempts"], 1);
        assert_eq!(confirmed_ids(&b).len(), 1);
    }

    // Freeze the confirmed retry until a sibling has settled. Unlike expired
    // reservations, these really must resume the missing suffix by HTTP.
    hub.execute("CREATE TRIGGER defer_confirmed_retry AFTER UPDATE OF status ON hub_channel_deliveries WHEN NEW.status='failed' BEGIN UPDATE hub_channel_deliveries SET next_retry_ms=9223372036854775807 WHERE rowid=NEW.rowid; END", &[]).unwrap();
    for status in [429, 503] {
        let chat = format!("reject-once:{status}");
        f.action_ok(json!({"op":"channel_save","channel_id":"telegram","enabled":true,"values":{"chatId":chat}}));
        let start = count();
        let a = deliver(&body);
        wait(|| row(&a)["status"] == "failed");
        assert!(row(&a)["last_error"]
            .as_str()
            .unwrap()
            .contains(&format!("HTTP {status}")));
        let prefix = confirmed_ids(&a);
        assert_eq!(prefix.len(), 1);
        let b = deliver("Sibling after confirmed rejection");
        wait(|| row(&b)["status"] == "delivered");
        assert_eq!(count(), start + 3);
        hub.execute(
            "UPDATE hub_channel_deliveries SET next_retry_ms=0 WHERE signal_id=?",
            std::slice::from_ref(&a),
        )
        .unwrap();
        enroll(&f, sender.clone());
        wait(|| row(&a)["status"] == "delivered");
        assert_eq!(row(&a)["attempts"], 2);
        let ids = confirmed_ids(&a);
        assert_eq!(ids.len(), 2);
        assert!(ids.starts_with(&prefix));
        assert_eq!(
            count(),
            start + 4,
            "HTTP {status}: only the suffix should retry"
        );
    }

    f.action_ok(json!({"op":"channel_save","channel_id":"telegram","enabled":true,"values":{"chatId":"late-receipt"}}));
    let arm = f.home.join("delay-settlement");
    fs::write(&arm, "").unwrap();
    let start = count();
    let id = deliver("Hold the first settlement receipt");
    wait(|| row(&id)["status"] == "delivered" && !arm.exists());
    let first = row(&id)["reservation_id"].clone();
    // Restore the prior in-flight ledger image while its receipt is still in
    // transit. The next report uses a new ID; the relay then delivers the old receipt.
    hub.transaction(|db| {
        db.execute("CREATE TRIGGER reject_terminal BEFORE UPDATE OF status ON hub_channel_deliveries WHEN NEW.status='delivered' BEGIN SELECT RAISE(ABORT,'test late receipt rollback'); END", &[])?;
        db.execute("UPDATE hub_channel_deliveries SET status='in_flight',delivered_ms=0 WHERE signal_id=?", std::slice::from_ref(&id))?;
        Ok(())
    }).unwrap();
    enroll(&f, sender.clone());
    wait(|| {
        f.output(daemon, true)
            .contains("test late receipt rollback")
    });
    assert_ne!(row(&id)["reservation_id"], first);
    hub.transaction(|db| {
        db.execute("DROP TRIGGER reject_terminal", &[])?;
        db.execute(
            "UPDATE hub_channel_deliveries SET delivered_ms=0 WHERE signal_id=?",
            std::slice::from_ref(&id),
        )?;
        Ok(())
    })
    .unwrap();
    enroll(&f, sender);
    wait(|| row(&id)["status"] == "delivered");
    assert_eq!(
        count(),
        start + 1,
        "late settlement must not cause a duplicate POST"
    );
}

#[test]
fn telegram_retries_startup_identity_after_successful_primary_polling() {
    let f = Fixture::new(json!({}));
    let api = root().join("crates/cito-native/tests/support/telegram-api.py");
    let server = f.spawn("python3", &[api.to_str().unwrap()], &[]);
    wait(|| !f.frames(server).is_empty());
    let endpoint = format!("http://127.0.0.1:{}", f.frames(server)[0]["port"]);
    let plugin = f.spawn(TELEGRAM, &[], &[]);
    f.send(plugin, json!({"op":"configure","hub_config":{"apiBaseUrl":endpoint,"botToken":"verify-once:fixture-secret"}}));
    wait(|| {
        f.frames_for(plugin, "health")
            .any(|frame| frame["error"].is_null())
    });
    f.send(
        plugin,
        json!({"op":"pair_ack","code":"cito-abcdefghij","ok":true}),
    );
    f.send(plugin, json!({"op":"reply_ack","update_id":"15","ok":true}));
    wait(|| {
        f.frames_for(plugin, "health")
            .any(|frame| frame["bot_username"] == "example_bot")
    });
    let methods = fs::read_to_string(f.home.join("api-methods.jsonl")).unwrap();
    assert_eq!(methods.matches("getMe").count(), 2, "{methods}");
    assert!(methods.contains("getUpdates"));
}

#[test]
fn telegram_rejects_unterminated_stdin_frames_at_eof() {
    let f = Fixture::new(json!({}));
    let (ok, out, err) = f.command(TELEGRAM, &[], r#"{"op":"test","req_id":"unterminated"}"#);
    assert!(ok);
    assert!(out.is_empty(), "{out}");
    assert!(err.contains("Plugin input closed before newline"), "{err}");
}

#[test]
fn telegram_approval_cards_follow_hub_settlement_without_creating_reply_routes() {
    let f = Fixture::new(json!({}));
    let queue = |updates: Value| {
        let next = f.home.join("api-updates.next");
        fs::write(&next, updates.to_string()).unwrap();
        fs::rename(next, f.home.join("api-updates.json")).unwrap();
    };
    queue(json!([]));
    let api = root().join("crates/cito-native/tests/support/telegram-api.py");
    let server = f.spawn("python3", &[api.to_str().unwrap()], &[]);
    wait(|| !f.frames(server).is_empty());
    let endpoint = format!("http://127.0.0.1:{}", f.frames(server)[0]["port"]);
    let plugin = f.state.join("hub/plugins/telegram");
    fs::create_dir_all(&plugin).unwrap();
    let mut manifest = read_json(root().join("plugins/telegram/plugin.json"));
    // Delay just one real Hub frame on its way to the real plugin. Everything
    // after that point, including permit request, receipt and Bot API, runs normally.
    let relay = r#"
import json, os, pathlib, subprocess, sys, time
home = pathlib.Path(os.environ['HOME'])
with subprocess.Popen(sys.argv[1:], stdin=subprocess.PIPE) as child:
    try:
        for line in sys.stdin.buffer:
            frame = json.loads(line)
            if frame['op'] == 'deliver_approval' and 'Queued before revocation' in frame['consequence']:
                (home / 'held-approval').write_text(frame['card_id'])
                until = time.monotonic() + 10
                while not (home / 'release-approval').exists() and time.monotonic() < until:
                    time.sleep(0.01)
            if frame['op'] == 'cursor_ack' and frame['ok'] and not (home / 'dropped-cursor-ack').exists():
                (home / 'dropped-cursor-ack').touch()
                continue
            child.stdin.write(line)
            child.stdin.flush()
            if frame['op'] == 'shutdown':
                break
    finally:
        child.stdin.close()
        child.wait(timeout=3)
"#;
    manifest["command"] = json!(["python3", "-c", relay, TELEGRAM]);
    manifest["fields"]
        .as_array_mut()
        .unwrap()
        .push(json!({"key":"apiBaseUrl","scope":"hub","type":"string"}));
    fs::write(plugin.join("plugin.json"), manifest.to_string()).unwrap();
    let (first_hub, port) = f.hub();
    let db = f.db("hub/hub.sqlite");
    let call = |op, args| rpc(port, op, args);
    call(
        "human_channels_configure",
        json!({"plugin_id":"telegram","inbound_mode":"primary",
        "hub_config":{"botToken":"approvals:test","apiBaseUrl":endpoint}}),
    );
    let code = call("human_channel_pair_start", json!({"plugin_id":"telegram"}))["code"].clone();
    let message = |n, text: &str| {
        json!({"update_id":n,"message":{
        "chat":{"id":9,"type":"private"},"from":{"id":9},"text":text}})
    };
    queue(json!([message(
        1,
        &format!("/start {}", code.as_str().unwrap())
    )]));
    let bindings = || {
        db.query("SELECT principal_id FROM hub_human_channels WHERE plugin_id='telegram' AND enabled=1 AND json_extract(user_config_json,'$._external_user_id')='9'", &[]).unwrap()
    };
    wait(|| !bindings().is_empty());
    let principal = bindings()[0]["principal_id"].as_str().unwrap().to_owned();
    let hub = format!("http://127.0.0.1:{port}");
    fs::write(
        &f.config,
        json!({"default_hub":"work","hubs":{"work":{"url":hub,"user":"local","autoListen":false}}})
            .to_string(),
    )
    .unwrap();
    f.daemon(&[]);
    f.action_ok(json!({"op":"set_human_device","hub":"work","attach":true}));
    let host = fs::read_to_string(f.state.join("host-id")).unwrap();
    let host = host.trim();
    let device = || call("device_control_get", json!({"host_id":host}));
    wait(|| device()["supports_remote_management"] == true);
    assert_eq!(device()["applied_revision"], 0);
    assert_eq!(f.rows("PRAGMA user_version"), [json!({"user_version":8})]);
    let activity = || {
        f.action_ok(json!({"op":"query_directory","mode":"activity","hub":"work","filter":"all"}))
    };
    let baseline = activity();
    assert_eq!(baseline["activity_bulk"]["version"], 1);
    assert_eq!(baseline["unread_count"], 0);
    let assert_not_activity = || {
        let current = activity();
        for key in [
            "unread_count",
            "activity",
            "activity_total",
            "activity_bulk",
        ] {
            assert_eq!(
                current[key], baseline[key],
                "{key}: approval leaked into Activity"
            );
        }
        assert!(f.rows("SELECT signal_id FROM local_signals").is_empty());
    };
    let register = |session: &str| {
        let id = cito_native::core::identity::listener_id(&principal, "agent", session);
        call(
            "kv_create",
            json!({"key":id,"data":{
            "listener_id":id,"principal_id":principal,"harness":"agent","session_id":session,
            "scope":"workspace","state":"ACTIVE","binding_generation":1,"channels":{
                "desk:agent":{"host_id":"desk","owner_token":"fixture-owner","state":"ACTIVE","listen_mode":"auto"}
            }}}),
        );
        id
    };
    let manager = register("manager");
    let target = register("worker");
    let caller = json!({"kind":"native","listener_id":manager,"host_id":"desk","owner_token":"fixture-owner"});
    call("management_policy", json!({"policy":"ask"}));
    let submit = |title: &str| {
        let receipt = call(
            "node_control",
            json!({"caller":caller,"idempotency_key":title,
            "command":{"kind":"node","action":"rename","listener_id":target,"title":title}}),
        );
        assert_eq!(receipt["decision_status"], "pending", "{receipt}");
        receipt["approval_id"].clone()
    };
    let settlement =
        |id: &Value| call("approvals", json!({"approval_id":id}))["settlement"].clone();
    let logs = |name: &str| -> Vec<Value> {
        fs::read_to_string(f.home.join(name))
            .unwrap_or_default()
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect()
    };
    let calls = || logs("api-approval-calls.jsonl");
    let await_card = |title: &str, prior_id: &Value| {
        let sent = || {
            calls().into_iter().find(|c| {
                c["method"] == "sendMessage"
                    && c["result"]["message_id"] != *prior_id
                    && c["body"]["text"]
                        .as_str()
                        .is_some_and(|s| s.starts_with("Approval requested\n") && s.contains(title))
            })
        };
        wait(|| sent().is_some());
        let sent = sent().unwrap();
        let buttons = &sent["body"]["reply_markup"]["inline_keyboard"][0];
        assert_eq!(
            buttons
                .as_array()
                .unwrap()
                .iter()
                .map(|b| b["text"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["Approve", "Trust Session", "Deny"]
        );
        assert!(buttons
            .as_array()
            .unwrap()
            .iter()
            .all(|b| b["callback_data"].as_str().unwrap().len() <= 64));
        sent
    };
    let card_state = |id: &Value| {
        db.query("SELECT sent,notified,external_message_ref,attempts,next_retry_ms FROM hub_approval_cards WHERE approval_id=? AND plugin_id='telegram'", std::slice::from_ref(id)).unwrap().pop().unwrap_or_default()
    };
    let card = |title: &str| {
        let id = submit(title);
        let sent = await_card(title, &Value::Null);
        wait(|| card_state(&id)["sent"] == 1);
        assert_eq!(
            card_state(&id)["external_message_ref"],
            sent["result"]["message_id"].to_string()
        );
        (id, sent)
    };
    let callback = |n, query: &str, sent: &Value, choice: usize| {
        json!({"update_id":n,"callback_query":{
         "id":query,"from":{"id":9},"message":{"message_id":sent["result"]["message_id"],
         "chat":{"id":9,"type":"private"}},"data":sent["body"]["reply_markup"]["inline_keyboard"][0][choice]["callback_data"]}})
    };
    let cursor = |n| {
        wait(|| {
            db.query("SELECT 1 FROM hub_plugin_services WHERE plugin_id='telegram' AND json_extract(service_state_json,'$.cursor')>=?", &[json!(n)]).unwrap().len() == 1
        })
    };
    let cleared = |sent: &Value, text: &str, status| {
        let edited = || {
            calls()
                .into_iter()
                .filter(|c| {
                    c["method"] == "editMessageText"
                        && c["body"]["message_id"] == sent["result"]["message_id"]
                })
                .collect::<Vec<_>>()
        };
        wait(|| !edited().is_empty());
        let edits = edited();
        assert_eq!(edits.len(), 1, "{edits:?}");
        let edit = &edits[0];
        assert_eq!(edit["status"], status);
        assert_eq!(edit["body"]["reply_markup"], json!({"inline_keyboard":[]}));
        assert!(
            edit["body"]["text"].as_str().unwrap().starts_with(text),
            "{edit}"
        );
    };
    let answered = |query: &str, status, text: &str| {
        let answers = || {
            calls()
                .into_iter()
                .filter(|c| {
                    c["method"] == "answerCallbackQuery" && c["body"]["callback_query_id"] == query
                })
                .collect::<Vec<_>>()
        };
        wait(|| !answers().is_empty());
        let answers = answers();
        assert_eq!(answers.len(), 1, "{answers:?}");
        assert_eq!(answers[0]["status"], status);
        assert!(answers[0]["body"]["text"].as_str().unwrap().contains(text));
    };

    let receipt = call(
        "host_control",
        json!({"caller":caller,"idempotency_key":"enable-auto-listen",
        "command":{"kind":"device","host_id":host,"action":"set_auto_listen","enabled":true}}),
    );
    assert_eq!(receipt["decision_status"], "pending", "{receipt}");
    let approved = receipt["approval_id"].clone();
    let consequence = "Turn automatic listening on";
    let revoked_card = await_card(consequence, &Value::Null);
    let projected = |key: &str| {
        f.snapshot()[key]
            .as_array()
            .into_iter()
            .flatten()
            .find(|entry| entry["hub"] == "work" && entry["settlement"]["approval_id"] == approved)
            .cloned()
    };
    wait(|| projected("pending_approvals").is_some());
    assert!(projected("recent_approvals").is_none());
    assert_eq!(device()["applied_revision"], 0);
    assert_not_activity();
    call(
        "human_channels_configure",
        json!({"plugin_id":"telegram","enabled":false}),
    );
    queue(json!([callback(2, "revoked-query", &revoked_card, 0)]));
    cursor(3);
    answered("revoked-query", 200, "Could not record");
    assert_eq!(settlement(&approved)["decision_status"], "pending");
    assert_eq!(device()["applied_revision"], 0);
    call(
        "human_channels_configure",
        json!({"plugin_id":"telegram","enabled":true}),
    );
    let approved_card = await_card(consequence, &revoked_card["result"]["message_id"]);
    let click = callback(4, "stale-query", &approved_card, 0);
    queue(json!([click, {"update_id":3,"callback_query":{"id":"broken","data":false}}, click]));
    cursor(5);
    assert_eq!(settlement(&approved)["execution_status"], "committed");
    answered("stale-query", 400, "Approved and applied");
    cleared(&approved_card, "Approval: Approved and applied", 200);
    let committed = settlement(&approved);
    let revision = committed["control_revision"].as_i64().unwrap();
    assert!(revision > 0);
    wait(|| device()["applied_revision"] == revision);
    let applied = device();
    assert_eq!(applied["desired_revision"], revision);
    assert_eq!(applied["reported_auto_listen"], true);
    assert_eq!(read_json(&f.config)["hubs"]["work"]["autoListen"], true);
    assert_eq!(f.rows("SELECT applied_revision,desired_revision FROM local_device_control WHERE desired_revision>0"), [json!({"applied_revision":revision,"desired_revision":revision})]);
    wait(|| projected("recent_approvals").is_some());
    assert_eq!(
        projected("recent_approvals").unwrap()["settlement"],
        committed
    );
    assert!(projected("pending_approvals").is_none());
    assert_not_activity();
    assert_eq!(f.rows("PRAGMA user_version"), [json!({"user_version":8})]);

    let (denied, denied_card) = card("Denied change");
    queue(json!([callback(5, "deny-query", &denied_card, 2), click]));
    cursor(6);
    answered("deny-query", 200, "Denied");
    cleared(&denied_card, "Approval: Denied", 200);
    assert_eq!(settlement(&denied)["decision_status"], "denied");
    answered("stale-query", 400, "Approved and applied");
    assert_eq!(
        db.query(
            "SELECT update_id FROM hub_approval_updates ORDER BY update_id",
            &[]
        )
        .unwrap(),
        [json!({"update_id":"4"}), json!({"update_id":"5"})]
    );

    // A second click with a new Telegram update ID is still an idempotent
    // receipt for the same decision, even when it presses a different button.
    queue(json!([callback(6, "duplicate-query", &denied_card, 0)]));
    cursor(7);
    answered("duplicate-query", 200, "Denied");
    assert_eq!(settlement(&denied)["decision_status"], "denied");

    let queued = submit("Queued before revocation");
    wait(|| f.home.join("held-approval").exists());
    call(
        "human_channels_configure",
        json!({"plugin_id":"telegram","enabled":false}),
    );
    fs::write(f.home.join("release-approval"), "").unwrap();
    // A control RPC fences consumption of the earlier frame by the same lane.
    call("human_channels_test", json!({"plugin_id":"telegram"}));
    assert_eq!(card_state(&queued)["sent"], 0);
    assert!(!calls().iter().any(|c| c["body"]["text"]
        .as_str()
        .is_some_and(|s| s.contains("Queued before revocation"))));
    call(
        "approval_decide",
        json!({"approval_id":queued,"decision":"deny"}),
    );
    call(
        "human_channels_configure",
        json!({"plugin_id":"telegram","enabled":true}),
    );

    let (expired, expired_card) = card("Expiry case");
    fs::write(
        f.home.join("api-preedited-message"),
        expired_card["result"]["message_id"].to_string(),
    )
    .unwrap();
    db.execute(
        "UPDATE hub_management_approvals SET expires_at_ms=0 WHERE approval_id=?",
        std::slice::from_ref(&expired),
    )
    .unwrap();
    call("human_channel_poll", json!({"plugin_id":"telegram"}));
    cleared(&expired_card, "Approval: Expired", 400);
    assert_eq!(settlement(&expired)["decision_status"], "expired");
    wait(|| card_state(&expired)["notified"] == 1);

    let reject_send = f.home.join("reject-sendMessage");
    fs::write(&reject_send, "").unwrap();
    let retry_id = submit("Retry delivery");
    let rejected = |method: &str| {
        calls()
            .iter()
            .any(|r| r["method"] == method && r["status"] == 503)
    };
    wait(|| rejected("sendMessage"));
    assert_eq!(card_state(&retry_id)["sent"], 0);
    assert!(card_state(&retry_id)["external_message_ref"].is_null());
    fs::remove_file(reject_send).unwrap();
    let retry_card = await_card("Retry delivery", &Value::Null);
    wait(|| card_state(&retry_id)["sent"] == 1);
    let reject_edit = f.home.join("reject-editMessageText");
    fs::write(&reject_edit, "").unwrap();
    call(
        "approval_decide",
        json!({"approval_id":retry_id,"decision":"deny"}),
    );
    wait(|| rejected("editMessageText"));
    call("human_channel_poll", json!({"plugin_id":"telegram"}));
    assert_eq!(card_state(&retry_id)["notified"], 0);
    fs::remove_file(reject_edit).unwrap();
    wait(|| card_state(&retry_id)["notified"] == 1);
    let edits: Vec<_> = calls()
        .into_iter()
        .filter(|r| {
            r["method"] == "editMessageText"
                && r["body"]["message_id"] == retry_card["result"]["message_id"]
        })
        .collect();
    assert_eq!(edits[0]["status"], 503);
    let success = edits.last().unwrap();
    assert_eq!(success["status"], 200);
    assert_eq!(
        success["body"]["reply_markup"],
        json!({"inline_keyboard":[]})
    );
    assert_eq!(success["body"], edits[0]["body"]);
    assert!(!f.output(first_hub, true).contains("approvals:test"));

    let (external, external_card) = card("External decision");
    let delivered = card_state(&external);
    assert_eq!(delivered["notified"], 0);
    queue(json!([]));
    f.stop(first_hub);
    let second_hub = f.hub_on(port);
    assert_eq!(card_state(&external), delivered);
    // This is the human management RPC (not a Telegram decision).
    assert_eq!(
        call(
            "approval_decide",
            json!({"approval_id":external,"decision":"deny"})
        )["decision_status"],
        "denied"
    );
    cleared(&external_card, "Approval: Denied", 200);
    wait(|| card_state(&external)["notified"] == 1);
    assert_eq!(
        calls()
            .iter()
            .filter(|c| c["method"] == "sendMessage" && c["body"] == external_card["body"])
            .count(),
        1
    );
    cleared(&expired_card, "Approval: Expired", 400);

    // Alerts Only never receives a Hub approval frame. The direct-plugin
    // contract (buttonless fallback if given a frame) is tested in its bin suite.
    call(
        "human_channels_configure",
        json!({"plugin_id":"telegram","enabled":true,"inbound_mode":"outbound_only"}),
    );
    let alert_only = submit("Alerts Only case");
    call("human_channel_poll", json!({"plugin_id":"telegram"}));
    assert_eq!(
        call(
            "approval_decide",
            json!({"approval_id":alert_only,"decision":"deny"})
        )["decision_status"],
        "denied"
    );
    assert!(db
        .query(
            "SELECT 1 FROM hub_approval_cards WHERE approval_id=?",
            &[alert_only]
        )
        .unwrap()
        .is_empty());
    assert!(!calls().iter().any(|c| c["body"]["text"]
        .as_str()
        .is_some_and(|text| text.contains("Alerts Only case"))));
    call(
        "human_channels_configure",
        json!({"plugin_id":"telegram","inbound_mode":"primary"}),
    );

    // Publish a regular delivery after re-enable, then put a newer approval card
    // in the same chat. Quotes of the card fail; recency still resolves the signal.
    let human_id = db
        .query(
            "SELECT key FROM hub_kv WHERE json_extract(CAST(value AS TEXT),'$.harness')='human'",
            &[],
        )
        .unwrap()[0]["key"]
        .as_str()
        .unwrap()
        .to_owned();
    call(
        "js_publish",
        json!({"subject":format!("cito.signal.{human_id}"),"data":{
        "signal_id":"return-address","from":{"listener_id":manager},"message":"Ordinary notification"}}),
    );
    wait(|| {
        db.query("SELECT 1 FROM hub_channel_deliveries WHERE signal_id='return-address' AND status='delivered'", &[]).unwrap().len() == 1
    });
    let (trusted, trusted_card) = card("Trusted change");
    let mut quote = message(7, "Quoted approval");
    quote["message"]["reply_to_message"] = trusted_card["result"].clone();
    queue(json!([
        callback(9, "trust-query", &trusted_card, 1),
        message(8, "Unquoted reply"),
        quote
    ]));
    cursor(10);
    answered("trust-query", 200, "session trusted");
    cleared(
        &trusted_card,
        "Approval: Approved and applied; session trusted",
        200,
    );
    assert_eq!(settlement(&trusted)["grant_status"], "granted");
    wait(|| {
        calls().iter().any(|c| {
            c["body"]["text"]
                .as_str()
                .is_some_and(|s| s.contains("Message reference expired"))
        })
    });
    assert_eq!(
        db.query(
            "SELECT signal_id FROM hub_channel_delivery_msgs WHERE plugin_id='telegram'",
            &[]
        )
        .unwrap(),
        [json!({"signal_id":"return-address"})]
    );
    assert_eq!(
        db.query(
            "SELECT COUNT(*) AS n FROM hub_signals WHERE subject=?",
            &[json!(format!("cito.signal.{manager}"))]
        )
        .unwrap(),
        [json!({"n":1})]
    );
    assert!(logs("api-polls.jsonl")
        .iter()
        .all(|p| p["allowed_updates"] == json!(["message", "callback_query"])));

    let grant = call("session_grants", json!({}))["grants"][0]["grant_id"].clone();
    call("session_grants", json!({"revoke_grant_id":grant}));
    let (rotated, old) = card("Service rotation");
    queue(json!([]));
    call(
        "human_channels_configure",
        json!({"plugin_id":"telegram","hub_config":{"botToken":"replacement:test","apiBaseUrl":endpoint}}),
    );
    let new = await_card("Service rotation", &old["result"]["message_id"]);
    queue(json!([
        callback(4, "prior-service", &old, 2),
        callback(5, "new-service", &new, 2)
    ]));
    cursor(6);
    answered("prior-service", 200, "Could not record");
    answered("new-service", 200, "Denied");
    cleared(&new, "Approval: Denied", 200);
    assert_eq!(settlement(&rotated)["decision_status"], "denied");
    assert_eq!(settlement(&denied)["decision_status"], "denied");
    assert_eq!(
        db.query("SELECT update_id FROM hub_approval_updates", &[])
            .unwrap(),
        [json!({"update_id":"5"})]
    );

    f.stop(second_hub);
    let recent = cito_native::plugins::now_ms() / 1000;
    let seen = (recent - 604_801) * 1000;
    db.execute("UPDATE hub_plugin_services SET service_state_json=json_set(service_state_json,'$.cursor',500,'$.reply_floor',500,'$.cursor_last_update_ms',?1) WHERE plugin_id='telegram'", &[json!(seen)]).unwrap();
    db.execute(
        "INSERT INTO hub_processed_replies VALUES('telegram','501',?1)",
        &[json!(cito_native::plugins::now_ms())],
    )
    .unwrap();
    db.execute("CREATE TRIGGER reject_rollover BEFORE UPDATE ON hub_plugin_services WHEN json_extract(NEW.service_state_json,'$.cursor_cutoff_ms') IS NOT NULL BEGIN SELECT RAISE(ABORT,'fixture rollover blocked'); END", &[]).unwrap();
    let mut new = message(10, "/start");
    new["message"]["date"] = json!(recent);
    let mut old = message(501, "Old generation");
    old["message"]["date"] = json!(seen / 1000);
    queue(json!([new, old]));
    let third_hub = f.hub_on(port);
    wait(|| {
        f.output(third_hub, true)
            .contains("fixture rollover blocked")
    });
    assert_eq!(db.query("SELECT json_extract(service_state_json,'$.cursor') AS cursor FROM hub_plugin_services WHERE plugin_id='telegram'", &[]).unwrap(), [json!({"cursor":500})]);
    assert_eq!(
        db.query(
            "SELECT update_id FROM hub_processed_replies WHERE plugin_id='telegram'",
            &[]
        )
        .unwrap(),
        [json!({"update_id":"501"})]
    );
    db.execute("DROP TRIGGER reject_rollover", &[]).unwrap();
    wait(|| f.home.join("dropped-cursor-ack").exists());
    wait(|| {
        db.query("SELECT json_extract(service_state_json,'$.cursor') AS cursor FROM hub_plugin_services WHERE plugin_id='telegram'", &[]).unwrap() == [json!({"cursor":11})]
    });
    assert!(db
        .query(
            "SELECT 1 FROM hub_processed_replies WHERE plugin_id='telegram' AND update_id='501'",
            &[]
        )
        .unwrap()
        .is_empty());
}

#[test]
fn external_delivery_settlement_marks_the_mac_read_only_when_enabled_and_successful() {
    let f = Fixture::new(json!({}));
    let meta = f.provider("delivered_unconfirmed");
    let channel = install_builtin_override(
        &f,
        "channel",
        json!({"id":"channel","kind":"human-channel","scope":"hub","displayName":"Fixture Channel",
        "supportsOutboundOnly":true,"command":["python3","./channel.py"],"fields":[
            {"key":"credential","scope":"hub","type":"secret","required":true},
            {"key":"address","scope":"user","type":"string","required":true}]}),
    );
    // Hold the terminal plugin response until the receiver has stored the unread signal.
    script(
        &channel.join("channel.py"),
        r#"import json, pathlib, sys, time
mode = None
for line in sys.stdin:
    frame = json.loads(line)
    if frame['op'] == 'configure':
        mode = frame['inbound_mode']
    elif frame['op'] == 'shutdown':
        break
    elif frame['op'] == 'deliver':
        sid = frame['signal']['signal_id']
        outcome = pathlib.Path(sid + '.outcome')
        deadline = time.monotonic() + 8
        while not outcome.exists() and time.monotonic() < deadline:
            time.sleep(0.01)
        ok = outcome.read_text() == mode
        print(json.dumps({'op': 'delivered', 'delivery_id': frame['delivery_id'],
                          'ok': ok, 'retryable': False, 'external_msg_id': sid}), flush=True)
"#,
    );
    f.daemon(&[]);
    enroll(&f, meta.clone());
    enroll(&f, human());
    assert_eq!(f.snapshot()["hubs"][0]["human_ack_on_delivery"], true);
    f.action_ok(json!({"op":"channel_save","channel_id":"channel","enabled":true,"values":{"credential":"test-only","address":"room"}}));
    let hub = f.db("hub.sqlite");
    let local = f.db("state.sqlite");
    for (mode, enabled, outcome, read) in [
        ("primary", true, "delivered", true),
        ("outbound_only", true, "delivered", true),
        ("outbound_only", true, "failed_permanent", false),
        ("outbound_only", false, "delivered", false),
    ] {
        if mode == "outbound_only" && read {
            f.action_ok(
                json!({"op":"save_hub_service","channel_id":"channel","inbound_mode":mode}),
            );
        }
        if !enabled {
            f.action_ok(json!({"op":"human_inbox_update","ack_on_delivery":false}));
        }
        let sent = f.tool(
            "cito_send",
            json!({"to":"@self","message":format!("{mode}: {enabled}, {outcome}")}),
            meta.clone(),
        );
        let id = sent["signal_id"]
            .as_str()
            .unwrap()
            .rsplit(':')
            .next()
            .unwrap();
        let ids = [json!(id)];
        let local_signal = || {
            local
                .query(
                    "SELECT acknowledged_at_ms FROM local_signals WHERE signal_id=?",
                    &ids,
                )
                .unwrap()
        };
        wait(|| {
            local_signal()
                .first()
                .is_some_and(|row| row["acknowledged_at_ms"].is_null())
        });
        let unread = f.snapshot()["unread_count"].as_u64().unwrap();
        assert!(unread > 0);
        let release = channel.join(format!("{id}.outcome"));
        let pending = release.with_extension("tmp");
        fs::write(&pending, if outcome == "delivered" { mode } else { "fail" }).unwrap();
        fs::rename(pending, release).unwrap();
        wait(|| {
            hub.query(
                "SELECT status FROM hub_channel_deliveries WHERE signal_id=?",
                &ids,
            )
            .unwrap()
            .first()
            .is_some_and(|row| row["status"] == outcome)
        });
        let hub_ack = &hub
            .query(
                "SELECT acked_at_ms FROM hub_signals WHERE signal_id=?",
                &ids,
            )
            .unwrap()[0]["acked_at_ms"];
        if read {
            assert!(hub_ack.as_i64().is_some_and(|ms| ms > 0));
            wait(|| local_signal()[0]["acknowledged_at_ms"] == *hub_ack);
            assert_eq!(f.snapshot()["unread_count"], unread - 1);
        } else {
            assert!(hub_ack.is_null());
            assert!(local_signal()[0]["acknowledged_at_ms"].is_null());
            assert_eq!(f.snapshot()["unread_count"], unread);
        }
    }
}

#[test]
fn human_desktop_replies_commit_publication_and_ack_atomically_then_reconcile_local_state() {
    let f = Fixture::new(json!({"hubs":{"work":{"url":"local://"}},"defaultHub":"work"}));
    let meta = f.provider("delivered_unconfirmed");
    let channel = channel_provider(
        &f,
        "channel",
        json!([{"key":"credential","scope":"hub","type":"secret","required":true},{"key":"address","scope":"user","type":"string","required":true}]),
    );
    f.recording_daemon();
    let target = enroll(&f, meta.clone());
    f.action_ok(json!({"op":"human_inbox_update","hub":"work","ack_on_delivery":false}));
    f.action_ok(json!({"op":"channel_save","hub":"work","channel_id":"channel","enabled":true,"values":{"credential":"test-only","address":"reply-test"}}));
    let hub = f.db("hub.sqlite");
    let channel_frames = || -> Vec<Value> {
        fs::read_to_string(channel.join("frames.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    };
    let ui_results = || -> Vec<Value> {
        ui_frames(&f)
            .into_iter()
            .filter(|frame| frame["op"] == "composer_result")
            .collect()
    };
    let source = || -> String {
        let sent = f.tool(
            "cito_send",
            json!({"hub":"work","to":"@self","message":"Approve this change?"}),
            meta.clone(),
        );
        let id = sent["signal_id"]
            .as_str()
            .unwrap()
            .rsplit(':')
            .next()
            .unwrap()
            .to_owned();
        wait(|| {
            !f.rows(&format!("SELECT signal_id FROM local_signals WHERE signal_id='{id}' AND acknowledged_at_ms IS NULL")).is_empty()
            && hub.query("SELECT signal_id FROM hub_channel_deliveries WHERE signal_id=? AND status='delivered'", &[json!(id)]).unwrap().len() == 1
        });
        id
    };
    let assert_unread = |id: &str| {
        assert!(f.rows(&format!(
            "SELECT acknowledged_at_ms FROM local_signals WHERE signal_id='{id}'"
        ))[0]["acknowledged_at_ms"]
            .is_null());
        assert!(hub
            .query(
                "SELECT acked_at_ms FROM hub_signals WHERE signal_id=?",
                &[json!(id)]
            )
            .unwrap()[0]["acked_at_ms"]
            .is_null());
    };
    let untouched = source();
    {
        let id = source();
        let results_before = ui_results().len();
        let result = {
            let action = json!({"op":"send_signal","request_id":id,"to":target["listener_id"],"message":"Approved","in_reply_to":format!("work:{id}")});
            let (status, result) = f.action(action);
            assert_eq!(status, 200, "{result}");
            wait(|| ui_results().len() == results_before + 1);
            assert_eq!(ui_results().last().unwrap()["ok"], true);
            assert!(ui_results().last().unwrap().get("warning").is_none());
            assert_eq!(ui_results().last().unwrap()["request_id"], id);
            result
        };
        assert!(result["signal_id"].as_str().unwrap().starts_with("work:"));
        let reply = result["signal_id"]
            .as_str()
            .unwrap()
            .rsplit(':')
            .next()
            .unwrap();
        wait(|| {
            !f.rows(&format!(
                "SELECT signal_id FROM local_signals WHERE signal_id='{reply}'"
            ))
            .is_empty()
        });
        let delivered = &f.rows(&format!(
            "SELECT message,in_reply_to FROM local_signals WHERE signal_id='{reply}'"
        ))[0];
        assert_eq!(delivered["message"], "Approved");
        assert_eq!(delivered["in_reply_to"], id);
        assert!(f.rows(&format!(
            "SELECT acknowledged_at_ms FROM local_signals WHERE signal_id='{id}'"
        ))[0]["acknowledged_at_ms"]
            .is_number());
        wait(|| {
            hub.query(
                "SELECT acked_at_ms FROM hub_signals WHERE signal_id=?",
                &[json!(id)],
            )
            .unwrap()[0]["acked_at_ms"]
                .is_number()
        });
        wait(|| {
            channel_frames()
                .iter()
                .any(|frame| frame["op"] == "on_acked" && frame["signal_ids"] == json!([id]))
        });
        let ack = channel_frames()
            .into_iter()
            .find(|frame| frame["op"] == "on_acked" && frame["signal_ids"] == json!([id]))
            .unwrap();
        assert_eq!(ack["principal_id"], "none#alice");
        let mut external = ack["external_msg_ids"].as_array().unwrap().clone();
        external.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        assert_eq!(
            external,
            json!([format!("{id}-1"), format!("{id}-2")])
                .as_array()
                .unwrap()
                .clone()
        );
        assert_unread(&untouched);
    }

    let retried = source();
    hub.execute("CREATE TRIGGER reject_ack BEFORE UPDATE OF acked_at_ms ON hub_signals BEGIN SELECT RAISE(ABORT,'injected ack failure'); END", &[]).unwrap();
    let before = hub
        .query("SELECT COUNT(*) AS n FROM hub_signals", &[])
        .unwrap();
    let args = json!({"op":"send_signal","to":target["listener_id"],"message":"Retry reply","in_reply_to":format!("work:{retried}"),"idempotency_key":"retry-reply"});
    {
        let count = ui_results().len();
        let (status, result) = f.action(args.clone());
        assert_eq!(status, 400, "{result}");
        assert!(result.to_string().contains("injected ack failure"));
        wait(|| ui_results().len() == count + 1);
        assert_eq!(ui_results().last().unwrap()["ok"], false);
    }
    assert_unread(&retried);
    assert_eq!(
        hub.query("SELECT COUNT(*) AS n FROM hub_signals", &[])
            .unwrap(),
        before
    );
    assert!(f
        .rows(&format!(
            "SELECT signal_id FROM pending_hub_acks WHERE signal_id='{retried}'"
        ))
        .is_empty());
    hub.execute("DROP TRIGGER reject_ack", &[]).unwrap();
    let count = ui_results().len();
    let (status, reply) = f.action(args.clone());
    assert_eq!(status, 200, "{reply}");
    wait(|| ui_results().len() == count + 1);
    assert_eq!(ui_results().last().unwrap()["ok"], true);
    assert_eq!(f.action(args).1["signal_id"], reply["signal_id"]);
    wait(|| ui_results().len() == count + 2);
    assert_eq!(ui_results().last().unwrap()["ok"], true);
    assert_eq!(
        hub.query("SELECT COUNT(*) AS n FROM hub_signals", &[])
            .unwrap()[0]["n"]
            .as_u64()
            .unwrap(),
        before[0]["n"].as_u64().unwrap() + 1
    );
    wait(|| {
        channel_frames()
            .iter()
            .any(|frame| frame["op"] == "on_acked" && frame["signal_ids"] == json!([retried]))
    });
    assert!(f.rows(&format!(
        "SELECT acknowledged_at_ms FROM local_signals WHERE signal_id='{retried}'"
    ))[0]["acknowledged_at_ms"]
        .is_number());
    assert!(f
        .rows(&format!(
            "SELECT signal_id FROM pending_hub_acks WHERE signal_id='{retried}'"
        ))
        .is_empty());

    // A local commit failure leaves the reservation pending after the Hub commits.
    // Retrying must reuse the Hub's signal ID and reconcile the local source.
    let recovered = source();
    let local = f.db("state.sqlite");
    local.execute("CREATE TRIGGER reject_sent_commit BEFORE UPDATE ON local_sent_idempotency BEGIN SELECT RAISE(ABORT,'injected local commit failure'); END", &[]).unwrap();
    let args = json!({"hub":"work","to":target["listener_id"],"message":"Recover local commit","request_id":"failed-maintenance","in_reply_to":format!("work:{recovered}"),"idempotency_key":"local-commit"});
    let result = send_human_result(&f, args.clone());
    assert_eq!(result["http_status"], 200);
    assert_eq!(result["ok"], true);
    assert!(
        result["maintenance_warning"]
            .as_str()
            .is_some_and(|warning| warning.contains("local sent history")),
        "{result}"
    );
    wait(|| {
        ui_results()
            .iter()
            .any(|r| r["request_id"] == "failed-maintenance")
    });
    let receipts = ui_results();
    let receipt = receipts
        .iter()
        .find(|r| r["request_id"] == "failed-maintenance")
        .unwrap();
    assert_eq!(receipt["committed"], true);
    assert_eq!(receipt["operation"], "send_signal");
    assert_eq!(receipt["target"]["hub"], "work");
    assert_eq!(receipt["target"]["to"], target["listener_id"]);
    assert_eq!(receipt["target"]["in_reply_to"], args["in_reply_to"]);
    assert_eq!(receipt["receipt_authority"]["principal_id"], "none#alice");
    assert_eq!(receipt["warning"], result["maintenance_warning"]);
    assert_eq!(
        receipt["maintenance_warning"],
        result["maintenance_warning"]
    );
    assert!(receipt["error"].is_null());
    assert!(result.get("receipt_authority").is_none());
    let committed = hub.query("SELECT seq,signal_id FROM hub_signals WHERE json_extract(CAST(data AS TEXT),'$.in_reply_to')=?", &[json!(recovered)]).unwrap();
    assert_eq!(committed.len(), 1);
    assert_eq!(result["seq"], committed[0]["seq"]);
    assert!(result["signal_id"]
        .as_str()
        .unwrap()
        .ends_with(committed[0]["signal_id"].as_str().unwrap()));
    assert!(hub
        .query(
            "SELECT acked_at_ms FROM hub_signals WHERE signal_id=?",
            &[json!(recovered)]
        )
        .unwrap()[0]["acked_at_ms"]
        .is_number());
    local
        .execute("DROP TRIGGER reject_sent_commit", &[])
        .unwrap();
    let reply = send_human(&f, args);
    assert_eq!(
        reply["signal_id"],
        format!("work:{}", committed[0]["signal_id"].as_str().unwrap())
    );
    assert_eq!(reply["seq"], committed[0]["seq"]);
    assert_eq!(hub.query("SELECT seq,signal_id FROM hub_signals WHERE json_extract(CAST(data AS TEXT),'$.in_reply_to')=?", &[json!(recovered)]).unwrap(), committed);
    assert!(f.rows(&format!(
        "SELECT acknowledged_at_ms FROM local_signals WHERE signal_id='{recovered}'"
    ))[0]["acknowledged_at_ms"]
        .is_number());

    let failed = source();
    let before = hub
        .query("SELECT COUNT(*) AS n FROM hub_signals", &[])
        .unwrap();
    for (message, reply_to) in [
        ("   ", format!("work:{failed}")),
        ("Wrong hub", format!("elsewhere:{failed}")),
    ] {
        let count = ui_results().len();
        let request_id = format!("send-failure-{count}");
        let (status, result) = f.action(json!({"op":"send_signal","request_id":request_id,"to":target["listener_id"],"message":message,"in_reply_to":reply_to}));
        assert_eq!(status, 400, "{result}");
        wait(|| ui_results().len() == count + 1);
        assert_eq!(ui_results().last().unwrap()["ok"], false);
        assert_eq!(ui_results().last().unwrap()["request_id"], request_id);
        assert_unread(&failed);
    }
    hub.execute("CREATE TRIGGER reject_reply BEFORE INSERT ON hub_signals BEGIN SELECT RAISE(ABORT,'injected reply failure'); END", &[]).unwrap();
    let count = ui_results().len();
    assert_eq!(f.action(json!({"op":"send_signal","to":target["listener_id"],"message":"Rejected publish","in_reply_to":format!("work:{failed}")})).0, 400);
    wait(|| ui_results().len() == count + 1);
    assert_eq!(ui_results().last().unwrap()["ok"], false);
    hub.execute("DROP TRIGGER reject_reply", &[]).unwrap();
    assert_unread(&failed);
    f.tool("cito_unlisten", json!({"hub":"work"}), meta);
    let count = ui_results().len();
    assert_eq!(f.action(json!({"op":"send_signal","to":target["listener_id"],"message":"Revoked target","in_reply_to":format!("work:{failed}")})).0, 400);
    wait(|| ui_results().len() == count + 1);
    assert_eq!(ui_results().last().unwrap()["ok"], false);
    assert_unread(&failed);
    assert_eq!(
        hub.query("SELECT COUNT(*) AS n FROM hub_signals", &[])
            .unwrap(),
        before
    );
    // A request/response barrier drains the channel's stdin before checking absence.
    f.action_ok(json!({"op":"channel_test","hub":"work","channel_id":"channel"}));
    assert!(!channel_frames()
        .iter()
        .any(|frame| frame["op"] == "on_acked"
            && frame["signal_ids"].as_array().is_some_and(
                |ids| ids.contains(&json!(failed)) || ids.contains(&json!(untouched))
            )));
}

#[test]
fn ui_ipc_actions_mutate_real_state_and_only_sandbox_host_services() {
    let owner = Fixture::new(json!({}));
    let manifest = json!({"id":"channel","kind":"human-channel","scope":"hub","displayName":"Fixture Channel",
        "command":["python3",root().join("crates/cito-native/tests/hub/channel.py")],
        "pairing":{"supported":true},"fields":[
            {"key":"credential","scope":"hub","type":"secret","required":true},
            {"key":"address","scope":"user","type":"string","required":true}]});
    let remote_plugin = owner.state.join("hub/plugins/channel");
    fs::create_dir_all(&remote_plugin).unwrap();
    fs::write(remote_plugin.join("plugin.json"), manifest.to_string()).unwrap();
    let (_, hub_port) = owner.hub();
    let f = Fixture::new(
        json!({"hubs":{"local":{"url":"local://"},"work":{"url":format!("http://127.0.0.1:{hub_port}")}},"defaultHub":"local"}),
    );
    f.provider("delivered_unconfirmed");
    let plugin = f.state.join("plugins/channel");
    fs::create_dir_all(&plugin).unwrap();
    fs::write(plugin.join("plugin.json"), manifest.to_string()).unwrap();
    let daemon = f.recording_daemon();
    for op in [
        "refresh_available",
        "open_settings",
        "close_settings",
        "open_directory",
        "query_directory",
        "close_directory",
    ] {
        assert_eq!(f.action(json!({"op":op})).0, 200, "{op}");
    }
    for (harness, session_id, error) in [
        ("missing", "s1", "UNSUPPORTED_HARNESS: Unknown harness"),
        ("channel", "s1", "UNSUPPORTED_HARNESS: Unknown harness"),
        (
            "fixture",
            "closed-session",
            "BINDING_REQUIRED: Caller session mismatch",
        ),
    ] {
        let (status, result) = f.action(json!({"op":"listen_session","hub":"local","harness":harness,"session_id":session_id,"about":"bad"}));
        assert_eq!(status, 400, "{result}");
        assert_eq!(result["error"], error);
        assert!(f
            .rows("SELECT * FROM local_listeners WHERE harness <> 'human'")
            .is_empty());
        assert!(f
            .db("hub.sqlite")
            .query(
                "SELECT * FROM hub_kv WHERE json_extract(CAST(value AS TEXT),'$.harness') <> 'human'",
                &[],
            )
            .unwrap()
            .is_empty());
    }
    f.action_ok(json!({"op":"listen_session","hub":"work","harness":"fixture","session_id":"session-1","about":"IPC receiver","scope":"workspace"}));
    let row =
        f.rows("SELECT * FROM local_listeners WHERE hub='work' AND harness='fixture'")[0].clone();
    let id = row["listener_id"].clone();
    assert_eq!(row["status"], "ACTIVE");
    assert_eq!(row["scope"], "workspace");
    let hub_db = owner.db("hub/hub.sqlite");
    assert_eq!(
        hub_db
            .query(
                "SELECT scope FROM hub_kv WHERE key=?",
                std::slice::from_ref(&id)
            )
            .unwrap()[0]["scope"],
        "workspace"
    );
    for scope in ["self", "workspace"] {
        f.action_ok(json!({"op":"set_scope","hub":"work","listener_id":id,"scope":scope}));
        assert_eq!(
            f.rows("SELECT scope FROM local_listeners WHERE hub='work' AND harness='fixture'")[0]
                ["scope"],
            scope
        );
        let registration = hub_db
            .query(
                "SELECT scope,CAST(value AS TEXT) AS value FROM hub_kv WHERE key=?",
                std::slice::from_ref(&id),
            )
            .unwrap();
        assert_eq!(registration[0]["scope"], scope);
        let value: Value =
            serde_json::from_str(registration[0]["value"].as_str().unwrap()).unwrap();
        assert_eq!(value["scope"], scope);
    }
    for op in ["setup_apply", "setup_remove_app"] {
        f.action_ok(json!({"op":op,"harness":"fixture"}));
    }
    let calls = fs::read_to_string(f.state.join("plugins/fixture/calls.jsonl")).unwrap();
    assert!(calls
        .lines()
        .any(|line| serde_json::from_str::<Value>(line).unwrap()["op"] == "setup_remove"));
    for op in ["channel_save", "channel_test", "channel_pair"] {
        let (s, v) = f.action(json!({"op":op,"channel_id":"missing"}));
        assert_eq!(s, 400);
        assert_eq!(
            v["error"],
            "INVALID_INPUT: Unknown human channel plugin: missing"
        );
    }
    let (status, saved) = f.action(
        json!({"op":"channel_save","hub":"work","channel_id":"channel",
        "enabled":true,"values":{"credential":"fixture-secret","address":"fixture-account"}}),
    );
    assert_eq!(status, 200, "{saved}");
    let channel = saved["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["id"] == "channel")
        .unwrap();
    assert_eq!(channel["configured"], true);
    let service = hub_db
        .query(
            "SELECT config_json FROM hub_plugin_services WHERE plugin_id='channel'",
            &[],
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(service[0]["config_json"].as_str().unwrap()).unwrap(),
        json!({"credential":"fixture-secret"})
    );
    let binding = hub_db.query("SELECT enabled,user_config_json FROM hub_human_channels WHERE plugin_id='channel' AND principal_id='none#alice'", &[]).unwrap();
    assert_eq!(binding[0]["enabled"], 1);
    assert_eq!(
        serde_json::from_str::<Value>(binding[0]["user_config_json"].as_str().unwrap()).unwrap(),
        json!({"address":"fixture-account"})
    );
    let (status, tested) =
        f.action(json!({"op":"channel_test","hub":"work","channel_id":"channel"}));
    assert_eq!(status, 200, "{tested}");
    assert_eq!(tested["ok"], true);
    assert_eq!(tested["detail"], "Fixture test succeeded");
    let (status, paired) =
        f.action(json!({"op":"channel_pair","hub":"work","channel_id":"channel"}));
    assert_eq!(status, 200, "{paired}");
    let code = paired["code"].as_str().unwrap();
    assert!(code.starts_with("cito-"));
    assert_eq!(
        paired["instruction"],
        format!("Send {code} to fixture-account")
    );
    let pairing = hub_db.query("SELECT code,instruction,expires_ms,consumed_ms FROM hub_pairing_codes WHERE plugin_id='channel' AND principal_id='none#alice'", &[]).unwrap();
    assert_eq!(pairing[0]["code"], paired["code"]);
    assert_eq!(pairing[0]["instruction"], paired["instruction"]);
    assert_eq!(pairing[0]["expires_ms"], paired["expires_at_ms"]);
    assert!(pairing[0]["consumed_ms"].is_null());
    wait(|| {
        let frames = ui_frames(&f);
        frames.iter().any(|v| {
            v["op"] == "channel_test_result"
                && v["hub"] == "work"
                && v["channel_id"] == "channel"
                && v["ok"] == true
                && v["detail"] == "Fixture test succeeded"
        }) && frames.iter().any(|v| {
            v["op"] == "pair_code"
                && v["hub"] == "work"
                && v["channel_id"] == "channel"
                && v["code"] == paired["code"]
                && v["instruction"] == paired["instruction"]
                && v["expires_at_ms"] == paired["expires_at_ms"]
        })
    });
    f.action_ok(json!({"op":"set_launch_at_login","enabled":true}));
    #[cfg(target_os = "macos")]
    let items = [cito_native::setup::launch_agent_plist_path(&f.home)];
    #[cfg(target_os = "linux")]
    let items = login_unit(&f.home.join(".config"));
    assert!(items.iter().all(|path| path.is_file()));
    f.action_ok(json!({"op":"set_launch_at_login","enabled":false}));
    assert!(items
        .iter()
        .all(|path| !path.exists() && !path.is_symlink()));
    let p = port();
    f.action_ok(
        json!({"op":"set_host_hub","enabled":true,"port":p,"bind":"127.0.0.1","auth_mode":"none"}),
    );
    assert!(rpc(p, "kv_snapshot", json!({}))["entries"].is_array());
    let configured: Value = read_json(&f.config);
    let token = configured["host_hub"]["token"].as_str().unwrap();
    assert_eq!(token.len(), 64);
    assert!(token
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    f.action_ok(json!({"op":"set_host_hub","enabled":false}));
    // Disconnect now revokes this harness's listeners. Reconnect explicitly before testing delivery.
    assert!(f
        .rows("SELECT * FROM local_listeners WHERE harness='fixture' AND status='ACTIVE'")
        .is_empty());
    let staging_path = f.state.join("runtime/staging.lock");
    let staging = cito_native::support::FileLock::acquire(&staging_path).unwrap();
    let (started, starting) = std::sync::mpsc::channel();
    let (finished, completion) = std::sync::mpsc::channel();
    let client = f.daemon_client();
    let setup = std::thread::spawn(move || {
        started.send(()).unwrap();
        let result = client.http("/control", &json!({"op":"setup_apply","harness":"fixture"}));
        finished.send(result).unwrap();
    });
    starting
        .recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    let blocked = matches!(
        completion.recv_timeout(std::time::Duration::from_millis(150)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    );
    let unrelated = f
        .daemon_client()
        .post("/control")
        .timeout(std::time::Duration::from_millis(750))
        .send_json(json!({"op":"close_menu"}));
    drop(staging);
    setup.join().unwrap();
    assert!(blocked, "setup_apply did not wait for the staging lock");
    let (status, result) = completion.try_recv().unwrap();
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["committed"], true);
    assert!(
        unrelated.is_ok(),
        "Staging blocked an unrelated control action: {unrelated:?}"
    );
    f.action_ok(json!({"op":"listen_session","hub":"work","harness":"fixture","session_id":"session-1","about":"IPC receiver","scope":"workspace"}));
    let sent = f.action(json!({"op":"send_signal","hub":"work","to":id,"message":"Agent inbox"}));
    assert_eq!(sent.0, 200, "{}", sent.1);
    wait(|| !f.rows("SELECT * FROM local_signals").is_empty());
    f.tool(
        "cito_inbox",
        json!({"hub":"work"}),
        json!({"expected_harness":"fixture","expected_session_id":"session-1"}),
    );
    enroll(&f, human());
    f.tool(
        "cito_send",
        json!({"hub":"local","to":"@self","message":"Human inbox"}),
        json!({"expected_harness":"fixture","expected_session_id":"session-1"}),
    );
    wait(|| {
        !f.rows("SELECT * FROM local_signals WHERE acknowledged_at_ms IS NULL")
            .is_empty()
    });
    f.action_ok(json!({"op":"ack_signals","hub":"local","ack_all":true}));
    assert!(f
        .rows("SELECT * FROM local_signals WHERE acknowledged_at_ms IS NULL")
        .is_empty());
    let directory = f.action_ok(json!({"op":"query_directory","mode":"activity","hub":""}));
    assert_eq!(directory["hub"], "");
    let local_directory =
        f.action_ok(json!({"op":"query_directory","mode":"activity","hub":"local","filter":"all"}));
    let snapshot = local_directory["activity_snapshot"]
        .as_str()
        .expect("Activity snapshot");
    f.tool(
        "cito_send",
        json!({"hub":"local","to":"@self","message":"Arrived after confirmation opened"}),
        json!({"expected_harness":"fixture","expected_session_id":"session-1"}),
    );
    wait(|| {
        !f.rows("SELECT * FROM local_signals WHERE message='Arrived after confirmation opened'")
            .is_empty()
    });
    let (status, result) = f.action(json!({"op":"clear_activity_history","bulk":true,"hub":"local","filter":"all","query":"","activity_snapshot":directory["activity_snapshot"]}));
    assert_eq!(status, 400, "{result}");
    assert_eq!(
        result["error"],
        "STALE_GENERATION: Activity selection has changed"
    );
    f.action_ok(json!({"op":"clear_activity_history","bulk":true,"hub":"local","filter":"all","query":"","activity_snapshot":snapshot}));
    assert_eq!(
        f.rows("SELECT message FROM local_signals WHERE hub='local' AND activity_hidden=0"),
        [json!({"message":"Arrived after confirmation opened"})]
    );
    f.action_ok(json!({"op":"unlisten_session","hub":"work","harness":row["harness"],"session_id":row["session_id"]}));
    f.action_ok(json!({"op":"unlisten_all"}));
    let extra = Fixture::new(json!({}));
    let (_, extra_port) = extra.hub();
    f.action_ok(json!({"op":"setup_save_hub","name":"extra","name_explicit":true,"url":format!("http://127.0.0.1:{extra_port}"),"auth_mode":"none"}));
    f.action_ok(json!({"op":"setup_toggle_hub","hub":"extra","enabled":false}));
    f.action_ok(json!({"op":"setup_remove_hub","hub":"extra"}));
    f.action_ok(json!({"op":"hub_action","hub":"work","action":"reconnect"}));
    f.action_ok(json!({"op":"quit"}));
    wait(|| f.exited(daemon));
}

#[test]
fn scoped_pause_all_preserves_sibling_hubs_and_human_attachment_projection() {
    let host = Fixture::new(json!({}));
    let (_, port) = host.hub();
    let f = Fixture::new(
        json!({"hubs":{"local":{"url":"local://"},"work":{"url":format!("http://127.0.0.1:{port}")}},"default_hub":"local"}),
    );
    let meta = f.provider("delivered_unconfirmed");
    f.daemon(&[]);
    for hub in ["local", "work"] {
        f.tool(
            "cito_listen",
            json!({"hub":hub,"about":"Review work"}),
            meta.clone(),
        );
    }
    wait(|| {
        f.rows("SELECT * FROM local_listeners WHERE harness='human' AND status='ACTIVE'")
            .len()
            == 2
    });
    assert_eq!(
        f.rows("SELECT * FROM local_listeners WHERE harness='fixture' AND status='ACTIVE'")
            .len(),
        2
    );
    f.action_ok(json!({"op":"unlisten_all","hub":"work"}));
    assert_eq!(
        f.rows("SELECT hub,status FROM local_listeners WHERE harness='fixture' ORDER BY hub"),
        vec![
            json!({"hub":"local","status":"ACTIVE"}),
            json!({"hub":"work","status":"UNLISTENED"})
        ]
    );
    assert_eq!(
        f.rows("SELECT * FROM local_listeners WHERE harness='human' AND status='ACTIVE'")
            .len(),
        2
    );
    let human = f
        .rows("SELECT * FROM local_listeners WHERE hub='local' AND harness='human'")
        .remove(0);
    let db = f.db("hub.sqlite");
    let row = db
        .query(
            "SELECT CAST(value AS TEXT) AS value FROM hub_kv WHERE key=?",
            &[human["listener_id"].clone()],
        )
        .unwrap()
        .remove(0);
    let mut remote: Value = serde_json::from_str(row["value"].as_str().unwrap()).unwrap();
    assert!(remote["channels"]
        .as_object()
        .unwrap()
        .contains_key(&format!("{}:human", human["host_id"].as_str().unwrap())));
    remote["channels"]["remote-host:human"] = json!({"state":"ACTIVE","host_id":"remote-host","host_name":"other-mac.local","updated_at_ms":cito_native::plugins::now_ms()});
    // A modern display name keeps both interior and trailing `.local` intact.
    remote["channels"]["studio-host:human"] = json!({
        "state": "ACTIVE",
        "host_id": "studio-host",
        "os_host_name": "studio-box.local",
        "host_name": "studio.local.example.com.local",
        "updated_at_ms": cito_native::plugins::now_ms()
    });
    remote["channels"]["hub:external"] =
        json!({"state":"ACTIVE","host_id":"hub","display_name":"Telegram","host_name":"Hub"});
    db.execute(
        "UPDATE hub_kv SET value=CAST(? AS BLOB),revision=revision+1 WHERE key=?",
        &[json!(remote.to_string()), human["listener_id"].clone()],
    )
    .unwrap();
    wait(|| {
        f.snapshot()["listeners"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["hub"] == "local" && row["harness"] == "human")
            .is_some_and(|row| {
                row["channels"].as_array().is_some_and(|names| {
                    names.contains(&json!("Telegram"))
                        && names.contains(&json!("other-mac"))
                        && names.contains(&json!("studio.local.example.com.local"))
                        && !names.contains(&human["host_name"])
                })
            })
    });
    f.action_ok(json!({"op":"unlisten_all"}));
    assert!(f
        .rows("SELECT * FROM local_listeners WHERE harness='fixture' AND status='ACTIVE'")
        .is_empty());
    assert_eq!(
        f.rows("SELECT * FROM local_listeners WHERE harness='human' AND status='ACTIVE'")
            .len(),
        2
    );
}

#[test]
fn human_daemon_registers_and_renews_through_legacy_host_metadata() {
    let host = Fixture::new(json!({}));
    let (_, hub_port) = host.hub();
    let proxy_port = port();
    let f = Fixture::new(
        json!({"defaultHub":"work","hubs":{"work":{"url":format!("http://127.0.0.1:{proxy_port}")}}}),
    );
    // Forward the baseline device wire fields to the real Hub. In 26119fab,
    // attach writes host_name, while heartbeat only renews the lease.
    let proxy = f.spawn(
        "python3",
        &[
            "-c",
            r#"
import http.server, json, socketserver, sys, urllib.error, urllib.request
class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def upstream(self, data=None):
        return urllib.request.Request('http://127.0.0.1:' + sys.argv[2] + self.path,
            data=data, headers={'Content-Type': 'application/json',
            'X-Cito-User': self.headers.get('X-Cito-User', 'alice')})
    def do_GET(self):
        try:
            with urllib.request.urlopen(self.upstream(), timeout=30) as response:
                self.send_response(response.code)
                self.send_header('Content-Type', response.headers['Content-Type'])
                self.end_headers()
                print('{"op":"stream"}', flush=True)
                for line in response:
                    self.wfile.write(line)
                    self.wfile.flush()
        except OSError: pass
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        op = body['op']
        params = body.get('params', body)
        if op in ('human_device_attach', 'human_device_heartbeat', 'consumer_add'):
            print(json.dumps({'op': op, 'request': params}), flush=True)
        if op.startswith('human_device_'):
            fields = ['node_id', 'channel_id', 'binding_generation', 'owner_token']
            if op == 'human_device_attach':
                fields += ['host_id', 'host_name']
            body = {'op': op, 'params': {k: params[k] for k in fields if k in params}}
        request = self.upstream(json.dumps(body).encode())
        try: response = urllib.request.urlopen(request, timeout=3)
        except urllib.error.HTTPError as error: response = error
        with response: data, status = response.read(), response.code
        self.send_response(status)
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)
# Bind loopback without HTTPServer's reverse DNS lookup.
class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True
server = Server(('127.0.0.1', int(sys.argv[1])), Handler)
print('{"op":"ready"}', flush=True)
server.serve_forever()
"#,
            &proxy_port.to_string(),
            &hub_port.to_string(),
        ],
        &[],
    );
    wait(|| f.frames_for(proxy, "ready").next().is_some());
    let machine = cito_native::core::identity::os_host_name();
    let other_machine = if machine == "other-desk.local" {
        "sibling-desk.local"
    } else {
        "other-desk.local"
    };
    let previous_machine = if machine == "previous-desk.local" {
        "former-desk.local"
    } else {
        "previous-desk.local"
    };
    let sibling = json!({"channel_id":"sibling:human","host_id":"sibling","host_name":other_machine,
        "binding_generation":3,"owner_token":"sibling-owner"});
    rpc(proxy_port, "human_device_attach", sibling.clone());
    rpc(proxy_port, "human_device_detach", sibling);

    f.daemon(&[("CITO_HOST_NAME", "Office")]);
    // The worker checks heartbeat drift before it calls consumer_add. Reaching
    // that poll without a heartbeat distinguishes a fresh legacy response.
    wait(|| f.frames_for(proxy, "consumer_add").next().is_some());
    assert!(f
        .frames_for(proxy, "human_device_heartbeat")
        .next()
        .is_none());
    let attach = f.frames_for(proxy, "human_device_attach").last().unwrap();
    let request = &attach["request"];
    let channel = request["channel_id"].as_str().unwrap();
    assert_ne!(channel, "sibling:human");
    let attaches = || {
        f.frames_for(proxy, "human_device_attach")
            .filter(|frame| frame["request"]["channel_id"] == channel)
    };
    let assert_names = |request: &Value| {
        assert_eq!(request["host_name"], machine);
        assert_eq!(request["os_host_name"], machine);
        assert_eq!(request["display_host_name"], "Office");
    };
    assert_names(request);
    let db = host.db("hub/hub.sqlite");
    let read_human = || {
        let mut rows = db
            .query(
                "SELECT CAST(value AS TEXT) AS value FROM hub_kv WHERE principal_id='none#alice'",
                &[],
            )
            .unwrap();
        serde_json::from_str::<Value>(rows.remove(0)["value"].as_str().unwrap()).unwrap()
    };
    let record = read_human();
    assert_eq!(record["channels"][channel]["host_name"], machine);
    assert!(record["channels"][channel].get("os_host_name").is_none());
    assert_eq!(
        record["channels"]["sibling:human"]["host_name"],
        other_machine
    );
    assert_eq!(record["channels"]["sibling:human"]["state"], "UNLISTENED");
    assert!(record["device_generation_fences"]
        .get("sibling:human")
        .is_none());

    let older = cito_native::plugins::now_ms() - 21_000;
    let set_legacy_attachment = |name: &str| {
        let mut changed = read_human();
        changed["channels"][channel]["host_name"] = json!(name);
        changed["channels"][channel]["updated_at_ms"] = json!(older);
        db.execute(
            "UPDATE hub_kv SET value=CAST(? AS BLOB),revision=revision+1 WHERE key=?",
            &[json!(changed.to_string()), changed["listener_id"].clone()],
        )
        .unwrap();
    };
    let refresh_directory = || {
        f.tool(
            "cito_find",
            json!({"hub":"work","harness":"human"}),
            json!({}),
        )
    };
    let polls = || f.frames_for(proxy, "consumer_add").count();
    wait(|| f.frames_for(proxy, "stream").next().is_some());
    set_legacy_attachment(previous_machine);
    wait(|| {
        refresh_directory();
        read_human()["channels"][channel]["host_name"] == machine
    });
    let repaired = read_human();
    let repair = attaches().next_back().unwrap();
    assert_eq!(repair["request"]["node_id"], record["listener_id"]);
    assert_names(&repair["request"]);
    for field in ["channel_id", "binding_generation", "owner_token"] {
        assert_eq!(repair["request"][field], request[field]);
        assert_eq!(
            repaired["channels"][channel][field],
            record["channels"][channel][field]
        );
    }
    assert_eq!(
        repaired["channels"]["sibling:human"],
        record["channels"]["sibling:human"]
    );
    assert_eq!(
        repaired["device_generation_fences"],
        record["device_generation_fences"]
    );
    assert!(repaired["channels"][channel].get("os_host_name").is_none());

    // A real Hub event schedules a poll even while the repaired lease is fresh.
    // Observe the repair worker's poll first, then a fresh poll with no writes.
    wait(|| {
        let mut seen_repair = false;
        f.frames(proxy).into_iter().any(|frame| {
            seen_repair |= frame == repair;
            seen_repair && frame["op"] == "consumer_add"
        })
    });
    let polled = polls();
    rpc(
        proxy_port,
        "human_inbox_update",
        json!({"node_id":record["listener_id"],
        "expected_control_revision":repaired["human_control_revision"], "about":"Review"}),
    );
    wait(|| polls() > polled);
    assert_eq!(attaches().count(), 2);
    assert_eq!(f.frames_for(proxy, "human_device_heartbeat").count(), 0);

    set_legacy_attachment(&machine);
    wait(|| {
        refresh_directory();
        read_human()["channels"][channel]["updated_at_ms"]
            .as_u64()
            .is_some_and(|ms| ms > older)
    });
    assert_eq!(attaches().count(), 2);
    let heartbeat = f
        .frames_for(proxy, "human_device_heartbeat")
        .next()
        .unwrap();
    assert_names(&heartbeat["request"]);
    for field in ["channel_id", "binding_generation", "owner_token"] {
        assert_eq!(heartbeat["request"][field], request[field]);
    }
    let renewed = read_human();
    assert_eq!(renewed["channels"][channel]["state"], "ACTIVE");
    assert_eq!(renewed["channels"][channel]["host_name"], machine);
    assert!(renewed["channels"][channel].get("os_host_name").is_none());
    assert_eq!(
        renewed["channels"]["sibling:human"],
        record["channels"]["sibling:human"]
    );
}

#[test]
fn remote_human_scope_updates_admit_cross_principal_activity() {
    let host = Fixture::new(json!({}));
    let port = port();
    let hub = host.spawn(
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
            "token",
            "--token",
            "test-only",
        ],
        &[],
    );
    wait(|| {
        assert!(!host.exited(hub), "{}", host.output(hub, true));
        std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
    });
    let url = format!("http://127.0.0.1:{port}");
    let f = Fixture::new(
        json!({"user":"alice","defaultHub":"work","hubs":{"work":{"url":url,"authMode":"token","token":"test-only"}}}),
    );
    let daemon = f.daemon(&[]);
    let human = || {
        f.rows("SELECT * FROM local_listeners WHERE hub='work' AND harness='human' AND status='ACTIVE'").into_iter().next()
    };
    wait(|| human().is_some());
    let initial = human().unwrap();
    let id = &initial["listener_id"];
    assert_eq!(initial["scope"], "workspace");
    let rpc = |user: &str, op: &str, params: Value| {
        let response: Value = ureq::post(&format!("{url}/v1/rpc"))
            .set("Authorization", "Bearer test-only")
            .set("X-Cito-User", user)
            .send_json(json!({"op":op,"params":params}))
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(response["ok"], true, "{response}");
        response["result"].clone()
    };
    let run = |args: &[&str]| {
        let (ok, out, err) = f.command(NATIVE, args, "");
        assert!(ok, "{args:?}: {out} {err}");
        serde_json::from_str::<Value>(&out).unwrap()
    };
    let send_bob = |signal_id: &str| {
        rpc(
            "bob",
            "js_publish",
            json!({"subject":format!("cito.signal.{}", id.as_str().unwrap()),"data":{"to":id,"signal_id":signal_id,"from":{"principal_id":"none#bob","user":"bob","host_name":"other-mac","harness":"human","listener_id":"bob","title":"Bob"},"message":"Cross-principal review"}}),
        );
        let started = std::time::Instant::now();
        wait(|| {
            assert!(
                started.elapsed() < std::time::Duration::from_secs(11),
                "{}; listener: {:?}",
                f.output(daemon, true),
                human()
            );
            !f.rows(&format!("SELECT signal_id FROM local_signals WHERE signal_id='{signal_id}' AND activity_hidden=0")).is_empty()
        });
        let activity = f.snapshot()["activity"].clone();
        assert!(
            activity
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["signal_id"] == signal_id),
            "{activity}"
        );
    };
    let revision = |result: &Value| result["record"]["human_control_revision"].as_u64().unwrap();
    let cli_private = run(&[
        "inbox", "resume", "--hub", "work", "--scope", "self", "--json",
    ]);
    assert_eq!(cli_private["record"]["scope"], "self");
    assert_eq!(human().unwrap()["scope"], "self");
    let resumed = run(&["inbox", "resume", "--hub", "work", "--team", "--json"]);
    assert_eq!(resumed["record"]["scope"], "workspace");
    assert_eq!(revision(&resumed), revision(&cli_private) + 1);
    assert_eq!(human().unwrap()["scope"], "workspace");
    send_bob("cli-scope");
    // A separate client changes policy without touching the daemon's directory cache.
    let private = rpc(
        "alice",
        "human_inbox_update",
        json!({"node_id":id,"expected_control_revision":resumed["record"]["human_control_revision"],"scope":"self"}),
    );
    assert_eq!(private["record"]["scope"], "self");
    assert_eq!(revision(&private), revision(&resumed) + 1);
    wait(|| human().unwrap()["scope"] == "self");
    let shared = rpc(
        "alice",
        "human_inbox_update",
        json!({"node_id":id,"expected_control_revision":private["record"]["human_control_revision"],"scope":"workspace"}),
    );
    assert_eq!(shared["record"]["scope"], "workspace");
    assert_eq!(revision(&shared), revision(&private) + 1);
    send_bob("other-mac-scope");
    assert_eq!(human().unwrap()["scope"], "workspace");
}

#[test]
fn human_device_cli_inbox_policy_and_mcp_authority_are_distinct() {
    let f = Fixture::new(json!({}));
    let meta = f.provider("delivered");
    let daemon = f.daemon(&[]);
    f.tool(
        "cito_listen",
        json!({"about":"Agent receiver"}),
        meta.clone(),
    );
    let run = |args: &[&str]| {
        let (ok, out, err) = f.command(NATIVE, args, "");
        assert!(ok, "{args:?}: {out} {err}");
        serde_json::from_str::<Value>(&out).unwrap()
    };
    run(&["listen", "--harness", "human", "--json"]);
    let paused = run(&[
        "inbox",
        "pause",
        "--hub",
        "local",
        "--scope",
        "self",
        "--about",
        "Release approvals",
        "--json",
    ]);
    assert_eq!(paused["record"]["human_paused"], true);
    assert_eq!(paused["record"]["scope"], "self");
    assert_eq!(
        f.rows("SELECT status FROM local_listeners WHERE harness='human'")[0]["status"],
        "ACTIVE"
    );
    let resumed = run(&["inbox", "resume", "--hub", "local", "--team", "--json"]);
    assert_eq!(resumed["record"]["human_paused"], false);
    assert_eq!(resumed["record"]["about"], "Release approvals");
    assert_eq!(resumed["record"]["scope"], "workspace");
    assert_eq!(
        resumed["record"]["human_control_revision"].as_u64(),
        paused["record"]["human_control_revision"]
            .as_u64()
            .map(|r| r + 1)
    );
    for (tool, args) in [
        ("cito_listen", json!({"about":"Forbidden"})),
        ("cito_unlisten", json!({})),
    ] {
        let mut invalid = args.clone();
        invalid["harness"] = json!("human");
        f.assert_invalid_tool(
            tool,
            invalid,
            meta.clone(),
            "INVALID_INPUT: Unknown argument: harness",
        );
        let denied = f.tool_result(tool, args, human());
        assert_eq!(denied["isError"], true);
        assert!(denied["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("FORBIDDEN"));
    }
    run(&["unlisten", "--harness", "human", "--hub", "local", "--json"]);
    let detached = f.snapshot();
    assert_eq!(detached["hubs"][0]["human_paused"], false);
    assert_eq!(detached["hubs"][0]["human_about"], "Release approvals");
    assert_eq!(
        detached["hubs"][0]["human_control_revision"],
        resumed["record"]["human_control_revision"]
    );
    assert!(!detached["hubs"][0]["attachments"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["is_local"] == true));
    for extra in [
        vec!["--scope", "workspace"],
        vec!["--team"],
        vec!["Device enrollment"],
    ] {
        let args = [vec!["listen", "--harness", "human"], extra].concat();
        let (ok, _, error) = f.command(NATIVE, &args, "");
        assert!(
            !ok && !error.contains("INVALID_INPUT") && error.contains("cito inbox"),
            "{error}"
        );
        assert!(!f
            .rows("SELECT status FROM local_listeners WHERE harness='human'")
            .iter()
            .any(|r| r["status"] == "ACTIVE"));
    }
    assert_eq!(detached["hubs"][0]["this_mac_human"]["state"], "detached");
    f.stop(daemon);
    f.daemon(&[]);
    let after_restart = f.snapshot();
    let hub = &after_restart["hubs"][0];
    assert_eq!(hub["this_mac_human"]["state"], "detached");
    assert_eq!(
        hub["this_mac_human"]["binding"],
        detached["hubs"][0]["this_mac_human"]["binding"]
    );
    assert_eq!(hub["human_paused"], false);
    let reattached = f.action_ok(json!({"op":"set_human_device","hub":"local","attach":true,
        "expected_authority":hub["action_authority"],"expected_binding":hub["this_mac_human"]["binding"]}));
    assert_eq!(reattached["committed"], true);
    let (status, stale) = f.action(json!({"op":"human_inbox_update","hub":"local","paused":true,
        "principal_id":hub["principal_id"],"expected_control_revision":hub["human_control_revision"],
        "expected_authority":detached["hubs"][0]["action_authority"]}));
    assert_ne!(
        status, 200,
        "Previous daemon authority may not update Inbox policy: {stale}"
    );
    assert_eq!(f.snapshot()["hubs"][0]["human_paused"], false);
    assert_eq!(
        run(&["unlisten", "--all", "--hub", "local", "--json"])["removed"],
        1
    );
    assert_eq!(
        f.rows("SELECT status FROM local_listeners WHERE harness='human'")[0]["status"],
        "ACTIVE"
    );
    assert_eq!(
        f.rows("SELECT status FROM local_listeners WHERE harness='fixture'")[0]["status"],
        "UNLISTENED"
    );
}

#[test]
fn r1_remote_schema_hub_only_saves_never_create_or_resume_personal_rows() {
    use std::time::Duration;

    let owner = Fixture::new(json!({}));
    let manifest = json!({"id":"channel","kind":"human-channel","scope":"hub","displayName":"Messenger",
        "command":["python3",root().join("crates/cito-native/tests/hub/channel.py")],"pairing":{"supported":true},"fields":[
        {"key":"credential","scope":"hub","type":"secret","required":true},
        {"key":"address","scope":"user","type":"string","required":true}]});
    let directory = owner.state.join("hub/plugins/channel");
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("plugin.json"), manifest.to_string()).unwrap();
    let (_, p) = owner.hub();
    let f = Fixture::new(
        json!({"hubs":{"local":{"url":"local://"},"remote":{"url":format!("http://127.0.0.1:{p}")}},"defaultHub":"local"}),
    );
    let mut conflicting = manifest;
    conflicting["fields"][0]["scope"] = json!("user");
    conflicting["fields"][1]["scope"] = json!("hub");
    let directory = f.state.join("plugins/channel");
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("plugin.json"), conflicting.to_string()).unwrap();
    f.daemon(&[]);
    // Human enrollment covers both networks, independently of defaultHub.
    // Both Hubs use none auth, so their default Human scope remains workspace.
    crate::support::wait_for(Duration::from_secs(30), || {
        let snapshot = f.snapshot();
        ["local", "remote"].iter().all(|hub| {
            snapshot["listeners"].as_array().unwrap().iter().any(|row| {
                row["hub"] == *hub && row["harness"] == "human" && row["scope"] == "workspace"
            })
        })
    });
    f.action_ok(
        json!({"op":"unlisten_session","hub":"remote","harness":"human","session_id":"default"}),
    );
    let snapshot = f.snapshot();
    assert!(!snapshot["listeners"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["hub"] == "remote" && row["harness"] == "human"));
    assert!(snapshot["listeners"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["hub"] == "local" && row["harness"] == "human"));
    let rows = || {
        owner
            .db("hub/hub.sqlite")
            .query(
                "SELECT * FROM hub_human_channels WHERE plugin_id='channel'",
                &[],
            )
            .unwrap()
    };
    for op in ["save_hub_service", "channel_save"] {
        let (status,v)=f.action(json!({"op":op,"scope":"hub","hub":"remote","channel_id":"channel","enabled":true,"user_config":{"address":"injected"},"display_label":"injected","values":{"credential":op,"address":"must-not-save"}}));
        assert_eq!(status, 200, "{v}");
        assert!(rows().is_empty());
        let cfg = owner
            .db("hub/hub.sqlite")
            .query(
                "SELECT config_json FROM hub_plugin_services WHERE plugin_id='channel'",
                &[],
            )
            .unwrap();
        let cfg: Value = serde_json::from_str(cfg[0]["config_json"].as_str().unwrap()).unwrap();
        assert_eq!(
            cfg,
            json!({"credential":op}),
            "Selected remote schema must override conflicting local field scopes"
        );
    }
    for op in ["channel_pair", "channel_test"] {
        let (status, value) = f.action(json!({"op":op,"scope":"hub","hub":"remote","channel_id":"channel","values":{"credential":"must-not-save"}}));
        assert_eq!(status, 400, "{value}");
        assert!(value["error"]
            .as_str()
            .unwrap()
            .starts_with("INVALID_INPUT:"));
        assert!(rows().is_empty());
        let config = owner
            .db("hub/hub.sqlite")
            .query(
                "SELECT config_json FROM hub_plugin_services WHERE plugin_id='channel'",
                &[],
            )
            .unwrap();
        let config: Value =
            serde_json::from_str(config[0]["config_json"].as_str().unwrap()).unwrap();
        assert_eq!(config, json!({"credential":"channel_save"}));
    }
    f.action_ok(json!({"op":"channel_save","hub":"remote","channel_id":"channel","enabled":true,"values":{"address":"personal"}}));
    assert_eq!(rows()[0]["enabled"], 1);
    f.action_ok(
        json!({"op":"channel_toggle","hub":"remote","channel_id":"channel","enabled":false}),
    );
    let paused = rows();
    f.action_ok(json!({"op":"save_hub_service","hub":"remote","channel_id":"channel","values":{"credential":"rotated"}}));
    assert_eq!(rows(), paused);
    f.action_ok(json!({"op":"channel_test","hub":"remote","channel_id":"channel","values":{"address":"candidate"}}));
    assert_eq!(rows(), paused, "Non-persisting tests cannot write bindings");
}
