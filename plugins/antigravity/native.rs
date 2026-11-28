use cito_native::support::*;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io::{ErrorKind, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

const ID: &str = "antigravity";
const ACTIVITY: &str = "activity/antigravity";
const META_ID: &str = "antigravity.google/conversation_id";
const LS: &str = "exa.language_server_pb.LanguageServerService";
const CONVERSATIONS: &str = "product.v1.ConversationService";
const RPC_TIMEOUT: Duration = Duration::from_millis(1500);
const MAX_FRAME: usize = 4 * 1024 * 1024;
const GRANTS: [&str; 6] = [
    "mcp(cito_cito/cito_status)",
    "mcp(cito_cito/cito_listen)",
    "mcp(cito_cito/cito_unlisten)",
    "mcp(cito_cito/cito_find)",
    "mcp(cito_cito/cito_send)",
    "mcp(cito_cito/cito_inbox)",
];

fn root(req: &Value) -> PathBuf {
    config_home(req, "CITO_ANTIGRAVITY_HOME", "~/.gemini")
}

fn matches_process(cmd: &str) -> bool {
    agent_harness(cmd) == Some(ID)
}

fn own_process(p: u32) -> bool {
    alive(p) && process_command(p).is_ok_and(|cmd| matches_process(&cmd))
}

struct Hub {
    pid: u32,
    port: u16,
    token: String,
    agent: ureq::Agent,
}

#[derive(Debug, PartialEq, Eq)]
enum RpcFailure {
    NotFound,
    Rejected,
    Uncertain,
}

impl Hub {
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
    ) -> std::result::Result<Value, RpcFailure> {
        let send = method == "SendAgentMessage";
        let timeout = if send {
            Duration::from_secs(10)
        } else {
            RPC_TIMEOUT
        };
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

    fn user_config(&self) -> Result<Value> {
        let response = self
            .request(
                LS,
                "JetboxSubscribeToState",
                "application/connect+json",
                RPC_TIMEOUT,
            )
            .send_bytes(b"\x00\x00\x00\x00\x02{}")
            .map_err(|_| "Antigravity state subscription failed")?;
        if response.status() != 200 {
            return Err("Antigravity state subscription failed".into());
        }
        let mut reader = response.into_reader();
        let mut header = [0; 5];
        reader
            .read_exact(&mut header)
            .map_err(|_| "Incomplete Antigravity state frame")?;
        let [flags, a, b, c, d] = header;
        let size = u32::from_be_bytes([a, b, c, d]) as usize;
        if flags != 0 || size > MAX_FRAME {
            return Err("Invalid Antigravity state frame".into());
        }
        let mut data = vec![0; size];
        reader
            .read_exact(&mut data)
            .map_err(|_| "Incomplete Antigravity state frame")?;
        let mut snapshot: Value =
            serde_json::from_slice(&data).map_err(|_| "Invalid Antigravity state JSON")?;
        if !snapshot["userConfig"].is_object() {
            return Err("Antigravity state is missing userConfig".into());
        }
        Ok(snapshot["userConfig"].take())
    }

    fn get(&self, sid: &str) -> std::result::Result<Value, RpcFailure> {
        let mut response = self.unary(
            CONVERSATIONS,
            "GetConversation",
            json!({"conversationId":sid}),
        )?;
        if let Some(conversation) = response.get_mut("conversation") {
            response = conversation.take();
        }
        if rpc_id(&response).map_or_else(
            || {
                !["metadata", "annotations", "state"]
                    .iter()
                    .any(|key| response[key].is_object())
            },
            |reported| reported != sid,
        ) {
            return Err(RpcFailure::Uncertain);
        }
        Ok(response)
    }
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

fn find_hub(req: &Value) -> Option<Hub> {
    let entries = fs::read_dir(root(req).join("antigravity/daemon")).ok()?;
    // The shared enumerator applies both same-user and launcher scope fences.
    let scoped = user_processes().ok()?;
    entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let path = entry.path();
            let name = path.file_name()?.to_str()?;
            if !name.starts_with("hub_")
                || !name.ends_with(".json")
                || !entry.file_type().ok()?.is_file()
            {
                return None;
            }
            let metadata = entry.metadata().ok()?;
            if metadata.len() > MAX_FRAME as u64 {
                return None;
            }
            let record = read_json(&path).ok()?;
            let pid = u32::try_from(record["pid"].as_u64()?).ok()?;
            let port = u16::try_from(record["httpPort"].as_u64()?)
                .ok()
                .filter(|&p| p != 0)?;
            let token = str_at(&record, "csrfToken")?.to_owned();
            if !token.bytes().all(|b| b == b' ' || b.is_ascii_graphic())
                || !scoped.contains(&pid)
                || !own_process(pid)
            {
                return None;
            }
            Some((metadata.modified().ok()?, path, pid, port, token))
        })
        .max_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)))
        .map(|(_, _, pid, port, token)| Hub {
            pid,
            port,
            token,
            agent: ureq::AgentBuilder::new()
                .max_idle_connections(0)
                .redirects(0)
                .try_proxy_from_env(false)
                .build(),
        })
}

