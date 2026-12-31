use super::*;
use crate::core::http_boundary::{accept_test_client, read_head, DeadlineStream};
use crate::core::http_client::{
    http_request, public_egress_ip, read_response, socket_ready, SocketIo,
};
use std::io::{Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::mpsc;

fn bounded_io(stream: &TcpStream) -> DeadlineStream<'_> {
    DeadlineStream {
        stream,
        until: Instant::now() + Duration::from_secs(3),
    }
}

#[test]
fn rpc_and_sse_use_canonical_hub_request_paths() {
    for (base, prefix) in [
        ("/team", "/team"),
        ("/team/", "/team"),
        ("/team//", "/team"),
        ("/team//.", "/team/"),
        ("/team/ ", "/team/%20"),
        ("/team///", "/team"),
        ("/team-other", "/team-other"),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}{base}", listener.local_addr().unwrap());
        let client = HubClient::new("work".into(), json!({"url":url}), "alice", None);
        let endpoint = client.endpoint();
        assert_eq!(
            crate::core::primitives::canonical_hub_endpoint(endpoint).unwrap(),
            endpoint
        );
        for path in ["/v1/rpc", "/v1/events", "/health", "/.well-known/cito-hub"] {
            let released =
                url::Url::parse(&format!("{}{path}", url.trim_end_matches('/'))).unwrap();
            assert_eq!(
                crate::core::primitives::hub_endpoint_url(endpoint, path).unwrap(),
                released
            );
        }
        let server = thread::Builder::new().spawn(move || {
            for (method, path, content_type, body) in [
                (
                    "POST",
                    "/v1/rpc",
                    "application/json",
                    r#"{"ok":true,"result":{"seen":true}}"#,
                ),
                ("GET", "/v1/events", "text/event-stream", "data: ready\n\n"),
            ] {
                let mut socket = accept_test_client(&listener).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(&mut socket);
                let head = read_head(&mut reader, 16_384).unwrap();
                assert_eq!(head.method, method);
                assert_eq!(head.target, format!("{prefix}{path}"), "{base}");
                let mut request = vec![0; head.length];
                reader.read_exact(&mut request).unwrap();
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
            }
        }).unwrap();
        assert_eq!(
            client.rpc("fixture", &json!({})).unwrap(),
            json!({"seen":true})
        );
        let worker = client.start_events().unwrap();
        let result = server.join();
        client.close();
        worker.join().unwrap();
        result.unwrap();
    }
}

#[test]
fn scoped_reply_publish_requires_advertisement_and_never_downgrades() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = HubClient::new(
        "work".into(),
        json!({"url":format!("http://{}",listener.local_addr().unwrap())}),
        "alice",
        None,
    );
    let signal =
        json!({"in_reply_to":"parent","parent_seq":41,"signal_id":"reply","message":"Thanks"});
    let wire_signal = signal.clone();
    let server = thread::spawn(move || {
        for (op, status, body) in [
            ("account_info", 200, json!({"ok":true,"result":{}})),
            (
                "account_info",
                200,
                json!({"ok":true,"result":{"supports_scoped_reply_grant":true}}),
            ),
            (
                "js_publish",
                403,
                json!({"ok":false,"error":{"code":"FORBIDDEN_TARGET_SCOPE","message":"Denied"}}),
            ),
            (
                "js_publish",
                200,
                json!({"ok":true,"result":{"seq":42,"reply_grant_expires_at_ms":1234}}),
            ),
            (
                "account_info",
                200,
                json!({"ok":true,"result":{"supports_scoped_reply_grant":false}}),
            ),
        ] {
            let mut socket = accept_test_client(&listener).unwrap();
            let mut reader = BufReader::new(bounded_io(&socket));
            let head = read_head(&mut reader, 16_384).unwrap();
            let mut bytes = vec![0; head.length];
            reader.read_exact(&mut bytes).unwrap();
            let req: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(head.target, "/v1/rpc");
            assert_eq!(req["op"], op);
            if op == "js_publish" {
                assert_eq!(
                    req["params"],
                    json!({"subject":"cito.signal.c_target","data":wire_signal,"msg_id":"dedup","scoped_reply":true})
                );
            }
            crate::core::http_boundary::write_json(
                &mut socket,
                status,
                body.to_string().as_bytes(),
            )
            .unwrap();
        }
    });
    let publish = || client.publish_scoped_reply("c_target", &signal, "dedup");
    assert!(!client.supports_scoped_reply_grant());
    client.rpc("account_info", &json!({})).unwrap();
    assert!(publish()
        .unwrap_err()
        .starts_with("FORBIDDEN_TARGET_SCOPE:"));
    client.rpc("account_info", &json!({})).unwrap();
    assert_eq!(client.capabilities()["supports_scoped_reply_grant"], true);
    assert_eq!(publish().unwrap_err(), "FORBIDDEN_TARGET_SCOPE: Denied");
    assert_eq!(publish().unwrap()["reply_grant_expires_at_ms"], 1234);
    client.rpc("account_info", &json!({})).unwrap();
    assert!(!client.supports_scoped_reply_grant());
    assert!(publish().is_err());
    server.join().unwrap();
}

#[test]
fn incomplete_sse_does_not_reset_reconnect_backoff() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = HubClient::new(
        "work".into(),
        json!({"url":format!("http://{}", listener.local_addr().unwrap())}),
        "alice",
        None,
    );
    let headers = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n";
    let open = || {
        let socket = accept_test_client(&listener).unwrap();
        read_head(&mut BufReader::new(bounded_io(&socket)), 16_384).unwrap();
        socket
    };
    let initial = client.event_revision();
    let worker = client.start_events().unwrap();
    for (n, fragment) in [b"data: partial".as_slice(), b"data: partial\r\n"]
        .into_iter()
        .enumerate()
    {
        let peer = open();
        let mut socket = bounded_io(&peer);
        socket.write_all(headers).unwrap();
        socket.write_all(fragment).unwrap();
        drop(peer);
        if n == 1 {
            let disconnected = Instant::now();
            let third = open();
            let elapsed = disconnected.elapsed();
            assert_eq!(
                client.event_revision(),
                initial + 2,
                "only the handshakes invalidate"
            );
            assert!(
                elapsed >= Duration::from_millis(490),
                "truncated frame reset backoff: {elapsed:?}"
            );
            let mut socket = bounded_io(&third);
            socket.write_all(headers).unwrap();
            socket.write_all(b"data: complete\r\n\r\n").unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            while client.event_revision() < initial + 4 {
                assert!(Instant::now() < deadline);
                thread::yield_now();
            }
            client.close();
        }
    }
    worker.join().unwrap();
}

#[test]
fn silent_established_sse_reconnects_without_peer_eof() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = HubClient::new(
        "work".into(),
        json!({"url":format!("http://{}",listener.local_addr().unwrap())}),
        "alice",
        None,
    );
    let worker = client
        .start_events_with(Duration::from_millis(150), HTTP_TLS.clone())
        .unwrap();
    let first = accept_test_client(&listener).unwrap();
    let initial = client.event_revision();
    // A slow handshake may outlast the established-stream cancellation budget.
    thread::sleep(Duration::from_millis(120));
    bounded_io(&first).write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: first\n\n").unwrap();
    client.wait_for_event(initial, Instant::now() + Duration::from_secs(1));
    assert!(client.event_revision() > initial);
    let mut second = accept_test_client(&listener).unwrap();
    read_head(&mut BufReader::new(bounded_io(&second)), 16_384).unwrap();
    assert!(!client.stream_live.load(Ordering::SeqCst));
    // Close through the renewed authority while the original reader awaits headers.
    let mut renewed = HubClient::new("work".into(), client.config.clone(), "alice", None);
    renewed.inherit_authority(&client);
    second
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    renewed.close();
    assert_eq!(second.read(&mut [0; 1]).unwrap(), 0);
    worker.join().unwrap();
}

#[test]
fn oversized_sse_hints_drain_without_reconnect_and_keep_following_events() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (closed, eof) = std::sync::mpsc::channel();
    let server = thread::Builder::new().spawn(move || {
        let peer = accept_test_client(&listener).unwrap();
        let mut socket = bounded_io(&peer);
        let head = read_head(&mut BufReader::new(&mut socket), 16_384).unwrap();
        assert_eq!(head.target, "/v1/events");
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n2\r\nda\r\n4;ext=1\r\nta: \r\n").unwrap();
        // A maximum-codepoint signal expands beyond the bounded line buffer on the wire.
        let chunk = "x".repeat(8191);
        for _ in 0..40 {
            write!(socket, "{:x}\r\n{chunk}\r\n", chunk.len()).unwrap();
        }
        let tail = "\n\ndata: following\n\n";
        write!(socket, "{:x}\r\n{tail}\r\n", tail.len()).unwrap();
        socket.flush().unwrap();
        assert_eq!(socket.read(&mut [0; 1]).unwrap(), 0);
        closed.send(()).unwrap();
    }).unwrap();
    let client = HubClient::new(
        "work".into(),
        json!({"url":format!("http://{address}")}),
        "alice",
        None,
    );
    let observed = client.event_revision();
    let worker = client.start_events().unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while client.event_revision() < observed + 3 {
        assert!(
            Instant::now() < deadline,
            "Oversized and following hints must both invalidate"
        );
        thread::yield_now();
    }
    assert!(client.stream_live.load(Ordering::SeqCst));
    assert_eq!(
        client.reconnect_revision(),
        0,
        "ordinary events are not reconnects"
    );
    client.close();
    eof.recv_timeout(Duration::from_millis(200))
        .expect("close must release the active SSE socket");
    worker.join().unwrap();
    server.join().unwrap();
}

