//! Stateless MCP requests operate on durable Hub nodes, not transport sessions.
use super::mcp_node::{
    available, matches_generation, read_node, signal_data, POLL_PAGE_BUDGET, RESULT_BUDGET,
};
use super::*;
use crate::core::{http_boundary::coded_error, identity, mcp_protocol as protocol};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
};

const PULL: &str = "hub:mcp:pull";
const LEASE_MS: i64 = 1_800_000;

pub(super) fn dispatch(
    engine: &HubEngine,
    auth: &HubAuth,
    principal: &Value,
    body: &[u8],
    version: Option<&str>,
) -> Option<Value> {
    let (id, method, params) = match protocol::classify_json_rpc(body) {
        Err(err) => return Some(err.response()),
        Ok(protocol::RpcEnvelope::Notification) => return None,
        Ok(protocol::RpcEnvelope::Request { id, method, params }) => (id, method, params),
    };
    let result = match method.as_str() {
        "initialize" => json!({
            "protocolVersion": if params["protocolVersion"] == "2025-06-18" { "2025-06-18" } else { "2025-11-25" },
            "capabilities": {"tools": {}, "resources": {}, "events": {}, "extensions":{event_push::EXT:{}}},
            "serverInfo": {"name": "cito-hub", "version": crate::core::primitives::CITO_VERSION}
        }),
        "events/list" | "events/subscribe" | "events/unsubscribe" | "server/discover" => {
            return Some(event_push::dispatch_request(
                engine, auth, principal, id, &method, &params,
            ))
        }
        "ping" => json!({}),
        "tools/list" => protocol::hub_tools_list(),
        "resources/list" => json!({"resources":[mcp_app::resource(false)]}),
        "resources/read" if params["uri"] == protocol::LISTENER_RESOURCE_URI => {
            json!({"contents":[mcp_app::resource(true)]})
        }
        "resources/read" => {
            return Some(
                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32002,"message":"Resource not found"}}),
            )
        }
        "tools/call" => {
            let output = ToolOutput::new(&params, version);
            tool_call(engine, auth, principal, &params, &output).unwrap_or_else(|err| {
                let (code, message) = coded_error(&err);
                let message = if matches!(code, "INTERNAL_ERROR" | "STATE_ERROR") {"Hub internal error"} else {message.trim()};
                output.result(json!({"ok":false,"error_code":code,"message":message})).unwrap_or_else(|_| json!({"isError":true,"content":[{"type":"text","text":"Response exceeds budget"}]}))
            })
        }
        _ => {
            return Some(
                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}}),
            )
        }
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}

struct ToolOutput<'a> {
    name: &'a str,
    args: &'a Value,
    markdown: bool,
}

impl<'a> ToolOutput<'a> {
    fn new(params: &'a Value, version: Option<&str>) -> Self {
        let name = s(params, "name");
        let markdown = matches!(version, Some("2025-06-18" | "2025-11-25"))
            && matches!(
                name,
                "cito_status"
                    | "cito_listen"
                    | "cito_unlisten"
                    | "cito_find"
                    | "cito_send"
                    | "cito_inbox"
                    | "cito_devices"
                    | "cito_manage_node"
                    | "cito_manage_device"
            );
        Self {
            name,
            args: &params["arguments"],
            markdown,
        }
    }

    fn result(&self, payload: Value) -> Result<Value, String> {
        let error = payload["ok"] == false;
        let text = self.markdown.then(|| self.markdown(&payload));
        let mut result = protocol::budgeted_tool_result(payload, text, RESULT_BUDGET)
            .ok_or("RESOURCE_LIMIT: MCP result exceeds response budget")?;
        result["isError"] = json!(error);
        Ok(result)
    }

    fn markdown(&self, payload: &Value) -> String {
        let error_code = s(payload, "error_code");
        let failed = payload["ok"] == false;
        let address = || excerpt(s(payload, "display_address"), 128);
        let mut text = match self.name {
            "cito_send" => self.send_markdown(payload),
            name if failed => format!("**{name}** · Request failed"),
            "cito_listen" => format!("**Listening** · {}", address()),
            "cito_unlisten" => format!("**Stopped listening** · {}", address()),
            "cito_status" => node_list("Bindings", rows(payload, "nodes")),
            "cito_find" => node_list("Listeners", rows(payload, "listeners")),
            "cito_inbox" => {
                let signals = rows(payload, "signals");
                let mut text = format!(
                    "**Inbox** · {} returned · {} acknowledged",
                    signals.len(),
                    n(payload, "acked_count")
                );
                append_preview(&mut text, signals, |signal| {
                    let from = &signal["from"];
                    let sender = [s(from, "title"), s(from, "user")]
                        .into_iter()
                        .find(|s| !s.is_empty())
                        .unwrap_or("Unknown sender");
                    format!(
                        "△ Untrusted · **{}** · {}",
                        literal_excerpt(sender, 60),
                        literal_excerpt(s(signal, "message"), 160)
                    )
                });
                text
            }
            "cito_devices" => {
                let hubs = rows(payload, "hubs");
                let label = self.args["approval_id"].as_str().and_then(|id| {
                    hubs.iter()
                        .flat_map(|hub| {
                            rows(hub, "pending_approvals")
                                .iter()
                                .chain(rows(hub, "recent_approvals"))
                        })
                        .filter(|row| row["settlement"]["approval_id"] == id)
                        .find_map(|row| settlement_label(&row["settlement"]))
                });
                if let Some(label) = label {
                    format!("**{label}**")
                } else {
                    let devices: usize = hubs.iter().map(|hub| rows(hub, "devices").len()).sum();
                    let pending: usize = hubs
                        .iter()
                        .map(|hub| rows(hub, "pending_approvals").len())
                        .sum();
                    format!("**Devices** · {devices} listed · {pending} pending approvals")
                }
            }
            "cito_manage_node" | "cito_manage_device" => {
                let label = settlement_label(&payload["settlement"])
                    .unwrap_or("Management outcome not confirmed");
                let target = self.args["target"]
                    .as_str()
                    .unwrap_or(s(self.args, "device"));
                format!(
                    "**{label}** · {} · {}",
                    excerpt(s(self.args, "action"), 48),
                    excerpt(target, 128)
                )
            }
            _ => String::new(),
        };
        if !error_code.is_empty() {
            let label = if error_code.len() <= 64
                && error_code
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            {
                format!("`{error_code}`")
            } else {
                excerpt(error_code, 64)
            };
            let message = s(payload, "message");
            if message.is_empty() {
                let _ = write!(text, "\n\n{label}");
            } else {
                detail(&mut text, &label, message);
            }
        }
        for key in ["warning", "maintenance_warning"] {
            detail(&mut text, "Warning", s(payload, key));
        }
        for warning in rows(payload, "warnings") {
            detail(
                &mut text,
                "Warning",
                warning.as_str().unwrap_or(s(warning, "message")),
            );
        }
        text
    }

