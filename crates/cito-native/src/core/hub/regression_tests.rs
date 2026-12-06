use super::*;

struct Fixture {
    hub: HubEngine,
    dir: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "cito-hub-regression-{}",
            super::super::plugins::random_uuid_v4()
        ));
        let hub = HubEngine::open(&dir).unwrap();
        hub.pause_worker();
        Self { hub, dir }
    }
    fn plugin(&self) -> ChannelPlugin {
        hub_plugins::test_descriptor(
            &self.dir,
            "sample",
            vec![],
            json!({"serviceIdentity":{"field":"credential","separator":":"}}),
        )
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.hub.shutdown();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn bot_identity_rotation_preserves_same_account_and_fences_replacement() {
    let f = Fixture::new();
    let plugin = f.plugin();
    f.hub.inner.db.transaction(|c| {
        save_channel_service(c, &plugin, &json!({"credential":"123:first"}))?;
        c.execute("UPDATE hub_plugin_services SET service_state_json=?", &[json!(json!({"cursor":42,"reply_floor":40,"inbound_mode":"outbound_only","service_label":"@sample"}).to_string())])?;
        c.execute("INSERT INTO hub_processed_replies VALUES('sample','41',1)", &[])?;
        c.execute("INSERT INTO hub_channel_delivery_msgs VALUES('sample','none#alice','1','signal','sender')", &[])?;
        c.execute("INSERT INTO hub_channel_deliveries(plugin_id,principal_id,signal_id,seq,status,external_msg_id,from_listener_id,delivered_ms,reservation_id) VALUES('sample','none#alice','signal',1,'in_flight','1','sender',1,'old')", &[])?;
        save_channel_service(c, &plugin, &json!({"credential":"123:rotated"}))?;
        assert_eq!(service(c,"sample")?.1,json!({"cursor":42,"reply_floor":40,"inbound_mode":"outbound_only","service_label":"@sample"}));
        assert_eq!(c.query("SELECT * FROM hub_processed_replies", &[])?.len(),1);
        assert_eq!(c.query("SELECT * FROM hub_channel_delivery_msgs", &[])?.len(),1);
        save_channel_service(c, &plugin, &json!({"credential":"456:new"}))?;
        assert_eq!(service(c,"sample")?.1,json!({"inbound_mode":"outbound_only"}));
        assert!(c.query("SELECT * FROM hub_processed_replies", &[])?.is_empty());
        assert!(c.query("SELECT * FROM hub_channel_delivery_msgs", &[])?.is_empty());
        let row = c.query("SELECT * FROM hub_channel_deliveries", &[])?.remove(0);
        assert_eq!(row["status"],"effect_unknown");
        assert!(row["reservation_id"].is_null());
        assert!(row["external_msg_id"].is_null());
        Ok(())
    }).unwrap();
    f.hub
        .delivery_result(
            "sample",
            &json!({"delivery_id":"old","ok":true,"external_msg_id":"2"}),
        )
        .unwrap();
    assert!(f
        .hub
        .inner
        .db
        .query("SELECT * FROM hub_channel_delivery_msgs", &[])
        .unwrap()
        .is_empty());
}

#[test]
fn channel_save_compares_the_persisted_service_before_writing_the_binding() -> Result<(), String> {
    let f = Fixture::new();
    let root = f.dir.join("plugins");
    let dir = root.join("sample");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // Commit a competing rotation on a second SQLite connection during reader shutdown,
    // after the save's preparation transaction and before its binding transaction.
    let reader = r#"
import json, sqlite3, sys
for line in sys.stdin:
    frame = json.loads(line)
    if frame['op'] == 'test':
        print(json.dumps(dict(op='rpc_result', req_id=frame['req_id'], ok=True)), flush=True)
    if frame['op'] == 'shutdown':
        with sqlite3.connect(sys.argv[1]) as db:
            db.execute("UPDATE hub_plugin_services SET config_json=? WHERE plugin_id='sample'",
                       (json.dumps(dict(credential='second:secret')),))
        break
"#;
    std::fs::write(
        dir.join("plugin.json"),
        json!({
            "id":"sample", "displayName":"Sample", "kind":"human-channel",
            "command":["python3","-c",reader,f.dir.join("hub.sqlite")],
            "fields":[{"key":"credential","scope":"hub","type":"secret"}],
            "serviceIdentity":{"field":"credential","separator":":"}
        })
        .to_string(),
    )
    .map_err(|e| e.to_string())?;
    f.hub.set_plugin_roots(&[root])?;
    let owner = principal("alice");
    let configure = |p| f.hub.rpc("human_channels_configure", &p, Some(&owner));
    let manual = configure(
        json!({"plugin_id":"sample","hub_config":{"credential":"first:secret"},"display_label":"Manual"}),
    )?;
    let observed = &manual["channels"][0]["service_identity"];
    assert_eq!(observed, "first");
    assert_eq!(
        f.hub.rpc(
            "human_channels_test",
            &json!({"plugin_id":"sample"}),
            Some(&owner)
        )?["ok"],
        true
    );

    // A same-account secret change requires reaping the reader, but not a new identity.
    let mut link = json!({"plugin_id":"sample","hub_config":{"credential":"first:renewed"},"display_label":"Linked","expected_service_identity":observed});
    assert_eq!(
        configure(link.clone()).unwrap_err(),
        "CONFLICT: Channel service identity changed before Link completed; refresh and try again."
    );
    for invalid in [Value::Null, json!(""), json!(" \t"), json!(17)] {
        link["expected_service_identity"] = invalid;
        assert_eq!(
            configure(link.clone()).unwrap_err(),
            "CONFLICT: expected_service_identity must be a non-empty string"
        );
    }
    let inventory = f.hub.rpc("human_channels_list", &json!({}), Some(&owner))?;
    let live = &inventory["channels"][0];
    assert_eq!(live["display_label"], "Manual");
    assert_eq!(live["service_identity"], "second");
    let matched = configure(
        json!({"plugin_id":"sample","expected_service_identity":live["service_identity"],"display_label":"Linked"}),
    )?;
    assert_eq!(matched["committed"], true);
    assert_eq!(matched["channels"][0]["display_label"], "Linked");
    Ok(())
}

#[test]
fn public_identity_does_not_fall_back_to_credentials() {
    let f = Fixture::new();
    let mut plugin = f.plugin();
    let project = |plugin: &ChannelPlugin, value| {
        public_service_identity(plugin, &json!({"credential":value}))
    };
    assert_eq!(project(&plugin, "123:secret"), "123");
    for malformed in ["secret", ":secret", "123:", ""] {
        assert!(project(&plugin, malformed).is_null());
    }
    plugin.channel.service_identity["separator"] = json!("");
    assert!(project(&plugin, "123:secret").is_null());
    plugin.channel.service_identity = Value::Null;
    assert!(project(&plugin, "123:secret").is_null());
}

#[test]
fn label_only_health_preserves_poll_error_and_notifies_on_changes() {
    let f = Fixture::new();
    let sub = f.hub.subscribe(None).unwrap();
    let health = |frame| {
        f.hub.plugin_frame("sample", &frame);
        f.hub
            .inner
            .db
            .transaction(|c| service(c, "sample"))
            .unwrap()
            .1
    };
    assert_eq!(
        health(json!({"op":"health","error":"Conflict"}))["poll_error"],
        "Conflict"
    );
    assert_eq!(sub.try_recv().unwrap(), json!({"type":"kv"}));
    let label = json!({"op":"health","service_label":"@sample"});
    assert_eq!(
        health(label.clone()),
        json!({"poll_error":"Conflict","service_label":"@sample"})
    );
    assert_eq!(sub.try_recv().unwrap(), json!({"type":"kv"}));
    health(label);
    assert!(sub.try_recv().is_err());
    assert_eq!(
        health(json!({"op":"health","error":null})),
        json!({"service_label":"@sample"})
    );
    assert_eq!(sub.try_recv().unwrap(), json!({"type":"kv"}));
}

#[test]
fn reservations_are_globally_bounded_and_local_backpressure_does_not_spend_attempts() {
    let f = Fixture::new();
    let plugin = f.plugin();
    f.hub.inner.db.transaction(|c| {
        for user in ["alice", "bob"] {
            let binding = json!({"principal_id":format!("none#{user}"),"owner_user":user,"plugin_id":"sample"});
            attach(c, &binding, true, "workspace", Some(&plugin))?;
            let (node, _) = find_human(c, &binding)?;
            let subject = json!(format!("cito.signal.{node}"));
            c.execute("INSERT INTO hub_human_channels(principal_id,plugin_id,owner_user) VALUES(?,'sample',?)", &[binding["principal_id"].clone(),json!(user)])?;
            for _ in 0..200 {
                c.execute("INSERT INTO hub_signals(subject,created_ms,data) VALUES(?,?,X'00')", &[subject.clone(),json!(now_ms())])?;
            }
            for index in 0..24 {
                let id = format!("{user}-{index}");
                let signal = json!({"signal_id":id,"from":{"listener_id":"sender"},"message":"Message"});
                c.execute("INSERT INTO hub_signals(subject,signal_id,created_ms,data) VALUES(?,?,?,CAST(? AS BLOB))", &[subject.clone(),json!(id),json!(now_ms()),json!(signal.to_string())])?;
            }
        }
        Ok(())
    }).unwrap();
    let reservations = f.hub.reserve_deliveries(&plugin).unwrap();
    assert_eq!(reservations.len(), 32);
    assert!(reservations.iter().all(|r| r.get("attempt_spent").is_none()
        && r.get("retry_safe").is_none()
        && r.get("unsettled_retry").is_none()));
    assert!(reservations.iter().any(|r| r["user"] == "alice"));
    assert!(reservations.iter().any(|r| r["user"] == "bob"));
    assert!(f.hub.reserve_deliveries(&plugin).unwrap().is_empty());
    f.hub
        .inner
        .db
        .execute(
            "UPDATE hub_channel_deliveries SET attempts=5 WHERE reservation_id=?",
            &[reservations[1]["delivery_id"].clone()],
        )
        .unwrap();
    for (reservation, error) in reservations.iter().zip([
        "Outbound queue is full",
        "Delivery reservation expired before send",
    ]) {
        f.hub.delivery_result("sample", &json!({"delivery_id":reservation["delivery_id"],"ok":false,"retryable":true,"effect_unknown":false,"error":error})).unwrap();
    }
    let deferred = f
        .hub
        .inner
        .db
        .query(
            "SELECT * FROM hub_channel_deliveries WHERE status='failed'",
            &[],
        )
        .unwrap();
    assert_eq!(deferred.len(), 2);
    assert!(deferred.iter().any(|row| row["attempts"] == 0));
    assert!(deferred.iter().any(|row| row["attempts"] == 5));
    let fresh = f.hub.reserve_deliveries(&plugin).unwrap();
    let second_user = s(&reservations[31], "user");
    assert_eq!(
        fresh
            .iter()
            .map(|r| s(&r["signal"], "signal_id"))
            .collect::<Vec<_>>(),
        [format!("{second_user}-8"), format!("{second_user}-9")]
    );
    f.hub
        .inner
        .db
        .execute(
            "UPDATE hub_channel_deliveries SET next_retry_ms=0 WHERE status='failed'",
            &[],
        )
        .unwrap();
    for reservation in fresh {
        f.hub
            .delivery_result(
                "sample",
                &json!({"delivery_id":reservation["delivery_id"],"ok":true}),
            )
            .unwrap();
    }
    let retried = f.hub.reserve_deliveries(&plugin).unwrap();
    assert_eq!(
        retried
            .iter()
            .map(|r| s(&r["signal"], "signal_id"))
            .collect::<Vec<_>>(),
        reservations[..2]
            .iter()
            .map(|r| s(&r["signal"], "signal_id"))
            .collect::<Vec<_>>()
    );
    assert!(retried[0].get("attempt_spent").is_none());
    assert_eq!(retried[1]["attempt_spent"], true);
    assert!(retried
        .iter()
        .all(|frame| frame["retry_safe"] == true && frame.get("unsettled_retry").is_none()));
}

#[test]
fn aborted_handoffs_preserve_expired_reservation_provenance() -> Result<(), String> {
    let f = Fixture::new();
    let owner = principal("alice");
    let node = listener_id(s(&owner, "principal_id"), "human", "default");
    f.load_channels(&["sample"])?;
    f.bind("sample", &owner, "primary")?;
    f.hub.set_channels_active(true);
    let plugin = f.hub.plugin("sample")?;
    let process = f.hub.ensure_process(&plugin)?;
    let db = &f.hub.inner.db;
    for signal in ["disallowed", "unsent"] {
        f.publish(&node, signal)?;
        f.reserve("sample")?;
    }
    // Disable the binding after reservation, but before the final admission check.
    db.execute("CREATE TRIGGER disallow_handoff AFTER UPDATE OF reservation_id ON hub_channel_deliveries WHEN NEW.signal_id='disallowed' AND NEW.reservation_id IS NOT NULL BEGIN UPDATE hub_human_channels SET enabled=0 WHERE plugin_id='sample'; END", &[])?;
    db.execute(
        "UPDATE hub_channel_deliveries SET delivered_ms=0 WHERE signal_id='disallowed'",
        &[],
    )?;
    f.hub.replay(&plugin, &process)?;
    let released = json!({"status":"in_flight","reservation_id":null,"delivered_ms":0});
    let ledger = || {
        db.query(
            "SELECT status,reservation_id,delivered_ms FROM hub_channel_deliveries ORDER BY seq",
            &[],
        )
    };
    assert_eq!(ledger()?[0], released);
    db.execute("DROP TRIGGER disallow_handoff", &[])?;
    db.execute(
        "UPDATE hub_human_channels SET enabled=1 WHERE plugin_id='sample'",
        &[],
    )?;
    db.execute("UPDATE hub_channel_deliveries SET delivered_ms=0", &[])?;

    process.shutdown();
    assert!(f
        .hub
        .replay(&plugin, &process)
        .unwrap_err()
        .contains("exited"));
    assert_eq!(ledger()?, vec![released; 2]);
    let retried = f.hub.reserve_deliveries(&plugin)?;
    assert_eq!(retried.len(), 2);
    assert!(retried
        .iter()
        .all(|frame| frame["unsettled_retry"] == true && frame.get("retry_safe").is_none()));
    Ok(())
}

#[test]
fn signal_cutoff_respects_zero_and_nanosecond_expiry_boundaries() {
    for (age_ns, cutoff) in [(0, i64::MIN), (1, 100), (2_000_000, 99), (2_000_001, 98)] {
        assert_eq!(signal_cutoff(&json!({"max_age":age_ns}), 100), cutoff);
    }
}

#[test]
fn malformed_enabled_does_not_commit_channel_configuration() -> Result<(), String> {
    let f = Fixture::new();
    f.load_channels(&["sample"])?;
    let owner = principal("alice");
    f.bind("sample", &owner, "primary")?;
    let inventory = || f.hub.rpc("human_channels_list", &json!({}), Some(&owner));
    let before = inventory()?["channels"][0].clone();
    let sub = f.hub.subscribe(None)?;
    for enabled in [Value::Null, json!(0), json!("false")] {
        let result = f.hub.rpc(
            "human_channels_configure",
            &json!({"plugin_id":"sample","enabled":enabled,"display_label":"Not saved"}),
            Some(&owner),
        );
        assert_eq!(
            result.unwrap_err(),
            "INVALID_INPUT: enabled must be a boolean"
        );
    }
    assert_eq!(inventory()?["channels"][0], before);
    assert!(matches!(sub.try_recv(), Err(mpsc::TryRecvError::Empty)));
    let disabled = f.hub.rpc(
        "human_channels_configure",
        &json!({"plugin_id":"sample","enabled":false}),
        Some(&owner),
    )?;
    assert_eq!(disabled["channels"][0]["enabled"], false);
    Ok(())
}

impl Fixture {
    fn load_channels(&self, ids: &[&str]) -> Result<(), String> {
        let root = self.dir.join("fixture-plugins");
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/hub/channel.py");
        for id in ids {
            let dir = root.join(id);
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let manifest = json!({
                "id":id,"kind":"human-channel","scope":"hub","displayName":id,
                "command":["python3",script],"supportsOutboundOnly":true,
                "fields":[
                    {"key":"credential","scope":"hub","type":"secret","required":true},
                    {"key":"address","scope":"user","type":"string","required":true}
                ]
            });
            std::fs::write(dir.join("plugin.json"), manifest.to_string())
                .map_err(|e| e.to_string())?;
        }
        // Configure through RPC without sending deliveries from its maintenance tick.
        self.hub.set_channels_active(false);
        self.hub.set_plugin_roots(&[root])
    }

    fn bind(&self, plugin: &str, owner: &Value, mode: &str) -> Result<(), String> {
        self.hub.rpc(
            "human_channels_configure",
            &json!({"plugin_id":plugin,"inbound_mode":mode,"hub_config":{"credential":"test-only"}}),
            None,
        )?;
        self.hub.rpc(
            "human_channels_configure",
            &json!({"plugin_id":plugin,"enabled":true,"user_config":{"address":"room"}}),
            Some(owner),
        )?;
        Ok(())
    }

    fn publish(&self, node: &str, signal: &str) -> Result<(), String> {
        self.hub.rpc("js_publish", &json!({
            "subject":format!("cito.signal.{node}"),
            "data_b64":encoded(&json!({"signal_id":signal,"from":{"listener_id":"sender"},"message":"Hello"})),
            "opts":{"msgID":signal}
        }), None)?;
        Ok(())
    }

    fn reserve(&self, plugin: &str) -> Result<Value, String> {
        let mut reservations = self.hub.reserve_deliveries(&self.hub.plugin(plugin)?)?;
        assert_eq!(reservations.len(), 1, "Expected one delivery for {plugin}");
        Ok(reservations.remove(0)["delivery_id"].take())
    }

    fn ack_frames(&self, plugin: &str, process: &ChannelProcess) -> Result<Vec<Value>, String> {
        // The test reply fences all preceding writes on this child's input pipe.
        assert_eq!(process.request(json!({"op":"test"}))?["ok"], true);
        let log = std::fs::read_to_string(
            self.dir
                .join("fixture-plugins")
                .join(plugin)
                .join("frames.jsonl"),
        )
        .map_err(|e| e.to_string())?;
        Ok(log
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|frame| frame["op"] == "on_acked")
            .collect())
    }

    fn acked_at(&self, node: &str, signal: &str) -> Result<Value, String> {
        let mut rows = self.hub.inner.db.query(
            "SELECT acked_at_ms FROM hub_signals WHERE subject=? AND signal_id=?",
            &[json!(format!("cito.signal.{node}")), json!(signal)],
        )?;
        assert_eq!(rows.len(), 1);
        Ok(rows.remove(0)["acked_at_ms"].take())
    }
}

