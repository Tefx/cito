use crate::support::*;
use cito_native::is_valid_transcript_uuid;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Read, Seek, SeekFrom, Write};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

mod setup;
#[cfg(test)]
mod tests;
use setup::{setup, EVENTS};
fn matches_process(command: &str) -> bool {
    agent_harness(command) == Some("claude")
}
enum InteractiveCommand {
    Terminal,
    Desktop,
}

impl InteractiveCommand {
    fn is_attached(&self, pid: u32) -> bool {
        match self {
            Self::Terminal => process_has_tty(pid),
            Self::Desktop => true,
        }
    }
}

fn desktop_provenance(req: &Value, p: u32, row: Option<&Value>) -> bool {
    if let Some(row) = row {
        return desktop_session_row_allowed(row);
    }
    env_value(req, "CLAUDE_CODE_ENTRYPOINT").as_deref() == Some("claude-desktop")
        || read_json(&binding_path(req, p)).is_ok_and(|binding| {
            binding["entrypoint"] == "claude-desktop"
                && str_at(&binding, "start")
                    .is_some_and(|start| process_start(p).as_deref() == Some(start))
        })
}

fn claude_arguments(command: &str) -> impl Iterator<Item = &str> {
    let mut args = process_arguments(command);
    args.next(); // argv[0] is the executable, not a Claude subcommand.
    if let Some((_, Some(script))) = process_entrypoint(command) {
        // A script invocation has a runtime prefix; the entrypoint finder
        // already handles runtime flags and identifies the exact argv entry.
        args.find(|arg| std::ptr::eq(arg.trim_matches(['\'', '"']), script));
    }
    args
}

fn is_bg_spare(args: &[&str]) -> bool {
    args.first() == Some(&"bg-spare")
        || args
            .iter()
            .any(|arg| *arg == "--bg-spare" || arg.starts_with("--bg-spare="))
}

fn claimed_bg_session_id(row: &Value) -> Option<String> {
    if row["kind"] != "bg"
        || row["spare"] == true
        || session_row_is_parked(row)
        || raw_str_at(row, "jobId").is_none_or(|id| id.trim().is_empty())
    {
        return None;
    }
    validate_session(raw_str_at(row, "sessionId")?).ok()
}

fn claude_parent(p: u32, subcommand: &str) -> Option<u32> {
    let parent = process_parent(p).filter(|&pid| same_user_process(pid))?;
    let command = process_command(parent).ok()?;
    (matches_process(&command) && claude_arguments(&command).next() == Some(subcommand))
        .then_some(parent)
}

fn classify_interactive_command(
    req: &Value,
    p: u32,
    command: &str,
) -> std::result::Result<InteractiveCommand, &'static str> {
    let args: Vec<_> = claude_arguments(command).collect();
    if args
        .iter()
        .any(|arg| matches!(*arg, "-p" | "--print" | "--bare"))
    {
        return Err("non-interactive flag (-p/--print/--bare)");
    }
    if args
        .first()
        .is_some_and(|arg| matches!(*arg, "daemon" | "bg-pty-host"))
    {
        return Err("internal Claude daemon/host process");
    }
    let row = claude_session_raw(req, p);
    if let Some(row) = &row {
        if row["spare"] == true {
            return Err("unclaimed spare Claude process");
        }
        if session_row_is_parked(row) {
            return Err("session is parked (parkedJobId)");
        }
    }
    let harness_ancestor =
        |ancestor, command: &str| is_agent_harness(command) || live_bridge(req, "claude", ancestor);
    if is_bg_spare(&args) {
        if row.as_ref().and_then(claimed_bg_session_id).is_none() {
            return Err("unclaimed Claude bg-spare process");
        }
        let host =
            claude_parent(p, "bg-pty-host").ok_or("bg-spare without claude bg-pty-host parent")?;
        let daemon =
            claude_parent(host, "daemon").ok_or("bg-spare without claude daemon ancestor")?;
        // Skip only the verified wrappers and their optional Claude origin.
        let origin = process_parent(daemon).filter(|&parent| {
            same_user_process(parent)
                && process_command(parent).is_ok_and(|command| matches_process(&command))
        });
        if has_harness_ancestor(origin.unwrap_or(daemon), harness_ancestor) {
            return Err("descendant of an active agent harness");
        }
        if !process_has_tty(p) {
            return Err("no TTY and no claude-desktop provenance");
        }
        return Ok(InteractiveCommand::Terminal);
    }
    if has_harness_ancestor(p, harness_ancestor) {
        return Err("descendant of an active agent harness");
    }
    let hosted_argv = args.iter().any(|arg| {
        matches!(*arg, "--output-format=stream-json" | "--args-from-env")
            || arg.starts_with("--args-from-env=")
    }) || args
        .windows(2)
        .any(|w| w == ["--output-format", "stream-json"]);
    if hosted_argv {
        return desktop_provenance(req, p, row.as_ref())
            .then_some(InteractiveCommand::Desktop)
            .ok_or("hosted argv without claude-desktop provenance");
    }
    if !process_has_tty(p) && desktop_provenance(req, p, row.as_ref()) {
        return Ok(InteractiveCommand::Desktop);
    }
    Ok(InteractiveCommand::Terminal)
}

fn interactive_command_or_desktop(
    req: &Value,
    p: u32,
    command: &str,
) -> Option<InteractiveCommand> {
    classify_interactive_command(req, p, command).ok()
}

fn interactive_rejection(req: &Value, p: u32) -> Option<&'static str> {
    let Ok(command) = process_command(p) else {
        return Some("process command unavailable");
    };
    if !matches_process(&command) {
        return Some("parent process is not Claude Code");
    }
    match classify_interactive_command(req, p, &command) {
        Err(reason) => Some(reason),
        Ok(kind) => (!kind.is_attached(p)).then_some("no TTY and no claude-desktop provenance"),
    }
}

fn interactive_candidate(req: &Value, p: u32) -> bool {
    interactive_rejection(req, p).is_none()
}

fn debug_enabled(req: &Value) -> bool {
    env_value(req, "CITO_DEBUG").is_some_and(|value| {
        let value = value.trim();
        ["1", "true", "yes"]
            .iter()
            .any(|enabled| value.eq_ignore_ascii_case(enabled))
    })
}
fn queue(req: &Value, sid: &str) -> Result<PathBuf> {
    Ok(state(req)
        .join("claude/wakes")
        .join(format!("{}.jsonl", validate_session(sid)?)))
}
fn queue_lock(req: &Value, sid: &str) -> Result<FileLock> {
    let path = queue(req, sid)?.with_extension("lock");
    FileLock::acquire(&path)
}
fn append_wake(req: &Value, sid: &str, wake: &Value, deadline: Option<u64>) -> Result<WakeRoute> {
    let batch = str_at(wake, "batch_id").ok_or("Batch ID is required")?;
    wake["text"].as_str().ok_or("Wake text is required")?;
    let _lock = queue_lock(req, sid)?;
    if let Some(route) = receipt_route(&receipts(req, sid)?.1, batch) {
        return Ok(route);
    }
    if already_queued(req, sid, batch)? {
        return Ok(WakeRoute::Queued { appended: false });
    }
    if expired(deadline) {
        return Ok(WakeRoute::Expired);
    }
    let row = queue_row(wake);
    let tracked = wake_requires_db(&row);
    let row = format!("{row}\n");
    if !tracked {
        make_standalone_room(req, sid, row.len())?;
    }
    let path = queue(req, sid)?;
    let mut f = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| e.to_string())?;
    let mut separator = "";
    if f.metadata().map_err(|e| e.to_string())?.len() > 0 {
        f.seek(SeekFrom::End(-1)).map_err(|e| e.to_string())?;
        let mut b = [0];
        f.read_exact(&mut b).map_err(|e| e.to_string())?;
        if b[0] != b'\n' {
            separator = "\n";
        }
    }
    let row = format!("{separator}{row}");
    if expired(deadline) {
        return Ok(WakeRoute::Expired);
    }
    // Once writing starts, even a failed write or sync may have queued bytes.
    if f.write_all(row.as_bytes())
        .and_then(|()| f.sync_all())
        .is_err()
    {
        return Ok(WakeRoute::Unknown);
    }
    Ok(WakeRoute::Queued { appended: true })
}
fn wake_queue_paths(req: &Value, sid: &str) -> Result<Vec<PathBuf>> {
    let path = queue(req, sid)?;
    let prefix = format!(
        "{}.draining-",
        path.file_name()
            .ok_or("Invalid queue path")?
            .to_string_lossy()
    );
    let mut paths = Vec::new();
    for entry in
        fs::read_dir(path.parent().ok_or("Invalid queue path")?).map_err(|e| e.to_string())?
    {
        let entry = entry.map_err(|e| e.to_string())?;
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            paths.push(entry.path());
        }
    }
    paths.sort();
    paths.push(path);
    Ok(paths)
}
const STANDALONE_LIMIT: usize = 128;
const STANDALONE_BYTE_LIMIT: usize = 8 * 1024 * 1024;

fn queue_row(wake: &Value) -> Value {
    let signals = wake["signals"].as_array();
    let tracked =
        signals.is_some_and(|signals| signals.iter().any(|s| raw_str_at(s, "hub").is_some()));
    json!({"batch_id":wake["batch_id"],"content":wake["text"],"wake":wake["wake"]!=false,"created_at_ms":now_ms(),"expected_ack_count":signals.map_or(1, |signals| signals.len().max(1)),"tracked":tracked})
}

fn immediate_wake_allowed(req: &Value, sid: &str, wake: &Value) -> bool {
    if wake["wake"] == false {
        return false;
    }
    let mut row = queue_row(wake);
    row["ack_session"] = json!(sid);
    !check_hook_wakes(req, vec![row]).0.is_empty()
}

// Called under the queue lock. Keep undelivered rows; only reclaim older
// output markers when a new standalone delivery needs space.
fn make_standalone_room(req: &Value, sid: &str, new_bytes: usize) -> Result<()> {
    if new_bytes > STANDALONE_BYTE_LIMIT {
        return Err("Standalone Claude wake exceeds 8 MiB".into());
    }
    let mut count = 1;
    let mut total_bytes = new_bytes;
    let mut delivered = Vec::new();
    for path in wake_queue_paths(req, sid)? {
        let Some(bytes) = read_optional_bytes(&path)? else {
            continue;
        };
        for line in bytes
            .split_inclusive(|&b| b == b'\n')
            .filter(|line| line.ends_with(b"\n"))
        {
            if let Ok(row) = serde_json::from_slice::<Value>(line) {
                if let Some(batch) = str_at(&row, "batch_id")
                    .filter(|_| !wake_requires_db(&row) && row["content"].is_string())
                {
                    count += 1;
                    total_bytes += line.len();
                    if row["output_delivered"] == true {
                        delivered.push((
                            row["created_at_ms"].as_u64(),
                            batch.to_owned(),
                            line.len(),
                        ));
                    }
                }
            }
        }
    }
    let fits = |count, bytes| count <= STANDALONE_LIMIT && bytes <= STANDALONE_BYTE_LIMIT;
    if fits(count, total_bytes) {
        return Ok(());
    }
    delivered.sort_by_key(|row| row.0);
    let mut ids = HashSet::new();
    for (_, batch, bytes) in &delivered {
        ids.insert((sid, batch.as_str()));
        count -= 1;
        total_bytes -= bytes;
        if fits(count, total_bytes) {
            return rewrite_wakes(req, sid, &ids, true, true);
        }
    }
    Err("Standalone Claude wake queue is full".into())
}

fn already_queued(req: &Value, sid: &str, batch: &str) -> Result<bool> {
    for path in wake_queue_paths(req, sid)? {
        if read_optional_bytes(&path)?.is_some_and(|bytes| {
            bytes
                .split_inclusive(|&b| b == b'\n')
                .filter(|line| line.ends_with(b"\n"))
                .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
                .any(|row| str_at(&row, "batch_id") == Some(batch))
        }) {
            return Ok(true);
        }
    }
    Ok(false)
}
fn drain_wakes(req: &Value, sessions: &[&str]) -> Result<Vec<Value>> {
    // Snapshot under both identity locks; output and ACK continuation retire rows later.
    let mut lock_sessions = sessions.to_vec();
    lock_sessions.sort_unstable();
    lock_sessions.dedup();
    let _locks = lock_sessions
        .iter()
        .map(|sid| queue_lock(req, sid))
        .collect::<Result<Vec<_>>>()?;
    let mut paths = vec![];
    for sid in sessions {
        paths.extend(
            wake_queue_paths(req, sid)?
                .into_iter()
                .map(|path| ((*sid).to_owned(), path)),
        );
    }
    let mut rows = vec![];
    let mut seen = HashSet::new();
    for (source_session, p) in paths {
        let Some(bytes) = read_optional_bytes(&p)? else {
            continue;
        };
        for line in bytes.split_inclusive(|&byte| byte == b'\n') {
            if !line.ends_with(b"\n") {
                break;
            }
            if let Ok(mut v) = serde_json::from_slice::<Value>(line) {
                if let (Some(id), Some(_)) = (str_at(&v, "batch_id"), v["content"].as_str()) {
                    if seen.insert((source_session.clone(), id.to_string())) {
                        v["ack_session"] = json!(source_session);
                        rows.push(v)
                    }
                }
            }
        }
    }
    Ok(rows)
}
fn settle_wakes(req: &Value, sessions: &[String], wakes: &[Value], retire: bool) -> Result<()> {
    let ids: HashSet<_> = wakes
        .iter()
        .filter_map(|w| Some((raw_str_at(w, "ack_session")?, str_at(w, "batch_id")?)))
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let mut sessions = sessions.to_vec();
    sessions.sort();
    sessions.dedup();
    let _locks = sessions
        .iter()
        .map(|sid| queue_lock(req, sid))
        .collect::<Result<Vec<_>>>()?;
    for sid in sessions {
        rewrite_wakes(req, &sid, &ids, retire, false)?;
    }
    Ok(())
}

