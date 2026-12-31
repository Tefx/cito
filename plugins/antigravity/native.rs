use cito_native::{core::identity::sanitize_single_line_text, support::*};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

const ID: &str = "antigravity";
const ACTIVITY: &str = "activity/antigravity";
const META_ID: &str = "antigravity.google/conversation_id";
const LS: &str = "exa.language_server_pb.LanguageServerService";
const CONVERSATIONS: &str = "product.v1.ConversationService";
const RPC_TIMEOUT: Duration = Duration::from_millis(1500);
const QUERY_BUDGET: Duration = Duration::from_millis(1200);
const MAX_LIST_PAGES: usize = 5;
const WAKE_LEDGER: &str = "Antigravity wake batch ledger";
const JETBOX_TIMEOUT: &str = "Antigravity state subscription timed out";

const MAX_FRAME: usize = 4 * 1024 * 1024;
const MAX_HOOK_INPUT: u64 = 1024 * 1024;
const GRANTS: [&str; 6] = [
    "mcp(cito_cito/cito_status)",
    "mcp(cito_cito/cito_listen)",
    "mcp(cito_cito/cito_unlisten)",
    "mcp(cito_cito/cito_find)",
    "mcp(cito_cito/cito_send)",
    "mcp(cito_cito/cito_inbox)",
];

fn root(req: &Value) -> PathBuf {
    let root =
        env_value(req, "CITO_ANTIGRAVITY_HOME").or_else(|| env_value(req, "ANTIGRAVITY_HOME"));
    expand(req, root.as_deref().unwrap_or("~/.gemini"))
}

fn matches_process(cmd: &str) -> bool {
    agent_harness(cmd) == Some(ID)
}

fn headless(cmd: &str) -> bool {
    process_arguments(cmd).skip(1).any(|arg| {
        matches!(
            arg.split_once('=').map_or(arg, |(flag, _)| flag),
            "-p" | "--print" | "--prompt"
        )
    })
}

fn own_process(p: u32) -> bool {
    alive(p) && process_command(p).is_ok_and(|cmd| matches_process(&cmd) && !headless(&cmd))
}

#[derive(PartialEq, Eq)]
struct DesktopRecord {
    path: PathBuf,
    mtime: SystemTime,
    file_id: (u64, u64),
}

impl DesktopRecord {
    fn unchanged(&self) -> bool {
        fs::symlink_metadata(&self.path).is_ok_and(|metadata| {
            metadata.is_file()
                && (metadata.dev(), metadata.ino()) == self.file_id
                && metadata.modified().ok() == Some(self.mtime)
        })
    }
}

struct Hub {
    pid: u32,
    started_at: String,
    port: u16,
    token: String,
    desktop: Option<DesktopRecord>,
    cli: Option<(PathBuf, CliEndpointFence)>,
    agent: ureq::Agent,
}

#[derive(Debug, PartialEq, Eq)]
enum RpcFailure {
    NotFound,
    Rejected,
    Uncertain,
}

enum ConfigError {
    Timeout,
    Other(String),
}

impl ConfigError {
    fn message(self) -> String {
        match self {
            Self::Timeout => "Antigravity state subscription failed".into(),
            Self::Other(message) => message,
        }
    }

    fn frame(error: std::io::Error) -> Self {
        if error.kind() == ErrorKind::TimedOut {
            Self::Timeout
        } else {
            Self::Other("Incomplete Antigravity state frame".into())
        }
    }
}

impl Hub {
    fn is_live(&self) -> bool {
        own_process(self.pid)
            && process_instance_matches(self.pid, &self.started_at)
            && self.desktop.as_ref().is_none_or(DesktopRecord::unchanged)
            && self.cli.as_ref().is_none_or(|(path, expected)| {
                endpoint_record(path)
                    .and_then(|(metadata, record)| {
                        CliEndpointFence::from_record(&metadata, &record)
                    })
                    .as_ref()
                    == Some(expected)
            })
    }

    fn request(
        &self,
        service: &str,
        method: &str,
        content_type: &str,
        timeout: Duration,
    ) -> ureq::Request {
        self.agent
            .post(&format!(
                "http://127.0.0.1:{}/{service}/{method}",
                self.port
            ))
            .timeout(timeout)
            .set("Content-Type", content_type)
            .set("Connect-Protocol-Version", "1")
            .set("x-codeium-csrf-token", &self.token)
            .set("x-antigravity-csrf-token", &self.token)
    }

    fn unary(
        &self,
        service: &str,
        method: &str,
        body: Value,
        deadline: Instant,
    ) -> std::result::Result<Value, RpcFailure> {
        if !self.is_live() {
            return Err(RpcFailure::Rejected);
        }
        let send = method == "SendAgentMessage";
        let timeout = remaining_budget(deadline).ok_or(RpcFailure::Rejected)?;
        let response = self
            .request(service, method, "application/json", timeout)
            .send_json(body);
        let body = match response {
            Ok(response) if response.status() == 200 => {
                if send {
                    return Ok(Value::Null); // The status is the delivery receipt.
                }
                read_rpc_body(response).ok_or(RpcFailure::Uncertain)?
            }
            Ok(_) => return Err(RpcFailure::Uncertain),
            Err(ureq::Error::Status(status, response)) if send => {
                // After handing off a write, release its reservation only for
                // a definite rejection. A gateway failure or an unrecognized
                // response can arrive after the host has submitted the message.
                let body = read_rpc_body(response);
                let code = body.as_ref().and_then(|v| str_at(v, "code"));
                return Err(match (status, code) {
                    (400, Some("invalid_argument" | "failed_precondition"))
                    | (401, Some("unauthenticated"))
                    | (403, Some("permission_denied"))
                    | (501, Some("unimplemented")) => RpcFailure::Rejected,
                    (404, Some("not_found")) => RpcFailure::NotFound,
                    _ => RpcFailure::Uncertain,
                });
            }
            Err(ureq::Error::Status(404, _)) => return Err(RpcFailure::NotFound),
            Err(ureq::Error::Status(status, response)) => {
                let body = read_rpc_body(response);
                let code = body.as_ref().and_then(|v| str_at(v, "code"));
                return Err(if code == Some("not_found") {
                    RpcFailure::NotFound
                } else if (400..500).contains(&status) && status != 408
                    || status == 501
                    || matches!(
                        code,
                        Some(
                            "unimplemented"
                                | "permission_denied"
                                | "unauthenticated"
                                | "invalid_argument"
                        )
                    )
                {
                    RpcFailure::Rejected
                } else {
                    RpcFailure::Uncertain
                });
            }
            Err(ureq::Error::Transport(e)) => {
                // With a literal loopback address, no proxy, and no pooled socket,
                // a connect failure proves the request never reached the server.
                return Err(if e.kind() == ureq::ErrorKind::ConnectionFailed {
                    RpcFailure::Rejected
                } else {
                    RpcFailure::Uncertain
                });
            }
        };
        match str_at(&body, "code") {
            Some("not_found") => Err(RpcFailure::NotFound),
            Some(_) => Err(RpcFailure::Uncertain),
            None if body.is_object() => Ok(body),
            None => Err(RpcFailure::Uncertain),
        }
    }

    fn user_config(&self, deadline: Instant) -> std::result::Result<Value, ConfigError> {
        if !self.is_live() {
            return Err(ConfigError::Other(
                "Antigravity endpoint is no longer live".into(),
            ));
        }
        let failed = || ConfigError::Other("Antigravity state subscription failed".into());
        let response = self
            .request(
                LS,
                "JetboxSubscribeToState",
                "application/connect+json",
                remaining_budget(deadline).ok_or(ConfigError::Timeout)?,
            )
            .send_bytes(b"\x00\x00\x00\x00\x02{}")
            .map_err(|error| match error {
                ureq::Error::Transport(ref transport)
                    if remaining_budget(deadline).is_none()
                        || std::error::Error::source(transport)
                            .and_then(|source| source.downcast_ref::<std::io::Error>())
                            .is_some_and(|source| source.kind() == ErrorKind::TimedOut) =>
                {
                    ConfigError::Timeout
                }
                _ => failed(),
            })?;
        if response.status() != 200 {
            return Err(failed());
        }
        read_user_config(response.into_reader())
    }

    fn get(&self, sid: &str, deadline: Instant) -> std::result::Result<Value, RpcFailure> {
        let mut response = self.unary(
            CONVERSATIONS,
            "GetConversation",
            json!({"conversationId":sid}),
            deadline,
        )?;
        if let Some(conversation) = response.get_mut("conversation") {
            response = conversation.take();
        }
        // Some host versions omit the ID on an exact GetConversation. If
        // identity is reported, every supplied field must match this request.
        match rpc_id(&response) {
            Ok(Some(id)) if id == sid => {}
            Ok(None)
                if ["metadata", "annotations", "state"]
                    .iter()
                    .any(|key| response[key].is_object()) => {}
            _ => return Err(RpcFailure::Uncertain),
        }
        Ok(response)
    }
}

fn read_user_config(mut reader: impl Read) -> std::result::Result<Value, ConfigError> {
    let mut header = [0; 5];
    reader.read_exact(&mut header).map_err(ConfigError::frame)?;
    let [flags, a, b, c, d] = header;
    let size = u32::from_be_bytes([a, b, c, d]) as usize;
    if flags != 0 || size > MAX_FRAME {
        return Err(ConfigError::Other("Invalid Antigravity state frame".into()));
    }
    let mut data = vec![0; size];
    reader.read_exact(&mut data).map_err(ConfigError::frame)?;
    let mut snapshot: Value = serde_json::from_slice(&data)
        .map_err(|_| ConfigError::Other("Invalid Antigravity state JSON".into()))?;
    if !snapshot["userConfig"].is_object() {
        return Err(ConfigError::Other(
            "Antigravity state is missing userConfig".into(),
        ));
    }
    Ok(snapshot["userConfig"].take())
}