#[test]
fn close_and_drain_drains_embedded_rpc_and_rejects_new_writes() -> Result<(), String> {
    use crate::core::hub::{TestDirectory, TestEngine};
    let dir = TestDirectory(std::env::temp_dir().join(format!(
        "cito-embedded-fence-{}",
        crate::support::random_uuid_v4()
    )));
    let engine = TestEngine(HubEngine::open_with_channels(&dir, "none", false)?);
    let client = HubClient::new(
        "local".into(),
        json!({"url":"local://"}),
        "alice",
        Some(Arc::new(engine.0.clone())),
    );
    let blocker = crate::database::Database::open_existing(&dir.join("hub.sqlite"))?;
    thread::scope(|scope| {
        let (finished, drained) = mpsc::channel();
        let writer = blocker.transaction(|_| {
            let writer =
                scope.spawn(|| client.rpc("kv_put", &json!({"key":"admitted","data":"committed"})));
            let wait = |ready: &dyn Fn() -> bool| {
                let deadline = Instant::now() + Duration::from_secs(2);
                while !ready() {
                    assert!(
                        Instant::now() < deadline,
                        "Embedded RPC fence did not reach the expected state"
                    );
                    thread::sleep(Duration::from_millis(1));
                }
            };
            wait(&|| {
                matches!(
                    client.commit_gate.try_lock(),
                    Err(std::sync::TryLockError::WouldBlock)
                )
            });
            let closing = &client;
            scope.spawn(move || {
                let result = closing.close_and_drain();
                finished.send(result).unwrap();
            });
            wait(&|| client.closed.load(Ordering::Acquire));
            assert!(client
                .rpc(
                    "kv_put",
                    &json!({"key":"rejected","data":"never committed"})
                )
                .is_err());
            assert!(
                matches!(
                    drained.recv_timeout(Duration::from_millis(50)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ),
                "Retirement settled while the admitted RPC was blocked by SQLite"
            );
            Ok(writer)
        })?;
        drained
            .recv_timeout(Duration::from_secs(2))
            .map_err(|err| err.to_string())??;
        assert_eq!(
            blocker.query("SELECT key FROM hub_kv ORDER BY key", &[])?,
            [json!({"key":"admitted"})]
        );
        writer.join().unwrap()?;
        Ok(())
    })
}

#[test]
fn embedded_and_http_events_invalidate_after_commits_and_shutdown_cleanly() {
    for http in [false, true] {
        let dir =
            std::env::temp_dir().join(format!("cito-events-{}", crate::support::random_uuid_v4()));
        let engine = Arc::new(HubEngine::open(&dir).unwrap());
        engine.set_plugin_roots(&[]).unwrap();
        let server = http.then(|| {
            engine
                .start_server(
                    "127.0.0.1",
                    0,
                    super::super::auth::HubAuth::new("none", None, None, None).unwrap(),
                )
                .unwrap()
        });
        let client = HubClient::new(
            "local".into(),
            json!({"url":server.as_ref().map(|s|format!("http://{}",s.address)).unwrap_or_else(||"local://".into()),"authMode":"none"}),
            "alice",
            (!http).then(|| engine.clone()),
        );
        let worker = client.start_events().unwrap();
        let wait = |condition: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !condition() {
                assert!(Instant::now() < deadline, "Event notification timed out");
                thread::sleep(Duration::from_millis(1));
            }
        };
        wait(&|| client.stream_live.load(Ordering::SeqCst));
        // Outlast the network cancellation deadline; it must not tear down a quiet SSE stream.
        if http {
            thread::sleep(Duration::from_millis(1100));
        }
        let observed = client.event_revision();
        let value = STANDARD.encode(json!({"listener_id":"node","harness":"agent","scope":"workspace","principal_id":"none#alice"}).to_string());
        engine
            .rpc(
                "kv_put",
                &json!({"key":"node","data_b64":value}),
                Some(&client.identity),
            )
            .unwrap();
        wait(&|| client.event_revision() > observed);
        assert_eq!(client.directory().unwrap()[0]["listener_id"], "node");
        let start = Instant::now();
        client.close();
        worker.join().unwrap();
        if let Some(server) = server {
            server.shutdown();
        }
        engine.shutdown();
        assert!(start.elapsed() < Duration::from_millis(1500));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn sse_failures_back_off_and_auth_failures_wait_for_reconfiguration() {
    use std::os::fd::AsRawFd;
    for (status, token, role_denial) in [
        (503, Some("first"), false),
        (409, Some("first"), false),
        (401, Some("first"), false),
        (403, Some("first"), false),
        (403, Some("first"), true),
        (401, None, false),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let stop = Arc::new(crate::support::WakePipe::new().unwrap());
        let stopped = stop.clone();
        let (sent, calls) = std::sync::mpsc::channel();
        let server = thread::Builder::new().spawn(move || loop {
            let mut fds = [
                libc::pollfd {
                    fd: listener.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: stopped.read_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            assert!(
                crate::support::poll_until(&mut fds, Some(Instant::now() + Duration::from_secs(5)))
                    .unwrap(),
                "Missing SSE attempt or stop signal"
            );
            if fds[1].revents != 0 {
                break;
            }
            let (peer, _) = listener.accept().unwrap();
            let mut socket = bounded_io(&peer);
            let head = read_head(&mut BufReader::new(&mut socket), 16_384).unwrap();
            assert_eq!(head.target, "/v1/events");
            let body = if role_denial {
                // v0.24 Hub envelope has no separate denial reason field.
                r#"{"ok":false,"error":{"code":"FORBIDDEN","message":"FORBIDDEN: Account lacks required OIDC role"}}"#
            } else {
                ""
            };
            let _ = write!(
                socket,
                "HTTP/1.1 {status} Error\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sent.send(Instant::now()).unwrap();
        }).unwrap();
        let mode = if role_denial {
            "oidc"
        } else if token.is_some() {
            "token"
        } else {
            "none"
        };
        let config = json!({"url":format!("http://{address}"),"token":token,"authMode":mode});
        let client = HubClient::new("work".into(), config.clone(), "alice", None);
        let worker = client.start_events().unwrap();
        let first = calls.recv_timeout(Duration::from_secs(2)).unwrap();
        if matches!(status, 503 | 403 | 409) && !role_denial {
            let second = calls.recv_timeout(Duration::from_secs(2)).unwrap();
            let third = calls.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(second.duration_since(first) >= Duration::from_millis(200));
            assert!(third.duration_since(second) >= Duration::from_millis(450));
            assert!(client.rejection().is_none());
            assert_eq!(client.capabilities()["role_denied"], false);
        } else {
            assert!(
                calls.recv_timeout(Duration::from_millis(600)).is_err(),
                "Permanent rejection must suspend the stream"
            );
            assert_eq!(client.connection_status(), "auth_required");
            assert_eq!(client.rejection().is_some(), token.is_some());
            assert_eq!(client.capabilities()["role_denied"], role_denial);
            let mut replacement = HubClient::new("work".into(), config, "alice", None);
            replacement.set_credentials(Some("replacement".into()), u64::MAX);
            replacement.inherit_authority(&client);
            calls.recv_timeout(Duration::from_secs(1)).unwrap();
        }
        let start = Instant::now();
        client.close();
        worker.join().unwrap();
        assert!(start.elapsed() < Duration::from_millis(100));
        stop.notify();
        server.join().unwrap();
    }
}

#[test]
fn renewal_shares_authority_observations_and_updates_existing_rpc_clients() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = json!({"url":format!("http://{}",listener.local_addr().unwrap()),"authMode":"oidc","token":"old"});
    let old = HubClient::new("work".into(), config.clone(), "alice", None);
    let old_expires_at = crate::plugins::now_ms() / 1000 + 20;
    old.set_credentials(old.bearer(), old_expires_at);
    old.cache_human(
        &json!({"server_now_ms":1000,"record":{"listener_id":"human","human_paused":true}}),
    );
    old.stream_live.store(true, Ordering::SeqCst);
    let mut renewed_profile = config;
    renewed_profile["trust"] = json!("trusted");
    let mut renewed = HubClient::new("work".into(), renewed_profile, "alice", None);
    let token = "a".repeat(32 * 1024);
    renewed.set_credentials(Some(token.clone()), old_expires_at + 300);
    renewed.inherit_authority(&old);
    assert!(Arc::ptr_eq(&old.closed, &renewed.closed));
    assert_eq!(old.route_trust(), crate::core::config::HubTrust::Trusted);
    assert!(Arc::ptr_eq(&old.event_revision, &renewed.event_revision));
    assert!(Arc::ptr_eq(&old.event_wait, &renewed.event_wait));
    assert!(Arc::ptr_eq(&old.directory_cache, &renewed.directory_cache));
    assert_eq!(renewed.cached_directory()[0]["human_paused"], true);
    assert!(renewed.stream_live.load(Ordering::SeqCst));
    old.reject_request(Some("old"), false);
    assert!(
        renewed.auth_valid(),
        "A delayed rejection cannot reject new credentials"
    );
    let server = thread::Builder::new()
        .spawn(move || {
            let mut socket = crate::core::http_boundary::accept_test_client(&listener).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(&mut socket);
            let head = crate::core::http_boundary::read_head(&mut reader, 65_536).unwrap();
            assert_eq!(head.headers["authorization"], format!("Bearer {token}"));
            let mut request = vec![0; head.length];
            reader.read_exact(&mut request).unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&request).unwrap(),
                json!({"op":"fixture","params":{}})
            );
            let body = r#"{"ok":true,"result":{}}"#;
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        })
        .unwrap();
    old.rpc("fixture", &json!({})).unwrap();
    server.join().unwrap();
    renewed.reject_request(renewed.bearer().as_deref(), false);
    assert_eq!(renewed.connection_status(), "auth_required");

    // Refuse an oversized renewal before opening another RPC or event connection.
    let mut oversized = renewed.bearer().unwrap();
    oversized.push('x');
    renewed.set_credentials(Some(oversized), renewed.expires_at());
    renewed.inherit_authority(&old);
    assert!(old
        .rpc("fixture", &json!({}))
        .unwrap_err()
        .starts_with("INVALID_INPUT:"));
    let url = url::Url::parse(old.config["url"].as_str().unwrap()).unwrap();
    assert!(
        matches!(old.open_events(&url, renewed.bearer().as_deref(), &HTTP_TLS, &|| false, Duration::from_secs(1)), Err(e) if e.kind() == io::ErrorKind::InvalidInput)
    );
}

#[test]
fn rpc_stream_and_observation_capabilities_do_not_overwrite_each_other() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = HubClient::new(
        "work".into(),
        json!({"url":format!("http://{}",listener.local_addr().unwrap()),"authMode":"none","token":"unused-token"}),
        "alice",
        None,
    );
    let (fixture, _) = fixture("127.0.0.1", false);
    let identity = client.identity.clone();
    let params = json!({"expected_control_revision":1,"paused":true});
    let update = params.clone();
    let server = thread::Builder::new().spawn(move || {
        // Only simulate the split outage: the listener closes while SSE stays live.
        for (op, params) in [
            ("human_inbox_update", update),
            ("kv_snapshot", json!({"after_key":null})),
        ] {
            let result = fixture.engine.rpc(op, &params, Some(&identity)).unwrap();
            serve_rpc(
                &listener,
                op,
                &params,
                200,
                &json!({"ok":true,"result":result}),
            );
        }
        let peer = accept_test_client(&listener).unwrap();
        drop(listener);
        let mut stream = bounded_io(&peer);
        let head = read_head(&mut BufReader::new(&mut stream), 16_384).unwrap();
        assert!(!head.headers.contains_key("authorization"));
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: ready\n\n")
            .unwrap();
        assert_eq!(stream.read(&mut [0; 1]).unwrap(), 0);
    }).unwrap();
    let updated = client.human_request("human_inbox_update", &params).unwrap();
    assert_eq!(updated["record"]["human_paused"], true);
    assert!(client.human_observation_current(Instant::now()));
    assert_eq!(client.capabilities()["observation_current"], false);
    assert_eq!(
        client.directory().unwrap()[0]["listener_id"],
        updated["record"]["listener_id"]
    );
    assert_eq!(client.connection_status(), "connected");
    assert_eq!(client.capabilities()["observation_current"], true);
    let revision = client.event_revision();
    let worker = client.start_events().unwrap();
    client.wait_for_event(revision, Instant::now() + Duration::from_secs(2));
    assert!(client.rpc("fixture", &json!({})).is_err());
    let state = client.capabilities();
    assert_eq!(state["status"], "connected");
    assert_eq!(state["rpc_status"], "disconnected");
    assert_eq!(state["sse_live"], true);
    assert_eq!(state["observation_current"], true);
    assert_eq!(
        client
            .capabilities_at(Instant::now() + Duration::from_secs(60))
            .into_json()["observation_current"],
        false
    );
    client.close();
    worker.join().unwrap();
    server.join().unwrap();
    assert_eq!(client.connection_status(), "disconnected");
    assert_eq!(client.capabilities()["observation_current"], true);
}

#[test]
fn human_cache_projection_uses_monotonic_hub_time_without_waiting_for_network_writers() {
    let (_fixture, client) = fixture("127.0.0.1", false);
    let attached = client.human_request("human_device_attach", &json!({
        "host_id":"laptop","host_name":"Laptop","channel_id":"laptop:human","binding_generation":1,"owner_token":"owner"
    })).unwrap();
    assert_eq!(
        client.cached_directory()[0]["listener_id"],
        attached["record"]["listener_id"]
    );
    let before = client.server_now();
    client.observe_server_clock(&json!({"server_now_ms":1}));
    assert!(
        client.server_now() >= before,
        "A delayed response cannot roll the observed Hub clock backward"
    );
    let writer = client.directory_updates.lock().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let rows = thread::scope(|scope| {
        scope.spawn(|| tx.send(client.cached_directory()).unwrap());
        let rows = rx.recv_timeout(Duration::from_millis(200));
        drop(writer);
        rows.expect("Cached UI projections must not wait for an in-flight network writer")
    });
    assert_eq!(rows.len(), 1);
    assert_eq!(
        super::super::lease::evaluate_node_lease(&rows[0], u64::MAX),
        "ACTIVE"
    );
}

struct Fixture {
    engine: Arc<HubEngine>,
    server: super::super::hub::HubServer,
    dir: PathBuf,
    tls: Option<(Arc<AtomicBool>, thread::JoinHandle<()>)>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let joined = self.tls.take().map(|(stop, worker)| {
            stop.store(true, Ordering::SeqCst);
            worker.join()
        });
        self.server.shutdown();
        self.engine.shutdown();
        std::fs::remove_dir_all(&self.dir).unwrap();
        if let Some(Err(panic)) = joined {
            if !thread::panicking() {
                std::panic::resume_unwind(panic);
            }
        }
    }
}
fn loopback_tls() -> (Arc<rustls::ServerConfig>, Arc<rustls::ClientConfig>) {
    let cert = rustls::pki_types::CertificateDer::from(
        include_bytes!("../../tests/hub/fixtures/localhost-cert.der").to_vec(),
    );
    let key = include_str!("../../tests/hub/fixtures/localhost-key.pem")
        .lines()
        .filter(|line| !line.starts_with("---"))
        .collect::<String>();
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(STANDARD.decode(key).unwrap());
    let server = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert.clone()], key.into())
        .unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert).unwrap();
    let tls = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    (Arc::new(server), Arc::new(tls))
}
#[test]
fn egress_blocks_non_public_addresses_in_both_ip_families() {
    for ip in [
        "0.0.0.0",
        "0.1.2.3",
        "10.255.255.255",
        "100.64.0.1",
        "100.127.255.255",
        "127.0.0.1",
        "169.254.169.254",
        "172.16.0.0",
        "172.31.255.255",
        "192.168.0.1",
        "192.0.0.1",
        "192.0.2.1",
        "192.88.99.1",
        "198.18.0.1",
        "198.19.255.255",
        "198.51.100.1",
        "203.0.113.1",
        "224.0.0.1",
        "239.255.255.255",
        "240.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "::ffff:127.0.0.1",
        "::ffff:169.254.169.254",
        "64:ff9b::1",
        "fc00::1",
        "fd00::1",
        "fe80::1",
        "febf::1",
        "fec0::1",
        "ff02::1",
        "2001:2::1",
        "2001:db8::1",
        "2002::1",
        "3ffe::1",
        "3fff:fff::1",
    ] {
        let ip = ip.parse().unwrap();
        assert!(!public_egress_ip(ip), "{ip}");
        if let IpAddr::V4(v4) = ip {
            assert!(!public_egress_ip(v4.to_ipv6_mapped().into()), "mapped {ip}");
        }
    }
    for ip in [
        "100.63.255.255",
        "100.128.0.0",
        "172.15.255.255",
        "172.32.0.0",
        "2001:4860::1",
        "::ffff:8.8.8.8",
    ] {
        assert!(public_egress_ip(ip.parse().unwrap()), "{ip}");
    }
}