fn rewrite_wakes(
    req: &Value,
    sid: &str,
    ids: &HashSet<(&str, &str)>,
    retire: bool,
    markers_only: bool,
) -> Result<()> {
    for path in wake_queue_paths(req, sid)? {
        let Some(content) = read_optional_bytes(&path)? else {
            continue;
        };
        let mut retained = Vec::new();
        for line in content.split_inclusive(|&byte| byte == b'\n') {
            if line.ends_with(b"\n") {
                if let Ok(mut value) = serde_json::from_slice::<Value>(line) {
                    if (!markers_only
                        || (!wake_requires_db(&value) && value["output_delivered"] == true))
                        && str_at(&value, "batch_id").is_some_and(|id| ids.contains(&(sid, id)))
                    {
                        if !retire {
                            value["output_delivered"] = json!(true);
                            writeln!(retained, "{value}").map_err(|e| e.to_string())?;
                        }
                        continue;
                    }
                }
            }
            retained.extend_from_slice(line);
        }
        if retained != content {
            if retained.is_empty() {
                fs::remove_file(&path).map_err(|e| e.to_string())?;
            } else {
                atomic_write(&path, &retained)?;
            }
        }
    }
    Ok(())
}
fn transcript_dir(req: &Value, cwd: &str) -> PathBuf {
    let slug: String = cwd
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    config_home(req, "CITO_CLAUDE_HOME", "~/.claude")
        .join("projects")
        .join(slug)
}
fn hook_endpoint(req: &Value) -> u32 {
    let hint = env_value(req, "CITO_ENDPOINT_PID").and_then(|s| s.parse().ok());
    // SAFETY: getppid only reads the parent process ID.
    let parent = unsafe { libc::getppid() as u32 };
    if hint.is_some() {
        return enclosing_endpoint_pid(hint, parent);
    }
    enclosing_endpoint_pid_with(None, parent, |pid| {
        process_command(pid).is_ok_and(|cmd| matches_process(&cmd))
            || live_bridge(req, "claude", pid)
    })
}
fn binding_path(req: &Value, p: u32) -> PathBuf {
    state(req).join(format!("claude/endpoints/{p}.json"))
}
fn desktop_sessions_dir(req: &Value) -> PathBuf {
    config_home(req, "CITO_CLAUDE_HOME", "~/.claude").join("sessions")
}
fn claude_session_raw(req: &Value, p: u32) -> Option<Value> {
    let path = desktop_sessions_dir(req).join(format!("{p}.json"));
    #[cfg(target_os = "macos")]
    {
        let started = process_start_time(&process_start(p)?)?;
        if fs::metadata(&path).ok()?.modified().ok()? < started {
            return None;
        }
    }
    let row = read_json(&path).ok()?;
    (row["pid"] == p).then_some(row)
}
fn session_row_is_parked(row: &Value) -> bool {
    raw_str_at(row, "parkedJobId").is_some_and(|id| !id.trim().is_empty())
}
fn session_is_parked(req: &Value, p: u32) -> bool {
    claude_session_raw(req, p).is_some_and(|row| session_row_is_parked(&row))
}
fn desktop_session_row_allowed(row: &Value) -> bool {
    row["entrypoint"] == "claude-desktop"
        && row["spare"] != true
        && !session_row_is_parked(row)
        && (row["kind"].is_null() || row["kind"] == "interactive")
}
fn desktop_session(req: &Value, p: u32) -> Option<Value> {
    claude_session_raw(req, p).filter(desktop_session_row_allowed)
}
fn native_binding(req: &Value, p: u32, identity: &Value) -> Option<Value> {
    let args: Vec<_> = claude_arguments(str_at(identity, "command")?).collect();
    let bg_spare = is_bg_spare(&args);
    let mut inspect = req.clone();
    inspect["op"] = json!("setup_inspect");
    if setup(&inspect).ok()?["configured"] != true {
        return None;
    }
    let (row, sid) = if bg_spare {
        let row = claude_session_raw(req, p)?;
        let sid = claimed_bg_session_id(&row)?;
        (row, sid)
    } else {
        let row = desktop_session(req, p)?;
        let sid = validate_session(
            raw_str_at(&row, "sessionId").or_else(|| raw_str_at(&row, "session_id"))?,
        )
        .ok()?;
        (row, sid)
    };
    let cwd = match raw_str_at(&row, "cwd") {
        Some(path) => std::borrow::Cow::Borrowed(path),
        None if bg_spare => std::borrow::Cow::Owned(process_cwd(p).ok()?),
        None => return None,
    };
    if binding_identity_changed(req, &Value::Null, identity)
        || !interactive_candidate(req, p)
        || process_identity(p).ok()?.ne(identity)
    {
        return None;
    }
    Some(
        json!({"session_id":sid,"cwd":cwd,"entrypoint":row["entrypoint"],
        "start":identity["started_at"],"process_identity":identity}),
    )
}
fn hook_parent_matches(p: u32) -> bool {
    // SAFETY: getppid only reads the current process's parent ID.
    let parent = unsafe { libc::getppid() as u32 };
    parent == p
        || (process_parent(parent) == Some(p)
            && process_command(parent).is_ok_and(|command| {
                process_entrypoint(&command).is_some_and(|(program, _)| {
                    matches!(
                        Path::new(program)
                            .file_name()
                            .and_then(|name| name.to_str()),
                        Some("sh" | "bash" | "zsh" | "dash" | "fish")
                    )
                })
            }))
}
fn canonical_hook_identity(binding: &Value, pid: u32) -> Option<(&str, Option<&str>)> {
    if binding["source"] == "channel"
        || process_start(pid).as_deref() != Some(str_at(binding, "start")?)
    {
        return None;
    }
    Some((
        raw_str_at(binding, "session_id")?,
        raw_str_at(binding, "cwd"),
    ))
}
// Holding the original descriptor prevents inode reuse across bridge I/O, even
// when a hook publishes byte-identical data in a new generation.
fn same_binding(path: &Path, snapshot: Option<&fs::File>) -> bool {
    snapshot
        .and_then(|f| f.metadata().ok())
        .zip(fs::metadata(path).ok())
        .is_some_and(|(a, b)| (a.dev(), a.ino()) == (b.dev(), b.ino()))
}
fn remove_rejected_binding(
    path: &Path,
    snapshot: Option<&fs::File>,
    response: &Value,
) -> Result<()> {
    // Framing, identity lookup and persistence failures are not binding rejections.
    let definitive = matches!(
        response["error"].as_str(),
        Some("SESSION_MISMATCH" | "SESSION_NOT_OPEN")
    ) || (response.get("error").is_none() && response.get("error_code").is_none());
    if response["ok"] != false || !definitive {
        return Ok(());
    }
    let _lock = FileLock::acquire(&path.with_extension("lock"))?;
    if same_binding(path, snapshot) {
        fs::remove_file(path).map_err(|e| e.to_string())?;
    }
    Ok(())
}
fn binding_identity_changed(req: &Value, binding: &Value, current: &Value) -> bool {
    endpoint_identity_changed(req, current, matches_process)
        || (binding["process_identity"].is_object() && binding["process_identity"] != *current)
        || binding["start"]
            .as_str()
            .is_some_and(|s| current["started_at"] != s)
}
fn record_binding(req: &Value, p: u32, sid: &str, cwd: &str) -> Result<Option<Value>> {
    let channel = str_at(req, "_binding_source") == Some("channel");
    // Endpoint file locks are leaves: ancestry and bridge I/O must finish first.
    let identity = process_identity(p)?;
    let start = str_at(&identity, "started_at");
    let path = binding_path(req, p);
    let _lock = FileLock::acquire(&path.with_extension("lock"))?;
    let previous = if channel {
        Some(read_json(&path)?)
    } else {
        read_json(&path).ok()
    };
    let prior = previous
        .as_ref()
        .filter(|v| start.is_some() && str_at(v, "start") == start);
    let stable_channel = prior.filter(|v| {
        channel && (v["source"] != "channel" || (v["cwd"] == cwd && v["session_id"] == sid))
    });
    let sid = validate_session(sid)?;
    // Preserve canonical hook identity and cached projections on a sidecar refresh.
    let mut v = stable_channel.cloned().unwrap_or_else(|| json!({"session_id":sid,"cwd":cwd,"start":start,"process_identity":identity,"source":if channel {"channel"} else {"hook"}}));
    let field = |name, key| {
        env_value(req, key)
            .filter(|s| !s.is_empty())
            .map(Value::String)
            .or_else(|| prior.map(|old| old[name].clone()))
            .unwrap_or(Value::Null)
    };
    v["entrypoint"] = field("entrypoint", "CLAUDE_CODE_ENTRYPOINT");
    if let Some(hook) = prior.filter(|old| channel && old["source"] == "hook") {
        v["messaging_socket"] = hook["messaging_socket"].clone();
        v["messaging_token"] = hook["messaging_token"].clone();
    } else {
        v["messaging_socket"] = field("messaging_socket", "CLAUDE_CODE_MESSAGING_SOCKET");
        v["messaging_token"] =
            if prior.is_some_and(|old| old["messaging_socket"] != v["messaging_socket"]) {
                json!(env_value(req, "CLAUDE_CODE_MESSAGING_TOKEN").filter(|s| !s.is_empty()))
            } else {
                field("messaging_token", "CLAUDE_CODE_MESSAGING_TOKEN")
            };
    }
    if !channel || previous.as_ref() != Some(&v) {
        atomic_write_with_mode(&path, v.to_string().as_bytes(), Some(0o600))?;
    }
    if stable_channel.is_some() {
        return Ok(Some(v));
    }
    if let Some(old_sid) = previous
        .as_ref()
        .filter(|old| !channel && old["source"] == "hook" && old["session_id"] != sid)
        .and_then(|old| raw_str_at(old, "session_id"))
    {
        // Retire only this endpoint's fallback on session switch.
        remove_endpoint_alias(req, old_sid, p)?;
    }
    Ok(previous)
}
fn metadata_session(req: &Value, binding: Option<&(Value, String)>) -> Result<Option<String>> {
    let mut explicit = vec![];
    for s in [
        raw_str_at(req, "explicit_session_id"),
        raw_str_at(&req["headers"], "x-claude-session-id"),
    ]
    .into_iter()
    .flatten()
    {
        explicit.push(validate_session(s)?)
    }
    for source in [&req["meta"], &req["_meta"]] {
        for key in ["claudeSessionId", "sessionId", "claude_session_id"] {
            if let Some(s) = raw_str_at(source, key) {
                explicit.push(validate_session(s)?);
            }
        }
        if str_at(source, "expected_harness") == Some("claude") {
            if let Some(s) = raw_str_at(source, "expected_session_id") {
                explicit.push(validate_session(s)?);
            }
        }
    }
    if let Some(s) = env_value(req, "CLAUDE_SESSION_ID") {
        if !s.trim().is_empty() {
            explicit.push(validate_session(&s)?);
        }
    }
    if let Some((record, published)) = binding {
        for id in &mut explicit {
            if record["session_id"] == *id {
                id.clone_from(published);
            }
        }
    }
    explicit.sort();
    explicit.dedup();
    if explicit.len() > 1 {
        return Err("Conflicting caller metadata".into());
    }
    Ok(explicit.pop())
}
// A workspace transcript has no PID. A peer without a bridge can own it too.
fn workspace_ambiguous(cwd: &str, endpoint: Option<u32>) -> Result<bool> {
    let canonical = fs::canonicalize(cwd).unwrap_or_else(|_| PathBuf::from(cwd));
    let mut peers = user_processes()?.into_iter().filter(|&p| {
        Some(p) != endpoint
            && process_command(p).is_ok_and(|cmd| matches_process(&cmd))
            && process_cwd(p).is_ok_and(|dir| Path::new(&dir) == canonical)
    });
    if endpoint.is_none() {
        peers.next(); // One process can own the transcript; a second makes it ambiguous.
    }
    Ok(peers.next().is_some())
}
fn session_alias(req: &Value, sid: &str) -> Result<Option<String>> {
    let path = state(req)
        .join("claude/aliases")
        .join(validate_session(sid)?);
    Ok(read_optional(&path)?
        .and_then(|s| validate_session(s.strip_suffix('\n').unwrap_or(&s)).ok())
        .filter(|s| s.starts_with("claude-") && s != sid))
}
// Called under the endpoint lock by both session switch and SessionEnd.
fn remove_endpoint_alias(req: &Value, sid: &str, pid: u32) -> Result<()> {
    if session_alias(req, sid)?.as_deref() == Some(&format!("claude-{pid}")) {
        fs::remove_file(state(req).join("claude/aliases").join(sid)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn fallback_listener_state(req: &Value, sid: &str, fallback: &str) -> Option<Value> {
    let path = state(req).join("state.sqlite");
    ReadOnlySqlite::open(&path, Duration::from_millis(500))
        .ok()?
        .rows_params(
            "SELECT EXISTS(SELECT 1 FROM local_listeners WHERE harness='claude' AND session_id=?1 AND status!='FENCED_INACTIVE') AS durable,
                    EXISTS(SELECT 1 FROM local_listeners l WHERE l.harness='claude' AND l.session_id=?2 AND l.status='ACTIVE'
                        AND (l.listen_mode='manual' OR EXISTS(SELECT 1 FROM local_signals s WHERE s.hub=l.hub AND s.listener_id=l.listener_id AND s.acknowledged_at_ms IS NULL))) AS committed",
            &[sid, fallback],
        )
        .ok()?
        .into_iter()
        .next()
}

fn fallback_should_alias(req: &Value, p: u32, sid: &str) -> Result<bool> {
    let fallback = format!("claude-{p}");
    if let Some(rows) = fallback_listener_state(req, sid, &fallback) {
        if rows["durable"] == "1" {
            return Ok(false);
        }
        if rows["committed"] == "1" {
            return Ok(true);
        }
    }
    Ok(fs::metadata(queue(req, &fallback)?).is_ok_and(|meta| meta.is_file() && meta.len() > 0))
}

fn approved_session_alias(req: &Value, sid: &str) -> Result<Option<String>> {
    // A committed alias can survive draining its wake queue, but must not
    // shadow a durable registration (including a session that can be resumed).
    Ok(session_alias(req, sid)?.filter(|alias| {
        !fallback_listener_state(req, sid, alias).is_some_and(|rows| rows["durable"] == "1")
    }))
}

// Endpoint files retain the hook's transcript ID. Publish the identity used by the live bridge.
fn published_session(req: &Value, sid: &str, pid: u32) -> Result<String> {
    let fallback = format!("claude-{pid}");
    Ok(approved_session_alias(req, sid)?
        .filter(|alias| alias == &fallback)
        .unwrap_or_else(|| sid.to_owned()))
}
fn bound_session(
    req: &Value,
    endpoint: Option<u32>,
    cwd: Option<&str>,
) -> Result<Option<(Value, String)>> {
    let Some(pid) = endpoint else {
        return Ok(None);
    };
    let Ok(command) = process_command(pid) else {
        return Ok(None);
    };
    let Some(kind) =
        interactive_command_or_desktop(req, pid, &command).filter(|_| matches_process(&command))
    else {
        return Ok(None);
    };
    let binding = endpoint_binding(req, pid, cwd)?;
    // Offline resolution can consult a legacy non-hook binding without a TTY.
    // A hook binding must still satisfy the same rule used when publishing it.
    Ok(binding.filter(|(record, _)| {
        (req["require_open"] == false && record["source"] != "hook") || kind.is_attached(pid)
    }))
}

fn endpoint_binding(req: &Value, pid: u32, cwd: Option<&str>) -> Result<Option<(Value, String)>> {
    let Ok(mut record) = read_json(&binding_path(req, pid)) else {
        return Ok(None);
    };
    if raw_str_at(&record, "session_id").is_none() {
        let Some(native) = process_identity(pid)
            .ok()
            .and_then(|identity| native_binding(req, pid, &identity))
        else {
            return Ok(None);
        };
        record = native;
    }
    if cwd.is_some_and(|cwd| record["cwd"] != cwd)
        || raw_str_at(&record, "session_id").is_none()
        || str_at(&record, "start").is_none_or(|start| process_start(pid).as_deref() != Some(start))
    {
        return Ok(None);
    }
    let published = published_session(
        req,
        raw_str_at(&record, "session_id").ok_or("Missing endpoint session")?,
        pid,
    )?;
    Ok(Some((record, published)))
}
fn resolve(req: &Value) -> Result<String> {
    let endpoint = pid(req);
    let binding = bound_session(req, endpoint, Some(raw_str_at(req, "cwd").unwrap_or("")))?;
    resolve_session(
        req,
        endpoint,
        metadata_session(req, binding.as_ref())?.as_deref(),
        binding.as_ref(),
    )
}
fn resolve_session(
    req: &Value,
    endpoint: Option<u32>,
    explicit: Option<&str>,
    binding: Option<&(Value, String)>,
) -> Result<String> {
    let cwd = raw_str_at(req, "cwd").unwrap_or("");
    if let Some((record, published)) = binding {
        if explicit.is_some_and(|id| id != published) {
            return Err("Conflicting caller metadata for the endpoint".into());
        }
        let current = process_identity(endpoint.ok_or("Endpoint PID is required")?)?;
        if binding_identity_changed(req, record, &current) {
            return Err("Endpoint process command or start time changed".into());
        }
        return Ok(published.clone());
    }
    if let Some(s) = explicit {
        if let Some(p) = pid(req) {
            if (caller_supplied_pid(req)?.is_some()
                || (explicit_pid(req)?.is_some() && !req["cli_cmd"].is_string()))
                && !process_command(p).is_ok_and(|command| matches_process(&command))
            {
                return Err("A verified endpoint process is required for caller metadata".into());
            }
        }
        return Ok(s.to_owned());
    }
    let owner_pid = if let Some(p) = pid(req) {
        if !req["cli_cmd"].is_string() {
            return Err("A session bound to this endpoint is required".into());
        }
        match transport_owner(p) {
            Some(("claude", pid)) => Some(pid),
            Some(_) => return Err("Transport belongs to another harness".into()),
            None if expects_harness(req, "claude") => None,
            None => return Err("A Claude session or harness selection is required".into()),
        }
    } else {
        None
    };
    let mut transcripts = vec![];
    if let Ok(entries) = fs::read_dir(transcript_dir(req, cwd)) {
        for e in entries.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if let Some(s) = n.strip_suffix(".jsonl") {
                if is_valid_transcript_uuid(s) {
                    transcripts.push(s.to_string());
                }
            }
        }
    }
    if transcripts.len() == 1 && !workspace_ambiguous(cwd, owner_pid)? {
        Ok(transcripts.remove(0))
    } else {
        Err("A session bound to this endpoint is required; workspace transcripts are missing or ambiguous".into())
    }
}
fn title(req: &Value, sid: &str, cwd: &str) -> Option<String> {
    let p = transcript_dir(req, cwd).join(format!("{sid}.jsonl"));
    let value = cached_file_projection(req, "claude/transcript-title-cache", &p, || {
        let file = fs::File::open(&p).map_err(|e| e.to_string())?;
        let size = file.metadata().map_err(|e| e.to_string())?.len();
        let mut reader = BufReader::new(file.take(size));
        let mut line = Vec::new();
        let mut title: Option<String> = None;
        while reader
            .read_until(b'\n', &mut line)
            .map_err(|e| e.to_string())?
            != 0
        {
            if let Ok(v) = serde_json::from_slice::<Value>(&line) {
                if let Some(s) = str_at(&v, "customTitle").filter(|_| v["type"] == "custom-title") {
                    title = Some(
                        s.chars()
                            .map(|c| if c.is_control() { ' ' } else { c })
                            .take(200)
                            .collect(),
                    );
                }
            }
            line.clear();
        }
        Ok(json!(title))
    })
    .ok()?;
    value.as_str().map(str::to_owned)
}
#[cfg(test)]
#[test]
fn cli_is_a_boundary_but_the_enclosing_desktop_is_not() {
    assert!(matches_process("claude"));
    assert!(!is_agent_harness(
        "/Applications/Claude.app/Contents/MacOS/Claude"
    ));
}

#[cfg(test)]
#[test]
fn cli_transcript_fallback_rejects_another_harness_transport() {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let root = std::env::temp_dir().join(format!("cito-claude-transport-{}", random_hex(12)));
    let mut req = json!({"op":"resolve_caller","http_transport":true,"cli_cmd":"send",
        "cwd":root,"state_dir":root,"env":{"CITO_CLAUDE_HOME":root}});
    let project = transcript_dir(&req, root.to_str().unwrap());
    let session = "01234567-89ab-4def-8123-456789abcdef";
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join(format!("{session}.jsonl")), "").unwrap();

    let mut transport = Command::new("/bin/cat")
        .arg0("codex")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // Linux can still expose an empty cmdline when spawn returns. Wait for cat itself.
    transport.stdin.as_mut().unwrap().write_all(b"!").unwrap();
    let mut echo = [0];
    transport
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut echo)
        .unwrap();
    let command = process_command(transport.id());
    req["http_client_pid"] = json!(transport.id());
    let foreign = handle(&req);
    drop(transport.stdin.take());
    assert!(transport.wait().unwrap().success());
    req["http_client_pid"] = json!(std::process::id());
    let neutral = handle(&req).unwrap();
    req["meta"]["expected_harness"] = json!("claude");
    let selected = handle(&req).unwrap();
    fs::remove_dir_all(root).unwrap();

    assert_eq!(&echo, b"!");
    assert_eq!(agent_harness(&command.unwrap()), Some("codex"));
    let foreign = foreign.unwrap();
    assert_eq!(foreign["error_code"], "BINDING_REQUIRED", "{foreign}");
    assert_eq!(foreign["message"], "Transport belongs to another harness");
    assert_eq!(neutral["error_code"], "BINDING_REQUIRED", "{neutral}");
    assert_eq!(selected["caller"]["session_id"], session, "{selected}");
}

