use super::*;

#[test]
fn health_responds_while_rpc_workers_wait_for_bodies() -> Result<(), String> {
    use std::io::Write;
    use std::net::{Shutdown, TcpStream};
    use std::time::Instant;

    let dir = TestDirectory(std::env::temp_dir().join(crate::support::random_uuid_v4()));
    let hub = TestEngine(HubEngine::open(&dir)?);
    let server = hub.start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
    let connect = || TcpStream::connect_timeout(&server.address, Duration::from_secs(1)).unwrap();
    let mut occupied = Vec::with_capacity(http::MAX_RPC_WORKERS);
    for _ in 0..http::MAX_RPC_WORKERS {
        let mut client = connect();
        write!(client, "POST /v1/rpc HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{", server.address).unwrap();
        occupied.push(client);
    }
    let probe = |request: &str| {
        let mut socket = connect();
        socket
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        socket.write_all(request.as_bytes()).unwrap();
        socket.shutdown(Shutdown::Write).unwrap();
        crate::plugins::read_http_response(&mut socket).unwrap()
    };
    let started = Instant::now();
    for (target, host, expected) in [
        ("/", server.address.to_string(), 503),
        ("/health", "example.com".into(), 403),
        ("/health?probe=1", server.address.to_string(), 200),
    ] {
        let response = probe(&format!("GET {target} HTTP/1.1\r\nHost: {host}\r\n\r\n"));
        assert_eq!(response.status, expected, "{target}: {}", response.body);
        if expected == 200 {
            let body: Value = serde_json::from_str(&response.body).unwrap();
            assert_eq!(body["ok"], true);
            assert_eq!(body["pid"], std::process::id());
        }
    }
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(
        probe(&format!(
            "GET / HTTP/1.1\r\nHost: {}\r\n\r\n",
            server.address
        ))
        .status,
        503
    );
    drop(occupied);
    Ok(())
}

#[test]
fn failed_event_dispatch_still_quiesces_an_inactive_channel() -> Result<(), String> {
    let dir = TestDirectory(std::env::temp_dir().join(crate::support::random_uuid_v4()));
    let hub = TestEngine(HubEngine::open_configured(
        &dir,
        "token",
        true,
        "local",
        event_push::Push::new(
            "token",
            "localhost",
            crate::core::transport::EgressClient::default(),
        ),
    )?);
    hub.pause_worker();
    let plugin = hub_plugins::test_descriptor(
        &dir,
        "sample",
        vec![
            "/bin/sh".into(),
            "-c".into(),
            "while IFS= read -r line; do :; done".into(),
        ],
        json!({}),
    );
    *hub.inner.plugins.lock().unwrap() = vec![plugin.clone()];
    let process = hub.ensure_process(&plugin)?;
    assert!(process.alive());
    hub.set_channels_active(false);
    // Break just the push reservation query, without poisoning a shared lock.
    hub.inner
        .db
        .execute("DROP TABLE hub_event_deliveries", &[])?;
    assert!(hub.tick().unwrap_err().contains("hub_event_deliveries"));
    assert!(!hub.inner.processes.lock().unwrap().contains_key(&plugin.id));
    assert!(!process.alive());
    Ok(())
}

