use super::action::{cleanup_warning, SetupAction};
use super::login_item::inspect_profile;
use crate::core::{
    config::{self, ConfigSnapshot},
    identity,
};
use crate::plugins::{
    resolve_state_and_config_paths, selected_plugin_dir, LoadedPlugins, PluginDescriptor,
};
use serde_json::{json, Map, Value};
use std::{collections::HashSet, fs, io::ErrorKind, path::Path};

const PRESERVED_ACTIVITY: &str = "activity.cito-preserved-";

fn setup_request(
    plugin: &PluginDescriptor,
    op: &str,
    force: bool,
    dry_run: bool,
) -> Result<Value, String> {
    let (state_dir, _, _) = resolve_state_and_config_paths()?;
    setup_request_at(plugin, op, force, dry_run, &state_dir)
}

fn setup_request_at(
    plugin: &PluginDescriptor,
    op: &str,
    force: bool,
    dry_run: bool,
    state_dir: &Path,
) -> Result<Value, String> {
    let plugin_dir = selected_plugin_dir(state_dir, plugin);
    crate::plugins::plugin_request(
        plugin,
        &json!({
            "op": op, "force": force, "dry_run": dry_run,
            "state_dir": state_dir, "plugin_dir": plugin_dir,
        }),
    )
}

pub fn try_inspect_plugin_setup(
    plugin: &PluginDescriptor,
) -> Result<(bool, bool, Vec<String>), String> {
    match setup_request(plugin, "setup_inspect", false, true) {
        Ok(response) if response["ok"] == true => Ok((
            response["installed"]
                .as_bool()
                .ok_or("Plugin inspection requires boolean installed")?,
            response["configured"]
                .as_bool()
                .ok_or("Plugin inspection requires boolean configured")?,
            response["paths"]
                .as_array()
                .ok_or("Plugin inspection requires paths array")?
                .iter()
                .map(|p| {
                    p.as_str()
                        .map(str::to_owned)
                        .ok_or("Plugin inspection requires string paths")
                })
                .collect::<Result<_, _>>()?,
        )),
        Ok(response) => Err(crate::support::response_diagnostic(
            &response,
            "Plugin inspection failed",
        )),
        Err(error) => Err(error),
    }
}

pub(super) fn plugin_setup_actions(
    plugin: &PluginDescriptor,
    op: &str,
    force: bool,
    dry_run: bool,
) -> Result<Vec<SetupAction>, String> {
    setup_actions(plugin, setup_request(plugin, op, force, dry_run)?)
}

fn setup_actions(plugin: &PluginDescriptor, response: Value) -> Result<Vec<SetupAction>, String> {
    if response.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(crate::support::response_diagnostic(
            &response,
            "Plugin setup failed",
        ));
    }
    setup_action_rows(plugin, &response)
}

