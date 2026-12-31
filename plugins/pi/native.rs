use crate::support::*;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
fn matches_process(command: &str) -> bool {
    agent_harness(command) == Some("pi")
}
fn paths(req: &Value) -> (PathBuf, PathBuf) {
    (
        config_home(req, "CITO_PI_HOME", "~/.pi/agent"),
        raw_str_at(req, "plugin_dir")
            .map(|s| expand(req, s))
            .unwrap_or_else(|| state(req).join("runtime/plugins/pi")),
    )
}
fn package_source(entry: &Value) -> Option<&str> {
    entry
        .as_str()
        .or_else(|| entry.get("source")?.as_str())
        .filter(|source| !source.is_empty())
}

fn normalize_package_path(path: &Path) -> PathBuf {
    use std::path::Component;
    // Pi resolves local package sources relative to the settings file, without
    // requiring the package to exist or resolving symlinks.
    let mut resolved = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                resolved.pop();
            }
            Component::CurDir => {}
            _ => resolved.push(component),
        }
    }
    resolved
}

fn legacy_extension_owned(path: &Path, packages: &[&Path]) -> Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.to_string()),
    };
    if metadata.is_symlink() {
        let target = fs::read_link(path).map_err(|e| e.to_string())?;
        let target = normalize_package_path(&path.with_file_name(target));
        return Ok(packages.iter().any(|p| target == p.join("cito-bridge.ts")));
    }
    if !metadata.is_file() {
        return Ok(false);
    }
    // The pre-package installer copied the bridge here. Check its distinctive
    // registration and socket protocol, not the user's chosen filename alone.
    let mut source = Vec::new();
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .and_then(|file| file.take(128 * 1024).read_to_end(&mut source))
        .map_err(|e| e.to_string())?;
    let source = String::from_utf8_lossy(&source);
    Ok(source.contains("\"cito-notification\"")
        && source.contains("`pi-pid-${process.pid}.sock`")
        && source.contains("CITO_STATE_DIR"))
}

fn extensions_disabled(entry: &Value) -> bool {
    entry["extensions"].as_array().is_some_and(Vec::is_empty)
}

fn setup(req: &Value) -> Result<Value> {
    let (home, package) = paths(req);
    let settings = home.join("settings.json");
    let mcp_paths = [home.join("mcp.json"), home.join("mcp/global.mcp.json")];
    let legacy = home.join("extensions/cito-bridge.ts");
    let legacy_package = state(req).join("plugins/pi");
    let runtime_package = state(req).join("runtime/plugins/pi");
    let op = str_at(req, "op").unwrap_or("");
    let shim = normalize_package_path(&state(req).join("bin/cito-mcp"));
    let package = normalize_package_path(&package);
    let legacy_package = normalize_package_path(&legacy_package);
    let runtime_package = normalize_package_path(&runtime_package);
    let user_home = crate::support::home(req);
    let source_path =
        |source: &str| normalize_package_path(&home.join(expand_home_path(source, &user_home)));
    let owned_mcp = |bytes: &[u8]| {
        let value = serde_json::from_slice::<Value>(bytes).ok()?;
        let command = value["mcpServers"]["cito"]["command"].as_str()?;
        (is_cito_mcp_command(command, false)
            || normalize_package_path(&expand(req, command)) == shim)
            .then_some(value)
    };
    let owns_mcp_file = |path: &Path| -> Result<bool> {
        Ok(read_optional_bytes(path)?
            .as_deref()
            .and_then(owned_mcp)
            .is_some())
    };
    let legacy_packages = [
        package.as_path(),
        legacy_package.as_path(),
        runtime_package.as_path(),
    ];
    let owned_legacy = || legacy_extension_owned(&legacy, &legacy_packages);
    if op == "setup_inspect" {
        let v = read_json(&settings)?;
        // Host registration survives missing staged assets; setup owns integrity checks.
        let mut configured = v["packages"].as_array().is_some_and(|entries| {
            entries
                .iter()
                .filter(|entry| !extensions_disabled(entry))
                .filter_map(package_source)
                .any(|source| {
                    let path = source_path(source);
                    path == package
                        || (req.get("plugin_dir").is_none_or(Value::is_null)
                            && path == legacy_package)
                })
        }) && !owned_legacy()?;
        for path in &mcp_paths {
            configured &= !owns_mcp_file(path)?;
        }
        let mut paths = vec![settings];
        paths.extend(mcp_paths);
        paths.push(legacy);
        return Ok(
            json!({"ok":true,"installed":home.exists(),"configured":configured,"paths":paths}),
        );
    }
    let remove = op == "setup_remove";
    let mut actions = vec![json_mutate(req, "pi", &settings, |v| {
        let mut packages = match v.get("packages") {
            Some(Value::Array(a)) => a.clone(),
            None => vec![],
            _ => return Err("Pi packages must be an array".into()),
        };
        let mut retained = false;
        packages.retain_mut(|entry| {
            let Some(source) = package_source(entry) else {
                return true;
            };
            if matches!(source, "npm:@tefx/cito" | "@tefx/cito") {
                return false;
            }
            let path = source_path(source);
            if path == package {
                if remove || retained {
                    return false;
                }
                retained = true;
                if extensions_disabled(entry) {
                    entry["extensions"] = json!(["cito-bridge.ts"]);
                }
                return true;
            }
            path != legacy_package && path != runtime_package
        });
        if !remove && !retained {
            packages.push(json!(package));
        }
        if packages.is_empty() {
            v.as_object_mut().map(|o| o.remove("packages"));
        } else {
            v["packages"] = json!(packages);
        }
        Ok(())
    })?];
    for path in &mcp_paths {
        // Malformed JSON (including invalid UTF-8) does not prove ownership.
        // Leave it untouched and continue cleaning the extension and lease.
        if !owns_mcp_file(path)? {
            continue;
        }
        actions.push(mutate(req, "pi", path, |old| {
            let Some(mut value) = old.and_then(|text| owned_mcp(text.as_bytes())) else {
                return Ok(old.map(str::to_owned));
            };
            if let Some(servers) = value.get_mut("mcpServers").and_then(Value::as_object_mut) {
                servers.remove("cito");
                if servers.is_empty() {
                    value.as_object_mut().map(|o| o.remove("mcpServers"));
                }
            }
            serde_json::to_string_pretty(&value)
                .map(|s| Some(format!("{s}\n")))
                .map_err(|e| e.to_string())
        })?);
    }
    if owned_legacy()? {
        actions.push(remove_legacy_file(req, "pi", &legacy)?);
    }
    remove_setup_runtime(req, "pi", Some("pi-pid-"))?;
    Ok(json!({"ok":true,"actions":actions}))
}
fn socket_path(req: &Value, p: u32) -> PathBuf {
    state(req).join(format!("sockets/pi-pid-{p}.sock"))
}
fn watch_path(req: &Value, p: u32) -> PathBuf {
    state(req).join(format!("pi/endpoints/pi-pid-{p}.watch"))
}
fn request_socket(
    req: &Value,
    p: u32,
    request: &Value,
    failure: &mut Option<ErrorKind>,
) -> Result<Value> {
    let path = socket_path(req, p);
    let reply = socket_call_observe_connect(&path, request, |kind| *failure = Some(kind));
    if reply.is_err() && !path.exists() {
        nudge_missing_socket(req, p);
    }
    reply
}
fn set_badge(req: &Value, p: u32, command: impl FnOnce(u32) -> Result<String>) -> Result<Value> {
    let path = socket_path(req, p);
    let clearing = req["badge"].is_null();
    let original = if clearing {
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_socket() => Some((meta.dev(), meta.ino())),
            Ok(_) => None,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                // A published lease can outlive the socket during repair. An
                // endpoint that never published has no badge to clear.
                if !watch_path(req, p).try_exists().map_err(|e| e.to_string())? {
                    return Ok(json!({"ok":true}));
                }
                None
            }
            Err(error) => return Err(error.to_string()),
        }
    } else {
        None
    };
    let frame = json!({"op":"status","session_id":req["session_id"],"badge":req["badge"],"unread_count":req["unread_count"]});
    let mut failure = None;
    match request_socket(req, p, &frame, &mut failure) {
        Ok(reply) if clearing && reply["error"] == "SESSION_MISMATCH" => Ok(json!({"ok":true})),
        Err(error) if clearing => {
            // No live acknowledgement. A departed process or a positively
            // identified replacement can no longer hold the Pi badge.
            if alive(p) {
                let command = command(p)?;
                if process_arguments(&command).next().is_none() || matches_process(&command) {
                    return Err(error);
                }
            }
            if let Some(inode) = original.filter(|_| failure == Some(ErrorKind::ConnectionRefused))
            {
                remove_owned_bridge(&path, inode);
            }
            Ok(json!({"ok":true}))
        }
        reply => reply,
    }
}