#[cfg(test)]
#[test]
fn transcript_tail_only_projects_complete_records() {
    let root = std::env::temp_dir().join(format!("cito-tail-{}", random_hex(12)));
    let req = json!({"state_dir":root, "env":{"CITO_CLAUDE_HOME":root}});
    let project = transcript_dir(&req, "/repo");
    fs::create_dir_all(&project).unwrap();
    for (sid, preceding_byte, expected) in
        [("complete", b'\n', Some("Work")), ("fragment", b'x', None)]
    {
        let mut data = vec![preceding_byte];
        data.extend_from_slice(b"{\"type\":\"custom-title\",\"customTitle\":\"Work\"}\n");
        data.resize(1 + 128 * 1024, b' ');
        fs::write(project.join(format!("{sid}.jsonl")), data).unwrap();
        assert_eq!(title(&req, sid, "/repo").as_deref(), expected);
    }
    fs::remove_dir_all(root).unwrap();
}
fn badge(req: &Value, sid: &str, label: Option<&str>) -> Result<()> {
    let path = state(req)
        .join("claude/badges")
        .join(validate_session(sid)?);
    if let Some(s) = label {
        atomic_write(&path, format!("{s}\n").as_bytes())
    } else {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum WakeRoute {
    Unavailable,
    Queued { appended: bool },
    Delivered,
    Unknown,
    Expired,
}
impl WakeRoute {
    fn response(self) -> Value {
        match self {
            Self::Unavailable => {
                json!({"ok":true,"outcome":"driver_unavailable","reason":"Claude messaging socket is unavailable"})
            }
            Self::Queued { .. } => {
                json!({"ok":true,"outcome":"delivered_unconfirmed","queue_written":true,"queue_confirmed":true,"reason":"Queued for the next hook event"})
            }
            Self::Delivered => {
                json!({"ok":true,"outcome":"delivered","queue_written":true,"queue_confirmed":true})
            }
            Self::Expired => {
                json!({"ok":true,"outcome":"driver_unavailable","reason":"Claude bridge delivery deadline expired"})
            }
            Self::Unknown => {
                json!({"ok":true,"outcome":"delivered_unconfirmed","queue_written":true,"queue_confirmed":false,"insertion_unknown":true,"reason":"Claude messaging delivery could not be confirmed; not replayed"})
            }
        }
    }
}
fn receipt_route(ledger: &WakeReceiptLedger, batch: &str) -> Option<WakeRoute> {
    ledger.lookup(batch).map(|receipt| match receipt {
        WakeReceipt::InFlight => WakeRoute::Unknown,
        WakeReceipt::Confirmed => WakeRoute::Delivered,
    })
}
fn receipts(req: &Value, sid: &str) -> Result<(PathBuf, WakeReceiptLedger)> {
    let path = state(req)
        .join("claude/uds-receipts")
        .join(format!("{}.json", validate_session(sid)?));
    let ledger = match read_optional_bytes(&path)? {
        Some(bytes) => serde_json::from_slice(&bytes)
            .ok()
            .as_ref()
            .and_then(WakeReceiptLedger::from_bool_rows)
            .ok_or("Invalid Claude UDS receipt ledger")?,
        None => WakeReceiptLedger::default(),
    };
    Ok((path, ledger))
}
fn clear_unread_badge(req: &Value, sid: &str) {
    let path = state(req).join("claude/badges").join(sid);
    let Ok(value) = fs::read_to_string(path) else {
        return;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let label = value
        .trim_end_matches(['\r', '\n'])
        .rsplit_once(" · ")
        .filter(|(prefix, count)| *prefix == "◉ Cito" && (*count == "99+" || digits(count)))
        .or_else(|| {
            value
                .trim_end()
                .rsplit_once(" (")
                .filter(|(_, count)| count.strip_suffix(')').is_some_and(digits))
        });
    if let Some((label, _)) = label {
        let _ = badge(req, sid, Some(label));
    }
}
fn unavailable(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::NotFound | ErrorKind::ConnectionRefused
    ) || error.raw_os_error() == Some(libc::ENOTSOCK)
}
fn expired(deadline: Option<u64>) -> bool {
    deadline.is_some_and(|deadline| now_ms() >= deadline)
}
fn uds_ready(stream: &UnixStream, events: libc::c_short, deadline: Instant) -> bool {
    Instant::now() < deadline
        && poll_until(
            &mut [libc::pollfd {
                fd: stream.as_raw_fd(),
                events,
                revents: 0,
            }],
            Some(deadline),
        )
        .unwrap_or(false)
        && Instant::now() < deadline
}

// The provider speaks auth/user NDJSON and confirms by EOF, not the shared
// bridge JSON reply protocol. Use the same monotonic poll budget across both.
fn connect_uds(socket: &str, deadline: Instant) -> std::io::Result<UnixStream> {
    // SAFETY: sockaddr_un consists of integer fields and starts zero-filled.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let path = socket.as_bytes();
    if path.is_empty() || path.contains(&0) || path.len() >= addr.sun_path.len() {
        return Err(ErrorKind::InvalidInput.into());
    }
    addr.sun_family = libc::AF_UNIX as _;
    for (dst, src) in addr.sun_path.iter_mut().zip(path) {
        *dst = *src as _;
    }
    let len =
        (std::mem::offset_of!(libc::sockaddr_un, sun_path) + path.len() + 1) as libc::socklen_t;
    #[cfg(target_os = "macos")]
    {
        addr.sun_len = len as _;
    }
    // SAFETY: socket creates a fresh descriptor, owned by stream from here on.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: fd is a valid, exclusively owned Unix stream descriptor.
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    // SAFETY: fd remains live; setting FD_CLOEXEC prevents inheritance.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    stream.set_nonblocking(true)?;
    if Instant::now() >= deadline {
        return Err(ErrorKind::TimedOut.into());
    }
    // SAFETY: addr has len initialized bytes and a NUL-terminated pathname.
    if unsafe { libc::connect(fd, (&addr as *const libc::sockaddr_un).cast(), len) } < 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINPROGRESS) {
            return Err(error);
        }
        if !uds_ready(&stream, libc::POLLOUT, deadline) {
            return Err(ErrorKind::TimedOut.into());
        }
        if let Some(error) = stream.take_error()? {
            return Err(error);
        }
    }
    Ok(stream)
}

