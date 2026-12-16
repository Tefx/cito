use super::{
    channels::{channel_action_kind, dispatch_channel_action},
    companion_projection::correlate_receipt,
    host_hub::{
        admit_hub_invite, admit_invite_review, host_hub_server_config, prepare_host_hub_server,
        validate_hub_endpoints,
    },
    mcp::{run_captured, Detaches, SendMode, ToolCall},
    request_shutdown, same_profile_authority, shutdown_requested, wake_daemon, ConfigSnapshot,
    DaemonService, HubWorker, SHUTDOWN_REQUESTED,
};
use crate::core::mcp_protocol::{self, validate_tool_input};
use crate::core::{
    config::{
        apply_host_hub_patch, available_hub_name, configured_hub_url, hub_enabled,
        ordered_hub_names, repair_default_hub, resolve_hub_trust, same_effective_hub_config,
        same_effective_hub_config_ignoring_trust, HubNameUse,
    },
    database::Connection,
    http_boundary::{coded_error, ErrorCode},
    identity::{listener_id, resolve_explicit_hub_name, string},
};
use crate::plugins::{
    apply_hub_url_override, canonical_hub_endpoint, now_ms, same_canonical_hub_endpoint,
};
use crate::setup::{apply_plugin_setup, ensure_single_plugin_staged, set_launch_at_login};
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const HUB_TABLES: &[&str] = &[
    "local_signals",
    "local_outbound_activity",
    "local_listeners",
    "pending_hub_acks",
    "pending_hub_detaches",
    "local_sent_idempotency",
    "wake_retries",
];

#[cfg_attr(test, derive(Default))]
pub(super) struct InteractiveLogin {
    pub(super) cancelled: crate::core::login::Cancellation,
    profile: Value,
    published: Mutex<bool>,
}

mod transport;
pub(super) use transport::{handle_http, respond};

fn action_error_code(error: &str) -> Option<ErrorCode> {
    // Action APIs still carry legacy diagnostics. Decode once at classification sites.
    ErrorCode::from_wire(error).or_else(|| {
        let (code, detail) = coded_error(error);
        if detail == error {
            None
        } else {
            ErrorCode::from_wire(code)
        }
    })
}

pub(super) struct LoginRequest {
    received_at: Instant,
    profile: Value,
}

impl LoginRequest {
    pub(super) fn capture(path: &Path, hub: &str) -> Result<Self, String> {
        Ok(Self {
            received_at: Instant::now(),
            profile: login_profile(path, hub)?,
        })
    }
}

fn login_profile(path: &Path, hub: &str) -> Result<Value, String> {
    let (default, mut hubs, _) = ConfigSnapshot::read(path)?.normalized()?;
    let default = std::env::var("CITO_HUB")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .unwrap_or(default);
    let mut profile = hubs.remove(hub).ok_or("NOT_FOUND: Unknown hub")?;
    apply_hub_url_override(hub, &default, &mut profile)?;
    Ok(profile)
}

fn edited_hub(action: &Value) -> Option<String> {
    if action["edit"] != true {
        return None;
    }
    action["original_name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| resolve_explicit_hub_name(string(action, "name")))
}

fn preview_hub_invite(
    action: &Value,
    raw: &Value,
    remote_default: bool,
    state_dir: &Path,
) -> Result<Value, String> {
    let text = string(action, "invite").trim();
    let mut preview = if text.starts_with('{')
        || text
            .strip_prefix("cito")
            .is_some_and(|s| s.starts_with(char::is_whitespace))
    {
        let invite = admit_invite_review(action, raw)?;
        let mut preview = invite.summary(raw);
        let has_token = |profile: &Value| {
            profile["token"]
                .as_str()
                .is_some_and(crate::core::config::valid_hub_token)
        };
        preview["review"] = json!({
            "revision": invite.review_revision(raw, state_dir),
            "rejoin": invite.base.is_some(),
            "enabled": hub_enabled(&invite.draft),
            "has_saved_token": invite.base.is_some_and(has_token),
            "has_invite_token": has_token(&invite.patch),
        });
        for key in ["url", "user", "issuer", "clientId"] {
            if let Some(value) = invite.draft.get(key).filter(|value| !value.is_null()) {
                if !value.is_string() {
                    return Err(format!("INVALID_INPUT: Hub {key} must be a string"));
                }
                preview[key] = value.clone();
            }
        }
        preview["endpoint"] = json!(canonical_hub_endpoint(string(&invite.draft, "url"))?);
        preview["name"] = json!(invite.target);
        preview["redirect_port"] = invite.draft["redirectPort"].clone();
        preview["set_default"] = json!(!remote_default && invite.patch["set_default"] == true);
        preview
    } else {
        // Live URL typing and rename hints are not submitted joins.
        match canonical_hub_endpoint(text) {
            Ok(endpoint) => {
                let editing = action["original_name"].as_str().filter(|s| !s.is_empty());
                let name = available_hub_name(
                    None,
                    raw["hubs"].as_object(),
                    &json!(text),
                    editing.map_or(HubNameUse::Automatic, HubNameUse::Rename),
                );
                if endpoint == "local://" {
                    json!({"url":endpoint,"endpoint":endpoint,"resolved_name":name,"trust":"trusted","auth_mode":"none"})
                } else {
                    let trust = resolve_hub_trust(raw["hubs"].get(&name), &endpoint, None)?;
                    json!({"url":text,"endpoint":endpoint,"resolved_name":name,"trust":trust.as_str(),"auth_mode":"auto"})
                }
            }
            Err(_) => json!({"url":text,"endpoint":""}),
        }
    };
    preview["has_enabled_remote_default"] = json!(remote_default);
    Ok(preview)
}

fn rename_hub_token(from: &Path, to: &Path, case_only: bool) -> Result<(), String> {
    if !case_only {
        return fs::rename(from, to).map_err(|e| e.to_string());
    }
    // On a case-insensitive filesystem both names may resolve to the same entry.
    // Move through a distinct name so the final directory entry has the new spelling.
    let temporary = from.with_extension(format!("{}.tmp", crate::plugins::try_random_hex(16)?));
    fs::rename(from, &temporary).map_err(|e| e.to_string())?;
    if let Err(error) = fs::rename(&temporary, to) {
        fs::rename(&temporary, from).map_err(|recovery| {
            format!(
                "{error}; credential remains at {}: {recovery}",
                temporary.display()
            )
        })?;
        return Err(error.to_string());
    }
    Ok(())
}

fn configured_hubs(snapshot: &ConfigSnapshot) -> Result<Map<String, Value>, String> {
    snapshot.normalized().map(|(_, hubs, _)| hubs)
}

fn check_last_enabled_hub(raw: &Value, replaced: &str) -> Result<(), String> {
    let (_, hubs, _) = crate::plugins::try_normalize_existing_config(Some(&raw.to_string()))?;
    // Match CLI setup: reject a transition to zero, not a legacy pre-image
    // that already has no enabled Hub. Count the same implicit Hub as readers.
    if hubs.get(replaced).is_some_and(hub_enabled)
        && !hubs
            .iter()
            .any(|(name, hub)| name != replaced && hub_enabled(hub))
    {
        return Err("INVALID_INPUT: At least one Hub must remain enabled".into());
    }
    Ok(())
}

fn set_profile_enabled(
    raw: &mut Value,
    name: &str,
    enabled: bool,
    address: Option<std::net::SocketAddr>,
) -> Result<(), String> {
    let hub = raw["hubs"][name]
        .as_object_mut()
        .ok_or("INVALID_INPUT: Hub must be an object")?;
    hub.insert("enabled".into(), json!(enabled));
    hub.remove("disabled");
    validate_hub_endpoints(raw, address, Some(name))?;
    repair_default_hub(raw);
    Ok(())
}

fn action_hub(action: &Value) -> Result<&str, String> {
    action["hub"]
        .as_str()
        .filter(|hub| !hub.trim().is_empty())
        .ok_or_else(|| "INVALID_INPUT: hub must be a non-empty string".into())
}

pub(super) fn interactive_login(action: &Value) -> bool {
    action["op"] == "hub_action"
        && matches!(action["action"].as_str(), Some("login" | "switch_account"))
}

/// Authoritative success survives failures rebuilding a secondary local view.
fn committed_projection(mut result: Value, projection: Result<(), String>) -> Value {
    if result["ok"] != false {
        result["ok"] = json!(true);
        result["committed"] = json!(true);
        if let Err(error) = projection {
            let warning = format!("Saved successfully; local refresh failed: {error}");
            result["warning"] = json!(match result["warning"].as_str() {
                Some(previous) => format!("{previous}; {warning}"),
                None => warning,
            });
        }
    }
    result
}

pub(super) fn check_setup_actions(actions: Vec<crate::setup::SetupAction>) -> Result<(), String> {
    if let Some(action) = actions.into_iter().find(|a| a.status == "conflict") {
        return Err(format!(
            "SETUP_CONFLICT: {}: {}",
            action.path, action.detail
        ));
    }
    Ok(())
}

fn refreshes_setup(action: &Value) -> bool {
    matches!(
        string(action, "op"),
        "setup_apply" | "setup_remove_app" | "setup_disconnect_all"
    )
}

/// Wait without holding the service lock. The returned guard pins the inspected
/// generation while the caller selects discovery providers or publishes a receipt.
fn settle_setup<'a, S: std::borrow::BorrowMut<DaemonService>>(
    owner: &'a Mutex<S>,
    mut guard: std::sync::MutexGuard<'a, S>,
    ui: Option<u64>,
) -> Result<(std::sync::MutexGuard<'a, S>, Result<(), String>), String> {
    let completion = (*guard).borrow_mut().setup_completion.clone();
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let before = *completion.0.lock().unwrap_or_else(|e| e.into_inner());
        let s = (*guard).borrow_mut();
        if let Err(error) = s.check_action(ui) {
            return Ok((guard, Err(error)));
        }
        s.refresh_setup_inspections();
        if s.setup_inspections.values().all(|e| e.worker.is_none()) {
            return Ok((guard, Ok(())));
        }
        if Instant::now() >= deadline {
            return Ok((guard, Err("Setup inspection timed out".into())));
        }
        drop(guard);
        let revision = completion.0.lock().unwrap_or_else(|e| e.into_inner());
        drop(
            completion
                .1
                .wait_timeout_while(
                    revision,
                    deadline.saturating_duration_since(Instant::now()),
                    |v| *v == before,
                )
                .unwrap_or_else(|e| e.into_inner()),
        );
        guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
    }
}

pub(super) fn dispatch_action(
    service: &Arc<Mutex<DaemonService>>,
    action: &Value,
    ui_generation: Option<u64>,
) -> Result<Value, String> {
    if let Some(generation) = ui_generation.filter(|_| {
        matches!(string(action, "op"), "open_directory" | "query_directory")
            && action["mode"] != "activity"
    }) {
        let mut s = service.lock().map_err(|_| "Daemon lock poisoned")?;
        if let Err(error) = s.check_action(ui_generation) {
            s.emit(json!({"op":"error","error":error,"source_op":action["op"],"request_id":action["request_id"],"hub":action["hub"]}));
            return Err(error);
        }
        s.queue_directory_request(generation, action);
        if s.directory_worker
            .as_ref()
            .is_none_or(std::thread::JoinHandle::is_finished)
        {
            let service = Arc::clone(service);
            s.directory_worker = Some(std::thread::spawn(move || {
                while let Ok(mut guard) = service.lock() {
                    let Some((generation, request, action)) = guard.directory_pending.take() else {
                        guard.directory_worker.take();
                        break;
                    };
                    drop(guard);
                    run_directory_action(&service, &action, Some(generation), request);
                }
            }));
        }
        return Ok(json!({"ok":true}));
    }
    if interactive_login(action) {
        let path = service
            .lock()
            .map_err(|_| "Daemon lock poisoned")?
            .config
            .config_path
            .clone();
        let profile = action_hub(action).and_then(|hub| LoginRequest::capture(&path, hub));
        return dispatch_login(service, action, ui_generation, profile);
    }
    let serial = if refreshes_setup(action) {
        Some(
            service
                .lock()
                .map_err(|_| "Daemon lock poisoned")?
                .setup_serial
                .clone(),
        )
    } else {
        None
    };
    let _setup = serial
        .as_ref()
        .map(|lock| lock.lock().map_err(|_| "Setup lock poisoned"))
        .transpose()?;
    let result = dispatch_action_inner(service, action, ui_generation);
    drop(_setup);
    settle_action(service, action, ui_generation, result, None)
}

pub(super) fn dispatch_login(
    service: &Arc<Mutex<DaemonService>>,
    action: &Value,
    ui_generation: Option<u64>,
    request: Result<LoginRequest, String>,
) -> Result<Value, String> {
    let result = request
        .as_ref()
        .map_err(Clone::clone)
        .and_then(|request| run_login(service, action, ui_generation, request));
    settle_action(
        service,
        action,
        ui_generation,
        result,
        request.as_ref().ok(),
    )
}

