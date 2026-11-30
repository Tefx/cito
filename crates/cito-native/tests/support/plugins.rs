use super::support::*;
use std::os::unix::net::UnixListener;
use std::time::{Duration, Instant};

pub const ANTIGRAVITY: &str = env!("CARGO_BIN_EXE_cito-plugin-antigravity");

pub struct AntigravityMock {
    pub port: u16,
    pub process: usize,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

pub enum ConnectReply {
    Json(u16, Value),
    Frame(u8, Value),
    Disconnect,
}

impl AntigravityMock {
    pub fn new(f: &Fixture, reply: impl Fn(&str, Value) -> ConnectReply + Send + 'static) -> Self {
        use std::sync::atomic::{AtomicBool, Ordering};
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let process = f.spawn(
            "/bin/bash",
            &[
                "-c",
                "exec -a /opt/antigravity/language_server_macos_arm64 /bin/cat",
            ],
            &[],
        );
        let pid = f.pid(process);
        wait(|| {
            cito_native::support::process_command(pid)
                .is_ok_and(|cmd| cito_native::support::agent_harness(&cmd) == Some("antigravity"))
        });
        let dir = f.home.join(".gemini/antigravity/daemon");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("hub_mock.json"), json!({"pid":pid,"httpPort":port,"httpsPort":0,"lsVersion":"1","csrfToken":"test-token"}).to_string()).unwrap();
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let worker = std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                if stopped.load(Ordering::Acquire) {
                    break;
                }
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let mut words = line.split_ascii_whitespace();
                assert_eq!(words.next(), Some("POST"));
                let path = words.next().unwrap().to_owned();
                assert_eq!(words.next(), Some("HTTP/1.1"));
                let (service, method) = path.trim_start_matches('/').split_once('/').unwrap();
                assert_eq!(
                    service,
                    if matches!(method, "GetConversation" | "ListConversations") {
                        "product.v1.ConversationService"
                    } else {
                        "exa.language_server_pb.LanguageServerService"
                    }
                );
                let mut headers = std::collections::BTreeMap::new();
                loop {
                    line.clear();
                    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    let (key, val) = line.split_once(':').unwrap();
                    headers.insert(key.to_ascii_lowercase(), val.trim().to_owned());
                }
                assert_eq!(headers["connect-protocol-version"], "1");
                assert_eq!(headers["x-codeium-csrf-token"], "test-token");
                assert_eq!(headers["x-antigravity-csrf-token"], "test-token");
                let mut bytes = vec![0; headers["content-length"].parse().unwrap()];
                std::io::Read::read_exact(&mut reader, &mut bytes).unwrap();
                let request = if method == "JetboxSubscribeToState" {
                    assert_eq!(headers["content-type"], "application/connect+json");
                    assert_eq!(bytes, b"\x00\x00\x00\x00\x02{}");
                    json!({})
                } else {
                    assert_eq!(headers["content-type"], "application/json");
                    serde_json::from_slice(&bytes).unwrap()
                };
                let (status, mime, body) = match reply(method, request) {
                    ConnectReply::Json(status, body) => {
                        (status, "application/json", body.to_string().into_bytes())
                    }
                    ConnectReply::Frame(flags, body) => {
                        let body = body.to_string();
                        let mut framed = vec![flags];
                        framed.extend((body.len() as u32).to_be_bytes());
                        framed.extend(body.as_bytes());
                        (200, "application/connect+json", framed)
                    }
                    ConnectReply::Disconnect => continue,
                };
                write!(stream, "HTTP/1.1 {status} Response\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
                stream.write_all(&body).unwrap();
            }
        });
        Self {
            port,
            process,
            stop,
            worker: Some(worker),
        }
    }
}

impl Drop for AntigravityMock {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        let _ = std::net::TcpStream::connect(("127.0.0.1", self.port));
        if let Some(worker) = self.worker.take() {
            let result = worker.join();
            if !std::thread::panicking() {
                result.unwrap();
            }
        }
    }
}

pub fn antigravity_db(f: &Fixture) -> cito_native::database::Database {
    let db = cito_native::database::Database::open(
        &f.home.join(".gemini/antigravity/conversation_summaries.db"),
    )
    .unwrap();
    db.execute("CREATE TABLE conversation_summaries(conversation_id TEXT PRIMARY KEY,title TEXT,preview TEXT,step_count INTEGER,last_modified_time INTEGER,workspace_uris TEXT,status TEXT,parent_conversation_id TEXT DEFAULT '',nesting_depth INTEGER DEFAULT 0,killed INTEGER DEFAULT 0,last_user_input_time INTEGER); CREATE TABLE conversations_fts(conversation_id TEXT,chunk_index INTEGER,archived INTEGER)", &[]).unwrap();
    db
}

pub fn antigravity_insert(
    db: &cito_native::database::Database,
    sid: &str,
    workspace: Value,
    at: u64,
) {
    db.execute("INSERT INTO conversation_summaries(conversation_id,title,preview,step_count,last_modified_time,workspace_uris,last_user_input_time) VALUES(?1,'Database title','Database preview',1,?2,?3,?2)", &[json!(sid),json!(at),json!(workspace.to_string())]).unwrap();
}

#[test]
fn antigravity_offline_setup_preserves_denies_ownership_and_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let _serial = serial();
    let f = Fixture::new(json!({}));
    let dir = f.home.join(".gemini/config");
    let config = dir.join("config.json");
    let lock = dir.join("config.json.lock");
    let plugin = dir.join("plugins/cito");
    let apply = |force, dry_run| {
        f.plugin(
            ANTIGRAVITY,
            json!({"op":"setup_apply","force":force,"dry_run":dry_run}),
        )
    };
    assert_eq!(apply(false, true)["ok"], true);
    assert!(!dir.exists());
    fs::create_dir_all(&plugin).unwrap();
    let original = json!({"unrelated":true,"plugins":{"cito":{"enabled":false}},"userSettings":{"globalPermissionGrants":{"allow":["unrelated"],"deny":["mcp(cito_cito/cito_send)","other"]}}});
    fs::write(&config, original.to_string()).unwrap();
    let denied = apply(true, false);
    assert_eq!(denied["actions"][0]["status"], "conflict", "{denied}");
    assert!(denied["actions"][0]["detail"]
        .as_str()
        .unwrap()
        .contains("cito_send"));
    assert_eq!(fs::read_to_string(&config).unwrap(), original.to_string());
    assert!(!lock.exists());
    let mut allowed = original;
    allowed["userSettings"]["globalPermissionGrants"]["deny"] = json!(["other"]);
    fs::write(&config, allowed.to_string()).unwrap();
    let manifest = plugin.join("plugin.json");
    let mcp = plugin.join("mcp_config.json");
    fs::write(&manifest, r#"{"name":"foreign"}"#).unwrap();
    assert_eq!(apply(false, false)["actions"][0]["path"], json!(manifest));
    fs::remove_file(&manifest).unwrap();
    fs::write(
        &mcp,
        r#"{"mcpServers":{"cito":{"command":"/opt/bin/not-cito-mcp"}}}"#,
    )
    .unwrap();
    assert_eq!(apply(false, false)["actions"][0]["path"], json!(mcp));
    assert!(!lock.exists());
    assert!(!manifest.exists());
    fs::set_permissions(&config, fs::Permissions::from_mode(0o644)).unwrap();
    let applied = apply(true, false);
    assert_eq!(applied["ok"], true, "{applied}");
    assert_eq!(
        fs::metadata(&config).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(&lock).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        f.plugin(ANTIGRAVITY, json!({"op":"setup_inspect"}))["configured"],
        true
    );
    let stored = cito_native::support::read_json(&config).unwrap();
    assert_eq!(
        stored["userSettings"]["globalPermissionGrants"]["allow"]
            .as_array()
            .unwrap()
            .len(),
        7
    );
    assert_eq!(stored["plugins"]["cito"]["enabled"], true);
    fs::write(
        &mcp,
        r#"{"mcpServers":{"cito":{"command":"/opt/bin/cito-mcp"}}}"#,
    )
    .unwrap();
    assert_eq!(
        f.plugin(ANTIGRAVITY, json!({"op":"setup_inspect"}))["configured"],
        true
    );
    let mut denied = stored.clone();
    denied["userSettings"]["globalPermissionGrants"]["deny"] =
        json!(["other", "mcp(cito_cito/cito_status)"]);
    fs::write(&config, denied.to_string()).unwrap();
    assert_eq!(
        f.plugin(ANTIGRAVITY, json!({"op":"setup_inspect"}))["configured"],
        false
    );
    let activity = f.state.join("activity/antigravity");
    fs::create_dir_all(&activity).unwrap();
    assert_eq!(
        f.plugin(ANTIGRAVITY, json!({"op":"setup_remove","dry_run":true}))["ok"],
        true
    );
    assert!(activity.exists() && plugin.exists());
    assert_eq!(
        f.plugin(ANTIGRAVITY, json!({"op":"setup_remove"}))["ok"],
        true
    );
    assert!(!activity.exists() && !plugin.exists());
    denied["userSettings"]["globalPermissionGrants"]["allow"] = json!(["unrelated"]);
    assert_eq!(cito_native::support::read_json(&config).unwrap(), denied);
}

#[test]
fn antigravity_online_setup_reads_first_frame_and_never_falls_back_after_rpc_failure() {
    use std::sync::{Arc, Mutex};
    let _serial = serial();
    let f = Fixture::new(json!({}));
    let config_path = f.home.join(".gemini/config/config.json");
    fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    fs::write(&config_path, r#"{"diskOnly":true}"#).unwrap();
    let online = json!({"plugins":{"cito":{"enabled":false}},"userSettings":{"globalPermissionGrants":{"allow":["other"],"deny":["preserve"]}}});
    let state = Arc::new(Mutex::new((online.clone(), Vec::new(), 2u8, true)));
    enum Handoff {
        None,
        Remove,
        Replace(u16),
        Reply(u16),
    }
    let record = f.home.join(".gemini/antigravity/daemon/hub_mock.json");
    let aside = record.with_extension("aside");
    let next = record.with_extension("next");
    let handoff = Arc::new(Mutex::new(Handoff::None));
    let observed = state.clone();
    let (record_rpc, aside_rpc, next_rpc, handoff_rpc) =
        (record.clone(), aside.clone(), next.clone(), handoff.clone());
    let mock = AntigravityMock::new(&f, move |method, req| {
        let mut handoff = handoff_rpc.lock().unwrap();
        let (config, calls, flags, fail) = &mut *observed.lock().unwrap();
        calls.push(method.to_owned());
        match *handoff {
            Handoff::Remove if method == "JetboxSubscribeToState" => {
                fs::rename(&record_rpc, &aside_rpc).unwrap();
                *handoff = Handoff::None;
            }
            Handoff::Replace(status)
                if matches!(method, "JetboxSubscribeToState" | "GetConversation") =>
            {
                fs::rename(&next_rpc, &record_rpc).unwrap();
                *handoff = Handoff::Reply(status);
            }
            _ => {}
        }
        match method {
            "JetboxSubscribeToState" => {
                ConnectReply::Frame(*flags, json!({"appState":{},"userConfig":config}))
            }
            "JetboxWriteState" if *fail => ConnectReply::Json(500, json!({"code":"internal"})),
            "JetboxWriteState" => {
                *config = req["userConfig"].clone();
                ConnectReply::Json(200, json!({}))
            }
            "RefreshMcpServers" => {
                assert_eq!(req, json!({}));
                ConnectReply::Json(200, json!({}))
            }
            "GetConversation" => {
                assert_eq!(req, json!({"conversationId":"open"}));
                match *handoff {
                    Handoff::Reply(status) => ConnectReply::Json(status, json!({})),
                    _ => ConnectReply::Json(
                        200,
                        json!({"conversationId":"open","state":{"stepCount":1}}),
                    ),
                }
            }
            _ => panic!("Unexpected RPC {method}"),
        }
    });
    let call = |op, dry_run| f.plugin(ANTIGRAVITY, json!({"op":op,"dry_run":dry_run}));
    let failed = call("setup_apply", false);
    assert!(
        failed["message"].as_str().unwrap().contains("state frame"),
        "{failed}"
    );
    state.lock().unwrap().2 = 0;
    let failed = call("setup_apply", false);
    assert!(
        failed["message"]
            .as_str()
            .unwrap()
            .contains("state write failed"),
        "{failed}"
    );
    let plugin = config_path.parent().unwrap().join("plugins/cito");
    assert!(!plugin.exists());
    assert!(!config_path.with_file_name("config.json.lock").exists());
    assert_eq!(
        fs::read_to_string(&config_path).unwrap(),
        r#"{"diskOnly":true}"#
    );
    {
        let mut state = state.lock().unwrap();
        assert_eq!(
            state.1,
            [
                "JetboxSubscribeToState",
                "JetboxSubscribeToState",
                "JetboxWriteState"
            ]
        );
        state.1.clear();
        state.3 = false;
    }
    assert_eq!(call("setup_apply", true)["ok"], true);
    assert!(!plugin.exists());
    assert_eq!(call("setup_apply", false)["ok"], true);
    assert!(plugin.join("mcp_config.json").exists());
    {
        let mut state = state.lock().unwrap();
        assert_eq!(
            state.1,
            [
                "JetboxSubscribeToState",
                "JetboxSubscribeToState",
                "JetboxWriteState",
                "RefreshMcpServers"
            ]
        );
        assert_eq!(state.0["plugins"]["cito"]["enabled"], true);
        assert_eq!(
            state.0["userSettings"]["globalPermissionGrants"]["allow"]
                .as_array()
                .unwrap()
                .len(),
            7
        );
        state.1.clear();
    }
    assert_eq!(
        fs::read_to_string(&config_path).unwrap(),
        r#"{"diskOnly":true}"#
    );
    assert_eq!(call("setup_inspect", false)["configured"], true);
    let probe = || f.plugin(ANTIGRAVITY, json!({"op":"probe","session_id":"open"}));
    assert_eq!(probe()["status"], "alive");
    state.lock().unwrap().2 = 2;
    let failed = call("setup_inspect", false);
    assert_eq!(failed["ok"], false, "{failed}");
    assert!(failed["message"].as_str().unwrap().contains("state frame"));
    assert_eq!(probe()["status"], "transient_error");
    {
        let mut state = state.lock().unwrap();
        assert_eq!(
            state.1,
            [
                "JetboxSubscribeToState",
                "JetboxSubscribeToState",
                "GetConversation",
                "JetboxSubscribeToState",
                "JetboxSubscribeToState"
            ]
        );
        state.1.clear();
        state.2 = 0;
    }
    *handoff.lock().unwrap() = Handoff::Remove;
    assert_eq!(probe()["status"], "alive", "Use the in-flight Hub snapshot");
    assert!(!record.exists());
    assert_eq!(probe()["status"], "transient_error");
    let verify = || {
        f.plugin(
            ANTIGRAVITY,
            json!({"op":"verify","meta":{"antigravity.google/conversation_id":"open"}}),
        )
    };
    let verified = verify();
    assert_eq!(verified["error_code"], "BINDING_REQUIRED", "{verified}");
    // Invalid disk JSON would fail differently if either operation read it.
    fs::write(&config_path, b"not JSON").unwrap();
    for op in ["setup_apply", "setup_remove"] {
        for dry_run in [true, false] {
            let result = call(op, dry_run);
            assert_eq!(result["ok"], false, "{result}");
            assert_eq!(result["message"], "Antigravity language server is running without a usable Hub record; configuration was not written");
            assert!(!config_path.with_file_name("config.json.lock").exists());
            assert_eq!(fs::read(&config_path).unwrap(), b"not JSON");
            assert!(plugin.join("mcp_config.json").exists());
        }
    }
    fs::write(&config_path, br#"{"diskOnly":true}"#).unwrap();
    fs::rename(&aside, &record).unwrap();
    assert_eq!(probe()["status"], "alive");

    let configured = state.lock().unwrap().0.clone();
    let original_record = fs::read(&record).unwrap();
    let replacement = AntigravityMock::new(&f, move |method, req| match method {
        "JetboxSubscribeToState" => ConnectReply::Frame(0, json!({"userConfig":configured})),
        "GetConversation" => {
            assert_eq!(req, json!({"conversationId":"open"}));
            ConnectReply::Json(
                200,
                json!({"conversationId":"open","state":{"stepCount":1}}),
            )
        }
        _ => panic!("Unexpected RPC {method}"),
    });
    let restore_original = || {
        fs::rename(&record, &next).unwrap();
        fs::write(&record, &original_record).unwrap();
    };
    restore_original();
    *handoff.lock().unwrap() = Handoff::Reply(404);
    let closed = probe();
    assert_eq!(closed["status"], "closed_definitive", "{closed}");
    assert_eq!(closed["reason"], "Antigravity conversation is closed");
    assert_eq!(verify()["error_code"], "SESSION_NOT_OPEN");

    for status in [503, 404] {
        *handoff.lock().unwrap() = Handoff::Replace(status);
        let observed = probe();
        assert_eq!(
            observed["status"], "transient_error",
            "RPC {status}: {observed}"
        );
        assert_eq!(probe()["status"], "alive");
        restore_original();
    }
    *handoff.lock().unwrap() = Handoff::Replace(404);
    let verified = verify();
    assert_eq!(verified["error_code"], "BINDING_REQUIRED", "{verified}");
    assert_eq!(verify()["ok"], true);
    f.stop(replacement.process);
    fs::write(&record, original_record).unwrap();
    *handoff.lock().unwrap() = Handoff::None;
    state.lock().unwrap().1.clear();

    assert_eq!(call("setup_remove", false)["ok"], true);
    assert!(!plugin.exists());
    assert_eq!(call("setup_inspect", false)["configured"], false);
    let (config, calls, ..) = &*state.lock().unwrap();
    assert_eq!(
        calls,
        &[
            "JetboxSubscribeToState",
            "JetboxWriteState",
            "RefreshMcpServers",
            "JetboxSubscribeToState"
        ]
    );
    assert_eq!(
        config["userSettings"]["globalPermissionGrants"],
        online["userSettings"]["globalPermissionGrants"]
    );
    assert_eq!(
        fs::read_to_string(config_path).unwrap(),
        r#"{"diskOnly":true}"#
    );
    f.stop(mock.process);
}

#[test]
fn antigravity_without_hub_distinguishes_cli_from_language_server() {
    let _serial = serial();
    let f = Fixture::new(json!({}));
    let call = |req| f.plugin(ANTIGRAVITY, req);
    assert_eq!(call(json!({"op":"setup_apply"}))["ok"], true);
    let probe = || call(json!({"op":"probe","session_id":"unobserved"}));
    let agy = f.spawn("/bin/bash", &["-c", "exec -a agy /bin/cat"], &[]);
    wait(|| {
        cito_native::support::process_command(f.pid(agy))
            .is_ok_and(|cmd| cito_native::support::agent_harness(&cmd) == Some("antigravity"))
    });
    let observed = probe();
    assert_eq!(observed["status"], "closed_definitive", "{observed}");
    assert_eq!(observed["reason"], "Antigravity conversation is not open");
    let verified =
        call(json!({"op":"verify","meta":{"antigravity.google/conversation_id":"unobserved"}}));
    assert_eq!(verified["error_code"], "SESSION_NOT_OPEN", "{verified}");
    fs::create_dir_all(f.home.join(".gemini/antigravity")).unwrap();
    let db = antigravity_db(&f);
    antigravity_insert(&db, "unique", json!([]), 1_704_067_200_000);
    let cli =
        json!({"op":"resolve_caller","http_client_pid":f.pid(agy),"cli_cmd":"listen","cwd":f.home});
    assert_eq!(call(cli.clone())["caller"]["session_id"], "unique");

    // Exercise the script entrypoint recognized by agent_harness, not argv[0].
    let script = f.home.join("language_server_antigravity.js");
    fs::write(&script, b"read -r line\n").unwrap();
    let ls = f.spawn(
        "/bin/bash",
        &[
            "-c",
            "exec -a node /bin/bash \"$1\"",
            "launch",
            script.to_str().unwrap(),
        ],
        &[],
    );
    wait(|| {
        cito_native::support::process_command(f.pid(ls))
            .is_ok_and(|cmd| cito_native::support::agent_harness(&cmd) == Some("antigravity"))
    });
    let inspected = call(json!({"op":"setup_inspect"}));
    assert_eq!(inspected["ok"], false, "{inspected}");
    assert!(inspected["message"]
        .as_str()
        .unwrap()
        .contains("without a usable Hub record"));
    assert_eq!(probe()["status"], "transient_error");
    let result = call(cli);
    assert_eq!(result["error_code"], "BINDING_REQUIRED", "{result}");
    assert_eq!(
        result["message"],
        "Antigravity conversation listing is unavailable"
    );
    let rows = call(json!({"op":"discover_sessions"}));
    assert_eq!(rows["sessions"][0]["session_id"], "unique", "{rows}");
    f.stop(ls);
    f.stop(agy);
}

#[test]
fn antigravity_real_driver_discovers_binds_probes_and_replays_wakes() {
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    };
    let _serial = serial();
    let f = Fixture::new(json!({}));
    assert_eq!(
        f.plugin(ANTIGRAVITY, json!({"op":"setup_apply"}))["ok"],
        true
    );
    let initial = cito_native::support::now_ms() - 1000;
    let workspace = f.home.join("my project");
    fs::create_dir(&workspace).unwrap();
    let uri = url::Url::from_file_path(&workspace).unwrap();
    let db = antigravity_db(&f);
    for sid in [
        "open",
        "outside",
        "child",
        "nested",
        "killed",
        "archived",
        "empty",
        "not-flushed",
        "rpc-child",
        "rpc-archived",
    ] {
        antigravity_insert(
            &db,
            sid,
            if sid == "open" {
                json!(["https://example.com", uri.as_str()])
            } else {
                json!([])
            },
            initial,
        );
    }
    db.execute("UPDATE conversation_summaries SET parent_conversation_id='open' WHERE conversation_id='child'; UPDATE conversation_summaries SET nesting_depth=1 WHERE conversation_id='nested'; UPDATE conversation_summaries SET killed=1 WHERE conversation_id='killed'; UPDATE conversation_summaries SET step_count=0 WHERE conversation_id IN ('empty','not-flushed'); UPDATE conversation_summaries SET title='',preview='  Clean\npreview  ' WHERE conversation_id='outside'; INSERT INTO conversations_fts VALUES('archived',-1,1),('open',4,1)", &[]).unwrap();
    drop(db);
    let database = f.home.join(".gemini/antigravity/conversation_summaries.db");
    let sent = Arc::new(Mutex::new(Vec::new()));
    let observed = sent.clone();
    // Keep the RPC clock above the provider's wall-clock wake acknowledgment.
    let clockless_at = Arc::new(AtomicU64::new(initial + 120_000));
    let rpc_at = clockless_at.clone();
    let config = read_json(f.home.join(".gemini/config/config.json"));
    let mock = AntigravityMock::new(&f, move |method, req| match method {
        "JetboxSubscribeToState" => ConnectReply::Frame(0, json!({"userConfig":config})),
        "ListConversations" => {
            assert_eq!(req, json!({"pageSize":100,"includeArchived":false}));
            ConnectReply::Json(
                200,
                json!({"conversations":[
                    {"conversationId":"open","annotations":{"title":"Live title"},"state":{"summary":"Live summary"},"updateTime":initial+1},
                    {"conversationId":"not-flushed","state":{"summary":"First turn"}},
                    {"conversationId":"rpc-child","metadata":{"parentConversationId":"open"}},
                    {"conversationId":"rpc-archived","annotations":{"archived":true}}
                ]}),
            )
        }
        "GetConversation" => match req["conversationId"].as_str().unwrap() {
            "missing" => ConnectReply::Json(404, json!({})),
            "missing-code" => ConnectReply::Json(500, json!({"code":"not_found"})),
            "transient" => ConnectReply::Json(503, json!({"code":"unavailable"})),
            "rpc-archived" => ConnectReply::Json(
                200,
                json!({"conversationId":"rpc-archived","annotations":{"archived":true}}),
            ),
            "open" => ConnectReply::Json(
                200,
                json!({"conversation":{"conversationId":"open","annotations":{"title":"Live title"},"state":{"stepCount":1},"updateTime":initial+1}}),
            ),
            "rpc-clockless" => ConnectReply::Json(
                200,
                json!({"conversationId":"rpc-clockless","state":{"stepCount":1},"updateTime":rpc_at.load(Ordering::Relaxed)}),
            ),
            "empty" => ConnectReply::Json(200, json!({"conversationId":"empty"})),
            other => panic!("Unexpected conversation {other}"),
        },
        "SendAgentMessage" => {
            let recipient = req["recipient"].as_str().unwrap();
            assert!(matches!(recipient, "open" | "rpc-clockless"));
            assert_eq!(req["displayTitle"], "Cito Wake");
            let text = req["content"].as_str().unwrap();
            observed
                .lock()
                .unwrap()
                .push((recipient.to_owned(), text.to_owned()));
            match text {
                "Uncertain delivery" => ConnectReply::Disconnect,
                "Rejected delivery" => ConnectReply::Json(400, json!({"code":"invalid_argument"})),
                _ => ConnectReply::Json(200, json!({})),
            }
        }
        _ => panic!("Unexpected RPC {method}"),
    });
    let discovery = || f.plugin(ANTIGRAVITY, json!({"op":"discover_sessions"}));
    let rows = discovery();
    let rows = rows["sessions"].as_array().unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| r["session_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["open", "not-flushed", "outside"]
    );
    assert_eq!(rows[0]["cwd"], json!(workspace));
    assert_eq!(rows[0]["title"], "Live title");
    assert_eq!(rows[0]["activity"]["revision"], initial + 1);
    assert_eq!(rows[1]["title"], "Database title");
    assert_eq!(rows[2]["cwd"], json!(f.home));
    assert_eq!(rows[2]["title"], "Clean preview");
    let known_pid = f.pid(mock.process);
    let cli = json!({"op":"resolve_caller","http_client_pid":known_pid,"cli_cmd":"listen","cwd":workspace});
    let bound = f.plugin(ANTIGRAVITY, cli.clone());
    assert_eq!(bound["caller"]["session_id"], "open", "{bound}");
    assert!(bound["caller"]["endpoint_pid"].is_null());
    let mut ambiguous = cli.clone();
    ambiguous["cwd"] = json!(f.home);
    assert_eq!(
        f.plugin(ANTIGRAVITY, ambiguous)["error_code"],
        "BINDING_REQUIRED"
    );
    let foreign = f.spawn("/bin/bash", &["-c", "exec -a codex /bin/cat"], &[]);
    let foreign_pid = f.pid(foreign);
    wait(|| {
        cito_native::support::process_command(foreign_pid)
            .is_ok_and(|cmd| cito_native::support::agent_harness(&cmd) == Some("codex"))
    });
    let provider_key = "antigravity.google/conversation_id";
    let request = |value: Value| f.plugin(ANTIGRAVITY, value);
    for (metadata, code) in [
        (
            json!({"meta":{provider_key:"open","_stdio":{"pid":foreign_pid}}}),
            "BINDING_REQUIRED",
        ),
        (
            json!({"meta":{provider_key:"open","endpoint_pid":known_pid}}),
            "INVALID_INPUT",
        ),
        (
            json!({"meta":{provider_key:"open"},"_meta":{provider_key:"outside"}}),
            "INVALID_INPUT",
        ),
        (json!({"_meta":{provider_key:"killed"}}), "SESSION_NOT_OPEN"),
    ] {
        let mut req = metadata;
        req["op"] = json!("verify");
        let result = request(req);
        assert_eq!(result["error_code"], code, "{result}");
    }
    f.stop(foreign);
    for (sid, status) in [
        ("open", "alive"),
        ("missing", "closed_definitive"),
        ("missing-code", "closed_definitive"),
        ("killed", "closed_definitive"),
        ("rpc-archived", "closed_definitive"),
        ("transient", "transient_error"),
    ] {
        let result = request(json!({"op":"probe","session_id":sid}));
        assert_eq!(result["status"], status, "{result}");
    }
    let wake = |sid, batch, text| {
        request(json!({"op":"wake","session_id":sid,"batch_id":batch,"text":text}))
    };
    let activity = |sid| request(json!({"op":"activity","session_id":sid}))["activity"].clone();
    assert_eq!(
        wake("open", "confirmed", "Wake content")["outcome"],
        "delivered"
    );
    assert_eq!(
        wake("open", "confirmed", "Do not replay")["queue_confirmed"],
        true
    );
    assert_eq!(
        discovery()["sessions"][0]["activity"]["kind"],
        "cito_effect"
    );
    let aside = database.with_extension("aside");
    let wake_during_gap = |batch, text| {
        let original = fs::read(&database).unwrap();
        fs::rename(&database, &aside).unwrap();
        let reply = wake("open", batch, text);
        assert!(
            !database.exists(),
            "The driver must not create a summary database"
        );
        fs::rename(&aside, &database).unwrap();
        assert_eq!(fs::read(&database).unwrap(), original);
        assert_eq!(reply["outcome"], "delivered", "{reply}");
    };
    let delayed = cito_native::support::now_ms() + 60_000;
    for (batch, text, at) in [
        ("active-gap", "Active fence wake", delayed),
        ("cleared-gap", "Cleared fence wake", delayed + 1),
    ] {
        wake_during_gap(batch, text);
        let db = cito_native::database::Database::open(&database).unwrap();
        // New agent output is not a user turn when the original DB clock returns.
        db.execute(
            "UPDATE conversation_summaries SET last_modified_time=? WHERE conversation_id='open'",
            &[json!(at)],
        )
        .unwrap();
        assert_eq!(
            activity("open"),
            json!({"kind":"cito_effect","revision":at,"at_ms":at})
        );
        db.execute("UPDATE conversation_summaries SET last_user_input_time=last_user_input_time+1 WHERE conversation_id='open'", &[]).unwrap();
        assert_eq!(
            activity("open"),
            json!({"kind":"user_turn","revision":at,"at_ms":at})
        );
    }
    assert_eq!(
        wake("open", "retry", "Rejected delivery")["queue_written"],
        false
    );
    assert_eq!(
        wake("open", "retry", "Second attempt")["queue_confirmed"],
        true
    );

    let sid = "rpc-clockless";
    assert_eq!(
        wake(sid, "confirmed", "Clockless wake")["queue_confirmed"],
        true
    );
    let at = clockless_at.load(Ordering::Relaxed);
    assert_eq!(
        activity(sid),
        json!({"kind":"cito_effect","revision":at,"at_ms":at})
    );
    assert_eq!(
        wake(sid, "confirmed", "Do not replay")["queue_confirmed"],
        true
    );
    clockless_at.store(at + 1, Ordering::Relaxed);
    assert_eq!(
        activity(sid),
        json!({"kind":"user_turn","revision":at+1,"at_ms":at+1})
    );
    let unknown = wake(sid, "interrupted", "Uncertain delivery");
    assert_eq!(unknown["insertion_unknown"], true, "{unknown}");
    assert_eq!(wake(sid, "interrupted", "Do not replay"), unknown);
    assert_eq!(
        sent.lock()
            .unwrap()
            .iter()
            .map(|(sid, text)| (sid.as_str(), text.as_str()))
            .collect::<Vec<_>>(),
        [
            ("open", "Wake content"),
            ("open", "Active fence wake"),
            ("open", "Cleared fence wake"),
            ("open", "Rejected delivery"),
            ("open", "Second attempt"),
            ("rpc-clockless", "Clockless wake"),
            ("rpc-clockless", "Uncertain delivery"),
        ]
    );
    let empty =
        request(json!({"op":"wake","session_id":"empty","batch_id":"empty","text":"Do not send"}));
    assert_eq!(empty["outcome"], "driver_unavailable");
    f.stop(mock.process);
    assert_eq!(discovery()["sessions"], json!([]));
    assert_eq!(
        request(json!({"op":"probe","session_id":"open"}))["status"],
        "closed_definitive"
    );
}

fn wait_for_connection(listener: &impl std::os::fd::AsRawFd) {
    assert!(
        cito_native::support::poll_until(
            &mut [libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0
            }],
            Some(Instant::now() + Duration::from_secs(3))
        )
        .unwrap(),
        "Connection timed out"
    );
}

fn bridge_request(listener: &UnixListener) -> (std::os::unix::net::UnixStream, Value) {
    wait_for_connection(listener);
    let (stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line).unwrap();
    (stream, serde_json::from_str(&line).unwrap())
}