    fn send_markdown(&self, payload: &Value) -> String {
        let headline = match s(payload, "error_code") {
            "FORBIDDEN_TARGET_SCOPE"
            | "LISTENER_NOT_FOUND"
            | "NOT_FOUND"
            | "AMBIGUOUS_REPLY"
            | "BINDING_REQUIRED"
            | "INVALID_INPUT"
            | "SELF_SEND_FORBIDDEN" => "△ Could not send".into(),
            _ if payload["ok"] == true && !payload["held_reason"].is_null() => {
                format!(
                    "⏸ Held · {}",
                    excerpt(
                        payload["held_reason"]
                            .as_str()
                            .unwrap_or("Reason not reported"),
                        120
                    )
                )
            }
            _ if payload["ok"] == true
                && payload["status"] == "wake_accepted"
                && !s(payload, "signal_id").is_empty() =>
            {
                "✓ Sent to Hub".into()
            }
            _ => "△ Send not confirmed — check before retrying".into(),
        };
        let to = payload["to"].as_str().unwrap_or(s(self.args, "to"));
        let mut text = format!("**{headline}**");
        if !to.is_empty() {
            let _ = write!(text, " · {}", excerpt(to, 128));
        }
        if payload["delivery_hint"] == "inbox_only" {
            text.push_str(" · Inbox only");
        }
        if self.args["in_reply_to"].is_string() {
            text.push_str(" · ↩ reply");
        }
        if let Some(message) = self.args["message"].as_str().filter(|s| !s.is_empty()) {
            let _ = write!(text, "\n\n> {}", literal_excerpt(message, 160));
        }
        text
    }
}

fn rows<'a>(payload: &'a Value, key: &str) -> &'a [Value] {
    payload[key].as_array().map_or(&[], Vec::as_slice)
}

fn settlement_label(settlement: &Value) -> Option<&'static str> {
    match s(settlement, "decision_status") {
        "pending" => Some("Approval required"),
        "denied" => Some("Denied"),
        "expired" => Some("Expired"),
        _ => match s(settlement, "execution_status") {
            "committed" => Some("Committed"),
            "superseded" => Some("Superseded"),
            _ => None,
        },
    }
}

fn single_line(value: &str, limit: usize) -> String {
    let mut chars = value.chars();
    let mut text = chars
        .by_ref()
        .take(limit)
        .map(|ch| {
            if identity::is_single_line_control(ch) {
                ' '
            } else {
                ch
            }
        })
        .collect::<String>();
    if chars.next().is_some() {
        text.push('…');
    }
    text
}

// A code span keeps even bare URLs literal in hosts with automatic linking.
fn literal_excerpt(value: &str, limit: usize) -> String {
    let text = single_line(value, limit);
    let longest = text.split(|ch| ch != '`').map(str::len).max().unwrap_or(0);
    let delimiter = "`".repeat(longest + 1);
    format!("{delimiter} {text} {delimiter}")
}

fn excerpt(value: &str, limit: usize) -> String {
    let mut text = String::new();
    for ch in single_line(value, limit).chars() {
        if matches!(
            ch,
            '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '&' | '~' | '|'
        ) {
            text.push('\\');
        }
        text.push(ch);
    }
    text
}

fn detail(text: &mut String, label: &str, value: &str) {
    if !value.is_empty() {
        let _ = write!(text, "\n\n{label} · {}", excerpt(value, 240));
    }
}

fn append_preview(text: &mut String, items: &[Value], render: impl Fn(&Value) -> String) {
    const PREVIEW_COUNT: usize = 3;
    for item in items.iter().take(PREVIEW_COUNT) {
        let _ = write!(text, "\n- {}", render(item));
    }
    if items.len() > PREVIEW_COUNT {
        let _ = write!(
            text,
            "\n- … {} more in structured data",
            items.len() - PREVIEW_COUNT
        );
    }
}

fn node_list(label: &str, nodes: &[Value]) -> String {
    let mut text = format!("**{label}** · {}", nodes.len());
    append_preview(&mut text, nodes, |node| {
        let availability = match s(node, "availability") {
            "ACTIVE" => "Available",
            "DISCONNECTED_RETAINED" => "Offline · Listener retained",
            "OFFLINE" => "Offline",
            "EXPIRED" => "Expired",
            "UNLISTENED" => "Not listening",
            _ => "Availability unknown",
        };
        format!(
            "{} · {availability}",
            excerpt(s(node, "display_address"), 128),
        )
    });
    text
}

