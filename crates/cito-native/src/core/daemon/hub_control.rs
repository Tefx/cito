//! Authority-bound Hub actions on a captured request view.
use super::{
    action::{action_error_code, committed_projection, STALE_HUB},
    HubAccess,
};
use crate::core::{
    http_boundary::ErrorCode,
    identity::{listener_id, string},
    management::{ExecutionStatus, NodeAction, NodeCommand, Scope},
    transport::HubClient,
    ControlCommand, SettlementStatus,
};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;

fn current_human_record(slot: &HubClient) -> Option<Value> {
    slot.cached_directory().into_iter().find(|row| {
        row["harness"] == "human"
            && crate::core::auth::principal_matches(string(row, "principal_id"), &slot.identity)
    })
}

const NODE_REVIEW_REQUIRED: &str = "INVALID_INPUT: Control requires a reviewed Hub and target";

pub(super) fn validate_companion_node_control(action: &Value) -> Result<(), String> {
    if action["op"] == "control" && action["command"]["kind"] == "node" {
        let command: ControlCommand = serde_json::from_value(action["command"].clone())
            .map_err(|_| "INVALID_INPUT: Invalid control command")?;
        if let ControlCommand::Node(node) = &command {
            let review = action
                .get("expected_node_control")
                .ok_or(NODE_REVIEW_REQUIRED)?;
            validate_node_control(action, node, Some(review))?;
        }
    }
    Ok(())
}

fn validate_node_control(
    action: &Value,
    node: &NodeCommand,
    review: Option<&Value>,
) -> Result<(), String> {
    let attachment = matches!(
        node.action,
        NodeAction::Stop | NodeAction::Pin | NodeAction::Unpin
    );
    if attachment && node.device.as_deref().is_none_or(str::is_empty) {
        return Err("INVALID_INPUT: Attachment control requires an exact device".into());
    }
    let Some(review) = review else {
        return Ok(());
    };
    if !action["expected_authority"]["instance"].is_string()
        || !action["hub"].is_string()
        || action["expected_authority"]["hub"] != action["hub"]
    {
        return Err(NODE_REVIEW_REQUIRED.into());
    }
    let host = match node.action {
        NodeAction::SetScope { .. } => {
            review
                .as_str()
                .filter(|stamp| !stamp.is_empty())
                .ok_or(NODE_REVIEW_REQUIRED)?;
            None
        }
        _ => {
            let valid_stamp = review["stamp"]
                .as_str()
                .is_some_and(|stamp| !stamp.is_empty());
            if !valid_stamp || review.as_object().is_none_or(|fields| fields.len() != 2) {
                return Err(NODE_REVIEW_REQUIRED.into());
            }
            match review.get("host_id") {
                Some(Value::Null) if !attachment => None,
                Some(Value::String(host)) if attachment && !host.is_empty() => Some(host.as_str()),
                _ => return Err(NODE_REVIEW_REQUIRED.into()),
            }
        }
    };
    if host != node.device.as_deref()
        || action
            .get("listener_id")
            .is_some_and(|id| *id != node.listener_id)
    {
        return Err(STALE_HUB.into());
    }
    Ok(())
}