fn read_rpc_body(response: ureq::Response) -> Option<Value> {
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(MAX_FRAME as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > MAX_FRAME {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

fn endpoint_dir(req: &Value) -> PathBuf {
    state(req).join(ACTIVITY).join("endpoints")
}

fn valid_token(token: &str) -> bool {
    !token.trim().is_empty() && token.bytes().all(|b| b == b' ' || b.is_ascii_graphic())
}

fn endpoint_record(path: &Path) -> Option<(fs::Metadata, Value)> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_FRAME as u64 {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_FRAME as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > MAX_FRAME {
        return None;
    }
    Some((metadata, serde_json::from_slice(&bytes).ok()?))
}

fn stale_endpoint(pid: u32, started_at: &str) -> bool {
    !alive(pid) || process_start(pid).is_some_and(|current| current != started_at)
}

fn find_endpoints(req: &Value, prune_stale: bool) -> Vec<Hub> {
    // The shared enumerator applies both same-user and launcher scope fences.
    let Ok(scoped) = user_processes() else {
        return vec![];
    };
    let agent = ureq::AgentBuilder::new()
        .max_idle_connections(0)
        .redirects(0)
        .try_proxy_from_env(false)
        .build();
    let sources = [
        (root(req).join("antigravity/daemon"), true),
        (endpoint_dir(req), false),
    ];
    let mut records = BTreeMap::<_, (SystemTime, PathBuf, Hub)>::new();
    for (dir, desktop) in sources {
        if !desktop && dir.is_symlink() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let candidates = entries.flatten().filter_map(|entry| {
            let path = entry.path();
            let name = path.file_name()?.to_str()?;
            if !name.ends_with(".json") || (desktop && !name.starts_with("hub_")) {
                return None;
            }
            let (metadata, record) = endpoint_record(&path)?;
            let mtime = metadata.modified().ok()?;
            let pid = u32::try_from(record["pid"].as_u64()?)
                .ok()
                .filter(|p| *p > 0 && *p <= i32::MAX as u32)?;
            if !desktop {
                let started_at = raw_str_at(&record, "started_at")?;
                if name != format!("{pid}.json") {
                    return None;
                }
                if stale_endpoint(pid, started_at) {
                    // Serialize with the hook and re-read before unlinking.
                    if prune_stale {
                        if let Ok(_lock) = FileLock::acquire(&dir.join(".lock")) {
                            if endpoint_record(&path).is_some_and(|(_, current)| {
                                current["pid"].as_u64() == Some(u64::from(pid))
                                    && raw_str_at(&current, "started_at")
                                        .is_some_and(|start| stale_endpoint(pid, start))
                            }) {
                                let _ = fs::remove_file(&path);
                            }
                        }
                    }
                    return None;
                }
            }
            if !scoped.contains(&pid) || !own_process(pid) {
                return None;
            }
            let started_at = process_start(pid)?;
            if desktop {
                if record
                    .get("started_at")
                    .is_some_and(|value| value.as_str() != Some(started_at.as_str()))
                {
                    return None;
                }
                #[cfg(target_os = "macos")]
                if mtime < process_start_time(&started_at)? {
                    return None;
                }
            } else if record["started_at"].as_str() != Some(started_at.as_str()) {
                return None;
            }
            let port = u16::try_from(record[if desktop { "httpPort" } else { "port" }].as_u64()?)
                .ok()
                .filter(|p| *p != 0)?;
            let token = raw_str_at(&record, if desktop { "csrfToken" } else { "token" })
                .filter(|s| valid_token(s))?;
            let cli = if desktop {
                None
            } else {
                Some((
                    path.clone(),
                    CliEndpointFence::from_record(&metadata, &record)?,
                ))
            };
            let desktop = desktop.then(|| DesktopRecord {
                path: path.clone(),
                mtime,
                file_id: (metadata.dev(), metadata.ino()),
            });
            Some((
                mtime,
                path,
                Hub {
                    pid,
                    started_at,
                    port,
                    token: token.to_owned(),
                    desktop,
                    cli,
                    agent: agent.clone(),
                },
            ))
        });
        for (mtime, path, mut hub) in candidates {
            match records.entry((hub.pid, hub.port)) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert((mtime, path, hub));
                }
                std::collections::btree_map::Entry::Occupied(mut slot) => {
                    let current = slot.get_mut();
                    // Keep the freshest credentials, retaining Desktop provenance
                    // only if both records belong to the same process incarnation.
                    let same_incarnation = hub.started_at == current.2.started_at;
                    if (&mtime, &path) > (&current.0, &current.1) {
                        if same_incarnation && hub.desktop.is_none() {
                            hub.desktop = current.2.desktop.take();
                        }
                        *current = (mtime, path, hub);
                    } else if same_incarnation && current.2.desktop.is_none() {
                        current.2.desktop = hub.desktop;
                    }
                }
            }
        }
    }
    let mut records: Vec<_> = records.into_values().collect();
    // Retain Desktop precedence; within each surface prefer fresher records.
    records.sort_by(|a, b| {
        (b.2.desktop.is_some(), &b.0, &b.1).cmp(&(a.2.desktop.is_some(), &a.0, &a.1))
    });
    records.into_iter().map(|(_, _, hub)| hub).collect()
}

fn antigravity_running(endpoints: &[Hub]) -> Result<bool> {
    Ok(endpoints.iter().any(Hub::is_live) || user_processes()?.into_iter().any(own_process))
}

fn language_server_running() -> Result<bool> {
    Ok(user_processes()?.into_iter().any(|p| {
        alive(p)
            && process_command(p).is_ok_and(|cmd| {
                matches_process(&cmd)
                    && !headless(&cmd)
                    && process_entrypoint(&cmd).is_some_and(|(program, script)| {
                        Path::new(script.unwrap_or(program))
                            .file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| name.starts_with("language_server"))
                    })
            })
    }))
}

fn grants<'a>(config: &'a Value, key: &str) -> Option<&'a Vec<Value>> {
    config["userSettings"]["globalPermissionGrants"][key].as_array()
}

fn denied(config: &Value) -> Option<&'static str> {
    GRANTS
        .into_iter()
        .find(|grant| grants(config, "deny").is_some_and(|deny| deny.iter().any(|v| v == grant)))
}

fn object_field<'a>(parent: &'a mut Value, key: &str) -> Result<&'a mut Map<String, Value>> {
    parent
        .as_object_mut()
        .ok_or("Expected an Antigravity configuration object")?
        .entry(key)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| format!("Antigravity configuration field {key} must be an object"))
}

fn update_grants(config: &mut Value, remove: bool) -> Result<()> {
    if remove
        && config["userSettings"]["globalPermissionGrants"]
            .get("allow")
            .is_none()
    {
        return Ok(());
    }
    let permissions = object_field(config, "userSettings")?
        .entry("globalPermissionGrants")
        .or_insert_with(|| json!({}));
    let permissions = permissions
        .as_object_mut()
        .ok_or("Antigravity permission grants must be an object")?;
    if permissions.get("deny").is_some_and(|v| !v.is_array()) {
        return Err("Antigravity deny grants must be an array".into());
    }
    let allow = permissions
        .entry("allow")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or("Antigravity allow grants must be an array")?;
    if remove {
        allow.retain(|v| !GRANTS.iter().any(|g| v == g));
    } else {
        for grant in GRANTS {
            if !allow.iter().any(|v| v == grant) {
                allow.push(json!(grant));
            }
        }
        if config["plugins"]["cito"]["enabled"] == false {
            config["plugins"]["cito"]["enabled"] = json!(true);
        }
    }
    Ok(())
}

fn action(path: &Path, status: &str, detail: &str) -> Value {
    json!({"target":ID,"path":path,"status":status,"detail":detail})
}

fn conflict(path: &Path, detail: &str) -> Value {
    json!({"ok":true,"actions":[action(path,"conflict",detail)]})
}

fn publish_setup(
    path: &Path,
    old: &Value,
    new: &Value,
    dry_run: bool,
    mode: Option<u32>,
) -> Result<Value> {
    let exists = path.try_exists().map_err(|e| e.to_string())?;
    let status = if old == new
        && (!exists
            || mode.is_none_or(|mode| {
                fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o7777 == mode)
            })) {
        "unchanged"
    } else {
        if !dry_run {
            let contents = if old == new {
                read_optional(path)?.ok_or("Antigravity configuration disappeared")?
            } else {
                new.to_string()
            };
            atomic_write_with_mode(path, contents.as_bytes(), mode)?;
        }
        if exists {
            "updated"
        } else {
            "created"
        }
    };
    Ok(action(path, status, "Antigravity integration settings"))
}