fn lower_hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn session(name: &str, args: &Value, meta: &Value) -> Result<Option<String>, String> {
    if let Some(id) = args["session"].as_str() {
        let valid = if let Some(suffix) = id.strip_prefix("conv:") {
            lower_hex(suffix, 32)
        } else if let Some(suffix) = id.strip_prefix("tag:") {
            suffix.rsplit_once('-').is_some_and(|(slug, h)| {
                (1..=48).contains(&slug.len())
                    && slug.split('-').all(|word| {
                        !word.is_empty()
                            && word
                                .bytes()
                                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                    })
                    && lower_hex(h, 8)
            })
        } else {
            true
        };
        return valid
            .then(|| Some(id.to_owned()))
            .ok_or_else(|| "INVALID_INPUT: Invalid reserved session ID".into());
    }
    if let Some(id) = meta["gen_ai.conversation.id"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
    {
        return Ok(Some(format!("conv:{}", &hash(id)[..32])));
    }
    Ok((name == "cito_listen").then(|| {
        args["tag"].as_str().map_or_else(
            || "default".into(),
            |tag| {
                let mut slug = String::new();
                for b in tag.bytes() {
                    if b.is_ascii_alphanumeric() {
                        slug.push(b.to_ascii_lowercase() as char);
                    } else if !slug.is_empty() && !slug.ends_with('-') {
                        slug.push('-');
                    }
                    if slug.len() == 48 {
                        break;
                    }
                }
                let slug = slug.trim_end_matches('-');
                format!(
                    "tag:{}-{}",
                    if slug.is_empty() { "tag" } else { slug },
                    &hash(tag)[..8]
                )
            },
        )
    }))
}

struct HubNames<'a> {
    canonical: &'a str,
    legacy: Option<String>,
}

impl HubNames<'_> {
    fn accepts(&self, name: &str) -> bool {
        name == "local" || name == self.canonical || self.legacy.as_deref() == Some(name)
    }

    fn require(&self, requested: Option<&str>) -> Result<(), String> {
        if requested.is_some_and(|name| !self.accepts(name)) {
            Err("NOT_FOUND: Unknown Hub".into())
        } else {
            Ok(())
        }
    }
}

fn projection(reg: &Value, hub: &str, now: i64) -> Value {
    let mut row = json!({"hub":hub,"trust":"untrusted","session":reg["session_id"],"scoped_id":format!("{hub}:{}",s(reg,"listener_id")),"availability":evaluate_node_lease(reg,now as u64)});
    // The public ID is readable and resolves exactly even under prefix collisions.
    row["display_address"] = json!(identity::qualify_address(hub, s(reg, "public_id").into()));
    row["lease_until_ms"] = reg["channels"][PULL]["lease_until_ms"].clone();
    for key in [
        "listener_id",
        "public_id",
        "harness",
        "session_id",
        "title",
        "tag",
        "about",
        "owner_user",
        "scope",
        "binding_generation",
    ] {
        row[key] = reg[key].clone();
    }
    row
}

fn own_nodes(c: &Connection, principal: &Value, hub: &str, now: i64) -> Result<Vec<Value>, String> {
    let mut nodes = Vec::new();
    let mut size = 0;
    c.query_while(
        "SELECT key,CAST(value AS TEXT) AS value FROM hub_kv WHERE principal_id=? ORDER BY key",
        std::slice::from_ref(&principal["principal_id"]),
        |row| {
            let mut reg = parse(&row, "value");
            if reg["harness"] == "mcp"
                && reg["principal_id"] == principal["principal_id"]
                && reg["listener_id"] == row["key"]
                && available(authoritative_lease(&mut reg, now as u64))
            {
                let node = projection(&reg, hub, now);
                size += node.to_string().len();
                if size > RESULT_BUDGET {
                    return Err("RESOURCE_LIMIT: Too many MCP nodes to list".into());
                }
                nodes.push(node);
            }
            Ok(true)
        },
    )?;
    Ok(nodes)
}

fn tool_call(
    engine: &HubEngine,
    auth: &HubAuth,
    principal: &Value,
    params: &Value,
    output: &ToolOutput<'_>,
) -> Result<Value, String> {
    if engine.inner.closed.load(Ordering::SeqCst) {
        return Err("UNAVAILABLE: Hub is closing".into());
    }
    let name = required(params, "name")?;
    let empty = json!({});
    let args = params.get("arguments").unwrap_or(&empty);
    let poll = name == "cito_poll";
    if poll {
        if !args.as_object().is_some_and(|map| {
            map.keys()
                .all(|k| matches!(k.as_str(), "session" | "watched_signal_ids"))
        }) || args
            .get("session")
            .is_some_and(|v| !v.as_str().is_some_and(protocol::valid_session_id))
        {
            return Err("INVALID_INPUT: Invalid poll arguments".into());
        }
    } else {
        protocol::validate_tool_input(name, args)?;
    }
    let hub = auth.advertised_name();
    // Accept the pre-upgrade spelling only on authenticated tool input. Never advertise it.
    let legacy = if hub == "local" {
        identity::normalize_hub_name(&identity::os_host_name())
            .map(|name| name.to_ascii_lowercase())
            .filter(|name| name != "local" && super::super::config::valid_advertised_name(name))
    } else {
        None
    };
    let names = HubNames {
        canonical: hub,
        legacy,
    };
    names.require(args["hub"].as_str())?;
    let mut events = Vec::new();
    let watched = watched_signals(args, &names)?;
    let run = |c: &Connection| {
        if protocol::is_management_tool(name) {
            let payload = management_tool(
                c,
                engine,
                principal,
                &names,
                output,
                &params["_meta"],
                &mut events,
            )?;
            return output.result(payload);
        }
        let now = now_ms();
        if name == "cito_find" {
            return output.result(find(c, principal, &names, args, now)?);
        }
        let mut selected = session(name, args, &params["_meta"])?;
        if selected.is_none() || name == "cito_status" {
            let nodes = own_nodes(c, principal, hub, now)?;
            if name == "cito_status" {
                let has_binding = nodes.iter().any(|node| {
                    node["binding_generation"].as_u64().is_some_and(|g| g > 0)
                        && node["session"].as_str().is_some_and(|session| {
                            protocol::valid_session_id(session)
                                && node["listener_id"]
                                    == listener_id(s(principal, "principal_id"), "mcp", session)
                        })
                });
                let mut result = output.result(
                    json!({"ok":true,"hub":hub,"health":auth.health(),"trust":"untrusted","session":selected,"nodes":nodes}),
                )?;
                if has_binding {
                    result["_meta"]["ui"]["resourceUri"] = json!(protocol::LISTENER_RESOURCE_URI);
                }
                return Ok(result);
            }
            match nodes.as_slice() {
                [node] => selected = node["session"].as_str().map(str::to_owned),
                [] if name == "cito_send" => (),
                _ => {
                    return output.result(
                        json!({"ok":false,"error_code":"BINDING_REQUIRED","message":"Select an active session or call cito_listen","candidates":nodes}),
                    )
                }
            }
        }
        if poll {
            let session = selected
                .as_deref()
                .ok_or("BINDING_REQUIRED: Select a session")?;
            let (_, mut reg) = read_node(c, required(principal, "principal_id")?, session)?;
            if !available(authoritative_lease(&mut reg, now as u64)) {
                return Err("BINDING_REQUIRED: Call cito_listen for this session first".into());
            }
            let meta = &params["_meta"];
            if meta.get("cito/listenerId").is_some() || meta.get("cito/bindingGeneration").is_some()
            {
                require_binding(&reg, meta)?;
            }
            return output.result(poll_inbox(c, hub, &reg, watched, now)?);
        }
        let (reg, binding_proof) = match selected {
            Some(session) => {
                update_node(c, principal, &session, params, &auth.mode, now, &mut events)?
            }
            None => (Value::Null, None),
        };
        let payload = match name {
            "cito_listen" | "cito_unlisten" => {
                let mut r = projection(&reg, hub, now);
                r["ok"] = json!(true);
                r
            }
            "cito_send" => send(c, principal, &names, args, &reg, now, &mut events)?,
            "cito_inbox" => return inbox(c, principal, &names, output, &reg, now, &mut events),
            _ => return Err("INVALID_INPUT: Unknown tool".into()),
        };
        let mut result = output.result(payload)?;
        if name == "cito_listen" {
            result["_meta"]["ui"]["resourceUri"] = json!(protocol::LISTENER_RESOURCE_URI);
        }
        if let Some(proof) = binding_proof {
            result["_meta"]["cito/cloudBindingProof"] = json!(proof);
        }
        Ok(result)
    };
    let result = if poll || matches!(name, "cito_status" | "cito_find" | "cito_devices") {
        engine.inner.db.read(run)
    } else {
        engine.inner.db.transaction(|c| {
            maintain(c)?;
            run(c)
        })
    }?;
    for event in events {
        engine.emit(event);
    }
    Ok(result)
}

