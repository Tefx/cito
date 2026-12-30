use super::{
    action::{add_warning, legacy_code, requires_auth_retry, STALE_HUB},
    projection::directory_identity,
    shutdown_requested, DaemonLifecycle, DaemonService, HubAccess, HubWorker,
};
use crate::core::primitives::split_scoped_id;
use crate::core::{
    http_boundary::{coded_error, ErrorCode},
    hub::configured_auth_mode,
    identity::{
        format_signal_reference, hash, iso, listener_id, normalize_slug, sanitize_message,
        signal_reference, string, valid_raw_id, InboxAckSelector,
    },
    presentation::hub_auth_copy,
    registration::{distinct_label, is_generic_session_label},
    state::{DetachTarget, INBOX_SIGNAL_BYTES, SINGLE_ROW_RESERVE},
};
use crate::support::{now_ms, random_uuid_v4};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};
use ureq::serde::{Deserialize, Serialize};

use crate::core::mcp_protocol::{
    about_snippet, directory_hub_constraint, directory_legacy_alias, directory_tokens,
    enabled_hub, json_integer_u64, rank_text, validate_tool_input, DirectoryToken, MatchTier,
    NodeAddress,
};

mod directory;
mod inbox;
mod manage;
mod send;
mod sessions;
pub(super) use directory::DirectoryFlights;
pub(super) use inbox::AckRetry;
use send::implicit_send;
pub(super) use sessions::{default_session_title, validate_agent_session};

#[derive(Debug, Deserialize, Serialize)]
#[serde(crate = "ureq::serde")]
pub(super) struct CallerCandidate {
    session_id: String,
    title: Option<String>,
    updated_at: Option<u64>,
}

#[derive(Debug)]
pub(super) enum ToolError {
    Legacy(String),
    AmbiguousCaller {
        message: String,
        candidates: Vec<CallerCandidate>,
    },
}

impl From<String> for ToolError {
    fn from(error: String) -> Self {
        Self::Legacy(error)
    }
}

impl From<&str> for ToolError {
    fn from(error: &str) -> Self {
        Self::Legacy(error.into())
    }
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Legacy(error) => f.write_str(error),
            Self::AmbiguousCaller { message, .. } => write!(f, "AMBIGUOUS_CALLER: {message}"),
        }
    }
}

// MCP embeds inner JSON in a text string. Count both levels of escaping
// without constructing a second copy of an oversized row.
struct TextBudget(usize);
impl std::fmt::Write for TextBudget {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let escapes = s.bytes().filter(|b| matches!(b, b'"' | b'\\')).count();
        self.0 = self
            .0
            .checked_sub(s.len() + escapes)
            .ok_or(std::fmt::Error)?;
        Ok(())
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
    Manage(manage::Call),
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
            .map_err(|error| error.to_string())
    }

    fn execute_with_retry_hint(&self, snapshot: &HubAccess) -> Result<(Value, bool), ToolError> {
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
                        return Err(error.into());
                    }
                    if result["outcomes"].is_array() {
                        let sessions = if errors.len() == 1 {
                            "session"
                        } else {
                            "sessions"
                        };
                        let summary = if result["warning"].is_null() {
                            "Stopped on this host. "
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
            Self::McpFind(args) => return Ok(snapshot.find_listeners(args, None, |_| Ok(()))?),
            Self::Manage(call) => call.execute(snapshot),
            Self::Find { candidate_hubs, .. } if candidate_hubs.is_empty() => Ok(
                json!({"ok":true,"shown_count":0,"listeners":[],"warnings":[],"matched_count":0,"online_count":0}),
            ),
            Self::Find {
                args,
                harness,
                mine,
                ..
            } => {
                return Ok(snapshot.find_listeners(
                    args,
                    Some((harness.as_deref(), *mine)),
                    |_| Ok(()),
                )?)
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
            } => {
                return snapshot
                    .send_from_mcp(hub, args, caller.as_ref(), meta)
                    .map(|value| (value, false))
            }
            Self::Rename { caller, title } => snapshot.rename_session(
                string(caller, "harness"),
                string(caller, "session_id"),
                title,
            ),
            Self::HubControl { hub, action } => snapshot.execute_hub_control(hub, action),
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
            Ok(value) if value.get("settlement").is_some() && value["committed"] != true => {
                Ok(value)
            }
            // A structured rejection has no commit to preserve on authority change.
            Ok(value) if matches!(self, Self::RegistrationEdit { .. }) && value["ok"] == false => {
                Ok(value)
            }
            Ok(_) if matches!(self, Self::Manage(manage::Call::Inventory { .. })) => {
                Err(reason.to_owned())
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
        s.lifecycle == DaemonLifecycle::Running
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
            Self::Manage(call) => call.targets(name),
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
                split_scoped_id(string(args, "to")).map_or(hub.as_str(), |(prefix, _)| prefix)
                    == name
            }
            Self::Unlisten { hubs, .. } => hubs.iter().any(|hub| hub == name),
        }
    }
}

