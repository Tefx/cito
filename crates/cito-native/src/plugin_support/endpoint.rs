use super::process::{discovery_root, same_user_process};
use super::{
    alive, env_value, error, expand, home, process_command, process_cwd, process_executable_path,
    process_identity, process_parent, raw_str_at, state, str_at, user_processes, Result,
};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

// Plugin-side process matching uses the current transport profile.
fn transport_plugins() -> Option<crate::plugins::LoadedPlugins> {
    let dir = crate::plugins::state_dir_from_env().ok()?;
    Some(crate::plugins::load_plugins_readonly(&dir))
}

/// Native profile entrypoints require a home directory, including for per-user
/// registrations that do not live under the provider's configurable root.
/// Check the effective request-over-process environment before resolving paths.
pub fn admit_plugin_request(req: &Value) -> Result<()> {
    if !req.is_object() {
        return Err("Plugin request must be an object".into());
    }
    if env_value(req, "HOME").is_none_or(|s| s.trim().is_empty()) {
        return Err("HOME must not be empty".into());
    }
    let path_key = |key: &str| key == "HOME" || crate::plugins::is_checked_cito_env_key(key);
    if let Some(vars) = req["env"].as_object() {
        for (key, value) in vars {
            if path_key(key) && value.as_str().is_none_or(|s| s.trim().is_empty()) {
                return Err(format!("{key} must not be empty"));
            }
        }
    }
    for (key, value) in std::env::vars_os() {
        if let Some(key) = key.to_str().filter(|k| path_key(k)) {
            if req["env"].get(key).is_none() {
                let value = value.to_str().ok_or_else(|| format!("Invalid {key}"))?;
                if value.trim().is_empty() {
                    return Err(format!("{key} must not be empty"));
                }
            }
        }
    }
    if req["state_dir"]
        .as_str()
        .is_some_and(|s| s.trim().is_empty())
    {
        return Err("state_dir must not be empty".into());
    }
    if req["op"] == "wake" && !req["process_identity"].is_null() {
        let endpoint = positive_pid(&req["endpoint_pid"]).ok_or("Missing wake endpoint PID")?;
        if pid(req) != Some(endpoint) || process_identity(endpoint)? != req["process_identity"] {
            return Err("Wake endpoint process identity changed".into());
        }
    }
    // A hook or a one-shot request can select a different profile from its launcher.
    PROCESS_PLUGINS.get_or_init(|| Some(crate::plugins::load_plugins_readonly(&state(req))));
    Ok(())
}

/// Walk only the caller's process lineage, stopping at either harness boundary.
pub fn endpoint_pid_walk(
    roots: Vec<u32>,
    depth: usize,
    matches: impl Fn(&str) -> bool,
) -> Vec<u32> {
    let mut found = Vec::new();
    let mut visited = std::collections::HashSet::new();
    let boundary = discovery_root();
    for mut pid in roots {
        for _ in 0..=depth {
            if pid <= 1 || !visited.insert(pid) {
                break;
            }
            let command = process_command(pid).ok();
            if command
                .as_deref()
                .is_some_and(|c| is_agent_harness(c) && !matches(c))
            {
                break;
            }
            found.push(pid);
            if Some(pid) == boundary || command.as_deref().is_some_and(&matches) {
                break;
            }
            let Some(parent) = process_parent(pid) else {
                break;
            };
            pid = parent;
        }
    }
    found
}

fn pid_key(key: &str) -> bool {
    key == "pid" || key.ends_with("_pid") || key.ends_with("Pid") || key.ends_with("PID")
}
fn positive_pid(value: &Value) -> Option<u32> {
    value
        .as_u64()
        .filter(|p| *p > 0 && *p <= i32::MAX as u64)
        .and_then(|p| u32::try_from(p).ok())
}

