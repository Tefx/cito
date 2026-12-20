use super::{
    projection::directory_identity, shutdown_requested, DaemonService, HubAccess, HubWorker,
};
use crate::core::{
    cli::hub_auth_copy,
    http_boundary::{coded_error, ErrorCode},
    hub::configured_auth_mode,
    identity::{
        format_signal_reference, hash, iso, listener_id, normalize_slug, sanitize_message,
        signal_reference, string, valid_raw_id, InboxAckSelector,
    },
    registration::{distinct_label, is_generic_session_label},
    state::{DetachTarget, INBOX_SIGNAL_BYTES, SINGLE_ROW_RESERVE},
};
use crate::plugins::{now_ms, random_uuid_v4};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};
use ureq::serde::{Deserialize, Serialize};

use crate::core::mcp_protocol::{
    about_snippet, directory_hub_constraint, directory_tokens, enabled_hub, json_integer_u64,
    rank_text, validate_tool_input, DirectoryToken, MatchTier, NodeAddress,
};

pub(super) const STALE_HUB: &str = "STALE_GENERATION: Request authority changed";

// Decode the legacy String error interface once before making tool decisions.
fn legacy_code(error: &str) -> Option<ErrorCode> {
    ErrorCode::from_wire(coded_error(error).0)
}

pub(super) fn requires_auth_retry(error: &str) -> bool {
    matches!(
        legacy_code(error),
        Some(ErrorCode::Unauthorized | ErrorCode::AuthorizationViolation)
    )
}

struct DirectoryCandidate {
    row: Value,
    active: bool,
    tier: MatchTier,
    mru_rank: usize,
}

type DirectoryId = (String, String);
type DirectoryRank = (bool, MatchTier, usize, u8);
type DirectoryRoute<'a> = (
    &'a DirectoryId,
    &'a DirectoryCandidate,
    &'a [DirectoryCandidate],
);

// An emitted 12-character legacy alias denotes the exact ID if that ID is
// eligible in the current scope; otherwise it remains a prefix.
fn exact_legacy_alias<'a>(prefix: &str, ids: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    if prefix.len() != 12 {
        return None;
    }
    ids.into_iter()
        .find(|id| id.strip_prefix("c_") == Some(prefix))
}

type DirectorySnapshot<'a> = (
    &'a crate::core::transport::HubClient,
    Result<Vec<Value>, String>,
);