#[test]
fn legacy_oidc_agent_reenrollment_preserves_tuple_boundaries() -> Result<(), String> {
    let dir = std::env::temp_dir().join(format!(
        "cito-legacy-agent-{}",
        crate::support::random_uuid_v4()
    ));
    let hub = Arc::new(HubEngine::open(&dir)?);
    let result = (|| {
        use crate::core::{
            registration::register_endpoint, state::LocalState, transport::HubClient,
        };
        let first = LocalState::open(&dir.join("first"))?;
        let second = LocalState::open(&dir.join("second"))?;
        let mut client = HubClient::new(
            "work".into(),
            json!({"url":"local://","authMode":"oidc"}),
            "alice",
            Some(hub.clone()),
        );
        client.identity =
            json!({"principal_id":"https://id.example.com#alice","owner_user":"alice","oidc":true});
        let agent = json!({"harness":"fixture","session_id":"opaque|session ","title":"Agent"});
        let args = json!({"about":"Review changes"});
        let enrolled = register_endpoint(&first, &client, "first-host", &args, &agent)?;
        let id = s(&enrolled, "canonical_listener_id");
        assert_eq!(
            client.kv_get(id)?.unwrap().0["principal_id"],
            "https://id.example.com#alice"
        );
        client.identity = json!({"principal_id":"oidc:https://id.example.com|alice","legacy_principal_id":"https://id.example.com#alice","owner_user":"alice","oidc":true});
        for (state, host) in [(&first, "first-host"), (&second, "second-host")] {
            assert_eq!(
                register_endpoint(state, &client, host, &args, &agent)?["canonical_listener_id"],
                id
            );
        }
        let remote = client.kv_get(id)?.unwrap().0;
        assert_eq!(remote["channels"]["first-host:fixture"]["state"], "ACTIVE");
        assert_eq!(remote["channels"]["second-host:fixture"]["state"], "ACTIVE");
        assert_eq!(remote["session_id"], "opaque|session ");
        let mut row = json!({"principal_id":"https://id.example.com#alice","harness":"fixture|agent","session_id":"session","state":"UNLISTENED","channels":{}});
        hub.rpc(
            "kv_create",
            &json!({"key":"agent","data":row.to_string()}),
            None,
        )?;
        row["principal_id"] = json!("oidc:https://id.example.com|alice");
        let caller = json!({"principal_id":row["principal_id"],"legacy_principal_id":"https://id.example.com#alice","oidc":true});
        for device in ["first", "second"] {
            row["channels"][device] = json!({"state":"ACTIVE"});
            hub.rpc(
                "kv_put",
                &json!({"key":"agent","data":row.to_string()}),
                Some(&caller),
            )?;
        }
        for patch in [
            json!({"principal_id":"oidc:https://id.example.com|bob"}),
            json!({"harness":"fixture","session_id":"agent|session"}),
        ] {
            let mut collision = row.clone();
            merge(&mut collision, &patch);
            assert_eq!(
                hub.rpc(
                    "kv_put",
                    &json!({"key":"agent","data":collision.to_string()}),
                    None
                )
                .unwrap_err(),
                "PERMISSIONS_VIOLATION: listener_id tuple collision"
            );
        }
        Ok(())
    })();
    hub.shutdown();
    let _ = std::fs::remove_dir_all(dir);
    result
}

// Stop a real missing-executable tick at the exact tick-to-wait boundary.
fn failed_worker_boundary(blocked_input: bool) -> (HubEngine, PathBuf, mpsc::Sender<()>) {
    let dir = std::env::temp_dir().join(format!(
        "cito-worker-boundary-{}",
        crate::support::random_uuid_v4()
    ));
    let hub = HubEngine::open(&dir).unwrap();
    let guard = hub.inner.lifecycle.lock().unwrap();
    std::fs::create_dir_all(dir.join("missing")).unwrap();
    *hub.inner.plugins.lock().unwrap() = vec![hub_plugins::test_descriptor(
        &dir.join("missing"),
        "missing",
        if blocked_input {
            vec!["/bin/sh".into(), "-c".into(), "exec sleep 30".into()]
        } else {
            vec![dir.join("unavailable").to_string_lossy().into_owned()]
        },
        json!({}),
    )];
    let (entered, boundary) = mpsc::channel();
    let (resume, released) = mpsc::channel();
    *hub.inner.before_worker_wait.lock().unwrap() = Some(Box::new(move || {
        entered.send(()).unwrap();
        released.recv_timeout(Duration::from_secs(3)).unwrap();
    }));
    let value = if blocked_input {
        "x".repeat(64 * 1024)
    } else {
        "enabled".into()
    };
    hub.inner
        .db
        .transaction(|c| save_service(c, "missing", &json!({"first":value,"second":value})))
        .unwrap();
    drop(guard);
    boundary.recv_timeout(Duration::from_secs(4)).unwrap();
    let error = hub
        .inner
        .db
        .transaction(|c| service(c, "missing"))
        .unwrap()
        .1;
    let error = error["poll_error"].as_str().unwrap();
    if blocked_input {
        assert!(error.contains("timed out"), "{error}");
    } else {
        assert_eq!(
            error,
            format!(
                "PLUGIN_EXEC_FAILED: missing: Plugin command is not executable: {}",
                dir.join("unavailable").display()
            )
        );
    }
    (hub, dir, resume)
}