fn plugin_symlink(paths: [&Path; 4]) -> Result<Option<&Path>> {
    for path in paths {
        match fs::symlink_metadata(path) {
            Ok(m) if m.file_type().is_symlink() => return Ok(Some(path)),
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(None)
}

fn owns_mcp_entry(entry: &Value, command: &str) -> bool {
    raw_str_at(entry, "command").is_some_and(|cmd| cmd == command || is_cito_mcp_command(cmd, true))
}

fn disconnect_mcp(path: &Path, mut config: Value, dry_run: bool) -> Result<Value> {
    let config_map = config
        .as_object_mut()
        .ok_or("Invalid Antigravity MCP configuration")?;
    let servers = config_map
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .ok_or("Invalid Antigravity MCP servers")?;
    servers.remove("cito");
    if servers.is_empty() && config_map.len() == 1 {
        return remove_setup_file(path, dry_run, "Antigravity MCP registration");
    }
    if !dry_run {
        atomic_write(path, config.to_string().as_bytes())?;
    }
    Ok(action(path, "updated", "Antigravity MCP registration"))
}

fn remove_setup_file(path: &Path, dry_run: bool, detail: &str) -> Result<Value> {
    if !dry_run {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Ok(action(path, "missing", detail))
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(action(path, "removed", detail))
}

fn desired_hooks(req: &Value) -> Result<Value> {
    let bin = raw_str_at(req, "plugin_dir")
        .map(|s| expand(req, s))
        .unwrap_or_else(|| state(req).join("runtime/plugins/antigravity"))
        .join("bin/cito-plugin-antigravity");
    let command = hook_command(&bin, Some(&state(req)))?;
    let hook = json!({"type":"command","command":command,"timeout":5});
    Ok(json!({"cito":{"SessionStart":[hook],"PreInvocation":[hook]}}))
}

fn hook_command(bin: &Path, state_dir: Option<&Path>) -> Result<String> {
    let bin = bin.to_str().ok_or("Hook path must be valid UTF-8")?;
    let mut command = format!("{} --hook", shell_quote(bin));
    if let Some(dir) = state_dir {
        let dir = dir.to_str().ok_or("State directory must be valid UTF-8")?;
        command.push_str(" --state-dir ");
        command.push_str(&shell_quote(dir));
    }
    Ok(command)
}

// Retain endpoint precedence when merging replies without serializing their I/O.
fn query_endpoints<T: Send>(endpoints: &[Hub], query: impl Fn(&Hub) -> T + Sync) -> Vec<T> {
    std::thread::scope(|scope| {
        let query = &query;
        let workers: Vec<_> = endpoints
            .iter()
            .map(|hub| scope.spawn(move || query(hub)))
            .collect();
        workers
            .into_iter()
            .map(|worker| {
                worker
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    })
}

fn setup_config<'a>(
    endpoints: &'a [Hub],
    path: &Path,
    deadline: Instant,
) -> std::result::Result<(Option<&'a Hub>, Value), ConfigError> {
    let mut live_error = None;
    let replies = query_endpoints(endpoints, |hub| hub.user_config(deadline));
    for (hub, reply) in endpoints.iter().zip(replies) {
        match reply {
            Ok(config) if hub.is_live() => return Ok((Some(hub), config)),
            // A timed-out or superseded registration cannot authorize an
            // offline write. Current CLI hosts without Jetbox can use disk.
            reply
                if hub.desktop.is_some()
                    || !hub.is_live()
                    || matches!(reply, Err(ConfigError::Timeout)) =>
            {
                live_error.get_or_insert_with(|| {
                    reply.err().unwrap_or_else(|| {
                        ConfigError::Other("Antigravity endpoint changed during setup".into())
                    })
                });
            }
            _ => {}
        }
    }
    if let Some(error) = live_error {
        return Err(error);
    }
    Ok((None, read_json(path).map_err(ConfigError::Other)?))
}

#[derive(PartialEq, Eq)]
enum SetupStatus {
    Configured,
    Disconnected,
    Offline,
}

struct SetupInspection {
    installed: bool,
    paths: [PathBuf; 4],
    status: SetupStatus,
}

impl SetupInspection {
    fn reply(self) -> Value {
        let mut reply = json!({"ok":true,"installed":self.installed,
            "configured":self.status == SetupStatus::Configured,"paths":self.paths});
        if self.status == SetupStatus::Offline {
            reply["status"] = json!("offline");
            reply["reason"] = json!(JETBOX_TIMEOUT);
        }
        reply
    }
}

fn inspect_setup(req: &Value, endpoints: &[Hub], deadline: Instant) -> Result<SetupInspection> {
    let root = root(req);
    let config_dir = root.join("config");
    let dir = config_dir.join("plugins/cito");
    let manifest_path = dir.join("plugin.json");
    let mcp_path = dir.join("mcp_config.json");
    let config_path = config_dir.join("config.json");
    let mcp_command = state(req).join("bin/cito-mcp");
    let command = mcp_command
        .to_str()
        .ok_or("MCP command must be valid UTF-8")?;
    let hooks_path = dir.join("hooks.json");
    let paths = [manifest_path, mcp_path, hooks_path, config_path];
    let [manifest_path, mcp_path, hooks_path, config_path] = &paths;
    if plugin_symlink([&dir, manifest_path, mcp_path, hooks_path])?.is_some() {
        return Ok(SetupInspection {
            installed: true,
            paths,
            status: SetupStatus::Disconnected,
        });
    }
    let manifest = read_json(manifest_path)?;
    let mcp = read_json(mcp_path)?;
    let hooks = read_json(hooks_path)?;
    let config = match setup_config(endpoints, config_path, deadline) {
        Ok((_, config)) => config,
        Err(ConfigError::Timeout) => {
            return Ok(SetupInspection {
                installed: true,
                paths,
                status: SetupStatus::Offline,
            });
        }
        Err(error) => return Err(error.message()),
    };
    let configured = manifest["name"] == "cito"
        && owns_mcp_entry(&mcp["mcpServers"]["cito"], command)
        && hooks == desired_hooks(req)?
        && config["plugins"]["cito"]["enabled"] != false
        && denied(&config).is_none()
        && grants(&config, "allow")
            .is_some_and(|allow| GRANTS.iter().all(|g| allow.iter().any(|v| v == g)));
    let installed = configured
        || root.join("antigravity").exists()
        || root.join("antigravity-cli").exists()
        || home(req).join(".gemini/antigravity-cli").exists()
        || Path::new("/Applications/Antigravity.app").exists()
        || resolve_cli_binary(req, "CITO_ANTIGRAVITY_BIN", "agy", &[]).is_some();
    let status = if configured {
        SetupStatus::Configured
    } else {
        SetupStatus::Disconnected
    };
    Ok(SetupInspection {
        installed,
        paths,
        status,
    })
}

fn setup(req: &Value) -> Result<Value> {
    if req["op"] == "setup_inspect" {
        return inspect_setup(
            req,
            &find_endpoints(req, false),
            Instant::now() + RPC_TIMEOUT,
        )
        .map(SetupInspection::reply);
    }
    let config_dir = root(req).join("config");
    let dir = config_dir.join("plugins/cito");
    let manifest_path = dir.join("plugin.json");
    let mcp_path = dir.join("mcp_config.json");
    let hooks_path = dir.join("hooks.json");
    let config_path = config_dir.join("config.json");
    let mcp_command = state(req).join("bin/cito-mcp");
    let command = mcp_command
        .to_str()
        .ok_or("MCP command must be valid UTF-8")?;
    let remove = req["op"] == "setup_remove";
    let force = !remove && req["force"] == true;
    let dry_run = req["dry_run"] == true;
    if let Some(path) = plugin_symlink([&dir, &manifest_path, &mcp_path, &hooks_path])? {
        return Ok(conflict(
            path,
            "Antigravity Cito plugin path is a symbolic link",
        ));
    }
    let manifest_exists = manifest_path.exists();
    let manifest = read_json(&manifest_path)?;
    let mcp = read_json(&mcp_path)?;
    let entry = &mcp["mcpServers"]["cito"];
    let mcp_owned = owns_mcp_entry(entry, command);
    if !force && manifest_exists && manifest["name"] != "cito" {
        return Ok(conflict(
            &manifest_path,
            "Antigravity Cito plugin directory belongs to another plugin",
        ));
    }
    if !force && !entry.is_null() && !mcp_owned {
        return Ok(conflict(
            &mcp_path,
            "Conflicting MCP command; pass --force to replace",
        ));
    }
    let desired_manifest = json!({"name":"cito","displayName":"Cito","description":"Cross-agent wake and signaling network for Antigravity","version":env!("CARGO_PKG_VERSION")});
    let mut desired_mcp = mcp.clone();
    if !remove {
        object_field(&mut desired_mcp, "mcpServers")?
            .insert("cito".into(), json!({"command":command,"args":[]}));
    }
    let hooks = if remove {
        None
    } else {
        Some((read_json(&hooks_path)?, desired_hooks(req)?))
    };
    let mut endpoints = find_endpoints(req, false);
    // A conflict and a preview must not create files. Re-read state under the
    // configuration lock before committing any live or offline change.
    let (mut hub, mut old) = setup_config(&endpoints, &config_path, Instant::now() + RPC_TIMEOUT)
        .map_err(ConfigError::message)?;
    let change = |old: &Value| -> Result<std::result::Result<Value, Value>> {
        if let Some(grant) = denied(old).filter(|_| !remove) {
            return Ok(Err(conflict(
                &config_path,
                &format!("{grant} is denied in Antigravity permission grants"),
            )));
        }
        let mut next = old.clone();
        update_grants(&mut next, remove)?;
        Ok(Ok(next))
    };
    let mut next = match change(&old)? {
        Ok(next) => next,
        Err(conflict) => return Ok(conflict),
    };
    let lock = if !dry_run {
        let lock = FileLock::acquire(&config_dir.join("config.json.lock"))?;
        if hub.is_none() {
            endpoints = find_endpoints(req, false);
        }
        (hub, old) = setup_config(&endpoints, &config_path, Instant::now() + RPC_TIMEOUT)
            .map_err(ConfigError::message)?;
        next = match change(&old)? {
            Ok(next) => next,
            Err(conflict) => return Ok(conflict),
        };
        if plugin_symlink([&dir, &manifest_path, &mcp_path, &hooks_path])?.is_some()
            || manifest_path.exists() != manifest_exists
            || read_json(&manifest_path)? != manifest
            || read_json(&mcp_path)? != mcp
        {
            return Err("Antigravity plugin settings changed during setup".into());
        }
        if let Some((old_hooks, _)) = &hooks {
            if read_json(&hooks_path)? != *old_hooks {
                return Err("Antigravity hooks changed during setup".into());
            }
        }
        Some(lock)
    } else {
        None
    };
    let commit_grants = || -> Result<Value> {
        if let Some(hub) = hub {
            if !dry_run && next != old {
                hub.unary(
                    LS,
                    "JetboxWriteState",
                    json!({"userConfig":next}),
                    Instant::now() + RPC_TIMEOUT,
                )
                .map_err(|_| {
                    "Antigravity state write failed; local configuration was not written"
                })?;
            }
            Ok(action(
                &config_path,
                if next == old { "unchanged" } else { "updated" },
                "Antigravity permission grants",
            ))
        } else {
            publish_setup(&config_path, &old, &next, dry_run, Some(0o600))
        }
    };
    let mut actions = Vec::new();
    if remove {
        actions.push(commit_grants()?);
        let manifest_owned = manifest["name"] == "cito";
        let owned = manifest_owned || mcp_owned;
        // A registration that has already checked the hook must finish before
        // Disconnect removes its configuration and endpoint record.
        let dir_endpoints = endpoint_dir(req);
        let _registration = if owned && !dry_run && !dir_endpoints.is_symlink() {
            Some(FileLock::acquire(&dir_endpoints.join(".lock"))?)
        } else {
            None
        };
        if owned {
            if hooks_path.exists() {
                actions.push(remove_setup_file(
                    &hooks_path,
                    dry_run,
                    "Antigravity Cito hooks",
                )?);
            }
            if mcp_owned {
                actions.push(disconnect_mcp(&mcp_path, mcp, dry_run)?);
            }
            if manifest_owned {
                actions.push(remove_setup_file(
                    &manifest_path,
                    dry_run,
                    "Antigravity Cito manifest",
                )?);
            }
            if !dry_run {
                match fs::remove_dir(&dir) {
                    Ok(()) => {}
                    Err(e)
                        if matches!(
                            e.kind(),
                            ErrorKind::DirectoryNotEmpty | ErrorKind::NotFound
                        ) => {}
                    Err(e) => return Err(e.to_string()),
                }
            }
        }
        remove_setup_runtime(req, ACTIVITY, None)?;
    } else if let Some((hooks, desired)) = hooks {
        actions.push(publish_setup(
            &manifest_path,
            &manifest,
            &desired_manifest,
            dry_run,
            None,
        )?);
        actions.push(publish_setup(&mcp_path, &mcp, &desired_mcp, dry_run, None)?);
        actions.push(publish_setup(&hooks_path, &hooks, &desired, dry_run, None)?);
        // A local publication failure must never grant permissions. If a live
        // write loses its receipt, keep the files: the host may have committed.
        actions.insert(0, commit_grants()?);
    }
    drop(lock);
    if !dry_run {
        for hub in &endpoints {
            let _ = hub.unary(
                LS,
                "RefreshMcpServers",
                json!({}),
                Instant::now() + RPC_TIMEOUT,
            );
        }
    }
    Ok(json!({"ok":true,"actions":actions}))
}

const SUMMARY_QUERY: &str = "SELECT s.conversation_id, s.title, s.preview, s.step_count, \
    s.last_modified_time, s.workspace_uris, s.status, s.parent_conversation_id, \
    s.nesting_depth, s.killed, s.last_user_input_time, \
    (SELECT f.archived FROM conversations_fts f WHERE f.conversation_id = s.conversation_id \
    AND f.chunk_index = -1 LIMIT 1) AS archived FROM conversation_summaries s";

// Bound both surfaces independently, including targeted lookups. Keep the
// aggregate and projection on one read snapshot so a concurrent write cannot
// enlarge a result after admission. Never return a truncated inventory.
fn summary_rows(db: &ReadOnlySqlite, sid: Option<&str>) -> Result<Vec<Value>> {
    const MAX_ROWS: usize = 16_384;
    let query = if sid.is_some() {
        format!("{SUMMARY_QUERY} WHERE s.conversation_id = ?")
    } else {
        SUMMARY_QUERY.into()
    };
    let params = sid.as_slice();
    db.rows("BEGIN")?;
    let budget = db.rows_params(&format!("SELECT count(*) AS n, total(
        coalesce(length(CAST(conversation_id AS BLOB)),0)+coalesce(length(CAST(title AS BLOB)),0)+
        coalesce(length(CAST(preview AS BLOB)),0)+coalesce(length(CAST(step_count AS BLOB)),0)+
        coalesce(length(CAST(last_modified_time AS BLOB)),0)+coalesce(length(CAST(workspace_uris AS BLOB)),0)+
        coalesce(length(CAST(status AS BLOB)),0)+coalesce(length(CAST(parent_conversation_id AS BLOB)),0)+
        coalesce(length(CAST(nesting_depth AS BLOB)),0)+coalesce(length(CAST(killed AS BLOB)),0)+
        coalesce(length(CAST(last_user_input_time AS BLOB)),0)+coalesce(length(CAST(archived AS BLOB)),0)) AS bytes
        FROM ({query} LIMIT {})", MAX_ROWS + 1), params)?;
    if integer(&budget[0]["n"]).is_none_or(|n| n > MAX_ROWS as i64)
        || budget[0]["bytes"]
            .as_str()
            .and_then(|s| s.parse::<f64>().ok())
            .is_none_or(|n| n > (4 * MAX_FRAME) as f64)
    {
        return Err("Session database discovery budget exceeded".into());
    }
    db.rows_params(&query, params)
}

fn summaries(
    req: &Value,
    sid: Option<&str>,
    deadline: Instant,
) -> (BTreeMap<String, Value>, Option<String>) {
    let root = root(req);
    let mut merged = BTreeMap::new();
    let mut error = None;
    let rows = std::thread::scope(|scope| {
        let root = &root;
        ["antigravity", "antigravity-cli"]
            .map(|surface| {
                scope.spawn(move || -> Result<_> {
                    let path = root.join(surface).join("conversation_summaries.db");
                    if !path.try_exists().map_err(|e| e.to_string())? {
                        return Ok(vec![]);
                    }
                    let timeout =
                        remaining_budget(deadline).ok_or("Session database deadline exceeded")?;
                    let db = ReadOnlySqlite::open(&path, timeout.min(Duration::from_millis(500)))?;
                    summary_rows(&db, sid)
                })
            })
            .map(|worker| {
                worker
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
    });
    for rows in rows {
        match rows {
            Ok(rows) => {
                for row in rows {
                    if let Some(id) =
                        raw_str_at(&row, "conversation_id").and_then(|s| validate_session(s).ok())
                    {
                        let target: &mut Value = merged.entry(id).or_default();
                        if target.is_null()
                            || timestamp(&row["last_modified_time"])
                                > timestamp(&target["last_modified_time"])
                        {
                            *target = row;
                        }
                    }
                }
            }
            Err(e) => {
                error.get_or_insert(e);
            }
        }
    }
    (merged, error)
}

fn rpc_id(row: &Value) -> std::result::Result<Option<&str>, RpcFailure> {
    let mut reported = [
        row.get("conversationId"),
        row["metadata"].get("conversationId"),
        row.get("id"),
    ]
    .into_iter()
    .flatten();
    let Some(first) = reported.next() else {
        return Ok(None);
    };
    let id = first.as_str().ok_or(RpcFailure::Uncertain)?;
    if reported.any(|other| other.as_str() != Some(id)) {
        return Err(RpcFailure::Uncertain);
    }
    Ok(Some(id))
}

fn integer(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_str()?.parse().ok())
}

fn timestamp(raw: &Value) -> Option<u64> {
    if let Some(n) = raw.as_u64().or_else(|| raw.as_str()?.parse().ok()) {
        return Some(normalize_epoch_ms(n));
    }
    if let Some(seconds) = raw.get("seconds").and_then(integer) {
        let millis = u64::try_from(seconds)
            .ok()?
            .checked_mul(MILLIS_PER_SECOND)?;
        return millis.checked_add(
            raw["nanos"]
                .as_u64()
                .filter(|n| *n < 1_000_000_000)
                .unwrap_or(0)
                / 1_000_000,
        );
    }
    let raw = raw.as_str()?;
    parse_rfc3339_ms(raw).or_else(|| {
        // Legacy SQLite values may use a space separator and omit the UTC zone.
        let tail = raw.get(19..)?;
        let implicit_utc = tail.is_empty()
            || tail
                .strip_prefix('.')
                .is_some_and(|digits| digits.bytes().all(|b| b.is_ascii_digit()));
        if raw.get(10..11) != Some(" ") && !implicit_utc {
            return None;
        }
        let mut normalized = raw.to_owned();
        if raw.get(10..11) == Some(" ") {
            normalized.replace_range(10..11, "T");
        }
        if implicit_utc {
            normalized.push('Z');
        }
        parse_rfc3339_ms(&normalized)
    })
}

fn rpc_modified(row: &Value) -> Option<u64> {
    [&row["updateTime"], &row["metadata"]["updateTime"]]
        .into_iter()
        .filter_map(timestamp)
        .max()
}

#[derive(Default)]
struct Conversation {
    rpc: Value,
    db: Value,
}

impl Conversation {
    fn closed(&self) -> bool {
        self.rpc["annotations"]["archived"] == true
            || ["archived", "killed"]
                .iter()
                .any(|key| integer(&self.db[key]).is_some_and(|n| n != 0))
    }

    fn eligible(&self) -> bool {
        !self.closed()
            && [
                &self.rpc["metadata"]["parentConversationId"],
                &self.db["parent_conversation_id"],
            ]
            .iter()
            .all(|v| v.as_str().is_none_or(str::is_empty))
            && [
                &self.db["nesting_depth"],
                &self.rpc["metadata"]["nestingDepth"],
            ]
            .iter()
            .all(|v| integer(v).unwrap_or(0) <= 0)
            && (integer(&self.db["step_count"]).unwrap_or(0) > 0
                || integer(&self.rpc["state"]["stepCount"]).unwrap_or(0) > 0
                || str_at(&self.rpc["state"], "summary").is_some())
    }

    fn at_ms(&self) -> u64 {
        rpc_modified(&self.rpc)
            .max(timestamp(&self.db["last_modified_time"]))
            .unwrap_or(0)
    }

    fn user_ms(&self) -> u64 {
        timestamp(&self.db["last_user_input_time"]).unwrap_or(0)
    }

    fn workspace_root(&self, mut matches: impl FnMut(&Path) -> bool) -> Option<PathBuf> {
        let workspace = self.db["workspace_uris"]
            .as_str()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
        // Live workspace metadata takes precedence over a lagging SQLite summary.
        self.rpc["metadata"]["workspaceUris"]
            .as_array()
            .or_else(|| self.rpc["workspaceUris"].as_array())
            .or_else(|| workspace.as_ref().and_then(Value::as_array))
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter_map(|s| url::Url::parse(s).ok())
            .filter_map(|uri| uri.to_file_path().ok())
            .find(|root| matches(root))
    }

    fn in_workspace(&self, cwd: &Path) -> bool {
        self.workspace_root(|root| root.canonicalize().is_ok_and(|root| root == cwd))
            .is_some()
    }

    fn caller(&self, req: &Value, sid: &str, workspace: Option<&Path>) -> Value {
        // HOME is a display fallback, not evidence of a workspace membership.
        let cwd = workspace
            .map(Path::to_path_buf)
            .or_else(|| self.workspace_root(|_| true))
            .unwrap_or_else(|| expand(req, "~"));
        let title = [
            str_at(&self.rpc["annotations"], "title"),
            str_at(&self.db, "title"),
            str_at(&self.rpc["state"], "summary"),
            str_at(&self.db, "preview"),
        ]
        .into_iter()
        .flatten()
        .map(|title| {
            title
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .filter(|ch| !ch.is_control())
                .take(128)
                .collect::<String>()
        })
        .find(|title| !title.is_empty());
        // The shared caller helper can launch Git; this driver is subprocess-free.
        json!({"harness":ID,"session_id":sid,"cwd":cwd.to_string_lossy(),"repo":null,"branch":null,
            "title":title.as_deref().or_else(|| cwd.file_name().and_then(|s| s.to_str())).unwrap_or("session"),
            "endpoint_pid":null,"updated_at_ms":self.at_ms()})
    }
}

#[derive(Default)]
struct Lookup<'a> {
    conversation: Conversation,
    hub: Option<&'a Hub>,
    not_found: bool,
    transient: bool,
}

impl Lookup<'_> {
    fn closed(&self) -> bool {
        self.not_found || self.conversation.closed()
    }
}

fn lookup<'a>(req: &Value, endpoints: &'a [Hub], sid: &str, deadline: Instant) -> Lookup<'a> {
    let ((mut rows, error), replies) = std::thread::scope(|scope| {
        let db = scope.spawn(|| summaries(req, Some(sid), deadline));
        let replies = query_endpoints(endpoints, |hub| hub.get(sid, deadline));
        (
            db.join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            replies,
        )
    });
    let mut result = Lookup {
        conversation: Conversation {
            db: rows.remove(sid).unwrap_or_default(),
            rpc: Value::Null,
        },
        transient: error.is_some(),
        ..Lookup::default()
    };
    if result.conversation.closed() {
        return result;
    }
    if endpoints.is_empty() {
        result.transient |=
            !result.conversation.eligible() && language_server_running().unwrap_or(true);
        return result;
    }

    let mut all_missing = true;
    for (hub, reply) in endpoints.iter().zip(replies) {
        match reply {
            Ok(row) if hub.is_live() => {
                result.conversation.rpc = row;
                result.hub = Some(hub);
                result.transient = false;
                return result;
            }
            Err(RpcFailure::NotFound) if hub.is_live() => {}
            _ => all_missing = false,
        }
    }
    if all_missing {
        // A replaced or newly registered endpoint has not answered this lookup.
        let current = find_endpoints(req, false);
        result.not_found = endpoints.len() == current.len()
            && endpoints.iter().all(|hub| {
                current.iter().any(|now| {
                    now.pid == hub.pid
                        && now.port == hub.port
                        && now.started_at == hub.started_at
                        && now.token == hub.token
                        && now.desktop == hub.desktop
                        && now.cli == hub.cli
                        && now.is_live()
                })
            });
    }
    result.transient |= !result.not_found;
    result
}

fn list_conversations(
    hub: &Hub,
    require_complete: bool,
    deadline: Instant,
) -> std::result::Result<Vec<Value>, &'static str> {
    let mut rows = Vec::new();
    let mut request = json!({"pageSize":100,"includeArchived":false});
    for index in 0..MAX_LIST_PAGES {
        let mut reply = match hub.unary(
            CONVERSATIONS,
            "ListConversations",
            request.clone(),
            deadline,
        ) {
            Ok(reply) => reply,
            Err(_) if !require_complete && index > 0 => return Ok(rows),
            Err(_) => return Err("Antigravity conversation listing is unavailable"),
        };
        let Value::Array(mut page) = reply["conversations"].take() else {
            if !require_complete && index > 0 {
                return Ok(rows);
            }
            return Err("Antigravity conversation listing is invalid");
        };
        rows.append(&mut page);
        match reply["nextPageToken"].take() {
            Value::Null => return Ok(rows),
            Value::String(token) if token.is_empty() => return Ok(rows),
            Value::String(token) => request["pageToken"] = json!(token),
            _ if !require_complete => return Ok(rows),
            _ => return Err("Antigravity conversation listing is invalid"),
        }
    }
    if require_complete {
        Err("Antigravity conversation listing is incomplete")
    } else {
        Ok(rows)
    }
}

fn discover(
    req: &Value,
    endpoints: &[Hub],
    require_complete: bool,
    deadline: Instant,
) -> Result<BTreeMap<String, Conversation>> {
    if require_complete && endpoints.is_empty() && language_server_running()? {
        return Err("Antigravity conversation listing is unavailable".into());
    }
    if !antigravity_running(endpoints)? {
        return Ok(BTreeMap::new());
    }
    let ((db, db_error), replies) = std::thread::scope(|scope| {
        let db = scope.spawn(|| summaries(req, None, deadline));
        let replies = query_endpoints(endpoints, |hub| {
            list_conversations(hub, require_complete, deadline)
        });
        (
            db.join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            replies,
        )
    });
    let mut entries: BTreeMap<_, _> = db
        .into_iter()
        .map(|(sid, db)| {
            (
                sid,
                Conversation {
                    db,
                    rpc: Value::Null,
                },
            )
        })
        .collect();
    let mut rpc_ok = false;
    for (hub, reply) in endpoints.iter().zip(replies) {
        let reply = if hub.is_live() {
            reply
        } else {
            Err("Antigravity conversation listing is unavailable")
        };
        match reply {
            Ok(rows) => {
                rpc_ok = true;
                for row in rows {
                    if let Some(sid) = rpc_id(&row)
                        .ok()
                        .flatten()
                        .and_then(|s| validate_session(s).ok())
                    {
                        let current = &mut entries.entry(sid).or_default().rpc;
                        if current.is_null() || rpc_modified(&row) > rpc_modified(current) {
                            *current = row;
                        }
                    }
                }
            }
            Err(issue) if require_complete => return Err(issue.into()),
            Err(_) => {}
        }
    }
    if let Some(error) = db_error.filter(|_| require_complete || (!rpc_ok && entries.is_empty())) {
        return Err(error);
    }
    entries.retain(|_, c| c.eligible());
    Ok(entries)
}

#[derive(Clone, Copy, Default)]
struct Fence {
    at: u64,
    user: u64,
    pending: bool,
}

#[derive(Default)]
struct Ledger {
    revision: u64,
    observed_at: u64,
    last_user: u64,
    reported_user: u64,
    fence: Option<Fence>,
    batches: WakeReceiptLedger,
    extra: Map<String, Value>,
}

impl Ledger {
    fn read(path: &Path) -> Result<Self> {
        let Some(raw) = read_optional(path)? else {
            return Ok(Self::default());
        };
        let corrupt = "Invalid Antigravity wake ledger";
        let mut value: Value = serde_json::from_str(&raw).map_err(|_| corrupt)?;
        let revision = value["revision"].as_u64().ok_or(corrupt)?;
        let fence = if value["fence"].is_null() {
            None
        } else {
            Some(Fence {
                at: value["fence"]["at_ms"].as_u64().ok_or(corrupt)?,
                user: value["fence"]["pre_wake_user_ms"].as_u64().ok_or(corrupt)?,
                pending: value["fence"]["pending"].as_bool().ok_or(corrupt)?,
            })
        };
        let last_user = match &value["last_user_ms"] {
            Value::Null => 0,
            v => v.as_u64().ok_or(corrupt)?,
        }
        .max(fence.map_or(0, |f| f.user));
        let clock = |key: &str, legacy| match value.get(key) {
            None => Ok(legacy),
            Some(v) => v.as_u64().ok_or(corrupt),
        };
        let observed_at = clock("observed_at_ms", revision)?;
        let reported_user = clock("reported_user_ms", last_user)?;
        if observed_at > revision || reported_user > last_user {
            return Err(corrupt.into());
        }
        let batches = WakeReceiptLedger::from_ordered_object(&value).ok_or(corrupt)?;
        let mut extra = std::mem::take(value.as_object_mut().ok_or(corrupt)?);
        for key in [
            "revision",
            "observed_at_ms",
            "last_user_ms",
            "reported_user_ms",
            "batch_order",
            "batches",
        ] {
            extra.remove(key);
        }
        if let Some(fields) = extra.get_mut("fence").and_then(Value::as_object_mut) {
            for key in ["at_ms", "pre_wake_user_ms", "pending"] {
                fields.remove(key);
            }
        }
        Ok(Self {
            revision,
            observed_at,
            last_user,
            reported_user,
            fence,
            batches,
            extra,
        })
    }

    fn write(&self, path: &Path) -> Result<()> {
        let mut value = self.extra.clone();
        self.batches.write_ordered_object(&mut value);
        value.insert("revision".into(), json!(self.revision));
        value.insert("observed_at_ms".into(), json!(self.observed_at));
        value.insert("last_user_ms".into(), json!(self.last_user));
        value.insert("reported_user_ms".into(), json!(self.reported_user));
        let mut fence = value.remove("fence").unwrap_or_default();
        if let Some(f) = self.fence {
            fence["at_ms"] = json!(f.at);
            fence["pre_wake_user_ms"] = json!(f.user);
            fence["pending"] = json!(f.pending);
        } else {
            fence = Value::Null;
        }
        value.insert("fence".into(), fence);
        atomic_write(path, Value::Object(value).to_string().as_bytes())
    }

    fn rollback(
        &mut self,
        batch: &str,
        evicted: Option<EvictedWakeReceipt>,
        previous_fence: Option<Fence>,
    ) -> Result<()> {
        if !self.batches.rollback(batch, evicted) {
            return Err("Cannot find in-flight wake batch reservation".into());
        }
        self.fence = previous_fence;
        Ok(())
    }

    fn observe_at(&mut self, at: u64) {
        self.observed_at = self.observed_at.max(at);
        self.revision = self.revision.max(at);
    }

    fn activity(&mut self, at: u64, user: u64, wake_idle: bool) -> (&'static str, bool) {
        let previous_revision = self.revision;
        let changed = at > self.observed_at || user > self.last_user;
        self.observe_at(at);
        self.last_user = self.last_user.max(user);
        if !wake_idle {
            return ("cito_effect", changed);
        }
        if let Some(fence) = &mut self.fence {
            if user <= fence.user {
                if fence.user > 0 {
                    // Agent output can arrive after the wake acknowledgement and readback.
                    return ("cito_effect", changed);
                }
                if fence.pending {
                    // Without a user clock, fence the first visible update of an interrupted wake.
                    fence.at = fence.at.max(self.observed_at);
                    fence.pending = false;
                    return ("cito_effect", true);
                }
                if at <= fence.at {
                    return ("cito_effect", changed);
                }
            }
            self.fence = None;
        } else if user <= self.reported_user {
            return (if user > 0 { "user_turn" } else { "unknown" }, changed);
        }
        // Publish newly admitted user input even when the wider conversation
        // clock hasn't advanced. Never use this logical increment as a host clock.
        self.reported_user = self.reported_user.max(user);
        self.revision = self.revision.max(previous_revision.saturating_add(1));
        ("user_turn", true)
    }
}

fn activity(req: &Value, sid: &str, c: &Conversation) -> Result<Value> {
    let at = c.at_ms();
    if at == 0 {
        return Ok(Value::Null);
    }
    let path = activity_ledger_path(req, ID, sid);
    // The shared wake guard controls attribution; the short ledger lock also
    // lets observations advance the cursor while a POST is in progress.
    let wake = FileLock::try_acquire_shared(&path.with_extension("wake.lock"))?;
    let _cursor = FileLock::acquire(&path.with_extension("lock"))?;
    let mut ledger = Ledger::read(&path)?;
    let (kind, changed) = ledger.activity(at, c.user_ms(), wake.is_some());
    if changed {
        ledger.write(&path)?;
    }
    Ok(json!({"kind":kind,"revision":ledger.revision,"at_ms":at}))
}

fn metadata_id(req: &Value) -> Result<Option<String>> {
    let mut id = None;
    let mut claim = |value: &Value| -> Result<()> {
        if value.is_null() {
            return Ok(());
        }
        let next = validate_session(value.as_str().ok_or("Invalid session identifier")?)?;
        if id.as_ref().is_some_and(|current| current != &next) {
            return Err("Conflicting caller metadata".into());
        }
        id = Some(next);
        Ok(())
    };
    for source in [&req["meta"], &req["_meta"]] {
        if let Some(value) = source.get(META_ID) {
            claim(value)?;
        }
    }
    for source in [&req["meta"], &req["_meta"], req] {
        if source["expected_harness"] == ID {
            if let Some(value) = source.get("expected_session_id") {
                claim(value)?;
            }
        }
    }
    claim(&req["explicit_session_id"])?;
    // The forwarded provider environment is another claim, not a fallback.
    let env = &req["env"];
    if raw_str_at(env, "ANTIGRAVITY_CONVERSATION_ID").is_some() {
        claim(&env["ANTIGRAVITY_CONVERSATION_ID"])?;
    }
    Ok(id)
}

fn resolve(req: &Value) -> Result<Value> {
    let claims = metadata_id(req).and_then(|id| Ok((id, caller_supplied_pid(req)?)));
    let (explicit, caller_pid) = match claims {
        Ok(claims) => claims,
        Err(e) => return Ok(error("INVALID_INPUT", e)),
    };
    let binding = |reason: &str| Ok(error("BINDING_REQUIRED", reason));
    if caller_pid.is_some() {
        let reason = "An explicit endpoint PID cannot claim an Antigravity conversation";
        return if explicit.is_some() {
            Ok(error("INVALID_INPUT", reason))
        } else {
            binding(reason)
        };
    }
    let transport = pid(req);
    let owner = transport.and_then(transport_owner);
    if owner.is_some_and(|(harness, _)| harness != ID) {
        return binding("Transport belongs to another harness");
    }
    if owner.is_some_and(|(_, p)| !own_process(p)) {
        return binding("Transport is not an interactive Antigravity session");
    }
    if explicit.is_none()
        && (!req["cli_cmd"].is_string()
            || (owner.is_none() && !expects_harness(req, ID))
            || !transport
                .is_some_and(|p| alive(p) && user_processes().is_ok_and(|pids| pids.contains(&p))))
    {
        return binding("Antigravity conversation metadata is required");
    }
    let deadline = Instant::now() + QUERY_BUDGET;
    let endpoints = find_endpoints(req, true);
    let cli_workspace = || {
        req["cli_cmd"].as_str()?;
        fs::canonicalize(raw_str_at(req, "cwd")?).ok()
    };
    let (sid, row, workspace) = if let Some(sid) = explicit {
        let lookup = lookup(req, &endpoints, &sid, deadline);
        if req["require_open"] != false {
            if lookup.closed() {
                return Ok(error(
                    "SESSION_NOT_OPEN",
                    "Antigravity conversation is closed",
                ));
            }
            if lookup.transient {
                return binding("Antigravity conversation state is unavailable");
            }
            if !lookup.conversation.eligible() || !antigravity_running(&endpoints)? {
                return Ok(error(
                    "SESSION_NOT_OPEN",
                    "Antigravity conversation is not open",
                ));
            }
        }
        let workspace = cli_workspace().filter(|cwd| lookup.conversation.in_workspace(cwd));
        (sid, lookup.conversation, workspace)
    } else {
        let Some(cwd) = cli_workspace() else {
            return binding("Antigravity CLI workspace is unavailable");
        };
        let Ok(rows) = discover(req, &endpoints, true, deadline) else {
            return binding("Antigravity conversation listing is unavailable");
        };
        let mut matching = rows.into_iter().filter(|(_, row)| row.in_workspace(&cwd));
        match (matching.next(), matching.next()) {
            (Some((sid, _)), None) => {
                let current = lookup(req, &endpoints, &sid, deadline);
                if current.closed()
                    || current.transient
                    || !current.conversation.eligible()
                    || !current.conversation.in_workspace(&cwd)
                {
                    return binding("Antigravity workspace has no unique open conversation");
                }
                (sid, current.conversation, Some(cwd))
            }
            _ => return binding("Antigravity workspace has no unique open conversation"),
        }
    };
    let caller = row.caller(req, &sid, workspace.as_deref());
    if let Err(e) = verify(&caller, req, None) {
        return Ok(error("INVALID_INPUT", e));
    }
    Ok(json!({"ok":true,"caller":caller}))
}

fn probe(req: &Value) -> Result<Value> {
    let deadline = Instant::now() + QUERY_BUDGET;
    let sid = session_id(req)?;
    let endpoints = find_endpoints(req, true);
    let status = |status, reason: &str| {
        Ok(json!({"ok":true,"status":status,"current_session_id":sid,"reason":reason}))
    };
    // Reserve time for GetConversation when setup inspection has to wait on
    // competing endpoints, even if one of them already returned valid config.
    let setup_deadline = if endpoints.len() > 1 {
        deadline - QUERY_BUDGET / 2
    } else {
        deadline
    };
    match inspect_setup(req, &endpoints, setup_deadline) {
        Ok(SetupInspection {
            status: SetupStatus::Configured,
            ..
        }) => {}
        Ok(SetupInspection {
            status: SetupStatus::Offline,
            ..
        }) => {
            return if antigravity_running(&endpoints)? {
                status("transient_error", JETBOX_TIMEOUT)
            } else {
                status("closed_definitive", "Antigravity is no longer running")
            };
        }
        Ok(_) if !endpoints.iter().any(Hub::is_live) && language_server_running()? => {
            return status(
                "transient_error",
                "Antigravity language server has no usable endpoint",
            );
        }
        Ok(_) => return status("closed_definitive", "Integration is disconnected"),
        Err(reason) if antigravity_running(&endpoints)? => {
            return status("transient_error", &reason);
        }
        Err(_) if !endpoints.is_empty() => {
            return status("closed_definitive", "Antigravity is no longer running");
        }
        Err(reason) => return Err(reason),
    }
    if !antigravity_running(&endpoints)? {
        return status("closed_definitive", "Antigravity is no longer running");
    }
    let current = lookup(req, &endpoints, &sid, deadline);
    if current.closed() {
        status("closed_definitive", "Antigravity conversation is closed")
    } else if !antigravity_running(&endpoints)? {
        status("closed_definitive", "Antigravity is no longer running")
    } else if current.transient {
        status(
            "transient_error",
            "Antigravity conversation state is unavailable",
        )
    } else if !current.conversation.eligible() {
        status("closed_definitive", "Antigravity conversation is not open")
    } else {
        Ok(json!({"ok":true,"status":"alive","current_session_id":sid,"reason":null}))
    }
}

fn session_id(req: &Value) -> Result<String> {
    validate_session(raw_str_at(req, "session_id").ok_or("Session ID is required")?)
}

fn delivered(confirmed: bool) -> Value {
    if confirmed {
        json!({"ok":true,"outcome":"delivered","delivered":true,"queue_written":true,"queue_confirmed":true})
    } else {
        json!({"ok":true,"outcome":"delivered_unconfirmed","queue_written":true,"queue_confirmed":false,"insertion_unknown":true})
    }
}

fn wake_display_title(signals: &Value, trust: &Value) -> String {
    const MAX_SENDER_BYTES: usize = 96;
    let label = match signals.as_array().map(Vec::as_slice) {
        // Receiver forwards local signal rows, with flat from_* fields.
        Some([signal]) => ["from_title", "from_user", "from_host_name"]
            .into_iter()
            .filter_map(|key| signal[key].as_str())
            .map(sanitize_single_line_text)
            .find_map(|sender| {
                let sender = sender.trim();
                let end = sender.floor_char_boundary(MAX_SENDER_BYTES);
                (end > 0).then(|| sender[..end].trim_end().to_owned())
            }),
        Some(batch) if !batch.is_empty() && batch.iter().all(|s| s["from_user"].is_string()) => {
            Some(format!("{} messages", batch.len()))
        }
        _ => None,
    };
    match (label, trust.as_str()) {
        (Some(label), Some("trusted")) => format!("◉ Cito · {label}"),
        (Some(label), _) => format!("△ Cito · {label} (Untrusted)"),
        (None, _) => "◉ Cito".into(),
    }
}

fn wake(req: &Value) -> Result<Value> {
    let sid = session_id(req)?;
    let path = activity_ledger_path(req, ID, &sid);
    let _wake = FileLock::acquire(&path.with_extension("wake.lock"))?;
    if req["queue_written"] == true && req["queue_confirmed"] == true {
        return Ok(delivered(true));
    }
    let batch = raw_str_at(req, "batch_id")
        .filter(|s| !s.trim().is_empty())
        .ok_or("Batch ID is required")?;
    let pending = Ledger::read(&path)?;
    if let Some(receipt) = pending.batches.lookup(batch) {
        return Ok(delivered(receipt == WakeReceipt::Confirmed));
    }
    if req["queue_written"] == true {
        return Ok(delivered(false));
    }
    let text = raw_str_at(req, "text").ok_or("Wake text is required")?;
    let unavailable = |reason: &str| {
        Ok(
            json!({"ok":true,"outcome":"driver_unavailable","queue_written":false,"queue_confirmed":false,"reason":reason}),
        )
    };
    let endpoints = find_endpoints(req, true);
    if endpoints.is_empty() {
        return unavailable("Antigravity Hub is not running");
    }
    let current = lookup(req, &endpoints, &sid, Instant::now() + QUERY_BUDGET);
    let Some(hub) = current.hub else {
        return unavailable("Antigravity conversation is not open or its state is unavailable");
    };
    if current.closed() || current.transient || !current.conversation.eligible() {
        return unavailable("Antigravity conversation is not open or its state is unavailable");
    }
    let cursor = path.with_extension("lock");
    let (previous_fence, evicted) = {
        let _cursor = FileLock::acquire(&cursor)?;
        let mut ledger = Ledger::read(&path)?;
        let previous_fence = ledger.fence;
        let evicted = match ledger.batches.reserve(batch, WAKE_LEDGER) {
            Ok(evicted) => evicted,
            Err(reason) => return unavailable(&reason),
        };
        ledger.observe_at(current.conversation.at_ms());
        let user = current
            .conversation
            .user_ms()
            .max(ledger.last_user)
            .max(ledger.fence.map_or(0, |f| f.user));
        ledger.last_user = user;
        ledger.fence = Some(Fence {
            at: ledger.observed_at.max(ledger.fence.map_or(0, |f| f.at)),
            user,
            pending: true,
        });
        ledger.write(&path)?;
        (previous_fence, evicted)
    };
    match hub.unary(
        LS,
        "SendAgentMessage",
        json!({"recipient":sid,"content":text,"displayTitle":wake_display_title(&req["signals"], &req["trust"])}),
        Instant::now() + Duration::from_secs(10),
    ) {
        Ok(_) => {
            let accepted_at = now_ms();
            let rpc = hub
                .get(&sid, Instant::now() + QUERY_BUDGET)
                .unwrap_or_default();
            let at = Conversation {
                rpc,
                db: Value::Null,
            }
            .at_ms()
            .max(accepted_at);
            let settle = || -> Result<()> {
                let _cursor = FileLock::acquire(&cursor)?;
                let mut ledger = Ledger::read(&path)?;
                if let Some(fence) = &mut ledger.fence {
                    fence.at = fence.at.max(at).max(ledger.observed_at);
                    fence.pending = false;
                }
                if !ledger.batches.confirm(batch) {
                    return Err("Cannot find wake batch reservation".into());
                }
                ledger.write(&path)
            };
            // HTTP acceptance is authoritative even if the local checkpoint
            // fails. The in-flight reservation still fences local replay.
            let mut response = delivered(true);
            if let Err(reason) = settle() {
                response["warning"] = json!(format!(
                    "Antigravity accepted the wake, but the local receipt could not be saved: {reason}"
                ));
            }
            Ok(response)
        }
        Err(RpcFailure::Uncertain) => Ok(delivered(false)),
        Err(RpcFailure::Rejected | RpcFailure::NotFound) => {
            let _cursor = FileLock::acquire(&cursor)?;
            let mut ledger = Ledger::read(&path)?;
            ledger.rollback(batch, evicted, previous_fence)?;
            ledger.write(&path)?;
            unavailable("Antigravity rejected the wake before delivery")
        }
    }
}

fn handle(req: &Value) -> Result<Value> {
    admit_plugin_request(req)?;
    match str_at(req, "op").unwrap_or_default() {
        "setup_inspect" | "setup_apply" | "setup_remove" => setup(req),
        "resolve_caller" | "verify" => resolve(req),
        "probe" => probe(req),
        "wake" => wake(req),
        "update_badge" => Ok(error(
            "UNSUPPORTED",
            "Antigravity does not support session badges",
        )),
        "discover_sessions" => {
            let deadline = Instant::now() + QUERY_BUDGET;
            let endpoints = find_endpoints(req, true);
            let rows = discover(req, &endpoints, false, deadline)?;
            let mut sessions = rows
                .iter()
                .map(|(sid, row)| {
                    let mut caller = row.caller(req, sid, None);
                    caller["activity"] = activity(req, sid, row).unwrap_or(Value::Null);
                    caller
                })
                .collect::<Vec<_>>();
            sessions.sort_by_key(|session| std::cmp::Reverse(session["updated_at_ms"].as_u64()));
            let response = json!({"ok":true,"sessions":sessions});
            // Include one_shot's newline; an error preserves the daemon's last
            // complete inventory instead of implying omitted sessions closed.
            if serde_json::to_vec(&response)
                .map_err(|e| e.to_string())?
                .len()
                + 1
                >= 1_048_576
            {
                return Err("Antigravity discovery response exceeds its output budget".into());
            }
            Ok(response)
        }
        _ => Ok(error(
            "INVALID_INPUT",
            "Unknown Antigravity plugin operation",
        )),
    }
}

fn owns_hook(hooks: &Value, event: &str, command: &str) -> bool {
    matches!(event, "SessionStart" | "PreInvocation")
        && hooks["cito"][event].as_array().is_some_and(|entries| {
            entries
                .iter()
                .any(|entry| entry["type"] == "command" && entry["command"] == command)
        })
}

fn publish_registration(path: &Path, record: &Value, check: impl Fn() -> bool) -> Result<()> {
    let validate = || {
        if path.is_symlink() || !check() {
            return Err("Antigravity hook or process changed during registration".into());
        }
        Ok(())
    };
    validate()?;
    atomic_write_checked(path, record.to_string().as_bytes(), Some(0o600), validate)
}

fn register_hook(bin: &Path, mut args: std::env::ArgsOs) -> Option<()> {
    let explicit_dir = match args.next() {
        None => None,
        Some(flag) if flag == "--state-dir" => Some(args.next()?.into_string().ok()?),
        Some(_) => return None,
    };
    if args.next().is_some() || explicit_dir.as_deref() == Some("") {
        return None;
    }
    let req = explicit_dir
        .as_ref()
        .map_or_else(|| json!({}), |dir| json!({"state_dir":dir}));
    admit_plugin_request(&req).ok()?;
    let command = hook_command(bin, explicit_dir.map(|_| state(&req)).as_deref()).ok()?;
    let plugin = root(&req).join("config/plugins/cito");
    let hooks_path = plugin.join("hooks.json");
    let mut input = Vec::new();
    std::io::stdin()
        .lock()
        .take(MAX_HOOK_INPUT + 1)
        .read_to_end(&mut input)
        .ok()?;
    if input.len() as u64 > MAX_HOOK_INPUT {
        return None;
    }
    let input: Value = serde_json::from_slice(&input).ok()?;
    let event = input["hook_event_name"].as_str()?;
    let installed = || {
        !plugin.is_symlink()
            && endpoint_record(&hooks_path)
                .is_some_and(|(_, hooks)| owns_hook(&hooks, event, &command))
    };
    let address = std::env::var("ANTIGRAVITY_LS_ADDRESS").ok()?;
    let (host, port) = address.split_once(':')?;
    let port = port.parse::<u16>().ok().filter(|p| *p != 0)?;
    if !matches!(host, "127.0.0.1" | "localhost") {
        return None;
    }
    let token = std::env::var("ANTIGRAVITY_CSRF_TOKEN").ok()?;
    if !valid_token(&token) {
        return None;
    }
    let parent = process_parent(std::process::id())?;
    // Select the nearest provider process even if it is headless: never skip
    // that boundary to register an outer interactive session with its token.
    let pid = enclosing_endpoint_pid_with(None, parent, |pid| {
        process_command(pid).is_ok_and(|cmd| matches_process(&cmd))
    });
    if !own_process(pid) || !user_processes().ok()?.contains(&pid) {
        return None;
    }
    let started_at = process_start(pid)?;
    let dir = endpoint_dir(&req);
    if dir.is_symlink() || !installed() {
        return None;
    }
    let path = dir.join(format!("{pid}.json"));
    let _lock = FileLock::acquire(&dir.join(".lock")).ok()?;
    let record = json!({"pid":pid,"started_at":started_at,"port":port,"token":token});
    publish_registration(&path, &record, || {
        !dir.is_symlink()
            && installed()
            && own_process(pid)
            && process_start(pid).as_ref() == Some(&started_at)
    })
    .ok()
}

pub fn main() {
    let mut args = std::env::args_os();
    let bin = args.next();
    if args.next().is_some_and(|arg| arg == "--hook") {
        if let Some(bin) = bin {
            let _ = register_hook(Path::new(&bin), args);
        }
        emit(&json!({}));
    } else {
        one_shot(handle);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_title_sanitizes_and_truncates_the_sender_at_utf8_boundaries() {
        let title = format!(
            "\u{202e} Al\r\ni\tce\u{2028}\u{2029}\u{85}\0{}",
            "界".repeat(100)
        );
        let signals = json!([{"from_title":title,"from_user":"alice","from_host_name":"work"}]);
        assert_eq!(
            wake_display_title(&signals, &json!("untrusted")),
            format!("△ Cito · Alice{} (Untrusted)", "界".repeat(30))
        );
        let signals = json!([{"from_title":"\r\n\0 ","from_user":"alice","from_host_name":"work"}]);
        assert_eq!(
            wake_display_title(&signals, &json!("trusted")),
            "◉ Cito · alice"
        );
    }

    #[test]
    fn wake_title_falls_back_when_structured_signals_are_unusable() {
        for signals in [
            Value::Null,
            json!([]),
            json!({"from_user":"alice"}),
            json!([{}]),
            json!([{"from_title":"\n\0","from_user":123}]),
            json!([{"from_user":"alice"}, null]),
        ] {
            assert_eq!(wake_display_title(&signals, &json!("untrusted")), "◉ Cito");
        }
    }

    #[test]
    fn only_cli_and_language_server_processes_are_harness_boundaries() {
        for cmd in [
            "agy",
            "/usr/local/bin/agy --help",
            "language_server --app_data_dir antigravity",
            "language_server_macos_arm\0--log-dir\0/Users/alice/.gemini/antigravity/logs\0",
        ] {
            assert!(matches_process(cmd), "{cmd:?}");
        }
        for cmd in ["/Applications/Antigravity.app/Contents/MacOS/Antigravity",
            "/Applications/Antigravity.app/Contents/Frameworks/Antigravity Helper.app/Contents/MacOS/Antigravity Helper\0--type=utility\0",
            "/Applications/Antigravity.app/Contents/Frameworks/Antigravity Helper (Plugin).app/Contents/MacOS/Antigravity Helper (Plugin)\0--type=utility\0--utility-sub-type=node.mojom.NodeService\0--logsPath=/Users/alice/.gemini/antigravity/logs\0",
            "/Applications/Antigravity.app/Contents/Resources/app/node_modules/node-pty/build/Release/spawn-helper\0/Users/alice/.gemini/antigravity\0",
            "language_server --app_data_dir other", "sh -c agy", "agy-wrapper --app_data_dir antigravity"] {
            assert!(!is_agent_harness(cmd), "{cmd:?}");
        }
    }

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("cito-antigravity-{}", random_uuid_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn workspace_attribution_matches_secondary_roots_without_binding_to_fallback_home() -> Result<()>
    {
        let scratch = Scratch::new();
        let primary = scratch.0.join("primary");
        let secondary = scratch.0.join("secondary");
        fs::create_dir(&primary).map_err(|e| e.to_string())?;
        fs::create_dir(&secondary).map_err(|e| e.to_string())?;
        let req = json!({"env":{"HOME":scratch.0}});
        let home = scratch.0.canonicalize().unwrap();
        let cwd = secondary.canonicalize().unwrap();
        let fallback = Conversation::default();
        assert_eq!(
            fallback.caller(&req, "session", None)["cwd"],
            json!(scratch.0)
        );
        assert!(!fallback.in_workspace(&home));
        let uri = |path: &Path| url::Url::from_file_path(path).unwrap().to_string();
        let mut row = Conversation {
            rpc: json!({"metadata":{"workspaceUris":["https://example.com",uri(&primary),uri(&secondary)]}}),
            db: json!({"workspace_uris":json!([uri(&home)]).to_string()}),
        };
        assert!(row.in_workspace(&cwd));
        assert!(!row.in_workspace(&home));
        assert_eq!(row.caller(&req, "session", Some(&cwd))["cwd"], json!(cwd));
        assert_eq!(row.caller(&req, "session", None)["cwd"], json!(primary));
        row.rpc["metadata"]["workspaceUris"] = json!([]);
        assert!(!row.in_workspace(&cwd));
        assert!(
            !row.in_workspace(&home),
            "A stale SQLite root cannot override live metadata"
        );
        row.rpc = Value::Null;
        assert!(
            row.in_workspace(&home),
            "An explicitly recorded HOME is a valid root"
        );
        Ok(())
    }

    #[test]
    fn pre_invocation_checks_its_own_hook_again_before_publishing() {
        use std::cell::Cell;
        let scratch = Scratch::new();
        let path = scratch.0.join("endpoint.json");
        let hooks = scratch.0.join("hooks.json");
        let command = "'plugin' --hook";
        let hook = json!({"type":"command","command":command});
        let both = json!({"cito":{"SessionStart":[hook],"PreInvocation":[hook]}});
        let start_only = json!({"cito":{"SessionStart":[hook]}});
        fs::write(&hooks, both.to_string()).unwrap();
        let prior = json!({"port":1234});
        let next = json!({"port":4321});
        publish_registration(&path, &prior, || {
            owns_hook(&read_json(&hooks).unwrap(), "SessionStart", command)
        })
        .unwrap();

        let checked = Cell::new(false);
        assert!(publish_registration(&path, &next, || {
            if checked.replace(true) {
                fs::write(&hooks, start_only.to_string()).unwrap();
            }
            owns_hook(&read_json(&hooks).unwrap(), "PreInvocation", command)
        })
        .is_err());
        assert_eq!(read_json(&path).unwrap(), prior);
        assert_eq!(
            fs::read_dir(&scratch.0).unwrap().count(),
            2,
            "No staged endpoint remains"
        );
        fs::write(&hooks, both.to_string()).unwrap();
        publish_registration(&path, &next, || {
            owns_hook(&read_json(&hooks).unwrap(), "PreInvocation", command)
        })
        .unwrap();
        assert_eq!(read_json(&path).unwrap(), next);
    }

    #[test]
    fn jetbox_timeout_reports_offline_without_falling_back_to_disk() {
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        let scratch = Scratch::new();
        let req = json!({"env":{"HOME":scratch.0,"CITO_ANTIGRAVITY_HOME":scratch.0},"state_dir":scratch.0.join("state")});
        let disk = root(&req).join("config/config.json");
        let disk_value = json!({"diskOnly":true});
        atomic_write(&disk, disk_value.to_string().as_bytes()).unwrap();
        let server = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = server.local_addr().unwrap().port();
        server.set_nonblocking(true).unwrap();
        let mut provider = Command::new("/bin/bash")
            .arg0("agy")
            .args(["-c", "read -r line"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = provider.id();
        let wait = Instant::now() + Duration::from_secs(1);
        while !own_process(pid) && Instant::now() < wait {
            std::thread::yield_now();
        }
        let hub = Hub {
            pid,
            started_at: process_start(pid).unwrap_or_default(),
            port,
            token: "test-token".into(),
            desktop: None,
            cli: None,
            agent: ureq::AgentBuilder::new().try_proxy_from_env(false).build(),
        };
        let endpoints = [hub];
        let observed = inspect_setup(
            &req,
            &endpoints,
            Instant::now() + Duration::from_millis(150),
        );
        let expired = setup_config(&endpoints, &disk, Instant::now()).err();
        drop(provider.stdin.take());
        provider.wait().unwrap();
        assert!(
            server.accept().is_ok(),
            "The live endpoint received the connection"
        );
        let reply = observed.unwrap().reply();
        assert_eq!(reply["ok"], true);
        assert_eq!(reply["installed"], true);
        assert_eq!(reply["configured"], false);
        assert_eq!(reply["status"], "offline");
        assert!(matches!(expired, Some(ConfigError::Timeout)));
        assert_eq!(read_json(&disk).unwrap(), disk_value);
        assert!(!disk.with_extension("json.lock").exists());
    }

    #[test]
    fn disconnect_keeps_neighboring_mcp_registrations_and_files() {
        let scratch = Scratch::new();
        let state_dir = scratch.0.join("state");
        let mut req = json!({"op":"setup_apply","state_dir":state_dir,
            "env":{"HOME":scratch.0,"CITO_ANTIGRAVITY_HOME":scratch.0}});
        setup(&req).unwrap();
        let dir = root(&req).join("config/plugins/cito");
        let path = dir.join("mcp_config.json");
        let neighbor = json!({"command":"helper","args":["serve"]});
        let sibling_file = dir.join("notes.txt");
        fs::write(&sibling_file, "Keep these notes").unwrap();
        let mut mcp = read_json(&path).unwrap();
        mcp["mcpServers"]["helper"] = neighbor.clone();
        mcp["schemaVersion"] = json!(1);
        fs::write(&path, mcp.to_string()).unwrap();
        req["op"] = json!("setup_remove");
        req["dry_run"] = json!(true);
        setup(&req).unwrap();
        assert_eq!(read_json(&path).unwrap(), mcp);
        assert!(dir.join("hooks.json").exists());
        req["dry_run"] = json!(false);
        setup(&req).unwrap();
        assert_eq!(
            read_json(&path).unwrap(),
            json!({"mcpServers":{"helper":neighbor},"schemaVersion":1})
        );
        assert_eq!(
            fs::read_to_string(&sibling_file).unwrap(),
            "Keep these notes"
        );
        assert!(!dir.join("plugin.json").exists());
        assert!(!dir.join("hooks.json").exists());
    }

    #[test]
    fn summary_budget_rejects_oversize_results_without_hiding_a_targeted_session() -> Result<()> {
        let scratch = Scratch::new();
        let file = scratch.0.join("summary.db");
        let db = cito_native::database::Database::open(&file)?;
        db.execute("CREATE TABLE conversation_summaries(conversation_id,title,preview,step_count,last_modified_time,workspace_uris,status,parent_conversation_id,nesting_depth,killed,last_user_input_time); CREATE TABLE conversations_fts(conversation_id,chunk_index,archived); INSERT INTO conversation_summaries(conversation_id,title) VALUES('small','hello'),('large',zeroblob(16777217))", &[])?;
        let read = |id| summary_rows(&ReadOnlySqlite::open(&file, QUERY_BUDGET)?, id);
        assert!(read(None).unwrap_err().contains("budget"));
        assert!(read(Some("large")).unwrap_err().contains("budget"));
        assert_eq!(read(Some("small"))?[0]["title"], "hello");
        Ok(())
    }

    #[test]
    fn provider_metadata_requires_exact_valid_nonconflicting_ids() {
        for envelope in ["meta", "_meta"] {
            let req = json!({envelope:{META_ID:"hello-01","expected_harness":ID,"expected_session_id":"hello-01"},"env":{"ANTIGRAVITY_CONVERSATION_ID":"hello-01"}});
            assert_eq!(metadata_id(&req).unwrap().as_deref(), Some("hello-01"));
            let mut bad = req.clone();
            bad[envelope]["expected_session_id"] = json!("other");
            assert!(metadata_id(&bad).is_err());
            let mut bad = req.clone();
            bad[envelope][META_ID] = json!("../invalid");
            assert!(metadata_id(&bad).is_err());
            let mut bad = req;
            bad["env"]["ANTIGRAVITY_CONVERSATION_ID"] = json!("other");
            assert!(metadata_id(&bad).is_err());
        }
        let env_only = json!({"env":{"ANTIGRAVITY_CONVERSATION_ID":"open"}});
        assert_eq!(metadata_id(&env_only).unwrap().as_deref(), Some("open"));
    }

    #[test]
    fn timestamps_compare_across_protobuf_sqlite_and_rfc3339() {
        let base = 1_704_067_200_000u64;
        for (value, expected) in [
            (json!("2024-01-01T05:30:00.123456+05:30"), base + 123),
            (json!("2023-12-31 21:00:00.123-03:00"), base + 123),
            (json!("2024-01-01 00:00:00.123"), base + 123),
            (
                json!({"seconds":"1704067200","nanos":123_456_789}),
                base + 123,
            ),
            (json!(base + 123), base + 123),
            (json!("1704067200"), base),
        ] {
            assert_eq!(timestamp(&value), Some(expected), "{value}");
        }
        for invalid in [
            "2023-02-29T00:00:00Z",
            "2024-01-01T00:00:00+00:60",
            "2024-01-01T00:00:00Zx",
            "2024-01-01T00:00:00.",
        ] {
            assert_eq!(timestamp(&json!(invalid)), None, "{invalid}");
        }
    }

    #[test]
    fn wake_ledger_prunes_by_insertion_order_and_round_trips_receipts() {
        let scratch = Scratch::new();
        let path = scratch.0.join("ledger.json");
        let mut ledger = Ledger::default();
        for i in 0..MAX_WAKE_RECEIPTS {
            ledger
                .batches
                .reserve(&format!("batch-{i}"), WAKE_LEDGER)
                .unwrap();
        }
        ledger.write(&path).unwrap();
        let before = read_json(&path).unwrap();
        let mut ledger = Ledger::read(&path).unwrap();
        assert_eq!(
            ledger.batches.reserve("new", WAKE_LEDGER).unwrap_err(),
            "Antigravity wake batch ledger is full of unconfirmed sends"
        );
        ledger.write(&path).unwrap();
        assert_eq!(read_json(&path).unwrap(), before);

        assert!(ledger.batches.confirm("batch-2"));
        assert!(ledger.batches.confirm("batch-10"));
        ledger.batches.reserve("new", WAKE_LEDGER).unwrap();
        ledger.write(&path).unwrap();
        let ledger = Ledger::read(&path).unwrap();
        assert_eq!(
            ledger.batches.lookup("batch-0"),
            Some(WakeReceipt::InFlight)
        );
        assert_eq!(ledger.batches.lookup("batch-2"), None);
        assert_eq!(
            ledger.batches.lookup("batch-10"),
            Some(WakeReceipt::Confirmed)
        );
        assert_eq!(ledger.batches.lookup("new"), Some(WakeReceipt::InFlight));
        let stored = read_json(&path).unwrap();
        assert_eq!(
            stored["batch_order"].as_array().unwrap().len(),
            MAX_WAKE_RECEIPTS
        );
        assert_eq!(stored["batch_order"][MAX_WAKE_RECEIPTS - 1], "new");
    }

    #[test]
    fn confirmed_wake_checkpoint_survives_an_unreadable_local_receipt() {
        let scratch = Scratch::new();
        let mut req = json!({"op":"wake","state_dir":scratch.0,"session_id":"session",
            "batch_id":"batch","queue_written":true,"queue_confirmed":true});
        let path = activity_ledger_path(&req, ID, "session");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "not a ledger").unwrap();

        let reply = handle(&req).unwrap();
        assert_eq!(reply["delivered"], true);
        assert_eq!(reply["outcome"], "delivered");
        assert_eq!(reply["queue_confirmed"], true);
        assert!(reply["insertion_unknown"].is_null());
        assert_eq!(fs::read_to_string(&path).unwrap(), "not a ledger");

        req["queue_confirmed"] = json!(false);
        assert!(handle(&req).is_err());
    }

    #[test]
    fn wake_ledger_loads_legacy_user_clocks_and_rejects_corrupt_values() {
        let scratch = Scratch::new();
        let path = scratch.0.join("ledger.json");
        for (value, expected) in [
            (json!({}), 0),
            (json!({"last_user_ms":null}), 0),
            (
                json!({"fence":{"at_ms":120,"pre_wake_user_ms":100,"pending":false}}),
                100,
            ),
            (
                json!({"last_user_ms":99,"fence":{"at_ms":120,"pre_wake_user_ms":100,"pending":false}}),
                100,
            ),
            (
                json!({"last_user_ms":110,"fence":{"at_ms":120,"pre_wake_user_ms":100,"pending":false}}),
                110,
            ),
        ] {
            let mut ledger = json!({"revision":120,"batch_order":[],"batches":{}});
            ledger
                .as_object_mut()
                .unwrap()
                .extend(value.as_object().unwrap().clone());
            fs::write(&path, ledger.to_string()).unwrap();
            assert_eq!(Ledger::read(&path).unwrap().last_user, expected);
        }
        for invalid in [json!(-1), json!("12"), json!(1.5), json!({}), json!(true)] {
            let ledger =
                json!({"revision":120,"batch_order":[],"batches":{},"last_user_ms":invalid});
            fs::write(&path, ledger.to_string()).unwrap();
            assert_eq!(
                Ledger::read(&path).err().as_deref(),
                Some("Invalid Antigravity wake ledger")
            );
        }
    }

    #[test]
    fn activity_versions_distinct_user_turns_at_the_same_max_clock() {
        let scratch = Scratch::new();
        let req = json!({"state_dir":scratch.0});
        let sid = "session";
        let at = 1_704_067_200_010u64;
        let observed = |user| Conversation {
            db: json!({"last_modified_time":at,"last_user_input_time":user}),
            ..Conversation::default()
        };
        let path = activity_ledger_path(&req, ID, sid);
        assert_eq!(
            activity(&req, sid, &observed(at - 2)).unwrap()["revision"],
            at
        );
        for (user, revision) in [
            (at - 1, at + 1),
            (at - 2, at + 1),
            (at, at + 2),
            (at, at + 2),
        ] {
            let reply = activity(&req, sid, &observed(user)).unwrap();
            assert_eq!(
                reply,
                json!({"kind":"user_turn","revision":revision,"at_ms":at})
            );
        }
        let ledger = Ledger::read(&path).unwrap();
        assert_eq!(ledger.last_user, at);
        assert_eq!(ledger.reported_user, at);
        assert_eq!(ledger.observed_at, at);
        assert_eq!(ledger.revision, at + 2);
    }

    #[test]
    fn rejected_wake_restores_receipts_and_fence_but_preserves_observed_clocks() {
        let scratch = Scratch::new();
        let path = scratch.0.join("ledger.json");
        let order: Vec<_> = (0..MAX_WAKE_RECEIPTS)
            .map(|i| format!("batch-{i}"))
            .collect();
        let batches = order
            .iter()
            .map(|id| {
                (
                    id.clone(),
                    json!(if id == "batch-1" {
                        "confirmed"
                    } else {
                        "in_flight"
                    }),
                )
            })
            .collect::<Map<_, _>>();
        let before = json!({"revision":120,"last_user_ms":100,"batch_order":order,"batches":batches,
            "fence":{"at_ms":120,"pre_wake_user_ms":100,"pending":false,"opaque":[1,2]},"extra":{"keep":true}});
        fs::write(&path, before.to_string()).unwrap();
        let mut ledger = Ledger::read(&path).unwrap();
        let previous_fence = ledger.fence;
        let evicted = ledger.batches.reserve("rejected", WAKE_LEDGER).unwrap();
        assert_eq!(ledger.batches.lookup("batch-1"), None);
        ledger.fence = Some(Fence {
            at: 120,
            user: 100,
            pending: true,
        });
        assert_eq!(ledger.activity(130, 110, false), ("cito_effect", true));
        ledger.write(&path).unwrap();
        let mut latest = Ledger::read(&path).unwrap();
        latest
            .rollback("rejected", evicted, previous_fence)
            .unwrap();
        latest.write(&path).unwrap();
        let mut expected = before;
        expected["revision"] = json!(130);
        expected["observed_at_ms"] = json!(130);
        expected["last_user_ms"] = json!(110);
        expected["reported_user_ms"] = json!(100);
        assert_eq!(read_json(&path).unwrap(), expected);
        assert_eq!(latest.activity(130, 110, true), ("user_turn", true));
        assert_eq!(latest.revision, 131);
    }

    #[test]
    fn activity_excludes_locked_and_unsettled_wakes_then_admits_new_user_input() {
        let scratch = Scratch::new();
        let req = json!({"state_dir":scratch.0});
        let sid = "session";
        let t = 1_704_067_200_000u64;
        let observed = |at, user| Conversation {
            db: json!({"last_modified_time":at,"last_user_input_time":user}),
            ..Conversation::default()
        };
        let path = activity_ledger_path(&req, ID, sid);
        let locked = FileLock::acquire(&path.with_extension("wake.lock")).unwrap();
        let ledger = Ledger {
            revision: t,
            observed_at: t,
            fence: Some(Fence {
                at: t,
                user: t,
                pending: true,
            }),
            ..Ledger::default()
        };
        ledger.write(&path).unwrap();
        let in_flight = activity(&req, sid, &observed(t + 10, t + 1)).unwrap();
        assert_eq!(in_flight["kind"], "cito_effect");
        assert_eq!(in_flight["revision"], t + 10);
        drop(locked);
        let delayed = activity(&req, sid, &observed(t + 11, t)).unwrap();
        assert_eq!(delayed["kind"], "cito_effect");
        assert_eq!(delayed["revision"], t + 11);
        let turn = activity(&req, sid, &observed(t + 9, t + 1)).unwrap();
        assert_eq!(turn["kind"], "user_turn");
        assert_eq!(turn["revision"], t + 12);
        let stale = activity(&req, sid, &observed(t + 8, 0)).unwrap();
        assert_eq!(stale["kind"], "unknown", "The user turn cleared the fence");
        assert_eq!(stale["revision"], t + 12);
    }

    #[test]
    fn clockless_interrupted_wake_fences_first_visible_revision_only() {
        let mut ledger = Ledger {
            revision: 100,
            observed_at: 100,
            fence: Some(Fence {
                at: 100,
                user: 0,
                pending: true,
            }),
            ..Ledger::default()
        };
        assert_eq!(ledger.activity(110, 0, true), ("cito_effect", true));
        assert_eq!(ledger.activity(110, 0, true), ("cito_effect", false));
        assert_eq!(ledger.activity(111, 0, true), ("user_turn", true));
        assert_eq!(ledger.activity(110, 0, true), ("unknown", false));
        assert_eq!(ledger.revision, 111);
    }
}
