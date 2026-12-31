//! Local bindings, node controls, and Human inbox presentation.

use super::super::{DaemonService, HubAccess};
use super::{project_fields, HubSample};
use crate::core::{
    auth::principal_ids_equal,
    hub::{configured_auth_mode, HubEngine},
    identity::string,
    lease::{attachment_availability, evaluate_node_lease, registration_now},
};
use crate::plugins::now_ms;
use serde_json::{json, Value};
use std::{collections::HashMap, sync::atomic::Ordering};

const SESSION_FIELDS: &[&str] = &[
    "hub",
    "listener_id",
    "public_id",
    "tag",
    "principal_id",
    "owner_user",
    "host_id",
    "host_name",
    "harness",
    "session_id",
    "endpoint_pid",
    "cwd",
    "repo",
    "branch",
    "title",
    "about",
    "scope",
    "status",
    "listen_mode",
    "custom_title",
    "scoped_id",
    "display_address",
    "channels",
];

pub(super) fn agent_message_reachable(row: &Value, connected: bool) -> bool {
    connected
        && row["harness"] != "human"
        && row.get("node_availability").unwrap_or(&row["availability"]) == "ACTIVE"
}

pub(in crate::core::daemon) fn scope_generation(reg: &Value) -> String {
    HubEngine::directory_scope_generation(reg)
}

impl DaemonService {
    pub(in crate::core::daemon) fn live_receivers(&self) -> Result<Vec<Value>, String> {
        Ok(self
            .state
            .active()?
            .into_iter()
            .filter(|row| {
                self.slots.get(string(row, "hub")).is_some_and(|slot| {
                    !slot.closed.load(Ordering::SeqCst)
                        && slot.auth_valid()
                        && slot.matches_endpoint(string(row, "hub_url"))
                        && crate::core::auth::principal_ids_equal(
                            string(row, "principal_id"),
                            string(&slot.identity, "principal_id"),
                        )
                })
            })
            .collect())
    }

    pub(super) fn local_sessions(
        &self,
        samples: &HashMap<&str, HubSample>,
        addresses: &HashMap<&str, Vec<Value>>,
    ) -> Result<Vec<Value>, String> {
        let mut sessions: Vec<Value> = self
            .state
            .active()?
            .into_iter()
            .filter(|row| self.slots.contains_key(string(row, "hub")))
            .collect();
        for row in &mut sessions {
            self.project_local_session(row, addresses, &samples[string(row, "hub")])?;
            if row["harness"] == "human" {
                let directory = &samples[string(row, "hub")].directory;
                if let Some(peer) = directory
                    .iter()
                    .find(|peer| peer["listener_id"] == row["listener_id"])
                {
                    let mut peer = peer.clone();
                    if let Some(channels) = peer["channels"].as_object_mut() {
                        channels.remove(&format!("{}:human", self.host_id));
                    }
                    row["channels"] =
                        json!(
                            crate::core::lease::attachments(&peer, &self.host_id, now_ms())
                                .iter()
                                .filter_map(|a| a["display_name"].as_str())
                                .collect::<Vec<_>>()
                        );
                }
            }
        }
        Ok(sessions)
    }

    fn project_local_session(
        &self,
        row: &mut Value,
        addresses: &HashMap<&str, Vec<Value>>,
        sample: &HubSample,
    ) -> Result<(), String> {
        let channel = format!("{}:{}", self.host_id, string(row, "harness"));
        let now = now_ms();
        let remote = sample.directory.iter().find(|remote| {
            remote["listener_id"] == row["listener_id"]
                && principal_ids_equal(string(remote, "principal_id"), string(row, "principal_id"))
                && crate::core::registration::remote_matches_listener(remote, row, &channel)
        });
        let (availability, node_availability) = remote.map_or(("ACTIVE", "ACTIVE"), |remote| {
            let node = evaluate_node_lease(remote, now);
            let device = remote["channels"].as_object().map_or(node, |channels| {
                channels.get(&channel).map_or("UNLISTENED", |route| {
                    attachment_availability(route, registration_now(remote, now))
                })
            });
            (device, node)
        });
        let explicit = row["hub_title_explicit"] == 1;
        *row = project_fields(row, SESSION_FIELDS);
        row["availability"] = json!(availability);
        row["node_availability"] = json!(node_availability);
        // Unlike Directory and Fleet, the local session starts with the
        // locally persisted report and has not yet resolved a display name.
        let own = self.slots.get(string(row, "hub")).is_some_and(|slot| {
            crate::core::auth::principal_matches(string(row, "principal_id"), &slot.identity)
        });
        if own && row["host_id"] == self.host_id {
            row["host_name"] =
                json!(sample.device_host_name(&self.host_id, true, string(row, "host_name")));
        }
        self.project_session_controls(row, sample, remote, Some(&self.host_id));
        row["custom_title"] = json!(
            explicit
                || self
                    .state
                    .custom_title(string(row, "harness"), string(row, "session_id"))?
                    .is_some()
        );
        row["scoped_id"] = json!(self.scoped(string(row, "hub"), string(row, "public_id")));
        let hub = string(row, "hub");
        row["display_address"] = json!(crate::core::identity::display_address(
            hub,
            &self.config.default_hub,
            row,
            &addresses[hub]
        ));
        Ok(())
    }
}

