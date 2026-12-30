use super::config::{
    canonical_auth_mode, read_config_text, resolve_hub_trust, try_normalize_existing_config,
    valid_hub_token, HubTrust,
};
use super::http_client::{http_request, HttpDeadline, HTTP_TLS, RPC_BODY_LIMIT};
pub use super::primitives::{
    canonical_hub_endpoint, hub_endpoint_url, parse_redirect_port, same_canonical_hub_endpoint,
    validate_harness_id, validate_hub_name, validate_nats_url, validate_oidc_url, CITO_VERSION,
};
use super::primitives::{parse_semver, reserved_cli_flag, saved_hub_url, validate_user};
use crate::core::primitives::LOCAL_HUB_URL;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::env;
use std::ffi::CStr;
use std::fs;
#[cfg(test)]
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
#[cfg(test)]
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct PluginDescriptor {
    pub id: String,
    pub kind: String,
    pub display_name: String,
    pub surfaces: Option<String>,
    pub tier: String,
    pub order: i64,
    pub sf_symbol: String,
    pub tint: String,
    pub cli_flag: bool,
    pub pid_bound: bool,
    pub auto_listen: AutoListen,
    pub plugin_dir: PathBuf,
    pub is_builtin: bool,
    pub command: Vec<String>,
    pub channel_env: Option<String>,
    pub fields: Vec<Value>,
    pub post_setup_hint: Option<String>,
    pub post_disconnect_hint: Option<String>,
    pub reload_hint: Option<String>,
    pub reload_command: Option<String>,
    pub caller_env: Vec<String>,
    // Shared by descriptors from one discovery pass. Never inherit another app's session hints.
    pub(crate) launcher_env_keys: std::sync::Arc<[String]>,
    /// Per-entry predicates interpreted by the host process discovery adapter.
    pub process_matchers: Vec<ProcessMatcher>,
    pub channel: ChannelCapabilities,
}

/// Exactly one entry predicate, optionally restricted to a path or command fragment.
/// An app-bundle executable is identified by its complete `pathSuffix`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessMatcher {
    pub entry: EntryPredicate,
    pub path_contains: Option<String>,
    pub command_contains: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryPredicate {
    Name(String),
    ProgramName(String),
    ProgramDirSuffix(String),
    ScriptName(String),
    NamePrefix(String),
    PathSuffix(String),
}

impl ProcessMatcher {
    fn parse(v: &Value) -> Result<Self, String> {
        use EntryPredicate::*;
        let invalid = || "Invalid processMatchers entry".to_owned();
        let mut entry = None;
        let mut path_contains = None;
        let mut command_contains = None;
        for (key, value) in v.as_object().ok_or_else(invalid)? {
            let text = value
                .as_str()
                .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
                .ok_or_else(invalid)?
                .to_owned();
            let predicate = match key.as_str() {
                "name" => Name(text),
                "programName" => ProgramName(text),
                "programDirSuffix" => ProgramDirSuffix(text),
                "scriptName" => ScriptName(text),
                "namePrefix" => NamePrefix(text),
                "pathSuffix" => PathSuffix(text),
                "pathContains" => {
                    path_contains = Some(text);
                    continue;
                }
                "commandContains" => {
                    command_contains = Some(text);
                    continue;
                }
                _ => return Err(invalid()),
            };
            if entry.replace(predicate).is_some() {
                return Err(invalid());
            }
        }
        Ok(Self {
            entry: entry.ok_or_else(invalid)?,
            path_contains,
            command_contains,
        })
    }
}

impl PluginDescriptor {
    fn is_agent(&self) -> bool {
        matches!(self.kind.as_str(), "agent" | "agent-harness")
    }

    pub(super) fn supports_badges(&self) -> bool {
        self.is_agent() && !self.channel.badges_disabled
    }
}

#[derive(Clone, Debug, Default)]
pub struct ChannelCapabilities {
    // Older agent manifests supported badge requests implicitly.
    badges_disabled: bool,
    pub hub_scoped: bool,
    pub supports_outbound_only: bool,
    pub interactive_approvals: bool,
    pub pairing: Value,
    pub service_identity: Value,
    pub setup_guide: Option<Vec<String>>,
    pub setup_guide_url: Option<String>,
    pub inbound_mode_env: Option<String>,
    pub service_actions: ServiceActionLabels,
}

