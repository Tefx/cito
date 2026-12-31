use super::manifest::{
    parse_manifest, parse_manifest_dir, read_manifest, PluginDescriptor, ProcessMatcher,
};
use super::profile::{env_path, expand_home_dir, state_dir_from_env};
use crate::core::primitives::validate_harness_id;
use serde_json::Value;
use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct LoadedPlugins {
    pub plugins: Vec<PluginDescriptor>,
    pub rejected_ids: HashSet<String>,
}

impl LoadedPlugins {
    #[cfg(target_os = "macos")]
    pub(in crate::core) fn preserve_search_paths(
        cmd: &mut std::process::Command,
    ) -> std::io::Result<()> {
        let from_launch_dir = |path: PathBuf| {
            // Resolve traversals such as Cito.app/../plugins while the source
            // still exists: Finder relocation can delete that source bundle.
            if path
                .components()
                .any(|part| part == std::path::Component::ParentDir)
            {
                path.canonicalize().unwrap_or(path)
            } else {
                path
            }
        };
        if env::var_os("CITO_PLUGIN_PATH").is_some() {
            let paths: Vec<_> = extra_plugin_paths().map(from_launch_dir).collect();
            // The input uses a colon-delimited format; a cwd or HOME with a
            // colon cannot be represented in that format after expansion.
            let value = env::join_paths(paths).map_err(std::io::Error::other)?;
            cmd.env("CITO_PLUGIN_PATH", value);
        }
        if let Ok(Some(dir)) = env_path("CITO_PLUGIN_DIR") {
            cmd.env("CITO_PLUGIN_DIR", from_launch_dir(dir));
        }
        Ok(())
    }

    pub fn find_by_id(&self, id: &str) -> Option<&PluginDescriptor> {
        self.plugins.iter().find(|p| p.id == id)
    }

    pub fn caller_env_keys(&self) -> impl Iterator<Item = &str> {
        self.plugins
            .iter()
            .flat_map(|p| p.caller_env.iter().map(String::as_str))
    }

    /// Capture session hints using this admitted registry's allowlist.
    pub fn capture_caller_env(&self) -> Value {
        crate::support::caller_env_from(self.caller_env_keys(), |key| env::var(key).ok())
    }

    pub fn filter_caller_env(&self, env: &Value) -> Value {
        crate::support::caller_env_from(self.caller_env_keys(), |key| {
            env[key].as_str().map(str::to_owned)
        })
    }

    pub fn process_matchers(&self) -> impl Iterator<Item = (&str, &ProcessMatcher)> {
        self.plugins.iter().flat_map(|p| {
            p.process_matchers
                .iter()
                .map(|matcher| (p.id.as_str(), matcher))
        })
    }

    pub fn agent_plugins(&self) -> Vec<&PluginDescriptor> {
        self.plugins.iter().filter(|p| p.is_agent()).collect()
    }

    #[cfg(test)]
    pub fn human_plugins(&self) -> Vec<&PluginDescriptor> {
        self.plugins
            .iter()
            .filter(|p| matches!(p.kind.as_str(), "human" | "human-channel"))
            .collect()
    }
}

#[cfg(debug_assertions)]
pub(super) const DEV_CHECKOUT_ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

pub fn resolve_stable_package_root(raw: &str) -> String {
    if let Some((prefix, rest)) = raw.split_once("/Cellar/") {
        let mut parts = rest.splitn(3, '/');
        if let (Some(name), Some(_version)) = (parts.next(), parts.next()) {
            if !name.is_empty() {
                let base = format!("{prefix}/opt/{name}");
                return parts
                    .next()
                    .map_or_else(|| base.clone(), |tail| format!("{base}/{tail}"));
            }
        }
    }
    raw.to_owned()
}

