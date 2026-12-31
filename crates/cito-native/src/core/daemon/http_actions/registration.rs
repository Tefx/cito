//! Authority-bound local registration edits.
use super::*;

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
                return Err(STALE_HUB.into());
            }
        }
        Ok(())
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
            return Err(STALE_HUB.into());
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
        if matches!(action["op"].as_str(), Some("set_human_device")) {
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
            .hub_workers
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
            if *expected != self.action_binding(self.slot(&hub)?, action)? {
                return Err(STALE_HUB.into());
            }
        }
        let op = string(action, "op");
        let mut detaches = Detaches::default();
        match op {
            "set_human_device" => {
                let id = self.session_node_id(&hub, "human", "default")?;
                let removed = detaches.retire(self, &hub, &id, "user")?;
                if action.get("expected_authority").is_none() {
                    return Ok(
                        detaches.settle(json!({"ok":true,"removed":u8::from(removed)}), true)
                    );
                }
                wake_daemon();
                Ok(ToolCall::Ready(
                    json!({"ok":true,"committed":true,"hub":hub,"removed":u8::from(removed),
                    "detach_status":if detaches.is_empty() {"complete"} else {"pending"}}),
                ))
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
                // The HTTP owner removes the integration. This edit retires its bindings.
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
                let mut removed = 0usize;
                for row in self
                    .state
                    .active()?
                    .into_iter()
                    .filter(|r| r["harness"] == id)
                {
                    match detaches.retire(
                        self,
                        string(&row, "hub"),
                        string(&row, "listener_id"),
                        "disconnected",
                    ) {
                        Ok(retired) => removed += usize::from(retired),
                        Err(error) => detach_errors.push(error),
                    }
                }
                match self.caller_cache.lock() {
                    Ok(mut cache) => cache.retain(|_, v| v["harness"] != id),
                    Err(_) => detach_errors.push("Caller cache lock poisoned".into()),
                }
                if let Some(activity) = self.discovery.session_activity.as_mut() {
                    activity.remove_candidates(id);
                }
                let mut result = json!({"ok":true,"committed":removed != 0,"removed":removed,"notice":notice,"detach_status":"complete","warnings":[]});
                if !detach_errors.is_empty() {
                    result["ok"] = json!(false);
                    result["error"] = json!(detach_errors.join("; "));
                    result["detach_status"] = json!("pending");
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
                let mut any_commit = !outcomes.is_empty();
                let mut durability_unverified = false;
                for name in targets {
                    match self.state.db.execute(
                        "UPDATE local_listeners SET user_stopped=1,retirement_reason=NULL
                         WHERE hub=? AND harness!='human' AND status NOT IN ('FENCED_INACTIVE','ACTIVE')
                           AND (user_stopped!=1 OR retirement_reason IS NOT NULL)",
                        &[json!(name)],
                    ) {
                        Ok(rows) => any_commit |= rows > 0,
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
                        Ok(publication) => {
                            any_commit = true;
                            if let Err(error) = publication {
                                durability_unverified = true;
                                policy_errors.push(format!("{name}: {error}"));
                            }
                            if let Some(runtime) = self.hub_workers.hubs.get_mut(&name) {
                                runtime.observations.remove(&HubWorker::Directory);
                            }
                            wake_daemon();
                        }
                        Err(error) => policy_errors.push(format!("{name}: {error}")),
                    }
                }
                if let Some(error) = damaged_error {
                    policy_errors.push(format!("config.json: {error}"));
                }
                let incomplete = !local_errors.is_empty() || !policy_errors.is_empty();
                let committed = any_commit || !incomplete;
                let mut value = json!({"ok":committed,"committed":committed,"removed":outcomes.len(),
                    "outcomes":outcomes,"detach_status":"complete","warnings":[],
                    "local_errors":local_errors,"policy_errors":policy_errors});
                if durability_unverified {
                    value["durability"] = json!("unverified");
                }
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
                            add_warning(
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
                    .discovery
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
                if let Some(runtime) = self.hub_workers.hubs.get_mut(&hub) {
                    runtime
                        .observations
                        .remove(&HubWorker::Listener(string(&row, "listener_id").into()));
                }
                wake_daemon();
                Ok(ToolCall::Ready(json!({"ok":true,"committed":true})))
            }
            "setup_disconnect_all" => {
                let mut result = json!({"ok":true,"committed":false});
                let purge = action["purge_data"] == true;
                let rows = match self.state.active() {
                    Ok(rows) => rows,
                    Err(error) if purge => {
                        add_warning(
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
                    match detaches.retire(self, hub, string(&row, "listener_id"), "disconnected") {
                        Ok(true) => result["committed"] = json!(true),
                        Ok(false) => {}
                        Err(error) if !purge => {
                            result["ok"] = json!(false);
                            result["error"] = json!(format!("{hub}: {error}"));
                            break;
                        }
                        Err(error) => {
                            add_warning(&mut result, "warning", &format!("{hub}: {error}"))
                        }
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
                let receipt =
                    self.set_auto_listen_locked(&hub, enabled, expected, &mut detaches)?;
                Ok(detaches.settle(receipt, false))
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
    let super::prepare::ActionCaller::Resolve(meta) = s.action_caller(&listen)? else {
        panic!("Expected provider request")
    };
    let caller = s.caller(&meta, true)?;
    let queued = s.prepare_action(&listen, None, false, caller)?;
    let access = s.access.clone();
    s.mutate_config(|raw| {
        raw["hubs"]["work"]["enabled"] = json!(false);
        Ok(())
    })?;
    s.reload_slots()?;
    assert_eq!(s.validate_companion_action(&listen).unwrap_err(), STALE_HUB);
    s.mutate_config(|raw| {
        raw["hubs"]["work"]["enabled"] = json!(true);
        Ok(())
    })?;
    s.reload_slots()?;
    assert_ne!(authority, s.hub_authority(s.slot("work")?));
    assert_eq!(s.validate_companion_action(&listen).unwrap_err(), STALE_HUB);
    assert_eq!(s.action(&listen).unwrap_err(), STALE_HUB);
    assert_eq!(
        run_captured(&Mutex::new(&mut *s), access, &queued).unwrap_err(),
        STALE_HUB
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
