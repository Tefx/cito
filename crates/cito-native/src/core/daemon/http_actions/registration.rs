//! Authority-bound Hub control and registration edits.
use super::*;

fn current_human_record(slot: &crate::core::transport::HubClient) -> Option<Value> {
    slot.cached_directory().into_iter().find(|row| {
        row["harness"] == "human"
            && crate::core::auth::principal_matches(string(row, "principal_id"), &slot.identity)
    })
}

fn action_binding(
    state: &crate::core::state::LocalState,
    slot: &crate::core::transport::HubClient,
    action: &Value,
) -> Result<Value, String> {
    use crate::core::registration::{binding_stamp, local_node};
    let row = if matches!(
        action["op"].as_str(),
        Some("set_human_device" | "cli_human_device")
    ) {
        local_node(state, slot, "human", "default")?
    } else if matches!(
        action["op"].as_str(),
        Some("unlisten_session" | "rename_session")
    ) {
        let row = local_node(
            state,
            slot,
            string(action, "harness"),
            string(action, "session_id"),
        )?;
        if action["listener_id"]
            .as_str()
            .is_some_and(|id| row.as_ref().is_none_or(|row| row["listener_id"] != id))
        {
            return Err(super::super::mcp::STALE_HUB.into());
        }
        row
    } else if let Some(id) = action["listener_id"].as_str() {
        state.listener(&slot.name, id)?.filter(|row| {
            row["status"] != "FENCED_INACTIVE"
                && (action["op"] != "set_scope" || row["status"] == "ACTIVE")
                && slot.matches_endpoint(string(row, "hub_url"))
                && crate::core::auth::principal_matches(string(row, "principal_id"), &slot.identity)
        })
    } else {
        local_node(
            state,
            slot,
            string(action, "harness"),
            string(action, "session_id"),
        )?
    };
    Ok(binding_stamp(row.as_ref()))
}

pub(in crate::core::daemon) fn hub_control(
    slot: &crate::core::transport::HubClient,
    state: &crate::core::state::LocalState,
    host: &str,
    host_name: &crate::core::registration::HostName,
    action: &Value,
) -> Result<Value, String> {
    let registration = state.registration_lock(&slot.name)?;
    let _guard = registration
        .lock()
        .map_err(|_| "STATE_ERROR: Registration lock poisoned")?;
    if slot.closed.load(Ordering::Acquire) {
        return Err("STALE_GENERATION: Hub authority replaced".into());
    }
    if let Some(expected) = action.get("expected_binding") {
        if *expected != action_binding(state, slot, action)? {
            return Err(super::super::mcp::STALE_HUB.into());
        }
    }
    if action["op"] == "set_human_device" {
        return crate::core::registration::register_human_device(state, slot, host, host_name);
    }
    let human_update = |params: Value| {
        let result = slot.human_request("human_inbox_update", &params)?;
        let projection =
            crate::core::registration::reconcile_human_scope(state, slot, host, &result["record"]);
        Ok(committed_projection(result, projection))
    };
    if action["op"] == "human_inbox_update" {
        if let Some(expected) = action.get("principal_id") {
            if !expected.as_str().is_some_and(|id| {
                !id.is_empty()
                    && crate::core::auth::principal_ids_equal(
                        id,
                        string(&slot.identity, "principal_id"),
                    )
            }) {
                return Err(
                    "STALE_GENERATION: The selected Hub account changed. Refresh before retrying."
                        .into(),
                );
            }
        }
        if action.get("scope").is_some_and(|v| {
            !v.is_null()
                && !v
                    .as_str()
                    .is_some_and(|s| matches!(s, "self" | "workspace"))
        }) {
            return Err("INVALID_INPUT: Invalid scope".into());
        }
        let id = current_human_record(slot)
            .map(|r| string(&r, "listener_id").to_owned())
            .unwrap_or_else(|| {
                listener_id(string(&slot.identity, "principal_id"), "human", "default")
            });
        if action
            .get("expected_node_id")
            .is_some_and(|value| *value != id)
        {
            return Err(super::super::mcp::STALE_HUB.into());
        }
        let mut params = action.clone();
        params["node_id"] = json!(id);
        if params
            .get("expected_control_revision")
            .is_none_or(Value::is_null)
        {
            params["expected_control_revision"] = slot
                .kv_get(&id)?
                .map(|(row, _)| row["human_control_revision"].clone())
                .filter(Value::is_number)
                .unwrap_or(json!(1));
        }
        return human_update(params);
    }
    let id = string(action, "listener_id");
    let scope = string(action, "scope");
    if !matches!(scope, "self" | "workspace") {
        return Err("INVALID_INPUT: Invalid scope".into());
    }
    for attempt in 0..3 {
        let (mut row, rev) =
            slot.kv_get(id)?
                .ok_or(if action.get("expected_scope_generation").is_some() {
                    "STALE_GENERATION: The Directory registration was removed"
                } else {
                    "LISTENER_NOT_FOUND: Session is no longer listening"
                })?;
        if !row.is_object() {
            return Err("INVALID_INPUT: Listener must be an object".into());
        }
        if action
            .get("expected_scope_generation")
            .is_some_and(|expected| {
                *expected != super::super::projection::scope_generation(id, rev)
                    || row["listener_id"] != id
                    || !crate::core::auth::principal_matches(
                        string(&row, "principal_id"),
                        &slot.identity,
                    )
            })
        {
            return Err("STALE_GENERATION: The Directory registration changed".into());
        }
        if row["harness"] == "human" {
            return human_update(
                json!({"node_id":id,"expected_control_revision":row["human_control_revision"],"scope":scope}),
            );
        }
        let result = if row["harness"] == "mcp" {
            slot.rpc(
                "mcp_set_scope",
                &json!({"key":id,"scope":scope,"revision":rev}),
            )
        } else {
            row["scope"] = json!(scope);
            row["scope_explicit"] = json!(true);
            slot.kv_save(id, &row, Some(rev))
        };
        match result {
            Ok(_) => {
                // A directory worker waiting on this lock must project the new scope.
                let _ = slot.directory();
                break;
            }
            Err(error)
                if attempt == 2
                    || action_error_code(&error) != Some(ErrorCode::KvRevisionConflict) =>
            {
                return Err(error)
            }
            Err(_) => {}
        }
    }
    let projection = state.db.transaction(|db| {
        if slot.closed.load(Ordering::Acquire) {
            return Err("STALE_GENERATION: Hub authority replaced".into());
        }
        db.execute(
            "UPDATE local_listeners SET scope=? WHERE hub=? AND listener_id=?",
            &[json!(scope), json!(slot.name), json!(id)],
        )?;
        Ok(())
    });
    Ok(committed_projection(json!({"ok":true}), projection))
}