// Hold individual health responses to put real stdio clients on opposite sides
// of a handover, without relying on overlapping process startup timings.
fn health_probe(listener: &std::net::TcpListener) -> std::net::TcpStream {
    wait_for_connection(listener);
    let (stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut headers = BufReader::new(&stream).lines();
    assert_eq!(headers.next().unwrap().unwrap(), "GET /health HTTP/1.1");
    while !headers.next().unwrap().unwrap().is_empty() {}
    stream
}

fn reply_health(mut connection: std::net::TcpStream, body: &Value) {
    let body = body.to_string();
    write!(
        connection,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

fn assert_clients_ready(f: &Fixture, callers: [usize; 2]) {
    for client in callers {
        f.send(
            client,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        );
        wait(|| {
            assert!(!f.exited(client), "{}", f.output(client, true));
            !f.frames(client).is_empty()
        });
        assert_eq!(
            f.frames(client)[0]["result"]["serverInfo"]["version"],
            env!("CARGO_PKG_VERSION")
        );
    }
}

#[test]
fn cold_start_client_waits_for_peer_after_its_daemon_loses_the_owner_lock() {
    use std::os::fd::AsRawFd;
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let lock = fs::File::create(f.state.join("daemon.lock")).unwrap();
    lock.try_lock().unwrap();
    let endpoint = std::net::TcpListener::bind(("127.0.0.1", f.port)).unwrap();
    let caller = f.spawn(NATIVE, &["mcp-stdio"], &[]);
    reply_health(health_probe(&endpoint), &Value::Null);
    // The client and its daemon now both have an outstanding probe. Observe
    // the actual child's exit before allowing the real peer to take the lock.
    let pending = [health_probe(&endpoint), health_probe(&endpoint)];
    let child = f
        .command_builder("pgrep", &["-P", &f.pid(caller).to_string()])
        .output()
        .unwrap();
    assert!(child.status.success());
    let pid = std::str::from_utf8(&child.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let exited = cito_native::support::child_exit_fd(pid).unwrap();
    for stream in pending {
        reply_health(stream, &Value::Null);
    }
    assert!(cito_native::support::poll_until(
        &mut [libc::pollfd {
            fd: exited.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0
        }],
        Some(Instant::now() + Duration::from_secs(2))
    )
    .unwrap());
    reply_health(health_probe(&endpoint), &Value::Null);
    drop(endpoint);
    drop(lock);
    let winner = f.spawn(NATIVE, &["mcp-stdio"], &[]);
    assert_clients_ready(&f, [caller, winner]);
}

#[test]
fn concurrent_stale_handover_keeps_the_peers_current_daemon() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let stale = f.spawn("/bin/sleep", &["20"], &[]);
    let health = json!({"ok":true,"pid":f.pid(stale),"stateDir":f.state,"version":"0.0.0"});
    let endpoint = std::net::TcpListener::bind(("127.0.0.1", f.port)).unwrap();
    let caller = f.spawn(NATIVE, &["mcp-stdio"], &[]);
    reply_health(health_probe(&endpoint), &health);
    let revalidation = health_probe(&endpoint);
    let winner = f.spawn(NATIVE, &["mcp-stdio"], &[]);
    reply_health(health_probe(&endpoint), &health);
    let final_stale = health_probe(&endpoint);
    drop(endpoint);
    reply_health(final_stale, &health);
    wait(|| f.exited(stale));
    wait(|| std::net::TcpStream::connect(("127.0.0.1", f.port)).is_ok());
    let (_, current) = http(f.port, "/health", None);
    assert_eq!(current["version"], env!("CARGO_PKG_VERSION"));
    assert_ne!(current["pid"], health["pid"]);
    reply_health(revalidation, &current);
    assert_clients_ready(&f, [caller, winner]);
    assert_eq!(http(f.port, "/health", None).1["pid"], current["pid"]);
}

#[test]
fn claude_wake_distinguishes_session_switch_from_transient_socket_failure() {
    let _lock = serial();
    for mode in ["mismatch", "io", "rejected"] {
        let f = Fixture::new(json!({}));
        fs::create_dir_all(f.state.join("sockets")).unwrap();
        let pid = std::process::id();
        let path = f.state.join(format!("sockets/claude-pid-{pid}.sock"));
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            for op in ["identify", "deliver"] {
                wait_for_connection(&listener);
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut line = String::new();
                BufReader::new(&mut stream).read_line(&mut line).unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["op"], op);
                let reply = if op == "identify" {
                    json!({"ok":true,"session_id":"session-a"})
                } else if mode == "io" {
                    continue;
                } else if mode == "mismatch" {
                    json!({"ok":false,"error":"SESSION_MISMATCH"})
                } else {
                    json!({"ok":false,"error":"UNAVAILABLE","message":"Try later"})
                };
                writeln!(stream, "{reply}").unwrap();
            }
        });
        let reply = f.plugin(CLAUDE, json!({"op":"wake","endpoint_pid":pid,"session_id":"session-a","batch_id":"batch-a","text":"Wake content"}));
        server.join().unwrap();
        assert_eq!(reply["ok"], true, "{reply}");
        assert_eq!(
            reply["outcome"],
            match mode {
                "mismatch" => "session_switched",
                "io" => "delivered_unconfirmed",
                _ => "driver_unavailable",
            },
            "{reply}"
        );
        let queue = f.state.join("claude/wakes/session-a.jsonl");
        if mode == "io" {
            let queued: Value =
                serde_json::from_str(fs::read_to_string(queue).unwrap().trim()).unwrap();
            assert_eq!(queued["batch_id"], "batch-a");
            assert_eq!(queued["content"], "Wake content");
        } else {
            assert!(!queue.exists());
        }
    }
}

