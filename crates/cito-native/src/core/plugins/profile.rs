use super::daemon::LOOPBACK_SECRET_FILE;
use super::discovery::{load_plugins, load_plugins_readonly, LoadedPlugins};
use crate::core::config::{
    canonical_auth_mode, configured_hub_url, read_config_text, resolve_hub_trust,
    try_normalize_existing_config, valid_hub_token, validate_default_hub_refs, HubTrust,
    OidcSettings,
};
use crate::core::hub::configured_auth_mode;
use crate::core::primitives::{
    parse_redirect_port, same_canonical_hub_endpoint, saved_hub_url, valid_client_id,
    valid_saved_hub_name, validate_nats_url, validate_oidc_url, validate_user, LOCAL_HUB_URL,
};
use crate::support::random_uuid_v4;
use serde_json::{json, Value};
use std::env;
use std::ffi::CStr;
use std::fs;
use std::path::{Path, PathBuf};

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

pub fn system_home_dir() -> String {
    if let Ok(h) = env::var("HOME") {
        let t = h.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    account_home_dir().unwrap_or_else(|| "/tmp".to_owned())
}

fn account_home_dir() -> Option<String> {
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

pub(in crate::core) fn env_path(key: &str) -> Result<Option<PathBuf>, String> {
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
            if !same_canonical_hub_endpoint(configured_hub_url(hub), &url) {
                let oidc = configured_auth_mode(hub) == Some("oidc");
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

pub(in crate::core) const RELOCATION_LOCK: &str = "runtime/relocate.lock";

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

pub(crate) fn validate_saved_profile(
    hubs: &serde_json::Map<String, Value>,
    map: &serde_json::Map<String, Value>,
) -> Result<(), String> {
    for hub in hubs.values() {
        let url = saved_hub_url(hub["url"].as_str().unwrap_or(""))?;
        HubTrust::from_config(hub.get("trust"), url == LOCAL_HUB_URL)?;
        if hub["authMode"] == "oidc" {
            OidcSettings::new(hub)?;
        }
    }
    if let Some(host) = map.get("host_hub").or_else(|| map.get("hostHub")) {
        HubTrust::from_config(host.get("trust"), false)?;
    }
    validate_default_hub_refs(map)?;
    if env::var("CITO_USER").is_err()
        && map
            .get("user")
            .is_some_and(|u| !u.is_null() && !u.as_str().is_some_and(validate_user))
    {
        return Err("Invalid user in config.json".into());
    }
    Ok(())
}

/// A writer must not preserve saved damage that an environment override can hide.
pub(crate) fn validate_saved_profile_for_mutation(
    hubs: &serde_json::Map<String, Value>,
    map: &serde_json::Map<String, Value>,
) -> Result<(), String> {
    validate_saved_profile(hubs, map)?;
    if map
        .get("user")
        .is_some_and(|user| !user.is_null() && !user.as_str().is_some_and(validate_user))
    {
        return Err(
            "User must contain 1-64 ASCII letters, numbers, dots, underscores or hyphens".into(),
        );
    }
    crate::support::resolve_daemon_port(None, map.get("daemonPort"))?;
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
        .is_some_and(|h| !valid_saved_hub_name(h))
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
        if !valid_client_id(cid) {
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
    } else {
        // Without saved configuration there is no legacy profile to select.
        if !crate::core::primitives::validate_hub_name(&default_hub) {
            return Err("Invalid defaultHub".into());
        }
        if !validate_user(&user) {
            return Err("Invalid user for hub local".into());
        }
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
