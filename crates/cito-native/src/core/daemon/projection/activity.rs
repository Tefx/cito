//! Activity history, pagination, and reply and follow-up presentation.

use super::{
    super::DaemonService, addresses::same_hub_sender, project_fields, sender_display_address,
    sender_route, HubSample,
};
use crate::core::{
    auth::principal_ids_equal,
    hub::configured_auth_mode,
    identity::{is_live_peer, same_node_id, string},
    lease::{attachment_availability, evaluate_node_lease, registration_now},
    primitives::scoped_id,
    state::LocalState,
    transport::HubClient,
};
use crate::plugins::now_ms;
use serde_json::{json, Value};
use std::collections::HashMap;

const ACTIVITY_FIELDS: &[&str] = &[
    "seq",
    "row_generation",
    "body_generation",
    "hub",
    "signal_id",
    "listener_id",
    "from_user",
    "from_host_name",
    "from_host_id",
    "from_harness",
    "from_listener_id",
    "from_is_self_principal",
    "from_title",
    "from_about",
    "message",
    "held_reason",
    "in_reply_to",
    "reply_preview",
    "outbound",
    "created_at",
    "state",
    "acknowledged_at_ms",
    "unread",
    "target_harness",
    "target_title",
    "target_scoped_id",
    "target_display_address",
    "from_scoped_id",
    "from_display_address",
    "message_truncated",
    "for_me",
    "can_reply",
    "sent_by_me",
    "can_follow_up",
    "follow_up_unavailable_reason",
    "delivery_hint",
];
fn message_preview(message: &str) -> Option<String> {
    const LIMIT: usize = 512;
    const SUFFIX: &str = "…";
    // This is a literal excerpt, not repaired Markdown or a flattened first line.
    // Keep all original bytes up to the last scalar that fits before the marker.
    (message.len() > LIMIT).then(|| {
        let end = message.floor_char_boundary(LIMIT - SUFFIX.len());
        format!("{}{SUFFIX}", &message[..end])
    })
}

fn is_node_routable(
    state: &LocalState,
    slot: &HubClient,
    peers: &[Value],
    node: &str,
    now: u64,
    allow_unobserved: bool,
) -> bool {
    let local_stopped = state
        .listener(&slot.name, node)
        .ok()
        .flatten()
        .filter(|local| {
            local["status"] != "ACTIVE"
                && local["status"] != "FENCED_INACTIVE"
                && local["binding_generation"].as_u64().unwrap_or(0) > 0
                && (string(local, "hub_url").is_empty()
                    || slot.matches_endpoint(string(local, "hub_url")))
                && principal_ids_equal(
                    string(local, "principal_id"),
                    string(&slot.identity, "principal_id"),
                )
        });
    if local_stopped.is_none() && allow_unobserved {
        return true;
    }
    peers.iter().any(|peer| {
        if !same_node_id(string(peer, "listener_id"), node)
            || !(peer["scope"] == "workspace"
                || principal_ids_equal(
                    string(peer, "principal_id"),
                    string(&slot.identity, "principal_id"),
                ))
        {
            return false;
        }
        let Some(local) = &local_stopped else {
            return is_live_peer(peer, now);
        };
        if peer["human_paused"] == true {
            return false;
        }
        // A stop only covers this attachment and generation, not a new
        // incarnation or an attachment on another host.
        let host = string(local, "host_id");
        let stopped_channel = format!("{host}:{}", string(local, "harness"));
        let stopped_gen = local["binding_generation"].as_u64().unwrap_or(0);
        let node_gen = peer["binding_generation"].as_u64().unwrap_or(0);
        if let Some(channels) = peer["channels"].as_object() {
            let observed_now = registration_now(peer, now);
            channels.iter().any(|(id, channel)| {
                let generation = if peer["harness"] == "human" {
                    channel["binding_generation"].as_u64().unwrap_or(0)
                } else {
                    node_gen
                };
                (id != &stopped_channel || generation > stopped_gen)
                    && matches!(
                        attachment_availability(channel, observed_now),
                        "ACTIVE" | "DISCONNECTED_RETAINED"
                    )
            })
        } else {
            let peer_host = string(peer, "host_id");
            ((!peer_host.is_empty() && peer_host != host) || node_gen > stopped_gen)
                && matches!(
                    evaluate_node_lease(peer, now),
                    "ACTIVE" | "DISCONNECTED_RETAINED"
                )
        }
    })
}

impl DaemonService {
    #[cfg(test)]
    pub(in crate::core::daemon) fn activity_dto(
        &self,
        rows: Vec<Value>,
        addresses: &HashMap<&str, Vec<Value>>,
    ) -> Vec<Value> {
        self.activity_dto_from(&rows, addresses, &self.hub_samples(false))
    }