fn management_tool(
    c: &Connection,
    engine: &HubEngine,
    principal: &Value,
    names: &HubNames<'_>,
    output: &ToolOutput<'_>,
    meta: &Value,
    events: &mut Vec<Value>,
) -> Result<Value, String> {
    let hub = names.canonical;
    let (name, args) = (output.name, output.args);
    let mut principal = principal.clone();
    principal["management_mcp"] = json!(true);
    let inventory = name == "cito_devices";
    let selected = session(name, args, meta)?
        .map(|session| listener_id(s(&principal, "principal_id"), "mcp", &session));
    let proof = management::hosted_proof(
        c,
        &principal,
        selected
            .as_deref()
            .or_else(|| meta["cito/listenerId"].as_str()),
        &meta["cito/cloudBindingProof"],
        &args["approval_id"],
    )?;
    if inventory {
        let mut request = json!({});
        if let Some(caller) = proof {
            request["caller"] = caller;
        }
        if let Some(id) = args.get("approval_id") {
            request["approval_id"] = id.clone();
        }
        let mut row =
            engine.management_rpc(c, "agent_inventory", &request, Some(&principal), events)?;
        row["hub"] = json!(hub);
        Ok(json!({"ok":true,"hub":hub,"hubs":[row]}))
    } else {
        let (prefix, target) = s(args, "target")
            .split_once(':')
            .map_or((None, s(args, "target")), |(prefix, target)| {
                (Some(prefix), target)
            });
        names.require(prefix)?;
        let device = args["device"].as_str();
        if device.is_some_and(|device| device.eq_ignore_ascii_case("local")) {
            return Err("INVALID_INPUT: Hosted MCP does not accept local as a device".into());
        }
        let proof =
            proof.ok_or("BINDING_REQUIRED: Use the cloud binding proof from cito_listen")?;
        let request = protocol::control_request(name, args, target, device, &proof);
        let receipt =
            engine.management_rpc(c, "agent_control", &request, Some(&principal), events)?;
        let mut result = protocol::management_receipt(
            hub,
            serde_json::from_value(receipt.clone())
                .map_err(|_| "STATE_ERROR: Invalid control settlement")?,
        );
        for key in [
            "warning",
            "maintenance_warning",
            "warnings",
            "error_code",
            "message",
        ] {
            if let Some(value) = receipt.get(key) {
                result[key] = value.clone();
            }
        }
        Ok(result)
    }
}

fn require_binding(reg: &Value, meta: &Value) -> Result<(), String> {
    if !meta["cito/listenerId"]
        .as_str()
        .is_some_and(|id| reg["listener_id"] == id)
        || !meta["cito/bindingGeneration"]
            .as_u64()
            .is_some_and(|g| g > 0 && reg["binding_generation"].as_u64() == Some(g))
    {
        return Err("BINDING_REQUIRED: Listener binding was replaced".into());
    }
    Ok(())
}