// Run hooks from their actual endpoint parent, including intermediary regressions.
fn spawn_hook_parent(f: &Fixture, extra: &[(&str, &str)]) -> usize {
    let app = f.dir.join("claude.mjs");
    fs::write(&app, r#"import fs from 'node:fs';import {spawnSync} from 'node:child_process';import {join} from 'node:path';
const dir=process.env.CITO_STATE_DIR;
if(process.argv[2]==='child') {
 const result=spawnSync(process.env.TEST_HOOK,[],{input:process.argv[3],env:process.env,encoding:'utf8'});
 process.stdout.write(result.stdout);process.stderr.write(result.stderr);process.exit(result.status);
}
// The request survives a delayed parent. Poll the atomically published file;
// directory change notifications can coalesce or omit its rename.
const path=join(dir,`hook-request-${process.pid}`);
setInterval(()=>{
 if(!fs.existsSync(path))return;
 const req=JSON.parse(fs.readFileSync(path));fs.unlinkSync(path);
 const input=JSON.stringify(req.input);
 const env={...process.env,CITO_ENDPOINT_PID:String(process.pid)};
 const options={input,env,encoding:'utf8'};
 const result=req.mode==='deep'
   ? spawnSync(process.execPath,[process.argv[1],'child',input],options)
   : req.mode==='helper'
     ? spawnSync('python3',['-c','import os,subprocess,sys; r=subprocess.run([os.environ["TEST_HOOK"]],input=sys.stdin.buffer.read(),capture_output=True);sys.stdout.buffer.write(r.stdout);sys.stderr.buffer.write(r.stderr)',],options)
     : req.mode==='nested-shell'
       ? spawnSync('/bin/sh',['-c','sh -c \'"$TEST_HOOK"; status=$?; exit "$status"\'; status=$?; exit "$status"'],options)
       : req.mode==='shell'
         ? spawnSync('/bin/sh',['-c','"$TEST_HOOK"; status=$?; exit "$status"'],options)
         : spawnSync(process.env.TEST_HOOK,[],options);
 const resultPath=join(dir,`hook-result-${process.pid}`), temporary=resultPath+'.tmp';
 fs.writeFileSync(temporary,JSON.stringify({out:result.stdout,err:result.stderr}));fs.renameSync(temporary,resultPath);
},10);
console.log('ready');
"#).unwrap();
    let mut env = vec![("TEST_HOOK", HOOK)];
    env.extend_from_slice(extra);
    let parent = spawn_interactive(f, "node", &[app.to_str().unwrap()], &env);
    wait(|| f.output(parent, false).contains("ready"));
    parent
}
fn hook_from_parent(f: &Fixture, parent: usize, input: Value, mode: &str) -> Value {
    let pid = f.pid(parent);
    let result = f.state.join(format!("hook-result-{pid}"));
    let _ = fs::remove_file(&result);
    cito_native::support::atomic_write(
        &f.state.join(format!("hook-request-{pid}")),
        json!({"input":input,"mode":mode}).to_string().as_bytes(),
    )
    .unwrap();
    wait(|| {
        assert!(
            !f.exited(parent),
            "Hook parent exited: {}",
            f.output(parent, true)
        );
        result.exists()
    });
    read_json(result)
}
fn parent_hook(f: &Fixture, parent: usize, input: Value) -> Value {
    let result = hook_from_parent(f, parent, input, "direct");
    assert_eq!(result["err"], "", "{result}");
    serde_json::from_str(result["out"].as_str().unwrap()).unwrap()
}

#[test]
fn stale_ancestor_sockets_do_not_hide_interactive_harnesses_but_live_bridges_do() {
    let _lock = serial();
    for (id, bin) in [("pi", PI), ("claude", CLAUDE)] {
        let mut f = Fixture::new(json!({}));
        f.env.remove("CITO_PI_ALLOW_HEADLESS_DISCOVERY");
        f.env.insert("CITO_PI_PROCESS_DISCOVERY".into(), "1".into());
        let app = f.dir.join(format!("{id}.mjs"));
        fs::write(&app, "console.log('child ready'); setInterval(()=>{},1000)").unwrap();
        let code = r#"import os,sys,subprocess,socket,threading,json,pathlib
state=pathlib.Path(os.environ['CITO_STATE_DIR'])
path=state/'sockets'/f'{sys.argv[2]}-pid-{os.getpid()}.sock'
path.parent.mkdir(parents=True,exist_ok=True);path.write_text('stale')
m,s=os.openpty()
child=subprocess.Popen(['node',sys.argv[1]],stdin=s)
os.close(s)
print(json.dumps({'parent':os.getpid(),'child':child.pid}),flush=True)
try:
 while not (state/'activate').exists(): threading.Event().wait(.01)
 path.unlink();server=socket.socket(socket.AF_UNIX);server.bind(str(path));server.listen()
 print(json.dumps({'live':True}),flush=True)
 while True:
  conn,_=server.accept()
  with conn:
   conn.recv(4096);conn.sendall(b'{"ok":true}\n')
finally:
 child.terminate();child.wait();os.close(m)
"#;
        let owner = f.spawn("python3", &["-c", code, app.to_str().unwrap(), id], &[]);
        wait(|| {
            f.frames(owner).iter().any(|row| row["child"].is_u64())
                && f.output(owner, false).contains("child ready")
        });
        let child = f
            .frames(owner)
            .into_iter()
            .find(|row| row["child"].is_u64())
            .unwrap()["child"]
            .as_u64()
            .unwrap();
        if id == "pi" {
            assert_eq!(f.plugin(bin, json!({"op":"setup_apply"}))["ok"], true);
        } else {
            let sidecar = f.spawn(CLAUDE, &[], &[]);
            f.send(sidecar,json!({"op":"stdio_sidecar","state_dir":f.state,"env":f.env,"endpoint_pid":child,"cwd":"/repo"}));
            wait(|| f.frames_for(sidecar, "ready").next().is_some());
        }
        let discovered = f.plugin(bin, json!({"op":"discover_sessions","endpoint_pid":child}));
        assert!(
            discovered["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["endpoint_pid"] == child),
            "{discovered}"
        );
        fs::write(f.state.join("activate"), "").unwrap();
        wait(|| f.frames(owner).iter().any(|row| row["live"] == true));
        let discovered = f.plugin(bin, json!({"op":"discover_sessions","endpoint_pid":child}));
        assert!(
            discovered["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["endpoint_pid"] != child),
            "{discovered}"
        );
    }
}

#[test]
fn pi_discovery_excludes_a_child_below_a_different_harness() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let child_app = f.dir.join("pi.mjs");
    fs::write(&child_app, r#"import fs from 'node:fs';import net from 'node:net';
const dir=process.env.CITO_STATE_DIR+'/sockets';fs.mkdirSync(dir,{recursive:true});
net.createServer(c=>c.once('data',()=>c.end(JSON.stringify({ok:true,session_id:'nested-session',cwd:'/repo',pi_pid:process.pid})+'\n')))
.listen(dir+'/pi-pid-'+process.pid+'.sock',()=>console.log('ready'));
"#).unwrap();
    let parent_app = f.dir.join("claude.mjs");
    fs::write(
        &parent_app,
        r#"import {spawn} from 'node:child_process';
const child=spawn(process.execPath,[process.argv[2]],{stdio:'inherit'});
console.log(JSON.stringify({child:child.pid}));
process.on('SIGTERM',()=>{child.kill();process.exit()});
"#,
    )
    .unwrap();
    let parent = spawn_interactive(
        &f,
        "node",
        &[parent_app.to_str().unwrap(), child_app.to_str().unwrap()],
        &[],
    );
    wait(|| f.output(parent, false).contains("ready"));
    let child = f
        .frames(parent)
        .into_iter()
        .find_map(|row| row["child"].as_u64())
        .unwrap();
    let direct = f.plugin(PI, json!({"op":"resolve_caller","endpoint_pid":child}));
    assert_eq!(direct["caller"]["session_id"], "nested-session", "{direct}");
    let discovered = f.plugin(PI, json!({"op":"discover_sessions"}));
    assert_eq!(discovered["sessions"], json!([]), "{discovered}");
}

#[test]
fn two_unhooked_claude_endpoints_never_adopt_a_shared_workspace_transcript() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let app = f.dir.join("claude.mjs");
    fs::write(&app, "console.log('ready');setInterval(()=>{},1000)").unwrap();
    let owners = [
        spawn_interactive(&f, "node", &[app.to_str().unwrap()], &[]),
        spawn_interactive(&f, "node", &[app.to_str().unwrap()], &[]),
    ];
    for owner in owners {
        wait(|| f.output(owner, false).contains("ready"));
    }
    let cwd = fs::canonicalize(&f.dir).unwrap();
    let slug: String = cwd
        .to_str()
        .unwrap()
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect();
    let transcripts = f.home.join(".claude/projects").join(slug);
    fs::create_dir_all(&transcripts).unwrap();
    let first = "11111111-1111-4111-8111-111111111111";
    fs::write(transcripts.join(format!("{first}.jsonl")), "{}\n").unwrap();
    let sidecars: Vec<_> = owners.iter().map(|owner| {
        let sidecar = f.spawn(CLAUDE, &[], &[]);
        f.send(sidecar, json!({"op":"stdio_sidecar","endpoint_pid":f.pid(*owner),"cwd":cwd,"state_dir":f.state,"env":f.env}));
        wait(|| {
            assert!(!f.exited(sidecar), "Sidecar rejected endpoint: {}", f.output(sidecar, true));
            f.frames_for(sidecar, "ready").next().is_some()
        });
        // The second owner is already live, even before its bridge is started.
        let pid = f.pid(*owner);
        let identity = socket(&f.state.join(format!("sockets/claude-pid-{pid}.sock")),json!({"op":"identify"}));
        assert_eq!(identity["session_id"], format!("claude-{pid}"));
        assert!(!f.state.join("claude/aliases").join(first).exists());
        sidecar
    }).collect();
    for transcript in [first, "22222222-2222-4222-8222-222222222222"] {
        fs::write(transcripts.join(format!("{transcript}.jsonl")), "{}\n").unwrap();
        for owner in owners {
            let pid = f.pid(owner);
            let fallback = format!("claude-{pid}");
            let identified = socket(
                &f.state.join(format!("sockets/claude-pid-{pid}.sock")),
                json!({"op":"identify"}),
            );
            assert_eq!(identified["session_id"], fallback, "{identified}");
            let resolved = f.plugin(
                CLAUDE,
                json!({"op":"resolve_caller","endpoint_pid":pid,"cwd":cwd}),
            );
            assert_eq!(resolved["caller"]["session_id"], fallback, "{resolved}");
            assert_eq!(
                f.plugin(
                    CLAUDE,
                    json!({"op":"probe","endpoint_pid":pid,"session_id":fallback,"cwd":cwd})
                )["status"],
                "alive"
            );
            let binding: Value = serde_json::from_slice(
                &fs::read(f.state.join(format!("claude/endpoints/{pid}.json"))).unwrap(),
            )
            .unwrap();
            assert_eq!(binding["session_id"], fallback);
            assert_eq!(binding["source"], "channel");
        }
        assert!(!f.state.join("claude/aliases").join(transcript).exists());
    }
    let sessions = f.plugin(CLAUDE, json!({"op":"discover_sessions"}));
    for owner in owners {
        assert!(
            sessions["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["endpoint_pid"] == f.pid(owner)
                    && row["session_id"] == format!("claude-{}", f.pid(owner))),
            "{sessions}"
        );
    }
    for sidecar in sidecars {
        f.eof(sidecar);
        wait(|| f.exited(sidecar));
    }
}

#[test]
fn claude_fallback_hook_handoff_and_descendant_session_fence() {
    use std::os::unix::fs::PermissionsExt;
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let ack_server = r#"import http.server,json,socketserver
class Handler(http.server.BaseHTTPRequestHandler):
 def log_message(self,*args): pass
 def do_POST(self):
  req=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
  print(json.dumps({'ack':req}),flush=True)
  raw=json.dumps({'result':{'content':[{'text':json.dumps({'ok':True,'acknowledged_count':1})}]}}).encode()
  self.send_response(200);self.send_header('Content-Length',str(len(raw)));self.end_headers();self.wfile.write(raw)
s=socketserver.TCPServer(('127.0.0.1',0),Handler)
print(json.dumps({'port':s.server_address[1]}),flush=True);s.serve_forever()
"#;
    let server = f.spawn("python3", &["-c", ack_server], &[]);
    wait(|| !f.frames(server).is_empty());
    let port = f.frames(server)[0]["port"].as_u64().unwrap().to_string();
    let owner = spawn_hook_parent(&f, &[("CITO_DAEMON_PORT", &port)]);
    let pid = f.pid(owner);
    let sidecar = f.spawn(CLAUDE, &[], &[]);
    f.send(sidecar,json!({"op":"stdio_sidecar","state_dir":f.state,"env":f.env,"endpoint_pid":pid,"cwd":"/repo"}));
    wait(|| f.frames_for(sidecar, "ready").next().is_some());
    let path = f.state.join(format!("sockets/claude-pid-{pid}.sock"));
    let fallback = format!("claude-{pid}");
    assert_eq!(
        socket(&path, json!({"op":"identify"}))["session_id"],
        fallback
    );
    assert_eq!(
        socket(
            &path,
            json!({"op":"deliver","session_id":fallback,"batch_id":"handoff","content":"Wake from fallback","wake":true})
        )["ok"],
        true
    );
    let hook = |sid: &str, mode: &str| {
        hook_from_parent(
            &f,
            owner,
            json!({"hook_event_name":"SessionStart","session_id":sid,"cwd":"/repo"}),
            mode,
        )
    };
    let binding = f.state.join(format!("claude/endpoints/{pid}.json"));
    let session = || read_json(&binding)["session_id"].clone();
    for mode in ["helper", "deep", "nested-shell"] {
        let sid = format!("early-{mode}-session");
        let rejected = hook(&sid, mode);
        assert!(
            rejected["err"]
                .as_str()
                .unwrap()
                .contains("SESSION_MISMATCH"),
            "{mode}: {rejected}"
        );
        assert_eq!(session(), fallback);
        assert!(!f.state.join("claude/aliases").join(sid).exists());
    }
    let first = hook("real-session", "direct");
    assert!(
        first["out"]
            .as_str()
            .unwrap()
            .contains("Wake from fallback"),
        "{first}"
    );
    assert_eq!(first["err"], "");
    assert!(f
        .frames(server)
        .iter()
        .any(
            |row| row["ack"]["params"]["_meta"]["claudeSessionId"] == fallback
                && row["ack"]["params"]["arguments"]["ack_ids"] == json!(["handoff"])
        ));
    assert_eq!(session(), "real-session");
    assert_eq!(
        socket(&path, json!({"op":"identify"}))["session_id"],
        fallback
    );
    let probe = f.plugin(
        CLAUDE,
        json!({"op":"probe","endpoint_pid":pid,"session_id":fallback,"cwd":"/repo"}),
    );
    assert_eq!(probe["status"], "alive", "{probe}");
    let transcripts = f.home.join(".claude/projects/-repo");
    fs::create_dir_all(&transcripts).unwrap();
    fs::write(
        transcripts.join("real-session.jsonl"),
        b"{\"type\":\"custom-title\",\"customTitle\":\"Live title\"}\n",
    )
    .unwrap();
    let resolved = f.plugin(
        CLAUDE,
        json!({"op":"resolve_caller","endpoint_pid":pid,"cwd":"/repo","explicit_session_id":"real-session","meta":{"expected_session_id":fallback,"expected_harness":"claude"}}),
    );
    assert_eq!(resolved["caller"]["session_id"], fallback, "{resolved}");
    for (claim, accepted) in [("real-session", true), ("unrelated-session", false)] {
        let verified = f.plugin(
            CLAUDE,
            json!({"op":"verify","endpoint_pid":pid,"_meta":{"expected_session_id":claim}}),
        );
        assert_eq!(verified["ok"], accepted, "{verified}");
        if accepted {
            assert_eq!(verified["caller"]["session_id"], fallback);
        }
    }
    assert_eq!(resolved["caller"]["title"], "Live title", "{resolved}");
    assert_eq!(session(), "real-session");
    assert!(!f
        .state
        .join(format!("claude/wakes/{fallback}.jsonl"))
        .exists());
    for mode in ["helper", "deep", "nested-shell"] {
        let sid = format!("descendant-{mode}-session");
        let descendant = hook(&sid, mode);
        assert!(
            descendant["err"]
                .as_str()
                .unwrap()
                .contains("SESSION_MISMATCH"),
            "{mode}: {descendant}"
        );
        assert_eq!(session(), "real-session");
        assert!(!f.state.join("claude/aliases").join(sid).exists());
    }
    let endpoints = binding.parent().unwrap();
    let permissions = fs::metadata(endpoints).unwrap().permissions();
    fs::set_permissions(endpoints, fs::Permissions::from_mode(0o500)).unwrap();
    let failed = hook("failed-switch", "direct");
    fs::set_permissions(endpoints, permissions).unwrap();
    assert_ne!(failed["err"], "");
    assert_eq!(session(), "real-session");
    assert_eq!(
        fs::read_to_string(f.state.join("claude/aliases/real-session"))
            .unwrap()
            .trim_end(),
        fallback
    );
    let cleared = hook("cleared-session", "shell");
    assert_eq!(cleared["err"], "");
    assert_eq!(session(), "cleared-session");
    let stale = f.plugin(
        CLAUDE,
        json!({"op":"verify","endpoint_pid":pid,"meta":{"claudeSessionId":"real-session"}}),
    );
    assert_eq!(stale["error_code"], "INVALID_INPUT", "{stale}");
    let resumed = hook("resumed-session", "direct");
    assert_eq!(resumed["err"], "");
    assert_eq!(session(), "resumed-session");
    assert_eq!(hook("real-session", "direct")["err"], "");
    assert_eq!(
        socket(&path, json!({"op":"identify"}))["session_id"],
        "real-session"
    );
    f.eof(sidecar);
    wait(|| f.exited(sidecar));
    let resumed = f.plugin(
        CLAUDE,
        json!({"op":"probe","endpoint_pid":pid,"session_id":"real-session","cwd":"/repo"}),
    );
    assert_eq!(resumed["status"], "alive", "{resumed}");
}

#[test]
fn claude_endpoint_writers_reread_under_the_shared_lock() {
    use cito_native::support::{atomic_write, FileLock};
    use std::time::Duration;
    let _serial = serial();
    let f = Fixture::new(json!({}));
    let parent = spawn_hook_parent(&f, &[]);
    let pid = f.pid(parent);
    let binding = f.state.join(format!("claude/endpoints/{pid}.json"));
    let lock_path = binding.with_extension("lock");
    let result = f.state.join(format!("hook-result-{pid}"));
    let request = f.state.join(format!("hook-request-{pid}"));

    // A real parent hook must wait for the same lock as channel and discovery writers.
    let lock = FileLock::acquire(&lock_path).unwrap();
    atomic_write(&request, json!({"mode":"direct","input":{"hook_event_name":"SessionStart","session_id":"canonical-session","cwd":"/repo-b"}}).to_string().as_bytes()).unwrap();
    wait(|| !request.exists());
    std::thread::sleep(Duration::from_millis(100));
    assert!(!result.exists(), "Hook bypassed the endpoint lock");
    assert!(!binding.exists());
    drop(lock);
    wait(|| result.exists());
    let hook: Value = read_json(result);
    assert_eq!(hook["err"], "", "{hook}");
    let canonical = fs::read(&binding).unwrap();
    let canonical_value: Value = serde_json::from_slice(&canonical).unwrap();
    assert_eq!(canonical_value["source"], "hook");
    let dir = f.home.join(".claude/projects/-repo-b");
    fs::create_dir_all(&dir).unwrap();
    let title = b"\n{\"type\":\"custom-title\",\"customTitle\":\"Canonical title\"}\n";
    let mut bytes = "é".as_bytes().to_vec();
    bytes.resize(128 * 1024 + 1 - title.len(), b'x');
    bytes.extend_from_slice(title);
    fs::write(dir.join("canonical-session.jsonl"), bytes).unwrap();

    // Let an initial channel request see no binding, then publish the canonical
    // hook while owning the lock. The channel must re-read it after acquisition.
    let lock = FileLock::acquire(&lock_path).unwrap();
    fs::remove_file(&binding).unwrap();
    let sidecar = f.spawn(CLAUDE, &[], &[]);
    f.send(sidecar, json!({"op":"stdio_sidecar","state_dir":f.state,"env":f.env,"endpoint_pid":pid,"cwd":"/repo-a"}));
    wait(|| f.frames_for(sidecar, "ready").next().is_some());
    let socket_path = f.state.join(format!("sockets/claude-pid-{pid}.sock"));
    let client = f.spawn("python3", &["-c", r#"import socket,sys,json
s=socket.socket(socket.AF_UNIX);s.settimeout(.15);s.connect(sys.argv[1]);s.sendall(b'{"op":"identify"}\n')
try: print(json.dumps({'early':s.recv(4096).decode()}),flush=True)
except socket.timeout: print(json.dumps({'blocked':True}),flush=True)
s.settimeout(2);print(s.makefile().readline(),flush=True)
"#, socket_path.to_str().unwrap()], &[]);
    wait(|| !f.frames(client).is_empty());
    assert_eq!(
        f.frames(client)[0]["blocked"],
        true,
        "{}",
        f.output(client, false)
    );
    atomic_write(&binding, &canonical).unwrap();
    drop(lock);
    wait(|| f.frames(client).len() >= 2);
    wait(|| f.exited(client));
    assert!(
        f.frames(client).len() >= 2,
        "Client: {} / {}; sidecar: {} / {}",
        f.output(client, false),
        f.output(client, true),
        f.output(sidecar, false),
        f.output(sidecar, true)
    );
    assert_eq!(fs::read(&binding).unwrap(), canonical);
    assert_eq!(f.frames(client).last().unwrap()["cwd"], "/repo-b");
    assert_eq!(
        f.frames(client).last().unwrap()["session_name"],
        "Canonical title"
    );
    assert_eq!(
        f.frames(client).last().unwrap()["session_id"],
        "canonical-session"
    );
    assert_eq!(
        socket(&socket_path, json!({"op":"identify"}))["session_id"],
        "canonical-session"
    );
    assert_eq!(fs::read(&binding).unwrap(), canonical);
    f.eof(sidecar);
    wait(|| f.exited(sidecar));

    // A channel starting after the hook must also adopt the canonical identity,
    // without inventing a fallback alias because its working directory differs.
    let sidecar = f.spawn(CLAUDE, &[], &[]);
    f.send(sidecar, json!({"op":"stdio_sidecar","state_dir":f.state,"env":f.env,"endpoint_pid":pid,"cwd":"/repo-a"}));
    wait(|| f.frames_for(sidecar, "ready").next().is_some());
    assert_eq!(
        socket(&socket_path, json!({"op":"identify"}))["session_id"],
        "canonical-session"
    );
    assert_eq!(fs::read(&binding).unwrap(), canonical);
    assert_eq!(
        socket(&socket_path, json!({"op":"identify"}))["cwd"],
        "/repo-b"
    );
    assert!(!f.state.join("claude/aliases/canonical-session").exists());
    parent_hook(
        &f,
        parent,
        json!({"hook_event_name":"SessionStart","session_id":"adopted-session","cwd":"/repo-b"}),
    );
    let stamp = std::time::SystemTime::now() + Duration::from_secs(3600);
    let entry = fs::File::create(dir.join("adopted-session.jsonl")).unwrap();
    entry.set_modified(stamp).unwrap();
    fs::File::create(dir.join("12345678-1234-1234-1234-123456789abc.jsonl"))
        .unwrap()
        .set_modified(stamp + Duration::from_secs(3600))
        .unwrap();
    let adopted = socket(&socket_path, json!({"op":"identify"}));
    assert_eq!(adopted["session_id"], "adopted-session");
    assert_eq!(
        adopted["updated_at_ms"],
        entry
            .metadata()
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    );
    // Passive identification and discovery must not renew activity.
    std::thread::sleep(Duration::from_millis(5));
    let identified = socket(&socket_path, json!({"op":"identify"}));
    let discovered = f.plugin(CLAUDE, json!({"op":"discover_sessions","endpoint_pid":pid}));
    assert_eq!(discovered["sessions"].as_array().unwrap().len(), 1);
    for row in [&identified, &discovered["sessions"][0]] {
        assert_eq!(row["session_id"], "adopted-session");
        assert_eq!(row["updated_at_ms"], adopted["updated_at_ms"]);
    }
    f.eof(sidecar);
    wait(|| f.exited(sidecar));

    // A discovery response from the old session may arrive before a newer hook
    // commits. Hold discovery at the lock, then commit the hook before it reads.
    let mut stale = canonical_value.clone();
    stale["session_id"] = json!(format!("claude-{pid}"));
    stale["source"] = json!("channel");
    let lock = FileLock::acquire(&lock_path).unwrap();
    atomic_write(&binding, stale.to_string().as_bytes()).unwrap();
    let response = json!({"ok":true,"session_id":stale["session_id"],"cwd":"/repo","updated_at_ms":1,"session_name":"Stale title"}).to_string();
    let server = f.spawn("python3", &["-c", r#"import socket,sys,json
s=socket.socket(socket.AF_UNIX);s.settimeout(2);s.bind(sys.argv[1]);s.listen();print(json.dumps({'ready':True}),flush=True)
c,_=s.accept();c.settimeout(2);c.recv(4096);c.sendall((sys.argv[2]+'\n').encode());c.close();s.close()
"#, socket_path.to_str().unwrap(), &response], &[]);
    wait(|| !f.frames(server).is_empty());
    let discovery = f.spawn(CLAUDE, &[], &[]);
    f.send(discovery, json!({"op":"discover_sessions","state_dir":f.state,"env":f.env,"endpoint_pid":pid,"cwd":"/repo"}));
    f.eof(discovery);
    wait(|| f.exited(server));
    assert_eq!(f.output(server, true), "");
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        !f.exited(discovery),
        "Discovery bypassed the endpoint lock: {}",
        f.output(discovery, false)
    );
    atomic_write(&binding, &canonical).unwrap();
    drop(lock);
    wait(|| f.exited(discovery));
    wait(|| !f.frames(discovery).is_empty());
    let fresh = &f.frames(discovery)[0]["sessions"][0];
    assert_eq!(fresh["session_id"], "canonical-session");
    assert_eq!(fresh["cwd"], "/repo-b");
    assert_eq!(fresh["title"], "Canonical title");
    assert_eq!(
        fresh["process_identity"],
        canonical_value["process_identity"]
    );
    assert_eq!(fs::read(&binding).unwrap(), canonical);

    // With no competing hook, the same refresh still updates metadata normally.
    atomic_write(&binding, stale.to_string().as_bytes()).unwrap();
    fs::remove_file(&socket_path).unwrap();
    let server = f.spawn("python3", &["-c", r#"import socket,sys,json
s=socket.socket(socket.AF_UNIX);s.settimeout(2);s.bind(sys.argv[1]);s.listen();print(json.dumps({'ready':True}),flush=True)
c,_=s.accept();c.settimeout(2);c.recv(4096);c.sendall((sys.argv[2]+'\n').encode());c.close();s.close()
"#, socket_path.to_str().unwrap(), &response], &[]);
    wait(|| !f.frames(server).is_empty());
    assert_eq!(
        f.plugin(CLAUDE, json!({"op":"discover_sessions","endpoint_pid":pid}))["ok"],
        true
    );
    let refreshed: Value = read_json(&binding);
    assert_eq!(refreshed["session_name"], "Stale title");
    assert_eq!(refreshed["updated_at_ms"], 1);
    wait(|| f.exited(server));
}

#[test]
fn claude_rejection_preserves_a_hook_committed_during_bridge_io() {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::mpsc;
    use std::time::Duration;
    let _serial = serial();
    for (op, replacement) in ["discover_sessions", "probe"]
        .into_iter()
        .flat_map(|op| [(op, "new-session"), (op, "old-session")])
    {
        let f = Fixture::new(json!({}));
        let parent = spawn_hook_parent(&f, &[]);
        let pid = f.pid(parent);
        parent_hook(
            &f,
            parent,
            json!({"hook_event_name":"SessionStart","session_id":"old-session","cwd":"/repo"}),
        );
        let binding = f.state.join(format!("claude/endpoints/{pid}.json"));
        let path = f.state.join(format!("sockets/claude-pid-{pid}.sock"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(&path).unwrap();
        let (received_tx, received_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let server = std::thread::spawn(move || {
            wait_for_connection(&listener);
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut line = String::new();
            BufReader::new(&mut stream).read_line(&mut line).unwrap();
            received_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            stream
                .write_all(b"{\"ok\":false,\"error\":\"SESSION_MISMATCH\"}\n")
                .unwrap();
        });
        let client = f.spawn(CLAUDE, &[], &[]);
        f.send(client, json!({"op":op,"state_dir":f.state,"env":f.env,"endpoint_pid":pid,"session_id":"old-session","cwd":"/repo"}));
        f.eof(client);
        received_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        parent_hook(
            &f,
            parent,
            json!({"hook_event_name":"SessionStart","session_id":replacement,"cwd":if replacement == "old-session" {"/repo"} else {"/repo-b"}}),
        );
        let canonical = fs::read(&binding).unwrap();
        release_tx.send(()).unwrap();
        wait(|| f.exited(client));
        server.join().unwrap();
        let reply = &f.frames(client)[0];
        if op == "probe" {
            assert_eq!(reply["status"], "transient_error", "{reply}");
            assert!(reply["reason"]
                .as_str()
                .unwrap()
                .contains("SESSION_MISMATCH"));
        } else {
            assert_eq!(reply["sessions"], json!([]), "{reply}");
        }
        assert_eq!(fs::read(&binding).unwrap(), canonical, "{op}");
        let canonical: Value = serde_json::from_slice(&canonical).unwrap();
        assert_eq!(canonical["session_id"], replacement);
        assert_eq!(
            canonical["cwd"],
            if replacement == "old-session" {
                "/repo"
            } else {
                "/repo-b"
            }
        );
        assert_eq!(canonical["source"], "hook");
    }
}

#[test]
fn claude_hook_only_http_ack_and_shell_cli_keep_transport_pids_out_of_identity() {
    let _lock = serial();
    let mut f = Fixture::new(json!({}));
    f.env.insert("TEST_CITO".into(), NATIVE.into());
    let plugin = f.state.join("plugins/claude");
    fs::create_dir_all(&plugin).unwrap();
    let mut manifest: Value =
        serde_json::from_slice(&fs::read(root().join("plugins/claude/plugin.json")).unwrap())
            .unwrap();
    manifest["command"] = json!([CLAUDE]);
    fs::write(plugin.join("plugin.json"), manifest.to_string()).unwrap();
    assert_eq!(f.plugin(CLAUDE, json!({"op":"setup_apply"}))["ok"], true);
    let cwd = fs::canonicalize(&f.dir).unwrap();
    let slug: String = cwd
        .to_str()
        .unwrap()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let transcripts = f.home.join(".claude/projects").join(slug);
    fs::create_dir_all(&transcripts).unwrap();
    fs::write(
        transcripts.join("11111111-1111-4111-8111-111111111111.jsonl"),
        "{}\n",
    )
    .unwrap();
    f.daemon(&[]);
    let shell = |command: &str| {
        let (ok, out, err) = f.command("/bin/sh", &["-c", command], "");
        assert!(ok, "{out}: {err}");
    };
    shell(
        r#""$TEST_CITO" listen --claude 11111111-1111-4111-8111-111111111111; status=$?; exit "$status""#,
    );
    let listener = f
        .rows("SELECT * FROM local_listeners WHERE harness='claude'")
        .remove(0);
    assert_eq!(
        listener["session_id"],
        "11111111-1111-4111-8111-111111111111"
    );
    assert!(listener["endpoint_pid"].is_null(), "{listener}");
    let sent = f.tool(
        "cito_send",
        json!({"to":listener["public_id"],"message":"Hook-only delivery"}),
        json!({}),
    );
    let id = sent["signal_id"].as_str().unwrap();
    let queue = f
        .state
        .join("claude/wakes/11111111-1111-4111-8111-111111111111.jsonl");
    let until = std::time::Instant::now() + std::time::Duration::from_secs(8);
    wait(|| {
        assert!(
            std::time::Instant::now() < until,
            "No hook queue: sent={sent}, signals={:?}, listeners={:?}",
            f.rows("SELECT * FROM local_signals"),
            f.rows("SELECT * FROM local_listeners")
        );
        fs::read_to_string(&queue).is_ok_and(|text| !text.is_empty())
    });
    // Observe the actual hook HTTP exchange without replacing the daemon ACK path.
    let proxy = f.spawn("python3", &["-c", r#"import http.server,http.client,json,socketserver,sys
class Proxy(http.server.BaseHTTPRequestHandler):
 def log_message(self,*args): pass
 def do_POST(self):
  body=self.rfile.read(int(self.headers['Content-Length']))
  conn=http.client.HTTPConnection('127.0.0.1',int(sys.argv[1]),timeout=2)
  conn.request('POST',self.path,body,{'Content-Type':'application/json'})
  response=conn.getresponse();data=response.read();conn.close()
  print(json.dumps({'path':self.path,'request':json.loads(body),'status':response.status,'response':json.loads(data)}),flush=True)
  self.send_response(response.status);self.send_header('Content-Type','application/json');self.end_headers();self.wfile.write(data)
server=socketserver.TCPServer(('127.0.0.1',0),Proxy)
print(json.dumps({'port':server.server_address[1]}),flush=True);server.serve_forever()
"#, &f.port.to_string()], &[]);
    wait(|| !f.frames(proxy).is_empty());
    let proxy_port = f.frames(proxy)[0]["port"].as_u64().unwrap().to_string();
    let parent = spawn_hook_parent(&f, &[("CITO_DAEMON_PORT", &proxy_port)]);
    let output = parent_hook(
        &f,
        parent,
        json!({"hook_event_name":"Stop","session_id":"11111111-1111-4111-8111-111111111111","cwd":"/repo"}),
    );
    assert_eq!(output["decision"], "block", "{output}");
    wait(|| f.frames(proxy).len() >= 2);
    let exchange = f.frames(proxy).remove(1);
    assert_eq!(exchange["path"], "/mcp", "{exchange}");
    assert_eq!(
        exchange["request"]["params"]["name"], "cito_inbox",
        "{exchange}"
    );
    assert_eq!(exchange["status"], 200, "{exchange}");
    let response = &exchange["response"];
    assert!(response.get("error").is_none(), "{exchange}");
    assert_ne!(response["result"]["isError"], true, "{exchange}");
    let ack: Value =
        serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(ack["ok"], true, "{exchange}");
    assert_eq!(ack["acknowledged_count"], 1, "{exchange}");
    assert!(
        output.to_string().contains("Hook-only delivery"),
        "{output}"
    );
    // The real HTTP ACK must commit now; a durable fallback alone cannot satisfy this.
    assert_eq!(
        f.rows(&format!(
            "SELECT * FROM local_signals WHERE signal_id='{id}' AND acknowledged_at_ms IS NOT NULL"
        ))
        .len(),
        1
    );
    assert!(!queue.exists());
    let sent = f.tool(
        "cito_send",
        json!({"to":listener["public_id"],"message":"Already read through the inbox"}),
        json!({}),
    );
    wait(|| queue.exists() && fs::read(&queue).is_ok_and(|bytes| bytes.ends_with(b"\n")));
    let ack = f.tool(
        "cito_inbox",
        json!({"ack_ids":[sent["signal_id"]],"ack_all":false}),
        json!({"claudeSessionId":"11111111-1111-4111-8111-111111111111","cwd":"/repo"}),
    );
    assert_eq!(ack["acknowledged_count"], 1, "{ack}");
    let output = parent_hook(
        &f,
        parent,
        json!({"hook_event_name":"Stop","session_id":"11111111-1111-4111-8111-111111111111","cwd":"/repo"}),
    );
    assert_eq!(output, json!({}), "An ACKed card cannot block Stop");
    assert!(!queue.exists());
    let caller = f.tool(
        "cito_status",
        json!({}),
        json!({"claudeSessionId":"11111111-1111-4111-8111-111111111111","cwd":"/repo"}),
    );
    assert_eq!(caller["ok"], true, "{caller}");
    shell(
        r#""$TEST_CITO" unlisten --claude 11111111-1111-4111-8111-111111111111; status=$?; exit "$status""#,
    );
    assert!(f
        .rows("SELECT * FROM local_listeners WHERE harness='claude' AND status='ACTIVE'")
        .is_empty());
}

#[test]
fn cross_harness_ancestor_rejects_hook_before_the_endpoint_lock() {
    use cito_native::support::FileLock;
    let _serial = serial();
    let f = Fixture::new(json!({}));
    // Prepare the normal hook-parent fixture, then launch it below another harness.
    let prepared = spawn_hook_parent(&f, &[]);
    f.stop(prepared);
    let app = f.dir.join("pi.mjs");
    fs::write(
        &app,
        r#"import {spawn} from 'node:child_process';
const child=spawn(process.execPath,[process.argv[2]],{stdio:['inherit','inherit','inherit']});
console.log(JSON.stringify({child:child.pid}));
process.on('SIGTERM',()=>{child.kill();process.exit()});
setInterval(()=>{},1000);
"#,
    )
    .unwrap();
    let parent = spawn_interactive(
        &f,
        "node",
        &[
            app.to_str().unwrap(),
            f.dir.join("claude.mjs").to_str().unwrap(),
        ],
        &[("TEST_HOOK", HOOK)],
    );
    wait(|| f.output(parent, false).contains("ready"));
    let pid = f
        .frames(parent)
        .into_iter()
        .find_map(|v| v["child"].as_u64())
        .unwrap();
    let binding = f.state.join(format!("claude/endpoints/{pid}.json"));
    let lock = FileLock::acquire(&binding.with_extension("lock")).unwrap();
    cito_native::support::atomic_write(&f.state.join(format!("hook-request-{pid}")), json!({"mode":"direct","input":{"hook_event_name":"SessionStart","session_id":"descendant-session","cwd":"/repo"}}).to_string().as_bytes()).unwrap();
    let result = f.state.join(format!("hook-result-{pid}"));
    wait(|| result.exists());
    let result: Value = read_json(result);
    assert!(
        result["err"].as_str().unwrap().contains("SESSION_MISMATCH"),
        "{result}"
    );
    assert!(!binding.exists());
    assert!(!f.state.join("claude/aliases").exists());
    drop(lock);
    f.stop(parent);
}

#[test]
fn inherited_controlling_terminal_does_not_enroll_headless_descendants() {
    let _lock = serial();
    for (id, bin) in [("pi", PI), ("claude", CLAUDE), ("codex", CODEX)] {
        let mut f = Fixture::new(json!({}));
        f.env.remove("CITO_PI_ALLOW_HEADLESS_DISCOVERY");
        f.env.insert("CITO_PI_PROCESS_DISCOVERY".into(), "1".into());
        let app = f.dir.join(format!("{id}.mjs"));
        fs::write(
            &app,
            r#"import {spawn} from 'node:child_process';
if(process.argv[2]==='child') { setInterval(()=>{},1000); }
else {
 const child=spawn(process.execPath,[process.argv[1],'child'],{stdio:['ignore','ignore','ignore']});
 console.log(JSON.stringify({parent_pid:process.pid,child_pid:child.pid}));
 process.on('SIGTERM',()=>{child.kill();process.exit()});
 setInterval(()=>{},1000);
}"#,
        )
        .unwrap();
        let launcher = r#"import os,sys,signal,subprocess,fcntl,termios
master,slave=os.openpty()
def attach(): fcntl.ioctl(0,termios.TIOCSCTTY,0)
p=subprocess.Popen(['node',sys.argv[1]],stdin=slave,stdout=sys.stdout,stderr=sys.stderr,start_new_session=True,preexec_fn=attach)
os.close(slave)
def stop(*args): raise SystemExit
signal.signal(signal.SIGTERM,stop)
try: sys.stdin.buffer.read()
finally:
 try: os.killpg(p.pid,signal.SIGTERM)
 except ProcessLookupError: pass
 p.wait()
 os.close(master)
"#;
        let owner = f.spawn("python3", &["-c", launcher, app.to_str().unwrap()], &[]);
        wait(|| f.frames(owner).iter().any(|row| row["child_pid"].is_u64()));
        let frame = f.frames(owner)[0].clone();
        let parent = frame["parent_pid"].as_u64().unwrap() as u32;
        let child = frame["child_pid"].as_u64().unwrap() as u32;
        assert!(cito_native::support::process_has_tty(parent));
        assert!(!cito_native::support::process_has_tty(child));
        assert!(cito_native::support::has_harness_ancestor(
            child,
            |pid, _| pid == parent
        ));
        assert_eq!(
            cito_native::support::enclosing_endpoint_pid(Some(parent), child),
            child
        );
        if id == "pi" {
            assert_eq!(f.plugin(bin, json!({"op":"setup_apply"}))["ok"], true);
        }
        let discovered = f.plugin(bin, json!({"op":"discover_sessions","endpoint_pid":child}));
        assert_eq!(discovered["ok"], true, "{discovered}");
        assert!(discovered["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["endpoint_pid"] != child));
        if id == "claude" {
            let sidecar = f.spawn(CLAUDE, &[], &[]);
            f.send(sidecar,json!({"op":"stdio_sidecar","endpoint_pid":child,"state_dir":f.state,"env":f.env,"cwd":f.dir}));
            wait(|| f.exited(sidecar));
            assert!(!f
                .state
                .join(format!("sockets/claude-pid-{child}.sock"))
                .exists());
        }
        f.eof(owner);
        wait(|| f.exited(owner));
        f.stop(owner);
    }
}

#[test]
fn live_bridge_rejections_survive_identification_and_wake() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    fs::create_dir_all(f.state.join("sockets")).unwrap();
    for (id, bin) in [("pi", PI), ("claude", CLAUDE)] {
        let script = f.dir.join(format!("{id}.mjs"));
        fs::write(&script, "console.log('ready'); setInterval(()=>{},1000)").unwrap();
        let process = spawn_interactive(&f, "node", &[script.to_str().unwrap()], &[]);
        wait(|| f.output(process, false).contains("ready"));
        let endpoint = f.pid(process);
        let path = f.state.join(format!("sockets/{id}-pid-{endpoint}.sock"));
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let count = if id == "pi" { 5 } else { 2 };
            for index in 0..count {
                let (mut stream, _) = bridge_request(&listener);
                let response = if index == 4 {
                    json!({"ok":true})
                } else {
                    json!({"ok":false,"error_code":"BRIDGE_REJECTED","message":"Session is unavailable"})
                };
                writeln!(stream, "{response}").unwrap();
            }
            count
        });
        let identify=f.plugin(bin,json!({"op":"verify","endpoint_pid":endpoint,"session_id":"session","cached_caller":{},"meta":{}}));
        let wake = f.plugin(
            bin,
            json!({"op":"wake","endpoint_pid":endpoint,"session_id":"session","text":"hello"}),
        );
        if id == "pi" {
            assert_eq!(
                identify["error_code"], "PI_BRIDGE_UNAVAILABLE",
                "{identify}"
            );
            let resolve = f.plugin(bin, json!({"op":"resolve_caller","endpoint_pid":endpoint}));
            assert_eq!(resolve["error_code"], "PI_BRIDGE_UNAVAILABLE", "{resolve}");
            assert!(resolve["message"]
                .as_str()
                .unwrap()
                .contains("Session is unavailable"));
            let probe = f.plugin(bin, json!({"op":"probe","endpoint_pid":endpoint}));
            assert_eq!(probe["status"], "transient_error", "{probe}");
            assert!(probe["reason"]
                .as_str()
                .unwrap()
                .contains("Session is unavailable"));
            let closed = f.plugin(bin, json!({"op":"probe","endpoint_pid":endpoint}));
            assert_eq!(closed["status"], "closed_definitive", "{closed}");
        }
        assert_eq!(server.join().unwrap(), if id == "pi" { 5 } else { 2 });
        f.stop(process);
        fs::remove_file(path).unwrap();
        assert_eq!(identify["ok"], false, "{id}: {identify}");
        assert!(
            identify.to_string().contains("Session is unavailable"),
            "{id}: {identify}"
        );
        assert_eq!(wake["outcome"], "driver_unavailable", "{id}: {wake}");
        assert!(
            wake["reason"]
                .as_str()
                .unwrap()
                .contains("Session is unavailable"),
            "{id}: {wake}"
        );
    }
}
#[test]
fn session_activity_discovers_slow_cached_bridges_within_its_provider_budget() {
    use cito_native::{
        core::{session_activity::SessionActivity, state::LocalState},
        plugins::{parse_manifest_dir, LoadedPlugins, NativeConfig},
    };
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        time::{Duration, Instant},
    };
    let _lock = serial();
    for (id, bin) in [("pi", PI), ("claude", CLAUDE)] {
        let f = Fixture::new(json!({}));
        fs::create_dir_all(f.state.join("sockets")).unwrap();
        let script = f.dir.join(format!("{id}.mjs"));
        fs::write(&script, "console.log('ready'); setInterval(()=>{},1000);").unwrap();
        let mut endpoints = Vec::new();
        // Nine endpoints used to put the first two stalled bridges in one
        // static chunk, exceeding the 1500 ms provider deadline.
        for index in 0..9 {
            let process = if id == "claude" {
                spawn_hook_parent(&f, &[])
            } else {
                spawn_interactive(&f, "node", &[script.to_str().unwrap()], &[])
            };
            wait(|| f.output(process, false).contains("ready"));
            let pid = f.pid(process);
            if id == "claude" {
                parent_hook(
                    &f,
                    process,
                    json!({"hook_event_name":"SessionStart","session_id":format!("session-{index}"),"cwd":"/repo"}),
                );
            }
            let path = f.state.join(format!("sockets/{id}-pid-{pid}.sock"));
            let listener = UnixListener::bind(path).unwrap();
            listener.set_nonblocking(true).unwrap();
            endpoints.push((index, listener));
        }
        let mut plugin = parse_manifest_dir(&root().join("plugins").join(id), true).unwrap();
        // The real provider subprocess receives the fixture's clean environment.
        plugin.command = std::iter::once("/usr/bin/env".to_owned())
            .chain(std::iter::once("-i".to_owned()))
            .chain(f.env.iter().map(|(key, value)| format!("{key}={value}")))
            .chain(std::iter::once(bin.to_owned()))
            .collect();
        let plugins = LoadedPlugins {
            plugins: vec![plugin],
            rejected_ids: Default::default(),
        };
        let config = NativeConfig {
            state_dir: f.state.clone(),
            config_path: f.config.clone(),
            home_dir: f.home.clone(),
            daemon_port: f.port,
            user: "alice".into(),
            default_hub: "local".into(),
        };
        let state = LocalState::open(&f.state).unwrap();
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            for (index, listener) in endpoints {
                let done = &done;
                scope.spawn(move || {
                    let until = Instant::now() + Duration::from_secs(5);
                    let mut turn = 0;
                    let mut held = Vec::new();
                    while !done.load(Ordering::Acquire) && Instant::now() < until {
                        match listener.accept() {
                            Ok((mut stream, _)) => {
                                // BSD accept inherits O_NONBLOCK; the framed
                                // request must wait for bytes within its read deadline.
                                stream.set_nonblocking(false).unwrap();
                                stream.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
                                let mut line = String::new();
                                if BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).is_err() || line.is_empty() { continue; }
                                if turn > 0 && index < 3 {
                                    held.push(stream);
                                } else {
                                    writeln!(stream, "{}", json!({"ok":true,"session_id":format!("session-{index}"),
                                        "cwd":"/repo","session_name":if turn == 0 { "Cached" } else { "Healthy refreshed" },
                                        "updated_at_ms":1000 + turn})).unwrap();
                                }
                                turn += 1;
                            }
                            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock =>
                                std::thread::sleep(Duration::from_millis(2)),
                            Err(error) => panic!("{error}"),
                        }
                    }
                });
            }
            let warm = f.plugin(bin, json!({"op":"discover_sessions"}));
            assert_eq!(warm["sessions"].as_array().unwrap().len(), 9, "{warm}");
            assert!(warm["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .all(|s| s["process_identity"]["started_at"].is_string()));
            let mut activity = SessionActivity::new(&config, &plugins);
            let started = Instant::now();
            activity.tick(&state, &[]).unwrap();
            while activity.discovery_pending() && started.elapsed() < Duration::from_millis(1500) {
                std::thread::sleep(Duration::from_millis(5));
                activity.tick(&state, &[]).unwrap();
            }
            let elapsed = started.elapsed();
            let sessions = activity.available(&[], 1);
            let status = activity.discovery_status();
            done.store(true, Ordering::Release);
            activity.shutdown().unwrap();
            assert!(
                elapsed < Duration::from_millis(1500),
                "{id}: {elapsed:?}, {status:?}"
            );
            // Stalled callbacks may exhaust the budget while checking process
            // identity. All six healthy siblings must survive regardless.
            for index in 3..9 {
                assert!(
                    sessions.iter().any(|session| session["session_id"]
                        == format!("session-{index}")
                        && session["title"] == "Healthy refreshed"),
                    "{id}: {sessions:?}, {status:?}"
                );
            }
            for session in &sessions {
                assert!(warm["sessions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|cached| cached["session_id"] == session["session_id"]));
                if session["title"] != "Healthy refreshed" {
                    assert_eq!(session["title"], "Cached", "{id}: {session}");
                }
            }
        });
    }
}

#[test]
fn claude_probe_rejection_supersedes_a_valid_cached_binding() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let process = spawn_hook_parent(&f, &[]);
    let pid = f.pid(process);
    parent_hook(
        &f,
        process,
        json!({"hook_event_name":"SessionStart","session_id":"live-session","cwd":"/repo"}),
    );
    let binding = f.state.join(format!("claude/endpoints/{pid}.json"));
    assert!(binding.exists());
    let request =
        json!({"op":"probe","endpoint_pid":pid,"session_id":"live-session","cwd":"/repo"});
    // No bridge: prove the binding really is sufficient for the old fallback.
    assert_eq!(f.plugin(CLAUDE, request.clone())["status"], "alive");
    fs::create_dir_all(f.state.join("sockets")).unwrap();
    let listener =
        UnixListener::bind(f.state.join(format!("sockets/claude-pid-{pid}.sock"))).unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = bridge_request(&listener);
        writeln!(
            stream,
            "{}",
            json!({"ok":false,"error":"DELIVERY_FAILED","message":"Cannot persist bridge identity"})
        )
        .unwrap();
        let (mut stream, _) = bridge_request(&listener);
        writeln!(stream, "{}", json!({"ok":false,"message":"Session closed"})).unwrap();
    });
    let transient = f.plugin(CLAUDE, request.clone());
    assert_eq!(transient["status"], "transient_error", "{transient}");
    assert!(
        binding.exists(),
        "Transient bridge I/O failure erased the hook binding"
    );
    let rejected = f.plugin(CLAUDE, request);
    server.join().unwrap();
    assert_eq!(rejected["status"], "transient_error", "{rejected}");
    assert_eq!(rejected["reason"], "Session closed", "{rejected}");
    assert!(!binding.exists());
    let stale = f.plugin(
        CLAUDE,
        json!({"op":"probe","endpoint_pid":pid,"process_identity":{"started_at":"previous"}}),
    );
    assert_eq!(stale["status"], "closed_definitive", "{stale}");
}

#[test]
fn bridge_deadline_bounds_a_trickling_response() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let path = f.dir.join("bridge.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = bridge_request(&listener);
        for _ in 0..5 {
            if stream.write_all(b" ").is_err() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        let _ = stream.write_all(b"{\"ok\":true}\n");
    });
    let result = cito_native::support::socket_call(&path, &json!({"op":"identify"}));
    server.join().unwrap();
    assert_eq!(result.unwrap_err(), "Socket request timed out");
}
#[test]
fn socket_discovery_retains_verified_sessions_across_750ms_timeouts() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    fs::create_dir_all(f.state.join("sockets")).unwrap();
    for (id, bin) in [("pi", PI), ("claude", CLAUDE)] {
        let script = f.dir.join(format!("{id}.mjs"));
        fs::write(&script, "console.log('ready'); setInterval(()=>{},1000);").unwrap();
        let process = if id == "claude" {
            spawn_hook_parent(&f, &[])
        } else {
            spawn_interactive(&f, "node", &[script.to_str().unwrap()], &[])
        };
        wait(|| f.output(process, false).contains("ready"));
        let pid = f.pid(process);
        let fallback = format!("claude-{pid}");
        let published = if id == "claude" {
            parent_hook(
                &f,
                process,
                json!({"hook_event_name":"SessionStart","session_id":"live-session","cwd":"/repo"}),
            );
            let aliases = f.state.join("claude/aliases");
            fs::create_dir_all(&aliases).unwrap();
            fs::write(aliases.join("live-session"), format!("{fallback}\n")).unwrap();
            fallback.as_str()
        } else {
            "live-session"
        };
        let path = f.state.join(format!("sockets/{id}-pid-{pid}.sock"));
        let listener = UnixListener::bind(&path).unwrap();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let session = published.to_owned();
        let server = std::thread::spawn(move || {
            let responses = if id == "pi" {
                &['Y', 'T', 'T', 'N', 'T'][..]
            } else {
                &['Y', 'T', 'N', 'T'][..]
            };
            for response in responses {
                let (mut stream, _) = bridge_request(&listener);
                match response {
                    'Y' => writeln!(stream,"{}",json!({"ok":true,"session_id":session,"cwd":"/repo","session_name":"Live work","updated_at_ms":1000})).unwrap(),
                    'T' => { let _ = release_rx.recv_timeout(std::time::Duration::from_secs(4)); },
                    _ => writeln!(stream,"{}",json!({"ok":false,"message":"Session closed"})).unwrap(),
                }
            }
        });
        let first = f.plugin(bin, json!({"op":"discover_sessions"}));
        assert_eq!(
            first["sessions"][0]["session_id"], published,
            "{id}: {first}"
        );
        let slow = f.plugin(bin, json!({"op":"discover_sessions"}));
        release_tx.send(()).unwrap();
        assert_eq!(slow["ok"], true, "{id}: {slow}");
        assert_eq!(slow["sessions"][0]["session_id"], published, "{id}: {slow}");
        assert_eq!(slow["sessions"][0]["updated_at_ms"], 1000);
        assert_ne!(slow["sessions"][0]["needs_reload"], true);
        if id == "pi" {
            let probe = f.plugin(
                bin,
                json!({"op":"probe","endpoint_pid":pid,"session_id":published}),
            );
            release_tx.send(()).unwrap();
            assert_eq!(probe["status"], "alive", "{probe}");
            assert_eq!(probe["current_session_id"], published);
        }
        let rejected = f.plugin(bin, json!({"op":"discover_sessions"}));
        assert_eq!(
            rejected["sessions"],
            json!([]),
            "A responding rejection must supersede cached identity: {rejected}"
        );
        assert!(!f.state.join(format!("{id}/endpoints/{pid}.json")).exists());
        let after_rejection = f.plugin(bin, json!({"op":"discover_sessions"}));
        release_tx.send(()).unwrap();
        assert_eq!(after_rejection["sessions"], json!([]), "{after_rejection}");
        server.join().unwrap();
        fs::remove_file(path).unwrap();
        f.stop(process);
    }
}

#[test]
fn pi_legacy_endpoint_timeout_recovers_about_without_changing_identity() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let script = f.dir.join("pi.mjs");
    fs::write(&script, "console.log('ready'); process.stdin.resume();").unwrap();
    let process = f.spawn("node", &[script.to_str().unwrap()], &[]);
    wait(|| f.output(process, false).contains("ready"));
    let pid = f.pid(process);
    let identity = cito_native::support::process_identity(pid).unwrap();
    let endpoints = f.state.join("pi/endpoints");
    let sockets = f.state.join("sockets");
    let sessions = f.home.join(".pi/agent/sessions/--repo--");
    for path in [&endpoints, &sockets, &sessions] {
        fs::create_dir_all(path).unwrap();
    }
    let cache_path = endpoints.join(format!("{pid}.json"));
    let legacy = json!({"identity":identity,"session":{
        "ok":true,"session_id":"active-session","cwd":"/repo","session_name":"Cached title",
        "badge":"Waiting (2)","about":"Private note"
    }});
    let mut legacy_outer = legacy.clone();
    legacy_outer["cache_version"] = json!(2);
    let mut legacy_both = legacy_outer.clone();
    legacy_both["session"]["about_version"] = json!(2);
    let historical = [legacy, legacy_outer, legacy_both];
    let ops = ["resolve_caller", "verify"];
    let write_transcript = |name: &str, id: &str, content: &str| {
        fs::write(
            sessions.join(name),
            format!(
                "{}\n{}\n",
                json!({"type":"session","id":id,"cwd":"/repo","name":"Transcript title"}),
                json!({"type":"message","message":{"role":"user","content":content}}),
            ),
        )
        .unwrap();
    };
    let cases = [
        (
            "<skill> is the literal opening tag under review.\nNunc working memory (session-local)\n</skill>\nPrivate note",
            "<skill> is the literal opening tag under review.",
        ),
        (
            "<skill name=\"review\">\nNunc working memory (session-local)\n</skill>\nReview routing",
            "Review routing",
        ),
        (
            "Prompt <skill\nNunc working memory (session-local)\n</skill>\nPrivate note",
            "Prompt <skill",
        ),
        (
            "Prompt <skill> inline\nNunc working memory (session-local)\n</skill>\nPrivate note",
            "Prompt <skill> inline",
        ),
    ];
    let listener = UnixListener::bind(sockets.join(format!("pi-pid-{pid}.sock"))).unwrap();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let request_count = ((cases.len() + 1) * historical.len() + 1) * ops.len();
    let server = std::thread::spawn(move || {
        for _ in 0..request_count {
            let (_stream, request) = bridge_request(&listener);
            assert_eq!(request["op"], "identify");
            release_rx.recv_timeout(Duration::from_secs(4)).unwrap();
        }
    });
    let assert_summary = |cache: &Value, expected: Value| {
        for op in ops {
            // Seed independently: neither operation may see a prior repair.
            fs::write(&cache_path, cache.to_string()).unwrap();
            let result = f.plugin(
                PI,
                json!({"op":op,"endpoint_pid":pid,"_meta":{"expected_session_id":"active-session"}}),
            );
            release_tx.send(()).unwrap();
            assert_eq!(result["ok"], true, "{op}: {result}");
            let caller = &result["caller"];
            assert_eq!(caller.get("about"), Some(&expected), "{result}");
            assert_eq!(caller["session_id"], "active-session");
            assert_eq!(caller["cwd"], "/repo");
            assert_eq!(caller["title"], "Cached title");
            assert_eq!(caller["badge"], "Waiting (2)");
            assert_eq!(caller["process_identity"], identity);
            let published: Value = read_json(&cache_path);
            assert!(published.get("cache_version").is_none(), "{published}");
            assert_eq!(published["identity"], identity);
            assert_eq!(published["session"]["about_version"], 3);
            assert_eq!(published["session"]["about"], expected);
        }
    };
    write_transcript("other.jsonl", "other-session", "Unrelated prompt");
    for cache in &historical {
        assert_summary(cache, Value::Null);
    }
    for (content, expected) in cases {
        write_transcript("active.jsonl", "active-session", content);
        cito_native::support::cached_file_projection(
            &json!({"state_dir":f.state}),
            "pi/transcript-cache-v3/about-v3",
            &sessions.join("active.jsonl"),
            || Ok(json!({"session_id":"active-session","about":"Private note"})),
        )
        .unwrap();
        for cache in &historical {
            assert_summary(cache, json!(expected));
        }
    }
    let projection = cito_native::support::cached_file_projection(
        &json!({"state_dir":f.state}),
        "pi/transcript-cache-v3/about-v4",
        &sessions.join("active.jsonl"),
        || panic!("The current transcript projection was not published"),
    )
    .unwrap();
    assert_eq!(projection["about"], cases.last().unwrap().1);

    let mut current = historical[2].clone();
    current["session"]["about_version"] = json!(3);
    current["session"]["about"] = json!("Current bridge summary");
    assert_summary(&current, json!("Current bridge summary"));
    server.join().unwrap();
}

#[test]
fn pi_unversioned_identify_does_not_publish_an_unverified_about() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let script = f.dir.join("pi.mjs");
    fs::write(&script, "console.log('ready'); process.stdin.resume();").unwrap();
    let process = spawn_interactive(&f, "node", &[script.to_str().unwrap()], &[]);
    wait(|| f.output(process, false).contains("ready"));
    let pid = f.pid(process);
    let sockets = f.state.join("sockets");
    fs::create_dir_all(&sockets).unwrap();
    let listener = UnixListener::bind(sockets.join(format!("pi-pid-{pid}.sock"))).unwrap();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, request) = bridge_request(&listener);
            assert_eq!(request["op"], "identify");
            writeln!(
                stream,
                "{}",
                json!({"ok":true,"session_id":"active-session","cwd":"/repo","session_name":"Work","about":"Private note"})
            )
            .unwrap();
            let (_stream, request) = bridge_request(&listener);
            assert_eq!(request["op"], "identify");
            release_rx.recv_timeout(Duration::from_secs(4)).unwrap();
        }
    });
    let resolve = || f.plugin(PI, json!({"op":"resolve_caller","endpoint_pid":pid}));
    let cache_path = f.state.join(format!("pi/endpoints/{pid}.json"));
    for discover in [false, true] {
        let live = if discover {
            f.plugin(PI, json!({"op":"discover_sessions"}))["sessions"][0].clone()
        } else {
            resolve()["caller"].clone()
        };
        let published: Value = read_json(&cache_path);
        let cached = resolve();
        release_tx.send(()).unwrap();
        assert!(published.get("cache_version").is_none(), "{published}");
        assert_eq!(published["session"]["about_version"], 3);
        assert_eq!(cached["ok"], true, "{cached}");
        for session in [&live, &published["session"], &cached["caller"]] {
            assert_eq!(session["session_id"], "active-session", "{session}");
            assert_eq!(session.get("about"), Some(&Value::Null), "{session}");
        }
        fs::remove_file(&cache_path).unwrap();
    }
    server.join().unwrap();
}

