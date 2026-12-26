//! Shared node identity, generation and signal admission for pull and push delivery.
use super::{kv_row, listener_id, mcp_app, parse, s, Connection, MAX_RPC_BYTES};
use crate::core::{identity, mcp_protocol as protocol};
use serde_json::{json, Value};

pub(super) const RESULT_BUDGET: usize = MAX_RPC_BYTES - 1_048_576;
// Leave space for session metadata (including the escaped description) and the result envelope.
pub(super) const POLL_PAGE_BUDGET: usize = RESULT_BUDGET - 16384;

pub(super) fn available(state: &str) -> bool {
    matches!(state, "ACTIVE" | "DISCONNECTED_RETAINED")
}

pub(super) fn read_node(
    c: &Connection,
    pid: &str,
    session: &str,
) -> Result<(String, Value), String> {
    let id = listener_id(pid, "mcp", session);
    let reg = match kv_row(c, &id)? {
        Some(row) => {
            let reg = parse(&row, "value");
            if row["principal_id"] != pid
                || reg["principal_id"] != pid
                || reg["harness"] != "mcp"
                || reg["session_id"] != session
                || reg["listener_id"] != id
            {
                return Err("FORBIDDEN: Node identity mismatch".into());
            }
            reg
        }
        None => Value::Null,
    };
    Ok((id, reg))
}

pub(super) fn matches_generation(data: &Value, reg: &Value) -> bool {
    data["target_generation"]
        .as_u64()
        .is_some_and(|g| g > 0 && reg["binding_generation"].as_u64() == Some(g))
}

// Untrusted body fields must not determine sender authority on either MCP projection.
pub(super) fn signal_data(mut data: Value, sender: Option<&str>) -> Value {
    if let Some(sender) = sender.filter(|_| data.is_object()) {
        if !data["from"].is_object() {
            data["from"] = json!({});
        }
        data["from"]["principal_id"] = json!(sender);
    }
    data
}

pub(super) fn admit_signal(reg: &Value, data: &Value, sender: Option<&str>) -> Result<(), String> {
    if !data["signal_id"].as_str().is_some_and(|id| {
        identity::valid_raw_id(id)
            && !id.trim().is_empty()
            && !id.chars().any(identity::is_single_line_control)
    }) || !data["message"].is_string()
    {
        return Err(
            "INVALID_INPUT: MCP delivery requires a valid signal_id and a string message".into(),
        );
    }
    if !matches_generation(data, reg) {
        return Err("STALE_GENERATION: target registration was replaced".into());
    }
    // The Hub's advertised name is at most 32 ASCII bytes. Reserve that scope and the largest row coordinates.
    let row = json!({"signal_id":data["signal_id"],"created_ms":i64::MAX,"seq":i64::MAX});
    let data = signal_data(data.clone(), sender);
    let item = mcp_app::signal(&"h".repeat(32), s(reg, "session_id"), &row, &data);
    protocol::budgeted_tool_result(item, None, POLL_PAGE_BUDGET)
        .map(|_| ())
        .ok_or_else(|| "INVALID_INPUT: Signal exceeds MCP result budget".into())
}