fn update_node(
    c: &Connection,
    principal: &Value,
    session: &str,
    params: &Value,
    mode: &str,
    now: i64,
    events: &mut Vec<Value>,
) -> Result<(Value, Option<String>), String> {
    let (id, mut reg) = read_node(c, required(principal, "principal_id")?, session)?;
    let args = &params["arguments"];
    let former_scope = reg["scope"].clone();
    let live = available(authoritative_lease(&mut reg, now as u64));
    let detach = params["name"] == "cito_unlisten";
    if detach && management::stop_revision(c, &reg, "hub")?.is_some() {
        // Already stopped. Leave the fence and the explicit-restart proof intact.
        return Ok((reg, None));
    }
    // The App renews only the lease. An intervening description edit must win even after its last poll.
    let explicit = params["name"] == "cito_listen" && params["_meta"]["cito/renewLease"] != true;
    if explicit {
        if reg.is_null() {
            let display = identity::sanitize_single_line_text(s(&params["clientInfo"], "name"));
            let title: String = display.trim().chars().take(128).collect();
            reg = json!({
                "listener_id": id, "public_id": identity::public_listener_id(s(principal,"owner_user"), &id),
                "principal_id": principal["principal_id"], "owner_user": principal["owner_user"], "harness": "mcp", "session_id": session,
                "channels": {}, "scope": default_registration_scope(mode), "title": if title.is_empty() {"MCP"} else {&title},
                "host_id": "hub", "host_name": "Hub", "remote_ingress": true
            });
        }
        for key in ["scope", "about", "tag", "title"] {
            if let Some(value) = args.get(key) {
                reg[key] = value.clone();
            }
        }
        if args.get("scope").is_some() {
            reg["scope_explicit"] = json!(true);
        }
    } else if reg.is_null() || !live && !detach {
        return Err("BINDING_REQUIRED: Call cito_listen for this session first".into());
    }
    if params["name"] == "cito_listen" && params["_meta"]["cito/renewLease"] == true {
        require_binding(&reg, &params["_meta"])?;
    }
    if !live || detach {
        reg["binding_generation"] = json!(n(&reg, "binding_generation")
            .checked_add(1)
            .ok_or("STATE_ERROR: Node generation exhausted")?);
        reg["channels"]
            .as_object_mut()
            .ok_or("STATE_ERROR: Invalid MCP channels")?
            .retain(|key, _| !crate::core::lease::is_hub_mcp_channel(key));
        c.execute(
            "DELETE FROM hub_event_subscriptions WHERE node_id=?",
            &[json!(id)],
        )?;
    }
    reg["updated_at_ms"] = json!(now);
    if !detach {
        reg["channels"][PULL] = json!({
            "channel_id": PULL, "host_id": "hub", "display_name": "MCP", "kind": "mcp", "remote_ingress": true,
            "delivery_mode": "pull", "state": "ACTIVE", "lease_until_ms": now + LEASE_MS,
            "updated_at_ms": now, "binding_generation": reg["binding_generation"]
        });
    }
    let binding_proof = management::update_cloud_binding(
        c,
        &id,
        &reg,
        &params["_meta"]["cito/cloudBindingProof"],
        explicit,
        !live || detach,
    )?;
    events.push(save_registration(c, &id, &mut reg, now)?);
    if former_scope == "workspace" && reg["scope"] == "self" {
        events.push(json!({"type":"kv"}));
    }
    Ok((reg, binding_proof))
}

// Use the authoritative row key and scope, not client-supplied routing metadata.
fn readable_registration(row: &Value, principal: &Value) -> Option<Value> {
    let id = s(row, "key");
    if identity::canonical_node_id(id).is_err()
        || row["scope"] == "self" && !principal_matches(s(row, "principal_id"), principal)
    {
        return None;
    }
    let mut reg = parse(row, "value");
    if !reg.is_object() {
        return None;
    }
    reg["listener_id"] = json!(id);
    reg["principal_id"] = row["principal_id"].clone();
    reg["public_id"] = json!(identity::public_listener_id(s(&reg, "owner_user"), id));
    Some(reg)
}

fn visit_directory(
    c: &Connection,
    principal: &Value,
    now: i64,
    mut visit: impl FnMut(&Value, Value) -> Result<(), String>,
) -> Result<(), String> {
    c.query_while(&format!("{KV_SELECT} ORDER BY key"), &[], |row| {
        if let Some(mut reg) = readable_registration(&row, principal) {
            if available(authoritative_lease(&mut reg, now as u64)) {
                visit(&row, reg)?;
            }
        }
        Ok(true)
    })
}

fn find(
    c: &Connection,
    principal: &Value,
    names: &HubNames<'_>,
    args: &Value,
    now: i64,
) -> Result<Value, String> {
    let query = s(args, "query");
    let folded = query.to_lowercase();
    let tokens = protocol::directory_tokens(query, &folded, |h| names.accepts(h));
    for token in &tokens {
        names.require(token.hub())?;
    }
    let terms = tokens.iter().filter_map(|t| t.text()).collect::<Vec<_>>();
    let limit = protocol::json_integer_u64(&args["limit"]).unwrap_or(20) as usize;
    let mut hits = BTreeMap::new();
    let mut humans = Vec::new();
    let mut best = None;
    let mut device_names = BTreeMap::new();
    visit_directory(c, principal, now, |row, reg| {
        // Use exactly the same read-side overlay as kv_snapshot, on the
        // original row before normalizing its identity for MCP.
        let wire = super::directory::directory_wire(c, row, &mut device_names)?;
        let bytes = B64
            .decode(s(&wire, "value_b64"))
            .map_err(|e| e.to_string())?;
        let mut projected: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        let mut reg = reg;
        for key in ["host_name", "channels"] {
            if let Some(value) = projected.get_mut(key) {
                reg[key] = value.take();
            }
        }
        if reg["harness"] == "human" {
            humans.push(json!({"listener_id":reg["listener_id"],"owner_user":reg["owner_user"],"harness":"human","principal_id":reg["principal_id"]}));
        }
        let attachments = std::cell::OnceCell::new();
        let host = |term: &str| {
            if term.is_empty() {
                return true;
            }
            let term = term.to_lowercase();
            let matches = |source: &Value, key| s(source, key).to_lowercase().contains(&term);
            if reg["channels"]
                .as_object()
                .is_none_or(|channels| channels.is_empty())
            {
                return matches(&reg, "host_id") || matches(&reg, "host_name");
            }
            attachments
                .get_or_init(|| crate::core::lease::attachments(&reg, "", now as u64))
                .iter()
                .any(|attachment| {
                    ["display_name", "host_name", "host_id"]
                        .into_iter()
                        .any(|key| matches(attachment, key))
                })
        };
        if args["harness"]
            .as_str()
            .is_some_and(|h| reg["harness"] != h)
            || args["host"].as_str().is_some_and(|h| !host(h))
            || [("owner_user", "user"), ("repo", "repo")]
                .iter()
                .any(|(field, param)| {
                    args[*param]
                        .as_str()
                        .is_some_and(|v| !s(&reg, field).to_lowercase().contains(&v.to_lowercase()))
                })
            || !tokens.iter().all(|t| {
                t.matches_facets(
                    |a| a.matches(&reg, principal_matches(s(&reg, "principal_id"), principal)),
                    host,
                    |f| s(&reg, f),
                )
            })
        {
            return Ok(());
        }
        if let Some((tier, _)) = protocol::rank_text(
            &terms,
            [
                s(&reg, "title"),
                s(&reg, "tag"),
                s(&reg, "owner_user"),
                s(&reg, "harness"),
            ],
            [s(&reg, "listener_id"), s(&reg, "public_id")],
            [s(&reg, "repo"), s(&reg, "branch"), s(&reg, "session_id")],
            s(&reg, "about"),
            host,
        ) {
            let rank = tokens
                .iter()
                .filter_map(|token| match token {
                    protocol::DirectoryToken::Address(_, protocol::NodeAddress::Human(handle)) => {
                        identity::match_human_handle(
                            handle,
                            &reg,
                            principal_matches(s(&reg, "principal_id"), principal),
                        )
                    }
                    _ => None,
                })
                .min();
            if rank < best {
                return Ok(());
            }
            if rank > best {
                hits.clear();
                best = rank;
            }
            let mut projected = projection(&reg, names.canonical, now);
            projected["host_id"] = reg["host_id"].clone();
            projected["host_name"] = reg["host_name"].clone();
            projected["attachments"] = json!(attachments
                .into_inner()
                .unwrap_or_else(|| crate::core::lease::attachments(&reg, "", now as u64)));
            if reg["harness"] == "human" {
                projected["principal_id"] = reg["principal_id"].clone();
            }
            hits.insert((tier, s(&reg, "listener_id").to_owned()), projected);
            if hits.len() > limit {
                hits.pop_last();
            }
        }
        Ok(())
    })?;
    for row in hits.values_mut().filter(|row| row["harness"] == "human") {
        row["display_address"] = json!(identity::display_address_for(
            names.canonical,
            "",
            row,
            &humans,
            principal
        ));
        if let Some(fields) = row.as_object_mut() {
            fields.remove("principal_id");
        }
    }
    Ok(json!({"ok":true,"listeners":hits.into_values().collect::<Vec<_>>()}))
}

