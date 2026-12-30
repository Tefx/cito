use super::receipt::{approval_required, snapshot_rows};
use crate::core::{
    control_client::{control_request, control_request_accepting},
    identity::string,
    management::{ControlCommand, DeviceAction, DeviceCommand, NodeAction, NodeCommand, Scope},
    presentation::{envelope_error_code, hub_disabled},
    primitives::split_scoped_id,
};
use crate::plugins::{http_post_mcp, NativeConfig};
use serde_json::{json, Value};
use std::time::Duration;

// The snapshot is a cooperative local projection, not authorization. The daemon
// revalidates the captured authority and the Hub admits the exact typed command.
fn device_inventory(snapshot: &Value, local_id: &str, hub: &Value) -> Vec<Value> {
    if snapshot["devices"].is_array() {
        return snapshot_rows(snapshot, "devices")
            .filter(|row| row["hub"] == hub["name"])
            .cloned()
            .collect();
    }
    // Compatibility when this client reuses a daemon without device snapshots.
    use std::collections::BTreeMap;
    let mut devices = BTreeMap::new();
    for row in snapshot_rows(snapshot, "fleet").filter(|row| row["hub"] == hub["name"]) {
        let id = string(row, "host_id");
        if id != local_id && !id.is_empty() {
            devices.insert(
                id,
                json!({"hub":hub["name"],"host_id":id,"host_name":row["host_name"],
                "is_local":false,"device_control":row["device_control"],
                "supports_remote_management":row["supports_remote_management"]}),
            );
        }
    }
    let control = snapshot_rows(snapshot, "fleet").find(|row| {
        row["hub"] == hub["name"] && row["host_id"] == local_id && row["device_control"].is_object()
    });
    devices.insert(
        local_id,
        json!({"hub":hub["name"],"host_id":local_id,"is_local":true,
        "host_name":snapshot["settings"]["host_name"]["effective"],"auto_listen":hub["auto_listen"],
        "supports_remote_management":hub["supports_remote_management"],
        "device_control":control.map(|row| &row["device_control"])}),
    );
    devices.into_values().collect()
}

fn select_device<'a>(devices: &'a [Value], selector: &str) -> Result<&'a Value, String> {
    // IDs take precedence over labels even if another device advertises that ID as its label.
    if let Some(device) = devices.iter().find(|row| row["host_id"] == selector) {
        return Ok(device);
    }
    let mut matches = devices.iter().filter(|row| row["host_name"] == selector);
    match (matches.next(), matches.next()) {
        (Some(row), None) => Ok(row),
        (None, _) => Err("Device not found. Run cito devices for device IDs.".into()),
        _ => Err("Device name is ambiguous. Pass an exact device ID from cito devices.".into()),
    }
}

fn node_matches(row: &Value, target: &str) -> bool {
    let display = string(row, "display_address");
    let display = split_scoped_id(display)
        .filter(|(hub, _)| *hub == string(row, "hub"))
        .map_or(display, |(_, id)| id);
    row["listener_id"] == target
        || row["scoped_id"]
            .as_str()
            .and_then(split_scoped_id)
            .is_some_and(|(_, route)| route == target)
        || (!display.is_empty() && display == target)
}

pub(super) fn cli_control(config: &NativeConfig, action: &Value) -> Result<Value, String> {
    control_request_accepting(config, action, |receipt| {
        approval_required(receipt).is_some()
    })
}