#[test]
fn auto_ack_uses_legacy_defaults_and_control_revision_cas() -> Result<(), String> {
    let f = Fixture::new();
    let owner = principal("alice");
    let node = listener_id(s(&owner, "principal_id"), "human", "default");
    let update = |params| f.hub.rpc("human_inbox_update", &params, Some(&owner));
    let created = update(json!({"expected_control_revision":1}))?;
    assert_eq!(created["record"]["human_ack_on_delivery"], true);
    f.load_channels(&["sample"])?;
    f.bind("sample", &owner, "primary")?;
    for (signal, legacy_value) in [("missing", None), ("null", Some(Value::Null))] {
        f.hub.inner.db.transaction(|c| {
            let (_, mut reg) = find_human(c, &owner)?;
            let reg = reg.as_mut().ok_or("Missing Human registration")?;
            if let Some(value) = legacy_value {
                reg["human_ack_on_delivery"] = value;
            } else {
                reg.as_object_mut().unwrap().remove("human_ack_on_delivery");
            }
            save_human(c, &node, reg)?;
            Ok(())
        })?;
        f.publish(&node, signal)?;
        f.hub.delivery_result(
            "sample",
            &json!({"delivery_id":f.reserve("sample")?,"ok":true}),
        )?;
        assert!(f.acked_at(&node, signal)?.is_i64());
    }
    let off = update(json!({"expected_control_revision":2,"ack_on_delivery":false}))?;
    assert_eq!(off["record"]["human_ack_on_delivery"], false);
    assert_eq!(off["record"]["human_control_revision"], 3);
    assert!(
        update(json!({"expected_control_revision":2,"ack_on_delivery":true}))
            .unwrap_err()
            .starts_with("CONTROL_REVISION_CONFLICT:")
    );
    for invalid in [Value::Null, json!("true"), json!(1)] {
        assert_eq!(
            update(json!({"expected_control_revision":3,"ack_on_delivery":invalid})).unwrap_err(),
            "INVALID_INPUT: Invalid ack_on_delivery"
        );
    }
    f.publish(&node, "opted-out")?;
    f.hub.delivery_result(
        "sample",
        &json!({"delivery_id":f.reserve("sample")?,"ok":true}),
    )?;
    assert!(f.acked_at(&node, "opted-out")?.is_null());
    let on = update(json!({"expected_control_revision":3,"ack_on_delivery":true}))?;
    assert_eq!(on["record"]["human_ack_on_delivery"], true);
    Ok(())
}

