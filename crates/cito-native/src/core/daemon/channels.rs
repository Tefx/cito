use super::{shutdown_requested, DaemonService};
use crate::core::{identity::string, transport::HubClient};
use crate::plugins::LoadedPlugins;
use serde_json::{json, Map, Value};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(super) struct ChannelInventory {
    pub(super) authority: Arc<str>,
    serial: Mutex<()>,
    pub(super) cached: Mutex<CachedChannelInventory>,
}

pub(super) struct CachedChannelInventory {
    pub(super) value: Arc<Value>,
    pub(super) completed_gen: u64,
    pub(super) failed_test_refresh: Option<Value>,
    refreshed_at: Instant,
    revalidation_revision: u64,
    authority_revision: (u64, u64),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum InventoryValidity {
    Unfetched,
    Current,
    Failed,
    Disconnected,
    AuthorityChanged,
    Revoked,
    Expired,
}

impl CachedChannelInventory {
    pub(super) fn validity_at(&self, slot: &HubClient, now: Instant) -> InventoryValidity {
        use InventoryValidity::*;
        if !slot.auth_valid() {
            Revoked
        } else if self.authority_revision.1 != slot.channel_authority_revision().1 {
            AuthorityChanged
        } else if self.value["status"] == "error" {
            Failed
        } else if !self.value["channels"].is_array() {
            Unfetched
        } else if !slot.channel_rpc_current() {
            Disconnected
        } else if self.authority_revision != slot.channel_authority_revision() {
            AuthorityChanged
        } else if now.duration_since(self.refreshed_at) >= Duration::from_secs(30) {
            Expired
        } else {
            Current
        }
    }

