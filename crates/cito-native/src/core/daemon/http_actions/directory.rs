//! Coalesced Directory queries, Activity selection and correlated results.
use super::*;
use super::super::ActivitySelector;

pub(super) fn export_hub_invite(
    hub: &str,
    profile: &Value,
    action: &Value,
) -> Result<Value, String> {
    let include_token = action.get("include_token").map_or(Ok(false), |value| {
        value
            .as_bool()
            .ok_or("INVALID_INPUT: include_token must be a boolean")
    })?;
    let auth_mode = crate::core::hub::configured_auth_mode(profile)
        .ok_or("INVALID_INPUT: Hub authentication mode is unknown")?;
    let export = crate::core::config::format_hub_invite(
        configured_hub_url(profile),
        auth_mode,
        profile["token"].as_str(),
        include_token,
    )?;
    Ok(
        json!({"hub":hub,"invite":export.invite,"notice":export.notice,
        "auth_mode":auth_mode,"includes_token":auth_mode == "token" && include_token}),
    )
}

pub(in crate::core::daemon) struct DirectoryRequest {
    generation: u64,
    owner: Arc<()>,
    action: Value,
    work: ToolCall,
    scope: super::super::projection::DirectoryScope,
}

impl DirectoryRequest {
    fn is_current(&self, service: &DaemonService) -> bool {
        service.check_action(Some(self.generation)).is_ok()
            && service
                .companion
                .directory_request
                .as_ref()
                .is_some_and(|owner| Arc::ptr_eq(owner, &self.owner))
    }
}

#[derive(Clone, Copy)]
pub(super) enum DirectoryDelivery {
    Companion,
    Legacy { publish: bool },
}

pub(super) fn run_directory_action(
    service: &Arc<Mutex<DaemonService>>,
    request: &DirectoryRequest,
) {
    let action = &request.action;
    let outcome = (|| -> Result<(), String> {
        let access = {
            let guard = service.lock().map_err(|_| "Daemon lock poisoned")?;
            if !request.is_current(&guard) {
                return Ok(());
            }
            // Periodic maintenance owns slot reconciliation. Keystrokes use
            // the installed authority and recheck it before publishing.
            guard.access.clone()
        };
        let work = &request.work;
        let mut result = run_captured(service, access.clone(), work);
        let guard = service.lock().map_err(|_| "Daemon lock poisoned")?;
        if !request.is_current(&guard) {
            return Ok(());
        }
        if !work.revalidate(&guard, &access, result.as_mut().ok()) {
            return Err(STALE_HUB.into());
        }
        if let ToolCall::Find { harness, .. } = work {
            guard.find_result(
                action,
                harness.as_deref(),
                &request.scope,
                result,
                DirectoryDelivery::Companion,
            )?;
        }
        // Publication already checks the last emitted revision. Do not
        // project it again here before it can be used to assemble the frame.
        guard.push_ui();
        Ok(())
    })();
    if let Err(error) = outcome {
        if let Ok(guard) = service.lock() {
            if request.is_current(&guard) {
                let mut frame = json!({"op":"error","ok":false,"committed":false,"error":error,"source_op":action["op"],"request_id":action["request_id"],"hub":action["hub"]});
                correlate_receipt(&mut frame, action, action["hub"].as_str(), Value::Null);
                guard.emit(frame);
                guard.push_ui();
            }
        }
    }
    wake_daemon();
}