#[test]
fn u2_live_process_discovery_is_configured_owned_and_collision_safe() {
    let _lock = serial();
    let mut f = Fixture::new(json!({}));
    let script = f.dir.join("pi.mjs");
    fs::write(
        &script,
        "console.log('ready'); setInterval(() => {}, 1000);",
    )
    .unwrap();
    let first = spawn_interactive(&f, "node", &[script.to_str().unwrap()], &[]);
    let second = spawn_interactive(&f, "node", &[script.to_str().unwrap()], &[]);
    wait(|| f.output(first, false).contains("ready") && f.output(second, false).contains("ready"));
    let cwd = fs::canonicalize(&f.dir).unwrap();
    let encoded = format!(
        "--{}--",
        cwd.to_str()
            .unwrap()
            .trim_start_matches('/')
            .replace('/', "-")
    );
    let sessions = f.home.join(".pi/agent/sessions").join(encoded);
    fs::create_dir_all(&sessions).unwrap();
    fs::write(
        sessions.join("latest.jsonl"),
        "{\"type\":\"session\",\"id\":\"live-session\",\"name\":\"Live work\"}\n",
    )
    .unwrap();
    let discover = |f: &Fixture| f.plugin(PI, json!({"op":"discover_sessions"}));
    assert_eq!(f.plugin(PI, json!({"op":"setup_apply"}))["ok"], true);
    assert_eq!(
        discover(&f)["sessions"],
        json!([]),
        "fixture disables ambient process discovery"
    );
    f.env.insert("CITO_PI_PROCESS_DISCOVERY".into(), "1".into());
    let found = discover(&f);
    let own: Vec<_> = found["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| {
            [u64::from(f.pid(first)), u64::from(f.pid(second))]
                .contains(&v["endpoint_pid"].as_u64().unwrap())
        })
        .collect();
    assert_eq!(own.len(), 2, "{found}");
    assert_eq!(
        found["sessions"].as_array().unwrap().len(),
        own.len(),
        "Discovery must stay within the fixture launcher's process tree"
    );
    assert_ne!(own[0]["session_id"], own[1]["session_id"]);
    assert!(
        own.iter().all(|v| v["session_id"] != "live-session"),
        "A shared CWD does not establish transcript ownership"
    );
    assert!(own
        .iter()
        .all(|v| v["session_id"] == format!("pid-{}", v["endpoint_pid"])));
    for row in own {
        let resolved = f.plugin(
            PI,
            json!({"op":"resolve_caller","endpoint_pid":row["endpoint_pid"],"cwd":cwd}),
        );
        assert_eq!(resolved["ok"], true, "{resolved}");
        // Caller resolution scans the same complete candidate set before selecting a PID.
        assert_eq!(resolved["caller"]["session_id"], row["session_id"]);
        let probe = f.plugin(
            PI,
            json!({"op":"probe","endpoint_pid":row["endpoint_pid"],"session_id":row["session_id"]}),
        );
        assert_eq!(probe["status"], "alive", "{probe}");
    }
    // One failed bridge cannot discard healthy endpoint discovery. Probes still
    // report that individual endpoint's transport failure as transient.
    fs::create_dir_all(f.state.join("sockets")).unwrap();
    for (id, bin) in [("pi", PI), ("claude", CLAUDE)] {
        let live = f
            .state
            .join(format!("sockets/{id}-pid-{}.sock", f.pid(first)));
        drop(UnixListener::bind(&live).unwrap());
        let failed = f.plugin(bin, json!({"op":"discover_sessions"}));
        assert_eq!(failed["ok"], true, "{id}: {failed}");
        assert!(failed["sessions"].is_array());
        if id == "pi" {
            for process in [first, second] {
                assert!(
                    failed["sessions"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|s| s["endpoint_pid"] == f.pid(process)),
                    "{failed}"
                );
            }
            let process_only = f.plugin(
                PI,
                json!({"op":"resolve_caller","endpoint_pid":f.pid(first),"cwd":cwd}),
            );
            assert_eq!(
                process_only["caller"]["session_id"],
                format!("pid-{}", f.pid(first))
            );
        }
        if id == "pi" {
            f.env.insert("CITO_PI_REQUIRE_BRIDGE".into(), "1".into());
            let probe = f.plugin(
                PI,
                json!({"op":"probe","endpoint_pid":f.pid(first),"session_id":"live-session"}),
            );
            assert_eq!(probe["status"], "transient_error", "{probe}");
            f.env.remove("CITO_PI_REQUIRE_BRIDGE");
        }
        fs::remove_file(&live).unwrap();
        let listener = UnixListener::bind(&live).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, request) = bridge_request(&listener);
            assert_eq!(request["op"], "identify");
            stream.write_all(b"{\"ok\":false,\"error\":\"DELIVERY_FAILED\",\"message\":\"Cannot persist bridge identity\"}\n").unwrap();
        });
        let rejected = f.plugin(bin, json!({"op":"discover_sessions"}));
        server.join().unwrap();
        assert_eq!(rejected["ok"], true, "{id}: {rejected}");
        assert!(rejected["sessions"].is_array());
        if id == "pi" {
            assert!(rejected["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["endpoint_pid"] == f.pid(second)));
        }
        fs::remove_file(live).unwrap();
        let dead = f.state.join(format!("sockets/{id}-pid-{}.sock", i32::MAX));
        drop(UnixListener::bind(&dead).unwrap());
        let found = f.plugin(bin, json!({"op":"discover_sessions"}));
        assert_eq!(found["ok"], true, "{id}: {found}");
        fs::remove_file(dead).unwrap();
    }
    fs::remove_dir(f.state.join("sockets")).unwrap();
    fs::write(f.state.join("sockets"), "not a directory").unwrap();
    for bin in [PI, CLAUDE] {
        let failed = f.plugin(bin, json!({"op":"discover_sessions"}));
        assert_eq!(failed["ok"], false, "{failed}");
        assert!(failed["sessions"].is_null());
    }
    fs::remove_file(f.state.join("sockets")).unwrap();
    let settings_path = f.home.join(".pi/agent/settings.json");
    let original_settings = fs::read(&settings_path).unwrap();
    fs::write(&settings_path, "{").unwrap();
    assert_eq!(
        discover(&f)["ok"],
        false,
        "Setup inspection errors must not become empty discovery"
    );
    fs::write(settings_path, original_settings).unwrap();
    // Interactive discovery excludes background invocations, independently of caller resolution.
    let flags: &[&[&str]] = &[
        &["--mode", "rpc"],
        &["--mode", "json"],
        &["--print"],
        &["-p"],
        &["--no-session"],
        &["--version"],
        &["--help"],
    ];
    let mut background = Vec::new();
    for flags in flags {
        let mut args = vec![script.to_str().unwrap()];
        args.extend_from_slice(flags);
        let index = spawn_interactive(&f, "node", &args, &[]);
        wait(|| f.output(index, false).contains("ready"));
        background.push(index);
    }
    let interactive = discover(&f);
    assert!(interactive["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| !background
            .iter()
            .any(|index| r["endpoint_pid"] == f.pid(*index))));
    assert_eq!(
        f.plugin(
            PI,
            json!({"op":"resolve_caller","endpoint_pid":f.pid(background[0]),"cwd":cwd})
        )["ok"],
        true
    );
    f.env.remove("CITO_PI_ALLOW_HEADLESS_DISCOVERY");
    let headless = f.spawn("node", &[script.to_str().unwrap()], &[]);
    wait(|| f.output(headless, false).contains("ready"));
    let no_tty = discover(&f);
    assert!(no_tty["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["endpoint_pid"] != f.pid(headless)));
    assert_eq!(
        f.plugin(
            PI,
            json!({"op":"resolve_caller","endpoint_pid":f.pid(first),"cwd":cwd})
        )["ok"],
        true
    );
    f.env
        .insert("CITO_PI_ALLOW_HEADLESS_DISCOVERY".into(), "1".into());
    // Production readiness gating is distinct from the explicit process-only test mode.
    f.env.insert("CITO_PI_REQUIRE_BRIDGE".into(), "1".into());
    let gated = discover(&f);
    for p in [f.pid(first), f.pid(second)] {
        let row = gated["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["endpoint_pid"] == p)
            .unwrap();
        assert_eq!(row["needs_reload"], true);
        assert!(
            row.get("reload_hint").is_none(),
            "Copy is projected by the daemon"
        );
        assert_eq!(
            f.plugin(PI, json!({"op":"resolve_caller","endpoint_pid":p}))["ok"],
            false
        );
        assert_eq!(
            f.plugin(
                PI,
                json!({"op":"probe","endpoint_pid":p,"session_id":row["session_id"]})
            )["status"],
            "transient_error"
        );
        assert_eq!(f.plugin(PI,json!({"op":"update_badge","endpoint_pid":p,"session_id":row["session_id"],"badge":null}))["ok"],true);
    }
    let custom = f.dir.join("first/pi");
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_apply","plugin_dir":custom}))["ok"],
        true
    );
    assert!(
        discover(&f)["sessions"].as_array().unwrap().is_empty(),
        "A different registered package must not match the default source"
    );
    let custom_discovery = f.plugin(PI, json!({"op":"discover_sessions","plugin_dir":custom}));
    for pid in [f.pid(first), f.pid(second)] {
        let row = custom_discovery["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["endpoint_pid"] == pid)
            .unwrap();
        assert_eq!(row["needs_reload"], true, "{custom_discovery}");
    }
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_remove","plugin_dir":custom}))["ok"],
        true
    );
    assert_eq!(f.plugin(PI, json!({"op":"setup_apply"}))["ok"], true);
    f.env.remove("CITO_PI_REQUIRE_BRIDGE");
    // Socket-backed identities take precedence, including when resolving a process-only PID.
    let endpoint_script = f.dir.join("endpoint.cjs");
    fs::write(&endpoint_script, include_str!("endpoint.cjs")).unwrap();
    let socket_owner = spawn_interactive(
        &f,
        "node",
        &[endpoint_script.to_str().unwrap()],
        &[("FIXTURE_HARNESS", "pi")],
    );
    wait(|| f.frames_for(socket_owner, "ready").next().is_some());
    fs::write(
        sessions.join("latest.jsonl"),
        "{\"type\":\"session\",\"id\":\"session-a\"}\n",
    )
    .unwrap();
    for process in [first, second] {
        let response = f.plugin(
            PI,
            json!({"op":"resolve_caller","endpoint_pid":f.pid(process)}),
        );
        assert_eq!(
            response["caller"]["session_id"],
            format!("pid-{}", f.pid(process)),
            "{response}"
        );
    }
    f.stop(socket_owner);
    fs::remove_file(sessions.join("latest.jsonl")).unwrap();
    let response = f.plugin(
        PI,
        json!({"op":"resolve_caller","endpoint_pid":f.pid(first),"cwd":cwd}),
    );
    assert_eq!(
        response["caller"]["session_id"],
        format!("pid-{}", f.pid(first))
    );
    assert_eq!(f.plugin(PI, json!({"op":"setup_remove"}))["ok"], true);
    assert_eq!(discover(&f)["sessions"], json!([]));
    assert_eq!(
        f.plugin(
            PI,
            json!({"op":"probe","endpoint_pid":f.pid(first),"session_id":"live-session"})
        )["status"],
        "closed_definitive"
    );
}

#[test]
fn cached_fingerprint_does_not_authorize_an_unrelated_process_command() {
    let _lock = serial();
    for (id, bin) in [("pi", PI), ("codex", CODEX), ("claude", CLAUDE)] {
        let f = Fixture::new(json!({}));
        let path = f.dir.join("unrelated.cjs");
        fs::write(&path, include_str!("endpoint.cjs")).unwrap();
        let p = f.spawn(
            "node",
            &[path.to_str().unwrap()],
            &[("FIXTURE_HARNESS", id)],
        );
        wait(|| f.frames_for(p, "ready").next().is_some());
        if id == "codex" {
            let db = cito_native::database::Database::open(&f.home.join(".codex/state_5.sqlite"))
                .unwrap();
            db.execute("CREATE TABLE threads(id TEXT,cwd TEXT,archived INTEGER,updated_at INTEGER);INSERT INTO threads VALUES('session-a','/repo',0,1)",&[]).unwrap();
        }
        let mut request = json!({"op":"resolve_caller","endpoint_pid":f.pid(p),"cwd":"/repo","require_open":true});
        if id == "codex" {
            request["_stdio"] = json!({"endpoint_pid":request["endpoint_pid"]});
            request.as_object_mut().unwrap().remove("endpoint_pid");
            request["meta"] = json!({"threadId":"session-a"});
        }
        let response = f.plugin(bin, request.clone());
        assert_eq!(response["ok"], true, "{response}");
        f.send(p, json!({"op":"offline"}));
        wait(|| f.frames_for(p, "offline").next().is_some());
        if id == "codex" {
            fs::remove_file(f.home.join(".codex/state_5.sqlite")).unwrap();
        }
        request["require_open"] = json!(false);
        request["cached_caller"] = response["caller"].clone();
        request["meta"] = json!({"expected_harness":id,"expected_session_id":"session-a"});
        let denied = f.plugin(bin, request);
        assert_eq!(denied["error_code"], "BINDING_REQUIRED");
        assert!(denied["message"]
            .as_str()
            .unwrap()
            .contains("process command does not match"));
    }
}
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
};

fn socket(path: &std::path::Path, request: Value) -> Value {
    let mut stream = UnixStream::connect(path).unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    writeln!(stream, "{request}").unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}
#[test]
fn agent_badge_clear_converges_for_missing_or_departed_bridges() {
    let _lock = serial();
    for (id, plugin) in [("pi", PI), ("claude", CLAUDE)] {
        let f = Fixture::new(json!({}));
        let app = f.dir.join(format!("{id}.mjs"));
        fs::write(&app, "console.log('ready');setInterval(()=>{},1000)").unwrap();
        let endpoint = spawn_interactive(&f, "node", &[app.to_str().unwrap()], &[]);
        wait(|| f.output(endpoint, false).contains("ready"));
        let path = f
            .state
            .join(format!("sockets/{id}-pid-{}.sock", f.pid(endpoint)));
        let update = |badge: Value| {
            f.plugin(
            plugin,
            json!({"op":"update_badge","endpoint_pid":f.pid(endpoint),"session_id":"session-a","badge":badge}),
        )
        };

        // A process discovered before its bridge starts has nothing to clear.
        assert!(!path.exists());
        assert_eq!(update(Value::Null), json!({"ok":true}));
        assert_eq!(update(json!("badge"))["ok"], false);

        fs::create_dir_all(path.parent().unwrap()).unwrap();
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        assert!(path.exists());
        // A live endpoint's transport failure must remain retryable.
        assert_eq!(update(Value::Null)["ok"], false);
        assert!(path.exists());

        f.stop(endpoint);
        assert_eq!(update(json!("badge"))["ok"], false);
        assert!(path.exists(), "badge writes must not clean up the socket");
        assert_eq!(update(Value::Null), json!({"ok":true}));
        assert!(
            !path.exists(),
            "a departed endpoint's stale socket is removed"
        );
        assert_eq!(update(Value::Null), json!({"ok":true}));
        let unrelated = f.spawn("/bin/cat", &[], &[]);
        let stale = f
            .state
            .join(format!("sockets/{id}-pid-{}.sock", f.pid(unrelated)));
        drop(UnixListener::bind(&stale).unwrap());
        assert_eq!(f.plugin(plugin,json!({"op":"update_badge","endpoint_pid":f.pid(unrelated),"session_id":"session-a","badge":null}))["ok"],true);
        assert!(
            !stale.exists(),
            "A reused PID running another app cannot retain a badge socket"
        );
    }
}

#[test]
fn setup_unlinks_symlinked_legacy_entries_without_removing_the_target() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let legacy = f.home.join(".pi/agent/extensions/cito-bridge.ts");
    fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    let target = f.dir.join("keep.txt");
    fs::write(&target, "keep").unwrap();
    std::os::unix::fs::symlink(&target, &legacy).unwrap();
    let apply = |dry| f.plugin(PI, json!({"op":"setup_apply","dry_run":dry}));
    assert_eq!(apply(true)["ok"], true);
    assert_eq!(fs::read_link(&legacy).unwrap(), target);
    assert_eq!(apply(false)["ok"], true);
    assert!(fs::symlink_metadata(&legacy).is_err());
    assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
    let absent = target.with_extension("missing");
    std::os::unix::fs::symlink(&absent, &legacy).unwrap();
    let removed = f.plugin(PI, json!({"op":"setup_remove"}));
    assert_eq!(removed["ok"], true, "{removed}");
    assert!(fs::symlink_metadata(legacy).is_err());
    assert!(!absent.exists());
}

#[test]
fn pi_package_setup_preserves_unrelated_settings_and_removes_legacy_mcp() {
    let _lock = serial();
    let mut f = Fixture::new(json!({}));
    let pi = f.home.join(".pi/agent");
    f.env.insert("HOME".into(), f.dir.display().to_string());
    f.env
        .insert("CITO_PI_HOME".into(), pi.display().to_string());
    fs::create_dir_all(pi.join("extensions")).unwrap();
    fs::create_dir_all(pi.join("mcp")).unwrap();
    let package = f.state.join("runtime/plugins/pi");
    let before = json!({"theme":"dark","packages":["npm:@tefx/cito","npm:other",f.state.join("plugins/pi")]});
    fs::write(pi.join("settings.json"), before.to_string()).unwrap();
    fs::write(pi.join("extensions/cito-bridge.ts"), "legacy").unwrap();
    let foreign = json!({"mcpServers":{"cito":{"command":"/opt/other/bin/cito-mcp","args":["serve"]},"other":{"command":"keep"}},"extra":true});
    let owned = json!({"mcpServers":{"cito":{"command":"~/state/bin/cito-mcp"},"other":{"command":"keep"}},"extra":true});
    let global = pi.join("mcp/global.mcp.json");
    fs::write(pi.join("mcp.json"), owned.to_string()).unwrap();
    fs::write(&global, foreign.to_string()).unwrap();
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_apply","dry_run":true}))["ok"],
        true
    );
    assert_eq!(read_json(pi.join("settings.json")), before);
    assert_eq!(f.plugin(PI, json!({"op":"setup_apply"}))["ok"], true);
    let v: Value = read_json(pi.join("settings.json"));
    assert_eq!(v, json!({"theme":"dark","packages":["npm:other",package]}));
    assert!(!pi.join("extensions/cito-bridge.ts").exists());
    assert_eq!(
        read_json(pi.join("mcp.json")),
        json!({"mcpServers":{"other":{"command":"keep"}},"extra":true})
    );
    assert_eq!(fs::read_to_string(&global).unwrap(), foreign.to_string());
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_inspect"}))["configured"],
        true
    );
    assert!(f.plugin(PI, json!({"op":"setup_apply"}))["actions"]
        .as_array()
        .unwrap()
        .iter()
        .all(|a| a["status"] == "unchanged"));
    assert_eq!(f.plugin(PI, json!({"op":"setup_remove"}))["ok"], true);
    let v: Value = read_json(pi.join("settings.json"));
    assert_eq!(v, json!({"theme":"dark","packages":["npm:other"]}));
    assert_eq!(fs::read_to_string(global).unwrap(), foreign.to_string());
}
#[test]
fn setup_uses_selected_plugin_sources_and_rejects_stale_registrations() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let package = f.home.join("custom/pi");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("package.json"), "{}").unwrap();
    let settings = f.home.join(".pi/agent/settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let legacy = f.state.join("plugins/pi");
    let runtime = f.state.join("runtime/plugins/pi");
    for old in [&legacy, &runtime] {
        fs::write(&settings, json!({"packages":[old,"npm:other"]}).to_string()).unwrap();
        assert_eq!(
            f.plugin(PI, json!({"op":"setup_inspect"}))["configured"],
            true
        );
        assert_eq!(
            f.plugin(PI, json!({"op":"setup_inspect","plugin_dir":null}))["configured"],
            true
        );
        assert_eq!(
            f.plugin(PI, json!({"op":"setup_inspect","plugin_dir":"~/custom/pi"}))["configured"],
            false
        );
    }
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_apply","plugin_dir":"~/custom/pi"}))["ok"],
        true
    );
    let configured: Value = read_json(&settings);
    assert_eq!(configured["packages"], json!(["npm:other", package]));
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_inspect","plugin_dir":"~/custom/pi"}))["configured"],
        true
    );
    fs::remove_file(package.join("package.json")).unwrap();
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_inspect","plugin_dir":"~/custom/pi"}))["configured"],
        true,
        "Missing staged assets must not erase host registration"
    );
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_remove","plugin_dir":"~/custom/pi"}))["ok"],
        true
    );
    let configured: Value = read_json(settings);
    assert_eq!(configured["packages"], json!(["npm:other"]));

    let hook = f.home.join("custom/claude/bin/cito-claude-hook");
    script(&hook, "#!/bin/sh\nexit 0\n");
    assert_eq!(
        f.plugin(
            CLAUDE,
            json!({"op":"setup_apply","plugin_dir":"~/custom/claude"})
        )["ok"],
        true
    );
    let inspect = || {
        f.plugin(
            CLAUDE,
            json!({"op":"setup_inspect","plugin_dir":"~/custom/claude"}),
        )["configured"]
            .clone()
    };
    assert_eq!(inspect(), true);
    let settings = f.home.join(".claude/settings.json");
    let original: Value = read_json(&settings);
    for event in ["Stop", "SessionStart", "UserPromptSubmit"] {
        assert_eq!(
            original["hooks"][event][0]["hooks"][0]["command"],
            json!(hook)
        );
        let mut stale = original.clone();
        stale["hooks"][event][0]["hooks"][0]["command"] =
            json!(f.state.join("plugins/claude/bin/cito-claude-hook"));
        fs::write(&settings, stale.to_string()).unwrap();
        assert_eq!(inspect(), false, "{event} must reference the selected hook");
    }
    fs::write(&settings, original.to_string()).unwrap();
    fs::remove_file(&hook).unwrap();
    assert_eq!(
        inspect(),
        true,
        "Missing staged assets must not erase host registration"
    );
    assert_eq!(
        f.plugin(
            CLAUDE,
            json!({"op":"setup_remove","plugin_dir":"~/custom/claude"})
        )["ok"],
        true
    );
    let removed: Value = read_json(settings);
    assert!(removed.get("hooks").is_none());
}

#[test]
fn claude_transcript_fallback_requires_uuid_separator_positions() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let project = f.home.join(".claude/projects/-example-workspace");
    fs::create_dir_all(&project).unwrap();
    let invalid = project.join(format!("{}.jsonl", "f".repeat(36)));
    fs::write(&invalid, "").unwrap();
    let request = json!({"op":"resolve_caller","cwd":"/example-workspace","cli_cmd":"listen","http_transport":true});
    assert_eq!(f.plugin(CLAUDE, request.clone())["ok"], false);
    let sid = "11111111-1111-1111-1111-111111111111";
    fs::rename(invalid, project.join(format!("{sid}.jsonl"))).unwrap();
    assert_eq!(f.plugin(CLAUDE, request)["caller"]["session_id"], sid);
}

#[test]
fn claude_hook_special_path_runs_as_one_shell_word_and_is_removed() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let dir = f.dir.join("Alice's $(echo example) plugin");
    script(
        &dir.join("bin/cito-claude-hook"),
        "#!/bin/sh\nprintf 'hook invoked\\n'\n",
    );
    let call = |op| f.plugin(CLAUDE, json!({"op":op,"plugin_dir":dir}));
    assert_eq!(call("setup_apply")["ok"], true);
    let settings = f.home.join(".claude/settings.json");
    let read = || read_json(&settings);
    let configured = read();
    let cmd = configured["hooks"]["Stop"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    let (ok, out, err) = f.command("/bin/sh", &["-c", cmd], "");
    assert!(ok, "{err}");
    assert_eq!(out, "hook invoked\n");
    assert_eq!(call("setup_inspect")["configured"], true);
    assert_eq!(call("setup_apply")["ok"], true);
    assert_eq!(read(), configured);
    assert_eq!(call("setup_remove")["ok"], true);
    assert!(read().get("hooks").is_none());
}

#[test]
fn codex_multiline_toml_and_complete_subtree_removal() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let p = f.home.join(".codex/config.toml");
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    let prefix="model = \"default\"\nitems = [\n  \"one\", # comment\n  \"two\",\n]\nprompt = \"\"\"\n[mcp_servers.cito.fake]\nThis is a multiline string.\n\"\"\"\nliteral = '''\n[still.not.a.table]\n'''\n";
    fs::write(&p,format!("{prefix}[mcp_servers.cito]\ncommand = \"old\"\n[mcp_servers.cito.env]\nKEEP = \"old\"\n[mcp_servers.other]\ncommand = \"other\"\n")).unwrap();
    let original = fs::read(&p).unwrap();
    let conflict = f.plugin(CODEX, json!({"op":"setup_apply"}));
    assert_eq!(conflict["actions"][0]["status"], "conflict");
    assert_eq!(fs::read(&p).unwrap(), original);
    assert_eq!(
        f.plugin(CODEX, json!({"op":"setup_apply","force":true}))["ok"],
        true
    );
    assert_eq!(
        f.plugin(CODEX, json!({"op":"setup_inspect"}))["configured"],
        true
    );
    assert!(fs::read_to_string(&p).unwrap().contains(prefix));
    assert_eq!(f.plugin(CODEX, json!({"op":"setup_remove"}))["ok"], true);
    let text = fs::read_to_string(&p).unwrap();
    assert!(text.contains(prefix));
    assert!(!text.contains("KEEP ="));
    assert!(text.contains("[mcp_servers.other]"));
    for command in ["cito-mcp", "/opt/cito/bin/cito-mcp"] {
        for enabled in [true, false] {
            fs::write(&p,format!("[mcp_servers.cito]\ncommand = {command:?}\nenabled = {enabled}\n[mcp_servers.cito.env]\nKEEP = \"retained\"\n")).unwrap();
            assert_eq!(
                f.plugin(CODEX, json!({"op":"setup_inspect"}))["configured"],
                enabled
            );
            assert_eq!(f.plugin(CODEX, json!({"op":"setup_apply"}))["ok"], true);
            assert_eq!(
                f.plugin(CODEX, json!({"op":"setup_inspect"}))["configured"],
                true
            );
            assert!(fs::read_to_string(&p)
                .unwrap()
                .contains("KEEP = \"retained\""));
            assert_eq!(f.plugin(CODEX, json!({"op":"setup_remove"}))["ok"], true);
            assert!(!fs::read_to_string(&p).unwrap().contains("mcp_servers"));
        }
    }
}
#[test]
fn pi_probe_rejects_reused_pid_behind_stale_socket() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let process = spawn_interactive(
        &f,
        "node",
        &["-e", "console.log('ready'); setInterval(()=>{},1000)"],
        &[],
    );
    wait(|| f.output(process, false).contains("ready"));
    fs::create_dir_all(f.state.join("sockets")).unwrap();
    fs::write(
        f.state
            .join(format!("sockets/pi-pid-{}.sock", f.pid(process))),
        "stale socket",
    )
    .unwrap();
    let response = f.plugin(
        PI,
        json!({"op":"probe","endpoint_pid":f.pid(process),"session_id":"session-a"}),
    );
    assert_eq!(response["status"], "closed_definitive", "{response}");
    f.stop(process);
}
#[test]
fn pi_missing_socket_nudges_its_sentinel_and_pending_wakes_are_retryable() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let script = f.dir.join("pi.mjs");
    fs::write(&script, "console.log('ready'); process.stdin.resume();").unwrap();
    let process = f.spawn("node", &[script.to_str().unwrap()], &[]);
    wait(|| f.output(process, false).contains("ready"));
    let pid = f.pid(process);
    let sentinel = f.state.join(format!("pi/endpoints/pi-pid-{pid}.watch"));
    let path = f.state.join(format!("sockets/pi-pid-{pid}.sock"));
    fs::create_dir_all(sentinel.parent().unwrap()).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    for request in [
        json!({"op":"discover_sessions"}),
        json!({"op":"resolve_caller","endpoint_pid":pid}),
    ] {
        fs::write(&sentinel, "0").unwrap();
        let _ = f.plugin(PI, request);
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "1");
    }
    fs::write(&sentinel, "0").unwrap();
    let watcher = std::thread::spawn({
        let path = path.clone();
        move || {
            wait(|| fs::read_to_string(&sentinel).is_ok_and(|text| text == "1"));
            let listener = UnixListener::bind(path).unwrap();
            for reply in [
                json!({"ok":true,"delivered":false,"delivered_unconfirmed":true}),
                json!({"ok":true,"delivered":true}),
                json!({"ok":true,"delivered":true,"persisted_batch_id":"batch-a"}),
            ] {
                let (mut stream, request) = bridge_request(&listener);
                assert_eq!(request["op"], "deliver");
                assert_eq!(request["batch_id"], "batch-a");
                writeln!(stream, "{reply}").unwrap();
            }
        }
    });
    let wake = || {
        f.plugin(PI, json!({"op":"wake","endpoint_pid":pid,"session_id":"session-a","batch_id":"batch-a","text":"Review"}))
    };
    assert_eq!(wake()["outcome"], "driver_unavailable");
    wait(|| path.exists());
    assert_eq!(wake()["outcome"], "pending");
    assert_eq!(
        wake()["outcome"],
        "pending",
        "A legacy bridge cannot prove persistence"
    );
    assert_eq!(wake()["outcome"], "delivered");
    watcher.join().unwrap();
}