    pub(super) fn refresh_due(&self, slot: &HubClient, selected: bool) -> bool {
        slot.auth_valid()
            && (self.completed_gen == 0
                || self.authority_revision != slot.channel_authority_revision()
                || if self.value["status"] == "error" {
                    self.refreshed_at.elapsed() >= Duration::from_secs(1)
                } else {
                    self.validity_at(slot, Instant::now()) != InventoryValidity::Current
                        || self.revalidation_revision != slot.event_revision()
                        || (selected && self.refreshed_at.elapsed() >= Duration::from_secs(1))
                })
    }
}

impl ChannelInventory {
    fn new(authority: Arc<str>) -> Self {
        Self {
            authority,
            serial: Mutex::new(()),
            cached: Mutex::new(CachedChannelInventory {
                value: Arc::new(json!({"status":"loading"})),
                completed_gen: 0,
                failed_test_refresh: None,
                refreshed_at: Instant::now(),
                revalidation_revision: 0,
                authority_revision: (0, 0),
            }),
        }
    }
    pub(super) fn refresh(&self, slot: &HubClient, observed_gen: u64) -> Result<(), String> {
        let _serial = self.serial.lock().map_err(|e| e.to_string())?;
        self.refresh_locked(slot, observed_gen)
    }
    fn refresh_if_idle(&self, slot: &HubClient, observed_gen: u64) -> Result<(), String> {
        // Keep a successful try-lock through the actual read. A busy owner
        // publishes its own inventory; Settings can use the cache immediately.
        match self.serial.try_lock() {
            Ok(_serial) => self.refresh_locked(slot, observed_gen),
            Err(std::sync::TryLockError::WouldBlock) => Ok(()),
            Err(error) => Err(error.to_string()),
        }
    }
    fn refresh_locked(&self, slot: &HubClient, observed_gen: u64) -> Result<(), String> {
        // A read queued behind an inventory request or mutation shares its result.
        let current = self.cached.lock().map_err(|e| e.to_string())?.completed_gen;
        if !slot.auth_valid() {
            return Ok(());
        }
        if current == observed_gen {
            let result = self.fetch_locked(slot, None);
            if slot.auth_valid() {
                result?;
            }
        }
        Ok(())
    }
    fn mutate(
        &self,
        slot: &HubClient,
        plugins: &LoadedPlugins,
        action: &Value,
        source: Option<&HubClient>,
    ) -> Result<Value, String> {
        let _serial = self.serial.lock().map_err(|e| e.to_string())?;
        if slot.closed.load(Ordering::SeqCst) || shutdown_requested() {
            return Err("HUB_UNAVAILABLE: Channel request cancelled".into());
        }
        let mut result = run_channel_action(slot, plugins, action, source)?;
        // A Hub result (including a delivered test failure) can change inventory.
        // Preflight and admission errors never reach this post-operation read.
        let test_request = (action["op"] == "channel_test"
            && result["ok"] == true
            && super::action::has_request_id(action))
        .then(|| &action["request_id"]);
        if let Err(error) = self.fetch_locked(slot, test_request) {
            if let Some(fields) = result.as_object_mut() {
                fields.remove("channels");
            }
            if let Some(request) = test_request {
                result["channel_inventory_test_request_id"] = request.clone();
                result["channel_inventory_error"] =
                    json!(super::companion_projection::diagnostic(&error, None));
            }
            super::action::add_warning(&mut result, "maintenance_warning", &error);
        }
        Ok(result)
    }
    // Both callers hold serial; cached is never held across remote I/O.
    fn fetch_locked(&self, slot: &HubClient, test_request: Option<&Value>) -> Result<(), String> {
        if slot.closed.load(Ordering::SeqCst) || shutdown_requested() {
            return Err("HUB_UNAVAILABLE: Channel request cancelled".into());
        }
        // An event during the read belongs to the next refresh.
        let revalidation_revision = slot.event_revision();
        let authority_revision = slot.channel_authority_revision();
        let result = slot.observe_channels();
        if slot.closed.load(Ordering::SeqCst) || shutdown_requested() {
            return Err("HUB_UNAVAILABLE: Channel request cancelled".into());
        }
        let mut cached = self.cached.lock().map_err(|e| e.to_string())?;
        // Never publish a response under credentials that changed in flight. A
        // failed observation can change connection state; it still diagnoses this Test.
        let current_revision = slot.channel_authority_revision();
        if !slot.auth_valid() || authority_revision.1 != current_revision.1 {
            return Err(result.err().unwrap_or_else(|| "CHANNEL_AUTHORITY_MISMATCH: Channel authorization changed during inventory refresh".into()));
        }
        let result = result.and_then(|value| {
            if authority_revision != current_revision || !slot.channel_rpc_current() {
                Err("HUB_UNAVAILABLE: Channel inventory changed during refresh".into())
            } else if value["status"] == "error" {
                Err(value["detail"]
                    .as_str()
                    .unwrap_or("Channel inventory could not be read")
                    .into())
            } else {
                Ok(value)
            }
        });
        cached.completed_gen = cached
            .completed_gen
            .checked_add(1)
            .ok_or("Channel inventory generation exhausted")?;
        // Successful Inbox evidence belongs to the slot, never to retained rows.
        let refresh_error = result.as_ref().err().cloned();
        cached.failed_test_refresh = refresh_error.as_ref().and(test_request).cloned();
        cached.value = Arc::new(match result {
            Ok(value) => value,
            Err(error) => {
                let mut value = json!({"status":"error","detail":error});
                if let Some(channels) = cached.value["channels"].as_array() {
                    value["channels"] = json!(channels);
                }
                value
            }
        });
        cached.refreshed_at = Instant::now();
        cached.revalidation_revision = revalidation_revision;
        cached.authority_revision = authority_revision;
        refresh_error.map_or(Ok(()), Err)
    }
}

pub(super) fn overlay_inbox_state(channel: &mut Value, paused: bool) {
    let changed = channel["inbox_paused"] != paused;
    channel["inbox_paused"] = json!(paused);
    channel["delivery_enabled"] =
        json!(channel["enabled"] == true && channel["configured"] == true && !paused);
    if !changed || channel["warning"] == true {
        return;
    }
    let label = channel["display_label"].as_str().filter(|s| !s.is_empty());
    channel["detail"] = match string(channel, "status") {
        "ready" | "paused" if paused => json!("Delivery is paused while the Human Inbox is paused"),
        "ready" => json!(label.map_or_else(
            || "Connected and ready for notifications".into(),
            |label| format!("Connected as {label} · Ready for notifications")
        )),
        "paused" => json!(label.map_or_else(
            || "Paused · Enable to resume notifications".into(),
            |label| format!("Paused ({label}) · Enable to resume notifications")
        )),
        _ => return,
    };
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ChannelActionKind {
    Read,
    Mutation,
}

pub(super) fn encode_channel_error(receipt: &mut Value, error: &str) -> u16 {
    use crate::core::http_boundary::{coded_error, ErrorCode};
    let code = coded_error(error).0;
    receipt["error_code"] = json!(code);
    if code == ErrorCode::ChannelAuthorityMismatch.wire() {
        receipt["committed"] = json!(false);
        ErrorCode::ChannelAuthorityMismatch.status()
    } else {
        400
    }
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

pub(super) fn reusable_binding(target: &Value, inventory: &Value) -> Option<Value> {
    if target["hub_ready"] != true
        || target["configured"] == true
        || target["can_edit_personal"] != true
        || string(target, "service_identity").is_empty()
    {
        return None;
    }
    let source = find_channel(inventory, string(target, "id"))?;
    if source["configured"] != true || source["service_identity"] != target["service_identity"] {
        return None;
    }
    let reusable =
        |f: &Value| f["scope"] == "user" && f["redacted"] != true && f["type"] != "secret";
    let fields = target["fields"].as_array()?;
    let values: Map<_, _> = source["fields"]
        .as_array()?
        .iter()
        .filter_map(|field| {
            let key = string(field, "key");
            let value = string(field, "value");
            (reusable(field)
                && !key.is_empty()
                && !value.trim().is_empty()
                && fields.iter().any(|f| reusable(f) && f["key"] == key))
            .then(|| (key.into(), json!(value)))
        })
        .collect();
    let ready = fields.iter().all(|f| {
        f["scope"] != "user"
            || f["required"] != true
            || f["configured"] == true
            || values.contains_key(string(f, "key"))
    });
    (ready && !values.is_empty()).then(|| json!({"values":values,
        "display_label":crate::core::hub::channel_display_label(&source["display_label"]).unwrap_or("Account")}))
}

fn find_channel<'a>(inventory: &'a Value, id: &str) -> Option<&'a Value> {
    inventory["channels"]
        .as_array()?
        .iter()
        .find(|row| row["id"] == id)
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
        || (scope == Some("hub")
            && !matches!(
                op,
                "save_hub_service" | "channel_save" | "disconnect_human_channel"
            ))
        || (scope == Some("user") && (op == "save_hub_service" || action["reset_hub"] == true))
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

// Inventory and legacy forms carry text. The target schema, not the form,
// determines the value type used for comparison and for the plugin request.
fn channel_value(field: &Value, value: &Value) -> Value {
    match (field["type"].as_str(), value.as_str()) {
        (Some("boolean"), Some("true")) => Value::Bool(true),
        (Some("boolean"), Some("false")) => Value::Bool(false),
        _ => value.clone(),
    }
}

fn run_channel_action(
    slot: &HubClient,
    plugins: &LoadedPlugins,
    action: &Value,
    source: Option<&HubClient>,
) -> Result<Value, String> {
    let rpc = channel_rpc(action)?;
    let id = channel_id(action)?;
    let op = string(action, "op");
    let mut params = action.clone();
    let target_revision = slot.channel_authority_revision();
    let target_inventory = (source.is_some()
        || action.get("expected_channel_binding").is_some()
        || action.get("expected_service_config_generation").is_some()
        || action["values"].is_object())
    .then(|| slot.observe_channels())
    .transpose()?;
    let target = target_inventory
        .as_ref()
        .and_then(|inventory| find_channel(inventory, id));
    if let Some(expected) = action.get("expected_channel_binding") {
        if !expected.is_string()
            || !target.is_some_and(|row| *expected == row["channel_binding_revision"])
        {
            return Err(
                "CHANNEL_AUTHORITY_MISMATCH: Channel binding changed. Review it before retrying."
                    .into(),
            );
        }
    }
    if let Some(expected) = action.get("expected_service_config_generation") {
        if !expected.is_string()
            || !target.is_some_and(|row| *expected == row["service_config_generation"])
        {
            return Err("CHANNEL_AUTHORITY_MISMATCH: Channel service configuration changed. Review it before retrying.".into());
        }
    }
    let mut source_revision = None;
    if let Some(source) = source {
        let revision = source.channel_authority_revision();
        let observed = source.observe_channels()?;
        // A recovery caused by this successful observation is admissible. A
        // concurrent revocation or authority replacement is not.
        let current = source.channel_authority_revision();
        if !source.channel_rpc_current() || revision != current {
            return Err("CHANNEL_AUTHORITY_MISMATCH: Reuse source authorization changed".into());
        }
        let conflict = "CONFLICT: The selected reusable binding changed. Review it before linking.";
        let row = target
            .filter(|row| row["service_identity"] == action["expected_service_identity"])
            .ok_or(conflict)?;
        let binding = reusable_binding(row, &observed).ok_or(conflict)?;
        let mut submitted = action["values"].clone();
        let mut offered = binding["values"].clone();
        for field in row["fields"].as_array().into_iter().flatten() {
            let key = string(field, "key");
            for values in [&mut submitted, &mut offered] {
                if let Some(value) = values.get_mut(key) {
                    *value = channel_value(field, value);
                }
            }
        }
        if submitted != offered {
            return Err(conflict.into());
        }
        params = json!({"scope":"user","enabled":true,"expected_service_identity":action["expected_service_identity"],
            "expected_authority":action["expected_authority"],"display_label":binding["display_label"]});
        source_revision = Some((source, current));
    }
    params["plugin_id"] = json!(id);
    if let Some(values) = action["values"].as_object() {
        let fields = target
            .and_then(|ch| ch["fields"].as_array())
            .or_else(|| plugins.find_by_id(id).map(|p| &p.fields))
            .ok_or_else(|| format!("INVALID_INPUT: Unknown human channel plugin: {id}"))?;
        let mut hub_config = Map::new();
        let mut user_config = Map::new();
        for field in fields {
            let key = string(field, "key");
            if let Some(value) = values.get(key) {
                let value = channel_value(field, value);
                if field["scope"] == "hub" {
                    if action["scope"] == "user" {
                        return Err(
                            "INVALID_INPUT: Personal values cannot change a Hub service field"
                                .into(),
                        );
                    }
                    hub_config.insert(key.into(), value);
                } else {
                    user_config.insert(key.into(), value);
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
    // An explicitly scoped Clear Service cannot alter the caller's personal
    // destination. Unscoped legacy disconnects retain their omitted-flag meaning.
    if op == "disconnect_human_channel"
        && (action["scope"] == "hub"
            || (action["reset_hub"] == true && action["reset_user"] == false))
    {
        if action["reset_hub"] != true || action["reset_user"] == true {
            return Err("INVALID_INPUT: Clear Service must reset only the Hub service".into());
        }
        params = json!({"plugin_id":id,"reset_hub":true,"reset_user":false,
            "expected_authority":action["expected_authority"],
            "expected_service_identity":action["expected_service_identity"]});
    } else if op == "save_hub_service" || (op == "channel_save" && action["scope"] == "hub") {
        // Hub-only saves cannot create, edit, or resume a personal binding.
        let hub_config = params
            .get("hub_config")
            .cloned()
            .unwrap_or_else(|| json!({}));
        params = json!({"plugin_id":id,"scope":"hub","hub_config":hub_config});
        if let Some(expected) = action.get("expected_authority") {
            params["expected_authority"] = expected.clone();
        }
        if let Some(expected) = action.get("expected_service_identity") {
            params["expected_service_identity"] = expected.clone();
        }
        if let Some(mode) = action.get("inbound_mode") {
            params["inbound_mode"] = mode.clone();
        }
    }
    if source_revision.is_some_and(|(source, revision)| {
        !source.channel_rpc_current() || source.channel_authority_revision() != revision
    }) {
        return Err("CHANNEL_AUTHORITY_MISMATCH: Reuse source authorization changed".into());
    }
    if target_inventory.is_some()
        && action.get("expected_authority").is_some()
        && (!slot.channel_rpc_current() || slot.channel_authority_revision() != target_revision)
    {
        return Err("CHANNEL_AUTHORITY_MISMATCH: Target channel authorization changed".into());
    }
    if let Some(fields) = params.as_object_mut() {
        fields.remove("expected_reuse_source");
        for key in [
            "expected_channel_binding",
            "expected_service_config_generation",
        ] {
            if let Some(expected) = action.get(key) {
                fields.insert(key.into(), expected.clone());
            }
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
        let (slot, inventory, plugins, observed_gen, source, authority) = {
            let mut s = service.lock().map_err(|_| "Daemon lock poisoned")?;
            s.validate_ui_generation(ui_generation)?;
            if s.lifecycle.is_closing() || shutdown_requested() {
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
                if ["reset_hub", "reset_user"]
                    .iter()
                    .any(|key| action.get(key).is_some_and(|value| !value.is_boolean()))
                {
                    return Err("INVALID_INPUT: Channel reset flags must be boolean".into());
                }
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
            s.reload_current()?;
            let hub = action["hub"]
                .as_str()
                .unwrap_or(&s.config.default_hub)
                .to_string();
            if kind == ChannelActionKind::Read {
                s.companion.active_settings_hub = Some(hub.clone());
                // Start discovery without waiting for providers while owning
                // service. Their completion wakes the normal projection loop.
                s.refresh_available_until(Instant::now())?;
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
                        return Ok(s.open_settings_receipt(&hub, action));
                    }
                    let result = Err(error);
                    s.finish_channel_action(&hub, action, &result, true, false, &Value::Null);
                    settled = true;
                    return result;
                }
            };
            let source = action.get("expected_reuse_source").map(|expected| {
                if action["op"] != "channel_save" || action["scope"] != "user"
                    || !action["values"].is_object() || string(action, "expected_service_identity").is_empty()
                    || action.get("expected_authority").is_none()
                {
                    return Err("INVALID_INPUT: Link requires captured source and target authorities and service identity");
                }
                s.slot(string(expected, "hub")).ok().filter(|source| {
                    source.name != slot.name && s.hub_authority_matches(source, expected)
                }).cloned().ok_or("CHANNEL_AUTHORITY_MISMATCH: Reuse source authority changed")
            }).transpose()?;
            let authority = s.hub_authority(&slot);
            let inventory = s.channel_inventory(&slot);
            let observed_gen = inventory
                .cached
                .lock()
                .map_err(|e| e.to_string())?
                .completed_gen;
            (
                slot,
                inventory,
                s.plugins.clone(),
                observed_gen,
                source,
                authority,
            )
        };
        // All waits and channel I/O use the shared per-hub owner without service.
        let mut result = match kind {
            ChannelActionKind::Read => inventory
                .refresh_if_idle(&slot, observed_gen)
                .map(|()| json!({"ok":true})),
            ChannelActionKind::Mutation => {
                inventory.mutate(&slot, &plugins, action, source.as_ref())
            }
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
        if let Err(error) = s.validate_ui_generation(ui_generation) {
            return after_channel_action(result, kind, error);
        }
        if s.lifecycle.is_closing() || shutdown_requested() {
            return after_channel_action(
                result,
                kind,
                "Shutting down after channel request".into(),
            );
        }
        if kind == ChannelActionKind::Read
            && s.companion.active_settings_hub.as_deref() != Some(&slot.name)
        {
            return Err("STALE_GENERATION: Settings request superseded".into());
        }
        let reload = s.reload_current();
        // Reload may replace authority even when it fails later. Check the live
        // slot before emitting any pairing/test payload from the original owner.
        let authority_changed = slot.closed.load(Ordering::SeqCst)
            || !s
                .slots
                .get(&slot.name)
                .is_some_and(|current| s.hub_authority_matches(current, &authority));
        if reload.is_err() || authority_changed {
            let warning = reload
                .err()
                .unwrap_or_else(|| "Hub authority changed after channel request committed".into());
            let result = after_channel_action(result, kind, warning).map(|mut value| {
                value["authority_changed"] = json!(authority_changed);
                if let Some(fields) = value.as_object_mut() {
                    fields.remove("channels");
                    fields.remove("channel_inventory_test_request_id");
                    fields.remove("channel_inventory_error");
                }
                value
            });
            if kind == ChannelActionKind::Mutation {
                s.finish_channel_action(
                    &slot.name,
                    action,
                    &result,
                    false,
                    authority_changed,
                    &authority,
                );
                settled = true;
            }
            return result;
        }
        if kind == ChannelActionKind::Mutation {
            s.finish_channel_action(&slot.name, action, &result, true, false, &authority);
            settled = true;
        } else if result.is_ok() {
            return Ok(s.open_settings_receipt(&slot.name, action));
        }
        result
    })();
    if !settled && outcome.is_err() && kind == ChannelActionKind::Mutation {
        let s = service.lock().map_err(|_| "Daemon lock poisoned")?;
        s.validate_ui_generation(ui_generation)?;
        let hub = action["hub"].as_str().unwrap_or(&s.config.default_hub);
        s.finish_channel_action(hub, action, &outcome, true, false, &Value::Null);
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
        super::action::add_warning(&mut value, "maintenance_warning", &error);
        value
    })
}

impl DaemonService {
    pub(super) fn channel_inventory(&mut self, slot: &HubClient) -> Arc<ChannelInventory> {
        let entry = self
            .hub_workers
            .hubs
            .entry(slot.name.clone())
            .or_default()
            .channel_inventory
            .get_or_insert_with(|| Arc::new(ChannelInventory::new(slot.authority_id.clone())));
        if entry.authority != slot.authority_id {
            *entry = Arc::new(ChannelInventory::new(slot.authority_id.clone()));
        }
        entry.clone()
    }

    fn open_settings_receipt(&self, hub: &str, action: &Value) -> Value {
        let result = json!({"ok":true,"hub":hub,"source_op":"open_settings","request_id":action["request_id"]});
        let mut frame = result.clone();
        frame["op"] = json!("settings");
        frame["settings"] = self.settings_for_hub(hub);
        self.emit(frame);
        result
    }

    fn finish_channel_action(
        &self,
        hub: &str,
        action: &Value,
        result: &Result<Value, String>,
        project_state: bool,
        authority_changed: bool,
        authority: &Value,
    ) {
        let id = channel_id(action).unwrap_or_default();
        let op = string(action, "op");
        let scope = action["scope"].as_str().or(match op {
            "save_hub_service" => Some("hub"),
            "disconnect_human_channel"
                if action["reset_hub"] == true && action["reset_user"] == false =>
            {
                Some("hub")
            }
            "channel_pair"
            | "channel_cancel_pair"
            | "channel_unpair"
            | "channel_test"
            | "channel_toggle" => Some("user"),
            _ => None,
        });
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
                frame["scope"] = json!(scope);
                if op == "channel_pair" {
                    frame["pairing_phase"] = json!("preview");
                }
                frame["hub"] = json!(hub);
                frame["source_op"] = action["op"].clone();
                frame["request_id"] = action["request_id"].clone();
                if op == "channel_test" && frame["ok"] == true {
                    if let Some(warning) = result["maintenance_warning"].as_str() {
                        let detail = result["detail"].as_str().unwrap_or("Test sent");
                        let warning = crate::core::presentation::companion_error(warning);
                        frame["detail"] = json!(format!("{detail}; {warning}"));
                    }
                }
                super::companion_projection::correlate_receipt(
                    &mut frame,
                    action,
                    Some(hub),
                    authority.clone(),
                );
                self.emit(frame);
            }
            Err(error) if op == "channel_test" => {
                let mut frame = json!({"op":"channel_test_result","channel_id":id,"hub":hub,"scope":scope,"action":action["op"],"source_op":action["op"],"request_id":action["request_id"],"ok":false,"error":error});
                super::companion_projection::correlate_receipt(
                    &mut frame,
                    action,
                    Some(hub),
                    authority.clone(),
                );
                self.emit(frame);
            }
            _ => {}
        }
        let ok = result.as_ref().is_ok_and(|value| value["ok"] != false);
        let mut settlement = json!({"op":"settings","hub":hub,"channel_id":id,"scope":scope,"action":action["op"],"ok":ok,"source_op":action["op"],"request_id":action["request_id"],"authority_changed":authority_changed});
        if op == "channel_pair" {
            settlement["pairing_phase"] = json!("final");
        }
        if !authority_changed {
            match result {
                Err(error) => {
                    settlement["error"] = json!(error);
                    encode_channel_error(&mut settlement, error);
                }
                Ok(value) if !ok => settlement["error"] = value["error"].clone(),
                _ => {}
            }
        }
        if let Ok(value) = result {
            settlement["committed"] = json!(value["committed"] == true);
            for key in [
                "maintenance_warning",
                "effect_unknown",
                "channel_inventory_test_request_id",
                "channel_inventory_error",
            ] {
                if let Some(field) = value.get(key) {
                    settlement[key] = field.clone();
                }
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
        super::companion_projection::correlate_receipt(
            &mut settlement,
            action,
            Some(hub),
            authority.clone(),
        );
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
    fn settings_read_never_queues_behind_a_new_inventory_owner() -> Result<(), String> {
        let mut fixture = super::super::event_tests::Fixture::new()?;
        let slot = fixture.service.slot("local")?.clone();
        let inventory = fixture.service.channel_inventory(&slot);
        let observed = inventory.cached.lock().unwrap().completed_gen;
        let owner = inventory.serial.lock().unwrap();
        let (done, ready) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .spawn_scoped(scope, || {
                    let _ = done.send(inventory.refresh_if_idle(&slot, observed));
                })
                .unwrap();
            let result = ready.recv_timeout(Duration::from_secs(1));
            drop(owner);
            result.expect("Settings waited for the inventory owner")
        })?;
        assert_eq!(inventory.cached.lock().unwrap().completed_gen, observed);
        inventory.refresh_if_idle(&slot, observed)?;
        assert_eq!(inventory.cached.lock().unwrap().completed_gen, observed + 1);
        Ok(())
    }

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