#[test]
fn egress_url_admission_and_status_redaction() {
    let client = EgressClient::default();
    for raw in [
        "http://hub.example.com/path",
        "https://user@hub.example.com/",
        "https://:secret@hub.example.com/",
        "https://hub.example.com/#hidden",
    ] {
        let url = url::Url::parse(raw).unwrap();
        assert_eq!(
            client
                .post_with_lookup(&url, &[], b"", |_| panic!("resolved invalid URL"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }
    let url =
        url::Url::parse("https://user:secret@[::1]:9443/path?token=private#fragment").unwrap();
    assert_eq!(redacted_egress_url(&url), "https://[::1]:9443/path");
    let local = url::Url::parse("https://[::ffff:127.0.0.1]/").unwrap();
    assert_eq!(
        client.post(&local, &[], b"").unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
}

#[test]
fn egress_validates_all_candidates_before_opening_any_socket() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let first = listener.local_addr().unwrap();
    let (_, tls) = loopback_tls();
    let client = EgressClient::for_loopback_tests(tls);
    let url = url::Url::parse("https://localhost/").unwrap();
    let error = client
        .post_with_lookup(&url, &[], b"", |_| {
            Ok(vec![first, "169.254.169.254:443".parse().unwrap()])
        })
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}

#[test]
fn egress_posts_to_pinned_socket_with_original_sni_and_never_redirects() {
    let (config, tls) = loopback_tls();
    let client = EgressClient::for_loopback_tests(tls);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let redirect = TcpListener::bind("127.0.0.1:0").unwrap();
    let location = format!(
        "https://localhost:{}/other",
        redirect.local_addr().unwrap().port()
    );
    // The URL port deliberately differs from the resolved socket: resolving again
    // cannot reach this server. The fixture certificate covers localhost, not its IP.
    let authority = format!("localhost:{}", redirect.local_addr().unwrap().port());
    let url = url::Url::parse(&format!("https://{authority}/path?key=example")).unwrap();
    let rejected = TcpListener::bind("127.0.0.1:0").unwrap();
    let rejected_addr = rejected.local_addr().unwrap();
    let server = thread::Builder::new()
        .spawn(move || {
            for status in [200, 307, 429, 201] {
                // TCP succeeds on the first address but TLS fails before the POST.
                let mut first = accept_test_client(&rejected).unwrap();
                let mut hello = [0; 5];
                bounded_io(&first).read_exact(&mut hello).unwrap();
                assert_eq!(hello[0], 22);
                first.write_all(b"not TLS").unwrap();
                drop(first);
                let socket = accept_test_client(&listener).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut tls = rustls::StreamOwned::new(
                    rustls::ServerConnection::new(config.clone()).unwrap(),
                    socket,
                );
                let mut reader = BufReader::new(&mut tls);
                let head = read_head(&mut reader, 4096).unwrap();
                assert_eq!(head.method, "POST");
                assert_eq!(head.target, "/path?key=example");
                assert_eq!(head.headers["host"], authority);
                assert_eq!(head.headers["content-type"], "application/json");
                let mut body = vec![0; head.length];
                reader.read_exact(&mut body).unwrap();
                assert_eq!(body, b"{}");
                assert_eq!(tls.conn.server_name(), Some("localhost"));
                match status {
                    307 => write!(
                    tls,
                    "HTTP/1.1 307 Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\n\r\n"
                )
                    .unwrap(),
                    429 => tls
                        .write_all(
                            b"HTTP/1.1 429 Limited\r\nRetry-After: 2\r\nContent-Length: 0\r\n\r\n",
                        )
                        .unwrap(),
                    _ => {
                        // Chunked framing tests the decoded byte cap, not just Content-Length.
                        write!(
                            tls,
                            "HTTP/1.1 {status} OK\r\nTransfer-Encoding: chunked\r\n\r\n10000\r\n"
                        )
                        .unwrap();
                        tls.write_all(&[b'x'; 65_536]).unwrap();
                        tls.write_all(if status == 200 {
                            b"\r\n0\r\n\r\n"
                        } else {
                            b"\r\n1\r\ny\r\n0\r\n\r\n"
                        })
                        .unwrap();
                    }
                }
                tls.flush().unwrap();
            }
        })
        .unwrap();
    let post = || {
        client.post_with_lookup(
            &url,
            &[("Content-Type", "application/json")],
            b"{}",
            |deadline| {
                assert!(deadline.at <= Instant::now() + Duration::from_secs(5));
                Ok(vec![rejected_addr, address])
            },
        )
    };
    assert!(matches!(post().unwrap(), EgressResponse::Success(body) if body == vec![b'x'; 65_536]));
    assert!(matches!(
        post().unwrap(),
        EgressResponse::Rejected { status: 307, .. }
    ));
    redirect.set_nonblocking(true).unwrap();
    assert_eq!(
        redirect.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert!(
        matches!(post().unwrap(), EgressResponse::Rejected { status: 429, retry_after: Some(delay) } if delay == "2")
    );
    assert_eq!(post().unwrap_err().kind(), io::ErrorKind::FileTooLarge);
    server.join().unwrap();
}

#[test]
fn egress_cancellable_post_aborts_stalled_tls_handshake() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = url::Url::parse(&format!("https://{}/", listener.local_addr().unwrap())).unwrap();
    let (_, tls) = loopback_tls();
    let client = EgressClient::for_loopback_tests(tls);
    let cancelled = AtomicBool::new(false);
    let (sent, received) = mpsc::channel();

    thread::scope(|scope| {
        scope.spawn(|| {
            let result =
                client.post_cancellable(&url, &[], b"", &|| cancelled.load(Ordering::Relaxed));
            sent.send(result).unwrap();
        });

        let mut peer = crate::core::http_boundary::accept_test_client(&listener).unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut hello = [0; 6];
        peer.read_exact(&mut hello).unwrap();
        assert_eq!(hello[0], 22, "expected a TLS handshake record");
        assert_eq!(hello[5], 1, "expected ClientHello");

        // Keep the socket open without replying so only cancellation can end the wait.
        let budget = Duration::from_millis(200);
        let start = Instant::now();
        cancelled.store(true, Ordering::Relaxed);
        let result = received.recv_timeout(budget);
        let elapsed = start.elapsed();
        drop(peer);

        let error = result
            .expect("POST did not abort within 200ms")
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
        assert!(elapsed < budget, "cancellation took {elapsed:?}");
    });
}

#[test]
fn https_events_require_a_trusted_certificate_for_the_requested_host() {
    let (server_config, fixture_trust) = loopback_tls();
    // The fixture certificate is self-signed and covers localhost, not the IP literal.
    for (host, trust) in [("localhost", &*HTTP_TLS), ("127.0.0.1", &fixture_trust)] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = url::Url::parse(&format!(
            "https://{host}:{}/v1/events",
            listener.local_addr().unwrap().port()
        ))
        .unwrap();
        let config = server_config.clone();
        let server = thread::Builder::new()
            .spawn(move || {
                let socket = crate::core::http_boundary::accept_test_client(&listener).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut tls = rustls::StreamOwned::new(
                    rustls::ServerConnection::new(config).unwrap(),
                    socket,
                );
                assert!(
                    !matches!(tls.read(&mut [0]), Ok(1)),
                    "Received application data before authentication"
                );
            })
            .unwrap();
        let client = HubClient::new("work".into(), json!({}), "alice", None);
        let error = client
            .open_events(
                &url,
                Some("private"),
                trust,
                &|| false,
                Duration::from_secs(1),
            )
            .err()
            .expect("TLS peer must be rejected");
        client.close();
        server.join().unwrap();
        assert!(
            matches!(
                error
                    .get_ref()
                    .and_then(|e| e.downcast_ref::<rustls::Error>()),
                Some(rustls::Error::InvalidCertificate(_))
            ),
            "{error}"
        );
    }
}

#[test]
fn https_events_resume_a_chunk_size_split_across_a_read_timeout() {
    let (config, tls) = loopback_tls();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = url::Url::parse(&format!(
        "https://localhost:{}/v1/events",
        listener.local_addr().unwrap().port()
    ))
    .unwrap();
    let (resume, timed_out) = std::sync::mpsc::channel();
    let server = thread::Builder::new().spawn(move || {
        let socket = crate::core::http_boundary::accept_test_client(&listener).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut tls =
            rustls::StreamOwned::new(rustls::ServerConnection::new(config).unwrap(), socket);
        crate::core::http_boundary::read_head(&mut BufReader::new(&mut tls), 16_384).unwrap();
        tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n1").unwrap();
        tls.flush().unwrap();
        // Release the suffix only after the client actually encountered a timeout.
        timed_out.recv_timeout(Duration::from_secs(3)).unwrap();
        tls.write_all(b"0\r\ndata: received\n\n\r\n0\r\n\r\n")
            .unwrap();
        tls.flush().unwrap();
    }).unwrap();
    let client = HubClient::new("work".into(), json!({}), "alice", None);
    let idle = Duration::from_millis(180);
    let response = client
        .open_events(&url, None, &tls, &|| false, idle)
        .unwrap();
    assert_eq!(response.status, 200);
    let mut body = response.body;
    let start = Instant::now();
    let error = body.read(&mut [0; 64]).unwrap_err();
    assert!(start.elapsed() >= idle, "no periodic idle wakeups");
    assert!(matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    ));
    resume.send(()).unwrap();
    server.join().unwrap();
    let mut payload = String::new();
    body.read_to_string(&mut payload).unwrap();
    assert_eq!(payload, "data: received\n\n");
}
#[test]
fn close_releases_quiet_https_subscription_within_budget() {
    for wake_only in [false, true] {
        let (config, tls_config) = loopback_tls();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "https://localhost:{}",
            listener.local_addr().unwrap().port()
        );
        let server = thread::Builder::new().spawn(move || {
        let socket = crate::core::http_boundary::accept_test_client(&listener).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut tls =
            rustls::StreamOwned::new(rustls::ServerConnection::new(config).unwrap(), socket);
        let head =
            crate::core::http_boundary::read_head(&mut BufReader::new(&mut tls), 16_384).unwrap();
        assert_eq!(head.target, "/v1/events");
        tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: ready\n\n").unwrap();
        tls.flush().unwrap();
        // close() shuts down the underlying TCP socket even during a quiet TLS read.
        assert_eq!(tls.sock.read(&mut [0; 1]).unwrap(), 0);
    }).unwrap();
        let client = HubClient::new("work".into(), json!({"url":url}), "alice", None);
        let revision = client.event_revision();
        let worker = client
            .start_events_with(Duration::from_secs(90), tls_config)
            .unwrap();
        client.wait_for_event(revision, Instant::now() + Duration::from_secs(2));
        assert!(client.event_revision() > revision);
        let start = Instant::now();
        // Wake the stream without setting closed: only the pipe can break this
        // quiet read before its 90-second idle deadline.
        if wake_only {
            client.event_wake.lock().unwrap().as_ref().unwrap().notify();
        } else {
            client.close();
        }
        server.join().unwrap();
        client.close();
        worker.join().unwrap();
        assert!(start.elapsed() < Duration::from_millis(200));
    }
}
fn fixture(bind: &str, https: bool) -> (Fixture, HubClient) {
    let dir =
        std::env::temp_dir().join(format!("cito-backlog-{}", crate::support::random_uuid_v4()));
    let engine = Arc::new(HubEngine::open(&dir).unwrap());
    let server = engine
        .start_server(
            bind,
            0,
            super::super::auth::HubAuth::new("none", None, None, None).unwrap(),
        )
        .unwrap();
    let mut f = Fixture {
        engine,
        server,
        dir,
        tls: None,
    };
    let mut url = format!("http://{}", f.server.address);
    let mut client_tls = HTTP_TLS.clone();
    if https {
        let (config, tls) = loopback_tls();
        client_tls = tls;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        url = format!(
            "https://localhost:{}",
            listener.local_addr().unwrap().port()
        );
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let target = f.server.address;
        let worker = thread::Builder::new().spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                let socket = match listener.accept() {
                    Ok((socket, _)) => socket,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    Err(e) => panic!("{e}"),
                };
                socket.set_nonblocking(false).unwrap();
                let mut tls = rustls::StreamOwned::new(
                    rustls::ServerConnection::new(config.clone()).unwrap(),
                    bounded_io(&socket),
                );
                let mut reader = BufReader::new(&mut tls);
                let mut head = read_head(&mut reader, 65_536).unwrap();
                assert!(head.length as u64 <= RPC_BODY_LIMIT);
                let mut body = vec![0; head.length];
                reader.read_exact(&mut body).unwrap();
                drop(reader);
                let input: Value = serde_json::from_slice(&body).unwrap();
                if matches!(
                    input["op"].as_str(),
                    Some("fixture_short" | "fixture_oversized")
                ) {
                    let length = if input["op"] == "fixture_short" {
                        2
                    } else {
                        RPC_BODY_LIMIT + 1
                    };
                    write!(
                        tls,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        length
                    )
                    .unwrap();
                    if input["op"] == "fixture_short" {
                        tls.write_all(b"x").unwrap();
                        tls.conn.send_close_notify();
                        tls.flush().unwrap();
                    }
                    continue;
                }
                if matches!(input["op"].as_str(), Some("fixture_error" | "fixture_null")) {
                    let response = if input["op"] == "fixture_error" {
                        json!({"ok":false,"error":{"code":"FORBIDDEN","message":"Request denied"}})
                    } else {
                        json!({"ok":true,"error":null,"result":{"value":"accepted"}})
                    };
                    let body = response.to_string();
                    write!(
                        tls,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                    .unwrap();
                    tls.conn.send_close_notify();
                    tls.flush().unwrap();
                    continue;
                }
                let peer = TcpStream::connect_timeout(&target, Duration::from_secs(2)).unwrap();
                let mut upstream = bounded_io(&peer);
                write!(upstream, "{} {} HTTP/1.1\r\n", head.method, head.target).unwrap();
                head.headers.insert("host".into(), target.to_string());
                for (name, value) in head.headers {
                    write!(upstream, "{name}: {value}\r\n").unwrap();
                }
                upstream.write_all(b"\r\n").unwrap();
                upstream.write_all(&body).unwrap();
                let mut response = Vec::new();
                upstream.read_to_end(&mut response).unwrap();
                tls.write_all(&response).unwrap();
                tls.conn.send_close_notify();
                tls.flush().unwrap();
            }
        }).unwrap();
        f.tls = Some((stop, worker));
    }
    let mut client = HubClient::new("work".into(), json!({"url":url}), "alice", None);
    client.tls = client_tls;
    (f, client)
}

