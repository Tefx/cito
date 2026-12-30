use crate::core::{
    management::{DecisionStatus, SettlementStatus},
    presentation::{envelope_error_code, presentation_error},
};
use serde_json::{json, Value};

pub(super) fn receipt_warnings(payload: &Value) -> Vec<String> {
    let mut warnings = Vec::new();
    let mut push = |hub: Option<&str>, raw: &str| {
        let message = presentation_error(raw);
        if !message.is_empty() {
            let warning = match hub {
                Some(hub) => format!("{hub}: {message}"),
                None => message,
            };
            if !warnings.contains(&warning) {
                warnings.push(warning);
            }
        }
    };
    let mut details = Vec::new();
    for row in payload["warnings"].as_array().into_iter().flatten() {
        if let Some(message) = row.as_str().or_else(|| row["message"].as_str()) {
            details.push(message);
            push(row["hub"].as_str(), message);
        }
    }
    // Legacy receipts may repeat the detail messages as a single aggregate.
    if let Some(warning) = payload["warning"].as_str() {
        if warning != details.join("; ") {
            push(None, warning);
        }
    }
    if let Some(warning) = payload["maintenance_warning"].as_str() {
        push(None, warning);
    }
    warnings
}

pub(super) fn snapshot_rows<'a>(snapshot: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    snapshot[key].as_array().into_iter().flatten()
}

pub(super) fn approval_required(payload: &Value) -> Option<Value> {
    let settlement = payload.get("settlement").unwrap_or(payload);
    let (id, expires) = if payload["status"] == "approval_required" {
        (
            payload["approval_id"].as_str()?,
            payload["expires_at"].as_i64()?,
        )
    } else {
        if settlement["decision_status"] != "pending" {
            return None;
        }
        let status = serde_json::from_value::<SettlementStatus>(settlement.clone()).ok()?;
        if status.decision_status != DecisionStatus::Pending {
            return None;
        }
        (settlement["approval_id"].as_str()?, status.expires_at_ms)
    };
    Some(
        json!({"ok":false,"status":"approval_required","error_code":"APPROVAL_REQUIRED","approval_id":id,"expires_at":expires}),
    )
}

pub(super) fn cli_settlement(mut payload: Value) -> (Value, u8) {
    if let Some(mut approval) = approval_required(&payload) {
        for field in ["hub", "committed", "settlement"] {
            if let Some(value) = payload.get(field) {
                approval[field] = value.clone();
            }
        }
        return (approval, 2);
    }
    let pending_outcome = snapshot_rows(&payload, "outcomes").find_map(approval_required);
    if let Some(Value::Object(fields)) = pending_outcome {
        payload.as_object_mut().unwrap().extend(fields);
        return (payload, 2);
    }
    let exit = u8::from(
        payload["ok"] == false
            || envelope_error_code(&payload) == Some("AMBIGUOUS_CALLER")
            || payload["settlement"]["execution_status"] == "superseded",
    );
    (payload, exit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_hub_settlement_maps_to_exit_two_without_hiding_partial_commits() {
        use crate::core::{
            hub::{HubEngine, TestDirectory},
            identity::{listener_id, principal, string},
        };
        let dir = TestDirectory(std::env::temp_dir().join(crate::support::random_uuid_v4()));
        let hub = HubEngine::open(&dir.0).unwrap();
        let account = principal("alice");
        let rpc = |op, args| hub.rpc(op, &args, Some(&account)).unwrap();
        let enroll = |session| {
            let id = listener_id(string(&account, "principal_id"), "agent", session);
            rpc(
                "kv_create",
                json!({"key":id,"data":{"listener_id":id,"principal_id":account["principal_id"],
                "harness":"agent","session_id":session,"scope":"workspace","state":"ACTIVE","channels":{
                    "desk:agent":{"state":"ACTIVE","host_id":"desk","owner_token":"fixture-owner","binding_generation":1}
                }}}),
            );
            id
        };
        let caller = enroll("caller");
        let target = enroll("target");
        rpc("management_policy", json!({"policy":"ask"}));
        let pending = rpc(
            "node_control",
            json!({"idempotency_key":"cli-pending",
            "caller":{"kind":"native","listener_id":caller,"host_id":"desk","owner_token":"fixture-owner"},
            "command":{"kind":"node","action":"rename","listener_id":target,"title":"Review"}}),
        );
        assert_eq!(pending["decision_status"], "pending");
        let wire = json!({"ok":true,"hub":"work","committed":false,"settlement":pending});
        let (payload, code) = cli_settlement(wire.clone());
        assert_eq!(code, 2);
        assert_eq!(
            payload,
            json!({"ok":false,"status":"approval_required","error_code":"APPROVAL_REQUIRED",
            "approval_id":pending["approval_id"],"expires_at":pending["expires_at_ms"],
            "hub":"work","committed":false,"settlement":pending})
        );
        let outcomes = json!([{"ok":true,"hub":"local","committed":true},wire]);
        let (fanout, code) =
            cli_settlement(json!({"ok":true,"committed":true,"outcomes":outcomes}));
        assert_eq!(
            (code, &fanout["committed"], &fanout["outcomes"]),
            (2, &json!(true), &outcomes)
        );
        let denied = rpc(
            "approval_decide",
            json!({"approval_id":pending["approval_id"],"decision":"deny"}),
        );
        assert_eq!(cli_settlement(json!({"ok":true,"settlement":denied})).1, 0);
        hub.shutdown();
    }
}
