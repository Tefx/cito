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

pub(super) fn run_directory_action(
    service: &Arc<Mutex<DaemonService>>,
    action: &Value,
    ui_generation: Option<u64>,
    request: u64,
) {
    let outcome = (|| -> Result<(), String> {
        let (work, scope, access) = {
            let mut guard = service.lock().map_err(|_| "Daemon lock poisoned")?;
            if guard.check_action(ui_generation).is_err()
                || !guard.companion.directory_open
                || guard.companion.directory_request != request
            {
                return Ok(());
            }
            // Periodic maintenance owns slot reconciliation. Keystrokes use
            // the installed authority and recheck it before publishing.
            let (work, scope) = guard.prepare_directory_call(action)?;
            (work, scope, guard.access.clone())
        };
        let mut result = run_captured(service, access.clone(), &work);
        let guard = service.lock().map_err(|_| "Daemon lock poisoned")?;
        if guard.check_action(ui_generation).is_err()
            || !guard.companion.directory_open
            || guard.companion.directory_request != request
            || !work.revalidate(&guard, &access, result.as_mut().ok())
        {
            return Ok(());
        }
        if let ToolCall::Find { harness, .. } = work {
            guard.directory_result(action, harness.as_deref(), Some(&scope), result)?;
        }
        // Publication already checks the last emitted revision. Do not
        // project it again here before it can be used to assemble the frame.
        guard.push_ui();
        Ok(())
    })();
    if let Err(error) = outcome {
        if let Ok(guard) = service.lock() {
            if guard.check_action(ui_generation).is_ok()
                && guard.companion.directory_open
                && guard.companion.directory_request == request
            {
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
    pub(super) fn queue_directory_request(&mut self, generation: u64, action: &Value) {
        self.begin_directory_request(action);
        self.companion.directory_pending =
            Some((generation, self.companion.directory_request, action.clone()));
    }

    pub(super) fn begin_directory_request(&mut self, action: &Value) {
        self.companion.directory_open = true;
        // Record discovery demand at ingress, before a newer query can replace
        // the pending Hub search. The daemon poll owns provider IO and reaping.
        if action["op"] == "open_directory" {
            if let Some(activity) = self.discovery.session_activity.as_mut() {
                activity.refresh_discovery();
            }
            wake_daemon();
        }
        self.companion.directory_request = self.companion.directory_request.wrapping_add(1);
        self.companion.directory_pending = None;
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
        &mut self,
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
        self.set_activity_selector(action, hub)?;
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
    pub(super) fn directory_result(
        &self,
        action: &Value,
        harness: Option<&str>,
        scope: Option<&super::super::projection::DirectoryScope>,
        result: Result<Value, String>,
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
            None,
            Some(&super::super::projection::DirectoryScope::Constrained(
                Ok(["work".into()]),
                Default::default(),
            )),
            Ok(json!({"warnings":[{"hub":"work","message":error}]})),
        )?;
        assert!(!mailbox.pending.lock().unwrap().is_empty());
        let frame: Value = serde_json::from_slice(&mailbox.next().unwrap()).unwrap();
        assert_eq!(frame["op"], "directory");
        assert_eq!(frame["warning_kinds"], json!({"work":kind}), "{error}");
    }
    Ok(())
}
