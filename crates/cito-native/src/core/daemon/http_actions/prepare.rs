//! Action admission, local edits and capture of deferred Hub work.
use super::*;
use crate::core::daemon::HubAccess;
use crate::core::primitives::LOCAL_HUB_URL;
use crate::core::state::{ActivityBulk, ActivityMutation};

pub(super) fn edit_host<S: std::borrow::BorrowMut<DaemonService>>(
    owner: &Mutex<S>,
    action: &Value,
    ui: Option<u64>,
) -> Result<Value, String> {
    edit_host_with_resolver(owner, action, ui, resolve_hosts)
}

fn edit_host_with_resolver<S: std::borrow::BorrowMut<DaemonService>>(
    owner: &Mutex<S>,
    action: &Value,
    ui: Option<u64>,
    resolve: impl FnOnce(
        &Value,
        Option<std::net::SocketAddr>,
    ) -> Result<super::super::host_server::HostChecks, String>,
) -> Result<Value, String> {
    validate_action_flags(action)?;
    let mut guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
    let s = (*guard).borrow_mut();
    s.check_action(ui)?;
    let stop = action["enabled"] == false
        && ["bind", "port", "token", "auth_mode", "trust"]
            .iter()
            .all(|key| action.get(*key).is_none());
    if stop {
        // Stopping does not provision a listener or validate dormant settings.
        // Do not overwrite unreadable JSON just to clear a single preference.
        let saved = crate::support::publication_target(&s.config.config_path).and_then(|target| {
            crate::core::config::with_config_lock(&target, || {
                let mut raw = s.raw_config()?;
                let fields = raw
                    .as_object_mut()
                    .ok_or("INVALID_INPUT: Config must be an object")?;
                let host = if !fields.contains_key("host_hub") && fields.contains_key("hostHub") {
                    "hostHub"
                } else {
                    "host_hub"
                };
                let settings = fields.entry(host).or_insert_with(|| json!({}));
                if settings.is_null() {
                    *settings = json!({});
                }
                settings
                    .as_object_mut()
                    .ok_or("INVALID_INPUT: Host hub must be an object")?
                    .insert("enabled".into(), json!(false));
                HubAccess::publish_config(
                    &target,
                    &serde_json::to_vec_pretty(&raw).map_err(|e| e.to_string())?,
                    |_| Ok(()),
                )
            })
        });
        s.host.applied_config = None;
        s.host.error = None;
        guard = HostChange::Replace(None).apply(owner, guard)?;
        let s = (*guard).borrow_mut();
        return match saved {
            Ok(publication) => settle_publication(publication, || s.reload_current()),
            Err(error) => Ok(
                json!({"ok":false,"committed":true,"error":format!("Sharing stopped, but the preference could not be saved: {error}")}),
            ),
        };
    }
    let (change, publication) = {
        let before = s.raw_config()?;
        let (_, _, rest) =
            crate::core::config::try_normalize_existing_config(Some(&before.to_string()))?;
        let (host, settings) = apply_host_hub_patch(&rest["host_hub"], action)?;
        let change = if s.host_socket_unchanged(&host) {
            HostChange::Unchanged
        } else {
            HostChange::prepare(settings, s.host.server.as_ref())?
        };
        let address = change.address(s.host.server.as_ref());
        let old_listener = s.host_listener_authority();
        drop(guard);
        let checks = resolve(&before, address)?;
        super::super::host_hub::validate_hub_endpoints_with(&before, None, |url| {
            super::super::host_server::own_host(&checks, url, address)
        })?;
        guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
        let s = (*guard).borrow_mut();
        s.check_action(ui)?;
        if old_listener != s.host_listener_authority() {
            return Err("STALE_GENERATION: Shared Hub changed during discovery; retry".into());
        }
        let publication = s.mutate_config_outcome(|raw| {
            if raw != &before {
                return Err(
                    "STALE_GENERATION: Configuration changed during discovery; retry".into(),
                );
            }
            raw["host_hub"] = host.clone();
            raw.as_object_mut().unwrap().remove("hostHub");
            Ok(())
        })?;
        s.host.checks = checks;
        s.host.applied_config = Some(host);
        s.host.error = None;
        (change, publication)
    };
    settle_publication(publication, || {
        guard = change.apply(owner, guard)?;
        (*guard).borrow_mut().reload_current()
    })
}