impl DaemonService {
    fn validate_configured_hub(&self, hub: &str, allow_disabled: bool) -> Result<(), String> {
        let (_, hubs, _) = crate::core::config::try_normalize_existing_config(Some(
            &self.raw_config()?.to_string(),
        ))?;
        if hubs
            .get(hub)
            .is_some_and(|cfg| allow_disabled || hub_enabled(cfg))
        {
            Ok(())
        } else {
            Err("INVALID_INPUT: Unknown or disabled hub".into())
        }
    }
    pub(super) fn validate_action_authority(&self, action: &Value) -> Result<(), String> {
        if let Some(expected) = action
            .get("expected_authority")
            .filter(|_| authority_bound_action(action))
        {
            if !self
                .slot(string(action, "hub"))
                .is_ok_and(|slot| self.hub_authority_matches(slot, expected))
            {
                return Err(super::super::mcp::STALE_HUB.into());
            }
        }
        Ok(())
    }

    fn action_binding(&self, hub: &str, action: &Value) -> Result<Value, String> {
        action_binding(&self.state, self.slot(hub)?, action)
    }

    /// Only the companion knows which projection the user acted on. Never
    /// substitute the daemon's current target for a missing capture.
    pub(in crate::core::daemon) fn validate_companion_action(
        &self,
        action: &Value,
    ) -> Result<(), String> {
        let channel_mutation = channel_action_kind(action)
            == Some(super::super::channels::ChannelActionKind::Mutation);
        if !channel_mutation && !authority_bound_action(action) {
            return Ok(());
        }
        let op = string(action, "op");
        let expected = &action["expected_authority"];
        if !action["hub"].is_string()
            || !expected["instance"].is_string()
            || expected["hub"] != action["hub"]
            || (channel_mutation && !action["expected_channel_binding"].is_string())
            || (matches!(op, "unlisten_session" | "set_listen_mode")
                && !action["expected_binding"].is_object())
            || (matches!(op, "set_scope" | "set_human_device")
                && action.get("expected_binding").is_none())
            || (op == "human_inbox_update"
                && (!action["expected_node_id"].is_string()
                    || !action["expected_control_revision"].is_u64()))
        {
            return Err("INVALID_INPUT: Missing captured Hub or target binding".into());
        }
        if !self
            .slot(string(action, "hub"))
            .is_ok_and(|slot| self.hub_authority_matches(slot, expected))
        {
            return Err(super::super::mcp::STALE_HUB.into());
        }
        if channel_mutation
            && action["op"] == "channel_save"
            && action["scope"] == "user"
            && action["display_label"].is_string()
            && action["expected_service_identity"].is_string()
            && !action["expected_reuse_source"]["instance"].is_string()
        {
            return Err("INVALID_INPUT: Link requires the selected reuse source authority".into());
        }
        Ok(())
    }