fn deliver_uds(
    req: &Value,
    sid: &str,
    wire_sid: &str,
    wake: &Value,
    socket: &str,
    token: Option<&str>,
    deadline: Option<u64>,
) -> Result<WakeRoute> {
    let batch = str_at(wake, "batch_id").ok_or("Batch ID is required")?;
    let content = wake["text"].as_str().ok_or("Wake text is required")?;
    if wake["wake"] == false {
        return Ok(WakeRoute::Unavailable);
    }
    let budget = deadline.map_or(Duration::from_secs(2), |end| {
        Duration::from_millis(end.saturating_sub(now_ms()))
    });
    let end = Instant::now()
        .checked_add(budget)
        .ok_or("Invalid Claude delivery deadline")?;
    let lock = queue(req, sid)?.with_extension("lock");
    let _lock = loop {
        let remaining = end.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(WakeRoute::Expired);
        }
        if let Some(lock) = FileLock::try_acquire_exclusive(&lock)? {
            break lock;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(5)));
    };
    let (path, mut ledger) = receipts(req, sid)?;
    if let Some(route) = receipt_route(&ledger, batch) {
        return Ok(route);
    }
    // A retry must not promote an existing legacy hook delivery into a second route.
    if already_queued(req, sid, batch)? {
        return Ok(WakeRoute::Queued { appended: false });
    }
    if !immediate_wake_allowed(req, sid, wake) {
        return Ok(WakeRoute::Unavailable);
    }
    // Parking may have happened while this delivery waited for the queue lock.
    if pid(req).is_some_and(|p| session_is_parked(req, p)) {
        return Ok(WakeRoute::Unavailable);
    }
    let metadata = match fs::symlink_metadata(socket) {
        Ok(metadata) => metadata,
        Err(error) if unavailable(&error) => return Ok(WakeRoute::Unavailable),
        Err(_) => return Err("Cannot inspect Claude messaging socket".into()),
    };
    // SAFETY: geteuid has no arguments and only reads the effective UID.
    if !metadata.file_type().is_socket() || metadata.uid() != unsafe { libc::geteuid() } {
        return Err("Invalid Claude messaging socket owner or type".into());
    }
    let mut stream = match connect_uds(socket, end) {
        Ok(stream) => stream,
        Err(error) if unavailable(&error) || error.kind() == ErrorKind::WouldBlock => {
            return Ok(WakeRoute::Unavailable)
        }
        Err(error) if error.kind() == ErrorKind::TimedOut => return Ok(WakeRoute::Expired),
        Err(_) => return Err("Cannot connect to Claude messaging socket".into()),
    };
    // After any bytes may have been sent, neither a lost reply nor a process crash
    // licenses replay. Persist the reservation before exposing bytes to Claude.
    let dir = path.parent().ok_or("Invalid Claude UDS receipts path")?;
    let persist = |ledger: &WakeReceiptLedger| -> Result<()> {
        let directory_existed = dir.is_dir();
        let bytes = serde_json::to_vec(&ledger.to_bool_rows())
            .map_err(|_| "Cannot encode Claude UDS receipts")?;
        atomic_write_with_mode(&path, &bytes, Some(0o600))?;
        let sync = |path: &Path| {
            fs::File::open(path)
                .and_then(|file| file.sync_all())
                .map_err(|e| e.to_string())
        };
        sync(dir)?;
        if !directory_existed {
            sync(dir.parent().ok_or("Invalid Claude state path")?)?;
        }
        Ok(())
    };
    let evicted = ledger.reserve(batch, "Claude UDS receipt ledger")?;
    persist(&ledger)?;
    let message =
        json!({"type":"user","session_id":wire_sid,"message":{"role":"user","content":content}});
    let frame = match token.filter(|s| !s.is_empty()) {
        Some(token) => format!("{}\n{message}\n", json!({"type":"auth","token":token})),
        None => format!("{message}\n"),
    };
    if !uds_ready(&stream, libc::POLLOUT, end) {
        ledger.rollback(batch, evicted);
        persist(&ledger)?;
        return Ok(WakeRoute::Expired);
    }
    let mut rest = frame.as_bytes();
    loop {
        match stream.write(rest) {
            Ok(n) if n > 0 => rest = &rest[n..],
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
            _ => return Ok(WakeRoute::Unknown),
        }
        if rest.is_empty() {
            break;
        }
        if !uds_ready(&stream, libc::POLLOUT, end) {
            return Ok(WakeRoute::Unknown);
        }
    }
    if stream.shutdown(Shutdown::Write).is_err() {
        return Ok(WakeRoute::Unknown);
    }
    loop {
        if !uds_ready(&stream, libc::POLLIN, end) {
            return Ok(WakeRoute::Unknown);
        }
        match stream.read(&mut [0u8; 1]) {
            Ok(0) => break,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
            _ => return Ok(WakeRoute::Unknown),
        }
    }
    if pid(req).is_some_and(|p| session_is_parked(req, p)) {
        // A parked peer can return EOF without accepting the message. Keep the
        // in-flight receipt: bytes were sent, but delivery is not confirmed.
        return Ok(WakeRoute::Unknown);
    }
    ledger.confirm(batch);
    // If settlement fails, the persisted reservation still prevents replay.
    let _ = persist(&ledger);
    clear_unread_badge(req, sid);
    if sid != wire_sid {
        clear_unread_badge(req, wire_sid);
    }
    Ok(WakeRoute::Delivered)
}
enum BridgeFailure {
    DeadSocket,
    Uncertain,
}

fn bridge_call(path: &Path, req: &Value) -> std::result::Result<Value, BridgeFailure> {
    bridge_call_with_timeout(path, req, Duration::from_millis(750))
}

fn bridge_call_with_timeout(
    path: &Path,
    req: &Value,
    timeout: Duration,
) -> std::result::Result<Value, BridgeFailure> {
    let mut failure = BridgeFailure::Uncertain;
    socket_call_observe_connect_with_timeout(path, req, timeout, |kind| {
        if matches!(kind, ErrorKind::NotFound | ErrorKind::ConnectionRefused)
            // The observer exposes ErrorKind, which does not uniquely represent ENOTSOCK.
            || (kind == std::io::Error::from_raw_os_error(libc::ENOTSOCK).kind()
                && fs::metadata(path).is_ok_and(|m| !m.file_type().is_socket()))
        {
            failure = BridgeFailure::DeadSocket;
        }
    })
    .map_err(|_| failure)
}

fn bridge(req: &Value) -> std::result::Result<Value, BridgeFailure> {
    let p = pid(req).ok_or(BridgeFailure::Uncertain)?;
    let resolve = matches!(str_at(req, "op"), Some("resolve_caller" | "verify"));
    for p in endpoint_pid_walk(
        vec![p],
        if resolve { usize::MAX } else { 0 },
        matches_process,
    ) {
        let path = state(req).join(format!("sockets/claude-pid-{p}.sock"));
        match bridge_call(&path, &json!({"op":"identify"})) {
            Ok(mut response) => {
                // A live responder's rejection is authoritative, unlike no response.
                response["endpoint_pid"] = json!(p);
                return Ok(response);
            }
            Err(failure) if !resolve => return Err(failure),
            Err(_) => continue,
        }
    }
    Err(BridgeFailure::Uncertain)
}
fn rejected_delivery(reason: impl AsRef<str>) -> Value {
    json!({"ok":true,"outcome":"driver_unavailable","reason":reason.as_ref()})
}

