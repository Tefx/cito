//! Session attribution, enrollment, title changes and retirement.
use super::*;
use crate::core::transport::HubClient;

pub(in crate::core::daemon) use crate::support::session_title as default_session_title;

pub(in crate::core::daemon) fn validate_agent_session(
    harness: &str,
    session: &str,
) -> Result<(), String> {
    if !crate::core::primitives::validate_harness_id(harness)
        || harness == "human"
        || session.trim().is_empty()
    {
        return Err("INVALID_INPUT: An agent session is required".into());
    }
    Ok(())
}

impl HubAccess {
    pub(in crate::core::daemon) fn caller(
        &self,
        meta: &Value,
        required: bool,
    ) -> Result<Option<Value>, String> {
        self.caller_until(meta, required, Instant::now() + Duration::from_millis(1500))
            .map_err(|error| error.to_string())
    }

    pub(super) fn caller_until(
        &self,
        meta: &Value,
        required: bool,
        deadline: Instant,
    ) -> Result<Option<Value>, ToolError> {
        let pid_hint = crate::support::caller_pid_hint(meta, true)?.map(u64::from);
        let requested_pid = pid_hint.or_else(|| meta["_http_client"].as_u64());
        let explicit_pid = pid_hint.is_some();
        let expected = string(meta, "expected_harness").trim();
        if expected == "human" {
            return Err("FORBIDDEN: MCP callers must be agent sessions".into());
        }
        if !required
            && requested_pid.is_none()
            && expected.is_empty()
            && string(meta, "expected_session_id").is_empty()
        {
            return Ok(None);
        }
        if !expected.is_empty()
            && !self
                .plugins
                .agent_plugins()
                .iter()
                .any(|plugin| plugin.id == expected)
        {
            return Err("UNSUPPORTED_HARNESS: Unknown harness".into());
        }
        let owner = if expected.is_empty() {
            requested_pid
                .and_then(|pid| u32::try_from(pid).ok())
                .filter(|pid| *pid <= i32::MAX as u32)
                .and_then(|pid| crate::support::transport_owner_harness_for(&self.plugins, pid))
        } else {
            None
        };
        let caller_env = self
            .plugins
            .filter_caller_env(&meta["_stdio"]["caller_env"]);
        let mut plugin_meta = meta.clone();
        if let Some(stdio) = plugin_meta.get_mut("_stdio").and_then(Value::as_object_mut) {
            stdio.remove("caller_env");
        }
        let mut failures = Vec::new();
        let mut plugins = self.plugins.agent_plugins();
        if expected.is_empty() && explicit_pid {
            plugins.sort_by_key(|plugin| !plugin.pid_bound);
        }
        for plugin in plugins {
            if (!expected.is_empty() && plugin.id != expected)
                || owner.is_some_and(|owner| plugin.id != owner)
            {
                continue;
            }
            if Instant::now() >= deadline {
                return Err("TOOL_TIMEOUT: Caller resolution exceeded 1500ms budget".into());
            }
            let mut request = json!({"op":"resolve_caller","meta":plugin_meta,"headers":meta["headers"],"cwd":meta["cwd"],"http_transport":true,"http_client_pid":requested_pid,"require_open":required,"explicit_session_id":if expected == plugin.id { meta["expected_session_id"].clone() } else { Value::Null },"cli_cmd":meta["cli_cmd"],"state_dir":self.config.state_dir,"env":caller_env});
            if !required {
                if let Some(cached) = requested_pid.and_then(|pid| {
                    self.caller_cache.lock().ok().and_then(|cache| {
                        cache
                            .get(&pid)
                            .filter(|caller| caller["harness"] == plugin.id)
                            .cloned()
                    })
                }) {
                    request["cached_caller"] = cached;
                }
            }
            match crate::plugins::plugin_request_with_progress(
                plugin,
                &request,
                deadline.saturating_duration_since(Instant::now()),
                |_| {
                    if shutdown_requested() {
                        Err("Caller discovery cancelled".into())
                    } else {
                        Ok(())
                    }
                },
            ) {
                Ok(reply) if reply["ok"] == true => {
                    let caller = reply["caller"].clone();
                    if string(&caller, "harness") != plugin.id
                        || string(&caller, "session_id").is_empty()
                    {
                        return Err(
                            "BINDING_REQUIRED: Provider returned an invalid caller identity".into(),
                        );
                    }
                    if !string(meta, "expected_session_id").is_empty()
                        && caller["session_id"] != meta["expected_session_id"]
                    {
                        return Err("BINDING_REQUIRED: Caller session mismatch".into());
                    }
                    if let Some(pid) = caller["endpoint_pid"]
                        .as_u64()
                        .filter(|pid| *pid > 0 && *pid <= i32::MAX as u64)
                    {
                        if let Ok(mut cache) = self.caller_cache.lock() {
                            cache.retain(|pid, _| {
                                u32::try_from(*pid).is_ok_and(crate::support::alive)
                            });
                            cache.insert(pid, caller.clone());
                            if let Some(requested_pid) = requested_pid {
                                cache.insert(requested_pid, caller.clone());
                            }
                        }
                    }
                    return Ok(Some(caller));
                }
                Ok(reply) => {
                    let code = ErrorCode::from_wire(string(&reply, "error_code"));
                    if code == Some(ErrorCode::AmbiguousCaller) {
                        return Err(ToolError::AmbiguousCaller {
                            message: string(&reply, "message").to_owned(),
                            candidates: serde_json::from_value(reply["candidates"].clone())
                                .map_err(|_| {
                                    "AMBIGUOUS_CALLER: Provider returned invalid candidate metadata"
                                })?,
                        });
                    }
                    if code == Some(ErrorCode::InvalidInput)
                        || (explicit_pid && code != Some(ErrorCode::BindingRequired))
                    {
                        return Err(format!(
                            "{}: {}",
                            string(&reply, "error_code"),
                            string(&reply, "message")
                        )
                        .into());
                    }
                    failures.push(reply)
                }
                Err(error) => {
                    failures.push(json!({"error_code":"BINDING_REQUIRED","message":error}))
                }
            }
        }
        if Instant::now() >= deadline {
            return Err("TOOL_TIMEOUT: Caller resolution exceeded 1500ms budget".into());
        }
        if !expected.is_empty()
            || explicit_pid
            || owner.is_some()
            || !string(meta, "expected_session_id").is_empty()
        {
            return Err(failures
                .first()
                .map(|reply| {
                    format!(
                        "{}: {}",
                        string(reply, "error_code"),
                        string(reply, "message")
                    )
                })
                .unwrap_or_else(|| "BINDING_REQUIRED: No caller socket bridge found".into())
                .into());
        }
        if required {
            return Err("BINDING_REQUIRED: No caller socket bridge found".into());
        }
        Ok(None)
    }
}
impl HubAccess {
    pub(in crate::core::daemon) fn rename_session(
        &self,
        harness: &str,
        session: &str,
        title: &str,
    ) -> Result<Value, String> {
        if harness.is_empty() || harness == "human" || session.is_empty() {
            return Err("INVALID_INPUT: An agent session is required".into());
        }
        self.state.set_custom_title(harness, session, title)?;
        Ok(self.settle_title(harness, session, title))
    }