#[test]
fn slot_close_fences_http_write_on_an_already_connected_socket() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = HubClient::new("work".into(), json!({}), "alice", None);
    let cancelled = || client.request_cancelled();
    let deadline = HttpDeadline {
        at: Instant::now() + Duration::from_secs(2),
        connect_at: None,
        cancelled: Some(&cancelled),
    };
    let mut transport = SocketIo::open(
        deadline,
        Some(&client.event_wait.0),
        |_| Ok(vec![listener.local_addr()?]),
        None,
    )
    .unwrap();
    let mut server = accept_test_client(&listener).unwrap();
    server
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    client.close();
    assert_eq!(
        transport
            .write_all(b"POST /v1/rpc HTTP/1.1\r\n")
            .unwrap_err()
            .kind(),
        io::ErrorKind::ConnectionAborted
    );
    drop(transport);
    assert_eq!(server.read(&mut [0]).unwrap(), 0);
}

#[test]
fn slot_close_cancels_https_rpc_during_handshake_before_request_write() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let (_, tls) = loopback_tls();
    let mut client = HubClient::new(
        "work".into(),
        json!({"url":format!("https://localhost:{}", listener.local_addr().unwrap().port())}),
        "alice",
        None,
    );
    client.tls = tls;
    let (sent, received) = mpsc::channel();
    let worker = client.clone();
    let thread = thread::Builder::new()
        .spawn(move || sent.send(worker.rpc("fixture", &json!({}))).unwrap())
        .unwrap();
    let mut peer = crate::core::http_boundary::accept_test_client(&listener).unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let mut record = [0; 5];
    peer.read_exact(&mut record).unwrap();
    assert_eq!(record[0], 22, "expected a TLS handshake record");
    let size = u16::from_be_bytes([record[3], record[4]]);
    let mut hello = vec![0; usize::from(size)];
    peer.read_exact(&mut hello).unwrap();
    assert_eq!(hello[0], 1, "expected ClientHello");
    client.close();
    let outcome = received.recv_timeout(Duration::from_secs(1));
    drop(peer);
    thread.join().unwrap();
    let error = outcome.unwrap().unwrap_err();
    assert!(
        error.starts_with("HUB_UNAVAILABLE: ") && error.contains("cancelled"),
        "{error}"
    );
}