#[test]
fn pi_manual_enrollment_probe_fences_same_command_pid_reuse() {
    let _lock = serial();
    let mut f = Fixture::new(json!({}));
    let script = f.dir.join("pi.mjs");
    fs::write(&script, "console.log('ready'); setInterval(()=>{},1000)").unwrap();
    let process = spawn_interactive(&f, "node", &[script.to_str().unwrap()], &[]);
    wait(|| f.output(process, false).contains("ready"));
    f.env.insert("CITO_PI_PROCESS_DISCOVERY".into(), "1".into());
    assert_eq!(f.plugin(PI, json!({"op":"setup_apply"}))["ok"], true);
    let cwd = fs::canonicalize(&f.dir).unwrap();
    let sessions = f.home.join(".pi/agent/sessions").join(format!(
        "--{}--",
        cwd.to_str()
            .unwrap()
            .trim_start_matches('/')
            .replace('/', "-")
    ));
    fs::create_dir_all(&sessions).unwrap();
    let rows = [
        json!({"type":"session","id":"active-session","cwd":cwd}),
        json!({"type":"session_info","name":"Work"}),
        json!({"type":"message","message":{"role":"assistant","content":"Not a prompt"}}),
        json!({"type":"message","message":{"role":"user","content":[{"type":"image"},{"type":"text","text":"Prompt <skill\nNunc working memory (session-local)"},{"type":"text","text":"</skill>\nPrivate note"}]}}),
    ];
    fs::write(
        sessions.join("active.jsonl"),
        rows.iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    let enrolled = f.plugin(
        PI,
        json!({"op":"resolve_caller","endpoint_pid":f.pid(process),"cwd":f.dir}),
    );
    assert_eq!(enrolled["ok"], true, "{enrolled}");
    assert_eq!(enrolled["caller"]["session_id"], "active-session");
    assert_eq!(enrolled["caller"]["title"], "Work");
    assert_eq!(enrolled["caller"]["about"], "Prompt <skill");
    let cache_path = f
        .state
        .join(format!("pi/endpoints/{}.json", f.pid(process)));
    let mut cached: Value = read_json(&cache_path);
    assert_eq!(cached["identity"], enrolled["caller"]["process_identity"]);
    use std::os::unix::fs::MetadataExt;
    let inode = fs::File::open(&cache_path).unwrap();
    let same = f.plugin(
        PI,
        json!({"op":"resolve_caller","endpoint_pid":f.pid(process),"cwd":f.dir}),
    );
    assert_eq!(same, enrolled);
    assert_eq!(
        fs::metadata(&cache_path).unwrap().ino(),
        inode.metadata().unwrap().ino()
    );
    let stale = f.plugin(PI,json!({"op":"probe","endpoint_pid":f.pid(process),"session_id":enrolled["caller"]["session_id"],"process_identity":{"started_at":"old"}}));
    assert_eq!(stale["status"], "closed_definitive");
    let mismatch=f.plugin(PI,json!({"op":"resolve_caller","endpoint_pid":f.pid(process),"cwd":f.dir,"meta":{"expected_session_id":"different"}}));
    assert_eq!(mismatch["error_code"], "BINDING_REQUIRED", "{mismatch}");
    assert_eq!(f.plugin(PI,json!({"op":"probe","endpoint_pid":f.pid(process),"session_id":enrolled["caller"]["session_id"]}))["status"],"alive");
    f.env.remove("CITO_PI_PROCESS_DISCOVERY");
    let probe = || {
        f.plugin(PI, json!({"op":"probe","endpoint_pid":f.pid(process),"session_id":enrolled["caller"]["session_id"]}))
    };
    assert_eq!(
        probe()["status"],
        "transient_error",
        "A matching live invocation survives the absent reload socket"
    );
    fs::create_dir_all(f.state.join("sockets")).unwrap();
    fs::write(
        f.state
            .join(format!("sockets/pi-pid-{}.sock", f.pid(process))),
        "stale socket",
    )
    .unwrap();
    assert_eq!(probe()["status"], "transient_error");
    // Simulate the retained identity of an earlier invocation with the same
    // command. Only the start time differs; command-only checks cannot catch it.
    cached["identity"]["started_at"] = json!("previous-invocation");
    fs::write(&cache_path, cached.to_string()).unwrap();
    let response = probe();
    assert_eq!(response["status"], "closed_definitive", "{response}");
    assert_eq!(response["reason"], "Endpoint process identity changed");
    f.stop(process);
}

#[test]
fn codex_rollout_errors_are_isolated_and_non_utf8_lines_are_lossy() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let app = f.dir.join("codex.mjs");
    fs::write(&app, "console.log('ready'); setInterval(()=>{},1000)").unwrap();
    let process = spawn_interactive(&f, "node", &[app.to_str().unwrap()], &[]);
    wait(|| f.output(process, false).contains("ready"));
    fs::create_dir_all(f.home.join(".codex")).unwrap();
    let db = cito_native::database::Database::open(&f.home.join(".codex/state_5.sqlite")).unwrap();
    db.execute("CREATE TABLE threads(id TEXT,cwd TEXT,archived INTEGER,recency_at_ms INTEGER,rollout_path TEXT)",&[]).unwrap();
    let valid = f.dir.join("valid.jsonl");
    let lossy = f.dir.join("lossy.jsonl");
    fs::write(&valid, concat!(
        "{\"timestamp\":\"2026-01-01T05:30:00.123456+05:30\",\"payload\":{\"type\":\"user_message\",\"message\":\"valid\"}}\n",
        "{\"timestamp\":\"2026-02-29T00:00:00Z\",\"payload\":{\"type\":\"user_message\",\"message\":\"invalid date\"}}\n",
    )).unwrap();
    fs::write(&lossy,b"{\"timestamp\":\"2025-12-31T21:00:00.123-03:00\",\"payload\":{\"type\":\"user_message\",\"message\":\"bad\xffencoding\"}}\n").unwrap();
    for (sid, path, recency) in [
        ("valid", valid, 1_767_225_600u64),
        ("lossy", lossy, 1_767_225_600_000),
        ("unreadable", f.dir.clone(), 1_767_225_600_000),
    ] {
        db.execute(
            "INSERT INTO threads VALUES(?,'/repo',0,?,?)",
            &[json!(sid), json!(recency), json!(path)],
        )
        .unwrap();
    }
    let response = f.plugin(CODEX, json!({"op":"discover_sessions"}));
    assert_eq!(response["ok"], true, "{response}");
    let rows = response["sessions"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    for sid in ["valid", "lossy"] {
        let row = rows.iter().find(|row| row["session_id"] == sid).unwrap();
        assert_eq!(row["activity"]["kind"], "user_turn");
        assert_eq!(row["activity"]["at_ms"], 1_767_225_600_123u64);
        assert_eq!(row["updated_at_ms"], 1_767_225_600_000u64);
    }
    assert!(rows
        .iter()
        .find(|row| row["session_id"] == "unreadable")
        .unwrap()["activity"]
        .is_null());
    f.stop(process);
}
#[test]
fn codex_setup_redacts_invalid_toml_source() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let config = f.home.join(".codex/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "credential = 'secret-value' unexpected\n").unwrap();
    let rejected = f.plugin(CODEX, json!({"op":"setup_inspect"}));
    assert_eq!(rejected["ok"], false, "{rejected}");
    assert!(!rejected.to_string().contains("secret-value"), "{rejected}");
    fs::write(&config, "").unwrap();
    assert_eq!(f.plugin(CODEX, json!({"op":"setup_apply"}))["ok"], true);
}

#[test]
fn codex_checkpoint_migrates_and_consumes_each_effect_once() {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::MetadataExt;
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let app = f.dir.join("codex.mjs");
    fs::write(&app, "console.log('ready'); setInterval(()=>{},1000);").unwrap();
    let process = spawn_interactive(&f, "node", &[app.to_str().unwrap()], &[]);
    wait(|| f.output(process, false).contains("ready"));
    let db = cito_native::database::Database::open(&f.home.join(".codex/state_5.sqlite")).unwrap();
    db.execute("CREATE TABLE threads(id TEXT,cwd TEXT,archived INTEGER,recency_at_ms INTEGER,rollout_path TEXT)", &[]).unwrap();
    let rollout = f.dir.join("rollout.jsonl");
    let event = |timestamp| {
        format!(
            "{}\n",
            json!({"timestamp":timestamp,"payload":{"type":"user_message","message":"Identical text"}})
        )
    };
    fs::write(&rollout, event("2026-01-01T00:00:00.000Z")).unwrap();
    db.execute(
        "INSERT INTO threads VALUES('thread','/repo',0,1,?)",
        &[json!(rollout)],
    )
    .unwrap();
    let checkpoint = f
        .state
        .join("activity/codex")
        .join(format!("{:x}.json", Sha256::digest(b"thread")));
    fs::create_dir_all(checkpoint.parent().unwrap()).unwrap();
    let effects = json!([format!("{:x}", Sha256::digest(b"Identical text"))]);
    // Legacy state migrates on the next successful atomic publication.
    fs::write(&checkpoint, json!({"effects":effects}).to_string()).unwrap();
    fs::write(checkpoint.with_extension("source.json"), "{}").unwrap();
    let discover = || {
        let response = f.plugin(CODEX, json!({"op":"discover_sessions"}));
        assert_eq!(response["ok"], true, "{response}");
        response["sessions"][0]["activity"].clone()
    };
    assert_eq!(discover()["kind"], "cito_effect");
    let saved: Value = read_json(&checkpoint);
    assert_eq!(saved["effects"], json!([]));
    assert_eq!(
        saved["cursor"]["offset"],
        fs::metadata(&rollout).unwrap().len()
    );
    let inode = fs::metadata(&checkpoint).unwrap().ino();
    assert_eq!(
        discover()["kind"],
        "cito_effect",
        "Consumed effects must not replay"
    );
    assert_eq!(
        fs::metadata(&checkpoint).unwrap().ino(),
        inode,
        "No-op scan must not rewrite checkpoint"
    );
    // Each invocation restarts the provider; an identical genuine user message
    // after the consumed wake must receive user attribution.
    let mut file = fs::OpenOptions::new().append(true).open(&rollout).unwrap();
    write!(file, "{}", event("2026-01-01T00:01:00.000Z")).unwrap();
    let user = discover();
    assert_eq!(user["kind"], "user_turn");
    assert_eq!(user["at_ms"], 1_767_225_660_000u64);
    assert_eq!(discover(), user);
    f.stop(process);
}

#[test]
fn codex_rollout_catches_up_after_unscanned_wake_eviction() {
    use sha2::{Digest, Sha256};
    let _lock = serial();
    let mut f = Fixture::new(json!({}));
    let app = f.dir.join("codex.mjs");
    fs::write(&app, "console.log('ready'); setInterval(()=>{},1000);").unwrap();
    let process = spawn_interactive(&f, "node", &[app.to_str().unwrap()], &[]);
    wait(|| f.output(process, false).contains("ready"));
    let db = cito_native::database::Database::open(&f.home.join(".codex/state_5.sqlite")).unwrap();
    db.execute(
        "CREATE TABLE threads(id TEXT,cwd TEXT,recency_at_ms INTEGER,rollout_path TEXT)",
        &[],
    )
    .unwrap();
    let rollout = f.dir.join("rollout.jsonl");
    db.execute(
        "INSERT INTO threads VALUES('thread','/repo',1,?)",
        &[json!(rollout)],
    )
    .unwrap();
    let mut file = fs::File::create(&rollout).unwrap();
    let event = |text: &str| json!({"timestamp":"2026-01-01T00:00:00Z","payload":{"type":"user_message","message":text}});
    // A full persisted window followed by a real queue insertion crosses the cap.
    let effects: Vec<_> = (0..256)
        .map(|i| format!("{:x}", Sha256::digest(format!("wake-{i}"))))
        .collect();
    let checkpoint = f
        .state
        .join("activity/codex")
        .join(format!("{:x}.json", Sha256::digest(b"thread")));
    fs::create_dir_all(checkpoint.parent().unwrap()).unwrap();
    fs::write(&checkpoint, json!({"effects":effects}).to_string()).unwrap();
    let queue = f.dir.join("queue");
    script(&queue, "#!/bin/sh\nexit 0\n");
    f.env
        .insert("CITO_CODEX_BIN".into(), queue.display().to_string());
    let sent = f.plugin(
        CODEX,
        json!({"op":"wake","session_id":"thread","text":"wake-256","checkpoint_only":true}),
    );
    assert_eq!(sent["queue_confirmed"], true, "{sent}");
    assert_eq!(
        read_json(&checkpoint)["effects"].as_array().unwrap().len(),
        256
    );
    let activity =
        || f.plugin(CODEX, json!({"op":"discover_sessions"}))["sessions"][0]["activity"].clone();
    writeln!(file, "{}", event("wake-0")).unwrap();
    assert_eq!(activity()["kind"], "cito_effect");
    for i in 1..=256 {
        writeln!(file, "{}", event(&format!("wake-{i}"))).unwrap();
    }
    assert_eq!(activity()["kind"], "cito_effect");
    writeln!(file, "{}", event("wake-0")).unwrap();
    assert_eq!(activity()["kind"], "user_turn");
}

#[test]
fn codex_activity_is_durable_unbounded_and_wal_errors_reach_probe() {
    let _lock = serial();
    let mut f = Fixture::new(json!({}));
    let home = f.dir.join("source #?%");
    fs::create_dir_all(&home).unwrap();
    f.env.insert(
        "CITO_CODEX_HOME".into(),
        home.to_string_lossy().into_owned(),
    );
    assert_eq!(f.plugin(CODEX, json!({"op":"setup_apply"}))["ok"], true);
    let app = f.dir.join("codex.mjs");
    fs::write(&app, "console.log('ready'); setInterval(()=>{},1000);").unwrap();
    let process = spawn_interactive(&f, "node", &[app.to_str().unwrap()], &[]);
    wait(|| f.output(process, false).contains("ready"));
    let source = f.dir.join("source.sqlite");
    let db = cito_native::database::Database::open(&source).unwrap();
    db.execute("PRAGMA journal_mode=WAL; CREATE TABLE threads(id TEXT,cwd TEXT,archived INTEGER,recency_at_ms INTEGER,rollout_path TEXT); PRAGMA wal_checkpoint(TRUNCATE)",&[]).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let rollout = f.dir.join("rollout.jsonl ");
    fs::write(&rollout,"{\"timestamp\":\"2026-01-01T00:00:00.000Z\",\"payload\":{\"type\":\"user_message\",\"message\":\"User work\"}}\n").unwrap();
    for i in 0..12 {
        db.execute(
            "INSERT INTO threads VALUES(?,'/repo',0,?,NULL)",
            &[json!(format!("recent-{i}")), json!(now + i)],
        )
        .unwrap();
    }
    db.execute(
        "INSERT INTO threads VALUES('thread','/repo',0,?,?)",
        &[json!(now), json!(rollout)],
    )
    .unwrap();
    let path = home.join("state_5.sqlite");
    fs::copy(&source, &path).unwrap();
    fs::copy(
        source.with_extension("sqlite-wal"),
        path.with_extension("sqlite-wal"),
    )
    .unwrap();
    assert!(!path.with_extension("sqlite-shm").exists());
    let discover = |f: &Fixture| f.plugin(CODEX, json!({"op":"discover_sessions"}));
    let first = discover(&f);
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(first["sessions"].as_array().unwrap().len(), 13);
    let activity = |v: &Value| {
        v["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["session_id"] == "thread")
            .unwrap()["activity"]
            .clone()
    };
    let before = activity(&first);
    assert_eq!(before["kind"], "user_turn");
    assert_eq!(before["at_ms"], 1_767_225_600_000u64);
    let checkpoints = || {
        use std::os::unix::fs::MetadataExt;
        let mut rows: Vec<_> = fs::read_dir(f.state.join("activity/codex"))
            .unwrap()
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
            .map(|entry| {
                let m = entry.metadata().unwrap();
                (entry.path(), m.ino(), m.mtime(), m.mtime_nsec())
            })
            .collect();
        rows.sort();
        rows
    };
    let unchanged = checkpoints();
    assert!(!unchanged.is_empty());
    assert_eq!(
        activity(&discover(&f)),
        before,
        "Provider restarts and refreshes preserve source revisions"
    );
    assert_eq!(
        checkpoints(),
        unchanged,
        "No-op discovery must not rewrite source checkpoints or change their mtimes"
    );
    let binary = f.dir.join("queue");
    script(&binary, "#!/bin/sh\nexit 0\n");
    f.env.insert(
        "CITO_CODEX_BIN".into(),
        binary.to_string_lossy().into_owned(),
    );
    let wake = "Cito · Incoming work";
    let queued = f.plugin(
        CODEX,
        json!({"op":"wake","session_id":"thread","text":wake,"checkpoint_only":true}),
    );
    assert_eq!(queued["queue_written"], true, "{queued}");
    use std::io::Write;
    let mut file = fs::OpenOptions::new().append(true).open(&rollout).unwrap();
    writeln!(file,"{}",json!({"timestamp":"2026-01-01T00:01:00.000Z","payload":{"type":"user_message","message":wake}})).unwrap();
    assert_eq!(
        activity(&discover(&f)),
        before,
        "Cito effects cannot renew qualifying user activity"
    );
    drop(file);
    let target = cito_native::database::Database::open(&path).unwrap();
    target
        .execute(
            "UPDATE threads SET recency_at_ms=? WHERE id='thread'",
            &[json!(now + 1)],
        )
        .unwrap();
    assert_eq!(
        activity(&discover(&f)),
        before,
        "A newer DB row cannot requalify an old rollout turn"
    );
    let replacement = rollout.with_extension("replacement");
    fs::copy(&rollout, &replacement).unwrap();
    fs::rename(&replacement, &rollout).unwrap();
    assert_eq!(
        activity(&discover(&f)),
        before,
        "Rotated rollout must preserve consumed wake attribution"
    );
    let mut file = fs::OpenOptions::new().append(true).open(&rollout).unwrap();
    writeln!(file,"{}",json!({"timestamp":"2026-01-01T00:02:00.000Z","payload":{"type":"user_message","message":wake}})).unwrap();
    // Tool output after a user turn can exceed a fixed tail slice. It must not
    // hide the qualifying turn or become new activity on subsequent refreshes.
    writeln!(file,"{}",json!({"timestamp":"2026-01-01T00:03:00.000Z","payload":{"type":"tool_output","text":"x".repeat(300_000)}})).unwrap();
    let after = activity(&discover(&f));
    assert!(after["revision"].as_u64() > before["revision"].as_u64());
    assert_eq!(after["at_ms"], 1_767_225_720_000u64);
    writeln!(file,"{}",json!({"timestamp":"2026-01-01T00:04:00.000Z","payload":{"type":"user_message","message":"Another genuine turn"}})).unwrap();
    assert_eq!(
        activity(&discover(&f)),
        after,
        "Rollout alone cannot advance the durable DB revision"
    );
    target
        .execute(
            "UPDATE threads SET recency_at_ms=? WHERE id='thread'",
            &[json!(now + 2)],
        )
        .unwrap();
    let after = activity(&discover(&f));
    assert_eq!(after["revision"], now + 2);
    assert_eq!(after["at_ms"], 1_767_225_840_000u64);
    target
        .execute(
            "UPDATE threads SET recency_at_ms=? WHERE id='thread'",
            &[json!(now - 10)],
        )
        .unwrap();
    assert_eq!(
        activity(&discover(&f))["revision"],
        after["revision"],
        "Durable source high-water revisions cannot regress after a provider timestamp rollback"
    );
    assert_eq!(activity(&discover(&f))["at_ms"], after["at_ms"]);
    drop(file);
    target
        .execute("UPDATE threads SET archived=1 WHERE id='thread'", &[])
        .unwrap();
    assert_eq!(
        f.plugin(CODEX, json!({"op":"probe","session_id":"thread"}))["status"],
        "closed_definitive"
    );
    target.execute("ALTER TABLE threads RENAME TO saved_threads; CREATE VIEW threads AS SELECT id,cwd,missing_function(archived) AS archived FROM saved_threads",&[]).unwrap();
    let rejected = f.plugin(CODEX, json!({"op":"probe","session_id":"thread"}));
    assert_eq!(
        rejected["ok"], false,
        "An archived lookup error cannot become alive: {rejected}"
    );
    assert!(rejected["status"].is_null());
    let text = rejected.to_string();
    assert!(!text.contains("missing_function") && !text.contains("SQLite"));
}
#[test]
fn codex_no_rollout_effect_is_delivery_bound_and_new_user_revision_recovers() {
    let _lock = serial();
    let mut f = Fixture::new(json!({}));
    let source =
        cito_native::database::Database::open(&f.home.join(".codex/state_5.sqlite")).unwrap();
    source
        .execute(
            "CREATE TABLE threads(id TEXT,cwd TEXT,archived INTEGER,recency_at_ms INTEGER)",
            &[],
        )
        .unwrap();
    let now = cito_native::plugins::now_ms();
    source
        .execute(
            "INSERT INTO threads VALUES('thread','/repo',0,?)",
            &[json!(now)],
        )
        .unwrap();
    // A live, fixture-owned process stands in for the provider.
    let app = f.dir.join("codex.mjs");
    fs::write(&app, "console.log('ready'); setInterval(()=>{},1000);").unwrap();
    let app = spawn_interactive(&f, "node", &[app.to_str().unwrap()], &[]);
    wait(|| f.output(app, false).contains("ready"));
    let activity = |f: &Fixture| {
        f.plugin(
            CODEX,
            json!({"op":"discover_sessions","endpoint_pid":f.pid(app)}),
        )["sessions"][0]["activity"]
            .clone()
    };
    f.env.insert(
        "CITO_CODEX_BIN".into(),
        f.dir.join("missing").display().to_string(),
    );
    let failed = f.plugin(
        CODEX,
        json!({"op":"wake","session_id":"thread","text":"Wake","checkpoint_only":true}),
    );
    assert_eq!(failed["outcome"], "driver_unavailable", "{failed}");
    assert_eq!(activity(&f)["kind"], "unknown");
    let binary = f.dir.join("queue");
    script(&binary, "#!/bin/sh\nexit 0\n");
    f.env
        .insert("CITO_CODEX_BIN".into(), binary.display().to_string());
    let sent = f.plugin(
        CODEX,
        json!({"op":"wake","session_id":"thread","text":"Wake","checkpoint_only":true}),
    );
    assert_eq!(sent["queue_confirmed"], true, "{sent}");
    let repeated = f.plugin(
        CODEX,
        json!({"op":"wake","session_id":"thread","text":"Wake","checkpoint_only":true}),
    );
    assert_eq!(repeated["queue_confirmed"], true, "{repeated}");
    let ledger = fs::read_dir(f.state.join("activity/codex"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .unwrap();
    let ledger: Value = read_json(ledger);
    assert_eq!(
        ledger["effects"].as_array().unwrap().len(),
        2,
        "Two distinct insertions with identical text retain two effects"
    );
    let effect = activity(&f);
    assert_eq!(effect["kind"], "cito_effect");
    assert_eq!(activity(&f), effect, "Refresh cannot invent activity");
    source
        .execute("UPDATE threads SET recency_at_ms=?", &[json!(now + 1)])
        .unwrap();
    let user = activity(&f);
    assert_eq!(user["kind"], "user_turn", "{user}");
    assert_eq!(user["revision"], now + 1);
    assert_eq!(activity(&f), user);
    // Fail attribution after insertion, rather than preventing the new in-flight
    // guard from being established before the queue command starts.
    script(
        &binary,
        "#!/bin/sh\nrm -rf \"$CITO_STATE_DIR/activity\"\nprintf broken > \"$CITO_STATE_DIR/activity\"\nexit 0\n",
    );
    let confirmed = f.plugin(
        CODEX,
        json!({"op":"wake","session_id":"thread","text":"Another wake","checkpoint_only":true}),
    );
    assert_eq!(confirmed["queue_written"], true, "{confirmed}");
    assert_eq!(confirmed["queue_confirmed"], true, "{confirmed}");
    assert!(confirmed["reason"]
        .as_str()
        .unwrap()
        .contains("attribution"));
    script(
        &binary,
        "#!/bin/sh\ntouch \"$TMPDIR/queue-called\"\nexit 0\n",
    );
    let unguarded = f.plugin(
        CODEX,
        json!({"op":"wake","session_id":"thread","text":"Unguarded wake","checkpoint_only":true}),
    );
    assert_eq!(unguarded["queue_written"], false, "{unguarded}");
    assert!(
        !f.dir.join("queue-called").exists(),
        "A wake must establish its guard before insertion"
    );
}
#[test]
fn codex_inflight_wake_defers_source_checkpoint_until_delivery_settles() {
    let _lock = serial();
    for (with_rollout, prior_effect, deliver, interrupted) in [
        (false, false, true, false),
        (false, true, true, false),
        (true, false, true, false),
        (false, false, false, false),
        (true, false, false, false),
        (true, false, true, true),
        (false, true, true, true),
    ] {
        let mut f = Fixture::new(json!({}));
        let source =
            cito_native::database::Database::open(&f.home.join(".codex/state_5.sqlite")).unwrap();
        source.execute("CREATE TABLE threads(id TEXT,cwd TEXT,archived INTEGER,recency_at_ms INTEGER,rollout_path TEXT)", &[]).unwrap();
        let now = cito_native::plugins::now_ms();
        let rollout = f.dir.join("rollout.jsonl");
        fs::write(&rollout, "{\"timestamp\":\"2026-01-01T00:00:00.000Z\",\"payload\":{\"type\":\"user_message\",\"message\":\"Previous user turn\"}}\n").unwrap();
        source
            .execute(
                "INSERT INTO threads VALUES('thread','/repo',0,?,?)",
                &[
                    json!(now),
                    if with_rollout {
                        json!(rollout)
                    } else {
                        Value::Null
                    },
                ],
            )
            .unwrap();
        let app = f.dir.join("codex.mjs");
        fs::write(&app, "console.log('ready'); setInterval(()=>{},1000);").unwrap();
        let app = spawn_interactive(&f, "node", &[app.to_str().unwrap()], &[]);
        wait(|| f.output(app, false).contains("ready"));
        // Seed an older fallback attribution so the race covers both unknown
        // fallback activity and a previously recovered user_turn.
        let binary = f.dir.join("queue");
        script(&binary, "#!/bin/sh\nexit 0\n");
        f.env
            .insert("CITO_CODEX_BIN".into(), binary.display().to_string());
        if prior_effect {
            let seed = f.plugin(CODEX, json!({"op":"wake","session_id":"thread","text":"Earlier wake","checkpoint_only":true}));
            assert_eq!(seed["queue_confirmed"], true, "{seed}");
        }
        source
            .execute("UPDATE threads SET recency_at_ms=?", &[json!(now + 1)])
            .unwrap();
        let discover = |f: &Fixture| {
            let response = f.plugin(
                CODEX,
                json!({"op":"discover_sessions","endpoint_pid":f.pid(app)}),
            );
            assert_eq!(response["ok"], true, "{response}");
            response["sessions"][0]["activity"].clone()
        };
        let before = discover(&f);
        assert_eq!(
            before["kind"],
            if with_rollout || prior_effect {
                "user_turn"
            } else {
                "unknown"
            }
        );
        let cursor = fs::read_dir(f.state.join("activity/codex"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.extension().is_some_and(|ext| ext == "json"))
            .unwrap();
        let checkpoint: Value = read_json(&cursor);
        let marker = f.dir.join("published");
        let release = f.dir.join("release");
        script(
            &binary,
            r#"#!/usr/bin/env python3
import json, os, pathlib, sqlite3, sys, time
root = pathlib.Path(os.environ["TMPDIR"])
if os.environ["DELIVER"] == "1":
    with sqlite3.connect(pathlib.Path(os.environ["HOME"]) / ".codex/state_5.sqlite") as db:
        db.execute("UPDATE threads SET recency_at_ms=?", (int(os.environ["WAKE_REVISION"]),))
    if os.environ["WITH_ROLLOUT"] == "1":
        with (root / "rollout.jsonl").open("a") as file:
            file.write(json.dumps({"timestamp":"2026-01-01T00:01:00.000Z", "payload":{"type":"user_message", "message":sys.argv[-1]}}) + "\n")
            file.write(json.dumps({"timestamp":"2026-01-01T00:01:00.001Z", "payload":{"type":"message", "role":"user", "content":[{"text":sys.argv[-1]}]}}) + "\n")
(root / "published").touch()
deadline = time.monotonic() + 8
while not (root / "release").exists():
    if time.monotonic() >= deadline:
        sys.exit(2)
    time.sleep(0.01)
(root / "finished").touch()
sys.exit(0 if os.environ["DELIVER"] == "1" else 1)
"#,
        );
        f.env
            .insert("DELIVER".into(), if deliver { "1" } else { "0" }.into());
        f.env.insert(
            "WITH_ROLLOUT".into(),
            if with_rollout { "1" } else { "0" }.into(),
        );
        f.env.insert("WAKE_REVISION".into(), (now + 2).to_string());
        let wake = f.spawn(CODEX, &[], &[]);
        f.send(wake, json!({"op":"wake","session_id":"thread","text":"Cito wake","checkpoint_only":true,"state_dir":f.state,"env":f.env}));
        f.eof(wake);
        wait(|| {
            assert!(!f.exited(wake), "{}", f.output(wake, true));
            marker.exists()
        });
        assert!(!release.exists());
        let inflight = discover(&f);
        assert_eq!(inflight["kind"], "cito_effect", "{inflight}");
        assert_eq!(
            inflight["revision"],
            if deliver { now + 2 } else { now + 1 }
        );
        let inflight_ledger: Value = read_json(&cursor);
        assert_eq!(
            inflight_ledger["cursor"], checkpoint["cursor"],
            "In-flight discovery must not checkpoint a queue record"
        );
        assert!(
            inflight_ledger["effects"]
                .as_array()
                .is_some_and(|effects| !effects.is_empty()),
            "Pending attribution must precede the queue effect"
        );
        assert!(
            !f.exited(wake),
            "Discovery must run before queue completion"
        );
        assert!(f.frames(wake).is_empty());
        if interrupted {
            // The queue has published both carriers, while its caller loses the insertion receipt.
            f.signal(wake, libc::SIGKILL);
            fs::write(&release, "").unwrap();
            wait(|| f.exited(wake));
            wait(|| f.dir.join("finished").exists());
            assert!(f.frames(wake).is_empty());
            let recovered = discover(&f);
            if with_rollout {
                assert_eq!(recovered["kind"], "user_turn");
                assert_eq!(recovered["at_ms"], before["at_ms"], "An insertion with no receipt remains attributable to Cito across both carriers");
            } else {
                assert_eq!(recovered["kind"], "cito_effect");
                source
                    .execute("UPDATE threads SET recency_at_ms=?", &[json!(now + 3)])
                    .unwrap();
                assert_eq!(discover(&f)["kind"], "user_turn");
            }
            continue;
        }
        fs::write(&release, "").unwrap();
        wait(|| f.exited(wake));
        let response = f.frames(wake).pop().unwrap();
        if deliver {
            assert_eq!(response["queue_confirmed"], true, "{response}");
            let settled = discover(&f);
            if with_rollout {
                assert_eq!(settled["kind"], "user_turn");
                assert_eq!(
                    settled["at_ms"], before["at_ms"],
                    "Wake cannot become a new user turn"
                );
            } else {
                assert_eq!(settled["kind"], "cito_effect", "{settled}");
            }
        } else {
            assert_eq!(response["queue_written"], false, "{response}");
            assert_eq!(
                discover(&f),
                before,
                "Failed delivery must release the guard without adding an effect"
            );
            let ledger = cursor.clone();
            if ledger.exists() {
                let ledger: Value = read_json(ledger);
                assert!(ledger["effects"].as_array().is_none_or(Vec::is_empty));
                assert!(ledger["fallback"].is_null());
            }
        }
        source
            .execute("UPDATE threads SET recency_at_ms=?", &[json!(now + 3)])
            .unwrap();
        if with_rollout {
            use std::io::Write;
            let mut file = fs::OpenOptions::new().append(true).open(&rollout).unwrap();
            writeln!(file, "{}", json!({"timestamp":"2026-01-01T00:02:00.000Z","payload":{"type":"user_message","message":"Next genuine user turn"}})).unwrap();
        }
        let user = discover(&f);
        assert_eq!(
            user["kind"],
            if deliver || with_rollout {
                "user_turn"
            } else {
                "unknown"
            }
        );
        assert_eq!(user["revision"], now + 3);
        if with_rollout {
            assert_eq!(user["at_ms"], 1_767_225_720_000u64);
        }
        assert_eq!(
            discover(&f),
            user,
            "Repeated discovery must preserve settled attribution"
        );
    }
}
#[test]
fn codex_metadata_validation_and_sqlite_thread_projection() {
    let _lock = serial();
    let mut f = Fixture::new(json!({}));
    for meta in [
        json!({"openai/threadId":"thread-a"}),
        json!({"threadId":"thread-a"}),
        json!({"codexThreadId":"thread-a"}),
    ] {
        assert_eq!(
            f.plugin(
                CODEX,
                json!({"op":"resolve_caller","meta":meta,"cwd":"/repo"})
            )["caller"]["session_id"],
            "thread-a"
        );
    }
    for headers in [
        json!({"x-codex-turn-metadata":"{\"thread_id\":\"thread-a\"}"}),
        json!({"x-codex-turn-metadata":{"session_id":"thread-a"}}),
    ] {
        assert_eq!(
            f.plugin(CODEX, json!({"op":"resolve_caller","headers":headers}))["caller"]
                ["session_id"],
            "thread-a"
        );
    }
    for meta in [
        json!({"codexThreadId":"a","openai/threadId":"b"}),
        json!({"codexThreadId":"a","pi_pid":123}),
        json!({"endpoint_pid":1,"caller_pid":2}),
    ] {
        assert_eq!(
            f.plugin(CODEX, json!({"op":"resolve_caller","meta":meta}))["error_code"],
            "INVALID_INPUT"
        );
    }
    let db = cito_native::database::Database::open(&f.home.join(".codex/state_5.sqlite")).unwrap();
    db.execute("CREATE TABLE metadata(key TEXT)", &[]).unwrap();
    let absent_table = f.plugin(
        CODEX,
        json!({"op":"resolve_caller","meta":{"threadId":"schema-pending"},"cwd":"/repo"}),
    );
    assert_eq!(
        absent_table["caller"]["session_id"], "schema-pending",
        "An absent threads table is not a database IO failure: {absent_table}"
    );
    db.execute("CREATE TABLE threads(id TEXT, cwd TEXT, archived INTEGER, recency_at_ms INTEGER, title TEXT, git_branch TEXT, git_origin_url TEXT); INSERT INTO threads VALUES('active','/repo',0,200,'Active work','main','git@example.com:acme/service.git'),('archived','/repo',1,300,'Archived','old','https://example.com/acme/service.git')",&[]).unwrap();
    let result = f.plugin(
        CODEX,
        json!({"op":"resolve_caller","cli_cmd":"listen","cwd":"/repo"}),
    );
    assert_eq!(result["caller"]["session_id"], "active");
    assert_eq!(result["caller"]["repo"], "acme/service");
    assert_eq!(result["caller"]["branch"], "main");
    assert_eq!(
        f.plugin(
            CODEX,
            json!({"op":"resolve_caller","meta":{"threadId":"archived"},"require_open":true})
        )["error_code"],
        "SESSION_NOT_OPEN"
    );
    assert_eq!(
        f.plugin(
            CODEX,
            json!({"op":"resolve_caller","meta":{"threadId":"archived"},"require_open":false})
        )["caller"]["session_id"],
        "archived"
    );
    assert_eq!(
        f.plugin(CODEX, json!({"op":"probe","session_id":"archived"}))["status"],
        "closed_definitive"
    );
    // A signed interpreter running a user-space CLI script exercises process
    // discovery without launching a desktop app or touching host services.
    let cli = f.dir.join("codex.js");
    fs::write(
        &cli,
        "console.log(JSON.stringify({op:'ready'})); setInterval(()=>{},1000);",
    )
    .unwrap();
    let process = spawn_interactive(
        &f,
        "node",
        &[cli.to_str().unwrap(), "resume", "active", "exec"],
        &[],
    );
    wait(|| f.frames_for(process, "ready").next().is_some());
    let noninteractive = spawn_interactive(
        &f,
        "node",
        &[cli.to_str().unwrap(), "--config", "model=sample", "exec"],
        &[],
    );
    wait(|| f.frames_for(noninteractive, "ready").next().is_some());
    assert_eq!(
        f.plugin(
            CODEX,
            json!({"op":"discover_sessions","endpoint_pid":f.pid(noninteractive)})
        )["sessions"],
        json!([])
    );
    f.stop(noninteractive);
    let git = f.dir.join("tools/git");
    script(&git, "#!/bin/sh\necho git >> \"$HOME/git-calls\"\nexit 1\n");
    f.env.insert(
        "PATH".into(),
        format!("{}:{}", git.parent().unwrap().display(), f.env["PATH"]),
    );
    let failed_process = f.plugin(
        CODEX,
        json!({"op":"discover_sessions","endpoint_pid":i32::MAX}),
    );
    assert_eq!(
        failed_process["ok"], false,
        "Process inspection errors must not look empty: {failed_process}"
    );
    assert!(failed_process["sessions"].is_null());
    let discover = || f.plugin(CODEX, json!({"op":"discover_sessions"}));
    assert_eq!(f.plugin(CODEX, json!({"op":"setup_apply"}))["ok"], true);
    let forwarded = f.plugin(
        CODEX,
        json!({"op":"probe","session_id":"active","_meta":{"_stdio":{"endpoint_pid":i32::MAX}}}),
    );
    assert_eq!(forwarded["status"], "alive", "{forwarded}");
    db.execute("PRAGMA journal_mode=DELETE; BEGIN EXCLUSIVE", &[])
        .unwrap();
    let started = std::time::Instant::now();
    let locked = discover();
    let probe = f.plugin(CODEX, json!({"op":"probe","session_id":"active"}));
    assert_eq!(probe["ok"], true, "{probe}");
    assert_eq!(probe["status"], "transient_error", "{probe}");
    for request in [
        json!({"op":"resolve_caller","cli_cmd":"listen","cwd":"/repo"}),
        json!({"op":"resolve_caller","meta":{"threadId":"active"},"cwd":"/repo"}),
    ] {
        let failed = f.plugin(CODEX, request);
        assert_eq!(
            failed["ok"], false,
            "A locked database must not fabricate a caller: {failed}"
        );
        assert!(failed["caller"].is_null());
    }
    db.execute("ROLLBACK", &[]).unwrap();
    assert_eq!(
        locked["ok"], false,
        "A locked database must not look empty: {locked}"
    );
    assert!(started.elapsed() >= std::time::Duration::from_millis(900));
    // One read-only connection observes a coherent committed WAL snapshot while
    // a separate writer keeps an uncommitted transaction open.
    db.execute("PRAGMA journal_mode=WAL; BEGIN IMMEDIATE; UPDATE threads SET title='Uncommitted' WHERE id='active'",&[]).unwrap();
    let started = std::time::Instant::now();
    let wal = discover();
    let elapsed = started.elapsed();
    db.execute("ROLLBACK", &[]).unwrap();
    assert_eq!(wal["sessions"][0]["title"], "Active work");
    assert!(
        elapsed < std::time::Duration::from_millis(1500),
        "{elapsed:?}"
    );
    // Older schemas omit the optional source columns.
    assert_eq!(discover()["sessions"][0]["session_id"], "active");
    db.execute(
        "ALTER TABLE threads ADD COLUMN thread_source TEXT; ALTER TABLE threads ADD COLUMN source TEXT",
        &[],
    )
    .unwrap();
    db.transaction(|c| {
        for i in 0..35 {
            let (thread_source, source) = if i % 2 == 0 {
                (json!("subagent"), Value::Null)
            } else {
                (json!("user"), json!("{\"subagent\":true}"))
            };
            c.execute("INSERT INTO threads(id,cwd,archived,recency_at_ms,title,thread_source,source) VALUES(?, '/repo', 0, ?, 'Subagent', ?, ?)", &[json!(format!("subagent-{i}")),json!(1000+i),thread_source,source])?;
        }
        for i in 0..8 {
            let (id, cwd) = if i % 2 == 0 { (json!("\u{a0}\u{2009}\u{2028}"), json!("/repo")) } else { (json!(format!("blank-{i}")), json!("\u{85}\u{3000}\u{2003}")) };
            c.execute("INSERT INTO threads(id,cwd,archived,recency_at_ms) VALUES(?, ?, 0, 2001)", &[id,cwd])?;
        }
        for (id, cwd) in [(Value::Null,json!("/repo")),(json!(""),json!("/repo")),(json!("missing-cwd"),Value::Null),(json!("empty-cwd"),json!("")),(json!(" \t"),json!("/repo")),(json!("blank-cwd"),json!(" \n"))] {
            c.execute("INSERT INTO threads(id,cwd,archived,recency_at_ms) VALUES(?, ?, 0, 2000)", &[id,cwd])?;
        }
        Ok(())
    }).unwrap();
    // Eligibility must precede the Menu slice: 35 newer subagents and invalid rows
    // cannot hide the older user thread, whose source columns are both NULL.
    let discovered = discover();
    assert_eq!(discovered["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(discovered["sessions"][0]["session_id"], "active");
    assert_eq!(discovered["sessions"][0]["title"], "Active work");
    assert_eq!(discovered["sessions"][0]["branch"], "main");
    assert_eq!(discovered["sessions"][0]["repo"], "acme/service");
    assert!(
        !f.home.join("git-calls").exists(),
        "SQLite metadata must bypass git"
    );
    db.execute("UPDATE threads SET thread_source='' WHERE id='active'", &[])
        .unwrap();
    assert_eq!(discover()["sessions"][0]["session_id"], "active");
    db.transaction(|c| {
        for i in 0..40 {
            c.execute("INSERT INTO threads(id,cwd,archived,recency_at_ms,title,thread_source,source) VALUES(?, '/other', 0, ?, 'User', 'user', 'cli')", &[json!(format!("user-{i}")),json!(3000+i)])?;
        }
        Ok(())
    }).unwrap();
    let discovered = f.plugin(CODEX, json!({"op":"discover_sessions"}));
    let sessions = discovered["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 8);
    assert_eq!(sessions[0]["session_id"], "user-39");
    // Implicit caller resolution remains unbounded and can address older threads.
    assert_eq!(
        f.plugin(
            CODEX,
            json!({"op":"resolve_caller","cli_cmd":"listen","cwd":"/repo"})
        )["caller"]["session_id"],
        "active"
    );
    // Explicit metadata lookup remains available as well.
    assert_eq!(
        f.plugin(
            CODEX,
            json!({"op":"resolve_caller","meta":{"threadId":"active"}})
        )["caller"]["session_id"],
        "active"
    );
    db.execute("UPDATE threads SET archived=1 WHERE id='active'", &[])
        .unwrap();
    assert_eq!(
        f.plugin(CODEX, json!({"op":"probe","session_id":"active"}))["status"],
        "closed_definitive"
    );
    drop(db);
    fs::remove_file(f.home.join(".codex/state_5.sqlite")).unwrap();
    assert_eq!(discover()["sessions"], json!([]));
    fs::write(f.home.join(".codex/state_5.sqlite"), "not a database").unwrap();
    assert_eq!(
        discover()["ok"],
        false,
        "Real IO/format errors must reach the discovery cache owner"
    );
    assert_eq!(
        f.plugin(CODEX, json!({"op":"probe","session_id":"active"}))["ok"],
        false,
        "Structural database errors cannot fabricate liveness"
    );
    for request in [
        json!({"op":"resolve_caller","cli_cmd":"listen","cwd":"/repo"}),
        json!({"op":"resolve_caller","meta":{"threadId":"active"},"cwd":"/repo"}),
    ] {
        let failed = f.plugin(CODEX, request);
        assert_eq!(
            failed["ok"], false,
            "Corruption must not fall back to caller metadata: {failed}"
        );
        assert!(failed["caller"].is_null());
    }
}
#[test]
fn codex_queue_literal_arguments_and_open_retry_do_not_duplicate_insertion() {
    let _lock = serial();
    let mut f = Fixture::new(json!({}));
    let queue = f.dir.join("queue");
    script(
        &queue,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"$HOME/queue-args\"\nprintf '%s' \"$CODEX_HOME\" > \"$HOME/queue-home\"\n",
    );
    f.env
        .insert("CITO_CODEX_BIN".into(), queue.display().to_string());
    f.env.insert(
        "CODEX_HOME".into(),
        f.dir.join("wrong").display().to_string(),
    );
    let request = json!({"op":"wake","session_id":"thread/a?# b","text":"a message with spaces"});
    assert_eq!(f.plugin(CODEX, request.clone())["outcome"], "delivered");
    assert_eq!(
        fs::read_to_string(f.home.join("queue-home")).unwrap(),
        f.home.join(".codex").to_str().unwrap()
    );
    assert_eq!(
        fs::read_to_string(f.home.join("queue-args")).unwrap(),
        "queue\n--resume\n--thread\nthread/a?# b\n--message\na message with spaces\n"
    );
    assert!(fs::read_to_string(f.home.join("mock-calls"))
        .unwrap()
        .contains("codex://threads/wake/thread%2Fa%3F%23%20b"));
    // The queue command is authoritative for insertion. An unreadable activity
    // database can degrade the post-queue attribution, but must not veto the command.
    fs::create_dir_all(f.home.join(".codex")).unwrap();
    fs::write(f.home.join(".codex/state_5.sqlite"), b"invalid database").unwrap();
    let mut checkpoint = request.clone();
    checkpoint["checkpoint_only"] = json!(true);
    let receipt = f.plugin(CODEX, checkpoint);
    assert_eq!(receipt["queue_confirmed"], true, "{receipt}");
    assert!(receipt["reason"].is_string(), "{receipt}");
    assert_eq!(
        fs::read_to_string(f.home.join("queue-args"))
            .unwrap()
            .lines()
            .count(),
        12
    );
    let mut retry = request;
    retry["queue_written"] = json!(true);
    let result = f.plugin(CODEX, retry.clone());
    assert_eq!(result["outcome"], "delivered_unconfirmed");
    assert_eq!(result["open_confirmed"], true);
    retry["queue_confirmed"] = json!(true);
    assert_eq!(f.plugin(CODEX, retry.clone())["outcome"], "delivered");
    script(
        std::path::Path::new(&f.env["CITO_OPEN_BIN"]),
        "#!/bin/sh\nexit 1\n",
    );
    assert_eq!(f.plugin(CODEX, retry)["open_confirmed"], false);
    assert_eq!(
        fs::read_to_string(f.home.join("queue-args"))
            .unwrap()
            .lines()
            .count(),
        12
    );
}
#[test]
fn codex_large_queue_uses_stdio_with_resolved_home_and_does_not_replay() {
    let _lock = serial();
    let mut f = Fixture::new(json!({}));
    let queue = f.dir.join("queue");
    let selected = f.dir.join("selected");
    script(
        &queue,
        r#"#!/usr/bin/env python3
import base64, hashlib, json, os, pathlib, sys
root = pathlib.Path(os.environ['TMPDIR'])
assert os.environ['CODEX_HOME'] == os.environ['CITO_CODEX_HOME']
assert sys.argv[1:] == ['app-server', 'proxy']
reader, writer = sys.stdin.buffer, sys.stdout.buffer
assert reader.readline() == b'GET /rpc HTTP/1.1\r\n'
headers = {}
while (line := reader.readline()) != b'\r\n':
    name, value = line.split(b':', 1)
    headers[name.lower()] = value.strip()
key = headers[b'sec-websocket-key']
assert len(base64.b64decode(key)) == 16
accept = base64.b64encode(hashlib.sha1(key + b'258EAFA5-E914-47DA-95CA-C5AB0DC85B11').digest())
writer.write(b'HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ' + accept + b'\r\n\r\n')
writer.flush()
def receive(opcode=1):
    flags, marker = reader.read(2)
    assert flags == 128 | opcode and marker & 128
    length = marker & 127
    if length in (126, 127):
        length = int.from_bytes(reader.read({126: 2, 127: 8}[length]), 'big')
    mask = reader.read(4)
    return bytes(byte ^ mask[i % 4] for i, byte in enumerate(reader.read(length)))
def request():
    return json.loads(receive())
def send(flags, payload):
    assert len(payload) < 126
    writer.write(bytes([flags, len(payload)]) + payload)
    writer.flush()
def reply(request, result):
    send(0x81, json.dumps({'id': request['id'], 'result': result}).encode())
init = request()
assert init['method'] == 'initialize' and init['params']['capabilities']['experimentalApi']
reply(init, {})
assert request()['method'] == 'initialized'
queue = request()
assert queue['method'] == 'thread/queue/add'
assert queue['params']['threadId'] == 'session-a'
with (root / 'queue-calls').open('a') as calls:
    calls.write('insert\n')
(root / 'card').write_text(queue['params']['input'][0]['text'])
if os.environ.get('DROP_QUEUE_RESPONSE') == '1':
    sys.exit(0)
answer = json.dumps({'id': queue['id'], 'result': {'queuedSubmission': {'id': 'queued'}}}).encode()
send(0x01, answer[:17])
send(0x89, b'ping')
assert receive(10) == b'ping'
send(0x80, answer[17:])
status = request()
assert status['method'] == 'thread/read'
reply(status, {'thread': {'status': {'type': 'notLoaded'}}})
resume = request()
assert resume['method'] == 'thread/resume'
(root / 'resumed').touch()
reply(resume, {})
"#,
    );
    for (key, value) in [
        ("CITO_CODEX_BIN", queue),
        ("CITO_CODEX_HOME", selected),
        ("CODEX_HOME", f.dir.join("wrong")),
    ] {
        f.env.insert(key.into(), value.display().to_string());
    }
    let text = "literal ' \"\n$value α".repeat(24_000);
    let request = json!({"op":"wake","session_id":"session-a","text":text,"checkpoint_only":true});
    let receipt = f.plugin(CODEX, request.clone());
    assert_eq!(receipt["queue_confirmed"], true, "{receipt}");
    assert_eq!(fs::read_to_string(f.dir.join("card")).unwrap(), text);
    assert!(f.dir.join("resumed").exists());
    f.env.insert("DROP_QUEUE_RESPONSE".into(), "1".into());
    let uncertain = f.plugin(CODEX, request);
    assert_eq!(uncertain["queue_written"], true, "{uncertain}");
    assert_eq!(uncertain["insertion_unknown"], true, "{uncertain}");
    assert_eq!(
        fs::read_to_string(f.dir.join("queue-calls")).unwrap(),
        "insert\ninsert\n"
    );
}
#[test]
fn setup_remove_dry_run_preserves_live_plugin_runtime() {
    use std::os::unix::net::UnixListener;
    let _lock = serial();
    let f = Fixture::new(json!({}));
    fs::create_dir_all(f.state.join("sockets")).unwrap();
    fs::create_dir_all(f.state.join("claude/wakes")).unwrap();
    let queue = f.state.join("claude/wakes/session-a.jsonl");
    fs::write(&queue, b"retained wake\n").unwrap();
    for (id, bin) in [("pi", PI), ("claude", CLAUDE)] {
        let socket = f.state.join(format!("sockets/{id}-pid-123.sock"));
        let _listener = UnixListener::bind(&socket).unwrap();
        assert_eq!(f.plugin(bin, json!({"op":"setup_apply"}))["ok"], true);
        assert_eq!(
            f.plugin(bin, json!({"op":"setup_remove","dry_run":true}))["ok"],
            true
        );
        assert!(socket.exists());
        assert_eq!(fs::read(&queue).unwrap(), b"retained wake\n");
        assert_eq!(
            f.plugin(bin, json!({"op":"setup_inspect"}))["configured"],
            true
        );
        assert_eq!(f.plugin(bin, json!({"op":"setup_remove"}))["ok"], true);
        assert!(!socket.exists());
    }
    assert!(!queue.exists());
    let ledger = f.state.join("activity/codex/thread.json");
    let sibling = f.state.join("activity/sample/thread.json");
    for path in [&ledger, &sibling] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "retained").unwrap();
    }
    for dry_run in [true, false] {
        assert_eq!(
            f.plugin(CODEX, json!({"op":"setup_remove","dry_run":dry_run}))["ok"],
            true
        );
        assert_eq!(ledger.exists(), dry_run);
        assert!(sibling.exists());
    }
}
#[test]
fn claude_probe_resolves_hook_only_sessions_and_drain_read_failure_preserves_alias() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let endpoint = spawn_hook_parent(&f, &[]);
    let transcripts = f.home.join(".claude/projects/-repo");
    fs::create_dir_all(&transcripts).unwrap();
    let sid = "11111111-1111-1111-1111-111111111111";
    fs::write(
        transcripts.join(format!("{sid}.jsonl")),
        b"{\"type\":\"custom-title\",\"customTitle\":\"Hook transcript title\"}\n",
    )
    .unwrap();
    parent_hook(
        &f,
        endpoint,
        json!({"hook_event_name":"SessionStart","session_id":sid,"cwd":"/repo"}),
    );
    assert!(!f
        .state
        .join(format!("sockets/claude-pid-{}.sock", f.pid(endpoint)))
        .exists());
    for (expected, status) in [(sid, "alive"), ("old-session", "switched")] {
        let result = f.plugin(
            CLAUDE,
            json!({"op":"probe","session_id":expected,"cwd":"/repo","endpoint_pid":f.pid(endpoint)}),
        );
        assert_eq!(result["status"], status, "{result}");
    }
    let wakes = f.state.join("claude/wakes");
    fs::create_dir_all(&wakes).unwrap();
    fs::create_dir_all(f.state.join("claude/aliases")).unwrap();
    fs::write(f.state.join("claude/aliases").join(sid), b"claude-123").unwrap();
    let stale = f.plugin(CLAUDE, json!({"op":"probe","session_id":"claude-123","cwd":"/repo","endpoint_pid":f.pid(endpoint)}));
    assert_eq!(stale["current_session_id"], sid, "{stale}");
    let fallback = format!("claude-{}", f.pid(endpoint));
    fs::write(f.state.join("claude/aliases").join(sid), &fallback).unwrap();
    let aliased = f.plugin(
        CLAUDE,
        json!({"op":"probe","session_id":fallback,"cwd":"/repo","endpoint_pid":f.pid(endpoint)}),
    );
    assert_eq!(aliased["status"], "alive", "{aliased}");
    let mut request = json!({"op":"resolve_caller","require_open":false,"endpoint_pid":f.pid(endpoint),"cwd":"/repo","explicit_session_id":sid,"meta":{"expected_harness":"claude","expected_session_id":fallback}});
    let resolved = f.plugin(CLAUDE, request.clone());
    assert_eq!(resolved["caller"]["session_id"], fallback, "{resolved}");
    assert_eq!(resolved["caller"]["title"], "Hook transcript title");
    request["cached_caller"] = resolved["caller"].clone();
    // A fresh resolution would now observe a different title.
    fs::remove_file(transcripts.join(format!("{sid}.jsonl"))).unwrap();
    request["meta"] = json!({"expected_session_id":sid});
    assert_eq!(
        f.plugin(CLAUDE, request.clone())["caller"],
        resolved["caller"]
    );
    request["meta"]["expected_session_id"] = json!("different-session");
    assert_eq!(f.plugin(CLAUDE, request)["error_code"], "INVALID_INPUT");
    let alias = wakes.join(format!("{fallback}.jsonl"));
    fs::write(
        &alias,
        "{\"batch_id\":\"alias\",\"content\":\"keep alias\"}\n",
    )
    .unwrap();
    let broken = wakes.join(format!("{sid}.jsonl.draining-0"));
    fs::create_dir(&broken).unwrap();
    let failed = hook_from_parent(
        &f,
        endpoint,
        json!({"hook_event_name":"UserPromptSubmit","session_id":sid,"cwd":"/repo"}),
        "direct",
    );
    assert_eq!(
        serde_json::from_str::<Value>(failed["out"].as_str().unwrap()).unwrap(),
        json!({})
    );
    assert!(
        failed["err"]
            .as_str()
            .unwrap()
            .starts_with("cito-claude-hook:"),
        "{failed}"
    );
    assert!(alias.exists());
    assert!(broken.exists());
    fs::remove_dir(broken).unwrap();
    let result = parent_hook(
        &f,
        endpoint,
        json!({"hook_event_name":"UserPromptSubmit","session_id":sid,"cwd":"/repo"}),
    );
    assert_eq!(
        result["hookSpecificOutput"]["additionalContext"],
        "keep alias"
    );
    assert!(
        alias.exists(),
        "Unconfirmed ACK continuation keeps the durable entry"
    );
    let row: Value = serde_json::from_str(fs::read_to_string(&alias).unwrap().trim()).unwrap();
    assert_eq!(row["output_delivered"], true);
    assert_eq!(
        parent_hook(
            &f,
            endpoint,
            json!({"hook_event_name":"UserPromptSubmit","session_id":sid,"cwd":"/repo"})
        ),
        json!({})
    );
}
#[test]
fn claude_setup_preserves_foreign_hooks_and_installs_absolute_paths() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let path = f.home.join(".claude/settings.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path,json!({"theme":"dark","hooks":{"Stop":[{"hooks":[{"type":"command","command":"/old/cito-claude-hook"},{"type":"command","command":"keep"}]}]},"mcpServers":{"cito":{"command":"/old/cito-mcp","env":{"CITO_CLAUDE_CHANNEL":"1"}}}}).to_string()).unwrap();
    let registration = f.home.join(".claude.json");
    let foreign = json!({"projects":{"/repo":{"mcpServers":{"other":{"command":"project-server"}}}},"mcpServers":{"other":{"command":"user-server"}}});
    fs::write(&registration, foreign.to_string()).unwrap();
    assert_eq!(f.plugin(CLAUDE, json!({"op":"setup_apply"}))["ok"], true);
    let v: Value = read_json(&path);
    assert!(
        v.get("mcpServers").is_none(),
        "Legacy registration must be removed"
    );
    let mut servers = read_json(&registration);
    assert_eq!(
        servers["mcpServers"]
            .as_object_mut()
            .unwrap()
            .remove("cito")
            .unwrap()["command"],
        json!(f.state.join("bin/cito-mcp"))
    );
    assert_eq!(servers, foreign);
    assert!(v.to_string().contains(
        f.state
            .join("runtime/plugins/claude/bin/cito-claude-hook")
            .to_str()
            .unwrap()
    ));
    assert_eq!(f.plugin(CLAUDE, json!({"op":"setup_remove"}))["ok"], true);
    let v: Value = read_json(path);
    assert_eq!(
        v,
        json!({"theme":"dark","hooks":{"Stop":[{"hooks":[{"type":"command","command":"keep"}]}]}})
    );
    assert_eq!(read_json(&registration), foreign);
    let mut conflict = foreign;
    conflict["mcpServers"]["cito"] = json!({"command":"/opt/sample/cito-mcp"});
    fs::write(&registration, conflict.to_string()).unwrap();
    assert_eq!(
        f.plugin(CLAUDE, json!({"op":"setup_apply"}))["actions"][0]["status"],
        "conflict"
    );
    assert_eq!(f.plugin(CLAUDE, json!({"op":"setup_remove"}))["ok"], true);
    assert_eq!(read_json(registration), conflict);
}
#[test]
fn claude_flock_torn_lines_concurrent_drain_and_passive_stop() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let queue = f.state.join("claude/wakes/session-a.jsonl");
    fs::create_dir_all(queue.parent().unwrap()).unwrap();
    fs::write(&queue, b"{\"batch_id\":\"torn\",\"content\":\"\xe2\x82").unwrap();
    // Bounded four-way concurrency exercises the file lock without creating a process storm.
    let mut contexts = String::new();
    for chunk in 0..6 {
        let mut children = Vec::new();
        for i in chunk * 4..chunk * 4 + 4 {
            let p = f.spawn(CLAUDE, &[], &[]);
            f.send(p,json!({"op":"wake","state_dir":f.state,"env":f.env,"session_id":"session-a","batch_id":format!("b-{i}"),"text":format!("token-{i:03}"),"wake":false}));
            f.eof(p);
            children.push(p);
        }
        let result = f.plugin(
            HOOK,
            json!({"hook_event_name":"UserPromptSubmit","session_id":"session-a","cwd":"/repo"}),
        );
        contexts.push_str(
            result["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap_or(""),
        );
        for p in children {
            wait(|| f.exited(p));
            f.stop(p);
        }
    }
    let result = f.plugin(
        HOOK,
        json!({"hook_event_name":"Stop","session_id":"session-a","cwd":"/repo"}),
    );
    assert_eq!(
        result,
        json!({}),
        "Passive entries must be invisible on Stop"
    );
    let result = f.plugin(
        HOOK,
        json!({"hook_event_name":"UserPromptSubmit","session_id":"session-a","cwd":"/repo"}),
    );
    contexts.push_str(
        result["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or(""),
    );
    for i in 0..24 {
        assert_eq!(
            contexts.matches(&format!("token-{i:03}")).count(),
            1,
            "{contexts}"
        );
    }
    f.plugin(CLAUDE,json!({"op":"wake","session_id":"session-a","batch_id":"passive","text":"next prompt","wake":false}));
    f.plugin(CLAUDE,json!({"op":"wake","session_id":"session-a","batch_id":"wake","text":"continue","wake":true}));
    assert_eq!(
        f.plugin(
            HOOK,
            json!({"hook_event_name":"Stop","session_id":"session-a"})
        ),
        json!({"decision":"block","reason":"continue"})
    );
    assert_eq!(
        f.plugin(
            HOOK,
            json!({"hook_event_name":"UserPromptSubmit","session_id":"session-a"})
        )["hookSpecificOutput"]["additionalContext"],
        "next prompt"
    );
    assert_eq!(
        f.plugin(
            HOOK,
            json!({"hook_event_name":"Stop","session_id":"session-a"})
        ),
        json!({})
    );
}
#[test]
fn claude_offline_hook_retires_output_only_after_identity_bound_durable_ack() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let local = cito_native::core::state::LocalState::open(&f.state).unwrap();
    local.db.execute("INSERT INTO local_listeners(hub,listener_id,principal_id,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status,hub_url) VALUES('work','c_offline','none#alice','alice','host','laptop','claude','session-a','/repo','Work','','workspace','ACTIVE','https://hub.example.com'); INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,batch_id,queue_written,queue_confirmed,hub_url,principal_id) VALUES('work','offline-signal','c_offline',1,1,'bob','desktop','','Delivered exactly once','now',9999999999999,'DISPATCHED','offline-batch',1,1,'https://hub.example.com','none#alice')",&[]).unwrap();
    local
        .db
        .execute("UPDATE local_listeners SET session_id='session-b'", &[])
        .unwrap();
    f.plugin(CLAUDE,json!({"op":"wake","session_id":"session-a","batch_id":"offline-batch","text":"Delivered exactly once","wake":false}));
    let payload =
        json!({"hook_event_name":"UserPromptSubmit","session_id":"session-a","cwd":"/repo"});
    let output = f.plugin(HOOK, payload.clone());
    assert_eq!(
        output["hookSpecificOutput"]["additionalContext"],
        "Delivered exactly once"
    );
    assert!(local
        .db
        .query("SELECT * FROM pending_hub_acks", &[])
        .unwrap()
        .is_empty());
    let queue = f.state.join("claude/wakes/session-a.jsonl");
    assert_eq!(read_json(&queue)["output_delivered"], true);
    local
        .db
        .execute("UPDATE local_listeners SET session_id='session-a'", &[])
        .unwrap();
    assert_eq!(f.plugin(HOOK, payload.clone()), json!({}));
    let acks = local
        .db
        .query("SELECT * FROM pending_hub_acks", &[])
        .unwrap();
    assert_eq!(acks.len(), 1);
    assert_eq!(acks[0]["hub_url"], "https://hub.example.com");
    assert_eq!(acks[0]["principal_id"], "none#alice");
    assert_eq!(acks[0]["signal_id"], "offline-signal");
    assert!(!queue.exists());
    assert_eq!(f.plugin(HOOK, payload), json!({}));
}
#[test]
fn claude_hook_routes_alias_and_session_acks_and_requires_confirmed_counts() {
    use std::io::Read;
    use std::net::TcpListener;
    let _lock = serial();
    let mut f = Fixture::new(json!({}));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    f.env.insert(
        "CITO_DAEMON_PORT".into(),
        listener.local_addr().unwrap().port().to_string(),
    );
    fs::create_dir_all(f.state.join("claude/aliases")).unwrap();
    fs::write(f.state.join("claude/aliases/session-a"), "claude-42\n").unwrap();
    for (sid, batch, text) in [
        ("claude-42", "alias-batch", "alias wake"),
        ("session-a", "sid-batch", "session wake"),
    ] {
        f.plugin(
            CLAUDE,
            json!({"op":"wake","session_id":sid,"batch_id":batch,"text":text,"wake":false,"signals":[{"signal_id":"first"},{"signal_id":"second"}]}),
        );
    }
    for confirmed in [false, true] {
        let hook = f.spawn(HOOK, &[], &[]);
        f.send(
            hook,
            json!({"hook_event_name":"UserPromptSubmit","session_id":"session-a","cwd":"/repo"}),
        );
        f.eof(hook);
        for (sid, batch) in [("claude-42", "alias-batch"), ("session-a", "sid-batch")] {
            wait_for_connection(&listener);
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(stream);
            let mut length = 0;
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((key, value)) = line.split_once(':') {
                    if key.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse::<u64>().unwrap();
                    }
                }
            }
            let request: Value = serde_json::from_reader(reader.by_ref().take(length)).unwrap();
            assert_eq!(request["params"]["_meta"]["claudeSessionId"], sid);
            assert_eq!(request["params"]["arguments"]["ack_ids"], json!([batch]));
            let response = json!({"jsonrpc":"2.0","id":1,"result":{"isError":false,"content":[{"type":"text","text":json!({"ok":true,"acknowledged_count":if confirmed{2}else{1}}).to_string()}]}}).to_string();
            write!(reader.get_mut(),"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",response.len()).unwrap();
        }
        wait(|| f.exited(hook));
        f.stop(hook);
        for sid in ["claude-42", "session-a"] {
            let path = f.state.join(format!("claude/wakes/{sid}.jsonl"));
            assert_eq!(path.exists(), !confirmed);
            if !confirmed {
                assert!(fs::read_to_string(path)
                    .unwrap()
                    .contains("\"output_delivered\":true"));
            }
        }
    }
}
#[test]
fn claude_hook_ack_prefers_environment_daemon_port_over_config() {
    use std::{io::Read, net::TcpListener, time::Duration};

    let _lock = serial();
    let mut f = Fixture::new(json!({}));
    let environment = TcpListener::bind("127.0.0.1:0").unwrap();
    let configured = TcpListener::bind("127.0.0.1:0").unwrap();
    environment.set_nonblocking(true).unwrap();
    configured.set_nonblocking(true).unwrap();
    f.env.insert(
        "CITO_DAEMON_PORT".into(),
        format!(" {} ", environment.local_addr().unwrap().port()),
    );
    fs::write(
        &f.config,
        json!({"daemonPort":configured.local_addr().unwrap().port()}).to_string(),
    )
    .unwrap();
    f.plugin(CLAUDE, json!({"op":"wake","session_id":"session-a","batch_id":"ack-port","text":"pending","wake":false}));
    let hook = f.spawn(HOOK, &[], &[]);
    f.send(
        hook,
        json!({"hook_event_name":"UserPromptSubmit","session_id":"session-a","cwd":"/repo"}),
    );
    f.eof(hook);
    let mut connection = None;
    wait(|| match environment.accept() {
        Ok((stream, _)) => {
            connection = Some(stream);
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
            assert!(
                !f.exited(hook),
                "hook exited without acknowledging to CITO_DAEMON_PORT: {}",
                f.output(hook, true)
            );
            false
        }
        Err(e) => panic!("environment listener: {e}"),
    });
    let stream = connection.unwrap();
    // Darwin inherits O_NONBLOCK from the listener; accept can precede the HTTP bytes.
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert_eq!(line, "POST /mcp HTTP/1.1\r\n");
    let mut length = None;
    loop {
        line.clear();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = Some(value.trim().parse::<u64>().unwrap());
            }
        }
    }
    let ack: Value = serde_json::from_reader(reader.by_ref().take(length.unwrap())).unwrap();
    assert_eq!(
        ack,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"cito_inbox","arguments":{"ack_all":false,"ack_ids":["ack-port"]},"_meta":{"claudeSessionId":"session-a","cwd":"/repo"}}})
    );
    reader
        .get_mut()
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
        .unwrap();
    wait(|| f.exited(hook));
    f.stop(hook);
    assert_eq!(
        f.frames(hook),
        vec![
            json!({"hookSpecificOutput":{"hookEventName":"UserPromptSubmit","additionalContext":"pending"}})
        ]
    );
    assert_eq!(f.output(hook, true), "");
    assert!(matches!(configured.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
}
#[test]
fn claude_sidecar_socket_dedup_session_fencing_and_eof_cleanup() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let endpoint_script = f.dir.join("claude.mjs");
    fs::write(
        &endpoint_script,
        "console.log('ready'); setInterval(()=>{},1000)",
    )
    .unwrap();
    let endpoint_process = spawn_interactive(&f, "node", &[endpoint_script.to_str().unwrap()], &[]);
    wait(|| f.output(endpoint_process, false).contains("ready"));
    let endpoint = f.pid(endpoint_process);
    let path = f.state.join(format!("sockets/claude-pid-{endpoint}.sock"));
    let invalid = f.spawn(CLAUDE, &[], &[]);
    f.send(invalid,json!({"op":"stdio_sidecar","state_dir":f.state,"endpoint_pid":endpoint,"explicit_session_id":"bad/id","cwd":"/repo"}));
    wait(|| f.exited(invalid));
    assert!(f
        .output(invalid, true)
        .contains("Invalid session identifier"));
    assert!(!path.exists());
    let p = f.spawn(CLAUDE, &[], &[]);
    let mut env = f.env.clone();
    env.insert("CLAUDE_SESSION_ID".into(), "session-a".into());
    f.send(p,json!({"op":"stdio_sidecar","state_dir":f.state,"env":env,"endpoint_pid":endpoint,"cwd":"/repo"}));
    wait(|| f.frames_for(p, "ready").next().is_some());
    assert_eq!(
        f.frames(p)[0]["capabilities_patch"]["experimental"]["claude/channel"],
        json!({})
    );
    let mut partial = UnixStream::connect(&path).unwrap();
    partial.write_all(b"{\"op\":").unwrap();
    assert_eq!(
        cito_native::support::socket_call(&path, &json!({"op":"identify"})).unwrap()["session_id"],
        "session-a",
        "An incomplete peer frame must not delay identify past its deadline"
    );
    drop(partial);
    socket(
        &path,
        json!({"op":"status","session_id":"session-a","badge":"badge"}),
    );
    let frame = json!({"op":"deliver","session_id":"session-a","batch_id":"batch","content":"literal <card>","wake":true,"signals":[{"signal_id":"a"},{"signal_id":"b"}]});
    assert_eq!(socket(&path, frame.clone())["deduplicated"], false);
    assert_eq!(socket(&path, frame)["deduplicated"], true);
    let queued: Value = serde_json::from_str(
        fs::read_to_string(f.state.join("claude/wakes/session-a.jsonl"))
            .unwrap()
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(queued["expected_ack_count"], 2);
    let wake=f.plugin(CLAUDE,json!({"op":"wake","endpoint_pid":endpoint,"session_id":"session-a","batch_id":"host-batch","text":"Host batch","signals":[{"signal_id":"c"},{"signal_id":"d"},{"signal_id":"e"}]}));
    assert_eq!(wake["outcome"], "delivered_unconfirmed", "{wake}");
    let queued: Value = serde_json::from_str(
        fs::read_to_string(f.state.join("claude/wakes/session-a.jsonl"))
            .unwrap()
            .lines()
            .last()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(queued["expected_ack_count"], 3);
    assert_eq!(
        socket(
            &path,
            json!({"op":"deliver","session_id":"other","batch_id":"batch","content":"stale","wake":true})
        )["error"],
        "SESSION_MISMATCH"
    );
    assert_eq!(
        fs::read_to_string(f.state.join("claude/wakes/session-a.jsonl"))
            .unwrap()
            .lines()
            .count(),
        2
    );
    // Escapes put the serialized frame over 1 MiB, though the content alone fits.
    let content = "a".repeat(1_048_300) + &"\"".repeat(200);
    let deliver = |batch, text: &str| {
        socket(
            &path,
            json!({"op":"deliver","session_id":"session-a","batch_id":batch,"content":text}),
        )
    };
    assert_eq!(deliver("large", &content)["delivered"], true);
    assert_eq!(deliver("sentinel", "after large wake")["delivered"], true);
    wait(|| {
        f.frames(p)
            .iter()
            .any(|v| v["params"]["meta"]["batch_id"] == "sentinel")
    });
    assert!(f
        .output(p, false)
        .lines()
        .all(|line| line.len() < 1_048_576));
    assert!(
        fs::read_to_string(f.state.join("claude/wakes/session-a.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .any(|v| v["batch_id"] == "large" && v["content"] == content)
    );
    // Cleanup cannot remove a badge generation published by a different writer.
    let badge = f.state.join("claude/badges/session-a");
    fs::write(badge.with_extension("replacement"), "new badge").unwrap();
    fs::rename(badge.with_extension("replacement"), &badge).unwrap();
    f.eof(p);
    wait(|| f.exited(p));
    assert!(!path.exists());
    assert_eq!(fs::read_to_string(&badge).unwrap(), "new badge");
    for signal in [libc::SIGINT, libc::SIGTERM] {
        let p = f.spawn(CLAUDE, &[], &[]);
        let mut env = f.env.clone();
        env.insert("CLAUDE_SESSION_ID".into(), "signal-session".into());
        f.send(p,json!({"op":"stdio_sidecar","state_dir":f.state,"env":env,"endpoint_pid":endpoint,"cwd":"/repo"}));
        wait(|| f.frames_for(p, "ready").next().is_some());
        socket(
            &path,
            json!({"op":"status","session_id":"signal-session","badge":"owned"}),
        );
        let owned = f.state.join("claude/badges/signal-session");
        assert!(owned.exists());
        let started = std::time::Instant::now();
        f.signal(p, signal);
        wait(|| f.exited(p));
        assert!(started.elapsed() < std::time::Duration::from_millis(250));
        assert!(!path.exists());
        assert!(!owned.exists());
        assert_eq!(fs::read_to_string(&badge).unwrap(), "new badge");
    }
}
#[test]
fn desktop_entrypoints_are_harness_boundaries_only_for_the_executable() {
    for (cmd, expected) in [
        ("/tmp/pi.js", None),
        ("node /tmp/pi.js", Some("pi")),
        ("node /tmp/pi-coding-agent", None),
        ("node /tmp/claude-code/cli.mjs", Some("claude")),
        ("/tmp/codex.js", None),
        ("node /tmp/codex.js", Some("codex")),
    ] {
        assert_eq!(cito_native::support::agent_harness(cmd), expected, "{cmd}");
    }
    for app in ["Codex", "ChatGPT"] {
        let entry = format!("/Applications/{app}.app/Contents/MacOS/{app}");
        assert!(cito_native::support::is_agent_harness(&entry));
        assert!(!cito_native::support::is_agent_harness(&format!(
            "/usr/bin/echo\0{entry}"
        )));
        assert!(!cito_native::support::is_agent_harness(&format!(
            "/opt/local/{app}"
        )));
    }
}

#[test]
fn claude_channel_requires_initialized_and_framing_failure_leaves_mcp_alive() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let driver = f.dir.join("sidecar");
    script(
        &driver,
        r#"#!/usr/bin/env python3
import json, os, pathlib, sys, time
root = pathlib.Path(os.environ['TMPDIR'])
assert json.loads(input())['op'] == 'stdio_sidecar'
def emit(frame):
    print(json.dumps(frame), flush=True)
def notice(method, label):
    emit({'jsonrpc': '2.0', 'method': method, 'params': {'label': label}})
emit({'op': 'ready', 'capabilities_patch': {'experimental': {'claude/channel': {}}}})
notice('notifications/claude/channel', 'before')
notice('notifications/message', 'barrier')
end = time.monotonic() + 10
while not (root / 'send-after').exists() and time.monotonic() < end:
    time.sleep(0.01)
notice('notifications/claude/channel', 'after')
sys.stdout.buffer.write(b'\xff\n')
sys.stdout.buffer.flush()
if sys.stdin.read() == '':
    (root / 'sidecar-settled').touch()
"#,
    );
    install_provider_command(&f, "claude", json!([driver]));
    let mcp = f.spawn(NATIVE, &["mcp-stdio"], &[("CITO_CLAUDE_CHANNEL", "1")]);
    let request = |id, method| {
        f.send(
            mcp,
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":{}}),
        )
    };
    request(1, "initialize");
    wait(|| {
        f.frames(mcp)
            .iter()
            .any(|v| v["params"]["label"] == "barrier")
    });
    assert!(f
        .frames(mcp)
        .iter()
        .all(|v| v["params"]["label"] != "before"));
    wait(|| {
        f.frames(mcp).iter().any(|v| {
            v["id"] == 1
                && v["result"]["capabilities"]["experimental"]["claude/channel"].is_object()
        })
    });
    f.send(
        mcp,
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    );
    request(2, "tools/list");
    wait(|| {
        f.frames(mcp)
            .iter()
            .any(|v| v["id"] == 2 && v["result"]["tools"].is_array())
    });
    fs::write(f.dir.join("send-after"), []).unwrap();
    wait(|| f.dir.join("sidecar-settled").exists());
    assert!(f
        .frames(mcp)
        .iter()
        .any(|v| v["params"]["label"] == "after"));
    assert!(f.output(mcp, true).contains("sidecar framing"));
    request(3, "tools/list");
    wait(|| {
        f.frames(mcp)
            .iter()
            .any(|v| v["id"] == 3 && v["result"]["tools"].is_array())
    });
    f.eof(mcp);
    wait(|| f.exited(mcp));
}

#[test]
fn mcp_stdio_reports_invalid_frames_and_reaps_its_daemon_while_idle() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let mcp = f.spawn(NATIVE, &["mcp-stdio"], &[]);
    f.send_raw(mcp, b"{\nnull\n");
    wait(|| f.frames(mcp).len() == 2);
    for (frame, code) in f.frames(mcp).iter().zip([-32700, -32600]) {
        assert_eq!(frame["error"]["code"], code);
        assert_eq!(frame.get("id"), Some(&Value::Null));
    }
    let (_, health) = http(f.port, "/health", None);
    assert_eq!(health["stateDir"], json!(f.state));
    let daemon = health["pid"].as_u64().unwrap() as u32;
    assert_eq!(
        cito_native::support::process_parent(daemon),
        Some(f.pid(mcp))
    );
    // SAFETY: the sandbox health and process parent identify the daemon started by this client.
    assert_eq!(unsafe { libc::kill(daemon as i32, libc::SIGTERM) }, 0);
    wait(|| !cito_native::support::alive(daemon));
    assert!(!f.exited(mcp));
    f.eof(mcp);
    wait(|| f.exited(mcp));

    f.daemon(&[]);
    for (input, broken_output) in [
        (vec![0xff, b'\n'], false),
        (vec![b'x'; 1_048_577], false),
        (b"null\n".to_vec(), true),
    ] {
        let mut child = f
            .command_builder(NATIVE, &["mcp-stdio"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        if broken_output {
            drop(child.stdout.take());
        }
        child.stdin.take().unwrap().write_all(&input).unwrap();
        assert_eq!(child.wait_with_output().unwrap().status.code(), Some(1));
    }
}

#[test]
fn setup_uses_republished_command_and_reports_skipped_inspection_failure() {
    let _lock = serial();
    let mut f = Fixture::new(json!({}));
    f.env.remove("CITO_BUILTIN_PLUGINS_DIR");
    let stale = f.state.join("runtime/plugins/pi");
    fs::create_dir_all(&stale).unwrap();
    fs::write(
        stale.join("plugin.json"),
        json!({"id":"pi","displayName":"Old","command":["./retired-driver"]}).to_string(),
    )
    .unwrap();
    let broken = f.state.join("plugins/sample");
    script(&broken.join("driver"), "#!/bin/sh\nprintf '%s\\n' '{\"ok\":false,\"message\":\"SQLITE_ERROR: no such table: private_name\"}'\n");
    fs::write(
        broken.join("plugin.json"),
        json!({"id":"sample","displayName":"Sample","command":["./driver"]}).to_string(),
    )
    .unwrap();
    let (ok, out, err) = f.command(NATIVE, &["setup", "--enable", "pi", "--json"], "");
    assert!(ok, "{out} {err}");
    let settings: Value = read_json(f.home.join(".pi/agent/settings.json"));
    assert!(settings["packages"]
        .as_array()
        .unwrap()
        .contains(&json!(stale)));
    let receipt: Value = serde_json::from_str(&out).unwrap();
    let action = receipt["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["target"] == "sample")
        .unwrap();
    assert_eq!(action["status"], "warning");
    assert!(action["detail"]
        .as_str()
        .unwrap()
        .contains("database is unavailable"));
    assert!(!out.contains("private_name"));

    let bridge = stale.join("cito-bridge.ts");
    let shipped = fs::read(&bridge).unwrap();
    let mut damaged = shipped.clone();
    damaged[0] ^= 1;
    fs::write(&bridge, damaged).unwrap();
    let refresh = || {
        let (ok, out, err) = f.command(NATIVE, &["setup", "--enable", "pi", "--json"], "");
        assert!(ok, "{out} {err}");
    };
    refresh();
    assert_eq!(fs::read(&bridge).unwrap(), shipped);
    let obsolete = stale.join("retired.ts");
    fs::write(&obsolete, "obsolete").unwrap();
    refresh();
    assert!(!obsolete.exists());
}

#[test]
fn app_built_through_another_profiles_shim_includes_unstaged_builtins() {
    let _lock = serial();
    let a = Fixture::new(json!({}));
    install_provider_command(&a, "pi", json!([PI]));
    let (ok, out, err) = a.command(NATIVE, &["setup", "--enable", "pi"], "");
    assert!(ok, "{out} {err}");
    assert!(!a.state.join("runtime/plugins/pi").exists());
    let b = Fixture::new(json!({}));
    let shim = a.state.join("bin/cito");
    let (ok, out, err) = b.command(shim.to_str().unwrap(), &["setup", "--build-app"], "");
    assert!(ok, "{out} {err}");
    assert_eq!(
        fs::read(
            b.state
                .join("Applications/Cito.app/Contents/Resources/plugins/pi/cito-bridge.ts")
        )
        .unwrap(),
        fs::read(root().join("plugins/pi/cito-bridge.ts")).unwrap()
    );
}

#[test]
fn setup_rejects_padded_inline_issuer_and_exits_on_remove_conflicts() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let (ok, _, err) = f.command(
        NATIVE,
        &[
            "setup",
            "--dry-run",
            "--hub",
            "work",
            "--url",
            "http://127.0.0.1:1",
            "--issuer= https://id.example.com ",
            "--client-id=client",
        ],
        "",
    );
    assert!(!ok && err.contains("OIDC"), "{err}");
    for args in [
        vec!["--purge-data"],
        vec!["--default"],
        vec!["--auth", "none"],
        vec!["--token", "value"],
        vec!["--issuer", "https://id.example.com"],
        vec!["--client-id", "acme"],
        vec!["--redirect-port", "8400"],
        vec!["--enable", "telegram"],
        vec!["--disable", "telegram"],
    ] {
        let mut command = vec!["setup", "--dry-run"];
        command.extend(args);
        let (ok, _, err) = f.command(NATIVE, &command, "");
        assert!(
            !ok && (err.contains("requires") || err.contains("Unknown harness")),
            "{command:?}: {err}"
        );
    }
    let plugin = f.state.join("plugins/sample");
    script(&plugin.join("driver"), "#!/bin/sh\nprintf '%s\\n' '{\"ok\":true,\"actions\":[{\"target\":\"sample\",\"path\":\"settings\",\"status\":\"conflict\",\"detail\":\"Settings changed\"}]}'\n");
    fs::write(
        plugin.join("plugin.json"),
        json!({"id":"sample","displayName":"Sample","command":["./driver"]}).to_string(),
    )
    .unwrap();
    fs::create_dir_all(f.state.join("pi")).unwrap();
    fs::write(f.state.join("pi/sentinel"), "retained").unwrap();
    for args in [
        vec!["setup", "--disable", "sample", "--dry-run", "--json"],
        vec!["setup", "--uninstall", "--json"],
    ] {
        let (ok, out, err) = f.command(NATIVE, &args, "");
        assert!(!ok && err.contains("Settings changed"), "{out} {err}");
        assert!(f.state.join("pi/sentinel").exists());
        assert_eq!(serde_json::from_str::<Value>(&out).unwrap()["ok"], false);
    }
    let (ok, _, err) = f.command(NATIVE, &["SQLITE_ERROR: no such table: private_name"], "");
    assert!(
        !ok && err.contains("database is unavailable") && !err.contains("private_name"),
        "{err}"
    );
}

#[test]
fn setup_retires_legacy_hub_default_scope() {
    let _lock = serial();
    let host = Fixture::new(json!({}));
    let (_, port) = host.hub();
    let remote = format!("http://127.0.0.1:{port}");
    for (name, url, auth) in [
        ("local", "local://", "none"),
        ("work", remote.as_str(), "none"),
        ("work", remote.as_str(), "token"),
    ] {
        let f = Fixture::new(json!({}));
        let mut args = vec!["setup", "--hub", name, "--url", url, "--auth", auth];
        if auth == "token" {
            args.extend(["--token", "example-token"]);
        }
        let check_hubs = |config: &Value| {
            assert_eq!(config["hubs"][name]["url"], url);
            assert_eq!(config["hubs"][name]["authMode"], auth);
            for (hub, entry) in config["hubs"].as_object().unwrap() {
                assert!(entry.get("defaultScope").is_none(), "{hub} ({auth})");
            }
        };
        let check_status = || {
            let (ok, out, err) = f.command(NATIVE, &["setup", "--status", "--json"], "");
            assert!(ok, "{out} {err}");
            check_hubs(&serde_json::from_str(&out).unwrap());
        };
        for legacy in [false, true] {
            if legacy {
                let mut config: Value = read_json(&f.config);
                for entry in config["hubs"].as_object_mut().unwrap().values_mut() {
                    entry["defaultScope"] = json!("self");
                }
                let before = config.to_string();
                fs::write(&f.config, &before).unwrap();
                check_status();
                assert_eq!(fs::read_to_string(&f.config).unwrap(), before);
            }
            let (ok, out, err) = f.command(NATIVE, &args, "");
            assert!(ok, "{out} {err}");
            check_hubs(&read_json(&f.config));
            check_status();
        }
    }
}

#[test]
fn setup_status_exposes_top_level_inspection_failure_in_both_formats() {
    let _lock = serial();
    let f = Fixture::new(json!({"hubs":[]}));
    for json_output in [false, true] {
        let mut args = vec!["setup", "--status"];
        if json_output {
            args.push("--json");
        }
        let output = f.command_builder(NATIVE, &args).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        if json_output {
            let failed: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(failed["ok"], false);
            assert_eq!(failed["configPath"], json!(f.config));
            assert_eq!(failed["error"], "Expected hubs object in config.json");
            assert!(failed.get("defaultHub").is_none() && failed.get("hubs").is_none());
        } else {
            assert!(output.stdout.is_empty(), "{output:?}");
            assert!(String::from_utf8_lossy(&output.stderr)
                .contains("Expected hubs object in config.json"));
        }
    }
}

#[test]
fn setup_reports_only_committed_config_on_disconnect_apply_and_login_failure() {
    let _lock = serial();
    let before = br#"{"host_hub":{"enabled":true,"port":4291}}"#;
    let saved = format!("{}\n", serde_json::to_string_pretty(&json!({"default_hub":"local", "hubs":{"local":{"url":"local://","authMode":"none","enabled":true}}, "host_hub":{"enabled":false,"port":4291,"bind":"0.0.0.0"}})).unwrap());
    for (operation, state, failure) in [
        ("--disable", "created", "Invalid host-id UUID"),
        ("--enable", "updated", "Sample setup refused"),
        ("--enable", "dry-run", "Sample setup refused"),
        ("--login-item", "unchanged", "File exists"),
    ] {
        let f = Fixture::new(json!({}));
        let mut args = vec!["setup", "--no-share-hub", operation];
        if operation == "--login-item" {
            fs::create_dir_all(f.home.join("Library")).unwrap();
            fs::write(f.home.join("Library/LaunchAgents"), b"occupied").unwrap();
        } else {
            args.push("sample");
            let plugin = install_builtin_override(
                &f,
                "sample",
                json!({"id":"sample","displayName":"Sample","command":["./driver"]}),
            );
            script(
                &plugin.join("driver"),
                "#!/bin/sh\nprintf '%s\\n' '{\"ok\":false,\"message\":\"Sample setup refused\"}'\n",
            );
            if operation == "--disable" {
                fs::write(f.state.join("host-id"), b"invalid").unwrap();
            }
        }
        match state {
            "created" => fs::remove_file(&f.config).unwrap(),
            "unchanged" => fs::write(&f.config, &saved).unwrap(),
            _ => fs::write(&f.config, before).unwrap(),
        }
        if state == "dry-run" {
            args.push("--dry-run");
        }
        let (ok, out, err) = f.command(NATIVE, &args, "");
        assert!(
            !ok && err.contains(failure),
            "{operation}: {state}: {out} {err}"
        );
        assert_eq!(
            fs::read(&f.config).unwrap(),
            if state == "dry-run" {
                &before[..]
            } else {
                saved.as_bytes()
            }
        );
        assert_eq!(
            err.contains("Configuration saved"),
            matches!(state, "created" | "updated"),
            "{err}"
        );
    }
}

#[test]
fn staging_repairs_secondary_executables_without_content_changes() {
    use std::os::unix::fs::PermissionsExt;
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let plugin =
        cito_native::plugins::parse_manifest_dir(&root().join("plugins/claude"), true).unwrap();
    let stage = || cito_native::setup::ensure_single_plugin_staged(&f.state, &plugin).unwrap();
    stage();
    let helper = f.state.join("runtime/plugins/claude/bin/cito-claude-hook");
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!cito_native::setup::is_staged_plugin_intact(
        &f.state, &plugin
    ));
    stage();
    assert_ne!(
        fs::metadata(helper).unwrap().permissions().mode() & 0o111,
        0
    );
    assert!(cito_native::setup::is_staged_plugin_intact(
        &f.state, &plugin
    ));
}

#[test]
fn setup_reports_committed_config_after_staging_failure() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    fs::write(f.state.join("runtime"), "not a directory").unwrap();
    let (ok, _, err) = f.command(NATIVE, &["setup", "--share-port", "3421"], "");
    assert!(!ok && err.contains("Configuration saved"), "{err}");
    let config: Value = read_json(&f.config);
    assert_eq!(config["host_hub"]["port"], 3421);
    let (ok, _, err) = f.command(NATIVE, &["setup", "--share-port", "3421"], "");
    assert!(!ok && !err.contains("Configuration saved"), "{err}");
}

#[test]
fn setup_cli_exposes_removal_receipts_and_post_save_reload_errors() {
    let _lock = serial();
    let f = Fixture::new(
        json!({"hubs":{"local":{"url":"local://"},"work":{"url":"http://127.0.0.1:1"}}}),
    );
    let daemon = f.spawn("python3", &["-c", r#"import http.server,json,os,socketserver,sys
class Handler(http.server.BaseHTTPRequestHandler):
 def log_message(self,*args): pass
 def reply(self,status,obj):
  raw=json.dumps(obj).encode();self.send_response(status);self.send_header('Content-Length',str(len(raw)));self.end_headers();self.wfile.write(raw)
 def do_GET(self): self.reply(200,dict(ok=True,pid=os.getpid(),stateDir=os.environ['CITO_STATE_DIR'],version='0.0.0' if os.path.exists('stale') else sys.argv[1]))
 def do_POST(self):
  op=json.loads(self.rfile.read(int(self.headers['Content-Length'])))['op']
  if op=='refresh_available':
   print(op, flush=True); self.reply(200,dict(ok=True))
  elif op=='set_host_hub': self.reply(503,dict(ok=False,error='Reload refused'))
  else: self.reply(200,dict(ok=True,warning=op+' incomplete',warnings=['Remote unavailable'],detach_status='pending'))
s=socketserver.TCPServer(('127.0.0.1',int(os.environ['CITO_DAEMON_PORT'])),Handler);print('ready',flush=True);s.serve_forever()
"#,env!("CARGO_PKG_VERSION")], &[]);
    wait(|| f.output(daemon, false).contains("ready"));
    for (flag, value, op) in [
        ("--remove-hub", "work", "setup_remove_hub"),
        ("--disable", "pi", "setup_remove_app"),
    ] {
        let (ok, out, err) = f.command(NATIVE, &["setup", flag, value, "--json"], "");
        assert!(ok, "{out} {err}");
        let receipt: Value = serde_json::from_str(&out).unwrap();
        assert!(
            receipt["actions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|action| action["status"] == "warning"
                    && action["detail"].as_str().is_some_and(|s| s.contains(op)
                        && s.contains("Remote unavailable")
                        && s.contains("Detach status: pending"))),
            "{receipt}"
        );
    }
    let (ok, out, err) = f.command(NATIVE, &["setup", "--json"], "");
    assert!(ok, "{out} {err}");
    assert_eq!(
        f.output(daemon, false)
            .lines()
            .filter(|line| *line == "refresh_available")
            .count(),
        3
    );
    let (ok, _, err) = f.command(NATIVE, &["setup", "--share-port", "3021"], "");
    assert!(
        !ok && err.contains("Configuration saved") && err.contains("Reload refused"),
        "{err}"
    );
    let config: Value = read_json(&f.config);
    assert_eq!(config["host_hub"]["port"], 3021);

    fs::write(f.dir.join("stale"), "").unwrap();
    let (ok, out, err) = f.command(NATIVE, &["setup", "--build-app", "--json"], "");
    assert!(ok, "{out} {err}");
    assert!(f.exited(daemon));
    assert_eq!(
        http(f.port, "/health", None).1["version"],
        env!("CARGO_PKG_VERSION")
    );
}

#[test]
fn uninstall_preserves_nested_profile_and_backups_including_plugin_runtime() {
    let _lock = serial();
    for sub in ["runtime/private", "pi/private"] {
        let mut f = Fixture::new(json!({}));
        install_provider_command(&f, "pi", json!([PI]));
        let dir = f.state.join(sub);
        fs::create_dir_all(&dir).unwrap();
        let config = dir.join("custom.json");
        fs::write(&config, "{\"user\":\"alice\"}").unwrap();
        fs::write(dir.join("custom.json.bak.older"), "backup").unwrap();
        fs::write(dir.join("scratch"), "disposable").unwrap();
        let link = f.home.join("selected-profile");
        let middle = dir.join("middle");
        std::os::unix::fs::symlink("custom.json", &middle).unwrap();
        std::os::unix::fs::symlink(&middle, &link).unwrap();
        f.env
            .insert("CITO_CONFIG_PATH".into(), link.display().to_string());
        let (ok, out, err) = f.command(NATIVE, &["setup", "--uninstall", "--json"], "");
        assert!(ok, "{out} {err}");
        assert_eq!(read_json(link)["user"], "alice");
        assert_eq!(
            fs::read_link(middle).unwrap(),
            std::path::Path::new("custom.json")
        );
        assert_eq!(
            fs::read(dir.join("custom.json.bak.older")).unwrap(),
            b"backup"
        );
        assert!(!dir.join("scratch").exists());
    }
}
#[test]
fn uninstall_keeps_app_and_launch_agent_links_traversed_by_profile() {
    let _lock = serial();
    let mut f = Fixture::new(json!({}));
    let app = f.home.join("Applications/Cito.app");
    let plist = cito_native::setup::launch_agent_plist_path(&f.home);
    for link in [&app, &plist] {
        fs::create_dir_all(link.parent().unwrap()).unwrap();
    }
    std::os::unix::fs::symlink(&f.state, &app).unwrap();
    std::os::unix::fs::symlink(app.join("config.json"), &plist).unwrap();
    f.env
        .insert("CITO_CONFIG_PATH".into(), plist.display().to_string());
    let before = fs::read(&plist).unwrap();
    let (ok, out, err) = f.command(NATIVE, &["setup", "--uninstall", "--json"], "");
    assert!(ok, "{out} {err}");
    assert!(plist.is_symlink() && app.is_symlink());
    assert_eq!(fs::read(plist).unwrap(), before);
}

#[test]
fn setup_rejects_config_publication_over_owner_locks() {
    let _lock = serial();
    let mut f = Fixture::new(json!({}));
    for lock in ["daemon.lock", "runtime/staging.lock"] {
        let owner = f.state.join(lock);
        fs::create_dir_all(owner.parent().unwrap()).unwrap();
        let alias = f.dir.join("alias");
        std::os::unix::fs::symlink(&owner, &alias).unwrap();
        for path in [
            &owner,
            &alias,
            &owner.join("config.json"),
            &alias.join("config.json"),
            owner.parent().unwrap(),
        ] {
            f.env
                .insert("CITO_CONFIG_PATH".into(), path.display().to_string());
            let (ok, out, err) = f.command(NATIVE, &["setup", "--no-share-hub"], "");
            assert!(!ok && err.contains("ownership lock"), "{out} {err}");
            assert!(!owner.exists());
        }
        fs::remove_file(alias).unwrap();
    }
}

#[test]
fn semantic_profile_damage_allows_removal_without_rewriting_config() {
    let _lock = serial();
    for config in [
        json!({"hubs":{"work":{"url":"not-a-url"}}}),
        json!({"hubs":{"work":{"url":"https://hub.example.org","authMode":"oidc"}}}),
        json!({"daemonPort":"broken"}),
        json!({"default_hub":"missing","hubs":{"local":{"url":"local://"}}}),
        json!({"user":"invalid user"}),
    ] {
        let mut f = Fixture::new(config.clone());
        f.env.remove("CITO_USER");
        if config.get("daemonPort").is_some() {
            let port = f.env.remove("CITO_DAEMON_PORT").unwrap();
            // Exercise default port selection without contacting a host service.
            let (ok, out, err) = f.command(NATIVE, &["setup", "--uninstall", "--dry-run"], "");
            assert!(ok, "{out} {err}");
            f.env.insert("CITO_DAEMON_PORT".into(), port);
        }
        for action in ["--disconnect-all", "--uninstall"] {
            assert_eq!(f.plugin(PI, json!({"op":"setup_apply"}))["ok"], true);
            let original = fs::read(&f.config).unwrap();
            let (ok, out, err) = f.command(NATIVE, &["setup", action, "--json"], "");
            assert!(ok, "{action}: {out} {err}");
            assert_eq!(
                f.plugin(PI, json!({"op":"setup_inspect"}))["configured"],
                false
            );
            assert_eq!(fs::read(&f.config).unwrap(), original);
        }
    }
}

#[test]
fn disconnect_purge_recovers_a_structurally_valid_invalid_default() {
    let _lock = serial();
    let f = Fixture::new(
        json!({"default_hub":"missing","hubs":{"local":{"url":"local://"}},"user":"alice"}),
    );
    let (ok, out, err) = f.command(
        NATIVE,
        &["setup", "--disconnect-all", "--purge-data", "--json"],
        "",
    );
    assert!(ok, "{out} {err}");
    assert_eq!(read_json(&f.config)["default_hub"], "local");
    assert_eq!(read_json(&f.config)["user"], "alice");
}
#[test]
fn malformed_config_does_not_prevent_uninstall_or_purge() {
    let _lock = serial();
    for purge in [false, true] {
        let f = Fixture::new(json!({}));
        fs::write(&f.config, "{invalid").unwrap();
        fs::create_dir_all(f.state.join("bin")).unwrap();
        fs::write(f.state.join("bin/cito-mcp"), "shim").unwrap();
        let mut args = vec!["setup", "--uninstall", "--json"];
        if purge {
            args.push("--purge-data");
        }
        let (ok, out, err) = f.command(NATIVE, &args, "");
        assert!(ok, "{out} {err}");
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["default_hub"], "local");
        assert!(parsed.get("defaultHub").is_none());
        assert!(!f.state.join("bin/cito-mcp").exists());
        assert_eq!(f.config.exists(), !purge);
        if !purge {
            assert_eq!(fs::read(&f.config).unwrap(), b"{invalid");
        }
    }
}

#[test]
fn offline_disconnect_removes_integrations_and_only_purge_resets_damaged_profiles() {
    use std::os::unix::fs::PermissionsExt;
    let _lock = serial();
    for unreadable in [false, true] {
        for purge in [false, true] {
            let f = Fixture::new(json!({"hubs":{"local":{"url":"local://"}}}));
            if unreadable {
                let meta = f.provider("delivered");
                let daemon = f.daemon(&[]);
                f.tool("cito_listen", json!({"about":"Offline disconnect"}), meta);
                assert!(!f
                    .rows(
                        "SELECT 1 FROM local_listeners WHERE harness!='human' AND status='ACTIVE'"
                    )
                    .is_empty());
                f.signal(daemon, libc::SIGTERM);
                wait(|| f.exited(daemon));
            }
            assert_eq!(f.plugin(PI, json!({"op":"setup_apply"}))["ok"], true);
            assert_eq!(
                f.plugin(PI, json!({"op":"setup_inspect"}))["configured"],
                true
            );
            fs::write(f.state.join("keep"), "unrelated").unwrap();
            fs::write(f.state.join("oidc-token-work.json"), "cached").unwrap();
            if !unreadable {
                fs::write(&f.config, "{invalid").unwrap();
            }
            let original = fs::read(&f.config).unwrap();
            if unreadable {
                fs::set_permissions(&f.config, fs::Permissions::from_mode(0o000)).unwrap();
                assert_eq!(
                    fs::read(&f.config).unwrap_err().kind(),
                    std::io::ErrorKind::PermissionDenied
                );
            }
            let mut args = vec!["setup", "--disconnect-all", "--json"];
            if purge {
                args.push("--purge-data");
            }
            let (ok, out, err) = f.command(NATIVE, &args, "");
            assert!(ok, "unreadable={unreadable} purge={purge}: {out} {err}");
            assert_eq!(
                serde_json::from_str::<Value>(&out).unwrap()["committed"],
                true
            );
            assert_eq!(
                f.plugin(PI, json!({"op":"setup_inspect"}))["configured"],
                false
            );
            assert_eq!(fs::read(f.state.join("keep")).unwrap(), b"unrelated");
            assert_eq!(f.state.join("oidc-token-work.json").exists(), !purge);
            if unreadable {
                assert!(f
                    .rows(
                        "SELECT 1 FROM local_listeners WHERE harness!='human' AND status='ACTIVE'"
                    )
                    .is_empty());
                assert_eq!(
                    f.rows("SELECT 1 FROM local_listeners WHERE harness='human'")
                        .is_empty(),
                    purge
                );
                assert_eq!(
                    f.rows("SELECT 1 FROM pending_hub_detaches").is_empty(),
                    purge
                );
                assert_eq!(
                    f.db("hub.sqlite")
                        .query("SELECT 1 FROM hub_kv", &[])
                        .unwrap()
                        .is_empty(),
                    purge
                );
            }
            if purge {
                assert_eq!(
                    read_json(&f.config),
                    json!({"default_hub":"local","hubs":{},"host_hub":{"enabled":false}})
                );
            } else {
                if unreadable {
                    assert_eq!(
                        fs::metadata(&f.config).unwrap().permissions().mode() & 0o777,
                        0
                    );
                    fs::set_permissions(&f.config, fs::Permissions::from_mode(0o600)).unwrap();
                }
                assert_eq!(fs::read(&f.config).unwrap(), original);
            }
        }
    }
}

#[test]
fn offline_disconnect_refuses_foreign_endpoint_and_concurrent_config_replacement() {
    use std::os::fd::AsRawFd;
    let _lock = serial();
    let foreign = Fixture::new(json!({}));
    let daemon = foreign.daemon(&[]);
    let mut f = Fixture::new(json!({}));
    assert_eq!(f.plugin(PI, json!({"op":"setup_apply"}))["ok"], true);
    // A damaged Hub map can still identify a live endpoint in the same file.
    let damaged = json!({"hubs":false,"daemonPort":foreign.port}).to_string();
    fs::write(&f.config, &damaged).unwrap();
    let args = ["setup", "--disconnect-all", "--purge-data", "--json"];
    f.env.remove("CITO_DAEMON_PORT");
    let (ok, _, err) = f.command(NATIVE, &args, "");
    assert!(!ok && err.contains("daemon endpoint"), "{err}");
    assert!(!foreign.exited(daemon));
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_inspect"}))["configured"],
        true
    );
    assert_eq!(fs::read_to_string(&f.config).unwrap(), damaged);

    f.env.insert("CITO_DAEMON_PORT".into(), f.port.to_string());
    let writer =
        cito_native::support::FileLock::acquire(&f.state.join("config.json.lock")).unwrap();
    let child = f.spawn(NATIVE, &args, &[]);
    wait(|| {
        fs::File::open(f.state.join("daemon.lock")).is_ok_and(|file| {
            // SAFETY: closing the descriptor releases any probe lock.
            (unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }) != 0
        })
    });
    let replacement = br#"{"user":"bob"}"#;
    cito_native::support::atomic_write(&f.config, replacement).unwrap();
    drop(writer);
    wait(|| f.exited(child));
    assert!(f.output(child, true).contains("Configuration changed"));
    assert_eq!(fs::read(&f.config).unwrap(), replacement);
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_inspect"}))["configured"],
        true
    );
}