    fn settle_title(&self, harness: &str, session: &str, title: &str) -> Value {
        self.propagate_session_title(harness,session,title).unwrap_or_else(|error|json!({"ok":true,"committed":true,"title":title,"warning":error,"warnings":[{"message":error}]}))
    }

    fn propagate_session_title(
        &self,
        harness: &str,
        session: &str,
        title: &str,
    ) -> Result<Value, String> {
        let mut warnings = Vec::new();
        let mut outcomes = Vec::new();
        for row in self
            .state
            .active()?
            .into_iter()
            .filter(|r| r["harness"] == harness && r["session_id"] == session)
        {
            let hub = string(&row, "hub");
            let action = json!({"op":"rename_session","harness":harness,"session_id":session,
                "listener_id":row["listener_id"],"title":title,"expected_binding":crate::core::registration::binding_stamp(Some(&row))});
            match self.execute_hub_control(hub, &action) {
                Ok(receipt) => outcomes.push(receipt),
                Err(error) => {
                    outcomes.push(json!({"hub":hub,"ok":false,"committed":false,"error":error}));
                    warnings.push(json!({"hub":hub,"message":error}));
                }
            }
        }
        let warning = (!warnings.is_empty()).then(|| {
            warnings
                .iter()
                .map(|w| string(w, "message"))
                .collect::<Vec<_>>()
                .join("; ")
        });
        Ok(
            json!({"ok":true,"committed":true,"title":title,"outcomes":outcomes,"warning":warning,"warnings":warnings}),
        )
    }