fn nudge_missing_socket(req: &Value, p: u32) {
    let watch = watch_path(req, p);
    if !watch.is_file() || !process_command(p).is_ok_and(|command| matches_process(&command)) {
        return;
    }
    // Do not create a sentinel or follow a symlink. Write to the watched inode.
    if let Ok(mut file) = fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(watch)
    {
        if file.metadata().is_ok_and(|metadata| metadata.is_file()) {
            let _ = file.write_all(b"1");
        }
    }
}
fn identify(req: &Value, p: u32, failure: &mut Option<ErrorKind>) -> Result<Value> {
    let response = request_socket(req, p, &json!({"op":"identify"}), failure)?;
    if response["ok"] != true {
        let _ = fs::remove_file(endpoint_cache(req, p));
    }
    Ok(response)
}
fn allow_process_only(req: &Value) -> bool {
    env_value(req, "CITO_PI_PROCESS_DISCOVERY").as_deref() == Some("1")
        && env_value(req, "CITO_PI_REQUIRE_BRIDGE").as_deref() != Some("1")
}
fn interactive_candidate(req: &Value, pid: u32) -> Result<bool> {
    if req["op"] != "discover_sessions" {
        return Ok(true);
    }
    let command = process_command(pid)?;
    if has_harness_ancestor(pid, |ancestor, command| {
        is_agent_harness(command) || live_bridge(req, "pi", ancestor)
    }) {
        return Ok(false);
    }
    if !process_has_tty(pid)
        && env_value(req, "CITO_PI_ALLOW_HEADLESS_DISCOVERY").as_deref() != Some("1")
    {
        return Ok(false);
    }
    let args: Vec<_> = process_arguments(&command).collect();
    Ok(!args.iter().any(|a| {
        matches!(
            *a,
            "--print" | "-p" | "--no-session" | "--version" | "--help"
        ) || matches!(*a, "--mode=rpc" | "--mode=json")
    }) && !args
        .windows(2)
        .any(|w| w[0] == "--mode" && matches!(w[1], "rpc" | "json")))
}
fn prompt_about(row: &Value) -> Option<String> {
    let message = &row["message"];
    if row["type"] != "message" || message["role"] != "user" {
        return None;
    }
    let content = &message["content"];
    let parts = content.as_str().into_iter().chain(
        content
            .as_array()
            .into_iter()
            .flatten()
            .filter(|part| part["type"] == "text")
            .filter_map(|part| part["text"].as_str()),
    );
    Some(sanitize_about_text(&parts.collect::<Vec<_>>().join("\n")))
}
const ABOUT_LINE_BREAKS: [char; 5] = ['\r', '\n', '\u{85}', '\u{2028}', '\u{2029}'];

