use super::{shutdown_requested, DaemonService};
use crate::core::{identity::string, transport::HubClient};
use crate::plugins::LoadedPlugins;
use serde_json::{json, Map, Value};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(super) struct ChannelInventory {
    pub(super) identity: Value,
    serial: Mutex<()>,
    pub(super) cached: Mutex<CachedChannelInventory>,
}

pub(super) struct CachedChannelInventory {
    pub(super) value: Value,
    pub(super) completed_gen: u64,
    pub(super) failed_test_refresh: Option<String>,
    refreshed_at: Instant,
    event_revision: u64,
}

impl CachedChannelInventory {
    pub(super) fn current_for(&self, slot: &HubClient) -> bool {
        self.value["status"] != "error"
            && self.event_revision == slot.event_revision()
            && self.refreshed_at.elapsed() < Duration::from_secs(30)
    }

    pub(super) fn refresh_due(&self, slot: &HubClient, selected: bool) -> bool {
        slot.auth_valid()
            && (self.completed_gen == 0
                || if self.value["status"] == "error" {
                    self.refreshed_at.elapsed() >= Duration::from_secs(1)
                } else {
                    !self.current_for(slot)
                        || (selected && self.refreshed_at.elapsed() >= Duration::from_secs(1))
                })
    }
}

impl ChannelInventory {
    pub(super) fn new(identity: Value) -> Self {
        Self {
            identity,
            serial: Mutex::new(()),
            cached: Mutex::new(CachedChannelInventory {
                value: json!({"status":"loading"}),
                completed_gen: 0,
                failed_test_refresh: None,
                refreshed_at: Instant::now(),
                event_revision: 0,
            }),
        }
    }
    pub(super) fn refresh(&self, slot: &HubClient, observed_gen: u64) -> Result<(), String> {
        let _serial = self.serial.lock().map_err(|e| e.to_string())?;
        // A read queued behind an inventory request or mutation shares its result.
        let current = self.cached.lock().map_err(|e| e.to_string())?.completed_gen;
        if !slot.auth_valid() {
            return Ok(());
        }
        if current == observed_gen {
            self.fetch_locked(slot, None)?;
        }
        Ok(())
    }
    fn mutate(
        &self,
        slot: &HubClient,
        plugins: &LoadedPlugins,
        action: &Value,
    ) -> Result<Value, String> {
        let _serial = self.serial.lock().map_err(|e| e.to_string())?;
        if slot.closed.load(Ordering::SeqCst) || shutdown_requested() {
            return Err("HUB_UNAVAILABLE: Channel request cancelled".into());
        }
        let mut result = run_channel_action(slot, plugins, action)?;
        // A Hub result (including a delivered test failure) can change inventory.
        // Preflight and admission errors never reach this post-operation read.
        let test_request = action["request_id"]
            .as_str()
            .filter(|_| action["op"] == "channel_test" && result["ok"] != false);
        if let Err(error) = self.fetch_locked(slot, test_request) {
            super::mcp::add_warning(&mut result, "maintenance_warning", &error);
        }
        Ok(result)
    }
    // Both callers hold serial; cached is never held across remote I/O.
    fn fetch_locked(&self, slot: &HubClient, test_request: Option<&str>) -> Result<(), String> {
        if slot.closed.load(Ordering::SeqCst) || shutdown_requested() {
            return Err("HUB_UNAVAILABLE: Channel request cancelled".into());
        }
        // An event during the read belongs to the next refresh.
        let event_revision = slot.event_revision();
        let result = channel_list(slot);
        if slot.closed.load(Ordering::SeqCst) || shutdown_requested() {
            return Err("HUB_UNAVAILABLE: Channel request cancelled".into());
        }
        let mut cached = self.cached.lock().map_err(|e| e.to_string())?;
        cached.completed_gen = cached
            .completed_gen
            .checked_add(1)
            .ok_or("Channel inventory generation exhausted")?;
        // Authorization belongs to Hub readiness, not the channel inventory. Keep
        // the last inventory; the credential revision makes its bindings stale.
        if result.is_err() && !slot.auth_valid() {
            return Ok(());
        }
        // Bind provenance to this observation under the cache lock. A later
        // read may replace it before the mutation's settings receipt is emitted.
        let refresh_error = result.as_ref().err().cloned();
        cached.failed_test_refresh = refresh_error.as_ref().and(test_request).map(str::to_owned);
        cached.value = match result {
            Ok(value) => value,
            Err(error) => {
                let mut value = json!({"status":"error","detail":error});
                if let Some(channels) = cached.value["channels"].as_array() {
                    value["channels"] = json!(channels);
                }
                value
            }
        };
        cached.refreshed_at = Instant::now();
        cached.event_revision = event_revision;
        refresh_error.map_or(Ok(()), Err)
    }
}