    pub(in crate::core::daemon) fn listen(
        &self,
        hub: &str,
        args: &Value,
        caller: &Value,
    ) -> Result<Value, String> {
        self.slot(hub)?;
        let lock = self.state.registration_lock(hub)?;
        let registration = lock
            .lock()
            .map_err(|_| "STATE_ERROR: Registration lock poisoned")?;
        self.listen_locked(hub, args, caller, registration)
    }

    pub(super) fn listen_locked(
        &self,
        hub: &str,
        args: &Value,
        caller: &Value,
        registration: std::sync::MutexGuard<'_, ()>,
    ) -> Result<Value, String> {
        // Registration owns the title decision for both manual and automatic enrollment.
        let slot = self.slot(hub)?;
        let mut result = crate::core::registration::register_endpoint_locked(
            &self.state,
            slot,
            &self.host_id,
            &self.host_name,
            args,
            caller,
        )?;
        drop(registration);
        // The new remote/local binding commits before the previous endpoint is revoked.
        let mut warnings = Vec::new();
        if caller["endpoint_pid"].is_number() {
            if let Err(error) =
                DaemonService::reconcile_unlistened(&self.state, slot, &self.host_id)
            {
                warnings.push(error);
            }
        }
        if caller["harness"] != "human"
            && args["title"].is_string()
            && result["maintenance_warning"].is_null()
        {
            if let Some(title) = result["title"].as_str() {
                let propagated = self.propagate_session_title(
                    string(caller, "harness"),
                    string(caller, "session_id"),
                    title,
                );
                if propagated
                    .as_ref()
                    .ok()
                    .is_none_or(|value| value["warning"].is_string())
                {
                    let warning = "Listening committed; session title maintenance is incomplete";
                    result["maintenance_warning"] = json!(warning);
                    warnings.push(warning.to_owned());
                }
            }
        }
        if let Some(previous) = result["warning"].as_str() {
            warnings.insert(0, previous.to_owned());
        }
        if !warnings.is_empty() {
            result["committed"] = json!(true);
            result["warning"] = json!(warnings.join("; "));
            result["warnings"] = json!(warnings);
        }
        // Registration commits the Hub-scoped PID and transition timestamp together.
        // Do not rewrite binding metadata after releasing registration authority.
        let _ = slot.directory();
        Ok(self.listen_receipt(slot, result))
    }

    pub(in crate::core::daemon) fn listen_receipt(
        &self,
        slot: &HubClient,
        mut result: Value,
    ) -> Value {
        let hub = &slot.name;
        if configured_auth_mode(&slot.config) == Some("oidc") && result["scope"] == "self" {
            let warning = crate::core::mcp_protocol::ONLY_ME_LISTEN_WARNING;
            if let Some(warnings) = result["warnings"].as_array_mut() {
                warnings.push(json!(warning));
            } else {
                result["warnings"] = json!([warning]);
            }
        }
        result["trust"] = json!(crate::core::state::effective_trust(
            string(&slot.config, "url"),
            Some(0),
            slot.route_trust(),
        )
        .as_str());
        result["display_address"] = json!(crate::core::identity::display_address_for(
            hub,
            &self.config.default_hub,
            &json!({"owner_user":slot.identity["owner_user"],"principal_id":slot.identity["principal_id"],"harness":result["harness"],"listener_id":result["canonical_listener_id"]}),
            &super::super::projection::address_peers(&self.state, slot),
            &slot.identity,
        ));
        result["listener_id"] = json!(self.scoped(hub, string(&result, "listener_id")));
        result
    }