impl HubAccess {
    pub(super) fn action_binding(&self, slot: &HubClient, action: &Value) -> Result<Value, String> {
        use crate::core::registration::{binding_stamp, local_node};
        let row = if matches!(action["op"].as_str(), Some("set_human_device")) {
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
        } else if let Some(id) = if action["op"] == "control" {
            action["command"]["listener_id"].as_str().filter(|_| {
                action["command"]["device"]
                    .as_str()
                    .is_none_or(|host| host == self.host_id)
            })
        } else {
            action["listener_id"].as_str()
        } {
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
        if matches!(
            action["op"].as_str(),
            Some("unlisten_session" | "set_listen_mode" | "rename_session")
        ) && action.get("expected_authority").is_some()
            && (action
                .get("host_id")
                .is_some_and(|host| *host != self.host_id)
                || row
                    .as_ref()
                    .is_none_or(|row| row["host_id"] != self.host_id))
        {
            return Err(STALE_HUB.into());
        }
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
            let result = crate::core::registration::register_human_device(
                &self.state,
                slot,
                &self.host_id,
                &self.host_name,
            )?;
            drop(_guard);
            return Ok(self.listen_receipt(slot, result));
        }
        let operation = string(action, "op");
        if operation == "set_device_host_name" {
            let device =
                slot.set_device_host_name(string(action, "host_id"), &action["host_name"])?;
            let directory = slot.directory().map(drop);
            super::wake_daemon();
            return Ok(committed_projection(
                json!({"ok":true,"hub":slot.name,"device_name":device}),
                directory,
            ));
        }
        if matches!(
            operation,
            "management_policy" | "session_grants" | "approval_decide"
        ) {
            let mut params = json!({});
            for key in match operation {
                "management_policy" => &["policy"][..],
                "session_grants" => &["revoke_grant_id"][..],
                _ => &["approval_id", "decision"][..],
            } {
                if let Some(value) = action.get(key) {
                    params[key] = value.clone();
                }
            }
            let result = slot.rpc(operation, &params)?;
            super::wake_daemon();
            if operation == "approval_decide" {
                let settlement = serde_json::from_value(result)
                    .map_err(|_| "HUB_UNAVAILABLE: Invalid approval settlement")?;
                return Ok(control_receipt(hub, settlement));
            }
            let mut result = result;
            result["ok"] = json!(true);
            result["committed"] =
                json!(params.as_object().is_some_and(|fields| !fields.is_empty()));
            return Ok(result);
        }
        if matches!(
            operation,
            "control" | "rename_session" | "set_listen_mode" | "unlisten_session"
        ) {
            let command: ControlCommand = if operation == "control" {
                serde_json::from_value(action["command"].clone())
                    .map_err(|_| "INVALID_INPUT: Invalid control command")?
            } else {
                let (node_action, device) = match operation {
                    "rename_session" => (
                        NodeAction::Rename {
                            title: string(action, "title").into(),
                        },
                        None,
                    ),
                    "unlisten_session" => (NodeAction::Stop, Some(self.host_id.clone())),
                    _ => (
                        match action["listen_mode"].as_str() {
                            Some("manual") => NodeAction::Pin,
                            Some("auto") => NodeAction::Unpin,
                            _ => {
                                return Err(
                                    "INVALID_INPUT: listen_mode must be auto or manual".into()
                                )
                            }
                        },
                        Some(self.host_id.clone()),
                    ),
                };
                ControlCommand::Node(NodeCommand {
                    listener_id: string(action, "listener_id").into(),
                    device,
                    action: node_action,
                })
            };
            let review = action.get("expected_node_control");
            if let ControlCommand::Node(node) = &command {
                validate_node_control(action, node, review)?;
                if review.is_some()
                    && (action["hub"] != slot.name
                        || action["expected_authority"]["instance"] != slot.authority_id.as_ref())
                {
                    return Err(STALE_HUB.into());
                }
            }
            return self.submit_hub_control_locked(slot, action, &command, review);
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
                    *expected != super::projection::scope_generation(&row)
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
            if crate::core::hub::configured_auth_mode(&slot.config) == Some("oidc") {
                let command = ControlCommand::Node(NodeCommand {
                    listener_id: id.into(),
                    device: None,
                    action: NodeAction::SetScope {
                        scope: if scope == "self" {
                            Scope::SelfOnly
                        } else {
                            Scope::Workspace
                        },
                    },
                });
                let review = action.get("expected_scope_generation");
                match self.submit_hub_control_locked(slot, action, &command, review) {
                    Err(error)
                        if HubClient::management_unsupported(
                            &error,
                            if review.is_some() {
                                "node_control_reviewed"
                            } else {
                                "node_control"
                            },
                        ) => {}
                    result => return result,
                }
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

    fn submit_hub_control_locked(
        &self,
        slot: &HubClient,
        action: &Value,
        command: &ControlCommand,
        node_review: Option<&Value>,
    ) -> Result<Value, String> {
        let fresh_key;
        let key = if let Some(key) = action.get("idempotency_key") {
            key.as_str()
                .ok_or("INVALID_INPUT: idempotency_key must be a string")?
        } else {
            fresh_key = crate::support::random_uuid_v4();
            &fresh_key
        };
        let expected = action
            .get("expected_revision")
            .filter(|v| !v.is_null())
            .map(|value| {
                value
                    .as_i64()
                    .filter(|r| *r >= 0)
                    .ok_or("INVALID_INPUT: Invalid expected_revision")
            })
            .transpose()?;
        let upgrade_hub = || {
            format!(
                "{}: Upgrade the Hub to manage devices",
                ErrorCode::DeviceUpgradeRequired.wire()
            )
        };
        let review = action.get("expected_stop");
        if let ControlCommand::Device(device) = command {
            // Probe the selected Hub, not a possibly stale Fleet observation.
            match super::enrollment::DeviceStatus::read(slot, &device.host_id) {
                Ok(status)
                    if status.supports_policy_cas
                        && (review.is_none() || status.supports_stop_review()) => {}
                Err(error) if !HubClient::management_unsupported(&error, "device_control_get") => {
                    return Err(error);
                }
                _ => return Err(upgrade_hub()),
            }
        }
        let submitted = if let Some(review) = node_review {
            if !matches!(command, ControlCommand::Node(_)) {
                return Err("INVALID_INPUT: Node review requires a Node command".into());
            }
            if expected.is_some() || action.get("expected_stop").is_some() {
                return Err("INVALID_INPUT: Conflicting control reviews".into());
            }
            // A distinct operation makes an older Hub refuse instead of ignoring
            // the new review field and committing against a different target.
            slot.rpc(
                "node_control_reviewed",
                &json!({"command":command,"idempotency_key":key,"review":review}),
            )
            .and_then(|value| {
                serde_json::from_value(value)
                    .map_err(|_| "HUB_UNAVAILABLE: Invalid control settlement".into())
            })
        } else {
            slot.submit_control(command, key, expected, review)
        };
        let settlement = match submitted {
            Err(error)
                if action["op"] == "control"
                    && node_review.is_some()
                    && HubClient::management_unsupported(&error, "node_control_reviewed") =>
            {
                return Err("UNSUPPORTED: Upgrade the Hub to use reviewed session controls".into());
            }
            Err(error)
                if action["op"] == "unlisten_session"
                    && action["expected_binding"].is_object()
                    && matches!(
                        action_error_code(&error),
                        Some(ErrorCode::HubUnavailable | ErrorCode::Unavailable)
                    ) =>
            {
                // Registration is still locked. A lost response is not proof that
                // the Hub retired the route; reconcile this exact owner later.
                let row = self
                    .state
                    .listener(&slot.name, string(action, "listener_id"))?
                    .filter(|row| {
                        row["status"] == "ACTIVE"
                            && row["harness"] != "human"
                            && row["host_id"] == self.host_id
                            && slot.matches_endpoint(string(row, "hub_url"))
                            && crate::core::auth::principal_matches(
                                string(row, "principal_id"),
                                &slot.identity,
                            )
                            && crate::core::registration::binding_stamp(Some(row))
                                == action["expected_binding"]
                    })
                    .ok_or(STALE_HUB)?;
                self.state.retire_managed_attachment(
                    slot,
                    &row,
                    crate::core::state::Retirement::LocalStop,
                )?;
                super::wake_daemon();
                return Ok(
                    json!({"ok":true,"committed":true,"hub":slot.name,"detach_status":"pending",
                    "warning":"Stopped on this host. Remote cleanup is pending."}),
                );
            }
            Err(error)
                if matches!(command, ControlCommand::Device(_))
                    && HubClient::management_unsupported(&error, "host_control") =>
            {
                return Err(upgrade_hub());
            }
            Err(error)
                if action["op"] == "rename_session"
                    && HubClient::management_unsupported(&error, "node_control") =>
            {
                let ControlCommand::Node(NodeCommand {
                    listener_id,
                    action: NodeAction::Rename { title },
                    ..
                }) = command
                else {
                    return Err(error);
                };
                return self.rename_legacy_binding(slot, listener_id, title);
            }
            result => result?,
        };
        let mut receipt = control_receipt(&slot.name, settlement);
        if receipt["committed"] == true {
            if let ControlCommand::Node(node) = command {
                let projected = (|| {
                    if node
                        .device
                        .as_deref()
                        .is_none_or(|host| host == self.host_id)
                    {
                        if let Some(row) = self
                            .state
                            .listener(&slot.name, &node.listener_id)?
                            .filter(|row| {
                                row["host_id"] == self.host_id
                                    && slot.matches_endpoint(string(row, "hub_url"))
                                    && crate::core::auth::principal_matches(
                                        string(row, "principal_id"),
                                        &slot.identity,
                                    )
                            })
                        {
                            self.reconcile_attachment_locked(slot, &row)?;
                        }
                    }
                    slot.directory().map(drop)
                })();
                receipt = committed_projection(receipt, projected);
            }
        }
        super::wake_daemon();
        Ok(receipt)
    }

    fn rename_legacy_binding(
        &self,
        slot: &HubClient,
        id: &str,
        title: &str,
    ) -> Result<Value, String> {
        use crate::core::registration::{remote_matches_listener, validate_title};
        validate_title(title)?;
        let row = self
            .state
            .listener(&slot.name, id)?
            .filter(|row| {
                row["harness"] != "human"
                    && row["status"] == "ACTIVE"
                    && row["host_id"] == self.host_id
                    && slot.matches_endpoint(string(row, "hub_url"))
                    && crate::core::auth::principal_matches(
                        string(row, "principal_id"),
                        &slot.identity,
                    )
            })
            .ok_or("LISTENER_NOT_FOUND: Local binding no longer exists")?;
        let channel = format!("{}:{}", self.host_id, string(&row, "harness"));
        for _ in 0..3 {
            let (mut remote, revision) = slot
                .kv_get(id)?
                .filter(|(record, _)| {
                    record["channels"][&channel]["state"] == "ACTIVE"
                        && remote_matches_listener(record, &row, &channel)
                })
                .ok_or(STALE_HUB)?;
            remote["title"] = json!(title);
            remote["custom_title"] = json!(true);
            match slot.kv_save(id, &remote, Some(revision)) {
                Err(error) if action_error_code(&error) == Some(ErrorCode::KvRevisionConflict) => {
                    continue
                }
                result => {
                    result?;
                }
            }
            let projection = slot.with_current(|| self.state.db.execute("UPDATE local_listeners SET title=?,hub_title_explicit=1 WHERE hub=? AND listener_id=? AND status='ACTIVE' AND binding_generation=? AND owner_token=?", &[json!(title),json!(slot.name),json!(id),row["binding_generation"].clone(),row["owner_token"].clone()])).map(drop);
            return Ok(committed_projection(
                json!({"ok":true,"hub":slot.name}),
                projection,
            ));
        }
        Err(STALE_HUB.into())
    }
}

fn control_receipt(hub: &str, settlement: SettlementStatus) -> Value {
    json!({"ok":true,"hub":hub,"committed":settlement.execution_status == ExecutionStatus::Committed,"settlement":settlement})
}
