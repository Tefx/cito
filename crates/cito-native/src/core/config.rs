use super::http_client::{http_request, HttpDeadline, HTTP_TLS};
use super::primitives;
pub use super::primitives::validate_user;
use crate::core::primitives::LOCAL_HUB_URL;
use crate::oidc_constants::OIDC_DEFAULT_SCOPES;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::fs;
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub fn validate_hub_flags(value: &Value) -> Result<(), String> {
    for key in ["parse_only", "enabled", "disabled"] {
        if value.get(key).is_some_and(|v| !v.is_boolean()) {
            return Err(format!("INVALID_INPUT: {key} must be a boolean"));
        }
    }
    Ok(())
}

/// Published alongside the destination until both SQLite and credentials have moved.
pub struct PendingHubRename {
    pub from: String,
    pub to: String,
    pub source_profile: Value,
    pub reset_name: bool,
    pub route_url: String,
}

impl PendingHubRename {
    pub fn to_value(&self) -> Value {
        json!({"from":self.from,"to":self.to,"source_profile":self.source_profile,"reset_name":self.reset_name,"route_url":self.route_url})
    }
}

pub fn pending_hub_rename(config: &Map<String, Value>) -> Result<Option<PendingHubRename>, String> {
    let Some(intent) = config.get("pending_hub_rename") else {
        return Ok(None);
    };
    const INVALID: &str = "INVALID_INPUT: Invalid pending Hub rename";
    let from = intent["from"]
        .as_str()
        .filter(|n| *n != "local" && primitives::valid_saved_hub_name(n))
        .ok_or(INVALID)?;
    let to = intent["to"]
        .as_str()
        .filter(|n| *n != "local" && primitives::validate_hub_name(n))
        .ok_or(INVALID)?;
    let hubs = config
        .get("hubs")
        .and_then(Value::as_object)
        .ok_or(INVALID)?;
    let route_url = intent["route_url"].as_str().ok_or(INVALID)?;
    if hubs.contains_key(from)
        || !hubs.get(to).is_some_and(Value::is_object)
        || !intent["source_profile"].is_object()
    {
        return Err(INVALID.into());
    }
    validate_hub_flags(&intent["source_profile"])?;
    if !route_url.is_empty() {
        primitives::saved_hub_url(route_url)?;
    }
    Ok(Some(PendingHubRename {
        from: from.into(),
        to: to.into(),
        source_profile: intent["source_profile"].clone(),
        reset_name: intent["reset_name"].as_bool().ok_or(INVALID)?,
        route_url: route_url.into(),
    }))
}

pub(super) fn hub_enabled(cfg: &Value) -> bool {
    cfg["enabled"] != false && cfg["disabled"] != true
}

pub fn ordered_hub_names(
    hubs: &Map<String, Value>,
    hub_order: Option<&Value>,
    default_hub: &str,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut names: Vec<&str> = hub_order
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|name| hubs.contains_key(*name) && seen.insert(*name))
        .collect();
    let mut remaining: Vec<_> = hubs
        .iter()
        .filter(|(name, _)| !seen.contains(name.as_str()))
        .collect();
    remaining.sort_by_key(|(name, cfg)| {
        let name = name.as_str();
        (
            !hub_enabled(cfg),
            name != default_hub,
            name != "local",
            name,
        )
    });
    names.extend(remaining.into_iter().map(|(name, _)| name.as_str()));
    names.into_iter().map(str::to_owned).collect()
}

pub(super) fn configured_hub_url(cfg: &Value) -> &str {
    cfg.get("url")
        .or_else(|| cfg.get("natsUrl"))
        .and_then(Value::as_str)
        .unwrap_or(LOCAL_HUB_URL)
}

pub fn hub_authority_url(config: &Value) -> String {
    let url = configured_hub_url(config);
    primitives::canonical_hub_endpoint(url).unwrap_or_else(|_| url.to_owned())
}

pub fn same_effective_hub_config(a: &Value, b: &Value) -> bool {
    a.get("trust") == b.get("trust") && same_effective_hub_config_ignoring_trust(a, b)
}

pub fn same_effective_hub_config_ignoring_trust(a: &Value, b: &Value) -> bool {
    let (Some(a_fields), Some(b_fields)) = (a.as_object(), b.as_object()) else {
        return false;
    };
    let other_fields = |key: &str| !matches!(key, "url" | "natsUrl" | "trust");
    primitives::same_canonical_hub_endpoint(configured_hub_url(a), configured_hub_url(b))
        && a_fields
            .iter()
            .all(|(key, value)| !other_fields(key) || b_fields.get(key) == Some(value))
        && b_fields
            .keys()
            .all(|key| !other_fields(key) || a_fields.contains_key(key))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HubTrust {
    Trusted,
    Untrusted,
}

impl HubTrust {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Trusted => "trusted",
            Self::Untrusted => "untrusted",
        }
    }

    pub fn from_config(choice: Option<&Value>, embedded: bool) -> Result<Self, String> {
        match choice {
            Some(v) if v == "trusted" => Ok(Self::Trusted),
            Some(v) if v == "untrusted" && embedded => {
                Err("INVALID_INPUT: local:// must be trusted".into())
            }
            Some(v) if v == "untrusted" => Ok(Self::Untrusted),
            Some(_) => Err("INVALID_INPUT: trust must be trusted or untrusted".into()),
            None if embedded => Ok(Self::Trusted),
            None => Ok(Self::Untrusted),
        }
    }
}

/// Only a local choice or the same saved destination can grant remote trust.
pub fn resolve_hub_trust(
    saved: Option<&Value>,
    destination: &str,
    choice: Option<&Value>,
) -> Result<HubTrust, String> {
    let endpoint = primitives::canonical_hub_endpoint(destination)?;
    let choice = choice.or_else(|| {
        saved
            .filter(|profile| {
                primitives::canonical_hub_endpoint(configured_hub_url(profile)).as_ref()
                    == Ok(&endpoint)
            })
            .and_then(|profile| profile.get("trust"))
    });
    HubTrust::from_config(choice, endpoint == LOCAL_HUB_URL)
}

fn is_embedded_url(profile: &Value) -> bool {
    primitives::is_local_hub_url(configured_hub_url(profile))
}

fn complete_hub_profiles(hubs: &mut Map<String, Value>, requested: Option<&str>) -> String {
    // One embedded engine has one profile. Prefer the enabled requested alias,
    // then the conventional name, without reviving a disabled duplicate.
    let embedded = hubs
        .iter()
        .filter(|(_, profile)| profile.is_object() && is_embedded_url(profile))
        .min_by_key(|(name, profile)| {
            (
                !hub_enabled(profile),
                Some(name.as_str()) != requested,
                *name != "local",
                *name,
            )
        })
        .map(|(name, _)| name.clone());
    if let Some(embedded) = &embedded {
        hubs.retain(|name, profile| {
            !is_embedded_url(profile) || name == embedded || !profile.is_object()
        });
        let profile = hubs.get_mut(embedded).expect("Retained embedded Hub");
        profile["url"] = json!(LOCAL_HUB_URL);
        profile["authMode"] = json!("none");
    }
    let default = requested
        .filter(|name| hubs.get(*name).is_some_and(hub_enabled))
        .or_else(|| {
            hubs.iter()
                .min_by_key(|(name, cfg)| {
                    (!hub_enabled(cfg), name.as_str() != "local", name.as_str())
                })
                .map(|(name, _)| name.as_str())
        })
        .unwrap_or("local")
        .to_owned();
    // Preserve a remote-only profile's existing default. Do not add a second
    // local endpoint to standalone configurations that use a local alias.
    if embedded.is_none() && !hubs.contains_key("local") {
        hubs.insert(
            "local".into(),
            json!({"url":LOCAL_HUB_URL, "authMode":"none", "trust":"trusted", "enabled":true}),
        );
        if requested == Some("local") || !hub_enabled(&hubs[&default]) {
            return "local".into();
        }
    }
    default
}

pub fn repair_default_hub(v: &mut Value) {
    let requested = v["default_hub"]
        .as_str()
        .or_else(|| v["defaultHub"].as_str())
        .map(str::to_owned);
    let fallback = v
        .get_mut("hubs")
        .and_then(Value::as_object_mut)
        .map_or_else(
            || "local".into(),
            |hubs| {
                for profile in hubs.values_mut() {
                    canonicalize_hub_aliases(profile);
                }
                complete_hub_profiles(hubs, requested.as_deref())
            },
        );
    if let Some(config) = v.as_object_mut() {
        config.insert("default_hub".into(), json!(fallback));
        config.remove("defaultHub");
        fold_retired_root_keys(config);
    }
}

fn fold_retired_root_keys(config: &mut Map<String, Value>) {
    if let Some(legacy) = config.remove("hostHub") {
        config.entry("host_hub").or_insert(legacy);
    }
    config.remove("defaultScope");
}

fn fold_retired_hub_keys(hub: &mut Map<String, Value>) {
    if let Some(legacy) = hub.remove("natsUrl") {
        hub.entry("url").or_insert(legacy);
    }
    hub.remove("defaultScope");
}

pub use super::host_hub::{format_hub_invite, HubInviteExport};
use crate::support::{publication_target, FileLock};

/// Serialize a complete read-modify-write operation, including the initial read.
/// Readers that need a filesystem-pure dry run can use `with_config_lock_mode`.
pub fn with_config_lock<T>(
    path: &Path,
    operation: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    with_config_lock_mode(path, false, operation)
}

pub fn with_config_lock_mode<T>(
    path: &Path,
    dry_run: bool,
    operation: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    // Dry runs neither mutate configuration nor create lockfiles or directories.
    let lock_path = config_lock_path(path)?;
    let _lock = (!dry_run)
        .then(|| FileLock::acquire(&lock_path))
        .transpose()?;
    operation()
}

pub(super) fn with_config_lock_cancellable<T>(
    path: &Path,
    check: impl FnMut() -> Result<(), String>,
    operation: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let _lock = FileLock::acquire_cancellable(&config_lock_path(path)?, check)?;
    operation()
}

fn config_lock_path(path: &Path) -> Result<PathBuf, String> {
    // Keep the lockfile so queued and newly arriving writers use the same inode.
    let mut name = publication_target(path)?.into_os_string();
    name.push(".lock");
    Ok(PathBuf::from(name))
}

/// Discovery can outlive cleanup of an already-committed Hub removal. Only
/// deletion of existing journal entries is compatible with the captured config;
/// new or replaced intents and all user settings still fence the edit.
pub(super) fn unchanged_since_discovery(before: &Value, current: &Value) -> bool {
    if before == current {
        return true;
    }
    let (Some(before), Some(current)) = (before.as_object(), current.as_object()) else {
        return false;
    };
    let journal = ConfigSnapshot::PENDING_HUB_REMOVALS;
    let Some(previous) = before.get(journal).and_then(Value::as_object) else {
        return false;
    };
    let cleared = match current.get(journal) {
        None => !previous.is_empty(),
        Some(remaining) => remaining.as_object().is_some_and(|remaining| {
            !remaining.is_empty()
                && remaining.len() < previous.len()
                && remaining
                    .iter()
                    .all(|(hub, generation)| previous.get(hub) == Some(generation))
        }),
    };
    cleared
        && before
            .iter()
            .filter(|(key, _)| *key != journal)
            .eq(current.iter().filter(|(key, _)| *key != journal))
}

#[derive(PartialEq, Eq)]
pub(super) enum ConfigSnapshot {
    Missing,
    Read(Vec<u8>),
    // Bind recovery to the unreadable file across ownership and writer lock waits.
    Unreadable {
        dev: u64,
        ino: u64,
        ctime: (i64, i64),
    },
}