fn wake(req: &Value) -> Result<Value> {
    let sid = validate_session(raw_str_at(req, "session_id").ok_or("Session ID is required")?)?;
    let batch = str_at(req, "batch_id").ok_or("Batch ID is required")?;
    let endpoint = pid(req);
    let parked = || endpoint.is_some_and(|p| session_is_parked(req, p));
    let parked_wake =
        || json!({"ok":true,"outcome":"session_switched","reason":"Endpoint session is parked"});
    if parked() {
        return Ok(parked_wake());
    }
    {
        let _lock = queue_lock(req, &sid)?;
        // A confirmed UDS receipt is stronger than the daemon's insertion
        // checkpoint, which may only refer to a queued hook wake.
        match receipts(req, &sid) {
            Ok((_, ledger)) => {
                if let Some(route) = receipt_route(&ledger, batch) {
                    return Ok(route.response());
                }
            }
            Err(error) if req["queue_written"] != true => return Err(error),
            Err(_) => {} // A daemon checkpoint still forbids another submission.
        }
        if req["queue_written"] == true {
            return Ok(if req["queue_confirmed"] == true {
                WakeRoute::Queued { appended: false }.response()
            } else {
                WakeRoute::Unknown.response()
            });
        }
    }
    if endpoint.is_some_and(|p| !interactive_candidate(req, p)) {
        if parked() {
            return Ok(parked_wake());
        }
        return Ok(
            json!({"ok":true,"outcome":"driver_unavailable","reason":"Endpoint is not an interactive Claude process"}),
        );
    }
    let content = req["text"].as_str().ok_or("Wake text is required")?;
    let fallback = || {
        if parked() {
            return Ok(parked_wake());
        }
        Ok(append_wake(req, &sid, req, None)
            .map(WakeRoute::response)
            .unwrap_or_else(rejected_delivery))
    };
    let Some(p) = endpoint else { return fallback() };
    let path = state(req).join(format!("sockets/claude-pid-{p}.sock"));
    let binding = || -> Result<Option<(Value, String)>> {
        let Some(binding) = bound_session(req, Some(p), None)? else {
            return Ok(None);
        };
        let identity = process_identity(p)?;
        Ok((!binding_identity_changed(req, &binding.0, &identity)).then_some(binding))
    };
    let switched = || json!({"ok":true,"outcome":"session_switched","reason":null});
    let dead_socket_fallback = || {
        if parked() {
            return Ok(parked_wake());
        }
        if let Some((record, published)) = binding()? {
            if published != sid {
                return Ok(switched());
            }
            if let (true, Some(socket), Some(token), Some(wire_sid)) = (
                record["source"] == "hook",
                raw_str_at(&record, "messaging_socket"),
                raw_str_at(&record, "messaging_token"),
                raw_str_at(&record, "session_id"),
            ) {
                let route = match deliver_uds(req, &sid, wire_sid, req, socket, Some(token), None) {
                    Ok(route) => route,
                    Err(error) => return Ok(rejected_delivery(error)),
                };
                if route != WakeRoute::Unavailable {
                    return Ok(route.response());
                }
            }
        }
        fallback()
    };
    let endpoint = match bridge(req) {
        Ok(endpoint) => endpoint,
        Err(BridgeFailure::Uncertain) => {
            // Identify did not submit anything, but a live unresponsive bridge
            // is not permission to bypass its session check.
            return Ok(
                json!({"ok":true,"outcome":"driver_unavailable","reason":"Claude bridge did not identify the session"}),
            );
        }
        Err(BridgeFailure::DeadSocket) => return dead_socket_fallback(),
    };
    if endpoint["ok"] != true {
        if parked() {
            return Ok(parked_wake());
        }
        return Ok(
            json!({"ok":true,"outcome":"driver_unavailable","reason":response_diagnostic(&endpoint,"Claude bridge rejected the request")}),
        );
    }
    if endpoint["session_id"] != sid {
        return Ok(switched());
    }
    let record = binding()
        .ok()
        .flatten()
        .filter(|(_, published)| published == &sid)
        .map(|(v, _)| v);
    let socket = record
        .as_ref()
        .and_then(|r| raw_str_at(r, "messaging_socket"));
    let mut request = json!({"op":"deliver_uds","session_id":sid,"batch_id":batch,"content":content,"wake":req["wake"]!=false,"signals":req["signals"]});
    if req["wake"] != false && (endpoint["uds"] == true || socket.is_some()) {
        request["messaging_socket"] = json!(socket);
        // Provider I/O shares this bridge deadline instead of restarting a timeout at each stage.
        let timeout = Duration::from_secs(5);
        request["deadline_ms"] = json!(now_ms() + timeout.as_millis() as u64);
        match bridge_call_with_timeout(&path, &request, timeout) {
            Ok(reply) if reply["error"] == "SESSION_NOT_OPEN" && parked() => {
                return Ok(parked_wake())
            }
            Ok(reply) if reply["error"] == "SESSION_MISMATCH" => return Ok(switched()),
            Ok(reply)
                if reply["ok"] == true && reply["via"] == "uds" && reply["delivered"] == true =>
            {
                return Ok(WakeRoute::Delivered.response())
            }
            Ok(reply) if reply["ok"] == true && reply["queued"] == true => {
                return Ok(WakeRoute::Queued { appended: false }.response());
            }
            Ok(reply) if reply["ok"] == true && reply["unavailable"] == true => {}
            Ok(reply) if reply["error"] == "DEADLINE_EXPIRED" => {
                return Ok(WakeRoute::Expired.response())
            }
            Ok(reply)
                if matches!(
                    reply["error"].as_str(),
                    Some("INVALID_REQUEST" | "DELIVERY_REJECTED")
                ) =>
            {
                return Ok(rejected_delivery(response_diagnostic(
                    &reply,
                    "Claude bridge rejected delivery",
                )));
            }
            Err(BridgeFailure::DeadSocket) => return dead_socket_fallback(),
            // A lost bridge reply may hide a submitted UDS send; never enqueue over it.
            _ => return Ok(WakeRoute::Unknown.response()),
        }
        request
            .as_object_mut()
            .map(|v| v.remove("messaging_socket"));
    }
    request["op"] = json!("deliver");
    request["deadline_ms"] = json!(now_ms() + 750);
    match bridge_call(&path, &request) {
        Ok(reply) if reply["error"] == "SESSION_NOT_OPEN" && parked() => Ok(parked_wake()),
        Ok(reply) if reply["error"] == "SESSION_MISMATCH" => Ok(switched()),
        Ok(reply) if reply["via"] == "uds" && reply["ok"] == true => {
            Ok(WakeRoute::Delivered.response())
        }
        Ok(reply) if reply["ok"] == true && reply["delivered"] == true => {
            Ok(WakeRoute::Queued { appended: false }.response())
        }
        Ok(reply) if reply["error"] == "DEADLINE_EXPIRED" => Ok(WakeRoute::Expired.response()),
        // Older bridges can report DELIVERY_FAILED after writing the queue.
        Ok(reply)
            if reply["ok"] == true
                || matches!(
                    reply["error"].as_str(),
                    Some("DELIVERY_UNKNOWN" | "DELIVERY_FAILED")
                ) =>
        {
            Ok(WakeRoute::Unknown.response())
        }
        Ok(reply) => Ok(
            json!({"ok":true,"outcome":"driver_unavailable","reason":response_diagnostic(&reply,"Claude bridge rejected delivery")}),
        ),
        Err(BridgeFailure::DeadSocket) => fallback(),
        Err(BridgeFailure::Uncertain) => Ok(WakeRoute::Unknown.response()),
    }
}
fn binding_projection(req: &Value, p: u32, binding: &Value, identity: &Value) -> Result<Value> {
    let sid = raw_str_at(binding, "session_id").ok_or("Missing session ID")?;
    let cwd = raw_str_at(binding, "cwd").ok_or("Missing endpoint workspace")?;
    if binding["start"] != identity["started_at"] {
        return Err("Endpoint identity changed".into());
    }
    let name = title(req, sid, cwd).or_else(|| str_at(binding, "session_name").map(str::to_owned));
    let updated = binding["updated_at_ms"]
        .as_u64()
        .or_else(|| transcript_time(&transcript_dir(req, cwd).join(format!("{sid}.jsonl"))));
    Ok(
        json!({"session_id":published_session(req, sid, p)?,"cwd":cwd,"session_name":name,"updated_at_ms":updated}),
    )
}
fn discovery_row(req: &Value, p: u32, v: &Value) -> Option<Value> {
    let mut session = caller(
        req,
        "claude",
        raw_str_at(v, "session_id")?,
        raw_str_at(v, "cwd")?,
        Some(p),
        str_at(v, "session_name"),
    );
    session["updated_at_ms"] = v["updated_at_ms"].clone();
    Some(session)
}
fn augment_discovery(req: &Value, sessions: &mut std::collections::BTreeMap<u32, Option<Value>>) {
    let hook_dir = state(req).join("claude/endpoints");
    for (is_hook, dir) in [(true, hook_dir), (false, desktop_sessions_dir(req))] {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Some(p) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_suffix(".json"))
                .and_then(|pid| pid.parse::<u32>().ok())
            else {
                continue;
            };
            if sessions.contains_key(&p) || !interactive_candidate(req, p) {
                continue;
            }
            let Ok(identity) = process_identity(p) else {
                continue;
            };
            let binding = if is_hook {
                read_json(&entry.path())
                    .ok()
                    .filter(|v| v["source"] == "hook")
            } else {
                native_binding(req, p, &identity)
            };
            if let Some(binding) = binding.filter(|v| !binding_identity_changed(req, v, &identity))
            {
                if let Some(row) = binding_projection(req, p, &binding, &identity)
                    .ok()
                    .and_then(|v| discovery_row(req, p, &v))
                {
                    sessions.insert(p, Some(row));
                }
            }
        }
    }
}
pub fn handle(req: &Value) -> Result<Value> {
    let op = str_at(req, "op").unwrap_or("");
    if matches!(op, "setup_inspect" | "setup_apply" | "setup_remove") {
        return setup(req);
    }
    if matches!(op, "resolve_caller" | "verify") {
        if let Err(e) = explicit_pid(req) {
            return Ok(error("INVALID_INPUT", e));
        }
    }
    match op {
        "discover_sessions" => {
            let request = req.clone();
            let sessions = inspect_socket_endpoints(req, "claude-pid-", move |p, path| {
                if !interactive_candidate(&request, p) {
                    return None;
                }
                let mut r = request.clone();
                r["endpoint_pid"] = json!(p);
                let binding_path = binding_path(&r, p);
                let before = fs::File::open(&binding_path).ok();
                let response = match socket_call(path, &json!({"op":"identify"})) {
                    Ok(v) if v["ok"] != true => {
                        remove_rejected_binding(&binding_path, before.as_ref(), &v).ok()?;
                        return Some(None); // An authoritative bridge rejection cannot be backfilled.
                    }
                    response => response,
                };
                let _lock = FileLock::acquire(&binding_path.with_extension("lock")).ok()?;
                let mut binding = read_json(&binding_path).ok()?;
                let identity = process_identity(p).ok()?;
                if binding_identity_changed(&r, &binding, &identity) {
                    return None;
                }
                let project = || binding_projection(&r, p, &binding, &identity);
                let v = if binding["source"] == "hook"
                    && !same_binding(&binding_path, before.as_ref())
                {
                    project().ok()?
                } else {
                    let live = response.is_ok();
                    let v = socket_response_or_cached(response, p, project).ok()?;
                    if live
                        && raw_str_at(&binding, "session_id")
                            .and_then(|sid| published_session(&r, sid, p).ok())
                            .is_some_and(|sid| v["session_id"] == sid)
                        && (binding["updated_at_ms"] != v["updated_at_ms"]
                            || binding["session_name"] != v["session_name"])
                    {
                        binding["updated_at_ms"] = v["updated_at_ms"].clone();
                        binding["session_name"] = v["session_name"].clone();
                        let _ = atomic_write(&binding_path, binding.to_string().as_bytes());
                    }
                    v
                };
                drop(_lock);
                Some(Some(discovery_row(&r, p, &v)?))
            })?;
            let mut sessions = sessions.into_iter().collect();
            augment_discovery(req, &mut sessions);
            let sessions = sessions.into_values().flatten().collect::<Vec<_>>();
            Ok(json!({"ok":true,"sessions":sessions}))
        }
        "resolve_caller" | "verify" => {
            if pid(req).is_some_and(|p| session_is_parked(req, p)) {
                return Ok(error(
                    if req["require_open"] == true {
                        "SESSION_NOT_OPEN"
                    } else {
                        "BINDING_REQUIRED"
                    },
                    "Endpoint session is parked",
                ));
            }
            let response = bridge(req).ok();
            let endpoint_responded = response.is_some();
            let rejection = response
                .as_ref()
                .filter(|v| v["ok"] != true)
                .map(|v| response_diagnostic(v, "Claude bridge rejected the request"));
            let live = response.filter(|v| v["ok"] == true);
            if live.is_none() && endpoint_responded {
                return Ok(error(
                    "SESSION_NOT_OPEN",
                    rejection
                        .unwrap_or_else(|| "Claude bridge did not identify an open session".into()),
                ));
            }
            let live_endpoint = live
                .as_ref()
                .and_then(|v| v["endpoint_pid"].as_u64())
                .and_then(|p| u32::try_from(p).ok());
            let live_sid = live.as_ref().and_then(|v| raw_str_at(v, "session_id"));
            let cached = live.is_none()
                && req["require_open"] == false
                && req["cached_caller"].is_object()
                && !req["cli_cmd"].is_string();
            let cwd_fence =
                (live_sid.is_none() && !cached).then(|| raw_str_at(req, "cwd").unwrap_or(""));
            let endpoint = live_endpoint.or_else(|| {
                pid(req).filter(|&p| {
                    // Neutral stdio and HTTP client PIDs are transport, not Claude endpoints.
                    caller_supplied_pid(req).ok().flatten().is_some()
                        || process_command(p).is_ok_and(|command| matches_process(&command))
                })
            });
            if endpoint.is_some_and(|p| {
                !process_command(p).is_ok_and(|command| {
                    interactive_command_or_desktop(req, p, &command).is_some_and(|kind| {
                        live_sid.is_some()
                            || req["require_open"] == false
                            || (matches_process(&command) && kind.is_attached(p))
                    })
                })
            }) {
                return Ok(error(
                    if req["require_open"] == true {
                        "SESSION_NOT_OPEN"
                    } else {
                        "BINDING_REQUIRED"
                    },
                    "Endpoint is not an interactive Claude process",
                ));
            }
            let binding = match bound_session(req, endpoint, cwd_fence) {
                Ok(binding) => binding,
                Err(_) if live_sid.is_some() => None, // A valid live response stands on its own.
                Err(e) => return Ok(error("BINDING_REQUIRED", e)),
            };
            let source = binding
                .as_ref()
                .filter(|(_, published)| live_sid.is_none_or(|sid| sid == published));
            let hint = match metadata_session(req, source) {
                Ok(hint) => hint,
                Err(e) => return Ok(error("INVALID_INPUT", e)),
            };
            let hook_id = source.and_then(|(record, _)| raw_str_at(record, "session_id"));
            if cached {
                match cached_caller(
                    req,
                    "claude",
                    hint.as_deref(),
                    hook_id,
                    matches_process,
                    |c| {
                        // An offline cache cannot adopt an ineligible hook binding,
                        // but a current binding can still prove that the cache is stale.
                        let latest = if binding.is_none() {
                            endpoint
                                .map(|p| endpoint_binding(req, p, None))
                                .transpose()
                                .map_err(|e| error("BINDING_REQUIRED", e))?
                                .flatten()
                        } else {
                            None
                        };
                        if let Some((record, published)) = binding.as_ref().or(latest.as_ref()) {
                            if binding_identity_changed(req, record, &c["process_identity"]) {
                                return Err(error(
                                    "BINDING_REQUIRED",
                                    "Endpoint process identity changed",
                                ));
                            }
                            if c["session_id"] != *published {
                                // Short-circuit the shared validator's fences on the obsolete ID.
                                return Err(error(
                                    "SESSION_SWITCHED",
                                    "Endpoint session binding changed",
                                ));
                            }
                        }
                        Ok(())
                    },
                ) {
                    Ok(Some(c)) => return Ok(json!({"ok":true,"caller":c})),
                    Err(e) if e["error_code"] != "SESSION_SWITCHED" => return Ok(e),
                    Err(_) | Ok(None) => {}
                }
            }
            if live_sid.is_none()
                && binding.is_none()
                && endpoint.is_some_and(|p| !interactive_candidate(req, p))
            {
                return Ok(error(
                    "BINDING_REQUIRED",
                    "A verified Claude binding is required for an endpoint without a terminal",
                ));
            }
            if let (Some(expected), Some(actual)) = (hint.as_deref(), live_sid) {
                if expected != actual {
                    return Ok(error("INVALID_INPUT", "Conflicting caller metadata"));
                }
            }
            let sid = match live_sid
                .map(str::to_string)
                .map(Ok)
                .unwrap_or_else(|| resolve_session(req, endpoint, hint.as_deref(), source))
            {
                Ok(s) => s,
                Err(e) => {
                    return Ok(error(
                        if e.starts_with("Conflicting") {
                            "INVALID_INPUT"
                        } else {
                            "BINDING_REQUIRED"
                        },
                        e,
                    ))
                }
            };
            let cwd = live
                .as_ref()
                .and_then(|v| raw_str_at(v, "cwd"))
                .or_else(|| raw_str_at(req, "cwd"))
                .unwrap_or("");
            let t = live
                .as_ref()
                .and_then(|v| str_at(v, "session_name"))
                .map(str::to_owned)
                .or_else(|| title(req, hook_id.unwrap_or(&sid), cwd));
            let c = caller(req, "claude", &sid, cwd, endpoint, t.as_deref());
            if live.is_none() && hint.is_none() && has_generic_session_mismatch(req, &sid, hook_id)
            {
                return Ok(error("BINDING_REQUIRED", "Caller session mismatch"));
            }
            if let Err(e) = verify(&c, req, hook_id) {
                return Ok(error("INVALID_INPUT", e));
            }
            if req["require_open"] == true && pid(req).map(|p| !alive(p)).unwrap_or(false) {
                return Ok(error("SESSION_NOT_OPEN", "Endpoint process is closed"));
            }
            Ok(json!({"ok":true,"caller":c}))
        }
        "probe" => {
            let endpoint = pid(req);
            let closed = |reason| json!({"ok":true,"status":"closed_definitive","reason":reason});
            let fence = || {
                let p = endpoint?;
                let current = match probe_process_identity(p) {
                    Ok(identity) => identity,
                    Err(status) => return Some(status),
                };
                if !str_at(&current, "command").is_some_and(|command| {
                    interactive_command_or_desktop(req, p, command).is_some()
                }) {
                    return Some(closed("Endpoint is not an interactive Claude process"));
                }
                binding_identity_changed(
                    req,
                    &read_json(&binding_path(req, p)).unwrap_or(Value::Null),
                    &current,
                )
                .then(|| closed("Endpoint process identity changed"))
            };
            if let Some(status) = fence() {
                return Ok(status);
            }
            let binding_before = endpoint.and_then(|p| fs::File::open(binding_path(req, p)).ok());
            let response = bridge(req);
            if let Some(status) = fence() {
                return Ok(status);
            }
            if !response.as_ref().is_ok_and(|v| v["ok"] == true)
                && endpoint.is_some_and(|p| !interactive_candidate(req, p))
            {
                return Ok(closed("Endpoint is not an interactive Claude process"));
            }
            match response {
                Ok(v) if v["ok"] == true => Ok(
                    json!({"ok":true,"status":if v["session_id"]==req["session_id"]{"alive"}else{"switched"},"current_session_id":v["session_id"],"reason":null}),
                ),
                Ok(v) => {
                    if let Some(p) = pid(req) {
                        remove_rejected_binding(
                            &binding_path(req, p),
                            binding_before.as_ref(),
                            &v,
                        )?;
                    }
                    Ok(
                        json!({"ok":true,"status":"transient_error","reason":response_diagnostic(&v,"Claude bridge rejected the request")}),
                    )
                }
                Err(_) => match resolve(req) {
                    Ok(current) => Ok(
                        json!({"ok":true,"status":if Some(current.as_str()) == raw_str_at(req,"session_id") {"alive"} else {"switched"},"current_session_id":current,"reason":null}),
                    ),
                    Err(reason) => {
                        Ok(json!({"ok":true,"status":"transient_error","reason":reason}))
                    }
                },
            }
        }
        "update_badge" => {
            let sid =
                validate_session(raw_str_at(req, "session_id").ok_or("Session ID is required")?)?;
            let p = pid(req).ok_or("Endpoint PID is required")?;
            let path = state(req).join(format!("sockets/claude-pid-{p}.sock"));
            update_badge(req, &path, p, &sid, matches_process)
        }
        "wake" => wake(req),
        _ => Ok(error("INVALID_INPUT", "Unknown plugin operation")),
    }
}
fn wake_requires_db(wake: &Value) -> bool {
    // Only explicitly standalone entries bypass membership; legacy rows remain tracked.
    wake["tracked"] != false
}