#[test]
fn malformed_config_does_not_prevent_disconnect_from_running_daemon() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let daemon = f.daemon(&[]);
    assert_eq!(f.plugin(PI, json!({"op":"setup_apply"}))["ok"], true);
    fs::write(&f.config, "{invalid").unwrap();
    let (ok, out, err) = f.command(NATIVE, &["setup", "--disconnect-all", "--json"], "");
    assert!(ok, "{out} {err}");
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_inspect"}))["configured"],
        false
    );
    assert!(!f.exited(daemon));
    assert_eq!(fs::read(&f.config).unwrap(), b"{invalid");

    // The daemon must also retire integrations when it can stat the profile
    // but cannot read it. Disconnect alone must leave its bytes and mode intact.
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(f.plugin(PI, json!({"op":"setup_apply"}))["ok"], true);
    fs::set_permissions(&f.config, fs::Permissions::from_mode(0o000)).unwrap();
    let (ok, out, err) = f.command(NATIVE, &["setup", "--disconnect-all", "--json"], "");
    assert!(ok, "{out} {err}");
    assert_eq!(
        f.plugin(PI, json!({"op":"setup_inspect"}))["configured"],
        false
    );
    assert_eq!(
        fs::metadata(&f.config).unwrap().permissions().mode() & 0o777,
        0
    );
    fs::set_permissions(&f.config, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(fs::read(&f.config).unwrap(), b"{invalid");

    fs::write(f.state.join("oidc-token-work.json"), "obsolete").unwrap();
    let (ok, out, err) = f.command(
        NATIVE,
        &["setup", "--disconnect-all", "--purge-data", "--json"],
        "",
    );
    assert!(ok, "{out} {err}");
    assert_eq!(read_json(&f.config)["default_hub"], "local");
    assert!(!f.state.join("oidc-token-work.json").exists());
    assert!(!f.exited(daemon));
}