impl ConfigSnapshot {
    pub(super) fn read(path: &Path) -> Result<Self, String> {
        match crate::support::read_regular(path) {
            Ok(bytes) => Ok(Self::Read(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::Missing),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                let m = fs::metadata(path).map_err(|e| e.to_string())?;
                if !m.is_file() {
                    return Err(e.to_string());
                }
                Ok(Self::Unreadable {
                    dev: m.dev(),
                    ino: m.ino(),
                    ctime: (m.ctime(), m.ctime_nsec()),
                })
            }
            Err(e) => Err(e.to_string()),
        }
    }

    pub(super) fn bytes(&self) -> Result<&[u8], String> {
        match self {
            Self::Missing => Ok(b"{}"),
            Self::Read(bytes) => Ok(bytes),
            Self::Unreadable { .. } => Err("Cannot read config.json: Permission denied".into()),
        }
    }

    pub(super) fn raw_config(&self) -> Result<Value, String> {
        if matches!(self, Self::Missing) {
            return Ok(Value::Object(fresh_config()));
        }
        serde_json::from_slice(self.bytes()?).map_err(|e| format!("Invalid config.json: {e}"))
    }

    pub(super) fn normalized(&self) -> Result<NormalizedConfig, String> {
        if matches!(self, Self::Missing) {
            return try_normalize_existing_config(None);
        }
        let text =
            std::str::from_utf8(self.bytes()?).map_err(|e| format!("Invalid config.json: {e}"))?;
        try_normalize_existing_config(Some(text))
    }

    /// Validate one snapshot. Only the default indicator uses normalized
    /// profiles; invite selection and merge must retain absent saved fields.
    pub(super) fn invite_config(&self) -> Result<(Value, bool), String> {
        let (default, profiles, _) = self.normalized()?;
        let remote_default = profiles
            .get(&default)
            .is_some_and(|p| hub_enabled(p) && configured_hub_url(p) != LOCAL_HUB_URL);
        Ok((self.raw_config()?, remote_default))
    }

    pub(super) fn check_current(&self, path: &Path) -> Result<(), String> {
        if *self != Self::read(path)? {
            return Err("STALE_GENERATION: Configuration changed during reset".into());
        }
        Ok(())
    }

    pub(super) fn recovery_object(&self) -> Map<String, Value> {
        self.bytes()
            .ok()
            .and_then(|b| serde_json::from_slice(b).ok())
            .unwrap_or_default()
    }

    pub(super) fn reset_hubs_locked(&self, path: &Path, target: &Path) -> Result<(), String> {
        self.check_current(path)?;
        if crate::support::publication_target(path)? != target {
            return Err("STALE_GENERATION: Configuration target changed during reset".into());
        }
        let mut config = self.recovery_object();
        config.remove("defaultHub");
        config.remove("hostHub");
        config.remove("defaultScope");
        config.remove("hub_order");
        config.remove("pending_hub_rename");
        if config
            .get("host_name")
            .is_some_and(|value| validate_host_name(value).is_err())
        {
            config.remove("host_name");
        }
        if crate::support::resolve_daemon_port(None, config.get("daemonPort")).is_err() {
            config.remove("daemonPort");
        }
        config.remove("launch_at_login");
        config.remove("global_shortcut");
        config.insert("default_hub".into(), json!("local"));
        config.insert("hubs".into(), json!({}));
        config.insert("host_hub".into(), json!({"enabled":false}));
        let bytes = serde_json::to_vec_pretty(&config).map_err(|e| e.to_string())?;
        crate::support::atomic_write_with_mode(target, &bytes, Some(0o600))
    }
}

pub fn read_config_text(path: &Path) -> Result<Option<String>, String> {
    let raw = crate::support::read_optional(path)
        .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    if let Some(text) = &raw {
        parse_config_object(text)?;
    }
    Ok(raw)
}

pub fn parse_config_object(raw: &str) -> Result<Map<String, Value>, String> {
    match serde_json::from_str::<Value>(raw)
        .map_err(|e| format!("Invalid JSON in config.json: {e}"))?
    {
        Value::Object(map) => Ok(map),
        _ => Err("Expected JSON object in config.json".to_string()),
    }
}

/// Validate a submitted display name for both config load and updates.
/// An empty string clears the override; other whitespace is preserved verbatim.
pub fn validate_host_name(value: &Value) -> Result<Option<&str>, String> {
    let name = value
        .as_str()
        .ok_or("INVALID_INPUT: host_name must be a string")?;
    for (index, character) in name.chars().enumerate() {
        if index >= 64 || character.is_control() {
            return Err(
                "INVALID_INPUT: host_name must contain at most 64 non-control characters".into(),
            );
        }
    }
    Ok((!name.is_empty()).then_some(name))
}

// Carbon virtual key and modifier values shared with the macOS companion.
const ANSI_K: u16 = 40;
const COMMAND: u32 = 1 << 8;
const SHIFT: u32 = 1 << 9;
const OPTION: u32 = 1 << 11;
const CONTROL: u32 = 1 << 12;
const REQUIRED_SHORTCUT_MODIFIERS: u32 = COMMAND | OPTION | CONTROL;
const SHORTCUT_MODIFIERS: u32 = REQUIRED_SHORTCUT_MODIFIERS | SHIFT;

/// A missing `global_shortcut` uses the default; `"disabled"` explicitly opts out.
/// Custom settings may retain the native layout label independently of the Carbon chord.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum GlobalShortcut {
    #[default]
    Default,
    Disabled,
    Custom {
        key_code: u16,
        modifiers: u32,
        key_label: Option<String>,
    },
}

impl GlobalShortcut {
    pub fn from_config(value: Option<&Value>) -> Result<Self, String> {
        match value {
            None => Ok(Self::Default),
            Some(Value::String(state)) if state == "disabled" => Ok(Self::Disabled),
            Some(Value::Object(binding)) if binding.keys().all(|key| {
                matches!(key.as_str(), "key_code" | "modifiers" | "key_label")
            }) => {
                let key_code = binding
                    .get("key_code")
                    .and_then(Value::as_u64)
                    .and_then(|n| u16::try_from(n).ok())
                    .ok_or("INVALID_INPUT: global_shortcut key_code must be a 16-bit unsigned integer")?;
                let modifiers = binding
                    .get("modifiers")
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or("INVALID_INPUT: global_shortcut modifiers must be a 32-bit unsigned integer")?;
                let key_label = binding.get("key_label").map(|label| {
                    label.as_str().filter(|label| Self::valid_label(label)).map(str::to_owned)
                        .ok_or("INVALID_INPUT: global_shortcut key_label must be short display text")
                }).transpose()?;
                Self::validate_binding(key_code, modifiers, key_label.as_deref())?;
                Ok(Self::Custom { key_code, modifiers, key_label })
            }
            Some(_) => Err("INVALID_INPUT: global_shortcut must be disabled or an object with key_code and modifiers".into()),
        }
    }

    pub fn effective_binding(&self) -> Option<(u16, u32)> {
        match self {
            Self::Default => Some((ANSI_K, CONTROL | OPTION)),
            Self::Disabled => None,
            Self::Custom {
                key_code,
                modifiers,
                ..
            } => Some((*key_code, *modifiers)),
        }
    }

    /// Edit the candidate config before the caller's existing publication transaction.
    pub fn write_to(&self, config: &mut Map<String, Value>) -> Result<(), String> {
        let value = match self {
            Self::Default => {
                config.remove("global_shortcut");
                return Ok(());
            }
            Self::Disabled => json!("disabled"),
            Self::Custom {
                key_code,
                modifiers,
                key_label,
            } => {
                Self::validate_binding(*key_code, *modifiers, key_label.as_deref())?;
                let mut chord = json!({"key_code": key_code, "modifiers": modifiers});
                if let Some(label) = key_label {
                    chord["key_label"] = json!(label);
                }
                chord
            }
        };
        config.insert("global_shortcut".into(), value);
        Ok(())
    }

    fn valid_label(label: &str) -> bool {
        !label.trim().is_empty() && label.len() <= 32 && !label.chars().any(char::is_control)
    }

    fn validate_binding(key_code: u16, modifiers: u32, label: Option<&str>) -> Result<(), String> {
        if label.is_some_and(|label| !Self::valid_label(label)) {
            return Err(
                "INVALID_INPUT: global_shortcut key_label must be short display text".into(),
            );
        }
        if modifiers & REQUIRED_SHORTCUT_MODIFIERS == 0 || modifiers & !SHORTCUT_MODIFIERS != 0 {
            return Err("INVALID_INPUT: global_shortcut requires Command, Option, or Control with only supported modifiers".into());
        }
        if modifiers == COMMAND
            && (key_code == ANSI_K || label.is_some_and(|key| key.eq_ignore_ascii_case("k")))
        {
            return Err("INVALID_INPUT: ⌘K is reserved for Directory in Cito.".into());
        }
        Ok(())
    }
}

pub fn read_launch_at_login(value: Option<&Value>) -> Result<Option<bool>, String> {
    value
        .map(|value| {
            value
                .as_bool()
                .ok_or_else(|| "INVALID_INPUT: launch_at_login must be a boolean".into())
        })
        .transpose()
}

/// Persist the requested preference, independently of the OS login-item state.
/// `None` removes the override. The caller owns the config publication transaction.
pub fn write_launch_at_login(config: &mut Map<String, Value>, preference: Option<bool>) {
    match preference {
        Some(enabled) => {
            config.insert("launch_at_login".into(), Value::Bool(enabled));
        }
        None => {
            config.remove("launch_at_login");
        }
    }
}

fn valid_profile_user(value: &Value) -> bool {
    value.is_null() || value.as_str().is_some_and(validate_user)
}

