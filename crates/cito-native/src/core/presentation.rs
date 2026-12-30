//! Shared display copy for command-line and companion consumers.
use super::http_boundary::{coded_error, ErrorCode};
use super::primitives::{LOCAL_HUB_REQUIRED, LOCAL_HUB_URL, REMOTE_HUB_URL_ERROR};
use serde_json::Value;

pub fn exit_cli_error(command: &str, error: &str) -> ! {
    eprintln!("{command}: {}", presentation_error(error));
    std::process::exit(1)
}

pub(super) fn presentation_error(raw: &str) -> String {
    format_presentation_error(raw, false)
}

pub(super) fn companion_error(raw: &str) -> String {
    format_presentation_error(raw, true)
}

pub(super) fn envelope_error_code(value: &Value) -> Option<&str> {
    value["error_code"]
        .as_str()
        .or_else(|| value["error"]["code"].as_str())
}

// Revision conflicts carry an internal snapshot rather than user-facing detail.
fn error_detail_override(raw: &str) -> Option<&'static str> {
    (ErrorCode::from_wire(raw) == Some(ErrorCode::ControlRevisionConflict))
        .then_some(REVISION_CONFLICT_COPY)
}
const REVISION_CONFLICT_COPY: &str =
    "Inbox changed on another device. Review the current state and try again.";

fn bare_error_copy(raw: &str) -> Option<&'static str> {
    use ErrorCode::*;
    let code = if raw == "AUTH_REQUIRED" {
        Unauthorized
    } else {
        ErrorCode::from_wire(raw)?
    };
    Some(match code {
        ControlRevisionConflict => REVISION_CONFLICT_COPY,
        ListenerNotFound | ListenerExpired | ForbiddenTargetScope | AmbiguousCaller => {
            super::mcp_protocol::send_error_message(code.wire(), "")
        }
        AuthUnavailable => "The sign-in service is unavailable. Try again later.",
        Unauthorized | AuthorizationViolation => {
            "Check Hub access and recovery instructions in cito status."
        }
        Forbidden | PermissionsViolation => "You don’t have permission for this request.",
        HostHubBindFailed => "Cannot start sharing.",
        BindingRequired => "Connect a session before trying again.",
        ChannelAuthorityMismatch => {
            "The channel authority changed. Review the current channel and try again."
        }
        AmbiguousReply => "Choose a message to reply to.",
        Conflict | KvRevisionConflict | StaleGeneration | StaleDiscovery => {
            "The state changed. Refresh and try again."
        }
        DestinationInUse => "This destination is already in use.",
        DeviceUpgradeRequired => "Upgrade Hub or update the device to use remote management.",
        HubDisabled => "This Hub is disabled.",
        HubUnavailable | Unavailable => "The service is unavailable. Try again later.",
        IdempotencyConflict => {
            "The request identifier has already been used for a different request."
        }
        InvalidInput => "Check the request and try again.",
        MessageNotFound => "Message not found.",
        NotFound | StreamNotFound => "The requested item was not found.",
        OidcLoginTimeout => "Sign-in timed out. Start a new sign-in.",
        PluginExecFailed => "The plugin could not complete the request.",
        ResourceLimit => "The request exceeds a service limit.",
        SelfSendForbidden => "Choose a recipient other than the sending session.",
        StateError | InternalError => "The request failed. Try again.",
    })
}

fn send_error_copy<'a>(code: &str, detail: &'a str) -> Option<&'a str> {
    let detail = detail.trim();
    // Keep both an already-presented authorized pause and a discovery miss.
    if code == "LISTENER_NOT_FOUND"
        && (detail == "Target listener does not exist"
            || detail == super::mcp_protocol::send_error_message(code, "Human inbox is paused"))
    {
        return Some(detail);
    }
    let copy = super::mcp_protocol::send_error_message(code, detail);
    (copy != detail).then_some(copy)
}

fn without_os_error_code(message: &str) -> &str {
    if let Some((prefix, suffix)) = message.rsplit_once("(os error ") {
        if suffix
            .strip_suffix(')')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
        {
            return prefix.trim_end();
        }
    }
    message
}