    pub(in crate::core::daemon) fn registration_targets(
        &self,
        action: &Value,
    ) -> Result<Vec<String>, String> {
        if matches!(
            action["op"].as_str(),
            Some("cli_human_device" | "set_human_device")
        ) {
            let hub = action["hub"].as_str().unwrap_or(&self.config.default_hub);
            self.session_node_id(hub, "human", "default")?;
            return Ok(vec![hub.into()]);
        }
        if let Some(hub) = action["hub"]
            .as_str()
            .filter(|_| !string(action, "op").starts_with("setup_"))
        {
            // Reject unknown input before allocating a persistent lock registry entry.
            if matches!(string(action, "op"), "set_auto_listen" | "set_listen_mode") {
                self.slot(hub)?;
            } else {
                self.validate_configured_hub(hub, action["op"] == "unlisten_all")?;
            }
            return Ok(vec![hub.into()]);
        }
        if matches!(string(action, "op"), "set_auto_listen" | "set_listen_mode") {
            return Ok(vec![self.config.default_hub.clone()]);
        }
        let mut hubs: std::collections::HashSet<_> = self
            .hubs
            .iter()
            .filter(|(_, hub)| hub.control.is_some())
            .map(|(name, _)| name.clone())
            .collect();
        hubs.extend(self.slots.keys().cloned());
        match self
            .state
            .db
            .query("SELECT DISTINCT hub FROM local_listeners", &[])
        {
            Ok(rows) => hubs.extend(rows.iter().map(|r| string(r, "hub").to_owned())),
            // Retiring remote registrations is best effort only for an explicit data purge.
            Err(_) if action["op"] == "setup_disconnect_all" && action["purge_data"] == true => {}
            Err(error) => return Err(error),
        }
        let mut hubs: Vec<_> = hubs.into_iter().collect();
        hubs.sort();
        Ok(hubs)
    }