pub(super) fn overlay_inbox_state(channel: &mut Value, paused: bool) {
    channel["inbox_paused"] = json!(paused);
    channel["delivery_enabled"] =
        json!(channel["enabled"] == true && channel["configured"] == true && !paused);
    if paused
        && channel["warning"] != true
        && matches!(string(channel, "status"), "ready" | "paused")
    {
        channel["detail"] = json!("Delivery is paused while the Human Inbox is paused");
    }
}

pub(super) fn remote_channels_identity(slot: &HubClient) -> Value {
    json!([slot.endpoint(), slot.identity["principal_id"]])
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ChannelActionKind {
    Read,
    Mutation,
}

pub(super) fn channel_action_kind(action: &Value) -> Option<ChannelActionKind> {
    match string(action, "op") {
        "open_settings" => Some(ChannelActionKind::Read),
        "channel_save"
        | "save_hub_service"
        | "disconnect_human_channel"
        | "channel_toggle"
        | "channel_unpair"
        | "channel_cancel_pair"
        | "channel_test"
        | "channel_pair" => Some(ChannelActionKind::Mutation),
        _ => None,
    }
}

fn channel_list(slot: &HubClient) -> Result<Value, String> {
    let inventory = slot.rpc("human_channels_list", &json!({}))?;
    if !inventory["channels"]
        .as_array()
        .is_some_and(|items| items.iter().all(Value::is_object))
    {
        return Err("INVALID_INPUT: Channel inventory must contain an array of objects".into());
    }
    Ok(inventory)
}

fn channel_id(action: &Value) -> Result<&str, String> {
    action["channel_id"]
        .as_str()
        .ok_or_else(|| "INVALID_INPUT: channel_id required".into())
}

fn channel_rpc(action: &Value) -> Result<&'static str, String> {
    let op = string(action, "op");
    let scope = action["scope"].as_str();
    if scope.is_some_and(|scope| !matches!(scope, "hub" | "user"))
        || (scope == Some("hub") && !matches!(op, "save_hub_service" | "channel_save"))
        || (scope == Some("user") && op == "save_hub_service")
    {
        return Err("INVALID_INPUT: Channel scope is incompatible with operation".into());
    }
    match op {
        "channel_unpair" | "disconnect_human_channel" => Ok("human_channel_disconnect"),
        "channel_pair" => Ok("human_channel_pair_start"),
        "channel_test" => Ok("human_channels_test"),
        "save_hub_service" | "channel_save" | "channel_toggle" | "channel_cancel_pair" => {
            Ok("human_channels_configure")
        }
        _ => Err("INVALID_INPUT: Unknown channel operation".into()),
    }
}