#[test]
fn auto_ack_commits_and_notifies_in_both_inbound_modes() -> Result<(), String> {
    for mode in ["primary", "outbound_only"] {
        let f = Fixture::new();
        let owner = principal("alice");
        f.load_channels(&["sample"])?;
        f.bind("sample", &owner, mode)?;
        let (node, reg) = f.hub.inner.db.transaction(|c| {
            assert_eq!(inbound_mode(&service(c, "sample")?.1), mode);
            find_human(c, &owner)
        })?;
        assert_eq!(reg.unwrap()["human_ack_on_delivery"], true);
        f.hub.set_channels_active(true);
        let process = f.hub.ensure_process(&f.hub.plugin("sample")?)?;
        f.publish(&node, "message")?;
        let settled = json!({"delivery_id":f.reserve("sample")?,"ok":true,"acknowledge_settlement":true,"external_msg_ids":["part-1","part-2"]});
        let sub = f.hub.subscribe(None)?;
        let progress = json!({"delivery_id":settled["delivery_id"],"progress":true,"acknowledge_settlement":true,"external_msg_ids":["part-1"]});
        assert_eq!(f.hub.delivery_result("sample", &progress)?, Value::Null);
        assert_eq!(
            f.hub.delivery_result("sample", &settled)?,
            json!({"op":"delivery_settled","delivery_id":settled["delivery_id"],"principal_id":owner["principal_id"],"signal_id":"message","status":"delivered"})
        );
        let event = sub.try_recv().unwrap();
        assert_eq!(event["subject"], format!("cito.ack.{node}"));
        let ack: Value = serde_json::from_slice(&decode_payload(&event)?).unwrap();
        let acked_at = f.acked_at(&node, "message")?;
        assert!(acked_at.is_i64());
        assert_eq!(
            ack,
            json!({"type":"node_ack","node_id":node,"signal_ids":["message"],"acked_at_ms":acked_at,"channel_id":"hub:sample"})
        );
        assert_eq!(f.hub.delivery_result("sample", &settled)?, Value::Null);
        assert!(sub.try_recv().is_err());
        let acks = f.ack_frames("sample", &process)?;
        assert_eq!(acks.len(), 1);
        assert_eq!(acks[0]["signal_ids"], json!(["message"]));
        let mut external_ids = acks[0]["external_msg_ids"].as_array().unwrap().clone();
        external_ids.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        assert_eq!(external_ids, [json!("part-1"), json!("part-2")]);
    }
    Ok(())
}

