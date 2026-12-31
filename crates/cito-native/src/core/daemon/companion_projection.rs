use crate::core::{
    identity::string,
    presentation::{companion_error, hub_blocked_copy, hub_disabled},
    registration::distinct_label,
};
use serde_json::{json, Value};
use std::{borrow::Cow, collections::HashMap, path::Path};

pub(super) fn correlate_receipt(
    frame: &mut Value,
    action: &Value,
    hub: Option<&str>,
    authority: Value,
) {
    if let Some(error) = frame["error"].as_str() {
        let code = crate::core::http_boundary::coded_error(error).0;
        if matches!(
            code,
            "STALE_GENERATION" | "CHANNEL_AUTHORITY_MISMATCH" | "CONTROL_REVISION_CONFLICT"
        ) || (code == "UNSUPPORTED" && action["op"] == "set_device_host_name")
        {
            frame["error_code"] = json!(code);
            if frame["committed"].is_null() {
                frame["committed"] = json!(false);
            }
        }
    }
    let mut target = serde_json::Map::new();
    if let Some(hub) = hub.filter(|hub| !hub.is_empty()) {
        target.insert("hub".into(), json!(hub));
    }
    // Copy only correlation fields, never credentials, message text, or config.
    for key in [
        "action",
        "channel_id",
        "harness",
        "session_id",
        "listener_id",
        "signal_id",
        "scoped_id",
        "to",
        "in_reply_to",
        "scope",
        "name",
        "original_name",
        "port",
    ] {
        if let Some(value) = action.get(key).filter(|v| v.is_string() || v.is_u64()) {
            target.insert(key.into(), value.clone());
        }
    }
    if action["op"] == "control" {
        let command = &action["command"];
        for key in ["kind", "action", "host_id", "listener_id", "device"] {
            if let Some(value) = command[key].as_str() {
                target.insert(key.into(), json!(value));
            }
        }
    } else if matches!(
        action["op"].as_str(),
        Some("set_device_host_name" | "unlisten_all")
    ) {
        let host = if action["op"] == "unlisten_all" {
            &action["expected_stop"]["host_id"]
        } else {
            &action["host_id"]
        };
        if let Some(host) = host.as_str() {
            target.insert("host_id".into(), json!(host));
        }
    } else if action["op"] == "approval_decide" {
        if let Some(id) = action["approval_id"].as_str() {
            target.insert("approval_id".into(), json!(id));
        }
    }
    if action["op"] == "set_human_device" && action["attach"].is_boolean() {
        target.insert("attach".into(), action["attach"].clone());
    }
    frame["operation"] = action["op"].clone();
    frame["target"] = Value::Object(target);
    // A stale completion may describe its origin, but must not be applied as
    // a receipt of the currently mounted authority.
    let authority = if authority.is_object() {
        Value::Object(
            [
                "hub",
                "endpoint",
                "principal_id",
                "auth_mode",
                "epoch",
                "instance",
            ]
            .into_iter()
            .filter_map(|key| {
                authority
                    .get(key)
                    .filter(|v| v.is_string() || v.is_u64())
                    .map(|v| (key.into(), v.clone()))
            })
            .collect(),
        )
    } else {
        Value::Null
    };
    if frame["authority_changed"] == true {
        frame["origin_authority"] = authority;
        frame["receipt_authority"] = Value::Null;
    } else {
        frame["receipt_authority"] = authority;
    }
}

// Legacy action receipts do not carry a sampled Hub capability row.
pub(super) fn diagnostic(raw: &str, auth_mode: Option<&str>) -> String {
    // Hub status and auth_reason take precedence in hub_diagnostic. Older
    // receipts can carry the OAuth error code itself, not a phrase to search for.
    if raw.trim() == "invalid_grant" {
        return "Sign in to this Hub again in Cito.".into();
    }
    let message = companion_error(raw);
    let lower = message.to_ascii_lowercase();
    let words: Vec<_> = lower
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|word| !word.is_empty())
        .collect();
    if words
        .windows(3)
        .any(|w| w == ["bearer", "token", "required"])
    {
        return match auth_mode {
            Some("oidc") => "Sign in to this Hub in Cito.",
            Some("token") => "Check the shared access token in Settings → Hubs & Network.",
            _ => "Check the Hub access settings in Settings → Hubs & Network.",
        }
        .into();
    }
    message
}

fn diagnostics(row: &mut Value, keys: &[&str]) {
    for key in keys {
        if let Some(raw) = row[*key].as_str() {
            row[*key] = json!(diagnostic(raw, row["auth_mode"].as_str()));
        }
    }
}

fn hub_diagnostic(hub: &mut Value) {
    match hub_blocked_copy(hub) {
        Some((title, Some(hint))) => hub["error"] = json!(format!("{title}. {hint}")),
        Some(_) if hub_disabled(hub) => hub["error"] = Value::Null,
        Some((title, None)) => {
            let detail = hub["error"]
                .as_str()
                .map(|raw| diagnostic(raw, hub["auth_mode"].as_str()))
                .filter(|text| !text.trim().is_empty())
                .unwrap_or_else(|| format!("{title}."));
            hub["error"] = json!(detail);
        }
        None => diagnostics(hub, &["error"]),
    }
}