fn strip_skill_prefix(mut remaining: &str) -> &str {
    const OPEN: &str = "<skill";
    const CLOSE: &str = "</skill>";
    const HORIZONTAL: [char; 2] = [' ', '\t'];
    let line_break = |ch| ABOUT_LINE_BREAKS.contains(&ch);
    let opener = |text: &str| {
        text.strip_prefix(OPEN)
            .is_some_and(|tail| tail.starts_with(['>', ' ', '\t']))
    };
    let closes_at = |text: &str| {
        text.strip_prefix(CLOSE).is_some_and(|tail| {
            let next = tail.trim_start_matches(HORIZONTAL);
            next.is_empty() || next.starts_with(ABOUT_LINE_BREAKS) || opener(next)
        })
    };

    loop {
        remaining = remaining.trim_start_matches(|ch| HORIZONTAL.contains(&ch) || line_break(ch));
        if !opener(remaining) {
            return remaining;
        }
        let opening = &remaining[OPEN.len()..];
        let Some(end) = opening.find(|ch| ch == '>' || line_break(ch)) else {
            return remaining;
        };
        let Some(body) = opening[end..].strip_prefix('>') else {
            return remaining;
        };

        let body = body.trim_start_matches(HORIZONTAL);
        let close = if body.starts_with(ABOUT_LINE_BREAKS) {
            // Only a close at the start of a body line can end a multiline wrapper.
            let mut lines = body;
            let mut close = None;
            while let Some((i, ch)) = lines.char_indices().find(|&(_, ch)| line_break(ch)) {
                lines = lines[i + ch.len_utf8()..].trim_start_matches(HORIZONTAL);
                if closes_at(lines) {
                    close = Some(lines);
                    break;
                }
            }
            close
        } else {
            body.char_indices()
                .find(|&(i, ch)| line_break(ch) || (ch == '<' && body[i..].starts_with(CLOSE)))
                .map(|(i, _)| &body[i..])
                .filter(|text| closes_at(text))
        };
        let Some(close) = close else {
            return remaining;
        };
        remaining = &close[CLOSE.len()..];
    }
}

fn sanitize_about_text(raw: &str) -> String {
    let remaining = strip_skill_prefix(raw);
    let text = remaining
        .split_once("Nunc working memory (session-local")
        .map_or(remaining, |(prefix, _)| prefix);
    for line in text.split(ABOUT_LINE_BREAKS) {
        let line: String = line
            .chars()
            .filter(|ch| ch.is_whitespace() || !ch.is_control())
            .collect();
        let summary = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if !summary.is_empty() {
            let mut short: String = summary.chars().take(80).collect();
            if short.ends_with(' ') {
                short.pop();
            }
            return short;
        }
    }
    String::new()
}
fn transcripts<'a>(req: &Value, cwd: &'a str) -> impl Iterator<Item = (fs::DirEntry, String)> + 'a {
    // Pi owns this directory format; its encoding is lossy. The actual lookup
    // key is (directory, header cwd), not the encoded name alone.
    let encoded = format!(
        "--{}--",
        cwd.strip_prefix('/')
            .unwrap_or(cwd)
            .replace(['/', '\\', ':'], "-")
    );
    fs::read_dir(paths(req).0.join("sessions").join(encoded))
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            entry.path().extension().is_some_and(|s| s == "jsonl")
                && entry.file_type().is_ok_and(|kind| kind.is_file())
        })
        .filter_map(move |entry| {
            let mut reader = BufReader::new(fs::File::open(entry.path()).ok()?);
            let mut line = String::new();
            reader.read_line(&mut line).ok()?;
            let header: Value = serde_json::from_str(&line).ok()?;
            if header["type"] != "session" || header["cwd"] != cwd {
                return None;
            }
            let sid = raw_str_at(&header, "id")?.to_owned();
            Some((entry, sid))
        })
}
fn transcript_projection(req: &Value, path: &Path, cwd: &str, sid: &str) -> Result<Value> {
    // Existing projections may have lost the about boundary; recover from source.
    let value = cached_file_projection(req, "pi/transcript-cache-v3/about-v4", path, || {
        let file = fs::File::open(path).map_err(|e| e.to_string())?;
        let mut lines = BufReader::new(file).lines();
        let header: Value = serde_json::from_str(
            &lines
                .next()
                .ok_or("Missing Pi session header")?
                .map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        if header["type"] != "session" || header["cwd"] != cwd || header["id"] != sid {
            return Err("Pi session header changed".into());
        }
        let mut value = json!({"session_id":sid,"cwd":cwd});
        if let Some(name) = str_at(&header, "session_name").or_else(|| str_at(&header, "name")) {
            value["session_name"] = json!(name);
        }
        for line in lines {
            let line = line.map_err(|e| e.to_string())?;
            let Ok(row) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if value["about"].is_null() {
                if let Some(about) = prompt_about(&row) {
                    value["about"] = json!(about);
                }
            }
            if row["type"] == "session_info" {
                if let Some(name) = str_at(&row, "session_name").or_else(|| str_at(&row, "name")) {
                    value["session_name"] = json!(name);
                }
            }
        }
        Ok(value)
    })?;
    // Legacy projections lack cwd; the freshly read header and cache vnode
    // fingerprint still bind them to this source file.
    if value["session_id"] != sid || value.get("cwd").is_some_and(|stored| stored != cwd) {
        return Err("Pi session projection does not match the header".into());
    }
    Ok(value)
}
// Session files are hints for live, same-user processes, never evidence of bridge readiness.
fn process_candidates(
    req: &Value,
    out: &mut Vec<(u32, Value)>,
    refused: &HashSet<u32>,
) -> Result<()> {
    if env_value(req, "CITO_PI_PROCESS_DISCOVERY").as_deref() == Some("0") {
        return Ok(());
    }
    let inspection = setup(
        &json!({"op":"setup_inspect","env":req["env"],"state_dir":req["state_dir"],"plugin_dir":req["plugin_dir"]}),
    )?;
    if inspection["configured"] != true {
        return Ok(());
    }
    let all_processes = user_processes()?;
    let mut processes: Vec<u32> = all_processes
        .iter()
        .copied()
        .filter(|p| {
            !out.iter().any(|(pid, _)| pid == p)
                && (refused.contains(p) || !socket_path(req, *p).exists())
                && process_command(*p).is_ok_and(|command| matches_process(&command))
        })
        .collect();
    // Stable ordering makes the shared-cwd session assignment consistent across requests.
    processes.sort_unstable();
    for p in processes {
        // A connect refusal is not a slow bridge. Leave the old inode alone and
        // admit process-only discovery for the independently verified Pi PID.
        if (!refused.contains(&p) && socket_path(req, p).exists())
            || !interactive_candidate(req, p).unwrap_or(false)
        {
            continue;
        }
        let identity = match process_identity(p) {
            Ok(identity) => identity,
            Err(_) => continue,
        };
        if !matches_process(str_at(&identity, "command").unwrap_or("")) {
            continue;
        }
        let Ok(cwd) = process_cwd(p) else { continue };
        let cwd = cwd.as_str();
        let basename = Path::new(cwd)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(cwd);
        let mut v = json!({"session_id":format!("pid-{p}"),"session_name":basename,"cwd":cwd,
            "about":Value::Null,"about_version":ABOUT_VERSION});
        // CWD alone cannot attribute a transcript when another live process shares it.
        let shared_cwd = all_processes.iter().any(|other| {
            *other != p
                && process_command(*other).is_ok_and(|cmd| matches_process(&cmd))
                && process_cwd(*other).is_ok_and(|path| path == cwd)
        });
        let latest = (!shared_cwd)
            .then(|| {
                transcripts(req, cwd)
                    .filter_map(|(entry, sid)| {
                        Some((entry.metadata().ok()?.modified().ok()?, entry.path(), sid))
                    })
                    .max()
            })
            .flatten();
        if let Some((modified, path, sid)) = latest {
            if let Ok(projection) = transcript_projection(req, &path, cwd, &sid) {
                v["session_id"] = json!(sid);
                v["about"] = projection["about"].clone();
                if let Some(name) = projection.get("session_name") {
                    v["session_name"] = name.clone();
                }
                v["updated_at_ms"] = json!(modified
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0));
            }
        }
        if out
            .iter()
            .any(|(_, earlier)| earlier["session_id"] == v["session_id"])
        {
            v["session_id"] = json!(format!("pid-{p}"));
            v["session_name"] = json!(basename);
            v["about"] = Value::Null;
        }
        if !allow_process_only(req) {
            v["needs_reload"] = json!(true);
        }
        // Fence PID reuse while vnode and session metadata were read.
        match process_identity(p) {
            Ok(current) if current == identity => out.push((p, v)),
            Ok(_) => {}
            Err(_) => {}
        }
    }
    Ok(())
}
const ABOUT_VERSION: u64 = 3;