pub(super) fn management_request(
    cmd: &str,
    input: &Value,
    meta: &Value,
    config: &NativeConfig,
) -> Result<Value, String> {
    let snapshot = control_request(config, &json!({"op":"get_snapshot","read_only":true}))?;
    let explicit_hub = input["hub"].as_str();
    let target = input["target"].as_str();
    let qualified = target.and_then(split_scoped_id);
    if qualified.is_some_and(|(hub, _)| explicit_hub.is_some_and(|selected| selected != hub)) {
        return Err("The target's Hub conflicts with --hub".into());
    }
    let hub = explicit_hub
        .or_else(|| qualified.map(|(hub, _)| hub))
        .unwrap_or(string(&snapshot, "hub"));
    let find_hub = |name| {
        snapshot_rows(&snapshot, "hubs")
            .find(|row| row["name"] == name && !hub_disabled(row))
            .ok_or_else(|| format!("Unknown or disabled Hub: {name}"))
    };
    let hub_row = find_hub(hub)?;
    let request = |mut action: Value| {
        action["hub"] = json!(hub);
        if let Some(authority) = hub_row.get("action_authority") {
            action["expected_authority"] = authority.clone();
        }
        cli_control(config, &action)
    };
    let subcommand = string(input, "subcommand");
    match (cmd, subcommand) {
        ("grant", "list") => return request(json!({"op":"session_grants"})),
        ("grant", "revoke") if input["id"].is_string() => {
            return request(json!({"op":"session_grants","revoke_grant_id":input["id"]}));
        }
        ("grant", "allow" | "revoke") => {
            let policy = if subcommand == "allow" {
                "allow"
            } else {
                "ask"
            };
            return request(json!({"op":"management_policy","policy":policy}));
        }
        ("grant", "revoke-all") => {
            let before = request(json!({"op":"session_grants"}))?;
            let grants = before["grants"]
                .as_array()
                .ok_or("Invalid grant inventory")?;
            let ids = grants
                .iter()
                .map(|row| row["grant_id"].as_str().ok_or("Invalid grant ID"))
                .collect::<Result<Vec<_>, _>>()?;
            let outcomes = ids
                .into_iter()
                .map(|id| {
                    let mut receipt = request(json!({"op":"session_grants","revoke_grant_id":id}))
                        .unwrap_or_else(
                            |error| json!({"ok":false,"committed":false,"error":error}),
                        );
                    receipt["grant_id"] = json!(id);
                    // Single-grant revocation returns the entire remaining inventory.
                    receipt
                        .as_object_mut()
                        .map(|fields| fields.remove("grants"));
                    receipt
                })
                .collect::<Vec<_>>();
            return Ok(json!({"ok":outcomes.iter().all(|row| row["ok"] == true),
                "committed":outcomes.iter().any(|row| row["committed"] == true),"outcomes":outcomes}));
        }
        ("approvals", "list") => {
            let approvals = ["pending_approvals", "recent_approvals"]
                .into_iter()
                .flat_map(|key| snapshot_rows(&snapshot, key))
                .filter(|row| row["hub"] == hub)
                .collect::<Vec<_>>();
            return Ok(json!({"ok":true,"hub":hub,"approvals":approvals}));
        }
        ("approvals", "approve" | "deny") => {
            let decision = if input["trust"] == true {
                "trust"
            } else {
                subcommand
            };
            return request(
                json!({"op":"approval_decide","approval_id":input["id"],"decision":decision}),
            );
        }
        _ => {}
    }

    let local_id = crate::support::read_optional(&config.state_dir.join("host-id"))?
        .filter(|raw| crate::is_valid_transcript_uuid(raw.trim()))
        .ok_or("Daemon host ID is missing or invalid")?;
    let local_id = local_id.trim();
    if cmd == "devices" && subcommand != "rename" {
        let devices = snapshot_rows(&snapshot, "hubs")
            .filter(|row| !hub_disabled(row) && explicit_hub.is_none_or(|hub| row["name"] == hub))
            .flat_map(|row| device_inventory(&snapshot, local_id, row))
            .collect::<Vec<_>>();
        return Ok(json!({"ok":true,"devices":devices}));
    }
    let needs_device = matches!(
        cmd,
        "devices" | "pin" | "unpin" | "unlisten" | "auto-listen"
    );
    let devices = needs_device.then(|| device_inventory(&snapshot, local_id, hub_row));
    let selected_device = input["device"]
        .as_str()
        .map(|device| select_device(devices.as_deref().unwrap_or_default(), device))
        .transpose()?;
    let device_id = |device: &Value| string(device, "host_id").to_owned();
    if cmd == "devices" {
        let device = selected_device.ok_or("Select a device to rename")?;
        return request(
            json!({"op":"set_device_host_name","host_id":device_id(device),"host_name":input["host_name"]}),
        );
    }
    if cmd == "auto-listen" || input["all"] == true {
        let device = selected_device.unwrap_or(select_device(
            devices.as_deref().unwrap_or_default(),
            local_id,
        )?);
        if subcommand == "status" {
            return Ok(json!({"ok":true,"device":device}));
        }
        let action = if input["all"] == true {
            DeviceAction::StopAll
        } else {
            DeviceAction::SetAutoListen {
                enabled: subcommand == "on",
            }
        };
        let mut request_body = json!({"op":"control","command":ControlCommand::Device(DeviceCommand {host_id:device_id(device),action})});
        if cmd == "auto-listen" {
            if let Some(revision) = device
                .pointer("/device_control/desired_revision")
                .filter(|r| r.is_i64())
            {
                request_body["expected_revision"] = revision.clone();
            }
        }
        return request(request_body);
    }

    let explicit_target = target.is_some();
    let target = qualified.map(|(_, target)| target).or(target);
    let caller_status;
    let target = if let Some(target) = target {
        target
    } else if meta["expected_session_id"].is_string() {
        // Preserve explicit, cross-terminal selectors without treating them as
        // credentials or asking a provider to bind the invoking terminal.
        ""
    } else {
        caller_status = mcp_cli_request(config, "status", &json!({"hub":hub}), meta)?;
        if envelope_error_code(&caller_status) == Some("AMBIGUOUS_CALLER") {
            return Ok(caller_status);
        }
        if caller_status["registered"] != true {
            return Err("No listening session on this Hub. Specify an exact target.".into());
        }
        let address = string(&caller_status, "display_address");
        address
            .strip_prefix(hub)
            .and_then(|s| s.strip_prefix(':'))
            .unwrap_or(address)
    };
    let matches = |row: &&Value| {
        row["hub"] == hub
            && row["harness"] != "human"
            && if target.is_empty() {
                row["is_local"] == true
                    && row["harness"] == meta["expected_harness"]
                    && row["session_id"] == meta["expected_session_id"]
            } else {
                node_matches(row, target)
            }
    };
    let mut nodes = snapshot_rows(&snapshot, "fleet").filter(matches).peekable();
    let first = nodes.peek().copied();
    let id = if let Some(row) = first {
        string(row, "listener_id").to_owned()
    } else if explicit_target && !needs_device {
        // Exact canonical IDs also cover hosted nodes with no Fleet device.
        crate::core::identity::canonical_node_id(target)?
    } else {
        return Err("Session not found. Use an exact route from cito find or status.".into());
    };
    let mut hosts = std::collections::BTreeSet::new();
    let mut local_binding = None;
    for node in nodes {
        if node["listener_id"] != id {
            return Err("Target is ambiguous. Use an exact session route.".into());
        }
        if let Some(host) = node["host_id"].as_str() {
            hosts.insert(host);
            if host == local_id {
                local_binding = node.get("local_binding");
            }
        }
    }
    let device = if needs_device {
        let id = if let Some(selected) = selected_device {
            let id = string(selected, "host_id");
            if !hosts.contains(id) {
                return Err("Session is not attached to the selected device.".into());
            }
            id
        } else if !explicit_target && hosts.contains(local_id) {
            local_id
        } else if hosts.len() == 1 {
            hosts.first().copied().unwrap()
        } else {
            return Err(
                "Specify --device for this session. Run cito devices for device IDs.".into(),
            );
        };
        Some(id.to_owned())
    } else {
        None
    };
    let action = match cmd {
        "scope" => NodeAction::SetScope {
            scope: if input["scope"] == "self" {
                Scope::SelfOnly
            } else {
                Scope::Workspace
            },
        },
        "rename" => NodeAction::Rename {
            title: string(input, "title").to_owned(),
        },
        "pin" => NodeAction::Pin,
        "unpin" => NodeAction::Unpin,
        "unlisten" => NodeAction::Stop,
        _ => unreachable!("CLI management dispatch and admission differ"),
    };
    let use_binding = device.as_deref().is_none_or(|id| id == local_id);
    let mut body = json!({"op":"control","command":ControlCommand::Node(NodeCommand {listener_id:id,device,action})});
    if let Some(binding) = local_binding.filter(|_| use_binding) {
        body["expected_binding"] = binding.clone();
    }
    request(body)
}