fn run_channel_action(
    slot: &HubClient,
    plugins: &LoadedPlugins,
    action: &Value,
) -> Result<Value, String> {
    let rpc = channel_rpc(action)?;
    let id = channel_id(action)?;
    let op = string(action, "op");
    let mut params = action.clone();
    params["plugin_id"] = json!(id);
    if let Some(values) = action["values"].as_object() {
        let inventory = channel_list(slot)?;
        let fields = inventory["channels"]
            .as_array()
            .and_then(|cs| cs.iter().find(|ch| ch["id"] == id))
            .and_then(|ch| ch["fields"].as_array())
            .or_else(|| plugins.find_by_id(id).map(|p| &p.fields))
            .ok_or_else(|| format!("INVALID_INPUT: Unknown human channel plugin: {id}"))?;
        let mut hub_config = Map::new();
        let mut user_config = Map::new();
        for field in fields {
            let key = string(field, "key");
            if let Some(value) = values.get(key) {
                if field["scope"] == "hub" {
                    if action["scope"] == "user" {
                        return Err(
                            "INVALID_INPUT: Personal values cannot change a Hub service field"
                                .into(),
                        );
                    }
                    hub_config.insert(key.into(), value.clone());
                } else {
                    user_config.insert(key.into(), value.clone());
                }
            }
        }
        if !hub_config.is_empty() {
            params["hub_config"] = Value::Object(hub_config);
        }
        if !user_config.is_empty() {
            params["user_config"] = Value::Object(user_config);
        }
    }
    if op == "channel_cancel_pair" {
        params["cancel_pair"] = json!(true);
    }
    if op == "channel_unpair" || (op == "disconnect_human_channel" && action["reset_hub"] != true) {
        params["reset_user"] = json!(true);
    }
    if op == "save_hub_service" || action["scope"] == "hub" {
        // Hub-only saves cannot create, edit, or resume a personal binding.
        let hub_config = params
            .get("hub_config")
            .cloned()
            .unwrap_or_else(|| json!({}));
        params = json!({"plugin_id":id,"hub_config":hub_config});
        if let Some(expected) = action.get("expected_authority") {
            params["expected_authority"] = expected.clone();
        }
        if op == "channel_save" {
            if let Some(expected) = action.get("expected_service_identity") {
                params["expected_service_identity"] = expected.clone();
            }
        }
        if let Some(mode) = action.get("inbound_mode") {
            params["inbound_mode"] = mode.clone();
        }
    }
    let result = slot.rpc(rpc, &params)?;
    if !result.is_object() {
        Err("INVALID_INPUT: Channel result must be an object".into())
    } else {
        Ok(result)
    }
}