/// Caller claims take precedence over stdio transport process provenance.
pub fn caller_pid_hint(meta: &Value, include_transport: bool) -> Result<Option<u32>> {
    let mut pending = vec![(meta, 0usize, false)];
    let (mut caller, mut transport) = (None, None);
    let mut visited = 0;
    while let Some((value, depth, stdio)) = pending.pop() {
        visited += 1;
        if visited > 512 {
            return Err("INVALID_INPUT: Caller metadata is too complex".into());
        }
        if depth > 8 {
            continue;
        }
        match value {
            Value::Object(fields) => {
                for (key, value) in fields {
                    // The environment envelope is data, not a source of PID claims.
                    if stdio && key == "caller_env" {
                        continue;
                    }
                    if pid_key(key)
                        && !matches!(key.as_str(), "http_client_pid" | "parent_pid")
                        && !value.is_null()
                    {
                        let next = positive_pid(value)
                            .ok_or("INVALID_INPUT: Caller PID must be a positive process ID")?;
                        let claim = if stdio { &mut transport } else { &mut caller };
                        if claim.is_some_and(|previous| previous != next) {
                            return Err("INVALID_INPUT: Conflicting caller PID claims".into());
                        }
                        *claim = Some(next);
                    }
                    if value.is_object() || value.is_array() {
                        pending.push((value, depth + 1, stdio || key == "_stdio"));
                    }
                }
            }
            Value::Array(values) => {
                for value in values {
                    pending.push((value, depth + 1, stdio));
                }
            }
            _ => {}
        }
    }
    Ok(caller.or(if include_transport { transport } else { None }))
}

fn pid_metadata(req: &Value) -> Value {
    json!({"endpoint_pid":req["endpoint_pid"],"meta":req["meta"],"_meta":req["_meta"],"_stdio":req["_stdio"]})
}
pub fn caller_supplied_pid(req: &Value) -> Result<Option<u32>> {
    caller_pid_hint(&pid_metadata(req), false)
}
pub fn explicit_pid(req: &Value) -> Result<Option<u32>> {
    caller_pid_hint(&pid_metadata(req), true)
}
pub fn caller_pid_roots(req: &Value) -> Result<Vec<u32>> {
    if let Some(p) = explicit_pid(req)? {
        return Ok(vec![p]);
    }
    if let Some(p) = http_pid(req)? {
        return Ok(vec![p]);
    }
    if req["http_transport"] == true
        || [&req["meta"], &req["_meta"]]
            .iter()
            .any(|source| source["http_transport"] == true)
    {
        return Ok(vec![]);
    }
    // SAFETY: getppid only reads the current process's parent ID.
    Ok(vec![unsafe { libc::getppid() } as u32])
}

fn http_pid(req: &Value) -> Result<Option<u32>> {
    [req, &req["meta"], &req["_meta"]]
        .into_iter()
        .map(|v| &v["http_client_pid"])
        .find(|v| !v.is_null())
        .map(|value| {
            positive_pid(value).ok_or_else(|| "INVALID_INPUT: Invalid HTTP client PID".into())
        })
        .transpose()
}

pub fn pid(req: &Value) -> Option<u32> {
    explicit_pid(req)
        .ok()?
        .or_else(|| http_pid(req).ok().flatten())
}
pub fn verify(caller: &Value, req: &Value, alias: Option<&str>) -> Result<()> {
    let mismatch = |id: &str| caller["session_id"] != id && alias != Some(id);
    for meta in [&req["meta"], &req["_meta"]] {
        if str_at(meta, "expected_harness").is_some_and(|h| caller["harness"] != h)
            || raw_str_at(meta, "expected_session_id").is_some_and(mismatch)
        {
            return Err("Conflicting caller metadata".into());
        }
    }
    if raw_str_at(req, "explicit_session_id").is_some_and(mismatch) {
        return Err("Conflicting caller metadata".into());
    }
    Ok(())
}

fn same_user_ancestors(pid: u32) -> impl Iterator<Item = u32> {
    let root = discovery_root();
    let mut current = pid;
    std::iter::from_fn(move || {
        if Some(current) == root {
            return None;
        }
        let parent = process_parent(current)
            .filter(|p| *p > 1 && Some(*p) != root && same_user_process(*p))?;
        current = parent;
        Some(parent)
    })
    .take(16)
}

/// Same-user ancestry is bounded and stops when process inspection is unavailable.
pub fn has_harness_ancestor(pid: u32, matches: impl Fn(u32, &str) -> bool) -> bool {
    same_user_ancestors(pid)
        .any(|parent| process_command(parent).is_ok_and(|command| matches(parent, &command)))
}