pub(super) fn mcp_cli_request(
    config: &NativeConfig,
    cmd: &str,
    input: &Value,
    meta: &Value,
) -> Result<Value, String> {
    let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":format!("cito_{cmd}"),"arguments":input,"_meta":meta}});
    let response = http_post_mcp(
        config.daemon_port,
        &body.to_string(),
        Duration::from_secs(30),
    )?;
    let rpc = crate::extract_jsonrpc_from_http_body(&response.body)
        .ok_or_else(|| format!("HTTP {}", response.status))?;
    decode_mcp_cli_response(rpc)
}

fn decode_mcp_cli_response(rpc: Value) -> Result<Value, String> {
    let diagnostic =
        |value: &Value| crate::support::response_diagnostic(value, "The request failed");
    if let Some(error) = rpc.get("error") {
        if approval_required(&error["data"]).is_some() {
            return Ok(error["data"].clone());
        }
        return Err(diagnostic(&rpc));
    }
    let result = &rpc["result"];
    let text = result["content"][0]["text"].as_str();
    let payload = result
        .get("structuredContent")
        .filter(|value| value.is_object())
        .cloned()
        .or_else(|| text.and_then(|text| serde_json::from_str(text).ok()));
    let payload = payload.ok_or_else(|| {
        if result["isError"] == true {
            text.unwrap_or("Invalid daemon response").to_owned()
        } else {
            "Invalid daemon response".to_owned()
        }
    })?;
    if result["isError"] == true
        && envelope_error_code(&payload) != Some("AMBIGUOUS_CALLER")
        && approval_required(&payload).is_none()
    {
        return Err(diagnostic(&payload));
    }
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::super::{
        args::parse_cli, output::format_management_receipt, receipt::cli_settlement,
    };
    use super::*;
    use crate::plugins::LoadedPlugins;

    #[test]
    fn devices_rename_accepts_a_hub_scoped_selector_and_two_clear_spellings() {
        let plugins = LoadedPlugins {
            plugins: Vec::new(),
            rejected_ids: Default::default(),
        };
        let parse = |args: &[&str]| {
            parse_cli(
                "devices",
                &args.iter().map(|s| (*s).into()).collect::<Vec<_>>(),
                &plugins,
            )
            .map(|(input, _)| input)
        };
        let rename = parse(&["rename", "Travel Desk", "Studio", "--hub=work", "--json"]).unwrap();
        assert_eq!(
            rename,
            json!({"subcommand":"rename","device":"Travel Desk","host_name":"Studio","hub":"work"})
        );
        let clear = parse(&["rename", "desk", "--clear", "--hub", "work", "--json"]).unwrap();
        assert_eq!(
            clear,
            parse(&["rename", "desk", "", "--hub", "work", "--json"]).unwrap()
        );
        assert_eq!(clear["host_name"], "");
        for args in [
            &["rename", "desk"][..],
            &["rename", "desk", "Studio", "--clear"],
            &["rename", "desk", "--clear=true"],
            &["rename", "desk", "Bad\nName"],
            &["--clear"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
        let snapshot = json!({"devices":[
            {"hub":"personal","host_id":"other","host_name":"Travel Desk"},
            {"hub":"work","host_id":"desk","host_name":"Travel Desk","availability":"DISCONNECTED_RETAINED"}
        ], "fleet":[]});
        let devices = device_inventory(&snapshot, "local-id", &json!({"name":rename["hub"]}));
        assert_eq!(
            select_device(&devices, string(&rename, "device")).unwrap()["host_id"],
            "desk"
        );
        assert_eq!(
            select_device(&devices, string(&clear, "device")).unwrap()["host_id"],
            "desk"
        );
        let (receipt, exit) = cli_settlement(json!({"ok":true,"committed":true,"hub":"work",
            "device_name":{"host_id":"desk","host_name":"Studio","custom_host_name":"Studio"}}));
        assert_eq!(exit, 0);
        assert_eq!(
            format_management_receipt("devices", &rename, &receipt),
            "Renamed device [desk] to Studio on work.\n"
        );
    }
}