#[test]
fn progressing_http_and_https_headers_cannot_extend_the_prelude_deadline() {
    fn drip(mut server: impl Read + Write) {
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            server.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
        }
        assert!(request.starts_with(b"GET /fixture HTTP/1.1\r\n"));
        server
            .write_all(b"HTTP/1.1 200 OK\r\nX-Progress: ")
            .unwrap();
        server.flush().unwrap();
        for _ in 0..75 {
            if server.write_all(b"x").and_then(|_| server.flush()).is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(15));
        }
        let _ = server.write_all(b"\r\nContent-Length: 0\r\n\r\n");
    }
    for https in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (server_tls, client_tls) = loopback_tls();
        let (scheme, host) = if https {
            ("https", "localhost")
        } else {
            ("http", "127.0.0.1")
        };
        let url = url::Url::parse(&format!(
            "{scheme}://{host}:{}/fixture",
            listener.local_addr().unwrap().port()
        ))
        .unwrap();
        let server = thread::Builder::new()
            .spawn(move || {
                let socket = crate::core::http_boundary::accept_test_client(&listener).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                if https {
                    drip(rustls::StreamOwned::new(
                        rustls::ServerConnection::new(server_tls).unwrap(),
                        socket,
                    ));
                } else {
                    drip(socket);
                }
            })
            .unwrap();
        let start = Instant::now();
        let result = exchange(
            &url,
            "GET",
            &[],
            None,
            HttpDeadline::uncancelled(start + Duration::from_millis(350)),
            &client_tls,
            None,
        );
        let elapsed = start.elapsed();
        let error = result.err().expect("Response prelude should time out");
        server.join().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut, "{scheme}: {error}");
        assert!(
            elapsed < Duration::from_millis(900),
            "{scheme}: {elapsed:?}"
        );
    }
}

#[test]
fn informational_responses_share_one_budget_and_preserve_buffered_final_headers() {
    let hints = "HTTP/1.1 103 Early Hints\r\nLink: </test>\r\n\r\n";
    let final_head = "HTTP/1.1 401 Unauthorized\r\nContent-Length: 4\r\n\r\ndeny";
    let wire = format!("HTTP/1.1 100 Continue\r\n\r\n{hints}{hints}{final_head}");
    let response = read_response(wire.as_bytes()).unwrap();
    assert_eq!(response.status, 401);
    assert_eq!(response.read_body(4).unwrap(), b"deny");
    for invalid in [
        hints.to_owned(),
        format!("{}{final_head}", hints.repeat(2000)),
        format!("HTTP/1.1 101 Switching Protocols\r\n\r\n{final_head}"),
    ] {
        assert!(read_response(invalid.as_bytes()).is_err());
    }
}

#[test]
fn response_body_budget_applies_to_all_framing_modes() {
    for (wire, expected) in [
        ("Content-Length: 4\r\n\r\nbody", b"body".as_slice()),
        (
            "Transfer-Encoding: chunked\r\n\r\n2\r\nbo\r\n2\r\ndy\r\n0\r\nX-End: ok\r\n\r\n",
            b"body".as_slice(),
        ),
        ("\r\nbody", b"body".as_slice()),
    ] {
        let response = format!("HTTP/1.1 200 OK\r\n{wire}");
        assert_eq!(
            read_response(response.as_bytes())
                .unwrap()
                .read_body(4)
                .unwrap(),
            expected
        );
        assert_eq!(
            read_response(response.as_bytes())
                .unwrap()
                .read_body(3)
                .unwrap_err()
                .kind(),
            io::ErrorKind::FileTooLarge
        );
    }
}

#[test]
fn https_rpc_extracts_error_envelopes_and_accepts_null_error() {
    let (_fixture, client) = fixture("127.0.0.1", true);
    assert_eq!(
        client.rpc("fixture_error", &json!({})).unwrap_err(),
        "FORBIDDEN: Request denied"
    );
    assert_eq!(
        client.rpc("fixture_null", &json!({})).unwrap()["value"],
        "accepted"
    );
}
#[test]
fn https_transport_failures_mark_rpc_disconnected() {
    let (fixture, client) = fixture("127.0.0.1", true);
    for op in ["fixture_short", "fixture_oversized"] {
        client.rpc("fixture_null", &json!({})).unwrap();
        assert_eq!(client.capabilities()["rpc_status"], "connected");
        assert_eq!(
            client.reconnect_revision(),
            u64::from(op == "fixture_oversized")
        );
        let error = client.rpc(op, &json!({})).unwrap_err();
        assert!(error.starts_with("HUB_UNAVAILABLE: "), "{error}");
        if op == "fixture_oversized" {
            assert!(error.contains("exceeds frame limit"), "{error}");
        }
        assert_eq!(client.capabilities()["rpc_status"], "disconnected");
    }
    client.rpc("fixture_null", &json!({})).unwrap();
    assert_eq!(client.reconnect_revision(), 2);
    drop(fixture);
    assert!(client
        .rpc("fixture_null", &json!({}))
        .unwrap_err()
        .starts_with("HUB_UNAVAILABLE: "));
    assert_eq!(client.capabilities()["rpc_status"], "disconnected");
}
// Check the outgoing RPC as well as its response, including the cursor used for later pages.
fn serve_rpc(listener: &TcpListener, op: &str, params: &Value, status: u16, response: &Value) {
    use std::os::fd::AsRawFd;
    let mut fds = [libc::pollfd {
        fd: listener.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    }];
    crate::support::poll_until(&mut fds, Some(Instant::now() + Duration::from_secs(3))).unwrap();
    assert_ne!(fds[0].revents, 0, "Missing {op} request");
    let (peer, _) = listener.accept().unwrap();
    let mut socket = bounded_io(&peer);
    let mut reader = BufReader::new(&mut socket);
    let head = crate::core::http_boundary::read_head(&mut reader, 16_384).unwrap();
    assert!(!head.headers.contains_key("authorization"));
    let mut body = vec![0; head.length];
    reader.read_exact(&mut body).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        json!({"op":op,"params":params})
    );
    let raw = response.to_string();
    write!(
        socket,
        "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{raw}",
        raw.len()
    )
    .unwrap();
}

