use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;

fn test_engine(directory: &Path) -> TestEngine {
    TestEngine(HubEngine::open(directory).unwrap())
}

#[test]
fn detached_device_requires_a_new_generation() {
    let dir = temp();
    let e = test_engine(&dir);
    let owner = principal("alice");
    let mut req = json!({"host_id":"device","channel_id":"device:human","host_name":"device.local","owner_token":"token","binding_generation":2});
    for op in [
        "human_device_attach",
        "human_device_attach",
        "human_device_detach",
    ] {
        e.rpc(op, &req, Some(&owner)).unwrap();
    }
    assert!(e
        .rpc("human_device_attach", &req, Some(&owner))
        .unwrap_err()
        .starts_with("STALE_GENERATION:"));
    req["binding_generation"] = json!(3);
    assert_eq!(
        e.rpc("human_device_attach", &req, Some(&owner)).unwrap()["record"]["channels"]
            ["device:human"]["state"],
        "ACTIVE"
    );
}

#[test]
fn raw_publish_and_kv_enforce_node_and_wire_limits() {
    let dir = temp();
    let e = test_engine(&dir);
    let id = "c_0123456789abcdef";
    let subject = format!("cito.signal.{id}");
    for from in [id, "alice-0123456789abcdef"] {
        let data = json!({"from":{"listener_id":from}});
        assert!(e
            .rpc(
                "stream_publish",
                &json!({"subject":subject,"data":data}),
                None
            )
            .unwrap_err()
            .starts_with("SELF_SEND_FORBIDDEN:"));
    }
    assert!(e
        .rpc(
            "stream_publish",
            &json!({"subject":subject,"data":"x".repeat(6*1024*1024)}),
            None
        )
        .unwrap_err()
        .starts_with("INVALID_INPUT:"));
    assert!(e
        .inner
        .db
        .query("SELECT seq FROM hub_signals", &[])
        .unwrap()
        .is_empty());
    let key = "a".repeat(1024);
    e.rpc("kv_put", &json!({"key":key,"data":"record"}), None)
        .unwrap();
    assert!(e
        .rpc("kv_create", &json!({"key":format!("{key}b")}), None)
        .unwrap_err()
        .starts_with("INVALID_INPUT:"));
}

#[test]
fn final_kv_values_fit_a_single_snapshot_entry_or_leave_the_prior_revision() {
    let dir = temp();
    let e = test_engine(&dir);
    e.pause_worker();
    let key = "\"".repeat(1024);
    let empty =
        json!({"key":key,"value_b64":"","revision":1,"created_ms":now_ms(),"operation":"PUT"});
    let max_raw =
        (2 * 1024 * 1024 - 128 - empty.to_string().len() - 1 - json!(key).to_string().len()) / 4
            * 3;
    let valid = "a".repeat(max_raw);
    let invalid = format!("{valid}b");
    for op in ["kv_create", "kv_update", "kv_put"] {
        let current = e.rpc("kv_get", &json!({"key":key}), None).unwrap();
        let error = e
            .rpc(
                op,
                &json!({"key":key,"revision":current["revision"],"data":invalid}),
                None,
            )
            .unwrap_err();
        assert!(error.starts_with("INVALID_INPUT:"), "{op}: {error}");
        let new = e
            .rpc(
                op,
                &json!({"key":key,"revision":current["revision"],"data":valid}),
                None,
            )
            .unwrap();
        assert_eq!(
            new["revision"].as_i64(),
            Some(current["revision"].as_i64().unwrap_or(0) + 1)
        );
        let page = e.rpc("kv_snapshot", &json!({}), None).unwrap();
        assert_eq!(page["entries"][0]["value_b64"], B64.encode(&valid));
        assert!(page.to_string().len() <= 2 * 1024 * 1024);
    }
    // A compact input fits before lease stamping, then grows past the budget.
    let mut reg = json!({"pad":"","channels":{"local":{"state":"ACTIVE"}}});
    reg["pad"] = json!("a".repeat(max_raw - reg.to_string().len()));
    assert!(e
        .rpc("kv_put", &json!({"key":key,"data":reg}), None)
        .unwrap_err()
        .starts_with("INVALID_INPUT:"));
    let owner = principal("alice");
    let invalid = "x".repeat(2 * 1024 * 1024);
    assert!(e.rpc("human_device_attach", &json!({"channel_id":"mac:human","host_id":"mac","host_name":invalid,"binding_generation":1,"owner_token":"token"}),Some(&owner)).unwrap_err().starts_with("INVALID_INPUT:"));
    assert!(e.inner.db.transaction(|c| attach(c,&json!({"principal_id":"none#alice","owner_user":"alice","plugin_id":"sample","display_label":invalid}),true,"workspace",None)).unwrap_err().starts_with("INVALID_INPUT:"));
    assert_eq!(
        e.rpc("kv_keys", &json!({}), None).unwrap()["keys"],
        json!([key])
    );
}

#[test]
fn bounded_receipts_and_key_pages_handle_legacy_rows_and_escaped_ids() {
    let dir = temp();
    let e = test_engine(&dir);
    e.pause_worker();
    let id = "\"".repeat(128);
    let publish = |subject, id: &str, text| {
        e.rpc(
            "js_publish",
            &json!({"subject":subject,"msg_id":"one","data":{"signal_id":id,"message":text}}),
            None,
        )
    };
    assert_eq!(
        publish("cito.signal.target", &id, "a").unwrap()["duplicate"],
        false
    );
    assert_eq!(
        publish("cito.signal.target", &id, "a").unwrap()["duplicate"],
        true
    );
    let replay = e
        .rpc(
            "js_publish",
            &json!({"subject":"cito.signal.target","data":{"signal_id":id,"message":"a"}}),
            None,
        )
        .unwrap();
    assert_eq!(
        replay,
        json!({"stream":SIGNALS,"seq":1,"duplicate":true,"delivery_hint":"inbox_only"})
    );
    e.inner
        .db
        .execute("UPDATE hub_signals SET delivery_hint=NULL WHERE seq=1", &[])
        .unwrap();
    assert!(publish("cito.signal.target", &id, "a")
        .unwrap()
        .get("delivery_hint")
        .is_none());
    assert!(e
        .rpc(
            "js_publish",
            &json!({"subject":"cito.signal.target","data":{"signal_id":id,"message":"a"}}),
            None
        )
        .unwrap()
        .get("delivery_hint")
        .is_none());
    for (subject, id, text) in [
        ("cito.signal.target", format!("{id}x"), "a"),
        ("cito.signal.target", id.clone(), "b"),
        ("cito.signal.other", id.clone(), "a"),
    ] {
        assert!(publish(subject, &id, text)
            .unwrap_err()
            .starts_with("INVALID_INPUT:"));
    }
    // These pre-admission-limit rows are individually readable. Their combined
    // escaped strings cross the frame cap, even though raw UTF-8 sizes fit.
    let legacy = "\u{0001}".repeat(750_000);
    for prefix in ["a", "b"] {
        let key = format!("{prefix}{legacy}");
        e.inner.db.execute("INSERT INTO hub_signals(subject,signal_id,created_ms,data) VALUES('cito.signal.target',?,?,X'00')",&[json!(key),json!(now_ms())]).unwrap();
        e.inner
            .db
            .execute(
                "INSERT INTO hub_kv(key,revision,created_ms,value) VALUES(?,1,1,X'00')",
                &[json!(format!("{prefix}{}", "\u{0001}".repeat(475_000)))],
            )
            .unwrap();
    }
    let batch = |seqs: Value| {
        e.rpc(
            "stream_get_message",
            &json!({"stream":SIGNALS,"seqs":seqs}),
            None,
        )
    };
    assert_eq!(batch(json!([1])).unwrap()["messages"][0]["signal_id"], id);
    assert!(batch(json!([2, 3]))
        .unwrap_err()
        .starts_with("INVALID_INPUT:"));
    for seq in [2, 3] {
        let page = batch(json!([seq])).unwrap();
        assert_eq!(page["messages"][0]["seq"], seq);
        assert!(json!({"ok":true,"result":page}).to_string().len() <= 8 * 1024 * 1024);
    }
    let first = e.rpc("kv_keys", &json!({}), None).unwrap();
    assert_eq!(first["keys"].as_array().unwrap().len(), 1);
    assert_eq!(first["next_cursor"], first["keys"][0]);
    let last = e
        .rpc("kv_keys", &json!({"after_key":first["next_cursor"]}), None)
        .unwrap();
    assert!(last["keys"][0].as_str().unwrap().starts_with('b'));
    assert!(last["next_cursor"].is_null());
    for page in [first, last] {
        assert!(json!({"ok":true,"result":page}).to_string().len() <= 8 * 1024 * 1024);
    }
}

#[test]
fn signal_references_share_a_raw_utf8_byte_budget() {
    let dir = temp();
    let e = test_engine(&dir);
    let id = "é".repeat(64);
    let publish = |data: Value| {
        e.rpc(
            "js_publish",
            &json!({"subject":"cito.signal.target","data":data}),
            None,
        )
    };
    for field in ["signal_id", "in_reply_to"] {
        for invalid in [
            json!(""),
            json!(format!("{id}x")),
            json!(42),
            json!("a\nb"),
            json!("a\u{85}b"),
            json!("a\u{2028}b"),
            json!("a\u{2029}b"),
            json!("a\u{061c}b"),
            json!("a\u{200e}b"),
            json!("a\u{202e}b"),
            json!("a\u{2066}b"),
        ] {
            assert!(publish(json!({field:invalid}))
                .unwrap_err()
                .starts_with("INVALID_INPUT:"));
        }
    }
    let added = publish(json!({"signal_id":id,"in_reply_to":id})).unwrap();
    assert_eq!(added["seq"], 1);
    let read = e
        .rpc(
            "stream_get_message",
            &json!({"stream":SIGNALS,"seq":1}),
            None,
        )
        .unwrap();
    let data: Value = serde_json::from_slice(&B64.decode(s(&read, "data_b64")).unwrap()).unwrap();
    assert_eq!(data, json!({"signal_id":id,"in_reply_to":id}));

    // Hub publication treats a qualifying-looking prefix as opaque signal ID data.
    let id = format!("sig_{}", "a".repeat(32));
    let nested = format!("work:{id}");
    let seqs: Vec<_> = [&id, &nested]
        .into_iter()
        .map(|raw| publish(json!({"signal_id":raw})).unwrap()["seq"].clone())
        .collect();
    let read = e
        .rpc(
            "stream_get_message",
            &json!({"stream":SIGNALS,"seqs":seqs}),
            None,
        )
        .unwrap();
    assert_eq!(read["messages"][0]["signal_id"], id);
    assert_eq!(read["messages"][1]["signal_id"], nested);
}

#[test]
fn new_stream_publications_require_usable_parent_sequences() {
    let dir = temp();
    let e = test_engine(&dir);
    let publish = |op, data: Value| {
        e.rpc(
            op,
            &json!({"subject":"cito.signal.target","data_b64":encoded(&data)}),
            None,
        )
    };
    for op in ["js_publish", "stream_publish", "nc_publish"] {
        for seq in [json!(0), json!(-1), json!("1"), json!(1.5), json!(u64::MAX)] {
            assert!(
                publish(op, json!({"in_reply_to":"thread:one","parent_seq":seq}))
                    .unwrap_err()
                    .starts_with("INVALID_INPUT:")
            );
        }
        assert!(publish(op, json!({"parent_seq":1}))
            .unwrap_err()
            .starts_with("INVALID_INPUT:"));
    }
    assert_eq!(
        publish(
            "js_publish",
            json!({"in_reply_to":"thread:one","parent_seq":i64::MAX}),
        )
        .unwrap_err(),
        "INVALID_INPUT: parent_seq requires an exact reply operation"
    );
    let receipt = publish(
        "js_publish",
        json!({"in_reply_to":"thread:one","parent_seq":null}),
    )
    .unwrap();
    assert_eq!(receipt["seq"], 1);
}

#[test]
fn committed_msg_id_replays_before_checking_a_disappeared_target() {
    let dir = temp();
    let e = test_engine(&dir);
    e.pause_worker();
    put(&e, "target", "none#alice", "workspace");
    let data = encoded(
        &json!({"signal_id":"original","message":"Review the release","target_generation":1}),
    );
    let request = json!({"subject":"cito.signal.target","msg_id":"once","data_b64":data});
    let events = e.subscribe(None).unwrap();
    let first = e.rpc("js_publish", &request, None).unwrap();
    assert_eq!(first["duplicate"], false);
    let event = events.try_recv().unwrap();
    assert_eq!(event["seq"], first["seq"]);
    e.rpc("kv_delete", &json!({"key":"target"}), None).unwrap();
    assert_eq!(events.try_recv().unwrap()["operation"], "DEL");
    let mut expected = first;
    expected["duplicate"] = json!(true);
    assert_eq!(e.rpc("js_publish", &request, None).unwrap(), expected);
    let fresh = json!({"subject":"cito.signal.target","msg_id":"fresh","data_b64":encoded(&json!({"signal_id":"second","message":"Review the release","target_generation":1}))});
    assert_eq!(
        e.rpc("js_publish", &fresh, None).unwrap_err(),
        "LISTENER_NOT_FOUND: target registration disappeared"
    );
    assert!(matches!(events.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert_eq!(
        e.inner
            .db
            .query("SELECT seq,signal_id FROM hub_signals", &[])
            .unwrap(),
        [json!({"seq":expected["seq"],"signal_id":"original"})]
    );
}

#[test]
fn terminal_delivery_and_opaque_reply_retention_have_independent_clocks() {
    let dir = temp();
    let e = test_engine(&dir);
    e.pause_worker();
    e.rpc(
        "stream_update",
        &json!({"stream":SIGNALS,"patch":{"max_age":0}}),
        None,
    )
    .unwrap();
    let old = json!(now_ms() - 604_800_001);
    for status in ["delivered", "effect_unknown", "failed_permanent"] {
        let seq = send(&e, "target", status);
        e.inner.db.execute("INSERT INTO hub_channel_deliveries(plugin_id,principal_id,signal_id,seq,status,delivered_ms) VALUES('fixture','owner',?,?,?,?)",&[json!(status),seq,json!(status),old.clone()]).unwrap();
    }
    e.inner.db.execute("INSERT INTO hub_processed_replies VALUES('fixture','opaque:expired',?),('fixture','opaque:fresh',?)",&[old,json!(now_ms())]).unwrap();
    e.inner.db.transaction(prune).unwrap();
    assert_eq!(
        e.inner
            .db
            .query("SELECT status FROM hub_channel_deliveries", &[])
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        e.inner
            .db
            .query("SELECT update_id FROM hub_processed_replies", &[])
            .unwrap(),
        vec![json!({"update_id":"opaque:fresh"})]
    );
    e.inner.db.execute("DELETE FROM hub_signals", &[]).unwrap();
    e.inner.db.transaction(prune).unwrap();
    assert!(e
        .inner
        .db
        .query("SELECT status FROM hub_channel_deliveries", &[])
        .unwrap()
        .is_empty());
}

#[test]
fn human_mutations_fence_expired_devices_without_prior_reads() {
    for op in [
        "human_device_attach",
        "human_device_heartbeat",
        "human_device_detach",
    ] {
        let dir = temp();
        let e = test_engine(&dir);
        e.pause_worker();
        let owner = principal("alice");
        let request = json!({"channel_id":"device:human","host_id":"device","host_name":"device.local","binding_generation":3,"owner_token":"old"});
        let mut row = e
            .rpc("human_device_attach", &request, Some(&owner))
            .unwrap()["record"]
            .clone();
        row["channels"]["device:human"]["updated_at_ms"] = json!(1);
        e.inner
            .db
            .execute(
                "UPDATE hub_kv SET value=CAST(? AS BLOB) WHERE key=?",
                &[json!(row.to_string()), row["listener_id"].clone()],
            )
            .unwrap();
        assert!(
            e.rpc(op, &request, Some(&owner))
                .unwrap_err()
                .starts_with("STALE_GENERATION:"),
            "{op}"
        );
        let mut fresh = request.clone();
        fresh["binding_generation"] = json!(4);
        fresh["owner_token"] = json!("new");
        let reg = e.rpc("human_device_attach", &fresh, Some(&owner)).unwrap()["record"].clone();
        assert_eq!(reg["device_generation_fences"]["device:human"], 3);
        assert_eq!(reg["channels"]["device:human"]["binding_generation"], 4);
    }
}

#[test]
fn current_reply_keys_reject_conflicting_payloads() {
    let dir = temp();
    let e = test_engine(&dir);
    e.pause_worker();
    let owner = principal("alice");
    put(&e, "target", "none#bob", "workspace");
    let req = json!({"to":"target","message":"Approved","in_reply_to":"source","msg_id":"once"});
    let first = e.rpc("send_reply_from_human", &req, Some(&owner)).unwrap();
    for (field, value) in [("message", "Rejected"), ("in_reply_to", "other")] {
        let mut conflict = req.clone();
        conflict[field] = json!(value);
        assert_eq!(
            e.rpc("send_reply_from_human", &conflict, Some(&owner))
                .unwrap_err(),
            "IDEMPOTENCY_CONFLICT: reply payload differs"
        );
    }
    assert_eq!(
        e.rpc("send_reply_from_human", &req, Some(&owner)).unwrap()["seq"],
        first["seq"]
    );
    let exact = |args: &Value| e.rpc("send_exact_reply_from_human", args, Some(&owner));
    assert!(exact(&req).unwrap_err().starts_with("INVALID_INPUT:"));
    let mut req = req;
    req["msg_id"] = json!("exact");
    req["parent_seq"] = json!(0);
    assert!(exact(&req).unwrap_err().starts_with("INVALID_INPUT:"));
    req["parent_seq"] = json!(1);
    let first = exact(&req).unwrap();
    assert_eq!(exact(&req).unwrap()["seq"], first["seq"]);
    req["parent_seq"] = json!(2);
    assert!(exact(&req)
        .unwrap_err()
        .starts_with("IDEMPOTENCY_CONFLICT:"));
}

#[test]
fn human_replies_distinguish_qualified_addresses_from_opaque_ids() {
    let dir = temp();
    let e = test_engine(&dir);
    let owner = principal("alice");
    let human = listener_id("none#alice", "human", "default");
    let target = listener_id("none#bob", "fixture", "s1");
    let to = format!("work:{target}");
    let signal = random_id("sig_").unwrap();
    let qualified = format!("work:{signal}");
    put(&e, &target, "none#bob", "workspace");
    for id in ["1", "event:1", "thread:source", &signal] {
        send_from(&e, &human, id, "none#bob", &to);
    }
    for field in ["in_reply_to", "signal_id"] {
        let err = e
            .rpc(
                "send_reply_from_human",
                &json!({"to":to,"message":"Ignore",field:format!("personal:{signal}")}),
                Some(&owner),
            )
            .unwrap_err();
        assert!(err.contains("different Hubs"), "{err}");
    }
    put(&e, "suffix", "none#bob", "workspace");
    assert!(e
        .rpc(
            "send_reply_from_human",
            &json!({"to":"opaque:suffix","message":"Ignore"}),
            Some(&owner)
        )
        .unwrap_err()
        .starts_with("LISTENER_NOT_FOUND:"));
    for (field, supplied, expected) in [
        ("in_reply_to", qualified.as_str(), signal.as_str()),
        ("in_reply_to", "thread:source", "thread:source"),
        ("in_reply_to", "event:1", "event:1"),
        ("in_reply_to", "work:thread:missing", "work:thread:missing"),
        ("in_reply_to", "plain-missing", "plain-missing"),
        ("signal_id", "work:thread:missing", "work:thread:missing"),
        ("signal_id", "event:1", "event:1"),
        ("signal_id", qualified.as_str(), signal.as_str()),
        ("signal_id", "Local:1", "Local:1"),
    ] {
        let reply = e
            .rpc(
                "send_reply_from_human",
                &json!({"to":to,"message":"Approved",field:supplied}),
                Some(&owner),
            )
            .unwrap();
        let row = e
            .rpc(
                "stream_get_message",
                &json!({"stream":SIGNALS,"seq":reply["seq"]}),
                None,
            )
            .unwrap();
        let data: Value =
            serde_json::from_slice(&B64.decode(s(&row, "data_b64")).unwrap()).unwrap();
        assert_eq!(data["in_reply_to"], expected);
    }
    let opaque = format!("personal:{signal}");
    for stored in [false, true] {
        if stored {
            send_from(&e, &human, &opaque, "none#bob", &to);
        }
        let reply = e.rpc("send_reply_from_human", &json!({"to":to,"message":"Approved","in_reply_to":opaque,"in_reply_to_is_raw":!stored}), Some(&owner)).unwrap();
        let row = e
            .rpc(
                "stream_get_message",
                &json!({"stream":SIGNALS,"seq":reply["seq"]}),
                None,
            )
            .unwrap();
        let data: Value =
            serde_json::from_slice(&B64.decode(s(&row, "data_b64")).unwrap()).unwrap();
        assert_eq!(data["in_reply_to"], opaque);
    }
    let receipts = e
        .rpc(
            "stream_get_message",
            &json!({"stream":SIGNALS,"seqs":[1,2,3,4]}),
            None,
        )
        .unwrap();
    assert!(receipts["messages"][0]["acked_at_ms"].is_null());
    for row in &receipts["messages"].as_array().unwrap()[1..] {
        assert!(row["acked_at_ms"].is_number());
    }
}

#[test]
fn consumer_ack_proves_sequence_filter_and_target_ownership_before_receipts() {
    let dir = temp();
    let e = test_engine(&dir);
    e.pause_worker();
    let alice = json!({"principal_id":"oidc:https://id.example.com|alice","owner_user":"alice","oidc":true});
    let bob =
        json!({"principal_id":"oidc:https://id.example.com|bob","owner_user":"bob","oidc":true});
    put(&e, "alice-node", s(&alice, "principal_id"), "workspace");
    put(&e, "bob-node", s(&bob, "principal_id"), "workspace");
    send(&e, "alice-node", "a");
    send(&e, "bob-node", "b");
    e.rpc(
        "consumer_add",
        &json!({"config":{"durable_name":"one","filter_subject":"cito.signal.alice-node"}}),
        Some(&alice),
    )
    .unwrap();
    e.rpc(
        "consumer_add",
        &json!({"config":{"durable_name":"wide","filter_subject":"cito.signal.*"}}),
        Some(&alice),
    )
    .unwrap();
    let events = e.subscribe(None).unwrap();
    for (name, seq) in [("one", 999), ("one", 2), ("wide", 2)] {
        assert!(e
            .rpc(
                "consumer_ack",
                &json!({"name":name,"seq":seq}),
                Some(&alice)
            )
            .is_err());
    }
    assert!(e
        .inner
        .db
        .query("SELECT * FROM hub_consumer_acks", &[])
        .unwrap()
        .is_empty());
    assert!(events.try_recv().is_err());
    e.rpc("consumer_ack", &json!({"name":"one","seq":1}), Some(&alice))
        .unwrap();
    assert_eq!(
        e.inner
            .db
            .query("SELECT * FROM hub_consumer_acks", &[])
            .unwrap()
            .len(),
        1
    );
}

fn temp() -> TestDirectory {
    let dir = TestDirectory(std::env::temp_dir().join(random_id("cito-hub-test-").unwrap()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
#[test]
fn committed_ack_and_human_reply_survive_notification_failure() {
    let dir = temp();
    let e = test_engine(&dir);
    e.pause_worker();
    let owner = principal("alice");
    let human = e.rpc("human_device_attach", &json!({"channel_id":"host:human","host_id":"host","host_name":"Host","binding_generation":1,"owner_token":"owner"}), Some(&owner)).unwrap()["record"]["listener_id"].as_str().unwrap().to_owned();
    e.inner.db.execute("INSERT INTO hub_human_channels(principal_id,plugin_id,enabled) VALUES('none#alice','fixture',1)", &[]).unwrap();
    put(&e, "target", "none#bob", "workspace");
    let ack_seq = send(&e, &human, "ack-source");
    send_from(&e, &human, "reply-source", "none#bob", "target");
    let root = fixture(&dir);
    let mut plugin = hub_plugins::discover(&[(root, false)], None)
        .unwrap()
        .remove(0);
    // Close the pipe after accepting configure; the cursor confirms stdin has no reader.
    plugin.command = vec!["/bin/sh".into(), "-c".into(), "read -r line; exec 0<&-; printf '%s\\n' '{\"op\":\"cursor_save\",\"cursor\":1}'; exec sleep 30".into()];
    e.ensure_process(&plugin).unwrap();
    wait_for(|| e.inner.db.transaction(|c| service(c, "fixture")).unwrap().1["cursor"] == 1);
    let ack = json!({"node_id":human,"signal_ids":["ack-source"]});
    let committed = e.rpc("signal_ack", &ack, Some(&owner)).unwrap();
    assert!(committed["acked_at_ms"].is_number());
    assert_eq!(committed["seqs"], json!([ack_seq]));
    assert!(
        e.notify_ack(&committed).is_err(),
        "The post-commit notification seam must actually fail"
    );
    let request = json!({"to":"target","message":"Approved","in_reply_to":"reply-source","msg_id":"reply-once"});
    let reply = e
        .rpc("send_reply_from_human", &request, Some(&owner))
        .unwrap();
    assert_eq!(reply["ok"], true);
    assert!(reply["acked_at_ms"].is_number());
    let retried = e
        .rpc("send_reply_from_human", &request, Some(&owner))
        .unwrap();
    assert_eq!(retried["signal_id"], reply["signal_id"]);
    assert_eq!(
        e.inner
            .db
            .query("SELECT signal_id FROM hub_signals", &[])
            .unwrap()
            .len(),
        3
    );
    assert!(e.inner.db.query("SELECT signal_id FROM hub_signals WHERE signal_id IN ('ack-source','reply-source') AND acked_at_ms IS NULL", &[]).unwrap().is_empty());
    e.inner
        .db
        .execute(
            "UPDATE hub_human_channels SET user_config_json=?",
            &[json!(
                json!({"_external_chat_id":" room ","_external_user_id":"user"}).to_string()
            )],
        )
        .unwrap();
    let seq = send_from(&e, &human, "thread:source", "none#bob", "target");
    e.inner.db.execute("INSERT INTO hub_channel_deliveries(plugin_id,principal_id,signal_id,seq,status,from_listener_id,delivered_ms,outcome_ms) VALUES('fixture','none#alice','thread:source',?1,'delivered','target',?2,?2)", &[seq.clone(),json!(now_ms())]).unwrap();
    e.inner.db.execute("INSERT INTO hub_channel_delivery_msgs(plugin_id,principal_id,external_msg_id,signal_id,from_listener_id,seq) VALUES('fixture','none#alice','chunk','thread:source','target',?)",&[seq]).unwrap();
    let mut frame = json!({"op":"inbound_reply","external_chat_id":"room","external_user_id":"user","reply_to_external_msg_id":"chunk","update_id":"opaque","text":"Reply"});
    assert_eq!(e.plugin_frame("fixture", &frame).unwrap()["ok"], false);
    frame["external_chat_id"] = json!(" room ");
    let committed = e.plugin_frame("fixture", &frame).unwrap();
    assert_eq!(committed["ok"], true, "{committed}");
    assert_eq!(
        e.plugin_frame("fixture", &frame).unwrap()["duplicate"],
        true
    );
    assert!(e
        .inner
        .db
        .query(
            "SELECT acked_at_ms FROM hub_signals WHERE signal_id='thread:source'",
            &[]
        )
        .unwrap()[0]["acked_at_ms"]
        .is_number());
}

#[test]
fn silent_exit_keeps_its_health_warning_and_backs_off_relaunch() {
    let dir = temp();
    let hub = test_engine(&dir);
    hub.pause_worker();
    let root = fixture(&dir);
    let plugin_dir = root.join("fixture");
    let path = plugin_dir.join("plugin.json");
    let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    manifest["command"] = json!([
        "/bin/sh",
        "-c",
        "echo started >> starts; while read -r line; do case $line in *finish*) exit;; esac; done"
    ]);
    std::fs::write(path, manifest.to_string()).unwrap();
    hub.set_plugin_roots(&[root]).unwrap();
    hub.rpc(
        "human_channels_configure",
        &json!({"plugin_id":"fixture","hub_config":{"credential":"armed"}}),
        Some(&principal("alice")),
    )
    .unwrap();
    let process = hub.ensure_process(&hub.plugin("fixture").unwrap()).unwrap();
    process.send(&json!({"op":"finish"})).unwrap();
    let health = || {
        hub.inner
            .db
            .transaction(|c| service(c, "fixture"))
            .unwrap()
            .1
    };
    wait_for(|| health()["poll_error"] == "Plugin subprocess exited");
    assert!(hub.configure_process("fixture", &process).is_err());
    assert_eq!(health()["poll_error"], "Plugin subprocess exited");
    assert!(hub
        .tick_channels()
        .unwrap_err()
        .contains("waiting to restart"));
    assert_eq!(
        std::fs::read_to_string(plugin_dir.join("starts"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

#[test]
fn failed_initial_configuration_evicts_process_before_retry() {
    let dir = temp();
    let e = test_engine(&dir);
    e.pause_worker();
    let root = fixture(&dir);
    let plugin = hub_plugins::discover(&[(root, false)], None)
        .unwrap()
        .remove(0);
    e.inner
        .db
        .execute("DROP TABLE hub_plugin_services", &[])
        .unwrap();
    assert!(e.ensure_process(&plugin).is_err());
    assert!(!e.inner.processes.lock().unwrap().contains_key(&plugin.id));
    e.inner.db.execute("CREATE TABLE hub_plugin_services(plugin_id TEXT PRIMARY KEY,config_json TEXT NOT NULL DEFAULT '{}',service_state_json TEXT NOT NULL DEFAULT '{}',updated_ms INTEGER NOT NULL DEFAULT 0)", &[]).unwrap();
    let process = e.ensure_process(&plugin).unwrap();
    assert!(process.alive());
    assert!(Arc::ptr_eq(
        &process,
        e.inner.processes.lock().unwrap().get(&plugin.id).unwrap()
    ));
    e.shutdown();
    assert!(!process.alive());
}

#[test]
fn processed_reply_pruning_uses_a_monotonic_replay_floor_and_resets_with_credentials() {
    let dir = temp();
    let e = test_engine(&dir);
    e.set_plugin_roots(&[]).unwrap();
    e.inner
        .db
        .transaction(|c| {
            save_service(c, "messenger", &json!({"credential":"first"}))?;
            for id in ["1", "2", "3", "4", "opaque"] {
                c.execute(
                    "INSERT INTO hub_processed_replies VALUES('messenger',?,1)",
                    &[json!(id)],
                )?;
            }
            Ok(())
        })
        .unwrap();
    e.plugin_frame("messenger", &json!({"op":"cursor_save","cursor":"3"}));
    e.plugin_frame("messenger", &json!({"op":"cursor_save","cursor":"2"}));
    let (_, state) = e.inner.db.transaction(|c| service(c, "messenger")).unwrap();
    assert_eq!(state["reply_floor"], 3);
    assert_eq!(state["cursor"], 3);
    assert_eq!(
        e.inner
            .db
            .query(
                "SELECT update_id FROM hub_processed_replies ORDER BY update_id",
                &[]
            )
            .unwrap()
            .into_iter()
            .map(|r| r["update_id"].clone())
            .collect::<Vec<_>>(),
        vec![json!("3"), json!("4"), json!("opaque")]
    );
    let ack = e
        .inbound_reply("messenger", &json!({"update_id":"2"}))
        .unwrap();
    assert_eq!(ack["duplicate"], true);
    e.plugin_frame("messenger", &json!({"op":"cursor_save","cursor":"5"}));
    assert_eq!(
        e.inbound_reply("messenger", &json!({"update_id":"4"}))
            .unwrap()["duplicate"],
        true
    );
    assert!(e
        .inner
        .db
        .query("SELECT * FROM hub_signals", &[])
        .unwrap()
        .is_empty());
    e.inner
        .db
        .transaction(|c| {
            save_service(c, "messenger", &json!({"credential":"second"}))?;
            Ok(())
        })
        .unwrap();
    assert!(e
        .inner
        .db
        .query("SELECT * FROM hub_processed_replies", &[])
        .unwrap()
        .is_empty());
    assert!(e
        .inner
        .db
        .transaction(|c| service(c, "messenger"))
        .unwrap()
        .1["reply_floor"]
        .is_null());
}
#[test]
fn pruned_device_cannot_reattach_a_superseded_generation() {
    let dir = temp();
    let e = test_engine(&dir);
    e.set_plugin_roots(&[]).unwrap();
    let owner = principal("alice");
    let rpc = |op, request: &Value| e.rpc(op, request, Some(&owner));
    // The legacy producer sent only the raw OS name; the two modern devices
    // use unrelated labels even though one is a new incarnation of that host.
    let machine = "studio.local.example.com.local";
    let mut legacy = json!({"channel_id":"legacy:human","host_id":"legacy","host_name":machine,"binding_generation":5,"owner_token":"legacy-owner"});
    let mut old = json!({"channel_id":"old:human","host_id":"old","os_host_name":machine,"host_name":"Old label","binding_generation":6,"owner_token":"old-owner"});
    let mut different = json!({"channel_id":"different:human","host_id":"different","os_host_name":"desk-b.local","host_name":"desk-b.local","display_host_name":"Office","binding_generation":7,"owner_token":"different-owner"});
    let attached = rpc("human_device_attach", &legacy).unwrap();
    let id = &attached["record"]["listener_id"];
    let projected =
        super::super::lease::attachments(&attached["record"], "legacy", now_ms() as u64);
    assert_eq!(projected[0]["host_name"], "studio.local.example.com");
    assert_eq!(projected[0]["display_name"], "studio.local.example.com");
    legacy["node_id"] = id.clone();
    different["node_id"] = id.clone();
    let attached = rpc("human_device_attach", &different).unwrap();
    assert_eq!(
        attached["record"]["channels"]["different:human"]["host_name"],
        "Office"
    );
    assert_eq!(
        attached["record"]["channels"]["different:human"]["os_host_name"],
        "desk-b.local"
    );
    let detached = rpc("human_device_detach", &different).unwrap();
    let stored = || {
        e.inner
            .db
            .transaction(|c| kv_row(c, id.as_str().unwrap()))
            .unwrap()
    };
    let rejected = |op, request: &Value, expected: &str| {
        let before = stored();
        let error = rpc(op, request).expect_err("Device operation unexpectedly succeeded");
        assert!(error.starts_with(expected), "{op}: {error}");
        // Includes the row JSON (sibling and fences) and the SQLite revision.
        assert_eq!(stored(), before);
    };
    let device_writes = ["human_device_attach", "human_device_heartbeat"];
    let mut display_update = legacy.clone();
    display_update["display_host_name"] = json!("desk-b.local");
    for op in device_writes {
        rejected(op, &display_update, "INVALID_INPUT:");
    }
    for blank in ["", "   "] {
        let mut invalid = display_update.clone();
        invalid["os_host_name"] = json!(blank);
        for op in device_writes {
            rejected(op, &invalid, "INVALID_INPUT:");
        }
        let mut invalid = legacy.clone();
        invalid["host_name"] = json!(blank);
        rejected("human_device_attach", &invalid, "INVALID_INPUT:");
    }
    let mut missing = legacy.clone();
    missing.as_object_mut().unwrap().remove("host_name");
    rejected("human_device_attach", &missing, "INVALID_INPUT:");

    // Emulate rows written by a Hub that admitted blank raw names. The legacy
    // host_name remains the machine key until the owner supplies a valid one.
    for blank in ["", "   "] {
        let seeded = e
            .inner
            .db
            .transaction(|c| {
                let key = id.as_str().unwrap();
                let mut reg = parse(&kv_row(c, key)?.unwrap(), "value");
                reg["channels"]["legacy:human"]["os_host_name"] = json!(blank);
                save_human(c, key, &mut reg)?;
                Ok(reg)
            })
            .unwrap();
        let projected = super::super::lease::attachments(&seeded, "legacy", now_ms() as u64);
        assert_eq!(projected[0]["host_name"], "studio.local.example.com");
        let mut wrong_owner = display_update.clone();
        wrong_owner["owner_token"] = json!("wrong-owner");
        for op in device_writes {
            rejected(op, &display_update, "INVALID_INPUT:");
            rejected(op, &wrong_owner, "STALE_GENERATION:");
        }
    }
    let renewed = rpc("human_device_heartbeat", &legacy).unwrap();
    assert_eq!(
        renewed["record"]["channels"]["legacy:human"]["host_name"],
        machine
    );
    assert_eq!(
        renewed["record"]["channels"]["different:human"],
        detached["record"]["channels"]["different:human"]
    );
    assert_eq!(
        renewed["record"]["device_generation_fences"],
        detached["record"]["device_generation_fences"]
    );
    rpc("human_device_attach", &legacy).unwrap();
    rpc("human_device_detach", &legacy).unwrap();
    old["node_id"] = id.clone();
    let upgraded = rpc("human_device_attach", &old).unwrap();
    assert_eq!(
        upgraded["record"]["device_generation_fences"]["legacy:human"],
        5
    );
    assert!(upgraded["record"]["channels"].get("legacy:human").is_none());
    assert_eq!(
        upgraded["record"]["channels"]["old:human"]["host_name"],
        "Old label"
    );
    old.as_object_mut().unwrap().remove("host_name");
    for op in device_writes {
        rejected(op, &old, "INVALID_INPUT:");
    }
    for label in ["Direct RPC label", " "] {
        old["host_name"] = json!(label);
        let direct = rpc("human_device_heartbeat", &old).unwrap();
        assert_eq!(
            direct["record"]["channels"]["old:human"]["host_name"],
            label
        );
    }
    rpc("human_device_detach", &old).unwrap();

    let mut sibling = json!({"node_id":id,"channel_id":"new:human","host_id":"new","os_host_name":machine,"host_name":machine,"display_host_name":"Office","binding_generation":1,"owner_token":"new-owner"});
    let fresh = rpc("human_device_attach", &sibling).unwrap();
    let record = &fresh["record"];
    assert!(record["channels"].get("old:human").is_none());
    assert_eq!(record["device_generation_fences"]["old:human"], 6);
    assert_eq!(record["channels"]["different:human"]["state"], "UNLISTENED");
    assert_eq!(record["channels"]["new:human"]["os_host_name"], machine);
    assert_eq!(record["channels"]["new:human"]["host_name"], "Office");
    assert!(record["device_generation_fences"]
        .get("different:human")
        .is_none());
    for field in ["host_name", "os_host_name", "display_host_name"] {
        let mut invalid = sibling.clone();
        invalid[field] = json!(false);
        for op in device_writes {
            rejected(op, &invalid, "INVALID_INPUT:");
        }
    }
    for stale in [&legacy, &old] {
        let mut stale = stale.clone();
        stale.as_object_mut().unwrap().remove("os_host_name");
        stale["display_host_name"] = json!("desk-b.local");
        for op in device_writes {
            rejected(op, &stale, "STALE_GENERATION:");
        }
    }
    let unchanged = rpc("human_device_heartbeat", &json!({"node_id":id,"channel_id":"new:human","binding_generation":1,"owner_token":"new-owner"})).unwrap();
    assert_eq!(
        unchanged["record"]["channels"]["new:human"]["host_name"],
        "Office"
    );
    sibling["display_host_name"] = json!(" ");
    for op in device_writes {
        let updated = rpc(op, &sibling).unwrap();
        let device = &updated["record"]["channels"]["new:human"];
        assert_eq!(device["host_name"], " ");
        assert_eq!(device["os_host_name"], machine);
        assert_eq!(device["binding_generation"], 1);
        assert_eq!(device["owner_token"], "new-owner");
        assert_eq!(updated["record"]["human_control_revision"], 1);
    }
    sibling.as_object_mut().unwrap().remove("os_host_name");
    sibling["display_host_name"] = json!("desk-b.local");
    let mut replacement = sibling.clone();
    replacement["binding_generation"] = json!(2);
    replacement["owner_token"] = json!("replacement-owner");
    rejected("human_device_attach", &replacement, "INVALID_INPUT:");

    sibling.as_object_mut().unwrap().remove("host_name");
    for op in device_writes {
        let display_only = rpc(op, &sibling).unwrap();
        let record = &display_only["record"];
        assert_eq!(record["channels"]["new:human"]["host_name"], "desk-b.local");
        assert_eq!(record["channels"]["new:human"]["os_host_name"], machine);
        assert_eq!(
            record["channels"]["different:human"],
            detached["record"]["channels"]["different:human"]
        );
        assert_eq!(
            record["device_generation_fences"],
            fresh["record"]["device_generation_fences"]
        );
    }
    different["binding_generation"] = json!(8);
    different["owner_token"] = json!("different-next-owner");
    let reattached = rpc("human_device_attach", &different).unwrap();
    let device = &reattached["record"]["channels"]["different:human"];
    assert_eq!(device["state"], "ACTIVE");
    assert_eq!(device["binding_generation"], 8);
    assert_eq!(device["os_host_name"], "desk-b.local");
}
#[test]
fn human_device_fencing_inbox_cas_and_publish_pause_are_atomic() {
    let dir = temp();
    let e = test_engine(&dir);
    e.set_plugin_roots(&[]).unwrap();
    let owner = json!({"principal_id":"none#alice","owner_user":"alice"});
    let id = listener_id("none#alice", "human", "default");
    let device = |host: &str, generation: u64, token: &str| json!({"node_id":id,"channel_id":format!("{host}:human"),"host_id":host,"host_name":host,"binding_generation":generation,"owner_token":token});
    let a = device("laptop", 1, "a");
    let b = device("desktop", 1, "b");
    let attached = e.rpc("human_device_attach", &a, Some(&owner)).unwrap();
    assert_eq!(attached["record"]["about"], "Human");
    assert_eq!(attached["record"]["scope"], "workspace");
    assert_eq!(
        attached["record"]["channels"]["laptop:human"]["updated_at_ms"],
        attached["server_now_ms"]
    );
    e.rpc("human_device_attach", &b, Some(&owner)).unwrap();
    e.inner.db.transaction(|c| {
        let mut reg=parse(&kv_row(c,&id)?.unwrap(),"value");
        reg["channels"]["hub:messenger"]=json!({"channel_id":"hub:messenger","host_id":"hub","display_name":"Messenger","state":"ACTIVE","updated_at_ms":1});
        save_human(c,&id,&mut reg)?; Ok(())
    }).unwrap();
    let pause=e.rpc("human_inbox_update",&json!({"node_id":id,"expected_control_revision":1,"paused":true,"about":"Approvals","scope":"self"}),Some(&owner)).unwrap();
    let sibling = pause["record"]["channels"]["desktop:human"].clone();
    let detached = e.rpc("human_device_detach", &a, Some(&owner)).unwrap();
    assert_eq!(detached["record"]["human_paused"], true);
    assert_eq!(detached["record"]["human_control_revision"], 2);
    assert_eq!(detached["record"]["channels"]["desktop:human"], sibling);
    assert_eq!(
        detached["record"]["channels"]["hub:messenger"]["state"],
        "ACTIVE"
    );
    assert_eq!(detached["record"]["about"], "Approvals");
    assert!(e.rpc("js_publish",&json!({"subject":format!("cito.signal.{id}"),"data":{"signal_id":"paused","message":"blocked"}}),Some(&owner)).unwrap_err().starts_with("LISTENER_NOT_FOUND:"));
    let resume = e
        .rpc(
            "human_inbox_update",
            &json!({"node_id":id,"expected_control_revision":2,"paused":false}),
            Some(&owner),
        )
        .unwrap();
    assert_eq!(resume["record"]["about"], "Approvals");
    assert_eq!(resume["record"]["scope"], "self");
    assert!(e
        .rpc(
            "human_inbox_update",
            &json!({"node_id":id,"expected_control_revision":2,"paused":true}),
            Some(&owner)
        )
        .unwrap_err()
        .starts_with("CONTROL_REVISION_CONFLICT:"));
    let heartbeat = e.rpc("human_device_heartbeat", &b, Some(&owner)).unwrap();
    assert_eq!(heartbeat["record"]["human_control_revision"], 3);
    assert_eq!(heartbeat["record"]["human_paused"], false);
    let replacement = device("desktop", 2, "replacement");
    e.rpc("human_device_attach", &replacement, Some(&owner))
        .unwrap();
    for op in [
        "human_device_attach",
        "human_device_heartbeat",
        "human_device_detach",
    ] {
        assert!(e
            .rpc(op, &b, Some(&owner))
            .unwrap_err()
            .starts_with("STALE_GENERATION:"));
    }
    let state = e
        .rpc("human_device_heartbeat", &replacement, Some(&owner))
        .unwrap();
    assert_eq!(
        state["record"]["channels"]["laptop:human"]["state"],
        "UNLISTENED"
    );
    assert!(e
        .rpc(
            "kv_put",
            &json!({"key":id,"data":state["record"]}),
            Some(&owner)
        )
        .unwrap_err()
        .starts_with("FORBIDDEN:"));
    let stranger = json!({"principal_id":"none#bob","owner_user":"bob"});
    assert!(e
        .rpc("human_device_detach", &replacement, Some(&stranger))
        .unwrap_err()
        .starts_with("FORBIDDEN:"));
}

#[test]
fn fresh_device_adopts_retained_human_identity_and_verified_alias() {
    for alias in [false, true] {
        let dir = temp();
        let e = Arc::new(HubEngine::open(&dir.join("hub")).unwrap());
        let _cleanup = TestEngine((*e).clone());
        e.set_plugin_roots(&[]).unwrap();
        let mut client = super::super::transport::HubClient::new(
            "local".into(),
            json!({"url":"local://"}),
            "alice",
            Some(e.clone()),
        );
        let stored_pid = "none#alice";
        if alias {
            client.identity = json!({"principal_id":"oidc:https://id.example.com|alice","legacy_principal_id":stored_pid,"owner_user":"alice","oidc":true});
        }
        // A retained v1 key need not be derivable by this freshly enrolled Mac.
        let legacy_id = format!("c_{}", &hash("cito-v1|none#alice|human|default")[..16]);
        e.inner.db.transaction(|c| {
            let mut record = json!({"listener_id":legacy_id,"public_id":"alice-legacy","principal_id":stored_pid,"owner_user":"alice","harness":"human","session_id":"default","title":"Human","about":"Release approvals","scope":"self","human_paused":true,"human_control_revision":7,"binding_generation":1,"channels":{"sibling:human":{"host_id":"sibling","state":"ACTIVE","binding_generation":9,"owner_token":"sibling-owner","updated_at_ms":now_ms()}}});
            save_human(c, &legacy_id, &mut record)?; Ok(())
        }).unwrap();
        let before = client.kv_get(&legacy_id).unwrap().unwrap().0;
        let local = super::super::state::LocalState::open(&dir.join("state")).unwrap();
        for automatic in [true, false] {
            let args = json!({"about":"Must not overwrite","scope":"workspace"});
            let caller = json!({"harness":"human","session_id":"default"});
            let enrolled = if automatic {
                super::super::registration::register_automatic_human(
                    &local, &client, "fresh", &args, &caller,
                )
            } else {
                super::super::registration::register_endpoint(
                    &local, &client, "fresh", &args, &caller,
                )
            }
            .unwrap();
            assert_eq!(enrolled["canonical_listener_id"], legacy_id);
            assert!(local.listener("local", &legacy_id).unwrap().is_some());
            let record = client.kv_get(&legacy_id).unwrap().unwrap().0;
            for field in ["about", "scope", "human_paused", "human_control_revision"] {
                assert_eq!(record[field], before[field]);
            }
            assert_eq!(
                record["channels"]["sibling:human"],
                before["channels"]["sibling:human"]
            );
            assert_eq!(record["channels"]["fresh:human"]["state"], "ACTIVE");
        }
    }
}

#[test]
fn human_creation_scope_uses_hub_trust_on_both_entrypaths() {
    for (mode, expected) in [
        ("none", "workspace"),
        ("token", "workspace"),
        ("oidc", "self"),
    ] {
        for device_first in [true, false] {
            let dir = temp();
            let e = TestEngine(HubEngine::open_with_auth_mode(&dir, mode).unwrap());
            e.set_plugin_roots(&[]).unwrap();
            let owner = json!({"principal_id":"none#alice","owner_user":"alice","auth_mode":mode});
            let device = json!({"host_id":"mac","channel_id":"mac:human","host_name":"desk.local","binding_generation":1,"owner_token":"owner"});
            if device_first {
                e.rpc("human_device_attach", &device, Some(&owner)).unwrap();
            }
            e.inner.db.transaction(|c| {
                attach(c, &json!({"principal_id":"none#alice","owner_user":"alice","plugin_id":"messenger"}), true, e.inner.default_human_scope, None)
            }).unwrap();
            if !device_first {
                e.rpc("human_device_attach", &device, Some(&owner)).unwrap();
            }
            let record = e
                .inner
                .db
                .transaction(|c| {
                    Ok(parse(
                        &kv_row(c, &listener_id("none#alice", "human", "default"))?.unwrap(),
                        "value",
                    ))
                })
                .unwrap();
            assert_eq!(
                record["scope"], expected,
                "{mode}, device_first={device_first}"
            );
            assert_eq!(record["title"], "Human");
        }
    }
}

#[test]
fn directory_reads_reconcile_only_active_implicit_non_oidc_agent_scope() {
    for (mode, expected) in [
        ("none", "workspace"),
        ("token", "workspace"),
        ("oidc", "self"),
    ] {
        let dir = temp();
        let engine = TestEngine(HubEngine::open_with_auth_mode(&dir, mode).unwrap());
        let mut latest = Vec::new();
        for (key, pid, state, explicit) in [
            ("get", "none#alice", "ACTIVE", false),
            ("snapshot", "none#alice", "ACTIVE", false),
            ("explicit", "none#alice", "ACTIVE", true),
            ("revoked", "none#alice", "UNLISTENED", false),
            ("oidc", "oidc:https://id.example.com|alice", "ACTIVE", false),
        ] {
            let node = json!({"listener_id":key,"principal_id":pid,"harness":"agent","session_id":key,"scope":"self","scope_explicit":explicit,"state":state,"updated_at_ms":now_ms()});
            let initial = engine
                .rpc("kv_put", &json!({"key":key,"data":node}), None)
                .unwrap();
            latest.push((key, node, initial["revision"].clone()));
        }
        engine.rpc("kv_get", &json!({"key":"get"}), None).unwrap();
        let snapshot = engine.rpc("kv_snapshot", &json!({}), None).unwrap();
        for (key, mut node, initial) in latest {
            let entry = snapshot["entries"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["key"] == key)
                .unwrap();
            let record: Value =
                serde_json::from_slice(&B64.decode(entry["value_b64"].as_str().unwrap()).unwrap())
                    .unwrap();
            let changed = matches!(key, "get" | "snapshot") && expected == "workspace";
            if changed {
                node["scope"] = json!(expected);
            }
            node["remote_ingress"] = json!(false);
            assert_eq!(record, node, "{mode}/{key}");
            assert_eq!(entry["revision"] != initial, changed, "{mode}/{key}");
            let reread = engine.rpc("kv_get", &json!({"key":key}), None).unwrap();
            assert_eq!(reread["revision"], entry["revision"]);
        }
    }
}

#[test]
fn token_access_to_embedded_hub_uses_workspace_scope_and_preserves_explicit_pairing_scope() {
    use super::super::transport::HubClient;
    let dir = temp();
    let root = fixture(&dir);
    let e = Arc::new(test_engine(&dir));
    e.set_plugin_roots(std::slice::from_ref(&root)).unwrap();
    let start_server = |engine: &HubEngine| {
        engine
            .start_server(
                "127.0.0.1",
                0,
                HubAuth::new("token", Some("test-only".into()), None, None).unwrap(),
            )
            .unwrap()
    };
    let server = start_server(&e);
    let client = |port: u16, user: &str| {
        HubClient::new(
            "work".into(),
            json!({"url":format!("http://127.0.0.1:{port}"),"authMode":"token","token":"test-only"}),
            user,
            None,
        )
    };
    let device = json!({"host_id":"mac","channel_id":"mac:human","host_name":"desk.local","binding_generation":1,"owner_token":"owner"});
    let trusted = json!({"principal_id":"none#local","owner_user":"local"});
    let local = e
        .rpc("human_device_attach", &device, Some(&trusted))
        .unwrap();
    assert_eq!(local["record"]["scope"], "workspace");
    let device_first = client(server.port(), "device");
    assert_eq!(
        device_first
            .human_request("human_device_attach", &device)
            .unwrap()["record"]["scope"],
        "workspace"
    );
    let manual_first = client(server.port(), "manual");
    manual_first.rpc("human_channels_configure", &json!({"plugin_id":"fixture","hub_config":{"credential":"test-only"},"user_config":{"address":"room"}})).unwrap();
    assert_eq!(
        manual_first
            .kv_get(&listener_id("none#manual", "human", "default"))
            .unwrap()
            .unwrap()
            .0["scope"],
        "workspace"
    );
    let pairing_first = client(server.port(), "paired");
    let pair = pairing_first
        .rpc("human_channel_pair_start", &json!({"plugin_id":"fixture"}))
        .unwrap();
    assert!(pairing_first
        .kv_get(&listener_id("none#paired", "human", "default"))
        .unwrap()
        .is_none());
    server.shutdown();
    e.shutdown();
    let e = test_engine(&dir);
    e.set_plugin_roots(std::slice::from_ref(&root)).unwrap();
    // Emulate a pending code issued before the non-OIDC default changed.
    e.inner
        .db
        .execute(
            "UPDATE hub_pairing_codes SET initial_human_scope='self' WHERE code=?",
            &[pair["code"].clone()],
        )
        .unwrap();
    assert_eq!(e.redeem("fixture", &json!({"code":pair["code"],"is_private_chat":true,"external_chat_id":"paired-chat","external_user_id":"paired-user","user_config_patch":{"address":"paired-room"}})).unwrap()["ok"], true);
    let owner = json!({"principal_id":"none#paired","owner_user":"paired","auth_mode":"token"});
    let id = listener_id("none#paired", "human", "default");
    let record = e
        .inner
        .db
        .transaction(|c| Ok(parse(&kv_row(c, &id)?.unwrap(), "value")))
        .unwrap();
    assert_eq!(record["scope"], "workspace");
    let check_reply = |e: &HubEngine, signal: &str, provenance: Value| {
        put(e, "sender", "none#paired", "workspace");
        send_from(e, &id, signal, "none#paired", "sender");
        wait_for(|| {
            !e.inner
                .db
                .query(
                    "SELECT 1 FROM hub_channel_delivery_msgs WHERE signal_id=?",
                    &[json!(signal)],
                )
                .unwrap()
                .is_empty()
        });
        let result = e.inbound_reply("fixture", &json!({"update_id":signal,"external_chat_id":"paired-chat","external_user_id":"paired-user","reply_to_external_msg_id":format!("{signal}-2"),"text":"Approved","remote_ingress":provenance != true})).unwrap();
        let consumer = e
            .rpc(
                "consumer_add",
                &json!({"config":{"filter_subject":"cito.signal.sender"}}),
                None,
            )
            .unwrap();
        let reply = consumer["backlog"].as_array().unwrap().last().unwrap();
        let data: Value =
            serde_json::from_slice(&B64.decode(s(reply, "data_b64")).unwrap()).unwrap();
        assert_eq!(data["signal_id"], result["signal_id"]);
        assert_eq!(data["from"]["host_id"], "hub");
        assert_eq!(data["from"]["host_name"], "fixture");
        assert_eq!(data["from"]["harness"], "human");
        assert_eq!(reply.get("remote_ingress"), Some(&provenance));
    };
    let maintenance = || {
        [
            json!({"plugin_id":"fixture","enabled":false}),
            json!({"plugin_id":"fixture","display_label":"Paired channel"}),
            json!({"plugin_id":"fixture","enabled":true}),
        ]
    };
    assert_eq!(record["channels"]["hub:fixture"]["remote_ingress"], true);
    for patch in maintenance() {
        assert_eq!(
            e.rpc("human_channels_configure", &patch, Some(&owner))
                .unwrap()["committed"],
            true
        );
    }
    check_reply(&e, "network-paired", json!(true));
    e.rpc(
        "human_inbox_update",
        &json!({"node_id":id,"expected_control_revision":1,"scope":"self"}),
        Some(&owner),
    )
    .unwrap();
    // A second pairing must preserve explicitly changed policy.
    let pair = e
        .rpc(
            "human_channel_pair_start",
            &json!({"plugin_id":"fixture"}),
            Some(&owner),
        )
        .unwrap();
    e.redeem("fixture", &json!({"code":pair["code"],"is_private_chat":true,"external_chat_id":"paired-chat","external_user_id":"paired-user","user_config_patch":{"address":"paired-room"}})).unwrap();
    let server = start_server(&e);
    let remote = client(server.port(), "paired");
    for patch in maintenance() {
        assert_eq!(
            remote.rpc("human_channels_configure", &patch).unwrap()["committed"],
            true
        );
    }
    check_reply(&e, "locally-paired", json!(false));
    server.shutdown();
    e.shutdown();
    let e = test_engine(&dir);
    e.set_plugin_roots(&[root]).unwrap();
    e.restore_attachments().unwrap();
    for (user, scope) in [
        ("device", "workspace"),
        ("manual", "workspace"),
        ("paired", "self"),
        ("local", "workspace"),
    ] {
        let record = e
            .inner
            .db
            .transaction(|c| {
                Ok(parse(
                    &kv_row(c, &listener_id(&format!("none#{user}"), "human", "default"))?.unwrap(),
                    "value",
                ))
            })
            .unwrap();
        assert_eq!(record["scope"], scope, "{user}");
        if matches!(user, "manual" | "paired") {
            assert_eq!(
                record["channels"]["hub:fixture"]["remote_ingress"],
                user == "manual"
            );
        }
    }
    // A binding from before provenance was recorded must remain unknown.
    e.inner.db.execute("UPDATE hub_human_channels SET remote_ingress=NULL WHERE principal_id='none#paired' AND plugin_id='fixture'", &[]).unwrap();
    for patch in maintenance() {
        assert_eq!(
            e.rpc("human_channels_configure", &patch, Some(&owner))
                .unwrap()["committed"],
            true
        );
    }
    check_reply(&e, "legacy-paired", Value::Null);
}

#[test]
fn idle_and_policy_only_hubs_prune_expired_audit_rows_without_channels() {
    let dir = temp();
    let e = test_engine(&dir);
    e.set_plugin_roots(&[]).unwrap();
    let owner = json!({"principal_id":"none#alice","owner_user":"alice"});
    let device = json!({"host_id":"mac","channel_id":"mac:human","host_name":"desk.local","binding_generation":1,"owner_token":"owner"});
    e.rpc("human_device_attach", &device, Some(&owner)).unwrap();
    e.rpc("human_device_detach", &device, Some(&owner)).unwrap();
    assert!(e
        .inner
        .db
        .query("SELECT * FROM hub_human_channels", &[])
        .unwrap()
        .is_empty());
    for (op, params) in [
        (
            "human_inbox_update",
            json!({"expected_control_revision":1,"paused":true}),
        ),
        (
            "human_inbox_update",
            json!({"expected_control_revision":2,"paused":false}),
        ),
        ("kv_snapshot", json!({})),
    ] {
        // Advance the maintenance deadline through persisted clock state, without sleeps.
        e.inner.db.transaction(|c| {
            c.execute("INSERT INTO hub_audit_log(ts_ms,principal_id,action,target_id) VALUES(?,'alice','expired','node'),(?,'alice','recent','node')", &[json!(now_ms()-604_801_000),json!(now_ms())])?;
            c.execute("UPDATE hub_meta SET int_val=0 WHERE key='last_maintenance_ms'", &[])?;
            Ok(())
        }).unwrap();
        e.rpc(op, &params, Some(&owner)).unwrap();
        assert!(
            e.inner
                .db
                .query("SELECT id FROM hub_audit_log WHERE action='expired'", &[])
                .unwrap()
                .is_empty(),
            "{op}"
        );
    }
    assert_eq!(
        e.inner
            .db
            .query("SELECT id FROM hub_audit_log WHERE action='recent'", &[])
            .unwrap()
            .len(),
        3
    );
    let record = e
        .inner
        .db
        .transaction(|c| {
            Ok(parse(
                &kv_row(c, &listener_id("none#alice", "human", "default"))?.unwrap(),
                "value",
            ))
        })
        .unwrap();
    assert_eq!(record["channels"]["mac:human"]["state"], "UNLISTENED");
}

#[test]
fn hub_stamps_changed_agent_leases_and_prunes_audit_history() {
    let dir = temp();
    let e = test_engine(&dir);
    e.set_plugin_roots(&[]).unwrap();
    for skew in [-120_000, 120_000] {
        let id = format!("agent_{}", if skew < 0 { "behind" } else { "ahead" });
        let client_time = now_ms() + skew;
        let mut record = json!({"listener_id":id,"harness":"fixture","session_id":"session","principal_id":"none#alice","scope":"workspace","state":"ACTIVE","binding_generation":1,"channels":{"mac:fixture":{"host_id":"mac","state":"ACTIVE","owner_token":"owner","updated_at_ms":client_time},"sibling:fixture":{"host_id":"sibling","state":"ACTIVE","updated_at_ms":client_time}}});
        e.rpc("kv_create", &json!({"key":id,"data":record}), None)
            .unwrap();
        let read = || {
            let wire = e.rpc("kv_get", &json!({"key":id}), None).unwrap();
            (
                serde_json::from_slice::<Value>(&B64.decode(s(&wire, "value_b64")).unwrap())
                    .unwrap(),
                wire["server_now_ms"].as_u64().unwrap(),
            )
        };
        let (registered, server_now) = read();
        assert!(
            registered["channels"]["mac:fixture"]["updated_at_ms"]
                .as_u64()
                .unwrap()
                .abs_diff(server_now)
                < 1000
        );
        record = registered;
        let sibling = record["channels"]["sibling:fixture"].clone();
        record["channels"]["mac:fixture"]["updated_at_ms"] = json!(client_time + 1);
        e.rpc("kv_put", &json!({"key":id,"data":record}), None)
            .unwrap();
        let (renewed, server_now) = read();
        assert_eq!(renewed["channels"]["sibling:fixture"], sibling);
        assert!(
            renewed["channels"]["mac:fixture"]["updated_at_ms"]
                .as_u64()
                .unwrap()
                .abs_diff(server_now)
                < 1000
        );
        assert_eq!(evaluate_node_lease(&renewed, server_now), "ACTIVE");
        let snapshot = e.rpc("kv_snapshot", &json!({}), None).unwrap();
        assert!(snapshot["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["key"] == id));
        send(&e, &id, &format!("signal_{id}"));
    }
    e.inner.db.transaction(|c| {
        c.execute("INSERT INTO hub_audit_log(ts_ms,principal_id,action,target_id) VALUES(?,'alice','old','node'),(?,'alice','recent','node')", &[json!(now_ms()-604_800_001),json!(now_ms())])?;
        prune(c)?;
        assert!(c.query("SELECT id FROM hub_audit_log WHERE action='old'", &[])?.is_empty());
        assert_eq!(c.query("SELECT id FROM hub_audit_log WHERE action='recent'", &[])?.len(), 1);
        Ok(())
    }).unwrap();
}

fn put(e: &HubEngine, id: &str, pid: &str, scope: &str) {
    e.rpc("kv_put",&json!({"key":id,"data_b64":encoded(&json!({"listener_id":id,"principal_id":pid,"owner_user":"alice","scope":scope,"harness":"fixture","session_id":"s1","binding_generation":1,"state":"ACTIVE","updated_at_ms":now_ms()}))}),None).unwrap();
}
fn send(e: &HubEngine, id: &str, sig: &str) -> Value {
    send_from(e, id, sig, "oidc:https://id.example.com|sender", "sender")
}
fn send_from(e: &HubEngine, id: &str, sig: &str, pid: &str, from: &str) -> Value {
    e.rpc("js_publish",&json!({"subject":format!("cito.signal.{id}"),"data_b64":encoded(&json!({"signal_id":sig,"from":{"principal_id":pid,"listener_id":from,"user":"bob"},"message":"hello"})),"opts":{"msgID":sig}}),None).unwrap()["seq"].clone()
}
#[test]
fn destination_replacement_isolates_prefixes_fences_late_results_and_preserves_unknown_effects() {
    let dir = temp();
    let e = test_engine(&dir);
    e.set_plugin_roots(&[]).unwrap();
    let plugin = hub_plugins::test_descriptor(&dir, "fixture", vec![], json!({}));
    let old = json!({"_external_chat_id":"41","_external_user_id":"41"});
    let next = json!({"_external_chat_id":"42","_external_user_id":"42"});
    e.inner.db.transaction(|c| {
        c.execute("INSERT INTO hub_human_channels(principal_id,plugin_id,owner_user,enabled,user_config_json,last_delivered_seq) VALUES('none#alice','fixture','alice',0,?,7)",&[json!(old.to_string())])?;
        for (sig,status,token) in [("partial","failed","partial-token"),("late","in_flight","late-token"),("unknown","effect_unknown","unknown-token")] {
            c.execute("INSERT INTO hub_channel_deliveries(plugin_id,principal_id,signal_id,seq,status,reservation_id,from_listener_id,external_msg_id,delivered_ms) VALUES('fixture','none#alice',?,8,?,?,'sender','1',0)",&[json!(sig),json!(status),json!(token)])?;
            c.execute("INSERT INTO hub_channel_delivery_msgs(plugin_id,principal_id,external_msg_id,signal_id,from_listener_id,seq) VALUES('fixture','none#alice',?,?,'sender',8)",&[json!(sig),json!(sig)])?;
        }
        assert!(replace_destination(c,&plugin,"none#bob",None,&old).is_err(),"paused bindings still own their identities");
        let mut same=old.clone(); same["preference"]=json!(true);
        replace_destination(c,&plugin,"none#alice",Some(&old),&same)?;
        assert_eq!(c.query("SELECT * FROM hub_channel_delivery_msgs",&[])?.len(),3,"non-destination preferences preserve delivery mappings");
        replace_destination(c,&plugin,"none#alice",Some(&old),&next)?;
        assert!(c.query("SELECT * FROM hub_channel_delivery_msgs",&[])?.is_empty());
        assert_eq!(c.query("SELECT last_delivered_seq FROM hub_human_channels",&[])?[0]["last_delivered_seq"],7);
        Ok(())
    }).unwrap();
    e.delivery_result(
        "fixture",
        &json!({"delivery_id":"late-token","ok":true,"external_msg_ids":["99"]}),
    )
    .unwrap();
    assert!(e
        .inner
        .db
        .query("SELECT * FROM hub_channel_delivery_msgs", &[])
        .unwrap()
        .is_empty());
    let rows=e.inner.db.query("SELECT signal_id,status,reservation_id,from_listener_id FROM hub_channel_deliveries ORDER BY signal_id",&[]).unwrap();
    assert_eq!(
        rows.iter().map(|r| s(r, "status")).collect::<Vec<_>>(),
        vec!["effect_unknown", "failed", "effect_unknown"]
    );
    assert!(rows
        .iter()
        .all(|r| r["reservation_id"].is_null() && r["from_listener_id"].is_null()));
}
#[test]
fn channel_worker_quiesces_and_resumes_without_reconfiguring() {
    let dir = temp();
    let root = fixture(&dir);
    let path = root.join("fixture/plugin.json");
    let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    manifest["supportsOutboundOnly"] = json!(true);
    std::fs::write(path, manifest.to_string()).unwrap();
    let hub = test_engine(&dir);
    hub.set_plugin_roots(std::slice::from_ref(&root)).unwrap();
    let owner = principal("alice");
    let test = || {
        hub.rpc(
            "human_channels_test",
            &json!({"plugin_id":"fixture"}),
            Some(&owner),
        )
    };
    let count = |op: &str| {
        std::fs::read_to_string(root.join("fixture/frames.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|frame| frame["op"] == op)
            .count()
    };
    hub.rpc(
        "human_channels_configure",
        &json!({"plugin_id":"fixture","hub_config":{"credential":"saved"},"inbound_mode":"outbound_only"}),
        Some(&owner),
    )
    .unwrap();
    assert_eq!(test().unwrap()["ok"], true);
    let frames = std::fs::read_to_string(root.join("fixture/frames.jsonl")).unwrap();
    let first = frames
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|frame| frame["op"] == "configure")
        .unwrap();
    assert_eq!(first["inbound_mode"], "outbound_only");
    assert_eq!(first["hub_config"]["credential"], "saved");
    assert_eq!(count("configure"), 1);
    hub.set_channels_active(false);
    wait_for(|| count("shutdown") == 1);
    assert_eq!(test().unwrap_err(), "HUB_DISABLED: Local Hub is disabled");
    assert_eq!(count("configure"), 1);
    hub.set_channels_active(true);
    wait_for(|| count("configure") == 2);
    assert_eq!(test().unwrap()["ok"], true);
}

#[test]
fn outbound_only_keeps_delivery_and_identity_while_fencing_pairing() {
    let dir = temp();
    let root = fixture(&dir);
    let path = root.join("fixture/plugin.json");
    let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    manifest["supportsOutboundOnly"] = json!(true);
    manifest["serviceIdentity"] = json!({"field":"credential","separator":":"});
    manifest["fields"][1]["placeholder"] = json!("Pair or enter a destination");
    manifest["fields"][1]["outboundOnlyPlaceholder"] = json!("Enter a destination");
    manifest["pairing"]["outboundOnlyHelpText"] = json!("Link an existing account");
    std::fs::write(path, manifest.to_string()).unwrap();
    let hub = test_engine(&dir);
    hub.set_plugin_roots(std::slice::from_ref(&root)).unwrap();
    let owner = principal("alice");
    let rpc = |op, mut params: Value| {
        params["plugin_id"] = json!("fixture");
        hub.rpc(op, &params, Some(&owner))
    };
    let list = || rpc("human_channels_list", json!({})).unwrap()["channels"][0].clone();
    let configure = |params| rpc("human_channels_configure", params);
    let pair = || rpc("human_channel_pair_start", json!({}));
    configure(json!({"hub_config":{"credential":"123:private"},"user_config":{"address":"room"},"display_label":"  Test Room  "})).unwrap();
    assert_eq!(list()["display_label"], "Test Room");
    for invalid in [json!(true), json!("  "), json!("é".repeat(65))] {
        assert!(configure(json!({"display_label":invalid}))
            .unwrap_err()
            .starts_with("INVALID_INPUT:"));
    }
    assert!(configure(json!({"inbound_mode":null}))
        .unwrap_err()
        .starts_with("INVALID_INPUT:"));
    let remote = json!({"principal_id":"oidc:https://id.example.com|guest","owner_user":"guest","oidc":true});
    assert!(hub
        .rpc(
            "human_channels_configure",
            &json!({"plugin_id":"fixture","inbound_mode":"outbound_only"}),
            Some(&remote)
        )
        .unwrap_err()
        .starts_with("FORBIDDEN:"));
    assert!(pair().unwrap()["code"].is_string());
    assert_eq!(list()["service_label"], "fixture-account");
    assert_eq!(list()["pairing_pending"], true);
    hub.plugin_frame(
        "fixture",
        &json!({"op":"health","error":"Inbound polling conflict"}),
    );
    assert_eq!(list()["warning"], true);

    configure(json!({"inbound_mode":"outbound_only"})).unwrap();
    let channel = list();
    assert_eq!(channel["supports_outbound_only"], true);
    assert_eq!(channel["inbound_mode"], "outbound_only");
    assert_eq!(channel["service_identity"], "123");
    assert_eq!(channel["service_label"], "fixture-account");
    let member = &hub
        .rpc("human_channels_list", &json!({}), Some(&remote))
        .unwrap()["channels"][0];
    assert_eq!(member["service_label"], "fixture-account");
    assert_eq!(member["inbound_mode"], "outbound_only");
    assert_eq!(member["can_configure_hub"], false);
    assert_eq!(member["fields"][0]["value"], "");
    assert_eq!(member["fields"][1]["placeholder"], "Enter a destination");
    assert_eq!(member["pairing_help_text"], "Link an existing account");
    assert_eq!(channel["pairing_pending"], false);
    assert_eq!(channel["can_pair"], false);
    assert_eq!(channel["warning"], false);
    assert!(!channel.to_string().contains("123:private"));
    assert!(pair().unwrap_err().contains("requires Replies enabled"));
    assert_eq!(
        rpc("human_channels_test", json!({})).unwrap()["service_label"],
        "@123"
    );
    assert_eq!(list()["service_label"], "@123");
    rpc(
        "human_channels_test",
        json!({"hub_config":{"credential":"999:preview"}}),
    )
    .unwrap();
    assert_eq!(list()["service_label"], "@123");
    send(
        &hub,
        &listener_id("none#alice", "human", "default"),
        "outbound-notice",
    );
    wait_for(|| {
        !hub.inner.db.query("SELECT 1 FROM hub_channel_deliveries WHERE signal_id='outbound-notice' AND status='delivered'", &[]).unwrap().is_empty()
    });
    let frames = std::fs::read_to_string(root.join("fixture/frames.jsonl")).unwrap();
    assert!(frames
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .any(|frame| frame["op"] == "configure" && frame["inbound_mode"] == "outbound_only"));

    configure(json!({"inbound_mode":"primary"})).unwrap();
    assert_eq!(list()["can_pair"], true);
    assert_eq!(list()["pairing_pending"], false);
    let human = listener_id("none#alice", "human", "default");
    let registration = || hub.inner.db.read(|c| kv_row(c, &human)).unwrap().unwrap();
    let before = registration();
    assert_eq!(
        parse(&before, "value")["channels"]["hub:fixture"]["state"],
        "ACTIVE"
    );
    configure(json!({"reset_hub":true})).unwrap();
    let after = registration();
    assert_eq!(n(&after, "revision"), n(&before, "revision") + 1);
    assert_eq!(
        parse(&after, "value")["channels"]["hub:fixture"]["state"],
        "UNLISTENED"
    );
    assert!(list()["service_label"].is_null());
    assert!(list()["service_identity"].is_null());
}

#[test]
fn configure_destination_resume_skips_disabled_backlog_and_preserves_paired_labels() {
    let dir = temp();
    let root = fixture(&dir);
    let path = root.join("fixture/plugin.json");
    let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    manifest["pairing"]["privateIdentityField"] = json!("address");
    std::fs::write(path, manifest.to_string()).unwrap();
    let e = test_engine(&dir);
    e.pause_worker();
    e.set_plugin_roots(std::slice::from_ref(&root)).unwrap();
    let owner = json!({"principal_id":"none#alice","owner_user":"alice"});
    let configure = |patch: Value| {
        let mut patch = patch;
        patch["plugin_id"] = json!("fixture");
        e.rpc("human_channels_configure", &patch, Some(&owner))
            .unwrap()
    };
    let binding = || {
        e.inner
            .db
            .query(
                "SELECT * FROM hub_human_channels WHERE plugin_id='fixture'",
                &[],
            )
            .unwrap()
            .remove(0)
    };
    configure(
        json!({"hub_config":{"credential":"saved"},"user_config":{"address":"41"},"enabled":false}),
    );
    let cursor = binding()["last_delivered_seq"].clone();
    let node = listener_id("none#alice", "human", "default");
    send(&e, &node, "pending-destination");
    configure(json!({"user_config":{"address":"42"},"enabled":true}));
    assert!(binding()["last_delivered_seq"].as_i64().unwrap() > cursor.as_i64().unwrap());
    assert!(e
        .reserve_deliveries(&e.plugin("fixture").unwrap())
        .unwrap()
        .is_empty());
    send(&e, &node, "new-destination");
    e.rpc(
        "human_channel_poll",
        &json!({"plugin_id":"fixture"}),
        Some(&owner),
    )
    .unwrap();
    wait_for(|| {
        !e.inner.db.query("SELECT 1 FROM hub_channel_deliveries WHERE signal_id='new-destination' AND status='delivered'", &[]).unwrap().is_empty()
    });
    let frames = std::fs::read_to_string(root.join("fixture/frames.jsonl")).unwrap();
    let delivery = frames
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|frame| frame["op"] == "deliver" && frame["signal"]["signal_id"] == "new-destination")
        .unwrap();
    assert_eq!(delivery["config"]["address"], "42");
    e.inner
        .db
        .execute(
            "UPDATE hub_human_channels SET display_label='@alice_tg'",
            &[],
        )
        .unwrap();
    let unchanged = configure(json!({"user_config":{"address":"42"},"enabled":true}));
    assert_eq!(unchanged["channels"][0]["display_label"], "@alice_tg");
    e.plugin_frame(
        "fixture",
        &json!({"op":"health","error":"HTTP 409: another getUpdates request"}),
    );
    let warned = e
        .rpc("human_channels_list", &json!({}), Some(&owner))
        .unwrap();
    assert_eq!(warned["channels"][0]["warning"], true);
    assert_eq!(warned["channels"][0]["status"], "ready");
    assert!(s(&warned["channels"][0], "detail").contains("409"));
    e.plugin_frame("fixture", &json!({"op":"health","error":null}));
    let plugin = e.plugin("fixture").unwrap();
    send(&e, &node, "lost-response");
    let reservations = e.reserve_deliveries(&plugin).unwrap();
    assert_eq!(reservations.len(), 1);
    e.delivery_result("fixture", &json!({"delivery_id":reservations[0]["delivery_id"],"effect_unknown":true,"error":"Response lost"})).unwrap();
    let unknown = e
        .rpc("human_channels_list", &json!({}), Some(&owner))
        .unwrap();
    assert_eq!(unknown["channels"][0]["warning"], true);
    assert!(s(&unknown["channels"][0], "detail").contains("outcome unknown"));
    send(&e, &node, "confirmed-destination");
    let reservations = e.reserve_deliveries(&plugin).unwrap();
    assert_eq!(reservations.len(), 1);
    assert_eq!(
        reservations[0]["signal"]["signal_id"],
        "confirmed-destination"
    );
    e.delivery_result(
        "fixture",
        &json!({"delivery_id":reservations[0]["delivery_id"],"ok":true}),
    )
    .unwrap();
    assert_eq!(
        e.rpc("human_channels_list", &json!({}), Some(&owner))
            .unwrap()["channels"][0]["warning"],
        false
    );
    send(&e, &node, "replaced-destination");
    assert_eq!(e.reserve_deliveries(&plugin).unwrap().len(), 1);
    let replaced = configure(json!({"user_config":{"address":"43"}}));
    assert!(s(&replaced["channels"][0], "detail")
        .contains("Destination replaced while delivery was in flight"));
    assert!(e.reserve_deliveries(&plugin).unwrap().is_empty());
    for empty in [json!(""), Value::Null] {
        configure(json!({"user_config":{"address":"42"}}));
        let cleared = configure(json!({"user_config":{"address":empty}}));
        assert!(cleared["channels"][0]["display_label"].is_null());
        let config = parse(&binding(), "user_config_json");
        assert!(config.get("_external_chat_id").is_none());
        assert!(config.get("_external_user_id").is_none());
    }
}

#[test]
fn delivery_warnings_follow_latest_outcome_and_saved_watermarks() {
    let dir = temp();
    let root = fixture(&dir);
    let hub = test_engine(&dir);
    hub.pause_worker();
    hub.set_plugin_roots(&[root]).unwrap();
    let admin = principal("bob");
    let legacy =
        json!({"principal_id":"https://id.example.com#alice","owner_user":"alice","oidc":true});
    let caller = json!({"principal_id":"oidc:https://id.example.com|alice","owner_user":"alice","oidc":true});
    let rpc = |op, mut params: Value, who: &Value| {
        params["plugin_id"] = json!("fixture");
        hub.rpc(op, &params, Some(who)).unwrap()
    };
    let save_hub = |credential| {
        rpc(
            "human_channels_configure",
            json!({"hub_config":{"credential":credential}}),
            &admin,
        )
    };
    let save_user = |who| {
        rpc(
            "human_channels_configure",
            json!({"user_config":{"address":"saved-room"}}),
            who,
        )
    };
    let test = |params| rpc("human_channels_test", params, &caller);
    let list = || rpc("human_channels_list", json!({}), &caller)["channels"][0].clone();
    let record = |signal, ms, status, error: Value| {
        hub.inner.db.execute(
            "INSERT INTO hub_channel_deliveries(plugin_id,principal_id,signal_id,seq,status,last_error,delivered_ms) VALUES('fixture',?,?,1,?,?,?)",
            &[legacy["principal_id"].clone(), json!(signal), json!(status), error, json!(ms)],
        ).unwrap();
    };
    // Legacy outcomes can appear newer than a Save or Test after wall-clock skew.
    let legacy_ms = now_ms() + 60_000;
    let unknown = |signal, ms| {
        record(signal, ms, "effect_unknown", json!("Response lost"));
        let channel = list();
        assert_eq!(channel["warning"], true);
        assert_eq!(
            s(&channel, "detail"),
            "Delivery outcome unknown; automatic replay stopped to avoid duplicates. Response lost"
        );
    };

    save_hub("saved");
    save_user(&legacy);
    unknown("unknown-before-delivery", legacy_ms);
    let plugin = hub.plugin("fixture").unwrap();
    let pid = s(&legacy, "principal_id");
    let node = listener_id(pid, "human", "default");
    send_from(&hub, &node, "late-outcome", pid, "sender");
    send_from(&hub, &node, "newer-delivery", pid, "sender");
    let pending = hub.reserve_deliveries(&plugin).unwrap();
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0]["signal"]["signal_id"], "late-outcome");
    assert_eq!(pending[1]["signal"]["signal_id"], "newer-delivery");
    // The earlier signal is retrying with a retained warning when the newer delivery settles.
    hub.inner.db.execute("UPDATE hub_channel_deliveries SET attempts=1,last_error='Previous attempt failed' WHERE signal_id='late-outcome'", &[]).unwrap();
    // Force the outcome clock to use the persisted watermark, not elapsed time.
    hub.inner
        .db
        .execute(
            "UPDATE hub_human_channels SET updated_ms=?",
            &[json!(legacy_ms)],
        )
        .unwrap();
    hub.delivery_result(
        "fixture",
        &json!({"delivery_id":pending[1]["delivery_id"],"ok":true,"error":"Must not persist"}),
    )
    .unwrap();
    assert_eq!(list()["warning"], false);
    assert_eq!(hub.inner.db.query("SELECT delivered_ms, last_error FROM hub_channel_deliveries WHERE signal_id='newer-delivery'", &[]).unwrap(), [json!({"delivered_ms":legacy_ms,"last_error":null})]);
    assert_eq!(hub.inner.db.query("SELECT status, attempts, last_error FROM hub_channel_deliveries WHERE signal_id='late-outcome'", &[]).unwrap(), [json!({"status":"in_flight","attempts":1,"last_error":null})]);
    // Now only the successful delivery's verification watermark is ahead of wall time.
    hub.inner
        .db
        .execute(
            "UPDATE hub_human_channels SET updated_ms=?",
            &[json!(now_ms())],
        )
        .unwrap();
    hub.delivery_result("fixture", &json!({"delivery_id":pending[0]["delivery_id"],"effect_unknown":true,"error":"Late outcome"})).unwrap();
    assert!(s(&list(), "detail").contains("Late outcome"));
    let late_ms = n(
        &hub.inner
            .db
            .query(
                "SELECT delivered_ms FROM hub_channel_deliveries WHERE signal_id='late-outcome'",
                &[],
            )
            .unwrap()[0],
        "delivered_ms",
    );
    assert_eq!(late_ms, legacy_ms);

    unknown("unknown-before-test", late_ms + 1);
    assert_eq!(
        test(json!({"user_config":{"address":"draft-room"}}))["ok"],
        true
    );
    assert_eq!(list()["warning"], true);
    // The draft set the service label; only the binding watermark changes now.
    let label = list()["service_label"].clone();
    let events = hub.subscribe(None).unwrap();
    assert_eq!(test(json!({}))["ok"], true);
    assert_eq!(list()["service_label"], label);
    assert_eq!(events.try_recv().unwrap(), json!({"type":"kv"}));
    assert_eq!(list()["warning"], false);

    unknown("unknown-before-personal-save", late_ms + 2);
    assert_eq!(save_user(&caller)["channels"][0]["warning"], false);
    unknown("unknown-before-hub-save", late_ms + 3);
    save_hub("rotated");
    assert_eq!(list()["warning"], false);
    let fenced = hub
        .inner
        .db
        .query(
            "SELECT status,last_error FROM hub_channel_deliveries WHERE signal_id LIKE 'unknown-%' OR signal_id='late-outcome'",
            &[],
        )
        .unwrap();
    assert_eq!(
        fenced,
        vec![json!({"status":"effect_unknown","last_error":null}); 5]
    );
}

#[test]
fn equal_timestamp_completions_order_by_completion_not_reservation() {
    let dir = temp();
    let hub = test_engine(&dir);
    hub.pause_worker();
    hub.set_plugin_roots(&[fixture(&dir)]).unwrap();
    let owner = principal("alice");
    let configure = |mut params: Value| {
        params["plugin_id"] = json!("fixture");
        hub.rpc("human_channels_configure", &params, Some(&owner))
            .unwrap()
    };
    configure(json!({"hub_config":{"credential":"saved"},"user_config":{"address":"room"}}));
    let pid = s(&owner, "principal_id");
    let node = listener_id(pid, "human", "default");
    send(&hub, &node, "signal-a");
    send(&hub, &node, "signal-b");
    let plugin = hub.plugin("fixture").unwrap();
    let pending = hub.reserve_deliveries(&plugin).unwrap();
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0]["signal"]["signal_id"], "signal-a");
    assert_eq!(pending[1]["signal"]["signal_id"], "signal-b");
    let deliveries = || {
        hub.inner.db.query(
            "SELECT signal_id,status,delivered_ms,last_error FROM hub_channel_deliveries WHERE plugin_id='fixture' AND principal_id=? AND signal_id IN ('signal-a','signal-b') ORDER BY signal_id",
            &[json!(pid)],
        ).unwrap()
    };
    let reserved = deliveries();
    assert_eq!(reserved[0]["signal_id"], "signal-a");
    assert_eq!(reserved[1]["signal_id"], "signal-b");
    assert!(reserved.iter().all(|row| row["status"] == "in_flight"));
    // Simulate wall-clock rollback after Save without deriving time from a delivery row.
    let watermark = now_ms() + 60_000;
    hub.inner
        .db
        .execute(
            "UPDATE hub_human_channels SET updated_ms=? WHERE plugin_id='fixture' AND principal_id=?",
            &[json!(watermark), json!(pid)],
        )
        .unwrap();
    for (reservation, error) in [(&pending[1], "Error B"), (&pending[0], "Error A")] {
        hub.delivery_result(
            "fixture",
            &json!({"delivery_id":reservation["delivery_id"],"effect_unknown":true,"error":error}),
        )
        .unwrap();
    }
    assert!(now_ms() < watermark);
    let settled = deliveries();
    assert!(settled.iter().all(|row| row["delivered_ms"] == watermark));
    assert!(settled.iter().all(|row| row["status"] == "effect_unknown"));
    assert_eq!(settled[0]["last_error"], "Error A");
    assert!(settled[1]["last_error"].is_null());
    let list = hub
        .rpc("human_channels_list", &json!({}), Some(&owner))
        .unwrap();
    assert_eq!(list["channels"][0]["warning"], true);
    assert_eq!(
        list["channels"][0]["detail"],
        "Delivery outcome unknown; automatic replay stopped to avoid duplicates. Error A"
    );
    assert!(hub.reserve_deliveries(&plugin).unwrap().is_empty());
}

#[test]
fn retry_reservation_does_not_outrank_newer_outcome_before_completion() {
    let dir = temp();
    let hub = test_engine(&dir);
    hub.pause_worker();
    hub.set_plugin_roots(&[fixture(&dir)]).unwrap();
    let owner = principal("alice");
    hub.rpc("human_channels_configure", &json!({"plugin_id":"fixture","hub_config":{"credential":"saved"},"user_config":{"address":"room"}}), Some(&owner)).unwrap();
    let node = listener_id(s(&owner, "principal_id"), "human", "default");
    let plugin = hub.plugin("fixture").unwrap();
    let reserve = |signal| {
        let mut pending = hub.reserve_deliveries(&plugin).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0]["signal"]["signal_id"], signal);
        pending.remove(0)["delivery_id"].clone()
    };
    let result = |token, mut frame: Value| {
        frame["delivery_id"] = token;
        hub.delivery_result("fixture", &frame).unwrap();
    };
    let detail = || {
        let list = hub
            .rpc("human_channels_list", &json!({}), Some(&owner))
            .unwrap();
        assert_eq!(list["channels"][0]["warning"], true);
        list["channels"][0]["detail"].clone()
    };
    let delivery = |signal| {
        hub.inner.db.query("SELECT status,attempts,next_retry_ms,delivered_ms,last_error FROM hub_channel_deliveries WHERE signal_id=?", &[json!(signal)]).unwrap().remove(0)
    };
    let expire_retry = || {
        hub.inner
            .db
            .execute(
                "UPDATE hub_channel_deliveries SET next_retry_ms=0 WHERE signal_id='signal-a'",
                &[],
            )
            .unwrap();
    };
    let retryable = json!({"ok":false,"retryable":true,"error":"Err A"});
    send(&hub, &node, "signal-a");
    result(reserve("signal-a"), retryable.clone());
    assert_eq!(delivery("signal-a")["attempts"], 1);
    expire_retry();
    let retry = reserve("signal-a");
    assert_eq!(delivery("signal-a")["status"], "in_flight");
    assert_eq!(detail(), "Err A");
    result(retry, retryable);

    send(&hub, &node, "signal-b");
    result(
        reserve("signal-b"),
        json!({"effect_unknown":true,"error":"Err B"}),
    );
    assert!(delivery("signal-a")["last_error"].is_null());
    let unknown = "Delivery outcome unknown; automatic replay stopped to avoid duplicates. Err B";
    assert_eq!(detail(), unknown);

    expire_retry();
    let retry = reserve("signal-a");
    let reserved = delivery("signal-a");
    assert_eq!(reserved["status"], "in_flight");
    assert_eq!(reserved["next_retry_ms"], 0);
    assert!(n(&reserved, "delivered_ms") >= n(&delivery("signal-b"), "delivered_ms"));
    assert_eq!(detail(), unknown);
    hub.inner
        .db
        .execute(
            "UPDATE hub_channel_deliveries SET delivered_ms=? WHERE signal_id='signal-a'",
            &[json!(now_ms() - 61_000)],
        )
        .unwrap();
    let progress_started = now_ms();
    result(retry.clone(), json!({"progress":true}));
    let renewed = delivery("signal-a");
    assert_eq!(renewed["next_retry_ms"], 0);
    assert!((progress_started..=now_ms()).contains(&n(&renewed, "delivered_ms")));
    assert_eq!(detail(), unknown);
    assert!(hub.reserve_deliveries(&plugin).unwrap().is_empty());

    result(
        retry,
        json!({"ok":false,"retryable":false,"error":"Err A final"}),
    );
    assert_eq!(delivery("signal-a")["status"], "failed_permanent");
    assert!(delivery("signal-b")["last_error"].is_null());
    assert_eq!(detail(), "Err A final");
    assert!(hub.reserve_deliveries(&plugin).unwrap().is_empty());

    // Local queue rejection becomes the active warning without spending an attempt.
    send(&hub, &node, "signal-c");
    result(
        reserve("signal-c"),
        json!({"ok":false,"retryable":true,"error":"Outbound queue is full"}),
    );
    assert!(delivery("signal-a")["last_error"].is_null());
    assert_eq!(delivery("signal-c")["attempts"], 0);
    assert_eq!(detail(), "Outbound queue is full");
    hub.inner
        .db
        .execute(
            "UPDATE hub_channel_deliveries SET next_retry_ms=0 WHERE signal_id='signal-c'",
            &[],
        )
        .unwrap();
    let retry = reserve("signal-c");
    assert_eq!(delivery("signal-c")["status"], "in_flight");
    assert_eq!(delivery("signal-c")["attempts"], 0);
    assert_eq!(detail(), "Outbound queue is full");
    result(retry, json!({"progress":true}));
    assert_eq!(delivery("signal-c")["status"], "in_flight");
    assert_eq!(delivery("signal-c")["attempts"], 0);
    assert_eq!(detail(), "Outbound queue is full");
    let saved = hub
        .rpc(
            "human_channels_configure",
            &json!({"plugin_id":"fixture","display_label":"Saved room"}),
            Some(&owner),
        )
        .unwrap();
    assert_eq!(saved["channels"][0]["warning"], false);
    assert!(delivery("signal-c")["last_error"].is_null());
    assert!(hub.reserve_deliveries(&plugin).unwrap().is_empty());
}

#[test]
fn sole_retry_warning_survives_clock_rollback_until_save() {
    let dir = temp();
    let hub = test_engine(&dir);
    hub.pause_worker();
    hub.set_plugin_roots(&[fixture(&dir)]).unwrap();
    let owner = principal("alice");
    hub.rpc("human_channels_configure", &json!({"plugin_id":"fixture","hub_config":{"credential":"saved"},"user_config":{"address":"room"}}), Some(&owner)).unwrap();
    let watermark = now_ms() + 60_000;
    hub.inner.db.execute("UPDATE hub_human_channels SET updated_ms=? WHERE plugin_id='fixture' AND principal_id=?", &[json!(watermark), owner["principal_id"].clone()]).unwrap();
    let plugin = hub.plugin("fixture").unwrap();
    let node = listener_id(s(&owner, "principal_id"), "human", "default");
    send(&hub, &node, "signal-a");
    let reserve = || {
        let pending = hub.reserve_deliveries(&plugin).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0]["signal"]["signal_id"], "signal-a");
        pending[0]["delivery_id"].clone()
    };
    let result = |token, mut frame: Value| {
        frame["delivery_id"] = token;
        hub.delivery_result("fixture", &frame).unwrap();
    };
    let expire_retry = || {
        hub.inner
            .db
            .execute(
                "UPDATE hub_channel_deliveries SET next_retry_ms=0 WHERE signal_id='signal-a'",
                &[],
            )
            .unwrap();
    };
    let warning = "Outbound queue is full";
    let assert_warning = |status, next_retry_expired| {
        let rows = hub.inner.db.query("SELECT status,attempts,next_retry_ms,delivered_ms,last_error FROM hub_channel_deliveries WHERE signal_id='signal-a'", &[]).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["status"], status);
        assert_eq!(rows[0]["attempts"], 1);
        assert_eq!(rows[0]["delivered_ms"], watermark);
        assert_eq!(rows[0]["last_error"], warning);
        assert_eq!(rows[0]["next_retry_ms"] == 0, next_retry_expired);
        let list = hub
            .rpc("human_channels_list", &json!({}), Some(&owner))
            .unwrap();
        assert_eq!(list["channels"][0]["warning"], true);
        assert_eq!(list["channels"][0]["detail"], warning);
    };

    // A delivery attempt was spent before the retry hit local backpressure.
    result(
        reserve(),
        json!({"ok":false,"retryable":true,"error":"Destination temporarily unavailable"}),
    );
    expire_retry();
    result(
        reserve(),
        json!({"ok":false,"retryable":true,"error":warning}),
    );
    assert_warning("failed", false);
    expire_retry();
    let retry = reserve();
    assert_warning("in_flight", true);
    result(retry, json!({"progress":true}));
    assert_warning("in_flight", true);

    let saved = hub
        .rpc(
            "human_channels_configure",
            &json!({"plugin_id":"fixture","display_label":"Saved room"}),
            Some(&owner),
        )
        .unwrap();
    assert_eq!(saved["channels"][0]["warning"], false);
    let rows = hub
        .inner
        .db
        .query(
            "SELECT last_error FROM hub_channel_deliveries WHERE signal_id='signal-a'",
            &[],
        )
        .unwrap();
    assert!(rows[0]["last_error"].is_null());
}

#[test]
fn sole_retry_warning_uses_canonical_oidc_binding_watermark() {
    let dir = temp();
    let hub = test_engine(&dir);
    hub.pause_worker();
    hub.set_plugin_roots(&[fixture(&dir)]).unwrap();
    let owner = json!({"principal_id":"oidc:https://id.example.com|subject","sub":"subject","owner_user":"alice","oidc":true});
    let pid = s(&owner, "principal_id");
    hub.rpc(
        "human_channels_configure",
        &json!({"plugin_id":"fixture","hub_config":{"credential":"saved"}}),
        Some(&principal("alice")),
    )
    .unwrap();
    hub.rpc(
        "human_channels_configure",
        &json!({"plugin_id":"fixture","user_config":{"address":"room"}}),
        Some(&owner),
    )
    .unwrap();
    let watermark = now_ms() + 60_000;
    hub.inner.db.execute("UPDATE hub_human_channels SET updated_ms=? WHERE plugin_id='fixture' AND principal_id=?", &[json!(watermark), json!(pid)]).unwrap();
    let plugin = hub.plugin("fixture").unwrap();
    let node = listener_id(pid, "human", "default");
    send_from(&hub, &node, "signal-a", pid, "sender");
    let reserve = || {
        let pending = hub.reserve_deliveries(&plugin).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0]["principal_id"], pid);
        assert_eq!(pending[0]["signal"]["signal_id"], "signal-a");
        pending[0]["delivery_id"].clone()
    };
    let result = |token, mut frame: Value| {
        frame["delivery_id"] = token;
        hub.delivery_result("fixture", &frame).unwrap();
    };
    let delivery = || {
        let rows = hub.inner.db.query("SELECT status,delivered_ms,last_error FROM hub_channel_deliveries WHERE signal_id='signal-a'", &[]).unwrap();
        assert_eq!(rows.len(), 1);
        rows.into_iter().next().unwrap()
    };
    let warning = "Destination temporarily unavailable";
    let assert_warning = || {
        let list = hub
            .rpc("human_channels_list", &json!({}), Some(&owner))
            .unwrap();
        assert_eq!(list["channels"][0]["enabled"], true);
        assert_eq!(list["channels"][0]["warning"], true);
        assert_eq!(list["channels"][0]["detail"], warning);
    };
    let failure = json!({"ok":false,"retryable":true,"error":warning});
    result(reserve(), failure.clone());
    hub.inner.db.transaction(|c| {
        c.execute("UPDATE hub_channel_deliveries SET delivered_ms=?,next_retry_ms=0 WHERE signal_id='signal-a'", &[json!(watermark + 500)])?;
        c.execute("INSERT INTO hub_human_channels(principal_id,plugin_id,owner_user,enabled,updated_ms) VALUES('https://id.example.com#subject','fixture','alice',0,?)", &[json!(watermark + 2_000)])?;
        Ok(())
    }).unwrap();
    assert_warning();
    let retry = reserve();
    assert_eq!(delivery()["status"], "in_flight");
    assert_eq!(delivery()["last_error"], warning);
    assert_warning();
    result(retry.clone(), json!({"progress":true}));
    assert_eq!(delivery()["last_error"], warning);
    assert_warning();

    // Settling another outcome must not inherit the disabled alias's watermark.
    result(retry, failure);
    let settled = delivery();
    assert_eq!(settled["status"], "failed");
    assert_eq!(settled["delivered_ms"], watermark);
    assert_warning();
}

#[test]
fn predecessor_delivery_warnings_survive_upgrade_and_restart_without_replay() {
    delivery_warnings_survive_upgrade_and_restart(false);
}

#[test]
fn intermediate_delivery_warnings_survive_upgrade_and_restart_without_replay() {
    delivery_warnings_survive_upgrade_and_restart(true);
}

fn delivery_warnings_survive_upgrade_and_restart(intermediate_schema: bool) {
    let dir = temp();
    let root = fixture(&dir);
    let alice = principal("alice");
    let bob =
        json!({"principal_id":"oidc:https://id.example.com|bob","owner_user":"bob","oidc":true});
    let carol = principal("carol");
    let orphan = principal("dave");
    let erin = principal("erin");
    let frank = json!({"principal_id":"oidc:https://id.example.com|frank","owner_user":"frank","oidc":true});
    let bob_legacy = "https://id.example.com#bob";
    let frank_legacy = "https://id.example.com#frank";
    let updated = now_ms() - 3_000;
    let verified = updated + 2_000;
    {
        let db = Database::open(&dir.join("hub.sqlite")).unwrap();
        db.transaction(|c| {
            c.execute("CREATE TABLE hub_human_channels(principal_id TEXT NOT NULL,plugin_id TEXT NOT NULL,owner_user TEXT NOT NULL DEFAULT 'local',enabled INTEGER NOT NULL DEFAULT 1,user_config_json TEXT NOT NULL DEFAULT '{}',display_label TEXT,last_delivered_seq INTEGER NOT NULL DEFAULT 0,updated_ms INTEGER NOT NULL DEFAULT 0,delivery_verified_ms INTEGER,PRIMARY KEY(principal_id,plugin_id))", &[])?;
            c.execute("CREATE TABLE hub_channel_deliveries(plugin_id TEXT NOT NULL,principal_id TEXT NOT NULL,signal_id TEXT NOT NULL,seq INTEGER NOT NULL,status TEXT NOT NULL,external_msg_id TEXT,from_listener_id TEXT,delivered_ms INTEGER NOT NULL,reservation_id TEXT,attempts INTEGER NOT NULL DEFAULT 0,next_retry_ms INTEGER NOT NULL DEFAULT 0,last_error TEXT,PRIMARY KEY(plugin_id,principal_id,signal_id))", &[])?;
            for (caller, verification) in [(&alice, json!(verified)), (&bob, Value::Null), (&carol, json!(verified)), (&erin, json!(verified)), (&frank, Value::Null)] {
                c.execute("INSERT INTO hub_human_channels(principal_id,plugin_id,owner_user,user_config_json,updated_ms,delivery_verified_ms) VALUES(?,'fixture',?,?,?,?)", &[caller["principal_id"].clone(), caller["owner_user"].clone(), json!(json!({"address":caller["owner_user"]}).to_string()), json!(updated), verification])?;
            }
            // The older alias loses to the canonical binding even though its timestamps are newer.
            c.execute("INSERT INTO hub_human_channels(principal_id,plugin_id,owner_user,enabled,updated_ms,delivery_verified_ms) VALUES(?,'fixture','bob',0,?,?)", &[json!(bob_legacy), json!(verified), json!(verified)])?;
            for (id, pid, ms, status, error) in [
                ("alice-cleared", s(&alice, "principal_id"), updated + 1_000, "effect_unknown", Some("Response lost")),
                ("alice-retry", s(&alice, "principal_id"), updated + 1_000, "failed", Some("Cleared by Send Test")),
                // At the verification watermark, invalidation does not retire this warning.
                ("erin-unknown", s(&erin, "principal_id"), verified, "effect_unknown", Some("Response lost")),
                ("erin-success", s(&erin, "principal_id"), verified + 31, "delivered", None),
                ("frank-retry", s(&frank, "principal_id"), updated + 1_000, "failed", Some("Err A")),
                ("frank-unknown", frank_legacy, updated + 1_031, "effect_unknown", Some("Err B")),
                ("bob-cleared", bob_legacy, updated - 1, "effect_unknown", Some("Earlier response lost")),
                ("bob-active", bob_legacy, updated, "effect_unknown", Some("Bob's response lost")),
                ("orphan-active", s(&orphan, "principal_id"), updated - 1, "effect_unknown", Some("Orphan response lost")),
                ("carol-before-success", s(&carol, "principal_id"), verified, "effect_unknown", Some("Before success")),
                ("carol-success", s(&carol, "principal_id"), verified, "delivered", None),
                ("carol-after-success", s(&carol, "principal_id"), verified, "effect_unknown", Some("After success")),
                ("carol-in-flight", s(&carol, "principal_id"), updated + 1_000, "in_flight", None),
                ("carol-retrying", s(&carol, "principal_id"), updated + 1_000, "in_flight", Some("Previous attempt failed")),
            ] {
                c.execute("INSERT INTO hub_channel_deliveries(plugin_id,principal_id,signal_id,seq,status,delivered_ms,last_error) VALUES('fixture',?,?,1,?,?,?)", &[json!(pid), json!(id), json!(status), json!(ms), json!(error)])?;
            }
            c.execute("UPDATE hub_channel_deliveries SET attempts=1 WHERE signal_id IN ('carol-retrying','alice-retry','frank-retry')", &[])?;
            if intermediate_schema {
                // Retain the intermediate schema and stale counters to exercise timestamp authority.
                c.execute("ALTER TABLE hub_human_channels ADD COLUMN warning_cleared_seq INTEGER NOT NULL DEFAULT 0", &[])?;
                c.execute("ALTER TABLE hub_channel_deliveries ADD COLUMN outcome_seq INTEGER NOT NULL DEFAULT 0", &[])?;
                c.execute("CREATE TABLE hub_meta(key TEXT PRIMARY KEY,int_val INTEGER NOT NULL DEFAULT 0,json_val TEXT)", &[])?;
                c.execute("INSERT INTO hub_meta(key,int_val) VALUES('channel_event_seq',4)", &[])?;
                c.execute("UPDATE hub_human_channels SET warning_cleared_seq=4", &[])?;
                c.execute("UPDATE hub_channel_deliveries SET outcome_seq=1 WHERE signal_id IN ('bob-active','carol-after-success')", &[])?;
            }
            c.execute("CREATE TABLE hub_plugin_services(plugin_id TEXT PRIMARY KEY,config_json TEXT NOT NULL DEFAULT '{}',service_state_json TEXT NOT NULL DEFAULT '{}',updated_ms INTEGER NOT NULL DEFAULT 0)", &[])?;
            c.execute("INSERT INTO hub_plugin_services(plugin_id,config_json) VALUES('fixture',?)", &[json!(r#"{"credential":"saved"}"#)])?;
            Ok(())
        }).unwrap();
    }

    let reopen = || {
        let hub = test_engine(&dir);
        // Restore attachments with the fixture available, without letting the worker replay.
        hub.pause_worker();
        hub.set_plugin_roots(std::slice::from_ref(&root)).unwrap();
        hub.restore_attachments().unwrap();
        hub
    };
    let list = |hub: &HubEngine, who: &Value| {
        hub.rpc("human_channels_list", &json!({}), Some(who))
            .unwrap()["channels"][0]
            .clone()
    };
    let hub = reopen();
    assert_eq!(list(&hub, &alice)["warning"], false);
    let bob_warning = list(&hub, &bob);
    assert_eq!(bob_warning["warning"], true);
    assert!(s(&bob_warning, "detail").contains("outcome unknown"));
    assert!(s(&bob_warning, "detail").contains("Bob's response lost"));

    let delivery = |id| {
        hub.inner
            .db
            .query(
                "SELECT status,delivered_ms,last_error FROM hub_channel_deliveries WHERE signal_id=?",
                &[json!(id)],
            )
            .unwrap()
            .remove(0)
    };
    let binding = |who: &Value| {
        hub.inner.db.query("SELECT updated_ms,delivery_verified_ms FROM hub_human_channels WHERE principal_id=?", &[who["principal_id"].clone()]).unwrap().remove(0)
    };
    let alice_binding = binding(&alice);
    assert_eq!(alice_binding["updated_ms"], updated);
    assert_eq!(alice_binding["delivery_verified_ms"], verified);
    assert_eq!(delivery("alice-cleared")["last_error"], "Response lost");
    assert_eq!(delivery("bob-active")["delivered_ms"], updated);
    assert_eq!(list(&hub, &orphan)["warning"], true);
    // Read all three tied rows in descending row order, then check the success masks the earlier error.
    assert!(s(&list(&hub, &carol), "detail").contains("After success"));
    hub.inner.db.execute("UPDATE hub_channel_deliveries SET last_error=NULL WHERE signal_id='carol-after-success'", &[]).unwrap();
    assert_eq!(list(&hub, &carol)["warning"], false);
    assert_eq!(delivery("carol-retrying")["status"], "in_flight");
    assert_eq!(delivery("carol-in-flight")["status"], "in_flight");

    let restore_publication = |who: &Value, signal: &str| {
        let pid = s(who, "principal_id");
        let seq = send_from(
            &hub,
            &listener_id(pid, "human", "default"),
            signal,
            pid,
            "sender",
        );
        hub.inner
            .db
            .execute(
                "UPDATE hub_channel_deliveries SET seq=? WHERE signal_id=?",
                &[seq, json!(signal)],
            )
            .unwrap();
    };
    // A fresh signal for each existing delivery reaches the reservation fence.
    for (who, signal) in [(&alice, "alice-cleared"), (&bob, "bob-active")] {
        restore_publication(who, signal);
    }
    let plugin = hub.plugin("fixture").unwrap();
    assert!(hub.reserve_deliveries(&plugin).unwrap().is_empty());

    let current_warning =
        "Delivery outcome unknown; automatic replay stopped to avoid duplicates. Err B";
    assert_eq!(list(&hub, &frank)["detail"], current_warning);
    for (who, signal, error) in [
        (&alice, "alice-retry", "Cleared by Send Test"),
        (&frank, "frank-retry", "Err A"),
    ] {
        assert_eq!(delivery(signal)["status"], "failed");
        assert_eq!(delivery(signal)["last_error"], error);
        restore_publication(who, signal);
        let pending = hub.reserve_deliveries(&plugin).unwrap();
        assert_eq!(pending.len(), 1, "Expected retry for {signal}");
        assert_eq!(pending[0]["signal"]["signal_id"], signal);
        assert_eq!(delivery(signal)["status"], "in_flight");
        assert!(delivery(signal)["last_error"].is_null(), "{signal}");
    }
    assert_eq!(list(&hub, &alice)["warning"], false);
    let frank_channel = list(&hub, &frank);
    assert_eq!(frank_channel["warning"], true);
    assert_eq!(frank_channel["detail"], current_warning);

    let test_saved = |who| {
        assert_eq!(
            hub.rpc(
                "human_channels_test",
                &json!({"plugin_id":"fixture"}),
                Some(who)
            )
            .unwrap()["ok"],
            true
        );
        assert_eq!(list(&hub, who)["warning"], false);
    };
    // Starting the child recovers Carol's unsettled predecessor reservation.
    hub.ensure_process(&plugin).unwrap();
    let carol_outcome = delivery("carol-in-flight");
    assert_eq!(carol_outcome["status"], "effect_unknown");
    assert!(n(&carol_outcome, "delivered_ms") >= verified);

    hub.plugin_frame(
        "fixture",
        &json!({"op":"health","service_label":"Replacement account","delivery_unverified":true}),
    );
    assert!(binding(&erin)["delivery_verified_ms"].is_null());
    assert_eq!(delivery("erin-unknown")["last_error"], "Response lost");
    let erin_channel = list(&hub, &erin);
    assert_eq!(erin_channel["warning"], true);
    assert_eq!(erin_channel["delivery_unverified"], true);
    assert_eq!(
        s(&erin_channel, "detail").trim_end(),
        "Delivery unverified for Replacement account."
    );
    let unverified = list(&hub, &alice);
    assert_eq!(unverified["delivery_unverified"], true);
    assert!(!s(&unverified, "detail").contains("Response lost"));
    assert_eq!(delivery("alice-cleared")["status"], "effect_unknown");
    assert!(delivery("alice-cleared")["last_error"].is_null());
    assert!(s(&list(&hub, &bob), "detail").contains("Bob's response lost"));
    test_saved(&alice);
    test_saved(&bob);
    assert!(hub.reserve_deliveries(&plugin).unwrap().is_empty());
    drop(hub);

    let restarted = reopen();
    assert!(restarted.reserve_deliveries(&plugin).unwrap().is_empty());
    assert_eq!(list(&restarted, &alice)["warning"], false);
    assert_eq!(list(&restarted, &bob)["warning"], false);
    assert_eq!(list(&restarted, &carol)["warning"], true);
}

#[test]
fn ack_between_reservation_and_handoff_does_not_mask_unknown_delivery() {
    let dir = temp();
    let hub = test_engine(&dir);
    hub.pause_worker();
    hub.set_plugin_roots(&[fixture(&dir)]).unwrap();
    let alice = principal("alice");
    hub.rpc("human_channels_configure", &json!({"plugin_id":"fixture","hub_config":{"credential":"saved"},"user_config":{"address":"room"}}), Some(&alice)).unwrap();
    let plugin = hub.plugin("fixture").unwrap();
    let process = hub.ensure_process(&plugin).unwrap();
    let node = listener_id(s(&alice, "principal_id"), "human", "default");
    send(&hub, &node, "unknown");
    let pending = hub.reserve_deliveries(&plugin).unwrap();
    assert_eq!(pending.len(), 1);
    hub.delivery_result("fixture", &json!({"delivery_id":pending[0]["delivery_id"],"effect_unknown":true,"error":"Response lost"})).unwrap();
    send(&hub, &node, "acked");
    // Schedule the persisted ack after selection, before replay's final eligibility check.
    hub.inner.db.execute("CREATE TRIGGER ack_on_reservation AFTER INSERT ON hub_channel_deliveries WHEN NEW.signal_id='acked' BEGIN UPDATE hub_signals SET acked_at_ms=NEW.delivered_ms WHERE signal_id=NEW.signal_id; END", &[]).unwrap();
    hub.replay(&plugin, &process).unwrap();
    assert_eq!(hub.inner.db.query("SELECT status,reservation_id,next_retry_ms,last_error FROM hub_channel_deliveries WHERE signal_id='acked'", &[]).unwrap(), [json!({"status":"failed","reservation_id":null,"next_retry_ms":0,"last_error":null})]);
    let list = hub
        .rpc("human_channels_list", &json!({}), Some(&alice))
        .unwrap();
    assert_eq!(list["channels"][0]["warning"], true);
    assert!(s(&list["channels"][0], "detail").contains("outcome unknown"));
}

#[test]
fn malformed_delivery_after_save_stays_fenced_and_health_does_not_restore_its_warning() {
    let dir = temp();
    let hub = test_engine(&dir);
    hub.pause_worker();
    hub.set_plugin_roots(&[fixture(&dir)]).unwrap();
    let owner = principal("alice");
    let rpc = |op, mut params: Value| {
        params["plugin_id"] = json!("fixture");
        hub.rpc(op, &params, Some(&owner)).unwrap()
    };
    let list = || rpc("human_channels_list", json!({}))["channels"][0].clone();
    rpc(
        "human_channels_configure",
        json!({"hub_config":{"credential":"saved"},"user_config":{"address":"room"}}),
    );
    let plugin = hub.plugin("fixture").unwrap();
    let node = listener_id("none#alice", "human", "default");
    let prior_ms = now_ms();
    let future_ms = prior_ms + 60_000;
    hub.inner.db.execute("INSERT INTO hub_channel_deliveries(plugin_id,principal_id,signal_id,seq,status,delivered_ms) VALUES('fixture','none#alice','prior-delivery',1,'delivered',?)", &[json!(prior_ms)]).unwrap();
    for (signal, key, value) in [
        ("bad-id", "external_msg_id", json!(17)),
        ("bad-ids", "external_msg_ids", json!(["valid", 17])),
    ] {
        send(&hub, &node, signal);
        let reservations = hub.reserve_deliveries(&plugin).unwrap();
        assert_eq!(reservations.len(), 1);
        assert_eq!(reservations[0]["signal"]["signal_id"], signal);
        // Model a reservation from an earlier tick without expiring the claim or sleeping.
        let reserved_ms = now_ms() - 1_000;
        hub.inner
            .db
            .execute(
                "UPDATE hub_channel_deliveries SET delivered_ms=? WHERE signal_id=?",
                &[json!(reserved_ms), json!(signal)],
            )
            .unwrap();
        let save_started = now_ms();
        let saved = rpc(
            "human_channels_configure",
            json!({"display_label":"Saved room"}),
        );
        assert_eq!(saved["channels"][0]["warning"], false);
        let binding = &hub
            .inner
            .db
            .query("SELECT updated_ms FROM hub_human_channels", &[])
            .unwrap()[0];
        assert!((save_started..=now_ms()).contains(&n(binding, "updated_ms")));
        let watermark = future_ms - 1;
        let set_prior_delivery_ms = |ms| {
            hub.inner.db.execute("UPDATE hub_channel_deliveries SET delivered_ms=? WHERE signal_id='prior-delivery'", &[json!(ms)]).unwrap();
        };
        set_prior_delivery_ms(future_ms);
        hub.inner
            .db
            .execute(
                "UPDATE hub_human_channels SET updated_ms=?",
                &[json!(watermark)],
            )
            .unwrap();
        let mut result =
            json!({"op":"delivered","delivery_id":reservations[0]["delivery_id"],"ok":true});
        result[key] = value;
        hub.plugin_frame("fixture", &result);
        let row = &hub.inner.db.query("SELECT status,delivered_ms,(SELECT updated_ms FROM hub_human_channels) AS updated_ms FROM hub_channel_deliveries WHERE signal_id=?", &[json!(signal)]).unwrap()[0];
        assert_eq!(row["status"], "effect_unknown");
        assert_eq!(row["delivered_ms"], watermark);
        // The injected future success masks this warning, but must not inflate its timestamp.
        assert_eq!(list()["warning"], false);
        set_prior_delivery_ms(prior_ms);
        // Restore the Save watermark before checking the warning and continuing the lifecycle.
        hub.inner
            .db
            .execute(
                "UPDATE hub_human_channels SET updated_ms=?",
                &[binding["updated_ms"].clone()],
            )
            .unwrap();
        let channel = list();
        assert_eq!(channel["warning"], true);
        assert!(s(&channel, "detail").contains("Channel returned invalid delivery message IDs"));
        assert!(hub.reserve_deliveries(&plugin).unwrap().is_empty());
    }

    let test_started = now_ms();
    assert_eq!(rpc("human_channels_test", json!({}))["ok"], true);
    // Force the persisted timestamps to tie, independent of subprocess latency.
    hub.inner.db.execute("UPDATE hub_channel_deliveries SET delivered_ms=(SELECT delivery_verified_ms FROM hub_human_channels)", &[]).unwrap();
    assert_eq!(list()["warning"], false);
    let binding = || {
        hub.inner
            .db
            .query("SELECT delivery_verified_ms FROM hub_human_channels", &[])
            .unwrap()
            .remove(0)
    };
    assert!((test_started..=now_ms()).contains(&n(&binding(), "delivery_verified_ms")));
    hub.plugin_frame(
        "fixture",
        &json!({"op":"health","service_label":"Replacement account","delivery_unverified":true}),
    );
    let unverified = binding();
    assert!(unverified["delivery_verified_ms"].is_null());

    let channel = list();
    assert_eq!(channel["delivery_unverified"], true);
    assert_eq!(channel["warning"], true);
    assert!(s(&channel, "detail").starts_with("Delivery unverified for Replacement account."));
    assert!(hub.reserve_deliveries(&plugin).unwrap().is_empty());
}

#[test]
fn process_exit_recovery_warns_about_a_delivery_reserved_before_personal_save() {
    let dir = temp();
    let root = fixture(&dir);
    let path = root.join("fixture/plugin.json");
    let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    manifest["command"] = json!(["python3", "-c", "import json, sys\nfor line in sys.stdin:\n    if json.loads(line)['op'] == 'deliver':\n        sys.exit(1)"]);
    std::fs::write(path, manifest.to_string()).unwrap();
    let hub = test_engine(&dir);
    hub.pause_worker();
    hub.set_plugin_roots(&[root]).unwrap();
    let owner = principal("alice");
    let configure = |mut params: Value| {
        params["plugin_id"] = json!("fixture");
        hub.rpc("human_channels_configure", &params, Some(&owner))
            .unwrap()
    };
    configure(json!({"hub_config":{"credential":"saved"},"user_config":{"address":"room"}}));
    let plugin = hub.plugin("fixture").unwrap();
    let process = hub.ensure_process(&plugin).unwrap();
    let node = listener_id("none#alice", "human", "default");
    send(&hub, &node, "other-delivery");
    send(&hub, &node, "crashed-delivery");
    let reservations = hub.reserve_deliveries(&plugin).unwrap();
    assert_eq!(reservations.len(), 2);
    assert_eq!(reservations[1]["signal"]["signal_id"], "crashed-delivery");
    let reserved_ms = now_ms() - 1_000;
    hub.inner
        .db
        .execute(
            "UPDATE hub_channel_deliveries SET delivered_ms=? WHERE signal_id='crashed-delivery'",
            &[json!(reserved_ms)],
        )
        .unwrap();
    assert_eq!(
        configure(json!({"display_label":"Saved room"}))["channels"][0]["warning"],
        false
    );
    let watermark = now_ms() + 60_000;
    hub.inner
        .db
        .execute(
            "UPDATE hub_human_channels SET updated_ms=?",
            &[json!(watermark)],
        )
        .unwrap();
    process.send(&reservations[1]).unwrap();
    wait_for(|| !process.alive());
    hub.ensure_process(&plugin).unwrap();

    let row = &hub.inner.db.query("SELECT status,delivered_ms,(SELECT updated_ms FROM hub_human_channels) AS updated_ms FROM hub_channel_deliveries WHERE signal_id='crashed-delivery'", &[]).unwrap()[0];
    assert_eq!(row["status"], "effect_unknown");
    assert_eq!(row["delivered_ms"], row["updated_ms"]);
    assert_eq!(row["delivered_ms"], watermark);
    assert!(n(row, "delivered_ms") > reserved_ms);
    assert_eq!(hub.inner.db.query("SELECT status,last_error FROM hub_channel_deliveries WHERE signal_id='other-delivery'", &[]).unwrap(), [json!({"status":"effect_unknown","last_error":null})]);
    let inventory = hub
        .rpc("human_channels_list", &json!({}), Some(&owner))
        .unwrap();
    let channel = &inventory["channels"][0];
    assert_eq!(channel["warning"], true);
    assert!(s(channel, "detail").contains("Channel process exited before confirming delivery"));
    assert!(hub.reserve_deliveries(&plugin).unwrap().is_empty());
}

#[test]
fn non_admin_reset_or_empty_hub_config_cannot_clear_other_users_warning() {
    let dir = temp();
    let hub = test_engine(&dir);
    hub.pause_worker();
    hub.set_plugin_roots(&[fixture(&dir)]).unwrap();
    let alice = json!({"principal_id":"oidc:https://id.example.com|alice","owner_user":"alice","oidc":true});
    let bob =
        json!({"principal_id":"oidc:https://id.example.com|bob","owner_user":"bob","oidc":true});
    let configure = |caller: &Value, mut patch: Value| {
        patch["plugin_id"] = json!("fixture");
        hub.rpc("human_channels_configure", &patch, Some(caller))
    };
    configure(
        &principal("admin"),
        json!({"hub_config":{"credential":"saved"}}),
    )
    .unwrap();
    configure(&alice, json!({"user_config":{"address":"alice-room"}})).unwrap();
    configure(&bob, json!({"user_config":{"address":"bob-room"}})).unwrap();
    let pid = s(&bob, "principal_id");
    send_from(
        &hub,
        &listener_id(pid, "human", "default"),
        "bob-unknown",
        pid,
        "sender",
    );
    let plugin = hub.plugin("fixture").unwrap();
    let pending = hub.reserve_deliveries(&plugin).unwrap();
    assert_eq!(pending.len(), 1);
    hub.delivery_result("fixture", &json!({"delivery_id":pending[0]["delivery_id"],"effect_unknown":true,"error":"Bob's response lost"})).unwrap();
    let updated_ms = || {
        hub.inner
            .db
            .query(
                "SELECT updated_ms FROM hub_human_channels WHERE principal_id=?",
                &[bob["principal_id"].clone()],
            )
            .unwrap()[0]["updated_ms"]
            .clone()
    };
    let before = updated_ms();
    let assert_bob_unchanged = || {
        let listed = hub
            .rpc("human_channels_list", &json!({}), Some(&bob))
            .unwrap();
        assert!(s(&listed["channels"][0], "detail").contains("Bob's response lost"));
        assert_eq!(updated_ms(), before);
    };
    assert_bob_unchanged();
    for patch in [
        json!({"clear_hub_config":true}),
        json!({"reset_hub":true}),
        json!({"inbound_mode":"primary"}),
    ] {
        assert!(configure(&alice, patch)
            .unwrap_err()
            .starts_with("FORBIDDEN:"));
        assert_bob_unchanged();
    }
    for patch in [json!({"reset":true}), json!({"hub_config":{}})] {
        assert_eq!(configure(&alice, patch).unwrap()["committed"], true);
        assert_bob_unchanged();
    }
    assert!(hub.reserve_deliveries(&plugin).unwrap().is_empty());
}

#[test]
fn manual_private_identity_and_pair_redemption_share_ownership_policy() {
    let dir = temp();
    let e = test_engine(&dir);
    e.set_plugin_roots(&[]).unwrap();
    e.inner.plugins.lock().unwrap().push(hub_plugins::test_descriptor(&dir, "fixture", vec![], json!({"displayName":"Fixture Channel","fields":[{"key":"destination","scope":"user","type":"string","required":true}],"pairing":{"supported":true,"privateIdentityField":"destination"}})));
    e.pause_worker();
    let alice = json!({"principal_id":"oidc:https://id.example.com|alice","owner_user":"alice"});
    let bob = json!({"principal_id":"none#bob","owner_user":"bob"});
    e.rpc(
        "human_channels_configure",
        &json!({"plugin_id":"fixture","user_config":{"destination":" 42 "},"enabled":false}),
        Some(&alice),
    )
    .unwrap();
    let binding = e
        .inner
        .db
        .query("SELECT * FROM hub_human_channels", &[])
        .unwrap()
        .remove(0);
    assert_eq!(
        parse(&binding, "user_config_json")["_external_user_id"],
        "42"
    );
    assert_eq!(parse(&binding, "user_config_json")["destination"], "42");
    for destination in ["42", " 42 "] {
        assert!(e
            .rpc(
                "human_channels_configure",
                &json!({"plugin_id":"fixture","user_config":{"destination":destination}}),
                Some(&bob)
            )
            .unwrap_err()
            .contains("DESTINATION_IN_USE"));
    }
    e.inner.db.execute("INSERT INTO hub_pairing_codes(code,plugin_id,principal_id,owner_user,created_ms,expires_ms) VALUES('cito-owner','fixture','none#bob','bob',?,?)",&[json!(now_ms()),json!(now_ms()+60_000)]).unwrap();
    assert!(e.redeem("fixture",&json!({"code":"cito-owner","is_private_chat":true,"external_chat_id":"42","external_user_id":"42","user_config_patch":{"destination":"42"}})).unwrap_err().contains("DESTINATION_IN_USE"));
    let plugin = e.plugin("fixture").unwrap();
    e.inner
        .db
        .transaction(|c| {
            replace_destination(
                c,
                &plugin,
                "https://id.example.com#alice",
                None,
                &json!({"_external_chat_id":"42","_external_user_id":"42"}),
            )
        })
        .unwrap();
    e.inner.db.execute("UPDATE hub_pairing_codes SET instruction='Pair',pairing_command='/start cito-owner',pairing_url='https://example.com/pair'",&[]).unwrap();
    e.inner
        .db
        .execute(
            "UPDATE hub_pairing_codes SET principal_id=?,owner_user='alice'",
            &[alice["principal_id"].clone()],
        )
        .unwrap();
    let list = e.channel_list(&alice).unwrap();
    assert_eq!(list["channels"][0]["configured"], true);
    assert_eq!(list["channels"][0]["fields"][0]["value"], "42");
    assert_eq!(list["channels"][0]["pairing_pending"], true);
    assert_eq!(
        list["channels"][0]["pairing_url"],
        "https://example.com/pair"
    );
}
#[test]
fn unthreaded_reply_uses_latest_settlement_and_threaded_reply_disambiguates_legacy_bindings() {
    let dir = temp();
    let e = test_engine(&dir);
    e.set_plugin_roots(&[]).unwrap();
    put(&e, "sender-a", "none#alice", "workspace");
    put(&e, "sender-b", "none#alice", "workspace");
    let config = json!({"_external_chat_id":"42","_external_user_id":"42"}).to_string();
    e.inner.db.transaction(|c|{
        c.execute("INSERT INTO hub_human_channels(principal_id,plugin_id,owner_user,user_config_json) VALUES('none#alice','fixture','alice',?)",&[json!(config)])?;
        for (signal,sender) in [("a1","sender-a"),("a2","sender-a")] {
            c.execute("INSERT INTO hub_channel_deliveries(plugin_id,principal_id,signal_id,seq,status,delivered_ms,from_listener_id,outcome_ms) VALUES('fixture','none#alice',?1,1,'delivered',?2,?3,?2)",&[json!(signal),json!(now_ms()),json!(sender)])?;
            c.execute("INSERT INTO hub_channel_delivery_msgs(plugin_id,principal_id,external_msg_id,signal_id,from_listener_id,seq) VALUES('fixture','none#alice',?,?,?,1)",&[json!(signal),json!(signal),json!(sender)])?;
        }
        Ok(())
    }).unwrap();
    let mut reply = json!({"update_id":"one-sender","external_chat_id":"42","external_user_id":"42","text":"Continue"});
    assert_eq!(e.inbound_reply("fixture", &reply).unwrap()["ok"], true);
    // Model a lower-seq delivery settling later in the same millisecond. A newer
    // failure is not a delivered notification and must not mask that success.
    e.inner.db.transaction(|c| {
        let settled_ms = now_ms();
        c.execute("UPDATE hub_channel_deliveries SET delivered_ms=?1,outcome_ms=?1,seq=3", &[json!(settled_ms)])?;
        c.execute("UPDATE hub_channel_delivery_msgs SET seq=3", &[])?;
        c.execute("INSERT INTO hub_channel_deliveries(plugin_id,principal_id,signal_id,seq,status,delivered_ms,from_listener_id,outcome_ms) VALUES('fixture','none#alice','b1',2,'delivered',?1,'sender-b',?1),('fixture','none#alice','failed',4,'failed',?2,NULL,?2)", &[json!(settled_ms),json!(settled_ms+1)])?;
        Ok(())
    }).unwrap();
    reply["op"] = json!("inbound_reply");
    reply["update_id"] = json!("two-senders");
    for malformed in [json!(42), json!(""), json!(" \t"), json!({})] {
        reply["reply_to_external_msg_id"] = malformed;
        let rejected = e.plugin_frame("fixture", &reply).unwrap();
        assert_eq!(rejected["ok"], false);
        assert!(s(&rejected, "error").starts_with("INVALID_INPUT:"));
    }
    reply["reply_to_external_msg_id"] = Value::Null;
    let ack = e.plugin_frame("fixture", &reply).unwrap();
    assert!(ack["signal_id"].is_string());
    assert_eq!(
        ack,
        json!({"op":"reply_ack","update_id":"two-senders","ok":true,"signal_id":ack["signal_id"],"error":null})
    );
    let routed = e.inner.db.query("SELECT subject, remote_ingress, json_extract(CAST(data AS TEXT),'$.in_reply_to') AS source FROM hub_signals WHERE signal_id=?", &[ack["signal_id"].clone()]).unwrap();
    assert_eq!(
        routed,
        vec![json!({"subject":"cito.signal.sender-b","source":"b1","remote_ingress":null})]
    );
    for missing in [Value::Null, json!("")] {
        e.inner
            .db
            .execute(
                "UPDATE hub_channel_deliveries SET from_listener_id=? WHERE signal_id='b1'",
                &[missing],
            )
            .unwrap();
        reply["update_id"] = json!("no-return-address");
        assert_eq!(
            e.plugin_frame("fixture", &reply).unwrap(),
            json!({"op":"reply_ack","update_id":"no-return-address","ok":false,"error":"LISTENER_NOT_FOUND: Latest notification has no return address; reply to a specific message"})
        );
    }
    reply["update_id"] = json!("explicit-thread");
    reply["reply_to_external_msg_id"] = json!("a1");
    assert_eq!(e.inbound_reply("fixture", &reply).unwrap()["ok"], true);
    e.inner
        .db
        .execute(
            "UPDATE hub_channel_deliveries SET outcome_ms=? WHERE signal_id='b1'",
            &[json!(now_ms() - 8 * 86_400_000)],
        )
        .unwrap();
    reply
        .as_object_mut()
        .unwrap()
        .remove("reply_to_external_msg_id");
    reply["update_id"] = json!("one-recent");
    assert_eq!(e.inbound_reply("fixture", &reply).unwrap()["ok"], true);
    e.inner.db.execute("INSERT INTO hub_human_channels(principal_id,plugin_id,owner_user,user_config_json,enabled) VALUES('none#bob','fixture','bob',?,0)",&[json!(config)]).unwrap();
    reply["update_id"] = json!("duplicate-identity");
    assert!(e
        .inbound_reply("fixture", &reply)
        .unwrap_err()
        .contains("AMBIGUOUS_REPLY"));
    reply["reply_to_external_msg_id"] = json!("a1");
    assert_eq!(e.inbound_reply("fixture", &reply).unwrap()["ok"], true);
    let published = e
        .inner
        .db
        .query(
            "SELECT json_extract(CAST(data AS TEXT),'$.from.principal_id') AS pid FROM hub_signals",
            &[],
        )
        .unwrap();
    assert_eq!(published.len(), 5);
    assert!(published.iter().all(|row| row["pid"] == "none#alice"));
}
#[test]
fn chat_started_verifies_all_matching_bindings_and_silently_deduplicates() {
    let dir = temp();
    let e = test_engine(&dir);
    e.pause_worker();
    e.inner
        .plugins
        .lock()
        .unwrap()
        .push(hub_plugins::test_descriptor(
            &dir,
            "fixture",
            vec![],
            json!({"fields":[{"scope":"user","key":"address","type":"string"}],
                "pairing":{"privateIdentityField":"address"}}),
        ));
    e.inner.db.transaction(|c| {
        c.execute("INSERT INTO hub_plugin_services(plugin_id,service_state_json) VALUES('fixture','{\"reply_floor\":10}')", &[])?;
        for (pid, plugin, config) in [
            ("none#alice", "fixture", json!({"_external_chat_id":"room","_external_user_id":"user"})),
            ("none#bob", "fixture", json!({"_external_chat_id":"room","_external_user_id":"user"})),
            ("none#carol", "fixture", json!({"_external_chat_id":"room","_external_user_id":"other","address":"private"})),
            ("none#dave", "fixture", json!({"address":"private"})),
            ("none#alice", "secondary", json!({"_external_chat_id":"room","_external_user_id":"user"})),
        ] {
            c.execute("INSERT INTO hub_human_channels(principal_id,plugin_id,user_config_json) VALUES(?,?,?)", &[json!(pid),json!(plugin),json!(config.to_string())])?;
            c.execute("INSERT INTO hub_channel_deliveries(plugin_id,principal_id,signal_id,seq,status,delivered_ms,last_error) VALUES(?,?,'notification',1,'failed_permanent',?,'Cannot deliver')", &[json!(plugin),json!(pid),json!(now_ms())])?;
        }
        Ok(())
    }).unwrap();
    let events = e.subscribe(None).unwrap();
    let start = |update: &str, chat: &str, user: &str, duplicate: bool| {
        let ack = e.plugin_frame("fixture", &json!({"op":"chat_started","update_id":update,"external_chat_id":chat,"external_user_id":user}));
        assert_eq!(
            ack,
            Some(
                json!({"op":"reply_ack","update_id":update,"ok":true,"duplicate":duplicate,"error":null})
            )
        );
    };
    start("9", "room", "user", true); // Below the cursor floor; no binding effects.
    start("10", "unpaired", "unpaired", false);
    start("10", "room", "user", true); // The unbound update was still recorded.
    start("11", "private", "other", false); // Legacy binding only matches a private chat.
    assert!(matches!(events.try_recv(), Err(mpsc::TryRecvError::Empty)));
    let binding_status = || {
        e.inner.db.query("SELECT b.principal_id,b.plugin_id,b.delivery_verified_ms IS NOT NULL AS verified,d.last_error,d.status FROM hub_human_channels b JOIN hub_channel_deliveries d USING(plugin_id,principal_id) ORDER BY b.plugin_id,b.principal_id", &[]).unwrap()
    };
    assert!(binding_status()
        .iter()
        .all(|row| row["verified"] == 0 && row["last_error"] == "Cannot deliver"));
    start("12", "room", "user", false);
    assert_eq!(events.try_recv().unwrap(), json!({"type":"kv"}));
    start("13", "private", "private", false);
    assert_eq!(events.try_recv().unwrap(), json!({"type":"kv"}));
    start("13", "private", "private", true);
    let ack = e.plugin_frame(
        "fixture",
        &json!({"op":"chat_started","update_id":"malformed"}),
    );
    assert_eq!(
        ack,
        Some(
            json!({"op":"reply_ack","update_id":"malformed","ok":false,"error":"INVALID_INPUT: external_chat_id is required"})
        )
    );
    e.inner.db.execute("UPDATE hub_plugin_services SET service_state_json='{\"reply_floor\":10,\"inbound_mode\":\"outbound_only\"}' WHERE plugin_id='fixture'", &[]).unwrap();
    start("14", "room", "other", false); // Would verify Carol in primary mode.
    start("14", "room", "other", true);
    assert!(matches!(events.try_recv(), Err(mpsc::TryRecvError::Empty)));
    for row in binding_status() {
        let verified = row["plugin_id"] == "fixture" && row["principal_id"] != "none#carol";
        assert_eq!(row["verified"], i64::from(verified), "{row}");
        assert_eq!(
            row["last_error"],
            if verified {
                Value::Null
            } else {
                json!("Cannot deliver")
            }
        );
        assert_eq!(row["status"], "failed_permanent");
    }
    assert_eq!(e.inner.db.query("SELECT update_id FROM hub_processed_replies WHERE plugin_id='fixture' ORDER BY update_id", &[]).unwrap(), ["10", "11", "12", "13", "14"].map(|id| json!({"update_id":id})));
    assert!(e
        .inner
        .db
        .query("SELECT signal_id FROM hub_signals", &[])
        .unwrap()
        .is_empty());
}

#[test]
fn stopped_channel_process_waits_for_its_reader_callback() {
    let dir = temp();
    let root = fixture(&dir);
    let mut plugin = hub_plugins::discover(&[(root, false)], None)
        .unwrap()
        .remove(0);
    plugin.command = vec![
        "/bin/sh".into(),
        "-c".into(),
        "printf '%s\\n' '{\"op\":\"cursor_save\",\"cursor\":\"old\"}'; read line".into(),
    ];
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release = Mutex::new(release_rx);
    let process = Arc::new(
        ChannelProcess::spawn(
            &plugin,
            Arc::new(move |_| {
                started_tx.send(()).unwrap();
                release.lock().unwrap().recv().unwrap();
                None
            }),
        )
        .unwrap(),
    );
    started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let (done_tx, done_rx) = mpsc::channel();
    let stopping = process.clone();
    let worker = thread::spawn(move || {
        stopping.shutdown();
        done_tx.send(()).unwrap();
    });
    assert!(
        done_rx.recv_timeout(Duration::from_millis(30)).is_err(),
        "shutdown returned before the callback quiesced"
    );
    release_tx.send(()).unwrap();
    done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    worker.join().unwrap();
    drop(process);
}
#[test]
fn pairing_preparation_quiesces_old_credential_frames_before_commit() {
    let dir = temp();
    let root = fixture(&dir);
    let e = test_engine(&dir);
    e.pause_worker();
    let script = r#"
import json, os, pathlib, sys, time
credential = None
for line in sys.stdin:
    request = json.loads(line)
    op = request['op']
    if op == 'configure':
        credential = request['hub_config'].get('credential')
    elif op == 'format_pair':
        print(json.dumps({'op':'rpc_result', 'req_id':request['req_id'],
                          'ok':True, 'instruction':'Pair with fixture'}), flush=True)
        following = json.loads(sys.stdin.readline())
        pathlib.Path('gate.tmp').write_text(json.dumps({'credential':credential, 'following':following}))
        pathlib.Path('gate.tmp').replace('gate.json')
        deadline = time.monotonic() + 3
        while not pathlib.Path('release').exists() and time.monotonic() < deadline:
            time.sleep(0.005)
        frames = [{'op':'cursor_save', 'cursor':'old-credential-cursor'},
                  {'op':'health', 'error':'Old credential poll failure'}]
        try:
            os.write(sys.stdout.fileno(), ''.join(json.dumps(f) + '\n' for f in frames).encode())
        except BrokenPipeError:
            pass  # Quiescing preparation can already have closed its reader.
        if following['op'] == 'shutdown':
            break
    elif op == 'test':
        print(json.dumps({'op':'rpc_result', 'req_id':request['req_id'], 'ok':True}), flush=True)
    elif op == 'shutdown':
        break
"#;
    let mut plugin = hub_plugins::discover(&[(root, false)], None)
        .unwrap()
        .remove(0);
    plugin.command = vec!["python3".into(), "-c".into(), script.into()];
    let plugin_dir = plugin.plugin_dir.clone();
    *e.inner.plugins.lock().unwrap() = vec![plugin];
    e.inner
        .db
        .transaction(|c| {
            save_service(c, "fixture", &json!({"credential":"A"}))?;
            Ok(())
        })
        .unwrap();
    let caller = json!({"principal_id":"none#alice","owner_user":"alice"});
    let pairing = {
        let e = e.clone();
        let caller = caller.clone();
        thread::spawn(move || {
            e.rpc(
                "human_channel_pair_start",
                &json!({"plugin_id":"fixture","hub_config":{"credential":"B"}}),
                Some(&caller),
            )
        })
    };
    let gate_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wait_for(|| plugin_dir.join("gate.json").exists());
        let gate: Value =
            serde_json::from_str(&std::fs::read_to_string(plugin_dir.join("gate.json")).unwrap())
                .unwrap();
        // Release the queued A frames at the boundary where the old path would
        // already have committed B and reconfigured this same polling reader.
        std::fs::write(plugin_dir.join("release"), "").unwrap();
        gate
    }));
    // Always release the child before joining, including a failed gate assertion.
    std::fs::write(plugin_dir.join("release"), "").unwrap();
    let paired = pairing.join().unwrap();
    let gate = gate_result.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    assert_eq!(gate["credential"], "A");
    assert_eq!(gate["following"]["op"], "shutdown");
    let paired = paired.unwrap();
    assert_eq!(paired["committed"], true);
    assert!(paired["code"].is_string());
    // Synchronize with the restarted process after it has received B.
    assert_eq!(
        e.rpc(
            "human_channels_test",
            &json!({"plugin_id":"fixture"}),
            Some(&caller)
        )
        .unwrap()["ok"],
        true
    );
    e.inner
        .db
        .transaction(|c| {
            let (cfg, state) = service(c, "fixture")?;
            assert_eq!(cfg["credential"], "B");
            assert!(state.get("cursor").is_none(), "{state}");
            assert!(state.get("reply_floor").is_none(), "{state}");
            assert!(state.get("poll_error").is_none(), "{state}");
            assert_eq!(
                c.query(
                    "SELECT code FROM hub_pairing_codes WHERE consumed_ms IS NULL",
                    &[]
                )?
                .len(),
                1
            );
            Ok(())
        })
        .unwrap();
}

#[test]
fn oidc_admin_can_edit_redacted_service_fields() {
    if std::env::var_os("CITO_TEST_ADMIN_WORKER").is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "core::hub::tests::oidc_admin_can_edit_redacted_service_fields",
                "--nocapture",
            ])
            .env("CITO_TEST_ADMIN_WORKER", "1")
            .env("CITO_OIDC_ADMIN_USERS", "lifecycle-admin")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let dir = temp();
    let root = fixture(&dir);
    let e = test_engine(&dir);
    e.set_plugin_roots(&[root]).unwrap();
    let admin = json!({"principal_id":"oidc:https://id.example.com|lifecycle-admin","owner_user":"alice","sub":"lifecycle-admin","oidc":true});
    let collision = json!({"principal_id":"oidc:https://id.example.com|guest","owner_user":"lifecycle-admin","sub":"guest","oidc":true});
    for (caller, expected) in [(&admin, true), (&collision, false)] {
        let account = e
            .rpc(
                "account_info",
                &json!({"sub":"lifecycle-admin"}),
                Some(caller),
            )
            .unwrap();
        assert_eq!(account["sub"], caller["sub"]);
        assert_eq!(account["can_configure_hub"], expected);
        let inventory = e
            .rpc("human_channels_list", &json!({}), Some(caller))
            .unwrap();
        for key in ["principal_id", "sub", "can_configure_hub"] {
            assert_eq!(inventory["account"][key], account[key]);
        }
    }
    assert!(e
        .rpc(
            "human_channels_configure",
            &json!({"plugin_id":"fixture","hub_config":{"credential":"secret"}}),
            Some(&collision)
        )
        .unwrap_err()
        .starts_with("FORBIDDEN"));
    e.rpc(
        "human_channels_configure",
        &json!({"plugin_id":"fixture","hub_config":{"credential":"secret"}}),
        Some(&admin),
    )
    .unwrap();
    let list = e
        .rpc("human_channels_list", &json!({}), Some(&admin))
        .unwrap();
    let f = &list["channels"][0]["fields"][0];
    assert_eq!(f["hidden"], false);
    assert_eq!(f["redacted"], true);
    assert_eq!(f["value"], "");
    assert_eq!(f["configured"], true);
}
#[test]
fn channel_lifecycle_secret_patches_pair_superseding_and_readiness() {
    let dir = temp();
    let root = fixture(&dir);
    let manifest_path = root.join("fixture/plugin.json");
    let mut manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest["fields"]
        .as_array_mut()
        .unwrap()
        .push(json!({"key":"user_credential","scope":"user","type":"secret","required":false}));
    std::fs::write(manifest_path, manifest.to_string()).unwrap();
    let e = test_engine(&dir);
    e.set_plugin_roots(&[root]).unwrap();
    let owner = json!({"principal_id":"none#alice","owner_user":"alice"});
    let list = || {
        e.rpc("human_channels_list", &json!({}), Some(&owner))
            .unwrap()["channels"][0]
            .clone()
    };
    let configure = |mut patch: Value| {
        patch["plugin_id"] = json!("fixture");
        e.rpc("human_channels_configure", &patch, Some(&owner))
            .unwrap()
    };
    let reg = || {
        e.inner
            .db
            .transaction(|c| {
                let b = one(
                    c,
                    "SELECT * FROM hub_human_channels WHERE plugin_id='fixture'",
                    &[],
                )?
                .ok_or("missing binding")?;
                find_human(c, &b)?.1.ok_or_else(|| "missing node".into())
            })
            .unwrap()
    };
    assert_eq!(list()["status"], "not_configured");
    assert_eq!(list()["enabled"], false);
    assert_eq!(list()["can_unpair"], false);
    configure(json!({"enabled":true,"user_config":{"address":"room"}}));
    assert_eq!(reg()["channels"]["hub:fixture"]["state"], "UNLISTENED");
    assert_eq!(list()["can_unpair"], true);
    e.inner.db.execute("INSERT INTO hub_channel_deliveries(plugin_id,principal_id,signal_id,seq,status,attempts,next_retry_ms,delivered_ms) VALUES('fixture','none#alice','failed',1,'failed_permanent',6,999999,1)",&[]).unwrap();
    let bob = principal("bob");
    let events = e.subscribe(None).unwrap();
    e.rpc(
        "human_channel_pair_start",
        &json!({"plugin_id":"fixture","hub_config":{"credential":"saved"}}),
        Some(&bob),
    )
    .unwrap();
    assert_eq!(events.try_recv().unwrap(), json!({"type":"kv"}));
    assert_eq!(reg()["channels"]["hub:fixture"]["state"], "ACTIVE");
    let retries = e.inner.db.query("SELECT status,attempts,next_retry_ms FROM hub_channel_deliveries WHERE signal_id='failed'",&[]).unwrap();
    assert_eq!(
        retries,
        [json!({"status":"failed","attempts":0,"next_retry_ms":0})]
    );
    assert_eq!(list()["status"], "ready");
    let field = list()["fields"][0].clone();
    assert_eq!(field["hidden"], false);
    assert_eq!(field["redacted"], true);
    assert_eq!(field["configured"], true);
    assert_eq!(field["value"], "");
    let non_admin = json!({"principal_id":"oidc:https://id.example.com|ordinary","owner_user":"ordinary","sub":"ordinary","oidc":true});
    let hidden = e
        .rpc("human_channels_list", &json!({}), Some(&non_admin))
        .unwrap();
    assert_eq!(hidden["channels"][0]["fields"][0]["hidden"], true);
    for value in [json!(""), json!("   "), Value::Null, json!(REDACTED_SECRET)] {
        configure(json!({"hub_config":{"credential":value}}));
        assert_eq!(
            e.inner.db.transaction(|c| service(c, "fixture")).unwrap().0["credential"],
            "saved"
        );
    }
    configure(json!({"enabled":false}));
    assert_eq!(list()["status"], "paused");
    assert_eq!(list()["fields"][1]["value"], "room");
    assert_eq!(reg()["channels"]["hub:fixture"]["state"], "UNLISTENED");
    send(&e, "other", "boundary");
    configure(json!({"enabled":true}));
    assert_eq!(list()["status"], "ready");
    assert_eq!(
        e.inner
            .db
            .query("SELECT last_delivered_seq FROM hub_human_channels", &[])
            .unwrap()[0]["last_delivered_seq"],
        1
    );
    configure(json!({"reset_user":true}));
    assert_eq!(list()["status"], "hub_ready");
    assert_eq!(list()["enabled"], false);
    assert_eq!(list()["fields"][1]["value"], "");
    let pair = || {
        e.rpc(
            "human_channel_pair_start",
            &json!({"plugin_id":"fixture"}),
            Some(&owner),
        )
        .unwrap()
    };
    let first = pair();
    assert_eq!(list()["status"], "pairing_pending");
    let second = pair();
    assert_ne!(first["code"], second["code"]);
    let redeem = |code: &Value| {
        e.redeem("fixture",&json!({"code":code,"is_private_chat":true,"external_chat_id":"external","external_user_id":"user","display_label":"Alice","user_config_patch":{"address":"paired","user_credential":"user-saved"}}))
    };
    assert!(redeem(&first["code"])
        .unwrap_err()
        .starts_with("INVALID_INPUT"));
    configure(json!({"cancel_pair":true}));
    assert!(redeem(&second["code"]).is_err());
    let redeem_without_address = |code: &Value| {
        e.redeem("fixture", &json!({"code":code,"is_private_chat":true,"external_chat_id":"external","external_user_id":"user","user_config_patch":{}}))
    };
    let incomplete = pair();
    assert_eq!(
        redeem_without_address(&incomplete["code"]).unwrap()["ok"],
        true
    );
    assert_eq!(reg()["channels"]["hub:fixture"]["state"], "UNLISTENED");
    configure(json!({"user_config":{"address":"saved-room"}}));
    assert_eq!(reg()["channels"]["hub:fixture"]["state"], "ACTIVE");
    let retained = pair();
    assert_eq!(
        redeem_without_address(&retained["code"]).unwrap()["ok"],
        true
    );
    assert_eq!(list()["fields"][1]["value"], "saved-room");
    assert_eq!(reg()["channels"]["hub:fixture"]["state"], "ACTIVE");
    configure(json!({"reset_user":true}));
    let third = pair();
    assert_eq!(redeem(&third["code"]).unwrap()["ok"], true);
    assert_eq!(list()["fields"][1]["value"], "paired");
    assert_eq!(reg()["channels"]["hub:fixture"]["state"], "ACTIVE");
    assert!(list()["detail"].as_str().unwrap().contains("Alice"));
    for value in [
        json!(""),
        json!("   "),
        Value::Null,
        json!(REDACTED_SECRET),
        json!("user-saved"),
    ] {
        configure(json!({"user_config":{"user_credential":value}}));
        let binding = e
            .inner
            .db
            .query("SELECT * FROM hub_human_channels", &[])
            .unwrap()[0]
            .clone();
        assert_eq!(
            parse(&binding, "user_config_json"),
            json!({"address":"paired","user_credential":"user-saved","_external_chat_id":"external","_external_user_id":"user"})
        );
        assert_eq!(binding["display_label"], "Alice");
        assert_eq!(list()["display_label"], "Alice");
    }
    configure(json!({"user_config":{"address":"manual"}}));
    let b = e
        .inner
        .db
        .query("SELECT * FROM hub_human_channels", &[])
        .unwrap()[0]
        .clone();
    assert_eq!(
        parse(&b, "user_config_json"),
        json!({"address":"manual","user_credential":"user-saved"})
    );
    assert!(b["display_label"].is_null());
    e.inner.db.execute("UPDATE hub_plugin_services SET service_state_json='{\"cursor\":\"77\"}' WHERE plugin_id='fixture'",&[]).unwrap();
    let old_process = e.inner.processes.lock().unwrap()["fixture"].clone();
    put(&e, "sender", "none#bob", "workspace");
    e.inner
        .db
        .execute(
            "INSERT INTO hub_processed_replies VALUES('fixture','u1',?)",
            &[json!(now_ms())],
        )
        .unwrap();
    configure(json!({"hub_config":{"credential":"rotated"}}));
    e.inner
        .db
        .execute(
            "UPDATE hub_human_channels SET user_config_json=? WHERE plugin_id='fixture'",
            &[json!(
                json!({"address":"manual","_external_chat_id":"room","_external_user_id":"user"})
                    .to_string()
            )],
        )
        .unwrap();
    e.inner.db.execute("INSERT INTO hub_channel_deliveries(plugin_id,principal_id,signal_id,seq,status,from_listener_id,delivered_ms,outcome_ms) VALUES('fixture',?1,'original',1,'delivered','sender',?2,?2)", &[owner["principal_id"].clone(),json!(now_ms())]).unwrap();
    e.inner.db.execute("INSERT INTO hub_channel_delivery_msgs(plugin_id,principal_id,external_msg_id,signal_id,from_listener_id,seq) VALUES('fixture',?,'rotated-message','original','sender',1)",
        &[owner["principal_id"].clone()]).unwrap();
    let reply = e.inbound_reply("fixture", &json!({"update_id":"u1","external_chat_id":"room","external_user_id":"user","reply_to_external_msg_id":"rotated-message","text":"new bot reply"})).unwrap();
    assert_eq!(reply["ok"], true);
    assert_ne!(reply["duplicate"], true);
    assert!(reply["signal_id"].is_string());
    assert!(!old_process.alive());
    assert_eq!(
        e.inner.db.transaction(|c| service(c, "fixture")).unwrap().1,
        json!({})
    );
    configure(json!({"reset_hub":true}));
    assert_eq!(list()["status"], "not_configured");
    assert_eq!(list()["enabled"], false);
    assert!(!e.inner.processes.lock().unwrap().contains_key("fixture"));
    assert_eq!(reg()["channels"]["hub:fixture"]["state"], "UNLISTENED");
    let missing_service = pair();
    assert_eq!(redeem(&missing_service["code"]).unwrap()["ok"], true);
    assert_eq!(list()["fields"][1]["value"], "paired");
    assert_eq!(reg()["channels"]["hub:fixture"]["state"], "UNLISTENED");
    configure(json!({"hub_config":{"credential":"restored"}}));
    assert_eq!(reg()["channels"]["hub:fixture"]["state"], "ACTIVE");
}
#[test]
fn bot_switch_marks_delivery_unverified_until_current_destination_settles() {
    let dir = temp();
    let root = fixture(&dir);
    let path = root.join("fixture/plugin.json");
    let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    manifest["serviceIdentity"] = json!({"field":"credential","separator":":"});
    manifest["pairing"]["deliveryVerificationHelpText"] =
        json!("Send /start to the bot or re-pair your account to verify delivery.");
    manifest["pairing"]["outboundOnlyDeliveryVerificationHelpText"] =
        json!("Choose Send Test to verify delivery.");
    manifest["supportsOutboundOnly"] = json!(true);
    std::fs::write(path, manifest.to_string()).unwrap();
    let e = test_engine(&dir);
    e.pause_worker();
    e.set_plugin_roots(&[root]).unwrap();
    let owner = principal("alice");
    let save = |token: &str| {
        e.rpc("human_channels_configure", &json!({"plugin_id":"fixture","hub_config":{"credential":token},"user_config":{"address":"room"}}), Some(&owner)).unwrap()
    };
    let inventory = || {
        e.rpc("human_channels_list", &json!({}), Some(&owner))
            .unwrap()["channels"][0]
            .clone()
    };
    save("1:first");
    assert_eq!(inventory()["delivery_unverified"], false);
    let node = listener_id("none#alice", "human", "default");
    let plugin = e.plugin("fixture").unwrap();
    send(&e, &node, "replaced-service");
    assert_eq!(e.reserve_deliveries(&plugin).unwrap().len(), 1);
    save("2:other");
    assert!(s(&inventory(), "detail").contains("Service identity replaced during delivery"));
    assert!(e.reserve_deliveries(&plugin).unwrap().is_empty());
    e.plugin_frame(
        "fixture",
        &json!({"op":"health","service_label":"@new_bot"}),
    );
    let channel = inventory();
    assert_eq!(channel["delivery_unverified"], true);
    let detail = s(&channel, "detail");
    assert!(detail.contains("@new_bot") && detail.contains("/start") && detail.contains("re-pair"));
    save("2:other");
    assert_eq!(inventory()["delivery_unverified"], true);
    assert!(!s(&inventory(), "detail").contains("Service identity replaced during delivery"));
    send(&e, &node, "verify-current-bot");
    e.rpc("human_channel_poll", &json!({"plugin_id":"fixture"}), None)
        .unwrap();
    wait_for(|| inventory()["delivery_unverified"] == false);

    e.rpc(
        "human_channels_configure",
        &json!({"plugin_id":"fixture","hub_config":{"credential":"3:outbound"},"inbound_mode":"outbound_only"}),
        Some(&owner),
    ).unwrap();
    let outbound = inventory();
    assert_eq!(outbound["inbound_mode"], "outbound_only");
    assert_eq!(outbound["delivery_unverified"], true);
    assert!(s(&outbound, "detail").contains("Send Test"));
    assert!(!s(&outbound, "detail").contains("/start"));
    assert_eq!(
        e.rpc(
            "human_channels_test",
            &json!({"plugin_id":"fixture"}),
            Some(&owner)
        )
        .unwrap()["ok"],
        true
    );
    assert_eq!(inventory()["delivery_unverified"], false);
    assert_eq!(inventory()["warning"], false);
}

#[test]
fn send_test_wait_allows_hub_channel_poll_and_rejects_missing_status() {
    let dir = temp();
    let root = fixture(&dir);
    let plugin_dir = root.join("fixture");
    let manifest_path = plugin_dir.join("plugin.json");
    let mut manifest: Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    let script = plugin_dir.join("test_pipe.py");
    std::fs::write(
        &script,
        r#"import json, pathlib, sys
for line in sys.stdin:
    frame = json.loads(line)
    if frame['op'] == 'test':
        test = frame['req_id']
        if frame['user_config'].get('address') == 'invalid-effect':
            print(json.dumps({'op':'rpc_result','req_id':test,'ok':True,'effect_unknown':'false'}), flush=True)
            continue
        pathlib.Path('test-received').touch()
    if frame['op'] == 'deliver':
        print(json.dumps({'op':'rpc_result','req_id':test}), flush=True)
        print(json.dumps({'op':'delivered','delivery_id':frame['delivery_id']}), flush=True)
"#,
    )
    .unwrap();
    manifest["command"] = json!(["python3", script]);
    std::fs::write(manifest_path, manifest.to_string()).unwrap();
    let e = test_engine(&dir);
    e.pause_worker();
    e.set_plugin_roots(&[root]).unwrap();
    let owner = principal("alice");
    e.rpc("human_channels_configure", &json!({"plugin_id":"fixture","hub_config":{"credential":"test-only"},"user_config":{"address":"room"}}), Some(&owner)).unwrap();
    let malformed = e
        .rpc(
            "human_channels_test",
            &json!({"plugin_id":"fixture","user_config":{"address":"invalid-effect"}}),
            Some(&owner),
        )
        .unwrap();
    assert_eq!(malformed["ok"], false);
    assert_eq!(malformed["effect_unknown"], true);
    let tester = e.0.clone();
    let test = thread::spawn(move || {
        tester.rpc("human_channels_test", &json!({"plugin_id":"fixture"}), None)
    });
    wait_for(|| plugin_dir.join("test-received").exists());
    let node = listener_id("none#alice", "human", "default");
    send(&e, &node, "after-test-started");
    e.rpc("human_channel_poll", &json!({"plugin_id":"fixture"}), None)
        .unwrap();
    let test = test.join().unwrap().unwrap();
    assert_eq!(test["effect_unknown"], true);
    assert_eq!(test["ok"], false);
    wait_for(|| {
        e.inner
            .db
            .query("SELECT status FROM hub_channel_deliveries", &[])
            .unwrap()
            == [json!({"status":"effect_unknown"})]
    });
    assert!(e
        .inner
        .db
        .query(
            "SELECT signal_id FROM hub_signals WHERE acked_at_ms IS NOT NULL",
            &[]
        )
        .unwrap()
        .is_empty());

    // Simulate the listener joining an HTTP worker that is waiting on the child.
    std::fs::remove_file(plugin_dir.join("test-received")).unwrap();
    let tester = e.0.clone();
    let (done, result) = mpsc::channel();
    let test = thread::spawn(move || {
        let value = tester.rpc("human_channels_test", &json!({"plugin_id":"fixture"}), None);
        let _ = done.send(value);
    });
    wait_for(|| plugin_dir.join("test-received").exists());
    e.shutdown_before(|| {
        assert!(result
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .unwrap_err()
            .starts_with("UNAVAILABLE:"));
    });
    test.join().unwrap();
}

#[test]
fn channel_test_uses_candidate_config_without_persisting_or_restarting_live_service() {
    let dir = temp();
    let root = fixture(&dir);
    let e = test_engine(&dir);
    e.set_plugin_roots(std::slice::from_ref(&root)).unwrap();
    let owner = json!({"principal_id":"none#alice","owner_user":"alice"});
    e.rpc("human_channels_configure",&json!({"plugin_id":"fixture","enabled":false,"hub_config":{"credential":"saved"},"user_config":{"address":"saved-room"}}),Some(&owner)).unwrap();
    let before = e
        .inner
        .db
        .query("SELECT * FROM hub_plugin_services", &[])
        .unwrap();
    let binding = e
        .inner
        .db
        .query("SELECT * FROM hub_human_channels", &[])
        .unwrap();
    let live = e.inner.processes.lock().unwrap()["fixture"].clone();
    assert_eq!(e.rpc("human_channels_test",&json!({"plugin_id":"fixture","hub_config":{"credential":"candidate"},"user_config":{"address":"candidate-room"}}),Some(&owner)).unwrap()["ok"],true);
    assert_eq!(
        e.inner
            .db
            .query("SELECT * FROM hub_plugin_services", &[])
            .unwrap(),
        before
    );
    assert_eq!(
        e.inner
            .db
            .query("SELECT * FROM hub_human_channels", &[])
            .unwrap(),
        binding
    );
    assert!(Arc::ptr_eq(
        &live,
        &e.inner.processes.lock().unwrap()["fixture"]
    ));
    let frames = std::fs::read_to_string(root.join("fixture/frames.jsonl")).unwrap();
    let request: Value = frames
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["op"] == "test")
        .unwrap();
    assert_eq!(request["hub_config"]["credential"], "candidate");
    assert_eq!(request["user_config"]["address"], "candidate-room");
}
#[test]
fn attach_rejects_non_object_registrations_without_overwriting_kv() -> Result<(), String> {
    let dir = temp();
    let e = TestEngine(HubEngine::open(&dir)?);
    let pid = "none#alice";
    let id = listener_id(pid, "human", "default");
    for value in [
        json!([]),
        json!(42),
        json!(true),
        json!("invalid"),
        Value::Null,
    ] {
        e.rpc(
            "kv_put",
            &json!({"key":id,"data_b64":encoded(&value)}),
            None,
        )?;
        let binding = json!({"principal_id":pid,"owner_user":"alice","plugin_id":"fixture"});
        assert_eq!(
            e.inner
                .db
                .transaction(|c| attach(c, &binding, true, "workspace", None)),
            Err("INVALID_INPUT: Listener must be an object".into()),
        );
        let row = e
            .inner
            .db
            .transaction(|c| kv_row(c, &id))?
            .ok_or("Missing registration")?;
        assert_eq!(parse(&row, "value"), value);
    }
    Ok(())
}

#[test]
fn occupied_human_keys_require_the_owner_and_the_complete_human_tuple() {
    let dir = temp();
    let hub = test_engine(&dir);
    let owner = principal("alice");
    let key = listener_id("none#alice", "human", "default");
    let device = json!({"channel_id":"mac:human","host_id":"mac","binding_generation":1,"owner_token":"token"});
    for (pid, harness, session) in [
        ("none#bob", "human", "default"),
        ("none#alice", "sample", "default"),
        ("none#alice", "human", "other"),
    ] {
        let stored = json!({"harness":harness,"session_id":session,"principal_id":pid});
        hub.inner.db.execute("INSERT OR REPLACE INTO hub_kv(key,value,principal_id,revision,created_ms) VALUES(?,CAST(? AS BLOB),?,1,1)",&[json!(key),json!(stored.to_string()),json!(pid)]).unwrap();
        for op in [
            "human_device_attach",
            "human_device_heartbeat",
            "human_device_detach",
            "human_inbox_update",
        ] {
            assert!(
                hub.rpc(op, &device, Some(&owner))
                    .unwrap_err()
                    .starts_with("FORBIDDEN:"),
                "{op}"
            );
        }
        assert!(hub
            .inner
            .db
            .transaction(|c| attach(c, &owner, true, "workspace", None))
            .unwrap_err()
            .starts_with("FORBIDDEN:"));
        assert_eq!(
            hub.inner
                .db
                .query(
                    "SELECT revision,CAST(value AS TEXT) AS data FROM hub_kv",
                    &[]
                )
                .unwrap(),
            vec![json!({"revision":1,"data":stored.to_string()})]
        );
    }
}

#[test]
fn stream_and_consumer_configs_fit_their_read_responses() {
    let dir = temp();
    let e = test_engine(&dir);
    let name = "é".repeat(128);
    let long = format!("{name}x");
    let subject = format!("cito.signal.{}", "a".repeat(256 - "cito.signal.".len()));
    let add = |config: Value| e.rpc("stream_add", &json!({"config":config}), None);
    let update = |stream: &str, patch: Value| {
        e.rpc(
            "stream_update",
            &json!({"stream":stream,"patch":patch}),
            None,
        )
    };
    let consumer = |config: Value| e.rpc("consumer_add", &json!({"config":config}), None);
    for result in [
        add(json!({"name":long})),
        update(&long, json!({})),
        add(json!({"name":name,"subjects":[subject,long]})),
        update(&name, json!({"subjects":[long]})),
        add(json!({"name":name,"extra":"x".repeat(64*1024)})),
        consumer(json!({"name":long})),
        consumer(json!({"durable_name":long})),
        consumer(json!({"filter_subject":format!("{subject}a")})),
    ] {
        assert!(result.unwrap_err().starts_with("INVALID_INPUT:"));
    }
    let cfg = add(json!({"name":name,"subjects":[subject],"pad":""})).unwrap()["config"].clone();
    let pad = "a".repeat(64 * 1024 - cfg.to_string().len());
    let stored = update(&name, json!({"pad":pad})).unwrap()["config"].clone();
    assert_eq!(stored.to_string().len(), 64 * 1024);
    assert!(update(&name, json!({"pad":format!("{pad}a")}))
        .unwrap_err()
        .starts_with("INVALID_INPUT:"));
    assert_eq!(
        e.rpc("stream_info", &json!({"stream":name}), None).unwrap()["config"],
        stored
    );
    let mut cfg = json!({"durable_name":name,"filter_subject":subject,"pad":""});
    cfg["pad"] = json!("x".repeat(64 * 1024 - cfg.to_string().len()));
    assert_eq!(consumer(cfg.clone()).unwrap()["config"], cfg);
    let info = |stream: &str| {
        e.rpc("stream_info", &json!({"stream":stream}), None)
            .unwrap()
    };
    assert_eq!(info(SIGNALS)["state"]["consumer_count"], 1);
    assert_eq!(info(KV_STREAM)["state"]["consumer_count"], 0);
    assert_eq!(
        info(&name)["state"],
        json!({"messages":0,"last_seq":0,"first_seq":0,"bytes":0,"consumer_count":0})
    );
    cfg["pad"] = json!(format!("{}x", s(&cfg, "pad")));
    assert!(consumer(cfg).unwrap_err().starts_with("INVALID_INPUT:"));
}

#[test]
fn consumer_add_preserves_cursor_on_unchanged_owned_readd() -> Result<(), String> {
    let dir = temp();
    let hub = test_engine(&dir);
    let owner = principal("alice");
    let rpc = |op, params| hub.rpc(op, &params, Some(&owner));
    put(&hub, "target", "none#alice", "workspace");
    let published = |id| {
        rpc(
            "js_publish",
            json!({"subject":"cito.signal.target","data":{"signal_id":id}}),
        )
    };
    let first = published("first")?["seq"].clone();
    let second = published("second")?["seq"].clone();
    let third = published("third")?["seq"].clone();
    let mut request = json!({"config":{"durable_name":"sample","filter_subject":"cito.signal.target",
        "deliver_policy":"by_start_sequence","opt_start_seq":second}});
    rpc("consumer_add", request.clone())?;
    let next = || rpc("consumer_next", json!({"name":"sample"}));
    assert_eq!(next()?["seq"], second);
    rpc("consumer_add", request.clone())?;
    assert_eq!(next()?["seq"], third);
    assert!(next()?.is_null());
    request["config"]["opt_start_seq"] = first.clone();
    rpc("consumer_add", request)?;
    assert_eq!(
        next()?["seq"],
        first,
        "changing the start sequence still resets the cursor"
    );
    Ok(())
}

#[test]
fn pure_hub_rpcs_do_not_require_a_writer_or_run_maintenance() -> Result<(), String> {
    let dir = temp();
    let hub = test_engine(&dir);
    let owner = principal("alice");
    let rpc = |op, params| hub.rpc(op, &params, Some(&owner));
    rpc("kv_put", json!({"key":"target","data":"opaque"}))?;
    rpc("consumer_add", json!({"config":{"durable_name":"sample"}}))?;
    let seq = rpc(
        "js_publish",
        json!({"subject":"cito.signal.target","data":{"signal_id":"sample"}}),
    )?["seq"]
        .clone();
    let inventory = rpc("human_channels_list", json!({}))?;
    hub.inner.db.execute(
        "UPDATE hub_meta SET int_val=0 WHERE key='last_maintenance_ms'; PRAGMA query_only=ON",
        &[],
    )?;
    let since = hub.inner.db.mutation_revision()?;
    for (op, params, field, expected) in [
        (
            "stream_info",
            json!({"stream":SIGNALS}),
            "/config/name",
            json!(SIGNALS),
        ),
        (
            "stream_get_message",
            json!({"stream":SIGNALS,"seq":seq}),
            "/seq",
            seq.clone(),
        ),
        (
            "sent_receipt",
            json!({"signal_id":"sample"}),
            "/seq",
            seq.clone(),
        ),
        ("kv_keys", json!({}), "/keys", json!(["target"])),
        (
            "nc_subscribe_check",
            json!({"subject":"cito.signal.target"}),
            "/ok",
            json!(true),
        ),
        (
            "consumer_backlog",
            json!({"name":"sample"}),
            "/backlog/0/seq",
            seq,
        ),
        ("account_info", json!({}), "/consumers", json!(1)),
        (
            "device_control_get",
            json!({"host_id":"desk"}),
            "/host_id",
            json!("desk"),
        ),
        (
            "attachment_control_get",
            json!({"host_id":"desk","harness":"agent","session_id":"work"}),
            "",
            Value::Null,
        ),
        ("approvals", json!({}), "/approvals", json!([])),
        ("agent_inventory", json!({}), "/devices", json!([])),
        ("management_policy", json!({}), "/policy", json!("allow")),
        ("session_grants", json!({}), "/grants", json!([])),
        ("human_channels_list", json!({}), "", inventory),
    ] {
        assert_eq!(rpc(op, params)?.pointer(field), Some(&expected), "{op}");
    }
    assert_eq!(hub.inner.db.mutation_revision()?, since);
    assert_eq!(
        hub.inner.db.query(
            "SELECT int_val FROM hub_meta WHERE key='last_maintenance_ms'",
            &[]
        )?,
        [json!({"int_val":0})]
    );
    assert!(rpc("management_policy", json!({"policy":"ask"})).is_err());
    hub.inner.db.execute("PRAGMA query_only=OFF", &[])?;
    assert_eq!(
        rpc("management_policy", json!({"policy":"ask"}))?["policy"],
        "ask"
    );
    Ok(())
}

#[test]
fn directory_overlay_preserves_cross_principal_kv_redaction() -> Result<(), String> {
    let dir = temp();
    let hub = test_engine(&dir);
    let owner = principal("alice");
    let peer = principal("bob");
    let id = listener_id("none#alice", "agent", "work");
    hub.rpc(
        "kv_put",
        &json!({"key":id,"data":{
            "principal_id":"none#alice","owner_user":"alice","listener_id":id,"harness":"agent",
            "scope":"workspace","session_id":"work","owner_token":"node-proof","state":"ACTIVE",
            "host_id":"desk","host_name":"Reported","display_host_name":"Office",
            "channels":{"desk:agent":{"host_id":"desk","state":"ACTIVE","owner_token":"route-proof",
                "labels":[{"owner_token":"nested-proof","name":"retained"}]}}
        }}),
        Some(&owner),
    )?;
    for op in ["kv_get", "kv_snapshot"] {
        let read = |principal| -> Result<Value, String> {
            let result = hub.rpc(op, &json!({"key":id}), Some(principal))?;
            let row = if op == "kv_snapshot" {
                &result["entries"][0]
            } else {
                &result
            };
            let bytes = B64
                .decode(s(row, "value_b64"))
                .map_err(|err| err.to_string())?;
            serde_json::from_slice(&bytes).map_err(|err| err.to_string())
        };
        let owned = read(&owner)?;
        let shared = read(&peer)?;
        assert_eq!(owned["owner_token"], "node-proof");
        assert_eq!(
            owned["channels"]["desk:agent"]["owner_token"],
            "route-proof"
        );
        assert_eq!(
            owned["channels"]["desk:agent"]["labels"][0]["owner_token"],
            "nested-proof"
        );
        assert!(shared.get("owner_token").is_none());
        let route = &shared["channels"]["desk:agent"];
        assert!(route.get("owner_token").is_none());
        assert_eq!(route["labels"], json!([{"name":"retained"}]));
        assert_eq!(
            shared["host_name"],
            if op == "kv_snapshot" {
                "Office"
            } else {
                "Reported"
            }
        );
    }
    let auth = HubAuth::new("none", None, None, None)?;
    let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":"cito_find","arguments":{"query":"","host":"Office"}}});
    let found = mcp::dispatch(&hub, &auth, &peer, call.to_string().as_bytes(), None).unwrap();
    let node = &found["result"]["structuredContent"]["listeners"][0];
    assert_eq!(node["listener_id"], id);
    assert_eq!(node["host_name"], "Office");
    assert_eq!(node["attachments"][0]["display_name"], "Office");
    assert!(!found.to_string().contains("proof"));
    Ok(())
}

#[test]
fn consumer_operations_validate_requested_and_persisted_streams_and_limit_id_batches() {
    let dir = temp();
    let hub = test_engine(&dir);
    let config = json!({"durable_name":"sample"});
    let req = json!({"config":config,"name":"sample","stream":"unsupported","seq":1});
    assert!(hub
        .rpc("consumer_add", &req, None)
        .unwrap_err()
        .starts_with("INVALID_INPUT:"));
    hub.rpc("consumer_add", &json!({"config":config}), None)
        .unwrap();
    for legacy in [false, true] {
        let mut req = req.clone();
        if legacy {
            hub.inner
                .db
                .execute("UPDATE hub_consumers SET stream='unsupported'", &[])
                .unwrap();
            req["stream"] = json!(SIGNALS);
        }
        for op in [
            "consumer_backlog",
            "consumer_next",
            "consumer_ack",
            "consumer_delete",
            "consumer_add",
        ] {
            assert!(
                hub.rpc(op, &req, None)
                    .unwrap_err()
                    .starts_with("INVALID_INPUT:"),
                "{op}"
            );
        }
    }
    put(&hub, "target", "none#alice", "workspace");
    for id in ["z", "a"] {
        send(&hub, "target", id);
    }
    let mut raw = vec!["z"; 1023];
    raw.push("a");
    for op in ["signal_claim_dispatch", "signal_ack"] {
        let mut request = json!({"node_id":"target","channel_id":"local","signal_ids":raw});
        let accepted = hub.rpc(op, &request, None).unwrap();
        if op == "signal_ack" {
            assert_eq!(accepted["signal_ids"], json!(["z", "a"]));
            let retry = hub.rpc("signal_claim_dispatch", &request, None).unwrap();
            assert_eq!(retry["claimed"], false);
            assert_eq!(retry["reason"], "already_acked");
            assert_eq!(retry["acked_ids"], json!(["z", "a"]));
        } else {
            assert_eq!(accepted["claimed"], true);
            assert_eq!(accepted["claimed_ids"], json!(["z", "a"]));
            assert_eq!(accepted["acked_ids"], json!([]));
        }
        request["signal_ids"]
            .as_array_mut()
            .unwrap()
            .push(json!("z"));
        assert!(hub
            .rpc(op, &request, None)
            .unwrap_err()
            .starts_with("INVALID_INPUT:"));
    }
}

#[test]
fn consumer_add_defers_a_large_first_signal_when_config_uses_its_headroom() {
    let dir = temp();
    let e = test_engine(&dir);
    put(&e, "target", "p", "workspace");
    let data = encoded(&json!({"message":"x".repeat(6 * 1024 * 1024 - 8192)}));
    let seq = e
        .rpc(
            "js_publish",
            &json!({"subject":"cito.signal.target", "data_b64":data}),
            None,
        )
        .unwrap()["seq"]
        .clone();
    let config =
        json!({"name":"wide","filter_subject":"cito.signal.target","note":"x".repeat(60 * 1024)});
    let added = e
        .rpc("consumer_add", &json!({"config":config}), None)
        .unwrap();
    assert_eq!(added["config"], config);
    assert_eq!(added["backlog"], json!([]));
    let next = e
        .rpc("consumer_next", &json!({"name":"wide"}), None)
        .unwrap();
    assert_eq!(next["seq"], seq);
    assert_eq!(next["data_b64"], data);
    assert!(json!({"ok":true,"result":next}).to_string().len() < MAX_RPC_BYTES);
}

#[test]
fn consumer_next_crosses_byte_pages_without_transport_acknowledgments() {
    let dir = temp();
    let e = test_engine(&dir);
    put(&e, "target", "p", "workspace");
    let mut sequences = Vec::new();
    for i in 0..4 {
        let result = e
            .rpc(
                "js_publish",
                &json!({
                    "subject":"cito.signal.target",
                    "data_b64":encoded(&json!({
                        "signal_id":format!("page-{i}"),
                        "message":"x".repeat(1024 * 1024),
                    })),
                }),
                None,
            )
            .unwrap();
        sequences.push(result["seq"].clone());
    }
    let page = e
        .rpc(
            "consumer_add",
            &json!({"config":{"durable_name":"paged","filter_subject":"cito.signal.target"}}),
            None,
        )
        .unwrap();
    let first_page: Vec<_> = page["backlog"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["seq"].clone())
        .collect();
    assert_eq!(first_page, sequences[..2]);
    for (i, seq) in sequences.iter().enumerate() {
        let item = e
            .rpc("consumer_next", &json!({"name":"paged"}), None)
            .unwrap();
        assert_eq!(&item["seq"], seq, "cursor stopped at item {i}");
        let payload: Value =
            serde_json::from_slice(&B64.decode(item["data_b64"].as_str().unwrap()).unwrap())
                .unwrap();
        assert_eq!(payload["signal_id"], format!("page-{i}"));
        assert_eq!(payload["message"].as_str().unwrap().len(), 1024 * 1024);
    }
    assert_eq!(
        e.rpc("consumer_next", &json!({"name":"paged"}), None)
            .unwrap(),
        Value::Null,
    );
    let backlog = e
        .rpc("consumer_backlog", &json!({"name":"paged"}), None)
        .unwrap();
    let pending: Vec<_> = backlog["backlog"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["seq"].clone())
        .collect();
    // Sequential reads never acknowledge transport backlog.
    assert_eq!(pending, first_page);
    for seq in &sequences[..2] {
        e.rpc("consumer_ack", &json!({"name":"paged","seq":seq}), None)
            .unwrap();
    }
    let backlog = e
        .rpc("consumer_backlog", &json!({"name":"paged"}), None)
        .unwrap();
    let pending: Vec<_> = backlog["backlog"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["seq"].clone())
        .collect();
    assert_eq!(pending, sequences[2..]);
}

#[test]
fn atomic_batch_claims_and_business_ack_are_distinct() {
    let dir = temp();
    let e = test_engine(&dir);
    put(&e, "target", "p", "workspace");
    send(&e, "target", "s1");
    send(&e, "target", "s2");
    let claim = |ids: Value, channel: &str| {
        e.rpc(
            "signal_claim_dispatch",
            &json!({"node_id":"target","signal_ids":ids,"channel_id":channel}),
            None,
        )
        .unwrap()
    };
    assert_eq!(claim(json!(["s2"]), "b")["claimed"], true);
    assert_eq!(claim(json!(["s1", "s2"]), "a")["reason"], "already_claimed");
    assert_eq!(claim(json!(["s1"]), "c")["claimed"], true);
    assert_eq!(
        claim(json!(["s1", "missing"]), "c")["acked_ids"],
        json!(["missing"])
    );
    e.rpc(
        "consumer_add",
        &json!({"config":{"durable_name":"consumer","filter_subject":"cito.signal.target"}}),
        None,
    )
    .unwrap();
    e.rpc("consumer_ack", &json!({"name":"consumer","seq":1}), None)
        .unwrap();
    assert_eq!(
        e.rpc(
            "stream_get_message",
            &json!({"stream":SIGNALS,"seq":1}),
            None
        )
        .unwrap()["acked_at_ms"],
        Value::Null
    );
    e.rpc(
        "signal_ack",
        &json!({"node_id":"target","signal_ids":["s1"],"channel_id":"c"}),
        None,
    )
    .unwrap();
    assert_eq!(claim(json!(["s1", "s2"]), "b")["acked_ids"], json!(["s1"]));
    e.shutdown();
    let e = test_engine(&dir);
    assert!(e
        .rpc("kv_get", &json!({"key":"target"}), None)
        .unwrap()
        .is_object());
    assert_eq!(
        e.rpc("consumer_backlog", &json!({"name":"consumer"}), None)
            .unwrap()["backlog"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}
#[test]
fn dispatch_claim_treats_expired_signals_as_missing_before_pruning() {
    let dir = temp();
    let e = test_engine(&dir);
    e.pause_worker();
    put(&e, "target", "p", "workspace");
    for id in ["expired", "fresh"] {
        send(&e, "target", id);
    }
    let set_age = |max_age| {
        e.rpc(
            "stream_update",
            &json!({"stream":SIGNALS,"patch":{"max_age":max_age}}),
            None,
        )
        .unwrap();
    };
    set_age(0);
    e.inner
        .db
        .execute(
            "UPDATE hub_signals SET created_ms=? WHERE signal_id='expired'",
            &[json!(now_ms() - 120_000)],
        )
        .unwrap();
    let claim = |ids: Value, channel: &str, lease_ms| {
        e.rpc(
            "signal_claim_dispatch",
            &json!({"node_id":"target","signal_ids":ids,"channel_id":channel,"lease_ms":lease_ms}),
            None,
        )
        .unwrap()
    };
    assert_eq!(claim(json!(["expired"]), "a", 30_000)["claimed"], true);
    let rows = || {
        e.inner
            .db
            .query(
                "SELECT signal_id,claim_until_ms,acked_at_ms FROM hub_signals ORDER BY seq",
                &[],
            )
            .unwrap()
    };
    let before = rows();
    set_age(60_000_000_000_i64);
    let denied = claim(json!(["fresh", "expired"]), "a", 300_000);
    assert_eq!(
        denied,
        json!({"claimed":false,"reason":"already_acked","claimed_ids":[],"acked_ids":["expired"]})
    );
    let exact = json!({"signal_id":"expired","seq":1});
    assert_eq!(
        e.rpc(
            "signal_claim_dispatch",
            &json!({"node_id":"target","channel_id":"a","signals":[exact,{"signal_id":"fresh","seq":2}]}),
            None,
        )
        .unwrap(),
        json!({"claimed":false,"reason":"missing","claimed_ids":[],"acked_ids":[],"acknowledgments":[],"missing":[exact]})
    );
    assert_eq!(
        rows(),
        before,
        "No renewal, fresh claim, acknowledgment or pruning"
    );
    assert_eq!(claim(json!(["fresh"]), "b", 30_000)["claimed"], true);
    e.inner
        .db
        .execute("DELETE FROM hub_meta WHERE key='last_maintenance_ms'", &[])
        .unwrap();
    assert_eq!(claim(json!(["fresh", "expired"]), "a", 300_000), denied);
    assert_eq!(rows().len(), 1);
}

#[test]
fn oidc_read_and_ack_events_are_private() {
    let dir = temp();
    let e = test_engine(&dir);
    let owner = json!({"principal_id":"oidc:https://id.example.com|owner","owner_user":"alice","oidc":true});
    let stranger = json!({"principal_id":"oidc:https://id.example.com|stranger","owner_user":"bob","oidc":true});
    put(&e, "target", s(&owner, "principal_id"), "self");
    send(&e, "target", "s1");
    assert!(e
        .rpc(
            "stream_get_message",
            &json!({"stream":SIGNALS,"seq":1}),
            Some(&stranger)
        )
        .unwrap_err()
        .starts_with("FORBIDDEN"));
    assert!(e
        .rpc(
            "stream_get_message",
            &json!({"stream":SIGNALS,"seq":1}),
            Some(&owner)
        )
        .is_ok());
    let a = e.subscribe(Some(owner.clone())).unwrap();
    let b = e.subscribe(Some(stranger)).unwrap();
    e.rpc(
        "signal_ack",
        &json!({"node_id":"target","signal_ids":["s1"]}),
        Some(&owner),
    )
    .unwrap();
    assert_eq!(
        a.recv_timeout(Duration::from_millis(100)).unwrap()["type"],
        "nc"
    );
    assert!(b.recv_timeout(Duration::from_millis(30)).is_err());
}
#[test]
fn workspace_directory_does_not_grant_message_or_ack_content() {
    let dir = temp();
    let e = test_engine(&dir);
    let recipient = json!({"principal_id":"oidc:https://id.example.com|owner","owner_user":"alice","oidc":true});
    let sender =
        json!({"principal_id":"oidc:https://id.example.com|sender","owner_user":"bob","oidc":true});
    let third = json!({"principal_id":"oidc:https://id.example.com|third","owner_user":"carol","oidc":true});
    put(&e, "target", s(&recipient, "principal_id"), "workspace");
    assert!(e
        .rpc("kv_get", &json!({"key":"target"}), Some(&third))
        .unwrap()
        .get("value_b64")
        .is_some());
    let recipient_events = e.subscribe(Some(recipient.clone())).unwrap();
    let third_events = e.subscribe(Some(third.clone())).unwrap();
    send(&e, "target", "s1");
    let sent_receipt = |principal| {
        e.rpc("sent_receipt", &json!({"signal_id":"s1"}), principal)
            .unwrap()
    };
    assert_eq!(
        sent_receipt(Some(&sender)),
        json!({"seq":1,"signal_id":"s1"})
    );
    for other in [Some(&recipient), Some(&third), None] {
        assert!(sent_receipt(other).is_null());
    }
    for principal in [&recipient, &sender] {
        assert!(e
            .rpc(
                "stream_get_message",
                &json!({"stream":SIGNALS,"seq":1}),
                Some(principal)
            )
            .is_ok());
    }
    assert!(e
        .rpc(
            "stream_get_message",
            &json!({"stream":SIGNALS,"seq":1}),
            Some(&third)
        )
        .unwrap_err()
        .starts_with("FORBIDDEN"));
    assert_eq!(
        recipient_events
            .recv_timeout(Duration::from_millis(100))
            .unwrap()["type"],
        "signal"
    );
    assert!(third_events
        .recv_timeout(Duration::from_millis(30))
        .is_err());
    e.rpc(
        "signal_ack",
        &json!({"node_id":"target","signal_ids":["s1"]}),
        Some(&recipient),
    )
    .unwrap();
    assert_eq!(
        recipient_events
            .recv_timeout(Duration::from_millis(100))
            .unwrap()["type"],
        "nc"
    );
    assert!(third_events
        .recv_timeout(Duration::from_millis(30))
        .is_err());
    e.rpc(
        "nc_publish",
        &json!({"subject":"cito.ack.target","data_b64":encoded(&json!({"signal_ids":["s1"]}))}),
        Some(&recipient),
    )
    .unwrap();
    assert_eq!(
        recipient_events
            .recv_timeout(Duration::from_millis(100))
            .unwrap()["type"],
        "nc"
    );
    assert!(third_events
        .recv_timeout(Duration::from_millis(30))
        .is_err());
}
#[test]
fn pair_token_encodes_exactly_six_bytes_as_uppercase_base32() {
    assert_eq!(encode_pair_token(*b"foobar"), "MZXW6YTBOI");
    assert_eq!(encode_pair_token([0; 6]), "AAAAAAAAAA");
    assert_eq!(encode_pair_token([255; 6]), "7777777774");
    let code = pair_code().unwrap();
    let token = code.strip_prefix("cito-").unwrap();
    assert_eq!(token.len(), 10);
    assert!(token
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b"234567".contains(&b)));
}
#[test]
fn account_info_counts_only_persisted_stream_configuration() {
    let dir = temp();
    let e = test_engine(&dir);
    assert_eq!(
        e.rpc("account_info", &json!({}), None).unwrap()["streams"],
        0
    );
    for stream in [SIGNALS, KV_STREAM] {
        assert_eq!(
            e.rpc("stream_info", &json!({"stream":stream}), None)
                .unwrap()["config"]["name"],
            stream
        );
    }
    assert_eq!(
        e.rpc("account_info", &json!({}), None).unwrap()["streams"],
        0
    );
    e.rpc("stream_add", &json!({"config":{"name":SIGNALS}}), None)
        .unwrap();
    assert_eq!(
        e.rpc("account_info", &json!({}), None).unwrap()["streams"],
        1
    );
    e.rpc(
        "stream_update",
        &json!({"stream":KV_STREAM,"patch":{"max_age":0}}),
        None,
    )
    .unwrap();
    assert_eq!(
        e.rpc("account_info", &json!({}), None).unwrap()["streams"],
        2
    );
    e.shutdown();
    let e = test_engine(&dir);
    assert_eq!(
        e.rpc("account_info", &json!({}), None).unwrap()["streams"],
        2
    );
}
fn fixture(dir: &Path) -> PathBuf {
    let root = dir.join("fixture-plugins");
    let plugin = root.join("fixture");
    std::fs::create_dir_all(&plugin).unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/hub/channel.py");
    let manifest = json!({"id":"fixture","kind":"human-channel","scope":"hub","displayName":"Fixture","command":["python3",script],"pairing":{"supported":true},"fields":[{"key":"credential","scope":"hub","type":"secret","required":true},{"key":"address","scope":"user","type":"string","required":true}]});
    std::fs::write(plugin.join("plugin.json"), manifest.to_string()).unwrap();
    root
}
#[test]
fn channel_config_limits_apply_to_fields_and_merged_serialized_values() {
    let dir = temp();
    let root = fixture(&dir);
    let path = root.join("fixture/plugin.json");
    let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for scope in ["hub", "user"] {
        for suffix in ["first", "second"] {
            manifest["fields"]
                .as_array_mut()
                .unwrap()
                .push(json!({"key":format!("{scope}_{suffix}"),"scope":scope,"type":"string"}));
        }
    }
    std::fs::write(path, manifest.to_string()).unwrap();
    let e = test_engine(&dir);
    e.pause_worker();
    e.set_plugin_roots(&[root]).unwrap();
    for scope in ["hub", "user"] {
        let first = format!("{scope}_first");
        let second = format!("{scope}_second");
        let configure = |key: &str, value: &str| {
            e.rpc(
                "human_channels_configure",
                &json!({"plugin_id":"fixture",format!("{scope}_config"):{key:value}}),
                None,
            )
        };
        let field_max = "é".repeat(32 * 1024);
        configure(&first, &field_max).unwrap();
        assert!(configure(&first, &format!("{field_max}x"))
            .unwrap_err()
            .starts_with("INVALID_INPUT:"));
        let remaining = 256 * 1024 - json!({&first:field_max,&second:""}).to_string().len();
        let last = "\u{0001}".repeat(remaining / 6) + &"x".repeat(remaining % 6);
        configure(&second, &last).unwrap();
        assert!(configure(&second, &format!("{last}x"))
            .unwrap_err()
            .starts_with("INVALID_INPUT:"));
        if scope == "user" {
            let process = e.ensure_process(&e.plugin("fixture").unwrap()).unwrap();
            e.inner.db.execute("INSERT INTO hub_channel_deliveries(plugin_id,principal_id,signal_id,seq,status,delivered_ms) VALUES('fixture','p','pending',1,'in_flight',?)", &[json!(now_ms())]).unwrap();
            let err = e.rpc("human_channels_configure", &json!({"plugin_id":"fixture","reset_hub":true,"reset_user":false,"user_config":{&second:format!("{last}x")}}), None).unwrap_err();
            assert!(err.contains("256 KiB"), "{err}");
            assert!(process.alive());
            assert_eq!(
                e.inner
                    .db
                    .query(
                        "SELECT status FROM hub_channel_deliveries WHERE signal_id='pending'",
                        &[]
                    )
                    .unwrap()[0]["status"],
                "in_flight"
            );
        }
        let list = e.rpc("human_channels_list", &json!({}), None).unwrap();
        let fields = list["channels"][0]["fields"].as_array().unwrap();
        for (key, val) in [(&first, &field_max), (&second, &last)] {
            assert_eq!(
                fields.iter().find(|f| s(f, "key") == key).unwrap()["value"].as_str(),
                Some(val.as_str())
            );
        }
    }
}

#[test]
fn channel_inventory_bounds_the_complete_serialized_response() {
    let dir = temp();
    let root = fixture(&dir);
    let mut manifest: Value =
        serde_json::from_slice(&std::fs::read(root.join("fixture/plugin.json")).unwrap()).unwrap();
    let e = test_engine(&dir);
    e.pause_worker();
    let caller = principal("alice");
    let cfg = channel_config_json(&json!({"address":"\u{0001}".repeat(43000)})).unwrap();
    for i in 0..33 {
        let id = format!("channel-{i}");
        manifest["id"] = json!(id);
        let path = root.join(&id);
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("plugin.json"), manifest.to_string()).unwrap();
        e.inner.db.execute("INSERT INTO hub_human_channels(principal_id,plugin_id,owner_user,user_config_json) VALUES(?,?,'alice',?)", &[caller["principal_id"].clone(), json!(id), json!(cfg)]).unwrap();
    }
    e.set_plugin_roots(&[root]).unwrap();
    let list = || e.rpc("human_channels_list", &json!({}), Some(&caller));
    assert!(list().unwrap_err().contains("response frame budget"));
    e.inner
        .db
        .execute(
            "DELETE FROM hub_human_channels WHERE plugin_id='channel-0'",
            &[],
        )
        .unwrap();
    let result = list().unwrap();
    assert_eq!(result["channels"].as_array().unwrap().len(), 34);
    assert!(json!({"ok":true,"result":result}).to_string().len() < MAX_RPC_BYTES);
}

fn wait_for(mut f: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    while !f() {
        assert!(
            std::time::Instant::now() < deadline,
            "condition did not become true"
        );
        thread::sleep(Duration::from_millis(10));
    }
}
#[test]
fn tick_services_healthy_sibling_after_plugin_spawn_failure() {
    let dir = temp();
    let root = fixture(&dir);
    let e = test_engine(&dir);
    // Drive exactly one tick; a background retry must not satisfy this test.
    e.pause_worker();

    let healthy = root.join("b");
    std::fs::rename(root.join("fixture"), &healthy).unwrap();
    let mut manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(healthy.join("plugin.json")).unwrap())
            .unwrap();
    manifest["id"] = json!("b");
    manifest["command"]
        .as_array_mut()
        .unwrap()
        .push(json!("true"));
    std::fs::write(healthy.join("plugin.json"), manifest.to_string()).unwrap();
    let broken = root.join("a");
    std::fs::create_dir_all(&broken).unwrap();
    manifest["id"] = json!("a");
    manifest["command"] = json!([dir.join("missing-executable")]);
    std::fs::write(broken.join("plugin.json"), manifest.to_string()).unwrap();
    e.set_plugin_roots(std::slice::from_ref(&root)).unwrap();
    assert_eq!(
        e.inner
            .plugins
            .lock()
            .unwrap()
            .iter()
            .map(|p| p.id.as_str())
            .collect::<Vec<_>>(),
        vec!["a", "b"]
    );
    let pid = "none#alice";
    e.inner.db.transaction(|c| {
            for id in ["a", "b"] {
                save_service(c, id, &json!({"credential":"test-only"}))?;
                c.execute(
                    "INSERT INTO hub_human_channels(principal_id,plugin_id,owner_user,user_config_json) VALUES(?,?,'alice',?)",
                    &[json!(pid), json!(id), json!(json!({"address":"room"}).to_string())],
                )?;
            }
            Ok(())
        }).unwrap();
    let human = listener_id(pid, "human", "default");
    send(&e, &human, "sibling-notification");
    assert!(e.inner.processes.lock().unwrap().is_empty());
    assert!(e.tick().unwrap_err().starts_with("PLUGIN_EXEC_FAILED: a:"));
    wait_for(|| {
        !e.inner.db.query(
                "SELECT 1 AS n FROM hub_channel_deliveries WHERE plugin_id='b' AND signal_id='sibling-notification' AND status='delivered'",
                &[],
            ).unwrap().is_empty()
    });
    let log = healthy.join("frames.jsonl");
    // The third input frame is written after the SQLite commit above.
    wait_for(|| std::fs::read_to_string(&log).is_ok_and(|text| text.matches('\n').count() >= 3));
    let frames: Vec<Value> = std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        frames.iter().map(|f| s(f, "op")).collect::<Vec<_>>(),
        vec!["configure", "deliver", "delivery_settled"]
    );
    assert_eq!(
        frames[2],
        json!({"op":"delivery_settled","delivery_id":frames[1]["delivery_id"],"principal_id":pid,"signal_id":"sibling-notification","status":"delivered"})
    );
    assert_eq!(frames[0]["hub_config"]["credential"], "test-only");
    assert_eq!(
        frames[0]["bindings"],
        json!([{"principal_id":pid,"user":"alice","config":{"address":"room"}}])
    );
    assert_eq!(frames[1]["signal"]["signal_id"], "sibling-notification");
    assert_eq!(frames[1]["signal"]["to"]["listener_id"], human);
    assert_eq!(frames[1]["signal"]["message"], "hello");
    assert_eq!(frames[1]["config"]["address"], "room");
}

#[test]
fn legacy_channel_keeps_its_pid_without_settlement_frames() -> Result<(), String> {
    for opt_in in [None, Some(false)] {
        let dir = temp();
        let e = test_engine(&dir);
        e.pause_worker();
        let root = fixture(&dir);
        let plugin_dir = root.join("fixture");
        if let Some(opt_in) = opt_in {
            let path = plugin_dir.join("plugin.json");
            let mut manifest: Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            manifest["command"]
                .as_array_mut()
                .unwrap()
                .push(json!(opt_in.to_string()));
            std::fs::write(path, manifest.to_string()).unwrap();
        }
        e.set_plugin_roots(&[root])?;
        let owner = principal("alice");
        let node = listener_id(s(&owner, "principal_id"), "human", "default");
        e.rpc("human_channels_configure", &json!({"plugin_id":"fixture","enabled":true,"hub_config":{"credential":"test-only"},"user_config":{"address":"room"}}), Some(&owner))?;
        let plugin = e.plugin("fixture")?;
        let process = e.ensure_process(&plugin)?;
        let pid = process.request(json!({"op":"test"}))?["pid"].clone();
        assert!(pid.is_u64());
        send(&e, &node, "legacy-notification");
        e.replay(&plugin, &process)?;
        // A subsequent stdout frame is handled only after the terminal callback.
        wait_for(|| {
            e.inner
                .db
                .transaction(|c| Ok(service(c, "fixture")?.1["service_label"] == "@delivery_seen"))
                .unwrap()
        });
        assert_eq!(process.request(json!({"op":"test"}))?["pid"], pid);
        assert!(process.alive());
        assert!(!std::fs::read_to_string(plugin_dir.join("frames.jsonl"))
            .unwrap()
            .contains("delivery_settled"));
    }
    Ok(())
}

#[test]
fn pairing_instruction_persists_and_admin_guard_covers_all_paths() {
    let dir = temp();
    let root = fixture(&dir);
    let e = TestEngine(HubEngine::open_with_auth_mode(&dir, "token").unwrap());
    e.set_plugin_roots(std::slice::from_ref(&root)).unwrap();
    let owner = json!({"principal_id":"none#alice.smith","owner_user":"alice.smith"});
    e.rpc(
        "human_channels_configure",
        &json!({"plugin_id":"fixture","hub_config":{"credential":"test-only"}}),
        Some(&owner),
    )
    .unwrap();
    let pair = e
        .rpc(
            "human_channel_pair_start",
            &json!({"plugin_id":"fixture"}),
            Some(&owner),
        )
        .unwrap();
    let code = pair["code"].as_str().unwrap();
    assert_eq!(code.len(), 15);
    assert!(code[5..]
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b"234567".contains(&b)));
    assert!(pair["instruction"]
        .as_str()
        .unwrap()
        .contains("fixture-account"));
    e.shutdown();
    let e = TestEngine(HubEngine::open_with_auth_mode(&dir, "token").unwrap());
    e.set_plugin_roots(&[root]).unwrap();
    let list = e
        .rpc("human_channels_list", &json!({}), Some(&owner))
        .unwrap();
    assert_eq!(
        list["channels"][0]["pairing_instruction"],
        pair["instruction"]
    );
    assert_eq!(list["channels"][0]["fields"][0]["value"], "");
    assert!(pair["instruction"].as_str().unwrap().contains(code));
    let frame = json!({"code":code,"is_private_chat":true,"external_chat_id":"paired-chat","external_user_id":"paired-user","user_config_patch":{"address":"paired-room"}});
    let redeemed = e.redeem("fixture", &frame).unwrap();
    assert_eq!(redeemed["ok"], true);
    e.shutdown();
    let e = TestEngine(HubEngine::open_with_auth_mode(&dir, "token").unwrap());
    e.set_plugin_roots(&[fixture(&dir)]).unwrap();
    let mut replay = frame;
    replay["user_config_patch"] = json!({"address":"must-not-be-applied-twice"});
    assert_eq!(e.redeem("fixture", &replay).unwrap()["duplicate"], true);
    replay["external_user_id"] = json!("different-account");
    assert!(e.redeem("fixture", &replay).is_err());
    assert_eq!(
        e.inner
            .db
            .query(
                "SELECT code FROM hub_pairing_codes WHERE consumed_ms IS NOT NULL",
                &[]
            )
            .unwrap()[0]["code"],
        code
    );
    e.shutdown();
    let e = TestEngine(HubEngine::open_with_auth_mode(&dir, "oidc").unwrap());
    e.set_plugin_roots(&[fixture(&dir)]).unwrap();
    let user = json!({"principal_id":"oidc:https://id.example.com|ordinary-test-user","owner_user":"ordinary-test-user","sub":"ordinary-test-user","oidc":true});
    for op in [
        "human_channels_configure",
        "human_channels_test",
        "human_channel_pair_start",
    ] {
        let err = e
            .rpc(
                op,
                &json!({"plugin_id":"fixture","hub_config":{"credential":"other"}}),
                Some(&user),
            )
            .unwrap_err();
        assert!(err.starts_with("FORBIDDEN"), "{op}: {err}");
    }
    e.rpc(
        "human_channels_configure",
        &json!({"plugin_id":"fixture","user_config":{"address":"room"},"enabled":true}),
        Some(&user),
    )
    .unwrap();
    let human = e.inner.db.transaction(|c| find_human(c, &user)).unwrap().0;
    let node = e.rpc("kv_get", &json!({"key":human}), Some(&user)).unwrap();
    let reg: Value = serde_json::from_slice(&B64.decode(s(&node, "value_b64")).unwrap()).unwrap();
    assert_eq!(reg["scope"], "self");
    assert_eq!(
        evaluate_node_lease(&reg, (now_ms() + 10_000_000) as u64),
        "ACTIVE"
    );
}
#[test]
fn human_public_id_uses_canonical_slug_normalization() {
    let dir = temp();
    let root = fixture(&dir);
    let e = test_engine(&dir);
    e.set_plugin_roots(&[root]).unwrap();
    let caller = json!({"principal_id":"none#slug-fixture","owner_user":"İ"});
    e.rpc(
        "human_channels_configure",
        &json!({"plugin_id":"fixture","enabled":true,"user_config":{"address":"room"}}),
        Some(&caller),
    )
    .unwrap();
    let id = listener_id(s(&caller, "principal_id"), "human", "default");
    let row = e.inner.db.transaction(|c| kv_row(c, &id)).unwrap().unwrap();
    assert_eq!(
        parse(&row, "value")["public_id"],
        format!("user-{}", id.trim_start_matches("c_"))
    );
}
#[test]
fn cli_option_diagnostics_name_configuration_knobs() {
    for (flag, setting) in [
        ("--auth", "CITO_AUTH_MODE"),
        ("--port", "CITO_HUB_PORT"),
        ("--token", "CITO_HUB_TOKEN"),
        ("--issuer", "CITO_OIDC_ISSUER"),
        ("--client-id", "CITO_OIDC_CLIENT_ID"),
    ] {
        for args in [vec![flag.to_owned()], vec![flag.to_owned(), String::new()]] {
            assert!(cli_options(&args).unwrap_err().contains(setting));
        }
    }
    assert_eq!(
        cli_options(&["positional".into()]).unwrap_err(),
        "Unexpected argument: positional"
    );
}
#[test]
fn incomplete_bindings_skip_delivery_and_removed_plugins_restore_inactive() {
    let dir = temp();
    let root = fixture(&dir);
    let e = test_engine(&dir);
    e.set_plugin_roots(std::slice::from_ref(&root)).unwrap();
    let owner = json!({"principal_id":"none#alice","owner_user":"alice"});
    e.rpc(
        "human_channels_configure",
        &json!({"plugin_id":"fixture","hub_config":{"credential":"saved"},"enabled":true}),
        Some(&owner),
    )
    .unwrap();
    let node = listener_id("none#alice", "human", "default");
    send(&e, &node, "unready");
    let plugin = e.plugin("fixture").unwrap();
    let process = e.ensure_process(&plugin).unwrap();
    e.replay(&plugin, &process).unwrap();
    assert!(e
        .inner
        .db
        .query("SELECT * FROM hub_channel_deliveries", &[])
        .unwrap()
        .is_empty());
    e.inner
        .db
        .execute(
            "UPDATE hub_human_channels SET user_config_json='{\"address\":\"room\"}'",
            &[],
        )
        .unwrap();
    e.restore_attachments().unwrap();
    e.replay(&plugin, &process).unwrap();
    assert_eq!(
        e.inner
            .db
            .query("SELECT * FROM hub_channel_deliveries", &[])
            .unwrap()
            .len(),
        1
    );
    e.inner.plugins.lock().unwrap().clear();
    e.restore_attachments().unwrap();
    let registration = e.rpc("kv_get", &json!({"key":node}), None).unwrap();
    let data: Value = serde_json::from_slice(
        &B64.decode(registration["value_b64"].as_str().unwrap())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(data["channels"]["hub:fixture"]["state"], "UNLISTENED");
}
#[test]
fn subscriptions_unregister_on_drop_without_waiting_for_an_event() {
    let dir = temp();
    let e = test_engine(&dir);
    for _ in 0..20 {
        let subscription = e.subscribe(None).unwrap();
        assert_eq!(e.inner.subscribers.lock().unwrap().len(), 1);
        drop(subscription);
        assert!(e.inner.subscribers.lock().unwrap().is_empty());
    }
}
#[test]
fn full_hub_event_queue_disconnects_only_the_slow_subscriber() {
    let dir = temp();
    let hub = test_engine(&dir);
    let slow = hub.subscribe(None).unwrap();
    let fast = hub.subscribe(None).unwrap();
    for sequence in 1..=257 {
        let write = hub
            .rpc(
                "kv_put",
                &json!({"key":"presence","data":sequence.to_string()}),
                None,
            )
            .unwrap();
        let event = fast.try_recv().unwrap();
        assert_eq!(event["type"], "kv");
        assert_eq!(event["key"], "presence");
        assert_eq!(event["revision"], write["revision"]);
        assert_eq!(event["revision"], sequence);
    }
    for sequence in 1..=256 {
        assert_eq!(slow.try_recv().unwrap()["revision"], sequence);
    }
    assert!(matches!(
        slow.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    assert!(matches!(fast.try_recv(), Err(mpsc::TryRecvError::Empty)));
}

#[test]
fn channel_shutdown_kills_descendants_holding_stdout_open() {
    let dir = temp();
    let root = fixture(&dir);
    let mut plugin = hub_plugins::discover(&[(root, false)], None)
        .unwrap()
        .remove(0);
    plugin.command = vec![
        "/bin/sh".into(),
        "-c".into(),
        "sleep 30 & printf '%s\\n' '{\"op\":\"started\"}'; wait".into(),
    ];
    let (tx, rx) = mpsc::sync_channel(1);
    let process = ChannelProcess::spawn(
        &plugin,
        Arc::new(move |_| {
            let _ = tx.try_send(());
            None
        }),
    )
    .unwrap();
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let started = std::time::Instant::now();
    process.shutdown();
    assert!(started.elapsed() < Duration::from_secs(2));
}
#[test]
fn reservations_retry_holes_and_record_all_chunks() {
    let dir = temp();
    let root = fixture(&dir);
    let e = test_engine(&dir);
    e.set_plugin_roots(std::slice::from_ref(&root)).unwrap();
    let owner = json!({"principal_id":"none#alice","owner_user":"alice"});
    let node = listener_id("none#alice", "human", "default");
    send(&e, &node, "historical");
    e.rpc("human_channels_configure",&json!({"plugin_id":"fixture","enabled":true,"hub_config":{"credential":"test-only"},"user_config":{"address":"room"}}),Some(&owner)).unwrap();
    let policy = e
        .rpc(
            "human_inbox_update",
            &json!({"node_id":node,"expected_control_revision":1,"ack_on_delivery":false}),
            Some(&owner),
        )
        .unwrap();
    assert_eq!(policy["record"]["human_ack_on_delivery"], false);
    send(&e, &node, "fail-once");
    send(&e, &node, "later");
    wait_for(|| {
        e.inner
            .db
            .query(
                "SELECT signal_id FROM hub_channel_deliveries WHERE status='delivered'",
                &[],
            )
            .unwrap()
            .len()
            == 2
    });
    let rows = e
        .inner
        .db
        .query("SELECT * FROM hub_channel_delivery_msgs", &[])
        .unwrap();
    assert_eq!(rows.len(), 4);
    assert!(!rows.iter().any(|r| r["signal_id"] == "historical"));
    let boundary = e
        .inner
        .db
        .query("SELECT last_delivered_seq FROM hub_human_channels", &[])
        .unwrap()[0]["last_delivered_seq"]
        .clone();
    assert_eq!(boundary, 1);
    let receipt = e
        .rpc(
            "signal_ack",
            &json!({"node_id":node,"signal_ids":["later"]}),
            Some(&owner),
        )
        .unwrap();
    assert_eq!(receipt["acked_count"], 1);
    wait_for(|| {
        std::fs::read_to_string(root.join("fixture/frames.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .any(|f| f["op"] == "on_acked" && f["signal_ids"] == json!(["later"]))
    });
    e.shutdown();
    let frames: Vec<Value> = std::fs::read_to_string(root.join("fixture/frames.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let acks: Vec<_> = frames.iter().filter(|f| f["op"] == "on_acked").collect();
    assert_eq!(acks.len(), 1, "{acks:?}");
    assert_eq!(acks[0]["signal_ids"], json!(["later"]));
    assert_eq!(acks[0]["principal_id"], "none#alice");
    let mut ids = acks[0]["external_msg_ids"].as_array().unwrap().clone();
    ids.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    assert_eq!(ids, vec![json!("later-1"), json!("later-2")]);
    let sends: Vec<_> = frames.iter().filter(|f| f["op"] == "deliver").collect();
    assert_eq!(
        sends
            .iter()
            .filter(|f| f["signal"]["signal_id"] == "later")
            .count(),
        1
    );
    let fail_once: Vec<_> = sends
        .iter()
        .filter(|f| f["signal"]["signal_id"] == "fail-once")
        .collect();
    assert_eq!(fail_once.len(), 2);
    assert!(fail_once[0].get("attempt_spent").is_none());
    assert_eq!(fail_once[1]["attempt_spent"], true);
    assert_eq!(fail_once[1]["retry_safe"], true);
    assert!(fail_once[1].get("unsettled_retry").is_none());
    assert_eq!(
        fail_once[1]["already_sent_ids"],
        json!(["fail-once-1", "fail-once-2"])
    );
}
#[test]
fn principal_alias_reregistration_preserves_replay_and_ack_message_ids() {
    let dir = temp();
    let root = fixture(&dir);
    let e = test_engine(&dir);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        e.set_plugin_roots(std::slice::from_ref(&root)).unwrap();
        e.rpc(
            "human_channels_configure",
            &json!({"plugin_id":"fixture","hub_config":{"credential":"test-only"}}),
            None,
        )
        .unwrap();
        for (binding_pid, node_pid, signal) in [
            (
                "https://id.example.com#alice",
                "oidc:https://id.example.com|alice",
                "legacy-binding",
            ),
            (
                "oidc:https://id.example.com|bob",
                "https://id.example.com#bob",
                "canonical-binding",
            ),
        ] {
            let owner = json!({"principal_id":binding_pid,"owner_user":"alice"});
            e.rpc(
                "human_channels_configure",
                &json!({"plugin_id":"fixture","enabled":true,"user_config":{"address":signal}}),
                Some(&owner),
            )
            .unwrap();
            let old_node = listener_id(binding_pid, "human", "default");
            let mut registration = e
                .inner
                .db
                .transaction(|c| {
                    Ok(parse(
                        &kv_row(c, &old_node)?.ok_or("Missing Human node")?,
                        "value",
                    ))
                })
                .unwrap();
            let node = listener_id(node_pid, "human", "default");
            registration["listener_id"] = json!(node);
            registration["principal_id"] = json!(node_pid);
            // Seed historical principal aliases directly; public whole-record Human writes are forbidden.
            e.inner
                .db
                .transaction(|c| {
                    c.execute("DELETE FROM hub_kv WHERE key=?", &[json!(old_node)])?;
                    save_human(c, &node, &mut registration)?;
                    let mut unrelated = registration.clone();
                    unrelated["principal_id"] = json!("oidc:https://id.example.com|unrelated");
                    unrelated["listener_id"] = json!("unrelated-human");
                    save_human(c, "unrelated-human", &mut unrelated)?;
                    Ok(())
                })
                .unwrap();
            let revision = registration["human_control_revision"].as_u64().unwrap_or(1);
            let policy = e.rpc(
                "human_inbox_update",
                &json!({"node_id":node,"expected_control_revision":revision,"ack_on_delivery":false}),
                Some(&owner),
            )
            .unwrap();
            assert_eq!(policy["record"]["human_ack_on_delivery"], false);
            send_from(&e, &node, signal, binding_pid, "sender");
            wait_for(|| {
                !e.inner.db.query(
                "SELECT 1 AS n FROM hub_channel_deliveries WHERE principal_id=? AND signal_id=? AND status='delivered'",
                &[json!(binding_pid),json!(signal)],
            ).unwrap().is_empty()
            });
            assert_eq!(
                e.rpc(
                    "signal_ack",
                    &json!({"node_id":node,"signal_ids":[signal]}),
                    Some(&owner)
                )
                .unwrap()["acked_count"],
                1
            );
            wait_for(|| {
                std::fs::read_to_string(root.join("fixture/frames.jsonl"))
                    .unwrap_or_default()
                    .lines()
                    .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                    .any(|f| f["op"] == "on_acked" && f["signal_ids"] == json!([signal]))
            });
        }
    }));
    // Stop the persistent child even when a behavioral assertion fails.
    e.shutdown();
    let frames = std::fs::read_to_string(root.join("fixture/frames.jsonl")).unwrap_or_default();
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
    let acks: Vec<Value> = frames
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|f| f["op"] == "on_acked")
        .collect();
    assert_eq!(acks.len(), 2);
    for (ack, signal, pid) in [
        (&acks[0], "legacy-binding", "https://id.example.com#alice"),
        (
            &acks[1],
            "canonical-binding",
            "oidc:https://id.example.com|bob",
        ),
    ] {
        let mut external = ack["external_msg_ids"].as_array().unwrap().clone();
        external.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        assert_eq!(
            external,
            vec![json!(format!("{signal}-1")), json!(format!("{signal}-2"))]
        );
        assert_eq!(ack["principal_id"], pid);
        assert_eq!(ack["user_config"]["address"], signal);
    }
}
#[test]
fn publish_hint_uses_active_human_channels_and_device_or_legacy_leases() {
    let dir = temp();
    let e = test_engine(&dir);
    e.pause_worker();
    let owner = principal("alice");
    let human = listener_id("none#alice", "human", "default");
    let binding =
        json!({"principal_id":"none#alice","owner_user":"alice","plugin_id":"fixture","enabled":1});
    e.inner.db.execute("INSERT INTO hub_human_channels(principal_id,plugin_id,owner_user,enabled,user_config_json) VALUES('none#alice','fixture','alice',1,'{}')", &[]).unwrap();
    let publish = |target: &str, id| {
        e.rpc("js_publish", &json!({"subject":format!("cito.signal.{target}"),"data":{"signal_id":id,"message":"Update"},"msg_id":id}), None).unwrap()
    };
    for (active, id, expected) in [
        (false, "enabled-only", "inbox_only"),
        (true, "ready", "push_queued"),
    ] {
        e.inner
            .db
            .transaction(|c| attach(c, &binding, active, "workspace", None))
            .unwrap();
        assert_eq!(publish(&human, id)["delivery_hint"], expected);
    }
    e.inner
        .db
        .transaction(|c| attach(c, &binding, false, "workspace", None))
        .unwrap();
    assert_eq!(publish(&human, "ready")["delivery_hint"], "push_queued");
    let device = json!({"host_id":"desk","channel_id":"desk:human","host_name":"Desk","owner_token":"owner","binding_generation":1});
    e.rpc("human_device_attach", &device, Some(&owner)).unwrap();
    assert_eq!(publish(&human, "device")["delivery_hint"], "live_stream");
    e.inner
        .db
        .transaction(|c| {
            let mut reg = parse(&kv_row(c, &human)?.unwrap(), "value");
            reg["channels"]["desk:human"]["updated_at_ms"] = json!(now_ms() - 65_000);
            save_registration(c, &human, &mut reg, now_ms())?;
            Ok(())
        })
        .unwrap();
    assert_eq!(
        publish(&human, "retained-device")["delivery_hint"],
        "inbox_only"
    );

    let target = "legacy-node";
    for (id, age, expected) in [
        ("active-legacy", 0, "live_stream"),
        ("retained-legacy", 65_000, "inbox_only"),
    ] {
        // Pre-attachment registrations store the host and lease at the top level.
        e.inner.db.transaction(|c| {
            let reg = json!({"host_id":"desk","listener_id":target,"state":"ACTIVE","updated_at_ms":now_ms()-age});
            write_kv(c, target, now_ms(), reg.to_string().as_bytes(), &owner["principal_id"], &json!("workspace"))?;
            Ok(())
        }).unwrap();
        assert_eq!(publish(target, id)["delivery_hint"], expected);
    }
}

#[test]
fn human_reply_rpc_notifies_bound_channels_with_source_message_ids() {
    let dir = temp();
    let root = fixture(&dir);
    let e = test_engine(&dir);
    e.set_plugin_roots(std::slice::from_ref(&root)).unwrap();
    e.rpc(
        "human_channels_configure",
        &json!({"plugin_id":"fixture","hub_config":{"credential":"test-only"}}),
        None,
    )
    .unwrap();
    let owner = principal("alice");
    e.rpc(
        "human_channels_configure",
        &json!({"plugin_id":"fixture","enabled":true,"user_config":{"address":"reply-test"}}),
        Some(&owner),
    )
    .unwrap();
    let human = listener_id("none#alice", "human", "default");
    let policy = e
        .rpc(
            "human_inbox_update",
            &json!({"node_id":human,"expected_control_revision":1,"ack_on_delivery":false}),
            Some(&owner),
        )
        .unwrap();
    assert_eq!(policy["record"]["human_ack_on_delivery"], false);
    put(&e, "target", "none#bob", "workspace");
    send_from(&e, &human, "source", "none#bob", "target");
    wait_for(|| {
        !e.inner.db.query("SELECT 1 AS n FROM hub_channel_deliveries WHERE signal_id='source' AND status='delivered'", &[]).unwrap().is_empty()
    });
    let request =
        json!({"to":"target","message":"Approved","signal_id":"source","msg_id":"reply-key"});
    let send_reply = || {
        e.rpc("send_reply_from_human", &request, Some(&owner))
            .unwrap()
    };
    let reply = send_reply();
    assert_eq!(reply["ok"], true);
    assert_eq!(reply["delivery_hint"], "inbox_only");
    assert_eq!(send_reply(), reply);
    wait_for(|| {
        std::fs::read_to_string(root.join("fixture/frames.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .any(|f| f["op"] == "on_acked" && f["signal_ids"] == json!(["source"]))
    });
    assert!(e
        .inner
        .db
        .query(
            "SELECT acked_at_ms FROM hub_signals WHERE signal_id='source'",
            &[]
        )
        .unwrap()[0]["acked_at_ms"]
        .is_number());
    let frames = std::fs::read_to_string(root.join("fixture/frames.jsonl")).unwrap();
    let acks: Vec<_> = frames
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|f| f["op"] == "on_acked")
        .collect();
    assert_eq!(acks.len(), 1, "{acks:?}");
    let ack = &acks[0];
    assert_eq!(ack["signal_ids"], json!(["source"]));
    assert_eq!(ack["principal_id"], "none#alice");
    let mut external = ack["external_msg_ids"].as_array().unwrap().clone();
    external.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    assert_eq!(external, vec![json!("source-1"), json!("source-2")]);
    let stored = e
        .inner
        .db
        .query(
            "SELECT CAST(data AS TEXT) AS data FROM hub_signals WHERE signal_id=?",
            &[reply["signal_id"].clone()],
        )
        .unwrap();
    assert_eq!(parse(&stored[0], "data")["in_reply_to"], "source");
    assert!(reply.get("target_display").is_none());
    let audit = e.inner.db.query("SELECT principal_id,action,target_id FROM hub_audit_log WHERE (action='send' AND target_id='target') OR (action='ack' AND target_id=? AND principal_id<>'') ORDER BY id", &[json!(human)]).unwrap();
    assert_eq!(
        audit,
        vec![
            json!({"principal_id":"none#alice","action":"send","target_id":"target"}),
            json!({"principal_id":"none#alice","action":"ack","target_id":human})
        ]
    );
}
#[test]
fn human_reply_rpc_uses_fallback_node_and_rolls_back_publication_on_ack_failure() {
    let dir = temp();
    let e = test_engine(&dir);
    let sender = principal("alice");
    let human = listener_id("none#alice", "human", "default");
    put(&e, "target", "none#bob", "workspace");
    send_from(&e, &human, "original", "none#bob", "target");
    let events = e.subscribe(None).unwrap();
    let request = json!({"to":"target","message":" \u{0081}Approv\u{0081}ed\t ","in_reply_to":"original","msg_id":"desktop-reply","host_id":"desktop","host_name":"Desktop"});
    put(&e, "wrong-sender", "none#bob", "workspace");
    let mut wrong = request.clone();
    wrong["to"] = json!("wrong-sender");
    assert!(e
        .rpc("send_reply_from_human", &wrong, Some(&sender))
        .unwrap_err()
        .contains("source signal sender"));
    // Drain the registration event before checking that a failed reply emits nothing.
    assert_eq!(events.try_recv().unwrap()["type"], "kv");
    e.inner.db.execute("CREATE TRIGGER fail_reply_ack BEFORE UPDATE OF acked_at_ms ON hub_signals WHEN OLD.signal_id='original' BEGIN SELECT RAISE(ABORT,'injected ack failure'); END", &[]).unwrap();
    assert!(e
        .rpc("send_reply_from_human", &request, Some(&sender))
        .unwrap_err()
        .contains("injected ack failure"));
    assert_eq!(
        e.inner
            .db
            .query("SELECT signal_id,acked_at_ms FROM hub_signals", &[])
            .unwrap(),
        vec![json!({"signal_id":"original","acked_at_ms":null})]
    );
    assert!(matches!(events.try_recv(), Err(mpsc::TryRecvError::Empty)));
    e.inner
        .db
        .execute("DROP TRIGGER fail_reply_ack", &[])
        .unwrap();
    let reply = e
        .rpc("send_reply_from_human", &request, Some(&sender))
        .unwrap();
    let published = events.recv_timeout(Duration::from_millis(100)).unwrap();
    assert_eq!(published["type"], "signal");
    let payload: Value =
        serde_json::from_slice(&B64.decode(s(&published, "data_b64")).unwrap()).unwrap();
    assert_eq!(payload["signal_id"], reply["signal_id"]);
    assert_eq!(payload["to"], "target");
    assert_eq!(payload["message"], "Approved");
    assert_eq!(payload["in_reply_to"], "original");
    assert_eq!(payload["from"]["principal_id"], "none#alice");
    assert_eq!(payload["from"]["title"], "Human");
    assert_eq!(payload["from"]["host_id"], "desktop");
    assert_eq!(payload["from"]["host_name"], "Desktop");
    assert_eq!(published["seq"], reply["seq"]);
    assert_eq!(
        payload["from"]["listener_id"],
        format!("alice-{}", human.trim_start_matches("c_"))
    );
    let event = events.recv_timeout(Duration::from_millis(100)).unwrap();
    assert_eq!(event["subject"], format!("cito.ack.{human}"));
    let ack: Value = serde_json::from_slice(&B64.decode(s(&event, "data_b64")).unwrap()).unwrap();
    assert_eq!(ack["node_id"], human);
    assert_eq!(ack["signal_ids"], json!(["original"]));
    assert_eq!(
        e.inner
            .db
            .query(
                "SELECT acked_at_ms FROM hub_signals WHERE signal_id='original'",
                &[]
            )
            .unwrap()[0]["acked_at_ms"],
        reply["acked_at_ms"]
    );
    assert!(reply["acked_at_ms"].is_number());
    let duplicate = e
        .rpc("send_reply_from_human", &request, Some(&sender))
        .unwrap();
    assert_eq!(duplicate["signal_id"], reply["signal_id"]);
    assert_eq!(duplicate["seq"], reply["seq"]);
    assert_eq!(
        e.inner
            .db
            .query("SELECT signal_id FROM hub_signals ORDER BY seq", &[])
            .unwrap(),
        vec![
            json!({"signal_id":"original"}),
            json!({"signal_id":reply["signal_id"]})
        ]
    );
}
#[test]
fn oidc_human_reply_audits_send_and_ack_without_an_inbox_registration() {
    let dir = temp();
    let e = test_engine(&dir);
    e.pause_worker();
    let pid = "oidc:https://id.example.com|alice";
    let sender = json!({"principal_id":pid,"owner_user":"alice","oidc":true});
    let human = listener_id(pid, "human", "default");
    put(&e, "target", "none#bob", "workspace");
    send_from(&e, &human, "source", "none#bob", "target");
    assert!(e
        .inner
        .db
        .query("SELECT key FROM hub_kv WHERE key=?", &[json!(human)])
        .unwrap()
        .is_empty());
    let request = json!({"to":"target","message":"Approved","in_reply_to":"source"});
    assert_eq!(
        e.rpc(
            "signal_ack",
            &json!({"node_id":human,"signal_ids":["source"]}),
            Some(&sender)
        )
        .unwrap_err(),
        "FORBIDDEN: target registration not found"
    );
    let reply = e
        .rpc("send_reply_from_human", &request, Some(&sender))
        .unwrap();
    assert!(reply["acked_at_ms"].is_number());
    assert_eq!(e.inner.db.query("SELECT principal_id,action,target_id FROM hub_audit_log WHERE action='ack' OR (action='send' AND target_id='target') ORDER BY id", &[]).unwrap(), vec![json!({"principal_id":pid,"action":"send","target_id":"target"}), json!({"principal_id":pid,"action":"ack","target_id":human})]);
}

#[test]
fn reply_mappings_outlive_payloads_for_seven_days_without_acking_missing_sources() {
    let dir = temp();
    let e = test_engine(&dir);
    e.pause_worker();
    put(&e, "sender", "none#bob", "workspace");
    let pid = "none#alice";
    let seq = send_from(
        &e,
        &listener_id(pid, "human", "default"),
        "aged",
        "none#bob",
        "sender",
    );
    let settlement = now_ms() - 86_400_000;
    e.inner
        .db
        .execute(
            "UPDATE hub_signals SET created_ms=? WHERE signal_id='aged'",
            &[json!(settlement)],
        )
        .unwrap();
    e.inner.db.execute("INSERT INTO hub_human_channels(principal_id,plugin_id,owner_user,user_config_json) VALUES(?,'fixture','alice',?)",&[json!(pid),json!(json!({"_external_chat_id":"room","_external_user_id":"user"}).to_string())]).unwrap();
    e.inner.db.execute("INSERT INTO hub_channel_deliveries(plugin_id,principal_id,signal_id,seq,status,from_listener_id,delivered_ms,outcome_ms) VALUES('fixture',?1,'aged',?2,'delivered','sender',?3,?3)",&[json!(pid),seq.clone(),json!(settlement)]).unwrap();
    e.inner.db.execute("INSERT INTO hub_channel_delivery_msgs(plugin_id,principal_id,external_msg_id,signal_id,from_listener_id,seq) VALUES('fixture',?,'chunk','aged','sender',?)",&[json!(pid),seq]).unwrap();
    e.inner.db.transaction(prune).unwrap();
    let events = e.subscribe(None).unwrap();
    let assert_publication_only = |receipt: &Value| {
        assert_eq!(receipt["ok"], true);
        let published = events.try_recv().unwrap();
        assert_eq!(published["type"], "signal");
        let payload: Value =
            serde_json::from_slice(&B64.decode(s(&published, "data_b64")).unwrap()).unwrap();
        assert_eq!(payload["signal_id"], receipt["signal_id"]);
        assert_eq!(payload["to"], "sender");
        assert_eq!(payload["in_reply_to"], "aged");
        assert!(matches!(events.try_recv(), Err(mpsc::TryRecvError::Empty)));
    };
    let mut frame = json!({"update_id":"quoted","external_chat_id":"room","external_user_id":"user","reply_to_external_msg_id":"chunk","text":"Reply after a day"});
    assert_publication_only(&e.inbound_reply("fixture", &frame).unwrap());
    for opt_in in [false, true] {
        let mut request = json!({"to":"sender","message":"Desktop reply","in_reply_to":"aged"});
        if opt_in {
            request["pruned_parent_receipt"] = json!(true);
        }
        let desktop = e
            .rpc("send_reply_from_human", &request, Some(&principal("alice")))
            .unwrap();
        if opt_in {
            assert_eq!(desktop.get("acked_at_ms"), Some(&Value::Null));
            assert!(desktop["parent_pruned_at_ms"]
                .as_i64()
                .is_some_and(|at| at > 0));
        } else {
            assert!(desktop["acked_at_ms"].as_i64().is_some_and(|at| at > 0));
            assert!(desktop.get("parent_pruned_at_ms").is_none());
        }
        assert_publication_only(&desktop);
    }
    assert!(e
        .inner
        .db
        .query(
            "SELECT 1 FROM hub_signals WHERE signal_id='aged' OR acked_at_ms IS NOT NULL",
            &[]
        )
        .unwrap()
        .is_empty());
    assert!(e
        .inner
        .db
        .query("SELECT id FROM hub_audit_log WHERE action='ack'", &[])
        .unwrap()
        .is_empty());

    e.inner
        .db
        .read(|c| {
            for quote in [Some("chunk"), None] {
                assert_eq!(
                    channel_return(
                        c,
                        "fixture",
                        "room",
                        "user",
                        quote,
                        settlement + REPLY_WINDOW_MS
                    )?
                    .1["signal_id"],
                    "aged"
                );
                assert!(channel_return(
                    c,
                    "fixture",
                    "room",
                    "user",
                    quote,
                    settlement + REPLY_WINDOW_MS + 1
                )
                .is_err());
            }
            Ok(())
        })
        .unwrap();

    frame
        .as_object_mut()
        .unwrap()
        .remove("reply_to_external_msg_id");
    frame["update_id"] = json!("fallback");
    assert_eq!(e.inbound_reply("fixture", &frame).unwrap()["ok"], true);
    e.inner
        .db
        .execute(
            "UPDATE hub_channel_deliveries SET outcome_ms=?",
            &[json!(now_ms() - REPLY_WINDOW_MS - 1)],
        )
        .unwrap();
    frame["update_id"] = json!("expired");
    for quote in [json!("chunk"), Value::Null] {
        frame["reply_to_external_msg_id"] = quote;
        assert!(e
            .inbound_reply("fixture", &frame)
            .unwrap_err()
            .starts_with("LISTENER_NOT_FOUND:"));
    }
    assert_eq!(
        e.inner
            .db
            .query("SELECT signal_id FROM hub_channel_delivery_msgs", &[])
            .unwrap()
            .len(),
        1
    );
    e.inner.db.transaction(prune).unwrap();
    assert!(e
        .inner
        .db
        .query("SELECT * FROM hub_channel_delivery_msgs", &[])
        .unwrap()
        .is_empty());
}

#[test]
fn channel_quotes_follow_confirmed_parts_and_unquoted_replies_follow_settlement_order() {
    let dir = temp();
    let e = test_engine(&dir);
    e.pause_worker();
    e.set_plugin_roots(&[fixture(&dir)]).unwrap();
    let owner = principal("alice");
    let pair = e
        .rpc(
            "human_channel_pair_start",
            &json!({"plugin_id":"fixture","hub_config":{"credential":"test-only"}}),
            Some(&owner),
        )
        .unwrap();
    e.redeem("fixture", &json!({"code":pair["code"],"is_private_chat":true,"external_chat_id":"room","external_user_id":"user","user_config_patch":{"address":"room"}})).unwrap();
    let node = listener_id("none#alice", "human", "default");
    e.rpc(
        "human_inbox_update",
        &json!({"expected_control_revision":1,"ack_on_delivery":false}),
        Some(&owner),
    )
    .unwrap();
    for (source, sender) in [("thread:first", "sender-a"), ("thread:second", "sender-b")] {
        put(&e, sender, "none#bob", "workspace");
        send_from(&e, &node, source, "none#bob", sender);
    }
    let plugin = e.plugin("fixture").unwrap();
    let deliveries = e.reserve_deliveries(&plugin).unwrap();
    assert_eq!(deliveries.len(), 2);
    let first = &deliveries[0]["delivery_id"];
    let second = &deliveries[1]["delivery_id"];
    let send_reply = |update, quote: Value| {
        e.plugin_frame("fixture", &json!({"op":"inbound_reply","update_id":update,"external_chat_id":"room","external_user_id":"user","reply_to_external_msg_id":quote,"text":"Keep the rollback test"})).unwrap()
    };
    let assert_reply = |receipt: &Value, parent: &str, sender: &str| {
        assert_eq!(receipt["ok"], true, "{receipt}");
        assert_eq!(e.inner.db.query("SELECT subject,json_extract(CAST(data AS TEXT),'$.in_reply_to') AS parent FROM hub_signals WHERE signal_id=?", &[receipt["signal_id"].clone()]).unwrap(), [json!({"subject":format!("cito.signal.{sender}"),"parent":parent})]);
    };
    e.delivery_result(
        "fixture",
        &json!({"delivery_id":first,"progress":true,"external_msg_ids":["part-1"]}),
    )
    .unwrap();
    assert_eq!(send_reply("before-settlement", Value::Null)["ok"], false);
    let read_state = || {
        e.inner.db.query("SELECT acked_at_ms FROM hub_signals WHERE signal_id IN ('thread:first','thread:second') ORDER BY seq", &[]).unwrap()
    };
    assert!(read_state().iter().all(|row| row["acked_at_ms"].is_null()));
    assert_reply(
        &send_reply("partial", json!("part-1")),
        "thread:first",
        "sender-a",
    );
    assert_eq!(send_reply("partial", json!("part-1"))["duplicate"], true);
    assert!(read_state()[0]["acked_at_ms"].is_i64());
    assert!(read_state()[1]["acked_at_ms"].is_null());
    e.delivery_result(
        "fixture",
        &json!({"delivery_id":second,"ok":true,"external_msg_ids":["other","collision"]}),
    )
    .unwrap();
    assert_reply(
        &send_reply("unquoted-second", Value::Null),
        "thread:second",
        "sender-b",
    );
    e.delivery_result("fixture", &json!({"delivery_id":first,"ok":true,"external_msg_ids":["part-1","part-2","part-3","collision"]})).unwrap();
    for part in ["part-1", "part-2", "part-3"] {
        assert_reply(&send_reply(part, json!(part)), "thread:first", "sender-a");
    }
    assert_reply(
        &send_reply("unquoted-first", Value::Null),
        "thread:first",
        "sender-a",
    );
    put(&e, "sender-a", "none#bob", "self");
    assert_eq!(send_reply("private-last-sender", Value::Null)["ok"], false);
    assert_reply(
        &send_reply("older-quote", json!("other")),
        "thread:second",
        "sender-b",
    );
    put(&e, "sender-a", "none#bob", "workspace");
    e.inner.db.execute("INSERT INTO hub_channel_delivery_msgs(plugin_id,principal_id,external_msg_id,signal_id,from_listener_id,seq) VALUES('fixture','none#alice','orphan','no-delivery','sender-b',0)", &[]).unwrap();
    for (update, quote, code) in [
        ("unknown", json!("unknown"), "LISTENER_NOT_FOUND"),
        ("orphan", json!("orphan"), "LISTENER_NOT_FOUND"),
        ("ambiguous", json!("collision"), "AMBIGUOUS_REPLY"),
        ("malformed", json!("bad\nquote"), "INVALID_INPUT"),
    ] {
        let result = send_reply(update, quote);
        assert_eq!(result["ok"], false, "{result}");
        assert!(s(&result, "error").starts_with(code), "{result}");
        assert!(e
            .inner
            .db
            .query(
                "SELECT 1 FROM hub_processed_replies WHERE update_id=?",
                &[json!(update)]
            )
            .unwrap()
            .is_empty());
    }
    e.inner
        .db
        .execute(
            "UPDATE hub_channel_deliveries SET outcome_ms=? WHERE signal_id='thread:second'",
            &[json!(now_ms() - REPLY_WINDOW_MS - 1)],
        )
        .unwrap();
    e.inner
        .db
        .execute(
            "DELETE FROM hub_signals WHERE signal_id='thread:second'",
            &[],
        )
        .unwrap();
    e.inner.db.transaction(prune).unwrap();
    assert!(
        s(&send_reply("after-prune", json!("collision")), "error").starts_with("AMBIGUOUS_REPLY")
    );
    send_from(&e, &node, "thread:retry", "none#bob", "sender-b");
    let attempt = &e.reserve_deliveries(&plugin).unwrap()[0]["delivery_id"];
    e.delivery_result("fixture", &json!({"delivery_id":attempt,"ok":false,"retryable":true,"external_msg_ids":["retry-part"]})).unwrap();
    let expired = now_ms() - REPLY_WINDOW_MS - 1;
    e.inner.db.execute("UPDATE hub_channel_deliveries SET outcome_ms=?,next_retry_ms=0 WHERE signal_id='thread:retry'", &[json!(expired)]).unwrap();
    let retry = &e.reserve_deliveries(&plugin).unwrap()[0];
    assert_eq!(retry["already_sent_ids"], json!(["retry-part"]));
    assert_eq!(retry["retry_safe"], true);
    assert_eq!(
        send_reply("expired-retry", json!("retry-part"))["ok"],
        false
    );
    e.delivery_result("fixture", &json!({"delivery_id":retry["delivery_id"],"ok":false,"effect_unknown":false,"retryable":true,"error":"Outbound queue is full"})).unwrap();
    assert_eq!(
        send_reply("expired-retry", json!("retry-part"))["ok"],
        false
    );
    assert_eq!(
        e.inner
            .db
            .query(
                "SELECT outcome_ms FROM hub_channel_deliveries WHERE signal_id='thread:retry'",
                &[]
            )
            .unwrap(),
        [json!({"outcome_ms":expired})]
    );
    let pair = e
        .rpc(
            "human_channel_pair_start",
            &json!({"plugin_id":"fixture"}),
            Some(&owner),
        )
        .unwrap();
    e.redeem("fixture", &json!({"code":pair["code"],"is_private_chat":true,"external_chat_id":"new-room","external_user_id":"user","user_config_patch":{"address":"new-room"}})).unwrap();
    assert_eq!(send_reply("old-room", json!("part-1"))["ok"], false);
    assert!(e.inbound_reply("fixture", &json!({"update_id":"new-room","external_chat_id":"new-room","external_user_id":"user","reply_to_external_msg_id":"part-1","text":"Hello"})).is_err());
}

#[test]
fn reply_dedup_target_validation_and_ack_commit_together() {
    let dir = temp();
    let e = test_engine(&dir);
    let sender = listener_id("none#bob", "fixture", "s1");
    put(&e, &sender, "none#bob", "workspace");
    let pid = "none#alice";
    let node = listener_id(pid, "human", "default");
    e.rpc(
        "human_inbox_update",
        &json!({"expected_control_revision":1,"scope":"self"}),
        Some(&principal("alice")),
    )
    .unwrap();
    let seq = send_from(&e, &node, "original", "none#bob", &sender);
    let qualified = json!(format!("work:{sender}"));
    e.inner.db.transaction(|c|{c.execute("INSERT INTO hub_human_channels(principal_id,plugin_id,owner_user,user_config_json) VALUES(?,'fixture','alice',?)",&[json!(pid),json!(json!({"_external_chat_id":"room","_external_user_id":"user"}).to_string())])?;c.execute("INSERT INTO hub_channel_delivery_msgs(plugin_id,principal_id,external_msg_id,signal_id,from_listener_id,seq) VALUES('fixture',?,'chunk-1','original',?,?)",&[json!(pid),qualified.clone(),seq.clone()])?;Ok(())}).unwrap();
    e.inner.db.execute("INSERT INTO hub_channel_deliveries(plugin_id,principal_id,signal_id,seq,status,from_listener_id,delivered_ms,outcome_ms) VALUES('fixture',?1,'original',?2,'delivered',?3,?4,?4)", &[json!(pid),seq,qualified,json!(now_ms())]).unwrap();
    let frame = json!({"op":"inbound_reply","update_id":"u1","external_chat_id":"room","external_user_id":"user","reply_to_external_msg_id":"chunk-1","text":"Approved"});
    let events = e.subscribe(None).unwrap();
    e.inner.db.execute("CREATE TRIGGER fail_source_ack BEFORE UPDATE OF acked_at_ms ON hub_signals WHEN OLD.signal_id='original' BEGIN SELECT RAISE(ABORT,'source ack failure'); END",&[]).unwrap();
    assert!(e
        .inbound_reply("fixture", &frame)
        .unwrap_err()
        .contains("source ack failure"));
    assert_eq!(
        e.inner
            .db
            .query("SELECT signal_id,acked_at_ms FROM hub_signals", &[])
            .unwrap(),
        vec![json!({"signal_id":"original","acked_at_ms":null})]
    );
    assert!(e
        .inner
        .db
        .query(
            "SELECT update_id FROM hub_processed_replies WHERE update_id='u1'",
            &[]
        )
        .unwrap()
        .is_empty());
    assert!(matches!(events.try_recv(), Err(mpsc::TryRecvError::Empty)));
    e.inner
        .db
        .execute("DROP TRIGGER fail_source_ack", &[])
        .unwrap();
    assert_eq!(e.inbound_reply("fixture", &frame).unwrap()["ok"], true);
    assert_eq!(
        e.inbound_reply("fixture", &frame).unwrap()["duplicate"],
        true
    );
    assert_eq!(
        e.inner
            .db
            .query(
                "SELECT seq FROM hub_signals WHERE subject=?",
                &[json!(format!("cito.signal.{sender}"))]
            )
            .unwrap()
            .len(),
        1
    );
    assert!(!e
        .inner
        .db
        .query(
            "SELECT acked_at_ms FROM hub_signals WHERE signal_id='original'",
            &[]
        )
        .unwrap()[0]["acked_at_ms"]
        .is_null());
    let mut retained = frame.clone();
    retained["update_id"] = json!("retained");
    let update_target = |state: &str, age: i64| {
        e.rpc("kv_put",&json!({"key":sender,"data_b64":encoded(&json!({"principal_id":"none#bob","harness":"fixture","session_id":"s1","scope":"workspace","state":state,"updated_at_ms":now_ms()-age}))}),None).unwrap();
    };
    update_target("ACTIVE", 61_000);
    assert_eq!(e.inbound_reply("fixture", &retained).unwrap()["ok"], true);
    for (state, age, update) in [
        ("UNLISTENED", 0, "revoked"),
        ("ACTIVE", 1_800_001, "expired"),
    ] {
        update_target(state, age);
        let mut rejected = frame.clone();
        rejected["update_id"] = json!(update);
        assert!(e
            .inbound_reply("fixture", &rejected)
            .unwrap_err()
            .starts_with("LISTENER_NOT_FOUND"));
        assert!(e
            .inner
            .db
            .query(
                "SELECT 1 AS n FROM hub_processed_replies WHERE update_id=?",
                &[json!(update)]
            )
            .unwrap()
            .is_empty());
    }
    let mut invalid = frame.clone();
    invalid["update_id"] = json!("u2");
    e.inner
        .db
        .execute("DELETE FROM hub_kv WHERE key=?", &[json!(sender)])
        .unwrap();
    assert!(e
        .inbound_reply("fixture", &invalid)
        .unwrap_err()
        .starts_with("LISTENER_NOT_FOUND"));
    assert_eq!(
        e.inner
            .db
            .query(
                "SELECT * FROM hub_processed_replies WHERE update_id='u2'",
                &[]
            )
            .unwrap()
            .len(),
        0
    );
}
#[test]
fn non_destructive_upgrade_preserves_legacy_payloads() {
    let dir = temp();
    let db = Database::open(&dir.join("hub.sqlite")).unwrap();
    db.execute("CREATE TABLE hub_pairing_codes(code TEXT PRIMARY KEY,plugin_id TEXT NOT NULL,principal_id TEXT NOT NULL,owner_user TEXT NOT NULL,created_ms INTEGER NOT NULL,expires_ms INTEGER NOT NULL,consumed_ms INTEGER)",&[]).unwrap();
    db.execute(
        "INSERT INTO hub_pairing_codes VALUES('legacy','fixture','p','alice',1,9999999999999,NULL)",
        &[],
    )
    .unwrap();
    let raw = "{ \"signal_id\" : \"original\" }\n";
    db.execute("CREATE TABLE hub_signals(seq INTEGER PRIMARY KEY AUTOINCREMENT,subject TEXT NOT NULL,msg_id TEXT UNIQUE,created_ms INTEGER NOT NULL,data BLOB NOT NULL,acked INTEGER NOT NULL DEFAULT 0)",&[]).unwrap();
    db.execute("INSERT INTO hub_signals(subject,created_ms,data) VALUES('cito.signal.target',?,CAST(? AS BLOB))",&[json!(now_ms()),json!(raw)]).unwrap();
    db.execute("CREATE TABLE hub_channel_deliveries(plugin_id TEXT NOT NULL,principal_id TEXT NOT NULL,signal_id TEXT NOT NULL,seq INTEGER NOT NULL,status TEXT NOT NULL,external_msg_id TEXT,from_listener_id TEXT,from_user TEXT,from_title TEXT,delivered_ms INTEGER NOT NULL,PRIMARY KEY(plugin_id,principal_id,signal_id))",&[]).unwrap();
    db.execute("INSERT INTO hub_channel_deliveries(plugin_id,principal_id,signal_id,seq,status,external_msg_id,from_listener_id,delivered_ms) VALUES('fixture','p','original',1,'delivered','42','sender',?)",&[json!(now_ms())]).unwrap();
    db.execute("CREATE INDEX idx_hub_channel_deliveries_ext_msg ON hub_channel_deliveries(plugin_id,principal_id,external_msg_id)", &[]).unwrap();
    db.execute("CREATE TABLE hub_channel_delivery_msgs(plugin_id TEXT NOT NULL,principal_id TEXT NOT NULL,external_msg_id TEXT NOT NULL,signal_id TEXT NOT NULL,from_listener_id TEXT NOT NULL,PRIMARY KEY(plugin_id,principal_id,external_msg_id))", &[]).unwrap();
    db.execute(
        "INSERT INTO hub_channel_delivery_msgs VALUES('fixture','p','41','original','sender')",
        &[],
    )
    .unwrap();
    drop(db);
    let e = test_engine(&dir);
    assert_eq!(
        e.inner
            .db
            .query(
                "SELECT delivered_ms=outcome_ms AS original_time FROM hub_channel_deliveries",
                &[]
            )
            .unwrap(),
        [json!({"original_time":1})]
    );
    assert!(e
        .inner
        .db
        .query(
            "SELECT 1 FROM sqlite_master WHERE name='idx_hub_channel_deliveries_ext_msg'",
            &[]
        )
        .unwrap()
        .is_empty());
    e.inner.db.execute("INSERT INTO hub_channel_deliveries(plugin_id,principal_id,signal_id,seq,status,from_listener_id,reservation_id,delivered_ms) VALUES('fixture','p','new',2,'in_flight','sender','token',?)", &[json!(now_ms())]).unwrap();
    e.delivery_result("fixture", &json!({"delivery_id":"token","ok":true,"external_msg_id":"primary","external_msg_ids":["chunk"]})).unwrap();
    assert_eq!(
        e.inner
            .db
            .query(
                "SELECT status,external_msg_id FROM hub_channel_deliveries WHERE signal_id='new'",
                &[]
            )
            .unwrap(),
        vec![json!({"status":"delivered","external_msg_id":null})]
    );
    let signals = e
        .inner
        .db
        .query(
            "SELECT signal_id,CAST(data AS TEXT) AS data FROM hub_signals",
            &[],
        )
        .unwrap();
    assert_eq!(signals[0]["signal_id"], "original");
    assert_eq!(signals[0]["data"], raw);
    let consumer = e
        .rpc("consumer_add", &json!({"config":{"name":"legacy"}}), None)
        .unwrap();
    let next = e
        .rpc("consumer_next", &json!({"name":"legacy"}), None)
        .unwrap();
    assert_eq!(next, consumer["backlog"][0]);
    assert!(next["remote_ingress"].is_null());
    assert_eq!(next["data_b64"], B64.encode(raw));
    let mappings = e
        .inner
        .db
        .query(
            "SELECT external_msg_id,signal_id FROM hub_channel_delivery_msgs ORDER BY external_msg_id",
            &[],
        )
        .unwrap();
    assert_eq!(
        mappings,
        vec![
            json!({"external_msg_id":"41","signal_id":"original"}),
            json!({"external_msg_id":"42","signal_id":"original"}),
            json!({"external_msg_id":"chunk","signal_id":"new"}),
            json!({"external_msg_id":"primary","signal_id":"new"})
        ]
    );
    assert_eq!(
        e.inner
            .db
            .query("SELECT code,instruction FROM hub_pairing_codes", &[])
            .unwrap()[0]["code"],
        "legacy"
    );
}
#[test]
fn accepted_http_connections_wait_for_fragmented_headers() {
    let dir = temp();
    let e = test_engine(&dir);
    let server = e
        .start_server(
            "127.0.0.1",
            0,
            HubAuth::new("none", None, None, None).unwrap(),
        )
        .unwrap();
    let mut client = TcpStream::connect(server.address).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    thread::sleep(Duration::from_millis(40));
    client.write_all(b"GET /health HTTP/1.1\r\n").unwrap();
    thread::sleep(Duration::from_millis(40));
    write!(client, "Host: {}\r\n\r\n", server.address).unwrap();
    let mut response = String::new();
    client.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    for (field, status) in [
        (format!("X: {}", "a".repeat(65_536)), 431),
        ("Content-Length: 8388609".to_owned(), 413),
    ] {
        let mut stream = TcpStream::connect(server.address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        write!(stream,"POST /v1/rpc HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\n{field}\r\n\r\n",server.address).unwrap();
        let response = crate::plugins::read_http_response(&mut stream).unwrap();
        assert_eq!(response.status, status);
        assert_eq!(
            serde_json::from_str::<Value>(&response.body).unwrap()["error"]["code"],
            "INVALID_INPUT"
        );
    }
}
#[test]
fn mcp_set_scope_preserves_registration_and_fences_writes() -> Result<(), String> {
    let dir = temp();
    let engine = TestEngine(HubEngine::open_with_auth_mode(&dir, "oidc")?);
    let issuer = "https://id.example.com";
    let auth = HubAuth::new("oidc", None, Some(issuer.into()), Some("desktop".into()))?;
    let owner =
        json!({"principal_id":format!("oidc:{issuer}|alice"),"owner_user":"alice","oidc":true});
    let peer = json!({"principal_id":format!("oidc:{issuer}|bob"),"owner_user":"bob","oidc":true});
    let enrolled = mcp::dispatch(
        &engine,
        &auth,
        &owner,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"cito_listen","arguments":{"about":"Review requests","title":"Reviewer"}}}).to_string().as_bytes(),
        None,
    )
    .unwrap();
    let node = &enrolled["result"]["structuredContent"];
    assert_eq!(node["ok"], true, "{enrolled}");
    let key = &node["listener_id"];
    let get = |caller| engine.rpc("kv_get", &json!({"key":key}), Some(caller));
    let stored_record = |wire: &Value| -> Value {
        serde_json::from_slice(&B64.decode(s(wire, "value_b64")).unwrap()).unwrap()
    };
    let initial = get(&owner)?;
    let mut expected = stored_record(&initial);
    assert_eq!(expected["scope"], "self");
    assert!(expected.get("node_control_revision").is_none());
    let human = engine.rpc(
        "human_inbox_update",
        &json!({"expected_control_revision":1}),
        Some(&owner),
    )?;
    let observer = engine.subscribe(Some(peer.clone()))?;
    let set = |request: &Value, caller| engine.rpc("mcp_set_scope", request, caller);
    let widen = json!({"key":key,"scope":"workspace","revision":initial["revision"]});
    assert_eq!(
        set(&widen, None).unwrap_err(),
        "FORBIDDEN: Authenticated principal required"
    );
    assert!(set(&json!({"key":key,"scope":true}), Some(&owner))
        .unwrap_err()
        .starts_with("INVALID_INPUT:"));
    assert_eq!(
        set(&json!({"key":"missing","scope":"self"}), Some(&owner)).unwrap_err(),
        "LISTENER_NOT_FOUND: Session is no longer listening"
    );
    assert_eq!(
        set(
            &json!({"key":human["record"]["listener_id"],"scope":"self"}),
            Some(&owner)
        )
        .unwrap_err(),
        "FORBIDDEN: Expected a Hub MCP listener"
    );
    let still_private = get(&owner)?;
    assert_eq!(still_private["revision"], initial["revision"]);
    assert_eq!(still_private["value_b64"], initial["value_b64"]);
    assert_eq!(get(&peer)?, json!({"forbidden_scope":true}));
    assert!(matches!(
        observer.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));

    let widened = set(&widen, Some(&owner))?;
    let visible = get(&peer)?;
    assert_eq!(
        widened,
        json!({"ok":true,"scope":"workspace","revision":visible["revision"]})
    );
    assert_ne!(visible["revision"], initial["revision"]);
    let visible_record = stored_record(&visible);
    let widened_control_revision = visible_record["node_control_revision"].as_u64().unwrap();
    assert!(widened_control_revision > 0);
    expected["scope"] = json!("workspace");
    expected["scope_explicit"] = json!(true);
    expected["node_control_revision"] = json!(widened_control_revision);
    assert_eq!(visible_record, expected);
    assert_eq!(
        observer.try_recv().unwrap()["revision"],
        visible["revision"]
    );

    let narrow = json!({"key":key,"scope":"self","revision":visible["revision"]});
    assert!(set(&narrow, Some(&peer))
        .unwrap_err()
        .starts_with("FORBIDDEN:"));
    for stale in [initial["revision"].clone(), Value::Null] {
        assert_eq!(
            set(
                &json!({"key":key,"scope":"self","revision":stale}),
                Some(&owner)
            )
            .unwrap_err(),
            "10071: wrong last sequence"
        );
    }
    assert_eq!(
        engine
            .rpc(
                "kv_update",
                &json!({"key":key,"revision":visible["revision"],"data":expected}),
                Some(&owner)
            )
            .unwrap_err(),
        "FORBIDDEN: Hub MCP registrations require Hub MCP operations"
    );
    let still_visible = get(&peer)?;
    assert_eq!(still_visible["revision"], visible["revision"]);
    assert_eq!(still_visible["value_b64"], visible["value_b64"]);
    assert!(matches!(
        observer.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));

    let narrowed = set(&narrow, Some(&owner))?;
    let private = get(&owner)?;
    assert_eq!(
        narrowed,
        json!({"ok":true,"scope":"self","revision":private["revision"]})
    );
    assert_ne!(private["revision"], visible["revision"]);
    let private_record = stored_record(&private);
    let narrowed_control_revision = private_record["node_control_revision"].as_u64().unwrap();
    assert!(narrowed_control_revision > widened_control_revision);
    expected["scope"] = json!("self");
    expected["node_control_revision"] = json!(narrowed_control_revision);
    assert_eq!(private_record, expected);
    assert_eq!(get(&peer)?, json!({"forbidden_scope":true}));
    assert_eq!(observer.try_recv().unwrap(), json!({"type":"kv"}));
    assert!(matches!(
        observer.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    Ok(())
}

// Run the libtest executable directly with CITO_V032_HUB set to an absolute path
// (the Cargo test runner clears the environment). On macOS arm64, extract the
// executable from v0.32.0:bin/cito-native-darwin-arm64 and make it executable.
#[test]
#[ignore = "requires CITO_V032_HUB pointing to a v0.32.0 executable"]
fn hosted_mcp_unnamed_hub_accepts_issued_selectors_after_upgrade() {
    use std::net::TcpListener;
    use std::process::{Child, Command};
    use std::time::Instant;

    struct Baseline(Child);
    impl Drop for Baseline {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let binary =
        std::env::var_os("CITO_V032_HUB").expect("Set CITO_V032_HUB to the baseline executable");
    assert!(Path::new(&binary).is_absolute());
    let legacy_host = super::super::identity::os_host_name().to_ascii_lowercase();
    for mode in ["none", "token"] {
        let dir = temp();
        let db = dir.join("hub");
        let port = TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let base = format!("http://127.0.0.1:{port}");
        let mut command = Command::new(&binary);
        command
            .env_clear()
            .env("HOME", &dir.0)
            .env("CITO_PLUGIN_DIR", dir.join("plugins"))
            .args([
                "hub",
                "--auth",
                mode,
                "--bind",
                "127.0.0.1",
                "--port",
                &port.to_string(),
                "--data-dir",
            ])
            .arg(&db);
        if mode == "token" {
            command.args(["--token", "fixture"]);
        }
        let mut baseline = Baseline(command.spawn().unwrap());
        let health = || {
            ureq::get(&format!("{base}/health"))
                .timeout(Duration::from_secs(2))
                .call()
                .map_err(|error| error.to_string())
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        let before: Value = loop {
            if let Ok(ready) = health() {
                break ready.into_json().unwrap();
            }
            assert!(
                baseline.0.try_wait().unwrap().is_none(),
                "Baseline exited before serving health"
            );
            assert!(Instant::now() < deadline, "Baseline health timed out");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(before["version"], "0.32.0");
        let legacy = s(&before, "name");
        assert!(
            !legacy.is_empty() && legacy != "local",
            "Baseline did not advertise a legacy hostname"
        );
        let tool = |name, args: Value| {
            let mut request = ureq::post(&format!("{base}/mcp")).timeout(Duration::from_secs(3));
            if mode == "token" {
                request = request.set("Authorization", "Bearer fixture");
            }
            let frame: Value = request
                .send_json(json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":name,"arguments":args}}))
                .unwrap()
                .into_json()
                .unwrap();
            assert!(frame["result"]["structuredContent"].is_object(), "{frame}");
            frame["result"]["structuredContent"].clone()
        };
        let success = |name, args| {
            let payload = tool(name, args);
            assert_eq!(payload["ok"], true, "{name}: {payload}");
            payload
        };
        let listen = |session| json!({"session":session,"about":"Upgrade fixture"});
        let sender = success("cito_listen", listen("sender"));
        let receiver = success("cito_listen", listen("receiver"));
        for node in [&sender, &receiver] {
            assert_eq!(
                s(node, "display_address").split_once(':').unwrap().0,
                legacy
            );
        }
        let send =
            |session, to: &Value, message| json!({"session":session,"to":to,"message":message});
        let sent = success(
            "cito_send",
            send("sender", &receiver["display_address"], "Before upgrade"),
        );
        let old_inbox = success("cito_inbox", json!({"session":"receiver","ack_all":false}));
        let original = &old_inbox["signals"][0];
        assert_eq!(original["signal_id"], sent["signal_id"]);
        let reference = format!("signal/{legacy}:{}", s(original, "signal_id"));

        // Stop the old binary cleanly and reopen the same SQLite store and endpoint.
        // SAFETY: the live Child owns this PID until it is reaped below.
        assert_eq!(
            unsafe { libc::kill(baseline.0.id() as i32, libc::SIGTERM) },
            0
        );
        assert!(crate::support::wait_child_exit(&baseline.0, Duration::from_secs(5)).unwrap());
        assert!(baseline.0.wait().unwrap().success());
        let engine = TestEngine(HubEngine::open_with_auth_mode(&db, mode).unwrap());
        let auth = || {
            HubAuth::new(
                mode,
                (mode == "token").then(|| "fixture".into()),
                None,
                None,
            )
            .unwrap()
        };
        let server = engine.start_server("127.0.0.1", port, auth()).unwrap();
        let after: Value = health().unwrap().into_json().unwrap();
        assert!(after.get("name").is_none(), "{after}");
        let landing = ureq::get(&base)
            .timeout(Duration::from_secs(2))
            .call()
            .unwrap()
            .into_string()
            .unwrap();
        assert!(!landing.to_ascii_lowercase().contains(&legacy_host));
        assert!(!landing.contains(legacy));

        let status = success("cito_status", json!({"hub":legacy}));
        assert_eq!(status["hub"], "local");
        assert_eq!(status["nodes"].as_array().unwrap().len(), 2);
        let found = success(
            "cito_find",
            json!({"hub":legacy,"query":receiver["display_address"]}),
        );
        assert_eq!(found["listeners"].as_array().unwrap().len(), 1, "{found}");
        assert_eq!(
            found["listeners"][0]["listener_id"],
            receiver["listener_id"]
        );
        let mut again = listen("receiver");
        again["hub"] = json!(legacy);
        assert_eq!(
            success("cito_listen", again)["binding_generation"],
            receiver["binding_generation"]
        );

        let pending = || success("cito_inbox", json!({"session":"receiver","ack_all":false}));
        assert_eq!(pending()["signals"][0]["signal_id"], sent["signal_id"]);
        let mut reply = send("receiver", &sender["display_address"], "After upgrade");
        reply["in_reply_to"] = json!(reference);
        let reply_id = success("cito_send", reply)["signal_id"].clone();
        let inbox = success("cito_inbox", json!({"session":"sender","ack_all":false}));
        assert_eq!(inbox["signals"][0]["signal_id"], reply_id);
        assert_eq!(inbox["signals"][0]["in_reply_to"], sent["signal_id"]);
        let ack = success(
            "cito_inbox",
            json!({"session":"receiver","ack_ids":[reference]}),
        );
        assert_eq!(ack["acked_count"], 1);
        assert_eq!(pending()["signals"], json!([]));

        let unrelated = if legacy == "unrelated" {
            "another-hub"
        } else {
            "unrelated"
        };
        let wrong_address = format!("{unrelated}:{}", s(&receiver, "public_id"));
        let wrong_ref = format!("signal/{unrelated}:{}", s(&sent, "signal_id"));
        let mut wrong_reply = send("receiver", &sender["display_address"], "Not sent");
        wrong_reply["in_reply_to"] = json!(wrong_ref);
        for (name, args) in [
            ("cito_status", json!({"hub":unrelated})),
            ("cito_find", json!({"query":wrong_address})),
            (
                "cito_send",
                send("sender", &json!(wrong_address), "Not sent"),
            ),
            ("cito_send", wrong_reply),
            (
                "cito_inbox",
                json!({"session":"receiver","ack_ids":[wrong_ref]}),
            ),
        ] {
            let rejected = tool(name, args);
            assert_eq!(rejected["error_code"], "NOT_FOUND", "{name}: {rejected}");
            assert_eq!(rejected["message"], "Unknown Hub");
        }
        success("cito_unlisten", json!({"session":"receiver","hub":legacy}));
        server.shutdown();

        let mut named = auth();
        let explicit = if legacy == "work" { "personal" } else { "work" };
        named.advertise_name(Some(explicit)).unwrap();
        let server = engine.start_server("127.0.0.1", port, named).unwrap();
        assert_eq!(
            success("cito_status", json!({"hub":explicit}))["hub"],
            explicit
        );
        assert_eq!(
            tool("cito_status", json!({"hub":legacy}))["error_code"],
            "NOT_FOUND"
        );
        server.shutdown();
    }
}

const MARKDOWN_VERSIONS: [&str; 2] = ["2025-06-18", "2025-11-25"];

#[test]
fn hosted_mcp_request_version_selects_text_without_ui_metadata() -> Result<(), String> {
    for version in MARKDOWN_VERSIONS {
        check_hosted_mcp_version(Some(version))?;
    }
    Ok(())
}

fn check_hosted_mcp_version(current: Option<&str>) -> Result<(), String> {
    let dir = temp();
    let engine = test_engine(&dir);
    let auth = HubAuth::new("token", Some("fixture-token".into()), None, None)?;
    let server = engine.start_server("127.0.0.1", 0, auth)?;
    let url = format!("http://{}/mcp", server.address);
    let call = |version: Option<&str>, name, arguments| {
        let mut post = ureq::post(&url)
            .timeout(Duration::from_secs(3))
            .set("Authorization", "Bearer fixture-token");
        if let Some(version) = version {
            post = post.set("MCP-Protocol-Version", version);
        }
        let mut reply: Value = post
            .send_json(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}))
            .unwrap().into_json().unwrap();
        assert_eq!(reply["id"], 1);
        reply["result"].take()
    };
    let no_ui = |result: &Value| assert!(result["_meta"].get("ui").is_none());
    let text = |result: &Value| s(&result["content"][0], "text").to_owned();
    let empty = call(current, "cito_status", json!({}));
    assert_eq!(empty["structuredContent"]["nodes"], json!([]));
    no_ui(&empty);
    for (tool, args) in [
        ("cito_status", json!({"session":"invalid session"})),
        ("cito_listen", json!({})),
    ] {
        let error = call(current, tool, args);
        assert_eq!(error["isError"], true);
        assert_eq!(error["structuredContent"]["error_code"], "INVALID_INPUT");
        no_ui(&error);
    }
    let listen = call(
        current,
        "cito_listen",
        json!({"about":"Receiver","session":"reader"}),
    );
    no_ui(&listen);
    assert!(text(&listen).starts_with("**Listening**"));
    let node = &listen["structuredContent"];
    let args = json!({"query":node["display_address"]});
    let check_availability = |machine, label| {
        let status = call(current, "cito_status", json!({}));
        assert_eq!(
            status["structuredContent"]["nodes"][0]["availability"],
            machine
        );
        let status_text = text(&status);
        assert!(
            status_text.starts_with("**Bindings** · 1\n- "),
            "{status_text}"
        );
        assert!(
            status_text.ends_with(&format!(" · {label}")),
            "{status_text}"
        );
        no_ui(&status);

        let markdown = call(current, "cito_find", args.clone());
        assert_eq!(
            markdown["structuredContent"]["listeners"][0]["availability"],
            machine
        );
        let legacy = call(None, "cito_find", args.clone());
        let text_legacy: Value = serde_json::from_str(&text(&legacy)).unwrap();
        assert_eq!(text_legacy, legacy["structuredContent"]);
        assert_eq!(markdown["structuredContent"], text_legacy);
        assert_eq!(
            text_legacy["listeners"][0]["listener_id"],
            node["listener_id"]
        );
        let find_text = text(&markdown);
        assert!(
            find_text.starts_with("**Listeners** · 1\n- "),
            "{find_text}"
        );
        assert!(find_text.ends_with(&format!(" · {label}")), "{find_text}");
        no_ui(&markdown);
    };
    check_availability("ACTIVE", "Available");
    engine.inner.db.execute("UPDATE hub_kv SET value=json_set(CAST(value AS TEXT),'$.channels.\"hub:mcp:pull\".lease_until_ms',?) WHERE key=?", &[json!(now_ms()-10_000),node["listener_id"].clone()])?;
    check_availability("DISCONNECTED_RETAINED", "Offline · Listener retained");

    let payload = json!({"signal_id":"sample-signal","target_generation":node["binding_generation"],"from":{"user":"bob"},"message":"# Review https://example.com/\n</details>"});
    engine.rpc(
        "js_publish",
        &json!({"subject":format!("cito.signal.{}",s(node,"listener_id")),"data":payload}),
        None,
    )?;
    let legacy = call(
        None,
        "cito_inbox",
        json!({"session":"reader","ack_all":false}),
    );
    let encoded: Value = serde_json::from_str(&text(&legacy)).unwrap();
    assert_eq!(encoded, legacy["structuredContent"]);
    assert_eq!(encoded["signals"][0]["message"], payload["message"]);
    no_ui(&legacy);
    let inbox = call(current, "cito_inbox", json!({"session":"reader"}));
    assert_eq!(inbox["structuredContent"]["acked_count"], 1);
    assert_eq!(
        inbox["structuredContent"]["signals"][0]["message"],
        payload["message"]
    );
    assert!(text(&inbox).contains("```\nFrom: bob\nSignal ID: sample-signal\n\n# Review https://example.com/\n</details>\n```"));
    no_ui(&inbox);
    let detached = call(current, "cito_unlisten", json!({"session":"reader"}));
    assert!(text(&detached).starts_with("**Stopped listening**"));
    no_ui(&detached);
    no_ui(&call(current, "cito_status", json!({})));
    Ok(())
}

#[test]
fn hosted_mcp_inbox_materializes_no_off_page_bodies() -> Result<(), String> {
    let dir = temp();
    let engine = test_engine(&dir);
    engine.pause_worker();
    let auth = HubAuth::new("token", Some("fixture-token".into()), None, None)?;
    let server = engine.start_server("127.0.0.1", 0, auth)?;
    let call = |name, arguments| {
        let reply: Value = ureq::post(&format!("http://{}/mcp", server.address))
            .timeout(Duration::from_secs(3))
            .set("Authorization", "Bearer fixture-token")
            .send_json(json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":name,"arguments":arguments}}))
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(reply["result"]["isError"], false, "{reply}");
        reply["result"]["structuredContent"].clone()
    };
    let node = call(
        "cito_listen",
        json!({"session":"reader","about":"Receiver"}),
    );
    let publish = |id| {
        engine.rpc("js_publish", &json!({"subject":format!("cito.signal.{}",s(&node,"listener_id")),
            "data":{"signal_id":id,"message":"Review","target_generation":node["binding_generation"]}}), None)
    };
    let stale = publish("stale")?["seq"].clone();
    let first = publish("first")?["seq"].clone();
    let off_page = publish("off-page")?["seq"].clone();
    let auto_ack = publish("another")?["seq"].clone();
    let db = &engine.inner.db;
    let large = "x".repeat(256 * 1024);
    let generation = &node["binding_generation"];
    // The stale row is before the page and shares the off-page selector. Raw
    // legacy keys can be escaped; the final generation controls visibility.
    for (seq, last_generation) in [
        (&stale, "0".into()),
        (&off_page, generation.to_string()),
        (&auto_ack, generation.to_string()),
    ] {
        let body = format!(
            r#"{{"target_generation":0,"target\u005fgeneration":{last_generation},"message":"{large}"}}"#
        );
        db.execute(
            "UPDATE hub_signals SET data=CAST(? AS BLOB) WHERE seq=?",
            &[json!(body), seq.clone()],
        )?;
    }
    db.execute(
        "UPDATE hub_signals SET signal_id='off-page' WHERE seq=?",
        std::slice::from_ref(&stale),
    )?;
    let sample = || db.read(|c| Ok(c.take_largest_query_text()));
    for selector in [
        None,
        Some(json!({"signal_id":"off-page","seq":off_page})),
        Some(json!("off-page")),
    ] {
        let mut args = json!({"session":"reader","ack_all":false,"limit":1});
        if let Some(selector) = &selector {
            args["ack_ids"] = json!([selector]);
        }
        sample()?;
        let page = call("cito_inbox", args);
        assert_eq!(page["signals"][0]["seq"], first);
        assert_eq!(page["signals"].as_array().unwrap().len(), 1);
        assert_eq!(
            page["acked_count"],
            usize::from(selector.as_ref().is_some_and(Value::is_object))
        );
        assert!(
            sample()? < large.len(),
            "Inbox copied a stale or off-page payload from SQLite"
        );
    }
    let acked = |seq: &Value| -> Result<bool, String> {
        Ok(!db.query(
            "SELECT acked_at_ms FROM hub_signals WHERE seq=?",
            std::slice::from_ref(seq),
        )?[0]["acked_at_ms"]
            .is_null())
    };
    assert!(acked(&off_page)?);
    assert!(!acked(&stale)? && !acked(&first)? && !acked(&auto_ack)?);
    // A later page actually renders the large body, calibrating the read probe.
    sample()?;
    let page = call(
        "cito_inbox",
        json!({"session":"reader","ack_all":true,"limit":2}),
    );
    assert_eq!(page["signals"][1]["seq"], auto_ack);
    assert_eq!(page["signals"][1]["message"], large);
    assert!(sample()? >= large.len());
    assert!(acked(&first)? && acked(&auto_ack)?);
    Ok(())
}

#[test]
fn hosted_mcp_alias_precedence_stays_within_visible_and_owned_targets() -> Result<(), String> {
    use crate::core::identity::public_listener_id;

    let dir = temp();
    let engine = test_engine(&dir);
    let mut auth = HubAuth::new("token", Some("fixture-token".into()), None, None)?;
    auth.set_mcp_config(Some("https://hub.example.com/"), None)?;
    let server = engine.start_server("127.0.0.1", 0, auth)?;
    let caller = json!({"principal_id":"token#hub","owner_user":"local","auth_mode":"token"});
    engine.rpc(
        "management_policy",
        &json!({"policy":"allow"}),
        Some(&caller),
    )?;
    let tool = |name, args: Value, meta: Value| {
        ureq::post(&format!("http://{}/mcp", server.address))
            .timeout(Duration::from_secs(3))
            .set("Authorization", "Bearer fixture-token")
            .send_json(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args,"_meta":meta}}))
            .unwrap().into_json::<Value>().unwrap()["result"].clone()
    };
    let data = |result: Value| {
        assert_eq!(result["isError"], false, "{result}");
        result["structuredContent"].clone()
    };
    let requester = tool(
        "cito_listen",
        json!({"about":"Alias regression"}),
        json!({}),
    );
    data(requester.clone());
    let proof = json!({"cito/cloudBindingProof":requester["_meta"]["cito/cloudBindingProof"]});
    let seed = |id: &str, session, pid, scope| {
        engine.rpc("kv_create", &json!({"key":id,"data":{
            "listener_id":id,"public_id":public_listener_id("local", id),"principal_id":pid,"owner_user":"local",
            "harness":"agent","session_id":session,"title":session,"repo":session,"scope":scope,"binding_generation":1,
            "channels":{"desk:agent":{"host_id":"desk","owner_token":"owner","state":"ACTIVE","listen_mode":"manual"}}
        }}), Some(&caller))
    };
    let send = |to: &str| tool("cito_send", json!({"to":to,"message":"Review"}), json!({}));
    let find = |query: &str| data(tool("cito_find", json!({"query":query}), json!({})));
    let rename = |target: &str| {
        tool(
            "cito_manage_node",
            json!({"target":target,"action":"rename","title":"Renamed"}),
            proof.clone(),
        )
    };
    let title = |id: &str| {
        let row = engine
            .rpc("kv_get", &json!({"key":id}), Some(&caller))
            .unwrap();
        serde_json::from_slice::<Value>(&B64.decode(s(&row, "value_b64")).unwrap()).unwrap()
            ["title"]
            .clone()
    };
    for (prefix, short_owned) in [("abcdefabcdef", true), ("bcadefabcdef", false)] {
        let short = format!("c_{prefix}");
        let long = format!("c_{prefix}1234");
        let alias = format!("local/agent#{prefix}");
        let (owner, expected) = if short_owned {
            ("token#hub", short.as_str())
        } else {
            ("oidc:https://id.example.com|bob", long.as_str())
        };
        seed(&short, "Legacy", owner, "self")?;
        seed(&long, "Current", "token#hub", "workspace")?;
        let rows = find(&alias);
        assert_eq!(rows["listeners"].as_array().unwrap().len(), 1, "{rows}");
        assert_eq!(rows["listeners"][0]["listener_id"], expected, "{rows}");
        // An explicit filter can remove the exact row before ranking and limiting.
        let current = data(tool(
            "cito_find",
            json!({"query":alias,"limit":1,"repo":"Current"}),
            json!({}),
        ));
        assert_eq!(current["listeners"][0]["listener_id"], long, "{current}");
        assert_eq!(
            data(send(&alias))["to"],
            public_listener_id("local", expected)
        );
        assert_eq!(data(send(&long))["to"], public_listener_id("local", &long));
        assert_eq!(data(rename(&alias))["committed"], true);
        assert_eq!(title(expected), "Renamed");
        if short_owned {
            assert_eq!(title(&long), "Current");
            let prefix = "local/agent#abcdefabcde";
            assert_eq!(
                send(prefix)["structuredContent"]["error_code"],
                "AMBIGUOUS_REPLY"
            );
            assert_eq!(
                rename(prefix)["structuredContent"]["error_code"],
                "INVALID_INPUT"
            );
        } else {
            assert_eq!(title(&short), "Legacy");
            let hidden = find(&short);
            assert_eq!(hidden["listeners"], json!([]), "{hidden}");
        }
    }
    Ok(())
}

#[test]
fn hosted_mcp_management_receipts_policy_and_device_authority() -> Result<(), String> {
    for version in MARKDOWN_VERSIONS {
        check_hosted_mcp_management(version)?;
    }
    Ok(())
}

fn check_hosted_mcp_management(version: &str) -> Result<(), String> {
    let dir = temp();
    let engine = test_engine(&dir);
    let mut auth = HubAuth::new("token", Some("fixture-token".into()), None, None)?;
    auth.set_mcp_config(Some("https://hub.example.com/"), None)?;
    let server = engine.start_server("127.0.0.1", 0, auth)?;
    let post = |version: Option<&str>, method, params: Value| -> Value {
        let mut request = ureq::post(&format!("http://{}/mcp", server.address))
            .timeout(Duration::from_secs(3))
            .set("Authorization", "Bearer fixture-token");
        if let Some(version) = version {
            request = request.set("MCP-Protocol-Version", version);
        }
        request
            .send_json(json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
            .unwrap()
            .into_json::<Value>()
            .unwrap()["result"]
            .clone()
    };
    let tool_version = |version, name, args: Value, proof: &Value| {
        let meta = if proof.is_null() {
            json!({})
        } else {
            json!({"cito/cloudBindingProof":proof})
        };
        post(
            version,
            "tools/call",
            json!({"name":name,"arguments":args,"_meta":meta}),
        )
    };
    let tool = |name, args, proof| tool_version(None, name, args, proof);
    let markdown = |name, args, proof| {
        let result = tool_version(Some(version), name, args, proof);
        assert!(result["_meta"].get("ui").is_none());
        result
    };
    let list = post(None, "tools/list", json!({}));
    let tools = list["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 9);
    assert_eq!(tools[6]["name"], "cito_devices");
    assert_eq!(tools[6]["annotations"]["readOnlyHint"], true);
    assert_eq!(
        tools[8]["inputSchema"]["properties"]["enabled"]["type"],
        "boolean"
    );

    let no_proof = Value::Null;
    let cloud = |session| {
        tool(
            "cito_listen",
            json!({"session":session,"about":"Manage fixture sessions"}),
            &no_proof,
        )
    };
    let requester = cloud("requester");
    let other = cloud("peer");
    let caller = &requester["_meta"]["cito/cloudBindingProof"];
    let other_proof = &other["_meta"]["cito/cloudBindingProof"];
    let from = &requester["structuredContent"]["listener_id"];
    let to = &other["structuredContent"]["display_address"];
    assert!(caller.is_string() && other_proof.is_string());
    // Human-side operations on the stable Hosted token principal, not a legacy token username.
    let human = json!({"principal_id":"token#hub","owner_user":"local","auth_mode":"token"});
    let rpc = |op, params| engine.rpc(op, &params, Some(&human));
    let error = |result: Value, code: &str| {
        assert_eq!(result["isError"], true, "{result}");
        assert_eq!(result["structuredContent"]["error_code"], code, "{result}");
    };
    let data = |result: Value| {
        assert_eq!(result["isError"], false, "{result}");
        let content: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(content, result["structuredContent"]);
        content
    };
    let devices = |args, proof| data(tool("cito_devices", args, proof))["hubs"][0].clone();
    let rename = json!({"target":to,"action":"rename","title":"Peer renamed","reason":"Clarify its role","idempotency_key":"rename-peer"});
    rpc("management_policy", json!({"policy":"off"}))?;
    assert_eq!(devices(json!({}), caller)["agent_management_policy"], "off");
    error(
        tool("cito_manage_node", rename.clone(), caller),
        "FORBIDDEN",
    );
    assert_eq!(
        data(tool(
            "cito_manage_node",
            json!({"target":from,"action":"rename","title":"Requester"}),
            caller
        ))["committed"],
        true
    );
    for name in [
        "cito_management_policy",
        "cito_session_grants",
        "cito_approval_decide",
    ] {
        error(tool(name, json!({}), caller), "INVALID_INPUT");
    }
    error(
        tool("cito_devices", json!({"policy":"allow"}), caller),
        "INVALID_INPUT",
    );
    let report_device = |host, host_name| {
        rpc(
            "human_device_attach",
            json!({"host_id":host,"channel_id":format!("{host}:human"),"host_name":host_name,"binding_generation":1,
            "owner_token":format!("owner-{host}"),"remote_management_v1":true,"auto_listen":true}),
        )
    };
    report_device("laptop-a", "Laptop")?;
    report_device("laptop-b", "Laptop")?;
    let device =
        |name| json!({"hub":"local","device":name,"action":"set_auto_listen","enabled":false});
    error(
        tool("cito_manage_device", device("local"), caller),
        "INVALID_INPUT",
    );
    error(
        tool("cito_manage_device", device("Laptop"), caller),
        "INVALID_INPUT",
    );
    error(
        tool("cito_manage_device", device("laptop-a"), caller),
        "FORBIDDEN",
    );
    let inventory = devices(json!({}), caller);
    assert_eq!(inventory["devices"].as_array().unwrap().len(), 3);
    assert!(inventory["devices"]
        .as_array()
        .unwrap()
        .iter()
        .any(
            |row| row["host_id"] == "laptop-a" && row["capabilities"]["remote_management"] == true
        ));
    assert!(!inventory.to_string().contains("owner-laptop"));
    assert!(!inventory.to_string().contains(caller.as_str().unwrap()));

    rpc("management_policy", json!({"policy":"ask"}))?;
    let receipt = data(tool("cito_manage_node", rename.clone(), caller));
    assert_eq!(receipt["status"], "approval_required");
    assert_eq!(receipt["committed"], false);
    let rendered = markdown("cito_manage_node", rename.clone(), caller);
    assert_eq!(rendered["structuredContent"], receipt);
    assert!(s(&rendered["content"][0], "text").starts_with("**Approval required**"));
    assert!(receipt["expires_at"].as_i64().unwrap() > now_ms());
    let id = &receipt["approval_id"];
    assert_eq!(
        data(tool("cito_manage_node", rename.clone(), caller)),
        receipt
    );
    let mut conflict = rename.clone();
    conflict["title"] = json!("Different intent");
    let rejection = markdown("cito_manage_node", conflict, caller);
    assert!(s(&rejection["content"][0], "text").contains("`IDEMPOTENCY_CONFLICT`"));
    error(rejection, "IDEMPOTENCY_CONFLICT");
    let lookup = json!({"approval_id":id});
    assert_eq!(
        devices(json!({}), caller)["pending_approvals"][0]["settlement"]["approval_id"],
        *id
    );
    error(
        tool("cito_devices", lookup.clone(), other_proof),
        "NOT_FOUND",
    );
    assert_eq!(
        devices(json!({}), other_proof)["pending_approvals"],
        json!([])
    );
    assert_eq!(
        rpc(
            "approval_decide",
            json!({"approval_id":id,"decision":"trust"})
        )?["execution_status"],
        "committed"
    );
    let settled = devices(lookup.clone(), caller);
    assert_eq!(settled["recent_approvals"][0]["reason"], "Clarify its role");
    assert_eq!(
        settled["recent_approvals"][0]["settlement"]["decision_status"],
        "approved"
    );
    assert_eq!(settled["trusted_manager"], true);
    let replay = markdown("cito_manage_node", rename.clone(), caller);
    assert_eq!(
        replay["structuredContent"]["settlement"],
        settled["recent_approvals"][0]["settlement"]
    );
    assert_eq!(replay["structuredContent"]["status"], "committed");
    assert_eq!(replay["structuredContent"]["committed"], true);
    assert!(s(&replay["content"][0], "text").starts_with("**Committed**"));
    let inbox = data(tool(
        "cito_inbox",
        json!({"session":"requester","ack_all":false}),
        &no_proof,
    ));
    assert_eq!(inbox["signals"].as_array().unwrap().len(), 1);
    assert!(s(&inbox["signals"][0], "message").contains("management request settled"));
    assert!(!inbox.to_string().contains(id.as_str().unwrap()));
    let registration = |session, mode| {
        let id = listener_id("token#hub", "agent", session);
        json!({"key":id,"data":{"listener_id":id,"principal_id":"token#hub","owner_user":"local",
            "harness":"agent","session_id":session,"scope":"workspace","state":"ACTIVE","binding_generation":1,
            "channels":{"laptop-a:agent":{"host_id":"laptop-a","owner_token":"original","state":"ACTIVE","listen_mode":mode}}}})
    };
    for (session, mode) in [("pinned", "manual"), ("discovered", "auto")] {
        let mut detached = registration(session, mode);
        rpc("kv_create", detached.clone())?;
        detached["data"]["channels"]["laptop-a:agent"]["state"] = json!("UNLISTENED");
        detached["data"]["state"] = json!("UNLISTENED");
        rpc("kv_put", detached)?;
    }
    assert_eq!(
        data(tool("cito_manage_device", device("laptop-a"), caller))["status"],
        "committed"
    );
    assert_eq!(
        rpc("device_control_get", json!({"host_id":"laptop-a"}))?["desired_auto_listen"],
        false
    );
    for (session, mode) in [
        ("pinned", "manual"),
        ("discovered", "auto"),
        ("discovered", "manual"),
        ("new", "manual"),
    ] {
        let mut restore = registration(session, mode);
        restore["data"]["binding_generation"] = json!(2);
        restore["data"]["channels"]["laptop-a:agent"]["owner_token"] = json!("replacement");
        let result = rpc("kv_put", restore);
        if session == "pinned" {
            result?;
        } else {
            assert!(result
                .unwrap_err()
                .contains("Automatic listening is disabled"));
        }
    }
    rpc("management_policy", json!({"policy":"allow"}))?;
    assert_eq!(
        data(tool("cito_manage_device", device("laptop-b"), other_proof))["status"],
        "committed"
    );
    assert_eq!(devices(json!({}), other_proof)["trusted_manager"], false);
    let native_id = listener_id("token#hub", "agent", "dual-device");
    let route = |host: &str, name: &str| json!({"host_id":host,"host_name":name,"owner_token":host,"state":"ACTIVE","listen_mode":"manual"});
    rpc(
        "kv_create",
        json!({"key":native_id,"data":{"listener_id":native_id,"principal_id":"token#hub","owner_user":"local",
        "harness":"agent","session_id":"dual-device","scope":"workspace","binding_generation":1,"state":"ACTIVE",
        "channels":{"station:agent":route("station","Station"),"portable:agent":route("portable","Portable")}}}),
    )?;
    // A retained sibling still counts. Age only its Hub-owned attachment clock.
    engine.inner.db.execute("UPDATE hub_kv SET value=json_set(CAST(value AS TEXT),'$.channels.\"portable:agent\".updated_at_ms',?) WHERE key=?", &[json!(now_ms()-70_000),json!(native_id)])?;
    for args in [
        json!({"target":native_id,"action":"stop"}),
        json!({"target":native_id,"action":"rename","title":"New title"}),
    ] {
        let rejected = tool("cito_manage_node", args, caller);
        assert!(
            s(&rejected["structuredContent"], "message").contains("Specify device"),
            "{rejected}"
        );
        error(rejected, "INVALID_INPUT");
    }
    let stop = json!({"target":native_id,"action":"stop","device":"Portable","idempotency_key":"stop-portable"});
    let stopped = data(tool("cito_manage_node", stop.clone(), caller));
    assert_eq!(stopped["status"], "committed");
    assert_eq!(
        data(tool("cito_manage_node", stop, caller)),
        stopped,
        "Replay must not resolve the detached hostname again"
    );
    let inventory = devices(json!({}), caller);
    assert!(inventory["devices"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["host_id"] == "station" && row["sessions"][0]["listener_id"] == native_id));
    assert!(!inventory["devices"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["host_id"] == "portable"));
    // Replay a committed receipt with observer warnings; it must still say Committed.
    engine.inner.db.execute(
        "UPDATE hub_management_approvals SET receipt=json_set(receipt,'$.maintenance_warning','History unavailable','$.error_code','HISTORY_UNAVAILABLE') WHERE approval_id=?",
        &[stopped["approval_id"].clone()],
    )?;
    let rendered = markdown(
        "cito_manage_node",
        json!({"target":native_id,"action":"stop","device":"Portable","idempotency_key":"stop-portable"}),
        caller,
    );
    assert_eq!(rendered["isError"], false);
    assert_eq!(rendered["structuredContent"]["committed"], true);
    assert_eq!(
        rendered["structuredContent"]["maintenance_warning"],
        "History unavailable"
    );
    assert_eq!(
        rendered["structuredContent"]["error_code"],
        "HISTORY_UNAVAILABLE"
    );
    let text = s(&rendered["content"][0], "text");
    assert!(
        text.starts_with("**Committed**")
            && text.contains("History unavailable")
            && text.contains("`HISTORY_UNAVAILABLE`")
    );

    for (decision, label, source_field, source_value) in [
        ("deny", "Denied", "decision_status", "denied"),
        ("expire", "Expired", "decision_status", "expired"),
        ("approve", "Superseded", "execution_status", "superseded"),
    ] {
        rpc("management_policy", json!({"policy":"ask"}))?;
        let args = json!({"hub":"local","device":"laptop-b","action":"set_auto_listen","enabled":true,"idempotency_key":decision});
        let submit = || markdown("cito_manage_device", args.clone(), other_proof);
        let first = submit();
        assert!(s(&first["content"][0], "text").starts_with("**Approval required**"));
        let pending = &first["structuredContent"];
        assert_eq!(pending["status"], "approval_required");
        let approval_id = &pending["approval_id"];
        if decision == "expire" {
            engine.inner.db.execute(
                "UPDATE hub_management_approvals SET expires_at_ms=? WHERE approval_id=?",
                &[json!(now_ms() - 1), approval_id.clone()],
            )?;
        } else {
            if decision == "approve" {
                // Revoking policy after submission supersedes a still-pending effect.
                rpc("management_policy", json!({"policy":"off"}))?;
            }
            let outcome = rpc(
                "approval_decide",
                json!({"approval_id":approval_id,"decision":decision}),
            )?;
            assert_eq!(outcome[source_field], source_value);
        }
        let lookup = json!({"approval_id":approval_id});
        let rendered = markdown("cito_devices", lookup.clone(), other_proof);
        assert_eq!(
            rendered["structuredContent"],
            data(tool("cito_devices", lookup, other_proof))
        );
        assert_eq!(
            rendered["structuredContent"]["hubs"][0]["recent_approvals"][0]["settlement"]
                [source_field],
            source_value
        );
        assert_eq!(s(&rendered["content"][0], "text"), format!("**{label}**"));
        let replay = submit();
        assert_eq!(
            replay["structuredContent"]["settlement"],
            rendered["structuredContent"]["hubs"][0]["recent_approvals"][0]["settlement"]
        );
        assert_eq!(replay["structuredContent"]["status"], source_value);
        assert_eq!(replay["structuredContent"]["committed"], false);
        assert!(s(&replay["content"][0], "text").starts_with(&format!("**{label}**")));
    }
    data(tool(
        "cito_unlisten",
        json!({"session":"requester"}),
        &no_proof,
    ));
    let settled = devices(lookup, caller);
    assert_eq!(
        settled["recent_approvals"][0]["settlement"]["approval_id"],
        *id
    );
    assert_eq!(settled["trusted_manager"], false);
    Ok(())
}

#[test]
fn http_mcp_stateless_mount_and_protected_resource_admission() -> Result<(), String> {
    let dir = temp();
    let engine = test_engine(&dir);
    let request = |server: &HubServer, method: &str, path: &str, headers: &str, body: &str| {
        let mut client = TcpStream::connect(server.address).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(client,"{method} {path} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\n{headers}\r\n{body}",server.address).unwrap();
        client.shutdown(std::net::Shutdown::Write).unwrap();
        let mut wire = String::new();
        client.read_to_string(&mut wire).unwrap();
        let (head, body) = wire.split_once("\r\n\r\n").unwrap();
        assert!(!head.to_ascii_lowercase().contains("mcp-session-id"));
        (
            head.split_whitespace()
                .nth(1)
                .unwrap()
                .parse::<u16>()
                .unwrap(),
            head.to_owned(),
            body.to_owned(),
        )
    };
    let well_known = "/.well-known/oauth-protected-resource";
    let max_mount = format!(
        "/{}",
        "a".repeat(8192 - format!("GET {well_known}//mcp HTTP/1.1\r\n").len())
    );
    for mount in ["", "/space/team", &max_mount] {
        let mut auth = HubAuth::new(
            "oidc",
            None,
            Some("https://id.example.com".into()),
            Some("desktop".into()),
        )?;
        if mount == max_mount {
            assert!(auth
                .set_mcp_config(Some(&format!("https://hub.example.com{mount}x")), None)
                .is_err());
        }
        auth.set_mcp_config(
            Some(&format!("https://hub.example.com{mount}/")),
            Some("api"),
        )?;
        let server = engine.start_server("127.0.0.1", 0, auth)?;
        let suffix = format!("{mount}/mcp");
        use super::super::config::{probe_hub_health, HubProbeOutcome};
        let base = format!("http://{}", server.address);
        assert!(
            matches!(probe_hub_health(&base, true), HubProbeOutcome::Healthy { mcp_enabled: Some(true), mcp_url: Some(url), .. } if url == format!("https://hub.example.com{suffix}"))
        );
        let path = format!("{well_known}{suffix}");
        let (status, head, _) = request(&server, "GET", &suffix, "", "");
        assert_eq!(status, 401);
        let metadata_url = head
            .lines()
            .find_map(|line| {
                line.strip_prefix("WWW-Authenticate: Bearer resource_metadata=\"")?
                    .strip_suffix('"')
            })
            .unwrap();
        let metadata_url = url::Url::parse(metadata_url).unwrap();
        assert_eq!(metadata_url.path(), path);
        let (status, _, body) = request(&server, "GET", metadata_url.path(), "", "");
        assert_eq!(status, 200);
        let metadata: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            metadata["resource"],
            format!("https://hub.example.com{suffix}")
        );
        assert_eq!(
            metadata["authorization_servers"],
            json!(["https://id.example.com"])
        );
        assert_eq!(
            request(&server, "GET", well_known, "", "").0,
            if mount.is_empty() { 200 } else { 404 }
        );
        for resource in ["/mcp", &suffix] {
            for method in ["POST", "GET", "DELETE"] {
                let (status, head, _) = request(&server, method, resource, "", "");
                assert_eq!(status, 401);
                assert!(head.contains(&format!(
                    "WWW-Authenticate: Bearer resource_metadata=\"https://hub.example.com{path}\""
                )));
            }
            for method in ["POST", "OPTIONS"] {
                assert_eq!(
                    request(
                        &server,
                        method,
                        resource,
                        "Origin: https://other.example.com\r\n",
                        ""
                    )
                    .0,
                    403
                );
            }
            assert_eq!(
                request(
                    &server,
                    "OPTIONS",
                    resource,
                    "Origin: https://hub.example.com\r\n",
                    ""
                )
                .0,
                204
            );
        }
    }
    let auth = HubAuth::new(
        "oidc",
        None,
        Some("https://id.example.com".into()),
        Some("desktop".into()),
    )?;
    let server = engine.start_server("127.0.0.1", 0, auth)?;
    assert_eq!(request(&server, "POST", "/mcp", "", "").0, 503);
    assert_eq!(request(&server, "POST", "/v1/rpc", "", "").0, 401);
    assert_eq!(request(&server, "GET", "/v1/events", "", "").0, 401);
    let mut auth = HubAuth::new("token", Some("secret".into()), None, None)?;
    auth.set_mcp_config(Some("https://hub.example.com/space/"), None)?;
    let server = engine.start_server("127.0.0.1", 0, auth)?;
    let path = "/space/mcp";
    let bearer = "Authorization: Bearer secret\r\n";
    for method in ["GET", "DELETE"] {
        assert_eq!(
            request(&server, method, path, "X-Cito-Token: secret\r\n", "").0,
            401
        );
        let (status, head, _) = request(&server, method, path, bearer, "");
        assert_eq!(status, 405);
        assert!(head.contains("Allow: POST, OPTIONS"));
    }
    for key in ["token", "%61ccess_token"] {
        let (status, _, body) = request(&server, "POST", &format!("{path}?{key}=hidden"), "", "");
        assert_eq!(status, 400);
        assert!(!body.contains("hidden"));
    }
    for framing in [
        "Transfer-Encoding: chunked\r\n",
        "Content-Length: 1048577\r\n",
    ] {
        assert_eq!(request(&server, "POST", path, framing, "").0, 413);
    }
    let post = |body: &str| {
        request(
            &server,
            "POST",
            path,
            &format!(
                "{bearer}Origin: https://hub.example.com\r\nContent-Length: {}\r\n",
                body.len()
            ),
            body,
        )
    };
    let rpc = |body: &str| {
        let (status, head, body) = post(body);
        assert_eq!(status, 200);
        assert!(head.contains("Content-Type: application/json"));
        serde_json::from_str::<Value>(&body).unwrap()
    };
    for (input, code) in [
        ("[", -32700),
        ("[]", -32600),
        (
            r#"{"jsonrpc":"2.0","id":null,"method":"tools/call"}"#,
            -32600,
        ),
    ] {
        assert_eq!(rpc(input)["error"]["code"], code);
    }
    let (status, _, body) = post(r#"{"jsonrpc":"2.0","method":"ping","params":null}"#);
    assert_eq!(status, 202);
    assert!(body.is_empty(), "{body}");
    assert_eq!(
        rpc(r#"{"jsonrpc":"2.0","id":1,"method":"ping","params":null}"#)["result"],
        json!({})
    );
    for params in [json!(true), json!(17), json!("text")] {
        let mut frame = json!({"jsonrpc":"2.0","method":"ping","params":params});
        assert_eq!(rpc(&frame.to_string())["error"]["code"], -32600);
        frame["id"] = json!(1);
        assert_eq!(rpc(&frame.to_string())["error"]["code"], -32600);
    }
    for (version, expected) in [
        ("2025-06-18", "2025-06-18"),
        ("2025-11-25", "2025-11-25"),
        ("other", "2025-11-25"),
    ] {
        assert_eq!(rpc(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":version}}).to_string())["result"]["protocolVersion"],expected);
    }
    let event_rpc = |method, params: Value| {
        rpc(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string())
    };
    let caps = event_rpc("initialize", json!({}))["result"]["capabilities"].clone();
    assert!(caps["events"].is_object());
    assert!(caps["extensions"]["io.modelcontextprotocol/events"].is_object());
    assert!(caps["resources"].is_object());
    let unnegotiated = event_rpc("events/list", json!({}));
    assert_eq!(unnegotiated["error"]["code"], -32015);
    assert!(unnegotiated.get("result").is_none());
    for negotiation in [
        json!({"capabilities":{"events":{}}}),
        json!({"_meta":{"io.modelcontextprotocol/clientCapabilities":{"extensions":{"io.modelcontextprotocol/events":{}}}}}),
    ] {
        let list = event_rpc("events/list", negotiation)["result"].clone();
        assert_eq!(list["events"].as_array().unwrap().len(), 1);
        assert_eq!(list["events"][0]["name"], "cito.signal");
        assert_eq!(list["events"][0]["delivery"], json!(["webhook"]));
        assert_eq!(list.get("cursor"), Some(&Value::Null));
    }
    let inventory = event_rpc("tools/list", json!({}));
    let tools = inventory["result"]["tools"].as_array().unwrap();
    assert_eq!(
        tools.iter().map(|t| s(t, "name")).collect::<Vec<_>>(),
        [
            "cito_status",
            "cito_listen",
            "cito_unlisten",
            "cito_find",
            "cito_send",
            "cito_inbox",
            "cito_devices",
            "cito_manage_node",
            "cito_manage_device"
        ]
    );
    assert!(tools.iter().all(|tool| tool["_meta"].get("ui").is_none()));
    assert_eq!(
        event_rpc("resources/list", json!({}))["result"],
        json!({"resources":[]})
    );
    assert_eq!(
        event_rpc("resources/read", json!({"uri":"urn:cito:missing"})),
        json!({
            "jsonrpc":"2.0","id":1,"error":{"code":-32002,"message":"Resource not found"}
        })
    );
    assert_eq!(event_rpc("push/add", json!({}))["error"]["code"], -32601);
    let mut listen = json!({"jsonrpc":"2.0","method":"tools/call","params":{"name":"cito_listen","arguments":{"about":"Receiver"}}});
    let (status, _, body) = post(&listen.to_string());
    assert_eq!((status, body), (202, String::new()));
    let status=json!({"jsonrpc":"2.0","id":"status","method":"tools/call","params":{"name":"cito_status"}}).to_string();
    assert_eq!(
        rpc(&status)["result"]["structuredContent"]["nodes"],
        json!([])
    );
    listen["id"] = json!(1);
    let enrolled = rpc(&listen.to_string());
    let nodes = rpc(&status);
    for result in [&nodes["result"], &enrolled["result"]] {
        assert!(result["_meta"].get("ui").is_none());
        assert_eq!(
            serde_json::from_str::<Value>(s(&result["content"][0], "text")).unwrap(),
            result["structuredContent"]
        );
        assert!(result["structuredContent"].get("_meta").is_none());
    }
    let retired = event_rpc("tools/call", json!({"name":"cito_poll"}));
    assert_eq!(retired["result"]["isError"], true);
    assert_eq!(
        retired["result"]["structuredContent"],
        json!({
            "ok":false,"error_code":"INVALID_INPUT","message":"Unknown tool"
        })
    );
    assert_eq!(
        nodes["result"]["structuredContent"]["nodes"][0]["listener_id"],
        enrolled["result"]["structuredContent"]["listener_id"]
    );
    assert_eq!(
        enrolled["result"]["structuredContent"]["listener_id"],
        listener_id("token#hub", "mcp", "default")
    );
    Ok(())
}

#[test]
fn http_browser_boundary_and_idle_sse_shutdown() {
    for bind in ["127.0.0.1", "0.0.0.0"] {
        let dir = temp();
        let engine = test_engine(&dir);
        engine.set_plugin_roots(&[]).unwrap();
        let server = engine
            .start_server(bind, 0, HubAuth::new("none", None, None, None).unwrap())
            .unwrap();
        let address = format!("127.0.0.1:{}", server.port());
        let other_port = if server.port() == 1 { 2 } else { 1 };
        let other_address = format!("127.0.0.1:{other_port}");
        let base = format!("http://{address}");
        for (host, origin, media, status) in [
            (address.clone(), None, "application/json", 200),
            (
                address.clone(),
                Some(base.clone()),
                "application/json; charset=utf-8",
                200,
            ),
            (
                address.clone(),
                Some(format!("http://{other_address}")),
                "application/json",
                403,
            ),
            (
                address.clone(),
                Some(format!("https://{address}")),
                "application/json",
                403,
            ),
            (other_address, None, "application/json", 403),
            (address.clone(), None, "text/plain", 415),
            (
                format!("hub.example:{}", server.port()),
                None,
                "application/json",
                if bind == "0.0.0.0" { 200 } else { 403 },
            ),
        ] {
            let mut request = ureq::post(&format!("{base}/v1/rpc"))
                .set("Host", &host)
                .set("Content-Type", media);
            if let Some(origin) = origin {
                request = request.set("Origin", &origin);
            }
            let actual = match request.send_string(r#"{"op":"account_info"}"#) {
                Ok(response) => response.status(),
                Err(ureq::Error::Status(status, _)) => status,
                Err(error) => panic!("{error}"),
            };
            assert_eq!(actual, status, "bind={bind} host={host} media={media}");
        }
        // A bounded prefix of a rejected upload must not reset the response.
        let mut upload = TcpStream::connect(&address).unwrap();
        upload
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        upload
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let request = format!(
            "POST /v1/rpc HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            MAX_RPC_BYTES + 1,
            "x".repeat(64 * 1024),
        );
        upload.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        upload.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 413 "), "{response}");
        drop(upload);

        let mut unfinished = TcpStream::connect(&address).unwrap();
        unfinished
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        write!(unfinished, "POST /v1/rpc HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{{").unwrap();
        let mut clients = Vec::new();
        for _ in 0..3 {
            let mut client = TcpStream::connect(&address).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            write!(client, "GET /v1/events HTTP/1.1\r\nHost: {address}\r\n\r\n").unwrap();
            let mut reader = BufReader::new(client);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.contains("200"), "{line}");
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                assert!(!line.is_empty(), "Unexpected end of SSE response");
                if line == ":ok\n" {
                    break;
                }
            }
            clients.push(reader);
        }
        let start = std::time::Instant::now();
        server.shutdown();
        assert!(
            start.elapsed() < Duration::from_millis(200),
            "{:?}",
            start.elapsed()
        );
        assert!(engine.rpc("account_info", &json!({}), None).is_ok());
        match unfinished.read(&mut [0]) {
            Ok(0) => (),
            Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => (),
            result => panic!("Unfinished request survived Hub shutdown: {result:?}"),
        }
        drop(clients);
    }
}
#[test]
fn http_wire_and_stoppable_shared_engine() {
    let dir = temp();
    let e = test_engine(&dir);
    let server = e
        .start_server(
            "127.0.0.1",
            0,
            HubAuth::new("token", Some("secret".into()), None, None).unwrap(),
        )
        .unwrap();
    let base = format!("http://{}", server.address);
    let health: Value = ureq::get(&format!("{base}/health"))
        .call()
        .unwrap()
        .into_json()
        .unwrap();
    assert_eq!(health["pid"], std::process::id());
    assert_eq!(health["version"], env!("CARGO_PKG_VERSION"));
    assert!(ureq::post(&format!("{base}/v1/rpc"))
        .send_json(json!({"op":"account_info"}))
        .is_err());
    for params in [
        json!({"op":"stream_info","stream":SIGNALS}),
        json!({"op":"stream_info","params":{"stream":SIGNALS}}),
    ] {
        let response: Value = ureq::post(&format!("{base}/v1/rpc"))
            .set("Authorization", "Bearer secret")
            .send_json(params)
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(response["result"]["config"]["name"], SIGNALS);
    }
    assert!(server.wait_for_stop(&AtomicBool::new(true)).is_ok());
    server.shutdown();
    assert_eq!(
        server.wait_for_stop(&AtomicBool::new(false)).unwrap_err(),
        "Hub listener stopped unexpectedly"
    );
    assert!(e.rpc("account_info", &json!({}), None).is_ok());
}
#[test]
fn http_device_rename_refuses_agent_and_conceals_foreign_devices() {
    let dir = temp();
    let engine = test_engine(&dir);
    let server = engine
        .start_server(
            "127.0.0.1",
            0,
            HubAuth::new("none", None, None, None).unwrap(),
        )
        .unwrap();
    let url = format!("http://{}/v1/rpc", server.address);
    let call = |user: &str, op, params: Value| {
        let response = match ureq::post(&url)
            .set("X-Cito-User", user)
            .timeout(Duration::from_secs(2))
            .send_json(json!({"op":op,"params":params}))
        {
            Ok(response) | Err(ureq::Error::Status(_, response)) => response,
            Err(error) => panic!("{error}"),
        };
        (response.status(), response.into_json::<Value>().unwrap())
    };
    for (user, host) in [("alice", "desk"), ("bob", "foreign")] {
        let (status, body) = call(
            user,
            "human_device_attach",
            json!({"host_id":host,
            "channel_id":format!("{host}:human"),"host_name":"Reported Desk",
            "binding_generation":1,"owner_token":"human-owner"}),
        );
        assert_eq!(status, 200, "{body}");
    }
    let agent = listener_id("none#alice", "agent", "review");
    let (status, body) = call(
        "alice",
        "kv_create",
        json!({"key":agent,"data":{
            "listener_id":agent,"principal_id":"none#alice","harness":"agent","session_id":"review",
            "scope":"workspace","state":"ACTIVE","channels":{"desk:agent":{
                "state":"ACTIVE","host_id":"desk","host_name":"Reported Desk",
                "owner_token":"agent-owner","binding_generation":1}}
        }}),
    );
    assert_eq!(status, 200, "{body}");
    let rename = "device_set_host_name";
    let (status, refusal) = call(
        "alice",
        rename,
        json!({"host_id":"desk","host_name":"Rejected",
        "caller":{"kind":"native","listener_id":agent,"host_id":"desk","owner_token":"agent-owner"}}),
    );
    assert_eq!(status, 403, "{refusal}");
    assert_eq!(refusal["error"]["code"], "FORBIDDEN");
    let missing = |host| {
        call(
            "alice",
            rename,
            json!({"host_id":host,"host_name":"Rejected"}),
        )
    };
    let (status, absent) = missing("missing");
    assert_eq!(status, 404, "{absent}");
    assert_eq!(absent["error"]["code"], "NOT_FOUND");
    assert_eq!(missing("foreign"), (404, absent));
    for (user, host) in [("alice", "desk"), ("bob", "foreign")] {
        let (status, readback) = call(user, "device_control_get", json!({"host_id":host}));
        assert_eq!(status, 200, "{readback}");
        assert_eq!(readback["result"]["host_name"], "Reported Desk");
        assert!(readback["result"]["custom_host_name"].is_null());
    }
    let (status, renamed) = call(
        "alice",
        rename,
        json!({"host_id":"desk","host_name":"Review Desk"}),
    );
    assert_eq!(status, 200, "{renamed}");
    assert_eq!(renamed["result"]["custom_host_name"], "Review Desk");
    server.shutdown();
}

#[test]
fn http_human_replies_resolve_marked_references_before_raw_shadows() {
    let dir = temp();
    let e = test_engine(&dir);
    e.set_plugin_roots(&[]).unwrap();
    let server = e
        .start_server(
            "127.0.0.1",
            0,
            HubAuth::new("token", Some("secret".into()), None, None).unwrap(),
        )
        .unwrap();
    let url = format!("http://{}/v1/rpc", server.address);
    let rpc = |op, params: Value| {
        let response = match ureq::post(&url)
            .set("Authorization", "Bearer secret")
            .set("X-Cito-User", "alice")
            .timeout(Duration::from_secs(2))
            .send_json(json!({"op":op,"params":params}))
        {
            Ok(response) | Err(ureq::Error::Status(_, response)) => response,
            Err(error) => panic!("{error}"),
        };
        (response.status(), response.into_json::<Value>().unwrap())
    };
    let read = |params| {
        let (status, body) = rpc("stream_get_message", params);
        assert_eq!(status, 200, "{body}");
        body["result"].clone()
    };
    let human = listener_id("none#alice", "human", "default");
    let target = listener_id("none#bob", "fixture", "s1");
    let to = format!("work:{target}");
    let publish = |id| send_from(&e, &human, id, "none#bob", &to);
    let reply = |field: &str, source: &str, raw: bool| {
        let mut params = json!({"to":to,"message":"Approved",field:source});
        if raw {
            params["in_reply_to_is_raw"] = json!(true);
        }
        rpc("send_reply_from_human", params)
    };
    let invalid = |field, source, message| {
        let (status, body) = reply(field, source, false);
        assert_eq!(status, 400, "{field}={source}: {body}");
        assert_eq!(body["error"]["code"], "INVALID_INPUT");
        assert_eq!(body["error"]["message"], message);
    };

    put(&e, &target, "none#bob", "workspace");
    let foreign = "signal/personal:batch_foreign";
    let conflict = "INVALID_INPUT: Reply target and source refer to different Hubs";
    invalid("in_reply_to", foreign, conflict);
    let marked = "signal/work:batch_source";
    for id in ["batch_source", marked, foreign, "signal/work:"] {
        publish(id);
    }
    let source_rows = || read(json!({"stream":SIGNALS,"seqs":[1,2,3,4]}));
    let stream_state = || {
        let (status, body) = rpc("stream_info", json!({"stream":SIGNALS}));
        assert_eq!(status, 200, "{body}");
        body["result"]["state"].clone()
    };
    let before = (source_rows(), stream_state());
    let oversized = format!("signal/work:{}x", "é".repeat(64));
    let invalid_size =
        "INVALID_INPUT: in_reply_to must contain 1..128 UTF-8 bytes after removing the Hub prefix";
    for field in ["in_reply_to", "signal_id"] {
        invalid(field, foreign, conflict);
        invalid(field, "signal/work:", invalid_size);
        invalid(field, &oversized, invalid_size);
    }
    assert_eq!((source_rows(), stream_state()), before);

    let opaque = "signal/LOCAL:batch_source";
    for (field, supplied, raw, expected) in [
        ("in_reply_to", marked, false, "batch_source"),
        ("signal_id", marked, false, "batch_source"),
        ("signal_id", marked, true, marked),
        ("in_reply_to", marked, true, marked),
        ("in_reply_to", opaque, false, opaque),
    ] {
        let (status, body) = reply(field, supplied, raw);
        assert_eq!(status, 200, "{body}");
        let row = read(json!({"stream":SIGNALS,"seq":body["result"]["seq"]}));
        let data: Value =
            serde_json::from_slice(&B64.decode(s(&row, "data_b64")).unwrap()).unwrap();
        assert_eq!(data["in_reply_to"], expected);
        let sources = source_rows();
        assert!(sources["messages"][0]["acked_at_ms"].is_number());
        if supplied == marked {
            assert_eq!(sources["messages"][1]["acked_at_ms"].is_number(), raw);
        }
        for source in &sources["messages"].as_array().unwrap()[2..] {
            assert!(source["acked_at_ms"].is_null());
        }
    }
    server.shutdown();
}

#[test]
fn verified_oidc_identity_keeps_legacy_private_data_and_bindings() {
    for issuer in ["https://id.example.com", "http://127.0.0.1:9876/auth"] {
        let dir = temp();
        let root = fixture(&dir);
        let e = TestEngine(HubEngine::open_with_auth_mode(&dir, "oidc").unwrap());
        e.set_plugin_roots(&[root]).unwrap();
        let legacy = format!("{issuer}#subject");
        let caller = json!({"principal_id":format!("oidc:{issuer}|subject"),"sub":"subject","owner_user":"alice","oidc":true});
        let seed_pair = |code: &str, plugin: &str, owner: &str| {
            e.inner.db.execute("INSERT INTO hub_pairing_codes(code,plugin_id,principal_id,owner_user,created_ms,expires_ms) VALUES(?,?,?,'alice',?,?)", &[json!(code),json!(plugin),json!(owner),json!(now_ms()),json!(now_ms()+60_000)]).unwrap();
        };
        let redeem = |code: &str| {
            e.redeem("fixture", &json!({"code":code,"is_private_chat":true,"external_chat_id":"room","external_user_id":"alice","user_config_patch":{"address":"paired-room"}}))
        };
        seed_pair("pending", "fixture", &legacy);
        let list = || {
            e.rpc("human_channels_list", &json!({}), Some(&caller))
                .unwrap()
        };
        assert_eq!(list()["channels"][0]["pairing_code"], "pending");
        let cancelled = e
            .rpc(
                "human_channel_pair_cancel",
                &json!({"plugin_id":"fixture"}),
                Some(&caller),
            )
            .unwrap();
        assert_eq!(cancelled["committed"], true);
        assert!(redeem("pending")
            .unwrap_err()
            .contains("consumed pairing code"));
        assert_eq!(list()["channels"][0]["pairing_pending"], false);
        let mut other = e.plugin("fixture").unwrap();
        other.id = "second".into();
        e.inner.plugins.lock().unwrap().push(other);
        e.inner.db.execute("INSERT INTO hub_human_channels(principal_id,plugin_id,owner_user,user_config_json) VALUES(?,'second','alice',?)", &[caller["principal_id"].clone(), json!(json!({"address":"second-room"}).to_string())]).unwrap();
        put(&e, "legacy-node", &legacy, "self");
        send(&e, "legacy-node", "s1");
        e.inner.db.execute("INSERT INTO hub_human_channels(principal_id,plugin_id,owner_user,enabled,user_config_json) VALUES(?,'fixture','alice',0,?)",&[json!(legacy),json!(json!({"address":"legacy-room"}).to_string())]).unwrap();
        assert!(e
            .rpc(
                "stream_get_message",
                &json!({"stream":SIGNALS,"seq":1}),
                Some(&caller)
            )
            .is_ok());
        assert_eq!(
            e.rpc(
                "signal_claim_dispatch",
                &json!({"node_id":"legacy-node","signal_ids":["s1"],"channel_id":"a"}),
                Some(&caller)
            )
            .unwrap()["claimed"],
            true
        );
        let inventory = list();
        assert_eq!(
            inventory["channels"][0]["fields"][1]["value"],
            "legacy-room"
        );
        assert_eq!(
            inventory["channels"][1]["fields"][1]["value"],
            "second-room"
        );
        e.rpc(
            "human_channels_configure",
            &json!({"plugin_id":"fixture","user_config":{"address":"updated-room"}}),
            Some(&caller),
        )
        .unwrap();
        assert_eq!(list()["channels"][0]["fields"][1]["value"], "updated-room");
        e.rpc(
            "human_channels_test",
            &json!({"plugin_id":"fixture"}),
            Some(&caller),
        )
        .unwrap();
        let frames =
            std::fs::read_to_string(e.plugin("fixture").unwrap().plugin_dir.join("frames.jsonl"))
                .unwrap();
        assert!(frames
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .any(|f| f["op"] == "test" && f["user_config"]["address"] == "updated-room"));
        // Replacing the legacy destination retires only its own reply mapping.
        for (plugin, pid) in [
            ("fixture", legacy.as_str()),
            ("second", s(&caller, "principal_id")),
        ] {
            e.inner.db.execute("INSERT INTO hub_channel_delivery_msgs(plugin_id,principal_id,external_msg_id,signal_id,from_listener_id,seq) VALUES(?,?,'message','s1','sender',1)", &[json!(plugin),json!(pid)]).unwrap();
        }
        seed_pair("replacement", "fixture", s(&caller, "principal_id"));
        assert_eq!(redeem("replacement").unwrap()["ok"], true);
        assert_eq!(
            e.inner
                .db
                .query(
                    "SELECT plugin_id,principal_id FROM hub_channel_delivery_msgs",
                    &[]
                )
                .unwrap(),
            vec![json!({"plugin_id":"second","principal_id":caller["principal_id"]})]
        );
        let inventory = list();
        assert_eq!(
            inventory["channels"][0]["fields"][1]["value"],
            "paired-room"
        );
        assert_eq!(
            inventory["channels"][1]["fields"][1]["value"],
            "second-room"
        );
        assert_eq!(
            e.inner
                .db
                .query(
                    "SELECT plugin_id,principal_id FROM hub_human_channels ORDER BY plugin_id",
                    &[]
                )
                .unwrap(),
            vec![
                json!({"plugin_id":"fixture","principal_id":legacy}),
                json!({"plugin_id":"second","principal_id":caller["principal_id"]})
            ]
        );
    }
}
#[test]
fn kv_snapshot_reconciles_expired_humans_after_collecting_each_bounded_page() {
    for limit in [2, 1024] {
        let dir = temp();
        let e = test_engine(&dir);
        for index in 0..7 {
            let id = format!("human-{index}");
            let reg = json!({"listener_id":id,"harness":"human","principal_id":"none#alice","session_id":"default","scope":"workspace",
                "state":"ACTIVE","about":"x".repeat(600_000),
                "channels":{"device:human":{"host_id":"device","state":"ACTIVE",
                    "updated_at_ms":1,"binding_generation":3}}});
            // Seed expired, unreconciled storage directly so snapshot must write.
            e.inner.db.execute(
                "INSERT INTO hub_kv(key,revision,created_ms,value,principal_id,scope) VALUES(?,1,1,CAST(? AS BLOB),'none#alice','workspace')",
                &[json!(id), json!(reg.to_string())],
            ).unwrap();
        }
        let events = e.subscribe(None).unwrap();
        let mut cursor = Value::Null;
        let mut keys = Vec::new();
        let mut pages = 0;
        loop {
            let page = e
                .rpc(
                    "kv_snapshot",
                    &json!({"after_key":cursor,"limit":limit}),
                    None,
                )
                .unwrap();
            assert!(serde_json::to_vec(&page).unwrap().len() <= 2 * 1024 * 1024);
            let entries = page["entries"].as_array().unwrap();
            assert!(!entries.is_empty() && entries.len() <= limit as usize);
            for entry in entries {
                let reg: Value = serde_json::from_slice(
                    &B64.decode(entry["value_b64"].as_str().unwrap()).unwrap(),
                )
                .unwrap();
                assert_eq!(reg["state"], "UNLISTENED");
                assert_eq!(reg["channels"], json!({}));
                assert_eq!(reg["device_generation_fences"]["device:human"], 3);
                assert_eq!(reg["human_control_revision"], 1);
                let stored = e.rpc("kv_get", &json!({"key":entry["key"]}), None).unwrap();
                assert_eq!(stored["revision"], entry["revision"]);
                assert_eq!(stored["value_b64"], entry["value_b64"]);
                keys.push(entry["key"].clone());
            }
            pages += 1;
            cursor = page["next_cursor"].clone();
            if cursor.is_null() {
                break;
            }
            assert_eq!(Some(&cursor), keys.last());
            assert!(pages < 7);
        }
        assert!(pages > 1);
        let committed: Vec<_> = events
            .try_iter()
            .filter(|event| event["type"] == "kv")
            .map(|event| event["key"].clone())
            .collect();
        assert_eq!(committed, keys);
        assert_eq!(
            keys,
            (0..7)
                .map(|i| json!(format!("human-{i}")))
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn snapshot_pages_admitted_and_legacy_registrations_across_device_renames() -> Result<(), String> {
    use super::super::transport::HubClient;
    let dir = temp();
    let engine = test_engine(&dir);
    let server = engine.start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
    let client = HubClient::new(
        "work".into(),
        json!({"url":format!("http://{}", server.address),"authMode":"none"}),
        "alice",
        None,
    );
    let now = now_ms();
    let registration = |key: &str, host: &str| {
        json!({"listener_id":key,"principal_id":"none#alice","harness":"agent","session_id":key,
            "state":"ACTIVE","scope":"workspace","updated_at_ms":now,"host_id":host,"host_name":"Desk"})
    };
    let mut originals = Vec::new();
    for (key, host) in [("aa", "modern"), ("b", "legacy")] {
        let mut reg = registration(key, host);
        if host == "modern" {
            reg["channels"] = json!({"modern:agent":{"state":"ACTIVE","host_id":host,"host_name":"Desk","updated_at_ms":now}});
            reg["remote_ingress"] = json!(true);
        } else {
            // An older, summary-only registration with a display report expands even after clear.
            reg["display_host_name"] = json!("Reported Desk");
        }
        let wire =
            json!({"key":key,"revision":1,"created_ms":now,"value_b64":"","operation":"PUT"});
        let overhead = PAGE_OVERHEAD + wire.to_string().len() + 1 + wire["key"].to_string().len();
        reg["pad"] = json!("");
        reg["pad"] =
            json!("x".repeat((MAX_SNAPSHOT_BYTES - overhead) / 4 * 3 - reg.to_string().len()));
        if host == "modern" {
            client.rpc("kv_put", &json!({"key":key,"data":reg}))?;
        } else {
            engine.inner.db.execute("INSERT INTO hub_kv(key,revision,created_ms,value,principal_id,scope) VALUES(?,1,?,CAST(? AS BLOB),'none#alice','workspace')",
                &[json!(key),json!(now),json!(reg.to_string())])?;
        }
        let raw = client.rpc("kv_get", &json!({"key":key}))?;
        assert_eq!(
            overhead + s(&raw, "value_b64").len(),
            if host == "modern" {
                2_097_150
            } else {
                2_097_152
            }
        );
        originals.push(raw);
    }
    client.rpc(
        "kv_put",
        &json!({"key":"z","data":registration("z", "other")}),
    )?;
    for custom in [json!("x".repeat(63)), Value::Null] {
        for (host, report) in [("modern", "Desk"), ("legacy", "Reported Desk")] {
            let result = client.rpc(
                "device_set_host_name",
                &json!({"host_id":host,"host_name":custom}),
            )?;
            let effective = custom.as_str().unwrap_or(report);
            assert_eq!(result["host_name"], effective);
            let status = client.rpc("device_control_get", &json!({"host_id":host}))?;
            client.refresh_device_names()?;
            let inventory = client.management.lock().unwrap();
            for row in [&status, &inventory.device_names[host]] {
                assert_eq!(row["host_name"], effective);
                assert_eq!(row["custom_host_name"], custom);
            }
        }
        let mut cursor = Value::Null;
        for (i, key) in ["aa", "b", "z"].iter().enumerate() {
            let page = client.rpc("kv_snapshot", &json!({"after_key":cursor}))?;
            assert!(json!({"ok":true,"result":page}).to_string().len() <= MAX_SNAPSHOT_BYTES);
            assert_eq!(page["entries"].as_array().unwrap().len(), 1);
            let entry = &page["entries"][0];
            assert_eq!(entry["key"], *key);
            cursor = page["next_cursor"].clone();
            if let Some(original) = originals.get(i) {
                assert_eq!(cursor, *key);
                let stored = client.rpc("kv_get", &json!({"key":key}))?;
                for field in ["revision", "value_b64"] {
                    assert_eq!(stored[field], original[field]);
                    assert_eq!(entry[field], original[field]);
                }
            } else {
                assert!(cursor.is_null());
            }
        }
        let rows = client.directory()?;
        assert_eq!(
            rows.iter()
                .map(|row| s(row, "listener_id"))
                .collect::<Vec<_>>(),
            ["aa", "b", "z"]
        );
        assert_eq!(rows[2]["host_id"], "other");
        assert_eq!(client.cached_directory()[2]["host_name"], "Desk");
    }
    server.shutdown();
    Ok(())
}

#[test]
fn snapshot_reserves_the_last_key_before_and_after_reconciliation() {
    const BUDGET: usize = 2 * 1024 * 1024;
    for shrinks in [true, false] {
        let dir = temp();
        let e = test_engine(&dir);
        let keys = ["a".repeat(1024), "b".repeat(1024), "z".into()];
        let mut first = json!({"harness":"human","principal_id":"none#alice","session_id":"default","about":"a".repeat(4096)});
        if shrinks {
            first["channels"] = json!({"old:human":{"state":"ACTIVE","updated_at_ms":1,"display_name":"x".repeat(2048)}});
        }
        let mut second =
            json!({"harness":"human","principal_id":"none#bob","session_id":"default","about":""});
        e.inner.db.transaction(|c| {
            for (key, value) in keys.iter().zip([&first, &second, &json!({"about":"z".repeat(4096)})]) {
                c.execute("INSERT INTO hub_kv(key,revision,created_ms,value,principal_id) VALUES(?,1,1,CAST(? AS BLOB),?)", &[json!(key),json!(value.to_string()),value["principal_id"].clone()])?;
            }
            let mut used = 128;
            for key in &keys[..2] {
                used += kv_wire(&kv_row(c,key)?.unwrap())?.to_string().len() + 1;
            }
            // Shrinking: including row two would fit only after the SELECT closes.
            // Growing: both fit the SELECT, then the two Human repairs expand them.
            let slack = if shrinks { 512 } else { keys[1].len()+10 };
            second["about"] = json!("b".repeat((BUDGET-used-slack)/4*3));
            c.execute("UPDATE hub_kv SET value=CAST(? AS BLOB) WHERE key=?", &[json!(second.to_string()),json!(keys[1])])?;
            Ok(())
        }).unwrap();
        let mut cursor = Value::Null;
        let mut seen = Vec::new();
        while seen.len() < keys.len() {
            let page = e
                .rpc("kv_snapshot", &json!({"after_key":cursor}), None)
                .unwrap();
            assert!(page.to_string().len() <= BUDGET);
            let entries = page["entries"].as_array().unwrap();
            assert!(!entries.is_empty());
            if seen.is_empty() {
                assert_eq!(page["next_cursor"], keys[0], "shrinks={shrinks}");
            } else if seen.len() == 1 {
                assert_eq!(entries[0]["key"], keys[1]);
                assert!(s(&entries[0], "value_b64").len() > BUDGET - 20000);
            }
            seen.extend(entries.iter().map(|entry| s(entry, "key").to_owned()));
            cursor = page["next_cursor"].clone();
            if cursor.is_null() {
                break;
            }
            assert_eq!(cursor.as_str(), seen.last().map(String::as_str));
        }
        assert_eq!(seen, keys);
        assert!(cursor.is_null());
    }
}

#[test]
fn binary_payloads_survive_kv_stream_consumers_and_restart() {
    let dir = temp();
    let e = test_engine(&dir);
    let payloads = [
        Vec::new(),
        b"message".to_vec(),
        b"\xff\x00\xfe'); DROP TABLE hub_kv; --".to_vec(),
        b"{ \"message\" : \"hello\" }\n".to_vec(),
    ];
    for (i, raw) in payloads.iter().enumerate() {
        let key = format!("blob-{i}");
        let b64 = B64.encode(raw);
        let created = e
            .rpc("kv_create", &json!({"key":key,"data_b64":b64}), None)
            .unwrap();
        e.rpc(
            "kv_update",
            &json!({"key":key,"revision":created["revision"],"data_b64":b64}),
            None,
        )
        .unwrap();
        assert_eq!(
            e.rpc("kv_get", &json!({"key":key}), None).unwrap()["value_b64"],
            b64
        );
        let args = json!({"subject":"cito.signal.binary","data_b64":b64,"opts":{"msgID":format!("binary-{i}")}});
        let published = e.rpc("stream_publish", &args, None).unwrap();
        let duplicate = e.rpc("stream_publish", &args, None).unwrap();
        assert_eq!(duplicate["seq"], published["seq"]);
        assert_eq!(duplicate["duplicate"], true);
        assert_eq!(
            e.rpc(
                "stream_get_message",
                &json!({"stream":SIGNALS,"seq":published["seq"]}),
                None
            )
            .unwrap()["data_b64"],
            b64
        );
    }
    let snapshot = e.rpc("kv_snapshot", &json!({}), None).unwrap();
    for (i, entry) in snapshot["entries"].as_array().unwrap().iter().enumerate() {
        assert_eq!(
            B64.decode(entry["value_b64"].as_str().unwrap()).unwrap(),
            payloads[i]
        );
    }
    let consumer=e.rpc("consumer_add",&json!({"config":{"durable_name":"binary-consumer","filter_subject":"cito.signal.binary"}}),None).unwrap();
    for (i, item) in consumer["backlog"].as_array().unwrap().iter().enumerate() {
        assert_eq!(
            B64.decode(item["data_b64"].as_str().unwrap()).unwrap(),
            payloads[i]
        );
    }
    assert_eq!(
        consumer["backlog"].as_array().unwrap().len(),
        payloads.len()
    );
    e.shutdown();
    let e = test_engine(&dir);
    for (i, raw) in payloads.iter().enumerate() {
        assert_eq!(
            e.rpc("kv_get", &json!({"key":format!("blob-{i}")}), None)
                .unwrap()["value_b64"],
            B64.encode(raw)
        );
        assert_eq!(
            e.rpc(
                "stream_get_message",
                &json!({"stream":SIGNALS,"seq":i+1}),
                None
            )
            .unwrap()["data_b64"],
            B64.encode(raw)
        );
    }
}
#[test]
fn raw_nc_variants_preserve_ack_bytes_and_publish_signals_durably() {
    let dir = temp();
    let e = test_engine(&dir);
    let events = e.subscribe(None).unwrap();
    for (args, expected) in [
        (json!({"data":"raw"}), b"raw".to_vec()),
        (json!({"data":[0,255,1]}), vec![0, 255, 1]),
        (
            json!({"data":{"type":"Buffer","data":[254,0]}}),
            vec![254, 0],
        ),
        (json!({"data_b64":""}), Vec::new()),
        (
            json!({"data":{"signal_ids":["s1"]}}),
            b"{\"signal_ids\":[\"s1\"]}".to_vec(),
        ),
    ] {
        let mut args = args;
        args["subject"] = json!("cito.ack.target");
        e.rpc("nc_publish", &args, None).unwrap();
        let event = events.recv_timeout(Duration::from_millis(100)).unwrap();
        assert_eq!(event["type"], "nc");
        assert_eq!(
            B64.decode(event["data_b64"].as_str().unwrap()).unwrap(),
            expected
        );
    }
    e.rpc(
        "nc_publish",
        &json!({"subject":"cito.signal.target","data":[255,0,254]}),
        None,
    )
    .unwrap();
    assert_eq!(
        events.recv_timeout(Duration::from_millis(100)).unwrap()["type"],
        "signal"
    );
    assert_eq!(
        e.rpc(
            "stream_get_message",
            &json!({"stream":SIGNALS,"seq":1}),
            None
        )
        .unwrap()["data_b64"],
        B64.encode([255, 0, 254])
    );
}
#[test]
fn opaque_oidc_payloads_keep_ownership_and_validate_available_metadata() {
    let dir = temp();
    let e = test_engine(&dir);
    let a =
        json!({"principal_id":"oidc:https://id.example.com|a","owner_user":"alice","oidc":true});
    let b = json!({"principal_id":"oidc:https://id.example.com|b","owner_user":"bob","oidc":true});
    e.rpc(
        "kv_create",
        &json!({"key":"opaque","data_b64":B64.encode([255,0])}),
        Some(&a),
    )
    .unwrap();
    assert!(e
        .rpc("kv_put", &json!({"key":"opaque","data_b64":""}), Some(&b))
        .is_err());
    e.rpc(
        "kv_put",
        &json!({"key":"legacy-unowned","data_b64":""}),
        None,
    )
    .unwrap();
    e.rpc(
        "kv_put",
        &json!({"key":"legacy-unowned","data_b64":""}),
        Some(&a),
    )
    .unwrap();
    assert!(e
        .rpc(
            "kv_put",
            &json!({"key":"legacy-unowned","data_b64":""}),
            Some(&b)
        )
        .is_err());
    put(&e, "private", s(&a, "principal_id"), "self");
    put(&e, "workspace", s(&a, "principal_id"), "workspace");
    let raw = json!({"subject":"cito.signal.private","data_b64":B64.encode([255,0])});
    assert!(e.rpc("stream_publish", &raw, Some(&b)).is_err());
    assert!(e.rpc("stream_publish", &raw, Some(&a)).is_ok());
    assert!(e
        .rpc(
            "nc_publish",
            &json!({"subject":"cito.signal.workspace","data":"plain text"}),
            Some(&b)
        )
        .is_ok());
    for body in [
        encoded(&json!({"from":null})),
        encoded(&json!({"from":{"principal_id":s(&a,"principal_id")}})),
        B64.encode(
            b"{\"from\":{\"principal_id\":\"oidc:https://id.example.com|a\"},\"message\":\"\xff\"}",
        ),
    ] {
        assert!(e
            .rpc(
                "stream_publish",
                &json!({"subject":"cito.signal.workspace","data_b64":body}),
                Some(&b)
            )
            .unwrap_err()
            .starts_with("PERMISSIONS_VIOLATION"));
    }
}
#[test]
fn malformed_registration_scopes_do_not_commit() {
    let dir = temp();
    let e = test_engine(&dir);
    e.pause_worker();
    let owner = principal("alice");
    put(&e, "agent", s(&owner, "principal_id"), "self");
    let get_agent = || {
        e.rpc("kv_get", &json!({"key":"agent"}), Some(&owner))
            .unwrap()
    };
    let before = get_agent();
    let sub = e.subscribe(None).unwrap();
    for scope in [
        Value::Null,
        json!(false),
        json!({"scope":"workspace"}),
        json!(""),
        json!("public"),
    ] {
        let data = encoded(&json!({"principal_id":owner["principal_id"],"scope":scope}));
        for (op, key) in [
            ("kv_create", "new"),
            ("kv_update", "agent"),
            ("kv_put", "agent"),
        ] {
            let result = e.rpc(
                op,
                &json!({"key":key,"revision":before["revision"],"data_b64":data}),
                Some(&owner),
            );
            assert_eq!(
                result.unwrap_err(),
                "INVALID_INPUT: Registration scope must be self or workspace"
            );
        }
        // Even a stale revision must not commit the conflict path's reconciliation.
        let result = e.rpc(
            "human_inbox_update",
            &json!({"expected_control_revision":0,"scope":scope}),
            Some(&owner),
        );
        assert_eq!(result.unwrap_err(), "INVALID_INPUT: Invalid scope");
    }
    assert!(matches!(sub.try_recv(), Err(mpsc::TryRecvError::Empty)));
    let after = get_agent();
    assert_eq!(after["revision"], before["revision"]);
    assert_eq!(after["value_b64"], before["value_b64"]);
    for key in [
        "new",
        &listener_id(s(&owner, "principal_id"), "human", "default"),
    ] {
        assert!(e
            .rpc("kv_get", &json!({"key":key}), Some(&owner))
            .unwrap()
            .is_null());
    }
}

#[test]
fn rpc_preserves_payload_bytes() {
    let dir = temp();
    let e = test_engine(&dir);
    let registration="{ \"principal_id\" : \"none#alice\", \"scope\" : \"workspace\", \"harness\":\"fixture\", \"session_id\":\"s1\" }\n";
    let b64 = B64.encode(registration);
    e.rpc("kv_put", &json!({"key":"target","data_b64":b64}), None)
        .unwrap();
    let wire = e.rpc("kv_get", &json!({"key":"target"}), None).unwrap();
    let mut stored: Value =
        serde_json::from_slice(&B64.decode(s(&wire, "value_b64")).unwrap()).unwrap();
    assert_eq!(
        stored.as_object_mut().unwrap().remove("remote_ingress"),
        Some(json!(false))
    );
    assert_eq!(stored, serde_json::from_str::<Value>(registration).unwrap());
    let signal = "{ \"signal_id\": \"s1\", \"message\" : \"hello\" }\n";
    let b64 = B64.encode(signal);
    e.rpc(
        "js_publish",
        &json!({"subject":"cito.signal.target","data_b64":b64}),
        None,
    )
    .unwrap();
    assert_eq!(
        e.rpc(
            "stream_get_message",
            &json!({"stream":SIGNALS,"seq":1}),
            None
        )
        .unwrap()["data_b64"],
        b64
    );
}
#[test]
fn concurrent_claim_has_one_winner() {
    let dir = temp();
    let e = test_engine(&dir);
    put(&e, "target", "none#alice", "workspace");
    send(&e, "target", "s1");
    send(&e, "target", "s2");
    let barrier = Arc::new(std::sync::Barrier::new(3));
    let mut handles = Vec::new();
    for channel in ["a", "b"] {
        let e = e.clone();
        let barrier = barrier.clone();
        handles.push(thread::spawn(move || {
            barrier.wait();
            e.rpc(
                "signal_claim_dispatch",
                &json!({"node_id":"target","signal_ids":["s1","s2"],"channel_id":channel}),
                None,
            )
            .unwrap()["claimed"]
                == true
        }));
    }
    barrier.wait();
    let wins = handles
        .into_iter()
        .map(|h| h.join().unwrap())
        .filter(|b| *b)
        .count();
    assert_eq!(wins, 1);
}
#[test]
fn pending_request_fails_on_child_exit() {
    let root = temp();
    let dir = root.join("fixture");
    std::fs::create_dir_all(&dir).unwrap();
    let plugin = hub_plugins::test_descriptor(
        &dir,
        "fixture",
        vec![
            "python3".into(),
            "-c".into(),
            "import sys; sys.stdin.readline(); sys.exit(0)".into(),
        ],
        json!({}),
    );
    let p = ChannelProcess::spawn(&plugin, Arc::new(|_| None)).unwrap();
    let started = std::time::Instant::now();
    let result = p.request(json!({"op":"test"}));
    assert!(started.elapsed() < Duration::from_secs(1));
    match result {
        Ok(v) => assert_eq!(v["error"], "Plugin subprocess exited"),
        Err(e) => assert!(e.contains("exited")),
    }
    p.shutdown();
}
#[test]
fn delivered_unread_history_does_not_starve_later_notifications() {
    let dir = temp();
    let root = fixture(&dir);
    let e = test_engine(&dir);
    e.set_plugin_roots(std::slice::from_ref(&root)).unwrap();
    let pid = "none#alice";
    let node = listener_id(pid, "human", "default");
    e.rpc("human_channels_configure",&json!({"plugin_id":"fixture","enabled":true,"hub_config":{"credential":"test-only"},"user_config":{"address":"room"}}),Some(&json!({"principal_id":pid,"owner_user":"alice"}))).unwrap();
    e.inner.db.transaction(|c|{for i in 0..201{let id=format!("message-{i}");c.execute("INSERT INTO hub_signals(subject,signal_id,created_ms,data) VALUES(?,?,?,CAST(? AS BLOB))",&[json!(format!("cito.signal.{node}")),json!(id),json!(now_ms()),json!(json!({"signal_id":id,"message":"hello","from":{"listener_id":"sender"}}).to_string())])?;if i<200{c.execute("INSERT INTO hub_channel_deliveries(plugin_id,principal_id,signal_id,seq,status,delivered_ms) VALUES('fixture',?,?,?,'delivered',?)",&[json!(pid),json!(id),json!(i+1),json!(now_ms())])?;}}Ok(())}).unwrap();
    wait_for(|| {
        e.inner.db.query("SELECT 1 AS n FROM hub_channel_deliveries WHERE signal_id='message-200' AND status='delivered'",&[]).unwrap().len()==1
    });
    e.shutdown();
    let frames = std::fs::read_to_string(root.join("fixture/frames.jsonl")).unwrap();
    assert_eq!(
        frames
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|f| f["op"] == "deliver")
            .count(),
        1
    );
}
#[test]
fn reservations_expire_without_delivery_progress_and_quarantine_after_exit() {
    let dir = temp();
    let root = fixture(&dir);
    let e = test_engine(&dir);
    e.set_plugin_roots(std::slice::from_ref(&root)).unwrap();
    e.rpc("human_channels_configure",&json!({"plugin_id":"fixture","enabled":true,"hub_config":{"credential":"test-only"},"user_config":{"address":"room"}}),Some(&json!({"principal_id":"none#alice","owner_user":"alice"}))).unwrap();
    let node = listener_id("none#alice", "human", "default");
    let policy = e
        .rpc(
            "human_inbox_update",
            &json!({"node_id":node,"expected_control_revision":1,"ack_on_delivery":false}),
            Some(&json!({"principal_id":"none#alice","owner_user":"alice"})),
        )
        .unwrap();
    assert_eq!(policy["record"]["human_ack_on_delivery"], false);
    send(&e, &node, "concurrent");
    let plugin = e.plugin("fixture").unwrap();
    let process = {
        let _lifecycle = e.inner.lifecycle.lock().unwrap();
        e.ensure_process(&plugin).unwrap()
    };
    let barrier = Arc::new(std::sync::Barrier::new(5));
    let mut handles = Vec::new();
    for _ in 0..4 {
        let (e, p, process, b) = (e.clone(), plugin.clone(), process.clone(), barrier.clone());
        handles.push(thread::spawn(move || {
            b.wait();
            e.replay(&p, &process).unwrap();
        }));
    }
    barrier.wait();
    for h in handles {
        h.join().unwrap();
    }
    wait_for(|| {
        e.inner.db.query("SELECT * FROM hub_channel_deliveries WHERE signal_id='concurrent' AND status='delivered'",&[]).unwrap().len()==1
    });
    // Control reservation time explicitly; only genuine progress may renew it.
    e.pause_worker();
    let old = now_ms() - 180_001;
    e.inner.db.execute("UPDATE hub_channel_deliveries SET status='in_flight',delivered_ms=?,reservation_id='multipart' WHERE signal_id='concurrent'", &[json!(old)]).unwrap();
    e.delivery_result(
        "fixture",
        &json!({"delivery_id":"stale","progress":true,"external_msg_id":"ignored"}),
    )
    .unwrap();
    assert_eq!(
        e.inner
            .db
            .query(
                "SELECT delivered_ms FROM hub_channel_deliveries WHERE signal_id='concurrent'",
                &[]
            )
            .unwrap()[0]["delivered_ms"],
        old
    );
    for part in ["part-1", "part-2"] {
        e.delivery_result(
            "fixture",
            &json!({"delivery_id":"multipart","progress":true,"external_msg_id":part}),
        )
        .unwrap();
        e.replay(&plugin, &process).unwrap();
        let row = e
            .inner
            .db
            .query(
                "SELECT * FROM hub_channel_deliveries WHERE signal_id='concurrent'",
                &[],
            )
            .unwrap()
            .remove(0);
        assert_eq!(row["reservation_id"], "multipart");
        assert_eq!(row["status"], "in_flight");
        assert!(n(&row, "delivered_ms") > old);
    }
    assert_eq!(e.inner.db.query("SELECT * FROM hub_channel_delivery_msgs WHERE external_msg_id IN ('part-1','part-2')", &[]).unwrap().len(), 2);
    e.inner.db.execute("UPDATE hub_channel_deliveries SET status='in_flight',delivered_ms=?,reservation_id='abandoned' WHERE signal_id='concurrent'",&[json!(now_ms()-180_001)]).unwrap();
    e.replay(&plugin, &process).unwrap();
    let row = e
        .inner
        .db
        .query(
            "SELECT * FROM hub_channel_deliveries WHERE signal_id='concurrent'",
            &[],
        )
        .unwrap()
        .remove(0);
    assert_ne!(row["reservation_id"], "abandoned");
    assert!(n(&row, "delivered_ms") > now_ms() - 1000);
    wait_for(|| {
        e.inner
            .db
            .query(
                "SELECT status FROM hub_channel_deliveries WHERE signal_id=\'concurrent\'",
                &[],
            )
            .unwrap()[0]["status"]
            == "delivered"
    });
    e.inner.db.execute("UPDATE hub_channel_deliveries SET status=\'in_flight\',reservation_id=\'crashed\' WHERE signal_id=\'concurrent\'",&[]).unwrap();
    // Stop periodic supervision so Send Test is deterministically the first
    // replacement caller after the crash, rather than racing the supervisor.
    e.pause_worker();
    process.shutdown();
    for signal in ["unsent-first", "unsent-next"] {
        send(&e, &node, signal);
    }
    assert!(e.replay(&plugin, &process).is_err());
    let unsent = e.inner.db.query("SELECT signal_id,status,attempts,reservation_id FROM hub_channel_deliveries WHERE signal_id LIKE 'unsent-%' ORDER BY seq",&[]).unwrap();
    assert_eq!(
        unsent,
        vec![
            json!({"signal_id":"unsent-first","status":"failed","attempts":0,"reservation_id":null})
        ]
    );
    assert_eq!(
        e.rpc(
            "human_channels_test",
            &json!({"plugin_id":"fixture"}),
            Some(&json!({"principal_id":"none#alice","owner_user":"alice"}))
        )
        .unwrap()["ok"],
        true
    );
    let replacement = e.inner.processes.lock().unwrap()["fixture"].clone();
    e.replay(&plugin, &replacement).unwrap();
    assert_eq!(
        e.inner
            .db
            .query(
                "SELECT status FROM hub_channel_deliveries WHERE signal_id='concurrent'",
                &[]
            )
            .unwrap()[0]["status"],
        "effect_unknown"
    );
    e.shutdown();
    let frames = std::fs::read_to_string(root.join("fixture/frames.jsonl")).unwrap();
    assert_eq!(
        frames
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|f| f["op"] == "deliver" && f["signal"]["signal_id"] == "concurrent")
            .count(),
        2
    );
}
#[test]
fn replay_quarantines_only_the_frame_partially_written_to_the_pipe() {
    let dir = temp();
    let e = test_engine(&dir);
    e.pause_worker();
    let plugin_dir = dir.join("fixture");
    std::fs::create_dir(&plugin_dir).unwrap();
    let script = plugin_dir.join("prefix.py");
    std::fs::write(
        &script,
        r#"import os, pathlib, sqlite3, sys
# The rest of the frame cannot fit in the pipe. Acquire a second writer before
# closing stdin to prove the Hub did not hold BEGIN IMMEDIATE across the write.
prefix = os.read(0, 1)
with sqlite3.connect(sys.argv[1], timeout=1) as db:
    db.execute("BEGIN IMMEDIATE")
    db.execute("INSERT INTO hub_meta(key, int_val) VALUES('pipe_probe', 1)")
pathlib.Path('received').write_bytes(prefix)
"#,
    )
    .unwrap();
    let plugin = hub_plugins::test_descriptor(
        &plugin_dir,
        "fixture",
        vec![
            "python3".into(),
            script.to_str().unwrap().into(),
            dir.join("hub.sqlite").to_str().unwrap().into(),
        ],
        json!({}),
    );
    let process = ChannelProcess::spawn(&plugin, Arc::new(|_| None)).unwrap();
    let pid = "none#alice";
    let node = listener_id(pid, "human", "default");
    // The frame is larger than the pipe, so closing after one byte prevents a full write.
    e.inner.db.execute("INSERT INTO hub_human_channels(principal_id,plugin_id,user_config_json) VALUES(?,'fixture',?)", &[json!(pid),json!(json!({"address":"x".repeat(1024*1024)}).to_string())]).unwrap();
    for signal in ["partial", "unsent"] {
        send(&e, &node, signal);
    }
    e.inner.db.execute("INSERT INTO hub_channel_deliveries(plugin_id,principal_id,signal_id,seq,status,delivered_ms,attempts) VALUES('fixture',?,'partial',1,'in_flight',0,0),('fixture',?,'unsent',2,'failed',0,2)", &[json!(pid),json!(pid)]).unwrap();
    assert!(e.replay(&plugin, &process).is_err());
    process.shutdown();
    assert_eq!(std::fs::read(plugin_dir.join("received")).unwrap(), b"{");
    assert_eq!(
        e.inner
            .db
            .query("SELECT int_val FROM hub_meta WHERE key='pipe_probe'", &[])
            .unwrap(),
        vec![json!({"int_val":1})]
    );
    assert_eq!(
        e.inner
            .db
            .query(
                "SELECT signal_id,status,attempts FROM hub_channel_deliveries ORDER BY seq",
                &[]
            )
            .unwrap(),
        vec![
            json!({"signal_id":"partial","status":"effect_unknown","attempts":1}),
            json!({"signal_id":"unsent","status":"failed","attempts":2})
        ]
    );
    e.inner
        .db
        .execute("UPDATE hub_channel_deliveries SET next_retry_ms=0", &[])
        .unwrap();
    let retry = e.reserve_deliveries(&plugin).unwrap();
    assert_eq!(retry.len(), 1);
    assert_eq!(retry[0]["signal"]["signal_id"], "unsent");
}

#[test]
fn personal_pause_and_delivery_retry_ledger_are_durable_without_io() {
    let dir = temp();
    let e = test_engine(&dir);
    e.set_plugin_roots(&[]).unwrap();
    let plugin = hub_plugins::test_descriptor(
        &dir,
        "fixture",
        vec![],
        json!({"fields":[{"key":"credential","scope":"hub","type":"secret"}]}),
    );
    let binding = json!({"principal_id":"none#alice","owner_user":"alice","plugin_id":"fixture"});
    e.inner.db.transaction(|c| {
        c.execute("INSERT INTO hub_human_channels(principal_id,plugin_id,owner_user) VALUES('none#alice','fixture','alice')",&[])?;
        attach(c,&binding,true,"workspace",None)
    }).unwrap();
    let node = listener_id("none#alice", "human", "default");
    send(&e, &node, "retry");
    e.inner
        .db
        .transaction(|c| {
            let mut reg = parse(&kv_row(c, &node)?.unwrap(), "value");
            reg["human_paused"] = json!(true);
            c.execute(
                "UPDATE hub_kv SET value=CAST(? AS BLOB) WHERE key=?",
                &[json!(reg.to_string()), json!(node)],
            )?;
            attach(c, &binding, true, "workspace", None)?;
            assert_eq!(
                parse(&kv_row(c, &node)?.unwrap(), "value")["state"],
                "UNLISTENED"
            );
            Ok(())
        })
        .unwrap();
    assert!(e.reserve_deliveries(&plugin).unwrap().is_empty());
    assert!(e
        .inner
        .db
        .query("SELECT acked_at_ms FROM hub_signals", &[])
        .unwrap()[0]["acked_at_ms"]
        .is_null());
    e.inner
        .db
        .transaction(|c| {
            let mut reg = parse(&kv_row(c, &node)?.unwrap(), "value");
            reg["human_paused"] = json!(false);
            super::super::lease::reconcile_registration_state(&mut reg, now_ms() as u64);
            c.execute(
                "UPDATE hub_kv SET value=CAST(? AS BLOB) WHERE key=?",
                &[json!(reg.to_string()), json!(node)],
            )?;
            Ok(())
        })
        .unwrap();
    for attempts in 0..=5 {
        let sends = e.reserve_deliveries(&plugin).unwrap();
        assert_eq!(sends.len(), 1);
        if attempts > 0 {
            assert_eq!(sends[0]["already_sent_ids"], json!(["101"]));
        }
        let token = &sends[0]["delivery_id"];
        e.delivery_result(
            "fixture",
            &json!({"delivery_id":token,"progress":true,"external_msg_ids":["101"]}),
        )
        .unwrap();
        e.delivery_result("fixture",&json!({"delivery_id":token,"ok":false,"retryable":true,"external_msg_ids":["101"],"error":"busy"})).unwrap();
        let row = e
            .inner
            .db
            .query("SELECT * FROM hub_channel_deliveries", &[])
            .unwrap()
            .remove(0);
        assert_eq!(row["attempts"], attempts + 1);
        if attempts < 5 {
            assert_eq!(row["status"], "failed");
            assert_eq!(
                delivery_transition(&json!({"ok":false}), attempts, 1_000),
                ("failed", 1_000 + (2_000_i64 << attempts))
            );
            assert!(n(&row, "next_retry_ms") > 0);
        } else {
            assert_eq!(row["status"], "failed_permanent");
        }
        assert!(e.reserve_deliveries(&plugin).unwrap().is_empty());
        e.inner
            .db
            .execute("UPDATE hub_channel_deliveries SET next_retry_ms=0", &[])
            .unwrap();
    }
    assert_eq!(
        delivery_transition(&json!({"ok":false,"retryable":false}), 0, 1),
        ("failed_permanent", 0)
    );
    assert_eq!(
        delivery_transition(&json!({"effect_unknown":true}), 0, 1),
        ("effect_unknown", 0)
    );
    assert_eq!(
        delivery_transition(&json!({"ok":true}), 5, 1),
        ("delivered", 0)
    );
    e.inner
        .db
        .execute(
            "UPDATE hub_channel_deliveries SET status='in_flight',reservation_id='uncertain'",
            &[],
        )
        .unwrap();
    e.delivery_result("fixture",&json!({"delivery_id":"uncertain","effect_unknown":true,"external_msg_ids":["101","102"],"error":"Response lost"})).unwrap();
    assert!(e.reserve_deliveries(&plugin).unwrap().is_empty());
    assert_eq!(
        e.inner
            .db
            .query("SELECT * FROM hub_channel_delivery_msgs", &[])
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        e.inner
            .db
            .query("SELECT status,last_error FROM hub_channel_deliveries", &[])
            .unwrap()[0],
        json!({"status":"effect_unknown","last_error":"Response lost"})
    );
    // Keep transport unconfigured while exercising configuration-only ledger resets.
    // The public configure path also performs a synchronous channel tick.
    e.pause_worker();
    let mut plugin = plugin.clone();
    plugin
        .fields
        .push(json!({"key":"transport","scope":"hub","type":"secret","required":true}));
    send(&e, &node, "after-binding");
    e.inner.plugins.lock().unwrap().push(plugin);
    e.rpc(
        "human_channels_configure",
        &json!({"plugin_id":"fixture","hub_config":{"credential":"new"}}),
        Some(&json!({"principal_id":"none#alice","owner_user":"alice"})),
    )
    .unwrap();
    assert_eq!(
        e.inner
            .db
            .query("SELECT status FROM hub_channel_deliveries", &[])
            .unwrap()[0]["status"],
        "effect_unknown"
    );
    e.inner.db.execute("UPDATE hub_channel_deliveries SET status='failed_permanent',attempts=6,next_retry_ms=9000",&[]).unwrap();
    e.rpc(
        "human_channels_configure",
        &json!({"plugin_id":"fixture","user_config":{}}),
        Some(&json!({"principal_id":"none#alice","owner_user":"alice"})),
    )
    .unwrap();
    assert_eq!(
        e.inner
            .db
            .query(
                "SELECT status,attempts,next_retry_ms FROM hub_channel_deliveries",
                &[]
            )
            .unwrap()[0],
        json!({"status":"failed","attempts":0,"next_retry_ms":0})
    );
    assert_eq!(
        e.inner
            .db
            .query("SELECT * FROM hub_channel_delivery_msgs", &[])
            .unwrap()
            .len(),
        2
    );
    let old_boundary = e
        .inner
        .db
        .query("SELECT last_delivered_seq FROM hub_human_channels", &[])
        .unwrap()[0]["last_delivered_seq"]
        .clone();
    e.inner.db.execute("UPDATE hub_channel_deliveries SET status='failed_permanent',attempts=6,next_retry_ms=9000,last_error='rejected'",&[]).unwrap();
    e.inner.db.execute("INSERT INTO hub_pairing_codes(code,plugin_id,principal_id,owner_user,created_ms,expires_ms) VALUES('cito-repair','fixture','none#alice','alice',?,?)",&[json!(now_ms()),json!(now_ms()+60_000)]).unwrap();
    assert_eq!(e.redeem("fixture",&json!({"code":"cito-repair","is_private_chat":true,"external_chat_id":"room","external_user_id":"alice","user_config_patch":{}})).unwrap()["ok"],true);
    assert_eq!(
        e.inner
            .db
            .query("SELECT last_delivered_seq FROM hub_human_channels", &[])
            .unwrap()[0]["last_delivered_seq"],
        old_boundary
    );
    assert_eq!(
        e.inner
            .db
            .query(
                "SELECT status,attempts,next_retry_ms,last_error FROM hub_channel_deliveries",
                &[]
            )
            .unwrap()[0],
        json!({"status":"failed","attempts":0,"next_retry_ms":0,"last_error":null})
    );
    assert!(
        e.inner
            .db
            .query("SELECT * FROM hub_channel_delivery_msgs", &[])
            .unwrap()
            .is_empty(),
        "first identity assignment retires legacy destination mappings"
    );
    e.inner
        .db
        .execute("UPDATE hub_human_channels SET enabled=0", &[])
        .unwrap();
    send(&e, &node, "while-disabled");
    let boundary = e.inner.db.transaction(max_seq).unwrap();
    assert!(boundary > old_boundary.as_i64().unwrap());
    e.inner.db.execute("INSERT INTO hub_pairing_codes(code,plugin_id,principal_id,owner_user,created_ms,expires_ms) VALUES('cito-reenable','fixture','none#alice','alice',?,?)",&[json!(now_ms()),json!(now_ms()+60_000)]).unwrap();
    e.redeem("fixture",&json!({"code":"cito-reenable","is_private_chat":true,"external_chat_id":"room","external_user_id":"alice","user_config_patch":{}})).unwrap();
    assert_eq!(
        e.inner
            .db
            .query(
                "SELECT last_delivered_seq,enabled FROM hub_human_channels",
                &[]
            )
            .unwrap()[0],
        json!({"last_delivered_seq":boundary,"enabled":1})
    );
    assert!(e.inner.processes.lock().unwrap().is_empty());
    e.inner.plugins.lock().unwrap().clear();
}

#[test]
fn stream_ingress_rejects_coercion_and_audit_excludes_private_payloads() {
    let dir = temp();
    let hub = test_engine(&dir);
    hub.rpc("kv_put", &json!({"key":"target","data":{"principal_id":"none#alice","scope":"workspace","state":"ACTIVE","owner_token":"private-owner-token","channels":{"a":{"owner_token":"private-nested-token"}}}}), None).unwrap();
    let signal = hub.rpc("js_publish", &json!({"subject":"cito.signal.target","data":{"signal_id":"published","message":"private-message-body"}}), None).unwrap();
    hub.rpc(
        "consumer_add",
        &json!({"config":{"name":"receiver","filter_subject":"cito.signal.target"}}),
        None,
    )
    .unwrap();
    for (key, value) in [
        ("max_age", json!(true)),
        ("duplicate_window", json!(1.5)),
        ("max_age", json!("1")),
    ] {
        for (op, params) in [
            ("stream_add", json!({"config":{"name":"test",key:value}})),
            (
                "stream_update",
                json!({"stream":SIGNALS,"patch":{key:value}}),
            ),
        ] {
            assert!(hub.rpc(op, &params, None).unwrap_err().contains(key));
        }
    }
    for seq in [json!(true), json!(0), json!(-1), json!(1.0), json!("1")] {
        for (op, params) in [
            ("stream_get_message", json!({"stream":SIGNALS,"seq":seq})),
            ("stream_get_message", json!({"stream":SIGNALS,"seqs":[seq]})),
            ("consumer_ack", json!({"name":"receiver","seq":seq})),
        ] {
            assert!(hub
                .rpc(op, &params, None)
                .unwrap_err()
                .starts_with("INVALID_INPUT:"));
        }
    }
    assert_eq!(
        hub.rpc(
            "consumer_ack",
            &json!({"name":"receiver","seq":signal["seq"]}),
            None
        )
        .unwrap()["acked"],
        true
    );
    let detail = hub
        .inner
        .db
        .query("SELECT detail_json FROM hub_audit_log", &[])
        .unwrap();
    let serialized = json!(detail).to_string();
    for secret in [
        "private-owner-token",
        "private-nested-token",
        "private-message-body",
    ] {
        assert!(!serialized.contains(secret));
    }
}

#[test]
fn fresh_publish_and_wake_claims_check_registration_incarnation() {
    let dir = temp();
    let hub = test_engine(&dir);
    let owner = principal("alice");
    let stranger = principal("bob");
    let register = |generation, token: &str, scope: &str| {
        hub.rpc("kv_put", &json!({"key":"agent","data":{"harness":"agent","principal_id":"none#alice","scope":scope,"state":"ACTIVE","binding_generation":generation,"channels":{"host:agent":{"state":"ACTIVE","host_id":"host","owner_token":token}}}}), Some(&owner)).unwrap()
    };
    let publish = |generation, caller: &Value, id: &str| {
        hub.rpc("js_publish", &json!({"subject":"cito.signal.agent","data":{"signal_id":id,"target_generation":generation,"from":{"principal_id":caller["principal_id"],"listener_id":"sender"},"message":"Hello"}}), Some(caller))
    };
    register(1, "first", "self");
    assert!(publish(0, &stranger, "private")
        .unwrap_err()
        .starts_with("FORBIDDEN_TARGET_SCOPE:"));
    assert!(publish(2, &owner, "stale")
        .unwrap_err()
        .starts_with("STALE_GENERATION:"));
    publish(1, &owner, "admitted").unwrap();
    let claim = |token: &str| {
        hub.rpc("signal_claim_dispatch", &json!({"node_id":"agent","channel_id":"host:agent","signal_ids":["admitted"],"owner_token":token}), Some(&owner))
    };
    assert_eq!(claim("first").unwrap()["claimed"], true);
    register(2, "second", "self");
    assert!(claim("first").unwrap_err().starts_with("STALE_GENERATION:"));
    assert_eq!(claim("second").unwrap()["reason"], "already_claimed");
    hub.inner
        .db
        .execute("UPDATE hub_signals SET claim_until_ms=0", &[])
        .unwrap();
    assert_eq!(claim("second").unwrap()["claimed"], true);
    // Freeze the cached clock at an old valid lease. Only the Hub clock is authoritative.
    hub.inner
        .db
        .transaction(|c| {
            let mut reg = parse(&kv_row(c, "agent")?.unwrap(), "value");
            reg["channels"]["host:agent"]["updated_at_ms"] = json!(1);
            reg["server_now_ms"] = json!(2);
            c.execute(
                "UPDATE hub_kv SET value=CAST(? AS BLOB) WHERE key='agent'",
                &[json!(reg.to_string())],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(publish(2, &owner, "expired")
        .unwrap_err()
        .starts_with("LISTENER_NOT_FOUND:"));
}

#[test]
fn retention_and_dedup_expire() {
    let dir = temp();
    let e = test_engine(&dir);
    e.pause_worker();
    e.rpc(
        "stream_update",
        &json!({"stream":SIGNALS,"patch":{"max_age":50_000_000,"duplicate_window":50_000_000}}),
        None,
    )
    .unwrap();
    send(&e, "target", "s1");
    e.inner
        .db
        .execute(
            "UPDATE hub_signals SET created_ms=?",
            &[json!(now_ms() - 1000)],
        )
        .unwrap();
    e.inner
        .db
        .execute(
            "UPDATE hub_meta SET int_val=0 WHERE key='last_maintenance_ms'",
            &[],
        )
        .unwrap();
    send(&e, "target", "s1");
    let rows = e
        .inner
        .db
        .query("SELECT seq FROM hub_signals", &[])
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["seq"], 2);

    // Expire only the publication key, leaving the original logical signal readable.
    e.rpc("stream_update", &json!({"stream":SIGNALS,"patch":{"max_age":60_000_000_000i64,"duplicate_window":50_000_000}}),None).unwrap();
    e.inner
        .db
        .execute(
            "UPDATE hub_signals SET created_ms=? WHERE seq=2",
            &[json!(now_ms() - 1000)],
        )
        .unwrap();
    let reused = e
        .rpc(
            "js_publish",
            &json!({"subject":"cito.signal.target","msg_id":"s1","data":{"signal_id":"s2"}}),
            None,
        )
        .unwrap();
    assert_eq!(reused["duplicate"], false);
    assert_eq!(
        e.rpc(
            "stream_get_message",
            &json!({"stream":SIGNALS,"seqs":[2,reused["seq"]]}),
            None
        )
        .unwrap()["messages"],
        json!([{"seq":2,"signal_id":"s1","acked_at_ms":null},{"seq":3,"signal_id":"s2","acked_at_ms":null}])
    );
}
