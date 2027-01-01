//! Action settlement, reset completion and correlated UI receipts.
use super::*;
use crate::core::primitives::split_scoped_id;

/// HTTP status is independent of an operation's business and commit receipts.
pub(super) struct ActionReply {
    pub(super) status: u16,
    pub(super) body: Value,
}

impl ActionReply {
    pub(super) fn encode(action: &Value, result: Result<Value, String>) -> Self {
        match result {
            Ok(body) => {
                let status = if committed_failure(&body)
                    || (action["op"] == "setup_apply" && body["ok"] == false)
                {
                    400
                } else if body["ok"] == false
                    && matches!(
                        string(action, "op"),
                        "unlisten_all" | "setup_remove_app" | "setup_disconnect_all"
                    )
                {
                    500
                } else {
                    200
                };
                Self { status, body }
            }
            Err(error) => {
                let mut body = json!({"ok":false,"error":error});
                let status = if channel_action_kind(action)
                    == Some(super::super::channels::ChannelActionKind::Mutation)
                {
                    super::super::channels::encode_channel_error(&mut body, &error)
                } else {
                    let code = crate::core::http_boundary::coded_error(&error).0;
                    if code == ErrorCode::StaleGeneration.wire()
                        || (action["op"] == "set_device_host_name" && code == "UNSUPPORTED")
                    {
                        body["error_code"] = json!(code);
                        body["committed"] = json!(false);
                    }
                    // A rejected Hub request has not published anything, whether
                    // it asked for a preview or a save. Successful previews are not receipts.
                    if matches!(
                        string(action, "op"),
                        "set_host_name" | "setup_save_hub" | "paste_hub_invite"
                    ) {
                        body["committed"] = json!(false);
                    }
                    400
                };
                Self { status, body }
            }
        }
    }
}

pub(in crate::core::daemon) fn settle_publication(
    published: Result<(), crate::support::AtomicWriteError>,
    project: impl FnOnce() -> Result<(), String>,
) -> Result<Value, String> {
    use crate::support::AtomicWriteError;
    match published {
        Ok(()) => Ok(committed_projection(json!({"ok":true}), project())),
        Err(AtomicWriteError::NotPublished(error)) => Err(error),
        Err(error @ AtomicWriteError::Published { .. }) => {
            let mut receipt = json!({"ok":false,"committed":true,"durability":"unverified","error":error.to_string()});
            if let Err(error) = project() {
                add_warning(
                    &mut receipt,
                    "warning",
                    &format!("Local refresh failed: {error}"),
                );
            }
            Ok(receipt)
        }
    }
}

fn project_receipt(mut value: Value, projection: Result<(), String>) -> Value {
    if value["committed"] == false || value["outcome_unknown"] == true {
        if let Err(error) = projection {
            add_warning(
                &mut value,
                "warning",
                &format!("Local refresh failed: {error}"),
            );
        }
        value
    } else {
        committed_projection(value, projection)
    }
}

pub(super) fn fail_after_prefix(
    result: Result<Value, String>,
    error: String,
) -> Result<Value, String> {
    match result {
        Ok(mut value) if value["committed"] == true => {
            value["ok"] = json!(false);
            add_warning(&mut value, "error", &error);
            Ok(value)
        }
        Ok(value) if value["ok"] == false => Ok(value),
        Err(primary) => Err(primary),
        _ => Err(error),
    }
}