fn recover_about(req: &Value, p: u32, identity: Option<&Value>, session: &mut Value) -> Result<()> {
    session["about"] = Value::Null;
    if let Some(((sid, cwd), identity)) = raw_str_at(session, "session_id")
        .zip(raw_str_at(session, "cwd"))
        .zip(identity)
    {
        let about = transcripts(req, cwd)
            .filter(|(_, header_id)| header_id == sid)
            .find_map(|(entry, _)| {
                let projection = transcript_projection(req, &entry.path(), cwd, sid).ok()?;
                projection["about"].as_str().map(str::to_owned)
            });
        // Fence PID reuse while reading the transcript.
        if &process_identity(p)? != identity {
            return Err("Endpoint identity changed".into());
        }
        session["about"] = json!(about);
    }
    session["about_version"] = json!(ABOUT_VERSION);
    Ok(())
}

fn endpoint_cache(req: &Value, p: u32) -> PathBuf {
    state(req).join(format!("pi/endpoints/{p}.json"))
}

fn cached_process_session(req: &Value, p: u32) -> Result<Value> {
    let cached = read_json(&endpoint_cache(req, p))?;
    let identity = process_identity(p)?;
    if cached["identity"] != identity
        || !matches_process(str_at(&identity, "command").unwrap_or(""))
    {
        return Err("Endpoint identity changed".into());
    }
    let mut session = cached["session"].clone();
    if !session.is_object() || session.get("ok").is_some() {
        return Err("No process-only Pi session observation".into());
    }
    if session["about_version"] != ABOUT_VERSION {
        recover_about(req, p, Some(&identity), &mut session)?;
    }
    Ok(session)
}
fn publish_endpoint(req: &Value, p: u32, identity: &Value, session: &Value) -> Result<()> {
    let path = endpoint_cache(req, p);
    let entry = json!({"identity":identity,"session":session});
    if read_json(&path).ok().as_ref() != Some(&entry) {
        atomic_write(&path, entry.to_string().as_bytes())?;
    }
    Ok(())
}
enum SocketCandidate {
    Session(Value),
    Refused,
}

