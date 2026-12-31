use super::profile::expand_home_dir;
use crate::core::http_boundary::strict_url;
use crate::core::primitives::{reserved_cli_flag, validate_harness_id};
use serde_json::Value;
use std::collections::HashSet;
use std::ffi::{CString, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::{env, fs};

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
    pub(super) fn parse(v: &Value) -> Result<Self, String> {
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
    pub(super) fn is_agent(&self) -> bool {
        matches!(self.kind.as_str(), "agent" | "agent-harness")
    }

    pub(in crate::core) fn supports_badges(&self) -> bool {
        self.is_agent() && !self.channel.badges_disabled
    }

    pub(crate) fn scoped_field(&self, scope: &str, key: &str) -> Option<&Value> {
        scoped_field(&self.fields, scope, key)
    }

    pub(crate) fn command_is_executable_in(&self, dir: &Path) -> bool {
        self.command
            .first()
            .is_some_and(|cmd| valid_plugin_command_in(dir, cmd))
    }
}

fn scoped_field<'a>(fields: &'a [Value], scope: &str, key: &str) -> Option<&'a Value> {
    fields
        .iter()
        .find(|field| field["scope"] == scope && field["key"] == key)
}

fn is_effectively_executable(path: &Path) -> bool {
    if !fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
        return false;
    }
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: path owns a live NUL-terminated string; faccessat does not retain it.
    unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::X_OK, libc::AT_EACCESS) == 0 }
}

/// Share the preflight and spawn lookup. Absolute paths avoid applying the
/// plugin working directory twice when the descriptor itself uses a relative path.
pub(super) fn resolve_plugin_command(
    dir: &Path,
    cmd: &str,
    path_override: Option<&OsStr>,
) -> Result<PathBuf, String> {
    let dir = std::path::absolute(dir).map_err(|error| error.to_string())?;
    let resolved = if cmd.starts_with('~') {
        let path = expand_home_dir(cmd, "plugin command", None)?;
        is_effectively_executable(&path).then_some(path)
    } else if cmd.contains('/') {
        let path = dir.join(cmd);
        is_effectively_executable(&path).then_some(path)
    } else {
        let inherited = env::var_os("PATH");
        let default = if cfg!(target_os = "macos") {
            "/usr/bin:/bin:/usr/sbin:/sbin"
        } else {
            "/bin:/usr/bin"
        };
        let path = path_override
            .or(inherited.as_deref())
            .unwrap_or(OsStr::new(default));
        env::split_paths(path)
            .map(|path| dir.join(path).join(cmd))
            .find(|path| is_effectively_executable(path))
    };
    resolved.ok_or_else(|| format!("Plugin command is not executable: {cmd}"))
}

fn valid_plugin_command_in(dir: &Path, cmd: &str) -> bool {
    resolve_plugin_command(dir, cmd, None).is_ok()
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

pub(in crate::core) fn read_manifest(dir: &Path) -> Result<Value, String> {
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

pub(in crate::core) fn parse_manifest(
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
            let declared = reference
                .as_str()
                .is_some_and(|name| scoped_field(&fields, scope, name).is_some());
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
    if setup_guide_url.is_some_and(|raw| strict_url(raw).is_none_or(|url| url.scheme() != "https"))
    {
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
