#[cfg(not(test))]
use super::host_server::resolve_hosts;
use super::{
    action::{action_error_code, add_warning, committed_projection, mutating_action, STALE_HUB},
    channels::{channel_action_kind, dispatch_channel_action},
    companion_projection::correlate_receipt,
    host_hub::{admit_hub_invite, admit_invite_review},
    host_server::HostChange,
    mcp::{run_captured, Detaches, SendMode, ToolCall},
    request_shutdown, same_profile_authority, shutdown_requested, wake_daemon, ConfigSnapshot,
    DaemonService, HubAccess, HubWorker,
};
use crate::core::mcp_protocol::{self, validate_tool_input};
use crate::core::primitives::split_scoped_id;
use crate::core::primitives::{canonical_hub_endpoint, same_canonical_hub_endpoint};
use crate::core::{
    config::{
        apply_host_hub_patch, available_hub_name, configured_hub_url, hub_enabled,
        ordered_hub_names, repair_default_hub, resolve_hub_trust, same_effective_hub_config,
        same_effective_hub_config_ignoring_trust, unchanged_since_discovery, HubNameUse,
    },
    database::Connection,
    http_boundary::ErrorCode,
    identity::{resolve_explicit_hub_name, string},
};
use crate::plugins::{apply_hub_url_override, now_ms};
use crate::setup::{ensure_single_plugin_staged, SetupAction};
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod directory;
mod login;
mod prepare;
mod profiles;
mod receipts;
pub(super) use receipts::settle_publication;
mod registration;
pub(super) use directory::DirectoryRequest;
use directory::{run_directory_action, DirectoryDelivery};
pub(super) use login::{login_authority_current, InteractiveLogin, LoginRequest};
use login::{login_profile, login_session, run_login};
use profiles::{
    apply_reviewed_endpoint_spelling, check_last_enabled_hub, edited_hub, preview_hub_invite,
    save_hub_base, set_profile_enabled, HubSave, HubSaveTarget,
};
pub(super) use profiles::{
    prune_hub_aliases, remove_hub_alias_owner, repoint_hub_aliases, retire_reused_aliases,
};
use receipts::settle_action;

mod transport;
pub(super) use transport::{handle_http, respond, HttpEndpoint};

fn configured_hubs(snapshot: &ConfigSnapshot) -> Result<Map<String, Value>, String> {
    snapshot.normalized().map(|(_, hubs, _)| hubs)
}