fn antigravity_running(hub: Option<&Hub>) -> Result<bool> {
    Ok(hub.is_some_and(|h| own_process(h.pid)) || user_processes()?.into_iter().any(own_process))
}

fn language_server_running() -> Result<bool> {
    Ok(user_processes()?.into_iter().any(|p| {
        alive(p)
            && process_command(p).is_ok_and(|cmd| {
                matches_process(&cmd)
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
        && (mode.is_none()
            || !exists
            || fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o777 == 0o600))
    {
        "unchanged"
    } else {
        if !dry_run {
            atomic_write_with_mode(path, new.to_string().as_bytes(), mode)?;
        }
        if exists {
            "updated"
        } else {
            "created"
        }
    };
    Ok(action(path, status, "Antigravity integration settings"))
}

fn plugin_symlink(paths: [&Path; 3]) -> Result<Option<&Path>> {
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
    raw_str_at(entry, "command")
        .is_some_and(|cmd| cmd == command || cmd == "cito-mcp" || cmd.ends_with("/cito-mcp"))
}

fn inspect_setup(req: &Value, hub: Option<&Hub>) -> Result<Value> {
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
    let live_config = match hub {
        Some(hub) => Some(hub.user_config()?),
        None if language_server_running()? => {
            return Err(
                "Antigravity language server is running without a usable Hub record".into(),
            );
        }
        None => None,
    };
    let paths = [&manifest_path, &mcp_path, &config_path];
    if plugin_symlink([&dir, &manifest_path, &mcp_path])?.is_some() {
        return Ok(json!({"ok":true,"installed":true,"configured":false,"paths":paths}));
    }
    let manifest = read_json(&manifest_path)?;
    let mcp = read_json(&mcp_path)?;
    let config = match live_config {
        Some(config) => config,
        None => read_json(&config_path)?,
    };
    let configured = manifest["name"] == "cito"
        && owns_mcp_entry(&mcp["mcpServers"]["cito"], command)
        && config["plugins"]["cito"]["enabled"] != false
        && denied(&config).is_none()
        && grants(&config, "allow")
            .is_some_and(|allow| GRANTS.iter().all(|g| allow.iter().any(|v| v == g)));
    let installed = configured
        || root.join("antigravity").exists()
        || Path::new("/Applications/Antigravity.app").exists()
        || env_value(req, "PATH")
            .unwrap_or_default()
            .split(':')
            .filter(|p| !p.is_empty())
            .any(|p| {
                Path::new(p)
                    .join("agy")
                    .metadata()
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            });
    Ok(json!({"ok":true,"installed":installed,"configured":configured,"paths":paths}))
}

fn setup(req: &Value) -> Result<Value> {
    if req["op"] == "setup_inspect" {
        let hub = find_hub(req);
        return inspect_setup(req, hub.as_ref());
    }
    let config_dir = root(req).join("config");
    let dir = config_dir.join("plugins/cito");
    let manifest_path = dir.join("plugin.json");
    let mcp_path = dir.join("mcp_config.json");
    let config_path = config_dir.join("config.json");
    let mcp_command = state(req).join("bin/cito-mcp");
    let command = mcp_command
        .to_str()
        .ok_or("MCP command must be valid UTF-8")?;
    let remove = req["op"] == "setup_remove";
    let force = !remove && req["force"] == true;
    let dry_run = req["dry_run"] == true;
    if let Some(path) = plugin_symlink([&dir, &manifest_path, &mcp_path])? {
        return Ok(conflict(
            path,
            "Antigravity Cito plugin path is a symbolic link",
        ));
    }
    let manifest = read_json(&manifest_path)?;
    let mcp = read_json(&mcp_path)?;
    let entry = &mcp["mcpServers"]["cito"];
    let mcp_owned = owns_mcp_entry(entry, command);
    if !force && manifest_path.exists() && manifest["name"] != "cito" {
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
    let read_config = |hub: Option<&Hub>| {
        match hub {
        Some(hub) => hub.user_config(),
        None if language_server_running()? => Err("Antigravity language server is running without a usable Hub record; configuration was not written".into()),
        None => read_json(&config_path),
    }
    };
    let mut hub = find_hub(req);
    // Inspect before taking the offline lock: a conflict and a preview must not create files.
    let mut old = read_config(hub.as_ref())?;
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
    let _lock = if !dry_run && hub.is_none() {
        let lock = FileLock::acquire(&config_dir.join("config.json.lock"))?;
        hub = find_hub(req);
        old = read_config(hub.as_ref())?;
        next = match change(&old)? {
            Ok(next) => next,
            Err(conflict) => return Ok(conflict),
        };
        Some(lock)
    } else {
        None
    };
    let config_action = if let Some(hub) = &hub {
        if !dry_run && next != old {
            hub.unary(LS, "JetboxWriteState", json!({"userConfig":next}))
                .map_err(|_| {
                    "Antigravity state write failed; local configuration was not written"
                })?;
        }
        action(
            &config_path,
            if next == old { "unchanged" } else { "updated" },
            "Antigravity permission grants",
        )
    } else {
        publish_setup(&config_path, &old, &next, dry_run, Some(0o600))?
    };
    let mut actions = vec![config_action];
    if remove {
        // Ownership is established by either Cito's manifest or its registration,
        // but a foreign manifest or registration was fenced above.
        let owned = manifest["name"] == "cito" || mcp_owned;
        if owned && !dry_run {
            fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
        }
        actions.push(action(
            &dir,
            if owned { "removed" } else { "missing" },
            "Antigravity Cito plugin",
        ));
        remove_setup_runtime(req, ACTIVITY, None)?;
    } else {
        actions.push(publish_setup(
            &manifest_path,
            &manifest,
            &desired_manifest,
            dry_run,
            None,
        )?);
        actions.push(publish_setup(&mcp_path, &mcp, &desired_mcp, dry_run, None)?);
    }
    if let Some(hub) = hub.filter(|_| !dry_run) {
        hub.unary(LS, "RefreshMcpServers", json!({}))
            .map_err(|_| "Antigravity configuration committed, but MCP refresh failed")?;
    }
    Ok(json!({"ok":true,"actions":actions}))
}

const SUMMARY_QUERY: &str = "SELECT s.conversation_id, s.title, s.preview, s.step_count, \
    s.last_modified_time, s.workspace_uris, s.status, s.parent_conversation_id, \
    s.nesting_depth, s.killed, s.last_user_input_time, \
    (SELECT f.archived FROM conversations_fts f WHERE f.conversation_id = s.conversation_id \
    AND f.chunk_index = -1 LIMIT 1) AS archived FROM conversation_summaries s";

fn summaries(req: &Value, sid: Option<&str>) -> Result<Vec<Value>> {
    let path = root(req).join("antigravity/conversation_summaries.db");
    if !path.try_exists().map_err(|e| e.to_string())? {
        return Ok(vec![]);
    }
    let db = ReadOnlySqlite::open(&path, Duration::from_millis(500))?;
    match sid {
        Some(sid) => db.rows_params(
            &format!("{SUMMARY_QUERY} WHERE s.conversation_id = ?"),
            &[sid],
        ),
        None => db.rows(SUMMARY_QUERY),
    }
}

fn rpc_id(row: &Value) -> Option<&str> {
    raw_str_at(row, "conversationId")
        .or_else(|| raw_str_at(&row["metadata"], "conversationId"))
        .or_else(|| raw_str_at(row, "id"))
}

fn integer(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_str()?.parse().ok())
}

fn timestamp(raw: &Value) -> Option<u64> {
    if let Some(n) = raw.as_u64().or_else(|| raw.as_str()?.parse().ok()) {
        return if n < 100_000_000_000 {
            n.checked_mul(1000)
        } else {
            Some(n)
        };
    }
    if let Some(seconds) = raw.get("seconds").and_then(integer) {
        return u64::try_from(seconds).ok()?.checked_mul(1000)?.checked_add(
            raw["nanos"]
                .as_u64()
                .filter(|n| *n < 1_000_000_000)
                .unwrap_or(0)
                / 1_000_000,
        );
    }
    rfc3339_ms(raw.as_str()?)
}

fn rfc3339_ms(raw: &str) -> Option<u64> {
    let number = |start, end| raw.get(start..end)?.parse::<i64>().ok();
    let year = number(0, 4)?;
    let month = number(5, 7)?;
    let day = number(8, 10)?;
    let hour = number(11, 13)?;
    let minute = number(14, 16)?;
    let second = number(17, 19)?;
    let leap = |year| year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let months = [
        31,
        28 + i64::from(leap(year)),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let index = usize::try_from(month - 1).ok()?;
    if raw.get(4..5) != Some("-")
        || raw.get(7..8) != Some("-")
        || !matches!(raw.get(10..11), Some("T" | " "))
        || raw.get(13..14) != Some(":")
        || raw.get(16..17) != Some(":")
        || !(1..=*months.get(index)?).contains(&day)
        || !(0..24).contains(&hour)
        || !(0..60).contains(&minute)
        || !(0..60).contains(&second)
    {
        return None;
    }
    let mut rest = raw.get(19..)?;
    let mut frac = 0;
    if let Some(digits) = rest.strip_prefix('.') {
        let n = digits.bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 {
            return None;
        }
        let width = n.min(3);
        frac = digits[..width].parse::<i64>().ok()? * [100, 10, 1][width - 1];
        rest = &digits[n..];
    }
    let offset = match rest {
        "Z" | "" => 0,
        offset if offset.len() == 6 && offset.get(3..4) == Some(":") => {
            let sign = match offset.get(..1)? {
                "+" => 1,
                "-" => -1,
                _ => return None,
            };
            let h: i64 = offset.get(1..3)?.parse().ok()?;
            let m: i64 = offset.get(4..6)?.parse().ok()?;
            if !(0..24).contains(&h) || !(0..60).contains(&m) {
                return None;
            }
            sign * (h * 3600 + m * 60)
        }
        _ => return None,
    };
    let days_before_year = |y: i64| 365 * (y - 1) + (y - 1) / 4 - (y - 1) / 100 + (y - 1) / 400;
    let days =
        days_before_year(year) - days_before_year(1970) + months[..index].iter().sum::<i64>() + day
            - 1;
    u64::try_from((days * 86400 + hour * 3600 + minute * 60 + second - offset) * 1000 + frac).ok()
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
        [
            &self.rpc["updateTime"],
            &self.rpc["metadata"]["updateTime"],
            &self.db["last_modified_time"],
        ]
        .into_iter()
        .filter_map(timestamp)
        .max()
        .unwrap_or(0)
    }

    fn user_ms(&self) -> u64 {
        timestamp(&self.db["last_user_input_time"]).unwrap_or(0)
    }

    fn cwd(&self, req: &Value) -> PathBuf {
        let workspace = self.db["workspace_uris"]
            .as_str()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
        workspace
            .as_ref()
            .and_then(Value::as_array)
            .or_else(|| self.rpc["metadata"]["workspaceUris"].as_array())
            .or_else(|| self.rpc["workspaceUris"].as_array())
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter_map(|s| url::Url::parse(s).ok())
            .find_map(|uri| uri.to_file_path().ok())
            .unwrap_or_else(|| config_home(req, "HOME", "~"))
    }

    fn caller(&self, req: &Value, sid: &str) -> Value {
        let cwd = self.cwd(req);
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
struct Lookup {
    conversation: Conversation,
    not_found: bool,
    transient: bool,
}

impl Lookup {
    fn closed(&self) -> bool {
        self.not_found || self.conversation.closed()
    }
}

fn lookup(req: &Value, hub: Option<&Hub>, sid: &str) -> Lookup {
    let mut result = Lookup::default();
    match summaries(req, Some(sid)) {
        Ok(mut rows) => result.conversation.db = rows.pop().unwrap_or_default(),
        Err(_) => result.transient = true,
    }
    if !result.conversation.closed() {
        match hub {
            Some(hub) => match hub.get(sid) {
                Ok(row) if own_process(hub.pid) => result.conversation.rpc = row,
                Err(RpcFailure::NotFound)
                    if own_process(hub.pid)
                        && find_hub(req).is_some_and(|current| {
                            (current.pid, current.port, &current.token)
                                == (hub.pid, hub.port, &hub.token)
                        }) =>
                {
                    result.not_found = true;
                }
                _ => result.transient = true,
            },
            None if !result.conversation.eligible()
                && language_server_running().unwrap_or(true) =>
            {
                result.transient = true;
            }
            None => {}
        }
    }
    result
}

fn discover(
    req: &Value,
    hub: Option<&Hub>,
    require_complete: bool,
) -> Result<BTreeMap<String, Conversation>> {
    let mut entries = BTreeMap::<String, Conversation>::new();
    if require_complete && hub.is_none() && language_server_running()? {
        return Err("Antigravity conversation listing is unavailable".into());
    }
    if !antigravity_running(hub)? {
        return Ok(entries);
    }
    let rpc = hub.map(|hub| {
        hub.unary(
            CONVERSATIONS,
            "ListConversations",
            json!({"pageSize":100,"includeArchived":false}),
        )
    });
    let db = summaries(req, None);
    match db {
        Ok(rows) => {
            for row in rows {
                if let Some(sid) =
                    raw_str_at(&row, "conversation_id").and_then(|s| validate_session(s).ok())
                {
                    entries.entry(sid).or_default().db = row;
                }
            }
        }
        Err(e) if require_complete || !matches!(rpc, Some(Ok(_))) => return Err(e),
        Err(_) => {}
    }
    match rpc {
        Some(Ok(mut response)) => {
            if require_complete && str_at(&response, "nextPageToken").is_some() {
                return Err("Antigravity conversation listing is incomplete".into());
            }
            match response.get_mut("conversations").map(Value::take) {
                Some(Value::Array(rows)) => {
                    for row in rows {
                        if let Some(sid) = rpc_id(&row).and_then(|s| validate_session(s).ok()) {
                            entries.entry(sid).or_default().rpc = row;
                        }
                    }
                }
                _ if require_complete => {
                    return Err("Antigravity conversation listing is invalid".into())
                }
                _ => {}
            }
        }
        Some(Err(_)) if require_complete => {
            return Err("Antigravity conversation listing is unavailable".into())
        }
        _ => {}
    }
    entries.retain(|_, c| c.eligible());
    Ok(entries)
}

fn ledger_path(req: &Value, sid: &str) -> PathBuf {
    state(req)
        .join(ACTIVITY)
        .join(format!("{:x}.json", Sha256::digest(sid.as_bytes())))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Receipt {
    InFlight,
    Confirmed,
}

#[derive(Clone, Copy, Default)]
struct Fence {
    at: u64,
    user: u64,
    pending: bool,
}

#[derive(Clone, Default)]
struct Ledger {
    revision: u64,
    last_user: u64,
    fence: Option<Fence>,
    batches: VecDeque<(String, Receipt)>,
}

impl Ledger {
    fn read(path: &Path) -> Result<Self> {
        let Some(raw) = read_optional(path)? else {
            return Ok(Self::default());
        };
        let corrupt = "Invalid Antigravity wake ledger";
        let value: Value = serde_json::from_str(&raw).map_err(|_| corrupt)?;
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
        let order = value["batch_order"].as_array().ok_or(corrupt)?;
        let map = value["batches"].as_object().ok_or(corrupt)?;
        if order.len() != map.len() || order.len() > 128 {
            return Err(corrupt.into());
        }
        let mut batches = VecDeque::new();
        for batch in order {
            let id = batch.as_str().ok_or(corrupt)?;
            if batches.iter().any(|(previous, _)| previous == id) {
                return Err(corrupt.into());
            }
            let receipt = match map.get(id).and_then(Value::as_str) {
                Some("in_flight") => Receipt::InFlight,
                Some("confirmed") => Receipt::Confirmed,
                _ => return Err(corrupt.into()),
            };
            batches.push_back((id.to_owned(), receipt));
        }
        Ok(Self {
            revision,
            last_user,
            fence,
            batches,
        })
    }

    fn write(&self, path: &Path) -> Result<()> {
        let batches = self
            .batches
            .iter()
            .map(|(id, receipt)| {
                (
                    id.clone(),
                    json!(match receipt {
                        Receipt::InFlight => "in_flight",
                        Receipt::Confirmed => "confirmed",
                    }),
                )
            })
            .collect::<Map<_, _>>();
        let order = self.batches.iter().map(|(id, _)| id).collect::<Vec<_>>();
        atomic_write(path, json!({"revision":self.revision,"last_user_ms":self.last_user,"batches":batches,"batch_order":order,
            "fence":self.fence.map(|f| json!({"at_ms":f.at,"pre_wake_user_ms":f.user,"pending":f.pending}))}).to_string().as_bytes())
    }

    fn record(&mut self, batch: &str) {
        self.batches
            .push_back((batch.to_owned(), Receipt::InFlight));
        if self.batches.len() > 128 {
            self.batches.pop_front();
        }
    }

    fn restore_after_rejection(mut self, path: &Path) -> Result<()> {
        let latest = Self::read(path)?;
        self.revision = self.revision.max(latest.revision);
        self.last_user = self.last_user.max(latest.last_user);
        self.write(path)
    }

    fn activity(&mut self, at: u64, user: u64, wake_idle: bool) -> (&'static str, bool) {
        let changed = at > self.revision || user > self.last_user;
        self.revision = self.revision.max(at);
        self.last_user = self.last_user.max(user);
        if !wake_idle {
            return ("cito_effect", changed);
        }
        let Some(fence) = &mut self.fence else {
            return (if user > 0 { "user_turn" } else { "unknown" }, changed);
        };
        if user > fence.user {
            self.fence = None;
            return ("user_turn", true); // Persist removal even without a new revision.
        }
        if fence.user > 0 {
            // Agent output can arrive after the wake acknowledgement and readback.
            return ("cito_effect", changed);
        }
        if fence.pending {
            // Without a user clock, fence the first visible revision of an interrupted wake.
            fence.at = fence.at.max(self.revision);
            fence.pending = false;
            return ("cito_effect", true);
        }
        if at > fence.at {
            self.fence = None;
            return ("user_turn", true);
        }
        ("cito_effect", changed)
    }
}

fn activity(req: &Value, sid: &str, c: &Conversation) -> Result<Value> {
    let at = c.at_ms();
    if at == 0 {
        return Ok(Value::Null);
    }
    let path = ledger_path(req, sid);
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
    Ok(id)
}

fn resolve(req: &Value) -> Result<Value> {
    let claims = (|| -> Result<_> { Ok((metadata_id(req)?, caller_supplied_pid(req)?)) })();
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
    if transport
        .and_then(|p| process_command(p).ok())
        .is_some_and(|cmd| is_agent_harness(&cmd) && !matches_process(&cmd))
    {
        return binding("Transport belongs to another harness");
    }
    let (sid, row) = if let Some(sid) = explicit {
        let hub = find_hub(req);
        let lookup = lookup(req, hub.as_ref(), &sid);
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
            if !lookup.conversation.eligible() || !antigravity_running(hub.as_ref())? {
                return Ok(error(
                    "SESSION_NOT_OPEN",
                    "Antigravity conversation is not open",
                ));
            }
        }
        (sid, lookup.conversation)
    } else {
        if !req["cli_cmd"].is_string()
            || !transport.is_some_and(|p| {
                own_process(p) && user_processes().is_ok_and(|pids| pids.contains(&p))
            })
        {
            return binding("Antigravity conversation metadata is required");
        }
        let Some(cwd) = raw_str_at(req, "cwd").and_then(|cwd| fs::canonicalize(cwd).ok()) else {
            return binding("Antigravity CLI workspace is unavailable");
        };
        let hub = find_hub(req);
        let Ok(rows) = discover(req, hub.as_ref(), true) else {
            return binding("Antigravity conversation listing is unavailable");
        };
        let mut matching = rows
            .into_iter()
            .filter(|(_, row)| fs::canonicalize(row.cwd(req)).is_ok_and(|dir| dir == cwd));
        match (matching.next(), matching.next()) {
            (Some(found), None) => {
                let current = lookup(req, hub.as_ref(), &found.0);
                if current.closed() || current.transient || !current.conversation.eligible() {
                    return binding("Antigravity workspace has no unique open conversation");
                }
                found
            }
            _ => return binding("Antigravity workspace has no unique open conversation"),
        }
    };
    let caller = row.caller(req, &sid);
    if let Err(e) = verify(&caller, req, None) {
        return Ok(error("INVALID_INPUT", e));
    }
    Ok(json!({"ok":true,"caller":caller}))
}

fn probe(req: &Value) -> Result<Value> {
    let sid = session_id(req)?;
    let hub = find_hub(req);
    let status = |status, reason| {
        Ok(json!({"ok":true,"status":status,"current_session_id":sid,"reason":reason}))
    };
    match inspect_setup(req, hub.as_ref()) {
        Ok(value) if value["configured"] == true => {}
        Ok(_) => return status("closed_definitive", "Integration is disconnected"),
        Err(reason) if antigravity_running(hub.as_ref())? => {
            return status("transient_error", &reason);
        }
        Err(_) if hub.is_some() => {
            return status("closed_definitive", "Antigravity is no longer running");
        }
        Err(reason) => return Err(reason),
    }
    if !antigravity_running(hub.as_ref())? {
        return status("closed_definitive", "Antigravity is no longer running");
    }
    let current = lookup(req, hub.as_ref(), &sid);
    if current.closed() {
        status("closed_definitive", "Antigravity conversation is closed")
    } else if !antigravity_running(hub.as_ref())? {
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
        json!({"ok":true,"outcome":"delivered","queue_written":true,"queue_confirmed":true})
    } else {
        json!({"ok":true,"outcome":"delivered_unconfirmed","queue_written":true,"queue_confirmed":false,"insertion_unknown":true})
    }
}

fn wake(req: &Value) -> Result<Value> {
    let sid = session_id(req)?;
    let path = ledger_path(req, &sid);
    let _wake = FileLock::acquire(&path.with_extension("wake.lock"))?;
    if req["queue_written"] == true && req["queue_confirmed"] == true {
        return Ok(delivered(true));
    }
    let batch = raw_str_at(req, "batch_id")
        .filter(|s| !s.trim().is_empty())
        .ok_or("Batch ID is required")?;
    let pending = Ledger::read(&path)?;
    if let Some((_, receipt)) = pending.batches.iter().find(|(id, _)| id == batch) {
        return Ok(delivered(*receipt == Receipt::Confirmed));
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
    let Some(hub) = find_hub(req) else {
        return unavailable("Antigravity Hub is not running");
    };
    let current = lookup(req, Some(&hub), &sid);
    if current.closed()
        || current.transient
        || !current.conversation.eligible()
        || !own_process(hub.pid)
    {
        return unavailable("Antigravity conversation is not open or its state is unavailable");
    }
    let cursor = path.with_extension("lock");
    let before = {
        let _cursor = FileLock::acquire(&cursor)?;
        let before = Ledger::read(&path)?;
        let mut ledger = before.clone();
        ledger.revision = ledger.revision.max(current.conversation.at_ms());
        let user = current
            .conversation
            .user_ms()
            .max(ledger.last_user)
            .max(ledger.fence.map_or(0, |f| f.user));
        ledger.last_user = user;
        ledger.fence = Some(Fence {
            at: ledger.revision.max(ledger.fence.map_or(0, |f| f.at)),
            user,
            pending: true,
        });
        ledger.record(batch);
        ledger.write(&path)?;
        before
    };
    match hub.unary(
        LS,
        "SendAgentMessage",
        json!({"recipient":sid,"content":text,"displayTitle":"Cito Wake"}),
    ) {
        Ok(_) => {
            let accepted_at = now_ms();
            let rpc = hub.get(&sid).unwrap_or_default();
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
                    fence.at = fence.at.max(at).max(ledger.revision);
                    fence.pending = false;
                }
                if let Some((_, receipt)) = ledger.batches.back_mut() {
                    *receipt = Receipt::Confirmed;
                }
                ledger.write(&path)
            };
            // A failed checkpoint cannot revoke the accepted POST. Its durable
            // in-flight record still prevents replay.
            Ok(delivered(settle().is_ok()))
        }
        Err(RpcFailure::Uncertain) => Ok(delivered(false)),
        Err(RpcFailure::Rejected | RpcFailure::NotFound) => {
            let _cursor = FileLock::acquire(&cursor)?;
            before.restore_after_rejection(&path)?;
            unavailable("Antigravity rejected the wake before delivery")
        }
    }
}

fn handle(req: &Value) -> Result<Value> {
    match str_at(req, "op").unwrap_or_default() {
        "setup_inspect" | "setup_apply" | "setup_remove" => setup(req),
        "resolve_caller" | "verify" => resolve(req),
        "probe" => probe(req),
        "wake" => wake(req),
        "update_badge" => Ok(json!({"ok":true})),
        "discover_sessions" => {
            let hub = find_hub(req);
            let rows = discover(req, hub.as_ref(), false)?;
            let mut sessions = rows
                .iter()
                .map(|(sid, row)| {
                    let mut caller = row.caller(req, sid);
                    caller["activity"] = activity(req, sid, row).unwrap_or(Value::Null);
                    caller
                })
                .collect::<Vec<_>>();
            sessions.sort_by_key(|session| std::cmp::Reverse(session["updated_at_ms"].as_u64()));
            Ok(json!({"ok":true,"sessions":sessions}))
        }
        "activity" => {
            let sid = session_id(req)?;
            let hub = find_hub(req);
            let event = if antigravity_running(hub.as_ref())? {
                let current = lookup(req, hub.as_ref(), &sid);
                if !current.closed() && current.conversation.eligible() {
                    activity(req, &sid, &current.conversation)?
                } else {
                    Value::Null
                }
            } else {
                Value::Null
            };
            Ok(json!({"ok":true,"activity":event}))
        }
        _ => Ok(error(
            "INVALID_INPUT",
            "Unknown Antigravity plugin operation",
        )),
    }
}

pub fn main() {
    one_shot(handle);
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn provider_metadata_requires_exact_valid_nonconflicting_ids() {
        for envelope in ["meta", "_meta"] {
            let req = json!({envelope:{META_ID:"hello-01","expected_harness":ID,"expected_session_id":"hello-01"},"env":{"ANTIGRAVITY_CONVERSATION_ID":"ignore"}});
            assert_eq!(metadata_id(&req).unwrap().as_deref(), Some("hello-01"));
            let mut bad = req.clone();
            bad[envelope]["expected_session_id"] = json!("other");
            assert!(metadata_id(&bad).is_err());
            bad[envelope][META_ID] = json!("../invalid");
            assert!(metadata_id(&bad).is_err());
        }
        assert_eq!(
            metadata_id(&json!({"env":{"ANTIGRAVITY_CONVERSATION_ID":"ignore"}})).unwrap(),
            None
        );
    }

    #[test]
    fn timestamps_compare_across_protobuf_sqlite_and_rfc3339() {
        let base = 1_704_067_200_000u64;
        for (value, expected) in [
            (json!("2024-01-01T05:30:00.123456+05:30"), base + 123),
            (json!("2023-12-31 21:00:00.123-03:00"), base + 123),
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
            assert_eq!(rfc3339_ms(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn wake_ledger_prunes_by_insertion_order_and_round_trips_receipts() {
        let scratch = Scratch::new();
        let path = scratch.0.join("ledger.json");
        let mut ledger = Ledger::default();
        ledger.record("oldest-z");
        for i in 0..128 {
            ledger.record(&format!("batch-{i}"));
        }
        ledger.batches[0].1 = Receipt::Confirmed;
        ledger.write(&path).unwrap();
        let ledger = Ledger::read(&path).unwrap();
        assert_eq!(ledger.batches.len(), 128);
        assert!(ledger.batches.iter().all(|(id, _)| id != "oldest-z"));
        assert!(matches!(&ledger.batches[0], (id,Receipt::Confirmed) if id == "batch-0"));
        assert!(matches!(ledger.batches.back(), Some((id,Receipt::InFlight)) if id == "batch-127"));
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
    fn activity_persists_a_new_user_clock_without_a_new_revision() {
        let scratch = Scratch::new();
        let req = json!({"state_dir":scratch.0});
        let sid = "session";
        let at = 1_704_067_200_010u64;
        let observed = |user| Conversation {
            db: json!({"last_modified_time":at,"last_user_input_time":user}),
            ..Conversation::default()
        };
        let path = ledger_path(&req, sid);
        assert_eq!(
            activity(&req, sid, &observed(at - 2)).unwrap()["revision"],
            at
        );
        assert_eq!(
            activity(&req, sid, &observed(at - 1)).unwrap()["revision"],
            at
        );
        assert_eq!(
            activity(&req, sid, &observed(at - 2)).unwrap()["revision"],
            at
        );
        assert_eq!(read_json(&path).unwrap()["last_user_ms"], at - 1);
        assert_eq!(Ledger::read(&path).unwrap().last_user, at - 1);
    }

    #[test]
    fn rejected_wake_restores_receipts_and_fence_but_preserves_observed_clocks() {
        let scratch = Scratch::new();
        let path = scratch.0.join("ledger.json");
        let mut before = Ledger::default();
        before.activity(120, 100, true);
        before.record("previous");
        let mut in_flight = before.clone();
        in_flight.record("rejected");
        in_flight.fence = Some(Fence {
            at: 120,
            user: 100,
            pending: true,
        });
        assert_eq!(in_flight.activity(130, 110, false), ("cito_effect", true));
        in_flight.write(&path).unwrap();
        before.restore_after_rejection(&path).unwrap();
        let restored = Ledger::read(&path).unwrap();
        assert_eq!((restored.revision, restored.last_user), (130, 110));
        assert!(restored.fence.is_none());
        assert_eq!(restored.batches.len(), 1);
        assert_eq!(restored.batches[0].0, "previous");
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
        let path = ledger_path(&req, sid);
        let locked = FileLock::acquire(&path.with_extension("wake.lock")).unwrap();
        let ledger = Ledger {
            revision: t,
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
        assert_eq!(
            activity(&req, sid, &observed(t + 9, t + 1)).unwrap()["kind"],
            "user_turn"
        );
        let stale = activity(&req, sid, &observed(t + 8, 0)).unwrap();
        assert_eq!(stale["kind"], "unknown", "The user turn cleared the fence");
        assert_eq!(stale["revision"], t + 11);
    }

    #[test]
    fn clockless_interrupted_wake_fences_first_visible_revision_only() {
        let mut ledger = Ledger {
            revision: 100,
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