pub(super) fn dispatch_channel_action(
    service: &Arc<Mutex<DaemonService>>,
    action: &Value,
    kind: ChannelActionKind,
    ui_generation: Option<u64>,
) -> Result<Value, String> {
    let mut settled = false;
    let outcome = (|| {
        let (slot, inventory, plugins, observed_gen) = {
            let mut s = service.lock().map_err(|_| "Daemon lock poisoned")?;
            s.validate_ui_generation(ui_generation)?;
            if s.closing || shutdown_requested() {
                return Err("Shutting down".into());
            }
            if action
                .get("hub")
                .is_some_and(|value| value.as_str().is_none_or(|s| s.trim().is_empty()))
            {
                return Err("INVALID_INPUT: hub must be a non-empty string".into());
            }
            if action
                .get("enabled")
                .is_some_and(|value| !value.is_boolean())
            {
                return Err("INVALID_INPUT: enabled must be a boolean".into());
            }
            let destructive = matches!(
                string(action, "op"),
                "channel_unpair" | "disconnect_human_channel"
            );
            if kind == ChannelActionKind::Mutation {
                channel_id(action)?;
                if destructive {
                    if action
                        .get("expected_authority")
                        .is_none_or(|v| !v.is_object())
                        || action.get("expected_service_identity").is_none_or(|v| {
                            !v.is_null() && v.as_str().is_none_or(|s| s.trim().is_empty())
                        })
                        || action.get("hub").is_none()
                    {
                        return Err(
                            "INVALID_INPUT: A Hub and captured channel authority are required"
                                .into(),
                        );
                    }
                } else if action["reset_user"] == true || action["reset_hub"] == true {
                    return Err("INVALID_INPUT: Use a confirmed channel disconnect to reset channel configuration".into());
                }
                if action["op"] == "channel_unpair" && action["reset_hub"] == true {
                    return Err("INVALID_INPUT: Unpair cannot reset the Hub service".into());
                }
            }
            s.reload_slots()?;
            let hub = action["hub"]
                .as_str()
                .unwrap_or(&s.config.default_hub)
                .to_string();
            if kind == ChannelActionKind::Read {
                s.active_settings_hub = Some(hub.clone());
                s.refresh_available()?;
            }
            if kind == ChannelActionKind::Mutation
                && action.get("expected_authority").is_some_and(|expected| {
                    !s.slot(&hub)
                        .is_ok_and(|slot| s.hub_authority_matches(slot, expected))
                })
            {
                return Err("CHANNEL_AUTHORITY_MISMATCH: The Hub changed after confirmation. Review the current channel and try again.".into());
            }
            let slot = match s.slot(&hub).cloned() {
                Ok(slot) => slot,
                Err(error) => {
                    if kind == ChannelActionKind::Read {
                        // Settings still opens for disabled hubs so they can be restored.
                        s.emit(
                            json!({"op":"settings","hub":hub,"settings":s.settings_for_hub(&hub)}),
                        );
                        return Ok(json!({"ok":true}));
                    }
                    let result = Err(error);
                    s.finish_channel_action(&hub, action, &result, true, false);
                    settled = true;
                    return result;
                }
            };
            let inventory = s.channel_inventory(&slot);
            // Pure reads can use the cached projection while this slot's owner is
            // busy. Its completion publishes fresh settings, without another RPC.
            if kind == ChannelActionKind::Read
                && matches!(
                    inventory.serial.try_lock(),
                    Err(std::sync::TryLockError::WouldBlock)
                )
            {
                s.emit(json!({"op":"settings","hub":hub,"settings":s.settings_for_hub(&hub)}));
                return Ok(json!({"ok":true}));
            }
            let observed_gen = inventory
                .cached
                .lock()
                .map_err(|e| e.to_string())?
                .completed_gen;
            (slot, inventory, s.plugins.clone(), observed_gen)
        };
        // All waits and channel I/O use the shared per-hub owner without service.
        let mut result = match kind {
            ChannelActionKind::Read => inventory
                .refresh(&slot, observed_gen)
                .map(|_| json!({"ok":true})),
            ChannelActionKind::Mutation => inventory.mutate(&slot, &plugins, action),
        };
        if kind == ChannelActionKind::Mutation {
            if let Ok(value) = &mut result {
                if value["ok"] != false {
                    value["ok"] = json!(true);
                    value["committed"] = json!(true);
                }
                value["hub"] = json!(slot.name);
                value["channel_id"] = json!(channel_id(action)?);
                value["action"] = action["op"].clone();
                value["request_id"] = action["request_id"].clone();
                value["authority_changed"] = json!(false);
            }
        }
        let mut s = service.lock().map_err(|_| "Daemon lock poisoned")?;
        s.validate_ui_generation(ui_generation)?;
        if s.closing || shutdown_requested() {
            return after_channel_action(
                result,
                kind,
                "Shutting down after channel request".into(),
            );
        }
        let reload = s.reload_slots();
        // Reload may replace authority even when it fails later. Check the live
        // slot before emitting any pairing/test payload from the original owner.
        let authority_changed = slot.closed.load(Ordering::SeqCst)
            || !s
                .slots
                .get(&slot.name)
                .is_some_and(|current| remote_channels_identity(current) == inventory.identity);
        if reload.is_err() || authority_changed {
            let warning = reload
                .err()
                .unwrap_or_else(|| "Hub authority changed after channel request committed".into());
            let result = after_channel_action(result, kind, warning).map(|mut value| {
                value["authority_changed"] = json!(authority_changed);
                value
            });
            if kind == ChannelActionKind::Mutation {
                s.finish_channel_action(&slot.name, action, &result, false, authority_changed);
                settled = true;
            }
            return result;
        }
        if kind == ChannelActionKind::Mutation {
            s.finish_channel_action(&slot.name, action, &result, true, false);
            settled = true;
        } else if result.is_ok() {
            s.emit(
                json!({"op":"settings","hub":slot.name,"settings":s.settings_for_hub(&slot.name)}),
            );
        }
        result
    })();
    if !settled && outcome.is_err() && kind == ChannelActionKind::Mutation {
        let s = service.lock().map_err(|_| "Daemon lock poisoned")?;
        s.validate_ui_generation(ui_generation)?;
        let hub = action["hub"].as_str().unwrap_or(&s.config.default_hub);
        s.finish_channel_action(hub, action, &outcome, true, false);
    }
    outcome
}

fn after_channel_action(
    result: Result<Value, String>,
    kind: ChannelActionKind,
    error: String,
) -> Result<Value, String> {
    if kind == ChannelActionKind::Read {
        return Err(error);
    }
    result.map(|mut value| {
        if value["ok"] == true {
            value["committed"] = json!(true);
        }
        super::mcp::add_warning(&mut value, "maintenance_warning", &error);
        value
    })
}