fn socket_candidates(req: &Value) -> Result<Vec<(u32, SocketCandidate)>> {
    // Directory discovery includes sentinels even when process-only discovery is disabled.
    if let Ok(entries) = fs::read_dir(state(req).join("pi/endpoints")) {
        for entry in entries.flatten() {
            if let Some(p) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_prefix("pi-pid-"))
                .and_then(|name| name.strip_suffix(".watch"))
                .and_then(|id| id.parse::<u32>().ok())
                .filter(|p| !socket_path(req, *p).exists())
            {
                nudge_missing_socket(req, p);
            }
        }
    }
    let request = req.clone();
    inspect_socket_endpoints(req, "pi-pid-", move |p, _| {
        let req = &request;
        let mut failure = None;
        let reply = identify(req, p, &mut failure);
        if failure == Some(ErrorKind::ConnectionRefused) {
            return Some(SocketCandidate::Refused);
        }
        let mut v = reply.ok()?;
        if v["ok"] != true
            || !interactive_candidate(req, p).unwrap_or(false)
            || raw_str_at(&v, "session_id").is_none()
            || raw_str_at(&v, "cwd").is_none()
        {
            return None;
        }
        let identity = process_identity(p).ok();
        if v["about_version"] != ABOUT_VERSION {
            recover_about(req, p, identity.as_ref(), &mut v).ok()?;
        }
        if let Some(identity) = identity {
            let _ = publish_endpoint(req, p, &identity, &v);
        }
        Some(SocketCandidate::Session(v))
    })
}
type Candidates = (Vec<(u32, Value)>, bool, Option<String>);
fn candidates(req: &Value) -> Result<Candidates> {
    let resolve = matches!(str_at(req, "op"), Some("resolve_caller" | "verify"));
    let mut refused = HashSet::new();
    if resolve || req["op"] == "probe" || pid(req).is_some() {
        let roots = if resolve {
            caller_pid_roots(req).unwrap_or_default()
        } else {
            pid(req).into_iter().collect()
        };
        let mut responded = false;
        let mut searched = Vec::new();
        for p in endpoint_pid_walk(roots, if resolve { 5 } else { 0 }, matches_process) {
            searched.push(p);
            let mut failure = None;
            let reply = identify(req, p, &mut failure);
            let live = reply.is_ok();
            if failure == Some(ErrorKind::ConnectionRefused) {
                refused.insert(p);
            }
            // A PID identifies an invocation, not the session it currently has
            // open. A slow or broken bridge must not authorize its old session,
            // even if the same PID or the caller's expected session matches.
            if let Err(error) = &reply {
                if !matches!(
                    failure,
                    Some(ErrorKind::NotFound | ErrorKind::ConnectionRefused)
                ) {
                    return Ok((vec![], true, Some(error.clone())));
                }
            }
            let response = if !live && req["op"] == "probe" && allow_process_only(req) {
                let mut inspection = req.clone();
                inspection["op"] = json!("setup_inspect");
                if setup(&inspection)?["configured"] == true {
                    cached_process_session(req, p)
                } else {
                    reply
                }
            } else {
                reply
            };
            if let Ok(mut v) = response {
                responded |= live;
                if live && v["ok"] != true {
                    return Ok((
                        vec![],
                        true,
                        Some(response_diagnostic(&v, "Pi bridge rejected identification")),
                    ));
                }
                if (v["ok"] == true || (!live && v.get("ok").is_none()))
                    && raw_str_at(&v, "session_id").is_some()
                    && raw_str_at(&v, "cwd").is_some()
                    && v.get("pi_pid")
                        .is_none_or(|id| id.as_u64() == Some(p as u64))
                {
                    if live && v["about_version"] != ABOUT_VERSION {
                        let identity = process_identity(p).ok();
                        recover_about(req, p, identity.as_ref(), &mut v)?;
                    }
                    return Ok((vec![(p, v)], live, None));
                }
            }
        }
        // A responding bridge with no open session must not be bypassed.
        let mut live = vec![];
        if req["op"] != "probe" && !responded && !searched.is_empty() {
            process_candidates(req, &mut live, &refused)?;
            // Prefer the nearest caller ancestor, just as socket resolution does.
            // An explicit endpoint must not become ambiguous with its host ancestors.
            live = searched
                .iter()
                .find_map(|p| live.iter().find(|(pid, _)| pid == p).cloned())
                .into_iter()
                .collect();
        }
        return Ok((live, responded, None));
    }
    let mut out = Vec::new();
    for (p, candidate) in socket_candidates(req)? {
        match candidate {
            SocketCandidate::Session(session) => out.push((p, session)),
            SocketCandidate::Refused => {
                refused.insert(p);
            }
        }
    }
    process_candidates(req, &mut out, &refused)?;
    Ok((out, false, None))
}
fn as_caller(req: &Value, p: u32, v: &Value) -> Value {
    let mut result = caller(
        req,
        "pi",
        raw_str_at(v, "session_id").unwrap_or(""),
        raw_str_at(v, "cwd").unwrap_or(""),
        Some(p),
        str_at(v, "session_name"),
    );
    for key in ["about", "badge", "unread_count"] {
        if let Some(value) = v.get(key) {
            result[key] = value.clone();
        }
    }
    result
}
fn probe_fence(req: &Value) -> Result<Option<Value>> {
    let Some(p) = pid(req) else { return Ok(None) };
    let current = match probe_process_identity(p) {
        Ok(identity) => identity,
        Err(status) => return Ok(Some(status)),
    };
    // The cache is an optional observation. Invalid bytes cannot veto a live
    // probe or the independent identity supplied by the caller.
    let cached = read_json(&endpoint_cache(req, p)).unwrap_or(Value::Null);
    let prior = &cached["identity"];
    let known_identity =
        str_at(prior, "command").is_some() && str_at(prior, "started_at").is_some();
    if endpoint_identity_changed(req, &current, matches_process)
        || (known_identity && prior != &current)
    {
        return Ok(Some(
            json!({"ok":true,"status":"closed_definitive","reason":"Endpoint process identity changed"}),
        ));
    }
    if prior == &current
        && !socket_path(req, p).exists()
        && (cached["session"].get("ok").is_some() || !allow_process_only(req))
    {
        nudge_missing_socket(req, p);
        return Ok(Some(
            json!({"ok":true,"status":"transient_error","reason":"Pi bridge is temporarily unavailable"}),
        ));
    }
    Ok(None)
}