pub(super) fn dispatch_validated_tool<S: std::borrow::BorrowMut<DaemonService>>(
    service: &Mutex<S>,
    name: &str,
    args: &Value,
    meta: &Value,
) -> Result<Value, ToolError> {
    if string(meta, "expected_harness").trim() == "human" {
        return Err("FORBIDDEN: Agent tools cannot change Human device or inbox state".into());
    }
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
            if s.lifecycle != DaemonLifecycle::Running || shutdown_requested() {
                return Err("Shutting down".into());
            }
            if name == "cito_status" {
                s.reload_current()?;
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
        if s.lifecycle != DaemonLifecycle::Running || shutdown_requested() {
            return Err("Shutting down".into());
        }
        let work = s.prepare_tool(name, args, meta, caller)?;
        if let ToolCall::Ready(value) = work {
            return Ok(value);
        }
        (s.access.clone(), work)
    };
    run_captured_tool(service, access, &work).map_err(|failure| {
        let ToolError::Legacy(error) = &failure else {
            return failure;
        };
        if name != "cito_send" {
            return failure;
        }
        let (code, detail) = coded_error(error);
        // An address not found in discovery is not necessarily a retired agent.
        if detail.trim() == "Target listener does not exist" {
            return failure;
        }
        let copy = crate::core::mcp_protocol::send_error_message(code, detail.trim());
        if copy == detail.trim() {
            failure
        } else {
            format!("{code}: {copy}").into()
        }
    })
}

pub(super) fn run_captured<S: std::borrow::BorrowMut<DaemonService>>(
    service: &Mutex<S>,
    access: HubAccess,
    work: &ToolCall,
) -> Result<Value, String> {
    run_captured_tool(service, access, work).map_err(|error| error.to_string())
}