fn human_send_args(action: &Value) -> Result<(Value, SendMode), String> {
    let mut args = action.clone();
    let fields = args
        .as_object_mut()
        .ok_or("INVALID_INPUT: Action must be an object")?;
    fields.remove("op");
    fields.remove("request_id");
    let authority = fields.remove("expected_authority");
    let mode = match fields.remove("reconcile_only") {
        None | Some(Value::Bool(false)) => SendMode::Publish,
        Some(Value::Bool(true))
            if authority.is_some()
                && fields.contains_key("hub")
                && fields.get("idempotency_key").is_some_and(Value::is_string) =>
        {
            SendMode::ReconcileOnly
        }
        _ => {
            return Err(
                "INVALID_INPUT: Reconciliation requires the original Hub, authority and key".into(),
            )
        }
    };
    let parent_seq = fields.remove("parent_seq");
    validate_tool_input("cito_send", &args)?;
    if let Some(seq) = parent_seq {
        if seq.as_i64().is_none_or(|n| n <= 0) || !args["in_reply_to"].is_string() {
            return Err("INVALID_INPUT: parent_seq requires an exact reply parent".into());
        }
        args["parent_seq"] = seq;
    }
    Ok((args, mode))
}

impl DaemonService {
    fn known_rename_session(
        &self,
        harness: &Value,
        session_id: &Value,
        listener_id: &Value,
    ) -> Result<Option<Value>, String> {
        let listeners = self.state.db.query(
            "SELECT * FROM local_listeners WHERE status!='FENCED_INACTIVE'",
            &[],
        )?;
        Ok(listeners
            .into_iter()
            .chain(
                self.discovery
                    .session_activity
                    .iter()
                    .flat_map(|a| a.candidates()),
            )
            .find(|row| {
                (harness.is_null() || *harness == row["harness"])
                    && (session_id.is_null() || *session_id == row["session_id"])
                    && (listener_id.is_null() || *listener_id == row["listener_id"])
                    && ((harness.is_string() && session_id.is_string()) || listener_id.is_string())
            }))
    }

