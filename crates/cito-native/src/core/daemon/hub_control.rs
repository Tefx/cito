//! Authority-bound Hub actions on a captured request view.
use super::{
    action::{action_error_code, committed_projection, STALE_HUB},
    HubAccess,
};
use crate::core::{
    http_boundary::ErrorCode,
    identity::{listener_id, string},
    transport::HubClient,
};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;

fn current_human_record(slot: &HubClient) -> Option<Value> {
    slot.cached_directory().into_iter().find(|row| {
        row["harness"] == "human"
            && crate::core::auth::principal_matches(string(row, "principal_id"), &slot.identity)
    })
}

impl HubAccess {
    pub(super) fn action_binding(&self, slot: &HubClient, action: &Value) -> Result<Value, String> {
        use crate::core::registration::{binding_stamp, local_node};
        let row = if matches!(
            action["op"].as_str(),
            Some("set_human_device" | "cli_human_device")
        ) {
            local_node(&self.state, slot, "human", "default")?
        } else if matches!(
            action["op"].as_str(),
            Some("unlisten_session" | "rename_session")
        ) {
            let row = local_node(
                &self.state,
                slot,
                string(action, "harness"),
                string(action, "session_id"),
            )?;
            if action["listener_id"]
                .as_str()
                .is_some_and(|id| row.as_ref().is_none_or(|row| row["listener_id"] != id))
            {
                return Err(STALE_HUB.into());
            }
            row
        } else if let Some(id) = action["listener_id"].as_str() {
            self.state.listener(&slot.name, id)?.filter(|row| {
                row["status"] != "FENCED_INACTIVE"
                    && (action["op"] != "set_scope" || row["status"] == "ACTIVE")
                    && slot.matches_endpoint(string(row, "hub_url"))
                    && crate::core::auth::principal_matches(
                        string(row, "principal_id"),
                        &slot.identity,
                    )
            })
        } else {
            local_node(
                &self.state,
                slot,
                string(action, "harness"),
                string(action, "session_id"),
            )?
        };
        Ok(binding_stamp(row.as_ref()))
    }

    pub(super) fn execute_hub_control(&self, hub: &str, action: &Value) -> Result<Value, String> {
        let slot = self.slot(hub)?;
        let registration = self.state.registration_lock(&slot.name)?;
        let _guard = registration
            .lock()
            .map_err(|_| "STATE_ERROR: Registration lock poisoned")?;
        if slot.closed.load(Ordering::Acquire) {
            return Err("STALE_GENERATION: Hub authority replaced".into());
        }
        if let Some(expected) = action.get("expected_binding") {
            if *expected != self.action_binding(slot, action)? {
                return Err(STALE_HUB.into());
            }
        }
        if action["op"] == "set_human_device" {
            return crate::core::registration::register_human_device(
                &self.state,
                slot,
                &self.host_id,
                &self.host_name,
            );
        }
        let human_update = |params: Value| {
            let result = slot.human_request("human_inbox_update", &params)?;
            let projection = crate::core::registration::reconcile_human_scope(
                &self.state,
                slot,
                &self.host_id,
                &result["record"],
            );
            Ok(committed_projection(result, projection))
        };
        if action["op"] == "human_inbox_update" {
            if let Some(expected) = action.get("principal_id") {
                if !expected.as_str().is_some_and(|id| {
                    !id.is_empty()
                        && crate::core::auth::principal_ids_equal(
                            id,
                            string(&slot.identity, "principal_id"),
                        )
                }) {
                    return Err(
                        "STALE_GENERATION: The selected Hub account changed. Refresh before retrying."
                            .into(),
                    );
                }
            }
            if action.get("scope").is_some_and(|v| {
                !v.is_null()
                    && !v
                        .as_str()
                        .is_some_and(|s| matches!(s, "self" | "workspace"))
            }) {
                return Err("INVALID_INPUT: Invalid scope".into());
            }
            let id = current_human_record(slot)
                .map(|r| string(&r, "listener_id").to_owned())
                .unwrap_or_else(|| {
                    listener_id(string(&slot.identity, "principal_id"), "human", "default")
                });
            if action
                .get("expected_node_id")
                .is_some_and(|value| *value != id)
            {
                return Err(STALE_HUB.into());
            }
            let mut params = action.clone();
            params["node_id"] = json!(id);
            if params
                .get("expected_control_revision")
                .is_none_or(Value::is_null)
            {
                params["expected_control_revision"] = slot
                    .kv_get(&id)?
                    .map(|(row, _)| row["human_control_revision"].clone())
                    .filter(Value::is_number)
                    .unwrap_or(json!(1));
            }
            return human_update(params);
        }
        let id = string(action, "listener_id");
        let scope = string(action, "scope");
        if !matches!(scope, "self" | "workspace") {
            return Err("INVALID_INPUT: Invalid scope".into());
        }
        for attempt in 0..3 {
            let (mut row, rev) =
                slot.kv_get(id)?
                    .ok_or(if action.get("expected_scope_generation").is_some() {
                        "STALE_GENERATION: The Directory registration was removed"
                    } else {
                        "LISTENER_NOT_FOUND: Session is no longer listening"
                    })?;
            if !row.is_object() {
                return Err("INVALID_INPUT: Listener must be an object".into());
            }
            if action
                .get("expected_scope_generation")
                .is_some_and(|expected| {
                    *expected != super::projection::scope_generation(id, rev)
                        || row["listener_id"] != id
                        || !crate::core::auth::principal_matches(
                            string(&row, "principal_id"),
                            &slot.identity,
                        )
                })
            {
                return Err("STALE_GENERATION: The Directory registration changed".into());
            }
            if row["harness"] == "human" {
                return human_update(
                    json!({"node_id":id,"expected_control_revision":row["human_control_revision"],"scope":scope}),
                );
            }
            let result = if row["harness"] == "mcp" {
                slot.rpc(
                    "mcp_set_scope",
                    &json!({"key":id,"scope":scope,"revision":rev}),
                )
            } else {
                row["scope"] = json!(scope);
                row["scope_explicit"] = json!(true);
                slot.kv_save(id, &row, Some(rev))
            };
            match result {
                Ok(_) => {
                    // A directory worker waiting on this lock must project the new scope.
                    let _ = slot.directory();
                    break;
                }
                Err(error)
                    if attempt == 2
                        || action_error_code(&error) != Some(ErrorCode::KvRevisionConflict) =>
                {
                    return Err(error)
                }
                Err(_) => {}
            }
        }
        let projection = self.state.db.transaction(|db| {
            if slot.closed.load(Ordering::Acquire) {
                return Err("STALE_GENERATION: Hub authority replaced".into());
            }
            db.execute(
                "UPDATE local_listeners SET scope=? WHERE hub=? AND listener_id=?",
                &[json!(scope), json!(slot.name), json!(id)],
            )?;
            Ok(())
        });
        Ok(committed_projection(json!({"ok":true}), projection))
    }
}
