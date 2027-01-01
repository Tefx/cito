use super::*;
use crate::core::{
    auth::HubAuth,
    hub::{HubServer, PreparedHubServer, TestEngine},
};

pub(super) struct Fixture {
    pub(super) service: DaemonService,
    work: HubServer,
    _work_engine: TestEngine,
    root: crate::core::hub::TestDirectory,
}
impl Fixture {
    pub(super) fn new() -> Result<Self, String> {
        let root = crate::core::hub::TestDirectory(
            std::env::temp_dir().join(format!("cito-demand-{}", random_uuid_v4())),
        );
        fs::create_dir_all(root.join("home")).map_err(|e| e.to_string())?;
        let script = root.join("provider.py");
        fs::write(&script, r#"import json, pathlib, sys
root = pathlib.Path(__file__).parent
request = json.loads(sys.stdin.readline())
harness = sys.argv[1]
with (root / 'calls.jsonl').open('a') as output:
    output.write(json.dumps(dict(harness=harness, request=request)) + '\n')
if request['op'] in ('discover_sessions', 'resolve_caller') and (root/'delay').exists():
    import time
    time.sleep(json.loads((root/'delay').read_text())[request['op']])
result = dict(ok=True)
if request['op'] == 'setup_inspect':
    gate = root / ('setup-' + harness)
    if gate.exists():
        with gate.open('rb', buffering=0) as pending: pending.read(1)
    if harness == 'agent' and (root/'inspect-error').exists(): result.update(ok=False, message='Inspection failed')
    else: result.update(installed=True, configured=harness=='agent' and not (root/'unconfigured').exists(), paths=[])
elif request['op'] == 'discover_sessions':
    candidates = root / 'candidates.json'
    result['sessions'] = json.loads(candidates.read_text()) if candidates.exists() else [dict(harness=harness, session_id=(root/'session').read_text(), cwd='/workspace', title='Work')]
elif request['op'] == 'setup_remove':
    installed = root / 'installed'
    if installed.exists():
        installed.unlink()
        result.update(actions=[dict(target=harness, path=str(installed), status='removed', detail='Removed')], warning='Post-removal cleanup incomplete')
    else:
        result.update(actions=[dict(target=harness, path=str(installed), status='conflict', detail='Unmanaged installation')])
elif request['op'] == 'resolve_caller': result['caller'] = dict(harness=harness, session_id='initial', cwd='/workspace')
elif request['op'] == 'probe':
    gate = root / ('probe-' + request['session_id'])
    if gate.exists():
        with gate.open('rb', buffering=0) as pending: pending.read(1)
    result['status'] = 'closed_definitive' if request['session_id'] in ('closed', 'old-instance') else 'alive'
print(json.dumps(result))
"#).map_err(|e| e.to_string())?;
        fs::write(root.join("session"), "initial").map_err(|e| e.to_string())?;
        let mut plugins = LoadedPlugins {
            plugins: Vec::new(),
            rejected_ids: HashSet::new(),
        };
        for id in ["agent", "disabled"] {
            let dir = root.join("plugins").join(id);
            fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            fs::write(dir.join("plugin.json"), json!({"id":id,"kind":"agent-harness","displayName":id,"command":["python3",script,id]}).to_string()).map_err(|e|e.to_string())?;
            plugins.plugins.push(crate::plugins::PluginDescriptor {
                id: id.into(),
                kind: "agent-harness".into(),
                display_name: id.into(),
                surfaces: (id == "agent").then(|| "CLI and desktop".into()),
                tier: "test".into(),
                order: 0,
                sf_symbol: "terminal".into(),
                tint: "blue".into(),
                cli_flag: false,
                pid_bound: true,
                auto_listen: Default::default(),
                plugin_dir: dir,
                is_builtin: false,
                command: vec![
                    "python3".into(),
                    script.to_string_lossy().into_owned(),
                    id.into(),
                ],
                channel_env: None,
                fields: Vec::new(),
                post_setup_hint: None,
                post_disconnect_hint: None,
                reload_hint: None,
                reload_command: None,
                caller_env: vec![],
                launcher_env_keys: Default::default(),
                process_matchers: vec![],
                channel: Default::default(),
            });
        }
        let config = NativeConfig {
            state_dir: root.join("state"),
            config_path: root.join("config.json"),
            home_dir: root.join("home"),
            daemon_port: 0,
            user: "alice".into(),
            default_hub: "local".into(),
        };
        let work_engine = TestEngine(HubEngine::open(&root.join("work"))?);
        let work =
            work_engine.start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
        fs::write(&config.config_path,json!({"hubs":{"local":{"url":"local://","autoListen":false},"work":{"url":format!("http://{}", work.address),"autoListen":false}}}).to_string()).map_err(|e|e.to_string())?;
        let mut service = DaemonService::open(&config, &plugins)?;
        for kind in [HubWorker::AutoHuman, HubWorker::McpHealth] {
            if let Some(worker) = service.hub_workers.workers.remove(&("work".into(), kind)) {
                worker.join().unwrap();
            }
        }
        service.refresh_initial_setup_until(Instant::now() + Duration::from_secs(3));
        service.local.set_plugin_roots(&[])?;
        Ok(Self {
            root,
            service,
            work,
            _work_engine: work_engine,
        })
    }
    fn calls(&self, op: &str) -> Vec<Value> {
        fs::read_to_string(self.root.join("calls.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|row| row["request"]["op"] == op)
            .collect()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        if let Ok(entries) = fs::read_dir(&*self.root) {
            for entry in entries.flatten().filter(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                name.starts_with("probe-") || name.starts_with("setup-")
            }) {
                if let Ok(mut gate) = fs::OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(entry.path())
                {
                    let _ = gate.write_all(b"x");
                }
            }
        }
        self.service.shutdown();
    }
}

#[test]
fn device_rename_projects_this_device_and_retained_peers_on_only_the_selected_hub(
) -> Result<(), String> {
    let mut f = Fixture::new()?;
    let service = &mut f.service;
    let work = service.slot("work")?.clone();
    let local = service.slot("local")?.clone();
    let host = service.host_id.clone();
    let local_name = service.host_name.current();
    let raw = fs::read(&service.config.config_path).map_err(|e| e.to_string())?;
    work.human_request("human_device_attach", &json!({"host_id":"desk","channel_id":"desk:human",
        "os_host_name":"desk.local","display_host_name":"Desk","binding_generation":1,"owner_token":"desk-owner"}))?;
    let work_id = listener_id(string(&work.identity, "principal_id"), "human", "default");
    // Age the zero-agent route past the online lease without waiting for its TTL.
    let db = crate::core::database::Database::open(&f.root.join("work/hub.sqlite"))?;
    let mut record = work.kv_get(&work_id)?.ok_or("Missing Human")?.0;
    record["channels"]["desk:human"]["updated_at_ms"] = json!(now_ms() - 60_000);
    db.execute(
        "UPDATE hub_kv SET value=CAST(? AS BLOB) WHERE key=?",
        &[json!(record.to_string()), json!(work_id)],
    )?;
    let ui = Arc::new(UiMailbox::default());
    service.companion.mailbox = Some(ui.clone());
    let action = json!({"op":"set_device_host_name","request_id":"rename-desk","hub":"work",
        "expected_authority":service.hub_authority(&work),"host_id":"desk","host_name":"Workshop"});
    let mut stale = action.clone();
    stale["expected_authority"] = service.hub_authority(&local);
    assert!(service.validate_companion_action(&stale).is_err());
    service.validate_companion_action(&action)?;
    let receipt = service.action(&action)?;
    assert_eq!(
        receipt["device_name"],
        json!({"host_id":"desk","host_name":"Workshop",
        "custom_host_name":"Workshop","reported_host_name":"desk.local","reported_display_host_name":"Desk","supports_device_rename":true})
    );
    let frame: Value =
        serde_json::from_slice(&ui.next().ok_or("Missing companion receipt")?).unwrap();
    assert_eq!(frame["request_id"], "rename-desk");
    assert_eq!(frame["target"], json!({"hub":"work","host_id":"desk"}));
    assert_eq!(frame["operation"], "set_device_host_name");
    assert_eq!(frame["receipt_authority"], action["expected_authority"]);
    assert_eq!(frame["device_name"], receipt["device_name"]);
    let inventory = work.rpc("agent_inventory", &json!({}))?;
    let desk = inventory["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|device| device["host_id"] == "desk")
        .unwrap();
    assert_eq!(desk["sessions"], json!([]));
    let rename_this =
        |name| json!({"op":"set_device_host_name","hub":"local","host_id":host,"host_name":name});
    let (workspace_before, _) = work.kv_get(&work_id)?.ok_or("Missing Human")?;
    service.access.reconcile_management_locked(&local)?;
    for (name, expected) in [
        (json!("Studio"), "Studio"),
        (Value::Null, local_name.as_str()),
    ] {
        service.action(&rename_this(name.clone()))?;
        let frame = service.snapshot()?;
        let get = |key: &str, hub: &str, host: &str| {
            frame[key]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["hub"] == hub && row["host_id"] == host)
                .unwrap()
        };
        let local = get("devices", "local", &host);
        let remote = get("devices", "work", "desk");
        assert_eq!(local["host_name"], expected);
        assert_eq!(local["custom_host_name"], name);
        assert_eq!(local["device_control"]["custom_host_name"], name);
        assert_eq!(local["device_control"]["supports_device_rename"], true);
        assert_eq!(local["reported_display_host_name"], local_name);
        assert_eq!(get("fleet", "local", &host)["host_name"], expected);
        assert_eq!(
            get("fleet", "local", &host)["attachments"][0]["host_name"],
            expected
        );
        assert_eq!(get("devices", "work", &host)["host_name"], local_name);
        assert_eq!(remote["host_name"], "Workshop");
        assert_eq!(remote["availability"], "DISCONNECTED_RETAINED");
        assert_eq!(remote["supports_remote_management"], false);
        assert_eq!(remote["supports_device_rename"], true);
        assert_eq!(
            work.kv_get(&work_id)?.ok_or("Missing Human")?.0,
            workspace_before
        );
        assert_eq!(
            fs::read(&service.config.config_path).map_err(|e| e.to_string())?,
            raw
        );
    }
    Ok(())
}

#[test]
fn directory_prefers_the_current_local_name_to_a_stale_hub_report() -> Result<(), String> {
    let mut f = Fixture::new()?;
    let service = &mut f.service;
    let work = service.slot("work")?.clone();
    let host = service.host_id.clone();
    let channel = format!("{host}:human");
    let rename = service.action(&json!({"op":"set_host_name","host_name":"This Mac"}))?;
    assert_eq!(rename["committed"], true);
    let id = listener_id(string(&work.identity, "principal_id"), "human", "default");
    let (human, _) = work.kv_get(&id)?.ok_or("Missing Human")?;
    let route = &human["channels"][&channel];
    work.human_request(
        "human_device_heartbeat",
        &json!({"channel_id":channel,
        "os_host_name":"stale.local","display_host_name":"StaleDesk",
        "binding_generation":route["binding_generation"],"owner_token":route["owner_token"]}),
    )?;
    let mut query = |text: &str| -> Result<Value, String> {
        let result = service.action(&json!({"op":"query_directory","hub":"work","query":text}))?;
        assert_eq!(result["warnings"], json!([]));
        Ok(result["peers"].clone())
    };
    for (name, expected, facet) in [
        (json!("Studio"), "Studio", "host:Studio"),
        (Value::Null, "This Mac", "host:This"),
    ] {
        let receipt = work.rpc(
            "device_set_host_name",
            &json!({"host_id":host,"host_name":name}),
        )?;
        assert_eq!(receipt["custom_host_name"], name);
        let inventory = work.rpc("agent_inventory", &json!({}))?;
        let device = inventory["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["host_id"] == host)
            .unwrap();
        assert_eq!(device["host_name"], name.as_str().unwrap_or("StaleDesk"));
        let peers = query(facet)?;
        let [row] = peers.as_array().unwrap().as_slice() else {
            panic!("Expected one local Human row for {facet}: {peers}");
        };
        assert_eq!(row["host_name"], expected);
        assert_eq!(row["custom_host_name"], name);
        let attachment = &row["attachments"][0];
        assert_eq!(attachment["channel_id"], channel);
        assert_eq!(attachment["is_local"], true);
        assert_eq!(attachment["host_name"], expected);
        assert_eq!(attachment["display_name"], expected);
        assert_eq!(query("host:StaleDesk")?, json!([]));
    }
    Ok(())
}

#[test]
fn directory_device_names_match_for_ordinary_and_raw_snapshot_routes() -> Result<(), String> {
    let mut f = Fixture::new()?;
    let work = f.service.slot("work")?.clone();
    let local = f.service.slot("local")?.clone();
    let bob = HubClient::new("work".into(), work.config.clone(), "bob", None);
    let pad = |row: &mut Value, margin: usize| {
        let wire = json!({"key":row["listener_id"],"revision":1,"created_ms":row["updated_at_ms"],
            "value_b64":"","operation":"PUT"});
        let overhead = 128 + wire.to_string().len() + 1 + wire["key"].to_string().len();
        row["pad"] = json!(
            "x".repeat((2 * 1024 * 1024 - overhead) / 4 * 3 - row.to_string().len() - margin)
        );
    };
    let put = |slot: &HubClient,
               session: &str,
               name: &str,
               near_cap: bool|
     -> Result<String, String> {
        let pid = string(&slot.identity, "principal_id");
        let id = listener_id(pid, "agent", session);
        let now = now_ms();
        let mut row = json!({"listener_id":id,"principal_id":pid,"owner_user":slot.identity["owner_user"],
            "harness":"agent","session_id":session,"host_id":"desk","host_name":name,
            "state":"ACTIVE","scope":"workspace","updated_at_ms":now,"remote_ingress":true,
            "channels":{
                "desk:agent":{"host_id":"desk","host_name":name,"state":"ACTIVE","updated_at_ms":now},
                "spare:agent":{"host_id":"spare","host_name":"Spare","state":"ACTIVE","updated_at_ms":now}
            },"pad":""});
        if near_cap {
            // Leave room for ingress metadata/revision, but not for both name overlays.
            pad(&mut row, 16);
        }
        slot.rpc("kv_put", &json!({"key":id,"data":row}))?;
        Ok(id)
    };
    let ordinary = put(&work, "ordinary", "OldDesk", false)?;
    let large = put(&work, "large", "ReportedDesk", true)?;
    let foreign = put(&bob, "foreign", "ReportedDesk", false)?;
    let other = put(&local, "large", "ReportedDesk", false)?;
    let pid = string(&work.identity, "principal_id");
    work.human_request("human_device_attach", &json!({"host_id":"desk","channel_id":"desk:human",
        "os_host_name":"desk.local","display_host_name":"ReportedDesk","binding_generation":1,"owner_token":"desk-owner"}))?;
    let human = listener_id(pid, "human", "default");
    let historical = listener_id(pid, "agent", "historical");
    let now = now_ms();
    let mut legacy = json!({"listener_id":historical,"principal_id":pid,"owner_user":"alice",
        "harness":"agent","session_id":"historical","host_id":"desk","host_name":"Machine",
        "display_host_name":"ReportedDesk","state":"ACTIVE","scope":"workspace","updated_at_ms":now,"pad":""});
    pad(&mut legacy, 0);
    // A historical summary can fall back even with no custom name: adding
    // the advertised label and report metadata still exceeds the page budget.
    let db = crate::core::database::Database::open(&f.root.join("work/hub.sqlite"))?;
    db.execute("INSERT INTO hub_kv(key,revision,created_ms,value,principal_id,scope) VALUES(?,1,?,CAST(? AS BLOB),?,'workspace')",
        &[json!(historical),json!(now),json!(legacy.to_string()),json!(pid)])?;
    let raw = |id: &str| work.rpc("kv_get", &json!({"key":id}));
    let originals = [(&large, raw(&large)?), (&historical, raw(&historical)?)];
    let ordinary_original = raw(&ordinary)?;
    let studio = format!("Studio{}", "x".repeat(57));
    for name in [json!(studio), Value::Null] {
        // A separate Hub client can change the device name before the daemon polls.
        work.rpc(
            "device_set_host_name",
            &json!({"host_id":"desk","host_name":name}),
        )?;
        for (id, original) in &originals {
            let page = work.rpc("kv_snapshot", &json!({"key":id}))?;
            assert_eq!(page["entries"].as_array().unwrap().len(), 1);
            assert_eq!(page["entries"][0]["key"], **id);
            assert_eq!(page["entries"][0]["value_b64"], original["value_b64"]);
            assert_eq!(raw(id)?["value_b64"], original["value_b64"]);
        }
        let mut query = |text: &str| -> Result<Vec<Value>, String> {
            let result = f
                .service
                .action(&json!({"op":"query_directory","query":text}))?;
            assert_eq!(result["warnings"], json!([]));
            Ok(result["peers"].as_array().unwrap().clone())
        };
        let owned = |row: &Value| {
            row["hub"] == "work"
                && [&ordinary, &large, &historical, &human]
                    .into_iter()
                    .any(|id| row["listener_id"] == *id)
        };
        let effective = name.as_str().unwrap_or("ReportedDesk");
        for text in ["host:Studio", "Studio", "host:ReportedDesk", "ReportedDesk"] {
            let rows = query(text)?;
            let studio_query = text.contains("Studio");
            let matching: Vec<_> = rows.iter().filter(|row| owned(row)).collect();
            if studio_query == name.is_string() {
                assert_eq!(matching.len(), 4, "{text}: {rows:?}");
                for row in matching {
                    let attachments = row["attachments"].as_array().unwrap();
                    if row["listener_id"] == human {
                        // A Human summary can prefer a local attachment to the remote desk.
                        let desk = attachments
                            .iter()
                            .find(|route| route["host_id"] == "desk")
                            .unwrap();
                        assert_eq!(desk["host_name"], effective);
                        assert_eq!(desk["display_name"], effective);
                        continue;
                    }
                    assert_eq!(row["host_name"], effective);
                    if row["listener_id"] == historical {
                        assert_eq!(
                            row["attachments"],
                            json!([{"channel_id":"desk:agent","location":"device",
                                "host_id":"desk","host_name":effective,"display_name":effective,
                                "availability":"ACTIVE","is_local":false}])
                        );
                        assert!(row.get("local_binding").is_none());
                        assert_eq!(row["rename_review"], Value::Null);
                        for control in ["can_pin", "can_rename", "can_stop"] {
                            assert_eq!(row[control], false);
                        }
                        continue;
                    }
                    assert_eq!(attachments.len(), 2);
                    for (host, label) in [("desk", effective), ("spare", "Spare")] {
                        let route = attachments
                            .iter()
                            .find(|route| route["host_id"] == host)
                            .unwrap();
                        assert_eq!(route["channel_id"], format!("{host}:agent"));
                        assert_eq!(route["host_name"], label);
                        assert_eq!(route["display_name"], label);
                    }
                }
            } else {
                assert!(matching.is_empty(), "{text}: {rows:?}");
            }
            for (hub, id) in [("work", &foreign), ("local", &other)] {
                let row = rows
                    .iter()
                    .find(|row| row["hub"] == hub && row["listener_id"] == *id);
                if studio_query {
                    assert!(row.is_none(), "{text}: {rows:?}");
                } else {
                    assert_eq!(row.unwrap()["host_name"], "ReportedDesk");
                }
            }
        }
        assert!(!query("host:Machine")?.iter().any(owned));
        assert!(query("host:OldDesk")?.is_empty());
        let cached = work.cached_directory();
        let summary = cached
            .iter()
            .find(|row| row["listener_id"] == historical)
            .unwrap();
        assert_eq!(
            summary["host_name"], "Machine",
            "Search must not modify the raw snapshot cache"
        );
        let ordinary_wire = cached
            .iter()
            .find(|row| row["listener_id"] == ordinary)
            .unwrap();
        let large_wire = cached
            .iter()
            .find(|row| row["listener_id"] == large)
            .unwrap();
        assert_eq!(
            ordinary_wire["host_name"],
            name.as_str().unwrap_or("OldDesk")
        );
        assert_eq!(large_wire["host_name"], "ReportedDesk");
        let frame = f.service.snapshot()?;
        let remote_desk = |row: &&Value| row["hub"] == "work" && row["host_id"] == "desk";
        let device = frame["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(remote_desk)
            .unwrap();
        assert_eq!(device["host_name"], effective);
        let fleet: Vec<_> = frame["fleet"]
            .as_array()
            .unwrap()
            .iter()
            .filter(remote_desk)
            .collect();
        assert_eq!(fleet.len(), 4);
        for id in [&ordinary, &large, &historical, &human] {
            let row = fleet.iter().find(|row| row["listener_id"] == *id).unwrap();
            let attachment = &row["attachments"][0];
            assert_eq!(attachment["is_local"], false);
            assert_eq!(row["host_name"], device["host_name"], "Fleet row for {id}");
            assert_eq!(
                attachment["host_name"], device["host_name"],
                "Fleet attachment for {id}"
            );
            assert_eq!(
                attachment["display_name"], device["host_name"],
                "Fleet attachment for {id}"
            );
        }
    }
    // Each query reads real pages from the Hub. Commit the competing write
    // after the last page has been produced, but before Directory receives it.
    use crate::core::http_boundary::{accept_test_client, read_head, write_json};
    use std::io::{BufReader, Read};

    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let address = listener.local_addr().map_err(|e| e.to_string())?;
    let relay = HubClient::new(
        "work".into(),
        json!({"url":format!("http://{address}"),"authMode":"none"}),
        "alice",
        None,
    );
    let work = HubClient::new("work".into(), work.config.clone(), "alice", None);
    if let Some(old) = f.service.slots.insert("work".into(), relay.clone()) {
        old.close();
    }
    for (initial, overlap, query, effective) in [
        (
            Some(&studio),
            Some(None),
            "host:ReportedDesk",
            "ReportedDesk",
        ),
        (None, Some(Some(&studio)), "host:Studio", studio.as_str()),
        (None, None, "", "ReportedDesk"),
    ] {
        let set = |name| {
            work.rpc(
                "device_set_host_name",
                &json!({"host_id":"desk","host_name":name}),
            )
        };
        set(initial)?;
        let followups = if overlap == Some(None) {
            &["host:ReportedDesk", "ReportedDesk", "host:OldDesk"][..]
        } else {
            &[]
        };
        let (result, cached, settled) = thread::scope(|scope| {
            let server = scope.spawn(|| -> Result<(), String> {
                let mut pages = 0;
                let mut inventories = 0;
                loop {
                    let mut stream = accept_test_client(&listener)?;
                    stream.set_read_timeout(Some(Duration::from_secs(3))).map_err(|e| e.to_string())?;
                    stream.set_write_timeout(Some(Duration::from_secs(3))).map_err(|e| e.to_string())?;
                    let mut reader = BufReader::new(&mut stream);
                    let head = read_head(&mut reader, 16384).map_err(|(_, e)| e)?;
                    assert_eq!(head.target, "/v1/rpc");
                    let mut body = vec![0; head.length];
                    reader.read_exact(&mut body).map_err(|e| e.to_string())?;
                    let request: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
                    let op = string(&request, "op");
                    let reply = match op {
                        "kv_snapshot" => {
                            pages += 1;
                            let page = work.rpc(op, &request["params"])?;
                            if page["next_cursor"].is_null() {
                                assert!(pages > 1, "near-cap record must use a later page");
                                if let Some(name) = overlap.filter(|_| inventories == 0) {
                                    assert_eq!(set(name)?["custom_host_name"], json!(name));
                                }
                            }
                            json!({"ok":true,"result":page})
                        }
                        "agent_inventory" => match overlap {
                            Some(_) => json!({"ok":true,"result":work.rpc(op, &request["params"])?}),
                            None => json!({"ok":false,"error":"INVALID_INPUT: Unknown hub RPC op: agent_inventory"}),
                        },
                        "device_set_host_name" if pages == 0 && overlap.is_none() => {
                            json!({"ok":true,"result":work.rpc(op, &request["params"])?})
                        }
                        _ => panic!("Unexpected RPC: {op}"),
                    };
                    let reply = reply.to_string();
                    assert!(reply.len() <= 2 * 1024 * 1024);
                    write_json(&mut stream, 200, reply.as_bytes()).map_err(|e| e.to_string())?;
                    if op == "agent_inventory" {
                        pages = 0;
                        inventories += 1;
                        if inventories > followups.len() {
                            return Ok(());
                        }
                    }
                }
            });
            if overlap.is_none() {
                // A previous rename receipt is not evidence that this Hub
                // supports a naming inventory on the current request.
                relay.set_device_host_name("desk", &json!(studio))?;
                set(None)?;
            }
            let find = |query: &str| {
                super::mcp::ToolCall::Find {
                    args: json!({"hub":"work","query":query,"limit":50}),
                    harness: None,
                    candidate_hubs: vec!["work".into()],
                    mine: false,
                }
                .execute(&f.service.access)
            };
            let result = find(query)?;
            let cached = relay.cached_directory();
            let settled = followups
                .iter()
                .map(|text| find(text))
                .collect::<Result<Vec<_>, _>>()?;
            server.join().unwrap()?;
            Ok::<_, String>((result, cached, settled))
        })?;
        for (id, expected) in [
            (&ordinary, initial.map_or("OldDesk", String::as_str)),
            (&large, "ReportedDesk"),
        ] {
            let wire = cached.iter().find(|row| row["listener_id"] == *id).unwrap();
            assert_eq!(wire["host_name"], expected, "pre-write snapshot for {id}");
        }
        for (text, response) in
            std::iter::once((query, result)).chain(followups.iter().copied().zip(settled))
        {
            assert_eq!(response["warnings"], json!([]));
            let rows = response["listeners"].as_array().unwrap();
            if text == "host:OldDesk" {
                assert!(rows.is_empty(), "{text}: {rows:?}");
                continue;
            }
            for (id, wire_name) in [
                (&ordinary, "OldDesk"),
                (&large, "ReportedDesk"),
                (&human, "ReportedDesk"),
            ] {
                let effective = if overlap.is_some() {
                    effective
                } else {
                    wire_name
                };
                let row = rows
                    .iter()
                    .find(|row| row["listener_id"] == *id)
                    .unwrap_or_else(|| panic!("{id} did not match {text}: {rows:?}"));
                let channel = format!("desk:{}", string(row, "harness"));
                let attachment = row["attachments"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|route| route["channel_id"] == channel)
                    .unwrap();
                assert_eq!(attachment["host_name"], effective);
                assert_eq!(attachment["display_name"], effective);
                if id != &human {
                    assert_eq!(row["host_name"], effective);
                    assert_eq!(row["custom_host_name"], json!(overlap.flatten()));
                }
            }
        }
    }
    for (id, original) in originals
        .into_iter()
        .chain([(&ordinary, ordinary_original)])
    {
        let current = work.rpc("kv_get", &json!({"key":id}))?;
        assert_eq!(current["value_b64"], original["value_b64"]);
        assert_eq!(current["revision"], original["revision"]);
    }
    Ok(())
}

#[test]
fn reconnect_refreshes_mcp_before_the_health_ttl_without_replacing_the_slot() -> Result<(), String>
{
    use crate::core::http_boundary::{accept_test_client, read_head, write_json};
    use std::io::{BufReader, Write};

    let mut f = Fixture::new()?;
    let legacy = Arc::new(TcpListener::bind("127.0.0.1:0").unwrap());
    let address = legacy.local_addr().unwrap();
    f.service.mutate_config(|raw| {
        raw["hubs"]["personal"] = json!({"url":format!("http://{address}")});
        Ok(())
    })?;
    f.service.reload_slots()?;
    let slot = f.service.slot("personal")?.clone();
    // Keep the established stream open until the old capability has reached Settings.
    let mut events = None;
    let mut probed = false;
    while events.is_none() || !probed {
        let mut stream = accept_test_client(&legacy)?;
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let request = read_head(&mut BufReader::new(&stream), 16384).map_err(|(_, e)| e)?;
        match request.target.as_str() {
            "/health" => {
                write_json(
                    &mut stream,
                    200,
                    br#"{"ok":true,"auth_mode":"none","mcp_enabled":false}"#,
                )
                .unwrap();
                probed = true;
            }
            "/v1/events" => {
                stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n").unwrap();
                events = Some(stream);
            }
            "/v1/rpc" => {
                let _ = write_json(&mut stream, 503, b"{}");
            }
            path => panic!("unexpected request: {path}"),
        }
    }
    let row = |service: &DaemonService| {
        service.settings()["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "personal")
            .unwrap()
            .clone()
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        f.service.poll()?;
        if row(&f.service)["mcp_enabled"] == false && slot.capabilities()["sse_live"] == true {
            break;
        }
        assert!(Instant::now() < deadline, "missing legacy observation");
        thread::sleep(Duration::from_millis(10));
    }
    let health_revision = |service: &DaemonService| -> Result<Value, String> {
        let revision = service.ui_revision(Some("personal"))?;
        let hub = revision["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|hub| hub[0] == "personal")
            .unwrap();
        Ok(hub.as_array().unwrap().last().unwrap().clone())
    };
    assert_eq!(health_revision(&f.service)?, json!([false, null]));
    let reconnect = slot.reconnect_revision();
    let event_revision = slot.event_revision();
    let mut established = events.expect("established SSE stream");
    established
        .write_all(b"data: {\"op\":\"directory_changed\"}\n\n")
        .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(2);
    while slot.event_revision() == event_revision {
        assert!(
            Instant::now() < deadline,
            "the active SSE reader missed the hint"
        );
        thread::sleep(Duration::from_millis(10));
    }
    f.service.poll()?;
    assert_eq!(slot.reconnect_revision(), reconnect);
    assert_eq!(slot.capabilities()["sse_live"], true);
    assert_eq!(health_revision(&f.service)?, json!([false, null]));

    // Reconnect the client without releasing the listening socket. The upgraded
    // health response is deliberately unavailable until after the hint is observed.
    established
        .shutdown(std::net::Shutdown::Both)
        .map_err(|e| e.to_string())?;
    let mut upgraded = HubAuth::new("none", None, None, None)?;
    upgraded.set_mcp_config(Some("https://hub.example.com/team"), None)?;
    let _server =
        PreparedHubServer::from_listener(legacy, Arc::new(upgraded))?.start(&f._work_engine);
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        f.service.poll()?;
        let hub = row(&f.service);
        if hub["mcp_enabled"] == true {
            assert_eq!(hub["mcp_url"], "https://hub.example.com/team/mcp");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "reconnect did not refresh Settings: {hub}"
        );
        thread::sleep(Duration::from_millis(20));
    }
    assert!(slot.reconnect_revision() > reconnect);
    assert!(Arc::ptr_eq(
        &slot.closed,
        &f.service.slot("personal")?.closed
    ));
    // A transport-only revision bump happens before the asynchronous probe lands.
    assert_eq!(
        health_revision(&f.service)?,
        json!([true, "https://hub.example.com/team/mcp"])
    );
    Ok(())
}

#[test]
fn surfaces_are_projected_in_app_settings_and_harnesses() -> Result<(), String> {
    let mut f = Fixture::new()?;
    let check = |service: &DaemonService, status| -> Result<(), String> {
        let snapshot = service.snapshot_from(&service.hub_samples(false), false)?;
        for (list, app_settings) in [
            (&snapshot["settings"]["apps"], true),
            (&snapshot["harnesses"], false),
        ] {
            let rows = list.as_array().unwrap();
            let agent = rows.iter().find(|row| row["id"] == "agent").unwrap();
            let disabled = rows.iter().find(|row| row["id"] == "disabled").unwrap();
            assert_eq!(agent["surfaces"], "CLI and desktop");
            assert_eq!(disabled.get("surfaces"), Some(&Value::Null));
            if app_settings {
                assert_eq!(agent["status"], status);
                assert_eq!(disabled["status"], "not_configured");
            }
        }
        Ok(())
    };
    check(&f.service, "ready")?;
    fs::remove_file(f.service.config.state_dir.join("bin/cito-mcp")).map_err(|e| e.to_string())?;
    check(&f.service, "repair_needed")?;
    fs::write(f.root.join("inspect-error"), []).map_err(|e| e.to_string())?;
    f.service.invalidate_setup("agent");
    super::tests::settle_setup_inspections(&mut f.service);
    check(&f.service, "error")
}

#[test]
fn directory_scope_preserves_unconstrained_search_with_one_enabled_hub() -> Result<(), String> {
    let mut f = Fixture::new()?;
    f.service.mutate_config(|raw| {
        raw["hubs"]["work"]["enabled"] = json!(false);
        Ok(())
    })?;
    f.service.reload_slots()?;
    let ui = Arc::new(UiMailbox::default());
    f.service.companion.mailbox = Some(ui.clone());
    for (query, all) in [("alice", true), ("hub:local alice", false)] {
        f.service
            .action(&json!({"op":"query_directory","hub":"","query":query,"request_id":query}))?;
        let frames = ui
            .pending
            .lock()
            .unwrap()
            .drain(..)
            .map(|(_, bytes)| serde_json::from_slice::<Value>(&bytes).unwrap())
            .collect::<Vec<_>>();
        let scope = &frames
            .iter()
            .find(|frame| frame["op"] == "directory")
            .ok_or("Missing Directory receipt")?["effective_scope"];
        assert_eq!(scope["constraint"], "resolved");
        assert_eq!(scope["hubs"], json!(["local"]));
        assert_eq!(scope["all_hubs"].as_bool(), all.then_some(true));
    }
    Ok(())
}

#[test]
fn directory_resolver_membership_and_address_revision_follow_only_relevant_hubs(
) -> Result<(), String> {
    let mut f = Fixture::new()?;
    let s = &mut f.service;
    s.action(&json!({"op":"setup_set_default_hub","hub":"local"}))?;
    let ui = Arc::new(UiMailbox::default());
    s.companion.mailbox = Some(ui.clone());
    // Keep Alice's node online independently of this daemon's account switch.
    let work_slot = s.slot("work")?.clone();
    let peer_state = LocalState::open(&f.root.join("peer"))?;
    let joined = registration::register_endpoint(
        &peer_state,
        &work_slot,
        "peer",
        &json!({"about":"Membership review","scope":"workspace"}),
        &json!({"harness":"agent","session_id":"membership"}),
    )?;
    work_slot.directory()?;
    let id = string(&joined, "canonical_listener_id");
    let query = |s: &mut DaemonService, selector: &str| -> Result<Value, String> {
        s.action(&json!({"op":"query_directory","hub":selector,"query":"Membership review","request_id":selector}))?;
        ui.pending
            .lock()
            .map_err(|error| error.to_string())?
            .drain(..)
            .filter_map(|(_, bytes)| serde_json::from_slice::<Value>(&bytes).ok())
            .find(|frame| frame["request_id"] == selector)
            .ok_or("Missing Directory projection".into())
    };
    let revision = |s: &DaemonService| -> Result<Value, String> {
        Ok(s.snapshot()?["directory_revision"].clone())
    };
    let row = |frame: &Value| -> Result<Value, String> {
        frame["peers"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|row| row["listener_id"] == id)
            .cloned()
            .ok_or("Missing searched node".into())
    };
    let exact = query(s, "work")?;
    assert_eq!(
        exact["directory_membership"],
        json!({"exact":["work"],"folded":[]})
    );
    let folded = query(s, "WORK")?;
    assert_eq!(
        folded["directory_membership"],
        json!({"exact":[],"folded":["work"]})
    );
    assert_eq!(folded["effective_scope"]["hubs"], json!(["work"]));
    let first_row = row(&exact)?;
    assert_eq!(first_row["is_self_principal"], true);
    assert!(!first_row["scope_generation"].is_null());
    assert_eq!(
        crate::core::primitives::split_scoped_id(string(&first_row, "display_address"))
            .map(|(hub, _)| hub),
        Some("work")
    );
    let initial = revision(s)?;
    let other_engine = TestEngine(HubEngine::open(&f.root.join("other"))?);
    let other =
        other_engine.start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
    s.mutate_config(|raw| {
        raw["hubs"]["Work"] =
            json!({"url":format!("http://{}", other.address),"user":"bob","autoListen":false});
        Ok(())
    })?;
    s.reload_slots()?;
    if let Some(worker) = s
        .hub_workers
        .workers
        .remove(&("Work".into(), HubWorker::AutoHuman))
    {
        worker.join().map_err(|_| "Other Hub enrollment failed")?;
    }
    s.slot("Work")?.directory()?;
    let changed = revision(s)?;
    assert_ne!(initial["order"], changed["order"]);
    assert_eq!(initial["by_hub"]["work"], changed["by_hub"]["work"]);
    assert_eq!(initial["by_hub"]["local"], changed["by_hub"]["local"]);
    assert_eq!(
        row(&query(s, "work")?)?["scope_generation"],
        first_row["scope_generation"]
    );
    let ambiguous = query(s, "WORK")?;
    assert_eq!(
        ambiguous["directory_membership"],
        folded["directory_membership"]
    );
    assert_eq!(ambiguous["effective_scope"]["constraint"], "unknown");
    assert_eq!(ambiguous["effective_scope"]["searched_hubs"], json!([]));
    s.action(&json!({"op":"setup_set_default_hub","hub":"work"}))?;
    let addressed = revision(s)?;
    assert_ne!(addressed["by_hub"]["work"], changed["by_hub"]["work"]);
    assert_ne!(addressed["by_hub"]["local"], changed["by_hub"]["local"]);
    assert_eq!(addressed["by_hub"]["Work"], changed["by_hub"]["Work"]);
    let new_address = row(&query(s, "work")?)?;
    assert_eq!(
        crate::core::primitives::split_scoped_id(string(&new_address, "display_address")),
        None
    );
    assert_eq!(
        new_address["scope_generation"],
        first_row["scope_generation"]
    );
    s.mutate_config(|raw| {
        raw["hubs"]["Work"]["user"] = json!("carol");
        Ok(())
    })?;
    s.reload_slots()?;
    let other_account = revision(s)?;
    assert_ne!(other_account["by_hub"]["Work"], addressed["by_hub"]["Work"]);
    assert_eq!(other_account["by_hub"]["work"], addressed["by_hub"]["work"]);
    s.mutate_config(|raw| {
        raw["hubs"]["work"]["user"] = json!("dave");
        Ok(())
    })?;
    s.reload_slots()?;
    let current = row(&query(s, "work")?)?;
    assert_eq!(current["is_self_principal"], false);
    for key in ["can_stop", "can_pin", "can_rename"] {
        assert_eq!(current[key], false, "{key}");
    }
    assert!(current["scope_generation"].is_null());
    let changed_account = revision(s)?;
    assert_ne!(
        changed_account["by_hub"]["work"],
        other_account["by_hub"]["work"]
    );
    assert_eq!(
        changed_account["by_hub"]["local"],
        other_account["by_hub"]["local"]
    );
    // An explicit scoped search must recover when the conflicting member leaves.
    s.mutate_config(|raw| {
        raw["hubs"]["Work"]["enabled"] = json!(false);
        Ok(())
    })?;
    s.reload_slots()?;
    assert_eq!(
        query(s, "WORK")?["effective_scope"]["hubs"],
        json!(["work"])
    );
    Ok(())
}

#[test]
fn directory_revision_covers_same_count_replacements_and_permissions_in_scope() -> Result<(), String>
{
    let mut f = Fixture::new()?;
    let slot = f.service.slot("work")?.clone();
    let state = LocalState::open(&f.root.join("peer"))?;
    let enroll = |id| {
        registration::register_endpoint(
            &state,
            &slot,
            "peer",
            &json!({"about":"Receiver"}),
            &json!({"harness":"agent","session_id":id,"title":"Review"}),
        )
    };
    let first = enroll("first")?;
    slot.directory()?;
    let revision = |service: &DaemonService| {
        Ok::<_, String>(service.snapshot()?["directory_revision"].clone())
    };
    let original = revision(&f.service)?;
    let id = string(&first, "canonical_listener_id");
    let (mut heartbeat, rev) = slot.kv_get(id)?.ok_or("Missing peer")?;
    heartbeat["channels"]["peer:agent"]["updated_at_ms"] = json!(slot.server_now() + 1000);
    slot.kv_save(id, &heartbeat, Some(rev))?;
    let renewed = slot.kv_get(id)?.ok_or("Missing renewed peer")?.0;
    let result = f
        .service
        .action(&json!({"op":"query_directory","hub":"work","query":"Review"}))?;
    assert_eq!(result["matched_count"], 1);
    assert_eq!(
        revision(&f.service)?,
        original,
        "Find must not invalidate itself after observing a renewal"
    );
    let cached = slot
        .cached_directory()
        .into_iter()
        .find(|row| row["listener_id"] == id)
        .unwrap();
    assert_eq!(
        cached["channels"]["peer:agent"]["updated_at_ms"],
        renewed["channels"]["peer:agent"]["updated_at_ms"]
    );
    assert_ne!(
        cached["directory_kv_revision"], rev,
        "Keep the actual CAS fence"
    );
    slot.rpc("kv_delete", &json!({"key":id}))?;
    let second = enroll("second")?;
    let before = slot.cached_directory().len();
    let id = string(&second, "canonical_listener_id");
    slot.directory()?;
    assert_eq!(before, slot.cached_directory().len());
    let swapped = revision(&f.service)?;
    assert_ne!(swapped["by_hub"]["work"], original["by_hub"]["work"]);
    assert_eq!(swapped["by_hub"]["local"], original["by_hub"]["local"]);
    let (mut record, rev) = slot.kv_get(id)?.ok_or("Missing peer")?;
    record["title"] = json!("Renamed");
    slot.kv_save(id, &record, Some(rev))?;
    slot.directory()?;
    let renamed = revision(&f.service)?;
    assert_ne!(renamed["by_hub"]["work"], swapped["by_hub"]["work"]);
    let (mut record, rev) = slot.kv_get(id)?.ok_or("Missing peer")?;
    record["scope"] = json!(if record["scope"] == "workspace" {
        "self"
    } else {
        "workspace"
    });
    record["scope_explicit"] = json!(true);
    slot.kv_save(id, &record, Some(rev))?;
    slot.directory()?;
    let scope_changed = revision(&f.service)?;
    assert_ne!(scope_changed["by_hub"]["work"], renamed["by_hub"]["work"]);
    assert_eq!(scope_changed["by_hub"]["local"], renamed["by_hub"]["local"]);
    Ok(())
}

#[test]
fn agent_heartbeat_syncs_metadata_at_renewal_and_does_not_clobber_a_cas_winner(
) -> Result<(), String> {
    let f = Fixture::new()?;
    let s = &f.service;
    let slot = s.slot("local")?;
    let caller = json!({"harness":"agent","session_id":"initial","cwd":"/src/old","repo":"acme/old","branch":"main","title_is_fallback":true});
    let registered = s.listen("local", &json!({"about":"Original"}), &caller)?;
    let id = string(&registered, "canonical_listener_id");
    let channel = format!("{}:agent", s.host_id);
    let row = || s.state.listener("local", id).map(|row| row.unwrap());
    let remote = || slot.kv_get(id).map(|row| row.unwrap());
    let hub = crate::core::database::Database::open(&s.config.state_dir.join("hub.sqlite"))?;
    let age_lease = || {
        let (mut value, _) = remote()?;
        value["channels"][&channel]["updated_at_ms"] =
            json!(slot.server_now().saturating_sub(21_000));
        // The Hub stamps every changed active channel on write. Backdate the
        // fixture's stored lease to exercise the real clock without sleeping.
        hub.execute(
            "UPDATE hub_kv SET value=CAST(? AS BLOB) WHERE key=?",
            &[json!(value.to_string()), json!(id)],
        )?;
        Ok::<_, String>(())
    };
    let mut candidate = caller.clone();
    candidate["branch"] = json!("topic");
    candidate["repo"] = json!("acme/new");
    candidate["cwd"] = json!("/src/different-worktree");
    candidate["about"] = json!("New description");
    let run = |observation| {
        DaemonService::heartbeat_agent(&s.state, slot, &s.host_id, &channel, &row()?, observation)
    };
    assert!(run(|| panic!("A fresh lease must not sample metadata"))?);
    age_lease()?;
    // A second writer wins after the heartbeat reads its revision, but before it writes.
    let queued = row()?;
    assert!(DaemonService::heartbeat_agent(
        &s.state,
        slot,
        &s.host_id,
        &channel,
        &queued,
        || {
            let (mut value, revision) = remote().unwrap();
            value["tag"] = json!("concurrent");
            slot.kv_save(id, &value, Some(revision)).unwrap();
            Some(candidate.clone())
        }
    )?);
    assert_eq!(remote()?.0["tag"], "concurrent");
    assert_eq!(remote()?.0["branch"], "main");
    assert_eq!(row()?["branch"], "main");
    assert!(DaemonService::heartbeat_agent(
        &s.state,
        slot,
        &s.host_id,
        &channel,
        &queued,
        || Some(candidate.clone())
    )?);
    for value in [remote()?.0, row()?] {
        assert_eq!(value["title"], "new");
        for key in ["repo", "branch", "cwd", "about"] {
            assert_eq!(value[key], candidate[key]);
        }
    }
    // Hub-authored custom names need not exist in the session-level title table.
    let (mut named, revision) = remote()?;
    named["title"] = json!("Keep this title");
    named["custom_title"] = json!(true);
    slot.kv_save(id, &named, Some(revision))?;
    let joined = s.listen("local", &json!({"about":"New description"}), &candidate)?;
    assert_eq!(joined["title"], "Keep this title");
    assert_eq!(s.state.custom_title("agent", "initial")?, None);
    age_lease()?;
    candidate["repo"] = json!("acme/another");
    candidate["branch"] = json!("topic-2");
    assert!(DaemonService::heartbeat_agent(
        &s.state,
        slot,
        &s.host_id,
        &channel,
        &row()?,
        || Some(candidate.clone())
    )?);
    for value in [remote()?.0, row()?] {
        assert_eq!(value["title"], "Keep this title");
        assert_eq!(value["branch"], "topic-2");
        assert_eq!(value["repo"], "acme/another");
    }
    Ok(())
}

#[test]
fn disabled_profile_generations_fence_queued_edits_and_reverts() -> Result<(), String> {
    let mut f = Fixture::new()?;
    let s = &mut f.service;
    let profile = |s: &DaemonService| {
        s.settings()["hubs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == "work")
            .unwrap()
            .clone()
    };
    let enabled = profile(s);
    assert_eq!(enabled["saved_url"], enabled["url"]);
    s.action(&json!({"op":"setup_toggle_hub","hub":"work","enabled":false,"expected_profile_generation":enabled["profile_generation"]}))?;
    let disabled = profile(s);
    assert!(disabled["profile_generation"].is_string());
    assert_ne!(
        disabled["profile_generation"],
        enabled["profile_generation"]
    );
    for trust in [Some("trusted"), None] {
        s.mutate_config(|raw| {
            let work = raw["hubs"]["work"].as_object_mut().unwrap();
            if let Some(trust) = trust {
                work.insert("trust".into(), json!(trust));
            } else {
                work.remove("trust");
            }
            Ok(())
        })?;
        s.reload_slots()?;
    }
    let before = s.raw_config()?;
    for op in [
        "setup_toggle_hub",
        "hub_action",
        "setup_set_default_hub",
        "setup_reorder_hub",
        "setup_remove_hub",
    ] {
        let edit = json!({"op":op,"hub":"work","enabled":true,"action":"reconnect","direction":"up","expected_profile_generation":disabled["profile_generation"]});
        let error = s.action(&edit).unwrap_err();
        assert!(error.starts_with("STALE_GENERATION:"), "{op}: {error}");
        assert_eq!(s.raw_config()?, before);
    }
    Ok(())
}

#[test]
fn directory_captured_scope_and_rename_fence_replacement_before_writes() -> Result<(), String> {
    let mut f = Fixture::new()?;
    let s = &mut f.service;
    let call = json!({"op":"listen_session","hub":"local","harness":"agent","session_id":"initial","title":"Before"});
    let enrolled = s.action(&call)?;
    let id = string(&enrolled, "canonical_listener_id");
    let query = json!({"op":"query_directory","hub":"local","query":"Before"});
    let peers = s.action(&query)?;
    let peer = peers["peers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["listener_id"] == id)
        .unwrap();
    assert!(peer["scope_generation"].is_string());
    assert!(peer["local_binding"].is_object());
    let slot = s.slot("local")?.clone();
    let authority = s.hub_authority(&slot);
    let scope = json!({"op":"set_scope","hub":"local","listener_id":id,"scope":"workspace","expected_scope_generation":peer["scope_generation"],"expected_authority":authority,"expected_binding":peer["local_binding"]});
    let rename = json!({"op":"rename_session","hub":"local","listener_id":id,"title":"New title","session_id":"initial","harness":"agent","expected_authority":authority,"expected_binding":peer["local_binding"]});
    let channel = format!("{}:agent", s.host_id);
    let (mut record, revision) = slot.kv_get(id)?.unwrap();
    // Force a real renewal without sleeping until the scheduled boundary.
    record["channels"][&channel]["updated_at_ms"] = json!(slot.server_now() - 21_000);
    let db = crate::core::database::Database::open(&s.config.state_dir.join("hub.sqlite"))?;
    db.execute(
        "UPDATE hub_kv SET value=CAST(? AS BLOB) WHERE key=?",
        &[json!(record.to_string()), json!(id)],
    )?;
    let local = s
        .state
        .listener("local", id)?
        .ok_or("Missing local listener")?;
    assert!(DaemonService::heartbeat_agent(
        &s.state,
        &slot,
        &s.host_id,
        &channel,
        &local,
        || None
    )?);
    assert!(slot.kv_get(id)?.ok_or("Missing renewed registration")?.1 > revision);
    let reread = s.action(&query)?;
    assert_eq!(
        reread["peers"][0]["scope_generation"],
        peer["scope_generation"]
    );
    assert_eq!(s.action(&scope)?["committed"], true);
    assert_eq!(
        slot.kv_get(id)?.ok_or("Missing scoped registration")?.0["scope"],
        "workspace"
    );
    assert!(s
        .action(&scope)
        .unwrap_err()
        .starts_with("STALE_GENERATION:"));
    assert_eq!(
        s.action(&rename)?["settlement"]["execution_status"],
        "committed"
    );
    assert_eq!(
        s.state.listener("local", id)?.unwrap()["title"],
        "New title"
    );
    assert_eq!(
        s.state.custom_title("agent", "initial")?.as_deref(),
        Some("Before")
    );
    s.retire_id("local", id, "hard_exit")?;
    s.action(&call)?;
    let title = s.state.custom_title("agent", "initial")?;
    assert!(s
        .action(&rename)
        .unwrap_err()
        .starts_with("STALE_GENERATION:"));
    assert_eq!(s.state.custom_title("agent", "initial")?, title);
    Ok(())
}

#[test]
fn reviewed_directory_controls_target_one_attachment_and_rename_the_hub_node() -> Result<(), String>
{
    let mut f = Fixture::new()?;
    f.service.shutdown();
    let service = Arc::new(Mutex::new(DaemonService::open(
        &f.service.config,
        &f.service.plugins,
    )?));
    let ui = Arc::new(UiMailbox::default());
    let (host, generation) = {
        let mut s = service.lock().unwrap();
        s.set_ui(ui.clone());
        (s.host_id.clone(), s.companion.generation)
    };
    // Exercise worker admission through legacy dispatch, which does not pass
    // through the companion pipe's stricter ingress validation.
    let run = |action: &Value| http_actions::dispatch_action(&service, action, None);
    let result = (|| {
        let device_state = LocalState::open(&f.root.join("device"))?;
        let caller = json!({"harness":"agent","session_id":"reviewed","title":"Review"});
        for hub in ["local", "work"] {
            let slot = service.lock().unwrap().slot(hub)?.clone();
            // Separate durable devices enroll through the real registration path.
            // The second enrollment makes the summary host differ from This Mac.
            let current =
                service
                    .lock()
                    .unwrap()
                    .listen(hub, &json!({"about":"Shared review"}), &caller)?;
            let remote = registration::register_endpoint(
                &device_state,
                &slot,
                "desk",
                &json!({"about":"Shared review"}),
                &caller,
            )?;
            let id = string(&current, "canonical_listener_id");
            assert_eq!(remote["canonical_listener_id"], id);
            let channel = format!("{host}:agent");
            let detach = json!({"op":"set_human_device","hub":hub,"attach":false});
            {
                let mut s = service.lock().unwrap();
                s.action(&detach)?;
                assert!(
                    registration::local_node(&s.state, &slot, "human", "default")?
                        .is_none_or(|row| row["status"] != "ACTIVE")
                );
                s.reconcile_management_locked(&slot)?;
            }
            let review = |peer: &Value, device: &str| -> Value {
                peer["attachments"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|route| route["host_id"] == device)
                    .and_then(|row| row.get("control_review"))
                    .cloned()
                    .unwrap_or_default()
            };
            let authority = service.lock().unwrap().hub_authority(&slot);
            let action = |verb: &str, device: Option<&str>, stamp: Value, request: Value| {
                let mut command = json!({"kind":"node","listener_id":id,"action":verb});
                if let Some(device) = device {
                    command["device"] = json!(device);
                }
                if verb == "rename" {
                    command["title"] = json!("Hub title");
                }
                json!({"op":"control","hub":hub,"request_id":request,"expected_authority":authority,
                   "expected_node_control":stamp,"command":command})
            };
            let parsed_receipt = |id: &Value| -> Result<Value, String> {
                ui.pending
                    .lock()
                    .map_err(|error| error.to_string())?
                    .drain(..)
                    .filter_map(|(_, bytes)| serde_json::from_slice::<Value>(&bytes).ok())
                    .find(|frame| frame["request_id"] == *id)
                    .ok_or_else(|| format!("Missing parsed receipt for {id}"))
            };
            let peer = || -> Result<Value, String> {
                let request = json!("review-page");
                http_actions::dispatch_action(
                    &service,
                    &json!({"op":"query_directory","hub":hub,"query":"Shared review","request_id":request}),
                    Some(generation),
                )?;
                let worker = service.lock().unwrap().companion.directory_worker.take();
                if let Some(worker) = worker {
                    worker.join().map_err(|_| "Directory worker failed")?;
                }
                let page = parsed_receipt(&request)?;
                assert_eq!(page["op"], "directory");
                assert_eq!(page["hub"], hub);
                assert_eq!(page["query"], "Shared review");
                page["peers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|row| row["listener_id"] == id)
                    .cloned()
                    .ok_or("Missing Directory peer".into())
            };
            let directory = peer()?;
            assert_eq!(directory["host_id"], "desk");
            assert!(directory["local_binding"].is_object());
            assert_eq!(directory["attachments"].as_array().unwrap().len(), 2);
            assert_eq!(directory["can_rename"], true);
            let desk = review(&directory, "desk");
            let local = review(&directory, &host);
            assert_eq!(desk["host_id"], "desk");
            assert_eq!(local["host_id"], host);
            assert_ne!(desk["stamp"], local["stamp"]);
            let snapshot = service.lock().unwrap().snapshot()?;
            let fleet = snapshot["fleet"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["hub"] == hub && row["host_id"] == host && row["listener_id"] == id)
                .ok_or("Missing Fleet attachment")?;
            assert_eq!(fleet["attachments"][0]["control_review"], local);
            let before = slot.kv_get(id)?.ok_or("Missing shared node")?.0;
            for (device, stamp, request, error) in [
                (None, desk.clone(), "ambiguous", "INVALID_INPUT:"),
                (
                    Some(host.as_str()),
                    desk.clone(),
                    "wrong-host",
                    "STALE_GENERATION:",
                ),
                (
                    Some("desk"),
                    Value::Null,
                    "missing-review",
                    "INVALID_INPUT:",
                ),
            ] {
                let edit = action("stop", device, stamp, json!(request));
                assert!(run(&edit).unwrap_err().starts_with(error));
                assert_eq!(parsed_receipt(&json!(request))?["ok"], false);
                assert_eq!(slot.kv_get(id)?.ok_or("Missing unchanged node")?.0, before);
            }
            // Cannot transplant the stamp by overwriting the public host field.
            let mut forged = desk.clone();
            forged["host_id"] = json!(host);
            let edit = action("stop", Some(&host), forged, json!("forged-host"));
            assert!(run(&edit)
                .unwrap_err()
                .starts_with("CONTROL_REVISION_CONFLICT:"));
            assert_eq!(parsed_receipt(&json!("forged-host"))?["committed"], false);
            let mut unpin = action("unpin", Some("desk"), desk.clone(), json!(9));
            unpin["idempotency_key"] = json!("unpin-desk");
            assert_eq!(run(&unpin)?["committed"], true);
            let receipt = parsed_receipt(&json!(9))?;
            assert_eq!(receipt["receipt_authority"], authority);
            assert_eq!(
                receipt["target"],
                json!({"hub":hub,"kind":"node","listener_id":id,"device":"desk","action":"unpin"})
            );
            assert_eq!(receipt["settlement"]["execution_status"], "committed");
            let node = slot.kv_get(id)?.ok_or("Missing unpinned node")?.0;
            assert_eq!(node["channels"]["desk:agent"]["listen_mode"], "auto");
            assert_eq!(node["channels"][&channel], before["channels"][&channel]);
            unpin["request_id"] = json!("reconcile-unpin");
            assert_eq!(run(&unpin)?["settlement"], receipt["settlement"]);
            assert_eq!(
                parsed_receipt(&json!("reconcile-unpin"))?["settlement"],
                receipt["settlement"]
            );
            assert_eq!(slot.kv_get(id)?.ok_or("Missing reconciled node")?.0, node);
            let fresh = peer()?;
            assert_eq!(review(&fresh, &host), local);
            assert_eq!(fresh["rename_review"], directory["rename_review"]);
            let pin = action("pin", Some("desk"), review(&fresh, "desk"), json!("9"));
            assert_eq!(run(&pin)?["committed"], true);
            assert_eq!(parsed_receipt(&json!("9"))?["request_id"], "9");
            assert!(run(&action("stop", Some("desk"), desk, json!("old-mode")))
                .unwrap_err()
                .starts_with("CONTROL_REVISION_CONFLICT:")); // Unpin then Pin still changed the control epoch.
            let old = peer()?;
            // Replace only the desk's owner while keeping the Node and sibling generation.
            let binding = device_state
                .listener(hub, id)?
                .ok_or("Missing desk binding")?;
            device_state.fence_listener_for(&binding, "fenced_before_dispatch")?;
            registration::register_endpoint(
                &device_state,
                &slot,
                "desk",
                &json!({"about":"Shared review"}),
                &caller,
            )?;
            assert!(run(&action(
                "stop",
                Some("desk"),
                review(&old, "desk"),
                json!("old-owner")
            ))
            .unwrap_err()
            .starts_with("CONTROL_REVISION_CONFLICT:"));
            let fresh = peer()?;
            let rename = action(
                "rename",
                None,
                fresh["rename_review"].clone(),
                json!("rename"),
            );
            assert_eq!(run(&rename)?["committed"], true);
            assert_eq!(
                parsed_receipt(&json!("rename"))?["target"]["device"],
                Value::Null
            );
            assert_eq!(
                slot.kv_get(id)?.ok_or("Missing renamed node")?.0["title"],
                "Hub title"
            );
            assert!(run(&rename)
                .unwrap_err()
                .starts_with("CONTROL_REVISION_CONFLICT:"));
            let fresh = peer()?;
            let sibling =
                slot.kv_get(id)?.ok_or("Missing sibling")?.0["channels"]["desk:agent"].clone();
            assert_eq!(
                run(&action(
                    "stop",
                    Some(&host),
                    review(&fresh, &host),
                    json!("stop-local")
                ))?["committed"],
                true
            );
            assert_eq!(
                parsed_receipt(&json!("stop-local"))?["settlement"]["execution_status"],
                "committed"
            );
            let node = slot.kv_get(id)?.ok_or("Missing surviving node")?.0;
            assert_eq!(node["channels"][&channel]["state"], "UNLISTENED");
            assert_eq!(node["channels"]["desk:agent"], sibling);
            assert_eq!(
                service
                    .lock()
                    .unwrap()
                    .state
                    .listener(hub, id)?
                    .ok_or("Missing retired binding")?["status"],
                "UNLISTENED"
            );
            let detached = peer()?;
            assert!(detached["local_binding"].is_null());
            let stop = action(
                "stop",
                Some("desk"),
                review(&detached, "desk"),
                json!("stop-remote"),
            );
            assert_eq!(run(&stop)?["committed"], true);
            assert_eq!(
                parsed_receipt(&json!("stop-remote"))?["target"]["device"],
                "desk"
            );
            assert_eq!(
                slot.kv_get(id)?.ok_or("Missing stopped node")?.0["channels"]["desk:agent"]
                    ["state"],
                "UNLISTENED"
            );
        }
        // Drive the real NDJSON reader, dispatcher and writer with a headless
        // companion. Unlike direct dispatch, missing reviews must fail here.
        let (slot, id) = {
            let s = service.lock().unwrap();
            let listener = s.listen(
                "local",
                &json!({"about":"Pipe review"}),
                &json!({"harness":"agent","session_id":"stdio"}),
            )?;
            (
                s.slot("local")?.clone(),
                string(&listener, "canonical_listener_id").to_owned(),
            )
        };
        let script = f.root.join("review-ui");
        let trace = f.root.join("review-receipt.json");
        fs::write(&script, r#"#!/usr/bin/python3
import json, pathlib, signal, sys
signal.alarm(8)
assert sys.argv[1:] == ['--daemon-stdio']
frames = (json.loads(line) for line in sys.stdin)

def receive(predicate):
    return next(frame for frame in frames if predicate(frame))

def send(action):
    print(json.dumps(action), flush=True)

state = receive(lambda frame: frame['op'] == 'state' and 'hubs' in frame)
authority = next(row['action_authority'] for row in state['hubs'] if row['name'] == 'local')

def find(request):
    send(dict(op='query_directory', hub='local', query='Pipe review', request_id=request))
    page = receive(lambda frame: type(frame.get('request_id')) is type(request)
                   and frame['request_id'] == request)
    assert (page['op'], page['hub'], page['query']) == ('directory', 'local', 'Pipe review'), page
    peer, = page['peers']
    attachment, = peer['attachments']
    assert attachment['is_local'] and attachment['listen_mode'] == 'manual', attachment
    return peer['listener_id'], attachment['control_review']

listener, review = find('review-initial')
base = dict(op='control', hub='local', expected_authority=authority,
            command=dict(kind='node', listener_id=listener, device=review['host_id'], action='unpin'))
for request, action in [(9, base), ('9', dict(base, expected_node_control=dict(review, stamp=123)))]:
    send(dict(action, request_id=request))
    ack = receive(lambda frame: frame.get('request_id') == request)
    assert ack['operation'] == 'control' and ack['committed'] is False and ack['ok'] is False, ack
    assert ack['target']['device'] == review['host_id'], ack
    assert ack['error'].startswith('INVALID_INPUT: Control requires a reviewed Hub and target'), ack
    assert find('verify-unchanged') == (listener, review)

send(dict(base, expected_node_control=review, request_id='pipe-commit'))
ack = receive(lambda frame: frame.get('request_id') == 'pipe-commit')
assert ack['committed'] is True and ack['receipt_authority'] == authority, ack
assert ack['settlement']['execution_status'] == 'committed', ack
pathlib.Path(__file__).with_name('review-receipt.json').write_text(json.dumps(ack['settlement']))
"#).map_err(|error| error.to_string())?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700))
            .map_err(|error| error.to_string())?;
        let mut child = ui_ipc::spawn_ui_binary(service.clone(), &script)
            .ok_or("Cannot start raw companion")?;
        let status = child.child.wait();
        child.reader.join().map_err(|_| "Companion reader failed")?;
        child.writer.join().map_err(|_| "Companion writer failed")?;
        assert!(status.map_err(|error| error.to_string())?.success());
        let settlement: Value =
            serde_json::from_slice(&fs::read(trace).map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?;
        assert_eq!(
            slot.kv_get(&id)?.ok_or("Missing pipe-controlled node")?.0["channels"]
                [format!("{host}:agent")]["listen_mode"],
            "auto"
        );
        assert_eq!(
            slot.attachment_control(&host, "agent", "stdio")?
                .ok_or("Missing pipe control revision")?["revision"],
            settlement["control_revision"]
        );
        Ok(())
    })();
    service.lock().unwrap().shutdown();
    result
}

#[test]
fn directory_local_controls_remain_bound_while_the_selected_hub_is_offline() -> Result<(), String> {
    let mut f = Fixture::new()?;
    let s = &mut f.service;
    let slot = s.slot("work")?.clone();
    let enrolled = s.action(
        &json!({"op":"listen_session","hub":"work","harness":"agent","session_id":"initial"}),
    )?;
    let id = string(&enrolled, "canonical_listener_id");
    f.work.shutdown();
    assert!(slot.directory().is_err());
    assert_ne!(slot.connection_status(), "connected");
    let fleet = s.snapshot()?["fleet"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["hub"] == "work" && row["listener_id"] == id)
        .cloned()
        .ok_or("Missing local attachment")?;
    assert_eq!(fleet["can_pin"], true);
    assert_eq!(fleet["can_stop"], true);
    assert!(fleet["attachments"][0]["control_review"].is_null());
    let mut mode = json!({"op":"set_listen_mode","hub":"work","listener_id":id,"host_id":"wrong-device",
        "listen_mode":"auto","expected_authority":s.hub_authority(&slot),"expected_binding":fleet["local_binding"]});
    let local = |s: &DaemonService| {
        s.state
            .listener("work", id)?
            .ok_or("Missing local enrollment".to_owned())
    };
    assert!(s
        .action(&mode)
        .unwrap_err()
        .starts_with("STALE_GENERATION:"));
    assert_eq!(local(s)?["listen_mode"], "manual");
    mode["host_id"] = json!(s.host_id);
    assert_eq!(s.action(&mode)?["committed"], true);
    assert_eq!(local(s)?["listen_mode"], "auto");
    mode["listen_mode"] = json!("manual");
    assert_eq!(s.action(&mode)?["committed"], true);
    assert_eq!(local(s)?["listen_mode"], "manual");
    let stop = json!({"op":"unlisten_session","hub":"work","listener_id":id,"host_id":s.host_id,
        "harness":"agent","session_id":"initial","expected_authority":mode["expected_authority"],
        "expected_binding":fleet["local_binding"]});
    s.action(&stop)?;
    assert_eq!(local(s)?["status"], "UNLISTENED");
    Ok(())
}

#[test]
fn first_subscription_catches_up_and_poll_management_survives_inventory_failures(
) -> Result<(), String> {
    use crate::core::http_boundary::{read_head, write_json, DeadlineStream};
    use std::io::{BufReader, Read, Write};
    use std::sync::mpsc;

    let mut f = Fixture::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let url = format!("http://{}", listener.local_addr().unwrap());
    let engine = TestEngine(HubEngine::open(&f.root.join("personal"))?);
    let hosted = engine.start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
    let backend = HubClient::new(
        "personal".into(),
        json!({"url":format!("http://{}", hosted.address)}),
        "alice",
        None,
    );
    let hub = "personal";
    let failed_snapshot = AtomicBool::new(false);
    let failed_device = AtomicBool::new(false);
    let faults = AtomicBool::new(false);
    thread::scope(|scope| -> Result<(), String> {
        let (stop, stopped) = mpsc::channel::<()>();
        let (stream, subscription) = mpsc::channel();
        let producer = &backend;
        let faults = &faults;
        let failed_snapshot = &failed_snapshot;
        let failed_device = &failed_device;
        let server = scope.spawn(move || -> Result<(), String> {
            while matches!(stopped.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                let (mut peer, _) = match listener.accept() {
                    Ok(socket) => socket,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    Err(error) => return Err(error.to_string()),
                };
                peer.set_nonblocking(false).map_err(|e| e.to_string())?;
                let mut wire = DeadlineStream { stream: &peer, until: Instant::now() + Duration::from_secs(2) };
                let mut reader = BufReader::new(&mut wire);
                let Ok(head) = read_head(&mut reader, 16_384) else { continue; };
                let (status, body) = match head.target.as_str() {
                    "/v1/events" => {
                        let _ = stream.send(peer);
                        continue;
                    }
                    "/health" => (200, json!({"ok":true,"auth_mode":"none"})),
                    "/v1/rpc" => {
                        let mut body = vec![0; head.length];
                        if reader.read_exact(&mut body).is_err() { continue; }
                        let req: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
                        let op = string(&req, "op");
                        let params = &req["params"];
                        let fail = faults.load(Ordering::Acquire) && match op {
                            "kv_snapshot" => { failed_snapshot.store(true, Ordering::Release); true }
                            "device_control_get" if params["host_id"] == "bad" => { failed_device.store(true, Ordering::Release); true }
                            _ => false,
                        };
                        if fail {
                            (503, json!({"ok":false,"error":{"code":"UNAVAILABLE","message":"Fixture outage"}}))
                        } else {
                            match producer.rpc(op, params) {
                                Ok(result) => (200, json!({"ok":true,"result":result})),
                                Err(error) => {
                                    let (code, message) = crate::core::http_boundary::coded_error(&error);
                                    (400, json!({"ok":false,"error":{"code":code,"message":message.trim_start()}}))
                                }
                            }
                        }
                    }
                    _ => (404, json!({})),
                };
                peer.set_write_timeout(Some(Duration::from_secs(2)))
                    .map_err(|e| e.to_string())?;
                let _ = write_json(&mut peer, status, body.to_string().as_bytes());
            }
            Ok(())
        });
        let s = &mut f.service;
        s.mutate_config(|raw| {
            raw["hubs"][hub] = json!({"url":url,"autoListen":false});
            Ok(())
        })?;
        s.reload_slots()?;
        let slot = s.slot(hub)?.clone();
        let mut events = subscription
            .recv_timeout(Duration::from_secs(3))
            .map_err(|e| e.to_string())?;
        if let Some(worker) = s
            .hub_workers
            .workers
            .remove(&(hub.into(), HubWorker::AutoHuman))
        {
            worker.join().unwrap();
        }
        let poll = |s: &mut DaemonService| -> Result<(), String> {
            s.poll_current_slots()?;
            for kind in [HubWorker::Directory, HubWorker::Management] {
                if let Some(worker) = s.hub_workers.workers.remove(&(hub.into(), kind)) {
                    worker.join().unwrap();
                }
            }
            Ok(())
        };
        let register = |s: &mut DaemonService, sid| {
            s.listen(
                hub,
                &json!({"about":"Work"}),
                &json!({"harness":"agent","session_id":sid,"title":sid}),
            )
        };
        let target = register(s, "target")?;
        let requester = register(s, "requester")?;
        let detachable = register(s, "detach")?;
        poll(s)?;
        let human_id = listener_id(string(&slot.identity, "principal_id"), "human", "default");
        let has_peers = || {
            slot.cached_directory()
                .iter()
                .any(|row| row["channels"]["desk:human"].is_object())
        };
        assert!(!has_peers());
        for peer in ["bad", "desk"] {
            backend.human_request("human_device_attach", &json!({"node_id":human_id,"host_id":peer,"channel_id":format!("{peer}:human"),
                "host_name":peer,"owner_token":format!("{peer}-owner"),"binding_generation":1,"remote_management_v1":true,"auto_listen":false}))?;
        }
        let revision = slot.event_revision();
        // No event after the subscription: only the initial handshake can trigger catch-up.
        events
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n")
            .map_err(|e| e.to_string())?;
        slot.wait_for_event(revision, Instant::now() + Duration::from_secs(2));
        poll(s)?;
        assert!(has_peers(), "mutation before subscription was not fetched");

        faults.store(true, Ordering::Release);
        backend.rpc("management_policy", &json!({"policy":"ask"}))?;
        let requester = s
            .state
            .listener(hub, string(&requester, "canonical_listener_id"))?
            .ok_or("Missing requester")?;
        let pending = backend.rpc("node_control", &json!({"idempotency_key":"rename-request",
            "caller":{"kind":"native","listener_id":requester["listener_id"],"host_id":requester["host_id"],"owner_token":requester["owner_token"]},
            "command":{"kind":"node","listener_id":target["canonical_listener_id"],"action":"rename","title":"Reviewed title"}}))?;
        assert_eq!(pending["decision_status"], "pending");
        let detach_id = string(&detachable, "canonical_listener_id");
        let db = crate::core::database::Database::open(&f.root.join("personal/hub.sqlite"))?;
        db.execute("CREATE TRIGGER refuse_detach BEFORE UPDATE ON hub_kv WHEN json_extract(CAST(OLD.value AS TEXT),'$.session_id')='detach' BEGIN SELECT RAISE(ABORT,'Fixture outage'); END", &[])?;
        assert!(s
            .retire_id(hub, detach_id, "user")
            .unwrap_err()
            .starts_with("DETACH_PENDING:"));
        db.execute("DROP TRIGGER refuse_detach", &[])?;
        assert_eq!(
            backend
                .kv_get(detach_id)?
                .ok_or("Missing remote binding")?
                .0["state"],
            "ACTIVE"
        );
        s.action(&json!({"op":"set_auto_listen","hub":hub,"enabled":true}))?;
        let revision = slot.event_revision();
        events
            .write_all(b"data: {}\n\n")
            .map_err(|e| e.to_string())?;
        slot.wait_for_event(revision, Instant::now() + Duration::from_secs(2));
        poll(s)?;
        assert!(failed_snapshot.load(Ordering::Acquire));
        assert!(failed_device.load(Ordering::Acquire));
        let status = backend.rpc("device_control_get", &json!({"host_id":s.host_id}))?;
        assert_eq!(status["desired_auto_listen"], true);
        assert_eq!(status["desired_revision"], status["applied_revision"]);
        assert_eq!(
            backend
                .kv_get(detach_id)?
                .ok_or("Missing detached binding")?
                .0["state"],
            "UNLISTENED"
        );
        let snapshot = s.snapshot()?;
        assert!(snapshot["pending_approvals"]
            .as_array()
            .unwrap()
            .iter()
            .any(
                |row| row["settlement"]["approval_id"] == pending["approval_id"]
                    && row["hub"] == hub
            ));
        let management = slot.management.lock().unwrap();
        assert!(!management.devices.contains_key("bad"));
        assert!(management.devices.contains_key("desk"));
        drop(management);
        drop(stop);
        server.join().unwrap()
    })
}

#[test]
fn remote_approval_hints_project_without_changing_activity_or_unread() -> Result<(), String> {
    let mut f = Fixture::new()?;
    let s = &mut f.service;
    let slot = s.slot("work")?.clone();
    let enroll = |s: &mut DaemonService, session_id| {
        s.listen(
            "work",
            &json!({"about":"Approval fixture"}),
            &json!({"harness":"agent","session_id":session_id,"title":session_id}),
        )
    };
    let caller = enroll(s, "requester")?;
    let target = enroll(s, "target")?;
    let other = s.listen(
        "local",
        &json!({"about":"Other Hub"}),
        &json!({"harness":"agent","session_id":"target","title":"Other Hub title"}),
    )?;
    let caller = s
        .state
        .listener("work", string(&caller, "canonical_listener_id"))?
        .unwrap();
    s.action(&json!({"op":"management_policy","hub":"work","policy":"ask"}))?;
    let baseline = s.snapshot()?;
    let revision = slot.event_revision();
    let receipt = slot.rpc("node_control", &json!({"idempotency_key":"rename-target",
        "caller":{"kind":"native","listener_id":caller["listener_id"],"host_id":caller["host_id"],"owner_token":caller["owner_token"]},
        "command":{"kind":"node","listener_id":target["canonical_listener_id"],"action":"rename","title":"Approved title"}}))?;
    assert_eq!(receipt["decision_status"], "pending");
    let wait_for = |s: &mut DaemonService, bucket: &str| -> Result<Value, String> {
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            s.poll()?;
            let snapshot = s.snapshot()?;
            if snapshot[bucket].as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|row| row["settlement"]["approval_id"] == receipt["approval_id"])
            }) {
                assert_eq!(snapshot["unread_count"], baseline["unread_count"]);
                assert_eq!(snapshot["activity"], baseline["activity"]);
                assert_eq!(snapshot["activity_supports_sent"], true);
                assert_eq!(snapshot["activity_bulk"], baseline["activity_bulk"]);
                return Ok(snapshot);
            }
            if Instant::now() >= deadline {
                return Err(format!("Approval did not reach {bucket}: {snapshot}"));
            }
            thread::sleep(Duration::from_millis(15));
        }
    };
    slot.wait_for_event(revision, Instant::now() + Duration::from_secs(2));
    assert_ne!(slot.event_revision(), revision);
    let pending = wait_for(s, "pending_approvals")?;
    assert_eq!(pending["recent_approvals"], json!([]));
    let approval = &pending["pending_approvals"][0];
    assert_eq!(approval["hub"], "work");
    assert_eq!(approval["requester_listener_id"], caller["listener_id"]);
    assert_eq!(approval["requester_host_id"], caller["host_id"]);
    assert_eq!(approval["requester_title"], caller["title"]);
    assert!(approval["reason"].is_null());
    assert!(!pending["pending_approvals"]
        .to_string()
        .contains(string(&caller, "owner_token")));
    // Age only a copy of the captured Hub observation, not the live Hub decision.
    let mut elapsed = slot.clone();
    let mut cached = slot.management.lock().unwrap().clone();
    let deadline = slot.server_now().checked_sub(1).unwrap();
    Arc::make_mut(cached.approvals.as_mut().ok_or("No approval observation")?)[0]["settlement"]
        ["expires_at_ms"] = json!(deadline);
    elapsed.management = Arc::new(Mutex::new(cached));
    let mut samples = s.hub_samples(false);
    samples.insert(
        "work",
        projection::HubSample::capture(&elapsed, slot.cached_directory()),
    );
    let elapsed_frame = s.snapshot_from(&samples, false)?;
    let mut expected = approval.clone();
    expected["settlement"]["expires_at_ms"] = json!(deadline);
    assert_eq!(elapsed_frame["pending_approvals"], json!([expected]));
    assert_eq!(elapsed_frame["recent_approvals"], json!([]));
    let decided = s.action(&json!({"op":"approval_decide","hub":"work","approval_id":receipt["approval_id"],"decision":"trust"}))?;
    assert_eq!(decided["settlement"]["execution_status"], "committed");
    let recent = wait_for(s, "recent_approvals")?;
    for (frame, count) in [(&pending, 0), (&recent, 1)] {
        for hubs in [&frame["hubs"], &frame["settings"]["hubs"]] {
            let work = hubs
                .as_array()
                .unwrap()
                .iter()
                .find(|hub| hub["name"] == "work")
                .unwrap();
            assert_eq!(work["management_policy"], "ask");
            assert_eq!(work["active_grant_count"], count);
            assert_eq!(work["trusted_manager"], count > 0);
        }
    }
    assert_eq!(recent["pending_approvals"], json!([]));
    assert_eq!(
        recent["recent_approvals"][0]["settlement"]["decision_status"],
        "approved"
    );
    assert_eq!(
        s.state
            .listener("work", string(&target, "canonical_listener_id"))?
            .unwrap()["title"],
        "Approved title"
    );
    let id = string(&target, "canonical_listener_id");
    let rename = s.action(&json!({"op":"rename_session","hub":"work","harness":"agent","session_id":"target","title":"Agent"}))?;
    assert_eq!(rename["settlement"]["execution_status"], "committed");
    for stage in ["rename", "renew", "rejoin"] {
        if stage == "renew" {
            let row = s.state.listener("work", id)?.unwrap();
            let renewed = enroll(s, "target")?;
            assert_eq!(renewed["binding_generation"], row["binding_generation"]);
            assert_eq!(renewed["title"], "Agent");
            assert!(DaemonService::heartbeat_agent(
                &s.state,
                &slot,
                &s.host_id,
                &format!("{}:agent", s.host_id),
                &row,
                || None,
            )?);
        } else if stage == "rejoin" {
            s.retire_id("work", id, "hard_exit")?;
            assert_eq!(enroll(s, "target")?["title"], "Agent");
        }
        let mut directory =
            s.action(&json!({"op":"query_directory","hub":"work","query":"Agent"}))?;
        let mut snapshot = s.snapshot()?;
        for frame in [&mut directory, &mut snapshot] {
            project_companion_frame(frame, &s.config.home_dir);
        }
        for (key, frame) in [
            ("listeners", &snapshot),
            ("fleet", &snapshot),
            ("peers", &directory),
        ] {
            let row = frame[key]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["hub"] == "work" && row["listener_id"] == id)
                .unwrap();
            assert_eq!(row["title"], "Agent", "{stage} {key}: {row}");
            assert_eq!(row["custom_title"], true, "{stage} {key}: {row}");
            assert!(
                row["display_title"].is_null() && row["use_app_title"] != true,
                "{stage} {key}: {row}"
            );
        }
        assert_eq!(s.state.custom_title("agent", "target")?, None);
    }
    assert_eq!(
        s.state
            .listener("local", string(&other, "canonical_listener_id"))?
            .unwrap()["title"],
        "Other Hub title"
    );
    Ok(())
}

#[test]
fn retained_inbox_and_directory_diagnostics_survive_unlisten() -> Result<(), String> {
    let mut f = Fixture::new()?;
    let s = &mut f.service;
    let call = json!({"op":"listen_session","hub":"local","harness":"agent","session_id":"initial","title":"Before"});
    let enrolled = s.action(&call)?;
    let id = &enrolled["canonical_listener_id"];
    s.state.db.execute("INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,hub_url,principal_id) SELECT hub,'inbound',listener_id,1,binding_generation,'bob','host','Sender','message','now',?,'RECEIVED',hub_url,principal_id FROM local_listeners WHERE hub='local' AND listener_id=?", &[json!(now_ms()+60_000),id.clone()])?;
    s.action(
        &json!({"op":"unlisten_session","hub":"local","harness":"agent","session_id":"initial"}),
    )?;
    let status = s.tool(
        "cito_status",
        &json!({"hub":"local"}),
        &json!({"expected_harness":"agent"}),
    )?;
    assert_eq!(status["registered"], false);
    assert_eq!(status["unread_count"], 1);
    for query in ["hub:missing", "hub:work hub:local"] {
        let found = s.tool("cito_find", &json!({"query":query}), &json!({}))?;
        assert_eq!(found["listeners"], json!([]));
        assert_eq!(found["warnings"].as_array().unwrap().len(), 1);
    }
    Ok(())
}

#[test]
fn session_actions_validate_selectors_titles_and_retained_sessions() -> Result<(), String> {
    let mut f = Fixture::new()?;
    let mut raw = f.service.raw_config()?;
    raw["hubs"]["disabled"] = json!({"url":"https://archive.example.com","enabled":false});
    fs::write(&f.service.config.config_path, raw.to_string()).map_err(|e| e.to_string())?;
    for op in ["unlisten_session", "unlisten_all"] {
        for hub in [json!(17), json!("missing")] {
            assert!(f
                .service
                .action(&json!({"op":op,"hub":hub,"harness":"agent","session_id":"initial"}))
                .unwrap_err()
                .starts_with("INVALID_INPUT:"));
        }
        assert!(f
            .service
            .action(&json!({"op":op,"harness":"human","session_id":"other"}))
            .is_err());
    }
    assert!(f.service.action(&json!({"op":"unlisten_session","hub":"disabled","harness":"agent","session_id":"initial"})).unwrap_err().starts_with("INVALID_INPUT:"));
    assert_eq!(
        f.service
            .action(&json!({"op":"unlisten_all","hub":"disabled"}))?["ok"],
        true
    );
    for (harness, session) in [("Fixture!", "new"), ("agent", " \t"), ("", "new")] {
        let action = json!({"op":"unlisten_session","harness":harness,"session_id":session});
        assert!(f
            .service
            .action(&action)
            .unwrap_err()
            .starts_with("INVALID_INPUT:"));
        assert!(f
            .service
            .state
            .db
            .query(
                "SELECT 1 FROM local_listeners WHERE harness=? AND session_id=?",
                &[json!(harness), json!(session)]
            )?
            .is_empty());
    }
    assert!(f
        .service
        .action(
            &json!({"op":"listen_session","harness":"agent","session_id":"initial","title":" "})
        )
        .is_err());
    let listened=f.service.action(&json!({"op":"listen_session","harness":"agent","session_id":"initial","title":"Review","tag":"review"}))?;
    let id = string(&listened, "canonical_listener_id");
    let row = f.service.state.listener("local", id)?.unwrap();
    assert_eq!(row["title"], "Review");
    assert_eq!(row["about"], "Review");
    assert_eq!(row["tag"], "review");
    f.service.retire_id("local", id, "hard_exit")?;
    f.service.action(
        &json!({"op":"rename_session","harness":"agent","session_id":"initial","title":"Retained"}),
    )?;
    assert_eq!(
        f.service.state.custom_title("agent", "initial")?,
        Some("Retained".into())
    );
    f.service.action(
        &json!({"op":"unlisten_session","hub":"local","harness":"agent","session_id":"initial"}),
    )?;
    assert_eq!(
        f.service.state.listener("local", id)?.unwrap()["user_stopped"],
        1
    );
    Ok(())
}

#[test]
fn trust_is_local_destination_bound_and_updates_existing_slot_clones() -> Result<(), String> {
    use crate::core::config::HubTrust;
    let mut f = Fixture::new()?;
    let s = &mut f.service;
    let url = format!("http://{}", f.work.address);
    let old = s.slot("work")?.clone();
    let streams = s.hub_workers.events.len();
    let revision = old.event_revision();
    s.action(&json!({"op":"setup_save_hub","edit":true,"original_name":"work","trust":"trusted"}))?;
    assert_eq!(old.route_trust(), HubTrust::Trusted);
    assert!(old.event_revision() > revision);
    assert_eq!(s.hub_workers.events.len(), streams);
    assert!(Arc::ptr_eq(&s.slot("work")?.closed, &old.closed));
    assert_eq!(s.raw_config()?["hubs"]["work"]["trust"], "trusted");
    // Rejoining (not editing) resolves the actual saved destination first.
    let invite = format!("cito setup --hub work --url {url}/");
    s.action(&json!({"op":"paste_hub_invite","invite":invite}))?;
    assert_eq!(s.raw_config()?["hubs"]["work"]["trust"], "trusted");
    // Canonically equivalent spelling can change even on a disabled profile.
    s.action(&json!({"op":"setup_save_hub","name":"office","name_explicit":true,"url":"https://HUB.example.com:443","enabled":false,"trust":"trusted"}))?;
    s.action(&json!({"op":"paste_hub_invite","invite":json!({"name":"office","url":"https://hub.example.com/","enabled":false,"set_default":false}).to_string()}))?;
    assert_eq!(s.raw_config()?["hubs"]["office"]["trust"], "trusted");
    assert!(s.raw_config()?["hubs"].get("office-2").is_none());
    s.action(&json!({"op":"setup_save_hub","edit":true,"original_name":"office","url":"https://hub.example.com/team"}))?;
    assert_eq!(s.raw_config()?["hubs"]["office"]["trust"], "untrusted");
    let before = s.raw_config()?;
    assert!(s
        .action(
            &json!({"op":"setup_save_hub","edit":true,"original_name":"local","trust":"untrusted"})
        )
        .unwrap_err()
        .starts_with("INVALID_INPUT:"));
    assert_eq!(s.raw_config()?, before);
    Ok(())
}

#[test]
fn hub_admission_and_live_readiness_follow_the_remote_authority() -> Result<(), String> {
    let mut f = Fixture::new()?;
    let token_hub = f._work_engine.start_server(
        "127.0.0.1",
        0,
        HubAuth::new("token", Some("shared-key".into()), None, None)?,
    )?;
    let url = format!("http://{}", token_hub.address);
    let form = json!({"op":"setup_save_hub","name":"studio","name_explicit":true,"url":url});
    let before = f.service.raw_config()?;
    for mode in ["none", "oidc", "token"] {
        let mut draft = form.clone();
        draft["auth_mode"] = json!(mode);
        draft["token"] = json!("wrong-key");
        let error = f.service.action(&draft).unwrap_err();
        assert_eq!(
            error,
            if mode == "token" {
                "UNAUTHORIZED: Shared access token was rejected by this Hub."
            } else {
                "INVALID_INPUT: This Hub requires a shared access token. Choose Token access."
            }
        );
        assert_eq!(f.service.raw_config()?, before);
    }
    let mut draft = form;
    draft["token"] = json!("shared-key");
    let saved = f.service.action(&draft)?;
    assert_eq!(saved["committed"], true);
    assert!(saved["warning"].is_null());
    let slot = f.service.slot("studio")?.clone();
    assert!(slot.rpc("account_info", &json!({}))?["streams"].is_number());
    let settings = f.service.settings_for_hub("studio");
    let row = settings["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "studio")
        .unwrap();
    assert_eq!(row["capabilities"]["rpc_status"], "connected");
    assert_eq!(row["capabilities"].get("auth_reason"), Some(&Value::Null));
    token_hub.shutdown();
    // Both named and unnamed offline rejoins retain the profile's original credential.
    for invite in [json!({"name":"studio","url":url}).to_string(), url.clone()] {
        let receipt = f
            .service
            .action(&json!({"op":"paste_hub_invite","invite":invite}))?;
        assert_eq!(receipt["ok"], true);
        assert_eq!(receipt["committed"], true);
        assert!(string(&receipt, "warning").contains("Cito will retry automatically"));
        assert_eq!(
            f.service.raw_config()?["hubs"]["studio"]["token"],
            "shared-key"
        );
    }
    f.service.mutate_config(|config| {
        config["hubs"]["studio"]["token"] = json!("");
        Ok(())
    })?;
    let receipt = f.service.action(&json!({"op":"setup_save_hub","edit":true,"original_name":"studio","name":"archive","trust":"trusted","autoListen":false,"user":"bob"}))?;
    assert_eq!(receipt["committed"], true);
    assert!(receipt["warning"].is_null());
    let saved = &f.service.raw_config()?["hubs"]["archive"];
    assert_eq!(saved["authMode"], "token");
    assert_eq!(saved["token"], "");
    assert_eq!(saved["user"], "bob");
    assert_eq!(saved["trust"], "trusted");
    assert_eq!(saved["autoListen"], false);
    let oidc = f._work_engine.start_server(
        "127.0.0.1",
        0,
        HubAuth::new(
            "oidc",
            None,
            Some("https://id.example.com".into()),
            Some("studio".into()),
        )?,
    )?;
    let invite = json!({"name":"team","url":format!("http://{}",oidc.address)});
    let mut mismatch = invite.clone();
    mismatch["authMode"] = json!("token");
    let action = |invite: &Value| json!({"op":"paste_hub_invite","invite":invite.to_string()});
    assert_eq!(
        f.service.action(&action(&mismatch)).unwrap_err(),
        "INVALID_INPUT: This Hub requires Team Sign-In."
    );
    let receipt = f.service.action(&action(&invite))?;
    assert_eq!(receipt["committed"], true);
    assert!(receipt["warning"].is_null());
    let settings = f.service.settings_for_hub("team");
    let team = settings["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["name"] == "team")
        .unwrap();
    assert_eq!(team["issuer"], "https://id.example.com");
    assert_eq!(team["client_id"], "studio");
    assert_eq!(team["can_login"], true);
    assert_eq!(team["capabilities"]["auth_reason"], "oidc_sign_in");
    Ok(())
}

#[test]
fn save_hub_honors_outer_default_selection_before_nested_config() -> Result<(), String> {
    let mut f = Fixture::new()?;
    for (name, port, outer, nested, expected) in [
        ("personal", 1, Some(true), false, "personal"),
        ("cloud", 2, Some(false), true, "personal"),
        ("shared", 3, None, true, "shared"),
    ] {
        let mut action = json!({"op":"setup_save_hub","name":name,"name_explicit":true,"config":{"url":format!("http://127.0.0.1:{port}"),"set_default":nested}});
        if let Some(outer) = outer {
            action["set_default"] = json!(outer);
        }
        f.service.action(&action)?;
        assert_eq!(f.service.raw_config()?["default_hub"], expected);
    }
    Ok(())
}

#[test]
fn hub_saves_cancel_only_the_edited_and_saved_profiles() -> Result<(), String> {
    let mut f = Fixture::new()?;
    let s = &mut f.service;
    s.action(&json!({"op":"setup_save_hub","name":"work","name_explicit":true,"url":format!("http://{}", f.work.address),"set_default":true}))?;
    let login = |s: &mut DaemonService, hub: &str| {
        s.hub_control_mut(hub)
            .login
            .get_or_insert_with(Default::default)
            .clone()
    };
    let work = login(s, "work");
    s.companion.active_settings_hub = Some("work".into());
    for action in [
        json!({"op":"setup_save_hub","name":"personal","name_explicit":true,"url":"http://127.0.0.1:1","user":"bob"}),
        json!({"op":"setup_save_hub","edit":true,"original_name":"","name":"personal","hub":"work","autoListen":false}),
    ] {
        let personal = login(s, "personal");
        s.action(&action)?;
        assert!(personal.cancelled.load(Ordering::SeqCst));
        assert!(s.hub_control("personal").unwrap().login.is_none());
        assert!(!work.cancelled.load(Ordering::SeqCst));
        assert_eq!(s.companion.active_settings_hub.as_deref(), Some("work"));
        assert_eq!(s.raw_config()?["hubs"]["personal"]["user"], "bob");
    }
    for (original, name, selected) in [
        ("personal", "office", "personal"),
        ("office", "personal", "personal"),
    ] {
        s.companion.active_settings_hub = Some(selected.into());
        let from = login(s, original);
        let to = login(s, name);
        s.action(&json!({"op":"setup_save_hub","edit":true,"original_name":original,"name":name}))?;
        assert!(from.cancelled.load(Ordering::SeqCst) && to.cancelled.load(Ordering::SeqCst));
        assert!(s.companion.active_settings_hub.is_none());
        assert!(Arc::ptr_eq(
            s.hub_control("work").unwrap().login.as_ref().unwrap(),
            &work
        ));
        assert!(!work.cancelled.load(Ordering::SeqCst));
    }
    Ok(())
}

#[test]
fn discovery_takes_over_reused_pid_and_preserves_confirmed_dispatch() -> Result<(), String> {
    use crate::core::config::HubTrust;
    let mut f = Fixture::new()?;
    let s = &mut f.service;
    let pid = std::process::id();
    let identity = crate::support::process_identity(pid)?;
    let candidate = json!({"harness":"agent","session_id":"initial","endpoint_pid":pid,
        "process_identity":identity,"cwd":"/workspace","title":"Review"});
    fs::write(
        f.root.join("candidates.json"),
        json!([candidate]).to_string(),
    )
    .map_err(|error| error.to_string())?;
    let state = s.state.clone();
    let slot = s.slot("local")?.clone();
    let listen = s
        .access
        .listen("local", &json!({"about":"Original about"}), &candidate)?;
    let id = string(&listen, "canonical_listener_id");
    let listener = || {
        state
            .listener("local", id)?
            .ok_or_else(|| "Missing listener".to_owned())
    };
    let first = listener()?;
    s.refresh_available()?;
    assert_eq!(listener()?["owner_token"], first["owner_token"]);
    #[cfg(target_os = "macos")]
    let prior_start = "1:0".to_owned();
    #[cfg(target_os = "linux")]
    let prior_start = "00000000-0000-0000-0000-000000000000:1".to_owned();
    let mut prior_identity = identity.clone();
    prior_identity["started_at"] = json!(prior_start);
    // Model PID reuse without needing the kernel to cycle through its PID space.
    state.db.execute("UPDATE local_listeners SET process_identity=?,updated_at=? WHERE hub='local' AND listener_id=?",
        &[json!(prior_identity.to_string()), json!(now_ms() + 60_000), json!(id)])?;
    let prior = listener()?;
    assert!(state.admit("local", &prior, &json!({"signal_id":"confirmed","target_generation":prior["binding_generation"],
        "from":{"user":"alice","principal_id":"none#alice","host_name":"Desktop"},"message":"Review"}), 1, "now", now_ms()+60_000, &Value::Null)?);
    let claim = |row| state.claim_wake_batch_for("local", row, false, HubTrust::Trusted);
    let batch = claim(&prior)?.remove(0);
    assert!(state.finish_wake_batch(
        &prior,
        &batch,
        "DISPATCHING",
        None,
        true,
        true,
        false,
        false
    )?);
    s.refresh_available()?;
    let next = listener()?;
    assert_ne!(next["owner_token"], prior["owner_token"]);
    assert_ne!(next["binding_generation"], prior["binding_generation"]);
    assert_eq!(next["endpoint_pid"], pid);
    assert_eq!(next["listen_mode"], "manual");
    assert_eq!(next["process_identity"], identity);
    assert_eq!(next["about"], "Original about");
    assert!(next["dispatcher_token"].is_null());
    let retried = claim(&next)?;
    assert_eq!(retried.len(), 1);
    for field in ["signal_id", "batch_id", "batch_card", "batch_expires_at_ms"] {
        assert_eq!(retried[0][field], batch[field], "{field}");
    }
    assert_eq!(retried[0]["queue_confirmed"], 1);
    assert_eq!(retried[0]["queue_written"], 1);
    assert_eq!(
        slot.kv_get(id)?.ok_or("Missing Hub listener")?.0["binding_generation"],
        next["binding_generation"]
    );
    Ok(())
}

#[test]
fn discovery_restores_pinned_hard_exit_with_device_auto_listen_off() -> Result<(), String> {
    let mut f = Fixture::new()?;
    let s = &mut f.service;
    let pid = std::process::id();
    let caller = json!({"harness":"agent","session_id":"initial","cwd":"/workspace",
        "endpoint_pid":pid,"process_identity":crate::support::process_identity(pid)?});
    fs::write(f.root.join("candidates.json"), json!([caller]).to_string())
        .map_err(|error| error.to_string())?;
    let listen = s
        .access
        .listen("local", &json!({"about":"Manual registration"}), &caller)?;
    let id = string(&listen, "canonical_listener_id");
    let host = s.host_id.clone();
    let pin = s.action(
        &json!({"op":"set_listen_mode","hub":"local","harness":"agent",
        "session_id":"initial","listener_id":id,"listen_mode":"manual"}),
    )?;
    assert_eq!(pin["committed"], true, "{pin}");
    let mut generation = listen["binding_generation"].clone();
    for local_auto in [false, true] {
        s.action(&json!({"op":"set_auto_listen","hub":"local","enabled":local_auto}))?;
        let slot = s.slot("local")?.clone();
        // Commit Hub policy directly instead of waiting for async device reconciliation.
        // A Hub-side toggle may precede the daemon's next policy observation.
        let off = slot.submit_control(
            &crate::core::ControlCommand::Device(crate::core::management::DeviceCommand {
                host_id: host.clone(),
                action: crate::core::management::DeviceAction::SetAutoListen { enabled: false },
            }),
            if local_auto {
                "disable-again"
            } else {
                "disable-first"
            },
            None,
            None,
        )?;
        assert_eq!(
            off.execution_status,
            crate::core::management::ExecutionStatus::Committed
        );
        assert_eq!(
            slot.rpc("device_control_get", &json!({"host_id":host}))?["desired_auto_listen"],
            false
        );
        assert_eq!(slot.config["autoListen"], local_auto);
        s.retire_id("local", id, "hard_exit")?;
        s.refresh_available()?;
        let row = s
            .state
            .listener("local", id)?
            .ok_or("Missing restored listener")?;
        assert_eq!(row["status"], "ACTIVE");
        assert_eq!(row["listen_mode"], "manual");
        assert_ne!(row["binding_generation"], generation);
        generation = row["binding_generation"].clone();
        let remote = slot.kv_get(id)?.ok_or("Missing restored Hub listener")?.0;
        assert_eq!(
            remote["channels"][format!("{host}:agent")]["state"],
            "ACTIVE"
        );
    }
    Ok(())
}

#[test]
fn failed_setup_remove_emits_partial_settings_receipt() -> Result<(), String> {
    let mut f = Fixture::new()?;
    let marker = f.root.join("installed");
    fs::write(&marker, "integration configuration").map_err(|error| error.to_string())?;
    for session in ["stopped", "blocked"] {
        f.service.listen(
            "local",
            &json!({"about":"Work"}),
            &json!({"harness":"agent","session_id":session}),
        )?;
    }
    f.service.state.db.execute(
        "CREATE TRIGGER reject_app_stop BEFORE UPDATE OF status ON local_listeners
         WHEN NEW.status='UNLISTENED' AND OLD.session_id='blocked'
         BEGIN SELECT RAISE(ABORT,'Local stop blocked'); END",
        &[],
    )?;
    f.service.shutdown();
    let mut daemon = DaemonService::open(&f.service.config, &f.service.plugins)?;
    let mailbox = Arc::new(UiMailbox::default());
    daemon.set_ui(mailbox.clone());
    let generation = daemon.companion.generation;
    let service = Arc::new(Mutex::new(daemon));
    let result = http_actions::dispatch_action(
        &service,
        &json!({"op":"setup_remove_app","harness":"agent","request_id":"remove-app"}),
        Some(generation),
    )?;
    assert!(!marker.exists());
    assert_eq!(result["committed"], true, "{result}");
    assert_eq!(result["ok"], false, "{result}");
    assert_eq!(result["removed"], 1, "{result}");
    assert_eq!(result["detach_status"], "pending", "{result}");
    assert!(
        string(&result, "error").contains("Local stop blocked"),
        "{result}"
    );
    let frames: Vec<Value> = mailbox
        .pending
        .lock()
        .unwrap()
        .iter()
        .map(|(_, bytes)| serde_json::from_slice(bytes).unwrap())
        .filter(|frame: &Value| frame["request_id"] == "remove-app")
        .collect();
    service.lock().unwrap().shutdown();
    assert_eq!(frames.len(), 1, "{frames:?}");
    let frame = &frames[0];
    assert_eq!(frame["op"], "settings", "{frame}");
    assert_eq!(frame["source_op"], "setup_remove_app");
    assert!(frame["settings"].is_object(), "{frame}");
    assert_eq!(
        frame["warning"], "Post-removal cleanup incomplete",
        "{frame}"
    );
    assert_eq!(
        frame["warnings"],
        json!(["agent: Post-removal cleanup incomplete"])
    );
    for key in [
        "committed",
        "ok",
        "removed",
        "detach_status",
        "warnings",
        "error",
    ] {
        assert_eq!(frame.get(key), result.get(key), "{key}: {frame}");
    }
    Ok(())
}

#[test]
fn setup_remove_preserves_committed_config_removal_with_cleanup_warning() -> Result<(), String> {
    let mut f = Fixture::new()?;
    let marker = f.root.join("installed");
    fs::write(&marker, "integration configuration").map_err(|error| error.to_string())?;
    let action = json!({"op":"setup_remove_app","harness":"agent"});
    let receipt = f.service.action(&action)?;
    assert!(!marker.exists());
    assert_eq!(receipt["ok"], true, "{receipt}");
    assert_eq!(receipt["committed"], true, "{receipt}");
    assert!(string(&receipt, "warning").contains("Post-removal cleanup incomplete"));
    assert!(receipt["warnings"]
        .as_array()
        .is_some_and(|warnings| warnings.iter().any(|warning| warning
            .as_str()
            .is_some_and(|s| s.contains("Post-removal cleanup incomplete")))));
    let conflict = f.service.action(&action).unwrap_err();
    assert!(conflict.contains("Plugin removal conflict"), "{conflict}");
    Ok(())
}

#[test]
fn discovery_demand_restores_only_configured_manual_hard_exits() -> Result<(), String> {
    for (status, stopped, mode, reason, harness, disconnected, enabled, expected) in [
        (
            "UNLISTENED",
            0,
            "manual",
            "hard_exit",
            "agent",
            false,
            true,
            true,
        ),
        (
            "UNLISTENED",
            0,
            "manual",
            "disconnected",
            "agent",
            false,
            true,
            false,
        ),
        (
            "UNLISTENED",
            1,
            "manual",
            "hard_exit",
            "agent",
            false,
            true,
            false,
        ),
        (
            "FENCED_INACTIVE",
            0,
            "manual",
            "hard_exit",
            "agent",
            false,
            true,
            false,
        ),
        (
            "UNLISTENED",
            0,
            "auto",
            "hard_exit",
            "agent",
            false,
            true,
            false,
        ),
        (
            "UNLISTENED",
            0,
            "manual",
            "hard_exit",
            "disabled",
            false,
            true,
            false,
        ),
        (
            "UNLISTENED",
            0,
            "manual",
            "hard_exit",
            "agent",
            true,
            true,
            false,
        ),
        (
            "UNLISTENED",
            0,
            "manual",
            "hard_exit",
            "agent",
            false,
            false,
            false,
        ),
    ] {
        let mut f = Fixture::new()?;
        f.service.state.db.execute(
            "INSERT INTO local_listeners(hub,listener_id,harness,session_id,status,user_stopped,listen_mode,retirement_reason,principal_id,owner_user,host_id,host_name,cwd,title,about,scope) VALUES('work','target',?,'session',?,?,?,?,'none#alice','alice','host','host','','Target','','self')",
            &[json!(harness),json!(status),json!(stopped),json!(mode),json!(reason)],
        )?;
        if disconnected {
            fs::write(f.root.join("unconfigured"), "").map_err(|e| e.to_string())?;
            f.service.invalidate_setup(harness);
            super::tests::settle_setup_inspections(&mut f.service);
        }
        if !enabled {
            f.service.slots.remove("work").unwrap().close();
        }
        f.service.update_discovery_demand();
        let activity = f.service.discovery.session_activity.as_mut().unwrap();
        activity.tick(&f.service.access.state, &[])?;
        assert_eq!(
            activity.discovery_pending(),
            expected,
            "{status} {stopped} {mode} {reason} {harness} {disconnected} {enabled}"
        );
        activity.shutdown()?;
    }
    Ok(())
}

#[test]
fn paused_discovery_skips_unconfigured_providers_and_refreshes_on_snapshot_and_menu_open(
) -> Result<(), String> {
    let mut f = Fixture::new()?;
    f.service.poll()?;
    assert!(f.calls("discover_sessions").is_empty());
    let mut previous = f.service.snapshot()?["directory_revision"]["by_hub"]["local"].clone();
    let observed = f.service.hub_workers.hubs["local"]
        .observations
        .get(&HubWorker::Directory)
        .copied();
    assert!(observed.is_some());
    let read = f
        .service
        .action(&json!({"op":"get_snapshot","read_only":true}))?;
    assert_eq!(read["directory_revision"]["by_hub"]["local"], previous);
    assert!(f.calls("discover_sessions").is_empty());
    assert_eq!(
        f.service.hub_workers.hubs["local"]
            .observations
            .get(&HubWorker::Directory)
            .copied(),
        observed
    );
    for (op, session) in [
        ("get_snapshot", "first"),
        ("open_menu", "second"),
        ("refresh_available", "third"),
    ] {
        fs::write(f.root.join("session"), session).map_err(|e| e.to_string())?;
        let start = Instant::now();
        let reply = f.service.action(&json!({"op":op}))?;
        assert!(
            start.elapsed() < Duration::from_millis(1500),
            "On-demand discovery exceeded its caller budget"
        );
        let snapshot = if op == "get_snapshot" {
            reply
        } else {
            f.service.snapshot()?
        };
        assert_eq!(snapshot["available"].as_array().unwrap().len(), 1);
        assert_eq!(snapshot["available"][0]["session_id"], session);
        let next = snapshot["directory_revision"]["by_hub"]["local"].clone();
        assert_ne!(
            next, previous,
            "A same-count local candidate replacement invalidates Directory"
        );
        previous = next;
        assert!(f
            .calls("discover_sessions")
            .iter()
            .all(|row| row["harness"] == "agent"));
        f.service.action(&json!({"op":"close_menu"}))?;
        let count = f.calls("discover_sessions").len();
        f.service.poll()?;
        assert_eq!(
            f.calls("discover_sessions").len(),
            count,
            "Closed surfaces with Auto-Listen off must not restart discovery"
        );
    }
    Ok(())
}

#[test]
fn shared_endpoint_probes_keep_session_results_and_generation_fences() -> Result<(), String> {
    let mut f = Fixture::new()?;
    for sid in ["shared", "closed"] {
        let path = std::ffi::CString::new(
            f.root
                .join(format!("probe-{sid}"))
                .to_string_lossy()
                .as_bytes(),
        )
        .unwrap();
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    }
    // One PID may expose different sessions across hubs, but registration
    // retires its previous session on the same hub. Keep both groups live.
    let shared = TestEngine(HubEngine::open(&f.root.join("shared-peer"))?);
    let closed = TestEngine(HubEngine::open(&f.root.join("closed-peer"))?);
    let auth = Arc::new(HubAuth::new("none", None, None, None)?);
    let shared_server = shared.start_server("127.0.0.1", 0, auth.clone())?;
    let closed_server = closed.start_server("127.0.0.1", 0, auth)?;
    f.service.mutate_config(|raw| {
        for (hub, server) in [
            ("shared-peer", &shared_server),
            ("closed-peer", &closed_server),
        ] {
            raw["hubs"][hub] =
                json!({"url":format!("http://{}", server.address),"autoListen":false});
        }
        Ok(())
    })?;
    f.service.reload_slots()?;
    for (hub, sid) in [
        ("local", "shared"),
        ("shared-peer", "shared"),
        ("work", "closed"),
        ("closed-peer", "closed"),
    ] {
        super::super::registration::register_endpoint(
            &f.service.state,
            f.service.slot(hub)?,
            &f.service.host_id,
            &json!({"about":"Work"}),
            &json!({"harness":"agent","session_id":sid,"endpoint_pid":std::process::id(),"process_identity":{"command":"agent","started_at":"original"},"cwd":"/workspace","title":"Work"}),
        )?;
    }
    f.service.schedule_probes()?;
    let deadline = Instant::now() + Duration::from_secs(2);
    while f.calls("probe").len() < 2 {
        assert!(Instant::now() < deadline);
        thread::yield_now();
    }
    let previous = f.service.state.db.query("SELECT * FROM local_listeners WHERE hub='work' AND harness='agent' AND session_id='closed'", &[])?[0].clone();
    f.service
        .retire_id("work", string(&previous, "listener_id"), "hard_exit")?;
    super::super::registration::register_endpoint(
        &f.service.state,
        f.service.slot("work")?,
        &f.service.host_id,
        &json!({"about":"New binding"}),
        &json!({"harness":"agent","session_id":"closed","endpoint_pid":std::process::id(),"cwd":"/workspace","title":"Work"}),
    )?;
    let current = f
        .service
        .state
        .listener("work", string(&previous, "listener_id"))?
        .unwrap();
    assert!(current["binding_generation"].as_u64() > previous["binding_generation"].as_u64());
    use std::io::Write;
    for sid in ["shared", "closed"] {
        fs::OpenOptions::new()
            .write(true)
            .open(f.root.join(format!("probe-{sid}")))
            .map_err(|e| e.to_string())?
            .write_all(b"x")
            .map_err(|e| e.to_string())?;
    }
    while f.service.discovery.probes.values().any(|probe| {
        probe
            .worker
            .as_ref()
            .is_some_and(|worker| !worker.is_finished())
    }) {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(1));
    }
    let calls = f.calls("probe");
    assert!(calls
        .iter()
        .all(|r| r["request"]["process_identity"]
            == json!({"command":"agent","started_at":"original"})));
    assert_eq!(
        calls.len(),
        2,
        "Two Hub bindings share a probe, while different sessions keep separate observations"
    );
    let rows = f.service.state.db.query(
        "SELECT hub,session_id,status FROM local_listeners WHERE harness='agent'",
        &[],
    )?;
    assert_eq!(rows.len(), 4);
    for row in rows {
        assert_eq!(
            row["status"],
            if row["session_id"] == "closed" && row["hub"] != "work" {
                "UNLISTENED"
            } else {
                "ACTIVE"
            }
        );
    }
    for sid in ["shared", "closed"] {
        fs::remove_file(f.root.join(format!("probe-{sid}"))).map_err(|e| e.to_string())?;
    }
    f.service.schedule_probes()?;
    assert!(f
        .service
        .discovery
        .probes
        .values()
        .any(|probe| probe.calm > 0 && probe.due > Instant::now() + Duration::from_secs(1)));
    Ok(())
}

fn probe_gate(root: &Path, name: &str) -> std::path::PathBuf {
    let path = root.join(name);
    let filename = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: the C string lives through the call and points inside the fixture.
    assert_eq!(unsafe { libc::mkfifo(filename.as_ptr(), 0o600) }, 0);
    path
}

fn release_probe_gate(path: &Path) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        match fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
        {
            Ok(mut gate) => return gate.write_all(b"x").map_err(|e| e.to_string()),
            Err(error) if error.raw_os_error() == Some(libc::ENXIO) && Instant::now() < until => {
                thread::sleep(Duration::from_millis(1));
            }
            Err(error) => return Err(error.to_string()),
        }
    }
}

#[test]
fn probe_rechecks_kernel_instance_after_slow_provider_result() -> Result<(), String> {
    use std::process::{Command, Stdio};
    let mut f = Fixture::new()?;
    let gate = probe_gate(&f.root, "probe-old-instance");
    let mut endpoint = Command::new("/bin/cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let pid = endpoint.id();
    let run = (|| {
        let start = crate::support::process_start(pid).ok_or("Missing live process start")?;
        let slot = f.service.slot("local")?.clone();
        let enrolled = registration::register_endpoint(
            &f.service.state,
            &slot,
            &f.service.host_id,
            &json!({"about":"Work"}),
            &json!({"harness":"agent","session_id":"old-instance","endpoint_pid":pid,"process_identity":{"started_at":start},"cwd":"/workspace","title":"Work"}),
        )?;
        let id = string(&enrolled, "canonical_listener_id");
        f.service.schedule_probes()?;
        let until = Instant::now() + Duration::from_secs(2);
        while f.calls("probe").is_empty() {
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(1));
        }
        drop(endpoint.stdin.take());
        endpoint.wait().map_err(|e| e.to_string())?;
        assert!(!crate::support::process_instance_matches(pid, &start));
        release_probe_gate(&gate)?;
        for probe in f.service.discovery.probes.values_mut() {
            if let Some(worker) = probe.worker.take() {
                worker.join().unwrap();
            }
        }
        let current = f
            .service
            .state
            .listener("local", id)?
            .ok_or("Missing binding")?;
        assert_eq!(current["status"], "ACTIVE");
        assert_eq!(current["consecutive_probe_failures"], 0);
        Ok(())
    })();
    drop(endpoint.stdin.take());
    let _ = endpoint.wait();
    run
}

#[test]
fn queued_retirement_revalidates_after_registration_and_sqlite_writer_contention(
) -> Result<(), String> {
    use std::process::{Command, Stdio};

    let mut f = Fixture::new()?;
    let gate = probe_gate(&f.root, "probe-old-instance");
    let mut endpoint = Command::new("/bin/cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let result = (|| {
        let pid = endpoint.id();
        let start = crate::support::process_start(pid).ok_or("Missing live process start")?;
        let slot = f.service.slot("local")?.clone();
        let state = f.service.state.clone();
        let enrolled = registration::register_endpoint(
            &state,
            &slot,
            &f.service.host_id,
            &json!({"about":"Work"}),
            &json!({"harness":"agent","session_id":"old-instance","endpoint_pid":pid,"process_identity":{"started_at":start},"cwd":"/workspace","title":"Work"}),
        )?;
        let id = string(&enrolled, "canonical_listener_id");
        let registration = state.registration_lock("local")?;
        let before = state.listener("local", id)?.ok_or("Missing binding")?;
        f.service.schedule_probes()?;

        let deadline = Instant::now() + Duration::from_secs(2);
        while f.calls("probe").is_empty() && Instant::now() < deadline {
            thread::yield_now();
        }
        assert_eq!(f.calls("probe").len(), 1);
        let writer = crate::core::database::Database::open(&f.root.join("state/state.sqlite"))?;
        let competing_registration = registration.lock().unwrap();
        writer.transaction(|_| {
            release_probe_gate(&gate)?;
            assert!(crate::support::process_instance_matches(pid, &start));
            drop(competing_registration);
            // With the provider's reply released, wait for the application to
            // acquire registration authority. SQLite still prevents its write.
            let deadline = Instant::now() + Duration::from_secs(2);
            while registration.try_lock().is_ok() {
                assert!(
                    Instant::now() < deadline,
                    "Probe did not acquire registration authority"
                );
                thread::yield_now();
            }
            drop(endpoint.stdin.take());
            endpoint.wait().map_err(|e| e.to_string())?;
            assert!(!crate::support::process_instance_matches(pid, &start));
            Ok(())
        })?;
        for probe in f.service.discovery.probes.values_mut() {
            if let Some(worker) = probe.worker.take() {
                worker.join().unwrap();
            }
        }
        let after = state.listener("local", id)?.ok_or("Missing binding")?;
        assert_eq!(after["status"], "ACTIVE");
        assert_eq!(
            after["consecutive_probe_failures"],
            before["consecutive_probe_failures"]
        );
        Ok(())
    })();
    drop(endpoint.stdin.take());
    let _ = endpoint.wait();
    result
}

#[test]
fn setup_and_probe_share_capacity_and_purge_drain_waits_for_admitted_probes() -> Result<(), String>
{
    let mut f = Fixture::new()?;
    let setup_gate = probe_gate(&f.root, "setup-agent");
    let slot = f.service.slot("local")?.clone();
    let mut gates = HashMap::new();
    for n in 0..SETUP_AND_PROBE_WORKER_LIMIT {
        let sid = format!("probe-{n}");
        gates.insert(sid.clone(), probe_gate(&f.root, &format!("probe-{sid}")));
        registration::register_endpoint(
            &f.service.state,
            &slot,
            &f.service.host_id,
            &json!({"about":"Work"}),
            &json!({"harness":"agent","session_id":sid,"cwd":"/workspace","title":"Work"}),
        )?;
    }
    f.service.invalidate_setup("agent");
    f.service.schedule_probes()?;
    let until = Instant::now() + Duration::from_secs(3);
    while f.calls("probe").len() < SETUP_AND_PROBE_WORKER_LIMIT - 1 {
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(f.service.setup_and_probe_capacity(), 0);
    assert_eq!(
        f.service
            .discovery
            .probes
            .values()
            .filter(|p| p.worker.is_some())
            .count(),
        SETUP_AND_PROBE_WORKER_LIMIT - 1
    );
    // Admission is symmetric: probes occupying the remaining slots also
    // prevent another setup inspection from starting.
    f.service.invalidate_setup("disabled");
    assert!(f.service.setup.inspections["disabled"].worker.is_none());
    release_probe_gate(&setup_gate)?;
    let setup = f
        .service
        .setup
        .inspections
        .get("agent")
        .ok_or("Missing inspection")?;
    while !setup
        .worker
        .as_ref()
        .is_some_and(|(_, worker)| worker.is_finished())
    {
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(1));
    }
    f.service.schedule_probes()?;
    while f.calls("probe").len() < SETUP_AND_PROBE_WORKER_LIMIT {
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(1));
    }
    // The purge owner closes admission under the service lock, then joins outside it.
    f.service.lifecycle.fence_purge();
    for slot in f.service.slots.values() {
        slot.close_and_drain()?;
    }
    let drain = f.service.take_hub_worker_drain();
    assert!(f.service.discovery.probes.is_empty());
    assert!(f.service.hub_workers.events.is_empty());
    assert!(f.service.hub_workers.workers.is_empty());
    f.service.poll()?;
    assert!(f.service.discovery.probes.is_empty());
    let (done, joined) = std::sync::mpsc::channel();
    let joiner = test_worker(move || {
        drain.join();
        done.send(()).unwrap();
    });
    assert!(joined.recv_timeout(Duration::from_millis(40)).is_err());
    for gate in gates.values() {
        release_probe_gate(gate)?;
    }
    joined
        .recv_timeout(Duration::from_secs(3))
        .map_err(|e| e.to_string())?;
    joiner.join().unwrap();
    Ok(())
}

#[test]
fn serves_health_during_setup_and_cleans_up_on_fatal_io() -> Result<(), String> {
    use std::process::{Command, Stdio};
    // The daemon installs process-wide signal handlers. Isolate them from other tests.
    let Some(home) = std::env::var_os("CITO_RUNTIME_TEST_HOME") else {
        let dir = crate::core::hub::TestDirectory(
            std::env::temp_dir().join(format!("cito-runtime-{}", random_uuid_v4())),
        );
        fs::create_dir_all(dir.join("bundled")).unwrap();
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "core::daemon::event_tests::serves_health_during_setup_and_cleans_up_on_fatal_io",
            "--nocapture",
        ])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", &dir.0)
        .env("CITO_RUNTIME_TEST_HOME", &dir.0)
        .env("CITO_BUILTIN_PLUGINS_DIR", dir.join("bundled"))
        .env("CITO_DISABLE_UI", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let output = crate::support::run_command_with_timeout(cmd, Duration::from_secs(15))?
            .ok_or("Daemon cleanup timed out")?;
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        for fault in ["accept", "poll"] {
            let state = dir.join(fault);
            let health: Value = serde_json::from_slice(
                &fs::read(state.join("plugins/agent/health.json"))
                    .map_err(|e| format!("{fault}: setup did not receive /health: {e}"))?,
            )
            .unwrap();
            assert_eq!(health["version"], crate::core::primitives::CITO_VERSION);
            assert_eq!(health["stateDir"], json!(state));
            assert_eq!(health["ok"], true);
            let pid = health["pid"].as_u64().unwrap().try_into().unwrap();
            let start = health["startIdentity"].as_str().unwrap();
            assert_eq!(
                crate::support::same_process_instance(pid, start, pid, start),
                Some(true)
            );
            assert_eq!(health.as_object().unwrap().len(), 5);
            assert!(crate::plugins::read_loopback_secret(&state)?.is_some());
            let migrated = crate::core::login::cache_path(&state, "Work")?;
            assert_eq!(fs::read(migrated).unwrap(), b"legacy");
            assert!(!crate::core::login::cache_path(&state, "work")?.exists());
        }
        return Ok(());
    };
    let home = std::path::PathBuf::from(home);
    for fault in ["accept", "poll"] {
        let state = home.join(fault);
        let plugin = state.join("plugins/agent");
        fs::create_dir_all(&plugin).unwrap();
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let config = NativeConfig {
            state_dir: state.clone(),
            config_path: state.join("config.json"),
            home_dir: home.clone(),
            daemon_port: port,
            user: "alice".into(),
            default_hub: "local".into(),
        };
        fs::write(state.join("oidc-token-Work.json"), "legacy").unwrap();
        let observed = plugin.join("health.json");
        // The inspection cannot finish until the production HTTP handler answers.
        fs::write(plugin.join("plugin.json"), json!({"id":"agent","kind":"agent","displayName":"Agent","command":["python3","./driver.py",port.to_string()]}).to_string()).unwrap();
        fs::write(plugin.join("driver.py"), r#"import http.client, json, pathlib, sys
if json.loads(sys.stdin.readline())['op'] == 'setup_inspect':
    http = http.client.HTTPConnection('127.0.0.1', int(sys.argv[1]), timeout=1.5)
    http.request('GET', '/health')
    response = http.getresponse()
    if response.status == 200: pathlib.Path(__file__).with_name('health.json').write_bytes(response.read())
    http.close()
print(json.dumps(dict(ok=True, configured=False, installed=True, paths=[])))
"#).unwrap();
        let plugins = LoadedPlugins {
            plugins: vec![crate::plugins::parse_manifest_dir(&plugin, false)?],
            rejected_ids: Default::default(),
        };
        let deadline = Instant::now() + Duration::from_secs(4);
        let fail = || observed.exists() || Instant::now() >= deadline;
        let error = run_daemon_inner(
            &config,
            &plugins,
            |listener| {
                if fault == "accept" && fail() {
                    return Err(std::io::Error::other("test failure"));
                }
                listener.accept()
            },
            |fds, due| {
                if fault == "poll" && fail() {
                    return Err("test failure".into());
                }
                crate::support::poll_until(fds, due)
            },
        )
        .unwrap_err();
        assert_eq!(error, format!("{fault}: test failure"));
        assert_eq!(SIGNAL_PIPE.load(Ordering::SeqCst), -1);
        assert!(LocalState::open(&state)?
            .db
            .query("SELECT * FROM daemon_owner", &[])?
            .is_empty());
        assert!(TcpListener::bind(("127.0.0.1", port)).is_ok());
        if fault == "poll" {
            // A permanently readable socket must yield to the shutdown pipe.
            let accepted = std::cell::Cell::new(0);
            run_daemon_inner(
                &config,
                &LoadedPlugins {
                    plugins: vec![],
                    rejected_ids: Default::default(),
                },
                |listener| {
                    accepted.set(accepted.get() + 1);
                    assert!(accepted.get() <= 32, "accept starved the poll tick");
                    let _peer = std::net::TcpStream::connect(listener.local_addr()?)?;
                    listener.accept()
                },
                |_, _| {
                    assert!(accepted.get() > 0);
                    // SAFETY: this daemon has installed its handler in the isolated child.
                    assert_eq!(unsafe { libc::raise(libc::SIGTERM) }, 0);
                    Ok(true)
                },
            )?;
            assert!(TcpListener::bind(("127.0.0.1", port)).is_ok());
        }
    }
    Ok(())
}

#[test]
fn contention_iterations_back_off_after_the_poll_deadline_expires() -> Result<(), String> {
    let service = Mutex::new(());
    let _held = service.lock().unwrap();
    let last_poll = Instant::now() - Duration::from_secs(2);
    let start = Instant::now();
    let mut iterations = 0;
    while start.elapsed() < Duration::from_millis(140) {
        assert!(service.try_lock().is_err());
        crate::support::poll_until(&mut [], Some(poll_deadline(last_poll)))?;
        iterations += 1;
    }
    assert!(
        iterations <= 3,
        "Expired periodic deadline caused {iterations} contention iterations"
    );
    Ok(())
}

#[test]
fn status_refresh_and_caller_share_one_deadline() -> Result<(), String> {
    let mut f = Fixture::new()?;
    // Each provider delay fits the request budget; their sum exceeds it. Leave
    // enough first-stage slack for process startup before asserting both calls.
    fs::write(
        f.root.join("delay"),
        json!({"discover_sessions":0.2,"resolve_caller":1.4}).to_string(),
    )
    .map_err(|e| e.to_string())?;
    let started = Instant::now();
    assert!(f
        .service
        .tool(
            "cito_status",
            &json!({}),
            &json!({"expected_harness":"agent"})
        )
        .is_err());
    assert!(
        started.elapsed() < Duration::from_millis(1900),
        "Provider deadlines stacked: {:?}",
        started.elapsed()
    );
    assert_eq!(f.calls("discover_sessions").len(), 1);
    assert_eq!(f.calls("resolve_caller").len(), 1);
    Ok(())
}

#[test]
fn disconnected_ui_revokes_all_visibility_demand_before_replacement() -> Result<(), String> {
    let mut f = Fixture::new()?;
    f.service.action(&json!({"op":"open_menu"}))?;
    f.service.companion.directory.owner = DirectoryOwner::Legacy;
    f.service.companion.active_settings_hub = Some("local".into());
    let count = f.calls("discover_sessions").len();
    f.service.disconnect_ui();
    assert!(!f.service.companion.menu_open);
    assert!(!f.service.companion.directory_is_open());
    assert!(f.service.companion.active_settings_hub.is_none());
    f.service
        .discovery
        .session_activity
        .as_mut()
        .unwrap()
        .mark_stale("agent");
    f.service.poll()?;
    assert_eq!(f.calls("discover_sessions").len(), count);
    f.service.action(&json!({"op":"open_menu"}))?;
    assert_eq!(f.calls("discover_sessions").len(), count + 1);
    Ok(())
}

#[test]
fn replaced_ui_reader_cannot_restore_visibility_demand() -> Result<(), String> {
    let mut f = Fixture::new()?;
    f.service.shutdown();
    let service = Arc::new(Mutex::new(DaemonService::open(
        &f.service.config,
        &f.service.plugins,
    )?));
    let result = (|| {
        let (old_generation, current_generation) = {
            let mut s = service.lock().unwrap();
            s.set_ui(Arc::new(UiMailbox::default()));
            let old_generation = s.companion.generation;
            s.set_ui(Arc::new(UiMailbox::default()));
            assert!(s.companion.generation > old_generation);
            (old_generation, s.companion.generation)
        };
        // The old reader resumes only after the replacement mailbox is installed.
        for action in [
            json!({"op":"open_menu"}),
            json!({"op":"open_directory"}),
            json!({"op":"open_settings"}),
        ] {
            assert!(
                http_actions::dispatch_action(&service, &action, Some(old_generation)).is_err()
            );
            let s = service.lock().unwrap();
            assert!(!s.companion.menu_open);
            assert!(!s.companion.directory_is_open());
            assert!(s.companion.active_settings_hub.is_none());
        }
        http_actions::dispatch_action(
            &service,
            &json!({"op":"open_menu"}),
            Some(current_generation),
        )?;
        assert!(service.lock().unwrap().companion.menu_open);
        service.lock().unwrap().disconnect_ui();
        assert!(http_actions::dispatch_action(
            &service,
            &json!({"op":"open_menu"}),
            Some(current_generation),
        )
        .is_err());
        assert!(!service.lock().unwrap().companion.menu_open);
        // HTTP control remains independent of the companion connection.
        http_actions::dispatch_action(&service, &json!({"op":"open_menu"}), None)?;
        assert!(service.lock().unwrap().companion.menu_open);
        Ok(())
    })();
    service.lock().unwrap().shutdown();
    result
}

#[test]
fn visibility_close_actions_emit_no_full_snapshot() -> Result<(), String> {
    let mut f = Fixture::new()?;
    f.service.companion.mailbox = Some(Arc::new(UiMailbox::default()));
    for close in ["close_menu", "close_settings", "close_directory"] {
        match close {
            "close_menu" => f.service.companion.menu_open = true,
            "close_settings" => f.service.companion.active_settings_hub = Some("local".into()),
            _ => f.service.companion.directory.owner = DirectoryOwner::Legacy,
        }
        f.service.push_ui();
        f.service.companion.mailbox.take().unwrap().close();
        let mailbox = Arc::new(UiMailbox::default());
        f.service.companion.mailbox = Some(mailbox.clone());
        f.service.action(&json!({"op":close}))?;
        // A close emits a cheap status projection without a correlated snapshot.
        let frame: Value = serde_json::from_slice(&mailbox.next().ok_or("Missing close frame")?)
            .map_err(|e| e.to_string())?;
        assert!(frame.get("activity").is_none(), "{close}: {frame}");
        assert!(frame.get("settings").is_none(), "{close}: {frame}");
        assert!(frame.get("source_op").is_none(), "{close}: {frame}");
    }
    Ok(())
}

#[test]
fn receiver_liveness_uses_authority_without_a_poll_worker() -> Result<(), String> {
    let f = Fixture::new()?;
    assert!(f.service.hub_workers.workers.is_empty());
    let row = f
        .service
        .state
        .active()?
        .into_iter()
        .find(|row| row["harness"] == "human")
        .ok_or("Missing Human attachment")?;
    let id = row["listener_id"].clone();
    assert!(f
        .service
        .live_receivers()?
        .iter()
        .any(|row| row["listener_id"] == id));
    for sql in [
        "UPDATE local_listeners SET principal_id='none#other' WHERE listener_id=?",
        "UPDATE local_listeners SET hub_url='https://other.example.com' WHERE listener_id=?",
    ] {
        f.service.state.db.execute(sql, std::slice::from_ref(&id))?;
        assert!(!f
            .service
            .live_receivers()?
            .iter()
            .any(|row| row["listener_id"] == id));
        f.service.state.db.execute(
            "UPDATE local_listeners SET principal_id=?,hub_url=? WHERE listener_id=?",
            &[
                row["principal_id"].clone(),
                row["hub_url"].clone(),
                id.clone(),
            ],
        )?;
    }
    Ok(())
}

#[test]
fn open_settings_emits_inventory_changes_and_skips_identical_completions() -> Result<(), String> {
    let mut f = Fixture::new()?;
    let mailbox = Arc::new(UiMailbox::default());
    // Startup enrolls Human nodes after starting event readers. Settle their independent
    // revision changes before testing an inventory-only change to the Settings frame.
    for slot in f.service.slots.values() {
        slot.close();
    }
    for event in f.service.hub_workers.events.drain(..) {
        event.join().map_err(|_| "Hub event reader panicked")?;
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let slot = HubClient::new(
        "work".into(),
        json!({"url":format!("http://{}",listener.local_addr().unwrap())}),
        "alice",
        None,
    );
    let ok = json!({"ok":true,"result":{"channels":[]}});
    let server = super::tests::serve_responses(
        listener,
        [
            (200, ok.clone()),
            (200, ok.clone()),
            (503, json!({"message":"Service unavailable"})),
            (200, ok),
        ],
    );
    f.service.slots.insert("work".into(), slot.clone());
    let inventory = f.service.channel_inventory(&slot);
    inventory.refresh(&slot, 0)?;
    f.service.companion.active_settings_hub = Some("work".into());
    f.service.companion.mailbox = Some(mailbox.clone());
    f.service.push_ui();
    assert!(mailbox.next().is_some());
    inventory.refresh(&slot, 1)?;
    f.service.push_ui();
    assert!(mailbox.pending.lock().unwrap().is_empty());
    assert!(inventory.refresh(&slot, 2).is_err());
    f.service.push_ui();
    assert!(!mailbox.pending.lock().unwrap().is_empty());
    let frame: Value = serde_json::from_slice(&mailbox.next().unwrap()).unwrap();
    assert_eq!(frame["op"], "state");
    mailbox.close();
    inventory.refresh(&slot, 3)?;
    server.join().unwrap()?;
    let last = f.service.companion.last_revision.lock().unwrap().clone();
    f.service.push_ui();
    assert_eq!(*f.service.companion.last_revision.lock().unwrap(), last);
    Ok(())
}

#[test]
fn closed_ui_emits_light_status_without_activity_history_or_inventory() -> Result<(), String> {
    let mut f = Fixture::new()?;
    let mailbox = Arc::new(UiMailbox::default());
    f.service.companion.mailbox = Some(mailbox.clone());
    f.service.push_ui();
    let initial: Value = serde_json::from_slice(&mailbox.next().ok_or("Missing initial state")?)
        .map_err(|e| e.to_string())?;
    assert!(initial.get("settings").is_some());
    f.service.state.db.execute("INSERT INTO local_listeners(hub,listener_id,principal_id,hub_url,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status) VALUES('local','target','none#alice','local://','alice','host','host','human','s','','Target','','self','ACTIVE')", &[])?;
    f.service.state.db.execute("INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,hub_url,principal_id) VALUES('local','new','target',1,1,'bob','host','Sender','Work','now',?,'RECEIVED','local://','none#alice')", &[json!(now_ms()+60_000)])?;
    f.service.push_ui();
    let status: Value = serde_json::from_slice(&mailbox.next().ok_or("Missing status state")?)
        .map_err(|e| e.to_string())?;
    assert_eq!(status["op"], "state");
    assert_eq!(status["unread_count"], 1);
    assert_eq!(status["activity_has_any"], true);
    assert!(status.get("activity").is_none());
    assert!(status.get("settings").is_none());
    f.service.companion.menu_open = true;
    f.service.push_ui();
    let full: Value = serde_json::from_slice(&mailbox.next().ok_or("Missing open-surface state")?)
        .map_err(|e| e.to_string())?;
    assert_eq!(full["activity"].as_array().map(Vec::len), Some(1));
    assert!(full.get("settings").is_some());
    Ok(())
}

#[test]
fn directory_reference_breaks_ties_without_reordering_activity_or_mcp() -> Result<(), String> {
    let mut f = Fixture::new()?;
    f.service.mutate_config(|raw| {
        raw["hubs"]["work"]["enabled"] = json!(false);
        Ok(())
    })?;
    f.service.reload_slots()?;
    for session in ["alpha", "beta"] {
        f.service.listen(
            "local",
            &json!({"title":format!("Review {session}"),"about":"Planning notes","scope":"workspace"}),
            &json!({"harness":"agent","session_id":session}),
        )?;
    }
    let directory = |service: &mut DaemonService, query: &str| {
        service
            .action(&json!({"op":"query_directory","hub":"local","harness":"agent","query":query}))
    };
    let before = directory(&mut f.service, "")?;
    let first = &before["peers"][0];
    let second = &before["peers"][1];
    assert!(string(first, "listener_id") < string(second, "listener_id"));
    let bare_id = string(second, "scoped_id");
    assert_eq!(bare_id, string(second, "public_id"));
    for (peer, signal_id, created_at) in [
        (first, "newer", "2026-01-02T00:00:00Z"),
        (second, "older", "2026-01-01T00:00:00Z"),
    ] {
        let listener = f
            .service
            .state
            .listener("local", string(peer, "listener_id"))?
            .ok_or("Missing listener")?;
        assert!(f.service.state.admit(
            "local", &listener,
            &json!({"signal_id":signal_id,"target_generation":listener["binding_generation"],"message":"Review notes","from":{"user":"bob","host_name":"Desktop","harness":"human","principal_id":"none#bob"}}),
            1, created_at, now_ms() + 60_000, &Value::Null,
        )?);
    }
    f.service
        .action(&json!({"op":"record_directory_reference","scoped_id":bare_id}))?;
    assert_eq!(
        f.service.state.directory_mru()?[0]["scoped_id"],
        format!("local:{bare_id}")
    );
    for query in ["", "hub:local scope:workspace", "review"] {
        let page = directory(&mut f.service, query)?;
        assert_eq!(
            page["peers"][0]["listener_id"], second["listener_id"],
            "{page}"
        );
        assert_eq!(
            page["peers"][1]["listener_id"], first["listener_id"],
            "{page}"
        );
        assert_eq!(page["activity"][0]["signal_id"], "newer", "{page}");
        assert_eq!(page["activity"][1]["signal_id"], "older", "{page}");
        let mcp = f.service.tool(
            "cito_find",
            &json!({"query":query,"harness":"agent"}),
            &json!({}),
        )?;
        assert_eq!(
            mcp["listeners"][0]["listener_id"], first["listener_id"],
            "{mcp}"
        );
    }
    let activity = f
        .service
        .action(&json!({"op":"query_directory","mode":"activity","query":"review"}))?;
    assert_eq!(activity["activity"][0]["signal_id"], "newer", "{activity}");
    assert_eq!(activity["activity"][1]["signal_id"], "older", "{activity}");
    Ok(())
}

#[test]
fn closed_settings_poll_gate_preserves_state_changes() -> Result<(), String> {
    let mut f = Fixture::new()?;
    let mailbox = Arc::new(UiMailbox::default());
    f.service.companion.mailbox = Some(mailbox.clone());
    f.service.push_ui();
    assert!(mailbox.next().is_some());
    assert!(!f.service.should_poll_push_ui());
    f.service.state.db.execute(
        "INSERT OR REPLACE INTO daemon_owner VALUES(1,?,?)",
        &[json!(std::process::id()), json!(23456)],
    )?;
    assert!(f.service.should_poll_push_ui());
    f.service.push_ui();
    assert!(mailbox.next().is_some());
    assert!(!f.service.should_poll_push_ui());
    f.service.companion.active_settings_hub = Some("local".into());
    f.service.push_ui();
    assert!(mailbox.next().is_some());
    assert!(f.service.should_poll_push_ui());
    f.service.companion.active_settings_hub = None;
    assert!(f.service.should_poll_push_ui());
    f.service.push_ui();
    assert!(mailbox.next().is_some());
    assert!(!f.service.should_poll_push_ui());
    Ok(())
}

#[test]
fn committed_action_settles_when_snapshot_storage_is_unavailable() -> Result<(), String> {
    let mut f = Fixture::new()?;
    let mailbox = Arc::new(UiMailbox::default());
    f.service.set_ui(mailbox.clone());
    assert!(mailbox.next().is_some());
    // Break an Activity read without preventing the configuration commit.
    f.service.state.db.execute(
        "ALTER TABLE local_signals RENAME TO unavailable_signals",
        &[],
    )?;
    assert!(f.service.snapshot().is_err());
    let action = json!({"op":"setup_set_default_hub","hub":"work","request_id":"default-1"});
    assert_eq!(f.service.action(&action)?["committed"], true);
    assert_eq!(f.service.raw_config()?["default_hub"], "work");
    let frame: Value = serde_json::from_slice(
        &mailbox
            .pending
            .lock()
            .unwrap()
            .pop_front()
            .ok_or("Missing completion receipt")?
            .1,
    )
    .map_err(|err| err.to_string())?;
    assert_eq!(
        frame,
        json!({"op":"state","ok":true,"committed":true,"request_id":"default-1","source_op":"setup_set_default_hub",
            "operation":"setup_set_default_hub","target":{"hub":"work"},"receipt_authority":null,
            "maintenance_warning":"App database is unavailable. Check the app and its data location."})
    );
    f.service.state.db.execute(
        "ALTER TABLE unavailable_signals RENAME TO local_signals",
        &[],
    )?;
    f.service.push_ui();
    let next: Value = serde_json::from_slice(
        &mailbox
            .pending
            .lock()
            .unwrap()
            .pop_front()
            .ok_or("Missing recovered state")?
            .1,
    )
    .map_err(|err| err.to_string())?;
    assert_eq!(next["hub"], "work");
    assert!(next.get("request_id").is_none());
    Ok(())
}

#[test]
fn reload_inherits_only_matching_authorities_and_retires_their_observations() -> Result<(), String>
{
    let mut f = Fixture::new()?;
    let secondary = TestEngine(HubEngine::open(&f.root.join("secondary"))?);
    let endpoint =
        secondary.start_server("127.0.0.1", 0, HubAuth::new("none", None, None, None)?)?;
    let local = f.service.slot("local")?.clone();
    f.service.mutate_config(|raw| {
        raw["hubs"]["work"]["authMode"] = json!("token");
        raw["hubs"]["work"]["token"] = json!("first-token");
        Ok(())
    })?;
    f.service.reload_slots()?;
    for (field, value, retained) in [
        ("autoListen", json!(true), true),
        ("token", json!("second-token"), false),
        ("authMode", json!("none"), false),
        ("user", json!("bob"), false),
        ("url", json!(format!("http://{}", endpoint.address)), false),
    ] {
        let old = f.service.slot("work")?.clone();
        old.directory()?;
        let inventory = f.service.channel_inventory(&old);
        f.service.poll()?;
        assert!(f
            .service
            .hub_workers
            .hubs
            .get("work")
            .is_some_and(|hub| hub.observations.contains_key(&HubWorker::Directory)));
        f.service.mutate_config(|raw| {
            raw["hubs"]["work"][field] = value;
            Ok(())
        })?;
        f.service.reload_slots()?;
        let current = f.service.slot("work")?;
        assert_eq!(
            Arc::ptr_eq(&old.closed, &current.closed),
            retained,
            "{field}"
        );
        assert_eq!(old.closed.load(Ordering::Acquire), !retained, "{field}");
        assert_eq!(
            f.service
                .hub_workers
                .hubs
                .get("work")
                .is_some_and(|hub| hub.observations.contains_key(&HubWorker::Directory)),
            retained,
            "{field}"
        );
        assert_eq!(
            f.service
                .hub_workers
                .hubs
                .get("work")
                .and_then(|hub| hub.channel_inventory.as_ref())
                .is_some_and(|cached| Arc::ptr_eq(cached, &inventory)),
            retained,
            "{field}"
        );
        assert!(Arc::ptr_eq(&local.closed, &f.service.slot("local")?.closed));
    }
    Ok(())
}

#[test]
fn hub_projection_reuses_the_captured_authorization_and_human_observation() -> Result<(), String> {
    let mut f = Fixture::new()?;
    let engine = TestEngine(HubEngine::open(&f.root.join("protected"))?);
    let token_auth = |token: &str| HubAuth::new("token", Some(token.to_owned()), None, None);
    let server = engine.start_server("127.0.0.1", 0, token_auth("first-token")?)?;
    f.service.mutate_config(|raw| {
        raw["hubs"]["work"] = json!({"url":format!("http://{}", server.address),"authMode":"token","token":"first-token"});
        Ok(())
    })?;
    f.service.reload_slots()?;
    if let Some(worker) = f
        .service
        .hub_workers
        .workers
        .remove(&("work".into(), HubWorker::AutoHuman))
    {
        worker.join().unwrap();
    }
    f.service.listen(
        "work",
        &json!({"about":"Review"}),
        &json!({"harness":"agent","session_id":"review"}),
    )?;
    let slot = f.service.slot("work")?;
    let sender = HubClient::new("work".into(), slot.config.clone(), "bob", None);
    sender.human_request("human_device_attach", &json!({"channel_id":"second:human","host_id":"second","host_name":"Laptop","binding_generation":1,"owner_token":"fixture"}))?;
    let directory = slot.directory()?;
    let bob = directory
        .iter()
        .find(|row| row["owner_user"] == "bob")
        .ok_or("Missing sender")?;
    let alice = super::super::registration::local_node(&f.service.state, slot, "human", "default")?
        .ok_or("Missing receiving listener")?;
    let signal = json!({"signal_id":"sample-signal","message":"Hello","from":{"principal_id":bob["principal_id"],"listener_id":bob["listener_id"],"harness":"human","user":"bob","host_name":"Laptop","about":bob["about"]}});
    assert!(f.service.state.admit(
        "work",
        &alice,
        &signal,
        1,
        "2026-01-01T00:00:00Z",
        now_ms() + 60_000,
        &Value::Null
    )?);
    f.service.reconcile_management_locked(slot)?;
    f.service.refresh_management_projection(slot)?;
    f.service
        .refresh_management_projection(f.service.slot("local")?)?;
    let samples = f.service.hub_samples(false);
    let replacement = crate::core::hub::PreparedHubServer::prepare(
        server.address,
        Arc::new(token_auth("second-token")?),
        Some(&server),
    )?;
    drop(server);
    let _replacement = replacement.start(&engine);
    assert!(slot.rpc("human_channels_list", &json!({})).is_err());
    assert_eq!(slot.connection_status(), "auth_required");
    for (snapshot, status, auth_valid, human_state) in [
        (
            f.service.snapshot_from(&samples, false)?,
            "connected",
            true,
            "current",
        ),
        (f.service.snapshot()?, "auth_required", false, "stale"),
    ] {
        let observed = snapshot["approvals_observed_authorities"]
            .as_array()
            .unwrap();
        assert!(observed.contains(&f.service.hub_authority(f.service.slot("local")?)));
        assert_eq!(
            observed.contains(&f.service.hub_authority(slot)),
            auth_valid
        );
        let agent = snapshot["listeners"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["hub"] == "work" && row["session_id"] == "review")
            .ok_or("Missing retained local agent")?;
        for control in ["can_pin", "can_stop"] {
            assert_eq!(agent[control], true, "{control}: {status}");
        }
        assert_eq!(agent["can_rename"], auth_valid);
        assert_eq!(agent["can_message"], auth_valid);
        assert_eq!(agent["can_set_scope"], false);
        let activity = &snapshot["activity"][0];
        assert_eq!(activity["signal_id"], "sample-signal");
        assert_eq!(activity["can_reply"], auth_valid);
        assert_eq!(activity["for_me"], true);
        assert!(activity["target_display_address"].is_string());
        assert_eq!(activity["from_about"], "Human");
        for hubs in [&snapshot["hubs"], &snapshot["settings"]["hubs"]] {
            let work = hubs
                .as_array()
                .unwrap()
                .iter()
                .find(|hub| hub["name"] == "work")
                .unwrap();
            assert_eq!(work["status"], status);
            assert_eq!(work["capabilities"]["status"], status);
            assert_eq!(work["capabilities"]["auth_valid"], auth_valid);
            for field in ["trusted_manager", "management_policy", "active_grant_count"] {
                assert_eq!(work.get(field).is_some(), auth_valid, "{field}");
            }
            assert_eq!(work["human_state_status"], human_state);
            assert_eq!(work["human_about"], "Human");
            assert_eq!(work["can_login"], false);
        }
    }
    Ok(())
}

#[test]
fn embedded_hub_rows_project_observed_management_summary() -> Result<(), String> {
    let mut f = Fixture::new()?;
    for policy in ["ask", "off"] {
        f.service
            .action(&json!({"op":"management_policy","hub":"local","policy":policy}))?;
        let snapshot = f.service.snapshot()?;
        for rows in [&snapshot["hubs"], &snapshot["settings"]["hubs"]] {
            let rows = rows.as_array().unwrap();
            let local = rows.iter().find(|row| row["name"] == "local").unwrap();
            assert_eq!(local["management_policy"], policy);
            assert_eq!(local["trusted_manager"], false);
            assert_eq!(local["active_grant_count"], 0);
            let remote = rows.iter().find(|row| row["name"] == "work").unwrap();
            assert!(remote.get("management_policy").is_none());
            assert!(remote.get("trusted_manager").is_none());
            assert!(remote.get("active_grant_count").is_none());
        }
    }
    Ok(())
}

#[test]
fn disabled_hub_preserves_active_settings_hub() -> Result<(), String> {
    let mut f = Fixture::new()?;
    let retired = f.service.slot("work")?.clone();
    f.service.channel_inventory(&retired);
    f.service.poll()?;
    let directory = ("work".to_owned(), HubWorker::Directory);
    assert!(f
        .service
        .hub_workers
        .hubs
        .get("work")
        .is_some_and(|hub| hub.observations.contains_key(&HubWorker::Directory)));
    f.service.companion.active_settings_hub = Some("work".into());
    f.service
        .action(&json!({"op":"setup_toggle_hub","hub":"work","enabled":false}))?;
    assert!(retired.closed.load(Ordering::Acquire));
    assert!(!f
        .service
        .hub_workers
        .hubs
        .get("work")
        .is_some_and(|hub| hub.observations.contains_key(&HubWorker::Directory)));
    assert!(!f.service.hub_workers.workers.contains_key(&directory));
    assert!(f
        .service
        .hub_workers
        .hubs
        .get("work")
        .and_then(|hub| hub.channel_inventory.as_ref())
        .is_none());
    assert_eq!(
        f.service.companion.active_settings_hub.as_deref(),
        Some("work")
    );
    f.service.reload_slots()?;
    assert_eq!(
        f.service.companion.active_settings_hub.as_deref(),
        Some("work")
    );
    let settings = f.service.snapshot()?["settings"].clone();
    assert_eq!(settings["settings_hub"], "work");
    assert_eq!(settings["channels"], json!([]));
    f.service
        .action(&json!({"op":"hub_action","hub":"work","action":"disconnect"}))?;
    assert_eq!(
        f.service.companion.active_settings_hub.as_deref(),
        Some("work")
    );
    f.service
        .action(&json!({"op":"setup_remove_hub","hub":"work"}))?;
    assert!(f.service.companion.active_settings_hub.is_none());
    Ok(())
}

#[test]
fn dispatcher_legacy_directory_cannot_supersede_a_held_companion_find() -> Result<(), String> {
    use std::{
        io::{BufReader, Read},
        net::TcpListener,
        sync::mpsc,
    };
    let mut f = Fixture::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let mut config = f.service.slot("work")?.config.clone();
    config["url"] = json!(format!(
        "http://{}",
        listener.local_addr().map_err(|e| e.to_string())?
    ));
    f.service.shutdown();
    let mut daemon = DaemonService::open(&f.service.config, &f.service.plugins)?;
    // The HTTP sibling reconciles actual saved profiles. Keep the fixture's
    // held slot consistent with disk rather than creating real authority churn.
    daemon.mutate_config(|raw| {
        raw["hubs"]["work"]["url"] = config["url"].clone();
        Ok(())
    })?;
    let hub = crate::core::transport::HubClient::new("work".into(), config, "alice", None);
    if let Some(old) = daemon.slots.insert("work".into(), hub) {
        old.close();
    }
    daemon.state.db.execute("INSERT INTO local_listeners(hub,listener_id,principal_id,hub_url,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status) VALUES('local','inbox','none#alice','local://','alice','desktop','Desktop','human','default','','Inbox','','self','ACTIVE')", &[])?;
    daemon.state.db.transaction(|db| {
        for seq in 1..=82 {
            db.execute("INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,hub_url,principal_id) VALUES('local',?,'inbox',?,1,'bob','studio','Sender',?,'2030-01-01T00:00:00Z',?,'RECEIVED','local://','none#alice')", &[
                json!(format!("note-{seq}")), json!(seq), json!(if seq == 82 { "worksheet" } else { "other cafe\u{301}" }), json!(now_ms() + 60_000),
            ])?;
        }
        Ok(())
    })?;
    let mailbox = Arc::new(UiMailbox::default());
    daemon.set_ui(mailbox.clone());
    let generation = daemon.companion.generation;
    let service = Arc::new(Mutex::new(daemon));
    let (entered, ready) = mpsc::channel();
    let (release, resume) = mpsc::channel::<()>();
    let window = Duration::from_secs(3);
    let server = super::test_worker(move || -> Result<(), String> {
        let mut finds = 0;
        for _ in 0..12 {
            let mut stream = crate::core::http_boundary::accept_test_client(&listener)?;
            stream
                .set_read_timeout(Some(window))
                .map_err(|e| e.to_string())?;
            let mut reader = BufReader::new(&mut stream);
            let head = crate::core::http_boundary::read_head(&mut reader, 16384)
                .map_err(|(_, error)| error)?;
            let mut bytes = vec![0; head.length];
            reader.read_exact(&mut bytes).map_err(|e| e.to_string())?;
            let request: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
            match request["op"].as_str() {
                Some("kv_get") => respond(
                    &mut stream,
                    200,
                    &json!({"ok":true,"result":{"value":null}}),
                ),
                Some("kv_snapshot") => {
                    entered.send(()).map_err(|e| e.to_string())?;
                    resume.recv_timeout(window).map_err(|e| e.to_string())?;
                    respond(
                        &mut stream,
                        200,
                        &json!({"ok":true,"result":{"entries":[]}}),
                    );
                    finds += 1;
                    if finds == 3 {
                        return Ok(());
                    }
                }
                _ => return Err(format!("Unexpected fixture RPC: {request}")),
            }
        }
        Err("Expected three held Find calls".into())
    });
    let reached_hub = || ready.recv_timeout(window).map_err(|e| e.to_string());
    let release_hub = || release.send(()).map_err(|e| e.to_string());
    let join_find = || -> Result<(), String> {
        let worker = service
            .lock()
            .map_err(|_| "Daemon lock poisoned")?
            .companion
            .directory_worker
            .take();
        if let Some(worker) = worker {
            worker.join().map_err(|_| "Directory worker panicked")?;
        }
        Ok(())
    };
    let run = |action: &Value, owner| http_actions::dispatch_action(&service, action, owner);
    let snapshot = || run(&json!({"op":"get_snapshot","read_only":true}), None);
    let inbox = json!({"op":"query_directory","mode":"activity","hub":"","filter":"me","query":"worksheet"});
    let legacy_inbox = run(&inbox, None)?;
    assert_eq!(legacy_inbox["op"], "directory");
    assert_eq!(legacy_inbox["activity_total"], 1);
    assert_eq!(snapshot()?["activity_query"], "worksheet");
    // Identical bytes on an attached mailbox, but only generation-bearing
    // ingress owns the visit. No Find has been sent yet.
    let mut companion_request = inbox.clone();
    companion_request["request_id"] = json!("7");
    let activity = run(&companion_request, Some(generation))?;
    assert_eq!(activity["activity"], legacy_inbox["activity"]);
    let http_page = || -> Result<(), String> {
        let query = "  cafe\u{301} ";
        let head = json!({"op":"query_directory","mode":"activity","hub":"local","filter":"unread","query":query,"request_id":91});
        let first = run(&head, None)?;
        assert_eq!(first["op"], "directory");
        assert_eq!(first["request_id"], json!(91));
        assert_eq!(first["query"], query);
        assert_eq!(first["activity_query"], query);
        assert_eq!(first["activity_hub"], "local");
        assert_eq!(first["activity_filter"], "unread");
        assert_eq!(first["activity_total"], 81);
        assert_eq!(first["activity_unread_count"], 81);
        assert_eq!(first["unread_count"], 82);
        assert_eq!(first["activity_offset"], 0);
        assert_eq!(first["activity_next_offset"], 80);
        assert!(first["activity_snapshot"].is_string());
        let bulk = &first["activity_bulk"];
        assert_eq!(bulk["version"], 1);
        assert_eq!(bulk["mark_read_count"], 81);
        assert_eq!(
            bulk["mark_read_accounts"],
            json!([{"hub":"local","user":"alice","principal_id":"none#alice"}])
        );
        assert_eq!(bulk["clear_history_accounts"], bulk["mark_read_accounts"]);
        assert!(
            bulk["mark_read_snapshot"].is_string() && bulk["clear_history_snapshot"].is_string()
        );
        let mut next = head;
        next["request_id"] = json!(92);
        next["activity_offset"] = first["activity_next_offset"].clone();
        next["activity_snapshot"] = first["activity_snapshot"].clone();
        let last = run(&next, None)?;
        assert_eq!(last["op"], "directory");
        assert_eq!(last["request_id"], json!(92));
        assert_eq!(last["activity_offset"], 80);
        assert!(last["activity_next_offset"].is_null());
        for field in [
            "activity_hub",
            "activity_filter",
            "activity_query",
            "activity_total",
            "activity_unread_count",
            "unread_count",
            "activity_snapshot",
            "activity_bulk",
        ] {
            assert_eq!(last[field], first[field], "{field}");
        }
        let mut ids: Vec<_> = [&first, &last]
            .into_iter()
            .flat_map(|page| {
                page["activity"].as_array().unwrap().iter().map(|row| {
                    assert_eq!(row["for_me"], true);
                    assert_eq!(row["unread"], true);
                    row["seq"].as_u64().unwrap()
                })
            })
            .collect();
        assert_eq!(first["activity"].as_array().unwrap().len(), 80);
        assert_eq!(last["activity"].as_array().unwrap().len(), 1);
        ids.sort_unstable();
        assert_eq!(ids, (1..=81).collect::<Vec<_>>());
        next["request_id"] = json!(93);
        next["activity_snapshot"] = json!("bad token");
        assert!(run(&next, None).unwrap_err().starts_with("INVALID_INPUT:"));
        let still = snapshot()?;
        for field in [
            "activity_hub",
            "activity_filter",
            "activity_query",
            "activity",
            "activity_snapshot",
            "activity_bulk",
            "activity_total",
            "activity_unread_count",
            "unread_count",
        ] {
            assert_eq!(still[field], activity[field], "{field}");
        }
        Ok(())
    };
    let outcome = (|| -> Result<(), String> {
        run(&json!({"op":"close_directory"}), None)?;
        http_page()?;
        run(
            &json!({"op":"open_directory","hub":"work","query":"review","request_id":7}),
            Some(generation),
        )?;
        reached_hub()?;
        let legacy = run(
            &json!({"op":"query_directory","hub":"local","query":"legacy","request_id":94}),
            None,
        )?;
        assert_eq!(legacy["op"], "directory");
        assert_eq!(legacy["request_id"], json!(94));
        assert_eq!(legacy["hub"], "local");
        assert_eq!(legacy["query"], "legacy");
        http_page()
    })();
    release_hub()?;
    join_find()?;
    let mut frames = Vec::new();
    while !mailbox.pending.lock().unwrap().is_empty() {
        if let Some(bytes) = mailbox.next() {
            frames.push(serde_json::from_slice::<Value>(&bytes).map_err(|e| e.to_string())?);
        }
    }
    outcome?;
    assert_eq!(snapshot()?["activity_query"], "worksheet");
    run(&json!({"op":"close_directory"}), Some(generation))?;
    assert_eq!(snapshot()?["activity_query"], "");
    let legacy = run(
        &json!({"op":"query_directory","mode":"activity","hub":"local","query":"other","request_id":95}),
        None,
    )?;
    assert_eq!(legacy["activity_total"], 81);
    let attached = snapshot()?;
    assert_eq!(attached["activity_query"], "other");
    let delivered = mailbox
        .pending
        .lock()
        .unwrap()
        .iter()
        .find_map(|(_, bytes)| {
            let frame: Value = serde_json::from_slice(bytes).unwrap();
            (frame["request_id"] == json!(95)).then_some(frame)
        })
        .ok_or("Missing legacy Activity page on the attached mailbox")?;
    // The companion adds display fields; both transports must carry the same page.
    for field in [
        "op",
        "request_id",
        "query",
        "activity_hub",
        "activity_filter",
        "activity_total",
        "activity_snapshot",
    ] {
        assert_eq!(delivered[field], legacy[field], "{field}");
    }
    assert_eq!(delivered["op"], "directory");
    assert_eq!(
        delivered["activity_snapshot"],
        attached["activity_snapshot"]
    );
    let delivered_rows = delivered["activity"]
        .as_array()
        .ok_or("Missing delivered rows")?;
    let legacy_rows = legacy["activity"]
        .as_array()
        .ok_or("Missing readback rows")?;
    assert_eq!(delivered_rows.len(), 80);
    assert_eq!(delivered_rows.len(), legacy_rows.len());
    for (delivered, legacy) in delivered_rows.iter().zip(legacy_rows) {
        for field in ["hub", "signal_id", "seq", "message", "unread"] {
            assert_eq!(delivered[field], legacy[field], "{field}");
        }
    }
    let shared = service.clone();
    let late = super::test_worker(move || {
        http_actions::dispatch_action(
            &shared,
            &json!({"op":"query_directory","hub":"work","query":"late","request_id":96}),
            None,
        )
    });
    reached_hub()?;
    run(&inbox, Some(generation))?;
    run(&json!({"op":"close_directory"}), Some(generation))?;
    let reopened = run(
        &json!({"op":"open_directory","mode":"activity","hub":"local","filter":"unread","query":"worksheet","request_id":"96"}),
        None,
    )?;
    release_hub()?;
    let late = late.join().map_err(|_| "Legacy Find panicked")??;
    assert_eq!(late["op"], "directory");
    assert_eq!(late["request_id"], json!(96));
    assert_eq!(late["query"], "late");
    assert_eq!(
        snapshot()?["activity_snapshot"],
        reopened["activity_snapshot"]
    );
    let visits: Vec<Value> = mailbox
        .pending
        .lock()
        .unwrap()
        .iter()
        .map(|(_, bytes)| serde_json::from_slice(bytes).unwrap())
        .filter(|frame: &Value| {
            frame["request_id"] == json!(96) || frame["request_id"] == json!("96")
        })
        .collect();
    assert_eq!(visits.len(), 1);
    assert_eq!(visits[0]["request_id"], json!("96"));
    assert_eq!(visits[0]["op"], "directory");
    assert_eq!(
        visits[0]["activity_snapshot"],
        reopened["activity_snapshot"]
    );

    run(&inbox, Some(generation))?;
    run(
        &json!({"op":"query_directory","hub":"work","query":"replaced","request_id":97}),
        Some(generation),
    )?;
    reached_hub()?;
    let replacement = Arc::new(UiMailbox::default());
    service.lock().unwrap().set_ui(replacement.clone());
    release_hub()?;
    join_find()?;
    server.join().map_err(|_| "Directory fixture panicked")??;
    assert!(mailbox.closed.load(Ordering::Acquire));
    assert_eq!(snapshot()?["activity_query"], "");
    run(
        &json!({"op":"query_directory","mode":"activity","hub":"local","query":"other","request_id":98}),
        None,
    )?;
    let replaced: Vec<_> = replacement
        .pending
        .lock()
        .unwrap()
        .iter()
        .filter_map(|(_, bytes)| {
            let frame: Value = serde_json::from_slice(bytes).unwrap();
            (!frame["request_id"].is_null()).then_some(frame["request_id"].clone())
        })
        .collect();
    assert_eq!(replaced, [json!(98)]);
    assert_eq!(snapshot()?["activity_query"], "other");
    service.lock().unwrap().shutdown();
    let correlated: Vec<_> = frames
        .iter()
        .filter(|frame| !frame["request_id"].is_null())
        .collect();
    assert_eq!(correlated.len(), 2, "{correlated:?}");
    for frame in &correlated {
        assert_eq!(frame["op"], "directory");
    }
    assert_eq!(correlated[0]["activity_total"], 1);
    assert_eq!(correlated[0]["activity"][0]["signal_id"], "note-82");
    assert_eq!(correlated[0]["activity"][0]["message"], "worksheet");
    assert_eq!(
        correlated[0]["activity_snapshot"],
        activity["activity_snapshot"]
    );
    assert_eq!(
        correlated[1]["query_outcome"]["status"], "ok",
        "{correlated:?}"
    );
    assert_eq!(
        (
            &correlated[0]["request_id"],
            &correlated[0]["activity_query"]
        ),
        (&json!("7"), &json!("worksheet"))
    );
    assert_eq!(
        (
            &correlated[1]["request_id"],
            &correlated[1]["query"],
            &correlated[1]["hub"]
        ),
        (&json!(7), &json!("review"), &json!("work")),
        "{correlated:?}"
    );
    Ok(())
}

#[test]
fn invalid_legacy_directory_open_leaves_directory_closed() -> Result<(), String> {
    let mut f = Fixture::new()?;
    f.service.shutdown();
    let daemon = DaemonService::open(&f.service.config, &f.service.plugins)?;
    let service = Arc::new(Mutex::new(daemon));
    let dispatch = |action| http_actions::dispatch_action(&service, &action, None);
    assert!(!service.lock().unwrap().companion.directory_is_open());
    let error =
        dispatch(json!({"op":"open_directory","hub":"work","harness_mode":"invalid"})).unwrap_err();
    let mut daemon = service.lock().unwrap();
    let open = daemon.companion.directory_is_open();
    daemon.shutdown();
    assert!(error.starts_with("INVALID_INPUT:"), "{error}");
    assert!(!open, "Rejected Directory request left the surface open");
    Ok(())
}

#[test]
fn ui_directory_open_is_async_and_superseded_without_blocking_close_directory() -> Result<(), String>
{
    held_companion_find_is_superseded(None)
}

#[test]
fn ui_directory_activity_supersedes_in_flight_and_queued_find() -> Result<(), String> {
    for queued in [false, true] {
        held_companion_find_is_superseded(Some(queued))?;
    }
    Ok(())
}

fn held_companion_find_is_superseded(
    activity_with_queued_find: Option<bool>,
) -> Result<(), String> {
    use std::io::{BufReader, Read};
    let mut f = Fixture::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let url = format!("http://{}", listener.local_addr().unwrap());
    let mut cfg = f.service.slot("work")?.config.clone();
    cfg["url"] = json!(url);
    f.service.shutdown();
    let service = Arc::new(Mutex::new(DaemonService::open(
        &f.service.config,
        &f.service.plugins,
    )?));
    let (ui_gen, mailbox) = {
        let mut s = service.lock().unwrap();
        let client = HubClient::new("work".into(), cfg, "alice", None);
        let old = s.slots.insert("work".into(), client).unwrap();
        old.close();
        let mailbox = Arc::new(UiMailbox::default());
        s.set_ui(mailbox.clone());
        while !mailbox.pending.lock().unwrap().is_empty() {
            let _ = mailbox.next();
        }
        (s.companion.generation, mailbox)
    };
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let server = super::test_worker(move || -> Result<TcpListener, String> {
        let mut stream = crate::core::http_boundary::accept_test_client(&listener)?;
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .map_err(|e| e.to_string())?;
        let mut reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
        let head = crate::core::http_boundary::read_head(&mut reader, 16384).map_err(|(_, e)| e)?;
        let mut bytes = vec![0; head.length];
        reader.read_exact(&mut bytes).map_err(|e| e.to_string())?;
        let request: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        assert_eq!(request["op"], "kv_snapshot");
        entered_tx.send(()).map_err(|e| e.to_string())?;
        let _ = release_rx.recv_timeout(Duration::from_secs(3));
        respond(
            &mut stream,
            200,
            &json!({"ok":true,"result":{"entries":[]}}),
        );
        Ok(listener)
    });
    let start = Instant::now();
    http_actions::dispatch_action(
        &service,
        &json!({"op":"open_directory","hub":"work","request_id":"open-1"}),
        Some(ui_gen),
    )?;
    assert!(
        start.elapsed() < Duration::from_millis(300),
        "open_directory blocked UI pipe reader: {:?}",
        start.elapsed()
    );
    entered_rx
        .recv_timeout(Duration::from_secs(3))
        .map_err(|e| e.to_string())?;
    if activity_with_queued_find == Some(true) {
        http_actions::dispatch_action(
            &service,
            &json!({"op":"query_directory","hub":"work","query":"queued","request_id":"queued"}),
            Some(ui_gen),
        )?;
    }
    let switch_to_activity = activity_with_queued_find.is_some();
    let transition = if switch_to_activity {
        json!({"op":"query_directory","mode":"activity","query":"inbox","request_id":"activity"})
    } else {
        json!({"op":"close_directory"})
    };
    let transition_start = Instant::now();
    http_actions::dispatch_action(&service, &transition, Some(ui_gen))?;
    assert!(
        transition_start.elapsed() < Duration::from_millis(300),
        "Directory transition blocked behind open_directory: {:?}",
        transition_start.elapsed()
    );
    release_tx.send(()).map_err(|e| e.to_string())?;
    let listener = server.join().unwrap()?;
    let worker = service.lock().unwrap().companion.directory_worker.take();
    if let Some(worker) = worker {
        worker.join().unwrap();
    }
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    assert!(
        matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
        "Superseded Find sent another Hub RPC"
    );
    assert_eq!(
        service.lock().unwrap().companion.directory_is_open(),
        switch_to_activity
    );
    let mut activity_pages = 0;
    while !mailbox.pending.lock().unwrap().is_empty() {
        let frame: Value = serde_json::from_slice(&mailbox.next().unwrap()).unwrap();
        assert_ne!(frame["request_id"], "open-1", "{frame}");
        assert_ne!(frame["request_id"], "queued", "{frame}");
        if frame["op"] == "directory" {
            activity_pages += 1;
            assert_eq!(frame["request_id"], "activity", "{frame}");
            assert_eq!(frame["activity_query"], "inbox", "{frame}");
        }
    }
    assert_eq!(activity_pages, usize::from(switch_to_activity));
    // Keep the profile enabled but retire its slot before a new query is
    // admitted. No remote read can occur, and this is not a healthy empty page.
    {
        let mut s = service.lock().unwrap();
        s.remove_slot("work")?;
    }
    http_actions::dispatch_action(
        &service,
        &json!({"op":"query_directory","query":"hub:work","request_id":"missing-slot"}),
        Some(ui_gen),
    )?;
    let worker = service.lock().unwrap().companion.directory_worker.take();
    if let Some(worker) = worker {
        worker.join().unwrap();
    }
    let mut received = false;
    while !mailbox.pending.lock().unwrap().is_empty() {
        let frame: Value = serde_json::from_slice(&mailbox.next().unwrap()).unwrap();
        if frame["request_id"] == "missing-slot" {
            received = true;
            assert_eq!(frame["effective_scope"]["hubs"], json!(["work"]));
            assert_eq!(frame["effective_scope"]["searched_hubs"], json!([]));
            assert_eq!(frame["query_outcome"]["status"], "missing_slot");
            assert_eq!(frame["hub_outcomes"][0]["status"], "missing_slot");
        }
    }
    assert!(received, "Missing query receipt");
    service.lock().unwrap().shutdown();
    Ok(())
}