/// Identify the nearest harness and its PID on the transport's own process lineage.
fn transport_owner_for(plugins: &crate::plugins::LoadedPlugins, pid: u32) -> Option<(&str, u32)> {
    if !same_user_process(pid) {
        return None;
    }
    std::iter::once(pid)
        .chain(same_user_ancestors(pid))
        .find_map(|pid| {
            let command = process_command(pid).ok()?;
            process_match_in(plugins, &command).map(|(harness, _)| (harness, pid))
        })
}

pub fn transport_owner_harness_for(
    plugins: &crate::plugins::LoadedPlugins,
    pid: u32,
) -> Option<&str> {
    transport_owner_for(plugins, pid).map(|(harness, _)| harness)
}

pub fn transport_owner(pid: u32) -> Option<(&'static str, u32)> {
    transport_owner_for(
        PROCESS_PLUGINS.get_or_init(transport_plugins).as_ref()?,
        pid,
    )
}

pub fn transport_owner_harness(pid: u32) -> Option<&'static str> {
    transport_owner(pid).map(|(harness, _)| harness)
}

pub fn expects_harness(req: &Value, harness: &str) -> bool {
    [&req["meta"], &req["_meta"]]
        .iter()
        .any(|source| str_at(source, "expected_harness") == Some(harness))
}

pub fn endpoint_identity_changed(
    req: &Value,
    current: &Value,
    matches: impl FnOnce(&str) -> bool,
) -> bool {
    !str_at(current, "command").is_some_and(matches)
        || str_at(current, "started_at").is_none()
        || (!req["process_identity"].is_null() && req["process_identity"] != *current)
}

/// Snapshot of a CLI endpoint registration, including the record's filesystem
/// identity and exact credentials. Compare snapshots from the same path after
/// rereading the record; independently check that the recorded process is live.
/// Use metadata from the open file that supplied the record, not a path stat.
#[derive(Clone, PartialEq, Eq)]
pub struct CliEndpointFence {
    inode: (u64, u64),
    modified: (i64, i64),
    changed: (i64, i64),
    pid: u32,
    started_at: String,
    port: std::num::NonZeroU16,
    token: String,
}

impl CliEndpointFence {
    /// Capture a validated registration. The provider still owns any
    /// additional process and credential admission checks.
    pub fn from_record(metadata: &fs::Metadata, record: &Value) -> Option<Self> {
        if !metadata.is_file() {
            return None;
        }
        Some(Self {
            inode: (metadata.dev(), metadata.ino()),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
            pid: positive_pid(&record["pid"])?,
            started_at: raw_str_at(record, "started_at")?.to_owned(),
            port: std::num::NonZeroU16::new(u16::try_from(record["port"].as_u64()?).ok()?)?,
            token: raw_str_at(record, "token")?.to_owned(),
        })
    }
}

// Process discovery runs in one-shot CLI/plugin invocations or at sidecar startup.
static PROCESS_PLUGINS: std::sync::OnceLock<Option<crate::plugins::LoadedPlugins>> =
    std::sync::OnceLock::new();

pub fn process_match(
    command: &str,
) -> Option<(&'static str, &'static crate::plugins::ProcessMatcher)> {
    process_match_in(
        PROCESS_PLUGINS.get_or_init(transport_plugins).as_ref()?,
        command,
    )
}

pub fn process_match_in<'a>(
    plugins: &'a crate::plugins::LoadedPlugins,
    command: &str,
) -> Option<(&'a str, &'a crate::plugins::ProcessMatcher)> {
    use crate::plugins::EntryPredicate::*;
    let (program, script) = process_entrypoint(command)?;
    let entry = script.unwrap_or(program);
    let name = Path::new(entry).file_name()?.to_str()?;
    plugins.process_matchers().find(|(_, m)| {
        let matches = match &m.entry {
            Name(n) => name == n,
            ProgramName(n) => script.is_none() && name == n,
            ScriptName(n) => script.is_some() && name == n,
            NamePrefix(n) => name.starts_with(n),
            PathSuffix(path) => script.is_none() && entry.ends_with(path),
            ProgramDirSuffix(suffix) => {
                script.is_none()
                    && Path::new(entry)
                        .parent()
                        .and_then(Path::to_str)
                        .is_some_and(|dir| dir.ends_with(suffix))
            }
        };
        matches
            && m.path_contains.as_ref().is_none_or(|s| entry.contains(s))
            && m.command_contains
                .as_ref()
                .is_none_or(|s| command.contains(s))
    })
}