fn setup_action_rows(
    plugin: &PluginDescriptor,
    response: &Value,
) -> Result<Vec<SetupAction>, String> {
    let actions = response
        .get("actions")
        .and_then(Value::as_array)
        .ok_or("Plugin setup returned no actions")?;
    let mut actions = actions
        .iter()
        .map(|action| {
            let text = |key: &str| {
                action
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| format!("Plugin action missing {key}"))
            };
            let status = text("status")?;
            if !matches!(
                status.as_str(),
                "created" | "updated" | "unchanged" | "removed" | "missing" | "conflict"
            ) {
                return Err("Unknown plugin setup action status".into());
            }
            Ok(SetupAction {
                target: text("target")?,
                path: text("path")?,
                status,
                backup_path: action
                    .get("backupPath")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                detail: text("detail")?,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    // A successful driver receipt can still report post-commit cleanup trouble.
    if let Some(warning) = response["warning"].as_str().filter(|s| !s.is_empty()) {
        actions.push(cleanup_warning(&plugin.id, &plugin.plugin_dir, warning));
    }
    Ok(actions)
}

impl SetupAction {
    pub(in crate::core) fn apply_for_settings(
        plugin: &PluginDescriptor,
    ) -> Result<(bool, Vec<Self>), String> {
        let response = setup_request(plugin, "setup_apply", true, false)?;
        let ok = response["ok"]
            .as_bool()
            .ok_or("Plugin setup returned no status")?;
        Ok((ok, setup_action_rows(plugin, &response)?))
    }

    pub(in crate::core) fn changed_integration(&self) -> bool {
        matches!(self.status.as_str(), "created" | "updated" | "removed")
    }

    /// Settings needs the action semantics, not plugin-owned paths or prose
    /// (which can include an install location, backup, or original diagnostic).
    pub(in crate::core) fn settings_outcome(&self, harness: &str) -> Value {
        let target = &self.target;
        let safe_target = !target.is_empty()
            && target.len() <= 64
            && target
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b));
        let detail = match self.status.as_str() {
            "created" => "Integration created.",
            "updated" => "Integration updated.",
            "removed" => "Integration removed.",
            "unchanged" => "Integration already up to date.",
            "missing" => "Integration not found.",
            "conflict" => "Existing configuration conflicts with setup.",
            _ => "Additional setup work could not be verified.",
        };
        json!({"status":self.status,"target":if safe_target {target.as_str()} else {harness},"detail":detail})
    }
}

pub fn apply_plugin_setup(
    plugin: &PluginDescriptor,
    force: bool,
    dry_run: bool,
) -> Result<Vec<SetupAction>, String> {
    plugin_setup_actions(plugin, "setup_apply", force, dry_run)
}

pub fn remove_plugin_setup(
    plugin: &PluginDescriptor,
    state: &Path,
    config: &Path,
    home: &Path,
) -> Result<Vec<SetupAction>, String> {
    let (result, warnings) =
        protect_activity(state, config, home, &[plugin], || remove_at(plugin, state))?;
    match result {
        Ok(mut actions) => {
            actions.extend(warnings);
            Ok(actions)
        }
        Err(mut error) => {
            for warning in warnings {
                error.push_str("; ");
                error.push_str(&warning.detail);
            }
            Err(error)
        }
    }
}

fn remove_at(plugin: &PluginDescriptor, state: &Path) -> Result<Vec<SetupAction>, String> {
    setup_request_at(plugin, "setup_remove", false, false, state)
        .and_then(|response| setup_actions(plugin, response))
        .and_then(check_removal_actions)
}

fn check_removal_actions(actions: Vec<SetupAction>) -> Result<Vec<SetupAction>, String> {
    if let Some(conflict) = actions.iter().find(|action| action.status == "conflict") {
        return Err(format!(
            "Plugin removal conflict in {}: {}",
            conflict.path, conflict.detail
        ));
    }
    Ok(actions)
}

pub(in crate::core) struct IntegrationRemoval<'a> {
    ready: Vec<(&'a PluginDescriptor, Vec<SetupAction>)>,
    actions: Vec<SetupAction>,
}

impl<'a> IntegrationRemoval<'a> {
    pub(in crate::core) fn preflight(plugins: &'a LoadedPlugins) -> Self {
        let mut removal = Self {
            ready: Vec::new(),
            actions: Vec::new(),
        };
        for plugin in plugins.agent_plugins() {
            match plugin_setup_actions(plugin, "setup_remove", false, true)
                .and_then(check_removal_actions)
            {
                Ok(plan) => removal.ready.push((plugin, plan)),
                Err(error) => {
                    removal
                        .actions
                        .push(cleanup_warning(&plugin.id, &plugin.plugin_dir, &error))
                }
            }
        }
        removal
    }

    pub(super) fn preview(mut self) -> Vec<SetupAction> {
        self.actions
            .extend(self.ready.into_iter().flat_map(|(_, plan)| plan));
        self.actions
    }

    pub(in crate::core) fn apply(mut self) -> Vec<SetupAction> {
        match resolve_state_and_config_paths() {
            Ok((state, config, home)) => self.apply_for_profile(&state, &config, &home),
            Err(error) => {
                self.actions
                    .push(cleanup_warning("cito", Path::new(""), &error));
                self.actions
            }
        }
    }

    pub(super) fn apply_for_profile(
        mut self,
        state: &Path,
        config: &Path,
        home: &Path,
    ) -> Vec<SetupAction> {
        let plugins: Vec<_> = self.ready.into_iter().map(|(plugin, _)| plugin).collect();
        let result = protect_activity(state, config, home, &plugins, || {
            for plugin in &plugins {
                match remove_at(plugin, state) {
                    Ok(removed) => self.actions.extend(removed),
                    Err(error) => {
                        self.actions
                            .push(cleanup_warning(&plugin.id, &plugin.plugin_dir, &error))
                    }
                }
            }
        });
        match result {
            Ok(((), warnings)) => self.actions.extend(warnings),
            Err(error) => self.actions.push(cleanup_warning("cito", state, &error)),
        }
        self.actions
    }
}

fn protect_activity<T>(
    state: &Path,
    config: &Path,
    home: &Path,
    plugins: &[&PluginDescriptor],
    remove: impl FnOnce() -> T,
) -> Result<(T, Vec<SetupAction>), String> {
    let (root, dedicated) = crate::support::removal_root(state, Some(home))?;
    if dedicated || !root.try_exists().map_err(|error| error.to_string())? {
        return Ok((remove(), Vec::new()));
    }
    // A retry must not restore Activity into another removal's live sweep.
    let _lock = super::publication::lock_destination(&root)?;
    let activity = root.join("activity");
    // Restore vacant entries before resolving the kept paths: a config alias
    // may itself have been in the interrupted generation. Conflicts can stay
    // in recovery while the live tree is protected, so defer any deletion.
    let conflicts = reconcile_activity(&root, &activity, &|_, _| false)?;
    if plugins.is_empty() {
        return Ok((remove(), conflicts));
    }
    let keep = crate::support::profile_keep(config, &root)?;
    let runtimes: Vec<_> = plugins
        .iter()
        .map(|plugin| Path::new("activity").join(&plugin.id))
        .collect();
    let discard_collision = |source: &Path, target: &Path| {
        !keep.iter().any(|path| path == source || path == target)
            && runtimes.iter().any(|runtime| {
                target.strip_prefix(root.join(runtime)).is_ok_and(|entry| {
                    crate::support::is_owned_activity_runtime_file(runtime, entry)
                })
            })
    };
    // Legacy drivers unregister using the real profile paths and can recursively
    // sweep Activity. Move it aside without copying or following symlinks.
    let saved = match fs::symlink_metadata(&activity) {
        Ok(_) => {
            let name = crate::support::try_random_hex(12)?;
            let saved = root.join(format!("{PRESERVED_ACTIVITY}{name}"));
            super::publication::publish_directory_generation(&activity, &saved, false)?;
            Some(saved)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(error.to_string()),
    };
    let result = remove();
    let mut warnings = Vec::new();
    let restored = (|| {
        if let Some(saved) = saved {
            // Prefer the original generation; a driver's new entries can then
            // merge into it without replacing personal files.
            let replace = match fs::symlink_metadata(&activity) {
                Ok(_) => true,
                Err(error) if error.kind() == ErrorKind::NotFound => false,
                Err(error) => {
                    return Err(format!(
                        "Cannot restore Activity from {}: {error}",
                        saved.display()
                    ))
                }
            };
            super::publication::publish_directory_generation(&saved, &activity, replace).map_err(
                |error| format!("Cannot restore Activity from {}: {error}", saved.display()),
            )?;
        }
        reconcile_activity(&root, &activity, &discard_collision)
    })();
    match restored {
        Ok(conflicts) => {
            warnings.extend(conflicts);
            for plugin in plugins {
                if let Err(error) = crate::support::remove_shared_activity(&root, &plugin.id, &keep)
                {
                    warnings.push(cleanup_warning(&plugin.id, &activity, &error));
                }
            }
        }
        Err(error) => {
            warnings.extend(conflicts);
            warnings.push(cleanup_warning("cito", &activity, &error));
        }
    }
    Ok((result, warnings))
}

fn reconcile_activity(
    root: &Path,
    activity: &Path,
    discard_collision: &impl Fn(&Path, &Path) -> bool,
) -> Result<Vec<SetupAction>, String> {
    let mut conflicts = Vec::new();
    for entry in fs::read_dir(root).map_err(|error| {
        format!(
            "Cannot find preserved Activity in {}: {error}",
            root.display()
        )
    })? {
        let entry = entry.map_err(|error| {
            format!(
                "Cannot find preserved Activity in {}: {error}",
                root.display()
            )
        })?;
        if entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_prefix(PRESERVED_ACTIVITY))
            .is_some_and(|suffix| {
                suffix.len() == 24
                    && suffix
                        .bytes()
                        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            })
        {
            let path = entry.path();
            if !merge_activity(&path, activity, discard_collision).map_err(|error| {
                format!("Cannot restore Activity from {}: {error}", path.display())
            })? {
                conflicts.push(cleanup_warning(
                    "cito",
                    &path,
                    &format!(
                        "Preserved Activity entries at {} conflict with existing entries",
                        path.display()
                    ),
                ));
            }
        }
    }
    Ok(conflicts)
}

// Move vacant entries atomically, merging real directories only. Preserve
// both sides of a collision unless both are regular files owned by a removed
// integration. A symlink is never followed or discarded as an owned file.
fn merge_activity(
    source: &Path,
    target: &Path,
    discard_collision: &impl Fn(&Path, &Path) -> bool,
) -> Result<bool, String> {
    match fs::symlink_metadata(target) {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            super::publication::publish_directory_generation(source, target, false)?;
            return Ok(true);
        }
        Err(error) => return Err(error.to_string()),
        Ok(meta) => {
            let from = fs::symlink_metadata(source).map_err(|error| error.to_string())?;
            if meta.is_file() && from.is_file() && discard_collision(source, target) {
                fs::remove_file(source).map_err(|error| error.to_string())?;
                return Ok(true);
            }
            if !meta.is_dir() || !from.is_dir() {
                return Ok(false);
            }
        }
    }
    let mut settled = true;
    for entry in fs::read_dir(source).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        settled &= merge_activity(
            &entry.path(),
            &target.join(entry.file_name()),
            discard_collision,
        )?;
    }
    if settled {
        fs::remove_dir(source).map_err(|error| error.to_string())?;
    }
    Ok(settled)
}