pub(super) fn valid_hub_token(token: &str) -> bool {
    (1..=32 * 1024).contains(&token.len())
        && !token.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn validate_hub_token(token: Option<&Value>) -> Result<(), String> {
    if let Some(value) = token {
        let token = value
            .as_str()
            .ok_or("INVALID_INPUT: Hub token must be a string")?;
        if token.is_empty() {
            return Err("INVALID_INPUT: A non-empty Hub token is required when supplied".into());
        }
        if !valid_hub_token(token) {
            return Err("INVALID_INPUT: Invalid Hub token".into());
        }
    }
    Ok(())
}

pub fn canonical_auth_mode(raw: &str) -> Result<String, String> {
    let mode = raw.trim().to_ascii_lowercase();
    if matches!(mode.as_str(), "none" | "token" | "oidc") {
        Ok(mode)
    } else {
        Err(format!("Invalid auth mode: {raw}"))
    }
}

/// Collapse supported Hub/OIDC aliases with canonical-key precedence and drop retired scope overrides.
pub fn canonicalize_hub_aliases(config: &mut Value) {
    let Some(map) = config.as_object_mut() else {
        return;
    };
    fold_retired_hub_keys(map);
    for (canonical, aliases) in [
        ("authMode", &["auth_mode", "auth"][..]),
        ("issuer", &["oidcIssuer"][..]),
        ("clientId", &["client_id", "oidcClientId"][..]),
        ("redirectPort", &["redirect_port", "oidcRedirectPort"][..]),
        ("scopes", &["oidcScopes"][..]),
        ("defaultSessionScope", &["default_session_scope"][..]),
    ] {
        if !map.contains_key(canonical) {
            if let Some(value) = aliases.iter().find_map(|key| map.get(*key)).cloned() {
                map.insert(canonical.into(), value);
            }
        }
        for alias in aliases {
            map.remove(*alias);
        }
    }
}

/// Saved profiles default to No Auth, unlike drafts awaiting discovery.
pub(super) fn normalize_saved_hub_auth(profile: &mut Value) -> Result<String, String> {
    canonicalize_hub_aliases(profile);
    match profile.get("authMode") {
        Some(value) => canonical_auth_mode(value.as_str().ok_or("Auth mode must be a string")?),
        None => Ok("none".into()),
    }
}

pub(super) fn redirect_port(config: &Value) -> Result<Option<u16>, String> {
    config
        .get("redirectPort")
        .map(|value| {
            value
                .as_u64()
                .and_then(|port| u16::try_from(port).ok())
                .ok_or_else(|| {
                    "INVALID_INPUT: redirectPort must be an integer from 0 to 65535".into()
                })
        })
        .transpose()
}

pub(super) struct OidcSettings {
    pub(super) issuer: String,
    pub(super) client: String,
    pub(super) port: u16,
    scopes: Option<String>,
}
impl OidcSettings {
    pub(super) fn new(config: &Value) -> Result<Self, String> {
        let mut config = config.clone();
        canonicalize_hub_aliases(&mut config);
        let issuer = config
            .get("issuer")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or("INVALID_INPUT: issuer required")?;
        primitives::validate_oidc_url(issuer, true)
            .map_err(|error| format!("INVALID_INPUT: {error}"))?;
        let client = config
            .get("clientId")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or("INVALID_INPUT: clientId required")?;
        if !primitives::valid_client_id(client) {
            return Err("INVALID_INPUT: Invalid clientId".into());
        }
        let port = match redirect_port(&config)? {
            Some(port) => port,
            None => primitives::parse_redirect_port(
                std::env::var("CITO_OIDC_REDIRECT_PORT").ok().as_deref(),
            )?
            .unwrap_or(0),
        };
        let scopes = config
            .get("scopes")
            .map(|value| {
                let scopes: Vec<_> = value
                    .as_array()
                    .ok_or("INVALID_INPUT: scopes must be an array")?
                    .iter()
                    .map(|scope| {
                        scope
                            .as_str()
                            .filter(|scope| {
                                !scope.is_empty()
                                    && scope
                                        .bytes()
                                        .all(|b| matches!(b, 0x21 | 0x23..=0x5b | 0x5d..=0x7e))
                            })
                            .ok_or("INVALID_INPUT: Invalid OIDC scope")
                    })
                    .collect::<Result<_, _>>()?;
                if !scopes.contains(&"openid") {
                    return Err("INVALID_INPUT: OIDC scopes must include openid");
                }
                Ok(scopes.join(" "))
            })
            .transpose()?;
        Ok(Self {
            issuer: issuer.to_owned(),
            client: client.to_owned(),
            port,
            scopes,
        })
    }
    // Keep this admission separate from settings validation so a saved but
    // unresolved URL remains loadable for repair without admitting credentials.
    pub(super) fn cache_endpoint(config: &Value) -> Result<String, String> {
        primitives::canonical_hub_endpoint(configured_hub_url(config))
    }

    pub(super) fn scopes(&self, discovery: &Value) -> Result<String, String> {
        let supported = discovery
            .get("scopes_supported")
            .map(|value| {
                value
                    .as_array()
                    .and_then(|values| values.iter().map(Value::as_str).collect::<Option<Vec<_>>>())
                    .ok_or("AUTH_UNAVAILABLE: Invalid scopes_supported")
            })
            .transpose()?;
        if supported
            .as_ref()
            .is_some_and(|values| !values.contains(&"openid"))
        {
            return Err("AUTH_UNAVAILABLE: OIDC provider does not support openid".into());
        }
        Ok(self.scopes.clone().unwrap_or_else(|| {
            OIDC_DEFAULT_SCOPES
                .into_iter()
                .filter(|scope| {
                    supported
                        .as_ref()
                        .is_none_or(|values| values.contains(scope))
                })
                .collect::<Vec<_>>()
                .join(" ")
        }))
    }
}

/// Check both saved references before projecting multiple embedded profiles to one.
pub(super) fn validate_default_hub_refs(config: &Map<String, Value>) -> Result<(), String> {
    let hubs = config.get("hubs").and_then(Value::as_object);
    let implicit_local = hubs.is_none_or(|hubs| {
        !hubs
            .values()
            .any(|profile| configured_hub_url(profile) == LOCAL_HUB_URL)
    });
    for key in ["default_hub", "defaultHub"] {
        if config.get(key).is_some_and(|value| {
            value.as_str().is_none_or(|name| {
                !(hubs.is_some_and(|hubs| hubs.contains_key(name))
                    || name == "local" && implicit_local)
            })
        }) {
            return Err("Invalid defaultHub".into());
        }
    }
    Ok(())
}

pub type NormalizedConfig = (String, Map<String, Value>, Map<String, Value>);

pub(super) fn read_normalized_config(path: &Path) -> Result<NormalizedConfig, String> {
    read_config_text(path).and_then(|raw| try_normalize_existing_config(raw.as_deref()))
}

fn fresh_config() -> Map<String, Value> {
    Map::from_iter([(
        "hubs".into(),
        json!({"local":{"url":LOCAL_HUB_URL,"autoListen":true}}),
    )])
}

fn validate_default_session_scope(value: Option<&Value>, oidc: Option<bool>) -> Result<(), String> {
    if let Some(value) = value {
        if !matches!(value.as_str(), Some("self" | "workspace")) {
            return Err("INVALID_INPUT: defaultSessionScope must be self or workspace".into());
        }
        if oidc == Some(false) {
            return Err("INVALID_INPUT: defaultSessionScope is only available on OIDC Hubs".into());
        }
    }
    Ok(())
}

/// Effective new-session default; non-OIDC profiles do not have this policy.
pub fn default_session_scope(profile: &Value) -> Option<&str> {
    (super::hub::configured_auth_mode(profile) == Some("oidc") && !is_embedded_url(profile)).then(
        || match profile["defaultSessionScope"].as_str() {
            Some("workspace") => "workspace",
            _ => "self",
        },
    )
}

pub fn try_normalize_existing_config(raw: Option<&str>) -> Result<NormalizedConfig, String> {
    let mut obj = match raw {
        Some(raw) => parse_config_object(raw)?,
        None => fresh_config(),
    };
    pending_hub_rename(&obj)?;
    if let Some(name) = obj.get("host_name") {
        if validate_host_name(name)?.is_none() {
            obj.remove("host_name");
        }
    }
    GlobalShortcut::from_config(obj.get("global_shortcut"))?;
    read_launch_at_login(obj.get("launch_at_login"))?;
    let mut hubs = match obj.remove("hubs") {
        Some(Value::Object(hubs)) => hubs,
        Some(_) => return Err("Expected hubs object in config.json".to_string()),
        None => Map::new(),
    };
    for (name, value) in &mut hubs {
        // Fold aliases first, but keep URL and user errors ahead of auth errors.
        validate_hub_flags(value)?;
        let auth = normalize_saved_hub_auth(value);
        let enabled = hub_enabled(value);
        let hm = value
            .as_object_mut()
            .ok_or_else(|| format!("Expected object for hub {name}"))?;
        let url = match hm.get("url") {
            Some(url) => url
                .as_str()
                .ok_or("INVALID_INPUT: Hub URL must be a string")?,
            None => LOCAL_HUB_URL,
        };
        let url = primitives::saved_hub_url(url)?.to_owned();
        if hm.get("user").is_some_and(|user| !valid_profile_user(user)) {
            return Err(format!("Invalid user for hub {name}"));
        }
        let auth = auth?;
        validate_default_session_scope(
            hm.get("defaultSessionScope"),
            Some(url != LOCAL_HUB_URL && auth == "oidc"),
        )?;
        // Older profiles may contain an empty placeholder. Keep them loadable
        // so the daemon can start and the user can repair their credentials.
        validate_hub_token(hm.get("token").filter(|value| value.as_str() != Some("")))?;
        let trust = HubTrust::from_config(hm.get("trust"), url == LOCAL_HUB_URL)?;
        hm.insert("trust".into(), json!(trust.as_str()));
        hm.insert("authMode".into(), json!(auth));
        hm.remove("request_id");
        hm.insert("url".to_string(), json!(url));

        hm.remove("disabled");
        hm.insert("enabled".to_string(), json!(enabled));
        redirect_port(value)?;
    }
    fold_retired_root_keys(&mut obj);
    let host = obj.entry("host_hub").or_insert_with(|| json!({}));
    if host.is_null() {
        *host = json!({});
    }
    let host = host
        .as_object_mut()
        .ok_or("INVALID_INPUT: Host hub must be an object")?;
    if host.get("enabled").is_some_and(|v| !v.is_boolean()) {
        return Err("INVALID_INPUT: Host hub enabled must be a boolean".into());
    }
    let trust = HubTrust::from_config(host.get("trust"), false)?;
    host.insert("trust".into(), json!(trust.as_str()));
    let camel = obj.remove("defaultHub");
    let snake = obj.remove("default_hub");
    let requested = snake
        .as_ref()
        .and_then(Value::as_str)
        .or_else(|| camel.as_ref().and_then(Value::as_str));
    let default_hub = complete_hub_profiles(&mut hubs, requested);
    if let Some(order) = obj.get_mut("hub_order") {
        if !order
            .as_array()
            .is_some_and(|items| items.iter().all(Value::is_string))
        {
            return Err("Expected hub_order array of strings in config.json".into());
        }
        *order = json!(ordered_hub_names(&hubs, Some(order), &default_hub));
    }
    Ok((default_hub, hubs, obj))
}

pub(super) const HOST_LISTENER_FIELDS: [&str; 5] =
    ["enabled", "port", "bind", "auth_mode", "token"];

pub(super) struct HostHubSettings {
    pub(super) enabled: bool,
    pub(super) address: SocketAddr,
    pub(super) mode: &'static str,
    pub(super) token: Option<String>,
}

pub(super) fn host_hub_auth_mode(host: &Value) -> &str {
    match host.get("auth_mode") {
        Some(value) => value.as_str().unwrap_or_default(),
        None if host["token"].as_str().is_some_and(|s| !s.is_empty()) => "token",
        None => "none",
    }
}

impl HostHubSettings {
    /// Decode without provisioning: older enabled profiles can be anonymous.
    pub(super) fn from_value(host: &Value) -> Result<Self, String> {
        if !host.is_object() && !host.is_null() {
            return Err("INVALID_INPUT: Host hub must be an object".into());
        }
        let enabled = match host.get("enabled") {
            Some(v) => v
                .as_bool()
                .ok_or("INVALID_INPUT: Host hub enabled must be a boolean")?,
            None => false,
        };
        let port = match host.get("port") {
            Some(v) => v
                .as_u64()
                .and_then(|p| u16::try_from(p).ok())
                .ok_or("INVALID_INPUT: Host hub port must be an integer from 0 to 65535")?,
            None => 4291,
        };
        let bind = match host.get("bind") {
            Some(v) => v
                .as_str()
                .and_then(|s| s.parse::<IpAddr>().ok())
                .ok_or("INVALID_INPUT: Invalid host hub bind address")?,
            None => IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
        };
        let token = host
            .get("token")
            .map(|v| {
                v.as_str()
                    .ok_or("INVALID_INPUT: Host hub token must be a string")
            })
            .transpose()?
            .filter(|s| !s.is_empty());
        let mode = match host_hub_auth_mode(host) {
            "token" => "token",
            "none" => "none",
            _ => return Err("INVALID_INPUT: Host hub auth_mode must be none or token".into()),
        };
        Ok(Self {
            enabled,
            address: SocketAddr::new(bind, port),
            mode,
            token: token.map(str::to_owned),
        })
    }
}

/// Return the persisted candidate and its listener settings together. Only explicit
/// listener edits provision credentials, not trust changes or CLI reconciliation.
pub(super) fn apply_host_hub_patch(
    base: &Value,
    patch: &Value,
) -> Result<(Value, HostHubSettings), String> {
    let mut host = match base {
        Value::Null => json!({}),
        Value::Object(_) => base.clone(),
        _ => return Err("INVALID_INPUT: Host hub must be an object".into()),
    };
    let trust = HubTrust::from_config(patch.get("trust").or_else(|| host.get("trust")), false)?;
    host["trust"] = json!(trust.as_str());
    let mut listener_edit = false;
    for key in HOST_LISTENER_FIELDS {
        if let Some(value) = patch.get(key) {
            host[key] = value.clone();
            listener_edit = true;
        }
    }
    let mut settings = HostHubSettings::from_value(&host)?;
    if listener_edit {
        // New writes require usable credentials even when disabled. On reload,
        // HubAuth checks active credentials; an unused legacy token cannot block shutdown.
        if settings
            .token
            .as_deref()
            .is_some_and(|s| !valid_hub_token(s))
        {
            return Err("INVALID_INPUT: Invalid host hub token (maximum 32 KiB; no whitespace or control characters)".into());
        }
        host["enabled"] = json!(settings.enabled);
        host["port"] = json!(settings.address.port());
        if host.get("bind").is_none() {
            host["bind"] = json!(settings.address.ip());
        }
        if (settings.enabled || settings.mode == "token") && settings.token.is_none() {
            settings.token = Some(crate::support::try_random_hex(32)?);
            host["token"] = json!(settings.token);
        }
        // Never persist implicit "none": a later --share-hub should default to token access.
        if host.get("auth_mode").is_none() && settings.token.is_some() {
            settings.mode = "token";
            host["auth_mode"] = json!(settings.mode);
        }
    }
    Ok((host, settings))
}

/// Merge a submitted Hub patch before performing discovery or taking a write lock.
pub fn merge_hub_config(base: &Value, patch: &Value) -> Result<Value, String> {
    let mut base = base.clone();
    validate_hub_flags(patch)?;
    let mut patch = patch.clone();
    canonicalize_hub_aliases(&mut base);
    canonicalize_hub_aliases(&mut patch);
    if let Some(url) = patch.get_mut("url") {
        *url = json!(primitives::validate_nats_url(
            url.as_str()
                .ok_or("INVALID_INPUT: Hub URL must be a string")?
        )?);
    } else if base.is_object() && is_embedded_url(&base) {
        base["url"] = json!(LOCAL_HUB_URL);
    }
    let mut merged = base.as_object().cloned().unwrap_or_default();
    let endpoint_changed = patch.get("url").is_some()
        && !primitives::same_canonical_hub_endpoint(
            configured_hub_url(&base),
            configured_hub_url(&patch),
        );
    if endpoint_changed {
        for key in [
            "trust",
            "authMode",
            "issuer",
            "clientId",
            "redirectPort",
            "scopes",
            "token",
            "clientSecret",
            "client_secret",
            "oidcClientSecret",
            "defaultSessionScope",
        ] {
            merged.remove(key);
        }
        if base.is_object() {
            if let Some(fields) = patch.as_object_mut() {
                fields.remove("defaultSessionScope");
            }
        }
    }
    if let Some(patch) = patch.as_object() {
        for (key, value) in patch {
            if matches!(
                key.as_str(),
                "clientSecret" | "client_secret" | "oidcClientSecret"
            ) && value.as_str().is_none_or(str::is_empty)
                || key == "token"
                    && value.as_str() == Some("")
                    && merged
                        .get("token")
                        .and_then(Value::as_str)
                        .is_some_and(valid_hub_token)
            {
                continue;
            }
            // Keep a submitted invalid token for the validator to reject.
            if value.is_null() && !matches!(key.as_str(), "token" | "trust") {
                merged.remove(key);
            } else {
                merged.insert(key.clone(), value.clone());
            }
        }
    }
    let auth = merged
        .get("authMode")
        .and_then(Value::as_str)
        .and_then(|mode| canonical_auth_mode(mode).ok());
    if patch.get("defaultSessionScope").is_none()
        && auth.as_deref().is_some_and(|mode| mode != "oidc")
    {
        merged.remove("defaultSessionScope");
    }
    if endpoint_changed && base.is_object() && auth.as_deref() == Some("oidc") {
        merged.insert("autoListen".into(), json!(false));
    }
    Ok(Value::Object(merged))
}

pub(super) fn valid_advertised_name(name: &str) -> bool {
    name != "local" && primitives::validate_hub_name(name)
}

/// An unnamed rejoin may inherit credentials only from one matching account.
/// A shared URL alone cannot choose between several profiles.
pub(super) fn unique_hub_at_endpoint<'a>(
    hubs: Option<&'a Map<String, Value>>,
    patch: &Value,
) -> Result<Option<&'a str>, String> {
    let url = configured_hub_url(patch);
    if url == LOCAL_HUB_URL {
        return Ok(None);
    }
    let mut matching = hubs.into_iter().flatten().filter(|(_, saved)| {
        if !primitives::same_canonical_hub_endpoint(configured_hub_url(saved), url) {
            return false;
        }
        let mut saved = (*saved).clone();
        canonicalize_hub_aliases(&mut saved);
        ["user", "issuer", "clientId"].iter().all(|key| {
            patch
                .get(*key)
                .is_none_or(|value| saved.get(*key) == Some(value))
        })
    });
    let first = matching.next().map(|(name, _)| name.as_str());
    if matching.next().is_some() {
        return Err(
            "INVALID_INPUT: Multiple saved Hub profiles match this URL. Specify a Hub name.".into(),
        );
    }
    Ok(first)
}

