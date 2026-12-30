use super::{
    receipt::snapshot_rows,
    terminal::{switch_account_hint, trust_label},
};
use crate::core::presentation::{
    format_host_name_status, hub_auth_copy, hub_blocked_copy, hub_disabled, presentation_error,
};
use serde_json::{json, Value};

fn available_on(candidate: &Value, hub: &Value) -> bool {
    !candidate["listening_hubs"]
        .as_array()
        .is_some_and(|hubs| hubs.contains(hub))
}

pub(in crate::core) fn project_status(
    mut payload: Value,
    hub: Option<&Value>,
    configured_host_name: Option<&str>,
) -> Result<Value, String> {
    let host_trust = payload["settings"]["host_hub"]["trust"]
        .as_str()
        .map(str::to_owned);
    // An enabled profile rejected at admission, like a disabled profile, has
    // a Settings row but no routable slot. Include it for status reporting only.
    let configured = payload.pointer_mut("/settings/hubs").map(Value::take);
    if let (Some(Value::Array(configured)), Some(rows)) = (
        configured,
        payload.get_mut("hubs").and_then(Value::as_array_mut),
    ) {
        for mut row in configured {
            if rows.iter().any(|live| live["name"] == row["name"]) {
                continue;
            }
            if hub_disabled(&row) {
                row["status"] = json!("disabled");
                row["error"] = Value::Null;
            } else if row["status"] != "disconnected" {
                continue;
            }
            rows.push(row);
        }
    }
    payload
        .as_object_mut()
        .ok_or("Invalid status receipt")?
        .retain(|key, _| {
            matches!(
                key.as_str(),
                "op" | "status"
                    | "hub"
                    | "hubs"
                    | "listeners"
                    | "available"
                    | "discovery"
                    | "fleet"
                    | "directory_online_count"
                    | "harnesses"
            )
        });
    if let Some(hub) = hub {
        scope_status(&mut payload, hub)?;
    }
    if let Some(trust) = host_trust {
        payload["host_hub"] = json!({"trust":trust});
    }
    payload["host_name"] = crate::core::identity::host_name_status(configured_host_name, None);
    Ok(payload)
}

fn scope_status(payload: &mut Value, hub: &Value) -> Result<(), String> {
    let hubs = payload["hubs"]
        .as_array_mut()
        .ok_or("Invalid status receipt")?;
    hubs.retain(|row| &row["name"] == hub && !hub_disabled(row));
    if hubs.is_empty() {
        return Err(format!(
            "Unknown or disabled Hub: {}",
            hub.as_str().unwrap_or("")
        ));
    }
    payload
        .as_object_mut()
        .map(|m| m.remove("directory_online_count"));
    payload["hub"] = hub.clone();
    if let Some(listeners) = payload["listeners"].as_array_mut() {
        listeners.retain(|row| &row["hub"] == hub);
        payload["status"] = json!(if listeners.is_empty() {
            "idle"
        } else {
            "active"
        });
    }
    if let Some(available) = payload["available"].as_array_mut() {
        available.retain(|row| available_on(row, hub));
    }
    if let Some(remote) = payload["fleet"].as_array_mut() {
        remote.retain(|row| &row["hub"] == hub);
    }
    if let Some(discovery) = payload["discovery"].as_array_mut() {
        // Provider health is local to this daemon, not specific to a Hub.
        discovery.retain(|row| row["hub"].is_null() || &row["hub"] == hub);
    }
    Ok(())
}

fn cli_hub_hint<'a>(hub: &Value, hint: Option<&'a str>) -> Option<std::borrow::Cow<'a, str>> {
    let companion_hint = hint?;
    let name = hub["name"]
        .as_str()
        .filter(|name| crate::core::primitives::valid_saved_hub_name(name));
    let reason = hub["capabilities"]["auth_reason"]
        .as_str()
        .or_else(|| hub["auth_reason"].as_str());
    if let (Some(name), Some("oidc_sign_in")) = (name, reason) {
        #[cfg(target_os = "macos")]
        return Some(
            format!("Run cito login --hub {name}. macOS companion: {companion_hint}").into(),
        );
        #[cfg(not(target_os = "macos"))]
        return Some(
            format!("Run cito login --hub {name}. Add --headless if no browser is available.")
                .into(),
        );
    }
    #[cfg(target_os = "macos")]
    return Some(match (name, reason) {
        (Some(name), Some("oidc_role_denied")) => format!(
            "{} macOS companion: {companion_hint}",
            switch_account_hint(name)
        )
        .into(),
        _ => companion_hint.into(),
    });
    #[cfg(not(target_os = "macos"))]
    {
        let _ = companion_hint;
        Some(match (name, reason) {
            (Some(name), Some("oidc_role_denied")) => switch_account_hint(name).into(),
            (_, Some("token_missing" | "token_rejected")) => {
                "Check or replace the shared access token. Run cito setup --status to review your setup.".into()
            }
            _ => "Check the Hub authentication configuration. Run cito setup --status to review your setup.".into(),
        })
    }
}