    pub(in crate::core::daemon) fn apply_registration_edit(
        &mut self,
        action: &Value,
        hub: String,
        expected_profile: Option<&Value>,
    ) -> Result<ToolCall, String> {
        self.validate_action_authority(action)?;
        if let Some(expected) = action.get("expected_binding") {
            if *expected != self.action_binding(&hub, action)? {
                return Err(super::super::mcp::STALE_HUB.into());
            }
        }
        let op = string(action, "op");
        let mut detaches = Detaches::default();
        match op {
            "rename_session" => {
                let harness = string(action, "harness");
                let session = string(action, "session_id");
                super::super::mcp::validate_agent_session(harness, session)?;
                let title = string(action, "title");
                self.state.set_custom_title(harness, session, title)?;
                // The title is durable. Propagate it only after dropping the registration guard.
                Ok(ToolCall::PropagateTitle {
                    caller: action.clone(),
                    title: title.into(),
                })
            }
            "set_human_device" => {
                let id = self.session_node_id(&hub, "human", "default")?;
                let removed = detaches.retire(self, &hub, &id, "user")?;
                wake_daemon();
                Ok(ToolCall::Ready(
                    json!({"ok":true,"committed":true,"hub":hub,"removed":u8::from(removed),
                    "detach_status":if detaches.is_empty() {"complete"} else {"pending"}}),
                ))
            }
            "cli_human_device" => {
                let id = self.session_node_id(&hub, "human", "default")?;
                let removed = detaches.retire(self, &hub, &id, "user")?;
                Ok(detaches.settle(json!({"ok":true,"removed":u8::from(removed)}), true))
            }
            "unlisten_session" => {
                let mut detach_errors = Vec::new();
                if action["harness"] != "human" {
                    let targets: Vec<String> = self
                        .session_hubs(string(action, "harness"), string(action, "session_id"))?
                        .into_iter()
                        .filter(|name| action["hub"].is_null() || *name == hub)
                        .collect();
                    for name in targets {
                        self.ensure_agent_stop_row_locked(
                            &name,
                            string(action, "harness"),
                            string(action, "session_id"),
                        )?;
                        let slot = self.slots.get(&name);
                        let rows=self.state.db.query("SELECT * FROM local_listeners WHERE hub=? AND harness=? AND session_id=? AND status!='FENCED_INACTIVE'",&[json!(name),action["harness"].clone(),action["session_id"].clone()])?;
                        for row in rows.into_iter().filter(|row| {
                            action["expected_binding"]["listener_id"]
                                .as_str()
                                .is_none_or(|id| row["listener_id"] == id)
                                && slot.is_none_or(|slot| {
                                    crate::core::auth::principal_ids_equal(
                                        string(row, "principal_id"),
                                        string(&slot.identity, "principal_id"),
                                    )
                                })
                        }) {
                            if let Err(error) =
                                detaches.retire(self, &name, string(&row, "listener_id"), "user")
                            {
                                detach_errors.push(format!("{name}: {error}"));
                            }
                        }
                    }
                }
                if action["harness"] == "human" && action["session_id"] == "default" {
                    // Fence automatic enrollment that has not committed a local row yet.
                    for name in self.session_hubs("human", "default")? {
                        if !action["hub"].is_null() && name != hub {
                            continue;
                        }
                        let id = self.session_node_id(&name, "human", "default")?;
                        if let Err(error) = detaches.retire(self, &name, &id, "user") {
                            detach_errors.push(format!("{name}: {error}"));
                        }
                    }
                }
                if !detach_errors.is_empty() {
                    return Err(format!("DETACH_PENDING: {}", detach_errors.join("; ")));
                }
                let bound = action.get("expected_authority").is_some();
                let mut result = json!({"ok":true});
                if bound {
                    result["detach_status"] = json!("complete");
                    result["warnings"] = json!([]);
                }
                Ok(detaches.settle(result, !bound))
            }
            "setup_remove_app" => {
                let id = action["harness"]
                    .as_str()
                    .ok_or("INVALID_INPUT: harness required")?;
                let p = self
                    .plugins
                    .find_by_id(id)
                    .ok_or("UNSUPPORTED_HARNESS: Unknown harness")?;
                let notice = p
                    .post_disconnect_hint
                    .clone()
                    .unwrap_or("Disconnected · Active listeners stopped".into());
                let mut detach_errors = Vec::new();
                for row in self
                    .state
                    .active()?
                    .into_iter()
                    .filter(|r| r["harness"] == id)
                {
                    if let Err(error) = detaches.retire(
                        self,
                        string(&row, "hub"),
                        string(&row, "listener_id"),
                        "disconnected",
                    ) {
                        detach_errors.push(error);
                    }
                }
                self.caller_cache
                    .lock()
                    .map_err(|_| "Caller cache lock poisoned")?
                    .retain(|_, v| v["harness"] != id);
                if let Some(activity) = self.session_activity.as_mut() {
                    activity.remove_candidates(id);
                }
                let mut result = json!({"ok":true,"notice":notice,"detach_status":if detach_errors.is_empty(){"complete"}else{"pending"},"warnings":detach_errors});
                if !detach_errors.is_empty() {
                    result["warning"] = json!(detach_errors.join("; "));
                }
                Ok(detaches.settle(result, false))
            }
            "unlisten_all" => {
                // Bulk stop owns Hub policy even when no listener is active.
                let selected_hub = action.get("hub").filter(|hub| !hub.is_null());
                let (targets, damaged_error) = match configured_hubs(&self.config_snapshot()?) {
                    Ok(configured) => (
                        configured
                            .into_iter()
                            .map(|(name, _)| name)
                            .filter(|name| selected_hub.is_none_or(|hub| hub == name.as_str()))
                            .collect::<Vec<_>>(),
                        None,
                    ),
                    Err(error) if selected_hub.is_none() => {
                        (self.registration_targets(action)?, Some(error))
                    }
                    Err(error) => return Err(error),
                };
                if targets.is_empty() && action["hub"].is_string() {
                    return Err("INVALID_INPUT: Unknown hub".into());
                }
                for name in &targets {
                    self.stop_discovery(name);
                }
                let mut outcomes = Vec::new();
                let mut local_errors = Vec::new();
                let mut policy_errors = Vec::new();
                for row in self.state.active()?.into_iter().filter(|row| {
                    row["harness"] != "human" && selected_hub.is_none_or(|hub| row["hub"] == *hub)
                }) {
                    match detaches.retire(
                        self,
                        string(&row, "hub"),
                        string(&row, "listener_id"),
                        "user",
                    ) {
                        Ok(true) => outcomes
                            .push(json!({"hub":row["hub"],"listener_id":row["listener_id"],
                            "removed":true,"detach_status":"complete"})),
                        Ok(false) => {}
                        Err(error) => local_errors.push(format!(
                            "{} ({}): {error}",
                            string(&row, "hub"),
                            string(&row, "listener_id")
                        )),
                    }
                }
                // From the first retirement onward, no failure may bypass settlement.
                let mut durable_commit = !outcomes.is_empty();
                for name in targets {
                    match self.state.db.execute(
                        "UPDATE local_listeners SET user_stopped=1,retirement_reason=NULL
                         WHERE hub=? AND harness!='human' AND status NOT IN ('FENCED_INACTIVE','ACTIVE')
                           AND (user_stopped!=1 OR retirement_reason IS NOT NULL)",
                        &[json!(name)],
                    ) {
                        Ok(rows) => durable_commit |= rows > 0,
                        Err(error) => local_errors.push(format!("{name}: {error}")),
                    }
                    // A damaged profile cannot safely receive a policy patch. Keep
                    // the file intact and stop enrollment in the running authority.
                    if damaged_error.is_some() {
                        if let Some(slot) = self.slots.get_mut(&name) {
                            slot.config["autoListen"] = json!(false);
                        }
                        continue;
                    }
                    match self
                        .auto_listen_profile(&name)
                        .and_then(|profile| self.publish_auto_listen_locked(&name, false, &profile))
                    {
                        Ok(()) => durable_commit = true,
                        Err(error) => policy_errors.push(format!("{name}: {error}")),
                    }
                }
                if let Some(error) = damaged_error {
                    policy_errors.push(format!("config.json: {error}"));
                }
                let incomplete = !local_errors.is_empty() || !policy_errors.is_empty();
                let committed = durable_commit || !incomplete;
                let mut value = json!({"ok":committed,"committed":committed,"removed":outcomes.len(),
                    "outcomes":outcomes,"detach_status":"complete","warnings":[],
                    "local_errors":local_errors,"policy_errors":policy_errors});
                if incomplete {
                    let diagnostic = if committed { "warning" } else { "error" };
                    value[diagnostic] = if committed {
                        json!(format!("Removed on this host: {}", outcomes.len()))
                    } else {
                        json!("Stop failed. No changes were saved on this host.")
                    };
                    for (label, errors) in [
                        ("Local stop incomplete", local_errors),
                        ("Auto-Listen could not be turned off", policy_errors),
                    ] {
                        if !errors.is_empty() {
                            super::super::mcp::add_warning(
                                &mut value,
                                diagnostic,
                                &format!("{label}: {}", errors.join("; ")),
                            );
                        }
                    }
                }
                Ok(detaches.settle(value, false))
            }
            "set_listen_mode" => {
                let mode = string(action, "listen_mode");
                if !matches!(mode, "auto" | "manual") {
                    return Err("INVALID_INPUT: listen_mode must be auto or manual".into());
                }
                let row = self
                    .state
                    .listener(&hub, string(action, "listener_id"))?
                    .filter(|r| r["harness"] != "human" && r["status"] == "ACTIVE")
                    .ok_or("LISTENER_NOT_FOUND: Session is not active")?;
                let activity = self
                    .session_activity
                    .as_ref()
                    .into_iter()
                    .flat_map(|a| a.candidates())
                    .find(|c| {
                        c["harness"] == row["harness"] && c["session_id"] == row["session_id"]
                    })
                    .and_then(|c| crate::core::state::qualifying_activity(&c));
                let at = activity.map(|(_, at)| at).unwrap_or_else(now_ms);
                self.state.db.execute("UPDATE local_listeners SET listen_mode=?,retirement_reason=NULL,retired_activity_revision=NULL,last_activity_at_ms=CASE WHEN listen_mode='manual' AND ?='auto' THEN MAX(COALESCE(last_activity_at_ms,0),?) ELSE last_activity_at_ms END WHERE hub=? AND listener_id=?", &[json!(mode),json!(mode),json!(at),json!(hub),row["listener_id"].clone()])?;
                if let Some(runtime) = self.hubs.get_mut(&hub) {
                    runtime
                        .observations
                        .remove(&HubWorker::Listener(string(&row, "listener_id").into()));
                }
                wake_daemon();
                Ok(ToolCall::Ready(json!({"ok":true,"committed":true})))
            }
            "setup_disconnect_all" => {
                let mut result = json!({"ok":true});
                let purge = action["purge_data"] == true;
                let rows = match self.state.active() {
                    Ok(rows) => rows,
                    Err(error) if purge => {
                        super::super::mcp::add_warning(
                            &mut result,
                            "warning",
                            &format!("Cannot read bindings for detach: {error}"),
                        );
                        return Ok(ToolCall::Ready(result));
                    }
                    Err(error) => return Err(error),
                };
                for row in rows
                    .into_iter()
                    .filter(|row| purge || row["harness"] != "human")
                {
                    let hub = string(&row, "hub");
                    if let Err(error) =
                        detaches.retire(self, hub, string(&row, "listener_id"), "disconnected")
                    {
                        // A disabled Hub defers detach after committing local retirement.
                        // Only the data-retaining variant requires a durable local retirement.
                        if !purge && coded_error(&error).0 != "DETACH_PENDING" {
                            return Err(error);
                        }
                        super::super::mcp::add_warning(
                            &mut result,
                            "warning",
                            &format!("{hub}: {error}"),
                        );
                    }
                }
                Ok(detaches.settle(result, false))
            }
            "set_auto_listen" => {
                if !self.slots.contains_key(&hub) {
                    return Err("INVALID_INPUT: Enabled hub required".into());
                }
                let enabled = action["enabled"]
                    .as_bool()
                    .ok_or("INVALID_INPUT: enabled must be a boolean")?;
                let expected =
                    expected_profile.ok_or("STATE_ERROR: Auto-listen profile missing")?;
                let projection =
                    self.set_auto_listen_locked(&hub, enabled, expected, &mut detaches)?;
                Ok(detaches.settle(committed_projection(json!({"ok":true}), projection), false))
            }
            _ => Err(format!("INVALID_INPUT: Unknown registration edit: {op}")),
        }
    }
}
#[cfg(test)]
#[test]
fn companion_listen_rejects_missing_and_replaced_authority_before_enrollment() -> Result<(), String>
{
    let mut fixture = super::super::event_tests::Fixture::new()?;
    let s = &mut fixture.service;
    let authority = s.hub_authority(s.slot("work")?);
    let mut listen =
        json!({"op":"listen_session","hub":"work","harness":"agent","session_id":"initial"});
    assert!(s.validate_companion_action(&listen).is_err());
    listen["expected_authority"] = authority.clone();
    for op in [
        "channel_save",
        "channel_unpair",
        "unlisten_session",
        "set_scope",
        "set_listen_mode",
        "human_inbox_update",
        "set_human_device",
    ] {
        let action = json!({"op":op,"hub":"work","expected_authority":authority});
        assert!(s.validate_companion_action(&action).is_err(), "{op}");
    }
    s.validate_companion_action(&listen)?;
    let queued = s.prepare_action(&listen, None, false)?;
    let access = s.access.clone();
    s.mutate_config(|raw| {
        raw["hubs"]["work"]["enabled"] = json!(false);
        Ok(())
    })?;
    s.reload_slots()?;
    assert_eq!(
        s.validate_companion_action(&listen).unwrap_err(),
        super::super::mcp::STALE_HUB
    );
    s.mutate_config(|raw| {
        raw["hubs"]["work"]["enabled"] = json!(true);
        Ok(())
    })?;
    s.reload_slots()?;
    assert_ne!(authority, s.hub_authority(s.slot("work")?));
    assert_eq!(
        s.validate_companion_action(&listen).unwrap_err(),
        super::super::mcp::STALE_HUB
    );
    assert_eq!(s.action(&listen).unwrap_err(), super::super::mcp::STALE_HUB);
    assert_eq!(
        run_captured(&Mutex::new(&mut *s), access, &queued).unwrap_err(),
        super::super::mcp::STALE_HUB
    );
    assert!(!s
        .state
        .active()?
        .iter()
        .any(|row| row["harness"] == "agent"));
    listen["expected_authority"] = s.hub_authority(s.slot("work")?);
    s.validate_companion_action(&listen)?;
    assert_eq!(s.action(&listen)?["ok"], true);
    Ok(())
}