    pub(in crate::core::daemon) fn session_hubs(
        &self,
        harness: &str,
        session: &str,
    ) -> Result<Vec<String>, String> {
        let mut hubs: Vec<_> = self.slots.keys().cloned().collect();
        hubs.extend(self.state.db.query("SELECT DISTINCT hub FROM local_listeners WHERE harness=? AND session_id=? AND status!='FENCED_INACTIVE'", &[json!(harness),json!(session)])?.iter().map(|row| string(row,"hub").to_owned()));
        hubs.sort();
        hubs.dedup();
        Ok(hubs)
    }
    /// Resolve retirement from live identity or the durable offline binding.
    pub(in crate::core::daemon) fn session_node_id(
        &self,
        hub: &str,
        harness: &str,
        session: &str,
    ) -> Result<String, String> {
        match self.slot(hub) {
            Ok(slot) => crate::core::registration::local_node_id(&self.state, slot, harness, session),
            Err(error) => self.state.db.query("SELECT listener_id FROM local_listeners WHERE hub=? AND harness=? AND session_id=? AND status!='FENCED_INACTIVE' ORDER BY binding_generation DESC LIMIT 1", &[json!(hub),json!(harness),json!(session)])?.first().map(|row| string(row,"listener_id").to_owned()).ok_or(error),
        }
    }

    /// Stop intent exists even if this session has never been enrolled.
    pub(in crate::core::daemon) fn ensure_agent_stop_row(
        &self,
        hub: &str,
        harness: &str,
        session: &str,
    ) -> Result<String, String> {
        validate_agent_session(harness, session)?;
        match self.slot(hub) {
            Err(_) => return self.session_node_id(hub, harness, session),
            Ok(slot) if slot.closed.load(Ordering::Acquire) => return Err(STALE_HUB.into()),
            _ => {}
        }
        let lock = self.state.registration_lock(hub)?;
        let _guard = lock
            .lock()
            .map_err(|_| "STATE_ERROR: Registration lock poisoned")?;
        self.ensure_agent_stop_row_locked(hub, harness, session)
    }
    pub(in crate::core::daemon) fn ensure_agent_stop_row_locked(
        &self,
        hub: &str,
        harness: &str,
        session: &str,
    ) -> Result<String, String> {
        validate_agent_session(harness, session)?;
        let Ok(slot) = self.slot(hub) else {
            return self.session_node_id(hub, harness, session);
        };
        let id = crate::core::registration::local_node_id(&self.state, slot, harness, session)?;
        let host_name = self.host_name.current();
        self.state.db.transaction(|db| {
        if slot.closed.load(Ordering::Acquire) { return Err(STALE_HUB.into()); }
        // The replacement URL may have the same deterministic node ID. Old
        // signals remain tied to their recorded authority, not the new Stop row.
        db.execute("DELETE FROM local_listeners WHERE hub=? AND listener_id=? AND status='FENCED_INACTIVE'", &[json!(hub),json!(id)])?;
        db.execute("INSERT OR IGNORE INTO local_listeners(hub,listener_id,public_id,principal_id,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status,user_stopped,retirement_reason,hub_url) VALUES(?,?,?,?,?,?,?,?,?,'','','','self','UNLISTENED',1,'user',?)", &[json!(hub),json!(id),json!(crate::core::identity::public_listener_id(string(&slot.identity,"owner_user"),&id)),slot.identity["principal_id"].clone(),slot.identity["owner_user"].clone(),json!(self.host_id),json!(host_name),json!(harness),json!(session),json!(slot.binding_url())])?;
        Ok(()) })?;
        Ok(id)
    }
}
impl HubAccess {
    pub(in crate::core::daemon) fn retire_captured(
        &self,
        hub: &str,
        id: &str,
        reason: &str,
    ) -> Result<bool, String> {
        let lock = self.state.registration_lock(hub)?;
        let client = self.slot(hub).ok();
        let guard = lock
            .lock()
            .map_err(|_| "STATE_ERROR: Registration lock poisoned")?;
        let (active, target) =
            self.retire_local_locked(hub, id, reason, client.map(|slot| slot.closed.as_ref()))?;
        drop(guard);
        if let Some(target) = target {
            self.drain_detach(&target)
                .map_err(|e| format!("DETACH_PENDING: {e}"))?;
        }
        Ok(active)
    }

    pub(super) fn drain_detach(&self, target: &DetachTarget) -> Result<(), String> {
        let client = self.slot(&target.hub)?;
        let lock = self.state.registration_lock(&target.hub)?;
        let _guard = lock
            .lock()
            .map_err(|_| "STATE_ERROR: Registration lock poisoned")?;
        DaemonService::reconcile_detach_locked(&self.state, client, &self.host_id, target)
    }