fn check_hook_wakes(req: &Value, wakes: Vec<Value>) -> (Vec<Value>, Vec<Value>) {
    let batches = wakes
        .iter()
        .filter(|wake| wake_requires_db(wake) && wake["output_delivered"] != true)
        .filter_map(|wake| str_at(wake, "batch_id"))
        .collect::<Vec<_>>();
    let path = state(req).join("state.sqlite");
    let rows = (|| -> Result<Vec<Value>> {
        if batches.is_empty() || !path.try_exists().map_err(|error| error.to_string())? {
            return Ok(Vec::new());
        }
        ReadOnlySqlite::open(&path, Duration::from_millis(500))?.rows_params(
            "SELECT s.batch_id,s.state,s.acknowledged_at_ms,s.hub_url,l.hub_url AS target_url,s.principal_id,l.principal_id AS target_principal,s.binding_generation,l.binding_generation AS target_generation,l.session_id,l.status FROM local_signals s JOIN local_listeners l ON s.hub=l.hub AND s.listener_id=l.listener_id WHERE s.batch_id IN (SELECT value FROM json_each(?)) AND l.harness='claude'",
            &[&json!(batches).to_string()],
        )
    })();
    let membership = match rows {
        Ok(rows) => {
            let mut by_batch = HashMap::<String, Vec<Value>>::new();
            for row in rows {
                if let Some(id) = str_at(&row, "batch_id") {
                    by_batch.entry(id.to_string()).or_default().push(row);
                }
            }
            Some(by_batch)
        }
        Err(error) => {
            if !matches!(
                error.as_str(),
                "Session database is busy" | "Session database deadline exceeded"
            ) {
                eprintln!("cito-claude-hook: {error}");
            }
            None
        }
    };
    let mut current = Vec::new();
    let mut stale = Vec::new();
    for wake in wakes {
        if wake["output_delivered"] == true || !wake_requires_db(&wake) {
            current.push(wake);
            continue;
        }
        let Some(membership) = &membership else {
            // No verdict: leave this row untouched for the next hook.
            continue;
        };
        let rows = str_at(&wake, "batch_id")
            .and_then(|id| membership.get(id))
            .map_or(&[][..], Vec::as_slice);
        // Inbox ACKs and batch reassignment commit to this same SQLite authority.
        // A rendered card is indivisible: never re-emit it with acknowledged rows
        // or ACK its remaining unread rows without displaying them.
        let unread = !rows.is_empty()
            && rows.len() as u64 == wake["expected_ack_count"].as_u64().unwrap_or(1)
            && rows.iter().all(|row| {
                row["state"] != "EXPIRED_UNSENT"
                    && row["acknowledged_at_ms"].is_null()
                    && row["status"] == "ACTIVE"
                    && row["session_id"] == wake["ack_session"]
                    && str_at(row, "hub_url").is_some()
                    && row["hub_url"] == row["target_url"]
                    && row["binding_generation"] == row["target_generation"]
                    && cito_native::core::auth::principal_ids_equal(
                        str_at(row, "principal_id").unwrap_or(""),
                        str_at(row, "target_principal").unwrap_or(""),
                    )
            });
        if unread {
            current.push(wake);
        } else {
            stale.push(wake);
        }
    }
    (current, stale)
}

#[cfg(test)]
#[test]
fn standalone_hook_wake_skips_unreadable_membership() {
    let root = std::env::temp_dir().join(format!("cito-claude-membership-{}", random_hex(12)));
    let sid = "session-a";
    let req = json!({"state_dir":root,"op":"wake","session_id":sid,"batch_id":"standalone","text":"standalone context"});
    let queued = handle(&req);
    let path = root.join("state.sqlite");
    fs::write(&path, [0; 512]).unwrap();
    let rows = drain_wakes(&req, &[sid]).unwrap();
    let (current, stale) = check_hook_wakes(&req, rows);
    fs::remove_dir_all(root).unwrap();

    assert_eq!(queued.unwrap()["outcome"], "delivered_unconfirmed");
    assert!(stale.is_empty());
    assert_eq!(current.len(), 1);
    assert_eq!(current[0]["tracked"], false);
    assert_eq!(current[0]["content"], "standalone context");
}

fn eligible_hook_wakes(
    req: &Value,
    sessions: &[&str],
    event: &str,
) -> Result<(Vec<Value>, Vec<Value>)> {
    let mut wakes = drain_wakes(req, sessions)?;
    if event == "Stop" {
        wakes.retain(|wake| wake["wake"] != false || wake["output_delivered"] == true);
    }
    Ok(check_hook_wakes(req, wakes))
}

fn local_hook_acks(req: &Value, wakes: Vec<Value>) -> Vec<Value> {
    let dir = state(req);
    wakes
        .into_iter()
        .filter(|wake| {
            if !wake_requires_db(wake) {
                return false;
            }
            let Some(key) = raw_str_at(wake, "ack_session").zip(str_at(wake, "batch_id")) else {
                return false;
            };
            // The shared transaction fences one batch. A revoked batch must not
            // short-circuit a different batch's durable ACK.
            acknowledge_queued_batches(&dir, "claude", [key]).is_ok()
        })
        .collect()
}

fn clear_session_badges(req: &Value, sid: &str, p: u32) -> Result<()> {
    badge(req, sid, None)?;
    if let Some(alias) = session_alias(req, sid)?.filter(|alias| alias == &format!("claude-{p}")) {
        badge(req, &alias, None)?;
    }
    Ok(())
}