pub fn agent_harness(command: &str) -> Option<&'static str> {
    process_match(command).map(|(harness, _)| harness)
}
pub fn is_agent_harness(command: &str) -> bool {
    agent_harness(command).is_some()
}

/// Resolve a provider CLI even when launched with the minimal LaunchServices PATH.
pub fn resolve_cli_binary(
    req: &Value,
    override_env: &str,
    bin_name: &str,
    extra_candidates: &[PathBuf],
) -> Option<PathBuf> {
    fn executable(path: &Path) -> bool {
        fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }

    if req["env"].get(override_env).is_none()
        && matches!(
            std::env::var(override_env),
            Err(std::env::VarError::NotUnicode(_))
        )
    {
        return None;
    }
    if let Some(path) = env_value(req, override_env).filter(|s| !s.trim().is_empty()) {
        let path = expand(req, &path);
        return executable(&path).then_some(path);
    }
    if let Some(harness) = agent_harness(bin_name) {
        for pid in user_processes().unwrap_or_default() {
            let Ok(command) = process_command(pid) else {
                continue;
            };
            if agent_harness(&command) != Some(harness) {
                continue;
            }
            let Some((program, script)) = process_entrypoint(&command) else {
                continue;
            };
            if Path::new(script.unwrap_or(program)).file_name() != Some(bin_name.as_ref()) {
                continue;
            }
            let path = match script {
                Some(script) if Path::new(script).is_absolute() => Some(PathBuf::from(script)),
                Some(script) => process_cwd(pid)
                    .ok()
                    .map(|cwd| Path::new(&cwd).join(script)),
                None => process_executable_path(pid),
            };
            if let Some(path) = path.filter(|p| executable(p)) {
                return Some(path);
            }
        }
    }
    if let Some(path) = extra_candidates.iter().find(|path| executable(path)) {
        return Some(path.clone());
    }
    let path = env_value(req, "PATH");
    let home = home(req);
    path.iter()
        .flat_map(std::env::split_paths)
        .chain([
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
            home.join(".local/bin"),
            home.join(".cargo/bin"),
            home.join(".bun/bin"),
        ])
        .map(|dir| dir.join(bin_name))
        .find(|path| executable(path))
}

/// Ignore inherited endpoint hints that cross a nearer harness boundary.
pub fn enclosing_endpoint_pid(hint: Option<u32>, parent: u32) -> u32 {
    enclosing_endpoint_pid_with(hint, parent, |pid| {
        process_command(pid).is_ok_and(|cmd| is_agent_harness(&cmd))
    })
}

pub fn enclosing_endpoint_pid_for(
    plugins: &crate::plugins::LoadedPlugins,
    hint: Option<u32>,
    parent: u32,
) -> u32 {
    enclosing_endpoint_pid_with(hint, parent, |pid| {
        process_command(pid).is_ok_and(|cmd| process_match_in(plugins, &cmd).is_some())
    })
}

pub fn enclosing_endpoint_pid_with(
    hint: Option<u32>,
    parent: u32,
    is_endpoint: impl Fn(u32) -> bool,
) -> u32 {
    let root = discovery_root();
    let hint = hint.filter(|p| alive(*p) && same_user_process(*p));
    let mut current = parent;
    for _ in 0..16 {
        if Some(current) == hint {
            return current;
        }
        if Some(current) == root || !same_user_process(current) {
            break;
        }
        if is_endpoint(current) {
            return current;
        }
        let Some(next) = process_parent(current).filter(|p| *p > 1) else {
            break;
        };
        current = next;
    }
    // A live PID from an inherited environment may now belong to an unrelated
    // invocation. Only a hint encountered on the actual lineage is authoritative.
    parent
}