pub fn format_status(payload: &Value) -> String {
    use std::fmt::Write;
    let mut text = String::new();
    let mut attention = false;
    for hub in snapshot_rows(payload, "hubs").filter(|hub| !hub_disabled(hub)) {
        let Some(name) = hub["name"]
            .as_str()
            .filter(|name| crate::core::primitives::valid_saved_hub_name(name))
        else {
            continue;
        };
        let (status, hint) = if hub["status"] == "auth_required" {
            let (status, hint) = hub_auth_copy(&hub["capabilities"]);
            (status, cli_hub_hint(hub, Some(hint)).unwrap_or_default())
        } else if hub["status"] == "connected"
            && hub["auth_mode"] == "oidc"
            && hub["human_scope"] == "self"
        {
            (
                "Human Inbox: Only Me",
                format!("Run cito inbox --hub {name} --everyone to let teammates start new chats.")
                    .into(),
            )
        } else {
            continue;
        };
        if !attention {
            text.push_str("ATTENTION\n");
            attention = true;
        }
        let _ = writeln!(text, "  {name}: {status} · {hint}");
    }
    if attention {
        text.push('\n');
    }
    let label = |row: &Value| {
        payload["harnesses"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|p| p["id"] == row["harness"])
            .and_then(|p| p["display_name"].as_str())
            .unwrap_or_else(|| row["harness"].as_str().unwrap_or("Agent"))
            .to_owned()
    };
    let hub_label = payload["hub"]
        .as_str()
        .map_or_else(|| " (This host)".into(), |hub| format!(" ({hub})"));
    let _ = writeln!(text, "LISTENING AGENT SESSIONS{hub_label}");
    let mut listeners = payload["listeners"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| {
            r["harness"] != "human" && (payload["hub"].is_null() || r["hub"] == payload["hub"])
        })
        .peekable();
    if listeners.peek().is_none() {
        let _ = writeln!(text, "  (none)");
    }
    for row in listeners {
        let _ = writeln!(
            text,
            "  {} · {} · {}",
            label(row),
            crate::core::state::header_label(row["title"].as_str().unwrap_or("Session")),
            row["display_address"].as_str().unwrap_or("")
        );
    }
    let _ = writeln!(text, "AVAILABLE SESSIONS{hub_label}");
    let mut available = payload["available"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|candidate| available_on(candidate, &payload["hub"]))
        .take(8)
        .peekable();
    if available.peek().is_none() {
        let _ = writeln!(text, "  (none)");
    }
    let home = crate::core::plugins::system_home_dir();
    let home_basename = std::path::Path::new(&home)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    let user = payload["hubs"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|hub| hub["name"] == payload["hub"])
        .and_then(|hub| hub["user"].as_str())
        .unwrap_or("");
    for row in available {
        let app = label(row);
        let title = row["title"].as_str().unwrap_or("").trim();
        let harness = row["harness"].as_str().unwrap_or("");
        let compact_id;
        let title = if title.is_empty()
            || crate::core::registration::available_session_uses_title_fallback(
                row,
                user,
                home_basename,
            )
            || (row["custom_title"] != true
                && (title.eq_ignore_ascii_case(&app) || title.eq_ignore_ascii_case(harness)))
        {
            compact_id = row["session_id"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(8)
                .collect::<String>();
            compact_id.as_str()
        } else {
            title
        };
        let cwd = row["cwd"].as_str().unwrap_or("");
        let compact_cwd = std::path::Path::new(cwd)
            .strip_prefix(&home)
            .ok()
            .map(|path| {
                if path.as_os_str().is_empty() {
                    "~".into()
                } else {
                    format!("~/{}", path.display())
                }
            });
        let _ = writeln!(
            text,
            "  {} · {} · {}{}",
            app,
            crate::core::state::header_label(title),
            crate::core::identity::sanitize_single_line_text(compact_cwd.as_deref().unwrap_or(cwd)),
            if row["needs_reload"] == true {
                " · Reload the app integration to listen"
            } else {
                ""
            }
        );
    }
    let _ = writeln!(text, "HUMAN INBOXES");
    for hub in payload["hubs"].as_array().into_iter().flatten() {
        let device = payload["listeners"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|r| r["harness"] == "human" && r["hub"] == hub["name"]);
        let blocked = hub_blocked_copy(hub);
        let status = if let Some((status, _)) = blocked {
            status
        } else if hub["human_state_status"] == "unknown" {
            "Unknown"
        } else if hub["human_paused"] == true {
            "Paused"
        } else {
            match hub["human_availability"].as_str() {
                Some("ACTIVE") => "Active",
                Some("DISCONNECTED_RETAINED") => "Reconnecting",
                _ => "Unavailable",
            }
        };
        let _ = write!(
            text,
            "  {} · {status}",
            hub["name"].as_str().unwrap_or("Hub")
        );
        // The device attachment is separate from the Hub's inbox readiness.
        if !hub_disabled(hub) {
            let _ = write!(
                text,
                " · This device {}",
                if device { "attached" } else { "detached" }
            );
            if hub["human_state_status"] == "stale" {
                text.push_str(" · Cached state");
            }
            if let Some(hint) = cli_hub_hint(hub, blocked.and_then(|(_, hint)| hint)) {
                let _ = write!(text, " · {hint}");
            }
        }
        text.push('\n');
    }
    let _ = writeln!(text, "HUBS");
    for hub in payload["hubs"].as_array().into_iter().flatten() {
        let blocked = hub_blocked_copy(hub);
        let status =
            blocked
                .map(|(status, _)| status)
                .unwrap_or_else(|| match hub["status"].as_str() {
                    Some("connected") => "Connected",
                    Some("connecting") => "Connecting",
                    _ => "Unavailable",
                });
        let _ = write!(
            text,
            "  {} · {status}",
            hub["name"].as_str().unwrap_or("Hub")
        );
        let hint = cli_hub_hint(hub, blocked.and_then(|(_, hint)| hint));
        if hint.is_none() && !hub_disabled(hub) {
            if let Some(raw) = hub["error"].as_str() {
                let error = presentation_error(raw);
                if !error.trim().is_empty() {
                    let _ = write!(text, " · {error}");
                }
            }
        }
        let _ = write!(text, "{}", trust_label(&hub["trust"]));
        if let Some(on) = hub["auto_listen"].as_bool().filter(|_| !hub_disabled(hub)) {
            let _ = write!(text, " · Auto-Listen: {}", if on { "on" } else { "off" });
        }
        if hub["status"] == "connected"
            && !hub_disabled(hub)
            && hub["capabilities"]["auth_valid"] != false
        {
            if let Some(admin) = hub["can_configure_hub"].as_bool() {
                let _ = write!(
                    text,
                    " · Hub administrator: {}",
                    if admin { "yes" } else { "no" }
                );
            }
        }
        if let Some(hint) = hint {
            let _ = write!(text, " · {hint}");
        }
        text.push('\n');
        if hub["status"] == "disconnected" && !hub_disabled(hub) {
            #[cfg(target_os = "macos")]
            text.push_str("  Check this Hub in Settings → Hubs & Network.\n");
            #[cfg(not(target_os = "macos"))]
            text.push_str("  Check the Hub URL and network connection. Run cito setup --status to review your setup.\n");
        }
    }
    let sharing = trust_label(&payload["host_hub"]["trust"]);
    if !sharing.is_empty() {
        let _ = writeln!(text, "  Local Hub HTTP ingress{sharing}");
    }
    if let Some(host) = payload.get("host_name") {
        text.push('\n');
        text.push_str(&format_host_name_status(host));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_attention_lists_only_actionable_hubs() {
        let payload = json!({"hubs":[
            {"name":"personal","status":"auth_required","auth_mode":"oidc","capabilities":{"auth_reason":"oidc_sign_in"}},
            {"name":"work","status":"connected","auth_mode":"oidc","human_scope":"self"},
            {"name":"public","status":"connected","auth_mode":"oidc","human_scope":"workspace"},
            {"name":"stale","status":"disconnected","auth_mode":"oidc","human_scope":"self"},
            {"name":"disabled","enabled":false,"status":"auth_required","capabilities":{"auth_reason":"oidc_role_denied"}},
            {"name":"legacy","status":"connected","auth_mode":"token","human_scope":"self"}
        ]});
        let output = format_status(&payload);
        let attention = output.split_once("\n\n").unwrap().0;
        assert!(attention.starts_with("ATTENTION\n"), "{output}");
        assert!(attention.contains("cito login --hub personal."), "{output}");
        assert!(
            attention.contains("cito inbox --hub work --everyone"),
            "{output}"
        );
        assert_eq!(attention.lines().count(), 3, "{attention}");
        let scoped = project_status(payload, Some(&json!("public")), None).unwrap();
        assert!(!format_status(&scoped).contains("ATTENTION"));
    }

    #[test]
    fn status_projects_only_cli_fields_and_scopes_hub_rows() {
        let payload = json!({
            "hub":"local", "status":"active",
            "hubs":[{"name":"local"},{"name":"work"}],
            "listeners":[{"hub":"local"}],
            "available":[{"listening_hubs":["work"]},{"listening_hubs":["local"]}],
            "fleet":[{"hub":"local"},{"hub":"work"}],
            "discovery":[{"harness":"editor","status":"scanning"},
                         {"harness":"editor","hub":"local"},
                         {"harness":"editor","hub":"work"}],
            "settings":{"host_hub":{"token":"secret","invite_command":"join --token secret"}},
            "activity":[{"message":"A private message"}], "activity_query":"private",
            "directory_online_count":4
        });
        let unscoped = project_status(payload.clone(), None, None).unwrap();
        assert!(unscoped.get("settings").is_none());
        assert!(unscoped.get("activity").is_none());
        assert!(unscoped.get("activity_query").is_none());
        assert_eq!(unscoped["directory_online_count"], 4);
        assert_eq!(unscoped["fleet"], payload["fleet"]);
        assert_eq!(unscoped["discovery"], payload["discovery"]);
        assert_eq!(
            project_status(payload, Some(&json!("work")), None).unwrap(),
            json!({
                "host_name": unscoped["host_name"],
                "hub":"work", "status":"idle", "hubs":[{"name":"work"}],
                "listeners":[], "available":[{"listening_hubs":["local"]}],
                "fleet":[{"hub":"work"}],
                "discovery":[{"harness":"editor","status":"scanning"},
                             {"harness":"editor","hub":"work"}]
            })
        );
    }

    #[test]
    fn status_formats_readable_available_sessions_for_the_selected_hub() {
        let home = crate::core::plugins::system_home_dir();
        let output = format_status(&json!({
            "hub":"work", "harnesses":[{"id":"editor","display_name":"Editor"}],
            "listeners":[
                {"harness":"human","hub":"work"},
                {"harness":"editor","hub":"work","title":"On work","display_address":"work:alice/editor#abcd"},
                {"harness":"editor","hub":"personal","title":"On personal"}
            ],
            "available":[
                {"harness":"editor","title":"Review routing","session_id":"visible-id","cwd":format!("{home}/service"),"listening_hubs":["personal"]},
                {"harness":"editor","title":"Session","session_id":"baadf00d-cafe-47b1-beca-238e0bd64e9d","cwd":format!("{home}-other/service"),"needs_reload":true},
                {"harness":"editor","title":"Editor","session_id":"pid-24","cwd":home},
                {"harness":"editor","title":"Already listening","listening_hubs":["work"]}
            ]
        }));
        assert_eq!(
            output,
            format!("LISTENING AGENT SESSIONS (work)\n  Editor · On work · work:alice/editor#abcd\nAVAILABLE SESSIONS (work)\n  Editor · Review routing · ~/service\n  Editor · baadf00d · {home}-other/service · Reload the app integration to listen\n  Editor · pid-24 · ~\nHUMAN INBOXES\nHUBS\n")
        );
        let empty = format_status(&json!({"hub":"work","available":[{"listening_hubs":["work"]}]}));
        assert!(empty.starts_with(
            "LISTENING AGENT SESSIONS (work)\n  (none)\nAVAILABLE SESSIONS (work)\n  (none)\n"
        ));
    }

    #[test]
    fn status_caps_available_sessions_after_excluding_target_hub_listeners() {
        let available: Vec<_> = (0..17)
            .map(|i| {
                json!({"title":format!("Candidate {i:02}"),"harness":"editor",
                "listening_hubs":[if i < 8 { "work" } else { "personal" }]})
            })
            .collect();
        let payload = json!({"hub":"personal","available":available});
        for (hub, first) in [("personal", 0), ("work", 8)] {
            let mut payload = payload.clone();
            payload["hub"] = json!(hub);
            let output = format_status(&payload);
            for i in 0..17 {
                assert_eq!(
                    output.contains(&format!("Candidate {i:02}")),
                    (first..first + 8).contains(&i),
                    "{output}"
                );
            }
        }
    }

    #[test]
    fn status_auth_and_disabled_override_cached_inbox_state() {
        let output = format_status(&json!({"hubs":[
            {"name":"personal","auth_mode":"token","status":"auth_required","human_state_status":"stale",
                "capabilities":{"auth_reason":"token_rejected"},
                "human_availability":"ACTIVE","error":"UNAUTHORIZED: bearer token required"},
            {"name":"work","auth_mode":"oidc","status":"auth_required","human_state_status":"stale",
                "capabilities":{"auth_reason":"oidc_role_denied"},"human_paused":true},
            {"name":"studio","auth_mode":"none","status":"auth_required",
                "capabilities":{"auth_reason":"anonymous_rejected"},"error":"invalid_grant"},
            {"name":"offline","status":"disconnected","human_availability":"ACTIVE"},
            {"name":"duplicate","status":"disconnected","error":"INVALID_INPUT: Hub URL is already configured under 'personal'."},
            {"name":"empty","status":"disconnected","error":"FAILED: "},
            {"name":"local","enabled":false,"status":"auth_required","human_state_status":"stale",
                "error":"UNAUTHORIZED: Stale diagnostic"}
        ]}));
        let (inboxes, hubs) = output.split_once("HUBS\n").unwrap();
        for section in [inboxes, hubs] {
            assert!(
                section.contains("personal · Access token required"),
                "{section}"
            );
            assert!(
                section.contains("Check or replace the shared access token"),
                "{section}"
            );
            assert!(
                section.contains("work · Account lacks the required Hub role"),
                "{section}"
            );
            assert!(
                section.contains("cito login --hub work --switch-account"),
                "{section}"
            );
            assert!(
                section.contains("studio · Authentication required"),
                "{section}"
            );
            #[cfg(target_os = "macos")]
            {
                assert!(
                    section.contains("check Access in Settings → Hubs & Network"),
                    "{section}"
                );
                assert!(
                    section.contains("macOS companion: Choose Switch Account in Cito."),
                    "{section}"
                );
            }
            #[cfg(not(target_os = "macos"))]
            {
                assert!(!section.contains("Settings → Hubs & Network"), "{section}");
                assert!(!section.contains("macOS companion"), "{section}");
                assert!(
                    section.contains("Check the Hub authentication configuration"),
                    "{section}"
                );
            }
            assert!(section.contains("offline · Hub unavailable"), "{section}");
            assert!(section.contains("local · Disabled\n"), "{section}");
        }
        assert!(hubs.contains(
            "duplicate · Hub unavailable · Hub URL is already configured under 'personal'.\n"
        ));
        #[cfg(target_os = "macos")]
        assert!(
            hubs.contains("Check this Hub in Settings → Hubs & Network."),
            "{hubs}"
        );
        #[cfg(not(target_os = "macos"))]
        assert!(
            hubs.contains("Check the Hub URL and network connection. Run cito setup --status"),
            "{hubs}"
        );
        for name in ["offline", "empty"] {
            assert!(hubs.contains(&format!("{name} · Hub unavailable\n")));
        }
        for absent in [
            "bearer token required",
            "Sign-in required",
            "invalid_grant",
            "Paused",
            "Stale diagnostic",
        ] {
            assert!(!output.contains(absent), "{output}");
        }
    }
}