    pub(super) fn prepare_action(
        &mut self,
        action: &Value,
        ui_generation: Option<u64>,
        recover: bool,
    ) -> Result<ToolCall, String> {
        if !action.is_object() {
            return Err("INVALID_INPUT: Action must be an object".into());
        }
        let op = string(action, "op");
        if matches!(
            op,
            "control"
                | "approval_decide"
                | "management_policy"
                | "session_grants"
                | "set_device_host_name"
        ) && action.get("caller").is_some()
        {
            return Err("INVALID_INPUT: Management actions on this channel are Human-only".into());
        }
        // Interactive sign-in must enter through the daemon's single-flight
        // dispatcher; it is not the reconnect/enable mutation below.
        if interactive_login(action) {
            return Err("INVALID_INPUT: Sign-in requires the daemon login dispatcher".into());
        }
        match op {
            "hub_action"
                if !matches!(action["action"].as_str(), Some("disconnect" | "reconnect")) =>
            {
                return Err("INVALID_INPUT: Unknown hub action".into())
            }
            "set_human_device" if !action["attach"].is_boolean() => {
                return Err("INVALID_INPUT: attach must be a boolean".into())
            }
            "set_device_host_name" => {
                action_hub(action)?;
                if action["host_id"]
                    .as_str()
                    .is_none_or(|id| id.trim().is_empty())
                {
                    return Err("INVALID_INPUT: host_id is required".into());
                }
                let name = action
                    .get("host_name")
                    .ok_or("INVALID_INPUT: host_name is required")?;
                if !name.is_null() {
                    crate::core::config::validate_host_name(name)?;
                }
            }
            "set_launch_at_login" if !action["enabled"].is_boolean() => {
                return Err("INVALID_INPUT: enabled must be a boolean".into())
            }
            "open_directory" | "query_directory" if action["mode"] == "activity" => {
                let hub = Self::directory_hub(action)?;
                self.set_activity_selector(action, hub)?;
                // Supersede queued/in-flight Directory work before publishing local Activity.
                self.begin_directory_request(action);
                return self
                    .directory_result(
                        action,
                        None,
                        None,
                        Ok(json!({"listeners":[],"matched_count":0,"online_count":0})),
                    )
                    .map(ToolCall::Ready);
            }
            "quit" | "close_settings" | "close_directory" | "close_menu" => {
                match op {
                    "quit" => request_shutdown(),
                    "close_settings" => self.companion.active_settings_hub = None,
                    "close_directory" => {
                        self.companion.directory_open = false;
                        self.companion.directory_pending = None;
                    }
                    _ => self.companion.menu_open = false,
                }
                return Ok(ToolCall::Ready(json!({"ok":true})));
            }
            _ => {}
        }
        if action.get("expected_profile_generation").is_some()
            && matches!(
                op,
                "hub_action"
                    | "setup_toggle_hub"
                    | "setup_remove_hub"
                    | "setup_reorder_hub"
                    | "setup_set_default_hub"
            )
        {
            self.check_profile_generation(action, &self.raw_config()?, action_hub(action)?)?;
        }
        if matches!(op, "hub_action" | "setup_toggle_hub") {
            let hub = action_hub(action)?;
            if op == "setup_toggle_hub" && !action["enabled"].is_boolean() {
                return Err("INVALID_INPUT: enabled must be a boolean".into());
            }
            if hub != "local" && self.raw_config()?["hubs"].get(hub).is_none() {
                return Err("NOT_FOUND: Unknown hub".into());
            }
        }
        if matches!(op, "unlisten_session" | "unlisten_all") {
            if action
                .get("hub")
                .is_some_and(|v| !v.is_null() && !v.is_string())
            {
                return Err("INVALID_INPUT: hub must be a string".into());
            }
            if op == "unlisten_session" && action["harness"] != "human" {
                super::super::mcp::validate_agent_session(
                    string(action, "harness"),
                    string(action, "session_id"),
                )?;
            }
            if action["harness"] == "human" && action["session_id"] != "default" {
                return Err("INVALID_INPUT: Human session must be default".into());
            }
        }
        if op == "get_snapshot" && action["read_only"] == true {
            return self.snapshot().map(ToolCall::Ready);
        }
        // Reject conflicting Activity selectors before reload or any local write.
        let default_filter;
        let activity = match op {
            "ack_signals" => Some(ActivityMutation::acknowledge(action)?),
            "clear_activity_history" => {
                default_filter = self.companion.activity_filter.clone();
                Some(ActivityMutation::clear(action, &default_filter)?)
            }
            "mark_activity_read" => {
                Some(ActivityMutation::protected(action, ActivityBulk::MarkRead)?)
            }
            "clear_activity_history_protected" => Some(ActivityMutation::protected(
                action,
                ActivityBulk::ClearHistory,
            )?),
            _ => None,
        };
        // Reconcile a CLI commit before reload consumes the runtime pre-image
        // (and turns a credential cleanup warning into an admission failure).
        let removed_from = action
            .get("removed_from")
            .filter(|_| op == "setup_remove_hub");
        if !recover && removed_from.is_none() {
            self.reload_current()?;
        }
        self.validate_action_authority(action)?;
        if let Some(mutation) = activity {
            let acknowledged_count = self.state.mutate_activity(mutation, &self.host_id)?;
            self.flush_acks();
            let receipt = match op {
                "clear_activity_history" => {
                    json!({"ok":true,"committed":true,"acknowledged_count":acknowledged_count})
                }
                "ack_signals" => {
                    if !mutating_action(action) {
                        self.push_ui_result(Some(action));
                    }
                    json!({"ok":true})
                }
                _ => json!({"ok":true,"committed":true}),
            };
            return Ok(ToolCall::Ready(receipt));
        }
        if op == "set_human_device"
            && (ui_generation.is_some()
                || action.get("expected_authority").is_some()
                || action.get("expected_binding").is_some())
            && (action.get("expected_authority").is_none()
                || action.get("expected_binding").is_none()
                || !action["hub"].is_string())
        {
            return Err(
                "INVALID_INPUT: This Mac device edits require the captured Hub and local binding"
                    .into(),
            );
        }
        if op == "rename_session"
            && (action.get("hub").is_some()
                || action.get("expected_authority").is_some()
                || action.get("expected_binding").is_some())
        {
            let hub = action_hub(action)?;
            let slot = self.slot(hub)?;
            let mut targeted = action.clone();
            if action.get("expected_authority").is_some()
                || action.get("expected_binding").is_some()
            {
                if !action["expected_authority"].is_object()
                    || !action["expected_binding"].is_object()
                    || !action["listener_id"].is_string()
                {
                    return Err(
                        "INVALID_INPUT: Rename requires the captured Hub and local binding".into(),
                    );
                }
            } else if action["listener_id"].is_null() {
                let harness = string(action, "harness");
                let session = string(action, "session_id");
                super::super::mcp::validate_agent_session(harness, session)?;
                let row =
                    crate::core::registration::local_node(&self.state, slot, harness, session)?
                        .ok_or("LISTENER_NOT_FOUND: Session is unknown on this Hub")?;
                targeted["listener_id"] = row["listener_id"].clone();
                targeted["expected_binding"] = crate::core::registration::binding_stamp(Some(&row));
            }
            return Ok(ToolCall::HubControl {
                hub: hub.to_owned(),
                action: targeted,
            });
        }
        if matches!(op, "set_listen_mode" | "unlisten_session")
            && action.get("expected_binding").is_some()
            && action["harness"] != "human"
            && action["listener_id"].is_string()
        {
            let hub = action_hub(action)?;
            let slot = self.slot(hub)?;
            if slot.connection_status() == "connected"
                && (slot.local.is_some()
                    || slot.management.lock().is_ok_and(|cache| cache.supported))
            {
                return Ok(ToolCall::HubControl {
                    hub: hub.into(),
                    action: action.clone(),
                });
            }
        }
        if (op == "set_human_device" && action["attach"] == false)
            || matches!(
                op,
                "set_auto_listen"
                    | "unlisten_all"
                    | "set_listen_mode"
                    | "unlisten_session"
                    | "setup_remove_app"
                    | "setup_disconnect_all"
            )
        {
            let hubs = self.registration_targets(action)?;
            let expected_profile = (op == "set_auto_listen")
                .then(|| {
                    self.auto_listen_profile(
                        action["hub"].as_str().unwrap_or(&self.config.default_hub),
                    )
                })
                .transpose()?;
            return Ok(ToolCall::RegistrationEdit {
                hubs,
                action: action.clone(),
                ui_generation,
                expected_profile,
            });
        }
        let hub = action["hub"]
            .as_str()
            .unwrap_or(&self.config.default_hub)
            .to_owned();
        match op {
            "get_snapshot" => {
                self.refresh_available()?;
                for hub in self.hub_workers.hubs.values_mut() {
                    hub.observations.remove(&HubWorker::Directory);
                }
                wake_daemon();
                return self.snapshot().map(ToolCall::Ready);
            }
            "open_menu" => {
                self.companion.menu_open = true;
                self.refresh_available()?;
            }
            "set_human_device"
            | "set_device_host_name"
            | "control"
            | "approval_decide"
            | "management_policy"
            | "session_grants" => {
                self.slot(&hub)?;
                return Ok(ToolCall::HubControl {
                    hub,
                    action: action.clone(),
                });
            }
            "set_scope" | "human_inbox_update" => {
                // The companion edits a previously mounted account. Direct CLI
                // calls without a projection continue to target the current account.
                if op == "human_inbox_update"
                    && ui_generation.is_some()
                    && !action["principal_id"].is_string()
                {
                    return Err(
                        "INVALID_INPUT: Inbox updates require the selected Hub account".into(),
                    );
                }
                if op == "set_scope"
                    && !action["scope"]
                        .as_str()
                        .is_some_and(|s| matches!(s, "self" | "workspace"))
                {
                    return Err("INVALID_INPUT: Invalid scope".into());
                }
                if op == "human_inbox_update"
                    && action.get("scope").is_some_and(|v| {
                        !v.is_null()
                            && !v
                                .as_str()
                                .is_some_and(|s| matches!(s, "self" | "workspace"))
                    })
                {
                    return Err("INVALID_INPUT: Invalid scope".into());
                }
                self.slot(&hub)?;
                return Ok(ToolCall::HubControl {
                    hub,
                    action: action.clone(),
                });
            }
            "send_signal" => {
                let (args, mode) = human_send_args(action)?;
                return Ok(ToolCall::Send {
                    hub,
                    args,
                    mode,
                    caller: Some(
                        json!({"harness":"human","session_id":"default","cwd":"","title":"Human"}),
                    ),
                });
            }
            "rename_session" => {
                let caller = if action.get("meta").is_some() {
                    let meta = &action["meta"];
                    let harness = string(meta, "expected_harness");
                    let session = string(meta, "expected_session_id");
                    // An explicit local title edit selects a target, not the
                    // caller. Do not ask a provider to bind the foreign shell.
                    let known = if meta["cli_cmd"] == "rename"
                        && super::super::mcp::validate_agent_session(harness, session).is_ok()
                    {
                        self.known_rename_session(
                            &meta["expected_harness"],
                            &meta["expected_session_id"],
                            &Value::Null,
                        )?
                    } else {
                        None
                    };
                    match known {
                        Some(row) => row,
                        None => self
                            .caller(meta, true)?
                            .ok_or("BINDING_REQUIRED: Caller required")?,
                    }
                } else {
                    self.known_rename_session(
                        &action["harness"],
                        &action["session_id"],
                        &action["listener_id"],
                    )?
                    .ok_or("LISTENER_NOT_FOUND: Session is unknown")?
                };
                return Ok(ToolCall::Rename {
                    caller,
                    title: string(action, "title").to_owned(),
                });
            }
            "setup_toggle_hub" | "hub_action" => {
                let enabled = if op == "setup_toggle_hub" {
                    action["enabled"] == true
                } else {
                    string(action, "action") != "disconnect"
                };
                let publication = self.mutate_config_outcome(|v| {
                    self.check_profile_generation(action, v, &hub)?;
                    if !enabled {
                        check_last_enabled_hub(v, &hub)?;
                    }
                    if v["hubs"].is_null() {
                        v["hubs"] = json!({});
                    }
                    if !v["hubs"].is_object() {
                        return Err("INVALID_INPUT: Hubs must be an object".into());
                    }
                    if v["hubs"][&hub].is_null() {
                        if hub != "local" {
                            return Err("NOT_FOUND: Unknown hub".into());
                        }
                        v["hubs"][&hub] = json!({"url":LOCAL_HUB_URL});
                    }
                    set_profile_enabled(self, v, &hub, enabled)
                })?;
                let maintenance = if !enabled {
                    self.cancel_hub_interaction(&hub);
                    Ok(())
                } else if op == "hub_action" && action["action"] == "reconnect" {
                    self.remove_slot(&hub)
                } else {
                    Ok(())
                };
                let reload = self.reload_current();
                return settle_publication(publication, || maintenance.and(reload))
                    .map(ToolCall::Ready);
            }
            "setup_remove_hub" => {
                let hub = action_hub(action)?.to_owned();
                if hub == "local" {
                    return Err("INVALID_INPUT: Cannot remove the local hub".into());
                }
                let target = crate::support::publication_target(&self.config.config_path)?;
                let publication = if let Some(backup) = removed_from {
                    let backup = backup
                        .as_str()
                        .filter(|path| {
                            target
                                .to_str()
                                .and_then(|p| path.strip_prefix(p))
                                .is_some_and(|suffix| {
                                    suffix.starts_with(".bak.")
                                        && crate::support::owned_sidecar(suffix)
                                })
                        })
                        .ok_or("INVALID_INPUT: Invalid Hub removal backup")?;
                    let backup = Path::new(backup);
                    if backup.is_symlink()
                        || !configured_hubs(&ConfigSnapshot::read(backup)?)?.contains_key(&hub)
                    {
                        return Err("NOT_FOUND: Unknown hub".into());
                    }
                    Ok(()) // The CLI already published the removal.
                } else {
                    self.mutate_config_outcome(|v| {
                        self.check_profile_generation(action, v, &hub)?;
                        if v["hubs"].get(&hub).is_none() {
                            return Err("NOT_FOUND: Unknown hub".into());
                        }
                        check_last_enabled_hub(v, &hub)?;
                        if let Some(h) = v["hubs"].as_object_mut() {
                            h.remove(&hub);
                        }
                        if let Some(order) = v.get_mut("hub_order").and_then(Value::as_array_mut) {
                            order.retain(|entry| entry.as_str() != Some(hub.as_str()));
                        }
                        repair_default_hub(v);
                        Ok(())
                    })?
                };
                // A later setup may have reused the name. Pin the current file
                // through teardown, never deleting the replacement or its token.
                let purge = crate::core::config::with_config_lock(&target, || {
                    if crate::support::publication_target(&self.config.config_path)? != target {
                        return Err(
                            "STALE_GENERATION: Configuration target changed after removal".into(),
                        );
                    }
                    let raw = self.raw_config()?;
                    let (default, remaining, _) =
                        crate::core::config::try_normalize_existing_config(Some(&raw.to_string()))?;
                    if !raw["hubs"].is_object()
                        || raw["hubs"].get(&hub).is_some()
                        || raw["pending_hub_rename"]["from"] == hub
                    {
                        return Err("STALE_GENERATION: Hub changed after removal".into());
                    }
                    let after_default = std::env::var("CITO_HUB")
                        .ok()
                        .filter(|h| !h.trim().is_empty())
                        .unwrap_or(default);
                    self.purge_hub_state(&hub, &remaining, &after_default)
                });
                let reload = self.reload_current();
                let projection = match (purge, reload) {
                    (Ok(()), Ok(())) => Ok(()),
                    (Err(e), Ok(())) | (Ok(()), Err(e)) => Err(e),
                    (Err(e1), Err(e2)) => Err(format!("{e1}; {e2}")),
                };
                return settle_publication(publication, || projection).map(ToolCall::Ready);
            }
            "setup_reorder_hub" | "setup_set_default_hub" => {
                let hub = action_hub(action)?;
                let publication = self.mutate_config_outcome(|v| {
                    self.check_profile_generation(action, v, hub)?;
                    let (_, hubs, _) =
                        crate::core::config::try_normalize_existing_config(Some(&v.to_string()))?;
                    // Use the inventory Settings displayed, including the implicit local Hub.
                    let mut order =
                        ordered_hub_names(&hubs, v.get("hub_order"), &self.config.default_hub);
                    if op == "setup_set_default_hub" {
                        if !hubs.get(hub).is_some_and(hub_enabled) {
                            return Err(
                                "INVALID_INPUT: Default Hub must be configured and enabled".into(),
                            );
                        }
                        v["default_hub"] = json!(hub);
                        repair_default_hub(v);
                    } else {
                        let idx = order
                            .iter()
                            .position(|name| name == hub)
                            .ok_or("INVALID_INPUT: Unknown configured Hub")?;
                        let neighbor = match action["direction"].as_str() {
                            Some("up") => idx.checked_sub(1),
                            Some("down") => (idx + 1 < order.len()).then_some(idx + 1),
                            _ => return Err("INVALID_INPUT: direction must be up or down".into()),
                        };
                        if let Some(neighbor) = neighbor {
                            order.swap(idx, neighbor);
                        }
                    }
                    // Pin the pre-action order even when changing a default-derived rank.
                    v["hub_order"] = json!(order);
                    Ok(())
                })?;
                return settle_publication(publication, || self.reload_current())
                    .map(ToolCall::Ready);
            }
            "copy_activity_message" | "read_activity_message" => {
                let row = self.state.activity_message(&hub, action)?;
                if op == "copy_activity_message" {
                    self.emit(json!({"op":"activity_message","request_id":action["request_id"],"message":row["message"]}));
                    return Ok(ToolCall::Ready(json!({"ok":true})));
                }
                let frame = json!({"op":"activity_message_body","ok":true,"source_op":op,"request_id":action["request_id"],"hub":hub,"signal_id":action["signal_id"],"seq":action["seq"],"message":row["message"]});
                self.emit(frame.clone());
                return Ok(ToolCall::Ready(frame));
            }
            "listen_session" => {
                // Directory candidates submit the canonical Hub. Do not fall back
                // to a different profile if that Hub is no longer available.
                let explicit_title = action.get("title").filter(|v| !v.is_null());
                if let Some(title) = explicit_title {
                    crate::core::primitives::validate_title(
                        title
                            .as_str()
                            .ok_or("INVALID_INPUT: title must be a string")?,
                    )?;
                }
                if let Some(tag) = action.get("tag") {
                    if !tag
                        .as_str()
                        .is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= 64)
                    {
                        return Err("INVALID_INPUT: Invalid tag".into());
                    }
                }
                let mut caller = action.clone();
                if caller["session_id"].is_null() {
                    caller["session_id"] = json!("default");
                }
                if caller["harness"] != "human" {
                    if !self
                        .plugins
                        .agent_plugins()
                        .iter()
                        .any(|p| p.id == string(&caller, "harness"))
                    {
                        return Err("UNSUPPORTED_HARNESS: Unknown harness".into());
                    }
                    let mut meta = json!({"expected_harness":caller["harness"],"expected_session_id":caller["session_id"],"cwd":caller["cwd"]});
                    if caller["endpoint_pid"].is_number() {
                        meta["endpoint_pid"] = caller["endpoint_pid"].clone();
                    }
                    caller = self
                        .caller(&meta, true)?
                        .ok_or("BINDING_REQUIRED: Session is not open")?;
                }
                if caller["harness"] == "human" && caller["session_id"] != "default" {
                    return Err("INVALID_INPUT: Human session must be default".into());
                }
                if caller["harness"] == "human" && string(&caller, "title").trim().is_empty() {
                    caller["title"] = json!("Human");
                }
                let about = action["about"]
                    .as_str()
                    .filter(|about| !about.trim().is_empty())
                    .unwrap_or_else(|| {
                        action["title"]
                            .as_str()
                            .unwrap_or(if caller["harness"] == "human" {
                                "Human"
                            } else {
                                "Session"
                            })
                    });
                let mut args = json!({"about":about,"scope":action["scope"]});
                if let Some(tag) = action.get("tag") {
                    args["tag"] = tag.clone();
                }
                if caller["harness"] != "human" {
                    if let Some(title) = explicit_title {
                        args["title"] = title.clone();
                    }
                }
                return Ok(ToolCall::Listen {
                    hub,
                    args,
                    caller,
                    expected_authority: action.get("expected_authority").cloned(),
                });
            }
            "set_global_shortcut" => {
                let value = action
                    .get("global_shortcut")
                    .ok_or("INVALID_INPUT: global_shortcut required")?;
                let shortcut = crate::core::config::GlobalShortcut::from_config(
                    (value != "default").then_some(value),
                )?;
                let publication = self.mutate_config_outcome(|raw| {
                    if action["if_default"] == true && raw.get("global_shortcut").is_some() {
                        return Ok(());
                    }
                    shortcut.write_to(raw.as_object_mut().unwrap())
                })?;
                let mut receipt = settle_publication(publication, || Ok(()))?;
                receipt["request_id"] = action["request_id"].clone();
                return Ok(ToolCall::Ready(receipt));
            }
            "set_launch_at_login" => {
                let enabled = action["enabled"] == true;
                let (publication, update) = self.mutate_config_with_publisher(
                    |raw| {
                        crate::core::config::write_launch_at_login(
                            raw.as_object_mut().ok_or("Config must be an object")?,
                            Some(enabled),
                        );
                        Ok(())
                    },
                    |target, bytes| {
                        crate::setup::commit_login_item(
                            enabled,
                            &self.config.state_dir,
                            &self.config.config_path,
                            &self.config.home_dir,
                            &self.plugins,
                            || HubAccess::publish_config(target, bytes, |_| Ok(())),
                        )
                    },
                )?;
                return settle_publication(publication, || {
                    update
                        .map(drop)
                        .map_err(|error| format!("Login item update failed: {error}"))
                })
                .map(ToolCall::Ready);
            }
            "refresh_available" => {
                self.refresh_available()?;
                self.poll()?;
                // A CLI setup refresh has no requesting UI surface. Let finish_action
                // publish the normal open/closed projection after poll reloaded the slots.
                if ui_generation.is_none() && action["request_id"].is_null() {
                    return Ok(ToolCall::Ready(json!({"ok":true})));
                }
            }
            _ => return Err(format!("INVALID_INPUT: Unknown UI action: {op}")),
        }
        if !mutating_action(action) {
            self.push_ui_result(Some(action));
        }
        Ok(ToolCall::Ready(json!({"ok":true})))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::daemon::{event_tests::Fixture, host_server::refresh_host};