#[test]
fn auto_ack_waits_for_terminal_fanout_across_principal_aliases() -> Result<(), String> {
    let f = Fixture::new();
    f.load_channels(&["sample", "other"])?;
    let canonical =
        json!({"principal_id":"oidc:https://id.example.com|alice","owner_user":"alice"});
    let legacy = json!({"principal_id":"https://id.example.com#alice","owner_user":"alice"});
    let node = listener_id(s(&canonical, "principal_id"), "human", "default");
    f.bind("sample", &canonical, "primary")?;
    f.publish(&node, "before-other")?;
    f.bind("other", &legacy, "primary")?;
    assert!(f
        .hub
        .reserve_deliveries(&f.hub.plugin("other")?)?
        .is_empty());
    f.hub.delivery_result(
        "sample",
        &json!({"delivery_id":f.reserve("sample")?,"ok":true}),
    )?;
    assert!(f.acked_at(&node, "before-other")?.is_i64());
    for (signal, mut outcome) in [
        ("both-delivered", json!({"ok":true})),
        ("permanent-failure", json!({"ok":false,"retryable":false})),
        ("unknown-effect", json!({"effect_unknown":true})),
    ] {
        f.publish(&node, signal)?;
        f.hub.delivery_result(
            "sample",
            &json!({"delivery_id":f.reserve("sample")?,"ok":true}),
        )?;
        assert!(
            f.acked_at(&node, signal)?.is_null(),
            "Ack before the alias channel settles"
        );
        outcome["delivery_id"] = f.reserve("other")?;
        assert!(
            f.acked_at(&node, signal)?.is_null(),
            "Ack during in-flight fanout"
        );
        f.hub.delivery_result("other", &outcome)?;
        assert!(
            f.acked_at(&node, signal)?.is_i64(),
            "No ack after settling {signal}"
        );
    }
    Ok(())
}

