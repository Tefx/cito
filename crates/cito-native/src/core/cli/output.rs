use super::{
    receipt::{receipt_warnings, snapshot_rows},
    status::format_status,
    terminal::{terminal_reference, trust_label, visibility},
};
use crate::core::identity::string;
use serde_json::{json, Value};

// Keep the CLI allowlist independent of future daemon receipt fields.
const WHOAMI_FIELDS: [(&str, &str); 10] = [
    ("Hub", "hub"),
    ("Endpoint", "endpoint"),
    ("Authentication", "auth_mode"),
    ("Status", "status"),
    ("User", "user"),
    ("OIDC subject", "subject"),
    ("Principal ID", "principal_id"),
    ("Hub administrator", "is_admin"),
    ("Human Inbox visibility", "human_scope"),
    ("New session visibility", "default_session_scope"),
];

pub(super) fn project_whoami(receipt: &Value) -> Value {
    Value::Object(
        WHOAMI_FIELDS
            .into_iter()
            .map(|(_, key)| {
                let value = if key == "is_admin" {
                    json!(receipt[key].as_bool())
                } else {
                    json!(receipt[key].as_str())
                };
                (key.to_owned(), value)
            })
            .collect(),
    )
}

fn format_whoami(payload: &Value) -> String {
    use std::fmt::Write;
    let mut output = String::new();
    for (label, key) in WHOAMI_FIELDS {
        let value = match key {
            "is_admin" => match payload[key].as_bool() {
                Some(true) => "Yes",
                Some(false) => "No",
                None => "Unknown",
            },
            "human_scope" | "default_session_scope" => visibility(string(payload, key)),
            _ => payload[key].as_str().unwrap_or("Unknown"),
        };
        let _ = writeln!(
            output,
            "{label}: {}",
            crate::core::identity::sanitize_single_line_text(value)
        );
    }
    output
}