/// A successful bridge exchange alone cannot establish that its PID still owns
/// the endpoint. Preserve the distinction between a closed PID and a live one
/// whose identity could not be sampled.
pub fn probe_process_identity(p: u32) -> std::result::Result<Value, Value> {
    process_identity(p).map_err(|_| if alive(p) {
        json!({"ok":true,"status":"transient_error","reason":"Endpoint process identity is unavailable"})
    } else {
        json!({"ok":true,"status":"closed_definitive","reason":"Endpoint process is closed"})
    })
}
pub fn remember_process(mut caller: Value) -> Value {
    if let Some(pid) = caller["endpoint_pid"]
        .as_u64()
        .and_then(|p| u32::try_from(p).ok())
        .filter(|p| *p > 0)
    {
        if let Ok(identity) = process_identity(pid) {
            caller["process_identity"] = identity;
        }
    }
    caller
}
pub fn has_generic_session_mismatch(req: &Value, actual_sid: &str, alias: Option<&str>) -> bool {
    ["meta", "_meta"]
        .iter()
        .all(|key| str_at(&req[key], "expected_harness").is_none())
        && ["meta", "_meta"].iter().any(|key| {
            raw_str_at(&req[key], "expected_session_id")
                .is_some_and(|id| id != actual_sid && alias != Some(id))
        })
}
// Concrete plugins validate their own session binding after the shared cache and
// process checks, before request metadata fences. The host owns cache storage.
pub fn cached_caller(
    req: &Value,
    harness: &str,
    session_hint: Option<&str>,
    alias: Option<&str>,
    matches_command: impl FnOnce(&str) -> bool,
    check_binding: impl FnOnce(&Value) -> std::result::Result<(), Value>,
) -> std::result::Result<Option<Value>, Value> {
    if req["require_open"] != false || req["cached_caller"].is_null() {
        return Ok(None);
    }
    let cached = &req["cached_caller"];
    if !cached.is_object() || cached["harness"] != harness {
        return Err(error(
            "INVALID_INPUT",
            "Cached caller harness does not match the plugin",
        ));
    }
    let session = raw_str_at(cached, "session_id")
        .ok_or_else(|| error("INVALID_INPUT", "Cached session identity is missing"))?;
    let pid = pid(req)
        .ok_or_else(|| error("BINDING_REQUIRED", "Cached caller requires an endpoint PID"))?;
    let current = process_identity(pid).map_err(|e| error("BINDING_REQUIRED", e))?;
    if !matches_command(
        str_at(&current, "command")
            .ok_or_else(|| error("BINDING_REQUIRED", "Endpoint command is unavailable"))?,
    ) {
        return Err(error(
            "BINDING_REQUIRED",
            "Cached endpoint process command does not match the plugin",
        ));
    }
    if cached["endpoint_pid"].as_u64() != Some(u64::from(pid)) {
        return Err(error(
            "INVALID_INPUT",
            "Cached caller endpoint PID does not match",
        ));
    }
    let previous = &cached["process_identity"];
    if str_at(previous, "command").is_none() || str_at(previous, "started_at").is_none() {
        return Err(error(
            "BINDING_REQUIRED",
            "Cached endpoint process identity is missing; resolve it while available",
        ));
    }
    if previous["command"] != current["command"] || previous["started_at"] != current["started_at"]
    {
        return Err(error(
            "BINDING_REQUIRED",
            "Cached endpoint process command or start time changed",
        ));
    }
    check_binding(cached)?;
    // A generic session fence can name another provider. Stale process bindings
    // and unfenced cache misses must let the host continue provider discovery.
    if session_hint.is_none() && has_generic_session_mismatch(req, session, alias) {
        return Err(error("BINDING_REQUIRED", "Caller session mismatch"));
    }
    verify(cached, req, alias).map_err(|e| error("INVALID_INPUT", e))?;
    if session_hint.map(|s| s != session).unwrap_or(false) {
        return Err(error("INVALID_INPUT", "Conflicting caller metadata"));
    }
    Ok(Some(cached.clone()))
}
// Native process inspection preserves argv with NUL separators. Plain command
// lines are accepted for process-list fixtures; later arguments never identify an app.
pub fn process_arguments(command: &str) -> impl Iterator<Item = &str> {
    // An empty argv entry can be a flag value. Only fold whitespace in plain fixtures.
    let argv = command.contains('\0');
    command
        .split_terminator(move |c: char| if argv { c == '\0' } else { c.is_whitespace() })
        .filter(move |word| argv || !word.is_empty())
}
pub fn process_entrypoint(command: &str) -> Option<(&str, Option<&str>)> {
    let mut words = process_arguments(command);
    let program = words.next()?.trim_matches(['\'', '"']);
    let basename = Path::new(program).file_name()?.to_str()?;
    if matches!(basename, "node" | "nodejs" | "bun" | "deno") {
        while let Some(word) = words.next() {
            if matches!(
                word,
                "-" | "-e" | "--eval" | "-p" | "--print" | "--run" | "-pe" | "-ep"
            ) || word.starts_with("--run=")
                || word.starts_with("--eval=")
                || word.starts_with("--print=")
            {
                return None;
            }
            if matches!(
                word,
                "-r" | "--require"
                    | "--import"
                    | "--loader"
                    | "--experimental-loader"
                    | "-C"
                    | "--conditions"
                    | "--env-file"
                    | "--env-file-if-exists"
                    | "--title"
                    | "--inspect-port"
                    | "--debug-port"
                    | "--inspect-publish-uid"
                    | "--watch-path"
                    | "--input-type"
                    | "--experimental-default-type"
                    | "--experimental-specifier-resolution"
                    | "--config-file"
                    | "--experimental-config-file"
                    | "--experimental-policy"
                    | "--policy-integrity"
                    | "--disable-warning"
                    | "--disable-proto"
                    | "--dns-result-order"
                    | "--redirect-warnings"
                    | "--unhandled-rejections"
                    | "--trace-require-module"
                    | "--trace-event-categories"
                    | "--trace-event-file-pattern"
                    | "--diagnostic-dir"
                    | "--max-old-space-size"
                    | "--max-semi-space-size"
                    | "--stack-trace-limit"
                    | "--max-http-header-size"
                    | "--v8-pool-size"
                    | "--icu-data-dir"
                    | "--openssl-config"
                    | "--allow-fs-read"
                    | "--allow-fs-write"
                    | "--snapshot-blob"
                    | "--localstorage-file"
                    | "--report-dir"
                    | "--report-directory"
                    | "--report-signal"
                    | "--report-filename"
                    | "--cpu-prof-dir"
                    | "--cpu-prof-name"
                    | "--cpu-prof-interval"
                    | "--heap-prof-dir"
                    | "--heap-prof-name"
                    | "--heap-prof-interval"
                    | "--heapsnapshot-signal"
                    | "--test-reporter"
                    | "--test-reporter-destination"
                    | "--test-name-pattern"
                    | "--test-timeout"
            ) {
                words.next()?;
                continue;
            }
            if matches!(basename, "bun" | "deno") && word == "run" {
                continue;
            }
            if word == "--" {
                return Some((program, Some(words.next()?.trim_matches(['\'', '"']))));
            }
            if !word.starts_with('-') {
                return Some((program, Some(word.trim_matches(['\'', '"']))));
            }
        }
        None
    } else {
        Some((program, None))
    }
}