pub(super) fn package_root_for(executable: Option<&Path>) -> PathBuf {
    #[cfg(debug_assertions)]
    if executable.is_some_and(|exe| {
        Path::new(env!("OUT_DIR"))
            .ancestors()
            .nth(3)
            .is_some_and(|profile| {
                exe.starts_with(profile)
                    || exe
                        .canonicalize()
                        .ok()
                        .zip(profile.canonicalize().ok())
                        .is_some_and(|(exe, profile)| exe.starts_with(profile))
            })
    }) {
        return PathBuf::from(DEV_CHECKOUT_ROOT);
    }
    let parent = executable
        .and_then(Path::parent)
        .and_then(Path::parent)
        .unwrap_or(Path::new("/"));
    stable_path(parent)
}

pub(crate) fn stable_path(path: &Path) -> PathBuf {
    let stable = PathBuf::from(resolve_stable_package_root(&path.to_string_lossy()));
    if stable.exists() {
        stable
    } else {
        path.to_owned()
    }
}

pub fn resolve_package_root() -> PathBuf {
    package_root_for(env::current_exe().ok().as_deref())
}

pub(in crate::core) fn distribution_override(state: Option<&Path>) -> Option<PathBuf> {
    let dir = env_path("CITO_BUILTIN_PLUGINS_DIR").ok()??;
    // Older CLI shims exported a runtime or user root as the built-in directory.
    if state.is_some_and(|s| {
        let user = s.join("plugins");
        same_path(&dir, &staged_plugins_dir(s))
            || dir == user
            || (!user.is_symlink() && same_path(&dir, &user))
    }) {
        return None;
    }
    Some(stable_path(&dir))
}

fn package_plugin_roots(root: &Path) -> impl Iterator<Item = PathBuf> {
    [
        root.join("Resources/plugins"),
        root.join("plugins"),
        root.join("share/cito/plugins"),
    ]
    .into_iter()
}

pub(in crate::core) fn distribution_roots(
    root: &Path,
    state: Option<&Path>,
) -> impl Iterator<Item = PathBuf> {
    distribution_override(state)
        .into_iter()
        .chain(package_plugin_roots(root))
}

pub(in crate::core) fn distribution_plugin(
    root: &Path,
    state: Option<&Path>,
    id: &str,
) -> Option<PluginDescriptor> {
    distribution_roots(root, state)
        .filter_map(|dir| parse_manifest_dir(&dir.join(id), true).ok())
        .min_by_key(|p| !p.command_is_executable_in(&p.plugin_dir))
}

pub fn resolve_bundled_plugin_dir(id: &str) -> PathBuf {
    let root = resolve_package_root();
    distribution_plugin(&root, state_dir_from_env().ok().as_deref(), id)
        .map(|p| p.plugin_dir)
        .unwrap_or_else(|| root.join("plugins").join(id))
}

pub fn staged_plugins_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("runtime").join("plugins")
}

pub fn selected_plugin_dir(state_dir: &Path, plugin: &PluginDescriptor) -> PathBuf {
    if plugin.is_builtin {
        staged_plugins_dir(state_dir).join(&plugin.id)
    } else {
        plugin.plugin_dir.clone()
    }
}