/// Legacy Directory controls have their own readback, but may publish to the
/// mailbox only within the legacy visit captured before any Hub work.
pub(super) fn run_legacy_directory_action<S: std::borrow::BorrowMut<DaemonService>>(
    service: &Mutex<S>,
    action: &Value,
    report_error: bool,
) -> Result<Value, String> {
    let mut guard = service.lock().map_err(|_| "Daemon lock poisoned")?;
    let daemon = (*guard).borrow_mut();
    let visit = daemon.companion.legacy_directory_visit();
    let delivery = |daemon: &DaemonService| DirectoryDelivery::Legacy {
        publish: visit.is_some() && daemon.companion.legacy_directory_visit() == visit,
    };
    let result = if let Err(error) = daemon.check_action(None) {
        Err(error)
    } else if action["mode"] == "activity" {
        daemon.activity_directory_result(action, delivery(daemon))
    } else {
        let prepared = daemon.reload_current().and_then(|()| {
            if visit.is_some() {
                daemon.companion.directory_open = true;
                daemon.refresh_directory_discovery(action);
            }
            daemon.prepare_directory_call(action)
        });
        match prepared {
            Err(error) => Err(error),
            Ok((work, scope)) => {
                let access = daemon.access.clone();
                drop(guard);
                let mut result = run_captured(service, access.clone(), &work);
                guard = service.lock().map_err(|_| "Daemon lock poisoned")?;
                let daemon = (*guard).borrow_mut();
                if daemon.check_action(None).is_err() || !work.revalidate(daemon, &access, result.as_mut().ok()) {
                    Err(STALE_HUB.into())
                } else if let ToolCall::Find { harness, .. } = &work {
                    daemon.find_result(action, harness.as_deref(), &scope, result, delivery(daemon))
                } else {
                    unreachable!("prepare_directory_call only prepares Find")
                }
            }
        }
    };
    let daemon = (*guard).borrow_mut();
    if matches!(delivery(daemon), DirectoryDelivery::Legacy { publish: true }) {
        if let Err(error) = &result {
            if report_error {
                let hub = action["hub"].as_str();
                let mut frame = json!({"op":"error","ok":false,"error":error,
                    "request_id":action["request_id"],"hub":hub,"source_op":action["op"]});
                correlate_receipt(&mut frame, action, hub, Value::Null);
                daemon.emit(frame);
            }
        }
        daemon.push_ui();
    }
    drop(guard);
    if report_error { wake_daemon(); }
    result
}

impl DaemonService {
    pub(super) fn queue_directory_request(
        &mut self,
        generation: u64,
        action: &Value,
    ) -> Result<(), String> {
        let (work, scope) = self.prepare_directory_call(action)?;
        let owner = Arc::new(());
        self.companion.own_directory();
        self.refresh_directory_discovery(action);
        self.companion.directory_request = Some(owner.clone());
        self.companion.directory_pending = Some(DirectoryRequest {
            generation,
            owner,
            action: action.clone(),
            work,
            scope,
        });
        Ok(())
    }

    pub(super) fn refresh_directory_discovery(&mut self, action: &Value) {
        // Record discovery demand at ingress, before a newer query can replace
        // the pending Hub search. The daemon poll owns provider IO and reaping.
        if action["op"] == "open_directory" {
            if let Some(activity) = self.discovery.session_activity.as_mut() {
                activity.refresh_discovery();
            }
            wake_daemon();
        }
    }

    pub(super) fn directory_hub(action: &Value) -> Result<&str, String> {
        action.get("hub").map_or(Ok(""), |value| {
            value
                .as_str()
                .ok_or_else(|| "INVALID_INPUT: hub must be a string".into())
        })
    }