#[test]
fn auto_ack_settles_after_process_exit_or_destination_replacement() -> Result<(), String> {
    for change in ["exit", "replace"] {
        for (prior_success, ack_enabled) in [(true, true), (false, true), (true, false)] {
            assert_fanout_after_channel_change(change, prior_success, ack_enabled)?;
        }
    }
    Ok(())
}

#[test]
fn auto_ack_does_not_revisit_deliveries_made_while_disabled() -> Result<(), String> {
    assert_no_retroactive_ack(false)
}

#[test]
fn auto_ack_does_not_revisit_fanout_with_a_retryable_failure() -> Result<(), String> {
    assert_no_retroactive_ack(true)
}

fn assert_no_retroactive_ack(retrying: bool) -> Result<(), String> {
    for (change, mut patch, delivery_enabled) in [
        ("label", json!({"display_label":"Renamed"}), true),
        (
            "destination",
            json!({"user_config":{"address":"new-room"}}),
            true,
        ),
        ("disable", json!({"enabled":false}), false),
        ("unpair", json!({"reset_user":true}), false),
        (
            "clear shared credentials",
            json!({"reset_hub":true,"reset_user":false}),
            false,
        ),
    ] {
        let f = Fixture::new();
        f.load_channels(&["sample", "other"])?;
        let mut recipients = Vec::new();
        for user in ["alice", "bob"] {
            let owner = principal(user);
            let reg = f.hub.rpc(
                "human_inbox_update",
                &json!({"expected_control_revision":1,"ack_on_delivery":retrying,"scope":"workspace"}),
                Some(&owner),
            )?;
            assert_eq!(reg["record"]["human_ack_on_delivery"], retrying);
            f.bind("sample", &owner, "outbound_only")?;
            f.bind("other", &owner, "outbound_only")?;
            let node = reg["record"]["listener_id"].as_str().unwrap().to_owned();
            recipients.push((
                owner,
                node,
                user,
                reg["record"]["human_control_revision"].clone(),
            ));
        }
        for (_, node, user, _) in &recipients {
            f.publish(node, user)?;
        }
        for (id, retryable) in [("sample", false), ("other", retrying)] {
            for reservation in f.hub.reserve_deliveries(&f.hub.plugin(id)?)? {
                f.hub.delivery_result(
                    id,
                    &json!({"delivery_id":reservation["delivery_id"],"ok":!retryable,"retryable":retryable}),
                )?;
            }
        }
        let deliveries = f.hub.inner.db.query(
            "SELECT signal_id, plugin_id, status FROM hub_channel_deliveries ORDER BY signal_id, plugin_id",
            &[],
        )?;
        let other_status = if retrying { "failed" } else { "delivered" };
        assert_eq!(
            deliveries,
            [
                json!({"signal_id":"alice","plugin_id":"other","status":other_status}),
                json!({"signal_id":"alice","plugin_id":"sample","status":"delivered"}),
                json!({"signal_id":"bob","plugin_id":"other","status":other_status}),
                json!({"signal_id":"bob","plugin_id":"sample","status":"delivered"}),
            ]
        );
        let assert_unread = |stage| -> Result<(), String> {
            for (_, node, user, _) in &recipients {
                assert!(
                    f.acked_at(node, user)?.is_null(),
                    "{change}: {user} marked read {stage}"
                );
            }
            Ok(())
        };
        assert_unread("before edits")?;
        let sub = f.hub.subscribe(None)?;
        if !retrying {
            for (owner, _, _, revision) in &recipients {
                let reg = f.hub.rpc(
                    "human_inbox_update",
                    &json!({"expected_control_revision":revision,"ack_on_delivery":true}),
                    Some(owner),
                )?;
                assert_eq!(reg["record"]["human_ack_on_delivery"], true);
                assert_unread("after re-enabling auto-ack")?;
            }
        }

        patch["plugin_id"] = json!("other");
        for (owner, _, _, _) in &recipients {
            let saved = f.hub.rpc("human_channels_configure", &patch, Some(owner))?;
            assert_eq!(saved["committed"], true);
            assert_unread("after saving configuration")?;
            // Reset the shared service once, not once per user.
            if patch["reset_hub"] == true {
                break;
            }
        }
        for (owner, _, _, _) in &recipients {
            let list = f.hub.rpc("human_channels_list", &json!({}), Some(owner))?;
            let binding = list["channels"]
                .as_array()
                .unwrap()
                .iter()
                .find(|channel| channel["id"] == "other")
                .unwrap();
            assert_eq!(binding["delivery_enabled"], delivery_enabled, "{change}");
        }
        assert!(std::iter::from_fn(|| sub.try_recv().ok()).all(|frame| frame["type"] != "nc"));
        for (owner, node, user, _) in &recipients {
            let result = f.hub.rpc(
                "signal_ack",
                &json!({"node_id":node,"signal_ids":[user]}),
                Some(owner),
            )?;
            assert_eq!(result["acked_count"], 1);
            let acked_at = f.acked_at(node, user)?;
            assert!(acked_at.is_i64());
            assert_eq!(acked_at, result["acked_at_ms"]);
            assert_eq!(
                sub.try_recv().unwrap()["subject"],
                format!("cito.ack.{node}")
            );
        }
    }
    Ok(())
}