fn hook_ack_confirmed(response: &Value, expected: usize) -> bool {
    response.get("error").is_none()
        && response["result"]["isError"] != true
        && response["result"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|item| {
                item["text"]
                    .as_str()
                    .and_then(|text| serde_json::from_str::<Value>(text).ok())
                    .is_some_and(|value| {
                        value["ok"] == true
                            && value["acknowledged_count"]
                                .as_u64()
                                .is_some_and(|count| count >= expected as u64)
                    })
            })
}

pub fn hook_main() {
    if std::env::args().any(|s| s == "--help" || s == "-h") {
        eprintln!("Usage: cito-claude-hook (reads a hook JSON payload on stdin)");
        return;
    }
    let mut continuation = None;
    let mut delivery_locks = Vec::new();
    let result = (|| -> Result<Value> {
        let mut raw = String::new();
        std::io::stdin()
            .take(4 * 1024 * 1024)
            .read_to_string(&mut raw)
            .map_err(|e| e.to_string())?;
        if raw.trim().is_empty() {
            return Ok(json!({}));
        }
        let input: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        let event = str_at(&input, "hook_event_name").unwrap_or("");
        if !EVENTS.contains(&event) {
            return Ok(json!({}));
        }
        let mut req = json!({"cwd":input["cwd"],"explicit_session_id":input["session_id"]});
        admit_plugin_request(&req)?;
        let p = hook_endpoint(&req);
        if !hook_parent_matches(p) {
            return Err(
                "SESSION_MISMATCH: A descendant hook cannot claim a parent endpoint".into(),
            );
        }
        if let Some(reason) = interactive_rejection(&req, p) {
            if debug_enabled(&req) {
                eprintln!("cito-claude-hook: skipped pid={p} event={event}: {reason}");
            }
            return Ok(json!({}));
        }
        let sid = match raw_str_at(&req, "explicit_session_id") {
            Some(s) => validate_session(s).map_err(|_| "Invalid Claude session identifier")?,
            None => match resolve(&req) {
                Ok(s) => s,
                Err(e) if !e.starts_with("Conflicting") => return Ok(json!({})),
                Err(e) => return Err(e),
            },
        };
        if event == "SessionEnd" {
            clear_session_badges(&req, &sid, p)?;
            let path = binding_path(&req, p);
            let _lock = FileLock::acquire(&path.with_extension("lock"))?;
            if read_json(&path).is_ok_and(|binding| {
                binding["session_id"] == sid
                    && str_at(&binding, "start")
                        .is_some_and(|start| process_start(p).as_deref() == Some(start))
            }) {
                fs::remove_file(path).map_err(|e| e.to_string())?;
            }
            remove_endpoint_alias(&req, &sid, p)?;
            return Ok(json!({}));
        }
        req["endpoint_pid"] = json!(p);
        let previous = record_binding(&req, p, &sid, raw_str_at(&req, "cwd").unwrap_or(""))?;
        let fallback = format!("claude-{p}");
        if sid != fallback
            && previous.as_ref().is_some_and(|row| {
                row["session_id"] == fallback
                    && str_at(row, "start")
                        .is_some_and(|start| process_start(p).as_deref() == Some(start))
            })
            && UnixStream::connect(state(&req).join(format!("sockets/claude-pid-{p}.sock"))).is_ok()
        {
            let path = binding_path(&req, p);
            let _lock = FileLock::acquire(&path.with_extension("lock"))?;
            let binding = read_json(&path)?;
            if canonical_hook_identity(&binding, p).is_some_and(|(bound, _)| bound == sid)
                && alias_for_fallback(&req, &fallback).is_none_or(|first| first == sid)
                && fallback_should_alias(&req, p, &sid)?
            {
                atomic_write(
                    &state(&req).join("claude/aliases").join(&sid),
                    format!("{fallback}\n").as_bytes(),
                )?;
            }
        }
        let alias = approved_session_alias(&req, &sid)?;
        let sessions: Vec<_> = alias
            .as_deref()
            .into_iter()
            .chain(std::iter::once(sid.as_str()))
            .collect();
        let mut ordered = sessions.clone();
        ordered.sort();
        ordered.dedup();
        for session in ordered {
            delivery_locks.push(FileLock::acquire(
                &queue(&req, session)?.with_extension("delivery.lock"),
            )?);
        }
        let owned_sessions = sessions.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (wakes, stale) = eligible_hook_wakes(&req, &sessions, event)?;
        if !stale.is_empty() {
            settle_wakes(&req, &owned_sessions, &stale, true)?;
        }
        if wakes.is_empty() {
            return Ok(json!({}));
        }
        let content = wakes
            .iter()
            .filter(|r| r["output_delivered"] != true)
            .filter_map(|r| r["content"].as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        for id in std::iter::once(sid.as_str()).chain(alias.as_deref()) {
            clear_unread_badge(&req, id);
        }
        let config_path = env_value(&req, "CITO_CONFIG_PATH")
            .map(|s| expand(&req, &s))
            .unwrap_or_else(|| state(&req).join("config.json"));
        let cfg = read_json(&config_path).unwrap_or(json!({}));
        // Hook ACKs historically skip a malformed source and try the next one.
        let port = env_value(&req, "CITO_DAEMON_PORT")
            .and_then(|env| resolve_daemon_port(Some(&env), None).ok())
            .unwrap_or_else(|| {
                resolve_daemon_port(None, cfg.get("daemonPort")).unwrap_or(DEFAULT_DAEMON_PORT)
            });
        let acks: Vec<_> = sessions.iter().filter_map(|session| {
            let ids: Vec<_> = wakes.iter().filter(|wake| wake["ack_session"] == *session).map(|wake| wake["batch_id"].clone()).collect();
            if ids.is_empty() { return None; }
            let expected = wakes.iter().filter(|wake| wake["ack_session"] == *session)
                .map(|wake| wake["expected_ack_count"].as_u64().unwrap_or(1).max(1) as usize)
                .fold(0usize, usize::saturating_add);
            Some((session.to_string(), expected, json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"cito_inbox","arguments":{"ack_all":false,"ack_ids":ids},"_meta":{"claudeSessionId":session,"cwd":req["cwd"]}}})))
        }).collect();
        continuation = Some((req.clone(), owned_sessions, wakes, port, acks));
        if content.is_empty() {
            Ok(json!({}))
        } else if event == "Stop" {
            Ok(json!({"decision":"block","reason":content}))
        } else {
            Ok(json!({"hookSpecificOutput":{"hookEventName":event,"additionalContext":content}}))
        }
    })();
    match result {
        Ok(v) => {
            let stdout = std::io::stdout();
            let mut output = stdout.lock();
            if writeln!(output, "{v}")
                .and_then(|_| output.flush())
                .is_err()
            {
                return;
            }
            if let Some((req, sessions, wakes, port, acks)) = continuation {
                if let Err(error) = settle_wakes(&req, &sessions, &wakes, false) {
                    eprintln!("cito-claude-hook: {error}");
                    return;
                }
                let mut confirmed = HashSet::new();
                for (session, expected, ack) in acks {
                    let response =
                        http_post_mcp(port, &ack.to_string(), Duration::from_millis(500))
                            .ok()
                            .filter(|r| r.status == 200)
                            .and_then(|r| serde_json::from_str::<Value>(&r.body).ok());
                    if response
                        .as_ref()
                        .is_some_and(|r| hook_ack_confirmed(r, expected))
                    {
                        confirmed.insert(session);
                    }
                }
                let (mut settled, pending): (Vec<_>, Vec<_>) =
                    wakes.into_iter().partition(|wake| {
                        raw_str_at(wake, "ack_session")
                            .is_some_and(|session| confirmed.contains(session))
                    });
                settled.extend(local_hook_acks(&req, pending));
                if let Err(error) = settle_wakes(&req, &sessions, &settled, true) {
                    eprintln!("cito-claude-hook: {error}");
                }
            }
        }
        Err(e) => {
            eprintln!("cito-claude-hook: {e}");
            emit(&json!({}));
        }
    }
}

pub fn main() {
    let mut line = String::new();
    let req = std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| e.to_string())
        .and_then(|_| serde_json::from_str::<Value>(&line).map_err(|e| e.to_string()));
    let req = match req {
        Ok(r) => r,
        Err(e) => {
            emit(&error("INVALID_INPUT", e));
            return;
        }
    };
    if let Err(e) = admit_plugin_request(&req) {
        emit(&error("INVALID_INPUT", e));
        return;
    }
    if req["op"] != "stdio_sidecar" {
        emit(&handle(&req).unwrap_or_else(|e| error("PLUGIN_EXEC_FAILED", e)));
        return;
    }
    if let Err(e) = sidecar(req) {
        eprintln!("Claude sidecar: {e}");
    }
}
type BadgeInodes = std::collections::HashMap<PathBuf, (u64, u64)>;