fn rows<'a>(frame: &'a mut Value, key: &str) -> impl Iterator<Item = &'a mut Value> {
    frame
        .get_mut(key)
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
}

fn basename(path: &Path) -> &str {
    path.file_name()
        .and_then(|part| part.to_str())
        .unwrap_or_default()
}

pub(super) struct NodeLabels<'a> {
    process_home: &'a str,
}

impl<'a> NodeLabels<'a> {
    pub(super) fn new(process_home: &'a Path) -> Self {
        Self {
            process_home: basename(process_home),
        }
    }

    pub(super) fn title<'r>(
        &self,
        row: &'r Value,
        user: &str,
        is_self: bool,
    ) -> Option<Cow<'r, str>> {
        let title = string(row, "title");
        if row["custom_title"] == true {
            Some(title.into())
        } else if row["harness"] == "human" {
            let suffix = if is_self { " (You)" } else { "" };
            Some(format!("@{user}{suffix}").into())
        } else if title.trim().is_empty() {
            let fallback = crate::support::session_title(row, string(row, "about"));
            (!fallback.is_empty()).then_some(Cow::Borrowed(fallback))
        } else {
            Some(title.into())
        }
    }

    pub(super) fn directory_candidate(
        row: crate::core::session_activity::LocalDirectoryCandidate<'_>,
    ) -> Value {
        let title = row
            .custom_title
            .as_deref()
            .unwrap_or(if row.title.is_empty() {
                row.harness_label
            } else {
                row.title
            });
        json!({"harness":row.harness,"harness_label":row.harness_label,"session_id":row.session_id,"title":title,
            "custom_title":row.custom_title.is_some(),"cwd":row.cwd,"repo":row.repo,"branch":row.branch,
            "hub":row.hub,"endpoint_pid":row.endpoint_pid,
            "hub_ready":row.hub_ready,"endpoint_ready":row.endpoint_ready,"ready_to_listen":row.ready_to_listen(),
            "listen_readiness":row.listen_readiness().wire(),
            "needs_reload":row.needs_reload,"reload_command":row.reload_command,"last_active_ms":row.last_active_ms})
    }

    fn node_presentation(&self, row: &mut Value, user: &str) {
        let title = string(row, "title");
        let displayed = self.title(row, user, row["is_self_principal"] == true);
        let display_about = distinct_label(string(row, "about"), title, user, self.process_home)
            .filter(|about| {
                about.to_lowercase()
                    != displayed
                        .as_deref()
                        .unwrap_or_default()
                        .trim()
                        .to_lowercase()
            });
        let use_app_title = displayed.is_none();
        let human = row["harness"] == "human" && row["custom_title"] != true;
        let shown = json!(displayed.filter(|display| human || *display != title));
        let description = json!(display_about);
        if !shown.is_null() {
            row["display_title"] = shown;
        }
        if use_app_title {
            row["use_app_title"] = json!(true);
        }
        // A Directory search may already have selected a match window.
        if row.get("display_about").is_none() && !description.is_null() {
            row["display_about"] = description;
        }
    }
}

