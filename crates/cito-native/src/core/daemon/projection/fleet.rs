//! Fleet, device, and management approval projections.

use super::super::DaemonService;
use super::{project_fields, sessions::agent_message_reachable, HubSample};
use crate::core::{
    auth::principal_ids_equal,
    identity::string,
    lease::{attachments, evaluate_node_lease},
    primitives::scoped_id,
};
use crate::plugins::now_ms;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const FLEET_NODE_FIELDS: &[&str] = &[
    "listener_id",
    "harness",
    "session_id",
    "title",
    "about",
    "custom_title",
    "cwd",
    "repo",
    "branch",
    "scope",
];

pub(super) fn project_fleet_counts(hub: &mut Value, fleet: &[Value]) {
    let (mut active, mut offline) = (0, 0);
    for row in fleet
        .iter()
        .filter(|row| row["hub"] == hub["name"] && row["harness"] != "human")
    {
        match string(row, "availability") {
            "ACTIVE" => active += 1,
            "DISCONNECTED_RETAINED" => offline += 1,
            _ => {}
        }
    }
    hub["fleet_active_count"] = json!(active);
    hub["fleet_offline_count"] = json!(offline);
}

pub(super) fn device_attachment(
    row: &Value,
    host: &str,
    name: &str,
    availability: &str,
    is_local: bool,
) -> Value {
    json!({"channel_id":format!("{host}:{}", string(row, "harness")), "location":"device",
        "host_id":host, "host_name":name, "display_name":name, "availability":availability, "is_local":is_local})
}

impl DaemonService {
    /// Project one resolved Fleet node/device pair onto the companion wire.
    #[doc(hidden)]
    pub fn project_fleet_device(
        entry: Value,
        attachment: Value,
        listen_mode: &str,
        effective_host_name: &str,
        auth_valid: bool,
        _local_binding: bool,
    ) -> Value {
        let mut entry =
            Self::fleet_device_fields(entry, attachment, listen_mode, effective_host_name);
        entry["can_message"] = json!(agent_message_reachable(&entry, auth_valid));
        entry
    }

    fn fleet_device_fields(
        mut entry: Value,
        mut attachment: Value,
        listen_mode: &str,
        effective_host_name: &str,
    ) -> Value {
        let is_local = attachment["is_local"] == true;
        if is_local {
            attachment["display_name"] = json!(effective_host_name);
            attachment["host_name"] = json!(effective_host_name);
        }
        entry["host_id"] = attachment["host_id"].clone();
        entry["host_name"] = attachment["host_name"].clone();
        entry["availability"] = attachment["availability"].clone();
        entry["is_local"] = json!(is_local);
        entry["listen_mode"] = json!(listen_mode);
        entry["attachments"] = json!([attachment]);
        entry
    }

    pub(super) fn fleet(
        &self,
        order: &[String],
        samples: &HashMap<&str, HubSample>,
        sessions: &[Value],
        addresses: &HashMap<&str, Vec<Value>>,
        effective_host_name: &str,
    ) -> Result<Vec<Value>, String> {
        let history = self.state.directory_mru()?;
        let mru: HashMap<_, _> = history
            .iter()
            .enumerate()
            .map(|(index, row)| {
                (
                    string(row, "scoped_id"),
                    (index + 1, &row["last_referenced_at_ms"]),
                )
            })
            .collect();
        let now = now_ms();
        let mut fleet = Vec::new();
        for hub in order {
            let Some(slot) = self.slots.get(hub) else {
                continue;
            };
            let sample = &samples[hub.as_str()];
            // Node/device pairs are scoped to their Hub route, as are copy history
            // and controls. Keep the same pair on a different Hub independently addressable.
            let mut devices = BTreeMap::new();
            let project_node = |row: &Value| {
                let mut entry = project_fields(row, FLEET_NODE_FIELDS);
                let scoped_id = scoped_id(hub, string(row, "public_id"), true);
                entry["hub"] = json!(hub);
                entry["scoped_id"] = json!(scoped_id);
                entry["user"] = row["owner_user"].clone();
                entry["is_self_principal"] = json!(true);
                entry["node_availability"] = row
                    .get("node_availability")
                    .cloned()
                    .unwrap_or_else(|| json!(evaluate_node_lease(row, now)));
                entry["display_address"] = json!(crate::core::identity::display_address(
                    hub,
                    &self.config.default_hub,
                    row,
                    &addresses[hub.as_str()],
                ));
                if let Some((rank, at)) = mru.get(scoped_id.as_str()) {
                    entry["mru_rank"] = json!(rank);
                    entry["last_referenced_at_ms"] = (*at).clone();
                }
                entry
            };
            let local_name = sample.device_host_name(&self.host_id, true, effective_host_name);
            let project_device =
                |entry, mut attachment: Value, mode: &str, remote: Option<&Value>| {
                    let host = string(&attachment, "host_id").to_owned();
                    if attachment["is_local"] != true {
                        let name =
                            sample.device_host_name(string(&attachment, "host_id"), false, "");
                        if !name.is_empty() {
                            attachment["host_name"] = json!(name);
                            attachment["display_name"] = json!(name);
                        }
                    }
                    let mut entry = Self::fleet_device_fields(entry, attachment, mode, local_name);
                    self.project_session_controls(&mut entry, sample, remote, Some(&host));
                    entry
                };
            let mut owned_nodes = HashMap::new();
            for row in &sample.directory {
                if !principal_ids_equal(
                    string(row, "principal_id"),
                    string(&slot.identity, "principal_id"),
                ) {
                    continue;
                }
                let node = string(row, "listener_id");
                owned_nodes.insert(node, row);
                if row["channels"].is_object() {
                    let mut common = None;
                    for attachment in attachments(row, &self.host_id, now) {
                        // Hub services have no device host ID.
                        let host = string(&attachment, "host_id").to_owned();
                        if host.is_empty() {
                            continue;
                        }
                        let channel = &row["channels"][string(&attachment, "channel_id")];
                        let mode = channel["listen_mode"]
                            .as_str()
                            .or_else(|| row["listen_mode"].as_str())
                            .unwrap_or("manual");
                        let common = common.get_or_insert_with(|| project_node(row));
                        devices.insert(
                            (node, host),
                            project_device(common.clone(), attachment, mode, Some(row)),
                        );
                    }
                } else {
                    // Legacy registrations advertised only a single device summary.
                    let host = string(row, "host_id");
                    let availability = evaluate_node_lease(row, now);
                    if !host.is_empty()
                        && host != "hub"
                        && matches!(availability, "ACTIVE" | "DISCONNECTED_RETAINED")
                    {
                        let name = string(row, "host_name");
                        let attachment =
                            device_attachment(row, host, name, availability, host == self.host_id);
                        devices.insert(
                            (node, host.to_owned()),
                            project_device(
                                project_node(row),
                                attachment,
                                row["listen_mode"].as_str().unwrap_or("manual"),
                                Some(row),
                            ),
                        );
                    }
                }
            }
            for row in sessions.iter().filter(|row| {
                row["hub"] == *hub
                    && row["host_id"] == self.host_id
                    && row["is_self_principal"] == true
            }) {
                // The local binding owns local capabilities even while the Hub is offline.
                // Replace only its own device, not other hosts of the same Node.
                let key = (string(row, "listener_id"), self.host_id.clone());
                let attachment = devices
                    .remove(&key)
                    .map(|mut entry| entry["attachments"][0].take())
                    .unwrap_or_else(|| {
                        device_attachment(
                            row,
                            &self.host_id,
                            effective_host_name,
                            string(row, "availability"),
                            true,
                        )
                    });
                devices.insert(
                    key,
                    project_device(
                        project_node(row),
                        attachment,
                        row["listen_mode"].as_str().unwrap_or("manual"),
                        owned_nodes.get(string(row, "listener_id")).copied(),
                    ),
                );
            }
            fleet.extend(devices.into_values());
        }
        Ok(fleet)
    }

