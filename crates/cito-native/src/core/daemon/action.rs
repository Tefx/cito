//! Action classification and receipt semantics shared by daemon transports and views.
use crate::core::{
    http_boundary::{coded_error, ErrorCode},
    identity::string,
};
use serde_json::{json, Value};

pub(super) const STALE_HUB: &str = "STALE_GENERATION: Request authority changed";

pub(super) fn has_request_id(action: &Value) -> bool {
    action["request_id"].is_string() || action["request_id"].is_number()
}

pub(super) fn validate_request_id(action: &Value) -> Result<(), String> {
    if action["request_id"].is_null() || has_request_id(action) {
        Ok(())
    } else {
        Err("INVALID_INPUT: request_id must be a string or number".into())
    }
}

// Decode the legacy String error interface once before making tool decisions.
pub(super) fn legacy_code(error: &str) -> Option<ErrorCode> {
    ErrorCode::from_wire(coded_error(error).0)
}

pub(super) fn requires_auth_retry(error: &str) -> bool {
    matches!(
        legacy_code(error),
        Some(ErrorCode::Unauthorized | ErrorCode::AuthorizationViolation)
    )
}

pub(super) fn action_error_code(error: &str) -> Option<ErrorCode> {
    // Action APIs still carry legacy diagnostics. Decode once at classification sites.
    ErrorCode::from_wire(error).or_else(|| {
        let (code, detail) = coded_error(error);
        if detail == error {
            None
        } else {
            ErrorCode::from_wire(code)
        }
    })
}

pub(super) fn add_warning(value: &mut Value, key: &str, message: &str) {
    value[key] = json!(value[key]
        .as_str()
        .filter(|old| !old.is_empty())
        .map_or_else(|| message.to_owned(), |old| format!("{old}; {message}")));
}

/// Authoritative success survives failures rebuilding a secondary local view.
pub(super) fn committed_projection(mut result: Value, projection: Result<(), String>) -> Value {
    if result["ok"] != false {
        result["ok"] = json!(true);
        result["committed"] = json!(true);
        if let Err(error) = projection {
            let warning = format!("Saved successfully; local refresh failed: {error}");
            result["warning"] = json!(match result["warning"].as_str() {
                Some(previous) => format!("{previous}; {warning}"),
                None => warning,
            });
        }
    }
    result
}

pub(super) fn hub_inspection(action: &Value) -> bool {
    matches!(string(action, "op"), "whoami" | "export_hub_invite")
}

pub(super) fn mutating_action(action: &Value) -> bool {
    (action["op"] == "paste_hub_invite" && action["parse_only"] != true)
        || matches!(
            string(action, "op"),
            "setup_save_hub"
                | "set_host_hub"
                | "setup_apply"
                | "setup_remove_app"
                | "setup_disconnect_all"
                | "setup_remove_hub"
                | "setup_reorder_hub"
                | "setup_set_default_hub"
                | "setup_toggle_hub"
                | "hub_action"
                | "set_launch_at_login"
                | "set_global_shortcut"
                | "set_auto_listen"
                | "set_scope"
                | "set_listen_mode"
                | "human_inbox_update"
                | "listen_session"
                | "rename_session"
                | "control"
                | "approval_decide"
                | "set_human_device"
                | "set_device_host_name"
                | "unlisten_session"
                | "unlisten_all"
                | "ack_signals"
                | "clear_activity_history"
                | "mark_activity_read"
                | "clear_activity_history_protected"
        )
        || (action["op"] == "management_policy" && action.get("policy").is_some())
        || (action["op"] == "session_grants" && action.get("revoke_grant_id").is_some())
}
