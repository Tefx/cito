use super::action::{cleanup_warning, SetupAction};
use super::app_bundle::resolve_app_bundle_path;
use super::integration::IntegrationRemoval;
use super::login_item::remove_login_item;
use crate::core::{
    config::{read_normalized_config, ConfigSnapshot},
    http_boundary, presentation,
    session_activity::SessionActivity,
    state::LocalState,
};
use crate::plugins::{LoadedPlugins, RELOCATION_LOCK};
use crate::support::{removal_root, removal_subdir, remove_except, FileLock};
use serde_json::{json, Map, Value};
use std::{
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) fn daemon_control_config(
    state_dir: &Path,
    config_path: &Path,
    home_dir: &Path,
    recovery: Option<&ConfigSnapshot>,
) -> Result<crate::plugins::NativeConfig, String> {
    let (default_hub, _, rest) = match recovery {
        Some(before) => before
            .normalized()
            .unwrap_or_else(|_| ("local".into(), Map::new(), before.recovery_object())),
        None => read_normalized_config(config_path)?,
    };
    // Setup can repair a profile with an invalid saved port using an explicit control endpoint.
    let endpoint = env::var("CITO_DAEMON_PORT").ok();
    let endpoint = endpoint.as_deref().filter(|s| !s.trim().is_empty());
    let daemon_port = match crate::support::resolve_daemon_port(
        endpoint,
        rest.get("daemonPort").filter(|_| endpoint.is_none()),
    ) {
        Err(_) if recovery.is_some() && endpoint.is_none() => crate::support::DEFAULT_DAEMON_PORT,
        port => port?,
    };
    Ok(crate::plugins::NativeConfig {
        state_dir: state_dir.to_path_buf(),
        config_path: config_path.to_path_buf(),
        home_dir: home_dir.to_path_buf(),
        daemon_port,
        user: String::new(),
        default_hub,
    })
}

// A serving daemon and offline cleanup must exclude each other through settlement.
pub(in crate::core) fn acquire_daemon_owner(state_dir: &Path) -> Result<FileLock, String> {
    FileLock::try_acquire_exclusive(&state_dir.join("daemon.lock"))?
        .ok_or_else(|| "Daemon owner lock is held".into())
}

fn unlink(path: &Path) -> Result<(), String> {
    crate::core::update_work::if_present(fs::remove_file(path))
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn remove_matching_files(dir: &Path, matches: impl Fn(&str) -> bool) -> Result<(), String> {
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if entry.file_name().to_str().is_some_and(&matches) {
            unlink(&entry.path())?;
        }
    }
    Ok(())
}

fn owned_token(name: &str) -> bool {
    let Some(hub) = name
        .strip_prefix("oidc-token-")
        .and_then(|name| name.strip_suffix(".json"))
    else {
        return false;
    };
    // Recognize both legacy literal names and the current escaped spelling.
    crate::core::primitives::validate_hub_name(hub)
        || crate::core::login::cache_path(Path::new(""), &hub.replace('.', ""))
            .is_ok_and(|path| path.as_os_str() == name)
}

fn owned_update_temp(name: &str) -> bool {
    name.strip_prefix(crate::core::update_work::CACHE)
        .is_some_and(|suffix| suffix.starts_with(".tmp-") && crate::support::owned_sidecar(suffix))
}

pub(in crate::core) fn purge_database_files(dir: &Path) -> Result<(), String> {
    remove_matching_files(dir, is_sqlite_data)
}

pub(in crate::core) fn finish_data_purge(
    config: &crate::plugins::NativeConfig,
    database: Result<(), String>,
) -> Result<(), String> {
    let (dir, dedicated) = removal_root(&config.state_dir, Some(&config.home_dir))?;
    let tokens = remove_matching_files(&dir, owned_token);
    let activity = if dedicated {
        match fs::remove_dir_all(dir.join("activity")) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!(
                "STATE_ERROR: Cannot remove session activity metadata: {error}"
            )),
        }
    } else {
        Ok(())
    };
    let errors: Vec<_> = [database, tokens, activity, purge_update(&dir, dedicated)]
        .into_iter()
        .filter_map(Result::err)
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