    pub(super) fn retire_local_locked(
        &self,
        hub: &str,
        id: &str,
        reason: &str,
        replaced: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(bool, Option<DetachTarget>), String> {
        let client = self.slot(hub).ok();
        let row = self.state.listener(hub, id)?;
        if row
            .as_ref()
            .is_some_and(|r| r["status"] == "FENCED_INACTIVE")
        {
            return Err(STALE_HUB.into());
        }
        let offline_url = if client.is_none() && row.as_ref().is_none_or(|r| r["hub_url"].is_null())
        {
            // A damaged config must not prevent local retirement. Without a
            // known endpoint we cannot safely enqueue a remote detach.
            self.raw_config()
                .and_then(|raw| {
                    crate::core::config::try_normalize_existing_config(Some(&raw.to_string()))
                })
                .ok()
                .and_then(|(_, hubs, _)| {
                    hubs.get(hub)
                        .map(|h| crate::core::config::configured_hub_url(h).to_owned())
                })
        } else {
            None
        };
        let active = row.as_ref().is_some_and(|row| row["status"] == "ACTIVE");
        let host_name = self.host_name.current();
        let target = self.state.db.transaction(|c| {
            if replaced.is_some_and(|closed| closed.load(Ordering::Acquire)) { return Err(STALE_HUB.into()); }
            c.execute("DELETE FROM wake_retries WHERE hub=? AND listener_id=?", &[json!(hub),json!(id)])?;
            if row.is_some() {
                c.execute("UPDATE local_signals SET state='STORED_PASSIVE',held_reason='unlistened',dispatcher_token=NULL WHERE hub=? AND listener_id=? AND acknowledged_at_ms IS NULL AND state IN ('RECEIVED','DISPATCHING')", &[json!(hub),json!(id)])?;
                c.execute("UPDATE local_listeners SET status='UNLISTENED',updated_at=?,listen_mode=CASE WHEN ?='auto_disabled' THEN 'auto' ELSE listen_mode END,user_stopped=CASE WHEN harness!='human' AND ?='user' THEN 1 ELSE user_stopped END,retirement_reason=CASE WHEN harness!='human' THEN ? ELSE NULL END,retired_activity_revision=CASE WHEN ?='idle' THEN last_activity_revision ELSE retired_activity_revision END,dispatcher_token=NULL,lease_until_ms=0 WHERE hub=? AND listener_id=?", &[json!(now_ms()),json!(reason),json!(reason),json!(reason),json!(reason),json!(hub),json!(id)])?;
            } else if let Some(client) = client.filter(|client|id==listener_id(string(&client.identity,"principal_id"),"human","default")) {
                // Persist intent before queued automatic enrollment can obtain the lock.
                c.execute("INSERT OR IGNORE INTO local_listeners(hub,listener_id,public_id,principal_id,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status) VALUES(?,?,?,?,?,?,?,'human','default','','','Human','self','UNLISTENED')",&[
                    json!(hub),json!(id),json!(crate::core::identity::public_listener_id(string(&client.identity,"owner_user"),id)),
                    client.identity["principal_id"].clone(),client.identity["owner_user"].clone(),json!(self.host_id),json!(host_name)])?;
            } else { return Ok(None); }
            if let Some(url) = client.map(|slot| slot.binding_url()).or(offline_url) {
                c.execute("UPDATE local_listeners SET hub_url=? WHERE hub=? AND listener_id=? AND hub_url IS NULL", &[json!(url),json!(hub),json!(id)])?;
            }
            c.execute("INSERT INTO pending_hub_detaches(hub,listener_id,hub_url) SELECT hub,listener_id,hub_url FROM local_listeners WHERE hub=? AND listener_id=? AND hub_url<>'' ON CONFLICT(hub,listener_id) DO UPDATE SET hub_url=excluded.hub_url", &[json!(hub),json!(id)])?;
            DetachTarget::pending_on(c, hub, id)
        })?;
        if let Some(row) = &row {
            self.state.invalidate_discovery(string(row, "harness"))?;
        }
        Ok((active, target))
    }
}
