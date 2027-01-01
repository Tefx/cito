//! Coalesced Directory queries, Activity selection and correlated results.
use super::super::{ActivitySelector, DirectoryOwner};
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
    id: u64,
    action: Value,
    work: ToolCall,
    scope: super::super::projection::DirectoryScope,
}

impl DirectoryRequest {
    fn is_current(&self, service: &DaemonService) -> bool {
        let directory = &service.companion.directory;
        service.check_action(Some(self.generation)).is_ok()
            && matches!(directory.owner, DirectoryOwner::CompanionFind)
            && directory.epoch == self.id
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
            guard.directory_result(
                action,
                DaemonService::requested_activity_selector(action)?,
                harness.as_deref(),
                Some(&request.scope),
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
            let prepared = daemon.prepare_directory_call(action)?;
            if visit.is_some() {
                daemon.companion.directory.owner = DirectoryOwner::Legacy;
                daemon.refresh_directory_discovery(action);
            }
            Ok(prepared)
        });
        match prepared {
            Err(error) => Err(error),
            Ok((work, scope)) => {
                let access = daemon.access.clone();
                drop(guard);
                let mut result = run_captured(service, access.clone(), &work);
                guard = service.lock().map_err(|_| "Daemon lock poisoned")?;
                let daemon = (*guard).borrow_mut();
                if daemon.check_action(None).is_err()
                    || !work.revalidate(daemon, &access, result.as_mut().ok())
                {
                    Err(STALE_HUB.into())
                } else if let ToolCall::Find { harness, .. } = &work {
                    DaemonService::requested_activity_selector(action).and_then(|selector| {
                        daemon.directory_result(
                            action,
                            selector,
                            harness.as_deref(),
                            Some(&scope),
                            result,
                            delivery(daemon),
                        )
                    })
                } else {
                    unreachable!("prepare_directory_call only prepares Find")
                }
            }
        }
    };
    let daemon = (*guard).borrow_mut();
    if matches!(
        delivery(daemon),
        DirectoryDelivery::Legacy { publish: true }
    ) {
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
    if report_error {
        wake_daemon();
    }
    result
}

impl DaemonService {
    pub(super) fn queue_directory_request(
        &mut self,
        generation: u64,
        action: &Value,
    ) -> Result<(), String> {
        let (work, scope) = self.prepare_directory_call(action)?;
        self.companion.directory.epoch += 1;
        self.companion.own_directory(Some(DirectoryRequest {
            generation,
            id: self.companion.directory.epoch,
            action: action.clone(),
            work,
            scope,
        }));
        self.refresh_directory_discovery(action);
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
            query: if action["mode"] == "activity" {
                string(action, "query")
            } else {
                ""
            },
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
            // Replacing Find ownership also discards any queued request.
            DirectoryDelivery::Companion => self.companion.own_directory(None),
            DirectoryDelivery::Legacy { publish: true } => {
                self.companion.directory.owner = DirectoryOwner::Legacy;
            }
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
        self.project_activity_from(
            &mut frame,
            &self.address_book(),
            &samples,
            selector,
            continuation,
        )?;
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