fn send(
    c: &Connection,
    principal: &Value,
    names: &HubNames<'_>,
    args: &Value,
    reg: &Value,
    now: i64,
    events: &mut Vec<Value>,
) -> Result<Value, String> {
    let to = s(args, "to");
    let (prefix, to) = to
        .split_once(':')
        .map_or((None, to), |(h, to)| (Some(h), to));
    names.require(prefix)?;
    let address =
        protocol::NodeAddress::parse(to).ok_or("INVALID_INPUT: Invalid target address")?;
    let registration = |id: &str| -> Result<Option<Value>, String> {
        Ok(kv_row(c, id)?.and_then(|row| readable_registration(&row, principal)))
    };
    let matches =
        |r: &Value| address.matches(r, principal_matches(s(r, "principal_id"), principal));
    let resolve = |ambiguous: &str| {
        if let protocol::NodeAddress::Canonical(id) = &address {
            return registration(id);
        }
        let mut found = None;
        let mut best = None;
        let mut tied = false;
        visit_directory(c, principal, now, |_, row| {
            let rank = match &address {
                protocol::NodeAddress::Human(handle) => identity::match_human_handle(
                    handle,
                    &row,
                    principal_matches(s(&row, "principal_id"), principal),
                ),
                _ => matches(&row).then_some(identity::HumanHandleMatch::Exact),
            };
            if rank > best {
                best = rank;
                found = Some(row);
                tied = false;
            } else if rank.is_some() && rank == best {
                tied = true;
            }
            Ok(())
        })?;
        if tied {
            return Err(ambiguous.into());
        }
        Ok(found)
    };
    let message = identity::sanitize_message(s(args, "message"))?;
    let reply = args["in_reply_to"]
        .as_str()
        .map(|raw| {
            let (h, id) = identity::signal_reference(raw, |h| names.accepts(h))
                .ok_or("INVALID_INPUT: Invalid reply reference")?;
            names.require(h)?;
            Ok::<_, String>(id)
        })
        .transpose()?;
    let mid = args["idempotency_key"].as_str().map(|key| {
        format!(
            "mcp-idem:{}",
            hash(&json!([principal["principal_id"], reg["listener_id"], key]).to_string())
        )
    });
    use super::streams::{copy_delivery_hint, IDEMPOTENCY_CONFLICT as CONFLICT};
    let receipt = |id: &Value, publication: &Value, public_id: &Value| {
        let mut receipt = json!({"ok":true,"status":"wake_accepted","signal_id":id,"seq":publication["seq"],"to":public_id});
        copy_delivery_hint(&mut receipt, publication);
        receipt
    };
    if let Some(mid) = &mid {
        let cutoff = duplicate_cutoff(&stream_config(c, SIGNALS)?, now);
        if let Some(row) = one(c, "SELECT seq,signal_id,subject,delivery_hint,CAST(data AS TEXT) AS data FROM hub_signals WHERE msg_id=? AND created_ms>=?", &[json!(mid),json!(cutoff)])? {
            let stored = parse(&row, "data");
            let id = subject_target(s(&row, "subject")).ok_or(CONFLICT)?;
            if stored["message"] != message || stored["in_reply_to"] != json!(reply) || stored["from"]["principal_id"] != principal["principal_id"] || stored["from"]["listener_id"] != reg["listener_id"] {
                return Err(CONFLICT.into());
            }
            if stored["to_public_id"].is_string() && (stored["to_address"] == to || matches!(&address,protocol::NodeAddress::Canonical(key) if key==id)) {
                return Ok(receipt(&row["signal_id"], &row, &stored["to_public_id"]));
            }
            let target = if stored["to_address"] == to {
                registration(id)?
            } else {
                match resolve(CONFLICT)? {
                    // Older receipts have no address spelling. Only consult the detached
                    // recipient when no live alias matches; a different live target wins.
                    None if stored["to_address"].is_null() && !matches!(address, protocol::NodeAddress::Canonical(_)) => registration(id)?.filter(matches),
                    live => live.filter(|r| r["listener_id"] == id),
                }
            }.ok_or(CONFLICT)?;
            return Ok(receipt(&row["signal_id"], &row, &target["public_id"]));
        }
    }
    let target = resolve("AMBIGUOUS_REPLY: Multiple nodes match the address")?
        .ok_or("LISTENER_NOT_FOUND: Target not found")?;
    let subject = format!("cito.signal.{}", s(&target, "listener_id"));
    let signal = json!({"signal_id":random_id("sig_")?,"to":target["listener_id"],"to_address":to,"to_public_id":target["public_id"],"target_generation":target["binding_generation"],"sender_endpoint_key":json!([principal["principal_id"],reg["listener_id"]]).to_string(),"from":{"principal_id":principal["principal_id"],"user":principal["owner_user"],"harness":"mcp","host_id":"hub","host_name":"Hub","listener_id":reg["listener_id"],"title":reg["title"],"about":reg["about"]},"message":message,"in_reply_to":reply});
    let result = publish_payload(
        c,
        &subject,
        &signal,
        Some(signal.to_string().as_bytes()),
        mid.as_deref(),
        Caller {
            principal: Some(principal),
            remote_ingress: Some(true),
        },
        events,
    )?;
    if result["duplicate"] == true {
        return Err(CONFLICT.into());
    }
    Ok(receipt(&signal["signal_id"], &result, &target["public_id"]))
}