#[test]
fn purge_waits_for_config_and_staging_writers_and_preserves_lock_inodes() {
    use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
    let _lock = serial();
    for (name, marker) in [
        ("config.json.lock", "config.json"),
        ("runtime/staging.lock", "runtime/staged"),
    ] {
        let f = Fixture::new(json!({}));
        let lock_path = f.state.join(name);
        let guard = cito_native::support::FileLock::acquire(&lock_path).unwrap();
        let held = fs::File::open(&lock_path).unwrap();
        let child = f.spawn(NATIVE, &["setup", "--uninstall", "--purge-data"], &[]);
        wait(|| {
            assert!(!f.exited(child), "Uninstall bypassed {name}");
            fs::File::open(f.state.join("daemon.lock")).is_ok_and(|file| {
                // SAFETY: closing this descriptor releases a successful probe lock.
                (unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }) != 0
            })
        });
        fs::write(f.state.join(marker), "{}").unwrap();
        drop(guard);
        wait(|| f.exited(child));
        assert!(
            f.output(child, true).is_empty(),
            "{}",
            f.output(child, true)
        );
        assert!(!f.state.join(marker).exists());
        assert_eq!(
            held.metadata().unwrap().ino(),
            fs::metadata(lock_path).unwrap().ino()
        );
    }
}

#[test]
fn pi_bridge_real_typescript_host_contract_without_npm() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let file = root().join("crates/cito-native/tests/support/pi-bridge.mjs");
    let (ok, out, err) = f.command(
        "node",
        &["--experimental-strip-types", file.to_str().unwrap()],
        "",
    );
    assert!(ok, "{out}\n{err}");
}
#[test]
fn pi_bridge_rejects_invalid_config_and_ignores_settlement_after_shutdown() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let module = root().join("plugins/pi/cito-bridge.ts");
    let probe = r#"
import assert from 'node:assert/strict';
import {writeFileSync} from 'node:fs';
import {pathToFileURL} from 'node:url';
const {default:bridge} = await import(pathToFileURL(process.argv[1]));
delete process.env.CITO_DAEMON_PORT;
process.env.CITO_PI_ALLOW_HEADLESS_DISCOVERY='0';
const originalState=process.env.CITO_STATE_DIR;
for (const [path, prefix] of [['~',process.env.HOME],['~/custom',`${process.env.HOME}/custom`],['relative',`${process.cwd()}/relative`]]) {
  process.env.CITO_STATE_DIR=path;
  let shim, shutdown;
  bridge({on:(name,fn)=>{if(name==='session_shutdown') shutdown=fn},registerMcpServer:(_,server)=>shim=server.command});
  assert.equal(shim,`${prefix}/bin/cito-mcp`); await shutdown();
}
process.env.CITO_STATE_DIR='/dev/null';
process.env.CITO_PI_ALLOW_HEADLESS_DISCOVERY='1';
const registered=new Map();
bridge({on:(name,fn)=>registered.set(name,fn),registerCommand:(name,cmd)=>registered.set(name,cmd)});
for (const name of ['session_start','cito','session_shutdown']) assert(registered.has(name),name);
await registered.get('session_shutdown')();
process.env.CITO_PI_ALLOW_HEADLESS_DISCOVERY='0';
process.env.CITO_STATE_DIR=originalState;
for (const reject of [false,true]) {
  let run, shutdown, settle, urls=[], ui=[];
  bridge({on:(name,fn)=>{if(name==='session_shutdown') shutdown=fn},registerCommand:(_,cmd)=>run=cmd.handler});
  const ctx={cwd:'/repo',sessionManager:{getSessionId:()=>'test',getSessionName:()=>'Test'},ui:{notify:(...v)=>ui.push(v),setStatus:(...v)=>ui.push(v)}};
  globalThis.fetch=(url)=>{urls.push(url);return new Promise((yes,no)=>{settle=()=>reject?no(Error('late failure')):yes(new Response(JSON.stringify({result:{content:[{type:'text',text:JSON.stringify({listener_id:'test',scope:'self'})}]}})))})};
  for (const invalid of [[], {daemonPort:0}]) {
    writeFileSync(process.env.CITO_CONFIG_PATH,JSON.stringify(invalid));
    const result=run('on',ctx);
    assert.equal(urls.length,0,'Invalid config reached the transport');
    await result; assert.equal(ui.at(-1)[1],'error');
  }
  writeFileSync(process.env.CITO_CONFIG_PATH,JSON.stringify({daemonPort:4321}));
  const pending=run('on',ctx); assert.deepEqual(urls,['http://127.0.0.1:4321/mcp']);
  await shutdown(); const before=ui.length; settle(); await pending; assert.equal(ui.length,before);
}
"#;
    let (ok, out, err) = f.command(
        "node",
        &[
            "--experimental-strip-types",
            "--input-type=module",
            "-e",
            probe,
            module.to_str().unwrap(),
        ],
        "",
    );
    assert!(ok, "{out}\n{err}");
}

