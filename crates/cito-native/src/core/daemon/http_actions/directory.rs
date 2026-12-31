//! Coalesced Directory queries, Activity selection and correlated results.
use super::*;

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
        let mut guard = service.lock().map_err(|_| "Daemon lock poisoned")?;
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

impl DaemonService {
    pub(super) fn queue_directory_request(
        &mut self,
        generation: u64,
        action: &Value,
    ) -> Result<(), String> {
        let (work, scope) = self.prepare_directory_call(action)?;
        let owner = Arc::new(());
        self.companion.directory_open = true;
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

    pub(super) fn set_activity_selector(
        &mut self,
        action: &Value,
        hub: &str,
    ) -> Result<(), String> {
        let filter = crate::core::state::ActivityFilter::from_action(action, "all")?;
        self.companion.activity_hub = hub.into();
        self.companion.activity_filter = filter.as_str().into();
        self.companion.activity_query = if action["mode"] == "activity" {
            string(action, "query").into()
        } else {
            String::new()
        };
        Ok(())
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
        &mut self,
        action: &Value,
        harness: Option<&str>,
        scope: &super::super::projection::DirectoryScope,
        result: Result<Value, String>,
        delivery: DirectoryDelivery,
    ) -> Result<Value, String> {
        // The legacy page embeds Activity too. Render that readback with its
        // original selector, but never replace the Inbox's live selection.
        self.scoped_activity_result(action, |s| {
            s.directory_result(action, harness, Some(scope), result, delivery)
        })
    }

    fn scoped_activity_result(
        &mut self,
        action: &Value,
        project: impl FnOnce(&Self) -> Result<Value, String>,
    ) -> Result<Value, String> {
        let hub = Self::directory_hub(action)?;
        let filter = crate::core::state::ActivityFilter::from_action(action, "all")?;
        let query = if action["mode"] == "activity" {
            string(action, "query")
        } else {
            ""
        };
        let old_filter = std::mem::replace(
            &mut self.companion.activity_filter,
            filter.as_str().to_owned(),
        );
        let old_hub = std::mem::replace(&mut self.companion.activity_hub, hub.to_owned());
        let old_query = std::mem::replace(&mut self.companion.activity_query, query.to_owned());
        let page = project(self);
        self.companion.activity_filter = old_filter;
        self.companion.activity_hub = old_hub;
        self.companion.activity_query = old_query;
        page
    }

    pub(super) fn activity_directory_result(
        &mut self,
        action: &Value,
        companion: bool,
    ) -> Result<Value, String> {
        let project = |s: &Self, delivery| {
            s.directory_result(
                action,
                None,
                None,
                Ok(json!({"listeners":[],"matched_count":0,"online_count":0})),
                delivery,
            )
        };
        if !companion && self.companion.directory_request.is_some() {
            return self.scoped_activity_result(action, |s| {
                project(s, DirectoryDelivery::Legacy { publish: false })
            });
        }
        self.set_activity_selector(action, Self::directory_hub(action)?)?;
        self.companion.directory_open = true;
        self.refresh_directory_discovery(action);
        project(
            self,
            if companion {
                DirectoryDelivery::Companion
            } else {
                DirectoryDelivery::Legacy { publish: true }
            },
        )
    }

    pub(super) fn directory_result(
        &self,
        action: &Value,
        harness: Option<&str>,
        scope: Option<&super::super::projection::DirectoryScope>,
        result: Result<Value, String>,
        delivery: DirectoryDelivery,
    ) -> Result<Value, String> {
        let hub = &self.companion.activity_hub;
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
        self.project_activity_from(&mut frame, &self.address_book(), &samples, continuation)?;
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
        match delivery {
            DirectoryDelivery::Companion => {
                projection["directory_origin"] = json!("companion");
                self.emit(projection);
            }
            DirectoryDelivery::Legacy { publish: true } => {
                projection["directory_origin"] = json!("legacy_http");
                self.emit(projection);
            }
            DirectoryDelivery::Legacy { publish: false } => {}
        }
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
    let mailbox = Arc::new(super::super::UiMailbox::default());
    daemon.set_ui(mailbox.clone());
    let generation = daemon.companion.generation;
    let service = Arc::new(Mutex::new(daemon));
    let (entered, ready) = mpsc::channel();
    let (release, resume) = mpsc::channel::<()>();
    let window = Duration::from_secs(3);
    let server = super::super::test_worker(move || -> Result<(), String> {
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
        assert_eq!(request["op"], "kv_snapshot");
        entered.send(()).map_err(|e| e.to_string())?;
        let _ = resume.recv_timeout(window);
        respond(
            &mut stream,
            200,
            &json!({"ok":true,"result":{"entries":[]}}),
        );
        Ok(())
    });
    let outcome = (|| -> Result<(), String> {
        dispatch_action(
            &service,
            &json!({"op":"open_directory","hub":"work","query":"review","request_id":7}),
            Some(generation),
        )?;
        ready.recv_timeout(window).map_err(|e| e.to_string())?;
        let legacy = dispatch_action(
            &service,
            &json!({"op":"query_directory","hub":"local","query":"legacy","request_id":7}),
            None,
        )?;
        assert_eq!(legacy["query"], "legacy");
        let activity = dispatch_action(
            &service,
            &json!({"op":"query_directory","mode":"activity","hub":"local","query":"inbox","request_id":"7"}),
            Some(generation),
        )?;
        assert_eq!(activity["activity_query"], "inbox");
        Ok(())
    })();
    drop(release);
    let reply = server.join().map_err(|_| "Directory fixture panicked")?;
    let worker = service
        .lock()
        .map_err(|_| "Daemon lock poisoned")?
        .companion
        .directory_worker
        .take();
    if let Some(worker) = worker {
        worker.join().map_err(|_| "Directory worker panicked")?;
    }
    let mut frames = Vec::new();
    while !mailbox.pending.lock().unwrap().is_empty() {
        if let Some(bytes) = mailbox.next() {
            frames.push(serde_json::from_slice::<Value>(&bytes).map_err(|e| e.to_string())?);
        }
    }
    let still_inbox = service.lock().unwrap().companion.activity_query == "inbox";
    service.lock().unwrap().shutdown();
    outcome?;
    reply?;
    assert!(still_inbox);
    let correlated: Vec<_> = frames
        .iter()
        .filter(|frame| !frame["request_id"].is_null())
        .collect();
    assert_eq!(correlated.len(), 2, "{correlated:?}");
    assert_eq!(
        (
            &correlated[0]["request_id"],
            &correlated[0]["activity_query"]
        ),
        (&json!("7"), &json!("inbox"))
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