pub(super) fn remove_app<S: std::borrow::BorrowMut<DaemonService>>(
    owner: &Mutex<S>,
    access: &HubAccess,
    work: &ToolCall,
    action: &Value,
) -> Result<Value, String> {
    let id = string(action, "harness");
    let plugin = access
        .plugins
        .find_by_id(id)
        .ok_or("UNSUPPORTED_HARNESS: Unknown harness")?;
    let removal = crate::setup::remove_plugin_setup(
        plugin,
        &access.config.state_dir,
        &access.config.config_path,
        &access.config.home_dir,
    );
    let actions = removal.as_deref().unwrap_or_default();
    let committed = actions
        .iter()
        .any(crate::setup::SetupAction::changed_integration);
    let warnings: Vec<_> = actions
        .iter()
        .filter(|a| a.status == "warning")
        .map(|a| format!("{}: {}", a.target, a.detail))
        .collect();
    let prefix = || {
        let mut receipt = json!({"ok":true,"committed":committed,"warnings":warnings});
        if !warnings.is_empty() {
            receipt["warning"] = json!(warnings.join("; "));
        }
        Ok(receipt)
    };
    match owner.lock() {
        Ok(mut guard) => (*guard).borrow_mut().invalidate_setup(id),
        Err(_) => {
            return fail_after_prefix(prefix(), "Daemon lock poisoned after plugin removal".into())
        }
    }
    removal?;
    let mut result = match run_captured(owner, access.clone(), work) {
        Ok(value) => value,
        Err(error) => return fail_after_prefix(prefix(), error),
    };
    result["committed"] = json!(committed || result["committed"] == true);
    if !warnings.is_empty() {
        add_warning(&mut result, "warning", &warnings.join("; "));
        let mut combined = result["warnings"]
            .as_array_mut()
            .map(std::mem::take)
            .unwrap_or_default();
        combined.extend(warnings.into_iter().map(Value::String));
        result["warnings"] = json!(combined);
    }
    Ok(result)
}

// A preference reset can commit before the independent data purge fails.
fn committed_failure(receipt: &Value) -> bool {
    receipt["ok"] == false && receipt["committed"] == true
}

pub(super) fn settle_action(
    service: &Arc<Mutex<DaemonService>>,
    action: &Value,
    ui_generation: Option<u64>,
    mut result: Result<Value, String>,
    login: Option<&LoginRequest>,
) -> Result<Value, String> {
    let mut s = service.lock().map_err(|_| "Daemon lock poisoned")?;
    if refreshes_setup(action) {
        let (guard, inspection) = settle_setup(service, s, ui_generation)?;
        s = guard;
        if let Err(error) = s.validate_ui_generation(ui_generation) {
            return result.map(|value| project_receipt(value, Err(error)));
        }
        if let Err(error) = inspection {
            result = result.map(|value| project_receipt(value, Err(error)));
        }
    } else if action["op"] != "send_signal" {
        // Composer actions settle under their original guard.
        if let Err(error) = s.validate_ui_generation(ui_generation) {
            return match result {
                Ok(value) if value["committed"] == true => {
                    Ok(committed_projection(value, Err(error)))
                }
                Err(primary) if primary == super::login::BROWSER_HANDOFF_UNAVAILABLE => {
                    Err(primary)
                }
                _ => Err(error),
            };
        }
    }
    if login.is_some_and(|request| {
        // Request rejection is not evidence about the Hub or its credentials.
        if matches!(
            result
                .as_ref()
                .err()
                .and_then(|error| action_error_code(error)),
            Some(ErrorCode::HubDisabled | ErrorCode::Conflict | ErrorCode::StaleGeneration)
        ) {
            return false;
        }
        let hub = string(action, "hub");
        s.hub_control(hub)
            .and_then(|control| request.cancellation_error(control))
            .is_none()
            && login_profile(&s.config.config_path, hub)
                .is_ok_and(|current| same_profile_authority(&current, &request.profile))
    }) {
        s.record_hub_result(action, &result, None);
    }
    let failure = match &result {
        Ok(value) if value["ok"] == false && value["error"].is_string() => {
            Some(string(value, "error"))
        }
        Err(error) => Some(error.as_str()),
        Ok(_) => None,
    };
    if let Some(error) = failure {
        let op = string(action, "op");
        let has_receipt = match op {
            "open_settings" => s
                .companion
                .active_settings_hub
                .as_deref()
                .is_some_and(|hub| {
                    if action["hub"].as_str().unwrap_or(&s.config.default_hub) != hub {
                        return false;
                    }
                    let settings = s.settings_for_hub(hub);
                    if settings["channel_inventory_error"] != error {
                        return false;
                    }
                    // Carry both projections in one frame. The companion knows the
                    // active tab and can fall back to a banner from this receipt.
                    s.emit(
                        json!({"op":"settings","ok":false,"settings":settings,"hub":hub,
                    "source_op":op,"request_id":action["request_id"],"error":error}),
                    );
                    true
                }),
            "set_host_hub" => true,
            "setup_save_hub" => {
                // The companion correlates the receipt to the current form, or
                // presents it as a standalone error if no form owns the request.
                if s.companion.active_settings_hub.is_some() {
                    s.emit_settings_receipt(action, &result, None);
                    true
                } else {
                    false
                }
            }
            "send_signal" => s.composer_owns_action(action),
            _ if refreshes_setup(action) => {
                s.emit_settings_receipt(action, &result, None);
                true
            }
            _ => {
                channel_action_kind(action)
                    == Some(super::super::channels::ChannelActionKind::Mutation)
            }
        };
        if !has_receipt {
            let hub = action["hub"]
                .as_str()
                .or_else(|| (op == "open_settings").then_some(s.config.default_hub.as_str()));
            let mut frame = json!({"op":"error","ok":false,"error":error,"request_id":action["request_id"],"hub":hub});
            if interactive_login(action) && action.get("browser_handoff").is_some() {
                if let Some(code) = action_error_code(error) {
                    frame["error_code"] = json!(code.wire());
                }
            }
            let origin = action
                .get("expected_authority")
                .filter(|_| authority_bound_action(action));
            if origin.is_some() {
                frame["authority_changed"] = json!(s.validate_action_authority(action).is_err());
            }
            correlate_receipt(&mut frame, action, hub, origin.cloned().unwrap_or_default());
            if let Ok(value) = &result {
                frame["committed"] = value["committed"].clone();
                if let Some(durability) = result
                    .as_ref()
                    .ok()
                    .and_then(|value| value.get("durability"))
                {
                    frame["durability"] = durability.clone();
                }
            } else if op == "set_host_name" {
                frame["committed"] = json!(false);
            }
            // A standalone error must not be discarded as a stale form or
            // composer result by the companion's request-correlation guards.
            if !matches!(op, "send_signal" | "setup_save_hub") {
                frame["source_op"] = action["op"].clone();
            }
            s.emit(frame);
        }
    }
    if (action["op"] == "paste_hub_invite" && action["parse_only"] == true)
        || (action["op"] == "get_snapshot" && action["read_only"] == true)
    {
        return result;
    }
    if refreshes_setup(action) && failure.is_none() {
        s.emit_settings_receipt(action, &result, None);
        s.push_ui_result(Some(action));
    } else {
        s.push_ui();
    }
    drop(s);
    wake_daemon();
    result
}