pub fn handle(req: &Value) -> Result<Value> {
    admit_plugin_request(req)?;
    let op = str_at(req, "op").unwrap_or("");
    if matches!(op, "setup_inspect" | "setup_apply" | "setup_remove") {
        return setup(req);
    }
    if matches!(op, "resolve_caller" | "verify") {
        if let Err(e) = explicit_pid(req) {
            return Ok(error("INVALID_INPUT", e));
        }
    }
    if op == "probe" {
        if let Some(status) = probe_fence(req)? {
            return Ok(status);
        }
    }
    let (cs, endpoint_responded, rejection) = if matches!(
        op,
        "resolve_caller" | "verify" | "probe" | "discover_sessions"
    ) {
        candidates(req)?
    } else {
        (vec![], false, None)
    };
    match op {
        "discover_sessions" => Ok(
            json!({"ok":true,"sessions":cs.iter().map(|(p,v)|{let mut c=as_caller(req,*p,v);c["updated_at_ms"]=v["updated_at_ms"].clone();c["needs_reload"]=v["needs_reload"].clone();c}).collect::<Vec<_>>()}),
        ),
        "resolve_caller" | "verify" => {
            if cs.iter().any(|(_, v)| v["needs_reload"] == true) {
                return Ok(error(
                    "PI_BRIDGE_UNAVAILABLE",
                    "Run /reload in Pi to enable 1-click listen",
                ));
            }
            if cs.is_empty() && endpoint_responded {
                return Ok(error(
                    "PI_BRIDGE_UNAVAILABLE",
                    rejection.unwrap_or_else(|| "No caller socket bridge found".into()),
                ));
            }
            if cs.is_empty() {
                match cached_caller(req, "pi", None, None, matches_process, |_| Ok(())) {
                    Ok(Some(_)) => {
                        return Ok(error(
                            "PI_BRIDGE_UNAVAILABLE",
                            "Run /reload in Pi to enable 1-click listen",
                        ));
                    }
                    Err(e) => return Ok(e),
                    Ok(None) => {}
                }
            }
            if cs.len() != 1 {
                return Ok(error(
                    if pid(req)
                        .is_some_and(|p| process_command(p).is_ok_and(|cmd| matches_process(&cmd)))
                    {
                        "PI_BRIDGE_UNAVAILABLE"
                    } else {
                        "BINDING_REQUIRED"
                    },
                    "No caller socket bridge found",
                ));
            }
            let (p, v) = &cs[0];
            let c = as_caller(req, *p, v);
            if !endpoint_responded
                && has_generic_session_mismatch(
                    req,
                    raw_str_at(v, "session_id").unwrap_or(""),
                    None,
                )
            {
                return Ok(error("BINDING_REQUIRED", "Caller session mismatch"));
            }
            if let Err(e) = verify(&c, req, None) {
                return Ok(error("INVALID_INPUT", e));
            }
            if c["process_identity"].is_object() {
                // Manual enrollment requires an identity for subsequent background
                // probes. A live bridge does not depend on cache publication.
                let publication = publish_endpoint(req, *p, &c["process_identity"], v);
                if !endpoint_responded {
                    publication?;
                }
            }
            Ok(json!({"ok":true,"caller":c}))
        }
        "probe" => {
            if let Some(status) = probe_fence(req)? {
                return Ok(status);
            }
            if let Some(reason) = rejection {
                return Ok(json!({"ok":true,"status":"transient_error","reason":reason}));
            }
            if endpoint_responded && cs.is_empty() {
                return Ok(
                    json!({"ok":true,"status":"closed_definitive","reason":"No open session"}),
                );
            }
            if pid(req).is_some_and(|p| alive(p) && socket_path(req, p).exists())
                && cs.first().is_none_or(|(_, v)| v["needs_reload"] == true)
            {
                return Ok(
                    json!({"ok":true,"status":"transient_error","reason":"Pi bridge is temporarily unavailable"}),
                );
            }
            let Some((_, v)) = cs.first() else {
                return Ok(
                    json!({"ok":true,"status":"closed_definitive","reason":"Pi bridge is unavailable"}),
                );
            };
            if v["needs_reload"] == true {
                return Ok(
                    json!({"ok":true,"status":"closed_definitive","reason":"Run /reload in Pi to enable 1-click listen"}),
                );
            }
            let sid = raw_str_at(v, "session_id");
            let mut result = json!({"ok":true,"status":if sid==raw_str_at(req,"session_id"){"alive"}else{"switched"},"current_session_id":sid,"reason":null});
            for key in ["badge", "unread_count"] {
                if let Some(value) = v.get(key) {
                    result[key] = value.clone();
                }
            }
            Ok(result)
        }
        "wake" | "update_badge" => {
            let Some(p) = pid(req) else {
                return Ok(error("BINDING_REQUIRED", "Endpoint PID is required"));
            };
            if op == "update_badge" {
                return set_badge(req, p, process_command);
            }
            let request = json!({"op":"deliver","session_id":req["session_id"],"batch_id":req["batch_id"],"content":req["text"],"wake":req["wake"]!=false});
            Ok(match request_socket(req, p, &request, &mut None) {
                Ok(reply)
                    if reply["ok"] == true
                        && reply["delivered"] == true
                        && reply["persisted_batch_id"]
                            .as_str()
                            .is_some_and(|batch| Some(batch) == req["batch_id"].as_str()) =>
                {
                    json!({"ok":true,"outcome":"delivered","reason":null})
                }
                Ok(reply) if reply["ok"] == true => {
                    // Keep this batch unread and retryable, including replies from
                    // pre-upgrade bridges that report delivery without proof.
                    json!({"ok":true,"outcome":"pending","reason":"Pi has not persisted the notification yet"})
                }
                Ok(reply) if reply["error"] == "SESSION_MISMATCH" => {
                    json!({"ok":true,"outcome":"session_switched","reason":null})
                }
                Ok(reply) => {
                    json!({"ok":true,"outcome":"driver_unavailable","reason":response_diagnostic(&reply,"Pi bridge rejected delivery")})
                }
                // A missing bridge has already been nudged; let the receiver retry.
                Err(_) => {
                    json!({"ok":true,"outcome":"driver_unavailable","reason":"Pi bridge is unavailable"})
                }
            })
        }
        _ => Ok(error("INVALID_INPUT", "Unknown plugin operation")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Sandbox(PathBuf);

    impl Sandbox {
        fn new() -> Self {
            // Keep the path within Darwin's Unix socket address limit.
            let dir = Path::new("/tmp").join(format!("cito-pi-{}", random_uuid_v4()));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }

        fn request(&self) -> Value {
            json!({"env":{"HOME":self.0,"CITO_PI_HOME":self.0.join("agent")},"state_dir":self.0.join("s")})
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn setup_matches_package_objects_and_paths_without_overwriting_filters() {
        let dir = Sandbox::new();
        let mut req = dir.request();
        let agent = paths(&req).0;
        fs::create_dir(&agent).unwrap();
        let settings = agent.join("settings.json");
        let mut selected = json!({"source":"~/s/runtime/plugins/pi","extensions":[],"skills":[]});
        let foreign = json!({"source":"~/s/runtime/plugins/pi-extra","skills":[]});
        fs::write(
            &settings,
            json!({"packages":[selected, {"source":"~/s/plugins/pi","extensions":[]}, foreign]})
                .to_string(),
        )
        .unwrap();
        req["op"] = json!("setup_inspect");
        assert_eq!(setup(&req).unwrap()["configured"], false);
        req["op"] = json!("setup_apply");
        setup(&req).unwrap();
        selected["extensions"] = json!(["cito-bridge.ts"]);
        assert_eq!(
            read_json(&settings).unwrap()["packages"],
            json!([selected, foreign])
        );
        req["op"] = json!("setup_inspect");
        assert_eq!(setup(&req).unwrap()["configured"], true);
        req["op"] = json!("setup_remove");
        setup(&req).unwrap();
        assert_eq!(read_json(&settings).unwrap()["packages"], json!([foreign]));
        req["op"] = json!("setup_inspect");
        assert_eq!(setup(&req).unwrap()["configured"], false);
    }

    #[test]
    fn transcript_binding_checks_header_cwd_and_never_uses_empty_log_names() {
        let dir = Sandbox::new();
        let req = dir.request();
        let sessions = paths(&req).0.join("sessions/--projects-app-test--");
        fs::create_dir_all(&sessions).unwrap();
        fs::write(sessions.join("empty.jsonl"), "").unwrap();
        fs::write(sessions.join("partial.jsonl"), r#"{"type":"session""#).unwrap();
        assert_eq!(transcripts(&req, "/projects/app-test").count(), 0);
        for (name, cwd) in [
            ("nested", "/projects/app/test"),
            ("flat", "/projects/app-test"),
            ("colon", "/projects/app:test"),
        ] {
            fs::write(
                sessions.join(format!("{name}.jsonl")),
                format!("{}\n", json!({"type":"session","cwd":cwd,"id":name})),
            )
            .unwrap();
        }
        for (cwd, expected) in [
            ("/projects/app/test", "nested"),
            ("/projects/app-test", "flat"),
            ("/projects/app:test", "colon"),
        ] {
            let rows: Vec<_> = transcripts(&req, cwd).collect();
            assert_eq!(rows.len(), 1, "{cwd}");
            assert_eq!(rows[0].1, expected);
            assert_eq!(
                transcript_projection(&req, &rows[0].0.path(), cwd, expected).unwrap()
                    ["session_id"],
                expected
            );
        }
        assert_eq!(transcripts(&req, "/projects-app-test").count(), 0);
    }

    #[test]
    fn corrupt_endpoint_cache_cannot_veto_a_live_probe() {
        use std::process::{Child, Command, Stdio};
        use std::time::{Duration, Instant};

        struct Bridge(Child);
        impl Drop for Bridge {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let dir = Sandbox::new();
        let mut req = dir.request();
        let script = dir.0.join("pi.mjs");
        fs::write(
            &script,
            r#"
import {readFileSync} from 'node:fs';
import {pathToFileURL} from 'node:url';
const { default: bridge } = await import(pathToFileURL(process.argv[2]));
const events = new Map();
bridge({on:(name, fn)=>events.set(name,fn)});
await events.get('session_start')({}, {
  cwd:'/repo', ui:{setStatus(){}}, sessionManager:{
    getSessionId:()=>readFileSync(process.argv[3], 'utf8'), getSessionName:()=> 'Review',
  },
});
"#,
        )
        .unwrap();
        let session_file = dir.0.join("session");
        fs::write(&session_file, "active").unwrap();
        let mut bridge = Bridge(
            Command::new("node")
                .arg("--experimental-strip-types")
                .arg(script)
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/pi/cito-bridge.ts"))
                .arg(&session_file)
                .env("HOME", &dir.0)
                .env("CITO_PI_HOME", paths(&req).0)
                .env("CITO_STATE_DIR", state(&req))
                .env("CITO_PI_ALLOW_HEADLESS_DISCOVERY", "1")
                .stdin(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let pid = bridge.0.id();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !socket_path(&req, pid).exists() {
            assert!(
                Instant::now() < deadline && bridge.0.try_wait().unwrap().is_none(),
                "Pi fixture failed to bind"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let cache = endpoint_cache(&req, pid);
        fs::create_dir_all(cache.parent().unwrap()).unwrap();
        let identity = process_identity(pid).unwrap();
        req["endpoint_pid"] = json!(pid);
        req["process_identity"] = identity.clone();
        req["session_id"] = json!("active");
        req["op"] = json!("probe");
        for invalid in [r#"{"#, r#"{"identity":{},"session":[]}"#] {
            fs::write(&cache, invalid).unwrap();
            assert_eq!(handle(&req).unwrap()["status"], "alive", "{invalid}");
        }
        req["process_identity"]["started_at"] = json!("other invocation");
        assert_eq!(handle(&req).unwrap()["status"], "closed_definitive");
        req["process_identity"] = identity.clone();
        req["op"] = json!("resolve_caller");
        assert_eq!(handle(&req).unwrap()["caller"]["session_id"], "active");
        assert_eq!(read_json(&cache).unwrap()["identity"], identity);
        req["op"] = json!("update_badge");
        req["badge"] = json!("◉ Cito · 2");
        assert_eq!(handle(&req).unwrap()["ok"], true);
        req["badge"] = Value::Null;
        assert_eq!(
            set_badge(&req, pid, |_| Err("Cannot inspect endpoint command".into())).unwrap()["ok"],
            true,
            "A live Pi receipt does not depend on process inspection"
        );
        fs::write(&session_file, "").unwrap();
        assert_eq!(handle(&req).unwrap()["error"], "SESSION_NOT_READY");
        fs::write(&session_file, "another").unwrap();
        assert_eq!(
            handle(&req).unwrap()["ok"],
            true,
            "A switched session has no old badge"
        );
    }

    #[test]
    fn badge_clear_preserves_refused_socket_when_command_inspection_fails() {
        use std::os::unix::net::UnixListener;
        let dir = Sandbox::new();
        let req = dir.request();
        let p = std::process::id();
        let path = socket_path(&req, p);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        drop(UnixListener::bind(&path).unwrap());
        assert_eq!(
            set_badge(&req, p, |_| Err("Cannot inspect endpoint command".into())).unwrap_err(),
            "Cannot inspect endpoint command"
        );
        assert!(path.exists());
    }

    #[test]
    fn manifest_matches_the_cli_and_its_own_entrypoint_script() {
        for cmd in ["pi", "pi-coding-agent", "node /opt/pi-coding-agent/cli.js"] {
            assert!(matches_process(cmd));
        }
        assert!(!matches_process("node /tmp/cli.js /opt/pi-coding-agent/"));
    }

    #[test]
    fn prompt_about_strips_reference_blocks_and_uses_first_meaningful_line() {
        let user = |content| json!({"type":"message","message":{"role":"user","content":content}});
        let row = user(json!([
            {"type":"image","text":"Not a prompt"},
            {"type":"text","text":"<skill name=\"review\">\nReference text"},
            {"type":"text","text":"</skill>\r\n<skill>Another reference</skill>\n\u{7}\n  Review\t routing  \nLater line"}
        ]));
        assert_eq!(prompt_about(&row).as_deref(), Some("Review routing"));
        assert!(prompt_about(
            &json!({"type":"message","message":{"role":"assistant","content":"Not a prompt"}})
        )
        .is_none());
    }

    #[test]
    fn sanitize_about_text_strips_only_closed_leading_wrappers_before_cutting_memory() {
        for (content, expected) in [
            (
                "<skill>Reference</skill>\nNunc working memory (session-local)\nSaved notes",
                "",
            ),
            ("Review Nunc working memory (session-local)\nSaved notes", "Review"),
            (
                "<skill> is the literal opening tag under review.\nNunc working memory (session-local)\n</skill>\nPrivate note",
                "<skill> is the literal opening tag under review.",
            ),
            (
                "<skill name=\"review\">\nNunc working memory (session-local)\n</skill>\nReview routing",
                "Review routing",
            ),
            (
                "<skill name=\"review\">\nInline note quoting </skill> inside body\n</skill>\nReview routing",
                "Review routing",
            ),
            (
                "Prompt <skill\nNunc working memory (session-local)\n</skill>\nPrivate note",
                "Prompt <skill",
            ),
            (
                "Prompt <skill> inline\nNunc working memory (session-local)\n</skill>\nPrivate note",
                "Prompt <skill> inline",
            ),
            (
                "<skill>foo</skill> inline\nNunc working memory (session-local)",
                "<skill>foo</skill> inline",
            ),
            ("<skill>foo</skill>\nReview routing", "Review routing"),
            (
                "<skill>One</skill> \t<skill\tname=\"review\">Two</skill>\rReview routing",
                "Review routing",
            ),
            ("<skills>Keep this</skill>", "<skills>Keep this</skill>"),
            (
                " \t\u{85}<skill> \t\u{2028} \t</skill> \t<skill>Two</skill>\u{2029}Review\0\u{a0}\t routing",
                "Review routing",
            ),
            ("<skill>\n</skill> inline\nNunc working memory (session-local)", "<skill>"),
            ("<skill>\n</skill> inline\n</skill>", ""),
            ("<skill name=\"review\"\u{2028}>Text</skill>", "<skill name=\"review\""),
            ("<skill>First</skill>\n<skill> literal\n</skill>", "<skill> literal"),
        ] {
            assert_eq!(sanitize_about_text(content), expected, "{content:?}");
        }
        let adjacent = "<skill>Reference</skill> ".repeat(16_384);
        assert_eq!(
            sanitize_about_text(&format!("{adjacent}\nReview")),
            "Review"
        );
    }

    #[test]
    fn prompt_about_caps_unicode_characters_not_bytes() {
        let expected = format!("Review routing {}é", "🦀".repeat(64));
        let row = json!({"type":"message","message":{"role":"user","content":format!("\n{expected}🦀\nLater line")}});
        assert_eq!(expected.chars().count(), 80);
        assert_eq!(prompt_about(&row).as_deref(), Some(expected.as_str()));
        let short = "🦀".repeat(79);
        assert_eq!(sanitize_about_text(&format!("{short} later")), short);
    }
}