#[test]
fn http_rpc_response_status_and_error_envelopes() {
    for (status, body, expected, state) in [
        (
            200,
            json!({"ok":true,"error":null,"result":{"value":"accepted"}}),
            Ok(json!({"value":"accepted"})),
            "connected",
        ),
        (
            200,
            json!({"error":{"code":"FORBIDDEN","message":"Denied"}}),
            Err("FORBIDDEN: Denied"),
            "connected",
        ),
        (
            200,
            json!({"ok":false,"message":"Retry"}),
            Err("HUB_UNAVAILABLE: Retry"),
            "disconnected",
        ),
        (
            200,
            json!({}),
            Err("HUB_UNAVAILABLE: Invalid Hub RPC envelope"),
            "disconnected",
        ),
        (
            200,
            json!({"ok":true}),
            Err("HUB_UNAVAILABLE: Missing Hub RPC result"),
            "disconnected",
        ),
        (
            200,
            json!({"ok":true,"result":null,"error":{"code":"CONTROL_REVISION_CONFLICT"}}),
            Err("HUB_UNAVAILABLE: Invalid Hub RPC envelope"),
            "disconnected",
        ),
        (
            401,
            json!({}),
            Err("UNAUTHORIZED: Hub rejected request"),
            "auth_required",
        ),
        (
            401,
            json!({"error":{"code":"HUB_UNAVAILABLE","message":"Retry"}}),
            Err("UNAUTHORIZED: Retry"),
            "auth_required",
        ),
        (
            403,
            json!({"error":{"code":"HUB_UNAVAILABLE","message":"HUB_UNAVAILABLE: Retry"}}),
            Err("FORBIDDEN: HUB_UNAVAILABLE: Retry"),
            "connected",
        ),
        (
            403,
            json!({"error":{"code":"CONTROL_REVISION_CONFLICT","message":"Retry","snapshot":{}}}),
            Err("FORBIDDEN: Retry"),
            "connected",
        ),
        (
            403,
            json!({"error":{"code":"FORBIDDEN_TARGET_SCOPE","message":"Private"}}),
            Err("FORBIDDEN_TARGET_SCOPE: Private"),
            "connected",
        ),
        (
            403,
            json!({"error":{}}),
            Err("FORBIDDEN: Hub rejected request"),
            "disconnected",
        ),
        (
            403,
            json!({}),
            Err("FORBIDDEN: Hub rejected request"),
            "disconnected",
        ),
        (
            500,
            json!({"message":"Retry"}),
            Err("HUB_UNAVAILABLE: Retry"),
            "disconnected",
        ),
        (
            500,
            json!({"error":{"code":"INTERNAL_ERROR","message":"Temporary failure"}}),
            Err("INTERNAL_ERROR: Temporary failure"),
            "disconnected",
        ),
        (
            503,
            json!({"error":{"code":"UNAVAILABLE","message":"Busy"}}),
            Err("UNAVAILABLE: Busy"),
            "disconnected",
        ),
        (
            200,
            json!({"error":{"code":"AUTH_UNAVAILABLE","message":"Retry"}}),
            Err("AUTH_UNAVAILABLE: Retry"),
            "disconnected",
        ),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::Builder::new()
            .spawn(move || serve_rpc(&listener, "fixture", &json!({}), status, &body))
            .unwrap();
        let client = HubClient::new(
            "work".into(),
            json!({"url":format!("http://{address}")}),
            "alice",
            None,
        );
        let actual = client.rpc("fixture", &json!({}));
        server.join().unwrap();
        assert_eq!(actual, expected.map_err(str::to_owned));
        assert_eq!(client.connection_status(), state);
        assert!(
            client.rejection().is_none(),
            "No bearer was sent (HTTP {status})"
        );
    }
}
#[test]
fn rpc_redacts_credentials_and_only_authoritative_conflicts_update_human_cache() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let token = r#"echo-\"-\-private"#;
    let client = HubClient::new(
        "work".into(),
        json!({"url":format!("http://{}", listener.local_addr().unwrap()),"authMode":"token","token":token}),
        "alice",
        None,
    );
    let snapshot = |title| json!({"record":{"listener_id":"node","title":title}});
    let conflict = |message: String, snapshot: Value| {
        json!({"ok":false,"error":{
            "code":"CONTROL_REVISION_CONFLICT","message":message,"snapshot":snapshot
        }})
    };
    let server = thread::spawn(move || {
        for (status, response) in [
            (200, json!({"ok":true,"result":snapshot("original")})),
            (
                503,
                conflict(format!("Proxy error: {token}"), snapshot("untrusted")),
            ),
            (500, conflict(snapshot(token).to_string(), Value::Null)),
            (409, conflict(format!("Stale: {token}"), snapshot(token))),
            (
                200,
                json!({"ok":true,"result":{
                    "nested":[{(token):format!("Bearer {token}")}],
                    "warning":format!("Retry: {token}"),
                    "maintenance_warning":format!("Maintenance: {token}"),
                    "warnings":[format!("Warning: {token}"),{"hub":token,"message":format!("Echo: {token}")}]
                }}),
            ),
            (
                401,
                json!({"error":{"code":"UNAUTHORIZED","message":format!("Bearer {token}")}}),
            ),
        ] {
            let mut peer = accept_test_client(&listener).unwrap();
            let mut reader = BufReader::new(bounded_io(&peer));
            let head = read_head(&mut reader, 16_384).unwrap();
            assert_eq!(head.headers["authorization"], format!("Bearer {token}"));
            reader.read_exact(&mut vec![0; head.length]).unwrap();
            crate::core::http_boundary::write_json(
                &mut peer,
                status,
                response.to_string().as_bytes(),
            )
            .unwrap();
        }
    });
    let request = || client.human_request("fixture", &json!({}));
    request().unwrap();
    let before = client.directory_observation();
    for _ in 0..2 {
        let error = request().unwrap_err();
        assert!(error.starts_with("HUB_UNAVAILABLE:"), "{error}");
        assert!(error.contains("[redacted]"));
        assert!(!error.contains(token));
        assert!(!error.contains(&json!(token).to_string()));
        assert_eq!(client.directory_observation(), before);
        assert_eq!(client.capabilities()["rpc_status"], "disconnected");
    }
    assert_eq!(
        request().unwrap_err(),
        "CONTROL_REVISION_CONFLICT: Stale: [redacted]"
    );
    assert_eq!(client.cached_directory()[0]["title"], token);
    assert_eq!(
        client.rpc("fixture", &json!({})).unwrap(),
        json!({
            "nested":[{(token):format!("Bearer {token}")}],
            "warning":"Retry: [redacted]",
            "maintenance_warning":"Maintenance: [redacted]",
            "warnings":["Warning: [redacted]",{"hub":token,"message":"Echo: [redacted]"}]
        })
    );
    assert_eq!(
        client.rpc("fixture", &json!({})).unwrap_err(),
        "UNAUTHORIZED: Bearer [redacted]"
    );
    server.join().unwrap();
}

#[test]
fn successful_channel_rpc_redacts_only_operation_diagnostics() {
    let token = "detail";
    let captured = Some(token.to_owned());
    let client = HubClient::new(
        "work".into(),
        json!({"url":"http://127.0.0.1:1","authMode":"token","token":"different-current-token"}),
        "alice",
        None,
    );
    let parse = |op: &str, result: &Value| {
        client
            .parse_rpc_response(
                op,
                200,
                &serde_json::to_vec(&json!({"ok":true,"result":result})).unwrap(),
                &captured,
            )
            .unwrap_or_else(|error| panic!("{op}: {}", error.message))
    };
    for ok in [true, false] {
        let result = json!({"op":"rpc_result","req_id":token,"ok":ok,"effect_unknown":!ok,
            "error_code":token,"error":if ok { Value::Null } else { json!("Check detail") },
            "detail":"Delivery detail","service_label":token,"opaque": {"error":token,"detail":token}});
        let mut expected = result.clone();
        expected["detail"] = json!("Delivery [redacted]");
        if !ok {
            expected["error"] = json!("Check [redacted]");
        }
        assert_eq!(parse("human_channels_test", &result), expected);
        assert_eq!(parse("kv_get", &result), result);
    }
    for op in [
        "human_channels_configure",
        "human_channel_disconnect",
        "human_channel_pair_cancel",
        "human_channels_list",
    ] {
        let mut result = json!({"channels":[
            {"id":token,"warning":true,"error_origin":"hub","status":"ready","detail":"Poll detail","service_identity":token,"pairing_instruction":token,"fields":[{"key":token,"value":token}]},
            {"id":"quiet","warning":false,"detail":"Connected as detail"}
        ]});
        if op != "human_channels_list" {
            result["ok"] = json!(true);
            result["committed"] = json!(true);
            let warning = json!({"ok":true,"committed":true,"inventory_warning":"Inventory detail unavailable"});
            assert_eq!(
                parse(op, &warning),
                json!({"ok":true,"committed":true,"inventory_warning":"Inventory [redacted] unavailable"}),
                "{op}"
            );
        }
        let mut expected = result.clone();
        expected["channels"][0]["detail"] = json!("Poll [redacted]");
        assert_eq!(parse(op, &result), expected, "{op}");
        assert_eq!(parse("kv_snapshot", &result), result);
    }
    // Pairing instructions and commands are persisted and must remain exact.
    let pair = json!({"ok":true,"committed":true,"code":token,"instruction":token,"pairing_command":token,"maintenance_warning":"Retry detail"});
    let mut expected = pair.clone();
    expected["maintenance_warning"] = json!("Retry [redacted]");
    assert_eq!(parse("human_channel_pair_start", &pair), expected);
}

#[test]
fn truncated_forbidden_directory_is_not_an_outage() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::Builder::new()
        .spawn(move || {
            let peer = accept_test_client(&listener).unwrap();
            let mut socket = bounded_io(&peer);
            let mut reader = BufReader::new(&mut socket);
            let head = read_head(&mut reader, 16384).unwrap();
            reader.read_exact(&mut vec![0; head.length]).unwrap();
            socket
                .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 42\r\n\r\n{")
                .unwrap();
        })
        .unwrap();
    let client = HubClient::new(
        "work".into(),
        json!({"url":format!("http://{address}")}),
        "alice",
        None,
    );
    assert!(client.directory().unwrap_err().starts_with("FORBIDDEN:"));
    server.join().unwrap();
}

#[test]
fn missing_and_expired_credentials_do_not_open_rpc_or_sse_connections() {
    for (mode, token) in [
        ("token", None),
        ("oidc", None),
        ("oidc", Some("expired-token")),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = HubClient::new(
            "work".into(),
            json!({"url":format!("http://{}", listener.local_addr().unwrap()), "authMode":mode,"token":token}),
            "alice",
            None,
        );
        client.set_credentials(client.bearer(), 0);
        let events = client.start_events().unwrap();
        assert!(client
            .rpc("kv_keys", &json!({}))
            .unwrap_err()
            .starts_with("UNAUTHORIZED:"));
        assert_eq!(client.connection_status(), "auth_required");
        assert_eq!(
            client.capabilities()["auth_reason"],
            if mode == "token" {
                "token_missing"
            } else {
                "oidc_sign_in"
            }
        );
        assert!(!socket_ready(
            listener.as_raw_fd(),
            libc::POLLIN,
            Instant::now() + Duration::from_millis(300)
        )
        .unwrap());
        client.close();
        events.join().unwrap();
    }
}