#[cfg(test)]
mod tests {
    use super::super::random_uuid_v4;
    use super::*;

    #[test]
    fn cli_binary_explicit_override_is_fail_closed_and_fallbacks_are_ordered() {
        let root = std::env::temp_dir().join(random_uuid_v4());
        let bin = "sample-cli";
        let extra = root.join("extra");
        let path = root.join("path").join(bin);
        let user = root.join(".cargo/bin").join(bin);
        for file in [&extra, &path, &user] {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, b"#!/bin/sh\n").unwrap();
            fs::set_permissions(file, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let mut req =
            json!({"env":{"SAMPLE_OVERRIDE":user,"PATH":path.parent(),"HOME":root.to_path_buf()}});
        let lookup = |req: &Value| {
            resolve_cli_binary(req, "SAMPLE_OVERRIDE", bin, std::slice::from_ref(&extra))
        };
        assert_eq!(lookup(&req), Some(user.clone()));
        req["env"]["SAMPLE_OVERRIDE"] = json!(root.join("missing"));
        assert_eq!(lookup(&req), None);
        fs::set_permissions(&user, fs::Permissions::from_mode(0o600)).unwrap();
        req["env"]["SAMPLE_OVERRIDE"] = json!(user);
        assert_eq!(lookup(&req), None);
        fs::set_permissions(&user, fs::Permissions::from_mode(0o700)).unwrap();
        req["env"]["SAMPLE_OVERRIDE"] = json!(" ");
        assert_eq!(lookup(&req), Some(extra.clone()));
        fs::remove_file(&extra).unwrap();
        assert_eq!(lookup(&req), Some(path.clone()));
        fs::remove_file(path).unwrap();
        assert_eq!(lookup(&req), Some(user));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cli_binary_tilde_override_is_expanded_and_fail_closed() {
        let root = std::env::temp_dir().join(random_uuid_v4());
        fs::create_dir(&root).unwrap();
        let bin = root.join("sample-cli");
        let fallback = root.join("fallback");
        for path in [&bin, &fallback] {
            fs::write(path, b"#!/bin/sh\n").unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let mut req = json!({"env":{"HOME":root,"SAMPLE_OVERRIDE":"~/sample-cli"}});
        let lookup = |req: &Value| {
            resolve_cli_binary(
                req,
                "SAMPLE_OVERRIDE",
                "sample-cli",
                std::slice::from_ref(&fallback),
            )
        };
        assert_eq!(lookup(&req), Some(bin.clone()));
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(lookup(&req), None);
        req["env"]["SAMPLE_OVERRIDE"] = json!("~/missing");
        assert_eq!(lookup(&req), None);
        req["env"]["SAMPLE_OVERRIDE"] = json!("~");
        assert_eq!(lookup(&req), None); // HOME is a directory, not an executable file.
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pid_metadata_separates_transport_and_caller_claims() -> Result<()> {
        let transport = json!({"_meta":{"_stdio":{"endpoint_pid":101}}});
        assert_eq!(explicit_pid(&transport)?, Some(101));
        assert_eq!(caller_supplied_pid(&transport)?, None);
        assert_eq!(caller_pid_roots(&transport)?, vec![101]);
        for envelope in ["meta", "_meta"] {
            let mut request = json!({});
            request[envelope] = json!({"http_transport":true});
            assert!(caller_pid_roots(&request)?.is_empty());
            request[envelope]["http_client_pid"] = json!(202);
            assert_eq!(caller_pid_roots(&request)?, vec![202]);
            request["http_client_pid"] = json!(303);
            assert_eq!(caller_pid_roots(&request)?, vec![303]);
            request["endpoint_pid"] = json!(404);
            assert_eq!(caller_pid_roots(&request)?, vec![404]);
        }
        for key in ["pid", "endpoint_pid", "bridgePid", "bridgePID"] {
            let mut request = transport.clone();
            request["_meta"]["nested"] = json!([{key:202}]);
            assert_eq!(caller_supplied_pid(&request)?, Some(202));
            assert_eq!(caller_pid_roots(&request)?, vec![202]);
        }
        for value in [json!(0), json!(-1), json!("101"), json!(u64::MAX)] {
            assert!(caller_pid_hint(&json!({"nested":[{"pid":value}]}), true).is_err());
        }
        assert!(caller_pid_hint(&json!({"pid":101,"nested":{"bridgePID":202}}), true).is_err());
        Ok(())
    }

    #[test]
    fn cli_endpoint_fence_rejects_rotation_with_the_same_process_identity() {
        use std::io::Read;
        let root = std::env::temp_dir().join(random_uuid_v4());
        let path = root.join("endpoint.json");
        let pid = std::process::id();
        let identity = process_identity(pid).unwrap();
        let record = json!({"pid":pid,"started_at":identity["started_at"],"port":1010,"token":"opaque token"});
        let publish = |record: &Value| {
            super::super::atomic_write(&path, record.to_string().as_bytes()).unwrap();
        };
        let read = || {
            let mut file = fs::File::open(&path).unwrap();
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).unwrap();
            let value = serde_json::from_slice(&bytes).unwrap();
            (file.metadata().unwrap(), value)
        };
        publish(&record);
        let (metadata, decoded) = read();
        let snapshot = CliEndpointFence::from_record(&metadata, &decoded).unwrap();
        let current = || {
            let (metadata, decoded) = read();
            CliEndpointFence::from_record(&metadata, &decoded)
        };
        assert!(current().as_ref() == Some(&snapshot));
        for (key, value) in [("port", json!(1011)), ("token", json!("opaque token "))] {
            let mut rotated = record.clone();
            rotated[key] = value;
            // Credential rotation is visible even when record metadata is unchanged.
            assert!(CliEndpointFence::from_record(&metadata, &rotated).as_ref() != Some(&snapshot));
            publish(&rotated);
            let request = json!({"process_identity":identity});
            assert!(!endpoint_identity_changed(
                &request,
                &process_identity(pid).unwrap(),
                |_| true
            ));
            assert!(current().is_some_and(|fence| fence != snapshot));
        }
        publish(&record); // Identical credentials do not make a new file the old registration.
        assert!(current().is_some_and(|fence| fence != snapshot));
        let mut invalid = record;
        invalid["port"] = json!(0);
        publish(&invalid);
        assert!(current().is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inherited_hint_cannot_select_an_unrelated_live_process_or_stale_invocation() {
        let pid = std::process::id();
        let parent = process_parent(pid).unwrap();
        assert_eq!(
            enclosing_endpoint_pid_with(Some(pid), parent, |_| false),
            parent
        );
        let identity = process_identity(pid).unwrap();
        let mut req = json!({"op":"wake","endpoint_pid":pid,"process_identity":identity});
        assert!(!endpoint_identity_changed(&req, &identity, |_| true));
        req["process_identity"]["started_at"] = json!("previous");
        assert!(endpoint_identity_changed(&req, &identity, |_| true));
        assert!(admit_plugin_request(&req)
            .unwrap_err()
            .contains("identity changed"));
        req["endpoint_pid"] = Value::Null;
        assert!(admit_plugin_request(&req).is_err());
        assert!(caller_pid_roots(&json!({"http_client_pid":0})).is_err());
        assert_eq!(
            super::pid(&json!({"http_client_pid":pid,"endpoint_pid":0})),
            None
        );
    }

    #[test]
    fn interpreter_entrypoint_ignores_loader_values_and_rejects_eval() {
        for option in [
            "--title",
            "--conditions",
            "-C",
            "--env-file",
            "--inspect-port",
            "--watch-path",
            "--max-old-space-size",
        ] {
            for value in ["/tmp/decoy.js", ""] {
                let command = format!("node\0{option}\0{value}\0--title=ignored\0/real.js\0");
                assert_eq!(
                    process_entrypoint(&command),
                    Some(("node", Some("/real.js")))
                );
            }
        }
        assert_eq!(process_entrypoint("node --run start /decoy.js"), None);
        assert_eq!(process_entrypoint("node - /decoy.js"), None);
        assert_eq!(process_entrypoint("/Applications/Runtime Tools/node\0--require\0/tmp/preload with spaces.js\0/Users/alice/Agent Tools/example.mjs\0--session\0other\0"), Some(("/Applications/Runtime Tools/node", Some("/Users/alice/Agent Tools/example.mjs"))));
        assert_eq!(
            process_entrypoint("/Applications/Agent Tools/agent\0--flag\0"),
            Some(("/Applications/Agent Tools/agent", None))
        );
        assert_eq!(process_entrypoint("node\0-e\0/tmp/fake script.js\0"), None);
        assert_eq!(process_entrypoint("node --require /tmp/preload.js --experimental-strip-types /tmp/program.js --session other"), Some(("node", Some("/tmp/program.js"))));
        assert_eq!(process_entrypoint("node -e /tmp/program.js"), None);
        assert_eq!(
            process_entrypoint("bun run -- /tmp/program.js"),
            Some(("bun", Some("/tmp/program.js")))
        );
    }
}