#[test]
fn partial_channel_frames_retire_the_process_and_fence_later_writes() -> Result<(), String> {
    let dir = std::env::temp_dir().join(crate::support::random_uuid_v4());
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let start = |command: &str| {
        let plugin = hub_plugins::test_descriptor(
            &dir,
            "sample",
            vec!["/bin/sh".into(), "-c".into(), command.into()],
            json!({}),
        );
        let (tx, rx) = mpsc::channel();
        let process = ChannelProcess::spawn(
            &plugin,
            Arc::new(move |frame| {
                let _ = tx.send(frame);
                None
            }),
        )?;
        Ok::<_, String>((process, rx))
    };
    let (output, exited) = start("printf '{'; exec sleep 30")?;
    let (input, _) = start("exec sleep 30")?;
    let (started, error) = input
        .send_tracked(&json!({"value":"x".repeat(512*1024)}))
        .unwrap_err();
    assert!(started && error.contains("timed out"), "{error}");
    assert_eq!(
        exited.recv_timeout(Duration::from_secs(2)).unwrap()["op"],
        "process_exit"
    );
    for process in [input, output] {
        assert!(!process.alive());
        assert!(!process.send_tracked(&json!({"op":"test"})).unwrap_err().0);
        process.shutdown();
    }
    std::fs::remove_dir_all(dir).map_err(|e| e.to_string())
}

#[test]
fn shutdown_at_failed_tick_wait_boundary_is_prompt() {
    for blocked_input in [false, true] {
        let (hub, dir, resume) = failed_worker_boundary(blocked_input);
        let closing = hub.clone();
        let started = std::time::Instant::now();
        let shutdown = thread::Builder::new()
            .spawn(move || closing.shutdown())
            .unwrap();
        while !hub.inner.closed.load(Ordering::SeqCst) {
            assert!(started.elapsed() < Duration::from_secs(1));
            thread::yield_now();
        }
        resume.send(()).unwrap();
        shutdown.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(1));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn work_committed_at_failed_tick_wait_boundary_is_not_lost() {
    let (hub, dir, resume) = failed_worker_boundary(false);
    let before = hub.inner.worker_ticks.load(Ordering::SeqCst);
    // No event emission: the durable commit notifier alone must preserve the wake.
    hub.inner.db.execute("INSERT INTO hub_signals(subject,signal_id,created_ms,data) VALUES('cito.signal.node','new',?,X'7B7D')", &[json!(now_ms())]).unwrap();
    let started = std::time::Instant::now();
    resume.send(()).unwrap();
    while hub.inner.worker_ticks.load(Ordering::SeqCst) == before {
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "Work inherited the failed-channel retry delay"
        );
        thread::sleep(Duration::from_millis(1));
    }
    hub.shutdown();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn persistent_failed_tick_waits_five_seconds_without_health_writes() {
    let (hub, dir, resume) = failed_worker_boundary(false);
    let revision = hub.inner.db.mutation_revision().unwrap();
    let started = std::time::Instant::now();
    resume.send(()).unwrap();
    // The setup commit may itself have arrived during the first tick; allow
    // that genuine pending generation to drain before observing the retry.
    thread::sleep(Duration::from_millis(350));
    let (retried, retry) = mpsc::channel();
    *hub.inner.before_worker_wait.lock().unwrap() = Some(Box::new(move || {
        retried.send(()).unwrap();
    }));
    retry.recv_timeout(Duration::from_secs(7)).unwrap();
    assert!(started.elapsed() >= Duration::from_millis(4800));
    assert!(started.elapsed() < Duration::from_secs(7));
    assert_eq!(hub.inner.db.mutation_revision().unwrap(), revision);
    let started = std::time::Instant::now();
    hub.shutdown();
    assert!(started.elapsed() < Duration::from_secs(1));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn live_failed_worker_keeps_retry_wait_and_healthy_sibling_progress() -> Result<(), String> {
    let dir = std::env::temp_dir().join(format!(
        "cito-live-retry-{}",
        crate::support::random_uuid_v4()
    ));
    let hub = HubEngine::open(&dir)?;
    let result = (|| {
        let guard = hub.inner.lifecycle.lock().map_err(|e| e.to_string())?;
        *hub.inner.plugins.lock().map_err(|e| e.to_string())? = [
            ("missing", vec![dir.join("unavailable").to_string_lossy().into_owned()]),
            ("healthy", vec!["/bin/sh".into(), "-c".into(), "while IFS= read -r line; do case \"$line\" in *configure*) printf '%s\\n' '{\"op\":\"cursor_save\",\"cursor\":7}';; esac; done".into()]),
        ].into_iter().map(|(id, command)| hub_plugins::test_descriptor(&dir.join(id), id, command, json!({}))).collect();
        for id in ["missing", "healthy"] {
            std::fs::create_dir_all(dir.join(id)).map_err(|e| e.to_string())?;
        }
        hub.inner.db.transaction(|c| {
            for id in ["missing", "healthy"] {
                save_service(c, id, &json!({"enabled":true}))?;
            }
            Ok(())
        })?;
        drop(guard);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let (_, healthy) = hub.inner.db.transaction(|c| service(c, "healthy"))?;
            if healthy["cursor"] == 7 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "Healthy sibling did not progress"
            );
            thread::sleep(Duration::from_millis(5));
        }
        let before = hub.inner.worker_ticks.load(Ordering::SeqCst);
        let writes = hub.inner.db.query("SELECT total_changes() AS n", &[])?;
        for _ in 0..5 {
            hub.set_poll_error("missing", Some("Persistent failure"))?;
        }
        let settled = hub.inner.db.query("SELECT total_changes() AS n", &[])?;
        hub.set_poll_error("missing", Some("Persistent failure"))?;
        assert_eq!(
            hub.inner.db.query("SELECT total_changes() AS n", &[])?,
            settled
        );
        assert_ne!(writes, settled);
        thread::sleep(Duration::from_millis(350));
        assert!(
            hub.inner.worker_ticks.load(Ordering::SeqCst) - before < 8,
            "Worker spun on diagnostic commits"
        );
        let channel = &hub
            .channel_list(&json!({"principal_id":"none#alice","owner_user":"alice"}))?["channels"]
            [0];
        assert_eq!(channel["warning"], true);
        assert_eq!(channel["error_origin"], "hub");
        Ok(())
    })();
    hub.shutdown();
    let _ = std::fs::remove_dir_all(dir);
    result
}