// Keep the caller's spelling in the response while matching the Hub's opaque row key.
fn watched_signals<'a>(
    args: &'a Value,
    names: &HubNames<'_>,
) -> Result<BTreeMap<&'a str, Vec<&'a str>>, String> {
    let mut watched = BTreeMap::<_, Vec<_>>::new();
    if let Some(values) = args.get("watched_signal_ids") {
        for value in values
            .as_array()
            .filter(|v| v.len() <= 1000)
            .ok_or("INVALID_INPUT: Expected at most 1000 watched signal IDs")?
        {
            let spelling = value
                .as_str()
                .ok_or("INVALID_INPUT: Invalid watched signal ID")?;
            let (prefix, id) = identity::signal_reference(spelling, |h| names.accepts(h))
                .ok_or("INVALID_INPUT: Invalid watched signal ID")?;
            names.require(prefix)?;
            watched.entry(id).or_default().push(spelling);
        }
    }
    Ok(watched)
}

fn poll_inbox(
    c: &Connection,
    hub: &str,
    reg: &Value,
    mut watched: BTreeMap<&str, Vec<&str>>,
    now: i64,
) -> Result<Value, String> {
    let mut unread = Vec::new();
    let mut count = 0;
    let mut acked = Vec::new();
    let mut remaining = POLL_PAGE_BUDGET;
    // Reserve both wire representations of watched IDs before building the unread page.
    for names in watched.values() {
        remaining = remaining.saturating_sub(json!(names).to_string().len() * 3);
    }
    let mut full = false;
    let mut skipped = 0_u64;
    let cutoff = signal_cutoff(&stream_config(c, SIGNALS)?, now);
    let subject = format!("cito.signal.{}", s(reg, "listener_id"));
    let ids = json!(watched.keys().collect::<Vec<_>>()).to_string();
    let sql = "SELECT seq, signal_id, sender_principal_id, acked_at_ms, created_ms, CAST(data AS TEXT) AS data
               FROM hub_signals WHERE subject=? AND created_ms>=? AND signal_id IS NOT NULL
               AND (acked_at_ms IS NULL OR signal_id IN (SELECT value FROM json_each(?))) ORDER BY seq";
    c.query_while(sql, &[json!(subject), json!(cutoff), json!(ids)], |row| {
        let data = signal_data(parse(&row, "data"), row["sender_principal_id"].as_str());
        if !matches_generation(&data, reg) {
            return Ok(true);
        }
        let names = watched.remove(s(&row, "signal_id"));
        if !row["acked_at_ms"].is_null() {
            acked.extend(names.into_iter().flatten());
            return Ok(true);
        }
        count += 1_u64;
        if !full {
            let signal = mcp_app::signal(hub, s(reg, "session_id"), &row, &data);
            if let Some(mut result) = protocol::budgeted_tool_result(signal, None, remaining) {
                remaining = remaining.saturating_sub(result.to_string().len());
                unread.push(result["structuredContent"].take());
                full = unread.len() == 50;
            } else if unread.is_empty() {
                skipped += 1;
            } else {
                full = true;
            }
        }
        Ok(true)
    })?;
    Ok(
        json!({"unread_signals":unread,"total_unread_count":count,"oversized_skipped":skipped,"about":reg["about"],"acked_signal_ids":acked,"expired_signal_ids":watched.into_values().flatten().collect::<Vec<_>>(),"lease_until_ms":reg["channels"][PULL]["lease_until_ms"],"server_time_ms":now,"route_trust":"untrusted"}),
    )
}