pub(super) fn format_receipt(
    cmd: &str,
    payload: &Value,
    input: &Value,
    meta: &Value,
    interactive: bool,
) -> String {
    use std::fmt::Write;
    let string = |key: &str| payload[key].as_str().unwrap_or("");
    let count = |key: &str| payload[key].as_u64().unwrap_or(0);
    let address = || {
        payload["display_address"]
            .as_str()
            .unwrap_or_else(|| string("listener_id"))
    };
    let selected = input["hub"].as_str();
    let default_scope = selected.unwrap_or("default Hub");
    match cmd {
        "status" => format_status(payload),
        "whoami" => format_whoami(payload),
        "listen" => {
            let hub = payload["hub"].as_str().unwrap_or(default_scope);
            let route = payload["hub"].as_str().map_or_else(
                || address().to_owned(),
                |hub| {
                    crate::core::identity::qualify_address(
                        hub,
                        payload["canonical_listener_id"]
                            .as_str()
                            .unwrap_or_else(address)
                            .into(),
                    )
                },
            );
            if payload["harness"] == "human" || meta["expected_harness"] == "human" {
                return format!("Human device attached on {hub}\n  Route: {}\n  Inbox policy was not changed.\n", address());
            }
            let mut output = format!(
                "Listening as {}\n  Hub: {hub} · Visibility: {}\n",
                address(),
                visibility(string("scope"))
            );
            let _ = writeln!(output, "  Exact route: {route}");
            for (label, field) in [("Title", "title"), ("About", "about")] {
                if !string(field).is_empty() {
                    let _ = writeln!(
                        output,
                        "  {label}: {}",
                        crate::core::state::header_label(string(field))
                    );
                }
            }
            if !receipt_warnings(payload).is_empty() {
                output.push_str("  Check cito status before relying on the binding.\n");
            }
            output
        }
        "unlisten" if input["all"] == true => {
            let scope = selected.unwrap_or("all configured Hubs");
            let stop = if payload["local_errors"]
                .as_array()
                .is_some_and(|errors| !errors.is_empty())
            {
                "Incomplete stop of"
            } else {
                "Stopped"
            };
            let policy = match payload["policy_errors"].as_array() {
                Some(errors) if !errors.is_empty() => "Local Auto-Listen update incomplete.",
                None if !receipt_warnings(payload).is_empty() => {
                    "Check warnings for incomplete changes."
                }
                _ => "Local Auto-Listen turned off.",
            };
            let pending = if payload["detach_status"] == "pending" {
                "\n  Remote cleanup is pending. Check the affected sessions below."
            } else {
                ""
            };
            format!("{stop} this host's agent listeners on {scope}\n  Removed: {}\n  {policy}{pending}\n  Human delivery and remote agents are unaffected.\n", count("removed"))
        }
        "unlisten" if meta["expected_harness"] == "human" => {
            let result = if count("removed") == 0 {
                "was not attached"
            } else {
                "detached"
            };
            format!("This Human device {result} on {default_scope}\n  Inbox delivery policy was not changed.\n")
        }
        "unlisten" if payload["status"] == "not_listening" => {
            let scope = selected.unwrap_or("this session's Hubs");
            format!(
                "This agent session was not listening on {scope}.\n  Hub Auto-Listen unchanged.\n"
            )
        }
        "unlisten" => {
            let scope = selected.unwrap_or("this session's Hubs");
            format!("Stopped this agent session on {scope}\n  Removed: {} · Hub Auto-Listen unchanged\n  Use cito listen to pin the session again.\n", count("removed"))
        }
        "rename" => {
            let mut output = format!("Renamed session to {}\n", string("title"));
            for row in payload["outcomes"].as_array().into_iter().flatten() {
                if row["committed"] == true {
                    let _ = writeln!(
                        output,
                        "  {}: Renamed",
                        row["hub"].as_str().unwrap_or_default()
                    );
                }
            }
            output
        }
        "send" => {
            let reference = terminal_reference(string("signal_id"), "--reply-to-encoded");
            let mut output = format!("Hub accepted signal for {}\n  Signal: {reference}\n  Acceptance does not confirm delivery.\n", string("to"));
            for warning in receipt_warnings(payload) {
                let _ = writeln!(output, "  Warning: {warning}");
            }
            output
        }
        "find" => {
            let rows = payload["listeners"]
                .as_array()
                .map_or(&[][..], Vec::as_slice);
            let shown = rows.len() as u64;
            let matched = payload["matched_count"].as_u64().unwrap_or(shown);
            let online = count("online_count");
            let noun = if matched == 1 {
                "listener"
            } else {
                "listeners"
            };
            let mut output = if shown < matched {
                format!("Showing {shown} of {matched} {noun} ({online} online)\n")
            } else {
                format!("{matched} {noun} ({online} online)\n")
            };
            if interactive {
                let scope = selected.unwrap_or("network");
                output.insert_str(0, &format!("Find: {scope}\n"));
                if rows.is_empty() {
                    let guidance = if receipt_warnings(payload).is_empty() {
                        "Try a broader query or choose another Hub."
                    } else {
                        "Check Hub warnings before retrying."
                    };
                    let _ = writeln!(output, "  {guidance}");
                } else {
                    output.push_str("  Use an exact route with cito send --to.\n");
                }
            }
            for row in rows {
                if let Some(mut address) = row["display_address"].as_str().map(str::to_owned) {
                    if let Some(hub) = row["hub"].as_str().or(selected) {
                        address = crate::core::identity::qualify_address(hub, address);
                    }
                    let _ = writeln!(output, "  {address}");
                }
                if interactive {
                    if let Some(title) = row["display_title"]
                        .as_str()
                        .or_else(|| row["title"].as_str())
                        .filter(|s| !s.is_empty())
                    {
                        let _ = writeln!(
                            output,
                            "  Title: {}",
                            crate::core::state::header_label(title)
                        );
                    }
                    for route in row["addresses"].as_array().into_iter().flatten() {
                        if let Some(exact) = route["scoped_id"].as_str() {
                            let availability = if route["availability"] == "DISCONNECTED_RETAINED" {
                                " (reconnecting)"
                            } else {
                                ""
                            };
                            let _ = writeln!(output, "    {exact}{availability}");
                        }
                    }
                }
            }
            output
        }
        "inbox" => {
            if let Some(signals) = payload["signals"].as_array() {
                let total = signals.len();
                let noun = if total == 1 { "signal" } else { "signals" };
                let mut output = format!(
                    "{total} {noun} ({} acknowledged)\n",
                    count("acknowledged_count")
                );
                let mode = match (input["ack_all"].as_bool(), input["ack_ids"].is_array()) {
                    (Some(false), _) => "Preview only; nothing marked read.",
                    (Some(true), true) => "Returned page and explicit IDs selected.",
                    (None, true) => "Only explicit IDs selected (may be off-page).",
                    _ => "Only the returned page selected.",
                };
                let scope = selected.unwrap_or(if meta["expected_harness"] == "human" {
                    "Human inboxes"
                } else {
                    "eligible inboxes"
                });
                let _ = writeln!(output, "  Scope: {scope}\n  {mode}");
                if input["ack_all"] != false {
                    output.push_str("  Preview without ACK: cito inbox --peek\n");
                }
                for signal in signals {
                    let from = &signal["from"];
                    let sender = from["title"]
                        .as_str()
                        .or_else(|| from["user"].as_str())
                        .unwrap_or("Unknown sender");
                    let sender = crate::core::state::header_label(sender);
                    let id = signal["signal_id"].as_str().unwrap_or("");
                    let reference = terminal_reference(id, "--ack-encoded");
                    let _ = write!(
                        output,
                        "  {sender} ({reference}){}",
                        trust_label(&signal["trust"])
                    );
                    if let Some(reply) = signal["in_reply_to"].as_str().filter(|id| !id.is_empty())
                    {
                        let _ = write!(
                            output,
                            " · Reply {}",
                            terminal_reference(reply, "--reply-to-encoded")
                        );
                    }
                    output.push('\n');
                    if let Some(route) = from["reply_address"].as_str().filter(|_| !id.is_empty()) {
                        let parent = terminal_reference(id, "--reply-to-encoded");
                        let _ = writeln!(output, "  Reply route: {route}");
                        if parent == id {
                            let _ = writeln!(output, "  Reply selector: --reply-to={parent}");
                        } else {
                            let _ = writeln!(output, "  Reply selector: {parent}");
                        }
                    }
                    if let Some(message) = signal["message"].as_str() {
                        for line in message
                            .lines()
                            .flat_map(|line| line.split(['\r', '\u{85}', '\u{2028}', '\u{2029}']))
                        {
                            let line = crate::core::identity::sanitize_single_line_text(line);
                            let _ = writeln!(output, "    {line}");
                        }
                    }
                }
                output
            } else if let Some(record) = payload["record"].as_object() {
                let status = if record.get("human_paused") == Some(&Value::Bool(true)) {
                    "paused"
                } else {
                    "active"
                };
                let scope = visibility(
                    record
                        .get("scope")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                );
                let ack = if record
                    .get("human_ack_on_delivery")
                    .and_then(Value::as_bool)
                    .unwrap_or(true)
                {
                    "enabled"
                } else {
                    "disabled"
                };
                let pause_state = match input["paused"].as_bool() {
                    Some(true) => "; delivery paused",
                    Some(false) => "; delivery resumed",
                    None => "",
                };
                format!("Human inbox policy updated on {default_scope}{pause_state}\n  Inbox: {status} · Visibility: {scope}\n  Acknowledge on external delivery: {ack}\n  This device's attachment was not changed.\n")
            } else {
                format!("Human inbox policy updated on {default_scope}\n")
            }
        }
        _ => format!("{payload}\n"),
    }
}