/// Project human-readable fields on the local companion wire, without changing
/// the raw titles or the daemon's HTTP/MCP responses and stored state.
pub fn project_companion_frame(frame: &mut Value, process_home: &Path) {
    let labels = NodeLabels::new(process_home);
    diagnostics(frame, &["warning", "maintenance_warning"]);
    if frame["op"] == "channel_test_result" {
        // Keep the wire diagnostic verbatim; the companion displays detail first.
        if let Some(raw) = frame["detail"].as_str().or_else(|| frame["error"].as_str()) {
            frame["detail"] = json!(diagnostic(raw, None));
        }
    } else if frame["op"] == "composer_result" && frame["error"].is_string() {
        let raw = string(frame, "error");
        let (code, detail) = crate::core::http_boundary::coded_error(raw);
        let message = crate::core::mcp_protocol::send_error_message(code, detail.trim());
        frame["error"] = json!(if message == detail.trim() {
            diagnostic(raw, None)
        } else {
            message.to_owned()
        });
    } else {
        diagnostics(frame, &["error"]);
    }
    for row in rows(frame, "discovery") {
        diagnostics(row, &["error"]);
    }
    let hub_users: HashMap<_, _> = rows(frame, "hubs")
        .map(|hub| {
            hub_diagnostic(hub);
            (
                string(hub, "name").to_owned(),
                hub["user"].as_str().unwrap_or("local").to_owned(),
            )
        })
        .collect();
    if let Some(settings) = frame
        .get_mut("settings")
        .filter(|settings| settings.is_object())
    {
        diagnostics(settings, &["channel_inventory_error"]);
        if let Some(host) = settings.get_mut("host_hub") {
            if host["action_error"].is_string() {
                // `error` on the legacy settings response is not evidence that
                // the listener failed. Keep the action diagnostic independently.
                host["error"] = Value::Null;
            }
            diagnostics(host, &["error", "action_error"]);
        }
        for hub in rows(settings, "hubs") {
            hub_diagnostic(hub);
        }
        for app in rows(settings, "apps") {
            diagnostics(app, &["detail"]);
        }
        for channel in rows(settings, "channels") {
            diagnostics(channel, &["detail"]);
        }
    }
    for row in rows(frame, "listeners") {
        let user = [
            row["user"].as_str(),
            row["owner_user"].as_str(),
            hub_users.get(string(row, "hub")).map(String::as_str),
        ]
        .into_iter()
        .flatten()
        .find(|user| !user.is_empty())
        .unwrap_or("local")
        .to_owned();
        labels.node_presentation(row, &user);
    }
    for key in ["peers", "fleet"] {
        for row in rows(frame, key) {
            let user = string(row, "user").to_owned();
            labels.node_presentation(row, &user);
        }
    }
    for item in rows(frame, "activity") {
        item["display_from_title"] = json!(distinct_label(
            string(item, "from_title"),
            "",
            string(item, "from_user"),
            labels.process_home
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_diagnostics_use_structured_rejection_on_both_row_lists() {
        let hubs = json!([
            {"status":"auth_required","auth_mode":"none","error":"UNAUTHORIZED: bearer token required",
                "capabilities":{"auth_reason":"anonymous_rejected"}},
            {"status":"auth_required","auth_mode":"oidc","capabilities":{"auth_reason":"oidc_role_denied"}},
            {"status":"disconnected","enabled":true},
            {"status":"disconnected","error":"FAILED: "},
            {"status":"disconnected","error":"INVALID_INPUT: Hub URL is already configured under 'personal'."},
            {"status":"disabled","enabled":false,"error":"invalid_grant"}
        ]);
        let mut frame = json!({"hubs":hubs,"settings":{"hubs":hubs}});
        project_companion_frame(&mut frame, Path::new("/home/alice"));
        assert_eq!(frame["hubs"], frame["settings"]["hubs"]);
        for (index, error) in [
            json!("Authentication required. This Hub requires authentication — check Access in Settings → Hubs & Network."),
            json!("Account lacks the required Hub role. Choose Switch Account in Cito."),
            json!("Hub unavailable."),
            json!("Hub unavailable."),
            json!("Hub URL is already configured under 'personal'."),
            Value::Null,
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(frame["hubs"][index]["error"], error);
            assert_eq!(frame["hubs"][index]["capabilities"], hubs[index]["capabilities"]);
        }
    }

    #[test]
    fn hub_named_invalid_grant_does_not_turn_profile_errors_into_sign_in_requests() {
        let error = "INVALID_INPUT: Hub URL is already configured under 'invalid_grant'.";
        let hub = json!({"name":"invalid_grant","status":"disconnected","auth_mode":"oidc","error":error});
        let mut frame =
            json!({"op":"settings","error":error,"hubs":[hub],"settings":{"hubs":[hub]}});
        project_companion_frame(&mut frame, Path::new("/home/alice"));
        let detail = "Hub URL is already configured under 'invalid_grant'.";
        assert_eq!(frame["error"], detail);
        assert_eq!(frame["hubs"][0]["error"], detail);
        assert_eq!(frame["settings"]["hubs"], frame["hubs"]);
    }

    #[test]
    fn metadata_free_agents_retain_address_and_fallback_provenance() {
        let rows = json!([
            {"harness":"agent","title":"","about":"","cwd":"","repo":"","display_address":"alice/agent#b47c"},
            {"harness":"agent","title":"","repo":"acme/service"},
            {"harness":"agent","title":"Agent","custom_title":true}
        ]);
        let mut frame = json!({"fleet":rows,"peers":rows,"listeners":rows});
        project_companion_frame(&mut frame, Path::new("/home/alice"));
        for key in ["fleet", "peers", "listeners"] {
            let projected = &frame[key];
            assert_eq!(projected[0]["use_app_title"], true);
            assert_eq!(projected[0]["display_address"], rows[0]["display_address"]);
            assert_eq!(projected[0]["title"], "");
            assert_eq!(projected[1]["display_title"], "service");
            assert_eq!(projected[2], rows[2]);
        }
    }

    #[test]
    fn directory_presentation_names_humans_and_preserves_search_snippets() {
        let mut frame = json!({"op":"directory","peers":[
            {"harness":"human","user":"alice","title":"Human","is_self_principal":true},
            {"harness":"human","user":"bob","title":"Human","is_self_principal":false,
                "about":"Long description with a useful match","display_about":"…a useful match"},
            {"harness":"human","user":"bob","title":"Office","custom_title":true},
        ]});
        project_companion_frame(&mut frame, Path::new("/home/alice"));
        assert_eq!(frame["peers"][0]["display_title"], "@alice (You)");
        assert_eq!(frame["peers"][1]["display_title"], "@bob");
        assert_eq!(frame["peers"][1]["display_about"], "…a useful match");
        assert_eq!(
            frame["peers"][1]["about"],
            "Long description with a useful match"
        );
        assert_eq!(frame["peers"][2]["title"], "Office");
        assert!(frame["peers"][2].get("display_title").is_none());
    }
}