fn inbox(
    c: &Connection,
    principal: &Value,
    names: &HubNames<'_>,
    output: &ToolOutput<'_>,
    reg: &Value,
    now: i64,
    events: &mut Vec<Value>,
) -> Result<Value, String> {
    let hub = names.canonical;
    let args = output.args;
    let mut signals = Vec::new();
    let mut requested = BTreeSet::new();
    for raw in args["ack_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        use identity::InboxAckSelector::*;
        match identity::InboxAckSelector::parse(raw, |h| names.accepts(h))
            .ok_or("INVALID_INPUT: Invalid ack ID")?
        {
            Signal { hub: h, id } | LegacyBatchOrSignal { hub: h, id } => {
                names.require(h)?;
                requested.insert(id);
            }
            Batch { hub: h, .. } => names.require(Some(h))?, // Direct pull has no wake batches.
        }
    }
    let limit = protocol::json_integer_u64(&args["limit"]).unwrap_or(50) as usize;
    let ack_page = args["ack_all"]
        .as_bool()
        .unwrap_or(args["ack_ids"].is_null());
    let mut ack_ids = BTreeSet::new();
    // Leave space for the envelope and at most three bounded Markdown excerpts.
    let mut remaining = RESULT_BUDGET - 4096;
    let mut page_full = false;
    c.query_while("SELECT seq,signal_id,created_ms,sender_principal_id,CAST(data AS TEXT) AS data FROM hub_signals WHERE subject=? AND created_ms>=? AND acked_at_ms IS NULL AND signal_id IS NOT NULL ORDER BY seq", &[json!(format!("cito.signal.{}",s(reg,"listener_id"))), json!(signal_cutoff(&stream_config(c,SIGNALS)?,now))], |row| {
        let data=signal_data(parse(&row,"data"),row["sender_principal_id"].as_str());
        if !matches_generation(&data,reg) {return Ok(true);}
        let id=s(&row,"signal_id");
        if requested.remove(id) {ack_ids.insert(id.to_owned());}
        if !page_full {
            let reference=identity::format_signal_reference(hub,id,false);
            let signal=json!({"hub":hub,"trust":"untrusted","signal_id":reference,"seq":row["seq"],"created_at_ms":row["created_ms"],"from":data["from"],"message":data["message"],"in_reply_to":data["in_reply_to"]});
            let bounded = if output.markdown {
                let cost = signal.to_string().len() + 1; // JSON array separator
                Some((signal, cost))
            } else {
                protocol::budgeted_tool_result(signal, None, remaining).map(|mut result| {
                    let cost = result.to_string().len();
                    (result["structuredContent"].take(), cost)
                })
            };
            if let Some((signal, cost)) = bounded.filter(|(_, size)| *size <= remaining) {
                remaining -= cost;
                signals.push(signal);
                if ack_page {ack_ids.insert(id.to_owned());}
                page_full=signals.len()==limit;
            } else if signals.is_empty() {return Err("RESOURCE_LIMIT: Signal exceeds MCP result budget".into());}
            else {page_full=true;}
        }
        Ok(!page_full || !requested.is_empty())
    })?;
    // Build and check the exact reply before applying either page or explicit ACKs.
    let result = output.result(json!({"ok":true,"signals":signals,"acked_count":ack_ids.len()}))?;
    let ack_ids = ack_ids.into_iter().collect::<Vec<_>>();
    for ids in ack_ids.chunks(1024) {
        // Selection and settlement share the same retention instant, even across chunks.
        ack_at(
            c,
            &json!({"node_id":reg["listener_id"],"channel_id":PULL,"signal_ids":ids}),
            Some(principal),
            principal_id(Some(principal)),
            now,
            events,
        )?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inbox_commits_page_and_explicit_acks_at_the_selection_cutoff() -> Result<(), String> {
        use super::super::regression_tests::Fixture;
        let f = Fixture::new();
        let auth = HubAuth::new("token", Some("test".into()), None, None)?;
        let owner = json!({"principal_id":"token#alice","owner_user":"alice"});
        let sender = json!({"principal_id":"token#bob","owner_user":"bob"});
        let node = f.mcp(
            &auth,
            &owner,
            "cito_listen",
            json!({"about":"Receiver"}),
            Value::Null,
        );
        for explicit in [false, true] {
            let sent = f.mcp(
                &auth,
                &sender,
                "cito_send",
                json!({"to":node["scoped_id"],"message":"Review"}),
                Value::Null,
            );
            let args = if explicit {
                json!({"ack_ids":[sent["signal_id"]]})
            } else {
                json!({})
            };
            let params = json!({"name":"cito_inbox","arguments":args});
            let output = ToolOutput::new(&params, Some("2025-11-25"));
            // The row is just live at selection, already expired at wall-clock settlement.
            let selected = now_ms() - 100;
            let db = &f.hub.inner.db;
            let result = db.transaction(|c| {
                let cutoff = signal_cutoff(&stream_config(c, SIGNALS)?, selected);
                c.execute(
                    "UPDATE hub_signals SET created_ms=? WHERE seq=?",
                    &[json!(cutoff), sent["seq"].clone()],
                )?;
                inbox(
                    c,
                    &owner,
                    &HubNames {
                        canonical: "local",
                        legacy: None,
                    },
                    &output,
                    &node,
                    selected,
                    &mut vec![],
                )
            })?;
            assert_eq!(result["structuredContent"]["acked_count"], 1);
            assert!(s(&result["content"][0], "text").contains("1 acknowledged"));
            assert_eq!(
                db.query(
                    "SELECT acked_at_ms FROM hub_signals WHERE seq=?",
                    &[sent["seq"].clone()]
                )?[0]["acked_at_ms"],
                selected
            );
        }
        Ok(())
    }

    #[test]
    fn send_summary_only_shows_held_when_the_receipt_reports_it() -> Result<(), String> {
        use super::super::regression_tests::Fixture;

        let fixture = Fixture::new();
        let auth = HubAuth::new("token", Some("test".into()), None, None)?;
        let owner = json!({"principal_id":"token#alice","owner_user":"alice"});
        let sender = json!({"principal_id":"token#bob","owner_user":"bob"});
        let node = fixture.mcp(
            &auth,
            &owner,
            "cito_listen",
            json!({"about":"Receiver"}),
            Value::Null,
        );
        let args = json!({"to":node["scoped_id"],"message":"Hello"});
        let mut receipt = fixture.mcp(&auth, &sender, "cito_send", args.clone(), Value::Null);
        let params = json!({"name":"cito_send","arguments":args});
        let output = ToolOutput::new(&params, Some("2025-11-25"));
        assert!(output
            .send_markdown(&receipt)
            .starts_with("**✓ Sent to Hub**"));
        // Hosted publication does not supply held_reason today. Enrich the actual
        // receipt at the presentation seam rather than inventing a publication policy.
        receipt["held_reason"] = json!("Awaiting delivery");
        let rendered = output.result(receipt.clone()).unwrap();
        assert_eq!(rendered["structuredContent"], receipt);
        assert_eq!(rendered["isError"], false);
        assert!(s(&rendered["content"][0], "text").starts_with("**⏸ Held · Awaiting delivery**"));
        Ok(())
    }
}