#[test]
fn rpc_observes_401_before_body_failure_and_rejects_non_json_200() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = HubClient::new(
        "work".into(),
        json!({"url":format!("http://{}",listener.local_addr().unwrap()),"authMode":"token","token":"shared-token"}),
        "alice",
        None,
    );
    thread::scope(|scope| {
        scope.spawn(|| {
            for response in [
                b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\noops".as_slice(),
                b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 50\r\n\r\n".as_slice(),
            ] {
                let mut socket = crate::core::http_boundary::accept_test_client(&listener).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(&mut socket);
                let head = crate::core::http_boundary::read_head(&mut reader, 16_384).unwrap();
                let mut request = vec![0; head.length];
                reader.read_exact(&mut request).unwrap();
                socket.write_all(response).unwrap();
            }
        });
        assert_eq!(
            client.rpc("kv_keys", &json!({})).unwrap_err(),
            "HUB_UNAVAILABLE: Invalid Hub RPC envelope"
        );
        assert_eq!(client.connection_status(), "disconnected");
        assert!(client.auth_valid());
        assert_eq!(
            client.rpc("kv_keys", &json!({})).unwrap_err(),
            "UNAUTHORIZED: Hub rejected request"
        );
        assert_eq!(client.connection_status(), "auth_required");
        assert_eq!(client.capabilities()["auth_reason"], "token_rejected");
        assert_eq!(
            client.rejection().map(|r| r.hash).as_deref(),
            Some(super::super::identity::hash("shared-token").as_str())
        );
    });
}

#[test]
fn inbox_revision_conflict_returns_and_caches_the_authoritative_snapshot() {
    let (_fixture, client) = fixture("127.0.0.1", false);
    let attached = client.human_request("human_device_attach", &json!({
        "channel_id":"host:human","host_id":"host","host_name":"Host","binding_generation":1,"owner_token":"owner"
    })).unwrap();
    let node = &attached["record"]["listener_id"];
    let initial_revision = &attached["record"]["human_control_revision"];
    let update = client
        .rpc(
            "human_inbox_update",
            &json!({
                "node_id":node,"expected_control_revision":initial_revision,"paused":true
            }),
        )
        .unwrap();
    let stale = json!({"node_id":node,"expected_control_revision":initial_revision,"paused":false});
    let endpoint = url::Url::parse(&format!(
        "{}/v1/rpc",
        client.config["url"].as_str().unwrap()
    ))
    .unwrap();
    let request = json!({"op":"human_inbox_update","params":stale}).to_string();
    let response = http_request(
        &endpoint,
        "POST",
        &[
            ("Content-Type", "application/json"),
            ("X-Cito-User", "alice"),
        ],
        Some(request.as_bytes()),
        HttpDeadline::uncancelled(Instant::now() + Duration::from_secs(2)),
        &HTTP_TLS,
    )
    .unwrap();
    assert_eq!(response.status, 409);
    let body: Value = serde_json::from_slice(&response.read_body(RPC_BODY_LIMIT).unwrap()).unwrap();
    assert_eq!(body["error"]["code"], "CONTROL_REVISION_CONFLICT");
    assert_eq!(body["error"]["snapshot"]["record"], update["record"]);
    assert!(body["error"]["snapshot"]["server_now_ms"].is_u64());
    assert_eq!(client.cached_directory()[0]["human_paused"], false);
    assert!(client
        .human_request("human_inbox_update", &stale)
        .unwrap_err()
        .starts_with("CONTROL_REVISION_CONFLICT:"));
    assert_eq!(client.cached_directory()[0]["human_paused"], true);
    assert_eq!(
        client.cached_directory()[0]["human_control_revision"],
        update["record"]["human_control_revision"]
    );
}

#[test]
fn malformed_snapshot_pages_preserve_the_last_complete_observation() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = HubClient::new(
        "work".into(),
        json!({"url":format!("http://{}",listener.local_addr().unwrap())}),
        "alice",
        None,
    );
    let observe = || {
        (
            client.directory_cache.lock().unwrap().clone(),
            client.directory_revision(),
            *client.server_clock.lock().unwrap(),
            *client.directory_observed_at.lock().unwrap(),
            *client.human_observed_at.lock().unwrap(),
        )
    };
    let fetch = |pages: Vec<(Value, Value)>| {
        thread::scope(|scope| {
            let server = scope.spawn(|| {
                for (cursor, page) in pages {
                    serve_rpc(
                        &listener,
                        "kv_snapshot",
                        &json!({"after_key":cursor}),
                        200,
                        &json!({"ok":true,"result":page}),
                    );
                }
            });
            let result = client.directory();
            server.join().unwrap();
            result
        })
    };
    let page = |id: &str, clock: u64, next: Value| json!({"server_now_ms":clock,"entries":[{"value_b64":STANDARD.encode(json!({"listener_id":id}).to_string())}],"next_cursor":next});
    let committed = fetch(vec![(Value::Null, page("committed", 1000, Value::Null))]).unwrap();
    let before = observe();
    assert_eq!(
        committed,
        vec![json!({"listener_id":"committed","server_now_ms":1000})]
    );
    assert_eq!(before.0 .1, vec![json!({"listener_id":"committed"})]);
    assert!(before.0 .0 > 0);
    assert!(before.1 > 0 && before.2.is_some() && before.3.is_some() && before.4.is_some());
    for later in [false, true] {
        let encoding_error = STANDARD.decode("%%%").unwrap_err().to_string();
        let mut invalid = vec![
            (json!({}), "HUB_UNAVAILABLE: Missing directory entries"),
            (
                json!({"entries":[],"next_cursor":7}),
                "HUB_UNAVAILABLE: Invalid snapshot cursor",
            ),
            (
                json!({"entries":[{"value_b64":"%%%"}]}),
                encoding_error.as_str(),
            ),
            (
                json!({"entries":[{"value_b64":null}]}),
                "HUB_UNAVAILABLE: Missing directory record",
            ),
        ];
        if later {
            invalid.push((
                json!({"entries":[],"next_cursor":"middle"}),
                "HUB_UNAVAILABLE: Snapshot cursor did not advance",
            ));
        }
        for (mut bad, expected) in invalid {
            bad["server_now_ms"] = json!(999_999);
            let mut pages = Vec::new();
            let cursor = if later {
                pages.push((Value::Null, page("uncommitted", 888_888, json!("middle"))));
                json!("middle")
            } else {
                Value::Null
            };
            pages.push((cursor, bad));
            assert_eq!(fetch(pages).unwrap_err(), expected);
            assert_eq!(observe(), before);
        }
    }
    // Ignored KV records still consume the aggregate budget, not just the
    // current page or successfully decoded rows.
    let ignored = vec![json!({"value_b64":""}); 16_385];
    assert_eq!(
        fetch(vec![
            (
                Value::Null,
                json!({"entries":ignored,"next_cursor":"middle"})
            ),
            (
                json!("middle"),
                json!({"entries":ignored,"server_now_ms":999_999})
            )
        ])
        .unwrap_err(),
        "HUB_UNAVAILABLE: Directory snapshot budget exceeded"
    );
    assert_eq!(observe(), before);
    let mut first = page("first", 10_000, json!("middle"));
    first["entries"].as_array_mut().unwrap().extend(
        [json!([1]), json!({"title":"metadata"}), json!(null)]
            .into_iter()
            .map(|v| json!({"value_b64":STANDARD.encode(v.to_string())})),
    );
    first["entries"]
        .as_array_mut()
        .unwrap()
        .push(json!({"value_b64":STANDARD.encode([0xff, 0x00])}));
    let recovered = fetch(vec![
        (Value::Null, first),
        (json!("middle"), page("recovered", 100_000, Value::Null)),
    ])
    .unwrap();
    assert_eq!(recovered.len(), 2);
    assert!(recovered.iter().all(|row| row["server_now_ms"] == 100_000));
    let after = observe();
    assert_eq!(recovered[0]["listener_id"], "first");
    assert_eq!(recovered[1]["listener_id"], "recovered");
    assert_eq!(
        after.0 .1,
        vec![
            json!({"listener_id":"first"}),
            json!({"listener_id":"recovered"})
        ]
    );
    assert_eq!(after.0 .0, before.0 .0 + 1);
    assert_eq!(after.1, before.1 + 1);
    assert_eq!(after.2.unwrap().0, 100_000);
    assert!(after.3 > before.3 && after.4 > before.4);
}

#[test]
fn directory_charges_rpc_envelopes_and_wire_whitespace_before_publication() {
    const MIB: usize = 1024 * 1024;
    for excess in [0, 1] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = HubClient::new(
            "work".into(),
            json!({"url":format!("http://{}", listener.local_addr().unwrap())}),
            "alice",
            None,
        );
        let server = thread::spawn(move || {
            let whitespace = vec![b' '; MIB];
            for page in 0..5 {
                let peer = accept_test_client(&listener).unwrap();
                let mut socket = bounded_io(&peer);
                let mut reader = BufReader::new(&mut socket);
                let head = read_head(&mut reader, 16_384).unwrap();
                let mut request = vec![0; head.length];
                reader.read_exact(&mut request).unwrap();
                assert_eq!(
                    serde_json::from_slice::<Value>(&request).unwrap(),
                    json!({
                        "op":"kv_snapshot","params":{"after_key":(page > 0).then(|| page.to_string())}
                    })
                );
                let envelope =
                    json!({"ok":true,"result":{"entries":[{"listener_id":page.to_string()}],
                    "next_cursor":(page < 4).then(|| (page + 1).to_string())}})
                    .to_string();
                let bytes = if page < 4 { 7 * MIB } else { 4 * MIB + excess };
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {bytes}\r\n\r\n{envelope}"
                )
                .unwrap();
                if page == 4 && excess > 0 {
                    // The advertised length can be rejected without reading the page.
                    break;
                }
                let padding = bytes - envelope.len();
                for _ in 0..padding / MIB {
                    socket.write_all(&whitespace).unwrap();
                }
                socket.write_all(&whitespace[..padding % MIB]).unwrap();
            }
        });
        let result = client.directory();
        server.join().unwrap();
        if excess == 0 {
            assert_eq!(result.unwrap().len(), 5);
            assert_eq!(client.cached_directory().len(), 5);
        } else {
            assert_eq!(result.unwrap_err(), DIRECTORY_BUDGET_EXCEEDED);
            assert!(client.cached_directory().is_empty());
            assert!(!client.capability_state().observation_current);
        }
    }
}