    fn requested_activity_selector(action: &Value) -> Result<ActivitySelector<'_>, String> {
        Ok(ActivitySelector {
            hub: Self::directory_hub(action)?,
            filter: crate::core::state::ActivityFilter::from_action(action, "all")?.as_str(),
            query: if action["mode"] == "activity" { string(action, "query") } else { "" },
        })
    }

    pub(super) fn prepare_directory_call(
        &self,
        action: &Value,
    ) -> Result<(ToolCall, super::super::projection::DirectoryScope), String> {
        use super::super::projection::DirectoryScope;
        let hub = Self::directory_hub(action)?;
        let query = string(action, "query");
        let enabled = self.directory_enabled_hubs();
        let (route, membership) =
            mcp_protocol::directory_route(&enabled, (!hub.is_empty()).then_some(hub), query);
        let mut args = json!({"query":query,"limit":50});
        if let Ok(Some(name)) = route {
            args["hub"] = json!(name);
        }
        let scope = match route {
            Ok(None) => DirectoryScope::All(enabled),
            Ok(Some(target)) => DirectoryScope::Constrained(Ok([target.to_owned()]), membership),
            Err(error) => DirectoryScope::Constrained(Err(error), membership),
        };
        validate_tool_input("cito_find", &args)?;
        let id = action["harness"].as_str();
        let harness = match action.get("harness_mode").map(Value::as_str) {
            Some(Some("plugin")) => Some(
                id.filter(|id| crate::core::primitives::validate_harness_id(id))
                    .ok_or("INVALID_INPUT: A valid plugin harness ID is required")?,
            ),
            Some(Some("human")) => Some("human"),
            Some(Some("all")) => None,
            None => id.filter(|id| !id.is_empty() && *id != "all"),
            _ => return Err("INVALID_INPUT: Unknown harness mode".into()),
        }
        .map(str::to_owned);
        crate::core::state::ActivityFilter::from_action(action, "all")?;
        Ok((
            ToolCall::Find {
                args,
                harness,
                candidate_hubs: scope.hubs().to_vec(),
                mine: matches!(action["scope"].as_str(), Some("mine" | "self")),
            },
            scope,
        ))
    }
    pub(super) fn find_result(
        &self,
        action: &Value,
        harness: Option<&str>,
        scope: &super::super::projection::DirectoryScope,
        result: Result<Value, String>,
        delivery: DirectoryDelivery,
    ) -> Result<Value, String> {
        self.directory_result(action, Self::requested_activity_selector(action)?, harness, Some(scope), result, delivery)
    }

    pub(super) fn activity_directory_result(
        &mut self,
        action: &Value,
        delivery: DirectoryDelivery,
    ) -> Result<Value, String> {
        let selector = Self::requested_activity_selector(action)?;
        let result = self.directory_result(
            action,
            selector,
            None,
            None,
            Ok(json!({"listeners":[],"matched_count":0,"online_count":0})),
            delivery,
        )?;
        // A malformed continuation must not adopt a selector or claim a visit.
        match delivery {
            DirectoryDelivery::Companion => self.companion.own_directory(),
            DirectoryDelivery::Legacy { publish: true } => self.companion.directory_open = true,
            DirectoryDelivery::Legacy { publish: false } => return Ok(result),
        }
        self.companion.select_activity(selector);
        self.refresh_directory_discovery(action);
        Ok(result)
    }

    fn directory_result(
        &self,
        action: &Value,
        selector: ActivitySelector<'_>,
        harness: Option<&str>,
        scope: Option<&super::super::projection::DirectoryScope>,
        result: Result<Value, String>,
        delivery: DirectoryDelivery,
    ) -> Result<Value, String> {
        let hub = selector.hub;
        let query_error = result.as_ref().err().cloned();
        let mut result = result.unwrap_or_else(|error| json!({"listeners":[],"matched_count":0,"online_count":0,"warnings":[{"hub":hub,"message":error}]}));
        let shown = super::super::projection::project_directory_peers(
            hub,
            result["listeners"].as_array_mut(),
        );
        let warnings: Vec<_> = result["warnings"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|warning| format!("{}: {}", string(warning, "hub"), string(warning, "message")))
            .collect();
        let mut frame = json!({"op":"directory","hub":hub,"request_id":action["request_id"],"query":string(action,"query"),"scope":action["scope"].as_str().unwrap_or("all"),"harness":action["harness"].as_str().unwrap_or("all"),"matched_count":result["matched_count"],"online_count":result["online_count"],"shown_count":shown,"peers":result["listeners"],"warnings":warnings});
        if let Some(mode @ ("all" | "human" | "plugin")) = action["harness_mode"].as_str() {
            frame["harness_mode"] = json!(mode);
        }
        let samples = self.hub_samples(false);
        let (local_candidates, local_candidate_total, local_discovery_reason) = self
            .directory_local_candidates(
                scope.map_or(&[], super::super::projection::DirectoryScope::hubs),
                &samples,
                string(action, "query"),
                harness,
            )?;
        frame["local_candidates"] = json!(local_candidates);
        frame["local_candidate_total"] = json!(local_candidate_total);
        frame["local_discovery_reason"] = json!(local_discovery_reason);
        let continuation = match action.get("activity_offset") {
            Some(value) if action["mode"] == "activity" => {
                match value
                    .as_u64()
                    .ok_or("INVALID_INPUT: Invalid Activity offset")?
                {
                    0 => None,
                    offset => Some((
                        offset,
                        action["activity_snapshot"]
                            .as_str()
                            .ok_or("INVALID_INPUT: Activity continuation requires a snapshot")?,
                    )),
                }
            }
            _ => None,
        };
        self.project_activity_from(&mut frame, &self.address_book(), &samples, selector, continuation)?;
        if matches!(delivery, DirectoryDelivery::Legacy { publish: false }) {
            return Ok(frame);
        }
        // /control retains its legacy warning page. A failed Find is not a
        // replacement page for the companion, even if Activity was readable.
        let mut projection = if let Some(error) = query_error {
            json!({"op":"error","source_op":action["op"],"request_id":action["request_id"],
                "hub":hub,"error":error})
        } else {
            frame.clone()
        };
        if let Some(scope) = scope {
            self.project_directory_outcome(&mut projection, scope, &result["warnings"]);
        } else {
            projection["warning_kinds"] = json!({});
        }
        self.emit(projection);
        Ok(frame)
    }
}
#[cfg(test)]
#[test]
fn dispatcher_legacy_directory_cannot_supersede_a_held_companion_find() -> Result<(), String> {
    use std::{
        io::{BufReader, Read},
        net::TcpListener,
        sync::mpsc,
    };
    let mut f = super::super::event_tests::Fixture::new()?;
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
    let mailbox = Arc::new(super::super::UiMailbox::default());
    daemon.set_ui(mailbox.clone());
    let generation = daemon.companion.generation;
    let service = Arc::new(Mutex::new(daemon));
    let (entered, ready) = mpsc::channel();
    let (release, resume) = mpsc::channel::<()>();
    let window = Duration::from_secs(3);
    let server = super::super::test_worker(move || -> Result<(), String> {
        let mut finds = 0;
        for _ in 0..12 {
            let mut stream = crate::core::http_boundary::accept_test_client(&listener)?;
            stream.set_read_timeout(Some(window)).map_err(|e| e.to_string())?;
            let mut reader = BufReader::new(&mut stream);
            let head = crate::core::http_boundary::read_head(&mut reader, 16384)
                .map_err(|(_, error)| error)?;
            let mut bytes = vec![0; head.length];
            reader.read_exact(&mut bytes).map_err(|e| e.to_string())?;
            let request: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
            match request["op"].as_str() {
                Some("kv_get") => respond(&mut stream, 200, &json!({"ok":true,"result":{"value":null}})),
                Some("kv_snapshot") => {
                    entered.send(()).map_err(|e| e.to_string())?;
                    resume.recv_timeout(window).map_err(|e| e.to_string())?;
                    respond(&mut stream, 200, &json!({"ok":true,"result":{"entries":[]}}));
                    finds += 1;
                    if finds == 3 { return Ok(()); }
                }
                _ => return Err(format!("Unexpected fixture RPC: {request}")),
            }
        }
        Err("Expected three held Find calls".into())
    });
    let reached_hub = || ready.recv_timeout(window).map_err(|e| e.to_string());
    let release_hub = || release.send(()).map_err(|e| e.to_string());
    let join_find = || -> Result<(), String> {
        let worker = service.lock().map_err(|_| "Daemon lock poisoned")?.companion.directory_worker.take();
        if let Some(worker) = worker {
            worker.join().map_err(|_| "Directory worker panicked")?;
        }
        Ok(())
    };
    let run = |action: &Value, owner| dispatch_action(&service, action, owner);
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
        assert_eq!(bulk["mark_read_accounts"], json!([{"hub":"local","user":"alice","principal_id":"none#alice"}]));
        assert_eq!(bulk["clear_history_accounts"], bulk["mark_read_accounts"]);
        assert!(bulk["mark_read_snapshot"].is_string() && bulk["clear_history_snapshot"].is_string());
        let mut next = head;
        next["request_id"] = json!(92);
        next["activity_offset"] = first["activity_next_offset"].clone();
        next["activity_snapshot"] = first["activity_snapshot"].clone();
        let last = run(&next, None)?;
        assert_eq!(last["op"], "directory");
        assert_eq!(last["request_id"], json!(92));
        assert_eq!(last["activity_offset"], 80);
        assert!(last["activity_next_offset"].is_null());
        for field in ["activity_hub", "activity_filter", "activity_query", "activity_total", "activity_unread_count", "unread_count", "activity_snapshot", "activity_bulk"] {
            assert_eq!(last[field], first[field], "{field}");
        }
        let mut ids: Vec<_> = [&first, &last].into_iter().flat_map(|page| {
            page["activity"].as_array().unwrap().iter().map(|row| {
                assert_eq!(row["for_me"], true);
                assert_eq!(row["unread"], true);
                row["seq"].as_u64().unwrap()
            })
        }).collect();
        assert_eq!(first["activity"].as_array().unwrap().len(), 80);
        assert_eq!(last["activity"].as_array().unwrap().len(), 1);
        ids.sort_unstable();
        assert_eq!(ids, (1..=81).collect::<Vec<_>>());
        next["request_id"] = json!(93);
        next["activity_snapshot"] = json!("bad token");
        assert!(run(&next, None).unwrap_err().starts_with("INVALID_INPUT:"));
        let still = snapshot()?;
        for field in ["activity_hub", "activity_filter", "activity_query", "activity", "activity_snapshot", "activity_bulk", "activity_total", "activity_unread_count", "unread_count"] {
            assert_eq!(still[field], activity[field], "{field}");
        }
        Ok(())
    };
    let outcome = (|| -> Result<(), String> {
        run(&json!({"op":"close_directory"}), None)?;
        http_page()?;
        run(&json!({"op":"open_directory","hub":"work","query":"review","request_id":7}), Some(generation))?;
        reached_hub()?;
        let legacy = run(&json!({"op":"query_directory","hub":"local","query":"legacy","request_id":94}), None)?;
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
    let legacy = run(&json!({"op":"query_directory","mode":"activity","hub":"local","query":"other","request_id":95}), None)?;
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
    for field in ["op", "request_id", "query", "activity_hub", "activity_filter", "activity_total", "activity_snapshot"] {
        assert_eq!(delivered[field], legacy[field], "{field}");
    }
    assert_eq!(delivered["op"], "directory");
    assert_eq!(delivered["activity_snapshot"], attached["activity_snapshot"]);
    let delivered_rows = delivered["activity"]
        .as_array()
        .ok_or("Missing delivered rows")?;
    let legacy_rows = legacy["activity"].as_array().ok_or("Missing readback rows")?;
    assert_eq!(delivered_rows.len(), 80);
    assert_eq!(delivered_rows.len(), legacy_rows.len());
    for (delivered, legacy) in delivered_rows.iter().zip(legacy_rows) {
        for field in ["hub", "signal_id", "seq", "message", "unread"] {
            assert_eq!(delivered[field], legacy[field], "{field}");
        }
    }
    let shared = service.clone();
    let late = super::super::test_worker(move || dispatch_action(&shared,
        &json!({"op":"query_directory","hub":"work","query":"late","request_id":96}), None));
    reached_hub()?;
    run(&inbox, Some(generation))?;
    run(&json!({"op":"close_directory"}), Some(generation))?;
    let reopened = run(&json!({"op":"open_directory","mode":"activity","hub":"local","filter":"unread","query":"worksheet","request_id":"96"}), None)?;
    release_hub()?;
    let late = late.join().map_err(|_| "Legacy Find panicked")??;
    assert_eq!(late["op"], "directory");
    assert_eq!(late["request_id"], json!(96));
    assert_eq!(late["query"], "late");
    assert_eq!(snapshot()?["activity_snapshot"], reopened["activity_snapshot"]);
    let visits: Vec<Value> = mailbox
        .pending
        .lock()
        .unwrap()
        .iter()
        .map(|(_, bytes)| serde_json::from_slice(bytes).unwrap())
        .filter(|frame: &Value| frame["request_id"] == json!(96) || frame["request_id"] == json!("96"))
        .collect();
    assert_eq!(visits.len(), 1);
    assert_eq!(visits[0]["request_id"], json!("96"));
    assert_eq!(visits[0]["op"], "directory");
    assert_eq!(visits[0]["activity_snapshot"], reopened["activity_snapshot"]);

    run(&inbox, Some(generation))?;
    run(&json!({"op":"query_directory","hub":"work","query":"replaced","request_id":97}), Some(generation))?;
    reached_hub()?;
    let replacement = Arc::new(super::super::UiMailbox::default());
    service.lock().unwrap().set_ui(replacement.clone());
    release_hub()?;
    join_find()?;
    server.join().map_err(|_| "Directory fixture panicked")??;
    assert!(mailbox.closed.load(Ordering::Acquire));
    assert_eq!(snapshot()?["activity_query"], "");
    run(&json!({"op":"query_directory","mode":"activity","hub":"local","query":"other","request_id":98}), None)?;
    let replaced: Vec<_> = replacement.pending.lock().unwrap().iter().filter_map(|(_, bytes)| {
        let frame: Value = serde_json::from_slice(bytes).unwrap();
        (!frame["request_id"].is_null()).then_some(frame["request_id"].clone())
    }).collect();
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
    assert_eq!(correlated[0]["activity_snapshot"], activity["activity_snapshot"]);
    assert_eq!(correlated[1]["query_outcome"]["status"], "ok", "{correlated:?}");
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

#[cfg(test)]
#[test]
fn directory_forbidden_warnings_do_not_request_credential_refresh() -> Result<(), String> {
    use crate::core::http_boundary::OIDC_ROLE_DENIAL;
    let mut fixture = super::super::event_tests::Fixture::new()?;
    let mailbox = Arc::new(super::super::UiMailbox::default());
    fixture.service.companion.mailbox = Some(mailbox.clone());
    for (error, kind) in [
        (format!("FORBIDDEN:  {OIDC_ROLE_DENIAL} "), "auth_required"),
        ("FORBIDDEN: admin required".into(), "unavailable"),
        (
            "FORBIDDEN: target registration not found".into(),
            "unavailable",
        ),
        (
            format!("FORBIDDEN_TARGET_SCOPE: {OIDC_ROLE_DENIAL}"),
            "unavailable",
        ),
    ] {
        assert!(!super::super::action::requires_auth_retry(&error));
        fixture.service.directory_result(
            &json!({"request_id":"search"}),
            fixture.service.companion.activity_selector(),
            None,
            Some(&super::super::projection::DirectoryScope::Constrained(
                Ok(["work".into()]),
                Default::default(),
            )),
            Ok(json!({"warnings":[{"hub":"work","message":error}]})),
            DirectoryDelivery::Companion,
        )?;
        assert!(!mailbox.pending.lock().unwrap().is_empty());
        let frame: Value = serde_json::from_slice(&mailbox.next().unwrap()).unwrap();
        assert_eq!(frame["op"], "directory");
        assert_eq!(frame["warning_kinds"], json!({"work":kind}), "{error}");
    }
    Ok(())
}