fn format_presentation_error(raw: &str, companion: bool) -> String {
    let protocol_code = |code: &str| {
        code.len() >= 3
            && (companion || !matches!(code, "HTTP" | "OIDC" | "TLS" | "DNS"))
            && ((code.starts_with(|c: char| c.is_ascii_uppercase())
                && code
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'))
                || code.bytes().all(|b| b.is_ascii_digit()))
    };
    let mut unwrapped = raw.trim().to_owned();
    loop {
        // `/control`, setup and older daemons still send text diagnostics.
        // Decode their legacy prefix at the boundary, never as presentation logic.
        if let Some(copy) =
            bare_error_copy(&unwrapped).or_else(|| error_detail_override(coded_error(&unwrapped).0))
        {
            return copy.into();
        }
        if unwrapped.starts_with(['{', '[']) {
            let Ok(value) = serde_json::from_str::<Value>(&unwrapped) else {
                return "The request failed. Try again.".into();
            };
            let code = envelope_error_code(&value);
            if let Some(copy) = code.and_then(error_detail_override) {
                return copy.into();
            }
            let detail = value["message"]
                .as_str()
                .or_else(|| value["error"]["message"].as_str())
                .or_else(|| value["error"].as_str());
            if let (Some(ErrorCode::HostHubBindFailed), Some(reason)) = (
                code.and_then(ErrorCode::from_wire),
                detail.map(str::trim).filter(|reason| !reason.is_empty()),
            ) {
                return format!("Cannot start sharing: {}", without_os_error_code(reason));
            }
            if let Some(copy) = code.and_then(|code| send_error_copy(code, detail.unwrap_or(""))) {
                return copy.to_owned();
            }
            match detail {
                Some(detail) if !detail.is_empty() && detail != unwrapped => {
                    unwrapped = detail.to_owned();
                    continue;
                }
                _ => {
                    return code
                        .and_then(bare_error_copy)
                        .unwrap_or("The request failed. Try again.")
                        .into()
                }
            }
        }
        let lower = unwrapped.to_ascii_lowercase();
        if [
            "sqlite_",
            "sqlite3 ",
            "sqlite3:",
            "unable to open database",
            "database is locked",
            "database disk image is malformed",
            "no such table:",
        ]
        .iter()
        .any(|p| lower.starts_with(p))
            || lower.contains("(sqlite ")
            || lower.contains(": no such table:")
        {
            return "App database is unavailable. Check the app and its data location.".into();
        }
        let Some((code, rest)) = unwrapped.split_once(':') else {
            break;
        };
        if let Some(copy) = send_error_copy(code, rest) {
            return copy.to_owned();
        }
        let label = code.starts_with(|c: char| c.is_ascii_lowercase())
            && code
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
        let wrapper = ["discovery rejected", "badge rejected", "error"]
            .contains(&code.to_ascii_lowercase().as_str());
        if !(rest.is_empty() || rest.starts_with(char::is_whitespace))
            || !(protocol_code(code) || label || wrapper)
        {
            break;
        }
        unwrapped = rest.trim_start().to_owned();
    }
    // Strip protocol tokens anywhere, preserving word boundaries and URL/time colons.
    let mut stripped = String::new();
    let mut chars = unwrapped.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_alphanumeric() || c == '_' {
            let mut word = String::from(c);
            while chars
                .peek()
                .is_some_and(|c| c.is_alphanumeric() || *c == '_')
            {
                word.push(chars.next().unwrap());
            }
            let mut after = chars.clone();
            let http_status = !companion
                && word.len() == 3
                && word.bytes().all(|b| b.is_ascii_digit())
                && stripped.ends_with(char::is_whitespace)
                && stripped
                    .trim_end()
                    .strip_suffix("HTTP")
                    .is_some_and(|prefix| {
                        prefix
                            .chars()
                            .next_back()
                            .is_none_or(|c| !c.is_alphanumeric() && c != '_')
                    });
            if protocol_code(&word)
                && !http_status
                && after.next() == Some(':')
                && after.peek().is_none_or(|c| c.is_whitespace())
            {
                chars.next();
                while chars.peek().is_some_and(|c| c.is_whitespace()) {
                    chars.next();
                }
            } else {
                stripped.push_str(&word);
            }
        } else {
            stripped.push(c);
        }
    }
    let message = without_os_error_code(&stripped);
    // Released peers also send these diagnostics as plain text. Only render copy;
    // no admission or recovery decision depends on this compatibility decode.
    if !companion && message == LOCAL_HUB_REQUIRED {
        return message.into();
    }
    if message == coded_error(REMOTE_HUB_URL_ERROR).1.trim_start() {
        return "Enter a Hub URL using HTTP or HTTPS, without credentials, query, or fragment."
            .into();
    }
    if message.starts_with("CITO_NATS_URL") {
        return "Enter a valid Hub URL (http://ip:4291 or https://host).".into();
    }
    // Compatibility only: older daemons sent the listener reason as plain text.
    if let Some(reason) = message.strip_prefix("Cannot bind host hub listener: ") {
        return format!("Cannot start sharing: {reason}");
    }
    let mut message = message.to_owned();
    for (token, copy) in [
        ("DISCONNECTED_RETAINED", "Temporarily offline"),
        ("UNLISTENED", "Not listening"),
        ("EXPIRED", "Offline"),
        ("ACTIVE", "Active"),
        (
            LOCAL_HUB_URL,
            if companion {
                "Built-in on this Mac"
            } else {
                "Built-in on this host"
            },
        ),
        ("CITO_OIDC_ISSUER", "OIDC issuer URL"),
        ("CITO_OIDC_CLIENT_ID", "OIDC client ID"),
        ("CITO_OIDC_REQUIRED_ROLE", "required OIDC role"),
        ("CITO_HUB_TOKEN", "shared access token"),
        ("CITO_AUTH_MODE", "access mode"),
        (" (http://127.0.0.1 is allowed for tests)", ""),
    ] {
        if token.bytes().all(|b| b.is_ascii_uppercase() || b == b'_') {
            let mut replaced = String::new();
            let mut cursor = 0;
            for (start, _) in message.match_indices(token) {
                let end = start + token.len();
                let word = |c: char| c.is_alphanumeric() || c == '_';
                if message[..start]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !word(c))
                    && message[end..].chars().next().is_none_or(|c| !word(c))
                {
                    replaced.push_str(&message[cursor..start]);
                    replaced.push_str(copy);
                    cursor = end;
                }
            }
            replaced.push_str(&message[cursor..]);
            message = replaced;
        } else {
            message = message.replace(token, copy);
        }
    }
    if companion {
        for (start, _) in message
            .to_ascii_lowercase()
            .match_indices("channel inventory")
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            let end = start + "channel inventory".len();
            let word = |c: char| c.is_alphanumeric() || c == '_';
            if !message[..start].chars().next_back().is_some_and(word)
                && !message[end..].chars().next().is_some_and(word)
            {
                message.replace_range(start..end, "Channel list");
            }
        }
    }
    message
}
pub(super) fn hub_disabled(hub: &Value) -> bool {
    hub["enabled"] == false || hub["status"] == "disabled"
}