fn assert_fanout_after_channel_change(
    change: &str,
    prior_success: bool,
    ack_enabled: bool,
) -> Result<(), String> {
    let f = Fixture::new();
    let owner = json!({"principal_id":"oidc:https://id.example.com|alice","owner_user":"alice"});
    let alias = json!({"principal_id":"https://id.example.com#alice","owner_user":"alice"});
    let reg = f.hub.rpc(
        "human_inbox_update",
        &json!({"expected_control_revision":1,"ack_on_delivery":ack_enabled,"scope":"workspace"}),
        Some(&owner),
    )?;
    let node = s(&reg["record"], "listener_id");
    f.load_channels(&["sample", "other"])?;
    f.bind("sample", &alias, "outbound_only")?;
    f.bind("other", &owner, "outbound_only")?;
    f.hub.set_channels_active(true);
    let sample = f.hub.ensure_process(&f.hub.plugin("sample")?)?;
    let plugin = f.hub.plugin("other")?;
    let mut other = f.hub.ensure_process(&plugin)?;
    f.publish(node, "message")?;
    let pending = f.reserve("other")?;
    let sub = f.hub.subscribe(None)?;
    f.hub.delivery_result("sample", &json!({
        "delivery_id":f.reserve("sample")?,"ok":prior_success,"retryable":false,"external_msg_id":"first"
    }))?;
    let deliveries = || {
        f.hub.inner.db.query(
            "SELECT * FROM hub_channel_deliveries ORDER BY plugin_id",
            &[],
        )
    };
    let before = deliveries()?;
    assert_eq!(before[0]["status"], "in_flight");
    assert_eq!(
        before[1]["status"],
        if prior_success {
            "delivered"
        } else {
            "failed_permanent"
        }
    );
    assert!(f.acked_at(node, "message")?.is_null());
    assert!(sub.try_recv().is_err());
    assert!(f.ack_frames("sample", &sample)?.is_empty());
    assert!(f.ack_frames("other", &other)?.is_empty());

    if change == "exit" {
        // Stop the real child but leave it registered for the supervisor to replace.
        other.shutdown();
        assert!(!other.alive());
        other = f.hub.ensure_process(&plugin)?;
        assert!(other.alive());
    } else {
        let patch = json!({"plugin_id":"other","user_config":{"address":"new-room"}});
        let saved = f
            .hub
            .rpc("human_channels_configure", &patch, Some(&owner))?;
        assert_eq!(saved["committed"], true);
        let binding = saved["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|channel| channel["id"] == "other")
            .unwrap();
        assert_eq!(binding["enabled"], true);
        assert_eq!(binding["configured"], true);
    }

    let settled = deliveries()?;
    assert_eq!(settled[0]["status"], "effect_unknown");
    let expect_ack = prior_success && ack_enabled;
    let acked_at = f.acked_at(node, "message")?;
    assert_eq!(
        acked_at.is_i64(),
        expect_ack,
        "{change}: prior_success={prior_success}, ack_enabled={ack_enabled}"
    );
    if !expect_ack {
        assert!(acked_at.is_null());
    }
    assert_eq!(
        f.hub.delivery_result(
            "other",
            &json!({
                "delivery_id":pending,"ok":true,"external_msg_id":"late"
            })
        )?,
        Value::Null
    );
    assert_eq!(deliveries()?, settled);
    assert_eq!(f.acked_at(node, "message")?, acked_at);
    assert!(f
        .hub
        .inner
        .db
        .query(
            "SELECT * FROM hub_channel_delivery_msgs WHERE plugin_id='other'",
            &[]
        )?
        .is_empty());
    let events: Vec<_> = std::iter::from_fn(|| sub.try_recv().ok())
        .filter(|frame| frame["type"] == "nc")
        .collect();
    assert_eq!(events.len(), usize::from(expect_ack));
    if let Some(event) = events.first() {
        assert_eq!(event["subject"], format!("cito.ack.{node}"));
        let ack: Value = serde_json::from_slice(&decode_payload(event)?).unwrap();
        assert_eq!(
            ack,
            json!({"type":"node_ack","node_id":node,"signal_ids":["message"],"acked_at_ms":acked_at,"channel_id":"hub:other"})
        );
    }
    for (id, process) in [("sample", &sample), ("other", &other)] {
        let frames = f.ack_frames(id, process)?;
        assert_eq!(frames.len(), usize::from(expect_ack), "{change}: {id}");
        if let Some(frame) = frames.first() {
            assert_eq!(frame["signal_ids"], json!(["message"]));
            assert_eq!(
                frame["external_msg_ids"],
                if id == "sample" {
                    json!(["first"])
                } else {
                    json!([])
                }
            );
        }
    }
    Ok(())
}

#[test]
fn auto_ack_requires_a_successful_ready_delivery() -> Result<(), String> {
    for (mut outcome, expected) in [
        (json!({"ok":false,"retryable":true}), "failed"),
        (json!({"ok":false,"retryable":false}), "failed_permanent"),
        (json!({"effect_unknown":true}), "effect_unknown"),
        (
            json!({"ok":true,"effect_unknown":"false"}),
            "effect_unknown",
        ),
        (
            json!({"progress":true,"effect_unknown":null}),
            "effect_unknown",
        ),
        (
            json!({"ok":false,"retryable":true,"error":"Outbound queue is full","effect_unknown":0}),
            "effect_unknown",
        ),
        (json!({"ok":true}), "delivered"),
    ] {
        let f = Fixture::new();
        f.load_channels(&["sample"])?;
        let owner = principal("alice");
        let node = listener_id(s(&owner, "principal_id"), "human", "default");
        f.bind("sample", &owner, "primary")?;
        f.publish(&node, "message")?;
        outcome["delivery_id"] = f.reserve("sample")?;
        if expected == "delivered" {
            // A channel that is no longer loaded cannot reserve another delivery.
            f.hub.set_plugin_roots(&[])?;
        }
        let sub = f.hub.subscribe(None)?;
        f.hub.delivery_result("sample", &outcome)?;
        let rows = f
            .hub
            .inner
            .db
            .query("SELECT status FROM hub_channel_deliveries", &[])?;
        assert_eq!(rows[0]["status"], expected);
        assert!(f.acked_at(&node, "message")?.is_null());
        assert!(sub.try_recv().is_err());
    }
    Ok(())
}

#[test]
fn http_rpc_rejects_malformed_params_before_dispatch_or_mutation() -> Result<(), String> {
    let f = Fixture::new();
    let server = f
        .hub
        .start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
    let client = crate::core::transport::HubClient::new(
        "work".into(),
        json!({"url":format!("http://{}",server.address)}),
        "alice",
        None,
    );
    for (op, params) in [
        ("account_info", Value::Null),
        ("account_info", json!([])),
        ("kv_put", json!({"key":"test","data":{"scope":""}})),
        ("kv_put", json!({"key":"test","data":{"scope":"invalid"}})),
        (
            "js_publish",
            json!({"subject":"cito.signal.test","opts":{"msg_id":""}}),
        ),
        (
            "js_publish",
            json!({"subject":"cito.signal.test","opts":{"msgID":""}}),
        ),
        (
            "stream_publish",
            json!({"subject":"cito.signal.test","msg_id":""}),
        ),
        (
            "consumer_add",
            json!({"config":{"name":"test","filter_subject":42}}),
        ),
    ] {
        assert!(
            client
                .rpc(op, &params)
                .unwrap_err()
                .starts_with("INVALID_INPUT:"),
            "{op}: {params}"
        );
    }
    for table in ["hub_kv", "hub_signals", "hub_consumers"] {
        assert!(f
            .hub
            .inner
            .db
            .query(&format!("SELECT 1 FROM {table}"), &[])?
            .is_empty());
    }
    let publish = json!({"subject":"cito.signal.test","opts":{"msg_id":"once"}});
    assert_eq!(client.rpc("js_publish", &publish)?["duplicate"], false);
    assert_eq!(client.rpc("js_publish", &publish)?["duplicate"], true);
    Ok(())
}

#[test]
fn http_shutdown_joins_live_event_streams_without_closing_the_shared_engine() -> Result<(), String>
{
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpStream;

    let f = Fixture::new();
    let server = f
        .hub
        .start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
    let mut stream = TcpStream::connect(server.address).map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .map_err(|e| e.to_string())?;
    write!(
        stream,
        "GET /v1/events HTTP/1.1\r\nHost: {}\r\n\r\n",
        server.address
    )
    .map_err(|e| e.to_string())?;
    let mut events = BufReader::new(stream);
    let mut line = String::new();
    loop {
        line.clear();
        assert_ne!(events.read_line(&mut line).map_err(|e| e.to_string())?, 0);
        if line == ":ok\n" {
            break;
        }
    }
    let response: Value = ureq::post(&format!("http://{}/v1/rpc", server.address))
        .timeout(Duration::from_secs(2))
        .send_json(json!({"op":"stream_info","params":{"stream":SIGNALS}}))
        .map_err(|e| e.to_string())?
        .into_json()
        .map_err(|e| e.to_string())?;
    assert_eq!(response["ok"], true);
    let start = std::time::Instant::now();
    server.shutdown();
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(!server.is_running());
    assert!(f
        .hub
        .rpc("stream_info", &json!({"stream":SIGNALS}), None)
        .is_ok());
    Ok(())
}

#[test]
fn scope_revocation_sends_a_payload_free_hint_to_nonowners() {
    let f = Fixture::new();
    let alice = json!({"principal_id":"oidc:https://id.example.com|alice","owner_user":"alice","oidc":true});
    let bob =
        json!({"principal_id":"oidc:https://id.example.com|bob","owner_user":"bob","oidc":true});
    let subscription = f.hub.subscribe(Some(bob)).unwrap();
    let row = json!({"listener_id":"agent","principal_id":alice["principal_id"],"harness":"sample","session_id":"session","scope":"workspace"});
    f.hub
        .rpc(
            "kv_create",
            &json!({"key":"agent","data":row.to_string()}),
            Some(&alice),
        )
        .unwrap();
    assert!(subscription.try_recv().is_ok());
    let mut private = row;
    private["scope"] = json!("self");
    f.hub
        .rpc(
            "kv_put",
            &json!({"key":"agent","data":private.to_string()}),
            Some(&alice),
        )
        .unwrap();
    assert_eq!(subscription.try_recv().unwrap(), json!({"type":"kv"}));
    assert!(subscription.try_recv().is_err());
    f.hub
        .rpc(
            "human_inbox_update",
            &json!({"expected_control_revision":1,"scope":"workspace"}),
            Some(&alice),
        )
        .unwrap();
    assert!(subscription.try_recv().is_ok());
    f.hub
        .rpc(
            "human_inbox_update",
            &json!({"expected_control_revision":2,"scope":"self"}),
            Some(&alice),
        )
        .unwrap();
    assert_eq!(subscription.try_recv().unwrap(), json!({"type":"kv"}));
    assert!(subscription.try_recv().is_err());
}
