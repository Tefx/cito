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
    setup_actions(setup_request(plugin, op, force, dry_run)?)
}

fn setup_actions(response: Value) -> Result<Vec<SetupAction>, String> {
    if response.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(crate::support::response_diagnostic(
            &response,
            "Plugin setup failed",
        ));
    }
    let actions = response
        .get("actions")
        .and_then(Value::as_array)
        .ok_or("Plugin setup returned no actions")?;
    actions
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
        .collect()
}

pub fn apply_plugin_setup(
    plugin: &PluginDescriptor,
    force: bool,
    dry_run: bool,
) -> Result<Vec<SetupAction>, String> {
    plugin_setup_actions(plugin, "setup_apply", force, dry_run)
}

pub fn remove_plugin_setup(plugin: &PluginDescriptor) -> Result<Vec<SetupAction>, String> {
    plugin_setup_actions(plugin, "setup_remove", false, false).and_then(check_removal_actions)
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
        let result = self.apply_protected(state, config, home);
        if let Err(error) = result {
            self.actions.push(cleanup_warning("cito", state, &error));
        }
        self.actions
    }

    fn apply_protected(&mut self, state: &Path, config: &Path, home: &Path) -> Result<(), String> {
        if self.ready.is_empty() {
            return Ok(());
        }
        let (root, dedicated) = crate::support::removal_root(state, Some(home))?;
        let activity = root.join("activity");
        let keep = if dedicated {
            Vec::new()
        } else {
            crate::support::profile_keep(config, &root)?
        };
        // Legacy drivers bundle a recursive runtime sweep with config unregistration.
        // Keep the real registration paths but put the pre-existing Activity tree
        // beyond that sweep, without copying, following links, or re-creating files.
        let saved = if dedicated {
            None
        } else {
            match fs::symlink_metadata(&activity) {
                Ok(_) => {
                    let name = crate::support::try_random_hex(12)?;
                    let saved = root.join(format!("activity.cito-preserved-{name}"));
                    super::publication::publish_directory_generation(&activity, &saved, false)?;
                    Some(saved)
                }
                Err(error) if error.kind() == ErrorKind::NotFound => None,
                Err(error) => return Err(error.to_string()),
            }
        };
        let ready = std::mem::take(&mut self.ready);
        for (plugin, _) in &ready {
            let result = setup_request_at(plugin, "setup_remove", false, false, state)
                .and_then(setup_actions)
                .and_then(check_removal_actions);
            match result {
                Ok(removed) => self.actions.extend(removed),
                Err(error) => {
                    self.actions
                        .push(cleanup_warning(&plugin.id, &plugin.plugin_dir, &error))
                }
            }
        }
        if let Some(saved) = saved {
            // A driver can re-create Activity during unregistration. Exchange it
            // back without discarding any new contents. A crash or restore error
            // also leaves the original at an explicitly named sibling, never in
            // a temporary directory whose destructor recursively deletes it.
            let restore = match fs::symlink_metadata(&activity) {
                Ok(_) => super::publication::publish_directory_generation(&saved, &activity, true),
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    super::publication::publish_directory_generation(&saved, &activity, false)
                }
                Err(error) => Err(error.to_string()),
            };
            restore.map_err(|error| {
                format!(
                    "Could not restore Activity; original entries are at {}: {error}",
                    saved.display()
                )
            })?;
            if let Err(error) = fs::remove_dir(&saved) {
                if error.kind() != ErrorKind::NotFound {
                    self.actions.push(cleanup_warning(
                        "cito",
                        &saved,
                        "Preserved Activity entries created during integration removal",
                    ));
                }
            }
        }
        if !dedicated {
            for (plugin, _) in ready {
                if let Err(error) = crate::support::remove_shared_activity(&root, &plugin.id, &keep)
                {
                    self.actions
                        .push(cleanup_warning(&plugin.id, &activity, &error));
                }
            }
        }
        Ok(())
    }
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
