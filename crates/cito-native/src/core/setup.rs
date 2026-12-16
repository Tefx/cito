#[cfg(test)]
use crate::plugins::random_hex;
use crate::plugins::CITO_VERSION;
use crate::plugins::{
    expand_home_dir, resolve_package_root, selected_plugin_dir, stable_path, staged_plugins_dir,
    try_random_hex, valid_plugin_command, validate_harness_id, validate_hub_name,
    validate_nats_url, LoadedPlugins, PluginDescriptor,
};
use crate::support::shell_quote;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::env;
use std::fs;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct SetupAction {
    pub target: String,
    pub path: String,
    pub status: String,
    pub backup_path: Option<String>,
    pub detail: String,
}

impl SetupAction {
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("target".to_string(), json!(self.target));
        m.insert("path".to_string(), json!(self.path));
        m.insert("status".to_string(), json!(self.status));
        if let Some(ref b) = self.backup_path {
            m.insert("backupPath".to_string(), json!(b));
        }
        m.insert("detail".to_string(), json!(self.detail));
        Value::Object(m)
    }
}

pub fn is_staged_plugin_intact(state_dir: &Path, plugin: &PluginDescriptor) -> bool {
    let source = plugin
        .is_builtin
        .then(|| {
            super::plugins::distribution_plugin(
                &resolve_package_root(),
                Some(state_dir),
                &plugin.id,
            )
        })
        .flatten();
    is_plugin_dir_intact(
        &selected_plugin_dir(state_dir, plugin),
        plugin,
        source.as_ref(),
        false,
    )
}

pub(super) fn is_plugin_dir_intact(
    dir: &Path,
    plugin: &PluginDescriptor,
    source: Option<&PluginDescriptor>,
    compare_contents: bool,
) -> bool {
    if !dir.join("plugin.json").is_file() {
        return false;
    }
    if plugin
        .command
        .first()
        .is_some_and(|cmd| !valid_plugin_command(dir, cmd))
    {
        return false;
    }
    !plugin.is_builtin
        || (fs::read(dir.join("plugin.json"))
            .ok()
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
            .is_some_and(|manifest| manifest["version"].as_str() == Some(CITO_VERSION))
            && source.is_some_and(|p| contains_plugin_files(&p.plugin_dir, dir, compare_contents)))
}

pub(super) fn contains_plugin_files(source: &Path, target: &Path, compare_contents: bool) -> bool {
    fn equal_bytes(a: &Path, b: &Path) -> std::io::Result<bool> {
        use std::io::Read;
        let (mut a, mut b) = (fs::File::open(a)?, fs::File::open(b)?);
        let (mut left, mut right) = ([0; 16 * 1024], [0; 16 * 1024]);
        loop {
            let n = a.read(&mut left)?;
            if n == 0 {
                return Ok(b.read(&mut right)? == 0);
            }
            b.read_exact(&mut right[..n])?;
            if left[..n] != right[..n] {
                return Ok(false);
            }
        }
    }
    if super::plugins::same_plugin_root(source, target) {
        return true;
    }
    let (Ok(entries), Ok(staged_entries)) = (fs::read_dir(source), fs::read_dir(target)) else {
        return false;
    };
    let mut count = 0;
    for entry in entries {
        let Ok(entry) = entry else { return false };
        let Ok(kind) = entry.file_type() else {
            return false;
        };
        if plugin_source_only(&entry.file_name(), kind) {
            continue;
        }
        count += 1;
        let staged = target.join(entry.file_name());
        let Ok(meta) = fs::symlink_metadata(&staged) else {
            return false;
        };
        let path = entry.path();
        if kind != meta.file_type() {
            return false;
        }
        let equal = if kind.is_dir() {
            contains_plugin_files(&path, &staged, compare_contents)
        } else if kind.is_symlink() {
            fs::read_link(path)
                .is_ok_and(|link| fs::read_link(staged).is_ok_and(|other| link == other))
        } else {
            kind.is_file()
                && entry.metadata().is_ok_and(|source| {
                    source.len() == meta.len()
                        && (source.permissions().mode() & 0o100 == 0
                            || meta.permissions().mode() & 0o100 != 0)
                })
                && (!compare_contents || equal_bytes(&path, &staged).unwrap_or(false))
        };
        if !equal {
            return false;
        }
    }
    staged_entries.count() == count
}

pub fn resolve_state_and_config_paths() -> Result<(PathBuf, PathBuf, PathBuf), String> {
    let home_dir = expand_home_dir("~", "HOME", None)?;
    super::plugins::env_path("CITO_PLUGIN_DIR")?;
    let state_dir = super::plugins::state_dir_from_env()?;
    let config_path = super::plugins::env_path("CITO_CONFIG_PATH")?
        .unwrap_or_else(|| state_dir.join("config.json"));
    let resolve = |p: &Path| crate::support::profile_target(p, |_| {});
    let target = resolve(&config_path)?;
    let mut writer = target.as_os_str().to_owned();
    writer.push(".lock");
    let writer = resolve(Path::new(&writer))?;
    let state = resolve(&state_dir)?;
    let overlaps = |lock: &Path| {
        [&target, &writer]
            .iter()
            .any(|p| p.starts_with(lock) || lock.starts_with(p))
    };
    for name in [
        "daemon.lock",
        "runtime/staging.lock",
        RELOCATION_LOCK,
        super::updater::LOCK,
        super::updater::CACHE,
        super::updater::WORK,
    ] {
        let lock = state.join(name);
        if overlaps(&lock) || resolve(&lock).is_ok_and(|p| overlaps(&p)) {
            return Err("Config path conflicts with an ownership lock".into());
        }
    }
    Ok((state_dir, config_path, home_dir))
}

pub fn ensure_cli_shims_native(
    state_dir: &Path,
    plugins: &LoadedPlugins,
) -> Result<Vec<PathBuf>, String> {
    ensure_plugins_staged(state_dir, plugins.plugins.iter().filter(|p| p.is_builtin))
}

/// Repair one app without changing any other app's staged installation.
pub fn ensure_single_plugin_staged(
    state_dir: &Path,
    plugin: &PluginDescriptor,
) -> Result<Vec<PathBuf>, String> {
    ensure_plugins_staged(state_dir, std::iter::once(plugin).filter(|p| p.is_builtin))
}

fn check_staging_paths(state_dir: &Path) -> Result<(), String> {
    for path in [state_dir.join("runtime"), state_dir.join("bin")] {
        match fs::metadata(&path) {
            Ok(meta) if !meta.is_dir() => {
                return Err(format!("Not a directory: {}", path.display()))
            }
            Ok(_) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.to_string()),
        }
    }
    if super::plugins::same_plugin_root(&staged_plugins_dir(state_dir), &state_dir.join("plugins"))
    {
        return Err("Runtime staging cannot share the user plugin directory".into());
    }
    Ok(())
}