struct SidecarCleanup {
    path: PathBuf,
    inode: (u64, u64),
    badges: std::sync::Mutex<(bool, BadgeInodes)>,
}
impl SidecarCleanup {
    fn stop(&self) {
        use std::os::unix::fs::MetadataExt;
        if let Ok(mut guard) = self.badges.lock() {
            if guard.0 {
                return;
            }
            guard.0 = true;
            for (path, inode) in &guard.1 {
                if fs::symlink_metadata(path).is_ok_and(|m| (m.dev(), m.ino()) == *inode) {
                    let _ = fs::remove_file(path);
                }
            }
            guard.1.clear();
            remove_owned_bridge(&self.path, self.inode);
        }
    }
}
impl Drop for SidecarCleanup {
    fn drop(&mut self) {
        self.stop();
    }
}
static SIDECAR_PIPE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
static SIDECAR_STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
extern "C" fn sidecar_signal(_: libc::c_int) {
    SIDECAR_STOP.store(true, std::sync::atomic::Ordering::Relaxed);
    let fd = SIDECAR_PIPE.load(std::sync::atomic::Ordering::Relaxed);
    if fd >= 0 {
        // SAFETY: only an async-signal-safe write touches the installed nonblocking pipe.
        unsafe {
            libc::write(fd, [1u8].as_ptr().cast(), 1);
        }
    }
}
fn sidecar_watchdog(cleanup: std::sync::Arc<SidecarCleanup>) {
    let wake = match WakePipe::new() {
        Ok(wake) => wake,
        Err(error) => {
            eprintln!("Cannot create sidecar shutdown pipe: {error}");
            cleanup.stop();
            std::process::exit(1);
        }
    };
    SIDECAR_PIPE.store(wake.write_fd(), std::sync::atomic::Ordering::Relaxed);
    let eof = cleanup.clone();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            if line.is_err() {
                break;
            }
        }
        eof.stop();
        std::process::exit(0);
    });
    // SAFETY: the signal handler sets a lock-free atomic and writes a wake byte. Filesystem cleanup
    // and process exit run on an ordinary thread, never inside the signal handler.
    unsafe {
        libc::signal(
            libc::SIGTERM,
            sidecar_signal as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGINT,
            sidecar_signal as *const () as libc::sighandler_t,
        );
    }
    std::thread::spawn(move || {
        if !SIDECAR_STOP.load(std::sync::atomic::Ordering::Relaxed) {
            let _ = poll_until(
                &mut [libc::pollfd {
                    fd: wake.read_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                }],
                None,
            );
        }
        cleanup.stop();
        std::process::exit(0);
    });
}
fn alias_for_fallback(req: &Value, fallback: &str) -> Option<String> {
    fs::read_dir(state(req).join("claude/aliases"))
        .ok()?
        .flatten()
        .find_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            let value = fs::read_to_string(entry.path()).ok()?;
            if value.strip_suffix('\n').unwrap_or(&value) == fallback {
                validate_session(&name).ok()
            } else {
                None
            }
        })
}
fn transcript_time(path: &Path) -> Option<u64> {
    Some(
        fs::metadata(path)
            .ok()?
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_millis() as u64,
    )
}
fn latest_transcript(req: &Value, cwd: &str) -> Option<(String, u64)> {
    fs::read_dir(transcript_dir(req, cwd))
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry
                .file_name()
                .to_str()?
                .strip_suffix(".jsonl")?
                .to_string();
            if !is_valid_transcript_uuid(&name) {
                return None;
            }
            let time = transcript_time(&entry.path())?;
            Some((name, time))
        })
        .max_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)))
}
fn sidecar(req: Value) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    use std::sync::{Arc, Mutex};
    let p = pid(&req).ok_or("Endpoint PID is required")?;
    if let Some(reason) = interactive_rejection(&req, p) {
        if debug_enabled(&req) {
            eprintln!("cito-plugin-claude: skipped sidecar pid={p}: {reason}");
        }
        return Ok(());
    }
    let cwd = raw_str_at(&req, "cwd").unwrap_or("");
    // A claimed background job has its own native session ID. Do not adopt
    // caller environment inherited from the Claude process that parked it.
    let bg_spare = process_command(p)
        .is_ok_and(|command| is_bg_spare(&claude_arguments(&command).collect::<Vec<_>>()));
    let explicit = if bg_spare {
        None
    } else {
        metadata_session(&req, None)?
    };
    let env_socket = env_value(&req, "CLAUDE_CODE_MESSAGING_SOCKET").filter(|s| !s.is_empty());
    let env_token = env_value(&req, "CLAUDE_CODE_MESSAGING_TOKEN").filter(|s| !s.is_empty());
    let mut channel_req = req.clone();
    channel_req["_binding_source"] = json!("channel");
    let path = state(&req).join(format!("sockets/claude-pid-{p}.sock"));
    let parent = path.parent().ok_or("Invalid socket path")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    let listener = bind_bridge(&path)?;
    let metadata = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
    let cleanup = Arc::new(SidecarCleanup {
        path: path.clone(),
        inode: (metadata.dev(), metadata.ino()),
        badges: Mutex::new((false, std::collections::HashMap::new())),
    });
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
    // An unhooked process cannot attribute a workspace transcript to itself.
    let fallback = format!("claude-{p}");
    let mut alias_active = explicit.is_none();
    let mut first_transcript: Option<String> = None;
    let mut current = explicit.clone().unwrap_or_else(|| fallback.clone());
    if !bg_spare && (env_value(&req, "CLAUDE_CODE_ENTRYPOINT").is_some() || env_socket.is_some()) {
        record_binding(&channel_req, p, &current, cwd)?;
    }
    let mut last_active = now_ms();
    sidecar_watchdog(cleanup.clone());
    emit(&json!({"op":"ready","capabilities_patch":{"experimental":{"claude/channel":{}}}}));
    // Channel notifications are hints. Allow a healthy writer to submit the hint
    // before replying, but cap that handoff at 10 ms when stdout is blocked.
    // The durable queue remains authoritative; excess hints may be dropped.
    let (notify_tx, notify_rx) =
        std::sync::mpsc::sync_channel::<(String, std::sync::mpsc::SyncSender<()>)>(64);
    std::thread::spawn(move || {
        for (message, submitted) in notify_rx {
            let _ = writeln!(std::io::stdout().lock(), "{message}");
            let _ = submitted.try_send(());
        }
    });
    // Frame connections independently; only complete requests enter the serialized
    // endpoint state machine. An idle connection cannot spend another caller's deadline.
    let (framed_tx, framed_rx) = std::sync::mpsc::sync_channel(16);
    std::thread::spawn(move || {
        use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
        let active = Arc::new(AtomicUsize::new(0));
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            if active.load(Relaxed) >= 16 || stream.set_nonblocking(true).is_err() {
                continue;
            }
            active.fetch_add(1, Relaxed);
            let readers = active.clone();
            let framed = framed_tx.clone();
            if std::thread::Builder::new()
                .spawn(move || {
                    let deadline = std::time::Instant::now() + Duration::from_secs(2);
                    match read_bridge_frame(&mut stream, deadline) {
                        Ok(request) if stream.set_nonblocking(false).is_ok() => {
                            let _ = framed.try_send((stream, request));
                        }
                        _ => {}
                    }
                    readers.fetch_sub(1, Relaxed);
                })
                .is_err()
            {
                active.fetch_sub(1, Relaxed);
            }
        }
    });
    for (mut stream, v) in framed_rx {
        let result = (|| -> Result<Value> {
            if v["op"] == "ping" {
                return Ok(json!({"ok":true}));
            }
            if !interactive_candidate(&req, p) {
                return Ok(json!({"ok":false,"error":"SESSION_NOT_OPEN"}));
            }
            let mut next = explicit.clone();
            let mut cwd = cwd;
            let initial;
            if next.is_none() {
                initial = read_json(&binding_path(&req, p))?;
                if let Some((sid, workspace)) = canonical_hook_identity(&initial, p) {
                    let published = published_session(&req, sid, p)?;
                    alias_active = published != sid;
                    first_transcript = alias_active.then(|| sid.to_owned());
                    next = Some(published);
                    cwd = workspace.unwrap_or(cwd);
                }
            }
            let native;
            if next.is_none() {
                native = process_identity(p)
                    .ok()
                    .and_then(|identity| native_binding(&req, p, &identity));
                if let Some(record) = &native {
                    next = raw_str_at(record, "session_id").map(str::to_owned);
                    cwd = raw_str_at(record, "cwd").unwrap_or(cwd);
                    alias_active = false;
                    first_transcript = None;
                }
            }
            if next.is_none() {
                if bg_spare {
                    return Ok(json!({"ok":false,"error":"SESSION_NOT_OPEN"}));
                }
                if alias_active && first_transcript.is_none() {
                    first_transcript = alias_for_fallback(&req, &fallback);
                }
                let latest = latest_transcript(&req, cwd);
                if latest.is_some() && workspace_ambiguous(cwd, Some(p))? {
                    next = Some(fallback.clone());
                    alias_active = false;
                    first_transcript = None;
                } else if let Some((sid, _)) = &latest {
                    if alias_active && first_transcript.as_ref().is_none_or(|first| first == sid) {
                        let path = binding_path(&req, p);
                        let _lock = FileLock::acquire(&path.with_extension("lock"))?;
                        // If a hook has arrived, use its identity below instead of
                        // writing an alias from a workspace transcript.
                        if canonical_hook_identity(&read_json(&path)?, p).is_none() {
                            if session_alias(&req, sid)?.as_ref() == Some(&fallback) {
                                if published_session(&req, sid, p)? == fallback {
                                    next = Some(fallback.clone());
                                }
                            } else if fallback_should_alias(&req, p, sid)? {
                                atomic_write(
                                    &state(&req).join("claude/aliases").join(sid),
                                    format!("{fallback}\n").as_bytes(),
                                )?;
                                next = Some(fallback.clone());
                            }
                        }
                    }
                    alias_active = next.is_some();
                    first_transcript = alias_active.then(|| sid.clone());
                    if !alias_active {
                        next = Some(sid.clone());
                    }
                } else if let Some(sid) = &first_transcript {
                    if published_session(&req, sid, p)? != fallback {
                        first_transcript = None;
                    }
                }
            }
            let mut next = next.unwrap_or_else(|| fallback.clone());
            let binding = record_binding(&channel_req, p, &next, cwd)?;
            if let Some((sid, workspace)) =
                binding.as_ref().and_then(|v| canonical_hook_identity(v, p))
            {
                // A hook can commit while this request waits for the leaf lock.
                next = published_session(&req, sid, p)?;
                alias_active = next != sid;
                first_transcript = alias_active.then(|| sid.to_owned());
                if let Some(workspace) = workspace.filter(|&path| path != cwd) {
                    cwd = workspace;
                }
            }
            if next != current {
                current = next;
                last_active = now_ms();
            }
            let transcript = if alias_active {
                first_transcript.as_deref().unwrap_or(&current)
            } else {
                &current
            };
            let endpoint = read_json(&binding_path(&req, p))?;
            let bound_socket = raw_str_at(&endpoint, "messaging_socket");
            if v["op"] == "identify" {
                return Ok(
                    json!({"ok":true,"endpoint_pid":p,"session_id":current,"cwd":cwd,"uds":env_socket.is_some() || bound_socket.is_some(),"session_name":title(&req,transcript,cwd).unwrap_or_else(||Path::new(cwd).file_name().and_then(|s|s.to_str()).unwrap_or("session").into()),"updated_at_ms":last_active.max(transcript_time(&transcript_dir(&req,cwd).join(format!("{transcript}.jsonl"))).unwrap_or(0))}),
                );
            }
            if v["session_id"] != current {
                return Ok(json!({"ok":false,"error":"SESSION_MISMATCH"}));
            }
            if v["op"] == "status" {
                if !v["badge"].is_null() && !v["badge"].is_string() {
                    return Ok(json!({"ok":false,"error":"INVALID_REQUEST"}));
                }
                let mut guard = cleanup
                    .badges
                    .lock()
                    .map_err(|_| "Badge state lock poisoned")?;
                if guard.0 {
                    return Ok(json!({"ok":false,"error":"BRIDGE_CLOSED"}));
                }
                badge(&req, &current, v["badge"].as_str())?;
                let badge_path = state(&req).join("claude/badges").join(&current);
                if let Ok(m) = fs::metadata(&badge_path) {
                    guard.1.insert(badge_path, (m.dev(), m.ino()));
                } else {
                    guard.1.remove(&badge_path);
                }
                return Ok(json!({"ok":true}));
            }
            let Some(batch) = str_at(&v, "batch_id") else {
                return Ok(json!({"ok":false,"error":"INVALID_REQUEST"}));
            };
            if !v["content"].is_string()
                || !matches!(v["op"].as_str(), Some("deliver" | "deliver_uds"))
            {
                return Ok(json!({"ok":false,"error":"INVALID_REQUEST"}));
            }
            let Some(deadline) = v["deadline_ms"].as_u64() else {
                return Ok(json!({"ok":false,"error":"INVALID_REQUEST"}));
            };
            let expired_reply = || json!({"ok":false,"error":"DEADLINE_EXPIRED"});
            if expired(Some(deadline)) {
                return Ok(expired_reply());
            }
            let wake = json!({"batch_id":v["batch_id"],"text":v["content"],"wake":v["wake"],"signals":v["signals"]});
            if v["op"] == "deliver_uds" {
                if transcript == fallback {
                    // A PID alias without its canonical session is not a Claude wire ID.
                    return Ok(json!({"ok":true,"unavailable":true}));
                }
                let socket = bound_socket
                    .or(env_socket.as_deref())
                    .or_else(|| raw_str_at(&v, "messaging_socket"));
                let Some(socket) = socket else {
                    return Ok(json!({"ok":true,"unavailable":true}));
                };
                // Never send a stored credential to a different pathname supplied over IPC.
                let token = if bound_socket == Some(socket) {
                    raw_str_at(&endpoint, "messaging_token")
                } else if env_socket.as_deref() == Some(socket) {
                    env_token.as_deref()
                } else {
                    None
                };
                // The bridge may publish a PID alias; Claude expects its real session ID.
                let route = deliver_uds(
                    &req,
                    &current,
                    transcript,
                    &wake,
                    socket,
                    token,
                    Some(deadline),
                )?;
                return Ok(match route {
                    WakeRoute::Unavailable => json!({"ok":true,"unavailable":true}),
                    WakeRoute::Queued { .. } => json!({"ok":true,"queued":true}),
                    WakeRoute::Unknown => json!({"ok":false,"error":"DELIVERY_UNKNOWN"}),
                    WakeRoute::Expired => expired_reply(),
                    WakeRoute::Delivered => {
                        last_active = now_ms();
                        json!({"ok":true,"delivered":true,"via":"uds"})
                    }
                });
            }
            let appended = match append_wake(&req, &current, &wake, Some(deadline))? {
                WakeRoute::Queued { appended } => appended,
                WakeRoute::Delivered => return Ok(json!({"ok":true,"delivered":true,"via":"uds"})),
                WakeRoute::Unknown => return Ok(json!({"ok":false,"error":"DELIVERY_UNKNOWN"})),
                WakeRoute::Expired => return Ok(expired_reply()),
                WakeRoute::Unavailable => return Ok(json!({"ok":true,"unavailable":true})),
            };
            if appended && immediate_wake_allowed(&req, &current, &wake) && !expired(Some(deadline))
            {
                last_active = now_ms();
                let (submitted_tx, submitted_rx) = std::sync::mpsc::sync_channel(1);
                let message = json!({"jsonrpc":"2.0","method":"notifications/claude/channel","params":{"content":v["content"],"meta":{"origin":"cito","batch_id":batch}}}).to_string();
                // The reader's 1 MiB frame budget includes the terminating newline.
                if message.len() < 1_048_576 && notify_tx.try_send((message, submitted_tx)).is_ok()
                {
                    let _ = submitted_rx.recv_timeout(Duration::from_millis(10));
                }
            }
            Ok(json!({"ok":true,"delivered":true,"deduplicated":!appended}))
        })();
        let mut response = result.unwrap_or_else(|e| {
            // Delivery returns Err only before writing; post-write failures are Unknown.
            let error = if matches!(v["op"].as_str(), Some("deliver" | "deliver_uds")) {
                "DELIVERY_REJECTED"
            } else {
                "DELIVERY_FAILED"
            };
            json!({"ok":false,"error":error,"message":e})
        });
        if let Some(id) = v.get("id") {
            response["id"] = id.clone();
        }
        let Ok(mut frame) = serde_json::to_vec(&response) else {
            continue;
        };
        frame.push(b'\n');
        if stream
            .set_write_timeout(Some(Duration::from_secs(2)))
            .is_ok()
        {
            let _ = stream.write_all(&frame);
        }
    }
    cleanup.stop();
    Ok(())
}