pub(super) fn hub_auth_copy(capabilities: &Value) -> (&'static str, &'static str) {
    match capabilities["auth_reason"].as_str() {
        Some("oidc_sign_in") => ("Sign-in required", "Sign in to this Hub in Cito."),
        Some("oidc_role_denied") => (
            "Account lacks the required Hub role",
            "Choose Switch Account in Cito.",
        ),
        Some("token_missing" | "token_rejected") => (
            "Access token required",
            "Check or replace the shared access token in Settings → Hubs & Network.",
        ),
        Some("anonymous_rejected") => (
            "Authentication required",
            "This Hub requires authentication — check Access in Settings → Hubs & Network.",
        ),
        _ => (
            "Authentication required",
            "Check Access in Settings → Hubs & Network.",
        ),
    }
}

pub(super) fn hub_blocked_copy(hub: &Value) -> Option<(&'static str, Option<&'static str>)> {
    if hub_disabled(hub) {
        return Some(("Disabled", None));
    }
    match hub["status"].as_str() {
        Some("auth_required") => {
            let (title, hint) = hub_auth_copy(&hub["capabilities"]);
            Some((title, Some(hint)))
        }
        Some("disconnected") => Some(("Hub unavailable", None)),
        _ => None,
    }
}

pub(super) fn format_host_name_status(host: &Value) -> String {
    let name = |field: &str| match host[field].as_str() {
        Some(value) => value
            .chars()
            .filter(|c| !c.is_control())
            .collect::<String>(),
        None => "(not set)".into(),
    };
    format!(
        "Host name: {}\n  Configured override: {}\n  OS default: {}\n  CITO_HOST_NAME override: {}\n",
        name("effective"), name("configured"), name("os_default"), name("environment")
    )
}

#[cfg(test)]
mod tests {
    use super::{companion_error, presentation_error};
    use crate::core::primitives::validate_nats_url;

    #[test]
    fn invalid_hub_url_keeps_the_same_guidance_in_cli_and_companion() {
        let raw = validate_nats_url("invalid").unwrap_err();
        let expected =
            "Enter a Hub URL using HTTP or HTTPS, without credentials, query, or fragment.";
        assert_eq!(presentation_error(&raw), expected);
        assert_eq!(companion_error(&raw), expected);
    }
}