impl HubAccess {
    pub(super) fn project_session_controls(
        &self,
        row: &mut Value,
        sample: &HubSample,
        remote: Option<&Value>,
        selected_host: Option<&str>,
    ) {
        let slot = self.slots.get(string(row, "hub"));
        let own = slot.is_some_and(|slot| {
            crate::core::auth::principal_matches(string(row, "principal_id"), &slot.identity)
        }) || row["is_self_principal"] == true;
        let local = (own && selected_host.is_none_or(|host| host == self.host_id))
            .then(|| {
                self.state
                    .listener(string(row, "hub"), string(row, "listener_id"))
                    .ok()
                    .flatten()
            })
            .flatten()
            .filter(|listener| {
                listener["status"] == "ACTIVE"
                    && listener["host_id"] == self.host_id
                    && (selected_host.is_some()
                        || remote.is_some_and(|reg| {
                            let channel =
                                format!("{}:{}", self.host_id, string(listener, "harness"));
                            (reg["channels"][&channel]["host_id"] == self.host_id
                                || (reg.get("channels").is_none()
                                    && reg["host_id"] == self.host_id))
                                && crate::core::registration::remote_matches_listener(
                                    reg, listener, &channel,
                                )
                        }))
                    && slot.is_some_and(|s| {
                        s.matches_endpoint(string(listener, "hub_url"))
                            && crate::core::auth::principal_matches(
                                string(listener, "principal_id"),
                                &s.identity,
                            )
                    })
            });
        if let Some(listener) = &local {
            if selected_host.is_some() || row["attachments"].as_array().is_none_or(|a| a.len() <= 1)
            {
                row["listen_mode"] = listener["listen_mode"].clone();
            }
            row["local_binding"] = crate::core::registration::binding_stamp(Some(listener));
        }
        let connected =
            sample.capabilities.auth_valid() && sample.capabilities.status() == "connected";
        let supports_hub = sample.management.supported;
        let device = sample.management.devices.get(string(row, "host_id"));
        let supports_device =
            device.is_some_and(|status| status["supports_remote_management"] == true);
        let agent = row["harness"] != "human";
        let local_controls = own && local.is_some();
        // The Hub can manage a Node even when this Mac has no enrolled device.
        let remote_node = remote.filter(|_| {
            own && connected && agent && (supports_hub || sample.management.summary.is_some())
        });
        let now = remote_node.map_or_else(now_ms, |reg| {
            registration_now(reg, slot.map_or_else(now_ms, |slot| slot.server_now()))
        });
        let review = |host: Option<&str>| {
            remote_node.and_then(|reg| HubEngine::directory_node_review(reg, host, now))
        };
        let mut remote_attachment = false;
        let mut selected_mode = None;
        for attachment in row["attachments"].as_array_mut().into_iter().flatten() {
            if let Some(host) = attachment["host_id"]
                .as_str()
                .filter(|host| !host.is_empty())
            {
                let checked = review(Some(host));
                let local_mode = local
                    .as_ref()
                    .filter(|_| host == self.host_id)
                    .and_then(|local| local["listen_mode"].as_str());
                let remote_mode = remote.and_then(|reg| {
                    reg["channels"][string(attachment, "channel_id")]["listen_mode"]
                        .as_str()
                        .or_else(|| {
                            reg["listen_mode"]
                                .as_str()
                                .filter(|_| reg["host_id"] == host)
                        })
                });
                // The button label and review must come from the same pre-image.
                let mode = if checked.is_some() {
                    remote_mode.or(local_mode)
                } else {
                    local_mode.or(remote_mode)
                };
                if selected_host == Some(host) {
                    selected_mode = mode;
                }
                if let Some(mode) = mode.filter(|_| agent) {
                    attachment["listen_mode"] = json!(mode);
                }
                if let Some(checked) = checked {
                    remote_attachment = true;
                    attachment["control_review"] = checked;
                }
            }
        }
        if let Some(mode) = selected_mode {
            row["listen_mode"] = json!(mode);
        }
        let rename = review(None);
        row["rename_review"] = json!(rename);
        row["is_self_principal"] = json!(own);
        row["can_message"] = json!(agent_message_reachable(row, connected));
        row["can_set_scope"] = json!(
            own && connected
                && slot.is_some_and(|slot| configured_auth_mode(&slot.config) == Some("oidc"))
        );
        row["can_pin"] = json!(agent && (local_controls || remote_attachment));
        row["can_rename"] = json!(agent && connected && (local_controls || rename.is_some()));
        row["can_stop"] = json!(agent && (local_controls || remote_attachment));
        row["can_manage_trust"] = json!(supports_hub && connected);
        row["supports_remote_management"] = json!(supports_device);
        row["device_can_manage"] = json!(
            own && (row["host_id"] == self.host_id
                || (connected
                    && supports_device
                    && device.is_some_and(|status| status["supports_policy_cas"] == true)))
        );
        let host = string(row, "host_id");
        if own && !host.is_empty() && host != "hub" {
            let host = host.to_owned();
            if let Some(control) = sample.device_control(&host, agent, string(row, "host_name")) {
                row["device_control"] = control;
            }
            sample.project_name_fields(&host, row);
        }
    }

    pub(super) fn project_human(
        &self,
        record: Option<&Value>,
        current: bool,
        can_set_scope: bool,
    ) -> Value {
        let Some(record) = record else {
            return json!({"human_can_set_scope":false,"human_listener_id":null,"human_paused":null,"human_ack_on_delivery":null,"human_about":null,"human_control_revision":null,"human_availability":"UNLISTENED","human_scope":null,"human_state_status":"unknown"});
        };
        json!({"human_can_set_scope":current && can_set_scope,"human_listener_id":record["listener_id"],"human_paused":record["human_paused"].as_bool().unwrap_or(false),"human_ack_on_delivery":record["human_ack_on_delivery"].as_bool().unwrap_or(true),"human_about":record["about"],"human_control_revision":record["human_control_revision"],"human_availability":crate::core::lease::evaluate_node_lease(record,now_ms()),"human_scope":record["scope"],"human_state_status":if current{"current"}else{"stale"}})
    }
}