fn run_captured_tool<S: std::borrow::BorrowMut<DaemonService>>(
    service: &Mutex<S>,
    mut access: HubAccess,
    work: &ToolCall,
) -> Result<Value, ToolError> {
    if let ToolCall::McpFind(args) = work {
        if args["hub"].is_null() && access.slots.len() > 1 {
            // Validate each observation before deduplication, ranking and the
            // global limit, so a stale primary cannot hide a healthy route.
            return access
                .find_listeners(args, None, |snapshots| {
                    let mut guard = service.lock().map_err(|_| "Daemon lock poisoned")?;
                    let s = (*guard).borrow_mut();
                    if s.lifecycle != DaemonLifecycle::Running || shutdown_requested() {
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
                .map(|(value, _)| value)
                .map_err(Into::into);
        }
    }
    if let ToolCall::RegistrationEdit {
        action,
        hubs,
        ui_generation,
        expected_profile,
    } = work
    {
        let removal = if action["op"] == "setup_remove_app" {
            let id = action["harness"]
                .as_str()
                .ok_or("INVALID_INPUT: harness required")?;
            let plugin = access
                .plugins
                .find_by_id(id)
                .ok_or("UNSUPPORTED_HARNESS: Unknown harness")?;
            let removed = crate::setup::remove_plugin_setup(
                plugin,
                &access.config.state_dir,
                &access.config.config_path,
                &access.config.home_dir,
            );
            (*service.lock().map_err(|_| "Daemon lock poisoned")?)
                .borrow_mut()
                .invalidate_setup(id);
            removed?
        } else {
            Vec::new()
        };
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
        let result = drain.execute(&access).map(|mut value| {
            for action in removal.iter().filter(|action| action.status == "warning") {
                add_warning(
                    &mut value,
                    "warning",
                    &format!("{}: {}", action.target, action.detail),
                );
            }
            value
        });
        if result.as_ref().is_ok_and(|value| value["ok"] == false) {
            return result.map_err(Into::into);
        }
        let mut guard = match service.lock() {
            Ok(guard) => guard,
            Err(_) => {
                return work
                    .degraded(result, "Daemon lock poisoned during settlement")
                    .map_err(Into::into)
            }
        };
        let value = result?;
        let s = (*guard).borrow_mut();
        if !work.revalidate(s, &access, None) {
            return work.degraded(Ok(value), STALE_HUB).map_err(Into::into);
        }
        let mut value = value;
        let projection = (|| {
            if action["op"] == "set_auto_listen" && action["enabled"] == true {
                s.auto_listen()?;
            }
            if action["op"] == "setup_disconnect_all" {
                Ok(())
            } else {
                s.reload_current()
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
                .map_err(Into::into)
        } else {
            work.execute_with_retry_hint(&access)
        };
        let (mut result, retry_find_auth) = match execution {
            Ok((value, retry)) => (Ok(value), retry),
            Err(error) => (Err(error), false),
        };
        let degraded = |result: Result<Value, ToolError>, reason| match result {
            Err(error @ ToolError::AmbiguousCaller { .. }) => Err(error),
            other => work
                .degraded(other.map_err(|error| error.to_string()), reason)
                .map_err(Into::into),
        };
        let mut guard = match service.lock() {
            Ok(guard) => guard,
            Err(_) => return degraded(result, "Daemon lock poisoned during settlement"),
        };
        let s = (*guard).borrow_mut();
        let stale = |result| degraded(result, STALE_HUB);
        if !work.revalidate(s, &access, result.as_mut().ok()) {
            return stale(result);
        }
        let retry_send_auth = matches!(work, ToolCall::Send { .. } | ToolCall::McpSend { .. })
            && matches!(&result, Err(ToolError::Legacy(error)) if requires_auth_retry(error));
        if !retried && (retry_send_auth || retry_find_auth) {
            retried = true;
            s.reload_current()?;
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

fn listener_matches_caller_endpoint(row: &Value, caller: &Value) -> bool {
    if let (Some(bound), Some(endpoint)) = (
        crate::core::registration::endpoint_pid(row),
        crate::core::registration::endpoint_pid(caller),
    ) {
        if bound != endpoint {
            return false;
        }
    }
    let bound = &row["process_identity"];
    let endpoint = &caller["process_identity"];
    bound.is_null()
        || endpoint.is_null()
        || if let Some(encoded) = bound.as_str() {
            serde_json::from_str::<Value>(encoded).is_ok_and(|identity| identity == *endpoint)
        } else {
            bound == endpoint
        }
}

impl DaemonService {
    pub fn tool(&mut self, name: &str, args: &Value, meta: &Value) -> Result<Value, String> {
        if (name != "cito_find" && args["harness"] == "human")
            || string(meta, "expected_harness").trim() == "human"
        {
            return Err("FORBIDDEN: Agent tools cannot change Human device or inbox state".into());
        }
        validate_tool_input(name, args)?;
        dispatch_validated_tool(&Mutex::new(self), name, args, meta)
            .map_err(|error| error.to_string())
    }

    fn prepare_tool(
        &mut self,
        name: &str,
        args: &Value,
        meta: &Value,
        caller: Option<Value>,
    ) -> Result<ToolCall, String> {
        self.reload_current()?;
        let hub = args["hub"]
            .as_str()
            .unwrap_or(&self.config.default_hub)
            .to_string();
        if crate::core::mcp_protocol::is_management_tool(name) {
            return manage::Call::prepare(self, name, args, caller, hub).map(ToolCall::Manage);
        }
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
                let retained = crate::core::registration::local_node(
                    &self.state,
                    self.slot(&hub)?,
                    string(&caller, "harness"),
                    string(&caller, "session_id"),
                )?;
                let pid_bound = self
                    .plugins
                    .find_by_id(string(&caller, "harness"))
                    .is_none_or(|plugin| plugin.pid_bound);
                let row = retained.as_ref().filter(|row| {
                    row["status"] == "ACTIVE"
                        && (!pid_bound || listener_matches_caller_endpoint(row, &caller))
                });
                let unread = if let Some(row) = &retained {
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
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
#[test]
fn daemon_mcp_alias_precedence_stays_within_visible_and_owned_targets() -> Result<(), String> {
    use crate::core::{hub::TestDirectory, identity::public_listener_id};
    use crate::plugins::{LoadedPlugins, NativeConfig};

    struct Service(DaemonService);
    impl Drop for Service {
        fn drop(&mut self) {
            self.0.shutdown();
        }
    }
    let dir = TestDirectory(std::env::temp_dir().join(format!("cito-alias-{}", random_uuid_v4())));
    let config = NativeConfig {
        state_dir: dir.join("state"),
        config_path: dir.join("config.json"),
        home_dir: dir.join("home"),
        daemon_port: 0,
        user: "alice".into(),
        default_hub: "local".into(),
    };
    std::fs::create_dir_all(&config.home_dir).map_err(|e| e.to_string())?;
    std::fs::write(&config.config_path, "{}").map_err(|e| e.to_string())?;
    let mut service = Service(DaemonService::open(
        &config,
        &LoadedPlugins {
            plugins: vec![],
            rejected_ids: Default::default(),
        },
    )?);
    let caller = json!({"harness":"agent","session_id":"requester","title":"Requester","cwd":""});
    service
        .0
        .access
        .listen("local", &json!({"about":"Alias regression"}), &caller)?;
    let principal = crate::core::identity::principal("alice");
    for (prefix, short_owned) in [("abcdefabcdef", true), ("bcadefabcdef", false)] {
        let short = format!("c_{prefix}");
        let long = format!("c_{prefix}1234");
        let alias = format!("alice/agent#{prefix}");
        let (owner, expected) = if short_owned {
            ("none#alice", &short)
        } else {
            ("oidc:https://id.example.com|bob", &long)
        };
        // Non-OIDC local snapshots can include foreign private rows. The two
        // Find, Send and Manage must still apply their own boundaries.
        for (id, session, pid, scope) in [
            (&short, "Legacy", owner, "self"),
            (&long, "Current", "none#alice", "workspace"),
        ] {
            service.0.local.rpc("kv_create", &json!({"key":id,"data":{
                "listener_id":id,"public_id":public_listener_id("alice", id),"principal_id":pid,"owner_user":"alice",
                "harness":"agent","session_id":session,"title":session,"scope":scope,"binding_generation":1,
                "channels":{"desk:agent":{"host_id":"desk","owner_token":"owner","state":"ACTIVE","listen_mode":"manual"}}
            }}), Some(&principal))?;
        }
        let mut call = |name, args: Value| {
            validate_tool_input(name, &args)?;
            service
                .0
                .prepare_tool(name, &args, &json!({}), Some(caller.clone()))?
                .execute(&service.0.access)
        };
        let found = call("cito_find", json!({"query":alias}))?;
        assert_eq!(found["listeners"].as_array().unwrap().len(), 1, "{found}");
        assert_eq!(found["listeners"][0]["listener_id"], expected.as_str());
        let sent = call("cito_send", json!({"to":alias,"message":"Review"}))?;
        assert_eq!(sent["to"], public_listener_id("alice", expected));
        let renamed = call(
            "cito_manage_node",
            json!({"target":alias,"action":"rename","title":"Renamed"}),
        )?;
        assert_eq!(renamed["committed"], true, "{renamed}");
        if short_owned {
            let prefix = "alice/agent#abcdefabcde";
            assert!(call("cito_send", json!({"to":prefix,"message":"Review"}))
                .unwrap_err()
                .contains("Ambiguous target"));
            assert!(call(
                "cito_manage_node",
                json!({"target":prefix,"action":"rename","title":"Ambiguous"})
            )
            .unwrap_err()
            .contains("Ambiguous target"));
        } else {
            let hidden = call("cito_find", json!({"query":short}))?;
            assert_eq!(hidden["listeners"], json!([]), "{hidden}");
        }
        for (id, original) in [(&short, "Legacy"), (&long, "Current")] {
            let row = service.0.local.rpc("kv_get", &json!({"key":id}), Some(&principal))?;
            let record: Value =
                serde_json::from_slice(&STANDARD.decode(string(&row, "value_b64")).unwrap())
                    .unwrap();
            assert_eq!(record["title"], if id == expected { "Renamed" } else { original });
        }
    }
    Ok(())
}

// Read only a candidate qualifier here; the reference parsers remain the
// authority for namespace, legacy ambiguity and raw ID validation.
fn reference_qualifier(reference: &str) -> Option<&str> {
    let (name, _) = split_scoped_id(reference)?;
    crate::core::primitives::valid_saved_hub_name(name).then_some(name)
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