    pub(super) fn project_devices(
        &self,
        order: &[String],
        samples: &HashMap<&str, HubSample>,
        fleet: &[Value],
        local_name: &str,
    ) -> Vec<Value> {
        let mut routes = BTreeMap::new();
        for row in fleet {
            let key = (string(row, "hub"), string(row, "host_id"));
            if routes
                .get(&key)
                .is_none_or(|prior: &&Value| prior["availability"] != "ACTIVE")
            {
                routes.insert(key, row);
            }
        }
        let mut devices = Vec::new();
        for hub in order.iter().map(String::as_str) {
            let Some(slot) = self.slots.get(hub) else {
                continue;
            };
            let sample = &samples[hub];
            let hosts: BTreeSet<_> = routes
                .range((hub, "")..)
                .take_while(|((name, _), _)| *name == hub)
                .map(|((_, host), _)| *host)
                .chain(
                    sample
                        .management
                        .device_names
                        .keys()
                        .map(String::as_str)
                        .filter(|_| sample.capabilities.auth_valid()),
                )
                .chain(std::iter::once(self.host_id.as_str()))
                .collect();
            for host in hosts {
                let is_local = host == self.host_id;
                let route = routes.get(&(hub, host)).copied();
                let fallback = if is_local {
                    local_name
                } else {
                    route.map_or("", |row| string(row, "host_name"))
                };
                let name = sample.device_host_name(host, is_local, fallback);
                let control = sample.device_control(host, false, name);
                let mut row = json!({"hub":hub,"host_id":host,"host_name":name,"is_local":is_local,
                    "availability":route.map(|row| &row["availability"]),
                    "device_control":control,"supports_remote_management":control.as_ref().is_some_and(|status| status["supports_remote_management"] == true)});
                if is_local {
                    row["auto_listen"] = json!(slot.config["autoListen"] == true);
                }
                sample.project_name_fields(host, &mut row);
                devices.push(row);
            }
        }
        devices
    }

    pub(super) fn project_approvals(
        &self,
        frame: &mut Value,
        order: &[String],
        samples: &HashMap<&str, HubSample>,
    ) {
        let mut observed = Vec::new();
        let mut pending = Vec::new();
        let mut recent = Vec::new();
        for hub in order {
            let Some(sample) = samples
                .get(hub.as_str())
                .filter(|sample| sample.capabilities.auth_valid())
            else {
                continue;
            };
            let Some(approvals) = &sample.management.approvals else {
                continue;
            };
            let authority = self.hub_authority(&self.slots[hub]);
            for mut row in approvals.iter().cloned() {
                row["hub"] = json!(hub);
                row["hub_authority"] = authority.clone();
                match row["settlement"]["decision_status"].as_str() {
                    Some("pending") => pending.push(row),
                    Some("approved" | "denied" | "expired") => recent.push(row),
                    _ => {}
                }
            }
            // An empty snapshot covers this authority; an omitted stream does not.
            observed.push(authority);
        }
        frame["approvals_observed_authorities"] = Value::Array(observed);
        frame["pending_approvals"] = Value::Array(pending);
        frame["recent_approvals"] = Value::Array(recent);
    }
}