pub(super) enum HubNameUse<'a> {
    Fresh,
    /// Only the requested spelling can select a saved account.
    Rejoin,
    /// A form's derived name can match a previously generated suffix.
    Automatic,
    Rename(&'a str),
}

pub(super) fn available_hub_name(
    base: Option<String>,
    hubs: Option<&Map<String, Value>>,
    url: &Value,
    usage: HubNameUse<'_>,
) -> String {
    let base = base.unwrap_or_else(|| {
        crate::core::identity::hub_name_from_url(url.as_str().unwrap_or_default())
    });
    let mut name = base.clone();
    let mut suffix = 2;
    loop {
        if !name.eq_ignore_ascii_case("local") {
            let other = hubs.and_then(|hubs| {
                hubs.iter().find(|(other, _)| {
                    other.eq_ignore_ascii_case(&name)
                        && !matches!(usage, HubNameUse::Rename(original) if original == other.as_str())
                })
            });
            match other {
                None => return name,
                Some((saved, existing))
                    if (matches!(usage, HubNameUse::Automatic)
                        || matches!(usage, HubNameUse::Rejoin) && name == base)
                        && primitives::same_canonical_hub_endpoint(
                            configured_hub_url(existing),
                            url.as_str().unwrap_or_default(),
                        ) =>
                {
                    return saved.clone();
                }
                _ => {}
            }
        }
        let ending = format!("-{suffix}");
        name = format!(
            "{}{}",
            base[..base.len().min(32 - ending.len())].trim_end_matches('-'),
            ending
        );
        suffix += 1;
    }
}

fn prepare_hub_metadata(config: &mut Value) -> Result<(), String> {
    validate_hub_flags(config)?;
    if !valid_profile_user(&config["user"]) {
        return Err("INVALID_INPUT: User must contain 1-64 ASCII letters, numbers, dots, underscores or hyphens".into());
    }
    let trust = HubTrust::from_config(config.get("trust"), is_embedded_url(config))?;
    config["trust"] = json!(trust.as_str());
    if let Some(fields) = config.as_object_mut() {
        fields.remove("discovered_name");
    }
    primitives::validate_nats_url(config["url"].as_str().unwrap_or_default())?;
    Ok(())
}

/// Validate supplied fields before discovery. Missing credentials and OIDC
/// settings can still come from a saved profile or the Hub's health response.
pub(super) fn validate_hub_draft(config: &mut Value) -> Result<(), String> {
    prepare_hub_metadata(config)?;
    if let Some(mode) = config.get_mut("authMode") {
        let mode_name = mode
            .as_str()
            .and_then(|raw| canonical_auth_mode(raw).ok())
            .ok_or("INVALID_INPUT: Choose a valid access mode.")?;
        *mode = json!(mode_name);
    }
    validate_default_session_scope(
        config.get("defaultSessionScope"),
        if is_embedded_url(config) {
            Some(false)
        } else {
            config["authMode"].as_str().map(|mode| mode == "oidc")
        },
    )?;
    redirect_port(config)?;
    validate_hub_token(config.get("token"))
}

/// Probe before the write lock. A pre-read health result can also select an unnamed profile.
/// Local metadata edits keep the load contract of the existing credentials.
pub(super) fn admit_hub_config(
    base: &Value,
    mut config: Value,
    explicit_auth: bool,
    rediscover: bool,
    health: Option<HubProbeOutcome>,
) -> Result<(Value, Option<&'static str>, HubProbeOutcome), String> {
    let mut base = base.clone();
    canonicalize_hub_aliases(&mut base);
    if !rediscover
        && health.is_none()
        && base.is_object()
        && primitives::same_canonical_hub_endpoint(
            configured_hub_url(&base),
            configured_hub_url(&config),
        )
        && hub_enabled(&base) == hub_enabled(&config)
        && [
            "authMode",
            "token",
            "issuer",
            "clientId",
            "redirectPort",
            "scopes",
        ]
        .iter()
        .all(|key| base.get(*key) == config.get(*key))
    {
        prepare_hub_metadata(&mut config)?;
        validate_default_session_scope(
            config.get("defaultSessionScope"),
            Some(
                !is_embedded_url(&config)
                    && normalize_saved_hub_auth(&mut base).as_deref() == Ok("oidc"),
            ),
        )?;
        return Ok((config, None, HubProbeOutcome::Skipped));
    }
    let repointed = base.is_object()
        && !primitives::same_canonical_hub_endpoint(
            configured_hub_url(&base),
            configured_hub_url(&config),
        );
    validate_hub_draft(&mut config)?;
    let (mut config, warning, health) = discover_validated_hub(config, explicit_auth, health)?;
    if repointed && config["authMode"] == "oidc" {
        config["autoListen"] = json!(false);
    }
    Ok((config, warning, health))
}

/// Explicit Automatic uses a reviewed observation, not the mode inherited
/// from the saved profile. Only a submitted credential can cross a mode change.
/// `merge_hub_config` already fences credentials on endpoint changes.
pub(super) fn apply_reviewed_automatic_auth(
    draft: &mut Value,
    patch: &Value,
    mode: &str,
) -> Result<(), String> {
    let saved_mode = normalize_saved_hub_auth(&mut draft.clone()).ok();
    if saved_mode.as_deref() != Some(mode) {
        let fields = draft
            .as_object_mut()
            .ok_or("INVALID_INPUT: Hub must be an object")?;
        for key in [
            "token",
            "issuer",
            "clientId",
            "redirectPort",
            "scopes",
            "clientSecret",
            "client_secret",
            "oidcClientSecret",
            "defaultSessionScope",
        ] {
            if !patch.get(key).is_some_and(|value| match value {
                Value::Null => false,
                Value::String(value) => !value.is_empty(),
                _ => true,
            }) {
                fields.remove(key);
            }
        }
        if mode == "oidc" && !patch["autoListen"].is_boolean() {
            fields.insert("autoListen".into(), json!(false));
        }
    }
    draft["authMode"] = json!(mode);
    Ok(())
}

pub(super) fn discover_validated_hub(
    config: Value,
    explicit_auth: bool,
    health: Option<HubProbeOutcome>,
) -> Result<(Value, Option<&'static str>, HubProbeOutcome), String> {
    let health = health.unwrap_or_else(|| {
        if hub_enabled(&config) {
            probe_hub_health(configured_hub_url(&config), true)
        } else {
            HubProbeOutcome::Skipped
        }
    });
    let mut warning = match &health {
        HubProbeOutcome::Skipped | HubProbeOutcome::Healthy { .. } => None,
        HubProbeOutcome::InvalidHubResponse(_reason) => {
            return Err("INVALID_INPUT: Reached server, but this URL is not a Cito Hub.".into())
        }
        HubProbeOutcome::Unreachable(_reason) => {
            Some("Hub saved, but it could not be reached right now. Cito will retry automatically.")
        }
    };
    if let HubProbeOutcome::Healthy { auth_mode, .. } = &health {
        if explicit_auth
            && config["authMode"]
                .as_str()
                .is_some_and(|mode| !mode.eq_ignore_ascii_case(auth_mode))
        {
            return Err(match auth_mode.as_str() {
                "token" => {
                    "INVALID_INPUT: This Hub requires a shared access token. Choose Token access."
                }
                "oidc" => "INVALID_INPUT: This Hub requires Team Sign-In.",
                _ => "INVALID_INPUT: This Hub does not require authentication. Choose No Auth.",
            }
            .into());
        }
    }
    let config = apply_hub_auth(config, &health)?;
    if let HubProbeOutcome::Healthy { auth_mode, .. } = &health {
        if auth_mode == "token" && config["authMode"] == "token" {
            warning = probe_shared_token(
                configured_hub_url(&config),
                config["token"].as_str().unwrap(),
            )?;
        }
    }
    Ok((config, warning, health))
}