/// Record a cleanup failure only after the configuration reset has committed.
pub(in crate::core) fn purge_failure(receipt: &mut Value, detail: &str) {
    receipt["ok"] = json!(false);
    receipt["committed"] = json!(true);
    receipt["error"] = json!(format!(
        "RESET_INCOMPLETE: Configuration reset committed; {detail}"
    ));
}

fn is_sqlite_data(name: &str) -> bool {
    ["state.sqlite", "hub.sqlite"].iter().any(|db| {
        matches!(
            name.strip_prefix(*db),
            Some("" | "-wal" | "-shm" | "-journal")
        )
    })
}

fn purge_update(dir: &Path, dedicated: bool) -> Result<(), String> {
    use crate::core::update_work::{CACHE, LOCK};
    if dedicated {
        return crate::core::update_work::purge_locked(dir);
    }
    remove_matching_files(dir, owned_update_temp)
        .and(unlink(&dir.join(CACHE)))
        .and(unlink(&dir.join(LOCK)))
}

fn retire_offline(
    config: &crate::plugins::NativeConfig,
    plugins: &LoadedPlugins,
    stop_policy: bool,
) -> Result<Vec<SetupAction>, String> {
    let dir = &config.state_dir;
    if !dir
        .join("state.sqlite")
        .try_exists()
        .map_err(|e| e.to_string())?
    {
        return Ok(Vec::new());
    }
    let state = LocalState::open(dir)?;
    let retired = state.db.transaction(|db| {
        // Capture detaches and settle queued wakes before changing their listener cohort.
        db.execute("INSERT INTO pending_hub_detaches(hub,listener_id,hub_url)
                    SELECT hub,listener_id,hub_url FROM local_listeners
                    WHERE status='ACTIVE' AND harness<>'human' AND COALESCE(hub_url,'')<>''
                    ON CONFLICT(hub,listener_id) DO UPDATE SET hub_url=excluded.hub_url", &[])?;
        db.execute("UPDATE local_signals SET state='STORED_PASSIVE',held_reason='unlistened',dispatcher_token=NULL
                    WHERE state IN ('RECEIVED','DISPATCHING') AND EXISTS (
                        SELECT 1 FROM local_listeners l WHERE l.hub=local_signals.hub AND l.listener_id=local_signals.listener_id
                        AND l.status='ACTIVE' AND l.harness<>'human' AND local_signals.binding_generation<=l.binding_generation)", &[])?;
        db.execute("DELETE FROM wake_retries WHERE (hub,listener_id) IN (
                    SELECT hub,listener_id FROM local_listeners WHERE status='ACTIVE' AND harness<>'human')", &[])?;
        let retired = db.query("SELECT harness,session_id,endpoint_pid FROM local_listeners
                                WHERE status='ACTIVE' AND harness<>'human'
                                ORDER BY binding_generation DESC,hub,listener_id", &[])?;
        db.execute("UPDATE local_listeners SET status='UNLISTENED',updated_at=?,retirement_reason='disconnected',dispatcher_token=NULL,lease_until_ms=0
                    WHERE status='ACTIVE' AND harness<>'human'", &[json!(crate::plugins::now_ms())])?;
        if stop_policy {
            db.execute("UPDATE local_listeners SET user_stopped=1,retirement_reason=NULL
                        WHERE harness<>'human' AND status NOT IN ('FENCED_INACTIVE','ACTIVE')
                          AND (user_stopped!=1 OR retirement_reason IS NOT NULL)", &[])?;
        }
        Ok(retired)
    })?;
    if retired.is_empty() {
        return Ok(Vec::new());
    }
    let mut warnings = vec![cleanup_warning(
        "cito",
        dir,
        "Local bindings stopped; Hub detach could not be confirmed offline",
    )];
    // Settle only the newly retired endpoints before removing their drivers.
    if let Err(error) = SessionActivity::new(config, plugins).clear_retired_badges(&retired) {
        warnings.push(cleanup_warning(
            "cito",
            dir,
            &format!("Badge cleanup failed: {error}"),
        ));
    }
    Ok(warnings)
}

// Match unlisten_all's local policy even when there is no daemon or no active
// binding. Keep the raw profile fields intact, including credentials and aliases.
fn stop_auto_listen(before: &ConfigSnapshot, target: &Path) -> Result<(), String> {
    let (_, configured, _) = before.normalized()?;
    let mut enabled = configured
        .iter()
        .filter(|(_, hub)| hub["autoListen"] == true)
        .peekable();
    if enabled.peek().is_none() {
        return Ok(());
    }
    let mut raw = before.raw_config()?;
    let saved = raw.as_object().ok_or("Expected config object")?;
    crate::plugins::validate_saved_profile_for_mutation(&configured, saved)?;
    for (name, _) in enabled {
        raw["hubs"][name]["autoListen"] = json!(false);
    }
    let bytes = serde_json::to_vec_pretty(&raw).map_err(|error| error.to_string())?;
    crate::support::atomic_write_target(target, &bytes, Some(0o600), || Ok(()))?;
    Ok(())
}

pub(in crate::core) fn validate_purge_target(
    config: &crate::plugins::NativeConfig,
    target: &Path,
) -> Result<(), String> {
    let (state, dedicated) = removal_root(&config.state_dir, Some(&config.home_dir))?;
    let deletes_config = |path: &Path| {
        // Integration removal can also clear Cito's activity ledgers.
        path.starts_with(state.join("activity"))
            || (dedicated && path.starts_with(state.join(crate::core::update_work::WORK)))
            || path == state.join(crate::core::update_work::CACHE)
            || path == state.join(crate::core::update_work::LOCK)
            || (path.parent() == Some(&state)
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        is_sqlite_data(name) || owned_token(name) || owned_update_temp(name)
                    }))
    };
    let mut deletes_alias = false;
    crate::support::profile_target(&config.config_path, |p| deletes_alias |= deletes_config(p))?;
    if deletes_alias || deletes_config(target) {
        return Err("Config path conflicts with local data to purge".into());
    }
    Ok(())
}

/// Called with the profile config lock held. Report login item failures as
/// post-commit cleanup warnings; a stale item must not prevent recovery.
pub(in crate::core) fn reset_purge_config(
    config: &crate::plugins::NativeConfig,
    before: &ConfigSnapshot,
    target: &Path,
    plugins: &LoadedPlugins,
) -> Result<Option<SetupAction>, String> {
    validate_purge_target(config, target)?;
    {
        let _publication = crate::core::login::ACCOUNT_PUBLICATION
            .lock()
            .map_err(|_| "Login lock poisoned")?;
        let mut recovered = before.recovery_object();
        let invalid_user = recovered.get("user").is_some_and(|user| {
            !user.is_null()
                && !user
                    .as_str()
                    .is_some_and(crate::core::config::validate_user)
        });
        if invalid_user {
            // The canonical reset retains profile-wide settings. Repair only the
            // invalid identity it would otherwise copy into the reset config.
            before.check_current(&config.config_path)?;
            if crate::support::publication_target(&config.config_path)? != target {
                return Err("STALE_GENERATION: Configuration target changed during reset".into());
            }
            recovered.remove("user");
            let bytes = serde_json::to_vec_pretty(&recovered).map_err(|error| error.to_string())?;
            crate::support::atomic_write_target(target, &bytes, Some(0o600), || Ok(()))?;
            ConfigSnapshot::Read(bytes).reset_hubs_locked(&config.config_path, target)?;
        } else {
            before.reset_hubs_locked(&config.config_path, target)?;
        }
    }
    Ok(remove_login_item(
        &config.state_dir,
        &config.config_path,
        &config.home_dir,
        plugins,
    )
    .err()
    .map(|error| {
        cleanup_warning(
            "cito",
            &config.state_dir,
            &format!("Login item removal failed: {error}"),
        )
    }))
}

pub(super) fn disconnect_offline(
    config: &crate::plugins::NativeConfig,
    before: &ConfigSnapshot,
    target: &Path,
    purge: bool,
) -> Result<Value, String> {
    if purge {
        validate_purge_target(config, target)?;
    }
    let dir = &config.state_dir;
    let _update = purge
        .then(|| crate::core::update_work::try_lock(dir))
        .transpose()?;
    let _owner = acquire_daemon_owner(dir)?;
    // An absent matching health response can also mean a foreign or unhealthy listener.
    let _endpoint = std::net::TcpListener::bind(("127.0.0.1", config.daemon_port))
        .map_err(|e| format!("Cannot reserve daemon endpoint for disconnect: {e}"))?;
    crate::core::config::with_config_lock(target, || {
        before.check_current(&config.config_path)?;
        if crate::support::publication_target(&config.config_path)? != target {
            return Err("STALE_GENERATION: Configuration target changed during disconnect".into());
        }
        let plugins = crate::plugins::load_plugins_readonly(dir);
        let mut actions = if purge {
            reset_purge_config(config, before, target, &plugins)?
                .into_iter()
                .collect()
        } else {
            retire_offline(config, &plugins, false)?
        };
        actions.extend(IntegrationRemoval::preflight(&plugins).apply_for_profile(
            &config.state_dir,
            &config.config_path,
            &config.home_dir,
        ));
        let warnings: Vec<_> = actions
            .iter()
            .filter(|action| action.status == "warning")
            .map(|action| format!("{}: {}", action.target, action.detail))
            .collect();
        let mut receipt = json!({"ok":true,"committed":true});
        if !warnings.is_empty() {
            receipt["warning"] = json!(warnings.join("; "));
            receipt["warnings"] = json!(warnings);
        }
        if purge {
            if let Err(error) = finish_data_purge(config, purge_database_files(dir)) {
                purge_failure(&mut receipt, &format!("local data purge failed: {error}"));
            }
        }
        Ok(receipt)
    })
}

pub fn uninstall_setup_native(
    state_dir: &Path,
    config_path: &Path,
    home_dir: &Path,
    plugins: &LoadedPlugins,
    purge_data: bool,
) -> Result<(String, Vec<SetupAction>), String> {
    let (state, dedicated) = removal_root(state_dir, Some(home_dir))?;
    super::staging::check_staging_paths(&state)?;
    let resolved_config = crate::support::publication_target(config_path)?;
    let (config_targets, staging, keep) =
        uninstall_paths(&state, &resolved_config, purge_data && dedicated)?;
    let mut before = ConfigSnapshot::read(config_path)?;
    let config = daemon_control_config(&state, config_path, home_dir, Some(&before))?;
    let _relocating =
        crate::support::FileLock::try_acquire_exclusive(&state.join(RELOCATION_LOCK))?
            .ok_or("Application relocation in progress; try uninstall again after it finishes")?;
    let _updating = crate::core::update_work::try_lock(&state)?;
    let default_hub = config.default_hub.clone();
    let mut actions = Vec::new();
    if let Some(health) = crate::plugins::probe_daemon_health(&config) {
        // Reject a forged health response before sending an authenticated control
        // request. stop_daemon independently revalidates immediately before SIGTERM.
        crate::plugins::verify_daemon_process(health.pid)?;
        before.check_current(config_path)?;
        if purge_data {
            // Recovery cannot depend on a request that reads or writes SQLite.
            actions.push(cleanup_warning(
                "cito",
                state_dir,
                "Hub detach was not confirmed before data purge",
            ));
        } else {
            let response = config.post_json(
                "/control",
                r#"{"op":"unlisten_all"}"#,
                Duration::from_millis(5000),
            )?;
            let receipt: Value = serde_json::from_str(&response.body)
                .map_err(|_| "Invalid daemon unlisten_all receipt; uninstall aborted")?;
            if response.status == 200 && receipt["ok"] == true {
                let stop = removal_action(
                    "cito",
                    state_dir,
                    &receipt,
                    "Stop this host's agent listeners",
                );
                if stop.status == "warning" {
                    actions.push(stop);
                }
            } else if let Some(error) = deferred_detach(response.status, &receipt) {
                actions.push(cleanup_warning("cito", state_dir, error));
            } else {
                let error = receipt["error"]
                    .as_str()
                    .unwrap_or("Daemon refused unlisten_all");
                return Err(format!("Uninstall aborted: {error}"));
            }
            // unlisten_all can persist Auto-Listen Off. Fence host cleanup against
            // subsequent writers using the generation returned to disk by that operation.
            before = ConfigSnapshot::read(config_path)?;
        }
        crate::plugins::stop_daemon(&config, &health)?;
    }

    let _owner = acquire_daemon_owner(&state)?;
    let remove = || {
        let _staging = crate::support::FileLock::acquire(&staging)?;
        let (current, still_dedicated) = removal_root(state_dir, Some(home_dir))?;
        if current != state || (dedicated && !still_dedicated) {
            return Err("Cito state directory changed during uninstall".into());
        }
        before.check_current(config_path)?;
        if crate::support::publication_target(config_path)? != resolved_config {
            return Err("STALE_GENERATION: Configuration target changed during uninstall".into());
        }
        let mut keep = keep;
        if !purge_data {
            keep.extend(crate::support::profile_keep(config_path, &state)?);
            keep.extend([resolved_config.clone(), state.join("activity")]);
        }
        if !purge_data {
            actions.extend(retire_offline(&config, plugins, true)?);
            if let Err(error) = stop_auto_listen(&before, &resolved_config) {
                actions.push(cleanup_warning(
                    "cito",
                    config_path,
                    &format!("Auto-Listen could not be turned off: {error}"),
                ));
            }
        }
        actions.extend(IntegrationRemoval::preflight(plugins).apply_for_profile(
            state_dir,
            config_path,
            home_dir,
        ));

        // Keep paths use physical parent directories, but retain symlink leaves.
        #[cfg(target_os = "macos")]
        let physical_leaf = |p: &Path| -> Result<PathBuf, String> {
            Ok(
                fs::canonicalize(p.parent().ok_or("Missing parent directory")?)
                    .map_err(|e| e.to_string())?
                    .join(p.file_name().ok_or("Missing filename")?),
            )
        };
        match remove_login_item(state_dir, config_path, home_dir, plugins) {
            Ok(Some(path)) => actions.push(SetupAction {
                target: "cito".to_string(),
                path: path.to_string_lossy().to_string(),
                status: "updated".to_string(),
                backup_path: None,
                detail: "Removed login item".to_string(),
            }),
            Ok(None) => (),
            Err(error) => actions.push(cleanup_warning(
                "cito",
                state_dir,
                &format!("Login item removal failed: {error}"),
            )),
        }

        if dedicated {
            for (sub, label) in [
                ("bin", "Removed CLI shims directory"),
                ("runtime", "Removed staged runtime files"),
                ("sockets", "Removed local sockets directory"),
            ] {
                let dir = state.join(sub);
                if dir.exists() && remove_except(&dir, &keep).map_err(|e| e.to_string())? {
                    actions.push(SetupAction {
                        target: "cito".to_string(),
                        path: dir.to_string_lossy().to_string(),
                        status: "updated".to_string(),
                        backup_path: None,
                        detail: label.to_string(),
                    });
                }
            }
            for p in &plugins.plugins {
                if matches!(
                    p.id.as_str(),
                    "plugins"
                        | "bin"
                        | "runtime"
                        | "sockets"
                        | "host-id"
                        | "activity"
                        | "update-work"
                        | "applications"
                        | "library"
                ) {
                    continue;
                }
                let dir = state.join(&p.id);
                match remove_except(&dir, &keep) {
                    Ok(true) => actions.push(SetupAction {
                        target: p.id.clone(),
                        path: dir.to_string_lossy().into_owned(),
                        status: "updated".into(),
                        backup_path: None,
                        detail: "Removed plugin runtime data".into(),
                    }),
                    Ok(false) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => actions.push(cleanup_warning(&p.id, &dir, &error.to_string())),
                }
            }
        } else if removal_subdir(&state, Path::new("bin"))? {
            for (name, script) in super::staging::cli_shims(&state)? {
                let path = state.join("bin").join(name);
                if keep.contains(&path) {
                    continue;
                }
                match fs::symlink_metadata(&path) {
                    Ok(meta) if super::staging::matches_cli_shim(&path, &meta, &script) => {
                        unlink(&path)?;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                    _ => actions.push(cleanup_warning(
                        "cito",
                        &path,
                        "Preserved unverified CLI shim on a shared state directory",
                    )),
                }
            }
        }

        // A headless installation cannot establish ownership of a macOS bundle.
        #[cfg(not(target_os = "macos"))]
        if dedicated {
            keep.push(resolve_app_bundle_path(None, &state)?);
        }
        #[cfg(target_os = "macos")]
        let app_targets = [
            resolve_app_bundle_path(None, state_dir)?,
            resolve_app_bundle_path(None, home_dir)?,
        ];
        #[cfg(target_os = "macos")]
        for (index, app_target) in app_targets.iter().enumerate() {
            if app_targets[..index].contains(app_target)
                || app_target.parent().is_some_and(Path::is_symlink)
            {
                continue;
            }
            let is_symlink = fs::symlink_metadata(app_target)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false);
            if is_symlink {
                if keep.contains(&physical_leaf(app_target)?) {
                    continue;
                }
                fs::remove_file(app_target).map_err(|e| e.to_string())?;
                actions.push(SetupAction {
                    target: "cito".to_string(),
                    path: app_target.to_string_lossy().to_string(),
                    status: "updated".to_string(),
                    backup_path: None,
                    detail: format!("Removed {} symlink", app_target.display()),
                });
            } else if purge_data && app_target.exists() {
                let path = physical_leaf(app_target)?;
                let _lock = super::bundle_install::lock_destination(path.parent().unwrap())?;
                if let Err(error) = super::bundle_install::managed_target(&path) {
                    actions.push(cleanup_warning("cito", &path, &error));
                    keep.push(path);
                    continue;
                }
                if keep.iter().any(|retained| retained.starts_with(&path)) {
                    continue;
                }
                fs::remove_dir_all(&path).map_err(|e| e.to_string())?;
                actions.push(SetupAction {
                    target: "cito".to_string(),
                    path: app_target.to_string_lossy().to_string(),
                    status: "updated".to_string(),
                    backup_path: None,
                    detail: format!("Removed {}", app_target.display()),
                });
            }
        }
        if purge_data {
            let config_path = resolved_config.as_path();
            if let Some(parent) = config_path.parent() {
                if let Some(cname) = config_path.file_name().and_then(|s| s.to_str()) {
                    if parent.exists() {
                        for entry in fs::read_dir(parent).map_err(|e| e.to_string())? {
                            let entry = entry.map_err(|e| e.to_string())?;
                            let fname = entry.file_name().to_string_lossy().into_owned();
                            if fname == format!("{cname}.cito.lock")
                                || fname
                                    .strip_prefix(cname)
                                    .is_some_and(crate::support::owned_sidecar)
                                    && entry.file_type().is_ok_and(|t| t.is_file())
                            {
                                fs::remove_file(entry.path()).map_err(|e| e.to_string())?;
                            }
                        }
                    }
                }
            }
            if !dedicated || !config_path.starts_with(&state) {
                unlink(config_path)?;
            }
            if dedicated {
                // Do not recurse into a failed updater mount or unlink its active lock early.
                let work = crate::core::update_work::clear_work(&state);
                let cleanup = remove_except(&state, &keep).map_err(|e| e.to_string());
                work.and(cleanup)?;
                unlink(&state.join(crate::core::update_work::LOCK))?;
            } else {
                let removed = remove_matching_files(&state, |name| {
                    is_sqlite_data(name)
                        || owned_token(name)
                        || matches!(name, "host-id" | "daemon.secret")
                });
                removed.and(purge_update(&state, false))?;
            }
            actions.push(SetupAction {
                target: "cito".to_string(),
                path: state_dir.to_string_lossy().to_string(),
                status: "updated".to_string(),
                backup_path: None,
                detail: "Removed local data while retaining ownership and writer locks".to_string(),
            });
        }

        Ok((default_hub, actions))
    };
    crate::core::config::with_config_lock_mode(&config_targets[0], false, || {
        match config_targets.get(1) {
            Some(other) => crate::core::config::with_config_lock_mode(other, false, remove),
            None => remove(),
        }
    })
}

fn uninstall_paths(
    state: &Path,
    config: &Path,
    sweep: bool,
) -> Result<(Vec<PathBuf>, PathBuf, Vec<PathBuf>), String> {
    let mut targets = vec![config.to_owned()];
    if sweep {
        let default = crate::support::publication_target(&state.join("config.json"))?;
        if default.starts_with(state) && default != config {
            targets.push(default);
            targets.sort();
        }
    }
    let staging = state.join("runtime/staging.lock");
    let mut keep = vec![
        state.join("daemon.lock"),
        staging.clone(),
        state.join(RELOCATION_LOCK),
        state.join(crate::core::update_work::LOCK),
        // Only clear_work may remove this tree, even if a plugin has the same ID.
        state.join(crate::core::update_work::WORK),
    ];
    for target in &targets {
        let mut name = target.as_os_str().to_owned();
        name.push(".lock");
        let name = PathBuf::from(name);
        if keep.iter().any(|path| {
            [target, &name]
                .into_iter()
                .any(|p| p.starts_with(path) || path.starts_with(p))
        }) {
            return Err("Config path conflicts with an ownership lock".into());
        }
        keep.push(name);
    }
    Ok((targets, staging, keep))
}

impl ConfigSnapshot {
    /// Durable CLI removal intents, stored atomically with the absence of the
    /// profile: { "exact saved Hub name": "generation (32 lowercase hex digits)" }.
    /// Consumers must hold the config lock and check that the Hub is still
    /// absent (also not the source of a pending rename) before touching its state.
    pub(in crate::core) const PENDING_HUB_REMOVALS: &str = "pending_hub_removals";

    pub(in crate::core) fn complete_hub_removal_locked(
        &self,
        path: &Path,
        target: &Path,
        hub: &str,
        generation: &str,
    ) -> Result<(), String> {
        self.check_current(path)?;
        if crate::support::publication_target(path)? != target {
            return Err("STALE_GENERATION: Configuration target changed during Hub cleanup".into());
        }
        let mut raw = self.raw_config()?;
        let key = Self::PENDING_HUB_REMOVALS;
        if raw[key][hub].as_str() != Some(generation) {
            return Ok(());
        }
        let pending = raw[key]
            .as_object_mut()
            .ok_or("Invalid pending Hub removals")?;
        pending.remove(hub);
        if pending.is_empty() {
            raw.as_object_mut()
                .ok_or("Expected config object")?
                .remove(key);
        }
        let bytes = serde_json::to_vec_pretty(&raw).map_err(|error| error.to_string())?;
        crate::support::atomic_write_target(target, &bytes, Some(0o600), || Ok(()))
    }
}

pub(super) fn deferred_detach(status: u16, receipt: &Value) -> Option<&str> {
    // /control serializes the daemon's legacy coded diagnostic as an error string.
    let error = receipt["error"].as_str()?;
    (status == 400
        && receipt["ok"] == false
        && http_boundary::coded_error(error).0 == "DETACH_PENDING")
        .then_some(error)
}

pub(super) fn removal_action(
    target: &str,
    path: &Path,
    result: &Value,
    fallback: &str,
) -> SetupAction {
    let mut details = vec![result["notice"].as_str().unwrap_or(fallback).to_owned()];
    if let Some(status) = result["detach_status"].as_str() {
        details.push(format!("Detach status: {status}"));
    }
    let warnings: Vec<_> = result["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let summary = warnings.join("; ");
    let mut degraded = result["detach_status"] == "pending";
    for warning in warnings
        .into_iter()
        .chain(result["warning"].as_str().filter(|s| *s != summary))
        .chain(result["maintenance_warning"].as_str())
    {
        degraded = true;
        let message = presentation::presentation_error(warning);
        if !details.contains(&message) {
            details.push(message);
        }
    }
    SetupAction {
        target: target.into(),
        path: path.display().to_string(),
        status: if degraded { "warning" } else { "updated" }.into(),
        backup_path: None,
        detail: details.join("; "),
    }
}