/// Skip legacy copies and aliases even when discovery is read-only.
fn remove_legacy_staged_plugin(
    sub: &Path,
    state: Option<&Path>,
    manifest: &Value,
    cleanup: bool,
) -> bool {
    let Some(manifest) = manifest.as_object() else {
        return false;
    };
    let Some(id) = manifest.get("id").and_then(Value::as_str) else {
        return false;
    };
    if !validate_harness_id(id) || sub.file_name().and_then(|s| s.to_str()) != Some(id) {
        return false;
    }
    let Some(bundled) = distribution_plugin(&resolve_package_root(), state, id) else {
        return false;
    };
    if !bundled.command_is_executable_in(&bundled.plugin_dir) {
        return false;
    }
    let bundled = bundled.plugin_dir;
    let alias = same_path(sub, &bundled);
    if !alias {
        let Ok(shipped) = read_manifest(&bundled) else {
            return false;
        };
        let Some(shipped) = shipped.as_object() else {
            return false;
        };
        // A usable command is a user installation even when only its version differs.
        // An orphaned manifest for a missing relative executable can fall back to the package.
        if !manifest
            .get("command")
            .and_then(|v| v.get(0))
            .and_then(Value::as_str)
            .is_some_and(|cmd| cmd.starts_with("./") && !sub.join(cmd).exists())
            || manifest.get("version") == shipped.get("version")
            || manifest.len() - usize::from(manifest.contains_key("version"))
                != shipped.len() - usize::from(shipped.contains_key("version"))
            || manifest
                .iter()
                .any(|(key, value)| key != "version" && shipped.get(key) != Some(value))
        {
            return false;
        }
    }
    if cleanup {
        if sub.is_symlink()
            && !sub
                .parent()
                .zip(bundled.parent())
                .is_some_and(|(a, b)| same_path(a, b))
        {
            // Unlink the entry itself, never the plugin directory it points to.
            let _ = fs::remove_file(sub);
        } else if !alias
            && !sub.is_symlink()
            && fs::read_dir(sub).is_ok_and(|mut entries| {
                entries.all(|e| e.is_ok_and(|e| e.file_name() == "plugin.json"))
            })
        {
            // Never recursively delete from the user namespace: other payloads have no provenance.
            if fs::remove_file(sub.join("plugin.json")).is_ok() {
                let _ = fs::remove_dir(sub);
            }
        }
    }
    true
}

pub(in crate::core) fn same_path(left: &Path, right: &Path) -> bool {
    left == right
        || fs::canonicalize(left)
            .ok()
            .zip(fs::canonicalize(right).ok())
            .is_some_and(|(left, right)| left == right)
}

pub fn cleanup_retired_companion(state_dir: &Path) -> Result<(), String> {
    if state_dir.join("runtime").is_symlink() || staged_plugins_dir(state_dir).is_symlink() {
        return Err("Runtime staging cannot use a symlink".into());
    }
    for path in [
        state_dir.join("plugins/human"),
        state_dir.join("runtime/plugins/human"),
    ] {
        match fs::remove_dir_all(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!(
                    "Cannot remove retired companion {}: {e}",
                    path.display()
                ))
            }
        }
    }
    Ok(())
}

pub fn load_plugins(state_dir: &Path) -> LoadedPlugins {
    load_plugins_with_cleanup(state_dir, true)
}

pub fn load_plugins_readonly(state_dir: &Path) -> LoadedPlugins {
    load_plugins_with_cleanup(state_dir, false)
}

fn extra_plugin_paths() -> impl Iterator<Item = PathBuf> {
    env::var("CITO_PLUGIN_PATH").into_iter().flat_map(|extra| {
        let home = env::var("HOME").ok();
        extra
            .split(':')
            .filter_map(|part| {
                expand_home_dir(part.trim(), "CITO_PLUGIN_PATH", home.as_deref()).ok()
            })
            .collect::<Vec<_>>()
    })
}

pub fn plugin_roots_for_executable(
    state_dir: &Path,
    executable: Option<&Path>,
) -> Vec<(PathBuf, bool)> {
    let mut roots: Vec<_> = extra_plugin_paths().map(|path| (path, false)).collect();
    if let Ok(Some(dir)) = env_path("CITO_PLUGIN_DIR") {
        roots.push((dir, false));
    }
    roots.push((state_dir.join("plugins"), false));
    let distribution = distribution_override(Some(state_dir));
    let staged = distribution
        .is_none()
        .then(|| staged_plugins_dir(state_dir));
    // Setup can replace the staged copy while the shipped generation is in use.
    roots.extend(
        distribution
            .into_iter()
            .chain(package_plugin_roots(&package_root_for(executable)))
            .chain(staged)
            .map(|path| (path, true)),
    );
    roots
}