#[test]
fn directory_snapshot_pages_exceed_transport_total_budget() {
    for https in [false, true] {
        let (fixture, client) = fixture("127.0.0.1", https);
        for index in 0..90 {
            let value = json!({"listener_id":format!("node-{index:03}"),"harness":"agent","scope":"workspace","about":"x".repeat(100_000)});
            fixture.engine.rpc("kv_put",&json!({"key":value["listener_id"],"data_b64":STANDARD.encode(value.to_string())}),Some(&client.identity)).unwrap();
        }
        let page = client.rpc("kv_snapshot", &json!({})).unwrap();
        assert!(serde_json::to_vec(&page).unwrap().len() <= 2 * 1024 * 1024);
        assert!(page["next_cursor"].is_string());
        let rows = client.directory().unwrap();
        assert_eq!(rows.len(), 90);
        assert!(serde_json::to_vec(&rows).unwrap().len() > 8 * 1024 * 1024);
        assert_eq!(client.cached_directory().len(), 90);
    }
}

#[test]
fn ipv6_loopback_hub_rpc_round_trip() {
    let (f, client) = fixture("::1", false);
    assert!(f.server.address.is_ipv6());
    let value = json!({"scope":"workspace","title":"IPv6 loopback"});
    let saved = client.kv_save("ipv6-round-trip", &value, None).unwrap();
    assert_eq!(
        client.kv_get("ipv6-round-trip").unwrap(),
        Some((value, saved["revision"].as_u64().unwrap()))
    );
}

#[test]
fn large_backlog_pages_round_trip_over_http_and_https() {
    for https in [false, true] {
        let (f, client) = fixture("127.0.0.1", https);
        let target = "c_0123456789abcdef";
        let registration = json!({"listener_id":target,"principal_id":"none#alice","owner_user":"alice","scope":"workspace","harness":"fixture","session_id":"s","binding_generation":1,"state":"ACTIVE"});
        f.engine
            .rpc(
                "kv_put",
                &json!({"key":target,"data_b64":STANDARD.encode(registration.to_string())}),
                None,
            )
            .unwrap();
        let message = "🦀".repeat(60_000);
        for i in 0..16 {
            let signal = json!({"signal_id":format!("large-{i}"),"to":target,"from":{"principal_id":"none#bob","listener_id":"sender","user":"bob"},"message":message});
            f.engine.rpc("js_publish", &json!({"subject":format!("cito.signal.{target}"),"data_b64":STANDARD.encode(signal.to_string()),"opts":{"msgID":format!("large-{i}")}}), None).unwrap();
        }
        let mut page = client.rpc("consumer_add", &json!({"config":{"durable_name":"large","filter_subject":format!("cito.signal.{target}"),"deliver_policy":"all"}})).unwrap();
        let mut received = Vec::new();
        let mut pages = 0;
        while !page["backlog"].as_array().unwrap().is_empty() {
            pages += 1;
            assert!(page.to_string().len() < 8 * 1024 * 1024);
            assert!(page.to_string().len() > 262_144);
            for item in page["backlog"].as_array().unwrap() {
                let signal: Value =
                    serde_json::from_slice(&STANDARD.decode(string(item, "data_b64")).unwrap())
                        .unwrap();
                assert_eq!(signal["message"], message);
                received.push(signal["signal_id"].clone());
                client
                    .rpc("consumer_ack", &json!({"name":"large","seq":item["seq"]}))
                    .unwrap();
            }
            page = client
                .rpc("consumer_backlog", &json!({"name":"large"}))
                .unwrap();
        }
        assert!(pages > 1 && pages <= received.len());
        assert_eq!(
            received,
            (0..16)
                .map(|i| json!(format!("large-{i}")))
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn directory_ignores_server_now_ms_churn_while_advancing_clock() {
    let (_fixture, client) = fixture("127.0.0.1", false);
    let mut registration = json!({"listener_id":"node-a","title":"First"});
    let saved = client.kv_save("node-a", &registration, None).unwrap();
    let first = client.directory().unwrap();
    let rev1 = client.directory_revision();
    assert_eq!(rev1, 1);
    let initial = first[0]["server_now_ms"].as_u64().unwrap();
    thread::sleep(Duration::from_millis(2)); // Cross the Hub clock's millisecond resolution.
    let second = client.directory().unwrap();
    let observed = second[0]["server_now_ms"].as_u64().unwrap();
    assert!(observed > initial);
    assert_eq!(client.directory_revision(), rev1);
    assert!(client.server_now() >= observed);
    assert!(
        client.cached_directory()[0]["server_now_ms"]
            .as_u64()
            .unwrap()
            >= observed
    );
    registration["title"] = json!("Revised");
    client
        .kv_save(
            "node-a",
            &registration,
            Some(saved["revision"].as_u64().unwrap()),
        )
        .unwrap();
    assert_eq!(client.directory().unwrap()[0]["title"], "Revised");
    assert_eq!(client.cached_directory()[0]["title"], "Revised");
    assert_eq!(client.directory_revision(), rev1 + 1);
}

#[test]
fn static_token_401_latch_clears_on_validated_200_and_resumes_sse() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = HubClient::new(
        "work".into(),
        json!({"url":format!("http://{}",listener.local_addr().unwrap()),"token":"static-secret"}),
        "alice",
        None,
    );
    let serve = |status: u16, body: &str| {
        let mut socket = crate::core::http_boundary::accept_test_client(&listener).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut reader = BufReader::new(&mut socket);
        let head = crate::core::http_boundary::read_head(&mut reader, 16_384).unwrap();
        assert_eq!(head.headers["authorization"], "Bearer static-secret");
        let mut req = vec![0; head.length];
        reader.read_exact(&mut req).unwrap();
        write!(
            socket,
            "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    };
    thread::scope(|scope| {
        scope.spawn(|| {
            serve(401, "{}");
            serve(
                200,
                r#"{"ok":true,"error":null,"result":{"accepted":true}}"#,
            );
        });
        assert!(client.rpc("fixture", &json!({})).is_err());
        assert_eq!(client.connection_status(), "auth_required");
        assert!(client.rejection().is_some());

        let ok = client.rpc("fixture", &json!({})).unwrap();
        assert_eq!(ok["accepted"], true);
        assert_eq!(client.connection_status(), "connected");
        assert!(client.rejection().is_none());
    });

    // OIDC clients must not clear their 401 latch without authority renewal.
    let oidc = HubClient::new(
        "work".into(),
        json!({"url":"http://127.0.0.1:1","authMode":"oidc","token":"oidc-secret"}),
        "alice",
        None,
    );
    oidc.reject_request(oidc.bearer().as_deref(), false);
    assert!(!oidc.auth_valid());
    let _ = oidc.parse_rpc_response(
        "fixture",
        200,
        br#"{"ok":true,"error":null,"result":{}}"#,
        &oidc.bearer(),
    );
    assert!(!oidc.auth_valid());
}

#[test]
fn replacement_sse_and_local_subscriptions_bump_event_revision_when_live() {
    // Both initial and replacement subscriptions invalidate immediately without data.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = HubClient::new(
        "work".into(),
        json!({"url":format!("http://{}",listener.local_addr().unwrap())}),
        "alice",
        None,
    );
    let (second_live_tx, second_live_rx) = mpsc::channel();
    let server = thread::Builder::new()
        .spawn(move || {
            let mut first = crate::core::http_boundary::accept_test_client(&listener).unwrap();
            read_head(&mut BufReader::new(bounded_io(&first)), 16_384).unwrap();
            first
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            )
            .unwrap();
            drop(first);

            let mut second = crate::core::http_boundary::accept_test_client(&listener).unwrap();
            read_head(&mut BufReader::new(bounded_io(&second)), 16_384).unwrap();
            second
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            )
            .unwrap();
            second.flush().unwrap();
            second_live_tx.send(()).unwrap();
            assert_eq!(bounded_io(&second).read(&mut [0; 1]).unwrap(), 0);
        })
        .unwrap();
    let initial = client.event_revision();
    let worker = client.start_events().unwrap();
    second_live_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    client.wait_for_event(initial, Instant::now() + Duration::from_secs(2));
    let deadline = Instant::now() + Duration::from_secs(2);
    while client.event_revision() < initial + 2 {
        client.wait_for_event(
            client.event_revision(),
            deadline.min(Instant::now() + Duration::from_millis(10)),
        );
        assert!(
            Instant::now() < deadline,
            "missing first or replacement catch-up"
        );
    }
    assert_eq!(client.reconnect_revision(), 1);
    client.close();
    worker.join().unwrap();
    server.join().unwrap();

    // Local subscription replacement: dropping a slow subscriber triggers resubscribe + bump.
    let dir = std::env::temp_dir().join(format!(
        "cito-local-resub-{}",
        crate::support::random_uuid_v4()
    ));
    let engine = Arc::new(HubEngine::open(&dir).unwrap());
    engine.set_plugin_roots(&[]).unwrap();
    let local_client = HubClient::new(
        "local".into(),
        json!({"url":"local://","authMode":"none"}),
        "alice",
        Some(engine.clone()),
    );
    let local_worker = local_client.start_events().unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !local_client.stream_live.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(1));
    }
    let before = local_client.event_revision();
    for i in 0..300 {
        let value = STANDARD.encode(json!({"listener_id":format!("n-{i}"),"harness":"agent","scope":"workspace","principal_id":"none#alice"}).to_string());
        engine
            .rpc(
                "kv_put",
                &json!({"key":format!("n-{i}"),"data_b64":value}),
                Some(&local_client.identity),
            )
            .unwrap();
    }
    local_client.wait_for_event(before, Instant::now() + Duration::from_secs(2));
    assert!(local_client.event_revision() > before);
    local_client.close();
    local_worker.join().unwrap();
    engine.shutdown();
    std::fs::remove_dir_all(dir).unwrap();
}