fn ensure_plugins_staged<'a>(
    state_dir: &Path,
    plugins: impl Iterator<Item = &'a PluginDescriptor>,
) -> Result<Vec<PathBuf>, String> {
    let runtime = state_dir.join("runtime");
    fs::create_dir_all(&runtime).map_err(|e| e.to_string())?;
    let _lock = crate::support::FileLock::acquire(&runtime.join("staging.lock"))?;
    check_staging_paths(state_dir)?;
    super::plugins::cleanup_retired_companion(state_dir)?;
    let candidate = runtime.join(format!(".staging-{}", try_random_hex(12)?));
    fs::create_dir(&candidate).map_err(|e| e.to_string())?;
    let _cleanup = Candidate(candidate.clone());
    let bin_dir = candidate.join("bin");
    if state_dir.join("bin").exists() {
        copy_dir_recursive(&state_dir.join("bin"), &bin_dir, |_, _| false)?;
    }
    fs::create_dir_all(&bin_dir).map_err(|e| e.to_string())?;
    fs::set_permissions(&bin_dir, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let exe = stable_path(&exe);
    let exe_str = exe.to_string_lossy();
    let plugins_dir = staged_plugins_dir(state_dir);
    let mut written = Vec::new();
    let mut publications = Vec::new();
    let package = resolve_package_root();
    for plugin in plugins {
        let target = plugins_dir.join(&plugin.id);
        let bundled = super::plugins::distribution_plugin(&package, Some(state_dir), &plugin.id);
        // Explicit setup and repair compare contents; recurring checks use metadata.
        if is_plugin_dir_intact(&target, plugin, bundled.as_ref(), true) {
            continue;
        }
        let source = bundled
            .as_ref()
            .filter(|p| valid_plugin_command(&p.plugin_dir, &p.command[0]))
            .unwrap_or(plugin);
        if !valid_plugin_command(&source.plugin_dir, &source.command[0]) {
            return Err(format!(
                "PLUGIN_LOAD_ERROR: Invalid staged executable for {}",
                plugin.id
            ));
        }
        if super::plugins::same_plugin_root(&source.plugin_dir, &target) {
            continue;
        }
        let staged = candidate.join(&plugin.id);
        copy_dir_recursive(&source.plugin_dir, &staged, plugin_source_only)?;
        let parsed = super::plugins::parse_manifest_dir(&staged, true)?;
        if !valid_plugin_command(&staged, &parsed.command[0]) {
            return Err(format!(
                "PLUGIN_LOAD_ERROR: Invalid staged executable for {}",
                plugin.id
            ));
        }
        publications.push((staged, target.clone()));
        written.push(target);
    }
    // A detached distribution (e.g. a container) may not live beside the binary.
    // Carry its source forward; discovery already knows where the runtime generation lives.
    let distribution = super::plugins::distribution_override(Some(state_dir))
        .map(|dir| {
            format!(
                "export CITO_BUILTIN_PLUGINS_DIR={}\n",
                shell_quote(&dir.to_string_lossy())
            )
        })
        .unwrap_or_default();
    for bin_name in ["cito", "cito-mcp"] {
        let shim_path = bin_dir.join(bin_name);
        let entry = if bin_name == "cito-mcp" {
            format!("export CITO_ENDPOINT_PID=\"\u{24}{{CITO_ENDPOINT_PID:-\u{24}PPID}}\"\nif [ \"\u{24}#\" -eq 0 ]; then\n  exec {} mcp-stdio\nfi\n", shell_quote(&exe_str))
        } else {
            String::new()
        };
        let script = format!(
            "#!/bin/sh\n{distribution}{entry}exec {} \"\u{24}@\"\n",
            shell_quote(&exe_str)
        );
        // Generated shims replace copied entries; resource symlinks stay untouched.
        match fs::symlink_metadata(&shim_path) {
            Ok(_) => fs::remove_file(&shim_path).map_err(|e| e.to_string())?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
        fs::write(&shim_path, script).map_err(|e| e.to_string())?;
        fs::set_permissions(&shim_path, fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
        written.push(state_dir.join("bin").join(bin_name));
    }
    // Validate every candidate and shim before changing any published generation.
    for (staged, target) in publications {
        publish_directory(&staged, &target)?;
    }
    publish_directory(&bin_dir, &state_dir.join("bin"))?;
    Ok(written)
}

#[derive(Debug)]
pub(crate) struct Candidate(PathBuf);
impl Drop for Candidate {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn plugin_source_only(name: &std::ffi::OsStr, kind: fs::FileType) -> bool {
    !kind.is_dir() && (name == "README.md" || name.as_encoded_bytes().ends_with(b".rs"))
}

fn copy_dir_recursive(
    src: &Path,
    dst: &Path,
    skip: fn(&std::ffi::OsStr, fs::FileType) -> bool,
) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(src).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        if skip(&name, kind) {
            continue;
        }
        let path = entry.path();
        let target = dst.join(name);
        if kind.is_symlink() {
            std::os::unix::fs::symlink(fs::read_link(&path).map_err(|e| e.to_string())?, &target)
                .map_err(|e| e.to_string())?;
        } else if kind.is_dir() {
            copy_dir_recursive(&path, &target, skip)?;
        } else {
            fs::copy(&path, &target).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Publish a validated directory generation without exposing a missing target.
fn publish_directory(candidate: &Path, target: &Path) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    publish_directory_generation(
        candidate,
        target,
        target.try_exists().map_err(|e| e.to_string())?,
    )
}

// Pin the publication mode at destination selection, not after the copy finishes.
fn publish_directory_generation(
    candidate: &Path,
    target: &Path,
    replace: bool,
) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;
    let from =
        std::ffi::CString::new(candidate.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    let to = std::ffi::CString::new(target.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    // SAFETY: both paths are live NUL-terminated strings on the same filesystem.
    // Exchange preserves the old generation at candidate until cleanup on return.
    #[cfg(target_os = "macos")]
    let result = unsafe {
        libc::renamex_np(
            from.as_ptr(),
            to.as_ptr(),
            if replace {
                libc::RENAME_SWAP
            } else {
                libc::RENAME_EXCL
            },
        )
    };
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            if replace {
                libc::RENAME_EXCHANGE
            } else {
                libc::RENAME_NOREPLACE
            },
        )
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let result = -1;
    if result != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(())
}

pub fn launch_agent_plist_path(home_dir: &Path) -> PathBuf {
    home_dir
        .join("Library")
        .join("LaunchAgents")
        .join("com.tefx.cito.daemon.plist")
}

pub fn inspect_launch_at_login(home_dir: &Path) -> bool {
    let plist = launch_agent_plist_path(home_dir);
    if let Ok(raw) = fs::read_to_string(plist) {
        raw.contains("com.tefx.cito.daemon") && raw.contains("<true/>")
    } else {
        false
    }
}

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub fn set_launch_at_login(
    enabled: bool,
    state_dir: &Path,
    home_dir: &Path,
    plugins: &LoadedPlugins,
) -> Result<PathBuf, String> {
    let plist_path = launch_agent_plist_path(home_dir);
    if !enabled {
        match fs::remove_file(&plist_path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
        return Ok(plist_path);
    }
    ensure_cli_shims_native(state_dir, plugins)?;
    let bin_dir = state_dir.join("bin");
    let cito_bin = bin_dir.join("cito");
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let native = stable_path(&exe);
    // Resolve the registered outer application when the installation backing the shim has moved.
    let launch = r#"if [ -x "$1" ] && [ -x "$2" ]; then exec "$1" daemon; fi
app=$(/usr/bin/osascript -l JavaScript -e 'ObjC.import("AppKit"); const url = $.NSWorkspace.sharedWorkspace.URLForApplicationWithBundleIdentifier("one.tefx.cito"); ObjC.unwrap(url.path);') || exit 1
[ -n "$app" ] && [ -x "$app/Contents/MacOS/Cito" ] || exit 1
exec "$app/Contents/MacOS/Cito" daemon"#;
    let path_val = format!(
        "{}:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
        bin_dir.display()
    );
    let config_path = match env::var("CITO_CONFIG_PATH") {
        Ok(raw) => expand_home_dir(&raw, "CITO_CONFIG_PATH", Some(&home_dir.to_string_lossy()))?,
        Err(_) => state_dir.join("config.json"),
    };
    let config_env = if config_path != state_dir.join("config.json") {
        format!(
            "<key>CITO_CONFIG_PATH</key><string>{}</string>",
            escape_xml(&config_path.to_string_lossy())
        )
    } else {
        String::new()
    };
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
           <key>Label</key>\n\
           <string>com.tefx.cito.daemon</string>\n\
           <key>AssociatedBundleIdentifiers</key>\n\
           <array><string>one.tefx.cito</string></array>\n\
           <key>ProgramArguments</key>\n\
           <array>\n\
             <string>/bin/sh</string>\n\
             <string>-c</string>\n\
             <string>{}</string>\n\
             <string>cito-login</string>\n\
             <string>{}</string>\n\
             <string>{}</string>\n\
           </array>\n\
           <key>RunAtLoad</key>\n\
           <true/>\n\
           <key>KeepAlive</key>\n\
           <false/>\n\
           <key>EnvironmentVariables</key>\n\
           <dict>\n\
             <key>HOME</key>\n\
             <string>{}</string>\n\
             <key>PATH</key>\n\
             <string>{}</string>\n\
             <key>CITO_STATE_DIR</key>\n\
             <string>{}</string>\n\
             {config_env}\n\
           </dict>\n\
         </dict>\n\
         </plist>\n",
        escape_xml(launch),
        escape_xml(&cito_bin.to_string_lossy()),
        escape_xml(&native.to_string_lossy()),
        escape_xml(&home_dir.to_string_lossy()),
        escape_xml(&path_val),
        escape_xml(&state_dir.to_string_lossy()),
    );
    if let Some(parent) = plist_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    crate::support::atomic_write_with_mode(&plist_path, xml.as_bytes(), Some(0o644))?;
    Ok(plist_path)
}

pub(crate) fn mutate_file<F>(
    target: &str,
    path: &Path,
    dry_run: bool,
    mode: Option<u32>,
    transform: F,
) -> Result<SetupAction, String>
where
    F: FnOnce(Option<&str>) -> Result<(String, Option<String>, String), String>,
{
    // Validate before acquiring the shared mutation lock or creating directories.
    crate::plugins::read_config_text(path)?;
    let mut detail = String::new();
    let mut conflict = false;
    let canonical = crate::support::publication_target(path)?;
    // Share the daemon's canonical .lock while retaining plugin mutation's
    // private backups and .cito.lock protocol inside this exclusion boundary.
    let action = crate::plugins::with_config_lock_mode(&canonical, dry_run, || {
        crate::support::mutate_with_mode(
            &json!({"op":"setup_apply","dry_run":dry_run}),
            target,
            &canonical,
            mode,
            |old| {
                let (status, next, description) = transform(old)?;
                detail = description;
                conflict = status == "conflict";
                Ok(if status == "unchanged" || conflict {
                    old.map(str::to_owned)
                } else {
                    next
                })
            },
        )
    })?;
    Ok(SetupAction {
        target: target.into(),
        path: action["path"].as_str().unwrap_or("").into(),
        status: if conflict {
            "conflict"
        } else {
            action["status"].as_str().unwrap_or("unchanged")
        }
        .into(),
        backup_path: action["backupPath"].as_str().map(str::to_owned),
        detail,
    })
}

fn setup_request(
    plugin: &PluginDescriptor,
    op: &str,
    force: bool,
    dry_run: bool,
) -> Result<Value, String> {
    let (state_dir, _, _) = resolve_state_and_config_paths()?;
    let plugin_dir = selected_plugin_dir(&state_dir, plugin);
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

fn plugin_setup_actions(
    plugin: &PluginDescriptor,
    op: &str,
    force: bool,
    dry_run: bool,
) -> Result<Vec<SetupAction>, String> {
    let response = setup_request(plugin, op, force, dry_run)?;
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

fn cleanup_warning(target: &str, path: &Path, error: &str) -> SetupAction {
    SetupAction {
        target: target.into(),
        path: path.display().to_string(),
        status: "warning".into(),
        backup_path: None,
        detail: super::cli::presentation_error(error),
    }
}

pub(super) struct IntegrationRemoval<'a> {
    ready: Vec<(&'a PluginDescriptor, Vec<SetupAction>)>,
    actions: Vec<SetupAction>,
}

impl<'a> IntegrationRemoval<'a> {
    pub(super) fn preflight(plugins: &'a LoadedPlugins) -> Self {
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

    fn preview(mut self) -> Vec<SetupAction> {
        self.actions
            .extend(self.ready.into_iter().flat_map(|(_, plan)| plan));
        self.actions
    }

    pub(super) fn apply(mut self) -> Vec<SetupAction> {
        for (plugin, _) in self.ready {
            match remove_plugin_setup(plugin) {
                Ok(removed) => self.actions.extend(removed),
                Err(error) => {
                    self.actions
                        .push(cleanup_warning(&plugin.id, &plugin.plugin_dir, &error))
                }
            }
        }
        self.actions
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
        super::config::validate_default_hub_refs(&snapshot.recovery_object())?;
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
                    "installed":null,"configured":null,"paths":[],"status":"error","error":crate::core::cli::presentation_error(&error)}));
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
    let host_hub = rest_obj
        .get("host_hub")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_else(|| {
            let mut m = Map::new();
            m.insert("enabled".to_string(), json!(false));
            m.insert("port".to_string(), json!(4291));
            m.insert("token".to_string(), json!(""));
            m
        });
    let _ = state_dir;
    json!({
        "configPath": config_path.to_string_lossy(),
        "configExists": config_exists,
        "default_hub": default_hub,
        "hubs": hubs_out,
        "harnesses": harnesses,
        "host_name": super::identity::host_name_status(rest_obj.get("host_name").and_then(Value::as_str), None),
        "host_hub": host_hub,
        "launchAtLogin": inspect_launch_at_login(home_dir),
    })
}

use super::config::ConfigSnapshot;
use crate::plugins::try_normalize_existing_config;

mod app_bundle;
#[cfg(target_os = "macos")]
pub(crate) mod bundle_install;
#[cfg(target_os = "macos")]
mod relocation;
#[cfg(target_os = "macos")]
pub use relocation::handle_bundle_launch;
const RELOCATION_LOCK: &str = "runtime/relocate.lock";
#[cfg(test)]
use app_bundle::build_mac_app_bundle_from_root;
pub use app_bundle::build_mac_app_bundle_native;
fn resolve_app_bundle_path(dest_dir: Option<&str>, state_dir: &Path) -> Result<PathBuf, String> {
    let base_dest = match dest_dir {
        Some(dest) => expand_home_dir(dest, "destDir", None)?,
        None => state_dir.join("Applications"),
    };
    Ok(if base_dest.to_string_lossy().ends_with(".app") {
        base_dest
    } else {
        base_dest.join("Cito.app")
    })
}

pub(super) fn read_normalized_config(
    path: &Path,
) -> Result<super::config::NormalizedConfig, String> {
    crate::plugins::read_config_text(path)
        .and_then(|raw| try_normalize_existing_config(raw.as_deref()))
}

fn daemon_control_config(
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
pub(super) fn acquire_daemon_owner(state_dir: &Path) -> Result<fs::File, String> {
    fs::create_dir_all(state_dir).map_err(|e| e.to_string())?;
    let owner = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(state_dir.join("daemon.lock"))
        .map_err(|e| e.to_string())?;
    // SAFETY: the returned descriptor owns the lock until drop.
    if unsafe { libc::flock(owner.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("Daemon owner lock is held".into());
    }
    Ok(owner)
}

fn remove_matching_files(dir: &Path, matches: impl Fn(&[u8]) -> bool) -> Result<(), String> {
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if matches(entry.file_name().as_encoded_bytes()) {
            fs::remove_file(entry.path())
                .map_err(|e| format!("{}: {e}", entry.path().display()))?;
        }
    }
    Ok(())
}

pub(super) fn purge_database_files(dir: &Path) -> Result<(), String> {
    remove_matching_files(dir, is_sqlite_data)
}

pub(super) fn finish_data_purge(dir: &Path, database: Result<(), String>) -> Result<(), String> {
    let tokens = remove_matching_files(dir, |name| name.starts_with(b"oidc-token-"));
    let activity = match fs::remove_dir_all(dir.join("activity")) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "STATE_ERROR: Cannot remove session activity metadata: {error}"
        )),
    };
    let errors: Vec<_> = [
        database,
        tokens,
        activity,
        super::updater::purge_locked(dir),
    ]
    .into_iter()
    .filter_map(Result::err)
    .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

fn is_sqlite_data(name: &[u8]) -> bool {
    name.starts_with(b"state.sqlite") || name.starts_with(b"hub.sqlite")
}

fn retire_offline(
    config: &crate::plugins::NativeConfig,
    plugins: &LoadedPlugins,
) -> Result<Vec<SetupAction>, String> {
    let dir = &config.state_dir;
    if !dir
        .join("state.sqlite")
        .try_exists()
        .map_err(|e| e.to_string())?
    {
        return Ok(Vec::new());
    }
    let state = super::state::LocalState::open(dir)?;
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
        let retired = db.execute("UPDATE local_listeners SET status='UNLISTENED',updated_at=?,retirement_reason='disconnected',dispatcher_token=NULL,lease_until_ms=0
                                  WHERE status='ACTIVE' AND harness<>'human'", &[json!(crate::plugins::now_ms())])?;
        Ok(retired != 0)
    })?;
    if !retired {
        return Ok(Vec::new());
    }
    let mut warnings = vec![cleanup_warning(
        "cito",
        dir,
        "Local bindings stopped; Hub detach could not be confirmed offline",
    )];
    // With no live receivers, the canonical badge reconciler only clears
    // persisted endpoints. Always settle its workers before driver removal.
    let mut activity = super::session_activity::SessionActivity::new(config, plugins);
    let tick = activity.tick(&state, &[]);
    let shutdown = activity.shutdown();
    for error in [tick.err(), shutdown.err()].into_iter().flatten() {
        warnings.push(cleanup_warning(
            "cito",
            dir,
            &format!("Badge cleanup failed: {error}"),
        ));
    }
    Ok(warnings)
}

pub(super) fn validate_purge_target(
    config: &crate::plugins::NativeConfig,
    target: &Path,
) -> Result<(), String> {
    let state = crate::support::profile_target(&config.state_dir, |_| {})?;
    let deletes_config = |path: &Path| {
        path.starts_with(state.join("activity"))
            || path.starts_with(state.join(super::updater::WORK))
            || path == state.join(super::updater::CACHE)
            || path == state.join(super::updater::LOCK)
            || (path.parent() == Some(&state)
                && path.file_name().is_some_and(|name| {
                    let name = name.as_encoded_bytes();
                    is_sqlite_data(name)
                        || name.starts_with(b"oidc-token-")
                        || name.starts_with(b"update-check.json.tmp-")
                }))
    };
    let mut deletes_alias = false;
    crate::support::profile_target(&config.config_path, |p| deletes_alias |= deletes_config(p))?;
    if deletes_alias || deletes_config(target) {
        return Err("Config path conflicts with local data to purge".into());
    }
    Ok(())
}

fn disconnect_offline(
    config: &crate::plugins::NativeConfig,
    before: &ConfigSnapshot,
    target: &Path,
    purge: bool,
) -> Result<Value, String> {
    let dir = &config.state_dir;
    let _update = purge.then(|| super::updater::try_lock(dir)).transpose()?;
    let _owner = acquire_daemon_owner(dir)?;
    // An absent matching health response can also mean a foreign or unhealthy listener.
    let _endpoint = std::net::TcpListener::bind(("127.0.0.1", config.daemon_port))
        .map_err(|e| format!("Cannot reserve daemon endpoint for disconnect: {e}"))?;
    crate::plugins::with_config_lock(target, || {
        before.check_current(&config.config_path)?;
        if crate::support::publication_target(&config.config_path)? != target {
            return Err("STALE_GENERATION: Configuration target changed during disconnect".into());
        }
        if purge {
            validate_purge_target(config, target)?;
        }
        let plugins = crate::plugins::load_plugins_readonly(dir);
        let mut actions = if purge {
            Vec::new()
        } else {
            retire_offline(config, &plugins)?
        };
        actions.extend(IntegrationRemoval::preflight(&plugins).apply());
        if purge {
            set_launch_at_login(false, dir, &config.home_dir, &plugins)?;
            before.reset_hubs_locked(&config.config_path, target)?;
            finish_data_purge(dir, purge_database_files(dir)).map_err(|e| {
                format!(
                    "RESET_INCOMPLETE: Configuration reset committed; local data purge failed: {e}"
                )
            })?;
        }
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
    let resolved_config = crate::support::publication_target(config_path)?;
    let _relocating =
        crate::support::FileLock::try_acquire_exclusive(&state_dir.join(RELOCATION_LOCK))?
            .ok_or("Application relocation in progress; try uninstall again after it finishes")?;
    let _updating = super::updater::try_lock(state_dir)?;
    let mut before = ConfigSnapshot::read(config_path)?;
    let config = daemon_control_config(state_dir, config_path, home_dir, Some(&before))?;
    let default_hub = config.default_hub.clone();
    let mut actions = Vec::new();
    if let Some(health) = crate::plugins::probe_daemon_health(&config) {
        before.check_current(config_path)?;
        if purge_data {
            // Recovery cannot depend on a request that reads or writes SQLite.
            actions.push(cleanup_warning(
                "cito",
                state_dir,
                "Hub detach was not confirmed before data purge",
            ));
        } else {
            let response = crate::plugins::http_post_json(
                config.daemon_port,
                "/control",
                r#"{"op":"unlisten_all"}"#,
                Duration::from_millis(5000),
            )?;
            let receipt: Value = serde_json::from_str(&response.body)
                .map_err(|_| "Invalid daemon unlisten_all receipt; uninstall aborted")?;
            if response.status == 200 && receipt["ok"] == true {
                if receipt["detach_status"] == "pending" {
                    actions.push(removal_action(
                        "cito",
                        state_dir,
                        &receipt,
                        "Agent listeners stopped on this Mac",
                    ));
                } else if let Some(warning) = receipt["warning"].as_str() {
                    actions.push(cleanup_warning("cito", state_dir, warning));
                }
            } else if let Some(error) = deferred_detach(response.status, &receipt) {
                actions.push(cleanup_warning("cito", state_dir, error));
            } else {
                return Err("Daemon refused unlisten_all; uninstall aborted".into());
            }
            // unlisten_all can persist Auto-Listen Off. Fence host cleanup against
            // subsequent writers using the generation returned to disk by that operation.
            before = ConfigSnapshot::read(config_path)?;
        }
        crate::plugins::stop_daemon(&config, &health)?;
    }

    let _owner = acquire_daemon_owner(state_dir)?;
    let state = fs::canonicalize(state_dir).map_err(|e| e.to_string())?;
    let mut config_targets = vec![resolved_config.clone()];
    if purge_data {
        let default = crate::support::publication_target(&state.join("config.json"))?;
        if default.starts_with(&state) {
            config_targets.push(default);
        }
        config_targets.sort();
        config_targets.dedup();
    }
    let staging = state.join("runtime/staging.lock");
    let mut keep = vec![
        state.join("daemon.lock"),
        staging.clone(),
        state.join(RELOCATION_LOCK),
        state.join(super::updater::LOCK),
        // Only clear_work may remove this tree, even if a plugin has the same ID.
        state.join(super::updater::WORK),
    ];
    for target in &config_targets {
        let mut name = target.as_os_str().to_owned();
        name.push(".lock");
        let name = PathBuf::from(name);
        if keep.contains(&name) || keep.contains(target) {
            return Err("Config path conflicts with an ownership lock".into());
        }
        keep.push(name);
    }
    let remove = || {
        let _staging = crate::support::FileLock::acquire(&staging)?;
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
            actions.extend(retire_offline(&config, plugins)?);
        }
        actions.extend(IntegrationRemoval::preflight(plugins).apply());

        let plist_path = launch_agent_plist_path(home_dir);
        // Keep paths use physical parent directories, but retain symlink leaves.
        let physical_leaf = |p: &Path| -> Result<PathBuf, String> {
            Ok(
                fs::canonicalize(p.parent().ok_or("Missing parent directory")?)
                    .map_err(|e| e.to_string())?
                    .join(p.file_name().ok_or("Missing filename")?),
            )
        };
        if plist_path.exists() && !keep.contains(&physical_leaf(&plist_path)?) {
            fs::remove_file(&plist_path).map_err(|e| e.to_string())?;
            actions.push(SetupAction {
                target: "cito".to_string(),
                path: plist_path.to_string_lossy().to_string(),
                status: "updated".to_string(),
                backup_path: None,
                detail: "Removed LaunchAgent plist".to_string(),
            });
        }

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
            if matches!(p.id.as_str(), "plugins" | "bin" | "runtime" | "sockets") {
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

        let app_targets = [
            resolve_app_bundle_path(None, state_dir)?,
            resolve_app_bundle_path(None, home_dir)?,
        ];
        for (index, app_target) in app_targets.iter().enumerate() {
            if app_targets[..index].contains(app_target) {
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
                if !remove_except(&path, &keep).map_err(|e| e.to_string())? {
                    continue;
                }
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
                    let bak_prefix = format!("{cname}.bak.");
                    if parent.exists() {
                        for entry in fs::read_dir(parent).map_err(|e| e.to_string())? {
                            let entry = entry.map_err(|e| e.to_string())?;
                            let fname = entry.file_name().to_string_lossy().into_owned();
                            if fname == format!("{cname}.cito.lock")
                                || fname.starts_with(&bak_prefix)
                            {
                                fs::remove_file(entry.path()).map_err(|e| e.to_string())?;
                            }
                        }
                    }
                }
            }
            if config_path.exists() && !config_path.starts_with(&state) {
                fs::remove_file(config_path).map_err(|e| e.to_string())?;
            }
            if state_dir.exists() {
                // Do not recurse into a failed updater mount or unlink its active lock early.
                let work = super::updater::clear_work(&state);
                let cleanup = remove_except(&state, &keep).map_err(|e| e.to_string());
                work.and(cleanup)?;
                fs::remove_file(state.join(super::updater::LOCK)).map_err(|e| e.to_string())?;
                actions.push(SetupAction {
                    target: "cito".to_string(),
                    path: state_dir.to_string_lossy().to_string(),
                    status: "updated".to_string(),
                    backup_path: None,
                    detail: "Removed local data while retaining ownership and writer locks"
                        .to_string(),
                });
            }
        }

        Ok((default_hub, actions))
    };
    crate::plugins::with_config_lock_mode(&config_targets[0], false, || {
        match config_targets.get(1) {
            Some(other) => crate::plugins::with_config_lock_mode(other, false, remove),
            None => remove(),
        }
    })
}

use crate::support::remove_except;

fn deferred_detach(status: u16, receipt: &Value) -> Option<&str> {
    // /control serializes the daemon's legacy coded diagnostic as an error string.
    let error = receipt["error"].as_str()?;
    (status == 400
        && receipt["ok"] == false
        && super::http_boundary::coded_error(error).0 == "DETACH_PENDING")
        .then_some(error)
}

fn removal_action(target: &str, path: &Path, result: &Value, fallback: &str) -> SetupAction {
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
    {
        degraded = true;
        let message = super::cli::presentation_error(warning);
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

fn disconnect_plugin(plugin: &PluginDescriptor, dry_run: bool) -> Result<Vec<SetupAction>, String> {
    if dry_run {
        return plugin_setup_actions(plugin, "setup_remove", false, true);
    }
    let (config, _) = crate::plugins::load_native_config()?;
    crate::plugins::ensure_daemon(&config)?;
    let result = super::cli::control_request(
        &config,
        &json!({"op":"setup_remove_app","harness":plugin.id}),
    )?;
    Ok(vec![removal_action(
        &plugin.id,
        &config.state_dir,
        &result,
        "Disconnected integration",
    )])
}
fn setup_mcp_url(
    state_dir: &Path,
    config_path: &Path,
    home_dir: &Path,
    selected: Option<&str>,
) -> Result<String, String> {
    use super::config::{configured_hub_url, hub_enabled, probe_hub_health, HubProbeOutcome};
    use crate::plugins::{apply_hub_url_override, probe_daemon_health};

    let (default, mut hubs, rest) = read_normalized_config(config_path)?;
    let default = env::var("CITO_HUB")
        .ok()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(default);
    let hub = selected.unwrap_or(&default);
    let mut profile = hubs.remove(hub).ok_or("Unknown Hub")?;
    if !hub_enabled(&profile) {
        return Err("Hub is disabled".into());
    }
    apply_hub_url_override(hub, &default, &mut profile)?;
    let endpoint = configured_hub_url(&profile);
    if endpoint == "local://" {
        if rest
            .get("host_hub")
            .is_none_or(|host| host["enabled"] != true)
        {
            return Err("Hub sharing is disabled".into());
        }
        let daemon = daemon_control_config(state_dir, config_path, home_dir, None)?;
        if probe_daemon_health(&daemon).is_none() {
            return Err("Shared Hub is not running".into());
        }
        let snapshot = super::cli::control_request(&daemon, &json!({"op":"get_snapshot"}))
            .map_err(|_| "Cannot read shared Hub settings")?;
        let host = &snapshot["settings"]["host_hub"];
        if host["enabled"] != true || host["running"] != true {
            return Err("Shared Hub is not running".into());
        }
        return host["mcp_url"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| "Shared Hub MCP URL is unavailable".into());
    }
    let outcome = probe_hub_health(endpoint, true);
    match outcome {
        HubProbeOutcome::Unreachable(_) => Err("Hub is unreachable".into()),
        HubProbeOutcome::InvalidHubResponse(_) => {
            Err("Hub returned an invalid health response".into())
        }
        HubProbeOutcome::Skipped
        | HubProbeOutcome::Healthy {
            mcp_enabled: None | Some(false),
            ..
        } => Err("Hub does not advertise MCP support".into()),
        HubProbeOutcome::Healthy { mcp_url, .. } => {
            mcp_url.ok_or_else(|| "Hub does not advertise a usable MCP URL".into())
        }
    }
}

pub(super) const USAGE: &str = "Usage: cito setup [options]

  --status                         Inspect saved configuration and app integrations
  (no options)                    Set up or repair stable app integrations
  --print-mcp-url [--hub <name>]    Print the credential-free MCP URL for an enabled Hub
  --host-name <name>               Set this host's display name; pass an empty string to clear
  --url <url> [--hub <name>]        Add or update a Hub
    [--default] [--user <user>] [--auth none|token|oidc] [--token <token>]
    [--issuer <url>] [--client-id <id>] [--redirect-port <port>]
    Auth mode 'none' means No Auth.
  --trust trusted|untrusted        Set remote trust with --url or --hub <existing>
  --enable-hub <name> | --disable-hub <name> | --remove-hub <name>
  --enable <id> | --disable <id>    Connect or disconnect an app integration
  --share-hub | --no-share-hub      Enable or disable sharing the local Hub
  --share-port <port>              Set the local Hub sharing port
  --share-trust trusted|untrusted  Set trust for Share This Mac HTTP ingress
  --login-item | --no-login-item    Enable or disable launch at login
  --invite <invite> | --print-invite
  --build-app [path] | --open-app
  --disconnect-all                 Stop local agent listeners and remove their integrations
  --uninstall                      Also stop the daemon and remove Cito-managed runtime files
    [--purge-data]                  Explicitly delete local history, inbox data, and credentials

Disconnect and uninstall retain local data unless you pass --purge-data.
Use the package manager to uninstall a package-managed app.
Use --enable <id> again to repair one integration, or --force to replace a
conflicting registration. Mutating setup can migrate legacy configuration.
CITO_STATE_DIR and CITO_CONFIG_PATH select the profile; CITO_PLUGIN_PATH and
CITO_PLUGIN_DIR override plugin discovery. CITO_HOST_NAME overrides the saved name.
A saved change does not confirm a live reload. Follow the app's reload guidance.

Other options: --dry-run (preview, no writes or daemon startup), --force, --json";

pub fn run_setup_cli(args: &[String]) {
    let run = || -> Result<bool, String> {
        if args == ["--open-app"] {
            #[cfg(target_os = "macos")]
            if relocation::intercept()? {
                return Ok(false);
            }
            let (config, plugins) = crate::plugins::load_native_config()?;
            crate::plugins::with_config_lock(&config.config_path, || {
                let (_, _, rest) = read_normalized_config(&config.config_path)?;
                if super::config::read_launch_at_login(rest.get("launch_at_login"))? == Some(true)
                    && !launch_agent_plist_path(&config.home_dir)
                        .try_exists()
                        .map_err(|e| e.to_string())?
                {
                    set_launch_at_login(true, &config.state_dir, &config.home_dir, &plugins)?;
                }
                Ok(())
            })?;
            crate::plugins::ensure_daemon(&config)?;
            if env::var("CITO_DISABLE_UI").as_deref() != Ok("1") {
                super::cli::control_request(&config, &json!({"op":"reopen_ui"}))?;
            }
            return Ok(false);
        }
        let (state_dir, config_path, home_dir) = resolve_state_and_config_paths()?;

        let mut status_only = false;
        let mut dry_run = false;
        let mut force = false;
        let mut json_output = false;
        let mut uninstall = false;
        let mut invite: Option<String> = None;
        let mut print_invite = false;
        let mut print_mcp_url = false;
        let mut disconnect_all = false;
        let mut purge_data = false;
        let mut set_default = false;
        let mut launch_at_login: Option<bool> = None;
        let mut build_app = false;
        let mut build_app_dest: Option<String> = None;
        let mut share_hub: Option<bool> = None;
        let mut share_port: Option<i64> = None;
        let mut share_trust = None;
        let mut hub_trust = None;
        let mut host_name = None;
        let mut hub_name: Option<String> = None;
        let mut hub_url: Option<String> = None;
        let mut hub_auth: Option<String> = None;
        let mut hub_user: Option<String> = None;
        let mut hub_token: Option<String> = None;
        let mut hub_issuer: Option<String> = None;
        let mut hub_client_id: Option<String> = None;
        let mut hub_redirect_port: Option<Value> = None;
        let mut enable_hubs: Vec<String> = Vec::new();
        let mut disable_hubs: Vec<String> = Vec::new();
        let mut remove_hubs: Vec<String> = Vec::new();
        let mut enable_harnesses: Vec<String> = Vec::new();
        let mut disable_harnesses: Vec<String> = Vec::new();

        let read_val = |arg: &str, idx: usize, flag: &str| -> Result<(String, usize), String> {
            let mut next = idx;
            let allow_empty = matches!(flag, "--issuer" | "--client-id" | "--redirect-port");
            let value = super::cli_value::read(args, &mut next, flag, allow_empty)?;
            let value = if arg.contains('=') && !matches!(flag, "--client-id" | "--issuer") {
                value.trim()
            } else {
                value
            };
            if value.is_empty() && !allow_empty {
                return Err(format!("Missing value for {flag}"));
            }
            Ok((value.to_owned(), next))
        };

        let mut i = 0;
        while i < args.len() {
            let arg = &args[i];
            if arg == "--status" {
                status_only = true;
            } else if arg == "--dry-run" {
                dry_run = true;
            } else if arg == "--force" {
                force = true;
            } else if arg == "--json" {
                json_output = true;
            } else if arg == "--uninstall" {
                uninstall = true;
            } else if arg == "--invite" || arg.starts_with("--invite=") {
                let (v, next_i) = read_val(arg, i, "--invite")?;
                invite = Some(v);
                i = next_i;
            } else if arg == "--print-invite" {
                print_invite = true;
            } else if arg == "--print-mcp-url" {
                print_mcp_url = true;
            } else if arg == "--disconnect-all" {
                disconnect_all = true;
            } else if arg == "--purge-data" {
                purge_data = true;
            } else if arg == "--default" {
                set_default = true;
            } else if matches!(arg.as_str(), "--login-item" | "--no-login-item") {
                let enabled = arg == "--login-item";
                if launch_at_login.replace(enabled) == Some(!enabled) {
                    return Err("--login-item and --no-login-item are mutually exclusive".into());
                }
            } else if matches!(arg.as_str(), "--share-hub" | "--no-share-hub") {
                let enabled = arg == "--share-hub";
                if share_hub.replace(enabled) == Some(!enabled) {
                    return Err("--share-hub and --no-share-hub are mutually exclusive".into());
                }
            } else if let flag @ ("--trust" | "--share-trust") =
                arg.split_once('=').map_or(arg.as_str(), |(flag, _)| flag)
            {
                let (value, next_i) = read_val(arg, i, flag)?;
                let trust =
                    super::config::HubTrust::from_config(Some(&json!(value)), false)?.as_str();
                if flag == "--trust" {
                    hub_trust = Some(trust);
                } else {
                    share_trust = Some(trust);
                }
                i = next_i;
            } else if arg == "--share-port" || arg.starts_with("--share-port=") {
                let (v, next_i) = read_val(arg, i, "--share-port")?;
                share_port = Some(v.parse::<i64>().unwrap_or(-1));
                i = next_i;
            } else if arg == "--build-app" || arg.starts_with("--build-app=") {
                build_app = true;
                if let Some(rest) = arg.strip_prefix("--build-app=") {
                    if !rest.trim().is_empty() {
                        build_app_dest = Some(rest.trim().to_string());
                    }
                } else if let Some(next) = args.get(i + 1) {
                    if !next.starts_with('-') {
                        build_app_dest = Some(next.clone());
                        i += 1;
                    }
                }
            } else if arg == "--host-name" || arg.starts_with("--host-name=") {
                let value = json!(super::cli_value::read(args, &mut i, "--host-name", true)?);
                host_name = Some(super::config::validate_host_name(&value)?.map(str::to_owned));
            } else if arg == "--hub" || arg.starts_with("--hub=") {
                let (v, next_i) = read_val(arg, i, "--hub")?;
                hub_name = Some(v);
                i = next_i;
            } else if arg == "--url" || arg.starts_with("--url=") {
                let (v, next_i) = read_val(arg, i, "--url")?;
                hub_url = Some(v);
                i = next_i;
            } else if arg == "--user" || arg.starts_with("--user=") {
                let (v, next_i) = read_val(arg, i, "--user")?;
                if !crate::plugins::validate_user(&v) {
                    return Err("INVALID_INPUT: Invalid user".into());
                }
                hub_user = Some(v);
                i = next_i;
            } else if arg == "--auth" || arg.starts_with("--auth=") {
                let (v, next_i) = read_val(arg, i, "--auth")?;
                hub_auth = Some(crate::plugins::canonical_auth_mode(&v)?);
                i = next_i;
            } else if arg == "--token" || arg.starts_with("--token=") {
                let (v, next_i) = read_val(arg, i, "--token")?;
                hub_token = Some(v);
                i = next_i;
            } else if arg == "--issuer" || arg.starts_with("--issuer=") {
                let (v, next_i) = read_val(arg, i, "--issuer")?;
                hub_issuer = Some(v);
                i = next_i;
            } else if arg == "--client-id" || arg.starts_with("--client-id=") {
                let (v, next_i) = read_val(arg, i, "--client-id")?;
                hub_client_id = Some(v);
                i = next_i;
            } else if arg == "--redirect-port" || arg.starts_with("--redirect-port=") {
                let (v, next_i) = read_val(arg, i, "--redirect-port")?;
                hub_redirect_port = Some(if v.is_empty() {
                    Value::Null
                } else {
                    json!(v.parse::<u16>().map_err(|_| {
                        "INVALID_INPUT: redirect port must be an integer from 0 to 65535"
                    })?)
                });
                i = next_i;
            } else if arg == "--enable-hub" || arg.starts_with("--enable-hub=") {
                let (v, next_i) = read_val(arg, i, "--enable-hub")?;
                enable_hubs.push(v);
                i = next_i;
            } else if arg == "--disable-hub" || arg.starts_with("--disable-hub=") {
                let (v, next_i) = read_val(arg, i, "--disable-hub")?;
                disable_hubs.push(v);
                i = next_i;
            } else if arg == "--remove-hub" || arg.starts_with("--remove-hub=") {
                let (v, next_i) = read_val(arg, i, "--remove-hub")?;
                remove_hubs.push(v);
                i = next_i;
            } else if arg == "--enable" || arg.starts_with("--enable=") {
                let (v, next_i) = read_val(arg, i, "--enable")?;
                enable_harnesses.push(v);
                i = next_i;
            } else if arg == "--disable" || arg.starts_with("--disable=") {
                let (v, next_i) = read_val(arg, i, "--disable")?;
                disable_harnesses.push(v);
                i = next_i;
            } else if arg.starts_with('-') {
                return Err(format!("Unknown flag: {arg}"));
            } else {
                return Err(format!("Unexpected argument: {arg}"));
            }
            i += 1;
        }

        if purge_data && !(uninstall || disconnect_all) {
            return Err("--purge-data requires --uninstall or --disconnect-all".into());
        }
        for (present, flag) in [
            (hub_user.is_some(), "--user"),
            (set_default, "--default"),
            (hub_auth.is_some(), "--auth"),
            (hub_token.is_some(), "--token"),
            (hub_issuer.is_some(), "--issuer"),
            (hub_client_id.is_some(), "--client-id"),
            (hub_redirect_port.is_some(), "--redirect-port"),
        ] {
            if present && hub_url.is_none() {
                return Err(format!("{flag} requires --url"));
            }
        }
        if hub_trust.is_some() && hub_url.is_none() && hub_name.is_none() {
            return Err("--trust requires --url or --hub <existing>".into());
        }
        if hub_name.is_some() && hub_url.is_none() && hub_trust.is_none() && !print_mcp_url {
            return Err("--hub requires --url, --trust or --print-mcp-url".into());
        }
        let mut host_patch = json!({});
        for (key, value) in [
            ("enabled", json!(share_hub)),
            ("port", json!(share_port)),
            ("trust", json!(share_trust)),
        ] {
            if !value.is_null() {
                host_patch[key] = value;
            }
        }
        let host_edit = share_hub.is_some() || share_port.is_some() || share_trust.is_some();
        let hub_edit = hub_url.is_some() || hub_trust.is_some();

        // Status can accompany build-app as a read-only query; it must never publish a bundle.
        let primary = [
            status_only,
            uninstall,
            build_app && !status_only,
            invite.is_some(),
            print_invite,
            print_mcp_url,
            disconnect_all,
        ];
        let editing = hub_edit
            || host_name.is_some()
            || host_edit
            || !enable_hubs.is_empty()
            || !disable_hubs.is_empty()
            || !remove_hubs.is_empty()
            || !enable_harnesses.is_empty()
            || !disable_harnesses.is_empty()
            || launch_at_login.is_some();
        if primary.into_iter().filter(|active| *active).count() > 1
            || (primary.contains(&true) && editing)
        {
            return Err(
                "Primary setup operations must be used separately from other setup operations"
                    .into(),
            );
        }
        if enable_hubs
            .iter()
            .any(|hub| disable_hubs.contains(hub) || remove_hubs.contains(hub))
            || disable_hubs.iter().any(|hub| remove_hubs.contains(hub))
            || enable_harnesses
                .iter()
                .any(|harness| disable_harnesses.contains(harness))
        {
            return Err("Conflicting setup operations for the same target".into());
        }
        if print_mcp_url {
            let url = setup_mcp_url(&state_dir, &config_path, &home_dir, hub_name.as_deref())?;
            println!("{url}");
            return Ok(false);
        }
        if invite.is_some() || print_invite || disconnect_all {
            let action = if let Some(invite) = invite {
                json!({"op":"paste_hub_invite","invite":invite})
            } else if print_invite {
                json!({"op":"get_snapshot"})
            } else {
                json!({"op":"setup_disconnect_all","purge_data":purge_data})
            };
            if dry_run {
                if disconnect_all {
                    let target = crate::support::publication_target(&config_path)?;
                    let before = ConfigSnapshot::read(&config_path)?;
                    let config =
                        daemon_control_config(&state_dir, &config_path, &home_dir, Some(&before))?;
                    if purge_data {
                        validate_purge_target(&config, &target)?;
                    }
                    let plugins = crate::plugins::load_plugins_readonly(&state_dir);
                    let actions = IntegrationRemoval::preflight(&plugins).preview();
                    let mut receipt = json!({"ok":true,"dry_run":true,"op":action["op"],
                        "purge_data":purge_data,"configPath":config_path,"stateDir":state_dir,
                        "actions":actions.iter().map(SetupAction::to_json).collect::<Vec<_>>()});
                    receipt["detail"] = json!(if purge_data {
                        "Disconnect local agent integrations, reset configuration and delete local data"
                    } else {
                        "Disconnect local agent integrations; retain configuration and local data"
                    });
                    println!("{receipt}");
                } else {
                    let mut receipt = json!({"ok":true,"dry_run":true,"op":action["op"],
                        "configPath":config_path,"stateDir":state_dir});
                    let detail = if let Some(invite) = action["invite"].as_str() {
                        let (raw, _) = ConfigSnapshot::read(&config_path)?.invite_config()?;
                        let admitted = super::daemon::host_hub::admit_hub_invite(invite, &raw)?;
                        receipt["config"] = admitted.summary(&raw);
                        "Import an invite into this profile; live availability not checked"
                    } else {
                        read_normalized_config(&config_path)?;
                        "Print an invite from the running shared Hub; live availability not checked"
                    };
                    receipt["detail"] = json!(detail);
                    println!("{receipt}");
                }
                return Ok(false);
            }
            let config = if disconnect_all {
                let target = crate::support::publication_target(&config_path)?;
                let before = ConfigSnapshot::read(&config_path)?;
                let config =
                    daemon_control_config(&state_dir, &config_path, &home_dir, Some(&before))?;
                if crate::plugins::probe_daemon_health(&config).is_none() {
                    // Do not start a daemon just to remove data it may not be able to open.
                    println!(
                        "{}",
                        disconnect_offline(&config, &before, &target, purge_data)?
                    );
                    return Ok(false);
                }
                before.check_current(&config_path)?;
                config
            } else {
                let (config, _) = crate::plugins::load_native_config()?;
                crate::plugins::ensure_daemon(&config)?;
                config
            };
            let result = super::cli::control_request(&config, &action)?;
            if print_invite {
                let host = &result["settings"]["host_hub"];
                if host["enabled"] != true {
                    return Err("Hub sharing is disabled".into());
                }
                if host["running"] != true {
                    return Err("Shared Hub is not running".into());
                }
                let command = host["invite_command"]
                    .as_str()
                    .ok_or("Invite unavailable")?;
                if json_output {
                    println!("{}", json!({"ok":true,"invite_command":command}));
                } else {
                    println!("{command}");
                }
            } else {
                println!("{result}");
            }
            return Ok(false);
        }
        let plugins = crate::plugins::load_plugins_readonly(&state_dir);
        for h in enable_harnesses.iter().chain(&disable_harnesses) {
            if plugins.rejected_ids.contains(h) {
                return Err(format!(
                    "PLUGIN_LOAD_ERROR: Invalid plugin manifest for {h}"
                ));
            }
            if !validate_harness_id(h) || !plugins.agent_plugins().iter().any(|p| &p.id == h) {
                return Err(format!("Unknown harness: {h}"));
            }
        }
        if dry_run && (build_app || uninstall) {
            let before = uninstall
                .then(|| ConfigSnapshot::read(&config_path))
                .transpose()?;
            let current_default =
                daemon_control_config(&state_dir, &config_path, &home_dir, before.as_ref())?
                    .default_hub;
            let action = SetupAction {
                target: "cito".to_string(),
                path: if build_app {
                    app_bundle::bundle_inputs(
                        build_app_dest.as_deref(),
                        &state_dir,
                        &resolve_package_root(),
                    )?
                    .destination
                    .to_string_lossy()
                    .into_owned()
                } else {
                    state_dir.to_string_lossy().into_owned()
                },
                status: "planned".to_string(),
                backup_path: None,
                detail: if build_app {
                    "Build application bundle".to_string()
                } else if purge_data {
                    "Unlisten all, stop daemon, remove integrations and purge local data"
                        .to_string()
                } else {
                    "Stop local agent listeners and daemon, remove integrations and runtime files; retain local data".to_string()
                },
            };
            let mut actions = vec![action];
            if uninstall {
                actions.extend(IntegrationRemoval::preflight(&plugins).preview());
            }
            emit_setup_result(
                &config_path,
                &current_default,
                true,
                &actions,
                json_output,
                Ok(None),
            );
            return Ok(false);
        }

        if status_only {
            let inspection = inspect_setup_json(&state_dir, &config_path, &home_dir, &plugins);
            if json_output {
                println!("{}", serde_json::to_string_pretty(&inspection).unwrap());
            } else {
                if inspection["ok"] == false {
                    return Err(inspection["error"]
                        .as_str()
                        .unwrap_or("Configuration inspection failed")
                        .into());
                }
                let exists_str = if config_path.exists() {
                    "exists"
                } else {
                    "default"
                };
                println!(
                    "Cito Configuration: {} ({exists_str})",
                    config_path.display()
                );
                println!(
                    "Default Hub: {}",
                    inspection
                        .get("default_hub")
                        .and_then(|v| v.as_str())
                        .unwrap_or("local")
                );
                print!(
                    "{}",
                    super::cli::format_host_name_status(&inspection["host_name"])
                );
                if let Some(hubs) = inspection.get("hubs").and_then(|v| v.as_object()) {
                    for (name, h) in hubs {
                        let u = h.get("url").and_then(|v| v.as_str()).unwrap_or("local://");
                        let a = h.get("authMode").and_then(|v| v.as_str()).unwrap_or("none");
                        let e = h.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
                        println!("  - hub {name}: {u} (auth={a}, enabled={e})");
                    }
                }
                if let Some(hs) = inspection.get("harnesses").and_then(|v| v.as_array()) {
                    for h in hs {
                        let id = h.get("id").and_then(|v| v.as_str()).unwrap_or("");
                        let tier = h.get("tier").and_then(|v| v.as_str()).unwrap_or("stable");
                        if let Some(error) = h["error"].as_str() {
                            println!("  - harness {id} [{tier}]: status=unknown, error={error}");
                            continue;
                        }
                        let inst = h
                            .get("installed")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let cfg = h
                            .get("configured")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        println!("  - harness {id} [{tier}]: installed={inst}, configured={cfg}");
                    }
                }
            }
            if inspection["ok"] == false {
                std::process::exit(1);
            }
            return Ok(false);
        }

        if uninstall {
            let (default_hub, actions) =
                uninstall_setup_native(&state_dir, &config_path, &home_dir, &plugins, purge_data)
                    .inspect_err(|e| {
                    if json_output {
                        println!(
                            "{}",
                            json!({"ok":false,"error":super::cli::presentation_error(e)})
                        );
                    }
                })?;
            emit_setup_result(
                &config_path,
                &default_hub,
                false,
                &actions,
                json_output,
                Ok(None),
            );
            return Ok(false);
        }
        let raw_config = crate::plugins::read_config_text(&config_path)?;
        let (default_hub, existing_hubs, rest) =
            try_normalize_existing_config(raw_config.as_deref())?;
        let refresh_apps =
            !host_edit || !enable_harnesses.is_empty() || !disable_harnesses.is_empty();
        let reconcile = |built_app: Option<&Path>| -> Result<(), String> {
            let config = daemon_control_config(&state_dir, &config_path, &home_dir, None)?;
            if let Some(existing) = crate::plugins::probe_daemon_health(&config) {
                if let Some(app) = built_app {
                    crate::plugins::stop_daemon(&config, &existing)?;
                    // status runs ensure_daemon from the published helper, even if setup
                    // itself was invoked from a checkout or a different installation.
                    let status = Command::new(app.join("Contents/MacOS/Cito"))
                        .arg("status")
                        .stdout(Stdio::null())
                        .status()
                        .map_err(|e| e.to_string())?;
                    if !status.success() {
                        return Err(format!("Rebuilt application status failed: {status}"));
                    }
                } else {
                    crate::plugins::ensure_daemon(&config)?;
                }
                let mut failures = Vec::new();
                for op in [
                    host_edit.then_some("set_host_hub"),
                    refresh_apps.then_some("refresh_available"),
                ]
                .into_iter()
                .flatten()
                {
                    let problem = match super::cli::control_request(&config, &json!({"op":op})) {
                        Ok(result) => result["warning"]
                            .as_str()
                            .or_else(|| result["maintenance_warning"].as_str())
                            .map(str::to_owned),
                        Err(error) => Some(error),
                    };
                    if let Some(problem) = problem {
                        let stage = if op == "set_host_hub" {
                            "Hub reload"
                        } else {
                            "App discovery refresh"
                        };
                        failures.push(format!(
                            "{stage}: {}",
                            super::cli::presentation_error(&problem)
                        ));
                    }
                }
                if !failures.is_empty() {
                    return Err(failures.join("; "));
                }
            }
            Ok(())
        };
        if build_app {
            let (app_path, bytes) =
                build_mac_app_bundle_native(build_app_dest.as_deref(), &state_dir, &plugins)?;
            reconcile(Some(&app_path))
                .map_err(|e| format!("Application built; daemon update incomplete: {e}"))?;
            if json_output {
                let out = json!({
                    "appPath": app_path.to_string_lossy(),
                    "bytes": bytes,
                });
                println!("{}", serde_json::to_string_pretty(&out).unwrap());
            } else {
                println!("Built {} ({} bytes)", app_path.display(), bytes);
            }
            return Ok(true);
        }

        let only_disable = !disable_harnesses.is_empty()
            && enable_harnesses.is_empty()
            && host_name.is_none()
            && !hub_edit
            && enable_hubs.is_empty()
            && disable_hubs.is_empty()
            && remove_hubs.is_empty()
            && launch_at_login.is_none()
            && !host_edit;

        if only_disable {
            let mut actions = Vec::new();
            let disconnect = disable_harnesses.iter().try_for_each(|h| {
                if let Some(p) = plugins.find_by_id(h) {
                    actions.extend(disconnect_plugin(p, dry_run)?);
                }
                Ok::<_, String>(())
            });
            let plugin_committed = !dry_run && !actions.is_empty();
            let report = disconnect.and_then(|()| {
                if dry_run { Ok(()) } else { reconcile(None) }.map_err(|error| {
                    if plugin_committed {
                        format!("Integration changes saved; daemon update incomplete: {error}")
                    } else {
                        error
                    }
                })
            });
            if report.is_ok() || plugin_committed {
                emit_setup_result(
                    &config_path,
                    &default_hub,
                    dry_run,
                    &actions,
                    json_output,
                    report.as_ref().map(|()| None).map_err(String::as_str),
                );
            }
            return report.map(|()| !dry_run);
        }

        for n in enable_hubs
            .iter()
            .chain(disable_hubs.iter())
            .chain(remove_hubs.iter())
        {
            if !validate_hub_name(n) {
                return Err(format!("Invalid hub name: {n}"));
            }
        }
        for n in &remove_hubs {
            if n == "local" {
                return Err("Cannot remove reserved 'local' hub; disable it instead".to_string());
            }
        }

        let explicit_name = hub_name
            .as_deref()
            .map(|name| {
                super::identity::resolve_explicit_hub_name(name)
                    .ok_or_else(|| format!("Invalid hub name: {name}"))
            })
            .transpose()?;
        let url = hub_url.as_deref().map(validate_nats_url).transpose()?;
        if hub_trust.is_some()
            && (url.as_deref() == Some("local://") || explicit_name.as_deref() == Some("local"))
        {
            return Err("Use --share-trust to set trust for Share This Mac".into());
        }
        let trust_only = hub_trust.is_some()
            && !set_default
            && hub_user.is_none()
            && hub_auth.is_none()
            && hub_token.is_none()
            && hub_issuer.is_none()
            && hub_client_id.is_none()
            && hub_redirect_port.is_none();
        let trust_target = if trust_only {
            let mut matches = existing_hubs.iter().filter(|(name, profile)| {
                explicit_name
                    .as_ref()
                    .is_none_or(|selected| selected == *name)
                    && url.as_deref().is_none_or(|url| {
                        crate::plugins::same_canonical_hub_endpoint(
                            url,
                            super::identity::string(profile, "url"),
                        )
                    })
            });
            let found = matches.next();
            if matches.next().is_some() {
                return Err("More than one Hub uses this URL; specify --hub".into());
            }
            match found {
                Some((_, profile)) if profile["url"] == "local://" => {
                    return Err("Use --share-trust to set trust for Share This Mac".into())
                }
                Some((name, _)) => Some(name.as_str()),
                None if url.is_none() => return Err("Unknown Hub for --trust".into()),
                None => None,
            }
        } else {
            None
        };
        let isolated = host_name.is_none()
            && launch_at_login.is_none()
            && enable_hubs.is_empty()
            && disable_hubs.is_empty()
            && remove_hubs.is_empty()
            && enable_harnesses.is_empty()
            && disable_harnesses.is_empty();
        if isolated && !dry_run {
            // URL-selected trust edits use the config snapshot check below so a
            // concurrent repoint cannot turn the selector into a name-only edit.
            let action = if !host_edit && url.is_none() {
                trust_target.map(|name| json!({"op":"setup_save_hub","edit":true,"original_name":name,"trust":hub_trust}))
            } else if !hub_edit && share_trust.is_some() {
                let mut action = host_patch.clone();
                action["op"] = json!("set_host_hub");
                Some(action)
            } else {
                None
            };
            if let Some(action) = action {
                let config = daemon_control_config(&state_dir, &config_path, &home_dir, None)?;
                if crate::plugins::probe_daemon_health(&config).is_some() {
                    crate::plugins::ensure_daemon(&config)?;
                    let result = super::cli::control_request(&config, &action)?;
                    if let Some(warning) = result["maintenance_warning"]
                        .as_str()
                        .or_else(|| result["warning"].as_str())
                    {
                        return Err(warning.into());
                    }
                    emit_setup_result(
                        &config_path,
                        &default_hub,
                        false,
                        &[SetupAction {
                            target: "cito".into(),
                            path: config_path.display().to_string(),
                            status: "updated".into(),
                            backup_path: None,
                            detail: "Updated Hub trust settings".into(),
                        }],
                        json_output,
                        Ok(None),
                    );
                    return Ok(false);
                }
            }
        }
        let editing_endpoints = (url.is_some() && trust_target.is_none())
            || !enable_hubs.is_empty()
            || !disable_hubs.is_empty()
            || !remove_hubs.is_empty()
            || host_edit;
        // An ephemeral listener's port belongs to the daemon, not the file.
        let host = rest.get("host_hub").unwrap_or(&Value::Null);
        let live_port = if editing_endpoints
            && share_hub != Some(false)
            && share_port.is_none()
            && host["enabled"] == true
            && host["port"] == 0
        {
            let control = daemon_control_config(&state_dir, &config_path, &home_dir, None)?;
            if crate::plugins::probe_daemon_health(&control).is_some() {
                let snapshot =
                    super::cli::control_request(&control, &json!({"op":"get_snapshot"}))?;
                let host = &snapshot["settings"]["host_hub"];
                host["port"]
                    .as_u64()
                    .and_then(|p| u16::try_from(p).ok())
                    .filter(|_| host["running"] == true)
            } else {
                None
            }
        } else {
            None
        };
        let mut validated_hub: Option<(String, Value)> = None;
        let mut hub_warning = None;
        if let Some(url) = url.as_deref().filter(|_| trust_target.is_none()) {
            if explicit_name.as_ref().is_some_and(|name| {
                existing_hubs
                    .keys()
                    .any(|other| other != name && other.eq_ignore_ascii_case(name))
            }) {
                return Err("INVALID_INPUT: Hub name already exists".into());
            }
            if explicit_name.as_deref() == Some("local") && url != "local://" {
                return Err("INVALID_INPUT: The local hub must use local://".into());
            }
            let mut entry = Map::new();
            entry.insert("url".to_string(), json!(url));
            if let Some(trust) = hub_trust {
                entry.insert("trust".into(), json!(trust));
            }
            if let Some(ref user) = hub_user {
                entry.insert("user".into(), json!(user));
            }
            if let Some(ref auth) = hub_auth {
                entry.insert("authMode".into(), json!(auth));
            }
            if let Some(ref t) = hub_token {
                entry.insert("token".to_string(), json!(t.trim()));
            }
            if let Some(ref iss) = hub_issuer {
                entry.insert(
                    "issuer".to_string(),
                    if iss.is_empty() {
                        Value::Null
                    } else {
                        json!(iss)
                    },
                );
            }
            if let Some(ref cid) = hub_client_id {
                entry.insert(
                    "clientId".to_string(),
                    if cid.is_empty() {
                        Value::Null
                    } else {
                        json!(cid)
                    },
                );
            }
            if let Some(port) = hub_redirect_port {
                entry.insert("redirectPort".into(), port);
            }
            let patch = Value::Object(entry);
            let selected = match explicit_name {
                Some(name) => Some(name),
                None => super::config::unique_hub_at_endpoint(Some(&existing_hubs), &patch)?
                    .map(str::to_owned),
            };
            // Only credential-free discovery may be needed to choose an unnamed target.
            let health = selected
                .is_none()
                .then(|| super::config::probe_hub_health(url, true));
            let name = selected.unwrap_or_else(|| {
                super::config::available_hub_name(
                    health.as_ref().and_then(|h| h.name()).map(str::to_owned),
                    Some(&existing_hubs),
                    &patch["url"],
                    super::config::HubNameUse::Fresh,
                )
            });
            let base = existing_hubs.get(&name).unwrap_or(&Value::Null);
            let mut entry = super::config::merge_hub_config(base, &patch)?;
            if disable_hubs.contains(&name) || enable_hubs.contains(&name) || base.is_null() {
                entry["enabled"] = json!(!disable_hubs.contains(&name));
            }
            if host["enabled"] == true
                && share_hub != Some(false)
                && share_port.is_none()
                && super::config::hub_enabled(&entry)
            {
                // Check the selected endpoint before sending a submitted credential.
                super::daemon::host_hub::validate_hub_edit(
                    &json!({"host_hub":host,"hubs":{&name:{"url":url}}}),
                    live_port,
                    Some(&name),
                )?;
            }
            let (mut entry, warning, _) = super::config::admit_hub_config(
                base,
                entry,
                hub_auth.is_some(),
                hub_user.is_none() && hub_trust.is_none(),
                health,
            )?;
            entry.as_object_mut().unwrap().remove("discovered_name");
            validated_hub = Some((name, entry));
            hub_warning = warning;
        }

        let mut resolved_default_hub = "local".to_string();
        let config_action = mutate_file("cito", &config_path, dry_run, Some(0o600), |existing| {
            let (mut def_hub, mut hubs, mut rest) = try_normalize_existing_config(existing)?;
            let had_enabled_hub = hubs.values().any(super::config::hub_enabled);
            let had_remote_before = hubs
                .iter()
                .any(|(name, hub)| name != "local" && hub["url"] != "local://");

            if (validated_hub.is_some() || trust_target.is_some() || live_port.is_some())
                && existing != raw_config.as_deref()
            {
                return Err("INVALID_INPUT: Configuration changed during discovery; retry".into());
            }
            if let Some((ref hname, ref hentry)) = validated_hub {
                hubs.insert(hname.clone(), hentry.clone());
                if set_default || (!had_remote_before && def_hub == "local" && hname != "local") {
                    def_hub = hname.clone();
                }
            }
            if let Some(name) = trust_target {
                let profile = hubs.get_mut(name).ok_or("Unknown Hub for --trust")?;
                let trust = super::config::resolve_hub_trust(
                    Some(profile),
                    super::config::configured_hub_url(profile),
                    Some(&json!(hub_trust)),
                )?;
                profile["trust"] = json!(trust.as_str());
            }
            for n in &enable_hubs {
                let Some(Value::Object(ref mut m)) = hubs.get_mut(n) else {
                    return Err(format!("Unknown hub: {n}"));
                };
                m.remove("disabled");
                m.insert("enabled".to_string(), json!(true));
            }
            for n in &disable_hubs {
                let Some(Value::Object(ref mut m)) = hubs.get_mut(n) else {
                    return Err(format!("Unknown hub: {n}"));
                };
                m.remove("disabled");
                m.insert("enabled".to_string(), json!(false));
            }
            for n in &remove_hubs {
                if hubs.remove(n).is_none() {
                    return Err(format!("Unknown hub: {n}"));
                }
            }
            // Preserve an enabled Hub without blocking edits to legacy all-disabled profiles.
            if had_enabled_hub && !hubs.values().any(super::config::hub_enabled) {
                return Err("INVALID_INPUT: At least one Hub must remain enabled".into());
            }
            if let Some(order) = rest.get_mut("hub_order").and_then(Value::as_array_mut) {
                order.retain(|name| name.as_str().is_some_and(|name| hubs.contains_key(name)));
            }

            if let Some(trust) = share_trust.filter(|_| share_hub.is_none() && share_port.is_none())
            {
                rest.entry("host_hub").or_insert_with(|| json!({}))["trust"] = json!(trust);
            } else if host_edit {
                let host = super::config::apply_host_hub_patch(
                    rest.get("host_hub").unwrap_or(&Value::Null),
                    &host_patch,
                )?;
                rest.insert("host_hub".into(), host);
            }

            if launch_at_login.is_some() {
                super::config::write_launch_at_login(&mut rest, launch_at_login);
            }
            match &host_name {
                Some(Some(name)) => {
                    rest.insert("host_name".into(), json!(name));
                }
                Some(None) => {
                    rest.remove("host_name");
                }
                None => {}
            }

            let mut next_obj = Map::new();
            next_obj.insert("default_hub".to_string(), json!(def_hub));
            next_obj.insert("hubs".to_string(), Value::Object(hubs));
            for (k, v) in rest {
                next_obj.insert(k, v);
            }
            let mut next = Value::Object(next_obj);
            if editing_endpoints {
                super::daemon::host_hub::validate_hub_edit(
                    &next,
                    live_port,
                    validated_hub
                        .as_ref()
                        .map(|(name, _)| name.as_str())
                        .or_else(|| enable_hubs.first().map(String::as_str)),
                )?;
            } else {
                try_normalize_existing_config(Some(&next.to_string()))?;
            }
            super::config::repair_default_hub(&mut next);
            resolved_default_hub = next["default_hub"].as_str().unwrap_or("local").to_owned();
            // Publish the preference only after the validated plist operation succeeds.
            if let Some(enabled) = launch_at_login.filter(|_| !dry_run) {
                set_launch_at_login(enabled, &state_dir, &home_dir, &plugins)?;
            }
            let next_content = format!("{}\n", serde_json::to_string_pretty(&next).unwrap());
            match existing {
                None => Ok((
                    "created".to_string(),
                    Some(next_content),
                    format!(
                        "Created {} (default_hub: {resolved_default_hub})",
                        config_path.display()
                    ),
                )),
                Some(ex) if ex == next_content => Ok((
                    "unchanged".to_string(),
                    None,
                    format!("{} already up to date", config_path.display()),
                )),
                Some(_) => Ok((
                    "updated".to_string(),
                    Some(next_content),
                    format!(
                        "Updated {} (default_hub: {resolved_default_hub})",
                        config_path.display()
                    ),
                )),
            }
        })?;

        let committed = !dry_run && matches!(config_action.status.as_str(), "created" | "updated");
        let setup_error = |error: String| {
            if committed {
                format!(
                    "Configuration saved; setup incomplete: {}",
                    super::cli::presentation_error(&error)
                )
            } else {
                error
            }
        };
        let saved_error = |error: String| {
            format!(
                "Configuration saved; daemon update incomplete: {}",
                super::cli::presentation_error(&error)
            )
        };

        let mut actions = vec![config_action];
        if !dry_run && !remove_hubs.is_empty() {
            let (config, _) = crate::plugins::load_native_config().map_err(&saved_error)?;
            crate::plugins::ensure_daemon(&config).map_err(&saved_error)?;
            for hub in &remove_hubs {
                let result = super::cli::control_request(
                    &config,
                    &json!({"op":"setup_remove_hub","hub":hub}),
                )
                .map_err(&saved_error)?;
                actions.push(removal_action(hub, &config_path, &result, "Removed hub"));
            }
        }

        let bare_setup = enable_harnesses.is_empty()
            && disable_harnesses.is_empty()
            && host_name.is_none()
            && !hub_edit
            && enable_hubs.is_empty()
            && disable_hubs.is_empty()
            && remove_hubs.is_empty()
            && launch_at_login.is_none()
            && !host_edit;
        let plugins = if dry_run {
            check_staging_paths(&state_dir)?;
            plugins
        } else {
            ensure_cli_shims_native(&state_dir, &plugins).map_err(setup_error)?;
            crate::plugins::load_plugins_readonly(&state_dir)
        };
        let enabled_set: HashSet<String> = enable_harnesses.into_iter().collect();
        let disabled_set: HashSet<String> = disable_harnesses.into_iter().collect();

        let mut plugin_committed = false;
        let plugin_result = (|| {
            for plugin in plugins.agent_plugins() {
                if disabled_set.contains(&plugin.id) {
                    let removed = disconnect_plugin(plugin, dry_run).map_err(setup_error)?;
                    plugin_committed |= !dry_run && !removed.is_empty();
                    actions.extend(removed);
                    continue;
                }
                let should_cfg = should_setup_harness(plugin, &enabled_set, bare_setup);
                if !should_cfg {
                    let (paths, inspection_error) = match try_inspect_plugin_setup(plugin) {
                        Ok((_, _, paths)) => (paths, None),
                        Err(error) => (Vec::new(), Some(error)),
                    };
                    if paths.is_empty() && !plugin.is_builtin && inspection_error.is_none() {
                        continue;
                    }
                    actions.push(SetupAction {
                        target: plugin.id.clone(),
                        path: paths.first().cloned().unwrap_or_else(|| plugin.id.clone()),
                        status: if inspection_error.is_some() {
                            "warning"
                        } else {
                            "skipped"
                        }
                        .into(),
                        backup_path: None,
                        detail: inspection_error
                            .map(|error| {
                                format!(
                                    "Plugin inspection failed: {}",
                                    super::cli::presentation_error(&error)
                                )
                            })
                            .unwrap_or_else(|| {
                                format!(
                                    "Skipped {} harness '{}' (pass --enable {} to configure)",
                                    plugin.tier, plugin.id, plugin.id
                                )
                            }),
                    });
                    continue;
                }
                let applied = apply_plugin_setup(plugin, force, dry_run).map_err(setup_error)?;
                plugin_committed |= !dry_run
                    && applied
                        .iter()
                        .any(|a| matches!(a.status.as_str(), "created" | "updated" | "removed"));
                actions.extend(applied);
            }
            Ok(())
        })();
        let report = plugin_result.and_then(|()| {
            if dry_run { Ok(()) } else { reconcile(None) }.map_err(|error| {
                if committed {
                    saved_error(error)
                } else if plugin_committed {
                    format!("Integration changes saved; daemon update incomplete: {error}")
                } else {
                    error
                }
            })
        });
        if report.is_ok() || committed || plugin_committed {
            emit_setup_result(
                &config_path,
                &resolved_default_hub,
                dry_run,
                &actions,
                json_output,
                report
                    .as_ref()
                    .map(|()| hub_warning)
                    .map_err(String::as_str),
            );
        }
        report.map(|()| !dry_run)
    };

    match run() {
        Ok(true) => {
            // Cleanup also requires the resulting native configuration to be valid.
            let _ = crate::plugins::load_native_config();
        }
        Ok(false) => {}
        Err(err) => crate::plugins::exit_cli_error("cito setup", &err),
    }
}

/// Only the bare CLI setup path opts into all stable harnesses. UI/config callers pass false.
pub fn should_setup_harness(
    plugin: &PluginDescriptor,
    enabled: &HashSet<String>,
    bare_cli: bool,
) -> bool {
    enabled.contains(&plugin.id) || (bare_cli && enabled.is_empty() && plugin.tier == "stable")
}

fn emit_setup_result(
    config_path: &Path,
    default_hub: &str,
    dry_run: bool,
    actions: &[SetupAction],
    json_output: bool,
    report: Result<Option<&str>, &str>,
) {
    let advisory = report.ok().flatten();
    let ok = report.is_ok() && !actions.iter().any(|a| a.status == "conflict");
    if json_output {
        let mut out = json!({
            "ok": ok,
            "dryRun": dry_run,
            "configPath": config_path.to_string_lossy(),
            "default_hub": default_hub,
            "actions": actions.iter().map(|a| a.to_json()).collect::<Vec<_>>(),
        });
        if let Some(warning) = advisory {
            out["warning"] = json!(warning);
            if !dry_run {
                out["committed"] = json!(true);
            }
        }
        if let Err(error) = report {
            out["committed"] = json!(true);
            out["error"] = json!(super::cli::presentation_error(error));
        }
        println!("{}", serde_json::to_string_pretty(&out).unwrap());
    } else {
        if let Some(warning) = advisory {
            eprintln!("{warning}");
        }
        for a in actions {
            println!("[{}] {}: {} ({})", a.status, a.target, a.path, a.detail);
        }
    }
    if report.is_ok() && !ok {
        for conflict in actions.iter().filter(|a| a.status == "conflict") {
            eprintln!(
                "cito setup: conflict in {}: {}",
                conflict.path, conflict.detail
            );
        }
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (PathBuf, LoadedPlugins) {
        let root = env::temp_dir().join(format!("cito-setup-test-{}", random_hex(8)));
        let plugin_dir = root.join("plugins/sample");
        fs::create_dir_all(plugin_dir.join("bin")).unwrap();
        fs::write(plugin_dir.join("plugin.json"), r#"{"id":"sample","kind":"agent-harness","displayName":"Sample","command":["./bin/sample"]}"#).unwrap();
        fs::write(
            plugin_dir.join("bin/sample"),
            "#!/bin/sh\nprintf '{\"ok\":true,\"actions\":[]}\\n'\n",
        )
        .unwrap();
        fs::set_permissions(
            plugin_dir.join("bin/sample"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let plugin = crate::plugins::load_plugins(&root)
            .find_by_id("sample")
            .unwrap()
            .clone();
        (
            root,
            LoadedPlugins {
                plugins: vec![plugin],
                rejected_ids: HashSet::new(),
            },
        )
    }

    #[test]
    fn setup_status_reports_inspection_errors_instead_of_false_absence() {
        let (root, plugins) = fixture();
        fs::write(plugins.plugins[0].plugin_dir.join("bin/sample"), "#!/bin/sh\nprintf '%s\\n' '{\"ok\":false,\"error_code\":\"PLUGIN_EXEC_FAILED\",\"message\":\"Inspection timed out (os error 60)\"}'\n").unwrap();
        let result = cli_child(&root, &root, &["--status"]);
        let output = String::from_utf8_lossy(&result.stdout);
        assert!(result.status.success(), "{:?}", result);
        assert!(
            output.contains("status=unknown, error=Inspection timed out"),
            "{output}"
        );
        assert!(
            !output.lines().any(|line| line.contains("harness sample")
                && line.contains("installed=false, configured=false")),
            "{output}"
        );
        assert!(!output.contains("os error"), "{output}");
        let plugin = &plugins.plugins[0];
        let driver = plugin.plugin_dir.join("bin/sample");
        for (key, value) in [
            ("installed", json!(0)),
            ("configured", json!("no")),
            ("paths", json!(null)),
            ("paths", json!(["settings", 2])),
        ] {
            let mut response = json!({"ok":true,"installed":true,"configured":false,"paths":[]});
            response[key] = value;
            fs::write(&driver, format!("#!/bin/sh\necho '{response}'\n")).unwrap();
            assert!(try_inspect_plugin_setup(plugin).unwrap_err().contains(key));
        }
        fs::write(&driver,"#!/bin/sh\necho '{\"ok\":true,\"actions\":[{\"target\":\"sample\",\"status\":\"warning\",\"path\":\"settings\",\"detail\":\"fixture\"}]}'\n").unwrap();
        assert!(remove_plugin_setup(plugin).unwrap_err().contains("status"));
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn validated_plugin_and_shim_generations_preserve_working_files_on_failure() {
        let (root, mut plugins) = fixture();
        plugins.plugins[0].is_builtin = true;
        let second = root.join("plugins/second");
        fs::create_dir_all(second.join("bin")).unwrap();
        fs::copy(
            plugins.plugins[0].plugin_dir.join("bin/sample"),
            second.join("bin/second"),
        )
        .unwrap();
        fs::write(second.join("plugin.json"),r#"{"id":"second","kind":"agent-harness","displayName":"Second","command":["./bin/second"]}"#).unwrap();
        let mut descriptor = crate::plugins::load_plugins(&root)
            .find_by_id("second")
            .unwrap()
            .clone();
        descriptor.is_builtin = true;
        plugins.plugins.push(descriptor);
        let state = root.join("installed");
        ensure_cli_shims_native(&state, &plugins).unwrap();
        let staged = staged_plugins_dir(&state).join("sample");
        let previous = fs::read(staged.join("bin/sample")).unwrap();
        let shim = fs::read(state.join("bin/cito")).unwrap();
        fs::write(staged.join("obsolete"), "old generation").unwrap();
        let source = &plugins.plugins[0].plugin_dir;
        fs::write(source.join("bin/sample"), "#!/bin/sh\necho updated\n").unwrap();
        ensure_cli_shims_native(&state, &plugins).unwrap();
        assert!(!staged.join("obsolete").exists());
        assert_ne!(fs::read(staged.join("bin/sample")).unwrap(), previous);
        let valid = fs::read(staged.join("bin/sample")).unwrap();
        fs::write(
            source.join("bin/sample"),
            "#!/bin/sh\necho must-not-publish\n",
        )
        .unwrap();
        fs::remove_file(second.join("bin/second")).unwrap();
        assert!(ensure_cli_shims_native(&state, &plugins).is_err());
        assert_eq!(fs::read(staged.join("bin/sample")).unwrap(), valid);
        assert_eq!(fs::read(state.join("bin/cito")).unwrap(), shim);
        plugins.plugins.pop();
        fs::write(
            plugins.plugins[0].plugin_dir.join("plugin.json"),
            r#"{"id":"sample","kind":"agent-harness","displayName":"Sample","command":["sh"]}"#,
        )
        .unwrap();
        ensure_cli_shims_native(&state, &plugins).unwrap();
        assert!(fs::read_dir(state.join("runtime"))
            .unwrap()
            .flatten()
            .all(|entry| !entry.file_name().to_string_lossy().starts_with(".staging-")));
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn generated_shims_replace_symlinks_without_mutating_active_targets() {
        use std::os::unix::fs::symlink;
        let (root, mut plugins) = fixture();
        plugins.plugins[0].is_builtin = true;
        let source = &plugins.plugins[0].plugin_dir;
        fs::write(source.join("resource"), "resource bytes").unwrap();
        symlink("resource", source.join("resource-link")).unwrap();
        let state = root.join("installed");
        fs::create_dir_all(state.join("bin/cito-mcp")).unwrap();
        let external = root.join("external-shim");
        fs::write(&external, "external bytes").unwrap();
        fs::set_permissions(&external, fs::Permissions::from_mode(0o640)).unwrap();
        symlink(&external, state.join("bin/cito")).unwrap();
        fs::write(state.join("relative-shim"), "relative bytes").unwrap();
        fs::set_permissions(
            state.join("relative-shim"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        let snapshot = |path: &Path| {
            (
                fs::read(path).unwrap(),
                fs::metadata(path).unwrap().permissions().mode(),
            )
        };
        let before = snapshot(&external);
        // The second shim is a directory: fail after preparing the first shim.
        assert!(ensure_cli_shims_native(&state, &plugins).is_err());
        assert_eq!(snapshot(&external), before);
        assert_eq!(snapshot(&state.join("bin/cito")), before);
        assert_eq!(fs::read_link(state.join("bin/cito")).unwrap(), external);
        assert!(state.join("bin/cito-mcp").is_dir());
        fs::remove_dir(state.join("bin/cito-mcp")).unwrap();
        symlink("../relative-shim", state.join("bin/cito-mcp")).unwrap();
        symlink("../relative-shim", state.join("bin/resource-link")).unwrap();
        let relative_before = snapshot(&state.join("relative-shim"));
        ensure_cli_shims_native(&state, &plugins).unwrap();
        assert_eq!(snapshot(&external), before);
        assert_eq!(snapshot(&state.join("relative-shim")), relative_before);
        for name in ["cito", "cito-mcp"] {
            let path = state.join("bin").join(name);
            let metadata = fs::symlink_metadata(&path).unwrap();
            assert!(metadata.is_file());
            assert!(!metadata.file_type().is_symlink());
            assert_eq!(metadata.permissions().mode() & 0o777, 0o755);
            // The generated shim executes this test binary with a harmless listing flag.
            let output = Command::new(path).arg("--list").output().unwrap();
            assert!(output.status.success(), "{output:?}");
        }
        assert_eq!(
            fs::read_link(state.join("bin/resource-link")).unwrap(),
            Path::new("../relative-shim")
        );
        assert_eq!(
            fs::read_link(staged_plugins_dir(&state).join("sample/resource-link")).unwrap(),
            Path::new("resource")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn intact_plugin_requires_executable_local_commands() {
        let (root, mut plugins) = fixture();
        let plugin = &mut plugins.plugins[0];
        let dir = plugin.plugin_dir.clone();
        let binary = dir.join("bin/sample");
        for command in ["./bin/sample", "../sample/bin/sample"] {
            plugin.command[0] = command.into();
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o100)).unwrap();
            assert!(is_staged_plugin_intact(&root, plugin));
            for mode in [0o644, 0o655] {
                fs::set_permissions(&binary, fs::Permissions::from_mode(mode)).unwrap();
                assert!(!is_staged_plugin_intact(&root, plugin), "mode {mode:o}");
            }
        }
        plugin.command[0] = "sh".into();
        assert!(is_staged_plugin_intact(&root, plugin));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bundled_plugin_resolution_covers_distribution_layouts() {
        let (root, _) = fixture();
        fs::remove_file(root.join("plugins/sample/plugin.json")).unwrap();
        for (package, relative) in [
            (root.join("Cito.app/Contents"), "Resources/plugins/sample"),
            (root.join("prefix"), "share/cito/plugins/sample"),
            (root.clone(), "plugins/sample"),
        ] {
            let bundled = package.join(relative);
            fs::create_dir_all(&bundled).unwrap();
            // A directory left behind without its manifest is not a distribution.
            let source = || {
                super::super::plugins::distribution_plugin(&package, Some(&root), "sample")
                    .map(|p| p.plugin_dir)
            };
            assert_ne!(source(), Some(bundled.clone()));
            fs::write(
                bundled.join("plugin.json"),
                r#"{"id":"sample","command":["sample"],"displayName":"Sample"}"#,
            )
            .unwrap();
            assert_eq!(source(), Some(bundled));
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[ignore = "isolated CLI subprocess invoked by setup regression tests"]
    fn setup_cli_process_worker() {
        let args: Vec<String> =
            serde_json::from_str(&env::var("CITO_SETUP_TEST_ARGS").expect("worker arguments"))
                .unwrap();
        if args == ["test-private-build-app"] {
            // SAFETY: umask has no pointer arguments; only this isolated worker inherits it.
            unsafe { libc::umask(0o077) };
            run_setup_cli(&["--build-app".into()]);
        } else if args == ["test-codesign-failure"] {
            env::set_var("CITO_CODESIGN_IDENTITY", " \t");
            env::set_var("APPLE_SIGNING_IDENTITY", "nonexistent-identity-cito-test");
            let root = PathBuf::from(env::var("HOME").unwrap());
            let plugins = crate::plugins::load_plugins(&root);
            let error = build_mac_app_bundle_native(None, &root, &plugins).unwrap_err();
            assert!(error.contains("codesign failed"), "{error}");
        } else if env::var("CITO_SETUP_TEST_LAUNCH_CONFIG").is_ok() {
            let root = PathBuf::from(env::var("HOME").unwrap());
            let plugins = crate::plugins::load_plugins(&root);
            use std::os::unix::fs::MetadataExt;
            let path = set_launch_at_login(true, &root.join("installed"), &root, &plugins).unwrap();
            let previous = fs::File::open(&path).unwrap();
            set_launch_at_login(true, &root.join("installed"), &root, &plugins).unwrap();
            let metadata = fs::metadata(&path).unwrap();
            assert_ne!(previous.metadata().unwrap().ino(), metadata.ino());
            assert_eq!(metadata.permissions().mode() & 0o777, 0o644);
        } else if env::var("CITO_SETUP_TEST_LOAD_CONFIG").is_ok() {
            let (config, _) = crate::plugins::load_native_config().unwrap();
            assert_eq!(
                config.config_path,
                PathBuf::from(env::var("HOME").unwrap()).join("custom/config.json")
            );
        } else {
            run_setup_cli(&args);
        }
    }

    fn cli_child(home_dir: &Path, state_dir: &Path, args: &[&str]) -> std::process::Output {
        fs::create_dir_all(home_dir.join("bundled")).unwrap();
        Command::new(env::current_exe().unwrap())
            .args([
                "--ignored",
                "setup_cli_process_worker",
                "--test-threads=1",
                "--nocapture",
            ])
            .env_clear()
            .env("PATH", env::var("PATH").unwrap())
            .env("HOME", home_dir)
            .env("CITO_STATE_DIR", state_dir)
            .env("CITO_CONFIG_PATH", state_dir.join("config.json"))
            .env("CITO_BUILTIN_PLUGINS_DIR", home_dir.join("bundled"))
            .env("CITO_DISABLE_UI", "1")
            .env("CITO_UI_HEADLESS", "1")
            .env("CITO_SETUP_TEST_ARGS", serde_json::to_string(args).unwrap())
            .output()
            .unwrap()
    }

    #[test]
    fn app_bundle_permissions_are_public_under_private_umask() {
        let (root, _) = fixture();
        let bundled = root.join("bundled/sample");
        fs::create_dir_all(bundled.join("bin")).unwrap();
        fs::write(
            bundled.join("plugin.json"),
            r#"{"id":"sample","command":["./bin/hook"],"displayName":"Distribution"}"#,
        )
        .unwrap();
        fs::write(bundled.join("bin/source.rs"), "// Not a runtime resource").unwrap();
        fs::write(bundled.join("README.md"), "Development notes").unwrap();
        fs::write(bundled.join("package.json"), "{}").unwrap();
        fs::set_permissions(
            bundled.join("package.json"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        fs::write(bundled.join("bin/hook"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(bundled.join("bin/hook"), fs::Permissions::from_mode(0o700)).unwrap();
        let output = cli_child(&root, &root, &["test-private-build-app"]);
        assert!(output.status.success(), "{output:?}");
        let app = root.join("Applications/Cito.app");
        let shipped = app.join("Contents/Resources/plugins/sample");
        assert_eq!(
            crate::plugins::parse_manifest_dir(&shipped, true)
                .unwrap()
                .display_name,
            "Distribution"
        );
        // The state contains a same-ID override; a sibling from the package must still ship.
        let siblings = crate::plugins::load_plugins_readonly(&root);
        let sibling = siblings.plugins.iter().find(|p| p.is_builtin).unwrap();
        assert!(shipped
            .parent()
            .unwrap()
            .join(&sibling.id)
            .join("plugin.json")
            .is_file());
        assert!(!shipped.join("bin/source.rs").exists());
        assert!(!shipped.join("README.md").exists());
        for (path, mode) in [
            ("", 0o755),
            ("Contents", 0o755),
            ("Contents/Info.plist", 0o644),
            ("Contents/MacOS/Cito", 0o755),
            ("Contents/Helpers/cito-native", 0o755),
            ("Contents/Helpers/Cito.app/Contents/MacOS/cito-ui", 0o755),
            ("Contents/Helpers/Cito.app/Contents/Info.plist", 0o644),
            (
                "Contents/Helpers/Cito.app/Contents/Resources/AppIcon.icns",
                0o644,
            ),
            ("Contents/Resources/AppIcon.icns", 0o644),
            ("Contents/Resources/plugins/sample", 0o755),
            ("Contents/Resources/plugins/sample/package.json", 0o644),
            ("Contents/Resources/plugins/sample/bin/hook", 0o755),
            ("Contents/_CodeSignature/CodeResources", 0o644),
        ] {
            assert_eq!(
                fs::metadata(app.join(path)).unwrap().permissions().mode() & 0o7777,
                mode,
                "{path}"
            );
        }
        assert_eq!(
            fs::metadata(root.join("bin")).unwrap().permissions().mode() & 0o777,
            0o700
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn app_bundle_rejects_invalid_signing_identity() {
        let (root, _) = fixture();
        let shim = root.join("bin/cito");
        fs::create_dir_all(shim.parent().unwrap()).unwrap();
        fs::write(&shim, "previous shim").unwrap();
        let result = cli_child(&root, &root, &["test-codesign-failure"]);
        assert_eq!(fs::read_to_string(shim).unwrap(), "previous shim");
        assert!(!root.join("Applications/Cito.app").exists());
        fs::remove_dir_all(root).unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[test]
    fn app_bundle_preview_rejects_unreadable_inputs_and_non_directory_destinations() {
        let (root, plugins) = fixture();
        fs::create_dir_all(root.join("bin")).unwrap();
        let ui = root.join("bin/cito-ui-darwin-arm64");
        fs::write(&ui, "#!/bin/sh\nexit 0\n").unwrap();
        for (mode, expected) in [(0o000, "os error 13"), (0o655, "executable by its owner")] {
            fs::set_permissions(&ui, fs::Permissions::from_mode(mode)).unwrap();
            let preview = app_bundle::bundle_inputs(None, &root, &root).err().unwrap();
            let error = build_mac_app_bundle_from_root(None, &root, &plugins, &root).unwrap_err();
            assert_eq!(error, preview);
            assert!(error.contains(expected), "{error}");
            assert!(!root.join("Applications").exists());
        }
        fs::set_permissions(&ui, fs::Permissions::from_mode(0o755)).unwrap();
        let icon = root.join("bin/AppIcon.icns");
        fs::write(&icon, "icon fixture").unwrap();
        fs::set_permissions(&icon, fs::Permissions::from_mode(0o000)).unwrap();
        let assert_rejected = |dest: Option<&str>, expected: &str| {
            let preview = app_bundle::bundle_inputs(dest, &root, &root).err().unwrap();
            let error = build_mac_app_bundle_from_root(dest, &root, &plugins, &root).unwrap_err();
            assert_eq!(error, preview);
            assert!(error.contains(expected), "{error}");
        };
        assert_rejected(None, "Cannot read");
        fs::set_permissions(&icon, fs::Permissions::from_mode(0o644)).unwrap();
        for name in ["occupied", "Occupied.app"] {
            let dest = root.join(name);
            fs::write(&dest, "keep").unwrap();
            assert_rejected(dest.to_str(), name);
            assert_eq!(fs::read_to_string(dest).unwrap(), "keep");
        }
        let dangling = root.join("dangling");
        std::os::unix::fs::symlink(root.join("absent"), &dangling).unwrap();
        assert_rejected(dangling.to_str(), "dangling");
        assert!(!root.join("Applications").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn app_bundle_rejects_plugin_copy_failure() {
        let (root, _) = fixture();
        let bundled = root.join("bundled/sample");
        fs::create_dir_all(&bundled).unwrap();
        fs::write(
            bundled.join("plugin.json"),
            r#"{"id":"sample","command":["sample"],"displayName":"Sample"}"#,
        )
        .unwrap();
        let unreadable = bundled.join("unreadable");
        fs::write(&unreadable, "plugin resource").unwrap();
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
        let result = cli_child(&root, &root, &["--build-app"]);
        assert!(!root.join("Applications/Cito.app").exists());
        assert_eq!(fs::read_dir(root.join("Applications")).unwrap().count(), 0);
        fs::remove_dir_all(root).unwrap();
        assert!(!result.status.success());
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(error.contains("Permission denied"), "{error}");
        assert!(!error.contains("os error"), "{error}");
    }

    #[test]
    fn cli_dry_run_guards_build_uninstall_and_disable() {
        let (root, _) = fixture();
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(root.join("bin/sentinel"), "keep").unwrap();
        fs::write(
            root.join("config.json"),
            "{\"hubs\":{\"local\":{\"url\":\"local://\"}}}",
        )
        .unwrap();
        fs::create_dir_all(root.join("bundled")).unwrap();
        fn snapshot(path: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
            let mut files = std::collections::BTreeMap::new();
            for entry in fs::read_dir(path).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    files.insert(path.clone(), Vec::new());
                    files.extend(snapshot(&path));
                } else {
                    files.insert(path.clone(), fs::read(&path).unwrap());
                }
            }
            files
        }
        let before = snapshot(&root);
        for args in [
            vec!["--dry-run", "--build-app"],
            vec!["--dry-run", "--uninstall", "--purge-data"],
            vec!["--dry-run", "--disable", "sample"],
        ] {
            let result = cli_child(&root, &root, &args);
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert_eq!(snapshot(&root), before);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cli_rejects_conflicting_setup_operations_before_writes() {
        let (root, _) = fixture();
        let state = root.join("state");
        for args in [
            ["--build-app", "--uninstall"].as_slice(),
            &["--dry-run", "--status", "--uninstall"],
            &["--login-item", "--no-login-item"],
            &["--no-share-hub", "--share-hub"],
            &["--enable=sample", "--disable=sample"],
            &["--remove-hub=work", "--enable-hub=work"],
        ] {
            let output = cli_child(&root, &state, args);
            assert!(!output.status.success(), "{args:?}");
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(
                error.contains("exclusive")
                    || error.contains("separately")
                    || error.contains("Conflicting"),
                "{args:?}: {error}"
            );
            assert!(!state.exists(), "{args:?}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cli_build_app_matches_dry_run_with_separate_home_and_state() {
        let (root, _) = fixture();
        let home = root.join("home");
        let state = root.join("state");
        let result_json = |args: &[&str]| -> Value {
            let output = cli_child(&home, &state, args);
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8(output.stdout).unwrap();
            // The isolated worker also prints the Rust test harness summary.
            serde_json::from_str(&stdout[stdout.find('{').unwrap()..=stdout.rfind('}').unwrap()])
                .unwrap()
        };
        for (destination, expected) in [
            (None, state.join("Applications/Cito.app")),
            (
                Some(root.join("directory").display().to_string()),
                root.join("directory/Cito.app"),
            ),
            (
                Some(root.join("Custom.app").display().to_string()),
                root.join("Custom.app"),
            ),
            (
                Some("~/directory".to_string()),
                home.join("directory/Cito.app"),
            ),
            (Some("~/Custom.app".to_string()), home.join("Custom.app")),
        ] {
            let mut args = vec!["--json", "--build-app"];
            if let Some(dest) = destination.as_deref() {
                args.push(dest);
            }
            args.push("--dry-run");
            let preview = result_json(&args);
            assert_eq!(preview["actions"][0]["path"], json!(expected));
            assert!(!expected.exists(), "Dry-run must not create the bundle");
            assert!(!state.exists(), "Dry-run must not create local state");
            args.pop();
            let built = result_json(&args);
            assert_eq!(built["appPath"], preview["actions"][0]["path"]);
            assert!(expected.join("Contents/Info.plist").is_file());
            assert!(expected.join("Contents/Helpers/cito-native").is_file());
            fs::remove_dir_all(&state).unwrap();
        }
        assert!(!home.join("Applications/Cito.app").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cli_uninstall_covers_state_and_home_bundles_without_duplicate_actions() {
        for shared_home in [false, true] {
            for symlink in [false, true] {
                for purge in [false, true] {
                    let (root, _) = fixture();
                    let home = root.join("home");
                    let state = if shared_home {
                        home.clone()
                    } else {
                        root.join("state")
                    };
                    fs::create_dir_all(&state).unwrap();
                    let external_config = root.join("settings/config.json");
                    fs::create_dir_all(external_config.parent().unwrap()).unwrap();
                    fs::write(&external_config, "{}").unwrap();
                    let backup = external_config.with_file_name("config.json.bak.fixture");
                    let lock = external_config.with_file_name("config.json.lock");
                    fs::write(&backup, "private backup").unwrap();
                    fs::write(&lock, "").unwrap();
                    std::os::unix::fs::symlink(&external_config, state.join("config.json"))
                        .unwrap();
                    let outside = root.join("Applications/Cito.app");
                    fs::create_dir_all(&outside).unwrap();
                    fs::write(outside.join("sentinel"), "unrelated bundle").unwrap();
                    let mut targets = vec![
                        state.join("Applications/Cito.app"),
                        home.join("Applications/Cito.app"),
                    ];
                    targets.dedup();
                    for target in &targets {
                        fs::create_dir_all(target.parent().unwrap()).unwrap();
                        if symlink {
                            std::os::unix::fs::symlink(&outside, target).unwrap();
                        } else {
                            fs::create_dir_all(target).unwrap();
                            fs::write(target.join("sentinel"), "local bundle").unwrap();
                        }
                    }
                    let mut args = vec!["--json", "--uninstall"];
                    if purge {
                        args.push("--purge-data");
                    }
                    let output = cli_child(&home, &state, &args);
                    assert!(
                        output.status.success(),
                        "{}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                    let stdout = String::from_utf8(output.stdout).unwrap();
                    let result: Value = serde_json::from_str(
                        &stdout[stdout.find('{').unwrap()..=stdout.rfind('}').unwrap()],
                    )
                    .unwrap();
                    let actions = result["actions"].as_array().unwrap();
                    assert_eq!(external_config.exists(), !purge);
                    assert_eq!(backup.exists(), !purge);
                    assert!(lock.exists(), "Keep the config writer inode");
                    for target in &targets {
                        assert_eq!(fs::symlink_metadata(target).is_err(), symlink || purge);
                        assert_eq!(
                            actions
                                .iter()
                                .filter(|a| a["path"] == json!(target))
                                .count(),
                            usize::from(symlink || purge)
                        );
                    }
                    assert_eq!(
                        fs::read_to_string(outside.join("sentinel")).unwrap(),
                        "unrelated bundle"
                    );
                    fs::remove_dir_all(root).unwrap();
                }
            }
        }
    }

    #[test]
    fn setup_url_alone_uses_advertised_name_without_overwriting_other_profiles() {
        let (root, _) = fixture();
        let engine = crate::core::hub::HubEngine::open(&root.join("hub")).unwrap();
        let mut auth = crate::core::auth::HubAuth::new("none", None, None, None).unwrap();
        auth.advertise_name(Some("Acme-Cloud")).unwrap();
        let server = engine.start_server("127.0.0.1", 0, auth).unwrap();
        let url = format!("http://{}", server.address);
        let path = root.join("config.json");
        let initial = json!({"hubs":{"acme-cloud":{"url":"local://"}}});
        for (extra, name) in [
            (vec![], "Acme-Cloud-2"),
            (vec!["--hub", "Work Internal"], "Work-Internal"),
        ] {
            fs::write(&path, initial.to_string()).unwrap();
            let mut args = vec!["--url", &url, "--default"];
            args.extend(extra);
            let output = cli_child(&root, &root, &args);
            assert!(output.status.success(), "{output:?}");
            let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(saved["default_hub"], name);
            assert_eq!(saved["hubs"][name]["url"], url);
            assert!(saved["hubs"][name].get("discovered_name").is_none());
            assert_eq!(saved["hubs"]["acme-cloud"]["url"], "local://");
        }
        let bytes = fs::read(&path).unwrap();
        let rejected = cli_child(
            &root,
            &root,
            &["--url", &url, "--auth", "token", "--token", "shared-key"],
        );
        assert!(!rejected.status.success());
        assert!(String::from_utf8_lossy(&rejected.stderr).contains("Choose No Auth."));
        assert_eq!(fs::read(&path).unwrap(), bytes);
        let before =
            json!({"hubs":{"acme-cloud":{"url":url,"authMode":"token","token":"saved-token"}}});
        fs::write(&path, before.to_string()).unwrap();
        let output = cli_child(&root, &root, &["--url", &url]);
        assert!(output.status.success(), "{output:?}");
        let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(saved["hubs"].get("Acme-Cloud").is_none());
        assert_eq!(saved["hubs"]["acme-cloud"]["authMode"], "token");
        assert_eq!(saved["hubs"]["acme-cloud"]["token"], "saved-token");

        // A server's advertised name cannot choose between two saved accounts.
        let mut ambiguous = saved;
        ambiguous["hubs"]["second"] = json!({"url":url,"user":"bob","authMode":"none"});
        fs::write(&path, ambiguous.to_string()).unwrap();
        let output = cli_child(&root, &root, &["--url", &url]);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("Specify a Hub name"));
        assert_eq!(fs::read_to_string(&path).unwrap(), ambiguous.to_string());
        let output = cli_child(&root, &root, &["--url", &url, "--user", "carol"]);
        assert!(output.status.success(), "{output:?}");
        let joined: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            joined["hubs"]["acme-cloud"],
            ambiguous["hubs"]["acme-cloud"]
        );
        let fresh = &joined["hubs"]["Acme-Cloud-2"];
        assert_eq!(fresh["user"], "carol");
        assert_eq!(fresh["authMode"], "none");
        assert!(fresh.get("token").is_none());
        server.shutdown();
        engine.shutdown();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn offline_metadata_edit_preserves_a_legacy_empty_token_without_discovery() {
        let (root, _) = fixture();
        let _cleanup = Candidate(root.clone());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let path = root.join("config.json");
        fs::write(
            &path,
            json!({"hubs":{"work":{"url":url,"authMode":"token","token":""}}}).to_string(),
        )
        .unwrap();
        let output = cli_child(
            &root,
            &root,
            &[
                "--hub", "work", "--url", &url, "--user", "bob", "--trust", "trusted",
            ],
        );
        assert!(output.status.success(), "{output:?}");
        let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let work = &saved["hubs"]["work"];
        assert_eq!(work["authMode"], "token");
        assert_eq!(work["token"], "");
        assert_eq!(work["user"], "bob");
        assert_eq!(work["trust"], "trusted");
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn remote_default_changes_preserve_local_hub_opt_out() {
        let (root, _) = fixture();
        let path = root.join("config.json");
        fs::write(&path, r#"{"defaultHub":"personal","hubs":{"personal":{"url":"https://personal.example.com"}}}"#).unwrap();
        for (name, url, disable_local, expected) in [
            ("work", "https://work.example.com", false, true),
            ("personal", "https://personal.example.com", true, false),
            ("work", "https://work.example.com", false, false),
        ] {
            let mut args = vec!["--hub", name, "--url", url, "--auth", "none", "--default"];
            if disable_local {
                args.extend(["--disable-hub", "local"]);
            }
            let result = cli_child(&root, &root, &args);
            assert!(result.status.success(), "{result:?}");
            let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(saved["default_hub"], name);
            assert_eq!(saved["hubs"]["local"]["url"], "local://");
            assert_eq!(saved["hubs"]["local"]["enabled"], expected);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cli_rejects_disabling_or_removing_the_last_enabled_hub() {
        let (root, _) = fixture();
        let _cleanup = Candidate(root.clone());
        let path = root.join("config.json");
        let config = r#"{"hubs":{"local":{"url":"local://","disabled":true},"work":{"url":"https://work.example.com"}}}"#;
        fs::write(&path, config).unwrap();
        for args in [["--disable-hub", "work"], ["--remove-hub", "work"]] {
            let output = cli_child(&root, &root, &args);
            assert!(!output.status.success(), "{output:?}");
            assert!(
                String::from_utf8_lossy(&output.stderr)
                    .contains("At least one Hub must remain enabled"),
                "{output:?}"
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), config);
        }
        let output = cli_child(
            &root,
            &root,
            &["--disable-hub", "work", "--enable-hub", "local"],
        );
        assert!(output.status.success(), "{output:?}");
        let saved: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(saved["default_hub"], "local");
        assert_eq!(saved["hubs"]["work"]["enabled"], false);
        assert_eq!(saved["hubs"]["local"]["enabled"], true);
    }

    #[test]
    fn cli_share_updates_preserve_host_settings_and_aliases() {
        let (root, _) = fixture();
        for key in ["host_hub", "hostHub"] {
            let mut raw = json!({"hubs":{"local":{"url":"local://"}}});
            raw[key] = json!({"enabled":false,"port":4291,"token":"retained","bind":"127.0.0.1","auth_mode":"none","extension":{"value":7}});
            fs::write(root.join("config.json"), raw.to_string()).unwrap();
            for (args, enabled, port, trust) in [
                (vec!["--share-hub"], true, 4291, "untrusted"),
                (
                    vec!["--share-port", "5301", "--share-trust", "trusted"],
                    true,
                    5301,
                    "trusted",
                ),
                (vec!["--no-share-hub"], false, 5301, "trusted"),
            ] {
                let output = cli_child(&root, &root, &args);
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                let config: Value =
                    serde_json::from_str(&fs::read_to_string(root.join("config.json")).unwrap())
                        .unwrap();
                assert_eq!(
                    config["host_hub"],
                    json!({"enabled":enabled,"port":port,"token":"retained","bind":"127.0.0.1","auth_mode":"none","trust":trust,"extension":{"value":7}})
                );
                assert!(config.get("hostHub").is_none());
            }
        }
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn cli_updates_offline_remote_trust_by_name_and_canonical_url() {
        let (root, _) = fixture();
        let path = root.join("config.json");
        let _cleanup = Candidate(root.clone());
        for (saved_url, selector_url) in [
            (
                "https://hub.example.com/team",
                "https://HUB.example.com:443/team/",
            ),
            (
                "https://hub.example.com/team/ ",
                "https://HUB.example.com:443/team/%20",
            ),
        ] {
            let mut profile = json!({"url":saved_url,"enabled":false,"authMode":"token","token":"retained","user":"alice","trust":"untrusted"});
            fs::write(&path, json!({"hubs":{"work":profile}}).to_string()).unwrap();
            for (selector, target, trust) in [
                ("--hub", "work", "trusted"),
                ("--url", selector_url, "untrusted"),
            ] {
                let result = cli_child(&root, &root, &[selector, target, "--trust", trust]);
                assert!(
                    result.status.success(),
                    "{}",
                    String::from_utf8_lossy(&result.stderr)
                );
                let config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                profile["trust"] = json!(trust);
                assert_eq!(config["hubs"]["work"], profile);
                assert_eq!(config["default_hub"], "local");
            }
        }

        let before = r#"{"hubs":{"work":{"url":"http://127.0.0.1:4291 ","enabled":false,"trust":"untrusted"}}}"#;
        fs::write(&path, before).unwrap();
        let result = cli_child(&root, &root, &["--hub", "work", "--trust", "trusted"]);
        assert!(!result.status.success(), "{result:?}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("invalid port number"),
            "{result:?}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn setup_uses_discovery_auth_precedence_for_mixed_credentials() {
        let (root, _) = fixture();
        let _cleanup = Candidate(root.clone());
        for (name, url, expected) in [
            ("work", "http://127.0.0.1:1", "token"),
            ("local", "local://", "none"),
        ] {
            let result = cli_child(
                &root,
                &root,
                &[
                    "--hub",
                    name,
                    "--url",
                    url,
                    "--token",
                    "secret",
                    "--issuer",
                    "https://id.example.com",
                ],
            );
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            let saved: Value =
                serde_json::from_slice(&fs::read(root.join("config.json")).unwrap()).unwrap();
            assert_eq!(saved["hubs"][name]["authMode"], expected);
        }
    }

    #[test]
    fn cli_rejects_malformed_config_before_writes() {
        let (root, _) = fixture();
        fs::write(root.join("config.json"), "{broken").unwrap();
        let result = cli_child(&root, &root, &["--enable", "sample"]);
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("Invalid JSON"));
        assert_eq!(
            fs::read_to_string(root.join("config.json")).unwrap(),
            "{broken"
        );
        assert!(!root.join("config.json.lock").exists());
        assert!(!root.join("bin").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cli_targets_requested_harness_and_hub_only_updates_skip_all_applies() {
        let (root, _) = fixture();
        let script = "#!/bin/sh\nIFS= read -r request\nprintf '%s\\n' \"$request\" >> calls.jsonl\nprintf '{\"ok\":true,\"installed\":true,\"configured\":true,\"paths\":[],\"actions\":[]}\\n'\n";
        fs::write(root.join("plugins/sample/bin/sample"), script).unwrap();
        fs::create_dir_all(root.join("plugins/other/bin")).unwrap();
        fs::write(
            root.join("plugins/other/plugin.json"),
            r#"{"id":"other","displayName":"Other","command":["./bin/other"]}"#,
        )
        .unwrap();
        fs::write(root.join("plugins/other/bin/other"), script).unwrap();
        fs::set_permissions(
            root.join("plugins/other/bin/other"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let apply_count = |id: &str| {
            fs::read_to_string(root.join("plugins").join(id).join("calls.jsonl"))
                .unwrap_or_default()
                .lines()
                .filter(|line| serde_json::from_str::<Value>(line).unwrap()["op"] == "setup_apply")
                .count()
        };
        let result = cli_child(&root, &root, &["--enable", "sample"]);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!((apply_count("sample"), apply_count("other")), (1, 0));
        let result = cli_child(
            &root,
            &root,
            &[
                "--hub",
                "cloud",
                "--url",
                "http://127.0.0.1:1",
                "--auth",
                "NoNe",
            ],
        );
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!((apply_count("sample"), apply_count("other")), (1, 0));
        let config: Value =
            serde_json::from_str(&fs::read_to_string(root.join("config.json")).unwrap()).unwrap();
        assert_eq!(config["hubs"]["cloud"]["authMode"], "none");
        assert!(String::from_utf8_lossy(&result.stderr).contains("Cito will retry automatically"));
        let result = cli_child(&root, &root, &[]);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!((apply_count("sample"), apply_count("other")), (2, 1));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tilde_config_path_is_expanded_by_setup_and_config_loader() {
        let (root, _) = fixture();
        fs::create_dir_all(root.join("custom")).unwrap();
        fs::write(
            root.join("custom/config.json"),
            r#"{"hubs":{"local":{"url":"local://"}}}"#,
        )
        .unwrap();
        fs::create_dir_all(root.join("bundled")).unwrap();
        for loader in [false, true] {
            let mut cmd = Command::new(env::current_exe().unwrap());
            cmd.args([
                "--ignored",
                "setup_cli_process_worker",
                "--test-threads=1",
                "--nocapture",
            ])
            .env("HOME", &root)
            .env("CITO_STATE_DIR", &root)
            .env("CITO_CONFIG_PATH", "~/custom/config.json")
            .env("CITO_BUILTIN_PLUGINS_DIR", root.join("bundled"))
            .env_remove("CITO_PLUGIN_PATH")
            .env("CITO_SETUP_TEST_ARGS", "[\"--status\",\"--json\"]");
            if loader {
                cmd.env("CITO_SETUP_TEST_LOAD_CONFIG", "1");
            }
            let result = cmd.output().unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            if !loader {
                assert!(String::from_utf8_lossy(&result.stdout).contains(
                    &root
                        .join("custom/config.json")
                        .to_string_lossy()
                        .to_string()
                ));
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn shim_install_stages_only_builtins_and_preserves_external_sources() {
        let (root, mut plugins) = fixture();
        let external = plugins.plugins[0].clone();
        let builtin = crate::plugins::load_plugins(&root)
            .plugins
            .into_iter()
            .find(|p| p.is_builtin && p.command[0].starts_with("./"))
            .unwrap();
        plugins.plugins.push(builtin.clone());
        let installed = root.join("installed");
        ensure_cli_shims_native(&installed, &plugins).unwrap();
        let staged = staged_plugins_dir(&installed).join(&builtin.id);
        let binary = staged.join(&builtin.command[0]);
        assert!(binary.is_file());
        assert_eq!(
            fs::metadata(&binary).unwrap().permissions().mode() & 0o111,
            0o111
        );
        assert!(!installed.join("plugins").exists());
        assert!(is_staged_plugin_intact(&installed, &external));
        assert_eq!(
            fs::read(external.plugin_dir.join("bin/sample")).unwrap(),
            b"#!/bin/sh\nprintf '{\"ok\":true,\"actions\":[]}\\n'\n"
        );
        let mut names = fs::read_dir(installed.join("bin"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        names.sort();
        assert_eq!(names, vec!["cito", "cito-mcp"]);
        for name in names {
            assert!(!fs::read_to_string(installed.join("bin").join(name))
                .unwrap()
                .contains(&staged_plugins_dir(&installed).display().to_string()));
        }
        // Reinstalling a staged descriptor keeps the package as its repair source.
        let manifest = staged.join("plugin.json");
        let mut stale: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        stale["version"] = json!("0.0.0");
        fs::write(&manifest, stale.to_string()).unwrap();
        assert!(!is_staged_plugin_intact(&installed, &builtin));
        plugins.plugins[1] = crate::plugins::parse_manifest_dir(&staged, true).unwrap();
        ensure_cli_shims_native(&installed, &plugins).unwrap();
        assert!(is_staged_plugin_intact(&installed, &builtin));
        let original = fs::read(&binary).unwrap();
        let mut changed = original.clone();
        changed[0] ^= 1;
        fs::write(&binary, changed).unwrap();
        assert!(is_staged_plugin_intact(&installed, &builtin));
        ensure_single_plugin_staged(&installed, &builtin).unwrap();
        assert_eq!(fs::read(binary).unwrap(), original);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn setup_selection_only_applies_explicit_targets_or_bare_stable_defaults() {
        let (root, plugins) = fixture();
        let sample = &plugins.plugins[0];
        let empty = HashSet::new();
        assert!(!should_setup_harness(sample, &empty, false));
        assert!(should_setup_harness(sample, &empty, true));
        assert!(!should_setup_harness(
            sample,
            &HashSet::from(["other".to_string()]),
            false
        ));
        assert!(should_setup_harness(
            sample,
            &HashSet::from(["sample".to_string()]),
            false
        ));
        let mut experimental = sample.clone();
        experimental.tier = "experimental".to_string();
        assert!(!should_setup_harness(&experimental, &empty, true));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn credential_save_restricts_existing_external_config_mode() {
        let (root, _) = fixture();
        let path = root.join("external/config.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, r#"{"user":"alice"}"#).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let next = r#"{"user":"alice","token":"secret"}"#;
        let action = mutate_file("cito", &path, false, Some(0o600), |_| {
            Ok((
                "updated".into(),
                Some(next.into()),
                "Save credentials".into(),
            ))
        })
        .unwrap();
        assert_eq!(action.status, "updated");
        assert_eq!(fs::read_to_string(&path).unwrap(), next);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let backup = PathBuf::from(action.backup_path.unwrap());
        assert_eq!(fs::read_to_string(&backup).unwrap(), r#"{"user":"alice"}"#);
        assert_eq!(
            fs::metadata(backup).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn malformed_mutation_preserves_original_bytes_and_dry_run_creates_nothing() {
        let (root, _) = fixture();
        let path = root.join("config.json");
        fs::write(&path, "{broken").unwrap();
        assert!(mutate_file("cito", &path, false, None, |_| Ok((
            "updated".to_string(),
            Some("{}".to_string()),
            "Replace".to_string()
        )))
        .is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{broken");
        assert!(!root.join("config.json.lock").exists());
        let absent = root.join("absent/config.json");
        let result = mutate_file("cito", &absent, true, None, |_| {
            Ok((
                "created".to_string(),
                Some("{}".to_string()),
                "Create".to_string(),
            ))
        })
        .unwrap();
        assert_eq!(result.status, "created");
        assert!(!absent.parent().unwrap().exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn uninstall_only_downgrades_explicit_daemon_detach_pending_receipts() {
        let receipt = json!({"ok":false,"error":"DETACH_PENDING: Hub unreachable"});
        assert_eq!(deferred_detach(400, &receipt), receipt["error"].as_str());
        assert_eq!(deferred_detach(503, &receipt), None);
        assert_eq!(
            deferred_detach(400, &json!({"error":receipt["error"]})),
            None
        );
        assert_eq!(
            deferred_detach(
                400,
                &json!({"ok":false,"error":"STATE_ERROR: DETACH_PENDING: database unavailable"})
            ),
            None
        );
    }

    #[test]
    fn uninstall_uses_configured_port_unlistens_and_waits_before_removal() {
        // Keep process-global environment immutable while other unit tests run.
        if env::var_os("CITO_UNINSTALL_TEST_WORKER").is_none() {
            for mode in ["unset", "padded", "blank"] {
                let output = Command::new(env::current_exe().unwrap())
                    .args(["core::setup::tests::uninstall_uses_configured_port_unlistens_and_waits_before_removal", "--exact", "--nocapture"])
                    .env("CITO_UNINSTALL_TEST_WORKER", mode)
                    .env_remove("CITO_DAEMON_PORT")
                    .output().unwrap();
                assert!(
                    output.status.success(),
                    "{mode}: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
                assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
            }
            return;
        }
        use std::io::{Read, Write};
        let (root, mut plugins) = fixture();
        let state = root.join("installed");
        let user_dir = state.join("plugins/plugins");
        fs::create_dir_all(&user_dir).unwrap();
        let user_manifest = json!({"id":"plugins","kind":"human","displayName":"User plugin","command":["./driver"]}).to_string();
        fs::write(user_dir.join("plugin.json"), &user_manifest).unwrap();
        plugins
            .plugins
            .push(crate::plugins::parse_manifest_dir(&user_dir, false).unwrap());
        for sub in ["bin", "runtime/plugins", "plugins", "sockets", "sample"] {
            fs::create_dir_all(state.join(sub)).unwrap();
            fs::write(state.join(sub).join("sentinel"), "present until shutdown").unwrap();
        }
        fs::write(state.join("daemon.lock"), "lock").unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        match env::var("CITO_UNINSTALL_TEST_WORKER").unwrap().as_str() {
            "padded" => env::set_var("CITO_DAEMON_PORT", format!(" {port} ")),
            "blank" => env::set_var("CITO_DAEMON_PORT", " \t "),
            _ => {}
        }
        let config_path = root.join("config.json");
        fs::write(
            &config_path,
            json!({"daemonPort":port,"hubs":{"local":{"url":"local://"}}}).to_string(),
        )
        .unwrap();
        let mut child = Command::new("/bin/sleep").arg("20").spawn().unwrap();
        let pid = child.id();
        let server_state = state.clone();
        let deferred = env::var("CITO_UNINSTALL_TEST_WORKER").as_deref() == Ok("padded");
        let server = std::thread::spawn(move || {
            let mut operations = Vec::new();
            for connection in listener.incoming().take(3) {
                let mut stream = connection.unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut bytes = Vec::new();
                let mut byte = [0u8; 1];
                while !bytes.ends_with(b"\r\n\r\n") {
                    stream.read_exact(&mut byte).unwrap();
                    bytes.push(byte[0]);
                }
                let headers = String::from_utf8(bytes).unwrap();
                assert!(server_state.join("bin/sentinel").exists());
                let mut status = "200 OK";
                let body = if headers.starts_with("GET /health ") {
                    operations.push("health");
                    json!({"ok":true,"pid":pid,"stateDir":server_state,"version":CITO_VERSION})
                        .to_string()
                } else {
                    assert!(headers.starts_with("POST /control "));
                    let length = headers
                        .lines()
                        .find_map(|line| line.strip_prefix("Content-Length: "))
                        .unwrap()
                        .parse::<usize>()
                        .unwrap();
                    let mut input = vec![0; length];
                    stream.read_exact(&mut input).unwrap();
                    assert_eq!(
                        serde_json::from_slice::<Value>(&input).unwrap()["op"],
                        "unlisten_all"
                    );
                    operations.push("unlisten_all");
                    if deferred {
                        status = "400 Bad Request";
                        json!({"ok":false,"error":"DETACH_PENDING: work: Hub unreachable"})
                            .to_string()
                    } else {
                        json!({"ok":true}).to_string()
                    }
                };
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
            }
            operations
        });
        let result = uninstall_setup_native(&state, &config_path, &root, &plugins, false);
        if result.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let (_, actions) = result.unwrap();
        assert_eq!(
            actions
                .iter()
                .any(|action| action.status == "warning"
                    && action.detail.contains("Hub unreachable")),
            deferred
        );
        assert_eq!(server.join().unwrap(), ["health", "unlisten_all", "health"]);
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(
            child.try_wait().unwrap().and_then(|s| s.signal()),
            Some(libc::SIGTERM)
        );
        assert!(!crate::support::alive(pid));
        assert!(state.join("runtime/staging.lock").exists());
        for sub in ["bin", "runtime/plugins", "sockets", "sample"] {
            assert!(
                !state.join(sub).exists(),
                "{sub} should be removed on uninstall"
            );
        }
        assert_eq!(
            fs::read_to_string(state.join("plugins/sentinel")).unwrap(),
            "present until shutdown"
        );
        assert_eq!(
            fs::read_to_string(user_dir.join("plugin.json")).unwrap(),
            user_manifest
        );
        assert!(
            state.join("daemon.lock").is_file(),
            "Keep the stable lock inode across cleanup"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn launch_agent_preserves_nondefault_config_path() {
        let (root, _) = fixture();
        let state = root.join("installed");
        let expected = root.join("custom/config.json");
        let output = Command::new(env::current_exe().unwrap())
            .args([
                "--ignored",
                "setup_cli_process_worker",
                "--test-threads=1",
                "--nocapture",
            ])
            .env("HOME", &root)
            .env("CITO_CONFIG_PATH", &expected)
            .env("CITO_SETUP_TEST_LAUNCH_CONFIG", "1")
            .env("CITO_SETUP_TEST_ARGS", "[]")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let plist = launch_agent_plist_path(&root);
        let xml = fs::read_to_string(&plist).unwrap();
        let output = Command::new("/usr/bin/plutil")
            .args(["-convert", "json", "-o", "-"])
            .arg(plist)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let layout: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            layout["AssociatedBundleIdentifiers"],
            json!(["one.tefx.cito"])
        );
        assert_eq!(layout["ProgramArguments"][0], "/bin/sh");
        assert_eq!(layout["ProgramArguments"][4], json!(state.join("bin/cito")));
        let expected = expected.to_string_lossy();
        assert!(xml.contains(&format!(
            "<key>CITO_CONFIG_PATH</key><string>{}</string>",
            escape_xml(&expected)
        )));
        assert!(xml.contains(&escape_xml(&state.join("bin/cito").to_string_lossy())));
        fs::remove_dir_all(root).unwrap();
    }
}