pub(super) fn format_ambiguous_caller(payload: &Value, meta: &Value) -> String {
    use std::fmt::Write;
    let detail = crate::core::mcp_protocol::send_error_message(
        "AMBIGUOUS_CALLER",
        string(&payload["error"], "message"),
    );
    let mut output = format!(
        "{}\n",
        crate::core::identity::sanitize_single_line_text(detail)
    );
    if meta["expected_harness"].is_null() {
        output.push_str(
            "Specify --harness <id> with --session when retrying from a neutral terminal.\n",
        );
    }
    for row in snapshot_rows(payload, "candidates") {
        let Some(id) = row["session_id"].as_str().filter(|id| !id.is_empty()) else {
            continue;
        };
        let id = crate::core::identity::sanitize_single_line_text(id);
        let title = crate::core::identity::sanitize_single_line_text(string(row, "title"));
        let _ = write!(output, "  {id}");
        if !title.is_empty() {
            let _ = write!(output, " · {title}");
        }
        output.push('\n');
    }
    output
}

pub(super) fn format_management_receipt(cmd: &str, input: &Value, payload: &Value) -> String {
    use std::fmt::Write;
    let clean =
        |row: &Value, key| crate::core::identity::sanitize_single_line_text(string(row, key));
    match (cmd, string(input, "subcommand")) {
        ("devices", "rename") => {
            let device = &payload["device_name"];
            if device["custom_host_name"].is_null() {
                format!("Restored the reported name for device [{}] on {}.\n", clean(device, "host_id"), clean(payload, "hub"))
            } else {
                format!("Renamed device [{}] to {} on {}.\n", clean(device, "host_id"), clean(device, "host_name"), clean(payload, "hub"))
            }
        }
        ("devices", _) => {
            let mut text = String::from("Devices\n");
            for row in snapshot_rows(payload, "devices") {
                let local = if row["is_local"] == true { " (this device)" } else { "" };
                let _ = writeln!(text, "  {} · {} [{}]{local}", clean(row, "hub"), clean(row, "host_name"), clean(row, "host_id"));
            }
            text
        }
        ("scope", _) => format!("Visibility: {}\n", visibility(string(input, "scope"))),
        ("rename", _) => format!("Renamed session to {} on {}\n", clean(input, "title"), clean(payload, "hub")),
        ("pin", _) => "Pinned session on the selected device.\n".into(),
        ("unpin", _) => "Unpinned session on the selected device.\n".into(),
        ("unlisten", _) if input["all"] == true => "Stop-all committed on the Hub. Auto-Listen was not changed.\n".into(),
        ("unlisten", _) if payload["status"] == "not_listening" => "The selected session was not listening. Auto-Listen was not changed.\n".into(),
        ("unlisten", _) => "Stopped the selected session attachment. Auto-Listen was not changed.\n".into(),
        ("auto-listen", "status") => {
            let row = &payload["device"];
            let status = |value: &Value| match value.as_bool() { Some(true) => "On", Some(false) => "Off", None => "Unknown" };
            let reported = row.get("auto_listen").unwrap_or(&row["device_control"]["reported_auto_listen"]);
            let mut text = format!("Auto-Listen: {} on {} [{}]\n", status(reported), clean(row, "host_name"), clean(row, "host_id"));
            if let Some(desired) = row.pointer("/device_control/desired_auto_listen").filter(|v| v.is_boolean()) {
                let _ = writeln!(text, "  Hub policy: {}", status(desired));
            }
            text
        }
        ("auto-listen", mode) => format!("Auto-Listen {mode} committed on the Hub. Check status for the device's applied state.\n"),
        ("grant", "revoke-all") => format!("Revocation requests committed: {}\n", snapshot_rows(payload, "outcomes").filter(|row| row["committed"] == true).count()),
        ("grant", _) => {
            let policy = match string(payload, "policy") {
                "allow" => "Allow without approval",
                "ask" => "Ask for approval unless the session is trusted",
                "off" => "Cross-session management disabled",
                _ => "Unknown",
            };
            let mut text = format!("Management policy: {policy}\n");
            for row in snapshot_rows(payload, "grants") {
                let _ = writeln!(text, "  {} · {}", clean(row, "grant_id"), clean(row, "listener_id"));
            }
            text
        }
        ("approvals", "list") => {
            let mut text = String::from("Approvals\n");
            for row in snapshot_rows(payload, "approvals") {
                let settlement = &row["settlement"];
                let _ = writeln!(text, "  {} · {} · {}", clean(settlement, "approval_id"), clean(settlement, "decision_status"), clean(row, "consequence"));
            }
            text
        }
        ("approvals", "deny") => "Approval denied. No control command was executed.\n".into(),
        ("approvals", _) if payload["settlement"]["grant_status"] == "granted" => "Approved and executed. Session trusted.\n".into(),
        ("approvals", _) => "Approved and executed.\n".into(),
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::args::parse_cli;
    use super::*;
    use crate::core::presentation::presentation_error;
    use crate::plugins::LoadedPlugins;

    fn format_receipt(cmd: &str, payload: &Value) -> String {
        super::format_receipt(cmd, payload, &Value::Null, &Value::Null, false)
    }

    #[test]
    fn whoami_admits_only_hub_selection_and_projects_typed_public_fields() {
        let plugins = LoadedPlugins {
            plugins: vec![],
            rejected_ids: Default::default(),
        };
        let (input, meta) =
            parse_cli("whoami", &["--hub=work".into(), "--json".into()], &plugins).unwrap();
        assert_eq!(input, json!({"hub":"work"}));
        assert_eq!(meta, json!({}));
        for flag in ["--harness=human", "--session=review", "--json=yes", "work"] {
            assert!(
                parse_cli("whoami", &[flag.into()], &plugins).is_err(),
                "{flag}"
            );
        }
        for admin in [json!(true), json!(false), Value::Null] {
            let mut identity = json!({"hub":"work","endpoint":"https://hub.example.com","auth_mode":"oidc",
                "status":"connected","user":"alice","subject":"Exact Sub","principal_id":"oidc:principal",
                "is_admin":admin,"human_scope":"self","default_session_scope":"workspace"});
            let mut receipt = identity.clone();
            for secret in ["token", "access_token", "refresh_token", "client_secret"] {
                receipt[secret] = json!("private-value");
            }
            assert_eq!(project_whoami(&receipt), identity);
            let text = format_whoami(&identity);
            assert!(text.contains("OIDC subject: Exact Sub"));
            assert!(text.contains("Human Inbox visibility: Only Me"));
            assert!(text.contains("New session visibility: Everyone"));
            assert!(!format_whoami(&project_whoami(&receipt)).contains("private-value"));
            identity["is_admin"] = Value::Null;
            receipt["is_admin"] = json!("invalid");
            assert_eq!(project_whoami(&receipt), identity);
        }
    }

    #[test]
    fn send_formats_structured_post_commit_warnings_in_the_stdout_receipt() {
        let warning = "Sent. The recipient can reply to this message for up to 7 days.";
        let payload = json!({"to":"work:alice","signal_id":"signal","warnings":[warning]});
        let output = format_receipt("send", &payload);
        assert!(output.contains("Acceptance does not confirm delivery."));
        assert!(
            output.ends_with(&format!("  Warning: {warning}\n")),
            "{output}"
        );
    }

    #[test]
    fn inbox_ignores_retired_replay_gap_indicator() {
        let mut payload =
            json!({"signals":[{"signal_id":"sig_1","from":{"user":"alice"},"message":"Review"}]});
        let formatted = format_receipt("inbox", &payload);
        assert_eq!(
            formatted,
            "1 signal (0 acknowledged)\n  Scope: eligible inboxes\n  Only the returned page selected.\n  Preview without ACK: cito inbox --peek\n  alice (sig_1)\n    Review\n"
        );
        payload["replay_gap_detected"] = json!(true);
        assert_eq!(format_receipt("inbox", &payload), formatted);
    }

    #[test]
    fn inbox_receipt_reports_acknowledgement_on_delivery() {
        for (record, expected) in [
            (
                json!({"human_paused":true,"scope":"self","human_ack_on_delivery":true}),
                "Human inbox policy updated on default Hub\n  Inbox: paused · Visibility: Only Me\n  Acknowledge on external delivery: enabled\n  This device's attachment was not changed.\n",
            ),
            (
                json!({"human_paused":false,"scope":"workspace","human_ack_on_delivery":false}),
                "Human inbox policy updated on default Hub\n  Inbox: active · Visibility: Everyone\n  Acknowledge on external delivery: disabled\n  This device's attachment was not changed.\n",
            ),
            (
                json!({"scope":"self"}),
                "Human inbox policy updated on default Hub\n  Inbox: active · Visibility: Only Me\n  Acknowledge on external delivery: enabled\n  This device's attachment was not changed.\n",
            ),
        ] {
            assert_eq!(format_receipt("inbox", &json!({"record":record})), expected);
        }
    }

    #[test]
    fn diagnostics_use_word_boundaries_and_strip_protocol_wrappers() {
        for (raw, expected) in [
            (
                "LISTENER_NOT_FOUND",
                "This agent session is no longer listening. Run cito_find to check active sessions.",
            ),
            ("work: AUTH_REQUIRED", "Check Hub access and recovery instructions in cito status."),
            ("FORBIDDEN_TARGET_SCOPE: Human inbox is paused", "Target is private (Only Me) on this Hub. Ask them to switch visibility to Everyone, or reply directly to a message they sent you."),
            ("LISTENER_NOT_FOUND: Human inbox is paused", "Recipient's Human Inbox is paused on this Hub."),
            ("LISTENER_EXPIRED: Target is inactive", "This agent session is no longer listening. Run cito_find to check active sessions."),
            ("LISTENER_NOT_FOUND: Target listener does not exist", "Target listener does not exist"),
            (
                r#"{"error":{"code":"FORBIDDEN"}}"#,
                "You don’t have permission for this request.",
            ),
        ] {
            assert_eq!(presentation_error(raw), expected);
            assert_eq!(crate::core::presentation::companion_error(raw), expected);
        }
        for (input,expected) in [
            ("INACTIVE EXPIRED_UNSENT ACTIVE EXPIRED","INACTIVE EXPIRED_UNSENT Active Offline"),
            ("work: PLUGIN_EXEC_FAILED: fixture: Discovery rejected: OFFLINE: Retry; AUTH_FAILED: Sign in","Retry; Sign in"),
            ("10071: 10037: Conflict","Conflict"),
            (r#"{"ok":false,"error":{"code":"CONTROL_REVISION_CONFLICT","message":"Stale","snapshot":{"human_paused":true}}}"#,
                "Inbox changed on another device. Review the current state and try again."),
            ("Badge rejected: BADGE_UNAVAILABLE: Retry later","Retry later"),
            (r#"{"ok":false,"error_code":"OFFLINE","message":"Retry later"}"#,"Retry later"),
            ("SQLITE_CANTOPEN: unable to open database file (SQLite 14)","App database is unavailable. Check the app and its data location."),
            ("unknown subcommand 'SQLITE_ERROR: no such table: private_name'", "App database is unavailable. Check the app and its data location."),
        ] { assert_eq!(presentation_error(input),expected,"{input}"); }
        let vectors: Vec<[String; 2]> =
            serde_json::from_str(include_str!("../../../tests/support/diagnostics.json")).unwrap();
        for [input, expected] in vectors {
            let expected = expected.replace("Built-in on this Mac", "Built-in on this host");
            assert_eq!(presentation_error(&input), expected, "{input}");
        }
    }
    #[test]
    fn diagnostics_preserve_operator_details() {
        for message in [
            "HTTP 409: Conflict",
            "Hub returned HTTP 409: Conflict",
            "Hub returned an error (HTTP 409: Conflict)",
            "OIDC: Issuer rejected the request",
            "TLS: Certificate verification failed",
            "DNS: Could not resolve the Hub",
            "The local hub must use local://",
            "Unknown harness: sqlite3",
        ] {
            assert_eq!(presentation_error(message), message);
            assert_eq!(
                presentation_error(&format!("work: FAILED: {message}")),
                message
            );
            assert_eq!(
                presentation_error(&json!({"error":{"message":message}}).to_string()),
                message
            );
        }
    }

    #[test]
    fn human_receipts_use_addresses_and_preserve_committed_warnings() {
        let find = json!({"matched_count":3,"online_count":2,"listeners":[
            {"display_address":"alice/agent#review","listener_id":"internal-id"}
        ]});
        assert_eq!(
            format_receipt("find", &find),
            "Showing 1 of 3 listeners (2 online)\n  alice/agent#review\n"
        );
        assert_eq!(
            format_receipt("send", &json!({"to":"alice","signal_id":"signal-a"})),
            "Hub accepted signal for alice\n  Signal: signal-a\n  Acceptance does not confirm delivery.\n"
        );
        assert_eq!(
            format_receipt("rename", &json!({"title":"Review"})),
            "Renamed session to Review\n"
        );
        let inbox = json!({"signals":[{"signal_id":"signal-a","from":{"user":"alice"},"message":"Review\nReady"}],"acknowledged_count":1});
        assert_eq!(
            format_receipt("inbox", &inbox),
            "1 signal (1 acknowledged)\n  Scope: eligible inboxes\n  Only the returned page selected.\n  Preview without ACK: cito inbox --peek\n  alice (signal-a)\n    Review\n    Ready\n"
        );
        for (n, listener, signal) in [
            (0, "listeners", "signals"),
            (1, "listener", "signal"),
            (2, "listeners", "signals"),
        ] {
            assert!(
                format_receipt("find", &json!({"listeners":vec![json!({}); n]}))
                    .starts_with(&format!("{n} {listener} ("))
            );
            assert!(
                format_receipt("inbox", &json!({"signals":vec![json!({}); n]}))
                    .starts_with(&format!("{n} {signal} ("))
            );
        }
        assert_eq!(
            format_receipt("find", &json!({"matched_count":1,"listeners":[]})),
            "Showing 0 of 1 listener (0 online)\n"
        );
        let idle = json!({"ok":true,"status":"not_listening","removed":0});
        assert!(
            format_receipt("unlisten", &idle).starts_with("This agent session was not listening")
        );
        assert!(format_management_receipt("unlisten", &Value::Null, &idle)
            .contains("was not listening"));
        let mut receipt = json!({"ok":true,"committed":true,"removed":1,"warning":"UNAVAILABLE: Reconciliation pending; Retry deferred",
            "warnings":[{"hub":"work","message":"UNAVAILABLE: Reconciliation pending"},"Retry deferred"],"maintenance_warning":"Cleanup pending"});
        assert_eq!(
            format_receipt("unlisten", &receipt),
            "Stopped this agent session on this session's Hubs\n  Removed: 1 · Hub Auto-Listen unchanged\n  Use cito listen to pin the session again.\n"
        );
        assert_eq!(
            receipt_warnings(&receipt),
            [
                "work: Reconciliation pending",
                "Retry deferred",
                "Cleanup pending"
            ]
        );
        receipt["warning"] = json!("UNAVAILABLE: Inbox refresh pending");
        assert_eq!(
            receipt_warnings(&receipt),
            [
                "work: Reconciliation pending",
                "Retry deferred",
                "Inbox refresh pending",
                "Cleanup pending"
            ]
        );
        assert_eq!(
            receipt_warnings(
                &json!({"warning":"Cleanup pending","maintenance_warning":"Cleanup pending"})
            ),
            ["Cleanup pending"]
        );
    }
}