    fn activity_dto_from(
        &self,
        rows: &[Value],
        addresses: &HashMap<&str, Vec<Value>>,
        samples: &HashMap<&str, HubSample>,
    ) -> Vec<Value> {
        let now = now_ms();
        let mut human_nodes = HashMap::new();
        rows.iter()
            .cloned()
            .map(|mut row| {
                let hub = string(&row, "hub").to_owned();
                let hub = hub.as_str();
                let peers = addresses.get(hub).map(Vec::as_slice).unwrap_or_default();
                let viewer = self.slots.get(hub).map_or(&Value::Null, |slot| &slot.identity);
                let outbound = row["outbound"] == 1;
                let sent_by_me = row["sent_by_me"] == true;
                if sent_by_me && string(&row, "from_title").is_empty() {
                    row["from_title"] = json!("You");
                }
                let target = if outbound {
                    row["from_host_id"] = json!(self.host_id);
                    json!({"owner_user":row["target_user"],"harness":row["target_harness"],"title":row["target_title"],"listener_id":row["listener_id"],"public_id":row["target_public_id"]})
                } else { self
                    .state
                    .listener(hub, string(&row, "listener_id"))
                    .ok()
                    .flatten()
                    .unwrap_or(Value::Null) };
                row["outbound"] = json!(outbound);
                let for_me = row["for_me"] == true;
                row["unread"] = json!(for_me && row["acknowledged_at_ms"].is_null());
                row["target_harness"] = json!(string(&target, "harness"));
                row["target_title"] = json!(string(&target, "title"));
                let target_id = string(&target, "listener_id");
                let target_public = string(&target, "public_id");
                let destination = if !target_public.is_empty() {
                    Some(target_public.to_owned())
                } else if !target_id.is_empty() {
                    Some(crate::core::identity::public_listener_id(string(&target, "owner_user"), target_id))
                } else {
                    None
                };
                row["target_scoped_id"] = json!(destination.map(|id| crate::core::identity::qualify_address(hub, id)));
                row["target_display_address"] = if target.is_null() {
                    Value::Null
                } else {
                    json!(crate::core::identity::display_address_for(
                        hub, &self.config.default_hub, &target, peers, viewer
                    ))
                };
                let source = row["from_listener_id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let own_principal = string(viewer, "principal_id");
                row["from_is_self_principal"] = json!(if own_principal.is_empty() {
                    None
                } else {
                    // The ledger principal is the sender only for outbound rows;
                    // on received rows, principal_id belongs to the recipient.
                    ["sender_principal_id", "from_principal_id"]
                        .into_iter()
                        .chain(outbound.then_some("principal_id"))
                        .map(|key| string(&row, key))
                        .find(|id| !id.is_empty())
                        .or_else(|| {
                            let id = same_hub_sender(hub, source.as_deref()?)?;
                            peers.iter().find_map(|peer| {
                                let principal = string(peer, "principal_id");
                                (!principal.is_empty()
                                    && (peer["listener_id"] == id || peer["public_id"] == id))
                                    .then_some(principal)
                            })
                        })
                        .map(|sender| principal_ids_equal(sender, own_principal))
                });
                // Activity replies carry the row's Hub separately. Keep the legacy
                // local spelling stable instead of changing a draft's target when
                // an unrelated Hub is added, removed, or made the default.
                let reply_address = |id: &str| {
                    if hub == "local" && !id.contains(':') {
                        json!(id)
                    } else {
                        json!(scoped_id(hub, id, true))
                    }
                };
                row["from_scoped_id"] = match source.as_deref() {
                    // Preserve foreign references for display, never as a reply route.
                    Some(id) => same_hub_sender(hub, id).map_or_else(|| json!(id), reply_address),
                    None if row["from_harness"] == "human" && !string(&row, "from_user").is_empty() => {
                        reply_address(&format!("@{}", string(&row, "from_user")))
                    }
                    None => Value::Null,
                };
                row["from_display_address"] = json!(sender_display_address(
                    hub,
                    &self.config.default_hub,
                    source.as_deref(),
                    string(&row, "from_user"),
                    string(&row, "from_harness"),
                    peers, viewer
                ));
                if row["in_reply_to"].is_string() {
                    let mut selector = json!({"signal_id":row["in_reply_to"]});
                    if !row["parent_seq"].is_null() {
                        selector["seq"] = row["parent_seq"].clone();
                    }
                    if let Ok(parent) = self.state.activity_message(hub, &selector) {
                        if crate::core::primitives::same_canonical_hub_endpoint(string(&row,"hub_url"),string(&parent,"hub_url")) && principal_ids_equal(string(&row,"principal_id"), string(&parent,"principal_id")) {
                            let body = string(&parent,"message");
                            row["reply_preview"] = json!(message_preview(body).unwrap_or_else(|| body.to_owned()));
                        }
                    }
                }
                let preview = message_preview(string(&row, "message"));
                row["message_truncated"] = json!(preview.is_some());
                if let Some(preview) = preview {
                    row["message"] = json!(preview);
                }
                let authority = self.slots.get(hub).zip(samples.get(hub))
                    .filter(|(_, sample)| sample.capabilities.auth_valid());
                let can_reply = for_me && authority.is_some_and(|(slot, sample)| {
                    // A reply must target the retained sender Node, not a handle.
                    sender_route(hub, source.as_deref()).is_some_and(|sender_id| {
                        !same_node_id(&sender_id, target_id) && (
                            (sample.capabilities.supports_scoped_reply_grant
                                && configured_auth_mode(&slot.config) == Some("oidc")
                                && row["seq"].as_i64().is_some_and(|seq| seq > 0)
                                && crate::core::identity::valid_raw_id(string(&row, "signal_id")))
                            || is_node_routable(
                                &self.state, slot, peers, &sender_id, now, !sample.capabilities.observation_current,
                            )
                        )
                    })
                });
                let follow_up_reason = if !sent_by_me {
                    None
                } else if let Some((slot, _)) = authority {
                    let human = human_nodes.entry(hub.to_owned()).or_insert_with(|| {
                        crate::core::registration::local_node_id(&self.state, slot, "human", "default").ok()
                    });
                    match human.as_deref() {
                        Some(node) if same_node_id(node, target_id) => Some("self_send"),
                        Some(_) if is_node_routable(&self.state, slot, peers, target_id, now, false) => None,
                        _ => Some("recipient_unavailable"),
                    }
                } else {
                    Some("auth_required")
                };
                row["for_me"] = json!(for_me);
                row["sent_by_me"] = json!(sent_by_me);
                row["can_reply"] = json!(can_reply);
                row["can_follow_up"] = json!(sent_by_me && follow_up_reason.is_none());
                row["follow_up_unavailable_reason"] = json!(follow_up_reason);
                project_fields(&row, ACTIVITY_FIELDS)
            })
            .collect()
    }

    pub(in crate::core::daemon) fn project_activity_from(
        &self,
        frame: &mut Value,
        addresses: &HashMap<&str, Vec<Value>>,
        samples: &HashMap<&str, HubSample>,
        continuation: Option<(u64, &str)>,
    ) -> Result<(), String> {
        // Local queries and read-only snapshots bypass slot reload. Credentials
        // can expire or be rejected between polls without replacing the slot.
        self.sync_activity_authorities()?;
        let offset = continuation.map_or(0, |(offset, _)| offset);
        let page = self.state.query_activity_page(
            &self.companion.activity_filter,
            &self.companion.activity_hub,
            &self.companion.activity_query,
            continuation,
        )?;
        let next = offset.saturating_add(page.rows.len() as u64);
        frame["activity_supports_sent"] = json!(true);
        frame["activity_offset"] = json!(offset);
        frame["activity_next_offset"] = json!((next < page.total).then_some(next));
        let (total, unread) = if continuation.is_none()
            && self.companion.activity_filter == "all"
            && self.companion.activity_hub.is_empty()
            && self.companion.activity_query.trim().is_empty()
        {
            (page.total, page.unread)
        } else {
            self.state
                .scoped_activity_counts(&self.companion.activity_hub)?
        };
        frame["activity"] = json!(self.activity_dto_from(&page.rows, addresses, samples));
        frame["activity_total"] = json!(page.total);
        frame["activity_unread_count"] = json!(page.unread);
        frame["activity_has_any"] = json!(total > 0);
        frame["activity_hub"] = json!(self.companion.activity_hub);
        frame["activity_filter"] = json!(self.companion.activity_filter);
        frame["activity_query"] = json!(self.companion.activity_query);
        frame["activity_snapshot"] = json!(page.snapshot);
        // Legacy activity_snapshot is not evidence of the protected bulk contract.
        let mut bulk = json!({
            "version": 1,
            "mark_read_snapshot": page.mark_read_snapshot,
            "clear_history_snapshot": page.clear_history_snapshot,
        });
        let accounts = |hubs: &std::collections::BTreeSet<String>| {
            hubs.iter().map(|hub| {
                let identity = &self.slots[hub].identity;
                json!({"hub":hub,"user":identity["owner_user"],"principal_id":identity["principal_id"]})
            }).collect::<Vec<_>>()
        };
        if page.clear_history_snapshot.is_some() {
            bulk["clear_history_accounts"] = json!(accounts(&page.clear_history_hubs));
        }
        if page.eligible_unread > 0 {
            bulk["mark_read_accounts"] = json!(accounts(&page.mark_read_hubs));
            bulk["mark_read_count"] = json!(page.eligible_unread);
        }
        if page.skipped_unread > 0 {
            bulk["skipped_unread_count"] = json!(page.skipped_unread);
        }
        frame["activity_bulk"] = bulk;
        frame["unread_count"] = json!(unread);
        Ok(())
    }

    pub(super) fn has_sent_signal(&self) -> Result<bool, String> {
        // A recorded publication counts even after it is hidden from Activity.
        Ok(!self
            .state
            .db
            .query("SELECT 1 FROM local_outbound_activity LIMIT 1", &[])?
            .is_empty())
    }
}