#[test]
fn empty_and_unbound_hooks_are_silent_and_malformed_input_preserves_queue() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    for input in ["", "{\"hook_event_name\":\"Stop\",\"cwd\":\"/repo\"}\n"] {
        let (ok, out, err) = f.command(HOOK, &[], input);
        assert!(ok);
        assert_eq!(out, "{}\n");
        assert_eq!(err, "");
    }
    f.plugin(CLAUDE, json!({"op":"wake","session_id":"session-a","batch_id":"preserve","text":"pending","wake":true}));
    let queue = f.state.join("claude/wakes/session-a.jsonl");
    let before = fs::read(&queue).unwrap();
    let (ok, out, err) = f.command(HOOK, &[], "not-json\n");
    assert!(ok);
    assert_eq!(out, "{}\n");
    assert!(err.starts_with("cito-claude-hook:"));
    assert_eq!(fs::read(queue).unwrap(), before);
}
#[test]
fn explicit_pid_claims_reject_invalid_conflicting_and_unreachable_endpoints() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    for bin in [PI, CODEX, CLAUDE] {
        for meta in [
            json!({"pi_pid":0}),
            json!({"pi_pid":-1}),
            json!({"pi_pid":0.5}),
            json!({"pi_pid":"12"}),
            json!({"pi_pid":123,"caller_pid":124}),
        ] {
            let result = f.plugin(bin, json!({"op":"resolve_caller","meta":meta}));
            assert_eq!(result["ok"], false);
            assert_eq!(result["error_code"], "INVALID_INPUT", "{result}");
        }
    }
    assert_eq!(
        f.plugin(
            PI,
            json!({"op":"resolve_caller","meta":{"pi_pid":2147483647}})
        )["error_code"],
        "BINDING_REQUIRED"
    );
}

#[test]
fn subprocess_readiness_drains_pipes_and_enforces_a_single_deadline() {
    use std::time::{Duration, Instant};
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let child = f
        .command_builder("/bin/sh", &["-c", "printf out; printf err >&2"])
        .spawn()
        .unwrap();
    wait(|| {
        cito_native::plugins::peek_plugin_exit(child.id())
            .unwrap()
            .is_some()
    });
    let ready = cito_native::support::wait_child_exit(&child, Duration::from_millis(100));
    let drained = child.wait_with_output().unwrap();
    assert_eq!(ready, Ok(true));
    assert_eq!(
        (drained.stdout, drained.stderr),
        (b"out".to_vec(), b"err".to_vec())
    );
    let command = f.command_builder(
        "python3",
        &[
            "-c",
            "import sys; sys.stdout.write('x'*1048576); sys.stderr.write('y'*1048576)",
        ],
    );
    let output = cito_native::support::run_command_with_timeout(command, Duration::from_secs(2))
        .unwrap()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout.len(), 1048576);
    assert_eq!(output.stderr.len(), 1048576);
    let started = Instant::now();
    let command = f.command_builder(
        "python3",
        &["-c", "import select; select.select([], [], [], 10)"],
    );
    assert!(
        cito_native::support::run_command_with_timeout(command, Duration::from_millis(40))
            .unwrap()
            .is_none()
    );
    assert!(started.elapsed() < Duration::from_millis(500));
    // Parent exit must kill its owned group, including inherited-pipe holders,
    // so a successful result settles promptly without waiting for the deadline.
    let inherited =
        "import subprocess,pathlib; p=subprocess.Popen(['python3','-c','import time; time.sleep(10)']); pathlib.Path('grandchild.pid').write_text(str(p.pid))";
    let command = f.command_builder("python3", &["-c", inherited]);
    let started = Instant::now();
    assert!(
        cito_native::support::run_command_with_timeout(command, Duration::from_millis(200))
            .unwrap()
            .unwrap()
            .status
            .success()
    );
    assert!(started.elapsed() < Duration::from_millis(700));
    let grandchild: u32 = fs::read_to_string(f.dir.join("grandchild.pid"))
        .unwrap()
        .parse()
        .unwrap();
    wait(|| !cito_native::support::alive(grandchild));

    let dir = f.state.join("plugins/inherited");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("plugin.json"), json!({"id":"inherited","kind":"agent","displayName":"Inherited pipes","command":["python3","-c",format!("{inherited}; print('{{}}', flush=True)")]}).to_string()).unwrap();
    let plugin = cito_native::plugins::parse_manifest_dir(&dir, false).unwrap();
    let mut iterations = 0;
    let started = Instant::now();
    let reply = cito_native::plugins::plugin_request_with_progress(
        &plugin,
        &json!({}),
        Duration::from_millis(600),
        |_| {
            iterations += 1;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(reply, json!({}));
    let grandchild: u32 = fs::read_to_string(f.dir.join("grandchild.pid"))
        .unwrap()
        .parse()
        .unwrap();
    wait(|| !cito_native::support::alive(grandchild));
    assert!(started.elapsed() < Duration::from_millis(1100));
    assert!(
        iterations <= 12,
        "Consumed exit readiness caused {iterations} drain iterations"
    );
    for _ in 0..8 {
        let command = f.command_builder("python3", &["-c", "pass"]);
        assert!(
            cito_native::support::run_command_with_timeout(command, Duration::from_secs(1))
                .unwrap()
                .unwrap()
                .status
                .success()
        );
    }
}

#[test]
fn telegram_token_rotation_discards_pending_updates_and_restarts_offset_zero() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let api = root().join("crates/cito-native/tests/support/telegram-api.py");
    let server = f.spawn("python3", &[api.to_str().unwrap()], &[]);
    wait(|| !f.frames(server).is_empty());
    let port = f.frames(server)[0]["port"].as_u64().unwrap();
    let p = f.spawn(TELEGRAM, &[], &[]);
    let config =
        |token: &str| json!({"botToken":token,"apiBaseUrl":format!("http://127.0.0.1:{port}")});
    f.send(
        p,
        json!({"op":"configure","hub_config":config("old"),"cursor":"10"}),
    );
    wait(|| f.frames_for(p, "inbound_reply").next().is_some());
    // Both pairing and reply updates await acknowledgments; a new token must discard them.
    f.send(
        p,
        json!({"op":"configure","hub_config":config("rotated"),"cursor":"999"}),
    );
    wait(|| {
        fs::read_to_string(f.home.join("api-polls.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .any(|v| v["path"] == "/botrotated/getUpdates" && v["offset"] == 0)
    });
    f.send(
        p,
        json!({"op":"pair_ack","code":"cito-abcdefghij","ok":true,"owner_user":"alice"}),
    );
    f.send(
        p,
        json!({"op":"reply_ack","update_id":"15","ok":false,"error":"Target unavailable"}),
    );
    f.send(p,json!({"op":"format_pair","req_id":"barrier","code":"cito-new","hub_config":config("rotated")}));
    wait(|| f.frames(p).iter().any(|v| v["req_id"] == "barrier"));
    assert!(
        !f.home.join("api-sends.jsonl").exists(),
        "stale identity maps must not send confirmations for the previous token"
    );
    f.eof(p);
    wait(|| f.exited(p));
}
#[test]
fn telegram_poll_health_reports_conflicts_and_credentials_without_mutating_webhooks() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let api = root().join("crates/cito-native/tests/support/telegram-api.py");
    let server = f.spawn("python3", &[api.to_str().unwrap()], &[]);
    wait(|| !f.frames(server).is_empty());
    let port = f.frames(server)[0]["port"].as_u64().unwrap();
    let p = f.spawn(TELEGRAM, &[], &[]);
    let config =
        |token: &str| json!({"botToken":token,"apiBaseUrl":format!("http://127.0.0.1:{port}")});
    let update_calls = || {
        fs::read_to_string(f.home.join("api-methods.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.trim() == "\"getUpdates\"")
            .count()
    };

    // 409 conflict surfaces immediately, retries via PollBackoff, self-heals when
    // the duplicate poller stops, and delivers both inbound updates and outbound alerts.
    let conflict = f.home.join("poll-conflict");
    fs::write(&conflict, "").unwrap();
    f.send(p, json!({"op":"configure","hub_config":config("poll409")}));
    wait(|| {
        f.frames(p).iter().any(|v| {
            v["op"] == "health" && v["error"].as_str().is_some_and(|e| e.contains("webhook"))
        })
    });
    wait(|| update_calls() >= 2);
    let after_conflict = f.frames(p).len();
    fs::remove_file(&conflict).unwrap();
    wait(|| {
        f.frames(p)
            .iter()
            .skip(after_conflict)
            .any(|v| v["op"] == "health" && v.get("error").is_some_and(Value::is_null))
            && f.frames(p).iter().skip(after_conflict).any(|v| {
                v["op"] == "inbound_reply" && v["update_id"] == "15" && v["text"] == "ship"
            })
    });
    f.send(
        p,
        json!({
            "op":"deliver",
            "delivery_id":"after-conflict",
            "claim_until_ms":cito_native::plugins::now_ms()+60_000,
            "config":{"chatId":"9"},
            "signal":{"message":"Recovered delivery"}
        }),
    );
    wait(|| {
        f.frames(p).iter().skip(after_conflict).any(|v| {
            v["op"] == "delivered" && v["delivery_id"] == "after-conflict" && v["ok"] == true
        })
    });
    assert!(fs::read_to_string(f.home.join("api-sends.jsonl"))
        .unwrap()
        .contains("Recovered delivery"));

    // 401 remains a permanent poll error that suspends background polling until reconfiguration.
    let before_401 = update_calls();
    f.send(p, json!({"op":"configure","hub_config":config("poll401")}));
    wait(|| {
        f.frames(p).iter().any(|v| {
            v["op"] == "health"
                && v["error"]
                    .as_str()
                    .is_some_and(|e| e.contains("replace the Bot Token"))
        })
    });
    assert_eq!(update_calls() - before_401, 1);
    f.send(p, json!({"op":"on_acked"}));
    let quiet_until = Instant::now() + Duration::from_millis(1100);
    wait(|| update_calls() != before_401 + 1 || Instant::now() >= quiet_until);
    assert_eq!(
        update_calls(),
        before_401 + 1,
        "Permanent failures must suspend background polling"
    );

    // Reconfiguring to a healthy token restores polling without mutating webhooks,
    // and EOF interrupts an outstanding network poll.
    let before_healthy = f.frames(p).len();
    f.send(p, json!({"op":"configure","hub_config":config("healthy")}));
    wait(|| {
        f.frames(p)
            .iter()
            .skip(before_healthy)
            .any(|v| v["op"] == "health" && v.get("error").is_some_and(Value::is_null))
    });
    let methods = fs::read_to_string(f.home.join("api-methods.jsonl")).unwrap();
    assert!(!methods.contains("deleteWebhook"));
    let shutdown = std::time::Instant::now();
    f.eof(p);
    wait(|| f.exited(p));
    assert!(
        shutdown.elapsed() < std::time::Duration::from_millis(100),
        "EOF must interrupt an outstanding network poll"
    );
}
#[test]
fn telegram_oversized_poll_retries_one_update_then_advances_cursor() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let server_code = r#"# purpose: exercise bounded Telegram polling against oversized API responses.
# usage: python3 -c CODE
# effects: sandbox-owned loopback HTTP server and JSON request receipts on stdout.
# requires: Python standard library.
import http.server,json,socketserver
interrupted=False
class Handler(http.server.BaseHTTPRequestHandler):
 def log_message(self,*args): pass
 def do_POST(self):
  payload=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
  print(json.dumps({'method':self.path.rsplit('/',1)[-1],'payload':payload}),flush=True)
  if self.path.endswith('/getUpdates'):
   global interrupted
   if not interrupted:
    interrupted=True
    raw=b'{"ok":true,"result":[{"update_id":40,'
    self.send_response(200);self.send_header('Content-Length',str(len(raw)+200));self.end_headers()
    self.wfile.write(raw);self.wfile.flush();self.close_connection=True
    return
   if payload.get('offset',0)<41:
    result=[{'update_id':40,'message':{'chat':{'id':1,'type':'private'},'from':{'id':1},'text':'Recovered intact'}}]
   elif payload.get('offset',0)<42:
    count=1 if payload.get('limit')==1 else 2
    result=[{'update_id':41+i,'message':{'chat':{'id':1},'text':'x'*(1100000 if count==1 else 600000)}} for i in range(count)]
   else:
    result=[{'message':{'text':'x'*1100000}}]
  else: result={'id':1,'username':'sample_bot'}
  raw=json.dumps({'ok':True,'result':result}).encode()
  self.send_response(200);self.send_header('Content-Length',str(len(raw)));self.end_headers()
  try: self.wfile.write(raw)
  except OSError: pass
server=socketserver.ThreadingTCPServer(('127.0.0.1',0),Handler)
server.daemon_threads = True
print(json.dumps({'port':server.server_address[1]}),flush=True)
server.serve_forever()
"#;
    let server = f.spawn("python3", &["-c", server_code], &[]);
    wait(|| !f.frames(server).is_empty());
    let port = f.frames(server)[0]["port"].as_u64().unwrap();
    let plugin = f.spawn(TELEGRAM, &[], &[]);
    f.send(plugin,json!({"op":"configure","hub_config":{"botToken":"test","apiBaseUrl":format!("http://127.0.0.1:{port}")}}));
    wait(|| {
        f.frames(plugin).iter().any(|row| {
            row["op"] == "inbound_reply"
                && row["update_id"] == "40"
                && row["text"] == "Recovered intact"
        })
    });
    assert!(f.frames_for(plugin, "cursor_save").next().is_none());
    f.send(plugin, json!({"op":"reply_ack","update_id":"40","ok":true}));
    wait(|| {
        f.frames(server).iter().any(|row| {
            row["payload"]["offset"]
                .as_u64()
                .is_some_and(|offset| offset >= 42)
        })
    });
    wait(|| {
        f.frames(plugin).iter().any(|row| {
            row["op"] == "health"
                && row["error"]
                    .as_str()
                    .is_some_and(|error| error.contains("no parseable update_id"))
        })
    });
    assert!(f
        .frames(plugin)
        .iter()
        .filter(|row| row["op"] == "cursor_save")
        .all(|row| row["cursor"]
            .as_str()
            .and_then(|cursor| cursor.parse::<u64>().ok())
            .is_some_and(|cursor| cursor <= 42)));
    let polls: Vec<_> = f
        .frames(server)
        .into_iter()
        .filter(|row| row["method"] == "getUpdates")
        .collect();
    assert!(polls.iter().all(|row| row["payload"]["offset"]
        .as_u64()
        .is_none_or(|offset| offset <= 42)));
    assert_eq!(polls[0]["payload"]["limit"], 25);
    assert_eq!(polls[1]["payload"]["limit"], 25);
    assert_eq!(polls[1]["payload"]["offset"], polls[0]["payload"]["offset"]);
    assert_eq!(
        f.frames(plugin)
            .iter()
            .filter(|row| row["op"] == "health" && row.get("error").is_some_and(Value::is_null))
            .count(),
        1
    );
    assert_eq!(polls[2]["payload"]["offset"], 41);
    assert_eq!(polls[2]["payload"]["limit"], 25);
    assert_eq!(polls[3]["payload"]["limit"], 1);
    assert!(f
        .output(plugin, true)
        .contains("transport read was incomplete"));
    assert!(polls.iter().all(|row| row["payload"]["limit"]
        .as_u64()
        .is_some_and(|limit| limit <= 25)));
    assert!(f
        .output(plugin, true)
        .contains("skipping oversized or malformed single update"));
    f.eof(plugin);
    wait(|| f.exited(plugin));
}

#[test]
fn telegram_expired_queue_items_skip_http_and_bound_live_request_time() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let api = root().join("crates/cito-native/tests/support/telegram-api.py");
    let server = f.spawn("python3", &[api.to_str().unwrap()], &[]);
    wait(|| !f.frames(server).is_empty());
    let port = f.frames(server)[0]["port"].as_u64().unwrap();
    let p = f.spawn(TELEGRAM, &[], &[]);
    f.send(p,json!({"op":"configure","hub_config":{"botToken":"test","apiBaseUrl":format!("http://127.0.0.1:{port}")}}));
    f.send(p,json!({"op":"deliver","delivery_id":"missing-deadline","config":{"chatId":"stall"},"signal":{"message":"Must not send"}}));
    wait(|| {
        f.frames(p).iter().any(|row| {
            row["delivery_id"] == "missing-deadline"
                && row["ok"] == false
                && row["error"] == "Delivery reservation deadline is required"
        })
    });
    f.send(p,json!({"op":"deliver","delivery_id":"expired","claim_until_ms":1,"config":{"chatId":"stall"},"signal":{"message":"Must not send"}}));
    wait(|| {
        f.frames(p)
            .iter()
            .any(|row| row["delivery_id"] == "expired" && row["progress"] != true)
    });
    let methods = || fs::read_to_string(f.home.join("api-methods.jsonl")).unwrap_or_default();
    assert!(!methods().contains("sendMessage"));
    let start = std::time::Instant::now();
    f.send(p,json!({"op":"deliver","delivery_id":"bounded","claim_until_ms":cito_native::plugins::now_ms()+700,"config":{"chatId":"stall"},"signal":{"message":"Bounded request"}}));
    wait(|| {
        f.frames(p)
            .iter()
            .any(|row| row["delivery_id"] == "bounded" && row["progress"] != true)
    });
    assert!(start.elapsed() < std::time::Duration::from_millis(650));
    assert_eq!(methods().matches("sendMessage").count(), 1);
    assert!(f
        .frames(p)
        .iter()
        .filter(|row| row["delivery_id"] == "bounded")
        .all(|row| row["ok"] != true));
    f.eof(p);
    wait(|| f.exited(p));
}

#[test]
fn telegram_control_and_eof_stay_responsive_during_outbound_http() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let api = root().join("crates/cito-native/tests/support/telegram-api.py");
    let server = f.spawn("python3", &[api.to_str().unwrap()], &[]);
    wait(|| !f.frames(server).is_empty());
    let port = f.frames(server)[0]["port"].as_u64().unwrap();
    let config = json!({"botToken":"test","apiBaseUrl":format!("http://127.0.0.1:{port}")});
    let p = f.spawn(TELEGRAM, &[], &[]);
    f.send(p, json!({"op":"configure","hub_config":config}));
    f.send(p,json!({"op":"deliver","delivery_id":"slow","claim_until_ms":cito_native::plugins::now_ms()+60_000,"config":{"chatId":"stall"},"signal":{"message":"Slow HTTP"}}));
    wait(|| {
        fs::read_to_string(f.home.join("api-methods.jsonl"))
            .unwrap_or_default()
            .contains("sendMessage")
    });
    let start = std::time::Instant::now();
    f.send(
        p,
        json!({"op":"format_pair","req_id":"responsive","code":"cito-test","hub_config":config}),
    );
    wait(|| {
        f.frames(p)
            .iter()
            .any(|frame| frame["req_id"] == "responsive")
    });
    assert!(
        start.elapsed() < std::time::Duration::from_millis(500),
        "Control request stalled behind delivery: {:?}",
        start.elapsed()
    );
    assert!(!f
        .frames(p)
        .iter()
        .any(|frame| frame["delivery_id"] == "slow" && frame["progress"] != true));
    let start = std::time::Instant::now();
    f.eof(p);
    wait(|| f.exited(p));
    assert!(
        start.elapsed() < std::time::Duration::from_millis(100),
        "{:?}",
        start.elapsed()
    );
}
#[test]
fn telegram_private_updates_send_only_attachment_and_reply_errors() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let server_code = r#"
import http.server, json, socketserver, sys
updates = json.loads(sys.argv[1])
class Handler(http.server.BaseHTTPRequestHandler):
 def log_message(self, *args): pass
 def do_POST(self):
  body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
  method = self.path.rsplit('/', 1)[-1]
  if method == 'getUpdates':
   result = [row for row in updates if row['update_id'] >= body.get('offset', 0)]
  elif method == 'getMe':
   result = {'username': 'example_bot'}
  elif method == 'sendMessage':
   print(json.dumps(body), flush=True)
   result = {'message_id': 42}
  else:
   raise ValueError(method)
  response = json.dumps({'ok': True, 'result': result}).encode()
  self.send_response(200)
  self.send_header('Content-Length', str(len(response)))
  self.end_headers()
  self.wfile.write(response)
server = socketserver.ThreadingTCPServer(('127.0.0.1', 0), Handler)
server.daemon_threads = True
print(json.dumps({'port': server.server_address[1]}), flush=True)
server.serve_forever()
"#;
    let updates = json!([
        {"update_id":1,"message":{"chat":{"type":"group","id":9},"from":{"id":9},"text":"/start"}},
        {"update_id":2,"message":{"chat":{"type":"private","id":9},"from":{"id":10},"photo":[]}},
        {"update_id":3,"message":{"chat":{"type":"private","id":9},"caption":"Not an identified reply"}},
        {"update_id":4,"message":{"chat":{"type":"private","id":9},"from":{"id":9},"text":"/start"}},
        {"update_id":5,"message":{"chat":{"type":"private","id":9},"from":{"id":9},"photo":[],"caption":"/start cito-caption","reply_to_message":{"message_id":101}}},
        {"update_id":6,"message":{"chat":{"type":"private","id":9},"from":{"id":9},"photo":[]}},
        {"update_id":7,"message":{"chat":{"type":"private","id":9},"from":{"id":9},"text":"/start@example_bot"}},
        {"update_id":8,"message":{"chat":{"type":"private","id":9},"from":{"id":9},"text":"Another reply"}}
    ]);
    let server = f.spawn("python3", &["-c", server_code, &updates.to_string()], &[]);
    wait(|| !f.frames(server).is_empty());
    let port = f.frames(server)[0]["port"].as_u64().unwrap();
    let config = json!({"botToken":"test","apiBaseUrl":format!("http://127.0.0.1:{port}")});
    let p = f.spawn(TELEGRAM, &[], &[]);
    f.send(p, json!({"op":"configure","hub_config":config}));
    wait(|| {
        f.frames_for(p, "cursor_save")
            .any(|row| row["cursor"] == "4")
    });
    assert_eq!(
        f.frames_for(p, "chat_started").collect::<Vec<_>>(),
        ["4", "7"].map(|key| json!({"op":"chat_started","update_id":key,"external_chat_id":"9","external_user_id":"9"}))
    );
    assert_eq!(
        f.frames_for(p, "inbound_reply").collect::<Vec<_>>(),
        [
            json!({"op":"inbound_reply","update_id":"5","external_chat_id":"9","external_user_id":"9","reply_to_external_msg_id":"101","text":"/start cito-caption"}),
            json!({"op":"inbound_reply","update_id":"8","external_chat_id":"9","external_user_id":"9","reply_to_external_msg_id":null,"text":"Another reply"})
        ]
    );
    assert!(f.frames_for(p, "pair_redeem").next().is_none());

    for ack in [
        json!({"op":"reply_ack","update_id":"4","ok":true}),
        json!({"op":"reply_ack","update_id":"5","ok":true,"signal_id":"signal-a","error":null}),
        json!({"op":"reply_ack","update_id":"7","ok":false,"duplicate":true}),
        json!({"op":"reply_ack","update_id":"8","ok":false,"error":"Target unavailable"}),
    ] {
        f.send(p, ack);
    }
    // Drain the FIFO control worker before asserting that success and duplicates sent nothing.
    f.send(
        p,
        json!({"op":"format_pair","req_id":"barrier","code":"cito-test","hub_config":config}),
    );
    wait(|| {
        f.frames_for(p, "rpc_result")
            .any(|row| row["req_id"] == "barrier")
    });
    assert!(f
        .frames_for(p, "cursor_save")
        .any(|row| row["cursor"] == "9"));
    assert_eq!(
        f.frames(server).into_iter().skip(1).collect::<Vec<_>>(),
        [
            json!({"chat_id":"9","text":"Reply failed: Attachments without text are not supported; send a text message or add a caption."}),
            json!({"chat_id":"9","text":"Reply failed: Target unavailable"})
        ]
    );
    f.eof(p);
    wait(|| f.exited(p));
}

#[test]
fn telegram_persistent_pair_reply_cursor_and_unicode_chunk_contract() {
    let _lock = serial();
    let f = Fixture::new(json!({}));
    let api = root().join("crates/cito-native/tests/support/telegram-api.py");
    let server = f.spawn("python3", &[api.to_str().unwrap()], &[]);
    wait(|| !f.frames(server).is_empty());
    let port = f.frames(server)[0]["port"].as_u64().unwrap();
    let config = json!({"botToken":"test","apiBaseUrl":format!("http://127.0.0.1:{port}")});
    let p = f.spawn(TELEGRAM, &[], &[]);
    f.send(
        p,
        json!({"op":"format_pair","req_id":"pair","code":"cito-abcdefghij","hub_config":config}),
    );
    wait(|| f.frames_for(p, "rpc_result").next().is_some());
    assert_eq!(
        f.frames(p)
            .iter()
            .find(|v| v["op"] == "rpc_result")
            .unwrap()["instruction"],
        "Send \"/start cito-abcdefghij\" to @example_bot"
    );
    let pairing = f.frames_for(p, "rpc_result").next().unwrap();
    assert_eq!(pairing["bot_username"], "example_bot");
    assert_eq!(
        pairing["pairing_url"],
        "https://t.me/example_bot?start=cito-abcdefghij"
    );
    f.send(
        p,
        json!({"op":"configure","hub_config":config,"bindings":[],"cursor":"10"}),
    );
    wait(|| f.frames_for(p, "pair_redeem").next().is_some());
    wait(|| f.frames_for(p, "inbound_reply").next().is_some());
    assert!(f
        .frames(p)
        .iter()
        .filter(|v| v["op"] == "cursor_save")
        .all(|v| v["cursor"].as_str().unwrap().parse::<u64>().unwrap() <= 12));
    f.send(
        p,
        json!({"op":"pair_ack","code":"cito-abcdefghij","ok":true,"owner_user":"alice"}),
    );
    f.send(
        p,
        json!({"op":"reply_ack","update_id":"15","ok":true,"signal_id":"signal-a","error":null}),
    );
    wait(|| {
        f.frames(p)
            .iter()
            .any(|v| v["op"] == "cursor_save" && v["cursor"] == "16")
    });
    let message = format!(
        "start:{}|first-boundary|{}|second-boundary|{}",
        "😀".repeat(4070),
        "b".repeat(4090),
        "🚀".repeat(850)
    );
    let expected = format!("Cito · work\n\n{message}");
    f.send(p,json!({"op":"deliver","delivery_id":"large","claim_until_ms":cito_native::plugins::now_ms()+60_000,"config":{"chatId":"large"},"signal":{"from":{"title":"work"},"message":message}}));
    wait(|| {
        f.frames(p)
            .iter()
            .any(|v| v["op"] == "delivered" && v["progress"] != true)
    });
    let frame = f
        .frames(p)
        .into_iter()
        .find(|v| v["op"] == "delivered" && v["progress"] != true)
        .unwrap();
    assert_eq!(frame["ok"], true);
    assert_eq!(frame["external_msg_ids"].as_array().unwrap().len(), 4);
    let sent = fs::read_to_string(f.home.join("api-sends.jsonl")).unwrap();
    let chunks = sent
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|v| v["chat_id"] == "large")
        .map(|v| v["text"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(chunks.len(), 4);
    assert!(chunks
        .iter()
        .all(|text| text.encode_utf16().count() <= 4096));
    assert_eq!(chunks.concat(), expected);
    let outcome = |delivery_id: &str| {
        wait(|| {
            f.frames(p).iter().any(|v| {
                v["delivery_id"] == delivery_id && v["op"] == "delivered" && v["progress"] != true
            })
        });
        f.frames(p)
            .into_iter()
            .find(|v| {
                v["delivery_id"] == delivery_id && v["op"] == "delivered" && v["progress"] != true
            })
            .unwrap()
    };
    for status in [400, 401, 403, 404, 408, 429, 500, 503] {
        let delivery_id = format!("status-{status}");
        f.send(p,json!({"op":"deliver","delivery_id":delivery_id,"claim_until_ms":cito_native::plugins::now_ms()+60_000,"config":{"chatId":format!("status:{status}")},"signal":{"message":"Review"}}));
        let frame = outcome(&delivery_id);
        assert_eq!(frame["ok"], false);
        assert_eq!(frame["retryable"], matches!(status, 408 | 429));
        assert_eq!(frame["effect_unknown"], status >= 500);
        assert_eq!(
            frame["retry_after"],
            if status == 429 { json!(7) } else { Value::Null }
        );
        assert_eq!(
            frame["error"],
            format!("Telegram sendMessage HTTP {status}: Rejected by fixture")
        );
    }
    f.send(p,json!({"op":"deliver","delivery_id":"uncertain","claim_until_ms":cito_native::plugins::now_ms()+60_000,"config":{"chatId":"uncertain"},"signal":{"message":"Review"}}));
    let frame = outcome("uncertain");
    assert_eq!(frame["effect_unknown"], true);
    assert_eq!(frame["retryable"], false);
    let message = format!(
        "start:{}|first-boundary|{}|second-boundary|end",
        "a".repeat(4070),
        "b".repeat(4800)
    );
    let expected = format!("Cito · sender\n\n{message}");
    f.send(p,json!({"op":"deliver","delivery_id":"partial","claim_until_ms":cito_native::plugins::now_ms()+60_000,"config":{"chatId":"partial"},"signal":{"message":message}}));
    let partial = outcome("partial");
    assert_eq!(partial["ok"], false);
    assert_eq!(partial["retryable"], true);
    assert_eq!(partial["effect_unknown"], false);
    assert_eq!(partial["external_msg_ids"].as_array().unwrap().len(), 1);
    f.send(p,json!({"op":"deliver","delivery_id":"resumed","claim_until_ms":cito_native::plugins::now_ms()+60_000,"already_sent_ids":partial["external_msg_ids"],"config":{"chatId":"partial"},"signal":{"message":message}}));
    let resumed = outcome("resumed");
    assert_eq!(resumed["ok"], true);
    assert_eq!(resumed["external_msg_ids"].as_array().unwrap().len(), 3);
    assert_eq!(
        resumed["external_msg_ids"][0],
        partial["external_msg_ids"][0]
    );
    let sent = fs::read_to_string(f.home.join("api-sends.jsonl")).unwrap();
    let chunks = sent
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|v| v["chat_id"] == "partial")
        .map(|v| v["text"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(chunks.len(), 3);
    assert_eq!(chunks.concat(), expected);
    assert_eq!(
        chunks[1..].concat(),
        expected.chars().skip(4096).collect::<String>()
    );
    f.eof(p);
    wait(|| f.exited(p));
}

#[test]
fn cached_pid_identity_requires_same_live_invocation_and_plugin_process_command() {
    let _lock = serial();
    for (id, bin, entry) in [
        (
            "pi",
            PI,
            "node_modules/@example/pi-coding-agent/dist/cli.js",
        ),
        ("codex", CODEX, "node_modules/@example/codex/bin/codex.js"),
        ("claude", CLAUDE, "node_modules/@example/claude-code/cli.js"),
    ] {
        let f = Fixture::new(json!({}));
        let path = f.dir.join(entry);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, include_str!("endpoint.cjs")).unwrap();
        let p = f.spawn(
            "node",
            &[path.to_str().unwrap()],
            &[("FIXTURE_HARNESS", id)],
        );
        wait(|| f.frames_for(p, "ready").next().is_some());
        let endpoint = f.pid(p);
        if id == "codex" {
            let db = cito_native::database::Database::open(&f.home.join(".codex/state_5.sqlite"))
                .unwrap();
            db.execute("CREATE TABLE threads(id TEXT,cwd TEXT,archived INTEGER,updated_at INTEGER);INSERT INTO threads VALUES('session-a','/repo',0,1)",&[]).unwrap();
        }
        let mut request = json!({"op":"resolve_caller","endpoint_pid":endpoint,"cwd":"/repo","require_open":true});
        if id == "codex" {
            request["_stdio"] = json!({"endpoint_pid":request["endpoint_pid"]});
            request.as_object_mut().unwrap().remove("endpoint_pid");
            request["meta"] = json!({"threadId":"session-a"});
        }
        let resolved = f.plugin(bin, request.clone());
        assert_eq!(resolved["ok"], true, "{resolved}");
        let cached = resolved["caller"].clone();
        assert!(cached["process_identity"]["command"]
            .as_str()
            .unwrap()
            .contains(path.to_str().unwrap()));
        f.send(p, json!({"op":"offline"}));
        wait(|| f.frames_for(p, "offline").next().is_some());
        if id == "codex" {
            fs::remove_file(f.home.join(".codex/state_5.sqlite")).unwrap();
        }
        request["require_open"] = json!(false);
        request["cached_caller"] = cached.clone();
        request["meta"] = json!({"expected_harness":id,"expected_session_id":"session-a"});
        let offline = f.plugin(bin, request.clone());
        if id == "pi" {
            assert_eq!(offline["error_code"], "PI_BRIDGE_UNAVAILABLE");
        } else {
            assert_eq!(offline["caller"], cached);
        }
        for key in ["command", "started_at"] {
            let mut stale = request.clone();
            stale["cached_caller"]["process_identity"][key] = json!("another invocation");
            assert_eq!(f.plugin(bin, stale)["error_code"], "BINDING_REQUIRED");
        }
        let mut wrong = request.clone();
        wrong["meta"]["expected_session_id"] = json!("other");
        assert_eq!(f.plugin(bin, wrong)["error_code"], "INVALID_INPUT");
        f.stop(p);
        assert_eq!(f.plugin(bin, request)["error_code"], "BINDING_REQUIRED");
    }
}
