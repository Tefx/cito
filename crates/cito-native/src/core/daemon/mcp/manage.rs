//! MCP management uses attributed native callers, never the desktop Human role.
use super::{json, string, DaemonService, HubAccess, Value};
use crate::core::primitives::split_scoped_id;
use crate::core::{mcp_protocol as protocol, registration::local_node, transport::HubClient};

// The loopback reader caps the entire JSON-RPC frame, including the echoed
// ID (which can use almost the full request budget).
const INVENTORY_TEXT_BUDGET: usize =
    crate::core::http_client::RPC_BODY_LIMIT as usize - super::super::REQUEST_LIMIT - 1024;

pub(in crate::core::daemon) enum Call {
    Inventory {
        hubs: Vec<String>,
        approval_id: Option<String>,
        caller: Option<Value>,
    },
    Control {
        hub: String,
        request: Value,
        caller: Value,
    },
}

impl Call {
    pub(super) fn prepare(
        service: &DaemonService,
        name: &str,
        args: &Value,
        caller: Option<Value>,
        mut hub: String,
    ) -> Result<Self, String> {
        let requested_hub = args["hub"].as_str();
        if name == "cito_devices" {
            let approval_id = args["approval_id"].as_str().map(str::to_owned);
            let mut hubs = if let Some(name) = requested_hub {
                service.slot(name)?;
                vec![hub]
            } else if approval_id.is_some() {
                if service.slots.len() > 1 {
                    return Err("INVALID_INPUT: Specify the Hub from the approval receipt".into());
                }
                service.slot(&hub)?;
                vec![hub]
            } else {
                service.slots.keys().cloned().collect()
            };
            hubs.sort();
            return Ok(Self::Inventory {
                hubs,
                approval_id,
                caller,
            });
        }
        let target = string(args, "target");
        let target = if let Some((prefix, target)) = split_scoped_id(target) {
            if requested_hub.is_some_and(|name| name != prefix) {
                return Err("INVALID_INPUT: Target and hub specify different Hubs".into());
            }
            hub = prefix.to_owned();
            target
        } else {
            target
        };
        service.slot(&hub)?;
        let caller = caller.ok_or(
            "BINDING_REQUIRED: Verify the native caller before managing a session or device",
        )?;
        let device = args["device"].as_str().map(|device| {
            if device == "local" {
                service.host_id.as_str()
            } else {
                device
            }
        });
        Ok(Self::Control {
            hub,
            request: protocol::control_request(name, args, target, device, &Value::Null),
            caller,
        })
    }

    pub(super) fn targets(&self, hub: &str) -> bool {
        match self {
            Self::Inventory { hubs, .. } => hubs.iter().any(|name| name == hub),
            Self::Control { hub: selected, .. } => selected == hub,
        }
    }

    pub(super) fn execute(&self, access: &HubAccess) -> Result<Value, String> {
        match self {
            Self::Inventory {
                hubs,
                approval_id,
                caller,
            } => {
                let mut rows = Vec::new();
                use std::fmt::Write;
                const TOO_LARGE: &str =
                    "RESOURCE_LIMIT: Device inventory exceeds response budget; select a Hub";
                let mut budget = super::TextBudget(INVENTORY_TEXT_BUDGET);
                write!(budget, "{}", json!({"ok":true,"hubs":[]})).map_err(|_| TOO_LARGE)?;
                for hub in hubs {
                    let slot = access.slot(hub)?;
                    let mut request = json!({});
                    if let Some(proof) = native_proof(access, slot, caller.as_ref())? {
                        request["caller"] = proof;
                    }
                    if let Some(id) = approval_id {
                        request["approval_id"] = json!(id);
                    }
                    let mut row = slot.rpc("agent_inventory", &request)?;
                    if !row.is_object() {
                        return Err("HUB_UNAVAILABLE: Invalid device inventory".into());
                    }
                    row["hub"] = json!(hub);
                    let separator = if rows.is_empty() { "" } else { "," };
                    write!(budget, "{separator}{row}").map_err(|_| TOO_LARGE)?;
                    rows.push(row);
                }
                Ok(json!({"ok":true,"hubs":rows}))
            }
            Self::Control {
                hub,
                request,
                caller,
            } => {
                let slot = access.slot(hub)?;
                let mut request = request.clone();
                request["caller"] = native_proof(access, slot, Some(caller))?
                    .ok_or("BINDING_REQUIRED: Call cito_listen on this Hub first")?;
                let receipt = slot.rpc("agent_control", &request)?;
                let settlement = serde_json::from_value(receipt)
                    .map_err(|_| "HUB_UNAVAILABLE: Invalid control settlement")?;
                super::super::wake_daemon();
                Ok(protocol::management_receipt(hub, settlement))
            }
        }
    }
}

#[test]
fn mcp_devices_reserves_frame_space_for_escaped_inventory_and_request_id() {
    use std::fmt::Write;

    let id = "x".repeat(super::super::REQUEST_LIMIT - 256);
    for (size, fits) in [(1_800_000, true), (1_920_000, false)] {
        // Synthetic already-aggregated JSON to test the daemon frame budget,
        // not a single device name or the result shape of an approval lookup.
        let payload = json!({"ok":true,"hubs":[{"padding":"\\".repeat(size)}]});
        let frame = json!({"jsonrpc":"2.0","id":id,"result":{"isError":false,
            "content":[{"type":"text","text":payload.to_string()}]}});
        let mut budget = super::TextBudget(INVENTORY_TEXT_BUDGET);
        assert_eq!(write!(budget, "{payload}").is_ok(), fits);
        assert_eq!(
            frame.to_string().len() < crate::core::http_client::RPC_BODY_LIMIT as usize,
            fits
        );
    }
}

fn native_proof(
    access: &HubAccess,
    slot: &HubClient,
    caller: Option<&Value>,
) -> Result<Option<Value>, String> {
    let Some(caller) = caller else {
        return Ok(None);
    };
    if caller["harness"] == "human" {
        return Err("FORBIDDEN: An agent caller is required".into());
    }
    let row = local_node(
        &access.state,
        slot,
        string(caller, "harness"),
        string(caller, "session_id"),
    )?;
    Ok(row.filter(|row| row["host_id"] == access.host_id && !string(row,"owner_token").is_empty())
        .map(|row| json!({"kind":"native","listener_id":row["listener_id"],"host_id":row["host_id"],"owner_token":row["owner_token"]})))
}