fn settle_action(
    service: &Arc<Mutex<DaemonService>>,
    action: &Value,
    ui_generation: Option<u64>,
    mut result: Result<Value, String>,
    login: Option<&LoginRequest>,
) -> Result<Value, String> {
    let mut s = service.lock().map_err(|_| "Daemon lock poisoned")?;
    // A purge can commit the preference reset but fail its independent data cleanup.
    let committed_error = action["op"] == "setup_disconnect_all"
        && action["purge_data"] == true
        && result
            .as_ref()
            .is_ok_and(|v| v["ok"] == false && v["committed"] == true);
    if let Ok(value) = &result {
        if committed_error {
            result = Err(string(value, "error").to_owned());
        }
    }
    if refreshes_setup(action) {
        let (guard, inspection) = settle_setup(service, s, ui_generation)?;
        s = guard;
        if let Err(error) = s.validate_ui_generation(ui_generation) {
            return result.map(|value| committed_projection(value, Err(error)));
        }
        if let Err(error) = inspection {
            result = result.map(|value| committed_projection(value, Err(error)));
        }
    } else if action["op"] != "send_signal" {
        // Composer actions settle under their original guard.
        if let Err(error) = s.validate_ui_generation(ui_generation) {
            return match result {
                Ok(value) if value["committed"] == true => {
                    Ok(committed_projection(value, Err(error)))
                }
                _ => Err(error),
            };
        }
    }
    if login.is_some_and(|request| {
        let hub = string(action, "hub");
        s.hub_control(hub)
            .and_then(|control| control.login_cancelled_at)
            .is_none_or(|at| request.received_at > at)
            && login_profile(&s.config.config_path, hub)
                .is_ok_and(|current| same_profile_authority(&current, &request.profile))
    }) {
        s.record_hub_result(action, &result, None);
    }
    if let Err(error) = &result {
        let op = string(action, "op");
        let has_receipt = match op {
            "open_settings" => s.active_settings_hub.as_deref().is_some_and(|hub| {
                if action["hub"].as_str().unwrap_or(&s.config.default_hub) != hub {
                    return false;
                }
                let settings = s.settings_for_hub(hub);
                if settings["channel_inventory_error"] != error.as_str() {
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
                if s.active_settings_hub.is_some() {
                    s.emit_settings_receipt(action, &result, None);
                    true
                } else {
                    false
                }
            }
            "send_signal" => s.composer_owns_action(action),
            _ => channel_action_kind(action) == Some(super::channels::ChannelActionKind::Mutation),
        };
        if !has_receipt {
            let hub = action["hub"]
                .as_str()
                .or_else(|| (op == "open_settings").then_some(s.config.default_hub.as_str()));
            let mut frame = json!({"op":"error","ok":false,"error":error,"request_id":action["request_id"],"hub":hub});
            let origin = action
                .get("expected_authority")
                .filter(|_| authority_bound_action(action));
            if origin.is_some() {
                frame["authority_changed"] = json!(s.validate_action_authority(action).is_err());
            }
            correlate_receipt(&mut frame, action, hub, origin.cloned().unwrap_or_default());
            if committed_error {
                frame["committed"] = json!(true);
            }
            // A standalone error must not be discarded as a stale form or
            // composer result by the companion's request-correlation guards.
            if !matches!(op, "send_signal" | "setup_save_hub") {
                frame["source_op"] = action["op"].clone();
            }
            s.emit(frame);
        }
    }
    if action["op"] == "paste_hub_invite" && action["parse_only"] == true {
        return result;
    }
    if refreshes_setup(action) && result.is_ok() {
        s.emit_settings_receipt(action, &result, None);
        s.push_ui_result(Some(action));
    } else {
        s.push_ui();
    }
    drop(s);
    wake_daemon();
    result
}

fn run_directory_action(
    service: &Arc<Mutex<DaemonService>>,
    action: &Value,
    ui_generation: Option<u64>,
    request: u64,
) {
    let outcome = (|| -> Result<(), String> {
        let (work, scope, access) = {
            let mut guard = service.lock().map_err(|_| "Daemon lock poisoned")?;
            if guard.check_action(ui_generation).is_err()
                || !guard.directory_open
                || guard.directory_request != request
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
            || !guard.directory_open
            || guard.directory_request != request
            || !work.revalidate(&guard, &access, result.as_mut().ok())
        {
            return Ok(());
        }
        if let ToolCall::Find { harness, .. } = work {
            guard.directory_result(action, harness.as_deref(), Some(&scope), result)?;
        }
        guard.push_ui();
        Ok(())
    })();
    if let Err(error) = outcome {
        if let Ok(guard) = service.lock() {
            if guard.check_action(ui_generation).is_ok()
                && guard.directory_open
                && guard.directory_request == request
            {
                guard.emit(json!({"op":"error","error":error,"source_op":action["op"],"request_id":action["request_id"],"hub":action["hub"]}));
                guard.push_ui();
            }
        }
    }
    wake_daemon();
}

fn dispatch_action_inner(
    service: &Arc<Mutex<DaemonService>>,
    action: &Value,
    ui_generation: Option<u64>,
) -> Result<Value, String> {
    if action["op"] == "setup_apply" {
        let id = action["harness"]
            .as_str()
            .ok_or("INVALID_INPUT: harness required")?;
        let (state_dir, plugin) = {
            let s = service.lock().map_err(|_| "Daemon lock poisoned")?;
            s.check_action(ui_generation)?;
            let plugin = s
                .plugins
                .find_by_id(id)
                .cloned()
                .ok_or("UNSUPPORTED_HARNESS: Unknown harness")?;
            (s.config.state_dir.clone(), plugin)
        };
        // setup_serial spans staging and applying, but health and unrelated actions
        // must not wait for the filesystem or the cross-process staging lock.
        ensure_single_plugin_staged(&state_dir, &plugin)?;
        let plugins = crate::plugins::load_plugins(&state_dir);
        let (descriptor, retired, inspections) = {
            let mut s = service.lock().map_err(|_| "Daemon lock poisoned")?;
            s.check_action(ui_generation)?;
            let changed: std::collections::HashSet<_> = plugins
                .agent_plugins()
                .into_iter()
                .filter(|p| {
                    s.plugins.find_by_id(&p.id).is_none_or(|old| {
                        old.command != p.command
                            || old.plugin_dir != p.plugin_dir
                            || old.kind != p.kind
                            || old.is_builtin != p.is_builtin
                            || old.auto_listen.recent_window_ms != p.auto_listen.recent_window_ms
                            || old.display_name != p.display_name
                            || old.reload_hint != p.reload_hint
                            || old.reload_command != p.reload_command
                    })
                })
                .map(|p| p.id.clone())
                .collect();
            let config = s.config.clone();
            let retired = s
                .session_activity
                .as_mut()
                .map(|a| a.reload(&config, &plugins, &changed));
            let mut inspections = Vec::new();
            s.setup_inspections.retain(|id, entry| {
                let keep =
                    !changed.contains(id) && plugins.agent_plugins().iter().any(|p| &p.id == id);
                if !keep {
                    if let Some((_, worker)) = entry.worker.take() {
                        inspections.push(worker);
                    }
                }
                keep
            });
            s.caller_cache
                .lock()
                .map_err(|_| "Caller cache lock poisoned")?
                .retain(|_, v| {
                    plugins.find_by_id(string(v, "harness")).is_some()
                        && !changed.contains(string(v, "harness"))
                });
            s.plugins = plugins;
            // A replacement descriptor needs its own initial inspection. Snapshots may
            // reuse cached settings only while refreshing the same descriptor.
            for id in changed {
                s.setup_inspections.entry(id).or_default();
            }
            s.refresh_setup_inspections();
            (s.plugins.find_by_id(id).cloned(), retired, inspections)
        };
        drop(retired);
        for worker in inspections {
            let _ = worker.join();
        }
        let descriptor = descriptor.ok_or("UNSUPPORTED_HARNESS: Staged harness unavailable")?;
        let result = apply_plugin_setup(&descriptor, true, false);
        let mut s = service.lock().map_err(|_| "Daemon lock poisoned")?;
        s.invalidate_setup(id);
        check_setup_actions(result?)?;
        return Ok(committed_projection(
            json!({"ok":true,"committed":true,"harness":id,"post_setup_hint":descriptor.post_setup_hint}),
            s.refresh_available(),
        ));
    }
    if let Some(kind) = channel_action_kind(action) {
        return dispatch_channel_action(service, action, kind, ui_generation);
    }
    execute_action(service, action, ui_generation)
}

fn run_login(
    service: &Arc<Mutex<DaemonService>>,
    action: &Value,
    ui_generation: Option<u64>,
    LoginRequest {
        received_at,
        profile: config,
    }: &LoginRequest,
) -> Result<Value, String> {
    let (hub, config_path, state_dir, attempt, force_account_select, recovery) = {
        let mut s = service.lock().map_err(|_| "Daemon lock poisoned")?;
        s.check_action(ui_generation)?;
        let hub = action_hub(action)?.to_owned();
        let config_path = s.config.config_path.clone();
        // Even if the profile has since been restored, a committed cancellation
        // applies to requests already queued at ingress, not just active workers.
        if s.hub_control(&hub)
            .and_then(|c| c.login_cancelled_at)
            .is_some_and(|at| *received_at <= at)
        {
            return Err("STALE_GENERATION: Hub changed during login".into());
        }
        if config["authMode"] != "oidc" {
            return Err("INVALID_INPUT: Hub does not use OIDC sign-in".into());
        }
        // RPC and SSE gate a rejected OIDC bearer through the same state.
        // Do not silently refresh that account on an explicit interactive login.
        let force_account_select = action["action"] == "switch_account"
            || s.slot(&hub).is_ok_and(|slot| {
                same_profile_authority(config, &slot.config) && slot.rejection().is_some()
            });
        s.mutate_config(|v| {
            if !same_effective_hub_config_ignoring_trust(
                config,
                &login_profile(&config_path, &hub)?,
            ) {
                return Err("STALE_GENERATION: Hub changed during login".into());
            }
            if !v["hubs"].is_object() || !v["hubs"][&hub].is_object() {
                return Err("INVALID_INPUT: Unknown hub".into());
            }
            set_profile_enabled(
                v,
                &hub,
                true,
                s.host_server.as_ref().map(|server| server.address),
            )
        })?;
        s.reload_slots()?;
        if !same_profile_authority(config, &s.slot(&hub)?.config) {
            return Err("STALE_GENERATION: Hub changed during login".into());
        }
        let control = s.hub_control_mut(&hub);
        let recovery = control.recovery.take();
        if let Some(recovery) = &recovery {
            recovery.cancelled.store(true, Ordering::SeqCst);
        }
        if let Some(retired) = control
            .login
            .as_ref()
            .filter(|attempt| !same_profile_authority(&attempt.profile, config))
        {
            retired.cancelled.store(true, Ordering::SeqCst);
            control.login = None;
        }
        let attempt = control
            .login
            .get_or_insert_with(|| {
                Arc::new(InteractiveLogin {
                    profile: config.clone(),
                    cancelled: Default::default(),
                    published: Mutex::new(false),
                })
            })
            .clone();
        (
            hub,
            config_path,
            s.config.state_dir.clone(),
            attempt,
            force_account_select,
            recovery,
        )
    };
    let config = &attempt.profile;
    let authority_current = || {
        login_profile(&config_path, &hub)
            .is_ok_and(|current| hub_enabled(&current) && same_profile_authority(config, &current))
    };
    // Browser callbacks and cache-lock waits never hold the daemon's global mutex.
    // Only a completed interactive attempt can discharge a queued account
    // switch; unrelated background cache writes cannot satisfy that intent.
    let mut published = attempt
        .published
        .lock()
        .map_err(|_| "Login lock poisoned")?;
    let result = (|| {
        if let Some(recovery) = recovery {
            let _ = recovery.worker.join();
        }
        let cache: Option<Value> = (!*published)
            .then(|| fs::File::open(state_dir.join(format!("oidc-token-{hub}.json"))).ok())
            .flatten()
            .and_then(|file| serde_json::from_reader(file).ok());
        let rejected = cache
            .as_ref()
            .and_then(|cache| cache["token_sha256"].as_str());
        crate::core::login::recover_cancellable(
            &state_dir,
            &hub,
            config,
            rejected,
            true,
            !*published && force_account_select,
            (
                // The recovery writer calls this again in its checked atomic
                // write, immediately before publishing the credential cache.
                &|| {
                    shutdown_requested()
                        || attempt.cancelled.load(Ordering::SeqCst)
                        || !authority_current()
                },
                Some(attempt.cancelled.fd()?),
            ),
        )
    })();
    // Release per-Hub publication before re-entering the service mutex. Purge
    // may hold service while cancelling and waiting for this publication lock.
    *published |= result.is_ok();
    drop(published);
    let mut s = service.lock().map_err(|_| "Daemon lock poisoned")?;
    let current = s
        .hubs
        .get_mut(&hub)
        .and_then(|h| h.control.as_mut())
        .is_some_and(|control| {
            let current = control
                .login
                .as_ref()
                .is_some_and(|login| Arc::ptr_eq(login, &attempt));
            if current && Arc::strong_count(&attempt) == 2 {
                control.login = None;
            }
            current
        });
    if !current || attempt.cancelled.load(Ordering::SeqCst) || s.closing || shutdown_requested() {
        return Err("OIDC_LOGIN_TIMEOUT: OIDC login cancelled".into());
    }
    let reload = s.reload_slots();
    if !authority_current() {
        return Err("OIDC_LOGIN_TIMEOUT: Hub changed during login".into());
    }
    let (token, identity) = result?;
    // The credential cache has been published. Local reconciliation can fail
    // without turning a completed sign-in into a second login attempt.
    let maintenance = reload.and_then(|()| {
        if !s
            .slots
            .get(&hub)
            .is_some_and(|slot| same_profile_authority(config, &slot.config))
        {
            return Err("Hub authority changed after sign-in".into());
        }
        let fenced = s.remove_slot(&hub).and_then(|()| {
            for row in s.state.active()?.into_iter().filter(|row| {
                row["hub"] == hub
                    && !crate::core::auth::principal_ids_equal(
                        string(row, "principal_id"),
                        string(&identity, "principal_id"),
                    )
            }) {
                s.state.fence_listener_for(&row, "fenced_before_dispatch")?;
            }
            Ok(())
        });
        let reload = s.reload_slots();
        fenced.and(reload)
    });
    let receipt = committed_projection(
        json!({"ok":true,"user":identity["owner_user"],"authenticated":!token.is_empty()}),
        maintenance,
    );
    let mut frame = json!({"op":"state","ok":true,"committed":true,"source_op":action["op"],"request_id":action["request_id"],"warning":receipt["warning"]});
    // A committed login can outlive a failed reload. Only stamp a slot that
    // actually represents the published account and profile.
    let authority = s
        .slots
        .get(&hub)
        .filter(|slot| {
            same_profile_authority(config, &slot.config)
                && slot.identity["principal_id"] == identity["principal_id"]
        })
        .map_or(Value::Null, |slot| s.hub_authority(slot));
    correlate_receipt(&mut frame, action, Some(&hub), authority);
    s.push_ui_receipt(Some(frame), true);
    Ok(receipt)
}

// Resolve against the same snapshot that the locked write must still match.
struct HubSaveTarget {
    name: String,
    original: Option<String>,
    reset_name: bool,
}

impl HubSaveTarget {
    fn resolve(
        action: &Value,
        before: &Value,
        invited: Option<String>,
        replay: Option<&str>,
    ) -> Result<Self, String> {
        let original = edited_hub(action);
        if action["edit"] == true && original.is_none() {
            return Err("INVALID_INPUT: Unknown hub to edit".into());
        }
        let reset_requested = action["reset_name"] == true && original.is_some();
        let reset_name = reset_requested
            && original.as_ref().is_some_and(|old| {
                old != "local"
                    && (replay.is_some() || configured_hub_url(&before["hubs"][old]) != "local://")
            });
        let requested = string(action, "name").trim();
        let cfg = &action["config"];
        let name = if let Some(invited) = invited {
            invited
        } else if !reset_requested
            && (original.is_some() || action["name_explicit"] == true)
            && !requested.is_empty()
        {
            resolve_explicit_hub_name(requested).ok_or("INVALID_INPUT: Invalid hub name")?
        } else if let Some(replay) = replay {
            replay.to_owned()
        } else if let Some(old) = original.as_ref().filter(|_| !reset_name) {
            old.clone()
        } else {
            available_hub_name(
                cfg["discovered_name"].as_str().map(str::to_owned),
                before["hubs"].as_object(),
                &cfg["url"],
                original
                    .as_deref()
                    .map_or(HubNameUse::Automatic, HubNameUse::Rename),
            )
        };
        if name == "local" && cfg["url"] != "local://" {
            return Err("INVALID_INPUT: The local hub must use local://".into());
        }
        Ok(Self {
            name,
            original,
            reset_name,
        })
    }
}

fn save_hub_base(
    service: &DaemonService,
    before: &Value,
    action: &Value,
    replay: &mut Option<String>,
) -> Result<Value, String> {
    let check_endpoint = |profile: &Value| -> Result<(), String> {
        let current = configured_hub_url(profile);
        for expected in [&action["expected_url"], &action["config"]["expected_url"]] {
            if expected.is_null() {
                continue;
            }
            let expected = expected
                .as_str()
                .ok_or("INVALID_INPUT: expected_url must be a string")?;
            if !(expected == current
                || crate::plugins::same_canonical_hub_endpoint(expected, current))
            {
                return Err(
                    "INVALID_INPUT: Hub URL changed while editing; reopen and confirm".into(),
                );
            }
        }
        Ok(())
    };
    let checked = |base: &Value| {
        check_endpoint(base)?;
        Ok(base.clone())
    };
    let hubs = &before["hubs"];
    let Some(original) = edited_hub(action) else {
        return checked(&Value::Null);
    };
    if let Some(source) = hubs.get(&original) {
        return checked(source);
    }
    if original == "local" {
        return checked(&json!({"url":"local://"}));
    }

    // The rename pre-image, not a profile guessed from its endpoint, supplies
    // the base for replaying a partial patch against a missing source.
    let unknown = "INVALID_INPUT: Unknown hub to edit";
    let receipt = service
        .state
        .db
        .query(
            "SELECT target_hub, source_config FROM local_hub_aliases
         WHERE alias=? AND target_hub IS NOT NULL AND source_config <> 'null' LIMIT 1",
            &[json!(original)],
        )?
        .pop()
        .ok_or(unknown)?;
    let target = receipt["target_hub"].as_str().ok_or(unknown)?;
    let saved: Value = serde_json::from_str(receipt["source_config"].as_str().ok_or(unknown)?)
        .map_err(|_| unknown)?;
    if saved["reset_name"] != (action["reset_name"] == true)
        || !hubs.get(target).is_some_and(Value::is_object)
    {
        return Err(unknown.into());
    }
    check_endpoint(&hubs[target])?;
    *replay = Some(target.to_owned());
    checked(&saved["profile"])
}

pub(super) fn prune_hub_aliases(
    db: &Connection,
    remaining: &Map<String, Value>,
    default_hub: &str,
) -> Result<(), String> {
    let mut effective = remaining.get(default_hub).cloned();
    if let Some(profile) = &mut effective {
        apply_hub_url_override(default_hub, default_hub, profile)?;
    }
    let raw_urls: HashSet<_> = remaining
        .values()
        .chain(&effective)
        .map(configured_hub_url)
        .collect();
    let endpoints: HashSet<_> = raw_urls
        .iter()
        .filter_map(|url| canonical_hub_endpoint(url).ok())
        .collect();
    for row in db.query(
        "SELECT hub_url, alias, route_url, target_hub FROM local_hub_aliases",
        &[],
    )? {
        let retained = row["target_hub"]
            .as_str()
            .is_some_and(|target| remaining.contains_key(target))
            || ["hub_url", "route_url"].into_iter().any(|key| {
                let raw = string(&row, key);
                row["route_url"] != ""
                    && (raw_urls.contains(raw)
                        || canonical_hub_endpoint(raw)
                            .is_ok_and(|endpoint| endpoints.contains(&endpoint)))
            });
        if !retained {
            db.execute(
                "DELETE FROM local_hub_aliases WHERE hub_url=? AND alias=?",
                &[row["hub_url"].clone(), row["alias"].clone()],
            )?;
        }
    }
    Ok(())
}

// A configured spelling takes precedence without removing another profile's history.
pub(super) fn retire_reused_aliases(
    db: &Connection,
    original: &str,
    name: &str,
) -> Result<(), String> {
    let args = [json!(original), json!(name)];
    db.execute("DELETE FROM local_hub_aliases WHERE target_hub=?1 AND alias=?2 AND route_url IN ('','repointed')", &args)?;
    db.execute("UPDATE local_hub_aliases SET target_hub=NULL, source_config=NULL WHERE target_hub=?1 AND alias=?2", &args)?;
    db.execute("UPDATE local_hub_aliases SET route_url='', source_config='null'
        WHERE alias IN (?1,?2) AND target_hub<>?1 AND (route_url<>'' OR source_config IS NOT 'null')", &args)?;
    Ok(())
}

pub(super) fn remove_hub_alias_owner(db: &Connection, hub: &str) -> Result<(), String> {
    db.execute("DELETE FROM local_hub_aliases WHERE (target_hub=?1 OR (alias=?1 AND target_hub IS NULL)) AND route_url IN ('','repointed')", &[json!(hub)])?;
    db.execute("UPDATE local_hub_aliases SET target_hub=NULL, source_config=NULL WHERE target_hub=?1 OR (alias=?1 AND target_hub IS NULL)", &[json!(hub)])?;
    Ok(())
}

fn aliases_at_endpoint(db: &Connection, alias: &str, url: &str) -> Result<Vec<Value>, String> {
    let mut rows = db.query(
        "SELECT hub_url,target_hub FROM local_hub_aliases WHERE alias=? ORDER BY hub_url",
        &[json!(alias)],
    )?;
    rows.retain(|row| same_canonical_hub_endpoint(string(row, "hub_url"), url));
    Ok(rows)
}

// Keep legacy route bytes in their own rows, without qualifier ownership.
// JSON null marks tombstones without a rename receipt; SQL NULL with an empty
// route would make the released schema backfill an endpoint into route_url.
pub(super) fn repoint_hub_aliases(
    db: &Connection,
    original: &str,
    name: &str,
    url: &str,
) -> Result<(), String> {
    for row in db.query(
        "SELECT hub_url,alias,route_url FROM local_hub_aliases WHERE target_hub=? AND alias<>?",
        &[json!(original), json!(name)],
    )? {
        let raw = string(&row, "hub_url");
        let alias = string(&row, "alias");
        let key = [json!(raw), json!(alias)];
        if same_canonical_hub_endpoint(raw, url) {
            if original != name {
                db.execute(
                    "UPDATE local_hub_aliases SET target_hub=?3 WHERE hub_url=?1 AND alias=?2",
                    &[json!(raw), json!(alias), json!(name)],
                )?;
            }
            continue;
        }
        let destination = aliases_at_endpoint(db, alias, url)?;
        if destination
            .iter()
            .filter_map(|row| row["target_hub"].as_str())
            .any(|owner| owner != original && owner != name)
        {
            // A third owner blocks the move across every spelling of this endpoint.
            db.execute("UPDATE local_hub_aliases SET route_url='',target_hub=?3,source_config='null' WHERE hub_url=?1 AND alias=?2", &[json!(raw), json!(alias), json!(name)])?;
            continue;
        }
        if !destination.iter().any(|row| row["target_hub"].is_string()) {
            let key_url = destination
                .first()
                .map_or(url, |row| string(row, "hub_url"));
            db.execute("INSERT INTO local_hub_aliases(hub_url,alias,route_url,target_hub,source_config) VALUES(?,?,'',?,'null')
                ON CONFLICT(hub_url,alias) DO UPDATE SET route_url='',target_hub=excluded.target_hub,source_config='null'", &[json!(key_url), json!(alias), json!(name)])?;
        }
        if matches!(string(&row, "route_url"), "" | "repointed") {
            db.execute(
                "DELETE FROM local_hub_aliases WHERE hub_url=? AND alias=?",
                &key,
            )?;
        } else {
            db.execute("UPDATE local_hub_aliases SET target_hub=NULL,source_config=NULL WHERE hub_url=? AND alias=?", &key)?;
        }
    }
    Ok(())
}

pub(super) fn reopen_ui<S: std::borrow::BorrowMut<DaemonService>>(
    owner: &Mutex<S>,
    request_id: Option<&Value>,
    generation: Option<u64>,
    wait: Option<Duration>,
) -> Result<Value, String> {
    const UNAVAILABLE: &str = "UNAVAILABLE: UI is not connected";
    let deadline = wait.map(|budget| Instant::now() + budget);
    let mut guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
    let launch = (*guard).borrow_mut().ui_launch.clone();
    loop {
        let service = (*guard).borrow_mut();
        service.check_action(generation)?;
        let deadline = deadline.ok_or(UNAVAILABLE)?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(UNAVAILABLE.into());
        }
        if let Some(mailbox) = service.ui.clone() {
            drop(guard);
            let handled = mailbox.reopen(request_id, deadline);
            let mut guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
            let service = (*guard).borrow_mut();
            service.check_action(generation)?;
            return if handled
                && !mailbox.closed.load(Ordering::Acquire)
                && service
                    .ui
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &mailbox))
            {
                Ok(json!({"ok":true}))
            } else {
                Err(UNAVAILABLE.into())
            };
        }
        launch.requested.store(true, Ordering::Release);
        wake_daemon();
        guard = launch
            .attached
            .wait_timeout(guard, remaining)
            .map_err(|_| "Daemon lock poisoned")?
            .0;
    }
}

/// Capture the work under service, release it for discovery, registration locks and RPCs,
/// then settle against the captured Hub and UI generations.
fn execute_action<S: std::borrow::BorrowMut<DaemonService>>(
    owner: &Mutex<S>,
    action: &Value,
    ui: Option<u64>,
) -> Result<Value, String> {
    let op = string(action, "op");
    if op == "reopen_ui" {
        let wait = (std::env::var("CITO_DISABLE_UI").as_deref() != Ok("1"))
            .then_some(Duration::from_secs(5));
        return reopen_ui(owner, action.get("request_id"), ui, wait);
    }
    let mut guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
    let s = (*guard).borrow_mut();
    let send = op == "send_signal";
    if let Err(error) = s.check_action(ui) {
        let result = Err(error);
        if send {
            s.emit_composer_result(
                action,
                &result,
                s.validate_ui_generation(ui).is_err(),
                Value::Null,
            );
        } else if op == "set_host_hub" && s.validate_ui_generation(ui).is_ok() {
            s.emit_settings_receipt(action, &result, None);
        }
        return result;
    }
    if op == "confirm_staged_restart" {
        return s.confirm_staged_restart(action, ui);
    }
    if matches!(op, "check_for_updates" | "install_update") {
        return s.request_update(action);
    }
    // Admit the purge before retiring bindings or changing any durable state. A
    // discovery check may hold update.lock; it must finish outside the service mutex.
    let _update = if op == "setup_disconnect_all" && action["purge_data"] == true {
        s.check_update_reset()?;
        let dir = s.config.state_dir.clone();
        let worker = s.retire_update_check();
        s.purging = true;
        drop(guard);
        if let Some(worker) = worker {
            let _ = worker.join();
        }
        let lock = super::updater::try_lock(&dir);
        guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
        let s = (*guard).borrow_mut();
        s.purging = false;
        s.check_action(ui)?;
        Some(lock?)
    } else {
        None
    };
    let s = (*guard).borrow_mut();
    // Local commits do not reload slots or wait for Hub authority. Send the
    // receipt before the normal background projection and drift reconciliation.
    let local_commit = match op {
        "set_host_name" => Some(s.set_host_name(&action["host_name"])),
        "record_directory_reference" => Some(s.record_copied_reference(&action["scoped_id"])),
        _ => None,
    };
    if let Some(result) = local_commit {
        let mut receipt = result?;
        receipt["op"] = json!("state");
        receipt["source_op"] = action["op"].clone();
        receipt["request_id"] = action["request_id"].clone();
        let mut frame = receipt.clone();
        correlate_receipt(&mut frame, action, None, Value::Null);
        s.emit(frame);
        return Ok(receipt);
    }
    if matches!(op, "setup_save_hub" | "paste_hub_invite") {
        use crate::core::config::{
            admit_hub_config, canonicalize_hub_aliases, discover_validated_hub, merge_hub_config,
            probe_hub_health,
        };
        let mut invited = None;
        let mut replay = None;
        let review = action.get("reviewed_invite");
        let state_dir = s.config.state_dir.clone();
        let (before, base) = if op == "paste_hub_invite" || review.is_some() {
            let (raw, remote_default) = s.config_snapshot()?.invite_config()?;
            // A preview must not reload slots, start workers or publish state.
            if op == "paste_hub_invite" && action["parse_only"] == true {
                let preview = preview_hub_invite(action, &raw, remote_default, &state_dir)?;
                s.emit(json!({"op":"hub_invite","source_op":op,"request_id":action["request_id"],"config":preview}));
                return Ok(json!({"ok":true,"config":preview}));
            }
            (raw, None)
        } else {
            // A preview is not an Add/Edit patch, even if its review was removed.
            if [
                "review",
                "resolved_name",
                "has_enabled_remote_default",
                "invite",
                "reviewed_invite",
            ]
            .into_iter()
            .any(|key| action.get(key).is_some() || action["config"].get(key).is_some())
            {
                return Err("INVALID_INPUT: Review the Hub invite before joining.".into());
            }
            let raw = s.raw_config()?;
            let base = save_hub_base(s, &raw, action, &mut replay);
            (raw, Some(base))
        };
        // Refuse a self-invite before contacting its discovery endpoint. The
        // locked save rechecks the entire profile with the then-current port.
        let address = s.host_server.as_ref().map(|server| server.address);
        drop(guard);
        let check_self = |draft: &Value| -> Result<(), String> {
            if hub_enabled(draft)
                && super::host_hub::is_own_host_hub_url(configured_hub_url(draft), address)
            {
                return Err(super::host_hub::OWN_HUB_ERROR.into());
            }
            Ok(())
        };
        let probe_started = Instant::now();
        let mut submitted;
        let discovered = if let Some(base) = base {
            submitted = action.clone();
            base.and_then(|base| {
                let mut patch = submitted
                    .get("config")
                    .filter(|v| v.is_object())
                    .unwrap_or(&submitted)
                    .clone();
                canonicalize_hub_aliases(&mut patch);
                let choice = patch
                    .as_object_mut()
                    .and_then(|fields| fields.remove("trust"))
                    .or_else(|| submitted.get("trust").cloned());
                let mut merged = merge_hub_config(&base, &patch)?;
                if patch.get("token").is_some() {
                    if let Some(bound) = submitted
                        .get("token_url")
                        .or_else(|| patch.get("token_url"))
                    {
                        super::host_hub::check_token_url(bound, &merged)?;
                    }
                }
                let trust_choice = choice.filter(|_| {
                    submitted["trust_url"]
                        .as_str()
                        .or_else(|| patch["trust_url"].as_str())
                        .is_none_or(|url| {
                            same_canonical_hub_endpoint(url, configured_hub_url(&merged))
                        })
                });
                if let Some(trust) = &trust_choice {
                    merged["trust"] = trust.clone();
                }
                check_self(&merged)?;
                let explicit_auth = patch["authMode"].is_string();
                let metadata_edit = ["user", "autoListen", "trust"]
                    .iter()
                    .any(|key| merged.get(*key) != base.get(*key))
                    || edited_hub(&submitted).is_some_and(|name| {
                        submitted["name"]
                            .as_str()
                            .is_some_and(|new| !new.is_empty() && new != name)
                    });
                admit_hub_config(
                    &base,
                    merged,
                    explicit_auth,
                    submitted["reset_name"] == true || (explicit_auth && !metadata_edit),
                    None,
                )
                .map(|(config, warning, health)| (config, trust_choice, warning, health))
            })
        } else {
            let (invite, trust_choice) = if let Some(intent) = review {
                let mut invite = admit_invite_review(intent, &before)?;
                invite.check_review(intent, &before, &state_dir)?;
                // Default and Prompt Guard are local choices, never clipboard authority.
                invite.patch["set_default"] = json!(action["set_default"]
                    .as_bool()
                    .ok_or("INVALID_INPUT: Missing default Hub choice")?);
                let choice = action
                    .get("trust")
                    .filter(|_| {
                        same_canonical_hub_endpoint(
                            string(action, "trust_url"),
                            configured_hub_url(&invite.draft),
                        )
                    })
                    .cloned();
                (invite, choice)
            } else {
                (admit_hub_invite(string(action, "invite"), &before)?, None)
            };
            check_self(&invite.draft)?;
            let health = invite.target.is_none().then(|| {
                probe_hub_health(
                    configured_hub_url(&invite.draft),
                    hub_enabled(&invite.draft),
                )
            });
            invited = Some(invite.resolved_name(&before, health.as_ref().and_then(|h| h.name())));
            submitted = invite.patch;
            discover_validated_hub(invite.draft, submitted["authMode"].is_string(), health)
                .map(|(config, warning, health)| (config, trust_choice, warning, health))
        };
        guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
        let s = (*guard).borrow_mut();
        s.check_action(ui)?;
        let prepared = discovered.and_then(|(config, trust_choice, warning, health)| {
            submitted["config"] = config;
            let target = HubSaveTarget::resolve(&submitted, &before, invited, replay.as_deref())?;
            Ok((target, trust_choice, warning, health))
        });
        let resolved = prepared
            .as_ref()
            .ok()
            .map(|(target, ..)| target.name.clone());
        if let (Some(name), Some(expected)) = (&resolved, action.get("expected_name")) {
            if op == "setup_save_hub" && action["name_explicit"] != true && expected != name {
                let result = Ok(json!({"ok":false,"committed":false,
                    "error":"The default Hub name changed. Review it before saving.",
                    "config":{"resolved_name":name}}));
                s.emit_settings_receipt(action, &result, None);
                return result;
            }
        }
        let result = prepared.and_then(|(target, trust_choice, warning, health)| {
            s.reload_slots()?;
            let maintenance = s.save_hub(
                &submitted,
                &target,
                replay.as_deref(),
                &before,
                trust_choice.as_ref(),
                review,
            )?;
            let mut receipt = json!({"ok":true});
            if let Some(warning) = warning {
                receipt["warning"] = json!(warning);
            }
            let projected = maintenance.and(s.reload_slots());
            if projected.is_ok() && !matches!(health, super::HubProbeOutcome::Skipped) {
                if let Some(hub) = resolved.as_ref().filter(|hub| {
                    s.slots.get(*hub).is_some_and(|slot| {
                        same_canonical_hub_endpoint(
                            configured_hub_url(&slot.config),
                            configured_hub_url(&submitted["config"]),
                        )
                    })
                }) {
                    let reconnect = s.slots[hub].reconnect_revision();
                    s.hubs
                        .entry(hub.clone())
                        .or_default()
                        .record_mcp(super::McpObservation {
                            started: probe_started,
                            reconnect,
                            health: super::HubMcpHealth::from_probe(health),
                        });
                }
            }
            Ok(committed_projection(receipt, projected))
        });
        return DaemonService::finish_action(
            owner,
            guard,
            action,
            &submitted,
            (resolved.as_deref(), Value::Null),
            None,
            result,
        );
    }
    if op == "refresh_available" {
        for entry in s.setup_inspections.values_mut() {
            entry.invalidate();
        }
        let (current, inspected) = settle_setup(owner, guard, ui)?;
        inspected?;
        guard = current;
    }
    let s = (*guard).borrow_mut();
    // Compare the actual file across retirement even if its JSON is damaged.
    let lifecycle = matches!(op, "setup_disconnect_all" | "unlisten_all")
        .then(|| s.config_snapshot())
        .transpose()?;
    let recover = (op == "setup_disconnect_all"
        || (op == "unlisten_all" && action["hub"].is_null()))
        && lifecycle
            .as_ref()
            .is_some_and(|snapshot| configured_hubs(snapshot).is_err());
    let prepared =
        if matches!(op, "open_directory" | "query_directory") && action["mode"] != "activity" {
            s.reload_slots().and_then(|()| {
                s.begin_directory_request(action);
                s.prepare_directory_call(action)
                    .map(|(work, scope)| (work, Some(scope)))
            })
        } else {
            s.prepare_action(action, ui, recover)
                .map(|work| (work, None))
        };
    let mut authority = Value::Null;
    let (result, authority_changed) = match prepared {
        Ok((ToolCall::Ready(value), _)) => (Ok(value), false),
        Err(error) => (Err(error), false),
        // The dispatcher may have reloaded a different profile since submission.
        Ok(_) if send && !s.composer_authority_current(action) => {
            (Err(super::mcp::STALE_HUB.into()), true)
        }
        Ok((work, directory_scope)) => {
            // Capture the same stamp as the displayed row before releasing the
            // service lock. A reload during work can change both epoch and slot.
            let target_hub = match &work {
                ToolCall::Send { hub, args, .. } => Some(
                    string(args, "to")
                        .split_once(':')
                        .map_or(hub.as_str(), |(prefix, _)| prefix),
                ),
                ToolCall::Listen { hub, .. } | ToolCall::HubControl { hub, .. } => {
                    Some(hub.as_str())
                }
                ToolCall::RegistrationEdit { hubs, .. }
                    if authority_bound_action(action)
                        && !matches!(op, "unlisten_session" | "unlisten_all") =>
                {
                    hubs.first().map(String::as_str)
                }
                _ => action["hub"].as_str(),
            };
            authority = target_hub
                .and_then(|hub| s.slots.get(hub))
                .map_or(Value::Null, |slot| s.hub_authority(slot));
            let access = s.access.clone();
            let request = s.directory_request;
            drop(guard);
            // UI sends publish exactly once; MCP's recovery and poll are specific to tool calls.
            let mut result = if send || matches!(work, ToolCall::HubControl { .. }) {
                work.execute(&access)
            } else {
                run_captured(owner, access.clone(), &work)
            };
            guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
            let s = (*guard).borrow_mut();
            let ui_current = s.check_action(ui).is_ok();
            let stale = !ui_current || !work.revalidate(s, &access, result.as_mut().ok());
            let mut result = 'settle: {
                if let Some(before) = lifecycle
                    .as_ref()
                    .filter(|_| op != "unlisten_all" || recover)
                {
                    if stale
                        || s.config_snapshot()? != *before
                        || s.slots.len() != access.slots.len()
                        || access.slots.iter().any(|(hub, old)| {
                            s.slots
                                .get(hub)
                                .is_none_or(|live| !Arc::ptr_eq(&live.closed, &old.closed))
                        })
                    {
                        break 'settle Err("STALE_GENERATION: Listener retirement started; setup operation was not completed".into());
                    }
                }
                if let (ToolCall::Find { harness, .. }, Some(scope)) = (&work, directory_scope) {
                    if stale || !s.directory_open || request != s.directory_request {
                        break 'settle Err("STALE_GENERATION: Directory query superseded".into());
                    }
                    s.directory_result(action, harness.as_deref(), Some(&scope), result)
                } else if stale {
                    work.degraded(result, super::mcp::STALE_HUB)
                } else {
                    result
                }
            };
            if let (true, Ok(value)) = (send || authority_bound_action(action), &mut result) {
                value["authority_changed"] = json!(stale);
                value["request_id"] = action["request_id"].clone();
                // send_from returns a publication or an idempotent replay, not queue admission.
                if send {
                    value["committed"] = json!(true);
                }
            }
            if !ui_current {
                return result;
            }
            (result, stale)
        }
    };
    if send {
        (*guard).borrow_mut().emit_composer_result(
            action,
            &result,
            authority_changed,
            authority.clone(),
        );
    }
    DaemonService::finish_action(
        owner,
        guard,
        action,
        action,
        (None, authority),
        lifecycle.as_ref(),
        result,
    )
}

pub(super) fn mutating_action(action: &Value) -> bool {
    (action["op"] == "paste_hub_invite" && action["parse_only"] != true)
        || matches!(
            string(action, "op"),
            "setup_save_hub"
                | "set_host_hub"
                | "setup_apply"
                | "setup_remove_app"
                | "setup_disconnect_all"
                | "setup_remove_hub"
                | "setup_reorder_hub"
                | "setup_set_default_hub"
                | "setup_toggle_hub"
                | "hub_action"
                | "set_launch_at_login"
                | "set_global_shortcut"
                | "set_auto_listen"
                | "set_scope"
                | "set_listen_mode"
                | "human_inbox_update"
                | "listen_session"
                | "rename_session"
                | "cli_rename"
                | "cli_human_device"
                | "set_human_device"
                | "unlisten_session"
                | "unlisten_all"
                | "ack_signals"
                | "clear_activity_history"
                | "mark_activity_read"
                | "clear_activity_history_protected"
        )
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
    validate_tool_input("cito_send", &args)?;
    Ok((args, mode))
}

fn authority_bound_action(action: &Value) -> bool {
    matches!(
        string(action, "op"),
        "listen_session"
            | "unlisten_session"
            | "unlisten_all"
            | "set_auto_listen"
            | "set_listen_mode"
            | "set_human_device"
            | "cli_human_device"
            | "human_inbox_update"
            | "set_scope"
    )
}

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
    } else if action["op"] == "unlisten_session" {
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
            return Err(super::mcp::STALE_HUB.into());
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

pub(super) fn hub_control(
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
            return Err(super::mcp::STALE_HUB.into());
        }
    }
    if action["op"] == "set_human_device" {
        return crate::core::registration::register_human_device(state, slot, host, host_name);
    }
    let human_update = |params: Value| {
        let result = slot.human_request("human_inbox_update", &params)?;
        let projection = DaemonService::reconcile_human_scope(state, slot, host, &result["record"]);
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
            return Err(super::mcp::STALE_HUB.into());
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
        let (mut row, rev) = slot
            .kv_get(id)?
            .ok_or("LISTENER_NOT_FOUND: Session is no longer listening")?;
        if !row.is_object() {
            return Err("INVALID_INPUT: Listener must be an object".into());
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
    fn check_action(&self, ui: Option<u64>) -> Result<(), String> {
        self.validate_ui_generation(ui)?;
        if self.purging {
            return Err("STATE_ERROR: Local data reset in progress".into());
        }
        if self.closing || shutdown_requested() {
            return Err("Shutting down".into());
        }
        Ok(())
    }

    fn validate_configured_hub(&self, hub: &str, allow_disabled: bool) -> Result<(), String> {
        let (_, hubs, _) =
            crate::plugins::try_normalize_existing_config(Some(&self.raw_config()?.to_string()))?;
        if hubs
            .get(hub)
            .is_some_and(|cfg| allow_disabled || hub_enabled(cfg))
        {
            Ok(())
        } else {
            Err("INVALID_INPUT: Unknown or disabled hub".into())
        }
    }
    fn teardown_hub_runtime(&mut self, hub: &str) -> Result<(), String> {
        if self.active_settings_hub.as_deref() == Some(hub) {
            self.active_settings_hub = None;
        }
        self.cancel_hub_interaction(hub);
        self.remove_slot(hub)?;
        self.stop_hub_recovery(hub);
        self.clear_hub_error(hub);
        if let Ok(mut retries) = self.ack_backoff.lock() {
            retries.retain(|key, _| {
                serde_json::from_str::<Value>(key).is_ok_and(|value| value[0] != hub)
            });
        }
        Ok(())
    }

    pub(super) fn purge_hub_state(
        &mut self,
        hub: &str,
        remaining: &Map<String, Value>,
        default_hub: &str,
    ) -> Result<(), String> {
        self.teardown_hub_runtime(hub)?;
        self.state.db.transaction(|db| {
            self.state.invalidate_activity_snapshots()?;
            for table in HUB_TABLES {
                db.execute(&format!("DELETE FROM {table} WHERE hub=?"), &[json!(hub)])?;
            }
            remove_hub_alias_owner(db, hub)?;
            prune_hub_aliases(db, remaining, default_hub)
        })?;
        let token = self.config.state_dir.join(format!("oidc-token-{hub}.json"));
        let token_cleanup = match fs::remove_file(token) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.to_string()),
        };
        self.hubs.remove(hub);
        token_cleanup
    }

    pub fn action(&mut self, action: &Value) -> Result<Value, String> {
        execute_action(&Mutex::new(self), action, None)
    }

    fn save_hub(
        &mut self,
        action: &Value,
        target: &HubSaveTarget,
        replay_destination: Option<&str>,
        before: &Value,
        trust_choice: Option<&Value>,
        review: Option<&Value>,
    ) -> Result<Result<(), String>, String> {
        let editing = target.original.is_some();
        let original = target.original.clone().unwrap_or_default();
        let reset_name = target.reset_name;
        let mut cfg = action["config"].clone();
        let source_profile = before["hubs"][&original].clone();
        let before_profile = self.normalized_hub_profile(before, &original)?;
        let before_effective = before_profile
            .as_ref()
            .and_then(|profile| profile["url"].as_str().map(str::to_owned));
        let canonical_endpoint = |url: Option<&str>| {
            url.and_then(|url| crate::plugins::canonical_hub_endpoint(url).ok())
        };
        let before_endpoint = canonical_endpoint(before_effective.as_deref());
        let mut renamed_order = None;
        let mut saved_config = Value::Null;
        let mut after = None;
        let mut publication = None;
        self.mutate_config(|v| {
            if before != v {
                return Err("INVALID_INPUT: Configuration changed during discovery; retry".into());
            }
            // Materialize the implicit local Hub before saving/editing a
            // first explicit Hub, so first-run edits cannot discard it.
            if v["hubs"].is_null()
                || (original == "local" && before_profile.is_some() && source_profile.is_null())
            {
                v["hubs"]["local"] = json!({"url":"local://"});
            }
            let hubs = v["hubs"]
                .as_object()
                .ok_or("INVALID_INPUT: Hubs must be an object")?;
            let source_exists = hubs.get(&original).is_some_and(Value::is_object);
            let name = target.name.clone();
            if !crate::plugins::validate_hub_name(&name) {
                return Err("INVALID_INPUT: Invalid hub name".into());
            }
            if editing && original == "local" && name != "local" {
                return Err("INVALID_INPUT: Cannot rename the local hub".into());
            }
            if cfg["user"].is_null() {
                if let Some(m) = cfg.as_object_mut() {
                    m.remove("user");
                }
            }
            let set_default = action["set_default"]
                .as_bool()
                .or_else(|| cfg["set_default"].as_bool())
                .unwrap_or(false);
            let enabled = hub_enabled(&cfg);
            if let Some(m) = cfg.as_object_mut() {
                if m.remove("disabled").is_some() {
                    m.insert("enabled".to_string(), json!(enabled));
                }
                for k in [
                    "op",
                    "name",
                    "hub",
                    "set_default",
                    "edit",
                    "original_name",
                    "reset_name",
                    "name_explicit",
                    "discovered_name",
                    "request_id",
                    "expected_url",
                    "expected_name",
                    "trust_url",
                    "token_url",
                ] {
                    m.remove(k);
                }
            }
            let destination = string(&cfg, "url").to_owned();
            let saved = if editing && source_exists {
                hubs.get(&original)
            } else {
                hubs.get(&name)
            };
            cfg["trust"] = json!(resolve_hub_trust(saved, &destination, trust_choice)?.as_str());
            if editing && !source_exists {
                let default_matches = !set_default || v["default_hub"] == name;
                if replay_destination == Some(name.as_str())
                    && original != name
                    && hubs
                        .get(&name)
                        .is_some_and(|saved| same_effective_hub_config(saved, &cfg))
                    && default_matches
                {
                    // Reject a replay if retained source rows indicate an unresolved move.
                    for table in HUB_TABLES {
                        if !self
                            .state
                            .db
                            .query(
                                &format!("SELECT 1 FROM {table} WHERE hub=? LIMIT 1"),
                                &[json!(original)],
                            )?
                            .is_empty()
                        {
                            return Err("INVALID_INPUT: Source Hub rename is not settled".into());
                        }
                    }
                    return Ok(());
                }
                return Err("INVALID_INPUT: Unknown hub to edit".into());
            }
            if (!editing && name == "local")
                || hubs.iter().any(|(other, existing)| {
                    other.eq_ignore_ascii_case(&name)
                        && if editing {
                            other != &original
                        } else {
                            other != &name
                                || !crate::plugins::same_canonical_hub_endpoint(
                                    configured_hub_url(existing),
                                    &destination,
                                )
                        }
                })
            {
                return Err("INVALID_INPUT: Hub name already exists".into());
            }
            if !enabled {
                check_last_enabled_hub(v, if editing { &original } else { &name })?;
            }
            if editing && original != name {
                let token = |hub| self.config.state_dir.join(format!("oidc-token-{hub}.json"));
                match fs::symlink_metadata(token(&name)) {
                    Ok(destination) => {
                        let same_token = original.eq_ignore_ascii_case(&name)
                            && fs::symlink_metadata(token(&original)).is_ok_and(|source| {
                                source.dev() == destination.dev()
                                    && source.ino() == destination.ino()
                            });
                        if !same_token {
                            return Err(
                                "INVALID_INPUT: Destination Hub credentials already exist".into()
                            );
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.to_string()),
                }
                for table in HUB_TABLES {
                    if !self
                        .state
                        .db
                        .query(
                            &format!("SELECT 1 FROM {table} WHERE hub=? LIMIT 1"),
                            &[json!(name)],
                        )?
                        .is_empty()
                    {
                        return Err(
                            "INVALID_INPUT: Destination Hub name has retained local data".into(),
                        );
                    }
                }
                if let Some(h) = v["hubs"].as_object_mut() {
                    h.remove(&original);
                }
                if let Some(order) = v.get_mut("hub_order").and_then(Value::as_array_mut) {
                    // The destination was not configured, so ignore any stale entry for it.
                    order.retain(|entry| entry.as_str() != Some(name.as_str()));
                    for entry in order.iter_mut() {
                        if entry.as_str() == Some(original.as_str()) {
                            *entry = json!(name);
                        }
                    }
                    renamed_order = Some(order.clone());
                }
                let default = v
                    .get("default_hub")
                    .or_else(|| v.get("defaultHub"))
                    .and_then(Value::as_str);
                if default == Some(original.as_str()) {
                    v["default_hub"] = json!(name);
                    if let Some(m) = v.as_object_mut() {
                        m.remove("defaultHub");
                    }
                }
            }
            saved_config = cfg.clone();
            v["hubs"][&name] = cfg;
            if set_default {
                v["default_hub"] = json!(name);
                if let Some(m) = v.as_object_mut() {
                    m.remove("defaultHub");
                }
            }
            validate_hub_endpoints(
                v,
                self.host_server.as_ref().map(|server| server.address),
                Some(&name),
            )?;
            repair_default_hub(v);
            if editing {
                let (default, hubs, _) =
                    crate::plugins::try_normalize_existing_config(Some(&v.to_string()))?;
                let after_default_hub = std::env::var("CITO_HUB")
                    .ok()
                    .filter(|hub| !hub.trim().is_empty())
                    .unwrap_or(default);
                let after_effective = hubs
                    .get(&name)
                    .map(|profile| {
                        let mut after_profile = profile.clone();
                        apply_hub_url_override(&name, &after_default_hub, &mut after_profile)?;
                        Ok::<_, String>(after_profile)
                    })
                    .transpose()?;
                after = Some((after_default_hub, hubs, after_effective));
            }
            // Endpoint validation can resolve names for any enabled profile. Only
            // after it finishes, fence the saved account through the atomic write.
            // The config lock still pins `before`, not the proposed access mode in v.
            if let Some(intent) = review {
                let invite = admit_invite_review(intent, before)?;
                if invite.oidc_target().is_some() {
                    publication = Some(
                        crate::core::login::ACCOUNT_PUBLICATION
                            .lock()
                            .map_err(|_| "Login lock poisoned")?,
                    );
                    invite.check_review(intent, before, &self.config.state_dir)?;
                }
            }
            Ok(())
        })?;
        drop(publication);
        if editing && original != "local" && !source_profile.is_object() {
            return Ok(Ok(())); // The committed rename was verified above; no runtime work to repeat.
        }
        {
            let name = &target.name;
            let after_profile = after.as_ref().and_then(|(_, _, profile)| profile.as_ref());
            let policy_only = name == &original
                && before_profile
                    .as_ref()
                    .zip(after_profile)
                    .is_some_and(|(old, new)| same_effective_hub_config_ignoring_trust(old, new));
            if !policy_only {
                self.cancel_hub_interaction(name);
            }
            let after_effective = after_profile.map(configured_hub_url);
            let after_endpoint = canonical_endpoint(after_effective);
            let same_effective_endpoint = before_endpoint
                .as_deref()
                .is_some_and(|url| Some(url) == after_endpoint.as_deref());
            if !editing || *name == original {
                let after_url = configured_hub_url(&saved_config);
                return Ok(self.state.db.transaction(|db| {
                    // A spelling-only edit leaves the renamed profile and its replay receipt valid.
                    if configured_hub_url(&source_profile) == after_url || !same_effective_hub_config(&source_profile, &saved_config) {
                        db.execute(
                            "UPDATE local_hub_aliases SET source_config=CASE WHEN route_url='' THEN 'null' END WHERE target_hub=?1",
                            &[json!(name)],
                        )?;
                    }
                    retire_reused_aliases(db, name, name)?;
                    if let Some((default, remaining, _)) = &after {
                        if before_endpoint != after_endpoint {
                            repoint_hub_aliases(db, name, name, after_url)?;
                            prune_hub_aliases(db, remaining, default)?;
                        } else if same_effective_endpoint && before_effective.as_deref() != after_effective {
                            db.execute(
                                "INSERT INTO local_hub_aliases(hub_url,alias,route_url) VALUES(?,?,?)
                                 ON CONFLICT(hub_url,alias) DO UPDATE SET route_url=excluded.route_url
                                 WHERE local_hub_aliases.target_hub IS NULL",
                                &[json!(after_url), json!(name), json!(before_effective)],
                            )?;
                        }
                    }
                    Ok(())
                }));
            }
            let route_url = if same_effective_endpoint {
                before_effective.as_deref().unwrap_or_default()
            } else {
                ""
            };
            self.teardown_hub_runtime(&original)?;
            let old_token = self
                .config
                .state_dir
                .join(format!("oidc-token-{original}.json"));
            let new_token = self
                .config
                .state_dir
                .join(format!("oidc-token-{name}.json"));
            let case_only = original.eq_ignore_ascii_case(name);
            let mut token_moved = false;
            let migration = self.state.db.transaction(|db| {
                for table in HUB_TABLES {
                    db.execute(
                        &format!("UPDATE {table} SET hub=? WHERE hub=?"),
                        &[json!(name), json!(original)],
                    )?;
                }
                retire_reused_aliases(db, &original, name)?;
                if same_effective_endpoint {
                    db.execute(
                        "UPDATE local_hub_aliases SET target_hub=?1, source_config=CASE WHEN route_url='' THEN 'null' END WHERE target_hub=?2",
                        &[json!(name), json!(original)],
                    )?;
                } else {
                    repoint_hub_aliases(db, &original, name, configured_hub_url(&saved_config))?;
                }
                // A repoint still has an HTTP replay receipt, but no fallback route lineage.
                let url = configured_hub_url(&saved_config);
                if aliases_at_endpoint(db, &original, url)?.iter().any(|row| row["target_hub"].as_str().is_some_and(|owner| owner != name)) {
                    return Err("INVALID_INPUT: Another Hub owns this historical name at the destination".into());
                }
                db.execute(
                    "INSERT INTO local_hub_aliases(hub_url,alias,route_url,target_hub,source_config) VALUES(?,?,?,?,?)
                     ON CONFLICT(hub_url,alias) DO UPDATE SET route_url=excluded.route_url,target_hub=excluded.target_hub,source_config=excluded.source_config",
                    &[json!(url), json!(original), json!(route_url),
                        json!(name), json!(json!({"profile": source_profile, "reset_name": reset_name}).to_string())],
                )?;
                crate::core::state::LocalState::release_renamed_batches(db, name)?;
                match old_token.symlink_metadata() {
                    Ok(_) => {
                        rename_hub_token(&old_token, &new_token, case_only)?;
                        token_moved = true;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.to_string()),
                }
                Ok(())
            });
            if let Err(mut error) = migration {
                if token_moved {
                    if let Err(recovery) = rename_hub_token(&new_token, &old_token, case_only) {
                        error = format!(
                            "Hub rename failed: {error}; credential rollback failed: {recovery}"
                        );
                    }
                }
                self.mutate_config(|v| {
                    if v["hubs"][name] != saved_config {
                        return Err(
                            "Hub rename rollback conflicts with a newer configuration".into()
                        );
                    }
                    if let Some(hubs) = v["hubs"].as_object_mut() {
                        hubs.remove(name);
                        hubs.insert(original.clone(), source_profile.clone());
                    }
                    if let Some(order) = v.get_mut("hub_order").and_then(Value::as_array_mut) {
                        if Some(&*order) == renamed_order.as_ref() {
                            *order = before["hub_order"].as_array().unwrap().clone();
                        } else {
                            // Preserve a concurrent reorder, referring to the restored profile.
                            for entry in order {
                                if entry.as_str() == Some(name) {
                                    *entry = json!(original);
                                }
                            }
                        }
                    }
                    if v["default_hub"] == *name {
                        v["default_hub"] = before
                            .get("default_hub")
                            .or_else(|| before.get("defaultHub"))
                            .cloned()
                            .unwrap_or(json!("local"));
                    }
                    Ok(())
                })
                .map_err(|recovery| {
                    format!("Hub rename failed: {error}; configuration rollback failed: {recovery}")
                })?;
                return Err(error);
            }
            if let Some(previous) = self
                .hubs
                .get_mut(&original)
                .and_then(|hub| hub.control.take())
            {
                self.hub_control_mut(name).discovery_stop = previous.discovery_stop;
            }
            if self.activity_hub == original {
                self.activity_hub.clone_from(name);
            }
        }
        Ok(Ok(()))
    }
    fn finish_action<'a, S: std::borrow::BorrowMut<DaemonService>>(
        owner: &'a Mutex<S>,
        mut guard: std::sync::MutexGuard<'a, S>,
        action: &Value,
        operation: &Value,
        (resolved_hub, authority): (Option<&str>, Value),
        lifecycle: Option<&ConfigSnapshot>,
        result: Result<Value, String>,
    ) -> Result<Value, String> {
        let ingress_ui = (*guard).borrow_mut().ui_generation;
        let mut result = result;
        if let Some(before) =
            lifecycle.filter(|_| operation["op"] == "setup_disconnect_all" && result.is_ok())
        {
            let s = (*guard).borrow_mut();
            let plugins = s.plugins.clone();
            let config = s.config.clone();
            let target = crate::support::publication_target(&config.config_path)?;
            let purge = operation["purge_data"] == true;
            drop(guard);
            let removal = crate::setup::IntegrationRemoval::preflight(&plugins);
            guard = owner
                .lock()
                .map_err(|_| "Daemon lock poisoned during disconnect")?;
            let s = (*guard).borrow_mut();
            before.check_current(&config.config_path)?;
            s.check_action(Some(ingress_ui))?;
            if !purge && s.state.active()?.iter().any(|r| r["harness"] != "human") {
                return Err("STALE_GENERATION: Active bindings changed during disconnect".into());
            }
            // Fence enrollment while applying the admitted plan. Never take the service
            // mutex under the config lock: other writers acquire them in the opposite order.
            if purge {
                s.check_update_reset()?;
            }
            s.purging = true;
            drop(guard);
            let removed = crate::plugins::with_config_lock(&target, || {
                before.check_current(&config.config_path)?;
                if crate::support::publication_target(&config.config_path)? != target {
                    return Err(
                        "STALE_GENERATION: Configuration target changed during disconnect".into(),
                    );
                }
                if purge {
                    crate::setup::validate_purge_target(&config, &target)?;
                    set_launch_at_login(false, &config.state_dir, &config.home_dir, &plugins)?;
                    before.reset_hubs_locked(&config.config_path, &target)?;
                }
                Ok(removal.apply())
            });
            guard = owner
                .lock()
                .map_err(|_| "Daemon lock poisoned during disconnect")?;
            let s = (*guard).borrow_mut();
            s.purging = false;
            for p in plugins.agent_plugins() {
                s.invalidate_setup(&p.id);
            }
            match removed.and_then(|actions| {
                if let Ok(value) = &mut result {
                    for action in actions
                        .into_iter()
                        .filter(|a| matches!(a.status.as_str(), "warning" | "conflict"))
                    {
                        super::mcp::add_warning(
                            value,
                            "warning",
                            &format!("{}: {}", action.target, action.detail),
                        );
                    }
                }
                s.begin_disconnect(purge)
            }) {
                Err(error) => result = Err(error),
                Ok(None) => {}
                Ok(Some(workers)) => {
                    // The reset owns admission until all retired workers have exited.
                    let s = (*guard).borrow_mut();
                    let mut activity = s.session_activity.take();
                    let check = s.retire_update_check();
                    drop(guard);
                    if let Some(worker) = check {
                        let _ = worker.join();
                    }
                    for worker in workers {
                        let _ = worker.join();
                    }
                    let shutdown = activity.as_mut().map(|a| a.shutdown()).transpose();
                    guard = owner
                        .lock()
                        .map_err(|_| "Daemon lock poisoned during reset")?;
                    let s = (*guard).borrow_mut();
                    s.session_activity = Some(crate::core::session_activity::SessionActivity::new(
                        &s.config, &s.plugins,
                    ));
                    if let (Err(error), Ok(value)) = (shutdown, &mut result) {
                        super::mcp::add_warning(
                            value,
                            "warning",
                            &format!("Badge cleanup failed: {error}"),
                        );
                    }
                    let database = s.finish_purge();
                    drop(guard);
                    let purge = crate::setup::finish_data_purge(&config.state_dir, database);
                    guard = owner
                        .lock()
                        .map_err(|_| "Daemon lock poisoned during reset")?;
                    (*guard).borrow_mut().purging = false;
                    if let Err(error) = purge {
                        result = Ok(
                            json!({"ok":false, "committed":true, "error":format!("RESET_INCOMPLETE: Configuration reset committed; local data purge failed: {error}")}),
                        );
                    }
                }
            }
        }
        let s = (*guard).borrow_mut();
        let result = result
            .map(|value| match string(operation, "op") {
                "setup_disconnect_all" => committed_projection(value, s.reload_slots()),
                _ => value,
            })
            .map(|mut value| {
                if mutating_action(action) && value["ok"] != false {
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
        if ingress_ui != s.ui_generation {
            return result.map(|v| {
                committed_projection(v, Err("STALE_GENERATION: UI changed during reset".into()))
            });
        }
        if action["op"] == "listen_session" {
            if let Ok(mut receipt) = result {
                // MCP returns its scoped public address as listener_id. Directory rows
                // distinguish the canonical listener, the public ID and its Hub scope.
                let scoped = string(&receipt, "listener_id");
                receipt["public_id"] = json!(scoped.split_once(':').map_or(scoped, |(_, id)| id));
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

    fn emit_settings_receipt(
        &self,
        action: &Value,
        result: &Result<Value, String>,
        saved_hub: Option<&str>,
    ) {
        let ok = result.as_ref().is_ok_and(|value| value["ok"] != false);
        let mut frame = json!({"op":"settings", "ok":ok, "committed":false, "source_op":action["op"], "request_id":action["request_id"], "settings":self.settings()});
        match result {
            Ok(value) => {
                frame["committed"] = json!(value["committed"] == true);
                for key in ["warning", "maintenance_warning", "error"] {
                    if let Some(field) = value.get(key) {
                        frame[key] = field.clone();
                    }
                }
                if action["op"] == "setup_apply" {
                    frame["harness"] = action["harness"].clone();
                    frame["post_setup_hint"] = value["post_setup_hint"].clone();
                }
                if let Some(name) = saved_hub {
                    frame["hub"] = json!(name);
                } else if let Some(name) = value["config"]["resolved_name"].as_str() {
                    frame["config"] = json!({"resolved_name":name});
                }
            }
            Err(error) => frame["error"] = json!(error),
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
        self.directory_open && action["request_id"].is_string()
    }

    fn composer_authority_current(&self, action: &Value) -> bool {
        let Some(expected) = action.get("expected_authority") else {
            return true; // Legacy and direct callers target the current profile.
        };
        let hub = string(action, "hub");
        self.slot(hub)
            .is_ok_and(|slot| self.hub_authority_matches(slot, expected))
    }

    fn emit_composer_result(
        &self,
        action: &Value,
        result: &Result<Value, String>,
        authority_changed: bool,
        authority: Value,
    ) {
        let mut frame =
            json!({"op":"composer_result","request_id":action["request_id"],"ok":result.is_ok()});
        if action["request_id"].is_string() {
            frame["source_op"] = json!("send_signal");
            // A failed lookup or transport error does not establish non-publication.
            if let Err(error) = result {
                frame["outcome_unknown"] = json!(
                    action["reconcile_only"] == true
                        || !matches!(
                            action_error_code(error),
                            Some(
                                ErrorCode::ListenerNotFound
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
                if let Some(warning) = value.get("maintenance_warning") {
                    frame["maintenance_warning"] = warning.clone();
                }
                frame["signal_id"] = value["scoped_signal_id"].clone();
                if let Some(warning) = value["maintenance_warning"]
                    .as_str()
                    .or_else(|| value["warning"].as_str())
                    .filter(|s| !s.is_empty())
                {
                    frame["warning"] = json!(warning);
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

    pub(super) fn queue_directory_request(&mut self, generation: u64, action: &Value) {
        self.begin_directory_request(action);
        self.directory_pending = Some((generation, self.directory_request, action.clone()));
    }

    fn begin_directory_request(&mut self, action: &Value) {
        self.directory_open = true;
        // Record discovery demand at ingress, before a newer query can replace
        // the pending Hub search. The daemon poll owns provider IO and reaping.
        if action["op"] == "open_directory" {
            if let Some(activity) = self.session_activity.as_mut() {
                activity.refresh_discovery();
            }
            wake_daemon();
        }
        self.directory_request = self.directory_request.wrapping_add(1);
        self.directory_pending = None;
    }

    fn directory_hub(action: &Value) -> Result<&str, String> {
        action.get("hub").map_or(Ok(""), |value| {
            value
                .as_str()
                .ok_or_else(|| "INVALID_INPUT: hub must be a string".into())
        })
    }

    fn set_activity_selector(&mut self, action: &Value, hub: &str) {
        self.activity_hub = hub.into();
        self.activity_filter = action["filter"].as_str().unwrap_or("all").into();
        self.activity_query = if action["mode"] == "activity" {
            string(action, "query").into()
        } else {
            String::new()
        };
    }

    fn prepare_directory_call(
        &mut self,
        action: &Value,
    ) -> Result<(ToolCall, super::projection::DirectoryScope), String> {
        use super::projection::DirectoryScope;
        let hub = Self::directory_hub(action)?;
        let query = string(action, "query");
        let enabled = self.directory_enabled_hubs();
        let folded = query.to_lowercase();
        let tokens = mcp_protocol::directory_tokens(query, &folded, |name| {
            mcp_protocol::enabled_hub(&enabled, name).is_some()
        });
        let route = mcp_protocol::directory_hub_constraint(
            &enabled,
            (!hub.is_empty()).then_some(hub),
            &tokens,
        );
        let mut args = json!({"query":query,"limit":50});
        if let Ok(Some(name)) = route {
            args["hub"] = json!(name);
        }
        let scope = match route {
            Ok(Some(target)) => DirectoryScope::Resolved(vec![target.to_owned()]),
            Ok(None) => DirectoryScope::Resolved(enabled),
            Err(mcp_protocol::HubConstraintError::UnknownOrAmbiguous) => DirectoryScope::Unknown,
            Err(mcp_protocol::HubConstraintError::Conflict) => DirectoryScope::Conflict,
        };
        validate_tool_input("cito_find", &args)?;
        let id = action["harness"].as_str();
        let harness = match action.get("harness_mode").map(Value::as_str) {
            Some(Some("plugin")) => Some(
                id.filter(|id| crate::plugins::validate_harness_id(id))
                    .ok_or("INVALID_INPUT: A valid plugin harness ID is required")?,
            ),
            Some(Some("human")) => Some("human"),
            Some(Some("all")) => None,
            None => id.filter(|id| !id.is_empty() && *id != "all"),
            _ => return Err("INVALID_INPUT: Unknown harness mode".into()),
        }
        .map(str::to_owned);
        self.set_activity_selector(action, hub);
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
    fn directory_result(
        &self,
        action: &Value,
        harness: Option<&str>,
        scope: Option<&super::projection::DirectoryScope>,
        result: Result<Value, String>,
    ) -> Result<Value, String> {
        let hub = &self.activity_hub;
        let query_error = result.as_ref().err().cloned();
        let mut result = result.unwrap_or_else(|error| json!({"listeners":[],"matched_count":0,"online_count":0,"warnings":[{"hub":hub,"message":error}]}));
        let shown =
            super::projection::project_directory_peers(hub, result["listeners"].as_array_mut());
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
        let samples = self.hub_samples();
        let (local_candidates, local_candidate_total) = self.directory_local_candidates(
            scope.map_or(&[], super::projection::DirectoryScope::hubs),
            &samples,
            string(action, "query"),
            harness,
        )?;
        frame["local_candidates"] = json!(local_candidates);
        frame["local_candidate_total"] = json!(local_candidate_total);
        self.project_activity_from(&mut frame, &self.address_book(), &samples)?;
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

    fn stop_hub_recovery(&mut self, hub: &str) {
        if let Some(pending) = self
            .hubs
            .get_mut(hub)
            .and_then(|h| h.control.as_mut()?.recovery.take())
        {
            pending.cancelled.store(true, Ordering::SeqCst);
            self.retired_auth.push(pending);
        }
        // A retired credential writer must exit before a cache is moved or deleted.
        for pending in self.retired_auth.drain(..) {
            let _ = pending.worker.join();
        }
    }

    fn cancel_hub_interaction(&mut self, hub: &str) {
        let control = self.hub_control_mut(hub);
        control.login_cancelled_at = Some(Instant::now());
        if let Some(attempt) = control.login.take() {
            attempt.cancelled.store(true, Ordering::SeqCst);
            // Drain the attempt before moving or deleting its credential cache.
            drop(attempt.published.lock().unwrap_or_else(|e| e.into_inner()));
        }
    }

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
            .chain(self.session_activity.iter().flat_map(|a| a.candidates()))
            .find(|row| {
                (harness.is_null() || *harness == row["harness"])
                    && (session_id.is_null() || *session_id == row["session_id"])
                    && (listener_id.is_null() || *listener_id == row["listener_id"])
                    && ((harness.is_string() && session_id.is_string()) || listener_id.is_string())
            }))
    }

    fn set_host_name(&mut self, value: &Value) -> Result<Value, String> {
        let name = crate::core::config::validate_host_name(value)?;
        self.mutate_config(|raw| {
            if let Some(name) = name {
                raw["host_name"] = json!(name);
            } else if let Some(fields) = raw.as_object_mut() {
                fields.remove("host_name");
            }
            Ok(())
        })?;
        Ok(committed_projection(
            json!({"ok":true,"committed":true}),
            self.sync_local_host_name(name),
        ))
    }

    fn record_copied_reference(&self, value: &Value) -> Result<Value, String> {
        // The copy action carries the peer's scoped_id, not the readable alias
        // placed on the clipboard. This works even for an offline directory row.
        let scoped_id = value
            .as_str()
            .ok_or("INVALID_INPUT: scoped_id must be a string")?;
        let (hub, public_id) = scoped_id
            .split_once(':')
            .unwrap_or((&self.config.default_hub, scoped_id));
        if !matches!(resolve_explicit_hub_name(hub), Some(name) if name == hub) {
            return Err("INVALID_INPUT: Invalid Hub name in scoped_id".into());
        }
        crate::core::identity::canonical_node_id(public_id)?;
        self.record_directory_reference(hub, public_id)?;
        Ok(json!({"ok":true,"committed":true}))
    }

    fn validate_action_authority(&self, action: &Value) -> Result<(), String> {
        if let Some(expected) = action
            .get("expected_authority")
            .filter(|_| authority_bound_action(action))
        {
            if !self
                .slot(string(action, "hub"))
                .is_ok_and(|slot| self.hub_authority_matches(slot, expected))
            {
                return Err(super::mcp::STALE_HUB.into());
            }
        }
        Ok(())
    }

    fn action_binding(&self, hub: &str, action: &Value) -> Result<Value, String> {
        action_binding(&self.state, self.slot(hub)?, action)
    }

    /// Only the companion knows which projection the user acted on. Never
    /// substitute the daemon's current target for a missing capture.
    pub(super) fn validate_companion_action(&self, action: &Value) -> Result<(), String> {
        let channel_mutation =
            channel_action_kind(action) == Some(super::channels::ChannelActionKind::Mutation);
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
        let slot = self.slot(string(action, "hub"))?;
        if !self.hub_authority_matches(slot, expected) {
            return Err(super::mcp::STALE_HUB.into());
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

    fn prepare_action(
        &mut self,
        action: &Value,
        ui_generation: Option<u64>,
        recover: bool,
    ) -> Result<ToolCall, String> {
        if !action.is_object() {
            return Err("INVALID_INPUT: Action must be an object".into());
        }
        let op = string(action, "op");
        match op {
            "hub_action"
                if !matches!(
                    action["action"].as_str(),
                    Some("login" | "switch_account" | "disconnect" | "reconnect")
                ) =>
            {
                return Err("INVALID_INPUT: Unknown hub action".into())
            }
            "cli_human_device" | "set_human_device" if !action["attach"].is_boolean() => {
                return Err("INVALID_INPUT: attach must be a boolean".into())
            }
            "set_launch_at_login" if !action["enabled"].is_boolean() => {
                return Err("INVALID_INPUT: enabled must be a boolean".into())
            }
            "open_directory" | "query_directory" if action["mode"] == "activity" => {
                let hub = Self::directory_hub(action)?;
                // Supersede queued/in-flight Directory work before publishing local Activity.
                self.begin_directory_request(action);
                self.set_activity_selector(action, hub);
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
                    "close_settings" => self.active_settings_hub = None,
                    "close_directory" => {
                        self.directory_open = false;
                        self.directory_pending = None;
                    }
                    _ => self.menu_open = false,
                }
                return Ok(ToolCall::Ready(json!({"ok":true})));
            }
            _ => {}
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
                super::mcp::validate_agent_session(
                    string(action, "harness"),
                    string(action, "session_id"),
                )?;
            }
            if action["harness"] == "human" && action["session_id"] != "default" {
                return Err("INVALID_INPUT: Human session must be default".into());
            }
        }
        if !(recover || op == "setup_disconnect_all" && action["purge_data"] == true) {
            self.reload_slots()?;
        }
        self.validate_action_authority(action)?;
        if op == "set_human_device"
            && (action.get("expected_authority").is_none()
                || action.get("expected_binding").is_none()
                || !action["hub"].is_string())
        {
            return Err(
                "INVALID_INPUT: This Mac device edits require the captured Hub and local binding"
                    .into(),
            );
        }
        if (matches!(op, "cli_human_device" | "set_human_device") && action["attach"] == false)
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
                for hub in self.hubs.values_mut() {
                    hub.observations.remove(&HubWorker::Directory);
                }
                wake_daemon();
                return self.snapshot().map(ToolCall::Ready);
            }
            "open_menu" => {
                self.menu_open = true;
                self.refresh_available()?;
            }
            "cli_human_device" => {
                let slot = self.slot(&hub)?;
                let caller = json!({"harness":"human","session_id":"default","cwd":"","title":"Human","principal_id":slot.identity["principal_id"]});
                return Ok(ToolCall::Listen {
                    hub,
                    args: json!({"about":"Human"}),
                    caller,
                    expected_authority: action.get("expected_authority").cloned(),
                });
            }
            "set_human_device" => {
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
            "cli_rename" | "rename_session" => {
                let caller = if op == "cli_rename" {
                    let meta = &action["meta"];
                    let harness = string(meta, "expected_harness");
                    let session = string(meta, "expected_session_id");
                    // An explicit local title edit selects a target, not the
                    // caller. Do not ask a provider to bind the foreign shell.
                    let known = if meta["cli_cmd"] == "rename"
                        && super::mcp::validate_agent_session(harness, session).is_ok()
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
                self.mutate_config(|v| {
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
                        v["hubs"][&hub] = json!({"url":"local://"});
                    }
                    set_profile_enabled(
                        v,
                        &hub,
                        enabled,
                        self.host_server.as_ref().map(|server| server.address),
                    )
                })?;
                let maintenance = if !enabled {
                    self.cancel_hub_interaction(&hub);
                    Ok(())
                } else if op == "hub_action" && action["action"] == "reconnect" {
                    self.remove_slot(&hub)
                } else {
                    Ok(())
                };
                let reload = self.reload_slots();
                return Ok(ToolCall::Ready(committed_projection(
                    json!({"ok":true}),
                    maintenance.and(reload),
                )));
            }
            "setup_remove_hub" => {
                let hub = action_hub(action)?.to_owned();
                if hub == "local" {
                    return Err("INVALID_INPUT: Cannot remove the local hub".into());
                }
                let (mut after_default, mut remaining) = (String::new(), Map::new());
                self.mutate_config(|v| {
                    check_last_enabled_hub(v, &hub)?;
                    if let Some(h) = v["hubs"].as_object_mut() {
                        h.remove(&hub);
                    }
                    if let Some(order) = v.get_mut("hub_order").and_then(Value::as_array_mut) {
                        order.retain(|entry| entry.as_str() != Some(hub.as_str()));
                    }
                    repair_default_hub(v);
                    let (default, hubs, _) =
                        crate::plugins::try_normalize_existing_config(Some(&v.to_string()))?;
                    after_default = std::env::var("CITO_HUB")
                        .ok()
                        .filter(|h| !h.trim().is_empty())
                        .unwrap_or(default);
                    remaining = hubs;
                    Ok(())
                })?;
                let purge = self.purge_hub_state(&hub, &remaining, &after_default);
                let reload = self.reload_slots();
                let projection = match (purge, reload) {
                    (Ok(()), Ok(())) => Ok(()),
                    (Err(e), Ok(())) | (Ok(()), Err(e)) => Err(e),
                    (Err(e1), Err(e2)) => Err(format!("{e1}; {e2}")),
                };
                return Ok(ToolCall::Ready(committed_projection(
                    json!({"ok":true}),
                    projection,
                )));
            }
            "setup_reorder_hub" | "setup_set_default_hub" => {
                let hub = action_hub(action)?;
                self.mutate_config(|v| {
                    let (_, hubs, _) =
                        crate::plugins::try_normalize_existing_config(Some(&v.to_string()))?;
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
            }
            "mark_activity_read" | "clear_activity_history_protected" => {
                use crate::core::state::ActivityBulk;
                let operation = if op == "mark_activity_read" {
                    ActivityBulk::MarkRead
                } else {
                    ActivityBulk::ClearHistory
                };
                self.state
                    .apply_protected_activity(action, &self.host_id, operation)?;
                self.flush_acks();
                return Ok(ToolCall::Ready(json!({"ok":true,"committed":true})));
            }
            "ack_signals" => {
                let bulk = action["ack_all"] == true;
                self.state.acknowledge_activity(
                    action,
                    &self.activity_filter,
                    &self.host_id,
                    bulk,
                )?;
                self.flush_acks();
            }
            "copy_activity_message" | "read_activity_message" => {
                let snapshot = action
                    .get("activity_snapshot")
                    .map(|value| {
                        value
                            .as_str()
                            .ok_or("INVALID_INPUT: activity_snapshot must be a string")
                    })
                    .transpose()?;
                let row = self
                    .state
                    .activity_message(&hub, &action["signal_id"], snapshot)?;
                if op == "copy_activity_message" {
                    self.emit(json!({"op":"activity_message","request_id":action["request_id"],"message":row["message"]}));
                    return Ok(ToolCall::Ready(json!({"ok":true})));
                }
                let frame = json!({"op":"activity_message_body","ok":true,"source_op":op,"request_id":action["request_id"],"hub":hub,"signal_id":action["signal_id"],"message":row["message"]});
                self.emit(frame.clone());
                return Ok(ToolCall::Ready(frame));
            }
            "clear_activity_history" => {
                let acknowledged_count = self.state.clear_activity_history(
                    action,
                    &self.activity_filter,
                    &self.host_id,
                )?;
                self.flush_acks();
                return Ok(ToolCall::Ready(
                    json!({"ok":true,"committed":true,"acknowledged_count":acknowledged_count}),
                ));
            }
            "listen_session" => {
                // Directory candidates submit the canonical Hub. Do not fall back
                // to a different profile if that Hub is no longer available.
                let explicit_title = action.get("title").filter(|v| !v.is_null());
                if let Some(title) = explicit_title {
                    crate::core::registration::validate_title(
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
            "set_host_hub" => {
                let mut prepared = None;
                let mut applied = None;
                let result = self.mutate_config(|v| {
                    let (_, _, rest) =
                        crate::plugins::try_normalize_existing_config(Some(&v.to_string()))?;
                    let base = &rest["host_hub"];
                    v["host_hub"] = if action.get("trust").is_some()
                        && ["enabled", "port", "bind", "auth_mode", "token"]
                            .iter()
                            .all(|key| action.get(*key).is_none())
                    {
                        // No socket provisioning on a policy edit (including older,
                        // tokenless profiles that intentionally use anonymous access).
                        let mut host = base.clone();
                        host["trust"] = json!(crate::plugins::HubTrust::from_config(
                            action.get("trust"),
                            false
                        )?
                        .as_str());
                        host
                    } else {
                        apply_host_hub_patch(base, action)?
                    };
                    let settings = host_hub_server_config(&v["host_hub"])?;
                    let ephemeral = settings.as_ref().is_some_and(|(_, port, _)| *port == 0);
                    if !ephemeral {
                        validate_hub_endpoints(
                            v,
                            settings
                                .as_ref()
                                .map(|(ip, port, _)| std::net::SocketAddr::new(*ip, *port)),
                            None,
                        )?;
                    }
                    if !self.closing && !self.host_socket_unchanged(&v["host_hub"]) {
                        prepared = prepare_host_hub_server(self.host_server.as_ref(), settings)?;
                        applied = Some(v["host_hub"].clone());
                    }
                    if let Some(m) = v.as_object_mut() {
                        m.remove("hostHub");
                    }
                    if ephemeral {
                        validate_hub_endpoints(
                            v,
                            prepared
                                .as_ref()
                                .map(|s| s.address)
                                .or_else(|| self.host_server.as_ref().map(|s| s.address)),
                            None,
                        )?;
                    }
                    Ok(())
                });
                if let Err(error) = result {
                    self.host_hub_error = Some(super::HostHubError::Action(error.clone()));
                    return Err(error);
                }
                if applied.is_some() {
                    self.install_host_server(prepared);
                    self.applied_host_config = applied;
                }
                self.host_hub_error = None;
            }
            "set_global_shortcut" => {
                let value = action
                    .get("global_shortcut")
                    .ok_or("INVALID_INPUT: global_shortcut required")?;
                let shortcut = crate::core::config::GlobalShortcut::from_config(
                    (value != "default").then_some(value),
                )?;
                self.mutate_config(|raw| {
                    if action["if_default"] == true && raw.get("global_shortcut").is_some() {
                        return Ok(());
                    }
                    shortcut.write_to(raw.as_object_mut().unwrap())
                })?;
                return Ok(ToolCall::Ready(
                    json!({"ok":true,"request_id":action["request_id"]}),
                ));
            }
            "set_launch_at_login" => {
                let enabled = action["enabled"] == true;
                self.mutate_config(|raw| {
                    set_launch_at_login(
                        enabled,
                        &self.config.state_dir,
                        &self.config.home_dir,
                        &self.plugins,
                    )?;
                    crate::core::config::write_launch_at_login(
                        raw.as_object_mut().unwrap(),
                        Some(enabled),
                    );
                    Ok(())
                })?;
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
        if matches!(op, "set_host_hub" | "setup_set_default_hub") {
            let reload = self.reload_slots();
            return Ok(ToolCall::Ready(committed_projection(
                json!({"ok":true}),
                reload,
            )));
        }
        if !mutating_action(action) {
            self.push_ui_result(Some(action));
        }
        Ok(ToolCall::Ready(json!({"ok":true})))
    }

    pub(super) fn registration_targets(&self, action: &Value) -> Result<Vec<String>, String> {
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

    pub(super) fn apply_registration_edit(
        &mut self,
        action: &Value,
        hub: String,
        expected_profile: Option<&Value>,
    ) -> Result<ToolCall, String> {
        self.validate_action_authority(action)?;
        if let Some(expected) = action.get("expected_binding") {
            if *expected != self.action_binding(&hub, action)? {
                return Err(super::mcp::STALE_HUB.into());
            }
        }
        let op = string(action, "op");
        let mut detaches = Detaches::default();
        match op {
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
                        json!(format!("Removed on this Mac: {}", outcomes.len()))
                    } else {
                        json!("Stop failed. No changes were saved on this Mac.")
                    };
                    for (label, errors) in [
                        ("Local stop incomplete", local_errors),
                        ("Auto-Listen could not be turned off", policy_errors),
                    ] {
                        if !errors.is_empty() {
                            super::mcp::add_warning(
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
                    .and_then(|c| super::super::state::qualifying_activity(&c));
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
                        super::mcp::add_warning(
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
                        super::mcp::add_warning(&mut result, "warning", &format!("{hub}: {error}"));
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

    fn begin_disconnect(
        &mut self,
        purge: bool,
    ) -> Result<Option<Vec<std::thread::JoinHandle<()>>>, String> {
        self.caller_cache
            .lock()
            .map_err(|_| "Caller cache lock poisoned")?
            .clear();
        if purge {
            let logins = self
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
            self.events
                .extend(self.workers.drain().map(|(_, worker)| worker));
            self.purging = true;
            return Ok(Some(std::mem::take(&mut self.events)));
        }
        self.clear_disconnected_candidates();
        Ok(None)
    }

    fn clear_disconnected_candidates(&mut self) {
        if let Some(activity) = self.session_activity.as_mut() {
            for plugin in self.access.plugins.agent_plugins() {
                activity.remove_candidates(&plugin.id);
            }
        }
    }

    fn finish_purge(&mut self) -> Result<(), String> {
        self.updates.known = None;
        self.updates.phase = super::UpdatePhase::Idle;
        self.updates.next_check = Instant::now() + super::DaemonUpdates::INTERVAL;
        self.slots.clear();
        self.sync_activity_authorities()?;
        for hub in self.hubs.values_mut() {
            hub.channel_inventory = None;
            hub.mcp_health = None;
            hub.observations.clear();
        }
        self.active_settings_hub = None;
        self.local.shutdown_before(|| drop(self.host_server.take()));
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

#[cfg(test)]
#[test]
fn companion_listen_rejects_missing_and_replaced_authority_before_enrollment() -> Result<(), String>
{
    let mut fixture = super::event_tests::Fixture::new()?;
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
    s.mutate_config(|raw| {
        raw["hubs"]["work"]["enabled"] = json!(true);
        Ok(())
    })?;
    s.reload_slots()?;
    assert_ne!(authority, s.hub_authority(s.slot("work")?));
    assert_eq!(
        s.validate_companion_action(&listen).unwrap_err(),
        super::mcp::STALE_HUB
    );
    assert_eq!(s.action(&listen).unwrap_err(), super::mcp::STALE_HUB);
    assert_eq!(
        run_captured(&Mutex::new(&mut *s), access, &queued).unwrap_err(),
        super::mcp::STALE_HUB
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

#[cfg(test)]
#[test]
fn directory_forbidden_warnings_do_not_request_credential_refresh() -> Result<(), String> {
    use crate::core::http_boundary::OIDC_ROLE_DENIAL;
    let mut fixture = super::event_tests::Fixture::new()?;
    let mailbox = Arc::new(super::UiMailbox::default());
    fixture.service.ui = Some(mailbox.clone());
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
        assert!(!super::mcp::requires_auth_retry(&error));
        fixture.service.directory_result(
            &json!({"request_id":"search"}),
            None,
            Some(&super::projection::DirectoryScope::Resolved(vec![
                "work".into()
            ])),
            Ok(json!({"warnings":[{"hub":"work","message":error}]})),
        )?;
        assert!(!mailbox.pending.lock().unwrap().is_empty());
        let frame: Value = serde_json::from_slice(&mailbox.next().unwrap()).unwrap();
        assert_eq!(frame["op"], "directory");
        assert_eq!(frame["warning_kinds"], json!({"work":kind}), "{error}");
    }
    Ok(())
}