fn max_hub_coverage(upcoming: &[&VecDeque<DirectoryRoute<'_>>], excluded: &DirectoryId) -> usize {
    fn augment<'a>(
        hub: usize,
        upcoming: &[&VecDeque<DirectoryRoute<'a>>],
        excluded: &DirectoryId,
        visited: &mut HashSet<&'a DirectoryId>,
        owners: &mut HashMap<&'a DirectoryId, usize>,
    ) -> bool {
        // A later edge cannot be necessary: fewer than this many distinct
        // IDs are occupied by other Hubs, so an earlier edge can replace it.
        for id in upcoming[hub]
            .iter()
            .map(|(id, _, _)| *id)
            .filter(|id| *id != excluded)
            .take(upcoming.len() + 1)
        {
            if visited.insert(id)
                && owners
                    .get(id)
                    .copied()
                    .is_none_or(|other| augment(other, upcoming, excluded, visited, owners))
            {
                owners.insert(id, hub);
                return true;
            }
        }
        false
    }

    let mut owners = HashMap::new();
    for hub in 0..upcoming.len() {
        augment(hub, upcoming, excluded, &mut HashSet::new(), &mut owners);
    }
    owners.len()
}

type DirectoryFlight = Arc<OnceLock<Result<Vec<Value>, String>>>;
#[derive(Default)]
pub(super) struct DirectoryFlights(Mutex<BTreeMap<(String, usize), DirectoryFlight>>);

impl DirectoryFlights {
    pub(super) fn refresh(
        &self,
        slot: &crate::core::transport::HubClient,
    ) -> Result<Vec<Value>, String> {
        let key = (slot.name.clone(), Arc::as_ptr(&slot.closed) as usize);
        let flight = self
            .0
            .lock()
            .map_err(|_| "Directory flights lock poisoned")?
            .entry(key.clone())
            .or_default()
            .clone();
        let result = flight.get_or_init(|| slot.directory());
        if let Ok(mut flights) = self.0.lock() {
            if flights
                .get(&key)
                .is_some_and(|current| Arc::ptr_eq(current, &flight))
            {
                flights.remove(&key);
            }
        }
        result.clone()
    }
}

#[derive(Clone, Default)]
pub(super) struct Stops {
    removed: usize,
    errors: Vec<String>,
}
impl Stops {
    fn apply(&mut self, access: &HubAccess, hubs: &[String], caller: &Value) {
        for hub in hubs {
            match access
                .ensure_agent_stop_row(hub, string(caller, "harness"), string(caller, "session_id"))
                .and_then(|id| access.retire_captured(hub, &id, "user"))
            {
                Ok(active) => self.removed += usize::from(active),
                Err(e) => self.errors.push(format!("{hub}: {e}")),
            }
        }
    }
    fn result(self) -> Result<Value, String> {
        if !self.errors.is_empty() {
            return Err(format!("DETACH_PENDING: {}", self.errors.join("; ")));
        }
        Ok(
            json!({"ok":true,"status":if self.removed>0 {"unlistened"} else {"not_listening"},"removed":self.removed}),
        )
    }
}

/// Local intent is committed under the registration lock. Remote cleanup owns
/// only the exact binding incarnations returned by those commits.
#[derive(Default)]
pub(super) struct Detaches(Vec<DetachTarget>);
impl Detaches {
    pub(super) fn retire(
        &mut self,
        s: &DaemonService,
        hub: &str,
        id: &str,
        reason: &str,
    ) -> Result<bool, String> {
        let (active, target) = s.retire_local_locked(hub, id, reason, None)?;
        if let Some(target) = target.filter(|target| !self.0.contains(target)) {
            self.0.push(target);
        }
        Ok(active)
    }
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn settle(self, value: Value, pending_is_error: bool) -> ToolCall {
        if self.0.is_empty() {
            ToolCall::Ready(value)
        } else {
            ToolCall::Drain {
                batch: self,
                value,
                pending_is_error,
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SendMode {
    Publish,
    ReconcileOnly,
}

pub(super) enum ToolCall {
    Ready(Value),
    RegistrationEdit {
        action: Value,
        hubs: Vec<String>,
        ui_generation: Option<u64>,
        expected_profile: Option<Value>,
    },
    Drain {
        batch: Detaches,
        value: Value,
        pending_is_error: bool,
    },
    McpFind(Value),
    Find {
        args: Value,
        harness: Option<String>,
        // An empty route set cannot match either peers or local candidates.
        candidate_hubs: Vec<String>,
        mine: bool,
    },
    Listen {
        hub: String,
        args: Value,
        caller: Value,
        expected_authority: Option<Value>,
    },
    Send {
        mode: SendMode,
        hub: String,
        args: Value,
        caller: Option<Value>,
    },
    McpSend {
        hub: String,
        args: Value,
        caller: Option<Value>,
        meta: Value,
    },
    HubControl {
        hub: String,
        action: Value,
    },
    Rename {
        caller: Value,
        title: String,
    },
    Unlisten {
        hubs: Vec<String>,
        caller: Value,
        stops: Stops,
    },
}
impl ToolCall {
    pub(super) fn execute(&self, snapshot: &HubAccess) -> Result<Value, String> {
        self.execute_with_retry_hint(snapshot)
            .map(|(value, _)| value)
    }

    fn execute_with_retry_hint(&self, snapshot: &HubAccess) -> Result<(Value, bool), String> {
        let value = match self {
            Self::Ready(v) => Ok(v.clone()),
            Self::RegistrationEdit { .. } => {
                Err("STATE_ERROR: Registration edit requires a service owner".into())
            }
            Self::Drain {
                batch,
                value,
                pending_is_error,
            } => {
                let mut result = value.clone();
                let errors: Vec<_> = batch
                    .0
                    .iter()
                    .filter_map(|target| {
                        let error = snapshot.drain_detach(target).err()?;
                        if let Some(row) = result
                            .get_mut("outcomes")
                            .and_then(Value::as_array_mut)
                            .and_then(|rows| {
                                rows.iter_mut().find(|row| {
                                    row["hub"] == target.hub && row["listener_id"] == target.id
                                })
                            })
                        {
                            row["detach_status"] = json!("pending");
                            row["error"] = json!(error);
                        }
                        Some(format!("{} ({}): {error}", target.hub, target.id))
                    })
                    .collect();
                if !errors.is_empty() {
                    let error = format!("DETACH_PENDING: {}", errors.join("; "));
                    if *pending_is_error {
                        return Err(error);
                    }
                    if result["outcomes"].is_array() {
                        let sessions = if errors.len() == 1 {
                            "session"
                        } else {
                            "sessions"
                        };
                        let summary = if result["warning"].is_null() {
                            "Stopped on this Mac. "
                        } else {
                            ""
                        };
                        add_warning(
                            &mut result,
                            "warning",
                            &format!(
                                "{summary}Remote cleanup is pending for {} {sessions}.",
                                errors.len()
                            ),
                        );
                    } else {
                        add_warning(&mut result, "warning", &error);
                    }
                    if result.get("detach_status").is_some() {
                        result["detach_status"] = json!("pending");
                        if let Some(w) = result["warnings"].as_array_mut() {
                            w.extend(errors.into_iter().map(Value::String));
                        }
                    }
                }
                Ok(result)
            }
            Self::McpFind(args) => return snapshot.find_listeners(args, None, |_| Ok(())),
            Self::Find { candidate_hubs, .. } if candidate_hubs.is_empty() => Ok(
                json!({"ok":true,"shown_count":0,"listeners":[],"warnings":[],"matched_count":0,"online_count":0}),
            ),
            Self::Find {
                args,
                harness,
                mine,
                ..
            } => {
                return snapshot.find_listeners(args, Some((harness.as_deref(), *mine)), |_| Ok(()))
            }
            Self::Listen {
                hub,
                args,
                caller,
                expected_authority: None,
            } => snapshot.listen(hub, args, caller),
            Self::Listen { .. } => {
                Err("STATE_ERROR: Bound enrollment requires a service owner".into())
            }
            Self::Send {
                hub,
                args,
                caller,
                mode,
            } => snapshot.send_from(hub, args, caller.clone(), *mode),
            Self::McpSend {
                hub,
                args,
                caller,
                meta,
            } => snapshot.send_from_mcp(hub, args, caller.as_ref(), meta),
            Self::Rename { caller, title } => snapshot.rename_session(
                string(caller, "harness"),
                string(caller, "session_id"),
                title,
            ),
            Self::HubControl { hub, action } => super::http_actions::hub_control(
                snapshot.slot(hub)?,
                &snapshot.state,
                &snapshot.host_id,
                &snapshot.host_name,
                action,
            ),
            Self::Unlisten {
                hubs,
                caller,
                stops,
            } => {
                let mut stops = stops.clone();
                stops.apply(snapshot, hubs, caller);
                stops.result()
            }
        }?;
        Ok((value, false))
    }
    pub(super) fn degraded(
        &self,
        result: Result<Value, String>,
        reason: &str,
    ) -> Result<Value, String> {
        match result {
            // A structured rejection has no commit to preserve on authority change.
            Ok(value) if matches!(self, Self::RegistrationEdit { .. }) && value["ok"] == false => {
                Ok(value)
            }
            Ok(mut value)
                if !matches!(self, Self::Find { .. } | Self::McpFind(_) | Self::Ready(_)) =>
            {
                value["committed"] = json!(true);
                let warning = if matches!(self, Self::Send { .. } | Self::McpSend { .. }) {
                    "maintenance_warning"
                } else {
                    "warning"
                };
                if !string(&value, warning).split("; ").any(|w| w == reason) {
                    add_warning(&mut value, warning, reason);
                }
                Ok(value)
            }
            // DETACH_PENDING is a daemon-only receipt, not a Hub ErrorCode.
            Err(e) if coded_error(&e).0 == "DETACH_PENDING" => Err(e),
            _ => Err(reason.to_owned()),
        }
    }
    pub(super) fn revalidate(
        &self,
        s: &DaemonService,
        access: &HubAccess,
        result: Option<&mut Value>,
    ) -> bool {
        let mut warnings = result
            .filter(|_| matches!(self, Self::Find { .. }))
            .and_then(|v| v["warnings"].as_array_mut());
        !s.closing
            && !s.purging
            && !shutdown_requested()
            && s.slots
                .keys()
                .filter(|hub| self.targets(hub))
                .all(|hub| access.slot(hub).is_ok())
            && access
                .slots
                .iter()
                .filter(|(hub, _)| self.targets(hub))
                .all(|(hub, old)| {
                    let Ok(live) = s.slot(hub) else { return false };
                    if !old.closed.load(Ordering::Acquire) && Arc::ptr_eq(&old.closed, &live.closed)
                    {
                        return true;
                    }
                    // A failed Hub snapshot contributed only a warning, never rows or counts.
                    // Recovery can replace that slot mid-search. Use its current denial;
                    // never carry data or diagnostics from the retired authority forward.
                    if let Some(warning) = warnings
                        .as_deref_mut()
                        .and_then(|items| items.iter_mut().find(|w| w["hub"] == *hub))
                    {
                        if let Err(denial) = live.rpc_admission() {
                            warning["message"] = Value::String(denial);
                            return true;
                        }
                    }
                    false
                })
    }
    fn targets(&self, name: &str) -> bool {
        match self {
            Self::Ready(_) => false,
            Self::RegistrationEdit { hubs, .. } => hubs.iter().any(|hub| hub == name),
            Self::Drain { batch, .. } => batch.0.iter().any(|target| target.hub == name),
            Self::Find { args, .. } | Self::McpFind(args) => {
                args["hub"].as_str().is_none_or(|hub| hub == name)
            }
            Self::Listen { hub, .. } | Self::HubControl { hub, .. } => hub == name,
            Self::Rename { .. } => true,
            Self::Send {
                hub, args, caller, ..
            }
            | Self::McpSend {
                hub, args, caller, ..
            } => {
                if name == "local" && implicit_send(args, caller.as_ref()) {
                    return true;
                }
                string(args, "to")
                    .split_once(':')
                    .map_or(hub.as_str(), |(prefix, _)| prefix)
                    == name
            }
            Self::Unlisten { hubs, .. } => hubs.iter().any(|hub| hub == name),
        }
    }
}
pub(super) fn add_warning(value: &mut Value, key: &str, message: &str) {
    value[key] = json!(value[key]
        .as_str()
        .filter(|old| !old.is_empty())
        .map_or_else(|| message.to_owned(), |old| format!("{old}; {message}")));
}

pub(super) fn dispatch_tool<S: std::borrow::BorrowMut<DaemonService>>(
    service: &Mutex<S>,
    name: &str,
    args: &Value,
    meta: &Value,
) -> Result<Value, String> {
    if (name != "cito_find" && args["harness"] == "human")
        || string(meta, "expected_harness").trim() == "human"
    {
        return Err("FORBIDDEN: Agent tools cannot change Human device or inbox state".into());
    }
    validate_tool_input(name, args)?;
    if meta
        .get("expected_session_id")
        .is_some_and(|v| v.as_str().is_none_or(|s| s.trim().is_empty()))
    {
        return Err("INVALID_INPUT: expected_session_id must be nonempty".into());
    }
    if meta.get("http_transport").is_some() || meta.get("http_client_pid").is_some() {
        return Err("INVALID_INPUT: Reserved caller metadata".into());
    }
    let deadline = Instant::now() + Duration::from_millis(1500);
    let caller = if name == "cito_find" {
        crate::support::caller_pid_hint(meta, true)?;
        None
    } else {
        let access = {
            let mut guard = service.lock().map_err(|_| "Daemon lock poisoned")?;
            let s = (*guard).borrow_mut();
            if s.closing || s.purging || shutdown_requested() {
                return Err("Shutting down".into());
            }
            if name == "cito_status" {
                s.reload_slots()?;
                s.refresh_available_until(deadline)?;
            }
            s.access.clone()
        };
        access.caller_until(meta, name == "cito_listen", deadline)?
    };
    // A selector is an assertion about native attribution, not another source
    // of caller metadata. Never feed it into provider resolution.
    if let Some(session) = args["session"].as_str() {
        let resolved = caller.as_ref().ok_or("BINDING_REQUIRED: Caller required")?;
        if resolved["session_id"] != session {
            return Err("INVALID_INPUT: session does not match the resolved caller".into());
        }
    }
    let (access, work) = {
        let mut guard = service.lock().map_err(|_| "Daemon lock poisoned")?;
        let s = (*guard).borrow_mut();
        if s.closing || s.purging || shutdown_requested() {
            return Err("Shutting down".into());
        }
        let work = s.prepare_tool(name, args, meta, caller)?;
        if let ToolCall::Ready(value) = work {
            return Ok(value);
        }
        (s.access.clone(), work)
    };
    run_captured(service, access, &work)
}

pub(super) fn run_captured<S: std::borrow::BorrowMut<DaemonService>>(
    service: &Mutex<S>,
    mut access: HubAccess,
    work: &ToolCall,
) -> Result<Value, String> {
    if let ToolCall::McpFind(args) = work {
        if args["hub"].is_null() && access.slots.len() > 1 {
            // Validate each observation before deduplication, ranking and the
            // global limit, so a stale primary cannot hide a healthy route.
            return access
                .find_listeners(args, None, |snapshots| {
                    let mut guard = service.lock().map_err(|_| "Daemon lock poisoned")?;
                    let s = (*guard).borrow_mut();
                    if s.closing || s.purging || shutdown_requested() {
                        return Err(STALE_HUB.into());
                    }
                    for (slot, result) in snapshots {
                        if slot.closed.load(Ordering::Acquire)
                            || !s
                                .slot(&slot.name)
                                .is_ok_and(|live| Arc::ptr_eq(&slot.closed, &live.closed))
                        {
                            *result = Err(STALE_HUB.into());
                        } else if result.is_ok() && !slot.auth_valid() {
                            *result = Err("UNAUTHORIZED: Hub requires authentication".into());
                        }
                    }
                    Ok(())
                })
                .map(|(value, _)| value);
        }
    }
    if let ToolCall::RegistrationEdit {
        action,
        hubs,
        ui_generation,
        expected_profile,
    } = work
    {
        if action["op"] == "setup_remove_app" {
            let id = action["harness"]
                .as_str()
                .ok_or("INVALID_INPUT: harness required")?;
            let plugin = access
                .plugins
                .find_by_id(id)
                .ok_or("UNSUPPORTED_HARNESS: Unknown harness")?;
            let removed = crate::setup::remove_plugin_setup(plugin);
            (*service.lock().map_err(|_| "Daemon lock poisoned")?)
                .borrow_mut()
                .invalidate_setup(id);
            super::http_actions::check_setup_actions(removed?)?;
        }
        // Take the per-hub guards in sorted order, outside service. Only local
        // intent/config commits run under both; detach I/O follows their release.
        let locks = hubs
            .iter()
            .map(|hub| access.state.registration_lock(hub))
            .collect::<Result<Vec<_>, _>>()?;
        let drain = 'commit: loop {
            let mut guards = Vec::with_capacity(locks.len());
            for lock in &locks {
                if let Some(guard) = super::try_registration(lock)? {
                    guards.push(guard);
                } else {
                    drop(guards);
                    drop(
                        lock.lock()
                            .map_err(|_| "STATE_ERROR: Registration lock poisoned")?,
                    );
                    continue 'commit;
                }
            }
            let mut guard = match service.try_lock() {
                Ok(guard) => guard,
                Err(std::sync::TryLockError::WouldBlock) => {
                    // A reload may be reaping an old worker. Never wait for it
                    // while owning a lock that worker needs to finish.
                    drop(guards);
                    drop(service.lock().map_err(|_| "Daemon lock poisoned")?);
                    continue;
                }
                Err(_) => return Err("Daemon lock poisoned".into()),
            };
            let s = (*guard).borrow_mut();
            s.validate_ui_generation(*ui_generation)?;
            if !work.revalidate(s, &access, None) || s.registration_targets(action)? != *hubs {
                return Err(STALE_HUB.into());
            }
            let hub = action["hub"]
                .as_str()
                .unwrap_or(&s.config.default_hub)
                .to_owned();
            break s.apply_registration_edit(action, hub, expected_profile.as_ref())?;
        };
        let result = drain.execute(&access);
        if result.as_ref().is_ok_and(|value| value["ok"] == false) {
            return result;
        }
        let mut guard = match service.lock() {
            Ok(guard) => guard,
            Err(_) => return work.degraded(result, "Daemon lock poisoned during settlement"),
        };
        let value = result?;
        let s = (*guard).borrow_mut();
        if !work.revalidate(s, &access, None) {
            return work.degraded(Ok(value), STALE_HUB);
        }
        let mut value = value;
        let projection = (|| {
            if action["op"] == "set_auto_listen" && action["enabled"] == true {
                s.auto_listen()?;
            }
            if action["op"] == "setup_disconnect_all" {
                Ok(())
            } else {
                s.reload_slots()
            }
        })();
        if let Err(error) = projection {
            value["committed"] = json!(true);
            add_warning(&mut value, "warning", &error);
        }
        return Ok(value);
    }
    let mut retried = false;
    loop {
        let execution = if let ToolCall::Listen {
            hub,
            args,
            caller,
            expected_authority: Some(expected),
        } = work
        {
            let lock = access.state.registration_lock(hub)?;
            let registration = loop {
                let mut guard = service.lock().map_err(|_| "Daemon lock poisoned")?;
                let s = (*guard).borrow_mut();
                if let Some(registration) = super::try_registration(&lock)? {
                    if !work.revalidate(s, &access, None)
                        || !s
                            .slot(hub)
                            .is_ok_and(|slot| s.hub_authority_matches(slot, expected))
                    {
                        return Err(STALE_HUB.into());
                    }
                    break registration;
                }
                drop(guard);
                drop(
                    lock.lock()
                        .map_err(|_| "STATE_ERROR: Registration lock poisoned")?,
                );
            };
            access
                .listen_locked(hub, args, caller, registration)
                .map(|value| (value, false))
        } else {
            work.execute_with_retry_hint(&access)
        };
        let (mut result, retry_find_auth) = match execution {
            Ok((value, retry)) => (Ok(value), retry),
            Err(error) => (Err(error), false),
        };
        let mut guard = match service.lock() {
            Ok(guard) => guard,
            Err(_) => return work.degraded(result, "Daemon lock poisoned during settlement"),
        };
        let s = (*guard).borrow_mut();
        let stale = |result| work.degraded(result, STALE_HUB);
        if !work.revalidate(s, &access, result.as_mut().ok()) {
            return stale(result);
        }
        let retry_send_auth = matches!(work, ToolCall::Send { .. } | ToolCall::McpSend { .. })
            && result.as_ref().is_err_and(|e| requires_auth_retry(e));
        if !retried && (retry_send_auth || retry_find_auth) {
            retried = true;
            s.reload_slots()?;
            if !work.revalidate(s, &access, None) {
                // A partial result may still be publishable, but do not retry on a replacement authority.
                return if work.revalidate(s, &access, result.as_mut().ok()) {
                    result
                } else {
                    stale(result)
                };
            }
            access = s.access.clone();
            continue;
        }
        let mut value = result?;
        if matches!(work, ToolCall::Send { .. } | ToolCall::McpSend { .. }) {
            if let Err(error) = s.poll() {
                add_warning(&mut value, "maintenance_warning", &error);
            }
            if !work.revalidate(s, &access, None) {
                return stale(Ok(value));
            }
        }
        return Ok(value);
    }
}

// Older Hubs use acked_at_ms for both retained and pruned parents. Newer
// Hubs distinguish them on request. Neither receipt queues another ACK.
fn human_reply_read_time(result: &Value) -> Option<i64> {
    ["acked_at_ms", "parent_pruned_at_ms"]
        .into_iter()
        .find_map(|key| result[key].as_i64().filter(|&at| at > 0))
}

#[cfg(test)]
#[test]
fn human_reply_read_time_accepts_both_hub_receipt_generations() {
    assert_eq!(human_reply_read_time(&json!({"acked_at_ms":10})), Some(10));
    assert_eq!(
        human_reply_read_time(&json!({"acked_at_ms":null,"parent_pruned_at_ms":20})),
        Some(20)
    );
    assert_eq!(
        human_reply_read_time(&json!({"acked_at_ms":10,"parent_pruned_at_ms":20})),
        Some(10)
    );
    assert_eq!(
        human_reply_read_time(&json!({"acked_at_ms":null,"parent_pruned_at_ms":"invalid"})),
        None
    );
}

/// Stream ACKs identify the submitted signal by sequence; Human replies also
/// return the canonical signal ID, which can differ on idempotent replay.
fn publication_receipt(result: &Value, submitted: Option<&Value>) -> Result<(String, u64), String> {
    let seq = result["seq"]
        .as_u64()
        .filter(|n| (1..=i64::MAX as u64).contains(n))
        .ok_or("INVALID_INPUT: Invalid publication sequence")?;
    let id = result
        .get("signal_id")
        .or(submitted)
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
        .ok_or("INVALID_INPUT: Published signal ID missing")?;
    Ok((id.to_owned(), seq))
}

#[cfg(test)]
#[test]
fn publication_receipts_require_sqlite_sequences_and_signal_identity() {
    let submitted = json!("original");
    for seq in [Value::Null, json!(0), json!(-1), json!(i64::MAX as u64 + 1)] {
        assert!(publication_receipt(&json!({"seq":seq,"signal_id":"sent"}), None).is_err());
    }
    let stream = json!({"seq":i64::MAX});
    assert_eq!(
        publication_receipt(&stream, Some(&submitted)).unwrap(),
        ("original".into(), i64::MAX as u64)
    );
    assert!(publication_receipt(&stream, None).is_err());
    for id in [Value::Null, json!(12), json!("  ")] {
        assert!(publication_receipt(&json!({"seq":1,"signal_id":id}), Some(&submitted)).is_err());
    }
    assert_eq!(
        publication_receipt(&json!({"seq":1,"signal_id":"canonical"}), None).unwrap(),
        ("canonical".into(), 1)
    );
}

#[cfg(test)]
#[test]
fn search_address_facets_require_a_matching_hub_node() {
    let query = "work:alice/agent#0123 is:agent repo:acme";
    let tokens = directory_tokens(query, query, |_| true);
    assert_eq!(tokens[0].hub(), Some("work"));
    let row = json!({"owner_user":"Alice","harness":"agent","repo":"acme/service","listener_id":"c_0123456789ab"});
    let matches = |row: &Value| {
        tokens.iter().all(|token| {
            token.matches_facets(
                |address| address.matches(row, false),
                |_| false,
                |field| string(row, field),
            )
        })
    };
    assert!(matches(&row));
    let mut different = row;
    different["listener_id"] = json!("c_aaaa456789ab");
    assert!(!matches(&different));
}

pub(super) fn default_session_title(
    caller: &Value,
    home: &std::path::Path,
    harness_name: &str,
    user: &str,
    about: &str,
) -> String {
    let raw = string(caller, "title");
    let title = raw.trim();
    let home_basename = home
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    // Home-directory sessions may already carry a promoted meaningful title.
    if caller["harness"] == "human" || !is_generic_session_label(title, user, home_basename) {
        return raw.to_owned();
    }
    let about = about.trim();
    distinct_label(about, title, user, home_basename)
        .unwrap_or(harness_name)
        .to_owned()
}

pub(super) fn validate_agent_session(harness: &str, session: &str) -> Result<(), String> {
    if !crate::core::primitives::validate_harness_id(harness)
        || harness == "human"
        || session.trim().is_empty()
    {
        return Err("INVALID_INPUT: An agent session is required".into());
    }
    Ok(())
}

impl HubAccess {
    pub(super) fn caller(&self, meta: &Value, required: bool) -> Result<Option<Value>, String> {
        self.caller_until(meta, required, Instant::now() + Duration::from_millis(1500))
    }

    fn caller_until(
        &self,
        meta: &Value,
        required: bool,
        deadline: Instant,
    ) -> Result<Option<Value>, String> {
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
            if !expected.is_empty() && plugin.id != expected {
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
                    if code == Some(ErrorCode::InvalidInput)
                        || (explicit_pid && code != Some(ErrorCode::BindingRequired))
                    {
                        return Err(format!(
                            "{}: {}",
                            string(&reply, "error_code"),
                            string(&reply, "message")
                        ));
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
        if !expected.is_empty() || explicit_pid || !string(meta, "expected_session_id").is_empty() {
            return Err(failures
                .first()
                .map(|reply| {
                    format!(
                        "{}: {}",
                        string(reply, "error_code"),
                        string(reply, "message")
                    )
                })
                .unwrap_or_else(|| "BINDING_REQUIRED: No caller socket bridge found".into()));
        }
        if required {
            return Err("BINDING_REQUIRED: No caller socket bridge found".into());
        }
        Ok(None)
    }
}
impl HubAccess {
    pub(super) fn rename_session(
        &self,
        harness: &str,
        session: &str,
        title: &str,
    ) -> Result<Value, String> {
        if harness.is_empty() || harness == "human" || session.is_empty() {
            return Err("INVALID_INPUT: An agent session is required".into());
        }
        self.state.set_custom_title(harness, session, title)?;
        Ok(self.propagate_session_title(harness,session,title).unwrap_or_else(|error|json!({"ok":true,"committed":true,"title":title,"warning":error,"warnings":[{"message":error}]})))
    }

    fn propagate_session_title(
        &self,
        harness: &str,
        session: &str,
        title: &str,
    ) -> Result<Value, String> {
        let mut warnings = Vec::new();
        for row in self
            .state
            .active()?
            .into_iter()
            .filter(|r| r["harness"] == harness && r["session_id"] == session)
        {
            if let Some(slot) = self.slots.get(string(&row, "hub")) {
                if let Err(error) = crate::core::registration::sync_custom_title(
                    &self.state,
                    slot,
                    &self.host_id,
                    &row,
                ) {
                    warnings.push(json!({"hub":row["hub"],"message":error}));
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
        Ok(json!({"ok":true,"title":title,"warning":warning,"warnings":warnings}))
    }

    pub(super) fn listen(&self, hub: &str, args: &Value, caller: &Value) -> Result<Value, String> {
        self.slot(hub)?;
        let lock = self.state.registration_lock(hub)?;
        let registration = lock
            .lock()
            .map_err(|_| "STATE_ERROR: Registration lock poisoned")?;
        self.listen_locked(hub, args, caller, registration)
    }

    fn listen_locked(
        &self,
        hub: &str,
        args: &Value,
        caller: &Value,
        registration: std::sync::MutexGuard<'_, ()>,
    ) -> Result<Value, String> {
        let mut caller = caller.clone();
        if caller["harness"] != "human"
            && self
                .state
                .custom_title(string(&caller, "harness"), string(&caller, "session_id"))?
                .is_none()
            && !args["title"].is_string()
        {
            let name = self
                .plugins
                .find_by_id(string(&caller, "harness"))
                .map(|p| p.display_name.as_str())
                .unwrap_or(string(&caller, "harness"));
            caller["title"] = json!(default_session_title(
                &caller,
                &self.config.home_dir,
                name,
                string(&self.slot(hub)?.identity, "owner_user"),
                string(args, "about")
            ));
        }
        let caller = &caller;
        let mut result = crate::core::registration::register_endpoint_locked(
            &self.state,
            self.slot(hub)?,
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
                DaemonService::reconcile_unlistened(&self.state, self.slot(hub)?, &self.host_id)
            {
                warnings.push(error);
            }
        }
        if caller["harness"] != "human" && result["maintenance_warning"].is_null() {
            if let Some(title) = args["title"].as_str() {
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
        if !warnings.is_empty() {
            if let Some(previous) = result["warning"].as_str() {
                warnings.insert(0, previous.to_owned());
            }
            result["committed"] = json!(true);
            result["warning"] = json!(warnings.join("; "));
            result["warnings"] = json!(warnings);
        }
        // Registration commits the Hub-scoped PID and transition timestamp together.
        // Do not rewrite binding metadata after releasing registration authority.
        let slot = self.slot(hub)?;
        let _ = slot.directory();
        result["trust"] = json!(super::super::state::effective_trust(
            string(&slot.config, "url"),
            Some(0),
            slot.route_trust(),
        )
        .as_str());
        result["display_address"] = json!(crate::core::identity::display_address(
            hub,
            &self.config.default_hub,
            &json!({"owner_user":slot.identity["owner_user"],"harness":result["harness"],"listener_id":result["canonical_listener_id"]}),
            &super::projection::address_peers(&self.state, slot),
        ));
        result["listener_id"] = json!(self.scoped(hub, string(&result, "listener_id")));
        Ok(result)
    }

    pub(super) fn session_hubs(&self, harness: &str, session: &str) -> Result<Vec<String>, String> {
        let mut hubs: Vec<_> = self.slots.keys().cloned().collect();
        hubs.extend(self.state.db.query("SELECT DISTINCT hub FROM local_listeners WHERE harness=? AND session_id=? AND status!='FENCED_INACTIVE'", &[json!(harness),json!(session)])?.iter().map(|row| string(row,"hub").to_owned()));
        hubs.sort();
        hubs.dedup();
        Ok(hubs)
    }
    /// Resolve retirement from live identity or the durable offline binding.
    pub(super) fn session_node_id(
        &self,
        hub: &str,
        harness: &str,
        session: &str,
    ) -> Result<String, String> {
        match self.slot(hub) {
            Ok(slot) => super::super::registration::local_node_id(&self.state, slot, harness, session),
            Err(error) => self.state.db.query("SELECT listener_id FROM local_listeners WHERE hub=? AND harness=? AND session_id=? AND status!='FENCED_INACTIVE' ORDER BY binding_generation DESC LIMIT 1", &[json!(hub),json!(harness),json!(session)])?.first().map(|row| string(row,"listener_id").to_owned()).ok_or(error),
        }
    }

    /// Stop intent exists even if this session has never been enrolled.
    pub(super) fn ensure_agent_stop_row(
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
    pub(super) fn ensure_agent_stop_row_locked(
        &self,
        hub: &str,
        harness: &str,
        session: &str,
    ) -> Result<String, String> {
        validate_agent_session(harness, session)?;
        let Ok(slot) = self.slot(hub) else {
            return self.session_node_id(hub, harness, session);
        };
        let id = super::super::registration::local_node_id(&self.state, slot, harness, session)?;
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
    pub(super) fn retire_captured(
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

    fn drain_detach(&self, target: &DetachTarget) -> Result<(), String> {
        let client = self.slot(&target.hub)?;
        let lock = self.state.registration_lock(&target.hub)?;
        let _guard = lock
            .lock()
            .map_err(|_| "STATE_ERROR: Registration lock poisoned")?;
        DaemonService::reconcile_detach_locked(&self.state, client, &self.host_id, target)
    }

    fn retire_local_locked(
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
            // Disabled Hubs have no live slot; their normalized configuration
            // still identifies the only target a deferred detach may affect.
            let raw = self.raw_config()?;
            let (_, hubs, _) =
                crate::core::config::try_normalize_existing_config(Some(&raw.to_string()))?;
            hubs.get(hub)
                .map(|h| crate::core::config::configured_hub_url(h).to_owned())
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

    fn find_listeners(
        &self,
        args: &Value,
        ui_filters: Option<(Option<&str>, bool)>,
        settle: impl FnOnce(&mut [DirectorySnapshot<'_>]) -> Result<(), String>,
    ) -> Result<(Value, bool), String> {
        let limit = args
            .get("limit")
            .map_or(Some(20), json_integer_u64)
            .filter(|&n| n <= 50)
            .ok_or("INVALID_INPUT: limit must be 1..50")?;
        let (order, configured, _) = self.hub_projection_config();
        let enabled: Vec<_> = order
            .iter()
            .filter(|name| configured[*name]["enabled"] != false)
            .map(String::as_str)
            .collect();
        let ranks: BTreeMap<_, _> = order
            .iter()
            .enumerate()
            .map(|(rank, name)| (name.as_str(), rank))
            .collect();
        let hub_rank = |name: &str| ranks.get(name).copied().unwrap_or(usize::MAX);
        let default_priority = |name: &str| ui_filters.is_none() && name != self.config.default_hub;
        let query = string(args, "query");
        let folded = query.to_lowercase();
        let tokens = directory_tokens(query, &folded, |name| enabled_hub(&enabled, name).is_some());
        // UI requests already carry the canonical constrained route resolved at ingress.
        let route = if ui_filters.is_some() {
            Ok(args["hub"].as_str())
        } else {
            directory_hub_constraint(&enabled, args["hub"].as_str(), &tokens)
        };
        // All address tokens must match; distinct 12-character prefixes cannot
        // both match a row, so only one legacy prefix can narrow the result.
        let legacy_prefix = tokens.iter().find_map(|token| match token {
            DirectoryToken::Address(_, NodeAddress::Alias(_, _, prefix)) if prefix.len() == 12 => {
                Some(*prefix)
            }
            _ => None,
        });
        let text: Vec<_> = tokens.iter().filter_map(DirectoryToken::text).collect();
        let searching = !text.is_empty();
        let labels =
            searching.then(|| super::companion_projection::NodeLabels::new(&self.config.home_dir));
        let history = if ui_filters.is_some() {
            self.state.directory_mru()?
        } else {
            Vec::new()
        };
        let mru: HashMap<_, _> = history
            .iter()
            .enumerate()
            .map(|(rank, row)| (string(row, "scoped_id"), rank))
            .collect();
        let mru_rank = |hub: &str, row: &Value| {
            // Presentation IDs can omit the Hub; history keys never do.
            if mru.is_empty() {
                return usize::MAX;
            }
            mru.get(format!("{hub}:{}", string(row, "public_id")).as_str())
                .copied()
                .unwrap_or(usize::MAX)
        };
        let mut groups = BTreeMap::<_, Vec<DirectoryCandidate>>::new();
        let mut warnings = Vec::new();
        let mut retry_auth = false;
        let mut snapshots = thread::scope(|scope| {
            let workers: Vec<_> = self
                .slots
                .iter()
                .filter(|(name, _)| {
                    route.is_ok_and(|target| target.is_none_or(|hub| hub == name.as_str()))
                })
                .map(|(_, slot)| {
                    let worker = scope.spawn(move || self.directory_flights.refresh(slot));
                    (slot, worker)
                })
                .collect();
            workers
                .into_iter()
                .map(|(slot, worker)| {
                    (
                        slot,
                        worker.join().unwrap_or_else(|_| {
                            Err("HUB_UNAVAILABLE: Directory worker failed".into())
                        }),
                    )
                })
                .collect::<Vec<_>>()
        });
        let hub_order = |name: &str| (default_priority(name), hub_rank(name));
        let qualify = ui_filters.is_none() && self.slots.len() > 1;
        // Keep alternatives in Hub order before prioritizing reachable routes.
        snapshots.sort_by_key(|(slot, _)| hub_order(&slot.name));
        settle(&mut snapshots)?;
        for (slot, snapshot) in snapshots {
            let name = slot.name.as_str();
            match snapshot {
                Ok(directory) => {
                    let peers = super::projection::address_peers(&self.state, slot);
                    let sample = super::projection::HubSample::capture(slot, directory);
                    let hub_name = name.to_ascii_lowercase();
                    let mut hub_candidates = Vec::new();
                    for row in &sample.directory {
                        let now = now_ms();
                        let availability = crate::core::lease::evaluate_node_lease(row, now);
                        let own = crate::core::auth::principal_ids_equal(
                            string(row, "principal_id"),
                            string(&slot.identity, "principal_id"),
                        );
                        if !matches!(availability, "ACTIVE" | "DISCONNECTED_RETAINED")
                            || (row["scope"] == "self" && !own)
                            || ui_filters.is_some_and(|(harness, mine)| {
                                harness.is_some_and(|h| row["harness"] != h) || (mine && !own)
                            })
                        {
                            continue;
                        }
                        let attachments = std::cell::OnceCell::new();
                        let host_matches = |term: &str| {
                            let term = term.to_lowercase();
                            let contains = |source: &Value, key: &str| {
                                string(source, key).to_lowercase().contains(&term)
                            };
                            if row["channels"].as_object().is_none_or(|c| c.is_empty()) {
                                return contains(row, "host_name") || contains(row, "host_id");
                            }
                            attachments
                                .get_or_init(|| crate::core::lease::attachments(row, "", now))
                                .iter()
                                .any(|attachment| {
                                    ["display_name", "host_name", "host_id"]
                                        .iter()
                                        .any(|key| contains(attachment, key))
                                })
                        };
                        if ["user", "harness", "repo", "host"].iter().any(|key| {
                            let filter = string(args, key);
                            if *key == "host" {
                                return !filter.is_empty() && !host_matches(filter);
                            }
                            if *key == "harness" {
                                return !filter.is_empty() && string(row, "harness") != filter;
                            }
                            let field = if *key == "user" { "owner_user" } else { key };
                            !filter.is_empty()
                                && !string(row, field)
                                    .to_ascii_lowercase()
                                    .contains(&filter.to_ascii_lowercase())
                        }) {
                            continue;
                        }
                        if !tokens.iter().all(|token| {
                            token.matches_facets(
                                |address| address.matches(row, own),
                                host_matches,
                                |key| string(row, key),
                            )
                        }) {
                            continue;
                        }
                        let display_address = crate::core::identity::display_address(
                            name,
                            &self.config.default_hub,
                            row,
                            &peers,
                        );
                        let qualified_address =
                            crate::core::identity::qualify_address(name, display_address.clone());
                        let display_address = if qualify {
                            &qualified_address
                        } else {
                            &display_address
                        };
                        let (tier, prose_match) = if let Some(labels) = &labels {
                            let user = string(row, "owner_user");
                            let id = string(row, "listener_id");
                            let fingerprint = id.strip_prefix("c_").unwrap_or(id);
                            let harness = string(row, "harness");
                            let full_alias =
                                format!("{}/{harness}#{fingerprint}", normalize_slug(user));
                            let title = labels.title(row, user, own);
                            let repo = string(row, "repo");
                            let primary = [
                                title.as_deref().unwrap_or_default(),
                                string(row, "title"),
                                repo,
                                repo.rsplit('/').next().unwrap_or_default(),
                                display_address,
                                &qualified_address,
                                &full_alias,
                                user,
                            ];
                            let scoped_id = self.scoped(name, string(row, "public_id"));
                            let session_id = if ui_filters.is_some() {
                                string(row, "session_id")
                            } else {
                                ""
                            };
                            let ids = [
                                fingerprint,
                                id,
                                string(row, "public_id"),
                                &scoped_id,
                                session_id,
                            ];
                            let context = [
                                string(row, "cwd"),
                                string(row, "branch"),
                                &hub_name,
                                harness,
                            ];
                            let Some(matched) = rank_text(
                                &text,
                                primary,
                                ids,
                                context,
                                string(row, "about"),
                                host_matches,
                            ) else {
                                continue;
                            };
                            matched
                        } else {
                            (MatchTier::IdentityPrefix, None)
                        };
                        let mut dto = self.peer_dto(name, row, display_address, &sample);
                        if let Some(matched) = prose_match.filter(|_| ui_filters.is_some()) {
                            dto["display_about"] =
                                json!(about_snippet(string(row, "about"), matched));
                        }
                        hub_candidates.push(DirectoryCandidate {
                            mru_rank: mru_rank(name, &dto),
                            row: dto,
                            active: availability == "ACTIVE",
                            tier,
                        });
                    }
                    if let Some(exact_id) = legacy_prefix
                        .and_then(|prefix| {
                            exact_legacy_alias(
                                prefix,
                                hub_candidates.iter().map(|c| string(&c.row, "listener_id")),
                            )
                        })
                        .map(str::to_owned)
                    {
                        hub_candidates.retain(|c| c.row["listener_id"] == exact_id);
                    }
                    for candidate in hub_candidates {
                        let (hub, id) = directory_identity(&candidate.row);
                        let key = (
                            if ui_filters.is_some() {
                                hub
                            } else {
                                String::new()
                            },
                            id,
                        );
                        let group = groups.entry(key).or_default();
                        if let Some(previous) = group
                            .last_mut()
                            .filter(|previous| previous.row["hub"] == name)
                        {
                            if (!candidate.active, candidate.tier)
                                < (!previous.active, previous.tier)
                            {
                                *previous = candidate;
                            }
                        } else {
                            group.push(candidate);
                        }
                    }
                }
                Err(e) => {
                    retry_auth |= slot.config["authMode"] == "oidc" && requires_auth_retry(&e);
                    warnings.push(json!({"hub":name,"message":e}));
                }
            }
        }
        let matched_count = groups.len();
        let mut online_count = 0;
        let rank = |candidate: &DirectoryCandidate| -> DirectoryRank {
            let class = match (
                candidate.row["harness"] == "human",
                candidate.row["is_self_principal"] == true,
                candidate.active,
            ) {
                (true, true, _) => 0,
                (true, false, _) => 1,
                (false, _, true) => 2,
                (false, _, false) => 3,
            };
            if searching {
                (!candidate.active, candidate.tier, candidate.mru_rank, class)
            } else {
                (false, MatchTier::IdentityPrefix, 0, class)
            }
        };
        let mut bands = BTreeMap::<_, BTreeMap<_, Vec<DirectoryRoute<'_>>>>::new();
        for (id, group) in &groups {
            online_count += usize::from(group.iter().any(|candidate| candidate.active));
            let route_rank = |candidate: &DirectoryCandidate| (rank(candidate), !candidate.active);
            // A Node may take a turn on any Hub tied for its best route rank.
            if let Some(best) = group.iter().map(route_rank).min() {
                let band = bands.entry(searching.then_some(best.0)).or_default();
                for candidate in group
                    .iter()
                    .filter(|candidate| route_rank(candidate) == best)
                {
                    let name = string(&candidate.row, "hub");
                    band.entry((hub_order(name), name))
                        .or_default()
                        .push((id, candidate, group));
                }
            }
        }
        let mut rows = Vec::new();
        // Discovery takes turns across Hubs regardless of class. Text search
        // takes turns only among routes tied on the preceding global keys.
        for band in bands.into_values() {
            if rows.len() == limit as usize {
                break;
            }
            let mut round_remaining: VecDeque<_> = band
                .into_values()
                .map(|mut queue| {
                    queue.sort_by_cached_key(|(id, candidate, _)| {
                        (
                            rank(candidate),
                            candidate.mru_rank,
                            ui_filters.is_none() && !candidate.active,
                            *id,
                        )
                    });
                    VecDeque::from(queue)
                })
                .collect();
            let mut next_round = VecDeque::new();
            let mut seen = HashSet::new();
            while rows.len() < limit as usize {
                if ui_filters.is_none() {
                    for queues in [&mut round_remaining, &mut next_round] {
                        queues.retain_mut(|queue| {
                            queue.retain(|(id, _, _)| !seen.contains(id));
                            !queue.is_empty()
                        });
                    }
                }
                if round_remaining.is_empty() {
                    round_remaining = std::mem::take(&mut next_round);
                }
                let Some(mut queue) = round_remaining.pop_front() else {
                    break;
                };
                let remaining_budget = limit as usize - rows.len() - 1;
                let chosen = if ui_filters.is_some() || remaining_budget == 0 || queue.len() == 1 {
                    queue.pop_front()
                } else {
                    let unserved_target = remaining_budget.min(round_remaining.len());
                    let later_count = remaining_budget
                        .saturating_sub(round_remaining.len())
                        .min(next_round.len());
                    let upcoming: Vec<_> = round_remaining
                        .iter()
                        .chain(next_round.iter().take(later_count))
                        .collect();
                    let unserved = &upcoming[..round_remaining.len()];
                    let total_target = remaining_budget.min(upcoming.len());
                    let mut best = (0, (0, 0));
                    // Protect this round's unserved Hubs before considering later turns.
                    // Keep route order among equally good choices.
                    for (idx, (id, _, _)) in queue.iter().take(upcoming.len() + 1).enumerate() {
                        let unserved_cov = max_hub_coverage(unserved, id).min(remaining_budget);
                        let total_cov = if later_count > 0 {
                            max_hub_coverage(&upcoming, id).min(remaining_budget)
                        } else {
                            unserved_cov
                        };
                        let coverage = (unserved_cov, total_cov);
                        if coverage > best.1 {
                            best = (idx, coverage);
                        }
                        if coverage == (unserved_target, total_target) {
                            break;
                        }
                    }
                    queue.remove(best.0)
                };
                if let Some((id, selected, group)) = chosen {
                    let mut row = selected.row.clone();
                    if ui_filters.is_none() {
                        seen.insert(id);
                        let routes = group.iter().map(|peer| {
                        let name = string(&peer.row, "hub");
                        (peer.active, peer.row["hub"] == selected.row["hub"], json!({
                            "hub": name,
                            "display_address": crate::core::identity::qualify_address(name, string(&peer.row, "display_address").into()),
                            "scoped_id": format!("{name}:{}", string(&peer.row, "public_id")),
                            "trust": peer.row["trust"],
                            "availability": if peer.active { "ACTIVE" } else { "DISCONNECTED_RETAINED" }
                        }))
                    });
                        if args["hub"].is_null() {
                            row["hubs"] = json!(group
                                .iter()
                                .map(|peer| &peer.row["hub"])
                                .collect::<Vec<_>>());
                        }
                        let mut routes: Vec<_> = routes.collect();
                        routes.sort_by_key(|(active, primary, _)| (!active, !primary));
                        row["addresses"] = json!(routes
                            .into_iter()
                            .map(|(_, _, route)| route)
                            .collect::<Vec<_>>());
                        if let Some(fields) = row.as_object_mut() {
                            fields.retain(|key, _| {
                                !key.starts_with("can_") && key != "human_can_set_scope"
                            });
                        }
                    }
                    rows.push(row);
                }
                if !queue.is_empty() {
                    next_round.push_back(queue);
                }
            }
        }
        Ok((
            json!({"ok":true,"shown_count":rows.len(),"listeners":rows,"warnings":warnings,"matched_count":matched_count,"online_count":online_count}),
            retry_auth,
        ))
    }
}
impl DaemonService {
    pub fn tool(&mut self, name: &str, args: &Value, meta: &Value) -> Result<Value, String> {
        dispatch_tool(&Mutex::new(self), name, args, meta)
    }

    fn prepare_tool(
        &mut self,
        name: &str,
        args: &Value,
        meta: &Value,
        caller: Option<Value>,
    ) -> Result<ToolCall, String> {
        self.reload_slots()?;
        let hub = args["hub"]
            .as_str()
            .unwrap_or(&self.config.default_hub)
            .to_string();
        match name {
            "cito_unlisten" | "cito_send" => {}
            "cito_find" | "cito_inbox" if args["hub"].is_null() => {}
            _ => {
                self.slot(&hub)?;
            }
        }
        match name {
            "cito_listen" => {
                let caller = caller.ok_or("BINDING_REQUIRED: Caller required")?;
                if caller["harness"] == "human" {
                    return Err("FORBIDDEN: Agent tools cannot attach Human devices".into());
                }
                let mut args = args.clone();
                let raw = string(&caller, "title");
                let cwd = std::path::Path::new(string(&caller, "cwd"));
                let about = string(&args, "about");
                if meta["cli_cmd"] == "listen"
                    && !args["title"].is_string()
                    && self
                        .state
                        .custom_title(string(&caller, "harness"), string(&caller, "session_id"))?
                        .is_none()
                    && (raw.is_empty()
                        || cwd == self.config.home_dir
                        || cwd.file_name().and_then(|v| v.to_str()) == Some(raw))
                    && about != "CLI session"
                    && about.chars().count() <= 128
                {
                    args["title"] = json!(about);
                }
                Ok(ToolCall::Listen {
                    hub,
                    args,
                    caller,
                    expected_authority: None,
                })
            }
            "cito_status" => {
                let caller = caller.ok_or("BINDING_REQUIRED: Caller required")?;
                let row = self.state.active()?.into_iter().find(|r| {
                    r["hub"] == hub
                        && r["harness"] == caller["harness"]
                        && r["session_id"] == caller["session_id"]
                });
                let unread = if let Some(row) = &row {
                    json!(self
                        .state
                        .unread_count(&hub, string(row, "listener_id"), false)?)
                } else {
                    json!(0)
                };
                let (hubs, host_trust) = self.mcp_status_hubs();
                let address = row.as_ref().map(|r| {
                    let address = self.display_address(&hub, r);
                    if self.slots.len() > 1 {
                        crate::core::identity::qualify_address(&hub, address)
                    } else {
                        address
                    }
                });
                Ok(ToolCall::Ready(
                    json!({"ok":true,"registered":row.is_some(),"display_address":address,"title":row.as_ref().map(|r|r["title"].clone()),"about":row.as_ref().map(|r|r["about"].clone()),"scope":row.as_ref().map(|r|r["scope"].clone()),"unread_count":unread,"hubs":hubs,"host_hub":{"trust":host_trust}}),
                ))
            }
            "cito_unlisten" => {
                let caller = caller.ok_or("BINDING_REQUIRED: Caller required")?;
                if caller["harness"] == "human" {
                    return Err("FORBIDDEN: Agent tools cannot detach Human devices".into());
                }
                let hubs: Vec<String> = if args["hub"].is_string() {
                    vec![hub]
                } else {
                    self.session_hubs(string(&caller, "harness"), string(&caller, "session_id"))?
                };
                // A disabled Hub has no live generation to capture. Settle its
                // local intent here while it cannot be re-enabled.
                let (live, offline): (Vec<_>, _) =
                    hubs.into_iter().partition(|h| self.slot(h).is_ok());
                let mut stops = Stops::default();
                stops.apply(&self.access, &offline, &caller);
                Ok(ToolCall::Unlisten {
                    hubs: live,
                    caller,
                    stops,
                })
            }
            "cito_find" => Ok(ToolCall::McpFind(args.clone())),
            "cito_send" => Ok(ToolCall::McpSend {
                hub,
                args: args.clone(),
                caller,
                meta: meta.clone(),
            }),
            "cito_inbox" => self
                .inbox(
                    &hub,
                    args,
                    &caller.ok_or("BINDING_REQUIRED: Caller required")?,
                )
                .map(ToolCall::Ready),
            _ => Err(format!("INVALID_INPUT: Unknown tool: {name}")),
        }
    }

    fn mcp_status_hubs(&self) -> (Vec<Value>, Value) {
        let (mut names, configs, host) = self.hub_projection_config();
        names.sort();
        let hubs = names
            .iter()
            .map(|name| {
                let configured = &configs[name];
                let enabled = configured["enabled"] != false;
                let slot = self.slot(name).ok().filter(|_| enabled);
                let auth_mode = configured_auth_mode(slot.map_or(configured, |s| &s.config));
                let capabilities = slot.map(|slot| slot.capability_state());
                let status = match (enabled, capabilities) {
                    (false, _) => "disabled",
                    (true, Some(c)) => c.status(),
                    (true, None) => "disconnected",
                };
                // Never expose raw remote diagnostics or credentials in MCP status.
                let mut row = json!({"name":name,"status":status,"auth_mode":auth_mode,"error":null,
                    "enabled":enabled,"is_default":name == &self.config.default_hub,"trust":self.hub_trust(name, configured)});
                match (status, capabilities) {
                    ("auth_required", Some(capabilities)) => {
                        let mut capabilities = capabilities.into_json();
                        let (title, hint) = hub_auth_copy(&capabilities);
                        row["auth_reason"] = capabilities["auth_reason"].take();
                        row["error"] = json!(format!("{title}. {hint}"));
                    }
                    ("disconnected", _) => row["error"] = json!("Hub unavailable."),
                    _ => {}
                }
                row
            })
            .collect();
        (hubs, json!(host["trust"].as_str().unwrap_or("untrusted")))
    }

    #[cfg(test)]
    pub(super) fn send(&self, default: &str, args: &Value, meta: &Value) -> Result<Value, String> {
        let caller = self.caller(meta, false)?;
        self.send_from_mcp(default, args, caller.as_ref(), meta)
    }
}

// Read only a candidate qualifier here; the reference parsers remain the
// authority for namespace, legacy ambiguity and raw ID validation.
fn reference_qualifier(reference: &str) -> Option<&str> {
    let (name, _) = reference.split_once(':')?;
    crate::core::primitives::validate_hub_name(name).then_some(name)
}

enum QualifierResolution {
    Resolved(String),
    StaleHistorical,
    Unknown,
}

impl QualifierResolution {
    fn recognized(&self) -> bool {
        matches!(self, Self::Resolved(_) | Self::StaleHistorical)
    }

    fn resolved_name(&self) -> Option<&str> {
        match self {
            Self::Resolved(name) => Some(name),
            Self::StaleHistorical | Self::Unknown => None,
        }
    }
}

impl HubAccess {
    // Resolve before opening the inbox transaction. An exact configured name
    // (even disabled) wins, but a historical qualifier must prove its lineage.
    fn reference_hub(
        &self,
        name: &str,
        configs: &serde_json::Map<String, Value>,
    ) -> Result<QualifierResolution, String> {
        if self.slots.contains_key(name) || configs.contains_key(name) {
            return Ok(QualifierResolution::Resolved(name.to_owned()));
        }
        let history = self.state.db.query(
            "SELECT target_hub,route_url FROM local_hub_aliases WHERE alias=?",
            &[json!(name)],
        )?;
        let mut matched = None;
        let mut record = |target: &str| {
            if matched.as_deref().is_some_and(|prior| prior != target) {
                return Err("INVALID_INPUT: Ambiguous historical Hub prefix".to_owned());
            }
            matched.get_or_insert_with(|| target.to_owned());
            Ok(())
        };
        if history.is_empty() {
            for target in configs
                .keys()
                .chain(self.slots.keys())
                .filter(|key| key.eq_ignore_ascii_case(name))
            {
                record(target)?;
            }
        } else {
            let mut owner = None;
            for row in &history {
                let Some(target) = row["target_hub"]
                    .as_str()
                    .filter(|&t| self.slots.contains_key(t) || configs.contains_key(t))
                else {
                    continue;
                };
                if owner.replace(target).is_some_and(|prior| prior != target) {
                    return Ok(QualifierResolution::StaleHistorical);
                }
                let route =
                    crate::core::primitives::canonical_hub_endpoint(string(row, "route_url"));
                if self.slots.get(target).map_or_else(
                    || {
                        configs.get(target).is_some_and(|cfg| {
                            route.as_ref() == Ok(&crate::core::config::hub_authority_url(cfg))
                        })
                    },
                    |slot| route.as_deref() == Ok(slot.endpoint()),
                ) {
                    record(target)?;
                }
            }
        }
        Ok(matched.map_or_else(
            || {
                if history.is_empty() {
                    QualifierResolution::Unknown
                } else {
                    QualifierResolution::StaleHistorical
                }
            },
            QualifierResolution::Resolved,
        ))
    }
}

#[derive(Clone, Copy)]
struct SendCaller<'a> {
    identity: &'a Value,
    mcp_meta: Option<&'a Value>,
}

struct SendReceipt {
    value: Value,
    hub: String,
    scoped_signal_id: String,
}

fn implicit_send(args: &Value, caller: Option<&Value>) -> bool {
    args["hub"].is_null()
        && !string(args, "to").contains(':')
        && caller.is_none_or(|c| c["harness"] != "human")
}

// Alias history stores the original URL bytes, which older reservations hashed.
fn legacy_route_aliases(
    db: &crate::core::database::Connection,
    slot: &crate::core::transport::HubClient,
) -> Result<Vec<Value>, String> {
    if slot.endpoint() == "local://" {
        return Ok(Vec::new());
    }
    let mut aliases = db.query(
        "SELECT alias, route_url FROM local_hub_aliases WHERE hub_url <> 'local://' AND route_url <> '' ORDER BY alias",
        &[],
    )?;
    aliases.retain(|row| {
        crate::core::primitives::canonical_hub_endpoint(string(row, "route_url")).as_deref()
            == Ok(slot.endpoint())
    });
    Ok(aliases)
}

// Persisted and wire dedup IDs include the resolved listener. On a miss (or an
// offline alias), probe using stored targets rather than consulting the directory.
fn sent_reservation(
    db: &crate::core::database::Connection,
    hub: &str,
    target: Option<&str>,
    now: u64,
    slot: &crate::core::transport::HubClient,
    scoped_key: impl Fn(&str, &str, &str) -> String,
) -> Result<Option<Value>, String> {
    let principal = string(&slot.identity, "principal_id");
    let aliases = std::cell::OnceCell::new();
    let find = |id: &str| {
        let lookup = |url| {
            db.query(
            "SELECT * FROM local_sent_idempotency WHERE hub=? AND dedup_id=? AND expires_at_ms>?",
            &[json!(hub), json!(scoped_key(principal, url, id)), json!(now)],
        ).map(|mut rows| rows.pop())
        };
        let endpoint = slot.endpoint();
        let raw = string(&slot.config, "url");
        if let Some(row) = lookup(endpoint)? {
            return Ok(Some(row));
        }
        if raw != endpoint {
            if let Some(row) = lookup(raw)? {
                return Ok(Some(row));
            }
        }
        for alias in aliases
            .get_or_init(|| legacy_route_aliases(db, slot))
            .as_ref()
            .map_err(Clone::clone)?
        {
            let route = string(alias, "route_url");
            if route != endpoint && route != raw {
                if let Some(row) = lookup(route)? {
                    return Ok(Some(row));
                }
            }
        }
        Ok::<_, String>(None)
    };
    if let Some(id) = target {
        if let Some(old) = find(id)? {
            return Ok(Some(old));
        }
    }
    let mut old = None;
    db.query_while(
        "SELECT DISTINCT to_listener_id FROM local_sent_idempotency WHERE hub=? AND expires_at_ms>? AND to_listener_id IS NOT ?",
        &[json!(hub), json!(now), json!(target)],
        |row| {
            old = find(string(&row, "to_listener_id"))?;
            if old.is_some() && target.is_some() {
                return Err("IDEMPOTENCY_KEY_CONFLICT: Different target".into());
            }
            Ok(old.is_none())
        },
    )?;
    Ok(old)
}

fn store_sent_receipt(
    c: &crate::core::database::Connection,
    slot: &crate::core::transport::HubClient,
    row: &Value,
    signal_id: &str,
    seq: u64,
) -> Result<(), String> {
    if slot.closed.load(Ordering::Acquire) {
        return Err(STALE_HUB.into());
    }
    let changed = c.execute(
        "UPDATE local_sent_idempotency SET signal_id=?,seq=?,status='wake_accepted' WHERE hub=? AND dedup_id=? AND signal_id=?",
        &[json!(signal_id),json!(seq),row["hub"].clone(),row["dedup_id"].clone(),row["signal_id"].clone()],
    )?;
    if changed == 0 {
        return Err("Sent reservation was replaced".into());
    }
    Ok(())
}

// Capture the Human side of the reservation before publication. A recovered
// receipt has no sender binding or target display metadata, and the directory
// need not still contain the target when a receipt is recovered.
#[derive(Serialize, Deserialize)]
#[serde(crate = "ureq::serde")]
struct HumanSendContext {
    from_id: String,
    host_name: String,
    target_harness: String,
    target_title: String,
    target_user: String,
}

impl HumanSendContext {
    fn capture(from_id: String, target: &Value, host_name: String) -> Self {
        Self {
            from_id,
            target_user: string(target, "owner_user").into(),
            target_harness: string(target, "harness").into(),
            target_title: string(target, "title").into(),
            host_name,
        }
    }
}

fn settle_local_reply_parent(
    db: &crate::core::database::Connection,
    slot: &crate::core::transport::HubClient,
    node: &str,
    parent: &str,
    canonical_sender: &str,
    read_at: u64,
) -> Result<(), String> {
    let hub = &slot.name;
    let row = db.query("SELECT s.hub,s.listener_id,s.signal_id,s.seq,s.hub_url,s.principal_id,s.from_listener_id,l.hub_url AS target_hub_url,l.principal_id AS target_principal_id,l.status AS target_status FROM local_signals s JOIN local_listeners l ON s.hub=l.hub AND s.listener_id=l.listener_id WHERE s.hub=? AND s.listener_id=? AND s.signal_id=? AND s.acknowledged_at_ms IS NULL", &[json!(hub),json!(node),json!(parent)])?.pop();
    if let Some(row) = row.filter(|row| {
        super::super::state::joined_signal_is_current(row)
            && slot.matches_endpoint(string(row, "hub_url"))
            && crate::core::auth::principal_matches(string(row, "principal_id"), &slot.identity)
            && super::projection::sender_route(hub, row["from_listener_id"].as_str()).as_deref()
                == Some(canonical_sender)
    }) {
        super::super::state::mark_signal_acknowledged(db, &row, &json!(read_at))?;
        super::super::state::reconcile_wake_retry(db, hub, node)?;
    }
    Ok(())
}

impl HubAccess {
    fn resolve_send_target(
        &self,
        hub: &str,
        to: &str,
        fallback: Option<&str>,
        reserved_target: Option<&str>,
    ) -> Result<Value, String> {
        let slot = self.slot(hub)?;
        let mut directory = slot.directory()?;
        if fallback.is_some() {
            directory.retain(|row| {
                crate::core::lease::evaluate_node_lease(row, slot.server_now()) == "ACTIVE"
            });
        }
        let alias = crate::core::identity::readable_alias(to);
        let canonical_target = if to.starts_with('@') || alias.is_some() {
            None
        } else {
            Some(crate::core::identity::canonical_node_id(to)?)
        };
        let handle = to.strip_prefix('@');
        let own_handle = handle.is_some_and(|handle| {
            handle == "self" || handle.eq_ignore_ascii_case(string(&slot.identity, "owner_user"))
        });
        if fallback.is_none()
            && reserved_target.is_none()
            && own_handle
            && !directory.iter().any(|row| {
                row["harness"] == "human"
                    && crate::core::auth::principal_ids_equal(
                        string(row, "principal_id"),
                        string(&slot.identity, "principal_id"),
                    )
            })
        {
            let disabled =
                crate::core::registration::local_node(&self.state, slot, "human", "default")?
                    .is_some_and(|row| row["status"] == "UNLISTENED");
            if !disabled {
                crate::core::registration::register_automatic_human_with_host_name(
                    &self.state,
                    slot,
                    &self.host_id,
                    &self.host_name,
                    &json!({"about":"Human receiver"}),
                    &json!({"harness":"human","session_id":"default","cwd":"","title":"Human"}),
                )?;
                directory = slot.directory()?;
            }
        }
        let exact_handle = handle.is_some_and(|handle| {
            directory.iter().any(|r| {
                r["harness"] == "human" && string(r, "owner_user").eq_ignore_ascii_case(handle)
            })
        });
        let mut matches: Vec<Value> = if let Some(handle) = handle {
            let user = if own_handle {
                string(&slot.identity, "owner_user")
            } else {
                handle
            };
            directory
                .into_iter()
                .filter(|row| {
                    row["harness"] == "human"
                        && if own_handle {
                            crate::core::auth::principal_ids_equal(
                                string(row, "principal_id"),
                                string(&slot.identity, "principal_id"),
                            )
                        } else {
                            string(row, "owner_user").eq_ignore_ascii_case(user)
                                || (!exact_handle
                                    && normalize_slug(string(row, "owner_user"))
                                        == normalize_slug(user))
                        }
                })
                .collect()
        } else if let Some((user, harness, prefix)) = alias {
            let address = NodeAddress::Alias(user, harness, prefix);
            let mut found: Vec<_> = directory
                .into_iter()
                .filter(|row| {
                    // Alias parity is independent of the reserved target's lease.
                    (reserved_target == row["listener_id"].as_str()
                        || matches!(
                            crate::core::lease::evaluate_node_lease(row, slot.server_now()),
                            "ACTIVE" | "DISCONNECTED_RETAINED"
                        ))
                        && address.matches(row, false)
                })
                .collect();
            // Bare harness aliases prefer the caller's principal; ambiguity within
            // that chosen scope still requires a full canonical ID.
            if harness.is_none()
                && found.iter().any(|row| {
                    string(row, "harness") == user
                        && crate::core::auth::principal_ids_equal(
                            string(row, "principal_id"),
                            string(&slot.identity, "principal_id"),
                        )
                })
            {
                found.retain(|row| {
                    string(row, "harness") == user
                        && crate::core::auth::principal_ids_equal(
                            string(row, "principal_id"),
                            string(&slot.identity, "principal_id"),
                        )
                });
            }
            if let Some(exact_id) =
                exact_legacy_alias(prefix, found.iter().map(|row| string(row, "listener_id")))
                    .map(str::to_owned)
            {
                found.retain(|row| row["listener_id"] == exact_id);
            }
            found
        } else {
            directory
                .into_iter()
                .filter(|row| Some(string(row, "listener_id")) == canonical_target.as_deref())
                .collect()
        };
        if matches.is_empty() {
            if let Some(error) = fallback {
                return Err(error.to_owned());
            }
            if let Some(id) = canonical_target.as_deref() {
                match slot.kv_get(id) {
                    Ok(Some((row, _))) => matches.push(row),
                    Ok(None) => {}
                    Err(error) if legacy_code(&error) == Some(ErrorCode::Forbidden) => {
                        return Err("FORBIDDEN_TARGET_SCOPE: Target is private".into())
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        if handle.is_some() && matches.len() > 1 {
            let now = slot.server_now();
            let is_live = |row: &Value| {
                matches!(
                    crate::core::lease::evaluate_node_lease(row, now),
                    "ACTIVE" | "DISCONNECTED_RETAINED"
                )
            };
            if matches.iter().any(is_live) {
                matches.retain(is_live);
            }
        }
        if matches.len() > 1 {
            if handle.is_none() {
                return Err("INVALID_INPUT: Ambiguous target; use full listener_id".into());
            }
            let principal = string(&matches[0], "principal_id");
            if matches.iter().any(|row| {
                !crate::core::auth::principal_ids_equal(principal, string(row, "principal_id"))
            }) {
                return Err("INVALID_INPUT: Ambiguous target; use full listener_id".into());
            }
            let preferred =
                crate::core::registration::local_node_id(&self.state, slot, "human", "default")?;
            matches.sort_by_key(|row| row["listener_id"] != preferred);
        }
        let target = matches.into_iter().next();
        if reserved_target
            .is_some_and(|id| target.as_ref().is_none_or(|row| row["listener_id"] != id))
        {
            return Err("IDEMPOTENCY_KEY_CONFLICT: Different target".into());
        }
        target.ok_or_else(|| "LISTENER_NOT_FOUND: Target listener does not exist".into())
    }

    fn admit_send(
        &self,
        hub: &str,
        target: &Value,
        sender: Option<SendCaller<'_>>,
    ) -> Result<Option<String>, String> {
        let slot = self.slot(hub)?;
        match crate::core::lease::evaluate_node_lease(target, slot.server_now()) {
            "UNLISTENED" => return Err("LISTENER_NOT_FOUND: Target listener was revoked".into()),
            "EXPIRED" => return Err("LISTENER_EXPIRED: Target listener expired".into()),
            _ => {}
        }
        let own_principal = crate::core::auth::principal_ids_equal(
            string(target, "principal_id"),
            string(&slot.identity, "principal_id"),
        );
        if !own_principal && target["scope"] != "workspace" {
            return Err("FORBIDDEN_TARGET_SCOPE: Target is private".into());
        }
        let canonical = string(target, "listener_id");
        let caller = sender.map(|sender| sender.identity);
        if let Some(caller) = caller.filter(|c| {
            !string(c, "harness").is_empty()
                && c["harness"] != "human"
                && !string(c, "session_id").is_empty()
        }) {
            if crate::core::registration::local_node(
                &self.state,
                slot,
                string(caller, "harness"),
                string(caller, "session_id"),
            )?
            .is_none()
            {
                // A permissive lookup can identify a closed session, but only a live
                // resolution of the same sender can authorize implicit enrollment.
                let meta = sender
                    .and_then(|sender| sender.mcp_meta)
                    .ok_or("BINDING_REQUIRED: Open caller resolution is required for enrollment")?;
                let mut caller = self
                    .caller(meta, true)?
                    .filter(|open| {
                        open["harness"] == caller["harness"]
                            && open["session_id"] == caller["session_id"]
                    })
                    .ok_or("BINDING_REQUIRED: Caller session changed before enrollment")?;
                let title = string(&caller, "title")
                    .trim()
                    .chars()
                    .take(500)
                    .collect::<String>();
                caller["title"] = json!(if title.is_empty() {
                    "Agent session"
                } else {
                    &title
                });
                self.listen(hub, &json!({"about":caller["title"]}), &caller)?;
            }
        }
        let from_id = caller
            .map(|caller| {
                crate::core::registration::local_node_id(
                    &self.state,
                    slot,
                    string(caller, "harness"),
                    string(caller, "session_id"),
                )
            })
            .transpose()?;
        if from_id.as_deref() == Some(canonical)
            || caller.as_ref().is_some_and(|caller| {
                own_principal
                    && caller["harness"] == target["harness"]
                    && caller["session_id"] == target["session_id"]
            })
        {
            return Err("SELF_SEND_FORBIDDEN: Cannot send to your own session".into());
        }
        Ok(from_id)
    }

    /// The UI action boundary supplies Human authority directly, never through MCP metadata.
    pub(super) fn send_from(
        &self,
        default: &str,
        args: &Value,
        caller: Option<Value>,
        mode: SendMode,
    ) -> Result<Value, String> {
        self.send_with_caller(
            default,
            args,
            mode,
            caller.as_ref().map(|identity| SendCaller {
                identity,
                mcp_meta: None,
            }),
        )
        .map(|mut receipt| {
            receipt.value["hub"] = json!(receipt.hub);
            receipt.value["scoped_signal_id"] = json!(receipt.scoped_signal_id);
            receipt.value
        })
    }

    fn send_from_mcp(
        &self,
        default: &str,
        args: &Value,
        caller: Option<&Value>,
        meta: &Value,
    ) -> Result<Value, String> {
        self.send_with_caller(
            default,
            args,
            SendMode::Publish,
            caller.map(|identity| SendCaller {
                identity,
                mcp_meta: Some(meta),
            }),
        )
        .map(|receipt| receipt.value)
    }

    fn send_with_caller(
        &self,
        default: &str,
        args: &Value,
        mode: SendMode,
        sender: Option<SendCaller<'_>>,
    ) -> Result<SendReceipt, String> {
        let caller = sender.map(|sender| sender.identity);
        let human = caller.filter(|c| c["harness"] == "human");
        let message = sanitize_message(
            args["message"]
                .as_str()
                .ok_or("INVALID_INPUT: message is required")?,
        )?;
        let raw = string(args, "to");
        if raw.is_empty() {
            return Err("INVALID_INPUT: to is required".into());
        }
        let (hub, to) = raw.split_once(':').unwrap_or((default, raw));
        if args["hub"].is_string() && hub != default {
            return Err("INVALID_INPUT: Conflicting hub prefixes".into());
        }
        let mut qualifier = QualifierResolution::Unknown;
        let reply = args["in_reply_to"]
            .as_str()
            .map(|id| {
                if args["in_reply_to_is_raw"] == true {
                    valid_raw_id(id).then_some((None, id))
                } else {
                    if let Some(prefix) = reference_qualifier(id.strip_prefix("signal/").unwrap_or(id)) {
                        let (_, configs, _) = self.hub_projection_config();
                        qualifier = self.reference_hub(prefix, &configs)?;
                    }
                    let reference = signal_reference(id, |_| qualifier.recognized());
                    if matches!(qualifier, QualifierResolution::StaleHistorical) {
                        return Err("INVALID_INPUT: Reply belongs to another Hub".into());
                    }
                    reference
                }
                .ok_or_else(|| "INVALID_INPUT: in_reply_to must contain 1..128 UTF-8 bytes after removing the Hub prefix".to_owned())
            })
            .transpose()?;
        let reply_hub = reply.and_then(|(name, _)| qualifier.resolved_name().or(name));
        if reply_hub.is_some_and(|name| name != hub) {
            return Err("INVALID_INPUT: Reply belongs to another Hub".into());
        }
        let reply_to = json!(reply.map(|(_, id)| id));
        let request_hash = hash(&json!([message, reply_to]).to_string());
        let requested_key = args["idempotency_key"].as_str();
        let key = requested_key
            .map(str::to_owned)
            .unwrap_or_else(random_uuid_v4);
        let host = self.host_id.as_str();
        let harness = caller.map_or("unbound", |c| string(c, "harness"));
        let session = caller.map_or("default", |c| string(c, "session_id"));
        let scoped_key = |principal: &str, url: &str, canonical: &str| {
            hash(&json!([principal, host, harness, session, url, canonical, key]).to_string())
        };
        let dedup_id = |slot: &crate::core::transport::HubClient, canonical: &str| {
            scoped_key(
                string(&slot.identity, "principal_id"),
                slot.endpoint(),
                canonical,
            )
        };
        let check_payload = |row: &Value, hub: &str| {
            if row["request_hash"] != request_hash || reply_hub.is_some_and(|name| name != hub) {
                Err("IDEMPOTENCY_KEY_CONFLICT: Different payload".to_string())
            } else {
                Ok(())
            }
        };
        let reserved = |db: &crate::core::database::Connection,
                        hub: &str,
                        target: Option<&str>,
                        now|
         -> Result<Option<Value>, String> {
            if requested_key.is_none() {
                return Ok(None);
            }
            let slot = self.slot(hub)?;
            let old = sent_reservation(db, hub, target, now, slot, scoped_key)?;
            if let Some(row) = &old {
                check_payload(row, hub)?;
            }
            Ok(old)
        };
        let id = crate::core::identity::canonical_node_id(to).ok();
        let guard_fallback = |db: &crate::core::database::Connection, error: &str, now| {
            if reserved(db, hub, id.as_deref(), now)?.is_some() {
                Err(error.to_owned())
            } else {
                Ok(())
            }
        };
        let implicit_default = reply_hub.is_none()
            && hub != "local"
            && hub == self.config.default_hub
            && implicit_send(args, caller);
        let local_slot = self.slot("local").ok().filter(|slot| {
            implicit_default
                && slot.local.is_some()
                && !slot.closed.load(Ordering::Acquire)
                && slot.connection_status() == "connected"
        });
        // The logical route, not the eventual local target, owns a fallback retry.
        // Use the endpoint, not the editable Hub alias, as the logical target.
        let route_slot = (implicit_default && requested_key.is_some())
            .then(|| self.slot(hub))
            .transpose()?;
        let fallback_key = route_slot.map(|slot| {
            let endpoint = slot.endpoint();
            scoped_key(string(&slot.identity, "principal_id"), endpoint, endpoint)
        });
        let legacy_principals = std::cell::OnceCell::new();
        let local_reservation = |db: &crate::core::database::Connection, now| {
            let Some((slot, key)) = route_slot.zip(fallback_key.as_ref()) else {
                return Ok(None);
            };
            let lookup = |key: &str| {
                db.query(
                    "SELECT * FROM local_sent_idempotency WHERE fallback_key=? AND expires_at_ms>?",
                    &[json!(key), json!(now)],
                )
                .map(|mut rows| rows.pop())
            };
            let mut old = lookup(key)?;
            let principal = string(&slot.identity, "principal_id");
            let raw = string(&slot.config, "url");
            let canonical = slot.endpoint();
            if old.is_none() && canonical != raw {
                old = lookup(&scoped_key(principal, raw, raw))?;
                if old.is_none() {
                    old = lookup(&scoped_key(principal, raw, hub))?;
                }
            }
            if old.is_none() {
                old = lookup(&dedup_id(slot, hub))?;
            }
            if old.is_none() {
                for row in legacy_route_aliases(db, slot)? {
                    let route = string(&row, "route_url");
                    let alias = string(&row, "alias");
                    old = lookup(&dedup_id(slot, alias))?;
                    if old.is_none() {
                        old = lookup(&scoped_key(principal, route, alias))?;
                        if old.is_none() {
                            old = lookup(&scoped_key(principal, route, route))?;
                        }
                    }
                    if old.is_some() {
                        break;
                    }
                }
            }
            if old.is_none() {
                db.query_while(
                    "SELECT * FROM local_sent_idempotency WHERE hub='local' AND fallback_key IS NULL AND expires_at_ms>?",
                    &[json!(now)],
                    |row| {
                        let principals = legacy_principals.get_or_init(|| -> Result<Vec<Value>, String> {
                            if let Some(slot) = local_slot {
                                return Ok(vec![slot.identity.clone()]);
                            }
                            // Disabling a slot removes its client, not its local:// send history.
                            // Retained principals can fence publication, never authorize a replay.
                            let user = self.config.effective_user("local")?;
                            db.query("SELECT DISTINCT principal_id FROM local_listeners WHERE hub='local' AND hub_url='local://' UNION SELECT ? AS principal_id", &[crate::core::identity::principal(&user)["principal_id"].clone()])
                        }).as_ref().map_err(Clone::clone)?;
                        if principals.iter().any(|identity| scoped_key(string(identity, "principal_id"), "local://", string(&row, "to_listener_id")) == row["dedup_id"]) {
                            if local_slot.is_none() {
                                return Err("HUB_UNAVAILABLE: Original local reservation cannot be verified while the local Hub is unavailable".into());
                            }
                            old = Some(row);
                        }
                        Ok(old.is_none())
                    },
                )?;
            }
            if let Some(row) = &old {
                check_payload(row, "local")?;
            }
            Ok::<_, String>(old)
        };
        let fallback_dedup =
            |route: &str, physical: String| hash(&json!([route, physical]).to_string());
        let prepare = |hub: &str, error: Option<&str>| {
            let target = self.resolve_send_target(hub, to, error, None)?;
            let from_id = self.admit_send(hub, &target, sender)?;
            Ok::<_, String>((target, from_id))
        };
        let local = if fallback_key.is_some() {
            self.state.db.read(|db| local_reservation(db, now_ms()))?
        } else {
            None
        };
        let direct_reservation = |db: &crate::core::database::Connection, now| {
            if requested_key.is_some() && self.slot(hub).is_ok_and(|slot| slot.auth_valid()) {
                reserved(db, hub, id.as_deref(), now)
            } else {
                Ok(None)
            }
        };
        let direct = if local.is_none() && requested_key.is_some() {
            self.state.db.read(|db| direct_reservation(db, now_ms()))?
        } else {
            None
        };
        // Reconciliation is a receipt lookup, never permission to reserve or publish.
        // Only the submitted route on this exact authority can prove the intent.
        const UNKNOWN: &str =
            "Send outcome unknown. Check Activity or edit the draft to send a new message.";
        let (mut reservation, prepared) = if mode == SendMode::ReconcileOnly {
            let slot = self.slot(hub)?;
            let row = direct
                .filter(|row| {
                    row["fallback_to"] == to
                        && row["dedup_id"] == dedup_id(slot, string(row, "to_listener_id"))
                        && row["fallback_public_id"].is_string()
                        && valid_raw_id(string(row, "signal_id"))
                })
                .ok_or(UNKNOWN)?;
            (row, None)
        } else if let Some(row) = local.or(direct) {
            (row, None)
        } else {
            let preparation = (|| {
                let (route, prepared, fallback_error) = match prepare(hub, None) {
                    Ok(prepared) => (hub, prepared, None),
                    Err(error)
                        if local_slot.is_some()
                            && legacy_code(&error) == Some(ErrorCode::HubUnavailable) =>
                    {
                        self.state
                            .db
                            .read(|db| guard_fallback(db, &error, now_ms()))?;
                        ("local", prepare("local", Some(&error))?, Some(error))
                    }
                    Err(error) => return Err(error),
                };
                // Host-name updates take the host-name lock before the database lock.
                let context = human
                    .zip(prepared.1.as_ref())
                    .map(|(_, from_id)| {
                        serde_json::to_string(&HumanSendContext::capture(
                            from_id.clone(),
                            &prepared.0,
                            self.host_name.current(),
                        ))
                    })
                    .transpose()
                    .map_err(|e| e.to_string())?;
                Ok((route, prepared, fallback_error, context))
            })();
            self.state.db.transaction(|c| {
                let now = now_ms();
                // Preparation can race publication or retirement. An existing
                // reservation owns the outcome, even if preparation failed.
                if let Some(old) = local_reservation(c, now)? {
                    return Ok((old, None));
                }
                if let Some(old) = direct_reservation(c, now)? {
                    return Ok((old, None));
                }
                let (hub, prepared, fallback_error, human_context) = preparation?;
                let slot = self.slot(hub)?;
                if slot.closed.load(Ordering::Acquire) {
                    return Err(STALE_HUB.into());
                }
                if let Some(error) = &fallback_error {
                    guard_fallback(c, error, now)?;
                }
                c.execute("DELETE FROM local_sent_idempotency WHERE expires_at_ms<=?", &[json!(now)])?;
                let canonical = string(&prepared.0, "listener_id");
                let origin = fallback_key.as_ref().filter(|_| fallback_error.is_some());
                let physical = dedup_id(slot, canonical);
                let dedup = match origin {
                    Some(route) => fallback_dedup(route, physical),
                    None => physical,
                };
                let id = format!("sig_{}", random_uuid_v4().replace('-', ""));
                let expires = now + 1_800_000;
                let route_key = origin.cloned().or_else(|| (hub == "local").then(|| format!("direct:{dedup}")));
                // Keep the submitted spelling and receipt address independently of
                // the fallback route key, for replay after target retirement.
                c.execute("INSERT INTO local_sent_idempotency(hub,dedup_id,request_hash,signal_id,to_listener_id,status,expires_at_iso,expires_at_ms,fallback_key,fallback_to,fallback_public_id,human_context) VALUES(?,?,?,?,?,'PENDING_PUBLISH',?,?,?,?,?,?)", &[json!(hub),json!(dedup),json!(request_hash),json!(id),json!(canonical),json!(iso(expires)),json!(expires),json!(route_key),json!(to),prepared.0["public_id"].clone(),json!(human_context)])?;
                let row = c.query("SELECT * FROM local_sent_idempotency WHERE hub=? AND dedup_id=?", &[json!(hub), json!(dedup)])?.pop().ok_or("Sent reservation missing")?;
                Ok((row, Some(prepared)))
            })?
        };
        let from_fallback = string(&reservation, "hub") != hub;
        let fallback_authority = local_slot.filter(|slot| {
            reservation["fallback_key"].is_null()
                || fallback_dedup(
                    string(&reservation, "fallback_key"),
                    dedup_id(slot, string(&reservation, "to_listener_id")),
                ) == reservation["dedup_id"]
        });
        let reserved_hub = string(&reservation, "hub");
        let reserved_target = string(&reservation, "to_listener_id");
        let same_target = reservation["fallback_to"] == to
            || reservation["fallback_public_id"] == to
            || id.as_deref() == Some(reserved_target);
        let authority_unavailable =
            prepared.is_none() && from_fallback && fallback_authority.is_none();
        let verified_alias = if prepared.is_none() && !same_target {
            // Validate a new spelling before any settlement, but do not require
            // the reserved recipient to still admit new publications.
            if authority_unavailable || id.is_some() {
                return Err("IDEMPOTENCY_KEY_CONFLICT: Different target".into());
            }
            Some(self.resolve_send_target(reserved_hub, to, None, Some(reserved_target))?)
        } else {
            None
        };
        if authority_unavailable && reservation["status"] == "PENDING_PUBLISH" {
            return Err("HUB_UNAVAILABLE: Local fallback publication is still pending".into());
        }
        let human_context = |slot: &crate::core::transport::HubClient,
                             row: &Value,
                             prepared: Option<(&Value, Option<&str>)>|
         -> Result<Option<HumanSendContext>, String> {
            let Some(caller) = human else { return Ok(None) };
            if let Some(context) = row["human_context"].as_str() {
                return serde_json::from_str(context)
                    .map(Some)
                    .map_err(|e| e.to_string());
            }
            // Reservations created by older daemons have no captured context.
            // Use current local identity and available metadata without requiring
            // target admission (or a directory RPC) to settle a proven send.
            let (target, from_id) = if let Some((target, Some(from_id))) = prepared {
                (target.clone(), from_id.to_owned())
            } else {
                let target = slot
                    .cached_directory()
                    .into_iter()
                    .find(|target| target["listener_id"] == row["to_listener_id"])
                    .unwrap_or(Value::Null);
                let from_id = crate::core::registration::local_node_id(
                    &self.state,
                    slot,
                    "human",
                    string(caller, "session_id"),
                )?;
                (target, from_id)
            };
            Ok(Some(HumanSendContext::capture(
                from_id,
                &target,
                self.host_name.current(),
            )))
        };
        let settle = |slot: &crate::core::transport::HubClient,
                      reservation: &Value,
                      signal_id: &str,
                      seq,
                      context: Option<&HumanSendContext>,
                      read_at: Option<u64>| {
            let hub = string(reservation, "hub");
            let canonical = string(reservation, "to_listener_id");
            self.state.db.transaction(|c| {
                store_sent_receipt(c, slot, reservation, signal_id, seq)?;
                let Some(context) = context else { return Ok(()) };
                // A stopped listener can still own the already persisted incoming echo.
                let local = c.query("SELECT hub_url,principal_id FROM local_listeners WHERE hub=?1 AND listener_id=?2 AND status='ACTIVE' UNION ALL SELECT hub_url,principal_id FROM local_signals WHERE hub=?1 AND signal_id=?3", &[json!(hub),json!(canonical),json!(signal_id)])?;
                if !local.iter().any(|row| slot.matches_endpoint(string(row,"hub_url")) && crate::core::auth::principal_matches(string(row,"principal_id"), &slot.identity)) {
                    let public_id = reservation["fallback_public_id"].as_str().unwrap_or(canonical);
                    c.execute("INSERT INTO local_outbound_activity(hub,hub_url,principal_id,signal_id,listener_id,target_public_id,target_user,target_harness,target_title,from_user,from_host_name,message,in_reply_to,created_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(hub,signal_id) DO NOTHING", &[json!(hub),json!(slot.endpoint()),slot.identity["principal_id"].clone(),json!(signal_id),json!(canonical),json!(public_id),json!(context.target_user),json!(context.target_harness),json!(context.target_title),slot.identity["owner_user"].clone(),json!(context.host_name),json!(message),reply_to.clone(),json!(iso(now_ms()))])?;
                }
                if let (Some(parent), Some(at)) = (reply_to.as_str(), read_at) {
                    settle_local_reply_parent(c, slot, &context.from_id, parent, canonical, at)?;
                }
                Ok(())
            })
        };
        const HISTORY_WARNING: &str = "Message sent; local sent history could not be refreshed";
        let mut maintenance_warning = None;
        // A pre-context committed reservation can prove the reply but cannot
        // reconstruct the original outbound Activity record.
        let legacy_parent = human.zip(reply_to.as_str()).filter(|_| {
            reservation["status"] == "wake_accepted" && reservation["human_context"].is_null()
        });
        if prepared.is_none() && reservation["status"] == "PENDING_PUBLISH" {
            let slot = self.slot(string(&reservation, "hub"))?;
            let signal_id = string(&reservation, "signal_id");
            if let Some(seq) = slot.sent_sequence(signal_id)? {
                // sent_receipt proves publication but carries no read timestamp.
                if human_context(slot, &reservation, None)
                    .and_then(|context| {
                        settle(
                            slot,
                            &reservation,
                            signal_id,
                            seq,
                            context.as_ref(),
                            Some(now_ms()),
                        )
                    })
                    .is_err()
                {
                    maintenance_warning = Some(HISTORY_WARNING);
                }
                reservation["seq"] = json!(seq);
                reservation["status"] = json!("wake_accepted");
            }
        }
        let hub = string(&reservation, "hub");
        let receipt = |public_id: &str, signal_id: &str, seq: u64, warning: Option<&str>| {
            let mut value = json!({
                "ok": true, "signal_id": self.scoped_signal(hub, signal_id), "seq": seq,
                "to": self.scoped(hub, public_id), "status": "wake_accepted", "held_reason": null,
                "expires_at": reservation["expires_at_iso"], "maintenance_warning": warning
            });
            if self.record_directory_reference(hub, public_id).is_err() {
                add_warning(
                    &mut value,
                    "maintenance_warning",
                    "Message sent; directory history could not be updated",
                );
            }
            SendReceipt {
                value,
                hub: hub.to_owned(),
                scoped_signal_id: format_signal_reference(hub, signal_id, true),
            }
        };
        let pending = reservation["status"] == "PENDING_PUBLISH";
        if mode == SendMode::ReconcileOnly {
            // sent_sequence can return None (including on older Hubs), or the
            // reservation may expire during that RPC. Neither permits a send.
            let slot = self.slot(hub)?;
            if reservation["status"] != "wake_accepted"
                || !slot.auth_valid()
                || slot.closed.load(Ordering::Acquire)
                || reservation["expires_at_ms"]
                    .as_u64()
                    .is_none_or(|expiry| expiry <= now_ms())
            {
                return Err(UNKNOWN.into());
            }
        }
        if !pending {
            let (signal_id, seq) = publication_receipt(&reservation, None)?;
            let slot = if authority_unavailable {
                if !reservation["fallback_public_id"].is_string() {
                    return Err("HUB_UNAVAILABLE: Original local receipt cannot be verified".into());
                }
                None
            } else {
                let slot = self.slot(hub)?;
                if !slot.auth_valid() {
                    return Err("UNAUTHORIZED: Hub requires authentication".into());
                }
                Some(slot)
            };
            let canonical = string(&reservation, "to_listener_id");
            let retained_target = if reservation["fallback_public_id"].is_null()
                && verified_alias.is_none()
                && !authority_unavailable
            {
                // Older reservations did not store the public address. Prefer
                // its retained spelling, but never reject a proven receipt over it.
                self.resolve_send_target(hub, to, None, Some(canonical))
                    .ok()
            } else {
                None
            };
            let public_id = reservation["fallback_public_id"]
                .as_str()
                .or_else(|| {
                    verified_alias
                        .as_ref()
                        .or(retained_target.as_ref())
                        .and_then(|row| row["public_id"].as_str())
                })
                .unwrap_or(canonical);
            if let Some(((caller, parent), slot)) = legacy_parent.zip(slot) {
                let settled = crate::core::registration::local_node_id(
                    &self.state,
                    slot,
                    "human",
                    string(caller, "session_id"),
                )
                .and_then(|node| {
                    self.state.db.transaction(|c| {
                        if slot.closed.load(Ordering::Acquire) {
                            return Err(STALE_HUB.into());
                        }
                        settle_local_reply_parent(c, slot, &node, parent, canonical, now_ms())
                    })
                });
                if settled.is_err() {
                    maintenance_warning = Some(HISTORY_WARNING);
                }
            }
            return Ok(receipt(public_id, &signal_id, seq, maintenance_warning));
        }
        let (target, from_id) = match prepared {
            Some(prepared) => prepared,
            None => {
                let target = match verified_alias {
                    Some(target) => target,
                    None => self.resolve_send_target(
                        hub,
                        to,
                        None,
                        Some(string(&reservation, "to_listener_id")),
                    )?,
                };
                let from_id = self.admit_send(hub, &target, sender)?;
                (target, from_id)
            }
        };
        let slot = self.slot(hub)?;
        let canonical = string(&target, "listener_id");
        let dedup = string(&reservation, "dedup_id");
        let endpoint = [
            string(&slot.identity, "principal_id"),
            host,
            harness,
            session,
        ]
        .join("|");
        let signal_id = string(&reservation, "signal_id");
        let context = human_context(slot, &reservation, Some((&target, from_id.as_deref())))?;
        let published = if let Some(context) = &context {
            // The Hub owns reply publication and source acknowledgment in one
            // transaction. Human sends without a source use the same publication path.
            slot.rpc("send_reply_from_human", &json!({"to":canonical,"message":message,"in_reply_to":reply_to,"in_reply_to_is_raw":true,"reply_signal_id":signal_id,"msg_id":dedup,"host_id":self.host_id,"host_name":context.host_name,"pruned_parent_receipt":true}))?
        } else {
            let host_name = self.host_name.current();
            let local_sender = match from_id.as_deref() {
                Some(id) => self.state.listener(hub, id)?,
                None => None,
            };
            let authoritative_title = if let Some(caller) = caller {
                self.state
                    .custom_title(string(caller, "harness"), string(caller, "session_id"))?
                    .or_else(|| {
                        local_sender
                            .as_ref()
                            .and_then(|s| s["title"].as_str())
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| string(caller, "title").to_owned())
            } else {
                String::new()
            };
            let signal = json!({"signal_id":signal_id,"to":canonical,"target_generation":target["binding_generation"],"sender_endpoint_key":endpoint,"from":{"principal_id":slot.identity["principal_id"],"user":slot.identity["owner_user"],"host_id":self.host_id,"host_name":host_name,"harness":caller.as_ref().map(|c|c["harness"].clone()),"listener_id":from_id.as_deref().map(|id| local_sender.as_ref().and_then(|s|s["public_id"].as_str()).filter(|s|!s.is_empty()).map(str::to_string).unwrap_or_else(|| crate::core::identity::public_listener_id(string(&slot.identity,"owner_user"),id))),"title":authoritative_title,"about":local_sender.as_ref().map(|s|s["about"].clone())},"message":message,"in_reply_to":reply_to});
            slot.rpc("js_publish",&json!({"subject":format!("cito.signal.{canonical}"),"data_b64":STANDARD.encode(serde_json::to_vec(&signal).map_err(|e|e.to_string())?),"opts":{"msgID":dedup}}))?
        };
        let (signal_id, seq) = publication_receipt(
            &published,
            context.is_none().then_some(&reservation["signal_id"]),
        )?;
        // Publication is committed. Local maintenance must not invite duplicate retries.
        if settle(
            slot,
            &reservation,
            &signal_id,
            seq,
            context.as_ref(),
            human_reply_read_time(&published).and_then(|at| u64::try_from(at).ok()),
        )
        .is_err()
        {
            maintenance_warning = Some(HISTORY_WARNING);
        }
        Ok(receipt(
            reservation["fallback_public_id"]
                .as_str()
                .unwrap_or_else(|| string(&target, "public_id")),
            &signal_id,
            seq,
            maintenance_warning,
        ))
    }
}
type InboxQualifiers<'a> = HashMap<&'a str, QualifierResolution>;

impl DaemonService {
    fn inbox(&self, hub: &str, args: &Value, caller: &Value) -> Result<Value, String> {
        let limit = args
            .get("limit")
            .map_or(Some(50), json_integer_u64)
            .filter(|&n| n <= 1000)
            .ok_or("INVALID_INPUT: limit must be 1..1000")?;
        let mut bindings = serde_json::Map::new();
        let mut addresses = HashMap::new();
        let mut warnings = Vec::new();
        for (name, slot) in &self.slots {
            if args["hub"].is_string() && name != hub {
                continue;
            }
            if !slot.auth_valid() {
                let message = "UNAUTHORIZED: Hub requires authentication";
                if args["hub"].is_string() {
                    return Err(message.into());
                }
                warnings.push(json!({"hub":name,"message":message}));
                continue;
            }
            let id = crate::core::registration::local_node_id(
                &self.state,
                slot,
                string(caller, "harness"),
                string(caller, "session_id"),
            )?;
            bindings.insert(name.clone(), json!(id));
            addresses.insert(
                name.as_str(),
                super::projection::address_peers(&self.state, slot),
            );
        }
        let mut qualifiers = HashMap::new();
        if let Some(ids) = args["ack_ids"].as_array().filter(|ids| !ids.is_empty()) {
            let (_, configs, _) = self.hub_projection_config();
            for raw in ids.iter().filter_map(Value::as_str) {
                let prefix = reference_qualifier(
                    raw.strip_prefix("batch/")
                        .or_else(|| raw.strip_prefix("signal/"))
                        .unwrap_or(raw),
                );
                if let Some(prefix) = prefix.filter(|prefix| !qualifiers.contains_key(prefix)) {
                    qualifiers.insert(prefix, self.reference_hub(prefix, &configs)?);
                }
            }
        }
        let bindings = Value::String(Value::Object(bindings).to_string());
        let channel = format!("{}:{}", self.host_id, string(caller, "harness"));
        let mut result = self.state.db.transaction(|db| {
            self.read_and_ack_inbox(
                db,
                args,
                &bindings,
                &channel,
                limit as usize,
                (&addresses, &qualifiers),
            )
        })?;
        // A HashMap iteration must not reorder diagnostics across identical inbox reads.
        warnings.sort_unstable_by(|a, b| string(a, "hub").cmp(string(b, "hub")));
        result["warnings"] = json!(warnings);
        Ok(result)
    }

    fn read_and_ack_inbox(
        &self,
        db: &crate::core::database::Connection,
        args: &Value,
        bindings: &Value,
        channel: &str,
        limit: usize,
        (addresses, qualifiers): (&HashMap<&str, Vec<Value>>, &InboxQualifiers<'_>),
    ) -> Result<Value, String> {
        let ack_all = args["ack_all"]
            .as_bool()
            .unwrap_or(args["ack_ids"].is_null());
        // Sort metadata only. Load payloads by primary key until the wire page is full.
        let bound = "SELECT s.hub,s.listener_id,s.signal_id,s.hub_url,s.principal_id,s.acknowledged_at_ms,l.hub_url AS target_hub_url,l.status AS target_status,l.principal_id AS target_principal_id FROM json_each(?1) b JOIN local_signals s ON s.hub=b.key AND s.listener_id=b.value JOIN local_listeners l ON l.hub=s.hub AND l.listener_id=s.listener_id";
        let unread = format!("{bound} WHERE s.acknowledged_at_ms IS NULL");
        let is_current = |row: &Value| {
            self.slots.get(string(row, "hub")).is_some_and(|slot| {
                slot.matches_endpoint(string(row, "target_hub_url"))
                    && crate::core::auth::principal_matches(
                        string(row, "target_principal_id"),
                        &slot.identity,
                    )
                    && super::super::state::joined_signal_is_current(row)
            })
        };
        let mut selected = std::collections::BTreeMap::<
            (String, String),
            std::collections::BTreeSet<String>,
        >::new();
        let mut select = |r: &Value| {
            selected
                .entry((string(r, "hub").into(), string(r, "listener_id").into()))
                .or_default()
                .insert(string(r, "signal_id").into());
        };
        // MCP embeds the JSON payload as a string. Count the escaped wire bytes;
        // reserve 1 MiB for the request ID and headroom for framing and metadata.
        struct TextBudget(usize);
        impl std::fmt::Write for TextBudget {
            fn write_str(&mut self, s: &str) -> std::fmt::Result {
                // The inner JSON serializer already escaped control characters.
                let escapes = s.bytes().filter(|b| matches!(b, b'"' | b'\\')).count();
                self.0 = self
                    .0
                    .checked_sub(s.len() + escapes)
                    .ok_or(std::fmt::Error)?;
                Ok(())
            }
        }
        use std::fmt::Write;
        let mut remaining = INBOX_SIGNAL_BYTES;
        let mut signals = Vec::new();
        db.query_while(&format!("{unread} ORDER BY s.created_at,s.hub,s.seq,s.signal_id"), std::slice::from_ref(bindings), |key| {
            if !is_current(&key) { return Ok(true); }
            let row = db.query("SELECT * FROM local_signals WHERE hub=? AND signal_id=?", &[key["hub"].clone(),key["signal_id"].clone()])?.pop().ok_or("STATE_ERROR: Inbox row missing")?;
            let hub = string(&row, "hub");
            let slot = self.slot(hub)?;
            let trust = super::super::state::effective_trust(string(&slot.config, "url"), row["remote_ingress"].as_i64(), slot.route_trust());
            let reference = self.scoped_signal(hub, string(&row, "signal_id"));
            let mut signal = json!({"hub":hub,"trust":trust.as_str(),"signal_id":reference,"seq":row["seq"],"from":{"user":row["from_user"],"host_name":row["from_host_name"],"harness":row["from_harness"],"listener_id":row["from_listener_id"],"title":row["from_title"],"about":row["from_about"]},"message":row["message"],"in_reply_to":row["in_reply_to"].as_str().map(|id|self.scoped_signal(hub,id)),"created_at":row["created_at"],"held_reason":row["held_reason"]});
            // Reserve the two outer quotes counted by single-row admission.
            // This also covers the comma between consecutive rows in a page.
            let reserve = if signals.is_empty() { SINGLE_ROW_RESERVE } else { 0 };
            let mut budget = TextBudget(remaining.saturating_sub(2) + reserve);
            if write!(budget, "{signal}").is_err() {
                if signals.is_empty() { return Err("INVALID_INPUT: Signal exceeds inbox transport limit".into()); }
                return Ok(false);
            }
            let address = json!(super::projection::sender_display_address(
                hub, &self.config.default_hub, row["from_listener_id"].as_str(),
                string(&row, "from_user"), string(&row, "from_harness"),
                addresses.get(hub).map(Vec::as_slice).unwrap_or_default(),
            ));
            if write!(budget, ",\"display_address\":{address}").is_ok() {
                remaining = budget.0.saturating_sub(reserve);
                signal["from"]["display_address"] = address;
                if let Some(route) = super::projection::sender_route(hub, row["from_listener_id"].as_str()) {
                    let address = json!(format!("{hub}:{route}"));
                    if write!(budget, ",\"reply_address\":{address}").is_ok() {
                        remaining = budget.0.saturating_sub(reserve);
                        signal["from"]["reply_address"] = address;
                    }
                }
            } else if signals.is_empty() {
                // A legacy base row can spend the reserve itself. Omit the
                // optional address rather than charging a second reserve.
                remaining = 0;
            } else {
                return Ok(false);
            }
            if ack_all { select(&key); }
            signals.push(signal);
            Ok(remaining > 0 && signals.len() < limit)
        })?;
        for raw in args["ack_ids"].as_array().into_iter().flatten() {
            let raw = raw
                .as_str()
                .ok_or("INVALID_INPUT: Ack ID must be a string")?;
            let explicit = args["hub"].as_str();
            let selector = InboxAckSelector::parse(raw, |name| qualifiers.get(name).is_some_and(QualifierResolution::recognized))
                .ok_or("INVALID_INPUT: Ack ID must contain 1..128 UTF-8 bytes after removing the Hub prefix")?;
            let (scoped_hub, id, columns, unread_only): (_, _, &[_], _) = match selector {
                InboxAckSelector::Signal { hub, id } => {
                    (hub, id, &["signal_id"], " AND s.acknowledged_at_ms IS NULL")
                }
                InboxAckSelector::Batch { hub, id } => (
                    Some(hub),
                    id,
                    &["batch_id"],
                    " AND s.acknowledged_at_ms IS NULL",
                ),
                // Acknowledged rows still count for legacy ambiguity checks.
                InboxAckSelector::LegacyBatchOrSignal { hub, id } => {
                    (hub, id, &["batch_id", "signal_id"], "")
                }
            };
            let scoped_hub = match scoped_hub {
                Some(name) => match qualifiers.get(name) {
                    Some(QualifierResolution::StaleHistorical) => {
                        return Err("INVALID_INPUT: Ack hub outside inbox".into())
                    }
                    Some(QualifierResolution::Resolved(target)) => Some(target.as_str()),
                    Some(QualifierResolution::Unknown) | None => Some(name),
                },
                None => None,
            };
            if scoped_hub
                .zip(explicit)
                .is_some_and(|(prefix, hub)| prefix != hub)
            {
                return Err("INVALID_INPUT: Ack hub outside inbox".into());
            }
            let params = [bindings.clone(), json!(scoped_hub.or(explicit)), json!(id)];
            let mut matched_hub = None;
            let mut namespaces = 0;
            for column in columns {
                let mut found = false;
                db.query_while(
                    &format!(
                        "{bound} WHERE (?2 IS NULL OR s.hub=?2) AND s.{column}=?3{unread_only}"
                    ),
                    &params,
                    |row| {
                        if is_current(&row) {
                            found = true;
                            if matched_hub.get_or_insert_with(|| row["hub"].clone()) != &row["hub"]
                            {
                                return Err(
                                    "INVALID_INPUT: Ambiguous ack ID; use hub prefix".into()
                                );
                            }
                            if row["acknowledged_at_ms"].is_null() {
                                select(&row);
                            }
                        }
                        Ok(true)
                    },
                )?;
                namespaces += usize::from(found);
            }
            if namespaces > 1 {
                return Err("INVALID_INPUT: Ambiguous batch_ ack ID; use signal/<hub>:<id> or batch/<hub>:<id>".into());
            }
        }
        let at = json!(now_ms());
        let mut count = 0;
        for ((hub, node), ids) in selected {
            count += ids.len();
            let keys = json!(json!(ids).to_string());
            let args = [json!(hub), json!(node), keys, at.clone(), json!(channel)];
            db.execute("UPDATE local_signals SET acknowledged_at_ms=?4,state=CASE WHEN state='RECEIVED' THEN 'STORED_PASSIVE' ELSE state END WHERE hub=?1 AND listener_id=?2 AND signal_id IN (SELECT value FROM json_each(?3))", &args[..4])?;
            db.execute("INSERT OR REPLACE INTO pending_hub_acks(hub,node_id,signal_id,channel_id,acked_at_ms,hub_url,principal_id) SELECT hub,listener_id,signal_id,?5,?4,hub_url,principal_id FROM local_signals WHERE hub=?1 AND listener_id=?2 AND signal_id IN (SELECT value FROM json_each(?3))", &args)?;
            super::super::state::reconcile_wake_retry(db, &hub, &node)?;
        }
        Ok(
            json!({"ok":true,"signals":signals,"acknowledged_count":count,"replay_gap_detected":false,"replay_gap_range":null}),
        )
    }
    pub(super) fn flush_acks(&mut self) {
        for (hub, slot) in &self.access.slots {
            if !slot.can_schedule_rpc() {
                continue;
            }
            let key = json!([hub, slot.endpoint(), slot.identity["principal_id"]]).to_string();
            if self.ack_backoff.lock().is_ok_and(|retries| {
                retries
                    .get(&key)
                    .is_some_and(|(at, _)| *at > Instant::now())
            }) {
                continue;
            }
            let worker_key = (hub.clone(), HubWorker::Acks);
            if self
                .workers
                .get(&worker_key)
                .is_some_and(|w| !w.is_finished())
            {
                continue;
            }
            const PENDING: &str =
                "FROM pending_hub_acks WHERE hub=? AND hub_url=? AND principal_id IN (?,?)";
            let authority = [
                json!(hub),
                json!(slot.binding_url()),
                slot.identity["principal_id"].clone(),
                slot.identity["legacy_principal_id"].clone(),
            ];
            if !self
                .state
                .db
                .query(&format!("SELECT 1 {PENDING} LIMIT 1"), &authority)
                .is_ok_and(|rows| !rows.is_empty())
            {
                continue;
            }
            let slot = slot.clone();
            let db = self.state.db.clone();
            let backoff = self.ack_backoff.clone();
            let flush = move || {
                // Filter by authority before paging; retired profiles must not
                // starve the current one, even when their rows sort first.
                let Ok(rows) = db.read(|c| {
                    let mut authority = authority;
                    authority[1] = json!(slot.binding_url());
                    c.query(
                        &format!("SELECT * {PENDING} ORDER BY acked_at_ms LIMIT 256"),
                        &authority,
                    )
                }) else {
                    return;
                };
                let mut failed = false;
                for row in rows {
                    match slot.rpc("signal_ack", &json!({"node_id":row["node_id"],"signal_ids":[row["signal_id"]],"channel_id":row["channel_id"]})) {
                        Ok(_) => {},
                        // This targeted 403 means the deleted registration cannot
                        // accept its ACK. Unrelated auth failures remain retryable.
                        Err(e) if {
                            let (code, detail) = coded_error(&e);
                            ErrorCode::from_wire(code) == Some(ErrorCode::Forbidden)
                                && detail == " target registration not found"
                        } => {},
                        Err(_) => { failed = true; break; }
                    }
                    // Reload may have synchronized the spelling while the ACK was in flight.
                    let _ = db.transaction(|c| c.execute("DELETE FROM pending_hub_acks WHERE hub=? AND node_id=? AND signal_id=? AND hub_url=? AND principal_id=? AND acked_at_ms=? AND channel_id=?", &[row["hub"].clone(),row["node_id"].clone(),row["signal_id"].clone(),json!(slot.binding_url()),row["principal_id"].clone(),row["acked_at_ms"].clone(),row["channel_id"].clone()]));
                }
                if let Ok(mut retries) = backoff.lock() {
                    if slot.closed.load(Ordering::Acquire) {
                        return;
                    }
                    if failed {
                        let retry = retries.entry(key).or_insert_with(|| {
                            (Instant::now(), crate::support::RetryBackoff::default())
                        });
                        retry.0 = Instant::now() + retry.1.failed();
                    } else {
                        retries.remove(&key);
                    }
                }
            };
            self.workers.insert(worker_key, thread::spawn(flush));
        }
    }
}