#[derive(Clone, Debug, Default)]
pub struct ServiceActionLabels {
    pub save: Option<String>,
    pub change: Option<String>,
    pub clear: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct AutoListen {
    pub mode: AutoListenMode,
    pub recent_window_ms: Option<u64>,
    pub idle_timeout_ms: Option<u64>,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AutoListenMode {
    #[default]
    Endpoint,
    Activity,
}

#[derive(Clone, Debug)]
pub struct LoadedPlugins {
    pub plugins: Vec<PluginDescriptor>,
    pub rejected_ids: HashSet<String>,
}

impl LoadedPlugins {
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

#[derive(Clone, Debug)]
pub struct NativeConfig {
    pub state_dir: PathBuf,
    pub config_path: PathBuf,
    pub home_dir: PathBuf,
    pub daemon_port: u16,
    pub user: String,
    pub default_hub: String,
}

impl NativeConfig {
    /// Reload the per-hub user so identity changes take effect without restarting the process.
    pub fn effective_user(&self, hub: &str) -> Result<String, String> {
        let raw = read_config_text(&self.config_path)?;
        let (_, hubs, rest) = try_normalize_existing_config(raw.as_deref())?;
        let global_user = env::var("CITO_USER")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| rest.get("user").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_else(|| self.user.clone());
        let user = match hubs.get(hub).and_then(|h| h.get("user")) {
            None | Some(Value::Null) => Some(global_user.as_str()),
            Some(user) => user.as_str(),
        };
        user.filter(|user| validate_user(user))
            .map(str::to_owned)
            .ok_or_else(|| format!("Invalid user for hub {hub}"))
    }
}

pub use crate::support::now_ms;

#[cfg(test)]
use crate::support::random_hex;
use crate::support::{random_uuid_v4, try_random_hex};

pub fn system_home_dir() -> String {
    if let Ok(h) = env::var("HOME") {
        let t = h.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    account_home_dir().unwrap_or_else(|| "/tmp".to_owned())
}

pub(super) fn account_home_dir() -> Option<String> {
    // Use the account database independently of a configurable process HOME.
    static HOME: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    HOME.get_or_init(|| unsafe {
        let mut pwd = std::mem::zeroed::<libc::passwd>();
        let mut result = std::ptr::null_mut();
        let mut buffer = vec![0u8; 1024];
        loop {
            let status = libc::getpwuid_r(
                libc::getuid(),
                &mut pwd,
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut result,
            );
            if status == libc::ERANGE && buffer.len() < 65_536 {
                buffer.resize(buffer.len() * 2, 0);
                continue;
            }
            if status != 0 || result.is_null() || pwd.pw_dir.is_null() {
                return None;
            }
            return CStr::from_ptr(pwd.pw_dir)
                .to_str()
                .ok()
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }
    })
    .clone()
}

pub fn expand_home_dir(
    value: &str,
    name: &str,
    base_home: Option<&str>,
) -> Result<PathBuf, String> {
    if value.trim().is_empty() {
        return Err(format!("{name} must not be empty"));
    }
    let expanded = if value == "~" || value.starts_with("~/") {
        let env_home = env::var("HOME").ok();
        let home = base_home
            .or(env_home.as_deref())
            .filter(|h| !h.trim().is_empty())
            .ok_or("HOME must not be empty")?;
        crate::support::expand_home_path(value, Path::new(home))
    } else {
        PathBuf::from(value)
    };
    if expanded.is_absolute() {
        Ok(expanded)
    } else {
        Ok(env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(expanded))
    }
}

pub(super) fn env_path(key: &str) -> Result<Option<PathBuf>, String> {
    match env::var(key) {
        Ok(raw) => expand_home_dir(&raw, key, None).map(Some),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(_) => Err(format!("Invalid {key}")),
    }
}

pub(crate) fn state_dir_from_env() -> Result<PathBuf, String> {
    match env_path("CITO_STATE_DIR")? {
        Some(dir) => Ok(dir),
        None => expand_home_dir("~/.cito", "CITO_STATE_DIR", None),
    }
}

/// Apply a process-local endpoint override only to the selected Hub.
pub fn apply_hub_url_override(name: &str, selected: &str, hub: &mut Value) -> Result<(), String> {
    if name == selected {
        if let Ok(raw) = env::var("CITO_HUB_URL").or_else(|_| env::var("CITO_NATS_URL")) {
            let url = validate_nats_url(&raw)?;
            let trust = resolve_hub_trust(Some(hub), &url, None)?;
            if !same_canonical_hub_endpoint(super::config::configured_hub_url(hub), &url) {
                let oidc = super::hub::configured_auth_mode(hub) == Some("oidc");
                if let Some(profile) = hub.as_object_mut() {
                    profile.remove("token");
                    profile.remove("defaultSessionScope");
                    profile.remove("default_session_scope");
                    if oidc {
                        profile.insert("autoListen".into(), json!(false));
                    }
                    // Cached ID tokens are bearer credentials too. Do not start
                    // account recovery for an unreviewed destination.
                    profile.remove("issuer");
                    profile.remove("oidcIssuer");
                }
            }
            hub["url"] = json!(url);
            hub["trust"] = json!(trust.as_str());
        }
    }
    Ok(())
}

pub(super) const RELOCATION_LOCK: &str = "runtime/relocate.lock";

pub fn resolve_state_and_config_paths() -> Result<(PathBuf, PathBuf, PathBuf), String> {
    let home_dir = expand_home_dir("~", "HOME", None)?;
    env_path("CITO_PLUGIN_DIR")?;
    let requested = state_dir_from_env()?;
    let state = crate::support::profile_target(&requested, |_| {})?;
    // Pin an aliased profile, but keep the requested spelling for ordinary paths
    // (including macOS /var and /tmp aliases in setup receipts and shims).
    let state_dir = if requested.is_symlink() {
        state.clone()
    } else {
        requested
    };
    let config_path =
        env_path("CITO_CONFIG_PATH")?.unwrap_or_else(|| state_dir.join("config.json"));
    let resolve = |p: &Path| crate::support::profile_target(p, |_| {});
    let target = resolve(&config_path)?;
    let mut writer = target.as_os_str().to_owned();
    writer.push(".lock");
    let writer = resolve(Path::new(&writer))?;
    let overlaps = |lock: &Path| {
        [&target, &writer]
            .iter()
            .any(|p| p.starts_with(lock) || lock.starts_with(p))
    };
    for name in [
        "daemon.lock",
        "host-id",
        "bin",
        "runtime/plugins",
        LOOPBACK_SECRET_FILE,
        "runtime/staging.lock",
        RELOCATION_LOCK,
        crate::core::update_work::LOCK,
        crate::core::update_work::CACHE,
        crate::core::update_work::WORK,
    ] {
        let lock = state.join(name);
        if overlaps(&lock) || resolve(&lock).is_ok_and(|p| overlaps(&p)) {
            return Err("Config path conflicts with an ownership lock".into());
        }
    }
    Ok((state_dir, config_path, home_dir))
}

pub(crate) fn is_checked_cito_env_key(key: &str) -> bool {
    if !key.starts_with("CITO_") {
        return false;
    }
    let rest = &key["CITO_".len()..];
    if matches!(
        rest,
        "STATE_DIR" | "CONFIG_PATH" | "OPEN_BIN" | "PLUGIN_DIR" | "BUILTIN_PLUGINS_DIR"
    ) {
        return true;
    }
    if let Some(prefix) = rest
        .strip_suffix("_HOME")
        .or_else(|| rest.strip_suffix("_BIN"))
    {
        if prefix == "NODE" {
            return false;
        }
        return !prefix.is_empty()
            && prefix
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    }
    false
}

#[cfg(debug_assertions)]
const DEV_CHECKOUT_ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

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

fn package_root_for(executable: Option<&Path>) -> PathBuf {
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

pub(super) fn distribution_override(state: Option<&Path>) -> Option<PathBuf> {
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

pub(super) fn distribution_roots(
    root: &Path,
    state: Option<&Path>,
) -> impl Iterator<Item = PathBuf> {
    distribution_override(state)
        .into_iter()
        .chain(package_plugin_roots(root))
}

pub(crate) fn valid_plugin_command(dir: &Path, cmd: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let executable = |path: &Path| {
        fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o100 != 0)
    };
    if cmd.starts_with('~') {
        return expand_home_dir(cmd, "plugin command", None).is_ok_and(|p| executable(&p));
    }
    if cmd.contains('/') {
        return executable(&dir.join(cmd));
    }
    env::var_os("PATH")
        .is_some_and(|path| env::split_paths(&path).any(|p| executable(&dir.join(p).join(cmd))))
}

pub(super) fn distribution_plugin(
    root: &Path,
    state: Option<&Path>,
    id: &str,
) -> Option<PluginDescriptor> {
    distribution_roots(root, state)
        .filter_map(|dir| parse_manifest_dir(&dir.join(id), true).ok())
        .min_by_key(|p| !valid_plugin_command(&p.plugin_dir, &p.command[0]))
}

pub fn resolve_bundled_plugin_dir(id: &str) -> PathBuf {
    let root = resolve_package_root();
    distribution_plugin(&root, state_dir_from_env().ok().as_deref(), id)
        .map(|p| p.plugin_dir)
        .unwrap_or_else(|| root.join("plugins").join(id))
}

pub(super) fn read_manifest(dir: &Path) -> Result<Value, String> {
    let raw = crate::support::read_regular(&dir.join("plugin.json")).map_err(|e| e.to_string())?;
    serde_json::from_slice(&raw).map_err(|e| e.to_string())
}

pub fn parse_manifest_dir(dir: &Path, is_builtin: bool) -> Result<PluginDescriptor, String> {
    parse_manifest(dir, is_builtin, &read_manifest(dir)?)
}

fn env_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b == b'_' || b.is_ascii_alphabetic())
        && bytes.all(|b| b == b'_' || b.is_ascii_alphanumeric())
}

fn optional_text<'a>(object: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    object
        .get(key)
        .filter(|value| !value.is_null())
        .map(|value| {
            value
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| format!("Invalid {key}"))
        })
        .transpose()
}

pub(super) fn parse_manifest(
    dir: &Path,
    is_builtin: bool,
    manifest: &Value,
) -> Result<PluginDescriptor, String> {
    let dir_name = dir
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("Invalid plugin dir")?;
    let Value::Object(map) = manifest else {
        return Err("Manifest is not an object".to_string());
    };
    let id = map
        .get("id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| validate_harness_id(s))
        .ok_or_else(|| "Invalid plugin id".to_string())?
        .to_string();
    if id == "human" {
        return Err("PLUGIN_LOAD_ERROR: human is an internal companion".into());
    }
    if id != dir_name {
        return Err("Plugin id does not match directory name".to_string());
    }
    let display_name = map
        .get("displayName")
        .and_then(|v| v.as_str())
        .filter(|s| s.len() <= 64 && !s.chars().any(char::is_control))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Invalid displayName".to_string())?
        .to_string();
    let surfaces = match map.get("surfaces") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let raw = value
                .as_str()
                .ok_or("Invalid surfaces: expected a string or null")?;
            let trimmed = raw.trim();
            if raw.chars().any(char::is_control) || !(1..=120).contains(&trimmed.chars().count()) {
                return Err("Invalid surfaces: expected 1 to 120 characters after trimming, with no control characters".into());
            }
            Some(trimmed.to_owned())
        }
    };
    let kind = match map.get("kind").map(Value::as_str) {
        None | Some(Some("agent" | "agent-harness")) => "agent-harness",
        Some(Some("human" | "human-channel")) => "human-channel",
        _ => return Err("Invalid plugin kind".to_string()),
    }
    .to_string();
    let tier = match map.get("tier").map(Value::as_str) {
        None => "stable",
        Some(Some(tier @ ("stable" | "experimental"))) => tier,
        _ => return Err("Invalid plugin tier".into()),
    }
    .to_owned();
    let hub_scoped = match map.get("scope").map(Value::as_str) {
        None | Some(Some("hub")) => kind == "human-channel",
        Some(Some("user")) => false,
        _ => return Err("Invalid plugin scope".into()),
    };
    let (default_symbol, default_tint) = if kind == "human-channel" {
        ("paperplane.fill", "blue")
    } else {
        ("terminal", "indigo")
    };
    let sf_symbol = manifest["sfSymbol"]
        .as_str()
        .unwrap_or(default_symbol)
        .to_owned();
    let tint = manifest["tint"].as_str().unwrap_or(default_tint).to_owned();
    let mut cli_flag = map
        .get("cliFlag")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if cli_flag && reserved_cli_flag(&id) {
        cli_flag = false;
    }
    let command = match map.get("command") {
        Some(Value::Array(parts)) if !parts.is_empty() => parts
            .iter()
            .map(|v| {
                v.as_str()
                    .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
                    .map(str::to_owned)
                    .ok_or_else(|| "Invalid plugin command".to_string())
            })
            .collect::<Result<Vec<_>, _>>()?,
        None if !is_builtin && dir.join("index.js").is_file() => vec![
            "node".to_string(),
            dir.join("index.js").to_string_lossy().into_owned(),
        ],
        None if !is_builtin && dir.join("index.ts").is_file() => vec![
            "node".to_string(),
            "--experimental-strip-types".to_string(),
            dir.join("index.ts").to_string_lossy().into_owned(),
        ],
        _ => {
            return Err(
                "PLUGIN_LOAD_ERROR: manifest needs command or a script entrypoint".to_string(),
            )
        }
    };
    let channel_env = map
        .get("channelEnv")
        .map(|value| {
            value
                .as_str()
                .filter(|name| env_identifier(name))
                .ok_or("Invalid channelEnv")
        })
        .transpose()?;
    let fields = match map.get("fields") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(fields)) => fields.clone(),
        _ => return Err("Invalid channel fields".into()),
    };
    // The UI indexes fields by key alone, and the personal config also holds
    // private pairing metadata. Neither identity can be shadowed by a manifest.
    let mut keys = HashSet::from(["_external_chat_id", "_external_user_id", "_paired"]);
    let mut aliases = HashSet::new();
    for field in &fields {
        let key = optional_text(field, "key")?.ok_or("Missing channel field key")?;
        if key.trim() != key || key.chars().any(char::is_control) || !keys.insert(key) {
            return Err(format!("Invalid or duplicate channel field key: {key}"));
        }
        if field["scope"] == "hub" {
            // Service seeding accepts both uppercased and camel-to-snake aliases.
            let mut snake = String::new();
            for (i, c) in key.chars().enumerate() {
                if i > 0 && c.is_uppercase() {
                    snake.push('_');
                }
                snake.extend(c.to_uppercase());
            }
            let upper = key.to_uppercase();
            if !aliases.insert(upper.clone()) || (upper != snake && !aliases.insert(snake)) {
                return Err(format!("Colliding channel environment key: {key}"));
            }
        }
        optional_text(field, "outboundOnlyPlaceholder")?;
    }
    for (section, key, scope) in [
        ("pairing", "privateIdentityField", "user"),
        ("serviceIdentity", "field", "hub"),
    ] {
        if let Some(reference) = manifest[section].get(key) {
            let declared = reference.as_str().is_some_and(|name| {
                fields
                    .iter()
                    .any(|field| field["scope"] == scope && field["key"] == name)
            });
            if !declared {
                return Err(format!(
                    "Invalid {section}.{key}: expected a declared {scope} field"
                ));
            }
        }
    }
    for key in [
        "outboundOnlyHelpText",
        "outboundOnlyDeliveryVerificationHelpText",
    ] {
        optional_text(&manifest["pairing"], key)?;
    }
    let setup_guide: Option<Vec<String>> =
        serde_json::from_value(manifest["setupGuide"].clone())
            .map_err(|_| "Invalid setupGuide: expected an array of steps")?;
    if setup_guide
        .iter()
        .flatten()
        .any(|step| step.trim().is_empty())
    {
        return Err("Invalid setupGuide: empty step".into());
    }
    let setup_guide_url = optional_text(manifest, "setupGuideUrl")?;
    if setup_guide_url.is_some_and(|raw| {
        super::http_boundary::strict_url(raw).is_none_or(|url| url.scheme() != "https")
    }) {
        return Err("Invalid setupGuideUrl: expected HTTPS without credentials".into());
    }
    let inbound_mode_env = optional_text(manifest, "inboundModeEnv")?;
    if inbound_mode_env.is_some_and(|name| !env_identifier(name)) {
        return Err("Invalid inboundModeEnv".into());
    }

    Ok(PluginDescriptor {
        id,
        kind,
        display_name,
        surfaces,
        order: map.get("order").and_then(Value::as_i64).unwrap_or(i64::MAX),
        tier,
        sf_symbol,
        tint,
        cli_flag,
        pid_bound: map.get("pidBound").and_then(Value::as_bool).unwrap_or(true),
        auto_listen: {
            let value = map.get("autoListen");
            if value.is_some_and(|v| !v.is_object()) {
                return Err("PLUGIN_LOAD_ERROR: autoListen must be an object".into());
            }
            let mode = match value.and_then(|v| v.get("mode")) {
                None => AutoListenMode::Endpoint,
                Some(Value::String(mode)) if mode == "endpoint" => AutoListenMode::Endpoint,
                Some(Value::String(mode)) if mode == "activity" => AutoListenMode::Activity,
                _ => return Err("PLUGIN_LOAD_ERROR: Invalid autoListen mode".into()),
            };
            for key in ["recentWindowMs", "idleTimeoutMs"] {
                if value
                    .and_then(|v| v.get(key))
                    .is_some_and(|v| !v.is_null() && v.as_u64().is_none())
                {
                    return Err(format!("PLUGIN_LOAD_ERROR: Invalid autoListen {key}"));
                }
            }
            AutoListen {
                mode,
                recent_window_ms: value.and_then(|v| v["recentWindowMs"].as_u64()),
                idle_timeout_ms: value.and_then(|v| v["idleTimeoutMs"].as_u64()),
            }
        },
        plugin_dir: dir.to_path_buf(),
        is_builtin,
        command,
        channel_env: channel_env.map(str::to_owned),
        fields,
        post_setup_hint: map
            .get("postSetupHint")
            .and_then(Value::as_str)
            .map(|hint| {
                let hint = hint.trim_start();
                hint.strip_prefix("Connected · ").unwrap_or(hint).trim()
            })
            .filter(|hint| !hint.is_empty())
            .map(str::to_owned),
        post_disconnect_hint: map
            .get("postDisconnectHint")
            .and_then(Value::as_str)
            .map(str::to_owned),
        reload_hint: manifest["reloadHint"].as_str().map(str::to_owned),
        reload_command: map
            .get("reloadCommand")
            .map(|v| {
                v.as_str()
                    .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
                    .map(str::to_owned)
                    .ok_or("Invalid reloadCommand")
            })
            .transpose()?,
        launcher_env_keys: Default::default(),
        caller_env: map
            .get("callerEnv")
            .map(|v| {
                v.as_array()
                    .ok_or("Invalid callerEnv")?
                    .iter()
                    .map(|item| {
                        item.as_str()
                            .filter(|name| env_identifier(name))
                            .map(str::to_owned)
                            .ok_or("Invalid callerEnv name")
                    })
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?
            .unwrap_or_default(),
        process_matchers: map
            .get("processMatchers")
            .map(|v| {
                v.as_array()
                    .ok_or_else(|| "Invalid processMatchers".to_owned())?
                    .iter()
                    .map(ProcessMatcher::parse)
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?
            .unwrap_or_default(),
        channel: ChannelCapabilities {
            badges_disabled: match map.get("supportsBadges") {
                None => false,
                Some(Value::Bool(supported)) => !supported,
                _ => return Err("Invalid supportsBadges: expected a boolean".into()),
            },
            hub_scoped,
            supports_outbound_only: manifest["supportsOutboundOnly"] == true,
            interactive_approvals: match map.get("interactiveApprovals") {
                None => false,
                Some(Value::Bool(supported)) => *supported,
                _ => return Err("Invalid interactiveApprovals: expected a boolean".into()),
            },
            pairing: manifest["pairing"].clone(),
            service_identity: manifest["serviceIdentity"].clone(),
            setup_guide,
            setup_guide_url: setup_guide_url.map(str::to_owned),
            inbound_mode_env: inbound_mode_env.map(str::to_owned),
            service_actions: ServiceActionLabels {
                save: manifest["serviceActions"]["save"]
                    .as_str()
                    .map(str::to_owned),
                change: manifest["serviceActions"]["change"]
                    .as_str()
                    .map(str::to_owned),
                clear: manifest["serviceActions"]["clear"]
                    .as_str()
                    .map(str::to_owned),
            },
        },
    })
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
    if !valid_plugin_command(&bundled.plugin_dir, &bundled.command[0]) {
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

pub(super) fn same_path(left: &Path, right: &Path) -> bool {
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

pub fn plugin_roots_for_executable(
    state_dir: &Path,
    executable: Option<&Path>,
) -> Vec<(PathBuf, bool)> {
    let mut roots = Vec::new();
    if let Ok(extra) = env::var("CITO_PLUGIN_PATH") {
        for part in extra.split(':').filter(|part| !part.trim().is_empty()) {
            if let Ok(path) = expand_home_dir(
                part.trim(),
                "CITO_PLUGIN_PATH",
                env::var("HOME").ok().as_deref(),
            ) {
                roots.push((path, false));
            }
        }
    }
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
        |p| valid_plugin_command(&p.plugin_dir, &p.command[0]),
    )
}

pub(super) fn load_plugins_from_roots(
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
                    if valid_plugin_command(&desc.plugin_dir, &desc.command[0]) {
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

pub(crate) fn validate_saved_profile(
    hubs: &serde_json::Map<String, Value>,
    map: &serde_json::Map<String, Value>,
) -> Result<(), String> {
    for hub in hubs.values() {
        let url = saved_hub_url(hub["url"].as_str().unwrap_or(""))?;
        HubTrust::from_config(hub.get("trust"), url == LOCAL_HUB_URL)?;
        if hub["authMode"] == "oidc" {
            crate::core::config::OidcSettings::new(hub)?;
        }
    }
    if let Some(host) = map.get("host_hub").or_else(|| map.get("hostHub")) {
        HubTrust::from_config(host.get("trust"), false)?;
    }
    super::config::validate_default_hub_refs(map)?;
    if env::var("CITO_USER").is_err()
        && map
            .get("user")
            .is_some_and(|u| !u.is_null() && !u.as_str().is_some_and(validate_user))
    {
        return Err("Invalid user in config.json".into());
    }
    Ok(())
}

pub fn load_native_config() -> Result<(NativeConfig, LoadedPlugins), String> {
    let config = load_native_config_only()?;
    let plugins = load_plugins(&config.state_dir);
    Ok((config, plugins))
}

/// Argument validation and read-only CLI requests must not retire files.
pub fn load_native_config_readonly() -> Result<(NativeConfig, LoadedPlugins), String> {
    let config = load_native_config_only()?;
    let plugins = load_plugins_readonly(&config.state_dir);
    Ok((config, plugins))
}

fn read_host_id(path: &Path) -> Result<Option<String>, String> {
    if path.is_symlink() {
        return Err("Host ID must not be a symlink".into());
    }
    crate::support::read_optional(path)?
        .map(|raw| {
            let id = raw.trim();
            crate::is_valid_transcript_uuid(id)
                .then(|| id.to_owned())
                .ok_or_else(|| "Invalid host-id UUID".into())
        })
        .transpose()
}

/// Called under daemon ownership; config inspection never provisions a host identity.
pub fn ensure_host_id(state_dir: &Path) -> Result<String, String> {
    use std::os::unix::fs::PermissionsExt;
    let path = state_dir.join("host-id");
    if let Some(id) = read_host_id(&path)? {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
        return Ok(id);
    }
    let id = random_uuid_v4();
    crate::support::atomic_write_target(&path, id.as_bytes(), Some(0o600), || Ok(()))?;
    Ok(id)
}

pub fn load_native_config_only() -> Result<NativeConfig, String> {
    for (k, v) in env::vars_os() {
        if let Some(key) = k.to_str().filter(|k| is_checked_cito_env_key(k)) {
            if v.to_str()
                .ok_or_else(|| format!("Invalid {key}"))?
                .trim()
                .is_empty()
            {
                return Err(format!("{key} must not be empty"));
            }
        }
    }
    parse_redirect_port(env::var("CITO_OIDC_REDIRECT_PORT").ok().as_deref())?;
    let mut user = match env::var("CITO_USER") {
        Ok(u) => {
            if !validate_user(&u) {
                return Err(
                    "CITO_USER must contain 1-64 letters, numbers, dots, underscores or hyphens"
                        .to_string(),
                );
            }
            u
        }
        Err(_) => env::var("USER").unwrap_or_else(|_| "user".to_string()),
    };
    let selected_hub = env::var("CITO_HUB").ok().filter(|h| !h.trim().is_empty());
    if selected_hub
        .as_deref()
        .is_some_and(|h| !validate_hub_name(h))
    {
        return Err("default_hub must be a valid hub name".into());
    }
    if let Ok(url) = env::var("CITO_HUB_URL").or_else(|_| env::var("CITO_NATS_URL")) {
        validate_nats_url(&url)?;
    }
    let auth_mode =
        canonical_auth_mode(&env::var("CITO_AUTH_MODE").unwrap_or_else(|_| "none".to_string()))?;
    if !matches!(auth_mode.as_str(), "none" | "token" | "oidc") {
        return Err("CITO_AUTH_MODE must be none, token, or oidc".to_string());
    }
    let token = env::var("CITO_HUB_TOKEN").ok();
    if auth_mode == "token" && token.as_deref().is_none_or(str::is_empty) {
        return Err("CITO_HUB_TOKEN is required in token mode".into());
    }
    if token.as_deref().is_some_and(|t| !valid_hub_token(t)) {
        return Err("Invalid CITO_HUB_TOKEN".into());
    }
    let issuer_env = env::var("CITO_OIDC_ISSUER").ok();
    let client_env = env::var("CITO_OIDC_CLIENT_ID").ok();
    if let Some(ref iss) = issuer_env {
        validate_oidc_url(iss, true)?;
    }
    if auth_mode == "oidc" && issuer_env.as_deref().unwrap_or("").trim().is_empty() {
        return Err("CITO_OIDC_ISSUER is required in oidc mode".to_string());
    }
    if (auth_mode == "oidc" || issuer_env.is_some())
        && client_env.as_deref().unwrap_or("").trim().is_empty()
    {
        return Err("CITO_OIDC_CLIENT_ID is required with an OIDC issuer".to_string());
    }
    if let Some(ref cid) = client_env {
        if !crate::core::primitives::valid_client_id(cid) {
            return Err("CITO_OIDC_CLIENT_ID must be a non-empty trimmed string".to_string());
        }
    }

    let (state_dir, config_path, home_dir) = resolve_state_and_config_paths()?;

    read_host_id(&state_dir.join("host-id"))?;
    let mut cfg_daemon_port = None;
    let mut default_hub = selected_hub.as_deref().unwrap_or("local").to_owned();

    let missing = || format!("Cannot load hub configuration: {}", config_path.display());
    let snapshot = crate::support::read_optional(&config_path).map_err(|_| missing())?;
    if let Some(raw) = snapshot {
        let Value::Object(mut map) = serde_json::from_str::<Value>(&raw)
            .map_err(|e| format!("Invalid JSON in {}: {e}", config_path.display()))?
        else {
            return Err(format!(
                "Cannot load hub configuration: {}",
                config_path.display()
            ));
        };
        let (configured_default, hubs_map, _) = try_normalize_existing_config(Some(&raw))?;
        validate_saved_profile(&hubs_map, &map)?;
        if selected_hub.is_none() {
            default_hub = configured_default;
        }
        if !hubs_map.contains_key(&default_hub) {
            return Err("Invalid defaultHub".into());
        }
        if env::var("CITO_USER").is_err() {
            if let Some(config_user) = map.get("user").and_then(Value::as_str) {
                user = config_user.to_string();
            }
        }
        cfg_daemon_port = map.remove("daemonPort");
        // Per-profile users were checked while normalizing this same snapshot.
        if !validate_user(&user) && hubs_map.values().any(|h| h["user"].is_null()) {
            return Err("Invalid user for hub".into());
        }
    } else if env::var_os("CITO_CONFIG_PATH").is_some() {
        return Err(missing());
    } else if !validate_user(&user) {
        return Err("Invalid user for hub local".into());
    }

    let daemon_port = crate::support::resolve_daemon_port(
        env::var("CITO_DAEMON_PORT").ok().as_deref(),
        cfg_daemon_port.as_ref(),
    )?;

    Ok(NativeConfig {
        state_dir,
        config_path,
        home_dir,
        daemon_port,
        user,
        default_hub,
    })
}

/// Build a subprocess without involving a shell. Relative executable paths belong to the plugin.
pub fn plugin_command(plugin: &PluginDescriptor) -> Result<Command, String> {
    let executable = plugin
        .command
        .first()
        .ok_or("PLUGIN_LOAD_ERROR: empty command")?;
    let relative = executable.starts_with("./") || executable.starts_with("../");
    let plugin_dir = &plugin.plugin_dir;
    let executable = if relative {
        plugin_dir.join(executable)
    } else if executable.starts_with('~') {
        expand_home_dir(
            executable,
            "plugin command",
            env::var("HOME").ok().as_deref(),
        )?
    } else {
        PathBuf::from(executable)
    };
    let mut command = Command::new(executable);
    command.args(&plugin.command[1..]).current_dir(plugin_dir);
    // Session identity belongs to each request, never to the daemon's launcher.
    // Filter names, not their values: even a blank inherited hint must be removed.
    for key in plugin.launcher_env_keys.iter().chain(&plugin.caller_env) {
        command.env_remove(key);
    }
    for (key, _) in env::vars_os() {
        let name = key.to_string_lossy();
        if name.ends_with("_SESSION_ID")
            || name.ends_with("_SESSION_FILE")
            || name.ends_with("_SESSION_PATH")
            || name.ends_with("_THREAD_ID")
            || name.ends_with("_CONVERSATION_ID")
            || name == "CITO_ENDPOINT_PID"
        {
            command.env_remove(key);
        }
    }
    Ok(command)
}

pub fn plugin_request(plugin: &PluginDescriptor, request: &Value) -> Result<Value, String> {
    plugin_request_with_progress(plugin, request, Duration::from_secs(10), |_| Ok(()))
}

/// Run caller-owned progress checks while polling the child. An error aborts and reaps
/// the plugin process group, allowing the receiver to fail closed on lease loss.
pub fn plugin_request_with_progress(
    plugin: &PluginDescriptor,
    request: &Value,
    timeout: Duration,
    mut progress: impl FnMut(Duration) -> Result<(), String>,
) -> Result<Value, String> {
    plugin_request_with_child(plugin, request, timeout, |elapsed, _| progress(elapsed))
}

pub(super) fn plugin_request_with_child(
    plugin: &PluginDescriptor,
    request: &Value,
    timeout: Duration,
    mut progress: impl FnMut(Duration, u32) -> Result<(), String>,
) -> Result<Value, String> {
    let mut execute = || -> Result<Value, String> {
        let mut request = request.clone();
        if request.is_object() && request.get("plugin_dir").is_none_or(Value::is_null) {
            let plugin_dir = if plugin.is_builtin {
                let state_dir = match request["state_dir"].as_str() {
                    Some(path) => PathBuf::from(path),
                    None => resolve_state_and_config_paths()?.0,
                };
                selected_plugin_dir(&state_dir, plugin)
            } else {
                plugin.plugin_dir.clone()
            };
            request["plugin_dir"] = json!(plugin_dir);
        }
        if request["op"] == "resolve_caller" {
            request["env"] = crate::support::caller_env_from(
                plugin.caller_env.iter().map(String::as_str),
                |key| request["env"][key].as_str().map(str::to_owned),
            );
        }
        let mut command = plugin_command(plugin)?;
        if let Some(env) = request["env"].as_object() {
            for (key, value) in env {
                if let Some(value) = value.as_str() {
                    command.env(key, value);
                }
            }
        }
        command
            .env("CITO_PLUGIN_GROUP_OWNER", std::process::id().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut input = serde_json::to_vec(&request).map_err(|e| e.to_string())?;
        input.push(b'\n');
        let output = crate::support::run_piped_command(
            command,
            Some(&input),
            timeout,
            [1_048_576, 65_536],
            Some(&mut progress),
        )?
        .ok_or("Plugin timed out")?;
        if !output.status.success() {
            return Err(format!(
                "Plugin exited {}: {}",
                output.status.code().unwrap_or(-1),
                crate::support::bounded_diagnostic(
                    &String::from_utf8_lossy(&output.stderr),
                    "Plugin process failed"
                )
            ));
        }
        let output = std::str::from_utf8(&output.stdout).map_err(|e| e.to_string())?;
        let mut lines = output.lines();
        let line = lines.next().ok_or("Plugin produced no response")?;
        if lines.any(|line| !line.trim().is_empty()) {
            return Err("Plugin produced more than one response line".into());
        }
        let response: Value =
            serde_json::from_str(line).map_err(|_| "Invalid plugin JSON".to_owned())?;
        if !response.is_object() {
            return Err("Plugin response must be a JSON object".into());
        }
        Ok(response)
    };
    execute().map_err(|e| format!("PLUGIN_EXEC_FAILED: {}: {e}", plugin.id))
}

pub fn peek_plugin_exit(pid: u32) -> Result<Option<(bool, i32)>, String> {
    // SAFETY: siginfo is writable, pid belongs to an unreaped Child, and WNOWAIT
    // observes completion without releasing its PID or process-group ownership.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    loop {
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result == 0 {
            break;
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error.to_string());
        }
    }
    if info.si_signo == 0 {
        return Ok(None);
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let status = unsafe { info.si_status() };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let status = info.si_status;
    Ok(Some((
        info.si_code == libc::CLD_EXITED && status == 0,
        status,
    )))
}

pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

#[cfg(test)]
pub fn read_http_response(stream: &mut impl Read) -> Result<HttpResponse, String> {
    daemon_response(crate::core::http_client::read_response(stream).map_err(|e| e.to_string())?)
}

fn daemon_response(
    response: crate::core::http_client::HttpResponse<impl std::io::Read>,
) -> Result<HttpResponse, String> {
    let status = response.status;
    let body = if status == 202 {
        String::new()
    } else {
        let bytes = response
            .read_body(RPC_BODY_LIMIT)
            .map_err(|e| e.to_string())?;
        String::from_utf8_lossy(&bytes).into_owned()
    };
    Ok(HttpResponse { status, body })
}

pub const LOOPBACK_AUTH_HEADER: &str = "x-cito-daemon-secret";
const LOOPBACK_SECRET_FILE: &str = "daemon.secret";

/// Publish a new generation after binding the listener under daemon.lock.
/// Clients never provision credentials and do not cache them across handover.
pub fn publish_loopback_secret(state_dir: &Path) -> Result<String, String> {
    let path = state_dir.join(LOOPBACK_SECRET_FILE);
    if path.is_symlink() {
        return Err("Daemon secret must not be a symlink".into());
    }
    let secret = try_random_hex(32)?;
    crate::support::atomic_write_with_mode(&path, secret.as_bytes(), Some(0o600))?;
    Ok(secret)
}

/// Absent only for pre-authentication daemon versions. Never follow a secret
/// symlink or send an unchecked file's contents as an HTTP header.
pub fn read_loopback_secret(state_dir: &Path) -> Result<Option<String>, String> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(state_dir.join(LOOPBACK_SECRET_FILE))
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Cannot open daemon secret: {e}")),
    };
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    // SAFETY: geteuid only reads process credentials.
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o7777 != 0o600
        || metadata.nlink() != 1
    {
        return Err("Unsafe daemon secret ownership or permissions".into());
    }
    let mut secret = String::new();
    file.take(65)
        .read_to_string(&mut secret)
        .map_err(|_| "Cannot read daemon secret")?;
    if secret.len() != 64 || !secret.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Invalid daemon secret".into());
    }
    Ok(Some(secret))
}

fn daemon_request(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&str>,
    deadline: HttpDeadline<'_>,
) -> Result<HttpResponse, String> {
    let url =
        url::Url::parse(&format!("http://127.0.0.1:{port}{path}")).map_err(|e| e.to_string())?;
    let mut headers = Vec::new();
    let secret;
    if body.is_some() {
        headers.extend([
            ("Content-Type", "application/json"),
            ("Accept", "application/json, text/event-stream"),
        ]);
        secret = read_loopback_secret(&state_dir_from_env()?)?;
        if let Some(value) = secret.as_deref() {
            headers.push((LOOPBACK_AUTH_HEADER, value));
        }
    }
    let response = http_request(
        &url,
        method,
        &headers,
        body.map(str::as_bytes),
        deadline,
        &HTTP_TLS,
    )
    .map_err(|e| e.to_string())?;
    let response = daemon_response(response)?;
    deadline.check().map_err(|e| e.to_string())?;
    Ok(response)
}

pub fn http_post_mcp(port: u16, body: &str, timeout: Duration) -> Result<HttpResponse, String> {
    http_post_json(port, "/mcp", body, timeout)
}

pub fn http_post_mcp_cancellable(
    port: u16,
    body: &str,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Result<HttpResponse, String> {
    daemon_request(
        port,
        "POST",
        "/mcp",
        Some(body),
        HttpDeadline {
            cancelled: Some(cancelled),
            ..HttpDeadline::uncancelled(Instant::now() + timeout)
        },
    )
}

pub fn http_post_json(
    port: u16,
    path: &str,
    body: &str,
    timeout: Duration,
) -> Result<HttpResponse, String> {
    daemon_request(
        port,
        "POST",
        path,
        Some(body),
        HttpDeadline::uncancelled(Instant::now() + timeout),
    )
}

#[derive(Debug)]
pub struct DaemonHealth {
    pub pid: i32,
    pub version: Option<String>,
}

const HEALTH_PROBE_TIMEOUT: Duration = Duration::from_millis(500);

pub fn probe_daemon_health(config: &NativeConfig) -> Option<DaemonHealth> {
    probe_daemon_health_until(config, Instant::now() + HEALTH_PROBE_TIMEOUT)
}

fn probe_daemon_health_until(config: &NativeConfig, deadline: Instant) -> Option<DaemonHealth> {
    let resp = daemon_request(
        config.daemon_port,
        "GET",
        "/health",
        None,
        HttpDeadline::uncancelled(deadline),
    )
    .ok()?;
    if resp.status != 200 {
        return None;
    }
    let val: Value = serde_json::from_str(&resp.body).ok()?;
    daemon_health_from_json(config, &val)
}

fn daemon_health_from_json(config: &NativeConfig, val: &Value) -> Option<DaemonHealth> {
    let obj = val.as_object()?;
    if obj.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        return None;
    }
    let state_dir = obj.get("stateDir").and_then(|v| v.as_str())?;
    if !same_path(Path::new(state_dir), &config.state_dir) {
        return None;
    }
    let pid = obj.get("pid").and_then(|v| v.as_i64())?;
    if pid <= 1 || pid > i32::MAX as i64 || pid == std::process::id() as i64 {
        return None;
    }
    let version = obj
        .get("version")
        .and_then(|v| v.as_str())
        .map(String::from);
    Some(DaemonHealth {
        pid: pid as i32,
        version,
    })
}

pub(super) const APP_BUNDLE_ID: &str = "one.tefx.cito";

// The bundle name is user-selected and survives an in-place exchange under staging.
pub(super) fn native_app_bundle(executable: &Path) -> Option<&Path> {
    executable.ancestors().nth(3).filter(|app| {
        app.extension().is_some_and(|ext| ext == "app")
            && executable.ends_with("Contents/Helpers/cito-native")
    })
}

/// A matching health response alone cannot authorize signaling an arbitrary PID.
pub fn verify_daemon_process(pid: i32) -> Result<(), String> {
    let invalid = "Cannot verify daemon process ownership and executable";
    if pid <= 1 || pid as u32 == std::process::id() {
        return Err(invalid.into());
    }
    let pid = pid as u32;
    let started = crate::support::process_start(pid).ok_or(invalid)?;
    // Detached daemons need not descend from the caller's discovery root.
    if !crate::support::same_user_process(pid) {
        return Err(invalid.into());
    }
    let executable = crate::support::process_executable_path(pid).ok_or(invalid)?;
    // Compare kernel paths on both sides: argv[0] and current_exe can retain aliases.
    // For another installation (including the displaced app), verify the signed
    // bundle identity and its nested helper seal. Local builds are ad-hoc signed.
    if crate::support::process_executable_path(std::process::id()).as_ref() != Some(&executable) {
        let app = native_app_bundle(&executable).ok_or(invalid)?;
        let verified = Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict", "-R"])
            .arg(format!("=identifier \"{APP_BUNDLE_ID}\""))
            .arg(app)
            .stderr(Stdio::null())
            .status();
        if !verified.is_ok_and(|status| status.success())
            || crate::support::process_executable_path(pid).as_ref() != Some(&executable)
        {
            return Err(invalid.into());
        }
    }
    let command = crate::support::process_command(pid)?;
    let mut args = command.split_terminator('\0');
    let launcher = args.next().map(Path::new).and_then(Path::file_name);
    let daemon = match args.next() {
        Some("daemon") => true,
        None => launcher.is_some_and(|name| name == "Cito"),
        _ => false,
    };
    if !daemon || crate::support::process_start(pid).as_ref() != Some(&started) {
        return Err(invalid.into());
    }
    Ok(())
}

pub fn stop_daemon(config: &NativeConfig, health: &DaemonHealth) -> Result<(), String> {
    let current = probe_daemon_health(config).ok_or("Daemon identity could not be revalidated")?;
    if current.pid != health.pid || current.version != health.version {
        return Err("Daemon identity changed before shutdown".to_string());
    }
    let exited = crate::support::child_exit_fd(health.pid as u32)?;
    verify_daemon_process(health.pid)?;
    // SAFETY: the profile, process generation, UID, executable and role were checked.
    if unsafe { libc::kill(health.pid, libc::SIGTERM) } != 0 {
        let e = std::io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::ESRCH) {
            return Err(format!("Cannot stop daemon: {e}"));
        }
    }
    let ready = crate::support::poll_until(
        &mut [libc::pollfd {
            fd: exited.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }],
        Some(Instant::now() + Duration::from_secs(5)),
    )?;
    if !ready {
        return Err("Daemon did not stop within 5000ms".into());
    }
    // Only the Child owner reaps. A health response does not convey waitpid ownership.
    Ok(())
}

pub fn daemon_version_satisfies(running: Option<&str>, required: &str) -> bool {
    running == Some(required)
        || running
            .and_then(parse_semver)
            .zip(parse_semver(required))
            .is_some_and(|(have, need)| have[0] == need[0] && have >= need)
}

pub(super) enum DaemonAdmission {
    Reuse,
    Start(Option<fs::File>),
}

/// A compatible daemon may serve during staging. Every destructive handover or
/// cold start instead holds startup admission through its spawn / owner acquisition.
pub(super) fn handover_stale_daemon(config: &NativeConfig) -> Result<DaemonAdmission, String> {
    admit_daemon(config, probe_daemon_health(config))
}

fn admit_daemon(
    config: &NativeConfig,
    existing: Option<DaemonHealth>,
) -> Result<DaemonAdmission, String> {
    if existing
        .as_ref()
        .is_some_and(|h| daemon_version_satisfies(h.version.as_deref(), CITO_VERSION))
    {
        return Ok(DaemonAdmission::Reuse);
    }
    let gate = crate::core::update_work::admit_start(&config.state_dir, CITO_VERSION)?;
    if let Some(existing) = existing {
        if let Err(error) = stop_daemon(config, &existing) {
            // A peer can complete the handover between either health probe and SIGTERM.
            // Never signal a replacement. An empty endpoint follows the cold-start path;
            // the daemon owner lock still arbitrates who gets to start.
            return match probe_daemon_health(config) {
                Some(h) if daemon_version_satisfies(h.version.as_deref(), CITO_VERSION) => {
                    Ok(DaemonAdmission::Reuse)
                }
                Some(h) if h.pid == existing.pid && h.version == existing.version => Err(error),
                _ => Ok(DaemonAdmission::Start(gate)),
            };
        }
    }
    Ok(DaemonAdmission::Start(gate))
}

/// A long-lived child must not inherit pipes or locks from concurrent workers.
/// Set CLOEXEC after fork so even descriptors opened during spawn are covered,
/// without closing Rust's exec-error pipe before exec.
pub(super) fn stdio_only_command(program: &Path) -> std::io::Result<Command> {
    let mut cmd = Command::new(program);
    // SAFETY: getdtablesize takes no arguments; only async-signal-safe fcntl runs after fork.
    let limit = unsafe { libc::getdtablesize() };
    if limit < 0 {
        return Err(std::io::Error::last_os_error());
    }
    unsafe {
        cmd.pre_exec(move || {
            for fd in 3..limit {
                if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) == -1 {
                    let error = std::io::Error::last_os_error();
                    if error.raw_os_error() != Some(libc::EBADF) {
                        return Err(error);
                    }
                }
            }
            Ok(())
        });
    }
    Ok(cmd)
}

pub fn ensure_daemon(config: &NativeConfig) -> Result<(), String> {
    let mut retry = crate::support::RetryBackoff::default();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut child: Option<std::process::Child> = None;
    let result = (|| {
        while Instant::now() < deadline {
            let probe = probe_daemon_health_until(
                config,
                deadline.min(Instant::now() + HEALTH_PROBE_TIMEOUT),
            );
            if let Some(running) = child.as_mut() {
                if running.try_wait().map_err(|e| e.to_string())?.is_some() {
                    child = None;
                }
            }
            if child.is_none() {
                // An owner can be starting, shutting down, or doing offline maintenance.
                // Wait for health or lock release instead of repeatedly spawning losers.
                let DaemonAdmission::Start(gate) = admit_daemon(config, probe)? else {
                    return Ok(());
                };
                if let Some(owner) = crate::support::FileLock::try_acquire_exclusive(
                    &config.state_dir.join("daemon.lock"),
                )? {
                    drop(owner);
                    child = Some(spawn_daemon(config)?);
                }
                drop(gate);
            } else if probe
                .is_some_and(|h| daemon_version_satisfies(h.version.as_deref(), CITO_VERSION))
            {
                return Ok(());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            std::thread::sleep(
                retry.failed().min(
                    (remaining / 2)
                        .max(Duration::from_millis(10))
                        .min(remaining),
                ),
            );
        }
        Err(format!(
            "Daemon did not become healthy on 127.0.0.1:{} for {} within 5000ms",
            config.daemon_port,
            config.state_dir.display()
        ))
    })();
    if let Some(mut child) = child {
        if result.is_ok() {
            // Reserve the waiter before transferring responsibility for the live child.
            let (handoff, receiver) = std::sync::mpsc::channel::<std::process::Child>();
            if std::thread::Builder::new()
                .name("daemon-reaper".into())
                .spawn(move || {
                    if let Ok(mut child) = receiver.recv() {
                        let _ = child.wait();
                    }
                })
                .is_ok()
            {
                match handoff.send(child) {
                    Ok(()) => return Ok(()),
                    Err(e) => child = e.0,
                }
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        result?;
        return Err("Daemon waiter is unavailable".into());
    }
    result
}

fn spawn_daemon(config: &NativeConfig) -> Result<std::process::Child, String> {
    // CLI startup and version handover work independently of any login manager.
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = stdio_only_command(&stable_path(&exe)).map_err(|e| e.to_string())?;
    cmd.arg("daemon")
        .env("CITO_STATE_DIR", &config.state_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn()
        .map_err(|e| format!("Failed to spawn daemon: {e}"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn daemon_compatibility_is_monotonic_within_a_major_release() {
        use super::daemon_version_satisfies;
        assert!(daemon_version_satisfies(Some("development"), "development"));
        for running in [
            "1.9.10",
            "1.10.0",
            "1.9.11-rc.1+build.01",
            "1.99999999999999999999.0",
        ] {
            assert!(
                daemon_version_satisfies(Some(running), "1.9.10"),
                "{running}"
            );
        }
        for running in [
            "0.99.0",
            "2.0.0",
            "1.9.9",
            "1.010.0",
            "1.10",
            "1.10.0.0",
            "1.10.0-beta..1",
            "1.10.0-01",
            "1.10.0+",
            "1.10.0+@",
        ] {
            assert!(
                !daemon_version_satisfies(Some(running), "1.9.10"),
                "{running}"
            );
        }
        assert!(!daemon_version_satisfies(None, "1.0.0"));
    }

    #[test]
    fn hub_endpoint_identity_elides_trailing_but_not_internal_slashes() {
        for (spelling, canonical_path) in [
            ("/team", "/team"),
            ("/team/", "/team"),
            ("/team//", "/team"),
            ("/team/.", "/team"),
            ("/team//.", "/team//."),
            ("/team//./", "/team//."),
            ("/team//%2e", "/team//."),
            ("/team//sub/..", "/team//."),
            ("/team///", "/team"),
            ("/team-a", "/team-a"),
            ("/team-b", "/team-b"),
            ("/team//archive/", "/team//archive"),
        ] {
            let raw = format!("https://GW.example.com:443{spelling}");
            let canonical = format!("https://gw.example.com{canonical_path}");
            assert_eq!(validate_nats_url(&raw), Ok(raw.clone()));
            assert_eq!(canonical_hub_endpoint(&raw), Ok(canonical.clone()));
            assert_eq!(canonical_hub_endpoint(&canonical), Ok(canonical.clone()));
            for path in ["/v1/rpc", "/v1/events", "/health", "/.well-known/cito-hub"] {
                let released =
                    url::Url::parse(&format!("{}{path}", raw.trim_end_matches('/'))).unwrap();
                assert_eq!(hub_endpoint_url(&raw, path).unwrap(), released);
                assert_eq!(hub_endpoint_url(&canonical, path).unwrap(), released);
            }
        }
        // The URL parser strips a terminal C0 control from a standalone base,
        // but not from the port once a request path has been appended.
        let legacy = "http://127.0.0.1:4291\u{1f}";
        assert_eq!(saved_hub_url(legacy), Ok(legacy));
        assert!(validate_nats_url(legacy)
            .unwrap_err()
            .starts_with(crate::core::primitives::UNRESOLVED_HUB_URL_ERROR));
        for local in ["local", "local://"] {
            assert_eq!(canonical_hub_endpoint(local).as_deref(), Ok("local://"));
            assert!(hub_endpoint_url(local, "/health").is_err());
        }
    }

    #[test]
    fn url_override_binds_trust_to_the_selected_destination() {
        const TEST: &str =
            "core::plugins::tests::url_override_binds_trust_to_the_selected_destination";
        if env::var_os("TEST_OVERRIDE_WORKER").is_none() {
            for (key, url) in [
                ("CITO_HUB_URL", "http://GW.example.com:80/a/"),
                ("CITO_NATS_URL", "http://gw.example.com/b"),
                ("CITO_HUB_URL", "local://"),
            ] {
                let result = Command::new(env::current_exe().unwrap())
                    .args(["--exact", TEST])
                    .env_remove("CITO_HUB_URL")
                    .env_remove("CITO_NATS_URL")
                    .env(key, url)
                    .env("TEST_OVERRIDE_WORKER", url)
                    .output()
                    .unwrap();
                assert!(
                    result.status.success(),
                    "{}",
                    String::from_utf8_lossy(&result.stdout)
                );
            }
            return;
        }
        let url = env::var("TEST_OVERRIDE_WORKER").unwrap();
        let mut hub = json!({"url":"http://gw.example.com/a", "trust":"trusted", "authMode":"token", "token":"saved"});
        let before = hub.clone();
        apply_hub_url_override("work", "personal", &mut hub).unwrap();
        assert_eq!(hub, before);
        apply_hub_url_override("work", "work", &mut hub).unwrap();
        assert_eq!(hub["url"], validate_nats_url(&url).unwrap());
        let same = url.ends_with("/a/");
        assert_eq!(hub.get("token"), same.then_some(&before["token"]));
        let mut oidc = json!({"natsUrl":"http://gw.example.com/a", "authMode":"oidc","issuer":"https://id.example.com","clientId":"client","defaultSessionScope":"workspace","autoListen":true});
        apply_hub_url_override("work", "work", &mut oidc).unwrap();
        assert_eq!(oidc["authMode"], "oidc");
        assert_eq!(oidc["autoListen"], same);
        assert_eq!(
            crate::core::config::default_session_scope(&oidc),
            (url != "local://").then_some(if same { "workspace" } else { "self" })
        );
        assert_eq!(crate::core::config::OidcSettings::new(&oidc).is_ok(), same);
        assert_eq!(
            hub["trust"],
            if url.ends_with("/b") {
                "untrusted"
            } else {
                "trusted"
            }
        );
    }

    #[test]
    fn setup_hint_keeps_only_detail_text() {
        let mut manifest = json!({"id":"sample","displayName":"Sample","command":["sample"]});
        for (hint, expected) in [
            (Value::Null, None),
            (json!(42), None),
            (json!(""), None),
            (json!(" \t "), None),
            (json!("Connected ·  \t"), None),
            (json!("Ready to listen"), Some("Ready to listen")),
            (
                json!("  Connected ·   Ready to listen  "),
                Some("Ready to listen"),
            ),
            (
                json!("Status: Connected · Ready"),
                Some("Status: Connected · Ready"),
            ),
        ] {
            manifest["postSetupHint"] = hint;
            for builtin in [false, true] {
                let plugin = parse_manifest(Path::new("sample"), builtin, &manifest).unwrap();
                assert_eq!(plugin.post_setup_hint.as_deref(), expected, "{manifest}");
            }
        }
    }

    #[test]
    fn optional_manifest_metadata_and_class_admission() {
        let mut manifest = json!({"id":"sample", "displayName":"Sample", "command":["sample"]});
        let parse = |v: &Value| parse_manifest(Path::new("sample"), false, v);
        let plain = parse(&manifest).unwrap();
        assert_eq!(
            (plain.kind.as_str(), plain.tier.as_str()),
            ("agent-harness", "stable")
        );
        assert!(
            plain.reload_command.is_none()
                && plain.caller_env.is_empty()
                && plain.process_matchers.is_empty()
        );
        for (key, invalid) in [
            ("kind", json!(9)),
            ("tier", Value::Null),
            ("kind", json!("unsupported")),
            ("tier", json!("unsupported")),
            ("command", json!(["sample", "bad\0arg"])),
            ("callerEnv", json!("HINT")),
            ("callerEnv", json!(["HINT=value"])),
            ("reloadCommand", json!(42)),
            ("processMatchers", json!([{}])),
        ] {
            let mut bad = manifest.clone();
            bad[key] = invalid;
            assert!(parse(&bad).is_err(), "{bad}");
        }
        manifest["reloadCommand"] = json!("/refresh");
        manifest["callerEnv"] = json!(["SAMPLE_HINT"]);
        manifest["processMatchers"] = json!([{"scriptName":"cli.js","pathContains":"/sample/"},{"pathSuffix":"/Sample.app/Contents/MacOS/Sample"}]);
        let loaded = LoadedPlugins {
            plugins: vec![parse(&manifest).unwrap()],
            rejected_ids: Default::default(),
        };
        assert_eq!(
            loaded.plugins[0].reload_command.as_deref(),
            Some("/refresh")
        );
        assert_eq!(
            loaded.caller_env_keys().collect::<Vec<_>>(),
            ["SAMPLE_HINT"]
        );
        assert_eq!(
            loaded.filter_caller_env(&json!({"SAMPLE_HINT":" kept ","OTHER":"untrusted"})),
            json!({"SAMPLE_HINT":" kept "})
        );
        let entries: Vec<_> = loaded.process_matchers().collect();
        assert_eq!(entries[0].0, "sample");
        assert_eq!(
            entries[0].1.entry,
            EntryPredicate::ScriptName("cli.js".into())
        );
        assert_eq!(entries[0].1.path_contains.as_deref(), Some("/sample/"));
        assert_eq!(
            entries[1].1.entry,
            EntryPredicate::PathSuffix("/Sample.app/Contents/MacOS/Sample".into())
        );
    }

    #[test]
    fn versioned_native_program_matcher_excludes_scripts_and_nested_tools() {
        let manifest =
            serde_json::from_str(include_str!("../../../../plugins/claude/plugin.json")).unwrap();
        let plugin = parse_manifest(Path::new("claude"), true, &manifest).unwrap();
        let plugins = LoadedPlugins {
            plugins: vec![plugin],
            rejected_ids: Default::default(),
        };
        let binary = "/Users/alice/.local/share/claude/versions/2.1.358";
        let (owner, matcher) = crate::support::process_match_in(&plugins, binary).unwrap();
        assert_eq!(owner, "claude");
        assert_eq!(
            matcher.entry,
            EntryPredicate::ProgramDirSuffix("/claude/versions".into())
        );
        for command in [format!("{binary}/sub/tool"), format!("node {binary}")] {
            assert!(
                crate::support::process_match_in(&plugins, &command).is_none(),
                "{command}"
            );
        }
        for invalid in ["", " ", "/versions\n"] {
            assert!(ProcessMatcher::parse(&json!({"programDirSuffix":invalid})).is_err());
        }
    }

    #[test]
    fn channel_keys_do_not_alias_secrets_pairing_metadata_or_environment() {
        let parse = |fields: Value| {
            parse_manifest(
                Path::new("sample"),
                false,
                &json!({
                    "id":"sample", "displayName":"Sample", "command":["sample"], "kind":"human-channel", "fields":fields
                }),
            )
        };
        let secret = json!({"scope":"hub","key":"apiKey","type":"secret"});
        for collision in [
            json!({"scope":"user","key":"apiKey"}),
            json!({"scope":"hub","key":"apiKey"}),
            json!({"scope":"hub","key":"api_key"}),
            json!({"scope":"hub","key":"apikey"}),
            json!({"scope":"user","key":"_paired"}),
            json!({"scope":"user","key":"_external_user_id"}),
            json!({"key":"   "}),
            json!({}),
        ] {
            assert!(parse(json!([secret, collision])).is_err(), "{collision}");
        }
        assert!(parse(json!([secret,{"scope":"user","key":"destination"}])).is_ok());
    }

    #[test]
    fn manifest_identity_references_must_name_fields_in_their_own_scope() {
        let manifest = json!({
            "id":"sample", "displayName":"Sample", "kind":"human-channel", "command":["sample"],
            "fields":[{"scope":"user","key":"destination"},{"scope":"hub","key":"credential"}],
            "pairing":{"privateIdentityField":"destination"},
            "serviceIdentity":{"field":"credential"}
        });
        let parse = |value: &Value| parse_manifest(Path::new("sample"), false, value);
        assert!(parse(&manifest).is_ok());
        for (section, key, wrong_scope) in [
            ("pairing", "privateIdentityField", "credential"),
            ("serviceIdentity", "field", "destination"),
        ] {
            for bad in [
                json!(wrong_scope),
                json!("missing"),
                json!(""),
                json!(42),
                Value::Null,
            ] {
                let mut invalid = manifest.clone();
                invalid[section][key] = bad;
                assert!(parse(&invalid)
                    .unwrap_err()
                    .contains(&format!("{section}.{key}")));
            }
        }
    }

    #[test]
    fn manifest_channel_env_and_scope_share_strict_admission() {
        let manifest = json!({
            "id":"sample", "displayName":"Sample", "kind":"human-channel", "command":["sample"]
        });
        let parse = |value: &Value| parse_manifest(Path::new("sample"), false, value);
        assert!(parse(&manifest).unwrap().channel.hub_scoped);
        for (field, valid, invalid) in [
            (
                "channelEnv",
                json!("_CHANNEL_1"),
                vec![
                    json!(""),
                    json!("1CHANNEL"),
                    json!("CHANNEL=1"),
                    json!(" CHANNEL"),
                    json!(42),
                    Value::Null,
                ],
            ),
            (
                "scope",
                json!("user"),
                vec![json!("system"), json!(42), Value::Null],
            ),
        ] {
            let mut candidate = manifest.clone();
            candidate[field] = valid;
            let admitted = parse(&candidate).unwrap();
            if field == "scope" {
                assert!(!admitted.channel.hub_scoped);
            } else {
                assert_eq!(admitted.channel_env.as_deref(), Some("_CHANNEL_1"));
            }
            for bad in invalid {
                candidate[field] = bad;
                assert!(parse(&candidate).unwrap_err().contains(field));
            }
        }
    }

    #[test]
    fn non_unicode_profile_paths_never_fall_back_to_defaults() {
        use std::os::unix::ffi::OsStrExt;
        if let Ok(key) = env::var("TEST_PATH_KEY") {
            assert!(load_native_config_only().unwrap_err().contains(&key));
            assert!(crate::support::admit_plugin_request(&json!({}))
                .unwrap_err()
                .contains(&key));
            return;
        }
        for key in [
            "CITO_STATE_DIR",
            "CITO_CONFIG_PATH",
            "CITO_SAMPLE_HOME",
            "CITO_SAMPLE_BIN",
            "CITO_PLUGIN_DIR",
        ] {
            let output = Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    "core::plugins::tests::non_unicode_profile_paths_never_fall_back_to_defaults",
                ])
                .env_clear()
                .env("HOME", env::temp_dir())
                .env("TEST_PATH_KEY", key)
                .env(key, std::ffi::OsStr::from_bytes(b"invalid\xff"))
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{key}: {}",
                String::from_utf8_lossy(&output.stdout)
            );
        }
    }

    #[test]
    fn builtin_cli_flags_cannot_be_claimed_by_plugin_manifests() {
        for id in [
            "hub",
            "team",
            "scope",
            "tag",
            "title",
            "all",
            "json",
            "harness",
            "session",
            "help",
            "version",
            "setup",
            "to",
            "message",
            "reply-to",
            "reply-to-encoded",
            "in-reply-to",
            "idempotency-key",
            "wake",
            "user",
            "host",
            "repo",
            "query",
            "limit",
            "unread",
            "peek",
            "no-ack",
            "ack-all",
            "ack",
            "ack-encoded",
            "ack-on-delivery",
            "keep-unread",
            "about",
            "fixture",
        ] {
            let manifest = serde_json::json!({"id":id,"kind":"agent","displayName":"Fixture","cliFlag":true,"command":["fixture"]});
            let plugin = super::parse_manifest(std::path::Path::new(id), false, &manifest).unwrap();
            assert_eq!(plugin.cli_flag, id == "fixture", "{id}");
        }
    }
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn oidc_urls_preserve_queries_and_issuer_identity() {
        for issuer in [
            "https://identity",
            "https://[::1]/tenant",
            "https://id.example.com/tenant@team/",
            "http://127.0.0.1:8400",
        ] {
            assert!(validate_oidc_url(issuer, true).is_ok());
            let raw = json!({"hubs":{"work":{"url":"https://hub.example.com","authMode":"oidc","issuer":issuer,"clientId":"example"}}}).to_string();
            let (_, hubs, _) = try_normalize_existing_config(Some(&raw)).unwrap();
            assert_eq!(hubs["work"]["issuer"], issuer);
        }
        for endpoint in [
            "https://id.example.com/authorize?tenant=work&prompt=login",
            "https://identity/keys?version=2",
        ] {
            assert!(validate_oidc_url(endpoint, false).is_ok());
            assert!(validate_oidc_url(endpoint, true).is_err());
        }
        for issuer in ["https://identity/tenant|user", "http://127.0.0.1/path|user"] {
            assert!(validate_oidc_url(issuer, false).is_ok());
            assert!(validate_oidc_url(issuer, true).is_err());
        }
        for bad in [
            "https://alice@id.example.com",
            "https://id.example.com/#keys",
            "http://id.example.com",
            "http://localhost:9000",
            "http://127.0.0.2:9000",
        ] {
            assert!(validate_oidc_url(bad, false).is_err());
            assert!(validate_oidc_url(bad, true).is_err());
        }
    }

    fn fixture(script: &str) -> (PathBuf, PluginDescriptor) {
        let root = PathBuf::from(env::var("HOME").expect("isolated HOME"))
            .join(format!("cito-plugin-test-{}", random_hex(8)));
        let dir = root.join("sample");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("plugin.json"), r#"{"id":"sample","displayName":"Sample","kind":"agent-harness","command":["./run.sh"]}"#).unwrap();
        fs::write(dir.join("run.sh"), format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        let descriptor = parse_manifest_dir(&dir, false).unwrap();
        (root, descriptor)
    }

    #[test]
    fn plugin_command_scrubs_inherited_conversation_id() {
        const KEY: &str = "CITO_FIXTURE_CONVERSATION_ID";
        if env::var_os(KEY).is_some() {
            let (root, mut plugin) = fixture(
                r#"printf '%s|%s|%s' "${CITO_FIXTURE_CONVERSATION_ID-unset}" "${SAMPLE_HINT-unset}" "$CITO_FIXTURE_VALUE""#,
            );
            plugin.caller_env.push("SAMPLE_HINT".into());
            let output = plugin_command(&plugin).unwrap().output();
            fs::remove_dir_all(root).unwrap();
            let output = output.unwrap();
            assert!(output.status.success());
            assert_eq!(output.stdout, b"unset|unset|preserved");
            return;
        }
        let output = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "core::plugins::tests::plugin_command_scrubs_inherited_conversation_id",
            ])
            .env(KEY, "inherited")
            .env("SAMPLE_HINT", "request-only")
            .env("CITO_FIXTURE_VALUE", "preserved")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }

    #[cfg(debug_assertions)]
    #[test]
    fn aliased_debug_executable_uses_checkout_resources() {
        let (root, _) = fixture("/bin/cat");
        let alias = root.join("launcher");
        std::os::unix::fs::symlink(env::current_exe().unwrap(), &alias).unwrap();
        assert_eq!(package_root_for(Some(&alias)), Path::new(DEV_CHECKOUT_ROOT));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cellar_executable_uses_the_stable_distribution_path() {
        let root = env::temp_dir().join(format!("cito-cellar-{}", random_hex(8)));
        let keg = root.join("Cellar/cito/1.0.0");
        let stable = root.join("opt/cito");
        fs::create_dir_all(keg.join("share/cito/plugins/sample")).unwrap();
        fs::create_dir_all(stable.parent().unwrap()).unwrap();
        let launcher = keg.join("bin/cito");
        fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        fs::write(&launcher, "#!/bin/sh\nexit 0\n").unwrap();
        assert_eq!(stable_path(&launcher), launcher);
        std::os::unix::fs::symlink(&keg, &stable).unwrap();
        assert_eq!(stable_path(&launcher), stable.join("bin/cito"));
        let relative = "share/cito/plugins/sample";
        fs::write(
            keg.join(relative).join("plugin.json"),
            r#"{"id":"sample","displayName":"Sample","command":["sample"]}"#,
        )
        .unwrap();
        let roots = plugin_roots_for_executable(&root.join("state"), Some(&keg.join("bin/cito")));
        let loaded = load_plugins_from_roots(&roots, None, false, |_| true);
        assert_eq!(
            loaded.find_by_id("sample").unwrap().plugin_dir,
            stable.join(relative)
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn external_priority_and_removal_preserve_builtin_fallback() {
        let root = env::temp_dir().join(format!("cito-plugin-priority-{}", random_hex(8)));
        let external: Vec<_> = ["first", "second", "user"]
            .iter()
            .map(|name| root.join(name))
            .collect();
        let builtin = root.join("bundled");
        let roots: Vec<_> = std::iter::once((builtin.clone(), true))
            .chain(external.iter().cloned().map(|root| (root, false)))
            .collect();
        for kind in ["agent-harness", "human-channel"] {
            for (dir, _) in &roots {
                let plugin = dir.join("sample");
                fs::create_dir_all(&plugin).unwrap();
                let name = dir.file_name().unwrap().to_str().unwrap();
                fs::write(
                    plugin.join("plugin.json"),
                    json!({"id":"sample","kind":kind,"tier":"stable",
                "displayName":name,"command":[format!("./{name}.sh")]})
                    .to_string(),
                )
                .unwrap();
            }
            let run = builtin.join("sample/bundled.sh");
            fs::write(&run, "#!/bin/sh\nexit 0\n").unwrap();
            fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
            let selected = load_plugins_from_roots(&roots, None, false, |_| true);
            assert!(selected.find_by_id("sample").unwrap().is_builtin);
            assert!(external[0].join("sample/plugin.json").is_file());
            fs::remove_file(run).unwrap();
            for (index, name) in ["first", "second", "user", "bundled"]
                .into_iter()
                .enumerate()
            {
                let loaded = load_plugins_from_roots(&roots, None, false, |_| true);
                assert_eq!(loaded.plugins.len(), 1);
                let plugin = loaded.find_by_id("sample").unwrap();
                assert_eq!(plugin.display_name, name);
                assert_eq!(plugin.kind, kind);
                assert_eq!(plugin.command, [format!("./{name}.sh")]);
                assert_eq!(plugin.is_builtin, index == 3);
                assert!(loaded.rejected_ids.is_empty());
                if index < 3 {
                    fs::remove_dir_all(external[index].join("sample")).unwrap();
                }
            }
            // Invalid high-priority copies do not reject a valid lower-priority descriptor.
            let invalid = external[0].join("sample");
            fs::create_dir_all(&invalid).unwrap();
            fs::write(invalid.join("plugin.json"), "{").unwrap();
            let loaded = load_plugins_from_roots(&roots, None, false, |_| true);
            assert!(loaded.find_by_id("sample").unwrap().is_builtin);
            assert!(!loaded.rejected_ids.contains("sample"));
            fs::remove_dir_all(builtin.join("sample")).unwrap();
            assert!(load_plugins_from_roots(&roots, None, false, |_| true)
                .rejected_ids
                .contains("sample"));
            fs::remove_dir_all(&root).unwrap();
        }
    }

    #[test]
    fn hub_launch_uses_the_admitted_generation_and_its_argv() {
        let (root, _) = fixture("exit 1");
        let package = root.join("package");
        let dir = package.join("sample");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("plugin.json"), json!({"id":"sample","displayName":"Sample","kind":"human-channel","command":["/bin/echo", "selected channel"]}).to_string()).unwrap();
        let channels =
            crate::core::hub_plugins::discover(&[(root.clone(), true), (package, true)], None)
                .unwrap();
        assert_eq!(channels.len(), 1);
        let output = plugin_command(&channels[0]).unwrap().output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"selected channel\n");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn upgrades_remove_only_unmodified_builtin_manifests() {
        let state = env::temp_dir().join(format!("cito-plugin-upgrade-{}", random_hex(8)));
        let root = state.join("plugins");
        let bundled = load_plugins_readonly(&state);
        let descriptor = bundled
            .agent_plugins()
            .into_iter()
            .find(|p| p.is_builtin)
            .unwrap();
        let id = &descriptor.id;
        let dir = root.join(id);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("plugin.json");
        let mut legacy = super::read_manifest(&descriptor.plugin_dir).unwrap();
        legacy["version"] = json!("0.0.0");
        let mut extended_command = descriptor.command.clone();
        extended_command.push("custom".into());
        for (field, value) in [
            ("command", json!(["./bin/cito-custom"])),
            ("command", json!(extended_command)),
            ("postSetupHint", json!("Custom hint")),
            ("extra", json!(true)),
        ] {
            let mut custom = legacy.clone();
            custom[field] = value;
            fs::write(&path, custom.to_string()).unwrap();
            let executable = dir.join(custom["command"][0].as_str().unwrap());
            fs::create_dir_all(executable.parent().unwrap()).unwrap();
            fs::write(&executable, "#!/bin/sh\nexit 0\n").unwrap();
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
            let loaded = load_plugins(&state);
            let plugin = loaded.find_by_id(id).unwrap();
            assert!(!plugin.is_builtin);
            assert_eq!(plugin.plugin_dir, dir);
            assert_eq!(fs::read_to_string(&path).unwrap(), custom.to_string());
            fs::remove_file(executable).unwrap();
        }
        fs::write(&path, legacy.to_string()).unwrap();
        let command = dir.join(&descriptor.command[0]);
        fs::create_dir_all(command.parent().unwrap()).unwrap();
        fs::write(&command, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&command, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!load_plugins(&state).find_by_id(id).unwrap().is_builtin);
        assert!(command.is_file());
        fs::remove_file(&command).unwrap();
        if command.parent() != Some(&dir) {
            fs::remove_dir(command.parent().unwrap()).unwrap();
        }
        assert!(
            load_plugins_readonly(&state)
                .find_by_id(id)
                .unwrap()
                .is_builtin
        );
        assert!(path.is_file());
        assert!(load_plugins(&state).find_by_id(id).unwrap().is_builtin);
        assert!(!dir.exists());
        fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn internal_companion_ignores_external_directory_and_manifest_ids() {
        let root = env::temp_dir().join(format!("cito-companion-priority-{}", random_hex(8)));
        let external = root.join("external");
        let builtin = root.join("bundled");
        for (dir, id, display) in [
            (external.join("human"), "human", "External companion"),
            (external.join("alias"), "human", "Aliased companion"),
            (builtin.join("human"), "human", "Bundled companion"),
        ] {
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("plugin.json"),
                json!({"id":id,"kind":"human",
                "displayName":display,"command":["./run.sh"]})
                .to_string(),
            )
            .unwrap();
        }
        let loaded = load_plugins_from_roots(
            &[(external.clone(), false), (builtin, true)],
            None,
            false,
            |_| true,
        );
        assert!(loaded.find_by_id("human").is_none());
        assert!(external.join("human/plugin.json").is_file());
        let state = root.join("state");
        for path in [
            state.join("plugins/human"),
            state.join("runtime/plugins/human"),
        ] {
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("orphan"), "no manifest").unwrap();
        }
        cleanup_retired_companion(&state).unwrap();
        assert!(!state.join("plugins/human").exists());
        assert!(!state.join("runtime/plugins/human").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn documented_subprocess_manifests_load() {
        let html = include_str!("../../../../site/docs/plugins.html");
        let examples: Vec<_> = html
            .split("<code data-plugin-manifest>")
            .skip(1)
            .map(|part| {
                serde_json::from_str::<Value>(part.split("</code>").next().unwrap()).unwrap()
            })
            .collect();
        assert_eq!(examples.len(), 2);
        let root = env::temp_dir().join(format!("cito-doc-manifests-{}", random_hex(8)));
        for (example, (id, kind)) in examples.iter().zip([
            ("sample-agent", "agent-harness"),
            ("sample-chat", "human-channel"),
        ]) {
            let dir = root.join(id);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("plugin.json"), example.to_string()).unwrap();
            let descriptor = parse_manifest_dir(&dir, false).unwrap();
            assert_eq!(descriptor.id, id);
            assert_eq!(descriptor.kind, kind);
            assert_eq!(descriptor.tier, "experimental");
            assert_eq!(descriptor.plugin_dir, dir);
            assert_eq!(descriptor.command, vec![format!("./bin/cito-plugin-{id}")]);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn profile_files_reject_fifos_and_host_identity_is_stable() {
        let root = env::temp_dir().join(random_uuid_v4());
        let id = ensure_host_id(&root).unwrap();
        assert_eq!(ensure_host_id(&root).unwrap(), id);
        assert_eq!(
            fs::metadata(root.join("host-id"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        for name in ["plugin.json", "config.json"] {
            assert!(Command::new("/usr/bin/mkfifo")
                .arg(root.join(name))
                .status()
                .unwrap()
                .success());
        }
        assert!(read_manifest(&root).is_err());
        assert!(read_config_text(&root.join("config.json")).is_err());
        assert!(super::super::config::ConfigSnapshot::read(&root.join("config.json")).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn incomplete_descriptors_cannot_claim_cli_flags_or_launcher_environment() {
        let (root, _) = fixture("/bin/cat");
        let broken = root.join("plugins/unfinished");
        fs::create_dir_all(&broken).unwrap();
        fs::write(broken.join("plugin.json"),json!({"id":"unfinished","displayName":"Incomplete","cliFlag":true,"callerEnv":["HOME"],"command":["./absent"]}).to_string()).unwrap();
        let registry = load_plugins_readonly(&root);
        assert!(registry.find_by_id("unfinished").is_none());
        assert!(!registry.caller_env_keys().any(|key| key == "HOME"));
        assert!(registry
            .plugins
            .iter()
            .all(|p| p.launcher_env_keys.iter().all(|k| k != "HOME")));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn caller_hints_are_partitioned_at_the_plugin_request_boundary() {
        let (root, mut plugin) = fixture("/bin/cat");
        plugin.caller_env.push("SAMPLE_HINT".into());
        let request =
            json!({"op":"resolve_caller","env":{"SAMPLE_HINT":"kept","OTHER_HINT":"other"}});
        assert_eq!(
            plugin_request(&plugin, &request).unwrap()["env"],
            json!({"SAMPLE_HINT":"kept"})
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ndjson_request_round_trip_and_relative_command() {
        let (root, plugin) = fixture("/bin/cat");
        let state_dir = root.join("state");
        assert_eq!(selected_plugin_dir(&state_dir, &plugin), plugin.plugin_dir);
        let mut builtin = plugin.clone();
        builtin.is_builtin = true;
        assert_eq!(
            selected_plugin_dir(&state_dir, &builtin),
            state_dir.join("runtime/plugins/sample")
        );
        for provided in [None, Some(Value::Null), Some(json!(root.join("explicit")))] {
            let mut request = json!({"op":"setup_inspect","payload":"line\\nquoted \"value\""});
            if let Some(value) = &provided {
                request["plugin_dir"] = value.clone();
            }
            let mut expected = request.clone();
            if provided.as_ref().is_none_or(Value::is_null) {
                expected["plugin_dir"] = json!(plugin.plugin_dir);
            }
            assert_eq!(plugin_request(&plugin, &request).unwrap(), expected);
            assert_eq!(
                request.get("plugin_dir"),
                provided.as_ref(),
                "Caller payload must not change"
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn subprocess_failures_are_structured_and_timeout_kills_child() {
        // Consume the request before exiting so EPIPE cannot mask the reply under test.
        let reply = |script: &str| fixture(&format!("IFS= read -r request || exit 1\n{script}"));
        for script in [
            "printf 'invalid\\n'",
            "printf '{}\\n'; exit 4",
            "printf '{}\\n{}\\n'",
        ] {
            let (root, plugin) = reply(script);
            assert!(plugin_request(&plugin, &json!({"op":"probe"})).is_err());
            fs::remove_dir_all(root).unwrap();
        }
        let (root, plugin) = reply("printf '%06000d\\n' 1 >&2; exit 4");
        let error = plugin_request(&plugin, &json!({"op":"probe"})).unwrap_err();
        assert!(
            error.chars().count() < 600,
            "Subprocess stderr must stay bounded"
        );
        fs::remove_dir_all(root).unwrap();
        let (root, plugin) =
            reply("printf '{\"ok\":false,\"error_code\":\"OFFLINE\",\"message\":\"Retry\"}\\n'");
        let envelope = plugin_request(&plugin, &json!({"op":"probe"})).unwrap();
        assert_eq!(
            envelope["ok"], false,
            "MCP still owns negative envelope routing"
        );
        assert_eq!(envelope["error_code"], "OFFLINE");
        fs::remove_dir_all(root).unwrap();
        let (root, plugin) = fixture("echo $$ > child.pid; exec /bin/sleep 10");
        let started = Instant::now();
        let result = plugin_request_with_progress(
            &plugin,
            &json!({"op":"probe"}),
            Duration::from_millis(1000),
            |_| Ok(()),
        );
        assert!(result.unwrap_err().contains("timed out"));
        assert!(started.elapsed() < Duration::from_secs(3));
        let pid = fs::read_to_string(plugin.plugin_dir.join("child.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(!crate::support::alive(pid));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn progress_failure_aborts_and_reaps_plugin() {
        let (root, plugin) = fixture("echo $$ > child.pid; exec /bin/sleep 10");
        let pid_path = plugin.plugin_dir.join("child.pid");
        let result = plugin_request_with_progress(
            &plugin,
            &json!({"op":"wake"}),
            Duration::from_secs(3),
            |_| {
                if fs::read_to_string(&pid_path)
                    .ok()
                    .and_then(|s| s.trim().parse::<i32>().ok())
                    .is_some()
                {
                    Err("Wake lease renewal failed".to_string())
                } else {
                    Ok(())
                }
            },
        );
        assert!(result.unwrap_err().contains("Wake lease renewal failed"));
        let pid = fs::read_to_string(pid_path)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(!crate::support::alive(pid));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn manifest_surfaces_is_optional_and_validated_in_characters() {
        let mut manifest = json!({"id":"sample","displayName":"Sample","command":["sample"]});
        let parse = |manifest: &Value| {
            super::parse_manifest(std::path::Path::new("sample"), false, manifest)
        };
        assert_eq!(parse(&manifest).unwrap().surfaces, None);
        manifest["surfaces"] = Value::Null;
        assert_eq!(parse(&manifest).unwrap().surfaces, None);
        let label = "é".repeat(120);
        manifest["surfaces"] = json!(format!("  {label}  "));
        assert_eq!(
            parse(&manifest).unwrap().surfaces.as_deref(),
            Some(label.as_str())
        );
        for invalid in [
            json!(42),
            json!(""),
            json!("  "),
            json!("CLI\nApp"),
            json!("CLI\t"),
            json!("é".repeat(121)),
        ] {
            manifest["surfaces"] = invalid;
            assert!(parse(&manifest).unwrap_err().contains("Invalid surfaces"));
        }
    }

    #[test]
    fn manifest_auto_listen_is_optional_typed_and_independent_of_pid_binding() {
        let (root, plugin) = fixture("/bin/cat");
        assert_eq!(plugin.auto_listen.mode, AutoListenMode::Endpoint);
        assert_eq!(plugin.auto_listen.idle_timeout_ms, None);
        let path = plugin.plugin_dir.join("plugin.json");
        let mut value: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        value["pidBound"] = json!(false);
        value["autoListen"] =
            json!({"mode":"activity","recentWindowMs":900000,"idleTimeoutMs":3600000});
        fs::write(&path, value.to_string()).unwrap();
        let parsed = parse_manifest_dir(&plugin.plugin_dir, false).unwrap();
        assert!(!parsed.pid_bound);
        assert_eq!(parsed.auto_listen.mode, AutoListenMode::Activity);
        assert_eq!(parsed.auto_listen.idle_timeout_ms, Some(3_600_000));
        for invalid in [
            json!({"mode":"invalid"}),
            json!({"mode":false}),
            json!({"mode":null}),
            json!({"mode":1}),
            json!({"mode":[]}),
            json!({"mode":{}}),
            json!({"mode":"endpoint","idleTimeoutMs":-1}),
            json!("activity"),
        ] {
            value["autoListen"] = invalid;
            fs::write(&path, value.to_string()).unwrap();
            assert!(parse_manifest_dir(&plugin.plugin_dir, false).is_err());
        }
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn manifest_kind_aliases_and_script_fallback() {
        let (root, plugin) = fixture("/bin/cat");
        for (kind, expected) in [
            ("agent", "agent-harness"),
            ("agent-harness", "agent-harness"),
            ("human", "human-channel"),
            ("human-channel", "human-channel"),
        ] {
            fs::write(
                plugin.plugin_dir.join("plugin.json"),
                json!({"id":"sample","displayName":"Sample","kind":kind,"command":["./run.sh"]})
                    .to_string(),
            )
            .unwrap();
            let parsed = parse_manifest_dir(&plugin.plugin_dir, false).unwrap();
            assert_eq!(parsed.kind, expected);
            let loaded = LoadedPlugins {
                plugins: vec![parsed],
                rejected_ids: HashSet::new(),
            };
            assert_eq!(
                loaded.agent_plugins().len(),
                usize::from(expected == "agent-harness")
            );
            assert_eq!(
                loaded.human_plugins().len(),
                usize::from(expected == "human-channel")
            );
        }
        fs::write(
            plugin.plugin_dir.join("plugin.json"),
            r#"{"id":"sample","displayName":"Sample"}"#,
        )
        .unwrap();
        assert!(parse_manifest_dir(&plugin.plugin_dir, false)
            .unwrap_err()
            .contains("PLUGIN_LOAD_ERROR"));
        fs::write(plugin.plugin_dir.join("index.ts"), "").unwrap();
        let fallback = parse_manifest_dir(&plugin.plugin_dir, false).unwrap();
        assert_eq!(fallback.command[0], "node");
        assert_eq!(fallback.command[1], "--experimental-strip-types");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn loopback_secret_is_private_rotated_and_profile_scoped() {
        let (root, _) = fixture("/bin/cat");
        let path = root.join(LOOPBACK_SECRET_FILE);
        assert_eq!(read_loopback_secret(&root).unwrap(), None);
        let first = publish_loopback_secret(&root).unwrap();
        assert_eq!(read_loopback_secret(&root).unwrap().unwrap(), first);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_ne!(publish_loopback_secret(&root.join("other")).unwrap(), first);
        let second = publish_loopback_secret(&root).unwrap();
        assert_ne!(first, second);
        assert_eq!(read_loopback_secret(&root).unwrap().unwrap(), second);
        fs::write(&path, "invalid").unwrap();
        assert!(read_loopback_secret(&root).is_err());
        publish_loopback_secret(&root).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_loopback_secret(&root).is_err());
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(root.join("other").join(LOOPBACK_SECRET_FILE), &path).unwrap();
        assert!(read_loopback_secret(&root).is_err());
        assert!(publish_loopback_secret(&root).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cli_and_mcp_send_only_the_current_profile_secret() {
        const TEST: &str = "core::plugins::tests::cli_and_mcp_send_only_the_current_profile_secret";
        if env::var_os("TEST_DAEMON_AUTH_WORKER").is_none() {
            let (root, _) = fixture("/bin/cat");
            let output = Command::new(env::current_exe().unwrap())
                .args(["--exact", TEST])
                .env("TEST_DAEMON_AUTH_WORKER", "1")
                .env("CITO_STATE_DIR", &root)
                .output()
                .unwrap();
            fs::remove_dir_all(root).unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            return;
        }
        let dir = state_dir_from_env().unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        for target in ["/mcp", "/control"] {
            let secret = publish_loopback_secret(&dir).unwrap();
            thread::scope(|scope| {
                let server = scope.spawn(|| {
                    let mut peer =
                        super::super::http_boundary::accept_test_client(&listener).unwrap();
                    let mut input = std::io::BufReader::new(&peer);
                    let head = super::super::http_boundary::read_head(&mut input, 16384).unwrap();
                    assert_eq!(head.target, target);
                    assert!(head.headers[LOOPBACK_AUTH_HEADER] == secret);
                    input.read_exact(&mut vec![0; head.length]).unwrap();
                    peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                        .unwrap();
                });
                let timeout = Duration::from_secs(3);
                let reply = if target == "/mcp" {
                    http_post_mcp(port, "{}", timeout)
                } else {
                    http_post_json(port, target, "{}", timeout)
                };
                server.join().unwrap();
                assert_eq!(reply.unwrap().status, 200);
            });
        }
    }

    #[test]
    #[ignore = "owned process for daemon shutdown tests"]
    fn daemon_owner() {
        println!("ready");
        thread::park_timeout(Duration::from_secs(20));
    }

    #[test]
    fn handover_preserves_current_and_stops_stale_or_legacy_daemons() {
        use std::net::TcpListener;
        for version in [Some(CITO_VERSION), Some("0.0.0"), None] {
            let (root, _) = fixture("/bin/cat");
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let mut child = Command::new(env::current_exe().unwrap())
                .args([
                    "daemon",
                    "--exact",
                    "--ignored",
                    "core::plugins::tests::daemon_owner",
                ])
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            let pid = child.id();
            let config = NativeConfig {
                state_dir: root.clone(),
                config_path: root.join("config.json"),
                home_dir: root.clone(),
                daemon_port: port,
                user: "alice".into(),
                default_hub: "local".into(),
            };
            let state = root.clone();
            let version = version.map(str::to_owned);
            let expected_current = version.as_deref() == Some(CITO_VERSION);
            let requests = if expected_current { 1 } else { 2 };
            let server = thread::spawn(move || {
                for connection in listener.incoming().take(requests) {
                    let mut stream = connection.unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(3)))
                        .unwrap();
                    let mut headers = Vec::new();
                    let mut byte = [0u8; 1];
                    while !headers.ends_with(b"\r\n\r\n") {
                        stream.read_exact(&mut byte).unwrap();
                        headers.push(byte[0]);
                    }
                    let mut response = json!({"ok":true,"pid":pid,"stateDir":state});
                    if let Some(version) = &version {
                        response["version"] = json!(version);
                    }
                    let response = response.to_string();
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        response.len(),
                        response
                    )
                    .unwrap();
                }
            });
            let result = handover_stale_daemon(&config);
            if result.is_err() {
                let _ = child.kill();
                let _ = child.wait();
            }
            assert_eq!(
                matches!(result.unwrap(), DaemonAdmission::Reuse),
                expected_current
            );
            server.join().unwrap();
            if expected_current {
                assert!(child.try_wait().unwrap().is_none());
                child.kill().unwrap();
            }
            use std::os::unix::process::ExitStatusExt;
            assert_eq!(
                child.wait().unwrap().signal(),
                Some(if expected_current {
                    libc::SIGKILL
                } else {
                    libc::SIGTERM
                })
            );
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn ensure_rechecks_a_late_incompatible_owner_before_reusing_the_winner() {
        use std::os::unix::process::ExitStatusExt;
        let (root, _) = fixture("exit 0");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let config = NativeConfig {
            state_dir: root.clone(),
            config_path: root.join("config.json"),
            home_dir: root.clone(),
            daemon_port: listener.local_addr().unwrap().port(),
            user: "alice".into(),
            default_hub: "local".into(),
        };
        let _owner = crate::support::FileLock::acquire(&root.join("daemon.lock")).unwrap();
        let mut child = Command::new(env::current_exe().unwrap())
            .args([
                "daemon",
                "--exact",
                "--ignored",
                "core::plugins::tests::daemon_owner",
            ])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let state = root.clone();
        let server = thread::spawn(move || {
            for version in [None, Some("0.0.0"), Some("0.0.0"), Some(CITO_VERSION)] {
                let mut peer = super::super::http_boundary::accept_test_client(&listener).unwrap();
                super::super::http_boundary::read_head(&mut std::io::BufReader::new(&peer), 16384)
                    .unwrap();
                let Some(version) = version else { continue };
                let body=json!({"ok":true,"stateDir":state,"pid":if version==CITO_VERSION {pid+1} else {pid},"version":version}).to_string();
                write!(
                    peer,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let result = ensure_daemon(&config);
        if child.try_wait().unwrap().is_none() {
            let _ = child.kill();
        }
        let signal = child.wait().unwrap().signal();
        server.join().unwrap();
        fs::remove_dir_all(root).unwrap();
        result.unwrap();
        assert_eq!(signal, Some(libc::SIGTERM));
    }

    #[test]
    fn forged_health_cannot_signal_an_unrelated_same_user_process() {
        let (root, _) = fixture("/bin/cat");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        // The role matches but the OS executable does not.
        fs::write(root.join("daemon"), "read line\n").unwrap();
        let mut child = Command::new("/bin/sh")
            .arg("daemon")
            .current_dir(&root)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        let config = NativeConfig {
            state_dir: root.clone(),
            config_path: root.join("config.json"),
            home_dir: root.clone(),
            daemon_port: listener.local_addr().unwrap().port(),
            user: "alice".into(),
            default_hub: "local".into(),
        };
        let body = json!({"ok":true,"pid":pid,"stateDir":root}).to_string();
        let server = thread::spawn(move || {
            let mut peer = super::super::http_boundary::accept_test_client(&listener).unwrap();
            let head =
                super::super::http_boundary::read_head(&mut std::io::BufReader::new(&peer), 16384)
                    .unwrap();
            assert!(!head.headers.contains_key(LOOPBACK_AUTH_HEADER));
            write!(
                peer,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let stopped = stop_daemon(&config, &DaemonHealth { pid, version: None });
        let alive = child.try_wait().unwrap().is_none();
        let _ = child.kill();
        child.wait().unwrap();
        server.join().unwrap();
        fs::remove_dir_all(root).unwrap();
        assert!(stopped.unwrap_err().contains("executable"));
        assert!(alive);
    }

    #[test]
    fn http_response_deadline_applies_to_progressing_headers_and_body() {
        for (prefix, suffix) in [
            (
                "HTTP/1.1 200 OK\r\nX-Slow: ",
                "abcdefghi\r\nContent-Length: 0\r\n\r\n",
            ),
            (
                "HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\n",
                "abcdefghijkl",
            ),
            (
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nc\r\n",
                "abcdefghijkl\r\n0\r\n\r\n",
            ),
        ] {
            let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            let writer = thread::spawn(move || {
                let (mut server, _) = listener.accept().unwrap();
                server.write_all(prefix.as_bytes()).unwrap();
                for b in suffix.bytes() {
                    if server.write_all(&[b]).is_err() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
            });
            assert!(http_post_json(port, "/mcp", "{}", Duration::from_millis(45)).is_err());
            writer.join().unwrap();
        }
    }
    #[test]
    fn http_response_bounds_and_malformed_framing_are_errors() {
        for (response, error) in [
            ("", "Connection closed by peer before HTTP response"),
            ("HTTP/1.1 200", "Truncated or oversized HTTP headers"),
            ("HTTP/1.1 200 OK\r\n", "Truncated or oversized HTTP headers"),
        ] {
            assert_eq!(
                read_http_response(&mut response.as_bytes())
                    .err()
                    .as_deref(),
                Some(error)
            );
        }
        for response in [
            "HTTP/1.1 200 OK\r\nContent-Length: 8388609\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: invalid\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nx",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nnope\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n800001\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nx",
        ] {
            assert!(
                read_http_response(&mut response.as_bytes()).is_err(),
                "{response}"
            );
        }
        let mut oversized_header = vec![b'x'; 8 * 1024 * 1024 + 1];
        assert!(read_http_response(&mut oversized_header.as_slice()).is_err());
        oversized_header.clear();
        let mut unframed = b"HTTP/1.1 200 OK\r\n\r\n".to_vec();
        unframed.resize(unframed.len() + 8 * 1024 * 1024 + 1, b'x');
        assert!(read_http_response(&mut unframed.as_slice()).is_err());
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n0\r\n\r\n";
        assert_eq!(
            read_http_response(&mut chunked.as_slice()).unwrap().body,
            "hi"
        );
        struct Broken;
        impl std::io::Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("body failed"))
            }
        }
        let mut reader = std::io::Read::chain(b"HTTP/1.1 200 OK\r\n\r\n".as_slice(), Broken);
        assert!(read_http_response(&mut reader).is_err());
    }
    #[test]
    fn daemon_health_requires_matching_state_and_safe_pid() {
        let (root, _) = fixture("/bin/cat");
        let config = NativeConfig {
            state_dir: root.clone(),
            config_path: root.join("config.json"),
            home_dir: root.clone(),
            daemon_port: 4290,
            user: "alice".to_string(),
            default_hub: "local".to_string(),
        };
        for pid in [0i64, 1, -5, i32::MAX as i64 + 1, std::process::id() as i64] {
            assert!(daemon_health_from_json(
                &config,
                &json!({"ok":true,"pid":pid,"stateDir":root})
            )
            .is_none());
        }
        assert!(daemon_health_from_json(
            &config,
            &json!({"ok":true,"pid":123,"stateDir":root.join("other")})
        )
        .is_none());
        let alias = root.join("alias");
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        assert!(
            daemon_health_from_json(&config, &json!({"ok":true,"pid":123,"stateDir":alias}))
                .is_some()
        );
        let health =
            daemon_health_from_json(&config, &json!({"ok":true,"pid":123,"stateDir":root}))
                .unwrap();
        assert_eq!(health.pid, 123);
        assert!(health.version.is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn effective_user_observes_edits_and_rejects_malformed_json() {
        let (root, _) = fixture("/bin/cat");
        let config = NativeConfig {
            state_dir: root.clone(),
            config_path: root.join("config.json"),
            home_dir: root.clone(),
            daemon_port: 4290,
            user: "alice".to_string(),
            default_hub: "local".to_string(),
        };
        let environment_user = env::var("CITO_USER")
            .ok()
            .filter(|value| !value.trim().is_empty());
        assert_eq!(
            config.effective_user("local").unwrap(),
            environment_user.as_deref().unwrap_or("alice")
        );
        fs::write(
            &config.config_path,
            r#"{"user":"carol","hubs":{"local":{}}}"#,
        )
        .unwrap();
        assert_eq!(
            config.effective_user("local").unwrap(),
            environment_user.as_deref().unwrap_or("carol")
        );
        fs::write(&config.config_path, r#"{"hubs":{"local":{"user":"bob"}}}"#).unwrap();
        assert_eq!(config.effective_user("local").unwrap(), "bob");
        fs::write(&config.config_path, "{").unwrap();
        assert!(config.effective_user("local").is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