pub(super) fn advertised_name(health: &Value) -> Option<&str> {
    health["name"].as_str().filter(|s| valid_advertised_name(s))
}

#[derive(Debug)]
pub enum HubProbeOutcome {
    Skipped,
    Unreachable(String),
    InvalidHubResponse(String),
    Healthy {
        name: Option<String>,
        auth_mode: String,
        oidc: Value,
        mcp_enabled: Option<bool>,
        mcp_url: Option<String>,
        supports_scoped_reply_grant: bool,
    },
}

impl HubProbeOutcome {
    pub(super) fn name(&self) -> Option<&str> {
        match self {
            Self::Healthy { name, .. } => name.as_deref(),
            _ => None,
        }
    }
}

fn probe_deadline() -> HttpDeadline<'static> {
    use std::time::{Duration, Instant};
    let now = Instant::now();
    HttpDeadline {
        connect_at: Some(now + Duration::from_secs(1)),
        ..HttpDeadline::uncancelled(now + Duration::from_secs(2))
    }
}

pub fn probe_hub_health(base: &str, enabled: bool) -> HubProbeOutcome {
    if !enabled || base == LOCAL_HUB_URL {
        return HubProbeOutcome::Skipped;
    }
    let url = match primitives::hub_endpoint_url(base, "/health") {
        Ok(url) => url,
        Err(error) => return HubProbeOutcome::InvalidHubResponse(error),
    };
    let classify = |err: std::io::Error| match err.kind() {
        std::io::ErrorKind::InvalidData | std::io::ErrorKind::FileTooLarge => {
            HubProbeOutcome::InvalidHubResponse(err.to_string())
        }
        _ => HubProbeOutcome::Unreachable(err.to_string()),
    };
    let response = match http_request(&url, "GET", &[], None, probe_deadline(), &HTTP_TLS) {
        Ok(response) if (200..300).contains(&response.status) => response,
        Ok(response) => {
            return HubProbeOutcome::InvalidHubResponse(format!("HTTP {}", response.status))
        }
        Err(err) => return classify(err),
    };
    let body = match response.read_body(65_536) {
        Ok(body) => body,
        // EOF after headers proves the declared body was incomplete; a read timeout does not.
        Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => {
            return HubProbeOutcome::InvalidHubResponse(err.to_string())
        }
        Err(err) => return classify(err),
    };
    let mut health: Value = match serde_json::from_slice(&body) {
        Ok(health) => health,
        Err(err) => return HubProbeOutcome::InvalidHubResponse(err.to_string()),
    };
    match health["auth_mode"].as_str() {
        Some(mode @ ("none" | "token" | "oidc")) if health["ok"] == true => {
            let mcp_enabled = health["mcp_enabled"].as_bool();
            let mcp_url = match (mcp_enabled, &health["mcp_url"]) {
                (Some(true), Value::Null) if mode != "oidc" => {
                    primitives::hub_endpoint_url(base, "/mcp")
                        .ok()
                        .map(|url| url.to_string())
                }
                (Some(true), Value::String(raw)) => super::http_boundary::strict_url(raw)
                    .filter(|url| {
                        matches!(url.scheme(), "http" | "https")
                            && url.port() != Some(0)
                            && url.query().is_none()
                            && url.fragment().is_none()
                    })
                    .map(|_| raw.clone()),
                _ => None,
            };
            HubProbeOutcome::Healthy {
                mcp_enabled,
                mcp_url,
                name: advertised_name(&health).map(str::to_owned),
                auth_mode: mode.into(),
                oidc: health["oidc"].take(),
                supports_scoped_reply_grant: health["supports_scoped_reply_grant"] == true,
            }
        }
        _ => HubProbeOutcome::InvalidHubResponse("Invalid health response".into()),
    }
}

fn probe_shared_token(url: &str, token: &str) -> Result<Option<&'static str>, String> {
    let rpc = primitives::hub_endpoint_url(url, "/v1/rpc")?;
    let auth = format!("Bearer {token}");
    let result = http_request(
        &rpc,
        "POST",
        &[
            ("Authorization", &auth),
            ("Content-Type", "application/json"),
        ],
        Some(br#"{"op":"account_info","params":{}}"#),
        probe_deadline(),
        &HTTP_TLS,
    );
    match result {
        Ok(response) if response.status == 401 => {
            Err("UNAUTHORIZED: Shared access token was rejected by this Hub.".into())
        }
        other => {
            let verified = other.is_ok_and(|response| {
                response.status == 200
                    && response.read_body(65_536).is_ok_and(|bytes| {
                        serde_json::from_slice::<Value>(&bytes).is_ok_and(|rpc| {
                            rpc["ok"] == true && rpc["error"].is_null() && rpc["result"].is_object()
                        })
                    })
            });
            Ok((!verified).then_some("Hub saved, but the shared access token could not be verified right now. Cito will retry automatically."))
        }
    }
}

fn inferred_hub_auth_mode(config: &Value) -> Option<&'static str> {
    let nonempty = |key: &str| config[key].as_str().is_some_and(|s| !s.trim().is_empty());
    if nonempty("token") {
        Some("token")
    } else if nonempty("issuer") || nonempty("clientId") {
        Some("oidc")
    } else {
        None
    }
}