fn load_plugins_with_cleanup(state_dir: &Path, cleanup_legacy: bool) -> LoadedPlugins {
    if cleanup_legacy {
        if let Err(error) = cleanup_retired_companion(state_dir) {
            eprintln!("{error}");
        }
    }
    let roots = plugin_roots_for_executable(state_dir, env::current_exe().ok().as_deref());
    load_plugins_from_roots(
        &roots,
        Some(&state_dir.join("plugins")),
        cleanup_legacy,
        |p| p.command_is_executable_in(&p.plugin_dir),
    )
}

pub(in crate::core) fn load_plugins_from_roots(
    roots: &[(PathBuf, bool)],
    user_root: Option<&Path>,
    cleanup_legacy: bool,
    accepts: impl Fn(&PluginDescriptor) -> bool,
) -> LoadedPlugins {
    let mut plugins = Vec::new();
    let mut incomplete = Vec::new();
    let mut launcher_env_keys = HashSet::new();
    let mut seen_ids = HashSet::new();
    let mut rejected_ids = HashSet::new();
    for (root, &is_builtin) in [false, true].iter().flat_map(|builtin| {
        roots
            .iter()
            .filter_map(move |(root, flag)| (flag == builtin).then_some((root, flag)))
    }) {
        let Ok(rd) = fs::read_dir(root) else { continue };
        let mut subdirs: Vec<_> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        subdirs.sort();
        let is_user_root = !is_builtin && user_root.is_some_and(|user| same_path(root, user));
        for sub in subdirs {
            if sub.file_name().is_some_and(|name| name == "human") {
                continue;
            }
            let manifest = read_manifest(&sub);
            if manifest.as_ref().is_ok_and(|manifest| {
                manifest["id"] == "human"
                    || (is_user_root
                        && remove_legacy_staged_plugin(
                            &sub,
                            user_root.and_then(Path::parent),
                            manifest,
                            cleanup_legacy,
                        ))
            }) {
                continue;
            }
            match manifest.and_then(|manifest| {
                let desc = parse_manifest(&sub, is_builtin, &manifest)?;
                // Ineligible descriptors must not shadow an eligible fallback.
                Ok(accepts(&desc).then_some(desc))
            }) {
                Ok(Some(desc)) if !seen_ids.contains(&desc.id) => {
                    if desc.command_is_executable_in(&desc.plugin_dir) {
                        launcher_env_keys.extend(desc.caller_env.iter().cloned());
                        seen_ids.insert(desc.id.clone());
                        plugins.push(desc);
                    } else {
                        incomplete.push(desc);
                    }
                }
                Ok(_) => {}
                Err(_) if !is_builtin => {
                    let id = sub.file_name().and_then(|s| s.to_str()).unwrap_or("");
                    if !seen_ids.contains(id) {
                        rejected_ids.insert(id.to_string());
                    }
                }
                Err(_) => {}
            }
        }
    }
    // Keep an unavailable app discoverable for diagnosis only when no runnable generation exists.
    plugins.extend(
        incomplete
            .into_iter()
            .filter(|p| seen_ids.insert(p.id.clone())),
    );
    let keys: std::sync::Arc<[String]> = launcher_env_keys.into_iter().collect();
    for plugin in &mut plugins {
        plugin.launcher_env_keys = keys.clone();
    }
    // An invalid higher-priority directory must not poison a valid fallback.
    rejected_ids.retain(|id| !seen_ids.contains(id));
    plugins.sort_by_key(|p| {
        (
            if p.kind == "agent-harness" { 0 } else { 1 },
            p.order,
            match p.tier.as_str() {
                "stable" => 0,
                "experimental" => 1,
                _ => 2,
            },
            p.display_name.clone(),
        )
    });
    LoadedPlugins {
        plugins,
        rejected_ids,
    }
}