    #[test]
    fn stopped_host_refresh_during_enable_preserves_listener_authority() -> Result<(), String> {
        let mut fixture = Fixture::new()?;
        let owner = Mutex::new(&mut fixture.service);
        let share = json!({"op":"set_host_hub","enabled":true,"bind":"127.0.0.1","port":0,"auth_mode":"none"});
        let stop = json!({"op":"set_host_hub","enabled":false});
        assert_eq!(edit_host(&owner, &share, None)?["ok"], true);
        assert_eq!(edit_host(&owner, &stop, None)?["ok"], true);
        let resolve_after_refresh = |before: &Value, address| {
            assert!(owner.lock().unwrap().host.applied_config.is_none());
            refresh_host(&owner)?;
            let guard = owner.lock().unwrap();
            assert_eq!(
                guard.host.applied_config.as_ref().unwrap()["enabled"],
                false
            );
            assert!(guard.host.server.is_none());
            assert_eq!(&guard.raw_config()?, before);
            drop(guard);
            resolve_hosts(before, address)
        };
        assert_eq!(
            edit_host_with_resolver(&owner, &share, None, resolve_after_refresh)?["ok"],
            true
        );
        assert!(owner
            .lock()
            .unwrap()
            .host
            .server
            .as_ref()
            .unwrap()
            .is_running());

        // Real config changes must still invalidate an edit across the same gap.
        let error = edit_host_with_resolver(&owner, &share, None, |before, address| {
            owner.lock().unwrap().mutate_config(|raw| {
                raw["host_name"] = json!("Another host");
                Ok(())
            })?;
            resolve_hosts(before, address)
        })
        .unwrap_err();
        assert!(
            error.starts_with("STALE_GENERATION: Configuration changed"),
            "{error}"
        );
        Ok(())
    }
}