fn apply_hub_auth(mut config: Value, health: &HubProbeOutcome) -> Result<Value, String> {
    if let Some(name) = health.name() {
        config["discovered_name"] = json!(name);
    }
    if config["url"] == LOCAL_HUB_URL {
        validate_default_session_scope(config.get("defaultSessionScope"), Some(false))?;
        config["authMode"] = json!("none");
        return Ok(config);
    }
    let mode = config["authMode"]
        .as_str()
        .unwrap_or_else(|| match health {
            HubProbeOutcome::Healthy { auth_mode, .. } => auth_mode,
            _ => inferred_hub_auth_mode(&config).unwrap_or("none"),
        })
        .to_owned();
    if let HubProbeOutcome::Healthy {
        oidc, auth_mode, ..
    } = health
    {
        if mode == "oidc" && auth_mode == "oidc" {
            for (canonical, remote) in [
                ("issuer", "issuer"),
                ("clientId", "client_id"),
                ("redirectPort", "redirect_port"),
            ] {
                if config.get(canonical).is_none() {
                    if let Some(value) = oidc.get(remote).filter(|v| !v.is_null()) {
                        config[canonical] = value.clone();
                    }
                }
            }
        }
    }
    validate_default_session_scope(config.get("defaultSessionScope"), Some(mode == "oidc"))?;
    config["authMode"] = json!(mode);
    if mode == "token" && config["token"].as_str().is_none_or(|s| s.trim().is_empty()) {
        return Err("INVALID_INPUT: A shared access token is required.".into());
    }
    if mode == "oidc" {
        OidcSettings::new(&config)?;
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_flags_and_interrupted_rename_are_checked_before_normalization() {
        for key in ["parse_only", "enabled", "disabled"] {
            for value in [Value::Null, json!(0), json!("false")] {
                let patch = json!({key:value});
                assert!(merge_hub_config(&Value::Null, &patch).is_err());
                assert!(try_normalize_existing_config(Some(
                    &json!({"hubs":{"work":patch}}).to_string()
                ))
                .is_err());
            }
        }
        let source = json!({"url":"https://hub.example.com"});
        let intent = PendingHubRename {
            from: "work".into(),
            to: "Work".into(),
            route_url: configured_hub_url(&source).into(),
            source_profile: source.clone(),
            reset_name: false,
        };
        let mut raw = json!({"pending_hub_rename":intent.to_value(),"hubs":{"Work":source}});
        let (_, _, rest) = try_normalize_existing_config(Some(&raw.to_string())).unwrap();
        assert_eq!(rest["pending_hub_rename"], intent.to_value());
        assert_eq!(
            pending_hub_rename(raw.as_object().unwrap())
                .unwrap()
                .unwrap()
                .to_value(),
            intent.to_value()
        );
        raw["pending_hub_rename"]["source_profile"]["enabled"] = json!("false");
        assert!(pending_hub_rename(raw.as_object().unwrap()).is_err());
        raw["pending_hub_rename"] = intent.to_value();
        raw["hubs"]["work"] = source;
        assert!(try_normalize_existing_config(Some(&raw.to_string())).is_err());
    }

    #[test]
    fn trust_defaults_and_explicit_choices_are_endpoint_bound() {
        let long = "x".repeat(33);
        let mut raw = json!({"hubs":{"personal":{"url":"local"}, &long:{"url":"https://gw.example.com/team-a"}}});
        let (_, hubs, rest) = try_normalize_existing_config(Some(&raw.to_string())).unwrap();
        assert_eq!(hubs["personal"]["trust"], "trusted");
        assert_eq!(hubs[&long]["trust"], "untrusted");
        assert_eq!(rest["host_hub"]["trust"], "untrusted");
        assert!(primitives::validate_hub_name(&long[..32]));
        assert!(!primitives::validate_hub_name(&long));
        crate::plugins::validate_saved_profile(&hubs, raw.as_object().unwrap()).unwrap();
        raw["hubs"]["personal"]["trust"] = json!("untrusted");
        assert!(try_normalize_existing_config(Some(&raw.to_string()))
            .unwrap_err()
            .starts_with("INVALID_INPUT:"));
        for invalid in [
            Value::Null,
            json!(false),
            json!(""),
            json!(" trusted"),
            json!("TRUSTED"),
            json!("other"),
        ] {
            for raw in [
                json!({"hubs":{"work":{"url":"https://gw.example.com","trust":invalid}}}),
                json!({"host_hub":{"trust":invalid}}),
            ] {
                assert!(try_normalize_existing_config(Some(&raw.to_string()))
                    .unwrap_err()
                    .starts_with("INVALID_INPUT:"));
            }
            assert!(apply_host_hub_patch(&Value::Null, &json!({"trust":invalid})).is_err());
            let merged = merge_hub_config(&hubs[&long], &json!({"trust":invalid})).unwrap();
            assert!(admit_hub_config(
                &Value::Null,
                merged,
                false,
                false,
                Some(HubProbeOutcome::Skipped)
            )
            .is_err());
        }
        let base = json!({"url":"https://GW.example.com:443/team-a/","trust":"trusted"});
        for (url, expected) in [
            ("https://gw.example.com/team-a", HubTrust::Trusted),
            ("https://gw.example.com/team-a//", HubTrust::Trusted),
            ("https://gw.example.com/team-a//.", HubTrust::Untrusted),
            ("https://gw.example.com/team-a///", HubTrust::Trusted),
            (
                "https://gw.example.com/team-a//archive",
                HubTrust::Untrusted,
            ),
            ("https://gw.example.com/team-b", HubTrust::Untrusted),
            ("http://gw.example.com/team-a", HubTrust::Untrusted),
            ("https://gw.example.com:8443/team-a", HubTrust::Untrusted),
            ("local://", HubTrust::Trusted),
        ] {
            assert_eq!(resolve_hub_trust(Some(&base), url, None), Ok(expected));
            let merged = merge_hub_config(&base, &json!({"url":url})).unwrap();
            assert_eq!(
                admit_hub_config(
                    &Value::Null,
                    merged,
                    false,
                    false,
                    Some(HubProbeOutcome::Skipped)
                )
                .unwrap()
                .0["trust"],
                expected.as_str()
            );
        }
        let dest = "http://gw.example.com/team-a";
        assert_eq!(resolve_hub_trust(None, dest, None), Ok(HubTrust::Untrusted));
        assert_eq!(
            resolve_hub_trust(Some(&base), dest, Some(&json!("trusted"))),
            Ok(HubTrust::Trusted)
        );
        assert_eq!(
            apply_host_hub_patch(&Value::Null, &json!({"trust":"trusted"}))
                .unwrap()
                .0["trust"],
            "trusted"
        );
    }

    #[test]
    fn global_shortcut_round_trips_without_conflating_default_and_disabled() {
        for (shortcut, saved, binding) in [
            (GlobalShortcut::Default, None, Some((40, 6144))),
            (GlobalShortcut::Disabled, Some(json!("disabled")), None),
            (
                GlobalShortcut::Custom {
                    key_code: 49,
                    modifiers: CONTROL,
                    key_label: None,
                },
                Some(json!({"key_code": 49, "modifiers": 4096})),
                Some((49, 4096)),
            ),
            (
                GlobalShortcut::Custom {
                    key_code: ANSI_K,
                    modifiers: COMMAND | SHIFT,
                    key_label: None,
                },
                Some(json!({"key_code": 40, "modifiers": 768})),
                Some((40, 768)),
            ),
            (
                GlobalShortcut::Custom {
                    key_code: 10,
                    modifiers: OPTION,
                    key_label: Some("É".into()),
                },
                Some(json!({"key_code": 10, "modifiers": 2048, "key_label":"É"})),
                Some((10, 2048)),
            ),
        ] {
            let mut config = json!({"global_shortcut":"disabled", "other":7});
            shortcut.write_to(config.as_object_mut().unwrap()).unwrap();
            assert_eq!(config.get("global_shortcut"), saved.as_ref());
            let (_, _, rest) = try_normalize_existing_config(Some(&config.to_string())).unwrap();
            assert_eq!(rest.get("global_shortcut"), saved.as_ref());
            let reloaded = GlobalShortcut::from_config(rest.get("global_shortcut")).unwrap();
            assert_eq!(reloaded, shortcut);
            assert_eq!(reloaded.effective_binding(), binding);
            assert_eq!(rest["other"], 7);
        }
        let (_, _, rest) = try_normalize_existing_config(Some(
            r#"{"defaultHub":"personal","hubs":{"personal":{"natsUrl":"local://"}}}"#,
        ))
        .unwrap();
        assert_eq!(
            GlobalShortcut::from_config(rest.get("global_shortcut")),
            Ok(GlobalShortcut::Default)
        );
        assert_eq!(read_launch_at_login(rest.get("launch_at_login")), Ok(None));
    }

    #[test]
    fn global_shortcut_rejects_malformed_shapes_and_invalid_bindings() {
        for invalid in [
            Value::Null,
            json!(false),
            json!([]),
            json!("off"),
            json!({"key_code": 49}),
            json!({"modifiers": CONTROL}),
            json!({"key_code": 49, "modifiers": CONTROL, "title": "Space"}),
            json!({"key_code": 49, "modifiers": CONTROL, "key_label": null}),
            json!({"key_code": 49, "modifiers": CONTROL, "key_label": "\n"}),
            json!({"key_code": 10, "modifiers": COMMAND, "key_label": "K"}),
            json!({"key_code": -1, "modifiers": CONTROL}),
            json!({"key_code": 65536, "modifiers": CONTROL}),
            json!({"key_code": 1.0, "modifiers": CONTROL}),
            json!({"key_code": "49", "modifiers": CONTROL}),
            json!({"key_code": 49, "modifiers": "4096"}),
            json!({"key_code": 49, "modifiers": 1_u64 << 32}),
        ] {
            let raw = json!({"global_shortcut": invalid}).to_string();
            let error = GlobalShortcut::from_config(Some(&invalid)).unwrap_err();
            assert_eq!(try_normalize_existing_config(Some(&raw)), Err(error));
        }
        for (key_code, modifiers) in [(49, 0), (0, SHIFT), (49, CONTROL | 1), (ANSI_K, COMMAND)] {
            let mut config = json!({"global_shortcut":"disabled"});
            let old = config.clone();
            let error = GlobalShortcut::Custom {
                key_code,
                modifiers,
                key_label: None,
            }
            .write_to(config.as_object_mut().unwrap())
            .unwrap_err();
            assert_eq!(config, old);
            let raw =
                json!({"global_shortcut":{"key_code":key_code,"modifiers":modifiers}}).to_string();
            assert_eq!(try_normalize_existing_config(Some(&raw)), Err(error));
        }
    }

    #[test]
    fn launch_at_login_preserves_absence_and_explicit_booleans() {
        let mut config = json!({"other":7});
        for choice in [Some(true), Some(false), None] {
            write_launch_at_login(config.as_object_mut().unwrap(), choice);
            assert_eq!(
                config.get("launch_at_login").cloned(),
                choice.map(Value::Bool)
            );
            let (_, _, rest) = try_normalize_existing_config(Some(&config.to_string())).unwrap();
            assert_eq!(
                read_launch_at_login(rest.get("launch_at_login")),
                Ok(choice)
            );
            assert_eq!(rest["other"], 7);
        }
        // The write helper accepts only Option<bool>; raw JSON readers reject all other types.
        for invalid in [Value::Null, json!("true"), json!(1), json!([]), json!({})] {
            let raw = json!({"launch_at_login": invalid}).to_string();
            let error = read_launch_at_login(Some(&invalid)).unwrap_err();
            assert_eq!(try_normalize_existing_config(Some(&raw)), Err(error));
        }
    }

    #[test]
    fn host_name_validation_is_symmetric_for_load_and_write() {
        for name in ["机", " Device ", " ", &"界".repeat(64)] {
            let value = json!(name);
            assert_eq!(validate_host_name(&value), Ok(Some(name)));
            let config = json!({"host_name":value});
            let (_, _, rest) = try_normalize_existing_config(Some(&config.to_string())).unwrap();
            assert_eq!(rest["host_name"], value);
        }
        for value in [
            json!("界".repeat(65)),
            json!("\tDevice"),
            json!("Device\n"),
            json!("a\u{85}b"),
            json!(true),
            Value::Null,
        ] {
            let rejected = validate_host_name(&value).unwrap_err();
            let config = json!({"host_name":value});
            assert_eq!(
                try_normalize_existing_config(Some(&config.to_string())),
                Err(rejected)
            );
        }
        assert_eq!(validate_host_name(&json!("")), Ok(None));
        for raw in [r#"{}"#, r#"{"host_name":""}"#] {
            let (_, _, rest) = try_normalize_existing_config(Some(raw)).unwrap();
            assert!(!rest.contains_key("host_name"));
        }
    }

    #[test]
    fn hub_order_normalization_preserves_explicit_ranks_and_validates_type() {
        let mut raw = json!({"default_hub":"work","hubs":{
            "work":{"url":"https://hub.example.com"},"alpha":{"url":"https://alpha.example.com"},
            "archive":{"url":"https://archive.example.com","disabled":true},"backup":{"url":"https://backup.example.com","enabled":false}
        }});
        let (default, hubs, rest) = try_normalize_existing_config(Some(&raw.to_string())).unwrap();
        assert!(!rest.contains_key("hub_order"));
        assert_eq!(
            ordered_hub_names(&hubs, None, &default),
            ["work", "local", "alpha", "archive", "backup"]
        );
        raw["hub_order"] = json!(["archive", "unknown", "archive", "alpha"]);
        let (_, _, rest) = try_normalize_existing_config(Some(&raw.to_string())).unwrap();
        assert_eq!(
            rest["hub_order"],
            json!(["archive", "alpha", "work", "local", "backup"])
        );
        for invalid in [Value::Null, json!("work"), json!(["work", 1])] {
            raw["hub_order"] = invalid;
            assert!(try_normalize_existing_config(Some(&raw.to_string()))
                .unwrap_err()
                .contains("hub_order"));
        }
    }

    #[test]
    fn disabled_discovery_reuses_review_health_without_probing() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut draft = json!({"url":format!("http://{}", listener.local_addr().unwrap()),
            "enabled":false,"discovered_name":"forged"});
        validate_hub_draft(&mut draft).unwrap();
        let discover = |health| discover_validated_hub(draft.clone(), false, health);
        for health in [None, Some(HubProbeOutcome::Skipped)] {
            let (config, warning, outcome) = discover(health).unwrap();
            assert!(matches!(outcome, HubProbeOutcome::Skipped));
            assert_eq!(warning, None);
            assert!(config.get("discovered_name").is_none());
        }
        let healthy = |oidc| {
            Some(HubProbeOutcome::Healthy {
                name: Some("team".into()),
                auth_mode: "oidc".into(),
                oidc,
                mcp_enabled: None,
                mcp_url: None,
                supports_scoped_reply_grant: false,
            })
        };
        let (config, warning, _) = discover(healthy(
            json!({"issuer":"https://id.example.com","client_id":"client"}),
        ))
        .unwrap();
        assert_eq!(warning, None);
        assert_eq!(config["authMode"], "oidc");
        assert_eq!(config["issuer"], "https://id.example.com");
        assert_eq!(config["clientId"], "client");
        assert_eq!(config["discovered_name"], "team");
        assert_eq!(
            discover(healthy(Value::Null)).unwrap_err(),
            "INVALID_INPUT: issuer required"
        );
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn discovery_preserves_overrides_and_rejects_incomplete_auth() {
        use crate::core::http_boundary::{accept_test_client, read_head, write_json};
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let responses = [
            json!({"auth_mode":"oidc","oidc":{"issuer":"https://id.example.com","client_id":"discovered","redirect_port":4280}}),
            json!({"auth_mode":"oidc","oidc":{"issuer":"https://id.example.com","client_id":"discovered","redirect_port":4280}}),
            json!({"auth_mode":"token"}),
            json!({"auth_mode":"token", "trust":"trusted"}),
            json!({"auth_mode":"none", "name":"local"}),
            json!({"auth_mode":"none", "name":"Bad Name"}),
        ];
        let server = std::thread::spawn(move || {
            for (value, path) in responses.into_iter().zip([
                "/team/health",
                "/team/health",
                "/team/health",
                "/team-other//health",
                "/health",
                "/health",
            ]) {
                let mut stream = accept_test_client(&listener).unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                assert_eq!(line, format!("GET {path} HTTP/1.1\r\n"));
                loop {
                    line.clear();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    assert!(!line.to_ascii_lowercase().contains("authorization:"));
                    assert!(!line.to_ascii_lowercase().contains("cookie:"));
                }
                let mut value = value;
                value["ok"] = json!(true);
                let body = value.to_string();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
                if path == "/team-other//health" {
                    let mut rpc = accept_test_client(&listener).unwrap();
                    rpc.set_read_timeout(Some(std::time::Duration::from_secs(2)))
                        .unwrap();
                    let mut reader = BufReader::new(&rpc);
                    let head = read_head(&mut reader, 4096).unwrap();
                    assert_eq!(head.method, "POST");
                    assert_eq!(head.target, "/team-other//v1/rpc");
                    assert_eq!(head.headers["authorization"], "Bearer configured");
                    reader.read_exact(&mut vec![0; head.length]).unwrap();
                    write_json(&mut rpc, 200, br#"{"ok":true,"result":{}}"#).unwrap();
                }
            }
        });
        let admit = |draft| admit_hub_config(&Value::Null, draft, false, true, None);
        let (found, _, _) = admit(json!({"url":format!("{url}/team")})).unwrap();
        assert_eq!(found["authMode"], "oidc");
        assert_eq!(found["clientId"], "discovered");
        assert_eq!(found["redirectPort"], 4280);
        let (override_config, _, _) = admit(json!({"url":format!("{url}/team/"),"authMode":"oidc","issuer":"https://override.example.com","clientId":"explicit","redirectPort":0})).unwrap();
        assert_eq!(override_config["url"], format!("{url}/team/"));
        assert_eq!(override_config["issuer"], "https://override.example.com");
        assert_eq!(override_config["clientId"], "explicit");
        assert_eq!(override_config["redirectPort"], 0);
        assert!(admit(json!({"url":format!("{url}/team//")}))
            .unwrap_err()
            .starts_with("INVALID_INPUT:"));
        let (authenticated, warning, _) =
            admit(json!({"url":format!("{url}/team-other//."),"token":"configured"})).unwrap();
        assert_eq!(warning, None);
        assert_eq!(authenticated["authMode"], "token");
        assert_eq!(authenticated["url"], format!("{url}/team-other//."));
        assert_eq!(authenticated["token"], "configured");
        assert_eq!(authenticated["trust"], "untrusted");
        for _ in 0..2 {
            let (found, _, _) = admit(json!({"url":url})).unwrap();
            assert_eq!(found["authMode"], "none");
            assert!(found.get("discovered_name").is_none());
        }
        server.join().unwrap();
        let unreachable = "http://127.0.0.1:1";
        let (offline, warning, outcome) = admit(json!({"url":unreachable})).unwrap();
        assert_eq!(offline["authMode"], "none");
        assert!(warning.is_some());
        assert!(matches!(outcome, HubProbeOutcome::Unreachable(_)));
        assert!(admit(json!({"url":unreachable,"authMode":"oidc"})).is_err());
        assert_eq!(
            admit(json!({"url":unreachable,"issuer":"https://id.example.com","clientId":"client"}))
                .unwrap()
                .0["authMode"],
            "oidc"
        );
        for draft in [
            json!({"url":"local://","token":"secret"}),
            json!({"url":"local://","authMode":"oidc","issuer":"https://id.example.com"}),
        ] {
            let (local, _, outcome) = admit(draft).unwrap();
            assert_eq!(local["authMode"], "none");
            assert!(matches!(outcome, HubProbeOutcome::Skipped));
        }
        for port in [json!(-1), json!(65536), json!("4280")] {
            assert!(admit(json!({"url":"local://","redirectPort":port})).is_err());
        }
    }

    #[test]
    fn discovery_exposes_only_enabled_credential_free_mcp_endpoints() {
        use crate::core::http_boundary::{accept_test_client, read_head, write_json};
        use std::{io::BufReader, net::TcpListener};
        const MCP: &str = "https://hub.example.com/team/mcp";
        for (enabled, advertised, expected) in [
            (Some(true), json!(MCP), Some(MCP)),
            (Some(false), json!(MCP), None),
            (None, json!(MCP), None),
            (
                Some(true),
                json!("https://user:secret@hub.example.com/mcp"),
                None,
            ),
            (
                Some(true),
                json!("https://hub.example.com/mcp?token=secret"),
                None,
            ),
            (Some(true), json!("local://"), None),
            (Some(true), json!("/mcp"), None),
            (Some(true), json!("https:/hub.example.com/mcp"), None),
            (Some(true), json!("https://@hub.example.com/mcp"), None),
            (Some(true), json!(false), None),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let hub = format!("http://{}", listener.local_addr().unwrap());
            let server = std::thread::spawn(move || {
                let mut socket = accept_test_client(&listener).unwrap();
                let request = read_head(&mut BufReader::new(&socket), 4096).unwrap();
                assert_eq!(
                    (request.method.as_str(), request.target.as_str()),
                    ("GET", "/health")
                );
                let mut body = json!({"ok":true,"auth_mode":"none","mcp_url":advertised});
                if let Some(flag) = enabled {
                    body["mcp_enabled"] = json!(flag);
                }
                write_json(&mut socket, 200, body.to_string().as_bytes()).unwrap();
            });
            let outcome = probe_hub_health(&hub, true);
            server.join().unwrap();
            let HubProbeOutcome::Healthy {
                mcp_enabled,
                mcp_url,
                ..
            } = outcome
            else {
                panic!("Unexpected health outcome: {outcome:?}");
            };
            assert_eq!(mcp_enabled, enabled);
            assert_eq!(mcp_url.as_deref(), expected);
        }
    }

    #[test]
    fn discovery_distinguishes_invalid_health_responses_from_unreachable_hubs() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::time::{Duration, Instant};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        assert!(matches!(
            probe_hub_health("local://", true),
            HubProbeOutcome::Skipped
        ));
        assert!(matches!(
            probe_hub_health(&url, false),
            HubProbeOutcome::Skipped
        ));
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        listener.set_nonblocking(false).unwrap();
        let server = std::thread::spawn(move || {
            for (response, wait_for_client_close) in [
                ("HTTP/1.1 200 OK\r\nContent-Length: 65537\r\n\r\n{}", true),
                ("HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nno", true),
                ("HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nno", false),
                ("HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\noops", false),
                ("", false),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(4)))
                    .unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    stream.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                }
                stream.write_all(response.as_bytes()).unwrap();
                if wait_for_client_close {
                    assert_eq!(stream.read(&mut [0]).unwrap(), 0);
                }
            }
        });
        let start = Instant::now();
        assert!(matches!(
            probe_hub_health(&url, true),
            HubProbeOutcome::InvalidHubResponse(_)
        ));
        assert!(start.elapsed() < Duration::from_secs(1));
        let start = Instant::now();
        assert!(matches!(
            probe_hub_health(&url, true),
            HubProbeOutcome::Unreachable(_)
        ));
        assert!(start.elapsed() < Duration::from_secs(3));
        for _ in 0..2 {
            assert!(matches!(
                probe_hub_health(&url, true),
                HubProbeOutcome::InvalidHubResponse(_)
            ));
        }
        assert!(matches!(
            probe_hub_health(&url, true),
            HubProbeOutcome::Unreachable(_)
        ));
        server.join().unwrap();
    }

    #[test]
    fn oidc_session_defaults_and_auto_listen_are_endpoint_bound() {
        let base = json!({"url":"https://hub.example.com/team","authMode":"oidc",
            "defaultSessionScope":"workspace","autoListen":true});
        let rejoin =
            merge_hub_config(&base, &json!({"url":"https://hub.example.com:443/team/"})).unwrap();
        assert_eq!(default_session_scope(&rejoin), Some("workspace"));
        assert_eq!(rejoin["autoListen"], true);
        let edit = merge_hub_config(&base, &json!({"default_session_scope":"self"})).unwrap();
        let (edit, _, _) = admit_hub_config(&base, edit, false, false, None).unwrap();
        assert_eq!(edit["defaultSessionScope"], "self");
        assert!(edit.get("default_session_scope").is_none());

        let next = json!("https://other.example.com");
        let draft = merge_hub_config(
            &base,
            &json!({"url":next,"auth_mode":"oidc","autoListen":true}),
        )
        .unwrap();
        assert!(draft.get("defaultSessionScope").is_none());
        assert_eq!(default_session_scope(&draft), Some("self"));
        assert_eq!(draft["autoListen"], false);
        let draft = merge_hub_config(&base, &json!({"url":next})).unwrap();
        let health = HubProbeOutcome::Healthy {
            name: None,
            auth_mode: "oidc".into(),
            oidc: json!({"issuer":"https://id.example.com","client_id":"client"}),
            mcp_enabled: None,
            mcp_url: None,
            supports_scoped_reply_grant: true,
        };
        let (resolved, _, _) = admit_hub_config(&base, draft, false, false, Some(health)).unwrap();
        assert_eq!(resolved["autoListen"], false);
        assert_eq!(default_session_scope(&resolved), Some("self"));

        let none = merge_hub_config(&base, &json!({"auth_mode":"none"})).unwrap();
        assert!(none.get("defaultSessionScope").is_none());
        for auth in ["none", "token", "oidc"] {
            for scope in [
                json!("workspace"),
                json!("self"),
                json!("everyone"),
                json!(false),
                Value::Null,
            ] {
                let raw = json!({"hubs":{"work":{"url":next,"authMode":auth,"defaultSessionScope":scope}}});
                assert_eq!(
                    try_normalize_existing_config(Some(&raw.to_string())).is_ok(),
                    auth == "oidc" && matches!(scope.as_str(), Some("self" | "workspace")),
                    "{raw}"
                );
            }
        }
    }

    #[test]
    fn canonical_aliases_and_edit_clear_semantics() {
        let (_, hubs, _) = try_normalize_existing_config(Some(r#"{"hubs":{"work":{"url":"https://hub.example.com","auth_mode":"oidc","client_id":"client","redirect_port":0,"oidcScopes":["openid"]}}}"#)).unwrap();
        let base = &hubs["work"];
        assert_eq!(base["authMode"], "oidc");
        assert_eq!(base["redirectPort"], 0);
        assert_eq!(base["scopes"], json!(["openid"]));
        for alias in ["auth_mode", "client_id", "redirect_port", "oidcScopes"] {
            assert!(base.get(alias).is_none());
        }
        let base = json!({"url":"https://old.example.com","authMode":"oidc","issuer":"https://id.example.com","clientId":"old","redirectPort":4280,"scopes":["openid"],"autoListen":true,"defaultScope":"workspace"});
        let same = merge_hub_config(&base, &json!({"url":base["url"],"enabled":false})).unwrap();
        assert!(same.get("defaultScope").is_none());
        assert!(merge_hub_config(&same, &json!({"defaultScope":"self"}))
            .unwrap()
            .get("defaultScope")
            .is_none());
        assert_eq!(same["redirectPort"], 4280);
        assert_eq!(same["scopes"], base["scopes"]);
        assert_eq!(same["autoListen"], true);
        let mut with_legacy = base.clone();
        with_legacy["natsUrl"] = base["url"].clone();
        let changed = merge_hub_config(
            &with_legacy,
            &json!({"url":"https://new.example.com","natsUrl":base["url"]}),
        )
        .unwrap();
        for key in ["issuer", "clientId", "redirectPort", "scopes", "natsUrl"] {
            assert!(changed.get(key).is_none());
        }
        for key in ["scopes", "oidcScopes"] {
            let changed = merge_hub_config(
                &base,
                &json!({"url":"https://new.example.com", key:["openid", "email"]}),
            )
            .unwrap();
            assert_eq!(changed["scopes"], json!(["openid", "email"]));
        }
        for key in ["issuer", "clientId", "redirectPort", "scopes"] {
            let cleared = merge_hub_config(&base, &json!({key:null})).unwrap();
            assert!(cleared.get(key).is_none());
            for preserved in ["issuer", "clientId", "redirectPort", "scopes"]
                .into_iter()
                .filter(|k| *k != key)
            {
                assert_eq!(cleared[preserved], base[preserved]);
            }
        }
    }

    #[test]
    fn token_is_bound_to_the_configured_endpoint() {
        let base = json!({"natsUrl":"https://old.example.com","authMode":"token","token":"old-token","autoListen":true});
        let rejoin = merge_hub_config(&base, &json!({"url":"https://old.example.com"})).unwrap();
        assert_eq!(rejoin["token"], "old-token");
        assert_eq!(rejoin["autoListen"], true);
        assert!(rejoin.get("natsUrl").is_none());
        for url_key in ["url", "natsUrl"] {
            let patch = json!({url_key:"https://new.example.com"});
            let changed = merge_hub_config(&base, &patch).unwrap();
            assert_eq!(changed["url"], "https://new.example.com");
            assert!(changed.get("token").is_none());
            let mut patch = patch;
            patch["token"] = json!("new-token");
            let changed = merge_hub_config(&base, &patch).unwrap();
            assert_eq!(changed["token"], "new-token");
        }
        for invalid in [Value::Null, json!(true), json!(42)] {
            let patch = json!({"url":"local://","token":invalid});
            let mut merged = merge_hub_config(&base, &patch).unwrap();
            assert!(validate_hub_draft(&mut merged)
                .unwrap_err()
                .contains("must be a string"));
            let raw = json!({"hubs":{"work":patch}}).to_string();
            assert!(try_normalize_existing_config(Some(&raw))
                .unwrap_err()
                .contains("must be a string"));
        }
    }

    #[test]
    fn legacy_empty_token_loads_but_new_saves_require_a_valid_token() {
        let (_, hubs, _) = try_normalize_existing_config(Some(
            r#"{"hubs":{"work":{"url":"https://hub.example.com","authMode":"token","token":""}}}"#,
        ))
        .unwrap();
        let legacy = &hubs["work"];
        assert_eq!(legacy["token"], "");
        let admit = |base: &Value, patch: Value| {
            let merged = merge_hub_config(base, &patch).unwrap();
            admit_hub_config(base, merged, false, true, Some(HubProbeOutcome::Skipped))
                .map(|(config, _, _)| config)
        };
        for (base, patch) in [
            (legacy, json!({"user":"alice"})),
            (&Value::Null, json!({"url":legacy["url"],"token":""})),
        ] {
            assert!(admit(base, patch)
                .unwrap_err()
                .contains("token is required"));
        }
        let repaired = admit(legacy, json!({"token":"replacement"})).unwrap();
        assert_eq!(repaired["token"], "replacement");
        assert_eq!(
            merge_hub_config(&repaired, &json!({"token":""})).unwrap(),
            repaired
        );
    }

    #[test]
    fn hub_tokens_are_limited_by_encoded_bytes() {
        let mut token = "é".repeat(16 * 1024);
        for admitted in [true, false] {
            let mut config = json!({"authMode":"token","token":token,"url":"local://"});
            let raw = json!({"hubs":{"work":config}}).to_string();
            assert_eq!(try_normalize_existing_config(Some(&raw)).is_ok(), admitted);
            assert_eq!(validate_hub_draft(&mut config).is_ok(), admitted);
            assert_eq!(
                super::super::auth::HubAuth::new("token", Some(token.clone()), None, None).is_ok(),
                admitted
            );
            token.push('x');
        }
    }

    #[test]
    fn malformed_and_non_object_configs_are_rejected() {
        for raw in ["", "{", "[]", "null", "{\"hubs\":[]}"] {
            assert!(try_normalize_existing_config(Some(raw)).is_err(), "{raw}");
        }
    }
    #[test]
    fn normalization_folds_legacy_keys_without_emitting_them() {
        let raw = json!({"defaultHub":"work","hostHub":{"enabled":false},"defaultScope":"self","other":7,"hubs":{
            "work":{"natsUrl":"https://work.example.com","auth":"ToKeN","user":"bob","defaultScope":"workspace"},
            "personal":{"url":"https://personal.example.com","natsUrl":"https://old.example.com"}
        }});
        let (default, hubs, rest) = try_normalize_existing_config(Some(&raw.to_string())).unwrap();
        assert_eq!(default, "work");
        assert_eq!(
            hubs["work"],
            json!({"url":"https://work.example.com","authMode":"token","user":"bob","enabled":true,"trust":"untrusted"})
        );
        assert_eq!(hubs["personal"]["url"], "https://personal.example.com");
        assert_eq!(hubs["local"]["url"], "local://");
        assert_eq!(hubs["local"]["enabled"], true);
        for profile in hubs.values() {
            assert!(profile.get("natsUrl").is_none());
            assert!(profile.get("defaultScope").is_none());
        }
        assert_eq!(
            Value::Object(rest),
            json!({"host_hub":{"enabled":false,"trust":"untrusted"},"other":7})
        );
    }
    #[test]
    fn host_hub_patch_normalizes_aliases_and_admits_only_valid_listener_settings() {
        for (raw, port) in [
            (json!({"hostHub":{"port":0}}), 0),
            (
                json!({"hostHub":{"port":0},"host_hub":{"port":65535}}),
                65535,
            ),
        ] {
            let (_, _, rest) = try_normalize_existing_config(Some(&raw.to_string())).unwrap();
            assert!(!rest.contains_key("hostHub"));
            let (host, _) =
                apply_host_hub_patch(&rest["host_hub"], &json!({"enabled":true})).unwrap();
            assert_eq!(host["port"], port);
            assert_eq!(host["bind"], "0.0.0.0");
            assert_eq!(host["auth_mode"], "token");
            let token = host["token"].as_str().unwrap();
            assert_eq!(token.len(), 64);
            assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));
            assert_eq!(apply_host_hub_patch(&host, &json!({})).unwrap().0, host);
        }
        let (off, _) = apply_host_hub_patch(&Value::Null, &json!({"enabled":false})).unwrap();
        assert_eq!(off["port"], 4291);
        assert!(off["token"].is_null());
        assert_eq!(
            apply_host_hub_patch(&off, &json!({"enabled":true}))
                .unwrap()
                .0["auth_mode"],
            "token"
        );
        assert!(apply_host_hub_patch(&off, &json!({"auth_mode":"token"}))
            .unwrap()
            .0["token"]
            .is_string());
        for invalid in [
            json!({"port":65536}),
            json!({"port":-1}),
            json!({"port":"80"}),
            json!({"enabled":1}),
            json!({"bind":"?"}),
            json!({"auth_mode":"oidc"}),
            json!({"auth_mode":null}),
            json!({"token":42}),
            json!({"token":"bad token"}),
            json!({"token":"a".repeat(32 * 1024 + 1)}),
        ] {
            assert!(apply_host_hub_patch(&off, &invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn repair_and_normalize_choose_the_same_enabled_default() {
        for (hubs, expected) in [
            (json!({"a":{},"local":{}}), "local"),
            (json!({"b":{},"a":{},"local":{"disabled":true}}), "a"),
            (
                json!({"a":{"enabled":false},"local":{"disabled":true}}),
                "local",
            ),
            (json!({"a":{"enabled":false},"z":{"disabled":true}}), "a"),
            (
                json!({"work":{"natsUrl":"https://work.example.com"}}),
                "work",
            ),
            (
                json!({"work":{"url":"https://work.example.com","disabled":true}}),
                "local",
            ),
        ] {
            let mut config = json!({"default_hub":"missing","hubs":hubs});
            assert_eq!(
                try_normalize_existing_config(Some(&config.to_string()))
                    .unwrap()
                    .0,
                expected
            );
            repair_default_hub(&mut config);
            assert_eq!(config["default_hub"], expected);
        }
    }
    #[test]
    fn dual_default_hub_aliases_are_removed_from_rest() {
        for snake in ["work", "local"] {
            let raw = json!({
                "defaultHub":"work",
                "default_hub":snake,
                "hubs":{"local":{"url":"local://","authMode":"oidc"},"work":{"url":"local://","auth_mode":"token"}},
                "other":7
            })
            .to_string();
            let (default, hubs, rest) = try_normalize_existing_config(Some(&raw)).unwrap();
            assert_eq!(default, snake, "{raw}");
            assert_eq!(hubs.len(), 1);
            assert_eq!(hubs[snake]["authMode"], "none");
            assert_eq!(
                Value::Object(rest),
                json!({"other":7,"host_hub":{"trust":"untrusted"}})
            );
        }
    }
    #[test]
    fn normalization_validates_even_discarded_embedded_profiles() {
        for (patch, expected) in [
            (json!({"user":false}), "Invalid user for hub personal"),
            (json!({"auth_mode":"invalid"}), "Invalid auth mode: invalid"),
            (json!({"authMode":42}), "Auth mode must be a string"),
            (
                json!({"token":"bad token"}),
                "INVALID_INPUT: Invalid Hub token",
            ),
        ] {
            let raw = json!({"hubs":{"local":{"url":"local://"},"personal":patch}});
            assert_eq!(
                try_normalize_existing_config(Some(&raw.to_string())),
                Err(expected.into())
            );
        }
    }

    #[test]
    fn embedded_alias_with_remote_profile_survives_repeated_normalization() {
        let mut raw = json!({"default_hub":"work","hubs":{
            "personal":{"natsUrl":"local://","authMode":"token","user":null,"enabled":false},
            "work":{"url":"https://work.example.com"}
        }});
        repair_default_hub(&mut raw);
        let (default, hubs, rest) = try_normalize_existing_config(Some(&raw.to_string())).unwrap();
        assert_eq!(default, "work");
        assert_eq!(hubs.len(), 2);
        assert_eq!(hubs["personal"]["authMode"], "none");
        assert_eq!(hubs["personal"]["enabled"], false);
        raw["hubs"] = json!(hubs);
        assert_eq!(
            try_normalize_existing_config(Some(&raw.to_string())),
            Ok((default, hubs, rest))
        );
    }

    #[test]
    fn disabled_hub_alias_is_folded_into_enabled() {
        for (cfg, enabled) in [
            (json!({}), true),
            (json!({"enabled":true}), true),
            (json!({"enabled":false}), false),
            (json!({"disabled":false}), true),
            (json!({"disabled":true}), false),
            (json!({"enabled":true,"disabled":false}), true),
            (json!({"enabled":true,"disabled":true}), false),
            (json!({"enabled":false,"disabled":false}), false),
            (json!({"enabled":false,"disabled":true}), false),
        ] {
            let raw = json!({"hubs":{"work":cfg}}).to_string();
            let (_, hubs, _) = try_normalize_existing_config(Some(&raw)).unwrap();
            assert_eq!(hubs["work"]["enabled"], enabled, "{raw}");
            assert!(hubs["work"].get("disabled").is_none(), "{raw}");
        }
    }
    #[test]
    fn concurrent_mutations_preserve_all_updates() {
        let dir = PathBuf::from(std::env::var("HOME").expect("isolated HOME")).join(format!(
            "cito-config-lock-{}-{}",
            std::process::id(),
            crate::support::random_hex(6)
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        fs::write(&path, "0").unwrap();
        let mut workers = Vec::new();
        for _ in 0..8 {
            let path = path.clone();
            workers.push(std::thread::spawn(move || {
                for _ in 0..20 {
                    with_config_lock(&path, || {
                        let n: usize = fs::read_to_string(&path).unwrap().parse().unwrap();
                        std::thread::yield_now();
                        fs::write(&path, (n + 1).to_string()).map_err(|e| e.to_string())
                    })
                    .unwrap();
                }
            }));
        }
        for worker in workers {
            worker.join().unwrap();
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), "160");
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    #[ignore = "subprocess worker invoked by process_locks_serialize_updates"]
    fn config_lock_process_worker() {
        let path = PathBuf::from(std::env::var("CITO_CONFIG_LOCK_TEST_PATH").expect("worker path"));
        for _ in 0..25 {
            with_config_lock(&path, || {
                let n: usize = fs::read_to_string(&path).unwrap().parse().unwrap();
                std::thread::sleep(std::time::Duration::from_millis(1));
                fs::write(&path, (n + 1).to_string()).map_err(|e| e.to_string())
            })
            .unwrap();
        }
    }

    #[test]
    fn process_locks_serialize_updates() {
        let dir = PathBuf::from(std::env::var("HOME").expect("isolated HOME")).join(format!(
            "cito-process-lock-{}",
            crate::support::random_hex(6)
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("counter");
        fs::write(&path, "0").unwrap();
        let mut children = Vec::new();
        for _ in 0..4 {
            children.push(
                std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--ignored",
                        "config_lock_process_worker",
                        "--test-threads=1",
                    ])
                    .env("CITO_CONFIG_LOCK_TEST_PATH", &path)
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap(),
            );
        }
        let results: Vec<_> = children
            .into_iter()
            .map(|child| child.wait_with_output().unwrap())
            .collect();
        for result in results {
            assert!(
                result.status.success(),
                "{}: {} {}",
                result.status,
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
        }
        assert_eq!(fs::read_to_string(path).unwrap(), "100");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn dry_run_lock_does_not_create_paths() {
        let path = PathBuf::from(std::env::var("HOME").expect("isolated HOME"))
            .join(format!("cito-dry-{}", crate::support::random_hex(6)))
            .join("config.json");
        with_config_lock_mode(&path, true, || Ok(())).unwrap();
        assert!(!path.parent().unwrap().exists());
    }
}
