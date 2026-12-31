//! Local and cached peer addresses, scoped routes, and sender display labels.

use super::{super::DaemonService, HubSample};
use crate::core::{
    identity::{canonical_node_id, match_human_handle, ReferenceClass},
    primitives::scoped_id,
    state::LocalState,
    transport::HubClient,
};
use crate::plugins::now_ms;
use serde_json::{json, Value};
use std::collections::HashMap;

// Presentation must cover local registrations before the asynchronous directory
// cache catches up. Cached Hub rows retain their lease and attachment metadata.
pub(in crate::core::daemon) fn address_peers(state: &LocalState, slot: &HubClient) -> Vec<Value> {
    include_local_peers(state, slot, slot.cached_directory())
}
pub(in crate::core::daemon) fn include_local_peers(
    state: &LocalState,
    slot: &HubClient,
    mut peers: Vec<Value>,
) -> Vec<Value> {
    let now = now_ms();
    if let Ok(rows) = state.db.query(
        "SELECT * FROM local_listeners WHERE hub=? AND status='ACTIVE'",
        &[json!(slot.name)],
    ) {
        for mut row in rows.into_iter().filter(|row| {
            slot.matches_endpoint(crate::core::identity::string(row, "hub_url"))
                && crate::core::auth::principal_matches(
                    crate::core::identity::string(row, "principal_id"),
                    &slot.identity,
                )
        }) {
            if let Some(cached) = peers
                .iter_mut()
                .find(|p| p["listener_id"] == row["listener_id"])
            {
                if !crate::core::identity::is_live_peer(cached, now) {
                    // Local registration is authoritative while the directory catches up.
                    // Preserve cached attachments, including their original lease metadata.
                    cached["state"] = json!("ACTIVE");
                    cached["status"] = json!("ACTIVE");
                    cached["updated_at_ms"] = json!(now);
                }
            } else {
                row["state"] = json!("ACTIVE");
                peers.push(row);
            }
        }
    }
    peers
}

pub(super) fn same_hub_sender<'a>(hub: &str, source: &'a str) -> Option<&'a str> {
    match ReferenceClass::Listener.split_qualified(source) {
        Some((name, raw)) => (name == hub).then_some(raw),
        None => Some(source),
    }
}

/// Return the exact sender Node on the receiving Hub, never a display alias or handle.
pub(in crate::core::daemon) fn sender_route(hub: &str, source: Option<&str>) -> Option<String> {
    canonical_node_id(same_hub_sender(hub, source?)?).ok()
}

pub(in crate::core::daemon) fn sender_display_address(
    hub: &str,
    default_hub: &str,
    source: Option<&str>,
    user: &str,
    harness: &str,
    peers: &[Value],
    viewer: &Value,
) -> Option<String> {
    if let Some(id) = source.filter(|id| !id.is_empty()) {
        let Some(id) = same_hub_sender(hub, id) else {
            return Some(id.into());
        };
        let canonical = canonical_node_id(id).unwrap_or_default();
        if let Some(sender) = peers.iter().find(|p| p["listener_id"] == canonical) {
            return Some(crate::core::identity::display_address_for(
                hub,
                default_hub,
                sender,
                peers,
                viewer,
            ));
        }
        if !canonical.is_empty() && !user.is_empty() && !harness.is_empty() {
            let sender = json!({"owner_user":user,"harness":harness,"listener_id":canonical,"public_id":crate::core::identity::public_listener_id(user, &canonical)});
            return Some(crate::core::identity::display_address_for(
                hub,
                default_hub,
                &sender,
                peers,
                viewer,
            ));
        }
        return Some(if hub == default_hub {
            id.into()
        } else {
            scoped_id(hub, id, true)
        });
    }
    if harness != "human" || user.is_empty() {
        return None;
    }
    // A legacy handle is not an extra principal. Compare the first matching Human
    // with the remaining peers and viewer; the viewer alone cannot collide.
    let mut remaining = peers.iter();
    let (principal, viewer) = match remaining.find(|p| match_human_handle(user, p, false).is_some())
    {
        Some(peer) => (&peer["principal_id"], viewer),
        None => (&Value::Null, &Value::Null),
    };
    let address = crate::core::identity::display_address_for(
        hub,
        default_hub,
        &json!({"owner_user":user,"harness":"human","principal_id":principal}),
        remaining.as_slice(),
        viewer,
    );
    address.contains('@').then_some(address)
}

impl DaemonService {
    pub(in crate::core::daemon) fn display_address(&self, hub: &str, row: &Value) -> String {
        let peers = self
            .slots
            .get(hub)
            .map(|s| address_peers(&self.state, s))
            .unwrap_or_default();
        crate::core::identity::display_address_for(
            hub,
            &self.config.default_hub,
            row,
            &peers,
            self.slots
                .get(hub)
                .map_or(&Value::Null, |slot| &slot.identity),
        )
    }

    pub(in crate::core::daemon) fn address_book(&self) -> HashMap<&str, Vec<Value>> {
        self.slots
            .iter()
            .map(|(name, slot)| (name.as_str(), address_peers(&self.state, slot)))
            .collect()
    }

    pub(super) fn sample_addresses(
        &self,
        samples: &HashMap<&str, HubSample>,
    ) -> HashMap<&str, Vec<Value>> {
        self.slots
            .iter()
            .map(|(name, slot)| {
                (
                    name.as_str(),
                    include_local_peers(
                        &self.state,
                        slot,
                        samples[name.as_str()].directory.clone(),
                    ),
                )
            })
            .collect()
    }
}