pub fn inspect_setup_json(
    state_dir: &Path,
    config_path: &Path,
    home_dir: &Path,
    plugins: &LoadedPlugins,
) -> Value {
    let config_exists = config_path.exists();
    let admitted = ConfigSnapshot::read(config_path).and_then(|snapshot| {
        let normalized = snapshot.normalized()?;
        config::validate_default_hub_refs(&snapshot.recovery_object())?;
        Ok(normalized)
    });
    let (default_hub, hubs_obj, rest_obj) = match admitted {
        Ok(config) => config,
        Err(error) => return json!({"ok":false,"error":error,"configPath":config_path}),
    };
    let hubs_out: Map<String, Value> = hubs_obj
        .into_iter()
        .map(|(name, hub)| {
            (
                name,
                json!({"url":hub["url"], "authMode":hub["authMode"], "enabled":hub["enabled"]}),
            )
        })
        .collect();
    let mut harnesses = Vec::new();
    for p in plugins.agent_plugins() {
        let (installed, configured, paths) = match try_inspect_plugin_setup(p) {
            Ok(inspection) => inspection,
            Err(error) => {
                harnesses.push(json!({"id":p.id,"displayName":p.display_name,"tier":p.tier,
                    "installed":null,"configured":null,"paths":[],"status":"error","error":crate::core::presentation::presentation_error(&error)}));
                continue;
            }
        };
        if paths.is_empty() && !p.is_builtin {
            continue;
        }
        harnesses.push(json!({
            "id": p.id,
            "displayName": p.display_name,
            "tier": p.tier,
            "installed": installed,
            "configured": configured,
            "paths": paths,
        }));
    }
    let host = &rest_obj["host_hub"];
    let host_hub = match config::HostHubSettings::from_value(host) {
        Ok(settings) => json!({
            "enabled":settings.enabled, "bind":settings.address.ip(), "port":settings.address.port(),
            "auth_mode":settings.mode, "trust":host["trust"],
        }),
        Err(error) => return json!({"ok":false,"error":error,"configPath":config_path}),
    };
    json!({
        "configPath": config_path.to_string_lossy(),
        "configExists": config_exists,
        "default_hub": default_hub,
        "hubs": hubs_out,
        "harnesses": harnesses,
        "host_name": identity::host_name_status(rest_obj.get("host_name").and_then(Value::as_str), None),
        "host_hub": host_hub,
        "launchAtLogin": inspect_profile(state_dir, config_path, home_dir),
    })
}

/// Only the bare CLI setup path opts into all stable harnesses. UI/config callers pass false.
pub fn should_setup_harness(
    plugin: &PluginDescriptor,
    enabled: &HashSet<String>,
    bare_cli: bool,
) -> bool {
    enabled.contains(&plugin.id) || (bare_cli && enabled.is_empty() && plugin.tier == "stable")
}