/// A profile edit must pin disk and runtime authority through publication.
/// Wait for the config lock without service, and acquire service only at the
/// rename fence (after staging and taking the account lock). If another action
/// owns service, unwind both publication locks before trying again.
fn publish_profile_edit<S: std::borrow::BorrowMut<DaemonService>, T>(
    owner: &Mutex<S>,
    path: &Path,
    target: &Path,
    mut publish: impl FnMut(&mut dyn FnMut() -> Result<(), String>) -> Result<T, String>,
    validate: impl Fn(&DaemonService) -> Result<(), String>,
) -> Result<T, String> {
    use std::sync::TryLockError;

    let deadline = Instant::now() + Duration::from_secs(2);
    let check_wait = || {
        if shutdown_requested() {
            Err("Shutting down".into())
        } else if Instant::now() >= deadline {
            Err("UNAVAILABLE: Timed out waiting to publish Hub profile".into())
        } else {
            Ok(())
        }
    };
    loop {
        let mut held = None;
        let mut contended = false;
        let result = crate::core::config::with_config_lock_cancellable(target, check_wait, || {
            publish(&mut || {
                check_wait()?;
                if crate::support::publication_target(path)? != target {
                    return Err(STALE_HUB.into());
                }
                let mut guard = match owner.try_lock() {
                    Ok(guard) => guard,
                    Err(TryLockError::Poisoned(_)) => return Err("Daemon lock poisoned".into()),
                    Err(TryLockError::WouldBlock) => {
                        contended = true;
                        return Err("Daemon profile publication deferred".into());
                    }
                };
                validate((*guard).borrow_mut())?;
                held = Some(guard);
                Ok(())
            })
        });
        drop(held);
        if !contended {
            return result;
        }
        // Do not keep staging and syncing files while the same service action
        // owns the mutex. This observation reserves nothing; retry the CAS.
        loop {
            check_wait()?;
            match owner.try_lock() {
                Ok(_) => break,
                Err(TryLockError::Poisoned(_)) => return Err("Daemon lock poisoned".into()),
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }
}

pub(super) fn reconcile_hub_removals(service: &Mutex<DaemonService>) {
    let path = match service.try_lock() {
        Ok(s) if s.check_action(None).is_ok() => s.config.config_path.clone(),
        _ => return,
    };
    let scan = || -> Result<(), String> {
        let raw = ConfigSnapshot::read(&path)?.raw_config()?;
        let Some(pending) = raw[ConfigSnapshot::PENDING_HUB_REMOVALS].as_object() else {
            return Ok(());
        };
        let target = crate::support::publication_target(&path)?;
        let deadline = Instant::now() + Duration::from_millis(100);
        crate::core::config::with_config_lock_cancellable(
            &target,
            || {
                if shutdown_requested() || Instant::now() >= deadline {
                    return Err("Hub removal reconciliation deferred".into());
                }
                Ok(())
            },
            || {
                // Never wait for the service mutex with the config lock held.
                let Ok(mut s) = service.try_lock() else {
                    return Ok(());
                };
                s.check_action(None)?;
                for hub in pending.keys() {
                    let Some(generation) = profiles::removal_generation(&raw, hub)? else {
                        continue;
                    };
                    let fresh = ConfigSnapshot::read(&path)?;
                    if let Err(error) =
                        s.reconcile_hub_removal_locked(&fresh, &target, hub, Some(generation))
                    {
                        if action_error_code(&error) != Some(ErrorCode::StaleGeneration) {
                            eprintln!("cito Hub removal: {error}");
                        }
                    }
                }
                Ok(())
            },
        )
    };
    // A transient lock or config failure leaves the durable markers queued.
    let _ = scan();
}

fn validate_action_flags(action: &Value) -> Result<(), String> {
    for raw in [
        action,
        &action["config"],
        &action["reviewed_invite"],
        &action["changes"],
        &action["reviewed_invite"]["changes"],
    ] {
        crate::core::config::validate_hub_flags(raw)?;
    }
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
    let completion = (*guard).borrow_mut().setup.completion.clone();
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let before = *completion.0.lock().unwrap_or_else(|e| e.into_inner());
        let s = (*guard).borrow_mut();
        if let Err(error) = s.check_action(ui) {
            return Ok((guard, Err(error)));
        }
        s.refresh_setup_inspections();
        if s.setup.inspections.values().all(|e| e.worker.is_none()) {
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
    super::action::validate_request_id(action)?;
    if action["op"] == "open_settings" && ui_generation.is_some() {
        let mut s = service.lock().map_err(|_| "Daemon lock poisoned")?;
        s.validate_ui_generation(ui_generation)?;
        let result = s
            .check_action(ui_generation)
            .and_then(|()| s.subscribe_settings(action));
        drop(s);
        return match result {
            Ok(value) => {
                wake_daemon();
                Ok(value)
            }
            Err(error) => settle_action(service, action, ui_generation, Err(error), None),
        };
    }
    if let Some(generation) = ui_generation.filter(|_| {
        matches!(string(action, "op"), "open_directory" | "query_directory")
            && action["mode"] != "activity"
    }) {
        let mut s = service.lock().map_err(|_| "Daemon lock poisoned")?;
        s.validate_ui_generation(ui_generation)?;
        if let Err(error) = s
            .check_action(ui_generation)
            .and_then(|()| s.queue_directory_request(generation, action))
        {
            s.emit(json!({"op":"error","ok":false,"committed":false,"error":error,"source_op":action["op"],"request_id":action["request_id"],"hub":action["hub"],"directory_origin":"companion"}));
            return Err(error);
        }
        if s.companion
            .directory_worker
            .as_ref()
            .is_none_or(std::thread::JoinHandle::is_finished)
        {
            let service = Arc::clone(service);
            let worker = super::spawn_worker(move || {
                while let Ok(mut guard) = service.lock() {
                    let Some(request) = guard.companion.directory_pending.take() else {
                        guard.companion.directory_worker.take();
                        break;
                    };
                    drop(guard);
                    run_directory_action(&service, &request);
                }
            });
            match worker {
                Ok(worker) => s.companion.directory_worker = Some(worker),
                Err(error) => {
                    s.companion.directory_pending = None;
                    s.companion.directory_request = None;
                    s.emit(json!({"op":"error","error":error,"source_op":action["op"],"request_id":action["request_id"],"hub":action["hub"]}));
                    return Err(error);
                }
            }
        }
        return Ok(json!({"ok":true}));
    }
    if action["op"] == "hub_login_session" {
        return login_session(service, action, ui_generation);
    }
    if interactive_login(action) {
        let path = service
            .lock()
            .map_err(|_| "Daemon lock poisoned")?
            .config
            .config_path
            .clone();
        let profile = action_hub(action).and_then(|hub| LoginRequest::capture(&path, hub, action));
        return dispatch_login(service, action, ui_generation, profile);
    }
    let serial = if refreshes_setup(action) {
        Some(
            service
                .lock()
                .map_err(|_| "Daemon lock poisoned")?
                .setup
                .serial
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
    if super::action::hub_inspection(action) && (ui_generation.is_none() || result.is_ok()) {
        return result;
    }
    settle_action(service, action, ui_generation, result, None)
}

pub(super) fn dispatch_login(
    service: &Arc<Mutex<DaemonService>>,
    action: &Value,
    ui_generation: Option<u64>,
    request: Result<Arc<LoginRequest>, String>,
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
        request.as_deref().ok(),
    )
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
                .discovery
                .session_activity
                .as_mut()
                .map(|a| a.reload(&config, &plugins, &changed));
            let mut inspections = Vec::new();
            s.setup.inspections.retain(|id, entry| {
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
                s.setup.inspections.entry(id).or_default();
            }
            s.refresh_setup_inspections();
            (s.plugins.find_by_id(id).cloned(), retired, inspections)
        };
        drop(retired);
        for worker in inspections {
            let _ = worker.join();
        }
        let descriptor = descriptor.ok_or("UNSUPPORTED_HARNESS: Staged harness unavailable")?;
        let result = SetupAction::apply_for_settings(&descriptor);
        let mut s = service.lock().map_err(|_| "Daemon lock poisoned")?;
        s.invalidate_setup(id);
        let mut receipt = match result {
            Ok((reported_ok, actions)) => {
                let conflict = actions.iter().any(|action| action.status == "conflict");
                let ok = reported_ok && !conflict;
                let committed = ok || actions.iter().any(SetupAction::changed_integration);
                let outcomes: Vec<_> = actions
                    .iter()
                    .map(|action| action.settings_outcome(id))
                    .collect();
                let mut receipt = json!({"ok":ok,"committed":committed,"harness":id,"app_outcomes":outcomes,
                    "post_setup_hint":descriptor.post_setup_hint});
                if conflict {
                    receipt["error_code"] = json!("SETUP_CONFLICT");
                    receipt["error"] = json!("Existing configuration conflicts with setup.");
                } else if !reported_ok {
                    receipt["error"] = json!("Setup did not complete.");
                }
                if actions.iter().any(|action| action.status == "warning") {
                    receipt["warning"] = json!("Additional setup work could not be verified.");
                }
                receipt
            }
            // The legacy driver transport cannot tell us whether it failed
            // before writing any files or after applying a prefix.
            Err(_) => json!({"ok":false,"outcome_unknown":true,"harness":id,"app_outcomes":[],
                "error":"Setup did not report its outcome. Review the App configuration before trying again."}),
        };
        if s.refresh_available().is_err() {
            add_warning(
                &mut receipt,
                "warning",
                "App status could not be refreshed.",
            );
        }
        return Ok(receipt);
    }
    if let Some(kind) = channel_action_kind(action) {
        return dispatch_channel_action(service, action, kind, ui_generation);
    }
    execute_action(service, action, ui_generation)
}

pub(super) fn reopen_ui<S: std::borrow::BorrowMut<DaemonService>>(
    owner: &Mutex<S>,
    request_id: Option<&Value>,
    generation: Option<u64>,
    wait: Option<Duration>,
) -> Result<Value, String> {
    const UNAVAILABLE: &str = "UNAVAILABLE: UI is not connected";
    let deadline = wait.and_then(super::ui_ipc::UiDeadline::after);
    let mut guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
    let launch = (*guard).borrow_mut().companion.launch.clone();
    loop {
        let service = (*guard).borrow_mut();
        service.check_action(generation)?;
        let deadline = deadline.ok_or(UNAVAILABLE)?;
        let remaining = deadline.remaining();
        if remaining.is_zero() {
            return Err(UNAVAILABLE.into());
        }
        if let Some(mailbox) = service.companion.mailbox.clone() {
            let attached_generation = service.companion.generation;
            drop(guard);
            let handled = mailbox.reopen(request_id, attached_generation, deadline);
            let mut guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
            let service = (*guard).borrow_mut();
            service.check_action(generation)?;
            return if handled
                && !deadline.remaining().is_zero()
                && service.companion.generation == attached_generation
                && !mailbox.closed.load(Ordering::Acquire)
                && service
                    .companion
                    .mailbox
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
    super::action::validate_request_id(action)?;
    let op = string(action, "op");
    if matches!(
        op,
        "setup_save_hub" | "paste_hub_invite" | "setup_toggle_hub" | "hub_action"
    ) {
        validate_action_flags(action)?;
    }
    if op == "reopen_ui" {
        let wait = super::ui_launch_enabled().then_some(Duration::from_secs(5));
        return reopen_ui(owner, action.get("request_id"), ui, wait);
    }
    if matches!(op, "setup_toggle_hub" | "hub_action") {
        super::host_server::refresh_host(owner)?;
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
    if super::action::hub_inspection(action) {
        let hub = if action["hub"].is_null() {
            s.config.default_hub.clone()
        } else {
            action_hub(action)?.to_owned()
        };
        let path = s.config.config_path.clone();
        let profile = login_profile(&path, &hub)?;
        let slot = s
            .slots
            .get(&hub)
            .filter(|slot| {
                !slot.closed.load(Ordering::Acquire)
                    && same_profile_authority(&profile, &slot.config)
                    && ["token", "user"]
                        .iter()
                        .all(|key| profile[*key] == slot.config[*key])
            })
            .cloned();
        drop(guard);
        let result = if op == "whoami" {
            login::whoami(&hub, &profile, slot.as_ref())
        } else {
            directory::export_hub_invite(&hub, &profile, action)
        }?;
        let mut guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
        let s = (*guard).borrow_mut();
        s.check_action(ui)?;
        if login_profile(&path, &hub).as_ref() != Ok(&profile)
            || slot.as_ref().is_some_and(|old| {
                old.closed.load(Ordering::Acquire)
                    || s.slots
                        .get(&hub)
                        .is_none_or(|live| !Arc::ptr_eq(&old.closed, &live.closed))
            })
        {
            return Err(STALE_HUB.into());
        }
        if ui.is_some() {
            let mut frame = result.clone();
            frame["op"] = action["op"].clone();
            frame["request_id"] = action["request_id"].clone();
            frame["ok"] = json!(true);
            s.emit(frame);
        }
        return Ok(result);
    }
    if op == "set_host_hub" {
        drop(guard);
        let result = prepare::edit_host(owner, action, ui);
        guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
        let s = (*guard).borrow_mut();
        if s.validate_ui_generation(ui).is_err() {
            return result;
        }
        if let Err(error) = &result {
            s.host.error = Some(super::HostHubError::Action(error.clone()));
        }
        return DaemonService::finish_action(
            owner,
            guard,
            action,
            action,
            (None, Value::Null),
            None,
            result,
        );
    }
    if op == "setup_remove_hub" {
        drop(guard);
        let result = profiles::remove_hub(owner, action, ui);
        guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
        return DaemonService::finish_action(
            owner,
            guard,
            action,
            action,
            (None, Value::Null),
            None,
            result,
        );
    }
    if op == "set_launch_at_login" {
        let enabled = action["enabled"]
            .as_bool()
            .ok_or("INVALID_INPUT: enabled must be a boolean")?;
        let access = s.access.clone();
        let ingress_ui = s.companion.generation;
        drop(guard);
        let (publication, update) = access.mutate_config_with_publisher(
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
                    &access.config.state_dir,
                    &access.config.config_path,
                    &access.config.home_dir,
                    &access.plugins,
                    || {
                        let mut guard = owner.try_lock().map_err(|_| STALE_HUB)?;
                        (*guard).borrow_mut().check_action(Some(ingress_ui))?;
                        drop(guard);
                        HubAccess::publish_config(target, bytes, |_| Ok(()))
                    },
                )
            },
        )?;
        let result = settle_publication(publication, || {
            update
                .map(drop)
                .map_err(|error| format!("Login item update failed: {error}"))
        })
        .map(|mut value| {
            value["request_id"] = action["request_id"].clone();
            value
        });
        guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
        return DaemonService::finish_action(
            owner,
            guard,
            action,
            action,
            (None, Value::Null),
            None,
            result,
        );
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
        crate::support::removal_root(&s.config.state_dir, Some(&s.config.home_dir))?;
        s.check_update_reset()?;
        let dir = s.config.state_dir.clone();
        let worker = s.retire_update_check();
        s.lifecycle.fence_purge();
        drop(guard);
        if let Some(worker) = worker {
            let _ = worker.join();
        }
        let lock = crate::core::update_work::try_lock(&dir);
        guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
        let s = (*guard).borrow_mut();
        s.lifecycle.release_purge();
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
        if receipt["ok"] == false {
            return Ok(receipt); // Settlement emits the correlated failure frame.
        }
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
            admit_hub_config, apply_reviewed_automatic_auth, canonicalize_hub_aliases,
            discover_validated_hub, merge_hub_config, probe_hub_health, validate_hub_draft,
        };
        let mut invited = None;
        let mut replay = None;
        let mut rejoin = None;
        let review = action.get("reviewed_invite");
        // Only the local action may supply an enrollment choice, never invite bytes.
        let mut auto_listen = None;
        let mut expected_auth_mode = None;
        let rediscover_auth = if let Some(value) = action.get("rediscover_auth") {
            value
                .as_bool()
                .ok_or("INVALID_INPUT: rediscover_auth must be a boolean")?
        } else {
            false
        };
        if op == "setup_save_hub" {
            if let Some(value) = action.get("expected_auth_mode") {
                let Some(mode @ ("none" | "token" | "oidc")) = value.as_str() else {
                    return Err(
                        "INVALID_INPUT: expected_auth_mode must be none, token or oidc".into(),
                    );
                };
                expected_auth_mode = Some(mode);
            }
            for value in [
                action.get("auto_listen"),
                action.get("autoListen"),
                action["config"].get("autoListen"),
            ]
            .into_iter()
            .flatten()
            {
                let enabled = value
                    .as_bool()
                    .ok_or("INVALID_INPUT: Auto-listen must be a boolean")?;
                if auto_listen
                    .replace(enabled)
                    .is_some_and(|other| other != enabled)
                {
                    return Err("INVALID_INPUT: Conflicting Auto-listen choices".into());
                }
            }
        }
        if rediscover_auth
            && (op != "setup_save_hub" || review.is_some() || expected_auth_mode.is_none())
        {
            return Err("INVALID_INPUT: Automatic access requires a reviewed access mode on a manual Hub profile".into());
        }
        if action.get("reviewed_url").is_some() && (op != "setup_save_hub" || review.is_none()) {
            return Err("INVALID_INPUT: reviewed_url requires a reviewed invite".into());
        }
        let state_dir = s.config.state_dir.clone();
        let (before, base) = if op == "paste_hub_invite" || review.is_some() {
            let (raw, remote_default) = s.config_snapshot()?.invite_config()?;
            // A preview must not reload slots, start workers or publish state.
            if op == "paste_hub_invite" && action["parse_only"] == true {
                let address = s.host.server.as_ref().map(|server| server.address);
                drop(guard);
                let mut preview = preview_hub_invite(action, &raw, remote_default, &state_dir)?;
                // Parsing alone stays offline. Only the local editor can opt in to
                // an unauthenticated health check, never the clipboard payload.
                if action["resolve_auth"] == true && preview["auth_mode"] == "auto" {
                    let url = string(&preview, "url");
                    let own = super::host_hub::classify_host(url, address).or_else(|lookup| {
                        lookup.resolve_until(Instant::now() + super::host_hub::HostLookup::BUDGET)
                    })?;
                    preview["auth_mode"] = if own {
                        Value::Null
                    } else if let super::HubProbeOutcome::Healthy { auth_mode, .. } =
                        probe_hub_health(url, true)
                    {
                        json!(auth_mode)
                    } else {
                        Value::Null
                    };
                }
                guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
                let s = (*guard).borrow_mut();
                s.check_action(ui)?;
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
            let base = save_hub_base(s, &raw, action, &mut replay, &mut rejoin);
            (raw, Some(base))
        };
        // Refuse a self-invite before contacting its discovery endpoint. The
        // locked save rechecks the entire profile with the then-current port.
        let path = s.config.config_path.clone();
        let publication_target = crate::support::publication_target(&path)?;
        let address = s.host.server.as_ref().map(|server| server.address);
        drop(guard);
        let current_checks = resolve_hosts(&before, address)?;
        let mut candidate_checks = super::host_server::HostChecks::new();
        let mut check_candidate = |draft: &Value| -> Result<(), String> {
            let own = super::host_hub::classify_host(configured_hub_url(draft), address).or_else(
                |key| {
                    if let Some(own) = current_checks
                        .get(&key)
                        .or_else(|| candidate_checks.get(&key))
                    {
                        return Ok::<_, String>(*own);
                    }
                    let own =
                        key.resolve_until(Instant::now() + super::host_hub::HostLookup::BUDGET)?;
                    candidate_checks.insert(key, own);
                    Ok(own)
                },
            )?;
            if own && hub_enabled(draft) {
                return Err(super::host_hub::OWN_HUB_ERROR.into());
            }
            Ok(())
        };
        // Check the reviewed mode before credential validation or token RPCs. Reuse
        // this observation for discovery, including metadata-only saves and rejoins.
        let probe = |draft: &Value, needs_name: bool| -> Result<_, String> {
            if expected_auth_mode.is_none() && !needs_name {
                return Ok(None);
            }
            let health = probe_hub_health(
                configured_hub_url(draft),
                hub_enabled(draft) || expected_auth_mode.is_some(),
            );
            if let Some(expected) = expected_auth_mode {
                // Discovery keeps a supplied or inherited mode in preference to health.
                if !matches!(&health, super::HubProbeOutcome::Healthy { auth_mode, .. } if auth_mode == expected)
                    || (!rediscover_auth
                        && draft.get("authMode").is_some_and(|mode| mode != expected))
                {
                    return Err("STALE_GENERATION: The Hub's access mode changed or could not be confirmed. Review it again before adding.".into());
                }
            }
            Ok(Some(health))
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
                let fields = patch.as_object_mut().unwrap();
                fields.remove("expected_auth_mode");
                fields.remove("rediscover_auth");
                if rediscover_auth && fields.contains_key("authMode") {
                    return Err(
                        "INVALID_INPUT: Automatic and manual access choices cannot be combined"
                            .into(),
                    );
                }
                if let Some(enabled) = auto_listen {
                    fields.remove("auto_listen");
                    fields.insert("autoListen".into(), json!(enabled));
                }
                let choice = fields
                    .remove("trust")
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
                check_candidate(&merged)?;
                let explicit_auth = patch["authMode"].is_string();
                let metadata_edit = ["user", "autoListen", "trust", "defaultSessionScope"]
                    .iter()
                    .any(|key| merged.get(*key) != base.get(*key))
                    || edited_hub(&submitted).is_some_and(|name| {
                        submitted["name"]
                            .as_str()
                            .is_some_and(|new| !new.is_empty() && new != name)
                    });
                // A repoint discards the old visibility policy, but must still
                // validate any submitted scope against the new access mode.
                let discarded_scope = patch.get("defaultSessionScope").filter(|value| {
                    !value.is_null() && merged.get("defaultSessionScope").is_none()
                });
                if let Some(scope) = discarded_scope {
                    merged["defaultSessionScope"] = scope.clone();
                }
                if expected_auth_mode.is_some() {
                    validate_hub_draft(&mut merged)?;
                }
                let health = probe(&merged, false)?;
                if let Some(mode) = expected_auth_mode.filter(|_| rediscover_auth) {
                    apply_reviewed_automatic_auth(&mut merged, &patch, mode)?;
                }
                admit_hub_config(
                    &base,
                    merged,
                    explicit_auth,
                    submitted["reset_name"] == true || (explicit_auth && !metadata_edit),
                    health,
                )
                .map(|(mut config, warning, health)| {
                    if discarded_scope.is_some() {
                        if let Some(fields) = config.as_object_mut() {
                            fields.remove("defaultSessionScope");
                        }
                    }
                    (config, trust_choice, warning, health)
                })
            })
        } else {
            let (invite, trust_choice) = if let Some(intent) = review {
                let mut invite = admit_invite_review(intent, &before)?;
                invite.check_review(intent, &before, &state_dir)?;
                if let Some(url) = action.get("reviewed_url") {
                    apply_reviewed_endpoint_spelling(&mut invite.draft, url)?;
                }
                // Default and Prompt Guard are also local choices.
                invite.patch["set_default"] = json!(action["set_default"]
                    .as_bool()
                    .ok_or("INVALID_INPUT: Missing default Hub choice")?);
                if let Some(enabled) = auto_listen {
                    invite.draft["autoListen"] = json!(enabled);
                }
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
            check_candidate(&invite.draft)?;
            let health = probe(&invite.draft, invite.target.is_none())?;
            invited = Some(invite.resolved_name(&before, health.as_ref().and_then(|h| h.name())));
            submitted = invite.patch;
            let explicit_auth = invite.draft["authMode"].is_string();
            discover_validated_hub(invite.draft, explicit_auth, health)
                .map(|(config, warning, health)| (config, trust_choice, warning, health))
        };
        let prepared = discovered.and_then(|(config, trust_choice, warning, health)| {
            submitted["config"] = config;
            let target =
                HubSaveTarget::resolve(&submitted, &before, invited.or(rejoin), replay.as_deref())?;
            // Direct callers may omit the choice. Default only a fresh, resolved
            // Add Hub, never a rejoin, an edit, an offline guess or a CLI paste.
            if op == "setup_save_hub"
                && submitted["edit"] != true
                && before["hubs"].get(&target.name).is_none()
                && submitted["config"].get("autoListen").is_none()
                && matches!(health, super::HubProbeOutcome::Healthy { .. })
            {
                submitted["config"]["autoListen"] = json!(matches!(
                    string(&submitted["config"], "authMode"),
                    "none" | "token"
                ));
            }
            Ok((target, trust_choice, warning, health))
        });
        let resolved = prepared
            .as_ref()
            .ok()
            .map(|(target, ..)| target.name.clone());
        let disabling = submitted["config"]["autoListen"] == false;
        let source = edited_hub(&submitted).or_else(|| resolved.clone());
        // A concurrent enrollment may hold the registration lock through RPC.
        // Wait with neither lock, then capture the current state (including reset).
        let mut lock;
        let registration = loop {
            guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
            let s = (*guard).borrow_mut();
            s.check_action(ui)?;
            let Some(hub) = source.as_ref().filter(|hub| {
                submitted["config"]["autoListen"].is_boolean()
                    && prepared.is_ok()
                    && s.hub_control(hub).is_some()
            }) else {
                break None;
            };
            lock = s.state.registration_lock(hub)?;
            if let Some(held) = super::try_registration(&lock)? {
                break Some(held);
            }
            drop(guard);
            drop(lock.lock().map_err(|_| "Registration lock poisoned")?);
        };
        let s = (*guard).borrow_mut();
        if let (Some(name), Some(expected)) = (&resolved, action.get("expected_name")) {
            if op == "setup_save_hub" && action["name_explicit"] != true && expected != name {
                let result = Ok(json!({"ok":false,"committed":false,
                    "error":"The default Hub name changed. Review it before saving.",
                    "config":{"resolved_name":name}}));
                s.emit_settings_receipt(action, &result, None);
                return result;
            }
        }
        let mut detaches = Detaches::default();
        let plan = prepared.and_then(|(target, trust_choice, warning, health)| {
            if s.host.server.as_ref().map(|server| server.address) != address {
                return Err("STALE_GENERATION: Shared Hub changed during discovery; retry".into());
            }
            let current = s.raw_config()?;
            if let Some(name) = edited_hub(&submitted) {
                s.check_profile_generation(action, &current, &name)?;
            }
            if !unchanged_since_discovery(&before, &current) {
                return Err("INVALID_INPUT: Configuration changed during discovery; retry".into());
            }
            s.host.checks = current_checks;
            s.reload_current()?;
            s.host.checks.extend(candidate_checks);
            let plan = s.prepare_hub_save(
                &submitted,
                &target,
                replay.as_deref(),
                &before,
                trust_choice.as_ref(),
            )?;
            Ok((plan, target, warning, health))
        });
        let saved = match plan {
            Err(error) => Err(error),
            Ok((plan, target, warning, health)) => {
                let access = s.access.clone();
                let generation = s.companion.generation;
                let publication_ui = if ui.is_none()
                    && action.get("expected_profile_generation").is_none()
                    && address.is_none()
                    && before["host_hub"]["enabled"] != true
                    && before["hostHub"]["enabled"] != true
                {
                    None
                } else {
                    Some(generation)
                };
                drop(guard);
                let publication = publish_profile_edit(
                    owner,
                    &path,
                    &publication_target,
                    |check| {
                        plan.publish(
                            &access,
                            &publication_target,
                            &target,
                            &before,
                            review,
                            check,
                        )
                    },
                    |s| {
                        s.check_action(publication_ui)?;
                        if s.host.server.as_ref().map(|server| server.address) != address {
                            return Err(STALE_HUB.into());
                        }
                        s.check_profile_generation(
                            action,
                            &before,
                            target.original.as_deref().unwrap_or_default(),
                        )
                    },
                );
                guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
                let s = (*guard).borrow_mut();
                publication
                    .and_then(|publication| s.finish_hub_save(plan, &target, &before, publication))
                    .map(|saved| (saved, warning, health))
            }
        };
        let s = (*guard).borrow_mut();
        let result = saved.and_then(|(saved, warning, health)| {
            let maintenance = match saved {
                HubSave::Durable { maintenance } => maintenance,
                // The normal reconciler syncs an unverified rename journal
                // before moving any retained state.
                HubSave::Unverified(error) => return settle_publication(Err(error), || Ok(())),
                HubSave::Superseded(error) => return settle_publication(Ok(()), || Err(error)),
            };
            let mut receipt = json!({"ok":true});
            if let Some(warning) = warning {
                receipt["warning"] = json!(warning);
            }
            let retired =
                if let Some(hub) = source.as_ref().filter(|_| disabling && replay.is_none()) {
                    s.stop_discovery(hub);
                    s.retire_auto_listeners(hub, &mut detaches)
                } else {
                    Ok(())
                };
            drop(registration);
            let projected = maintenance.and(retired).and_then(|()| s.reload_current());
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
                    s.hub_workers
                        .hubs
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
        let result = match result {
            Ok(receipt) if !detaches.is_empty() => {
                let access = s.access.clone();
                let generation = s.companion.generation;
                drop(guard);
                let result = detaches.settle(receipt, false).execute(&access);
                guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
                if (*guard).borrow_mut().companion.generation != generation {
                    return result;
                }
                result
            }
            other => other,
        };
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
        for entry in s.setup.inspections.values_mut() {
            entry.invalidate();
        }
        let (current, inspected) = settle_setup(owner, guard, ui)?;
        inspected?;
        guard = current;
    }
    let s = (*guard).borrow_mut();
    let caller = match s.action_caller(action)? {
        prepare::ActionCaller::NotRequired => None,
        prepare::ActionCaller::Known(known) => Some(known),
        prepare::ActionCaller::Resolve(meta) => {
            s.reload_current()?;
            s.validate_action_authority(action)?;
            let ingress_ui = s.companion.generation;
            let access = s.access.clone();
            let hub = action["hub"]
                .as_str()
                .unwrap_or(&s.config.default_hub)
                .to_owned();
            drop(guard);
            let caller = access.caller(&meta, true)?;
            guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
            let s = (*guard).borrow_mut();
            s.check_action(Some(ingress_ui))?;
            s.reload_current()?;
            s.validate_action_authority(action)?;
            let current = action["hub"].as_str().unwrap_or(&s.config.default_hub);
            if current != hub
                || access.slots.get(&hub).map(|slot| &slot.authority_id)
                    != s.slots.get(&hub).map(|slot| &slot.authority_id)
                || caller.as_ref().is_some_and(|caller| {
                    let id = string(caller, "harness");
                    access
                        .plugins
                        .find_by_id(id)
                        .zip(s.plugins.find_by_id(id))
                        .is_none_or(|(before, after)| {
                            before.command != after.command
                                || before.plugin_dir != after.plugin_dir
                                || before.caller_env != after.caller_env
                        })
                })
            {
                return Err(STALE_HUB.into());
            }
            caller
        }
    };
    let s = (*guard).borrow_mut();
    // Compare the actual file across retirement even if its JSON is damaged.
    let lifecycle = matches!(op, "setup_disconnect_all" | "unlisten_all")
        .then(|| s.config_snapshot())
        .transpose()?;
    let recover = op == "setup_disconnect_all"
        || (op == "unlisten_all" && action["hub"].is_null())
            && lifecycle
                .as_ref()
                .is_some_and(|snapshot| configured_hubs(snapshot).is_err());
    let prepared =
        if matches!(op, "open_directory" | "query_directory") && action["mode"] != "activity" {
            s.reload_current().and_then(|()| {
                if s.companion.directory_request.is_none() {
                    s.companion.directory_open = true;
                }
                s.refresh_directory_discovery(action);
                s.prepare_directory_call(action)
                    .map(|(work, scope)| (work, Some(scope)))
            })
        } else {
            s.prepare_action(action, ui, recover, caller)
                .map(|work| (work, None))
        };
    let mut authority = Value::Null;
    let (result, authority_changed) = match prepared {
        Ok((ToolCall::Ready(value), _)) if op == "get_snapshot" && action["read_only"] == true => {
            return Ok(value)
        }
        Ok((ToolCall::Ready(value), _)) => (Ok(value), false),
        Err(error) => (Err(error), false),
        // The dispatcher may have reloaded a different profile since submission.
        Ok(_) if send && !s.composer_authority_current(action) => (Err(STALE_HUB.into()), true),
        Ok((work, directory_scope)) => {
            // Capture the same stamp as the displayed row before releasing the
            // service lock. A reload during work can change both epoch and slot.
            let target_hub = match &work {
                ToolCall::Send { hub, args, .. } => Some(
                    split_scoped_id(string(args, "to")).map_or(hub.as_str(), |(prefix, _)| prefix),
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
            let legacy_directory = s
                .companion
                .directory_request
                .is_none()
                .then_some(s.companion.generation);
            drop(guard);
            // UI sends publish exactly once; MCP's recovery and poll are specific to tool calls.
            let mut result = if send || matches!(work, ToolCall::HubControl { .. }) {
                work.execute(&access)
            } else if op == "setup_remove_app" {
                receipts::remove_app(owner, &access, &work, action)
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
                        || s.config_snapshot().as_ref() != Ok(before)
                        || s.slots.len() != access.slots.len()
                        || access.slots.iter().any(|(hub, old)| {
                            s.slots
                                .get(hub)
                                .is_none_or(|live| !Arc::ptr_eq(&live.closed, &old.closed))
                        })
                    {
                        break 'settle receipts::fail_after_prefix(
                            result,
                            "STALE_GENERATION: Listener retirement did not complete setup".into(),
                        );
                    }
                }
                if let (ToolCall::Find { harness, .. }, Some(scope)) = (&work, directory_scope) {
                    if stale {
                        break 'settle Err(STALE_HUB.into());
                    }
                    let publish = legacy_directory == Some(s.companion.generation)
                        && s.companion.directory_request.is_none();
                    s.find_result(
                        action,
                        harness.as_deref(),
                        &scope,
                        result,
                        DirectoryDelivery::Legacy { publish },
                    )
                } else if stale && send && result.is_err() {
                    // Retirement after dispatch does not turn a transport failure
                    // into a pre-publication rejection.
                    result
                } else if stale {
                    work.degraded(result, STALE_HUB)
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

#[cfg(test)]
thread_local! {
    static PROFILE_HOST_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn resolve_hosts(
    raw: &Value,
    address: Option<std::net::SocketAddr>,
) -> Result<super::host_server::HostChecks, String> {
    PROFILE_HOST_SCANS.set(PROFILE_HOST_SCANS.get() + 1);
    super::host_server::resolve_hosts(raw, address)
}

#[test]
fn profile_publication_yields_both_locks_and_rechecks_the_removal_journal() -> Result<(), String> {
    use std::sync::mpsc;

    let mut fixture = super::event_tests::Fixture::new()?;
    let s = &mut fixture.service;
    let hub = "old";
    let generation = "a".repeat(32);
    s.mutate_config(|raw| {
        raw[ConfigSnapshot::PENDING_HUB_REMOVALS] =
            json!({(hub): generation, "another": "b".repeat(32)});
        Ok(())
    })?;
    let path = s.config.config_path.clone();
    let target = crate::support::publication_target(&path)?;
    let before = s.raw_config()?;
    let action = json!({"op":"setup_save_hub","name":"personal","name_explicit":true,
        "config":{"url":"http://127.0.0.1:1","enabled":false,"authMode":"none"}});
    let edited = HubSaveTarget::resolve(&action, &before, None, None)?;
    let plan = s.prepare_hub_save(&action, &edited, None, &before, None)?;
    let access = s.access.clone();
    let owner = Mutex::new(s);
    let (staged, stage) = mpsc::channel();
    let (contended, contention) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let timeout = Duration::from_secs(2);
    std::thread::scope(|scope| -> Result<(), String> {
        let (owner, path, target) = (&owner, &path, &target);
        let worker = scope.spawn(move || {
            let mut first = true;
            publish_profile_edit(
                owner,
                path,
                target,
                |check| {
                    plan.publish(&access, target, &edited, &before, None, || {
                        if std::mem::take(&mut first) {
                            staged.send(()).map_err(|e| e.to_string())?;
                            resume.recv_timeout(timeout).map_err(|e| e.to_string())?;
                            let result = check();
                            contended.send(result.is_err()).map_err(|e| e.to_string())?;
                            result
                        } else {
                            check()
                        }
                    })
                },
                |s| s.check_action(None),
            )
        });
        stage.recv_timeout(timeout).map_err(|e| e.to_string())?;
        let mut s = owner.try_lock().map_err(|e| e.to_string())?;
        release.send(()).map_err(|e| e.to_string())?;
        assert!(contention
            .recv_timeout(timeout)
            .map_err(|e| e.to_string())?);
        crate::core::config::with_config_lock_cancellable(
            target,
            {
                let deadline = Instant::now() + timeout;
                move || {
                    (Instant::now() < deadline)
                        .then_some(())
                        .ok_or("Config lock not released".into())
                }
            },
            || {
                let snapshot = ConfigSnapshot::read(path)?;
                s.reconcile_hub_removal_locked(&snapshot, target, hub, Some(&generation))
            },
        )?;
        drop(s);
        worker.join().unwrap()?.map_err(|e| e.to_string())?;
        Ok(())
    })?;
    let saved = owner.into_inner().unwrap().raw_config()?;
    assert_eq!(
        saved[ConfigSnapshot::PENDING_HUB_REMOVALS],
        json!({"another": "b".repeat(32)})
    );
    assert_eq!(saved["hubs"]["personal"]["enabled"], false);
    Ok(())
}

#[test]
fn profile_save_scans_saved_endpoints_once_and_admits_a_changed_candidate() -> Result<(), String> {
    let mut fixture = super::event_tests::Fixture::new()?;
    let service = &mut fixture.service;
    service.action(
        &json!({"op":"set_host_hub","enabled":true,"bind":"127.0.0.1","port":0,"auth_mode":"none"}),
    )?;
    let port = service
        .host
        .server
        .as_ref()
        .ok_or("No shared listener")?
        .port();
    let self_url = format!("http://127.0.0.1:{port}");
    service.action(
        &json!({"op":"setup_save_hub","name":"personal","name_explicit":true,
        "config":{"url":self_url,"enabled":false,"authMode":"none"}}),
    )?;
    let save = |service: &mut DaemonService, config| {
        PROFILE_HOST_SCANS.set(0);
        let result = service.action(&json!({"op":"setup_save_hub","edit":true,
            "original_name":"personal","config":config}));
        assert_eq!(PROFILE_HOST_SCANS.get(), 1);
        result
    };
    assert_eq!(
        save(service, json!({"autoListen":false}))?["committed"],
        true
    );
    // A new hostname at the listener port is not in the saved observation set.
    let candidate = format!("http://localhost:{port}/new");
    assert_eq!(
        save(service, json!({"url":candidate,"enabled":true})).unwrap_err(),
        super::host_hub::OWN_HUB_ERROR
    );
    assert_eq!(service.raw_config()?["hubs"]["personal"]["url"], self_url);
    let endpoint = "http://127.0.0.1:1";
    assert_eq!(save(service, json!({"url":endpoint}))?["committed"], true);
    assert_eq!(service.raw_config()?["hubs"]["personal"]["url"], endpoint);
    Ok(())
}

#[test]
fn add_hub_resolves_auto_listen_after_discovery_and_preserves_edits() -> Result<(), String> {
    use super::{event_tests::Fixture, tests::serve_responses};
    use std::net::TcpListener;

    let mut fixture = Fixture::new()?;
    let service = &mut fixture.service;
    for invalid in [json!("false"), json!(true)] {
        let result = service.action(&json!({"op":"setup_save_hub","auto_listen":invalid,
            "config":{"url":"https://hub.example.com","enabled":false,"autoListen":false}}));
        assert!(result.unwrap_err().contains("Auto-listen"));
    }
    for mode in ["none", "token", "oidc"] {
        for reviewed in [false, true] {
            for choice in [None, Some(false), Some(true)] {
                let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                let name = format!(
                    "{mode}-{reviewed}-{}",
                    choice.map_or("default", |on| if on { "on" } else { "off" })
                );
                let url = format!("http://{}/{name}", listener.local_addr().unwrap());
                let mut draft = json!({"url":url,"name":name});
                if mode == "token" {
                    draft["token"] = json!("shared-key");
                }
                let mut action = if reviewed {
                    draft["autoListen"] = json!(mode == "oidc");
                    let input = if mode == "none" {
                        url.clone()
                    } else {
                        draft.to_string()
                    };
                    let mut intent = json!({"op":"paste_hub_invite","parse_only":true,"invite":input,"changes":{}});
                    let preview = service.action(&intent)?;
                    assert_eq!(preview["config"]["auth_mode"], "auto");
                    intent["revision"] = preview["config"]["review"]["revision"].clone();
                    json!({"op":"setup_save_hub","reviewed_invite":intent,"set_default":false})
                } else {
                    draft["op"] = json!("setup_save_hub");
                    draft["name_explicit"] = json!(true);
                    draft
                };
                if let Some(enabled) = choice {
                    let field = if reviewed {
                        "auto_listen"
                    } else {
                        "autoListen"
                    };
                    action[field] = json!(enabled);
                    action["expected_auth_mode"] = json!(mode);
                }
                let health = (
                    200,
                    json!({"ok":true,"name":name,"auth_mode":mode,"oidc":{"issuer":"https://id.example.com","client_id":"client"}}),
                );
                let server = if mode == "token" {
                    serve_responses(listener, [health, (200, json!({"ok":true,"result":{}}))])
                } else {
                    serve_responses(listener, [health])
                };
                let saved = service.action(&action);
                server.join().unwrap()?;
                assert_eq!(saved?["committed"], true);
                let expected = choice.unwrap_or(mode != "oidc");
                let profile = &service.raw_config()?["hubs"][&name];
                assert_eq!(profile["authMode"], mode);
                assert!(profile.get("expected_auth_mode").is_none());
                assert_eq!(profile["autoListen"], expected, "{name}");
                service.action(
                    &json!({"op":"setup_save_hub","edit":true,"original_name":name,"user":"bob"}),
                )?;
                assert_eq!(service.raw_config()?["hubs"][&name]["autoListen"], expected);
            }
        }
    }
    Ok(())
}

fn authority_bound_action(action: &Value) -> bool {
    (action["op"] == "rename_session"
        && (action["hub"].is_string()
            || action.get("expected_authority").is_some()
            || action.get("expected_binding").is_some()))
        || matches!(
            string(action, "op"),
            "listen_session"
                | "unlisten_session"
                | "unlisten_all"
                | "set_auto_listen"
                | "set_listen_mode"
                | "set_human_device"
                | "set_device_host_name"
                | "control"
                | "approval_decide"
                | "management_policy"
                | "session_grants"
                | "human_inbox_update"
                | "set_scope"
        )
}

impl DaemonService {
    pub(super) fn check_action(&self, ui: Option<u64>) -> Result<(), String> {
        self.validate_ui_generation(ui)?;
        if self.host.draining {
            return Err("UNAVAILABLE: Shared Hub is restarting".into());
        }
        if self.lifecycle.purge_in_flight() {
            return Err("STATE_ERROR: Local data reset in progress".into());
        }
        if self.lifecycle.is_closing() || shutdown_requested() {
            return Err("Shutting down".into());
        }
        Ok(())
    }

    pub fn action(&mut self, action: &Value) -> Result<Value, String> {
        execute_action(&Mutex::new(self), action, None)
    }

    fn set_host_name(&mut self, value: &Value) -> Result<Value, String> {
        let name = crate::core::config::validate_host_name(value)?;
        let publication = self.mutate_config_outcome(|raw| {
            if let Some(name) = name {
                raw["host_name"] = json!(name);
            } else if let Some(fields) = raw.as_object_mut() {
                fields.remove("host_name");
            }
            Ok(())
        })?;
        receipts::settle_publication(publication, || self.sync_local_host_name(name))
    }

    fn record_copied_reference(&self, value: &Value) -> Result<Value, String> {
        // The copy action carries the peer's scoped_id, not the readable alias
        // placed on the clipboard. This works even for an offline directory row.
        let scoped_id = value
            .as_str()
            .ok_or("INVALID_INPUT: scoped_id must be a string")?;
        let (hub, public_id) =
            split_scoped_id(scoped_id).unwrap_or((&self.config.default_hub, scoped_id));
        if !crate::core::primitives::valid_saved_hub_name(hub) {
            return Err("INVALID_INPUT: Invalid Hub name in scoped_id".into());
        }
        crate::core::identity::canonical_node_id(public_id)?;
        self.record_directory_reference(hub, public_id)?;
        Ok(json!({"ok":true,"committed":true}))
    }
}