impl DaemonService {
    pub(super) fn channel_inventory(&mut self, slot: &HubClient) -> Arc<ChannelInventory> {
        let identity = remote_channels_identity(slot);
        let entry = self
            .hubs
            .entry(slot.name.clone())
            .or_default()
            .channel_inventory
            .get_or_insert_with(|| Arc::new(ChannelInventory::new(identity.clone())));
        if entry.identity != identity {
            *entry = Arc::new(ChannelInventory::new(identity));
        }
        entry.clone()
    }

    fn finish_channel_action(
        &self,
        hub: &str,
        action: &Value,
        result: &Result<Value, String>,
        project_state: bool,
        authority_changed: bool,
    ) {
        let id = channel_id(action).unwrap_or_default();
        let op = string(action, "op");
        match result {
            _ if authority_changed => {}
            Ok(result) if matches!(op, "channel_pair" | "channel_test") => {
                let mut frame = result.clone();
                frame["ok"] = json!(result["ok"] != false);
                frame["op"] = json!(if op == "channel_pair" {
                    "pair_code"
                } else {
                    "channel_test_result"
                });
                frame["channel_id"] = json!(id);
                frame["hub"] = json!(hub);
                frame["source_op"] = action["op"].clone();
                frame["request_id"] = action["request_id"].clone();
                if op == "channel_test" && frame["ok"] == true {
                    if let Some(warning) = result["maintenance_warning"].as_str() {
                        let detail = result["detail"].as_str().unwrap_or("Test sent");
                        let warning = crate::core::cli::companion_error(warning);
                        frame["detail"] = json!(format!("{detail}; {warning}"));
                    }
                }
                self.emit(frame);
            }
            Err(error) if op == "channel_test" => {
                self.emit(json!({"op":"channel_test_result","channel_id":id,"hub":hub,"action":action["op"],"source_op":action["op"],"request_id":action["request_id"],"ok":false,"error":error}));
            }
            _ => {}
        }
        let ok = result.as_ref().is_ok_and(|value| value["ok"] != false);
        let mut settlement = json!({"op":"settings","hub":hub,"channel_id":id,"action":action["op"],"ok":ok,"source_op":action["op"],"request_id":action["request_id"],"authority_changed":authority_changed});
        if !authority_changed {
            match result {
                Err(error) => {
                    settlement["error"] = json!(error);
                    let code = crate::core::http_boundary::coded_error(error).0;
                    settlement["error_code"] = json!(code);
                    if code
                        == crate::core::http_boundary::ErrorCode::ChannelAuthorityMismatch.wire()
                    {
                        settlement["committed"] = json!(false);
                    }
                }
                Ok(value) if !ok => settlement["error"] = value["error"].clone(),
                _ => {}
            }
        }
        if let Ok(value) = result {
            settlement["committed"] = json!(ok);
            if let Some(warning) = value.get("maintenance_warning") {
                settlement["maintenance_warning"] = warning.clone();
            }
        }
        if let Some(warning) = settlement.get("maintenance_warning").cloned() {
            settlement["warning"] = warning;
        } else if authority_changed {
            settlement["warning"] = json!(result
                .as_ref()
                .err()
                .map(String::as_str)
                .unwrap_or("Hub authority changed after channel request"));
        }
        if project_state {
            settlement["settings"] = self.settings_for_hub(hub);
        }
        self.emit(settlement);
        if project_state {
            self.push_ui_result(Some(action));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn maintenance_warnings_do_not_commit_a_failed_channel_test() {
        let failed = after_channel_action(
            Ok(json!({"ok":false,"op":"channel_test_result"})),
            ChannelActionKind::Mutation,
            "Refresh failed".into(),
        )
        .unwrap();
        assert_eq!(failed["ok"], false);
        assert!(failed.get("committed").is_none());
        let committed = after_channel_action(
            Ok(json!({"ok":true})),
            ChannelActionKind::Mutation,
            "Refresh failed".into(),
        )
        .unwrap();
        assert_eq!(committed["committed"], true);
        assert_eq!(committed["maintenance_warning"], "Refresh failed");
    }
}