impl DaemonService {
    /// A companion open admits a subscription, not a synchronous Hub read.
    /// The existing poll owner refreshes the currently selected slot, then
    /// projects only the live Settings subscription and its current authority.
    pub(super) fn subscribe_settings(&mut self, action: &Value) -> Result<Value, String> {
        let hub = action
            .get("hub")
            .map_or(Ok(self.config.default_hub.as_str()), |value| {
                value
                    .as_str()
                    .filter(|hub| !hub.trim().is_empty())
                    .ok_or("INVALID_INPUT: hub must be a non-empty string")
            })?
            .to_owned();
        self.companion.active_settings_hub = Some(hub.clone());
        let result = json!({"ok":true,"hub":hub,"source_op":"open_settings","request_id":action["request_id"]});
        let mut frame = result.clone();
        frame["op"] = json!("settings");
        frame["settings"] = self.settings_for_hub(&hub);
        correlate_receipt(&mut frame, action, Some(&hub), Value::Null);
        if !self.emit(frame) {
            return Err("UNAVAILABLE: Settings subscription receipt could not be delivered".into());
        }
        Ok(result)
    }

    pub(super) fn finish_action<'a, S: std::borrow::BorrowMut<DaemonService>>(
        owner: &'a Mutex<S>,
        mut guard: std::sync::MutexGuard<'a, S>,
        action: &Value,
        operation: &Value,
        (resolved_hub, authority): (Option<&str>, Value),
        lifecycle: Option<&ConfigSnapshot>,
        result: Result<Value, String>,
    ) -> Result<Value, String> {
        let ingress_ui = (*guard).borrow_mut().companion.generation;
        let mut result = result;
        if let Some(before) = lifecycle.filter(|_| {
            operation["op"] == "setup_disconnect_all"
                && result.as_ref().is_ok_and(|value| value["ok"] != false)
        }) {
            let s = (*guard).borrow_mut();
            let plugins = s.plugins.clone();
            let config = s.config.clone();
            let target = match crate::support::publication_target(&config.config_path) {
                Ok(target) => target,
                Err(error) => return fail_after_prefix(result, error),
            };
            let purge = operation["purge_data"] == true;
            drop(guard);
            let removal = crate::setup::IntegrationRemoval::preflight(&plugins);
            guard = owner
                .lock()
                .map_err(|_| "Daemon lock poisoned during disconnect")?;
            let s = (*guard).borrow_mut();
            let preflight = (|| {
                before.check_current(&config.config_path)?;
                s.check_action(Some(ingress_ui))?;
                if !purge && s.state.active()?.iter().any(|r| r["harness"] != "human") {
                    return Err(
                        "STALE_GENERATION: Active bindings changed during disconnect".into(),
                    );
                }
                if purge {
                    s.check_update_reset()?;
                }
                Ok(())
            })();
            if let Err(error) = preflight {
                return fail_after_prefix(result, error);
            }
            // Fence enrollment while applying the admitted plan. Never take the service
            // mutex under the config lock: other writers acquire them in the opposite order.
            s.lifecycle.fence_purge();
            drop(guard);
            let removed = crate::core::config::with_config_lock(&target, || {
                before.check_current(&config.config_path)?;
                if crate::support::publication_target(&config.config_path)? != target {
                    return Err(
                        "STALE_GENERATION: Configuration target changed during disconnect".into(),
                    );
                }
                let warning = if purge {
                    crate::setup::reset_purge_config(&config, before, &target, &plugins)?
                } else {
                    None
                };
                let mut actions = removal.apply();
                actions.extend(warning);
                Ok(actions)
            });
            guard = owner
                .lock()
                .map_err(|_| "Daemon lock poisoned during disconnect")?;
            let s = (*guard).borrow_mut();
            s.lifecycle.release_purge();
            for p in plugins.agent_plugins() {
                s.invalidate_setup(&p.id);
            }
            match removed.map(|actions| {
                if let Ok(value) = &mut result {
                    if purge
                        || actions
                            .iter()
                            .any(crate::setup::SetupAction::changed_integration)
                    {
                        value["committed"] = json!(true);
                    }
                    let warnings = actions
                        .into_iter()
                        .filter(|a| matches!(a.status.as_str(), "warning" | "conflict"))
                        .map(|action| format!("{}: {}", action.target, action.detail));
                    for warning in warnings {
                        add_warning(value, "warning", &warning);
                        if let Some(items) = value["warnings"].as_array_mut() {
                            items.push(json!(warning));
                        }
                    }
                }
                s.begin_disconnect(purge)
            }) {
                Err(error) | Ok(Err(error)) if !purge => result = fail_after_prefix(result, error),
                Err(error) => result = fail_after_prefix(result, error),
                Ok(Err(error)) => {
                    if let Ok(value) = &mut result {
                        crate::setup::purge_failure(
                            value,
                            &format!("could not begin local data purge: {error}"),
                        );
                    }
                }
                Ok(Ok(None)) => {}
                Ok(Ok(Some(workers))) => {
                    // The reset owns admission until all retired workers have exited.
                    let s = (*guard).borrow_mut();
                    let engine = s.local.clone();
                    let listener = s.host.server.take();
                    let mut activity = s.discovery.session_activity.take();
                    let check = s.retire_update_check();
                    drop(guard);
                    if let Some(worker) = check {
                        let _ = worker.join();
                    }
                    workers.join();
                    engine.shutdown_before(|| drop(listener));
                    let shutdown = activity.as_mut().map(|a| a.shutdown()).transpose();
                    guard = owner
                        .lock()
                        .map_err(|_| "Daemon lock poisoned during reset")?;
                    let s = (*guard).borrow_mut();
                    s.discovery.session_activity = Some(
                        crate::core::session_activity::SessionActivity::new(&s.config, &s.plugins),
                    );
                    if let (Err(error), Ok(value)) = (shutdown, &mut result) {
                        add_warning(value, "warning", &format!("Badge cleanup failed: {error}"));
                    }
                    let database = s.finish_purge();
                    drop(guard);
                    let purge = crate::setup::finish_data_purge(&config, database);
                    guard = owner
                        .lock()
                        .map_err(|_| "Daemon lock poisoned during reset")?;
                    (*guard).borrow_mut().lifecycle.release_purge();
                    if let (Err(error), Ok(value)) = (purge, &mut result) {
                        crate::setup::purge_failure(
                            value,
                            &format!("local data purge failed: {error}"),
                        );
                    }
                }
            }
        }
        let s = (*guard).borrow_mut();
        let result = result
            .map(|value| match string(operation, "op") {
                "setup_disconnect_all" => project_receipt(value, s.reload_current()),
                _ => value,
            })
            .map(|mut value| {
                if mutating_action(action)
                    && value["ok"] != false
                    && value.get("committed").is_none()
                {
                    value["ok"] = json!(true);
                    value["committed"] = json!(true);
                }
                if let Some(name) = resolved_hub {
                    value["redirect_port"] = s
                        .slots
                        .get(name)
                        .map(|slot| slot.config["redirectPort"].clone())
                        .unwrap_or(Value::Null);
                }
                value
            });
        if ingress_ui != s.companion.generation {
            return result.map(|v| {
                project_receipt(v, Err("STALE_GENERATION: UI changed during reset".into()))
            });
        }
        if action["op"] == "listen_session" {
            if let Ok(mut receipt) = result {
                // MCP returns its scoped public address as listener_id. Directory rows
                // distinguish the canonical listener, the public ID and its Hub scope.
                let scoped = string(&receipt, "listener_id");
                receipt["public_id"] = json!(split_scoped_id(scoped).map_or(scoped, |(_, id)| id));
                receipt["scoped_id"] = receipt["listener_id"].take();
                receipt["listener_id"] = receipt["canonical_listener_id"].clone();
                let mut frame = json!({"op":"state", "source_op":"listen_session", "request_id":receipt["request_id"],
                    "ok":true, "committed":true, "hub":receipt["hub"], "listener_id":receipt["listener_id"],
                    "public_id":receipt["public_id"], "scoped_id":receipt["scoped_id"],
                    "display_address":receipt["display_address"], "warning":receipt["warning"],
                    "authority_changed":receipt["authority_changed"]});
                correlate_receipt(&mut frame, action, receipt["hub"].as_str(), authority);
                frame["target"]["listener_id"] = receipt["listener_id"].clone();
                s.emit(frame);
                s.push_ui();
                return Ok(receipt);
            }
        }
        s.record_hub_result(operation, &result, resolved_hub);
        let settings_receipt = action["op"] == "set_host_hub"
            || (operation["op"] == "setup_save_hub" && result.is_ok());
        if settings_receipt {
            s.emit_settings_receipt(action, &result, resolved_hub);
        }
        // Keep the legacy state refresh paired with Settings receipts. Only
        // Settings owns their advisory; Composer uses its dedicated receipt.
        let state_receipt = result.as_ref().ok().filter(|value| {
            action["op"] == "unlisten_all"
                || value.get("settlement").is_some()
                || matches!(string(action, "op"), "management_policy" | "session_grants")
                || (value["committed"] == true
                    && value["ok"] != false
                    && action["op"] != "send_signal"
                    && !refreshes_setup(action))
        });
        if let Some(value) = state_receipt {
            let failed = value["ok"] == false;
            let mut frame = json!({"op":if failed {"error"} else {"state"},"ok":!failed,
                "committed":value["committed"],"source_op":action["op"],"request_id":action["request_id"]});
            if failed {
                frame["error"] = value["error"].clone();
                frame["hub"] = action["hub"].clone();
            }
            if !settings_receipt {
                for key in [
                    "warning",
                    "maintenance_warning",
                    "authority_changed",
                    "detach_status",
                    "removed",
                    "outcomes",
                    "local_errors",
                    "policy_errors",
                    "outcome_unknown",
                    "durability",
                    "settlement",
                    "device_name",
                    "policy",
                    "trust_domain",
                    "grants",
                    "warnings",
                ] {
                    if let Some(field) = value.get(key) {
                        frame[key] = field.clone();
                    }
                }
            }
            let hub = resolved_hub
                .or_else(|| value["hub"].as_str())
                .or_else(|| authority["hub"].as_str())
                .or_else(|| action["hub"].as_str())
                .or_else(|| action["name"].as_str())
                .or_else(|| (action["op"] == "set_host_hub").then_some("local"))
                .map(str::to_owned);
            correlate_receipt(&mut frame, action, hub.as_deref(), authority);
            if failed || frame["authority_changed"] == true {
                s.emit(frame);
                s.push_ui();
            } else {
                s.push_ui_receipt(Some(frame), true);
            }
        } else {
            s.push_ui();
        }
        result
    }

    pub(super) fn emit_settings_receipt(
        &self,
        action: &Value,
        result: &Result<Value, String>,
        saved_hub: Option<&str>,
    ) {
        let ok = result.as_ref().is_ok_and(|value| value["ok"] != false);
        let mut frame = json!({"op":"settings", "ok":ok, "committed":false, "source_op":action["op"], "request_id":action["request_id"], "settings":self.ui_settings()});
        match result {
            Ok(value) => {
                frame["committed"] = json!(value["committed"] == true);
                for key in [
                    "warning",
                    "warnings",
                    "maintenance_warning",
                    "error",
                    "durability",
                    "removed",
                    "outcomes",
                    "detach_status",
                    "local_errors",
                    "outcome_unknown",
                ] {
                    if let Some(field) = value.get(key) {
                        frame[key] = field.clone();
                    }
                }
                if action["op"] == "setup_apply" {
                    if value["outcome_unknown"] == true && value.get("committed").is_none() {
                        frame.as_object_mut().unwrap().remove("committed");
                    }
                    for key in ["post_setup_hint", "app_outcomes", "error_code"] {
                        if let Some(field) = value.get(key) {
                            frame[key] = field.clone();
                        }
                    }
                }
                if let Some(name) = saved_hub {
                    frame["hub"] = json!(name);
                } else if let Some(name) = value["config"]["resolved_name"].as_str() {
                    frame["config"] = json!({"resolved_name":name});
                }
            }
            Err(error) => frame["error"] = json!(error),
        }
        if action["op"] == "setup_apply" {
            frame["harness"] = action["harness"].clone();
        }
        let hub = saved_hub
            .or_else(|| (action["op"] == "set_host_hub").then_some("local"))
            .or_else(|| action["hub"].as_str());
        let original_hub = edited_hub(action);
        let hub = hub.or(original_hub.as_deref());
        // Configuration commits are local. A live slot under this name can
        // belong to the previous profile if post-save reconciliation failed.
        correlate_receipt(&mut frame, action, hub, Value::Null);
        self.emit(frame);
    }

    fn composer_owns_action(&self, action: &Value) -> bool {
        self.companion.directory_is_open() && super::super::action::has_request_id(action)
    }

    pub(super) fn composer_authority_current(&self, action: &Value) -> bool {
        let Some(expected) = action.get("expected_authority") else {
            return true; // Legacy and direct callers target the current profile.
        };
        let hub = string(action, "hub");
        self.slot(hub)
            .is_ok_and(|slot| self.hub_authority_matches(slot, expected))
    }

    pub(super) fn emit_composer_result(
        &self,
        action: &Value,
        result: &Result<Value, String>,
        authority_changed: bool,
        authority: Value,
    ) {
        let mut frame =
            json!({"op":"composer_result","request_id":action["request_id"],"ok":result.is_ok()});
        if super::super::action::has_request_id(action) {
            frame["source_op"] = json!("send_signal");
            // A failed lookup or transport error does not establish non-publication.
            if let Err(error) = result {
                frame["outcome_unknown"] = json!(
                    action["reconcile_only"] == true
                        || !matches!(
                            action_error_code(error),
                            Some(
                                ErrorCode::StaleGeneration
                                    | ErrorCode::ListenerNotFound
                                    | ErrorCode::ForbiddenTargetScope
                                    | ErrorCode::SelfSendForbidden
                                    | ErrorCode::Forbidden
                                    | ErrorCode::Unauthorized
                            )
                        )
                );
            }
            frame["committed"] = json!(result.is_ok());
            frame["authority_changed"] = json!(authority_changed);
        }
        match result {
            Ok(value) => {
                frame["hub"] = value["hub"].clone();
                frame["signal_id"] = value["scoped_signal_id"].clone();
                let warning = |key: &str| value[key].as_str().filter(|text| !text.is_empty());
                match (warning("warning"), warning("maintenance_warning")) {
                    (Some(visibility), Some(maintenance)) => {
                        // Older companions prefer maintenance_warning to warning.
                        // Send a single display advisory so neither is hidden.
                        frame["warning"] = json!(format!("{visibility}\n{maintenance}"));
                    }
                    (visibility, maintenance) => {
                        if let Some(maintenance) = value.get("maintenance_warning") {
                            frame["maintenance_warning"] = maintenance.clone();
                        }
                        if let Some(warning) = visibility.or(maintenance) {
                            frame["warning"] = json!(warning);
                        }
                    }
                }
            }
            Err(error) => frame["error"] = json!(error),
        }
        let hub = frame["hub"]
            .as_str()
            .or_else(|| authority["hub"].as_str())
            .or_else(|| action["hub"].as_str())
            .map(str::to_owned);
        correlate_receipt(&mut frame, action, hub.as_deref(), authority);
        self.emit(frame);
    }

    fn record_hub_result(
        &mut self,
        action: &Value,
        result: &Result<Value, String>,
        resolved_hub: Option<&str>,
    ) {
        if matches!(
            string(action, "op"),
            "hub_action" | "setup_save_hub" | "setup_toggle_hub"
        ) {
            let saving = action["op"] == "setup_save_hub";
            let mut hubs = Vec::new();
            if saving {
                hubs.extend(edited_hub(action));
                // A failed edit belongs to its source, not to the proposed destination.
                if result.is_ok() || hubs.is_empty() {
                    if let Some(hub) = resolved_hub {
                        hubs.push(hub.to_owned());
                    } else {
                        hubs.extend(resolve_explicit_hub_name(string(action, "name")));
                    }
                }
            } else {
                hubs.push(
                    action["hub"]
                        .as_str()
                        .or_else(|| action["name"].as_str())
                        .filter(|h| !h.is_empty())
                        .unwrap_or(&self.config.default_hub)
                        .to_owned(),
                );
            }
            hubs.sort_unstable();
            hubs.dedup();
            for hub in hubs {
                match result {
                    Ok(_) => {
                        self.clear_hub_error(&hub);
                    }
                    Err(_) if self.hub_control(&hub).is_none() => continue,
                    Err(error) => {
                        let transient = matches!(
                            action_error_code(error),
                            Some(
                                ErrorCode::HubUnavailable
                                    | ErrorCode::Unavailable
                                    | ErrorCode::InternalError
                                    | ErrorCode::AuthUnavailable
                                    | ErrorCode::Unauthorized
                            )
                        );
                        self.set_hub_error(&hub, error.clone(), transient);
                    }
                }
            }
        }
    }

    fn begin_disconnect(
        &mut self,
        purge: bool,
    ) -> Result<Option<super::super::HubWorkerDrain>, String> {
        self.caller_cache
            .lock()
            .map_err(|_| "Caller cache lock poisoned")?
            .clear();
        if purge {
            let logins = self
                .hub_workers
                .hubs
                .values_mut()
                .filter_map(|hub| hub.control.as_mut()?.login.take())
                .collect::<Vec<_>>();
            for attempt in &logins {
                attempt.cancelled.store(true, Ordering::SeqCst);
            }
            for attempt in &logins {
                drop(
                    attempt
                        .published
                        .lock()
                        .map_err(|_| "Login lock poisoned")?,
                );
            }
            for slot in self.slots.values() {
                slot.close_and_drain()?;
            }
            self.lifecycle.fence_purge();
            return Ok(Some(self.take_hub_worker_drain()));
        }
        self.clear_disconnected_candidates();
        Ok(None)
    }

    fn clear_disconnected_candidates(&mut self) {
        if let Some(activity) = self.discovery.session_activity.as_mut() {
            for plugin in self.access.plugins.agent_plugins() {
                activity.remove_candidates(&plugin.id);
            }
        }
    }

    fn finish_purge(&mut self) -> Result<(), String> {
        self.updates.known = None;
        self.updates.phase = super::super::UpdatePhase::Idle;
        self.updates.next_check = Instant::now() + super::super::DaemonUpdates::INTERVAL;
        self.slots.clear();
        self.sync_activity_authorities()?;
        for hub in self.hub_workers.hubs.values_mut() {
            hub.channel_inventory = None;
            hub.mcp_health = None;
            hub.observations.clear();
        }
        self.companion.active_settings_hub = None;
        self.cancel_logins();
        self.join_recoveries();
        (|| -> Result<(), String> {
            self.local.close_database()?;
            self.state.db.close()?;
            crate::setup::purge_database_files(&self.config.state_dir)?;
            let (state, local) = Self::open_databases(&self.config)?;
            self.state = state;
            self.sync_activity_authorities()?;
            self.local = local;
            self.record_owner()
        })()
        .inspect_err(|_| request_shutdown())?;
        self.clear_disconnected_candidates();
        Ok(())
    }
}