#[test]
fn channel_inventory_projects_caller_authority_and_error_origin() {
    let dir = std::env::temp_dir().join(format!(
        "cito-channel-authority-{}",
        crate::support::random_uuid_v4()
    ));
    let hub = HubEngine::open(&dir).unwrap();
    hub.pause_worker();
    let plugin = hub_plugins::test_descriptor(
        &dir,
        "sample",
        vec![],
        json!({"fields":[{"key":"credential","scope":"hub","required":true},
            {"key":"destination","scope":"user","required":true}],"pairing":{"supported":true}}),
    );
    *hub.inner.plugins.lock().unwrap() = vec![plugin.clone()];
    let caller = json!({"principal_id":"oidc:alice","owner_user":"alice","oidc":true});
    let channel = hub.channel_list(&caller).unwrap()["channels"][0].clone();
    assert_eq!(channel["can_configure_hub"], false);
    assert_eq!(channel["can_pair"], false);
    assert_eq!(channel["error_origin"], Value::Null);
    assert_eq!(channel["detail"], "Not yet enabled by Hub administrator");
    assert_eq!(channel["hub_ready"], false);
    assert!(channel["service_label"].is_null());
    assert!(channel["inbound_mode"].is_null());
    let admin = json!({"principal_id":"none#alice","owner_user":"alice"});
    assert_eq!(
        hub.channel_list(&admin).unwrap()["channels"][0]["can_configure_hub"],
        true
    );
    hub.inner
        .db
        .transaction(|c| save_service(c, "sample", &json!({"credential":"saved"})))
        .unwrap();
    let channel = hub.channel_list(&caller).unwrap()["channels"][0].clone();
    assert_eq!(channel["hub_ready"], true);
    assert_eq!(channel["can_pair"], true);
    assert!(s(&channel, "detail").contains("one click"));
    hub.inner
        .db
        .execute(
            "UPDATE hub_plugin_services SET service_state_json=?",
            &[json!(
                json!({"poll_error":"Service unavailable"}).to_string()
            )],
        )
        .unwrap();
    assert_eq!(
        hub.channel_list(&caller).unwrap()["channels"][0]["error_origin"],
        "hub"
    );
    hub.inner
        .db
        .execute(
            "UPDATE hub_plugin_services SET service_state_json='{}'",
            &[],
        )
        .unwrap();
    hub.inner.db.execute("INSERT INTO hub_channel_deliveries(plugin_id,principal_id,signal_id,seq,status,delivered_ms,attempts,last_error) VALUES('sample','oidc:alice','signal',1,'in_flight',?,1,'Retry pending')",&[json!(now_ms())]).unwrap();
    let channel = hub.channel_list(&caller).unwrap()["channels"][0].clone();
    assert_eq!(channel["warning"], true);
    assert_eq!(channel["error_origin"], "user");
    hub.shutdown();
    drop(hub);
    std::fs::remove_dir_all(dir).unwrap();
}
#[test]
fn delivery_retry_honors_channel_retry_after() {
    let frame = json!({"ok":false,"retryable":true,"retry_after":120});
    assert_eq!(delivery_transition(&frame, 0, 1000), ("failed", 121_000));
    assert_eq!(
        delivery_transition(&json!({"ok":false,"retryable":true}), 0, 1000),
        ("failed", 3000)
    );
}
#[test]
fn worker_delay_ignores_expired_reservations_on_disabled_bindings() -> Result<(), String> {
    let dir = std::env::temp_dir().join(format!(
        "cito-worker-delay-{}",
        crate::support::random_uuid_v4()
    ));
    let hub = HubEngine::open(&dir)?;
    hub.pause_worker();
    let result = (|| {
        let now = now_ms();
        hub.inner.db.execute(
            "UPDATE hub_meta SET int_val=? WHERE key='last_maintenance_ms'",
            &[json!(now)],
        )?;
        hub.inner.db.execute("INSERT INTO hub_human_channels(principal_id,plugin_id,enabled) VALUES('none#alice','fixture',0)", &[])?;
        hub.inner.db.execute("INSERT INTO hub_channel_deliveries(plugin_id,principal_id,signal_id,seq,status,delivered_ms) VALUES('fixture','none#alice','expired',1,'in_flight',?)", &[json!(now-70_000)])?;
        assert!(hub.worker_delay()? > Duration::from_secs(1));
        hub.inner.db.execute(
            "UPDATE hub_channel_deliveries SET delivered_ms=?",
            &[json!(now - 59_500)],
        )?;
        assert!(
            hub.worker_delay()? < Duration::from_secs(1),
            "An unexpired reservation still supplies a deadline"
        );
        hub.inner.db.execute(
            "UPDATE hub_channel_deliveries SET status='failed',next_retry_ms=?",
            &[json!(now + 500)],
        )?;
        assert!(hub.worker_delay()? < Duration::from_secs(1));
        hub.inner.db.execute(
            "UPDATE hub_channel_deliveries SET next_retry_ms=?",
            &[json!(now - 1)],
        )?;
        assert!(hub.worker_delay()? > Duration::from_secs(1));
        Ok(())
    })();
    hub.shutdown();
    let _ = std::fs::remove_dir_all(dir);
    result
}
#[test]
fn rollback_writes_remain_unknown_and_legacy_signal_keys_stay_readable() -> Result<(), String> {
    let dir = TestDirectory(std::env::temp_dir().join(crate::support::random_uuid_v4()));
    let hub = TestEngine(HubEngine::open(&dir)?);
    // A previous-version writer specifies its columns and does not know ingress.
    let raw = r#"{ "signal_id": "old\u202eleaf" }"#;
    hub.inner.db.execute("INSERT INTO hub_signals(subject,signal_id,created_ms,data) VALUES('cito.signal.node',?,?,CAST(? AS BLOB))", &[json!("old\u{202e}leaf"), json!(now_ms()), json!(raw)])?;
    let read = hub.rpc(
        "stream_get_message",
        &json!({"stream":SIGNALS,"seq":1}),
        None,
    )?;
    assert!(read["remote_ingress"].is_null());
    assert_eq!(read["data_b64"], B64.encode(raw));
    let publish = |data: &str| {
        hub.rpc(
            "js_publish",
            &json!({"subject":"cito.signal.node", "data_b64":B64.encode(data)}),
            None,
        )
    };
    assert!(publish(raw).unwrap_err().starts_with("INVALID_INPUT:"));
    publish(r#"{ "signal_id" : "current" }"#)?;
    assert!(publish(r#"{"signal_id":"current"}"#)
        .unwrap_err()
        .starts_with("INVALID_INPUT:"));
    Ok(())
}

#[test]
fn idle_backlog_and_reservations_do_not_prune_or_write() -> Result<(), String> {
    let dir = std::env::temp_dir().join(format!(
        "cito-maintenance-{}",
        crate::support::random_uuid_v4()
    ));
    let hub = HubEngine::open(&dir)?;
    let lifecycle = hub.inner.lifecycle.lock().map_err(|e| e.to_string())?;
    let result = (|| {
        hub.inner.db.execute("INSERT INTO hub_signals(subject,signal_id,created_ms,data) VALUES('cito.signal.node','old',?,CAST('{}' AS BLOB))", &[json!(now_ms()-2_000_000)])?;
        let plugin = hub_plugins::test_descriptor(&dir, "fixture", vec![], json!({}));
        let changes = || hub.inner.db.query("SELECT total_changes() AS n", &[]);
        let before = changes()?;
        for _ in 0..8 {
            hub.inner.db.transaction(|c| {
                assert!(backlog_from(
                    c,
                    &json!({"name":"consumer","filter_subject":"cito.signal.node","start_seq":1}),
                    None,
                    0,
                    MAX_RPC_BYTES,
                    usize::MAX
                )?["backlog"]
                    .as_array()
                    .is_some_and(Vec::is_empty));
                Ok(())
            })?;
            assert!(hub.reserve_deliveries(&plugin)?.is_empty());
        }
        assert_eq!(
            changes()?,
            before,
            "Read-side idle checks must not issue SQLite cleanup writes"
        );
        assert_eq!(
            hub.inner
                .db
                .query("SELECT COUNT(*) AS n FROM hub_signals", &[])?[0]["n"],
            1
        );
        hub.inner.db.transaction(maintain)?;
        assert_eq!(
            changes()?,
            before,
            "Maintenance must honor its persisted 60-second throttle"
        );
        hub.inner.db.execute(
            "UPDATE hub_meta SET int_val=? WHERE key='last_maintenance_ms'",
            &[json!(now_ms() - 60_001)],
        )?;
        hub.inner.db.transaction(maintain)?;
        assert_eq!(
            hub.inner
                .db
                .query("SELECT COUNT(*) AS n FROM hub_signals", &[])?[0]["n"],
            0
        );
        Ok(())
    })();
    drop(lifecycle);
    hub.shutdown();
    let _ = std::fs::remove_dir_all(dir);
    result
}
#[test]
fn transport_receipt_hints_are_visible_only_to_the_sender_and_target_principals(
) -> Result<(), String> {
    let dir =
        std::env::temp_dir().join(format!("cito-receipt-{}", crate::support::random_uuid_v4()));
    let db = Database::open(&dir.join("hub.sqlite"))?;
    let result = db.transaction(|c| {
        for statement in SCHEMA.split(';').map(str::trim).filter(|s|!s.is_empty()) { c.execute(statement,&[])?; }
        let sender = "https://id.example.com#alice";
        let target = "https://id.example.com#bob";
        c.execute("INSERT INTO hub_kv(key,revision,created_ms,value,principal_id,scope) VALUES('target',1,0,CAST(? AS BLOB),?,'self')", &[json!(json!({"principal_id":target}).to_string()),json!(target)])?;
        c.execute("INSERT INTO hub_signals(subject,signal_id,created_ms,sender_principal_id,data) VALUES('cito.signal.target','signal',?,?,CAST(? AS BLOB))", &[json!(now_ms()),json!(sender),json!(json!({"from":{"principal_id":sender}}).to_string())])?;
        let event = json!({"type":"receipt","seq":1});
        for (principal,allowed) in [(sender,true),(target,true),("https://id.example.com#charlie",false)] {
            assert_eq!(event_allowed(c,&event,Some(&json!({"principal_id":principal})))?,allowed);
        }
        Ok(())
    });
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
    result
}
#[test]
fn sse_keepalive_has_a_calm_cadence_and_never_outlives_authentication() {
    assert_eq!(sse_wait(None, 1000), Duration::from_secs(30));
    assert_eq!(sse_wait(Some(100.0), 1000), Duration::from_secs(30));
    assert_eq!(sse_wait(Some(3.5), 1000), Duration::from_millis(2500));
    assert_eq!(sse_wait(Some(0.0), 1000), Duration::ZERO);
}
#[test]
fn committed_channel_configuration_survives_missing_executable() -> Result<(), String> {
    let dir = std::env::temp_dir().join(format!(
        "cito-channel-commit-{}",
        crate::support::random_uuid_v4()
    ));
    let hub = HubEngine::open(&dir)?;
    *hub.inner.plugins.lock().map_err(|e| e.to_string())? = vec![hub_plugins::test_descriptor(
        &dir,
        "messenger",
        vec![dir.join("unavailable").to_string_lossy().into_owned()],
        json!({"displayName":"Messenger","fields":[{"key":"destination","scope":"user","type":"text","required":true}]}),
    )];
    let caller = json!({"principal_id":"none#alice","owner_user":"alice"});
    let result = hub.rpc(
        "human_channels_configure",
        &json!({"plugin_id":"messenger","enabled":true,"user_config":{"destination":"room"}}),
        Some(&caller),
    )?;
    assert_eq!(result["ok"], true);
    assert_eq!(result["committed"], true);
    assert!(result["maintenance_warning"].is_string(), "{result}");
    let inventory = hub.rpc("human_channels_list", &json!({}), Some(&caller))?;
    assert_eq!(inventory["channels"][0]["enabled"], true);
    assert_eq!(inventory["channels"][0]["warning"], true);
    assert_eq!(inventory["channels"][0]["error_origin"], "hub");
    let health = hub.inner.db.transaction(|c| service(c, "messenger"))?.1;
    assert!(health["poll_error"].is_string());
    let stored = hub
        .inner
        .db
        .query("SELECT user_config_json FROM hub_human_channels", &[])?;
    assert_eq!(parse(&stored[0], "user_config_json")["destination"], "room");
    hub.shutdown();
    std::fs::remove_dir_all(dir).map_err(|e| e.to_string())?;
    Ok(())
}

#[test]
fn retry_reservation_keeps_warning_and_process_stop_clears_poll_health() -> Result<(), String> {
    let dir = std::env::temp_dir().join(format!(
        "cito-channel-health-{}",
        crate::support::random_uuid_v4()
    ));
    let hub = HubEngine::open(&dir)?;
    // Serialize the manually driven channel transitions against the mutation-woken worker.
    let lifecycle = hub.inner.lifecycle.lock().map_err(|e| e.to_string())?;
    *hub.inner.plugins.lock().map_err(|e| e.to_string())? = vec![hub_plugins::test_descriptor(
        &dir,
        "messenger",
        vec![],
        json!({"displayName":"Messenger"}),
    )];
    hub.inner.db.execute("INSERT INTO hub_plugin_services(plugin_id,config_json,service_state_json,updated_ms) VALUES('messenger','{}','{}',0)",&[])?;
    hub.inner.db.execute("INSERT INTO hub_channel_deliveries(plugin_id,principal_id,signal_id,seq,status,attempts,delivered_ms,last_error) VALUES('messenger','none#alice','signal',1,'failed',1,1,'Retry pending')",&[])?;
    let caller = json!({"principal_id":"none#alice","owner_user":"alice"});
    assert_eq!(hub.channel_list(&caller)?["channels"][0]["warning"], true);
    hub.inner
        .db
        .execute("UPDATE hub_channel_deliveries SET status='in_flight'", &[])?;
    let channel = hub.channel_list(&caller)?["channels"][0].clone();
    assert_eq!(channel["warning"], true);
    assert_eq!(channel["detail"], "Retry pending");
    hub.inner.db.execute(
        "UPDATE hub_channel_deliveries SET status='delivered',last_error=NULL",
        &[],
    )?;
    assert_eq!(hub.channel_list(&caller)?["channels"][0]["warning"], false);
    hub.plugin_frame(
        "messenger",
        &json!({"op":"health","error":"Temporary poll failure"}),
    );
    assert_eq!(hub.channel_list(&caller)?["channels"][0]["warning"], true);
    hub.tick_channels()?;
    assert_eq!(hub.channel_list(&caller)?["channels"][0]["warning"], false);
    drop(lifecycle);
    hub.shutdown();
    std::fs::remove_dir_all(dir).map_err(|e| e.to_string())?;
    Ok(())
}
