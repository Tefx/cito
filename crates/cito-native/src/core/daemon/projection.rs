use super::{
    host_hub::{advertised_hub_host, lan_advertised_host, tailscale_advertised_host},
    host_server::host_hub_auth_mode,
    DaemonService, HubAccess,
};
use crate::core::primitives::LOCAL_HUB_URL;
use crate::core::primitives::{scoped_id, split_scoped_id};
use crate::core::{
    auth::principal_ids_equal,
    config::ordered_hub_names,
    hub::{configured_auth_mode, HubServer},
    identity::{
        canonical_node_id, hash, host_name_status, hub_name_from_url, is_live_peer, iso,
        match_human_handle, same_node_id, string, ReferenceClass,
    },
    lease::{attachment_availability, attachments, evaluate_node_lease, registration_now},
    mcp_protocol::{DirectoryMembership, HubConstraintError},
    plugins::PluginDescriptor,
    session_activity::AvailableInventory,
    state::LocalState,
    transport::{HubCapabilities, HubClient},
};
use crate::plugins::now_ms;
use crate::setup::inspect_profile_login_item;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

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
fn plugin_icon_path(plugin: &PluginDescriptor) -> Option<String> {
    let path = std::path::absolute(plugin.plugin_dir.join("icon.png")).ok()?;
    if !path.is_file() {
        return None;
    }
    std::fs::File::open(&path).ok()?;
    path.into_os_string().into_string().ok()
}

fn project_fields(row: &Value, fields: &[&str]) -> Value {
    Value::Object(
        fields
            .iter()
            .filter_map(|key| row.get(*key).map(|value| ((*key).into(), value.clone())))
            .collect(),
    )
}

// Presentation must cover local registrations before the asynchronous directory
// cache catches up. Cached Hub rows retain their lease and attachment metadata.
pub(super) fn address_peers(state: &LocalState, slot: &HubClient) -> Vec<Value> {
    include_local_peers(state, slot, slot.cached_directory())
}
pub(super) fn include_local_peers(
    state: &LocalState,
    slot: &HubClient,
    mut peers: Vec<Value>,
) -> Vec<Value> {
    let now = now_ms();
    if let Ok(rows) = state.db.query(
        "SELECT * FROM local_listeners WHERE hub=? AND status='ACTIVE'",
        &[json!(slot.name)],
    ) {
        for mut row in rows {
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

pub(super) fn directory_identity(row: &Value) -> (String, String) {
    (string(row, "hub").into(), string(row, "listener_id").into())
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

fn same_hub_sender<'a>(hub: &str, source: &'a str) -> Option<&'a str> {
    match ReferenceClass::Listener.split_qualified(source) {
        Some((name, raw)) => (name == hub).then_some(raw),
        None => Some(source),
    }
}

/// Return the exact sender Node on the receiving Hub, never a display alias or handle.
pub(super) fn sender_route(hub: &str, source: Option<&str>) -> Option<String> {
    canonical_node_id(same_hub_sender(hub, source?)?).ok()
}

pub(super) fn sender_display_address(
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

fn unconfigured_harnesses<'a>(apps: impl IntoIterator<Item = &'a Value>) -> HashSet<&'a str> {
    apps.into_iter()
        .filter(|app| app["configured"] == false && app["status"] != "error")
        .filter_map(|app| app["id"].as_str())
        .collect()
}

pub(super) struct HubSample {
    pub(super) directory: Vec<Value>,
    capabilities: HubCapabilities,
    human_current: bool,
    inbox_override: Option<bool>,
    inventory: InventorySample,
    management: crate::core::transport::ManagementObservation,
}

#[derive(Clone, Default)]
struct InventorySample {
    value: Arc<Value>,
    status: InventoryStatus,
}

pub(super) fn own_inbox(slot: &HubClient, row: &Value) -> bool {
    row["harness"] == "human"
        && crate::core::auth::principal_matches(string(row, "principal_id"), &slot.identity)
}

impl InventorySample {
    fn cached(
        cached: &super::channels::CachedChannelInventory,
        slot: &HubClient,
        now: Instant,
    ) -> Self {
        Self {
            value: cached.value.clone(),
            status: InventoryStatus::observe(
                &cached.value,
                cached.validity_at(slot, now) == super::channels::InventoryValidity::Current,
                cached.failed_test_refresh.clone(),
            ),
        }
    }
}

// Projected pages explicitly carry both report fields (even when null).
// Raw pages still carry the original registration fields instead.
fn directory_device_report(route: &Value, human: bool) -> (Option<&str>, Option<&str>) {
    let name = |key| route[key].as_str().filter(|name| !name.is_empty());
    if route.get("reported_host_name").is_some()
        || route.get("reported_display_host_name").is_some()
    {
        return (
            name("reported_display_host_name"),
            name("reported_host_name"),
        );
    }
    let host = name("host_name");
    let display = name("display_host_name").or_else(|| {
        let host = host.filter(|_| human)?;
        let modern = crate::core::lease::raw_machine_name(&route["os_host_name"]).is_some();
        Some(if modern {
            host
        } else {
            crate::core::primitives::clean_host_display(host)
        })
    });
    (display, host)
}

impl HubSample {
    fn device_names(&self, host: &str) -> Option<&Value> {
        self.capabilities
            .auth_valid()
            .then(|| self.management.device_names.get(host))
            .flatten()
    }

    fn device_host_name<'a>(&'a self, host: &str, is_local: bool, fallback: &'a str) -> &'a str {
        self.device_names(host)
            .and_then(|names| {
                names[if is_local {
                    "custom_host_name"
                } else {
                    "host_name"
                }]
                .as_str()
            })
            .filter(|name| !name.is_empty())
            .unwrap_or(fallback)
    }

    fn project_name_fields(&self, host: &str, row: &mut Value) {
        let names = self.device_names(host);
        for key in [
            "custom_host_name",
            "reported_host_name",
            "reported_display_host_name",
        ] {
            row[key] = names.map_or(Value::Null, |names| names[key].clone());
        }
        row["supports_device_rename"] = json!(names.is_some());
    }

    fn device_control(&self, host: &str, agent: bool, host_name: &str) -> Option<Value> {
        if !self.capabilities.auth_valid() {
            return None;
        }
        let mut status = self.management.devices.get(host)?.clone();
        if let Some(fields) = status.as_object_mut().filter(|_| agent) {
            // Keep the complete stop preview on the device, not on each session.
            fields.remove("affected_enrollments");
        }
        status["host_name"] = json!(host_name);
        self.project_name_fields(host, &mut status);
        Some(status)
    }

    fn observed(slot: &HubClient, inventory: InventorySample, now: Instant) -> Self {
        let (sequence, directory) = slot.directory_observation();
        let mut sample = Self::capture_at(slot, directory, now);
        sample.inventory = inventory;
        if !sample.capabilities.auth_valid() {
            return sample;
        }
        let record = sample.directory.iter_mut().find(|row| own_inbox(slot, row));
        let prior = record
            .as_deref()
            .map(|row| row["human_paused"].as_bool().unwrap_or(false));
        sample.inbox_override = slot.inbox_override(sequence, prior);
        // A shared embedded Hub can be paused and resumed by another client
        // between Directory snapshots. Read only that Node, not every channel.
        if slot.local.is_some() && sample.inventory.status == InventoryStatus::Unfetched {
            if let Some(cached) = record.as_deref() {
                if let Ok(Some((live, _))) = slot.kv_get(string(cached, "listener_id")) {
                    sample.inbox_override = live["human_paused"].as_bool().filter(|paused| {
                        Some(*paused) != prior
                            || live["human_control_revision"] != cached["human_control_revision"]
                    });
                }
            }
        }
        if let (Some(paused), Some(record)) = (sample.inbox_override, record) {
            record["human_paused"] = json!(paused);
            record["human_control_revision"] = Value::Null;
            sample.human_current = false;
        }
        sample
    }

    pub(super) fn capture_directory(
        slot: &HubClient,
        directory: Vec<Value>,
        state: &LocalState,
        local_host_id: &str,
        local_host_name: &str,
    ) -> Result<Self, String> {
        let own = |row: &Value| {
            principal_ids_equal(
                string(row, "principal_id"),
                string(&slot.identity, "principal_id"),
            )
        };
        let device = |route: &Value| !matches!(string(route, "host_id"), "" | "hub");
        if !directory.iter().any(|row| {
            own(row)
                && (device(row)
                    || row["channels"]
                        .as_object()
                        .is_some_and(|routes| routes.values().any(device)))
        }) {
            return Ok(Self::capture(slot, directory));
        }
        // Raw singleton pages have no fallback marker. Read current naming
        // authority off the service lock, serialized with rename receipts and
        // background inventory. If unavailable, keep the names on the wire.
        let registration = state.registration_lock(&slot.name)?;
        let guard = registration
            .lock()
            .map_err(|_| "STATE_ERROR: Registration lock poisoned")?;
        // Isolate the naming read from the background cache: an older Hub can
        // return success from refresh_device_names without supplying inventory.
        let mut reader = slot.clone();
        reader.management = Arc::default();
        let fresh = reader.refresh_device_names().is_ok();
        if fresh && slot.auth_valid() && slot.check_current().is_ok() {
            let names = std::mem::take(
                &mut reader
                    .management
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .device_names,
            );
            let mut cache = slot.management.lock().unwrap_or_else(|e| e.into_inner());
            if cache.device_names != names {
                cache.device_names = names;
                cache.projection_revision = cache.projection_revision.wrapping_add(1);
            }
        }
        let mut sample = Self::capture(slot, directory);
        drop(guard);
        if !fresh || !sample.capabilities.auth_valid() {
            sample.management.device_names.clear();
            return Ok(sample);
        }
        for row in sample.directory.iter_mut().filter(|row| own(row)) {
            let human = row["harness"] == "human";
            let summary_host = string(row, "host_id").to_owned();
            let (display, host) = directory_device_report(row, human);
            let summary_report = (display.map(str::to_owned), host.map(str::to_owned));
            let overlay = |route: &mut Value, is_attachment| {
                let host = string(route, "host_id");
                let Some(names) = sample.management.device_names.get(host) else {
                    return;
                };
                let (reported_display, reported_host) = directory_device_report(route, human);
                let (inherited_display, inherited_host) = if !human && host == summary_host {
                    (summary_report.0.as_deref(), summary_report.1.as_deref())
                } else {
                    (None, None)
                };
                // A Hub override wins on any device. After a clear, use the
                // current local name here and the inventory label on remote devices.
                let is_local = host == local_host_id;
                let name = [
                    names["custom_host_name"].as_str(),
                    is_local.then_some(local_host_name),
                    names["host_name"].as_str(),
                    reported_display.or(inherited_display),
                    reported_host.or(inherited_host),
                ]
                .into_iter()
                .flatten()
                .find(|name| !name.is_empty())
                .unwrap_or(host);
                let name = json!(name);
                route["host_name"] = name.clone();
                if is_attachment {
                    route["display_name"] = name;
                }
            };
            overlay(row, false);
            if let Some(routes) = row.get_mut("channels").and_then(Value::as_object_mut) {
                for route in routes.values_mut() {
                    overlay(route, true);
                }
            }
        }
        Ok(sample)
    }

    pub(super) fn capture(slot: &HubClient, directory: Vec<Value>) -> Self {
        Self::capture_at(slot, directory, Instant::now())
    }

    fn capture_at(slot: &HubClient, directory: Vec<Value>, now: Instant) -> Self {
        let human_current = slot.human_observation_current(now);
        let capabilities = slot.capability_state();
        let mut management = slot
            .management
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        management.supported |= slot.local.is_some();
        Self {
            directory,
            inbox_override: None,
            inventory: InventorySample::default(),
            management,
            // Credential rejection between the reads must not leave a current
            // Human observation on a frame that reports invalid authorization.
            human_current: human_current && capabilities.auth_valid(),
            capabilities,
        }
    }
}

#[cfg(test)]
#[test]
fn embedded_inventory_is_only_sampled_for_channel_projections() -> Result<(), String> {
    let fixture = super::event_tests::Fixture::new()?;
    for include in [false, true, false] {
        let samples = fixture.service.hub_samples(include);
        let inventory = &samples["local"].inventory;
        assert_eq!(inventory.value["channels"].is_array(), include);
        assert_eq!(inventory.status == InventoryStatus::Current, include);
        assert_eq!(inventory.status == InventoryStatus::Unfetched, !include);
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn inventory_expiry_and_human_age_do_not_reorder_inbox_evidence() -> Result<(), String> {
    use std::{net::TcpListener, time::Duration};
    let mut f = super::event_tests::Fixture::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let slot = HubClient::new(
        "personal".into(),
        json!({"url":format!("http://{}",listener.local_addr().unwrap())}),
        "alice",
        None,
    );
    f.service.slots.insert(slot.name.clone(), slot.clone());
    let owner = f.service.channel_inventory(&slot);
    let directory = |revision| {
        (
            200,
            json!({"ok":true,"result":[{"listener_id":"human","principal_id":"none#alice","harness":"human","human_control_revision":revision,"human_paused":false}]}),
        )
    };
    let server = super::tests::serve_responses(
        listener,
        [
            directory(1),
            (
                200,
                json!({"ok":true,"result":{"channels":[{"id":"fixture","inbox_paused":true,"can_test":true,"enabled":true,"configured":true}]}}),
            ),
            directory(3),
        ],
    );
    slot.directory()?;
    let first = slot.directory_observation().0;
    owner.refresh(&slot, 0)?;
    assert_eq!(
        slot.inbox_override(first + 1, Some(false)),
        None,
        "Equal order cannot override"
    );
    let project = |seconds| {
        let now = Instant::now() + Duration::from_secs(seconds);
        let inventory = InventorySample::cached(&owner.cached.lock().unwrap(), &slot, now);
        let sample = HubSample::observed(&slot, inventory, now);
        let hub = f
            .service
            .hub_dto(&slot.name, &slot.config, Some((&slot, &sample)));
        let samples = HashMap::from([(slot.name.as_str(), sample)]);
        let (channels, status, _) = f
            .service
            .channel_settings_snapshot(&slot.name, &[], &samples);
        assert_eq!(status.wire(), "stale");
        assert_eq!(channels[0]["delivery_enabled"], false);
        assert_eq!(channels[0]["can_test"], false);
        assert_eq!(channels[0]["inbox_paused"], hub["human_paused"]);
        assert_eq!(hub["human_state_status"], "stale");
        hub
    };
    let expired = project(30);
    assert_eq!(expired["human_paused"], true);
    assert_eq!(expired["human_control_revision"], Value::Null);
    slot.directory()?;
    let aged = project(60);
    assert_eq!(aged["human_paused"], false);
    assert_eq!(aged["human_control_revision"], 3);
    server.join().unwrap()
}

impl HubAccess {
    pub(super) fn hub_projection_config(&self) -> (Vec<String>, Map<String, Value>, Value) {
        let raw = self.raw_config().unwrap_or_default();
        let (_, mut hubs, mut rest) =
            crate::core::config::try_normalize_existing_config(Some(&raw.to_string()))
                .unwrap_or_default();
        // Keep the live projection available if the file cannot be read or normalized.
        for (name, slot) in &self.slots {
            if !hubs.contains_key(name) {
                hubs.insert(name.clone(), slot.config.clone());
            }
        }
        let order = ordered_hub_names(&hubs, raw.get("hub_order"), &self.config.default_hub);
        (order, hubs, rest.remove("host_hub").unwrap_or_default())
    }

    pub(super) fn directory_enabled_hubs(&self) -> Vec<String> {
        self.directory_config().0
    }

    fn directory_config(&self) -> (Vec<String>, Value) {
        let (mut order, configured, host) = self.hub_projection_config();
        order.retain(|name| configured[name]["enabled"] != false);
        (order, host)
    }
}

#[derive(Clone, Default, PartialEq)]
pub(super) enum InventoryStatus {
    #[default]
    Unfetched,
    Stale,
    Current,
    Error {
        test_request: Option<String>,
    },
}

impl InventoryStatus {
    fn wire(&self) -> &'static str {
        match self {
            Self::Unfetched => "unfetched",
            Self::Stale => "stale",
            Self::Current => "current",
            Self::Error { .. } => "error",
        }
    }

    fn observe(inventory: &Value, current: bool, test_request: Option<String>) -> Self {
        if inventory["status"] == "error" {
            Self::Error { test_request }
        } else if !inventory["channels"].is_array() {
            Self::Unfetched
        } else if current {
            Self::Current
        } else {
            Self::Stale
        }
    }
}

impl DaemonService {
    pub fn settings(&self) -> Value {
        self.settings_for_hub(self.selected_settings_hub())
    }
    fn selected_settings_hub(&self) -> &str {
        self.active_settings_hub
            .as_deref()
            .filter(|h| self.hub_control(h).is_some())
            .unwrap_or(&self.config.default_hub)
    }

    fn mcp_health(&self, name: &str) -> Option<&super::HubMcpHealth> {
        self.hubs.get(name)?.mcp_health.as_ref()?.health.as_ref()
    }

    fn hub_dto(&self, name: &str, config: &Value, live: Option<(&HubClient, &HubSample)>) -> Value {
        let enabled = config["enabled"].as_bool().unwrap_or(true);
        let live = live.filter(|_| enabled);
        let saved_url = &config["url"];
        let mut offline_profile;
        let config = match live {
            Some((slot, _)) => &slot.config,
            None => {
                offline_profile = config.clone();
                if crate::plugins::apply_hub_url_override(
                    name,
                    &self.config.default_hub,
                    &mut offline_profile,
                )
                .is_ok()
                {
                    &offline_profile
                } else {
                    config
                }
            }
        };
        let status = if enabled {
            live.map_or("disconnected", |(_, sample)| sample.capabilities.status())
        } else {
            "disabled"
        };
        let builtin = config["url"] == LOCAL_HUB_URL;
        let trust = self.hub_trust(name, config);
        let auth_mode = configured_auth_mode(config);
        let oidc = auth_mode == Some("oidc");
        let mut hub = json!({"name":name,"authority_epoch":self.hub_authority_epoch(name),"url":config["url"],"endpoint":crate::core::primitives::canonical_hub_endpoint(string(config, "url")).ok(),"trust":trust,"auth_mode":auth_mode,"enabled":enabled,
            "redirect_port":config["redirectPort"],"issuer":config["issuer"],"client_id":config["clientId"],
            "auto_listen":config["autoListen"].as_bool().unwrap_or(false),"status":status,"connected":enabled && status == "connected",
            "is_default":name==self.config.default_hub,"is_builtin":builtin,"supports_workspace_scope":oidc,
            "can_login":enabled && oidc && status != "connected",
            "error":live.filter(|(_,sample)| sample.capabilities.role_denied()).map(|_|crate::core::http_boundary::OIDC_ROLE_DENIAL).or_else(|| self.hub_error(name).filter(|_| enabled).map(|(error,_)|error))});
        hub["saved_url"] = saved_url.clone();
        hub["default_session_scope"] = json!(crate::core::config::default_session_scope(config));
        hub["supports_scoped_reply_grant"] =
            json!(live.is_some_and(|(_, sample)| sample.capabilities.supports_scoped_reply_grant));
        hub["profile_generation"] = json!(self.profile_generation(name));
        if !builtin {
            // Legacy token-mode profiles may have an empty or missing credential.
            hub["has_saved_token"] = json!(config["token"]
                .as_str()
                .is_some_and(crate::core::config::valid_hub_token));
            let mcp = live.and_then(|_| self.mcp_health(name));
            hub["mcp_enabled"] = json!(mcp.map(|health| health.enabled));
            hub["mcp_url"] = json!(mcp.and_then(|health| health.url.as_deref()));
        }
        let projection = if let Some((slot, sample)) = live {
            hub["established"] = json!(Self::established(slot));
            hub["action_authority"] = self.hub_authority(slot);
            hub["this_mac_human"] = self.this_mac_human(slot);
            let managed = &sample.management;
            hub["can_manage_trust"] = json!(
                managed.supported && status == "connected" && sample.capabilities.auth_valid()
            );
            if let Some(device) = managed.devices.get(&self.host_id) {
                hub["supports_remote_management"] = device["supports_remote_management"].clone();
            }
            hub["user"] = slot.identity["owner_user"].clone();
            hub["principal_id"] = slot.identity["principal_id"].clone();
            hub["sub"] = slot.identity["sub"].clone();
            if sample.capabilities.auth_valid() {
                let summary = match &slot.local {
                    Some(engine) => engine.management_summary(&slot.identity).ok(),
                    None => managed.summary.clone(),
                };
                if let Some(summary) = summary {
                    for key in ["management_policy", "trusted_manager", "active_grant_count"] {
                        hub[key] = summary[key].clone();
                    }
                }
                let account = if let Some(engine) = &slot.local {
                    engine
                        .rpc("account_info", &json!({}), Some(&slot.identity))
                        .ok()
                } else {
                    (sample.inventory.status == InventoryStatus::Current)
                        .then(|| sample.inventory.value["account"].clone())
                };
                let account = account
                    .as_ref()
                    .filter(|account| account["principal_id"].is_string())
                    .unwrap_or(&slot.identity);
                for key in ["principal_id", "sub", "can_configure_hub"] {
                    hub[key] = account[key].clone();
                }
            }
            hub["capabilities"] = sample.capabilities.into_json();
            let record = sample.directory.iter().find(|row| own_inbox(slot, row));
            hub["attachments"] = json!(record
                .map(|row| crate::core::lease::attachments(row, &self.host_id, now_ms()))
                .unwrap_or_default());
            let mut human =
                self.project_human(record, sample.human_current, status == "connected" && oidc);
            if record.is_none() {
                human["human_paused"] = json!(sample.inbox_override);
            }
            human
        } else {
            hub["established"] = json!(false);
            hub["user"] = json!(self.config.effective_user(name).ok());
            hub["attachments"] = json!([]);
            if !enabled {
                hub["capabilities"] = json!({"status":"disabled","auth_valid":false,"auth_reason":null,"role_denied":false,"rpc_status":"disconnected","sse_live":false,"observation_current":false});
            }
            self.project_human(None, false, false)
        };
        hub["auth_reason"] = hub["capabilities"]["auth_reason"].clone();
        if let (Some(out), Value::Object(fields)) = (hub.as_object_mut(), projection) {
            out.extend(fields);
        }
        hub
    }

    /// This Mac's attachment is a local durable binding, not a count of
    /// devices on the shared Inbox. Echo `binding` and `action_authority` in
    /// `set_human_device` as `expected_binding` and `expected_authority`.
    fn this_mac_human(&self, slot: &HubClient) -> Value {
        let Ok(row) = crate::core::registration::local_node(&self.state, slot, "human", "default")
        else {
            return json!({"state":"unknown","can_attach":false,"can_detach":false});
        };
        let attached = row.as_ref().is_some_and(|row| row["status"] == "ACTIVE");
        let cleanup = row
            .as_ref()
            .filter(|row| row["status"] == "UNLISTENED")
            .map_or(Ok(false), |row| {
                self.state
                    .db
                    .read(|db| {
                        crate::core::state::DetachTarget::pending_on(
                            db,
                            &slot.name,
                            string(row, "listener_id"),
                        )
                    })
                    .map(|pending| pending.is_some())
            })
            .ok();
        json!({"state":if attached {"attached"} else {"detached"},
            "binding":crate::core::registration::binding_stamp(row.as_ref()),
            "can_attach":!attached && slot.capability_state().status() == "connected",
            "can_detach":attached,"cleanup_pending":cleanup})
    }

    fn enabled_hubs(
        &self,
        order: &[String],
        configured: &Map<String, Value>,
        samples: &HashMap<&str, HubSample>,
    ) -> Vec<Value> {
        order
            .iter()
            .filter_map(|name| {
                let slot = self.slots.get(name)?;
                Some(self.hub_dto(
                    name,
                    &configured[name],
                    Some((slot, &samples[name.as_str()])),
                ))
            })
            .collect()
    }

    fn hub_sample(&self, slot: &HubClient, include_channels: bool) -> HubSample {
        let inventory = if slot.local.is_some() && !include_channels {
            InventorySample::default()
        } else {
            self.settings_channel_inventory(&slot.name)
        };
        HubSample::observed(slot, inventory, Instant::now())
    }

    pub(super) fn hub_samples(&self, include_channels: bool) -> HashMap<&str, HubSample> {
        self.slots
            .iter()
            .map(|(h, s)| (h.as_str(), self.hub_sample(s, include_channels)))
            .collect()
    }

    pub(super) fn ui_settings(&self) -> Value {
        let include_channels = self.active_settings_hub.is_some();
        self.settings_snapshot(
            self.selected_settings_hub(),
            &self.hub_samples(include_channels),
            include_channels,
        )
        .0
    }

    pub(super) fn settings_for_hub(&self, channel_hub: &str) -> Value {
        self.settings_snapshot(channel_hub, &self.hub_samples(true), true)
            .0
    }

    fn project_profile_settings(&self, fields: &mut Value, raw: &Value) {
        fields["update"] = self.updates.projection();
        fields["global_shortcut"] = raw
            .get("global_shortcut")
            .cloned()
            .unwrap_or_else(|| json!("default"));
    }

    fn project_host_name(&self, raw: &Value) -> Value {
        host_name_status(raw["host_name"].as_str(), Some(&self.host_name.current()))
    }

    fn app_settings_snapshot(&self) -> Vec<Value> {
        let reload: HashSet<String> = self
            .session_activity
            .iter()
            .flat_map(|a| a.candidates())
            .filter(|r| r["needs_reload"] == true)
            .map(|r| string(&r, "harness").to_owned())
            .collect();
        self.plugins
            .agent_plugins()
            .into_iter()
            .map(|p| {
                let (installed, configured, paths, status, detail) = match self.inspect_setup(p) {
                    None => (false, None, &[][..], "checking", "Checking setup…"),
                    Some(Err(error)) => (false, None, &[][..], "error", error.as_str()),
                    Some(Ok((installed, configured_in_host, paths))) => {
                        let repair = *configured_in_host
                            && (!self.config.state_dir.join("bin/cito-mcp").is_file()
                                || !crate::core::setup::is_staged_plugin_intact(&self.config.state_dir, p));
                        let (status, detail) = if repair {
                            ("repair_needed", "Staged Cito files missing — click Repair to restore")
                        } else if *configured_in_host {
                            ("ready", if reload.contains(&p.id) { p.reload_hint.as_deref().or(p.post_setup_hint.as_deref()).unwrap_or("Restart the app to finish setup") } else { "Connected" })
                        } else if *installed {
                            ("not_configured", "Click Set Up to connect")
                        } else {
                            ("not_configured", "Not detected; Set Up to pre-configure")
                        };
                        (*installed, Some(*configured_in_host && !repair), paths.as_slice(), status, detail)
                    }
                };
                json!({"id":p.id,"display_name":p.display_name,"tier":p.tier,"surfaces":p.surfaces,
                    "installed":installed,"configured":configured,"paths":paths,"status":status,"detail":detail,"needs_reload":reload.contains(&p.id)})
            })
            .collect()
    }

    fn settings_channel_inventory(&self, hub: &str) -> InventorySample {
        let inventory = match self.slots.get(hub) {
            Some(slot) if slot.local.is_some() => slot
                .observe_channels()
                .unwrap_or_else(|e| json!({"status":"error","detail":e})),
            Some(slot) => {
                return self
                    .hubs
                    .get(hub)
                    .and_then(|runtime| runtime.channel_inventory.as_ref())
                    .filter(|entry| entry.authority == slot.authority_id)
                    .and_then(|entry| {
                        let cached = entry.cached.lock().ok()?;
                        Some(InventorySample::cached(&cached, slot, Instant::now()))
                    })
                    .unwrap_or_default()
            }
            None if hub == "local" => self.builtin_channel_inventory(),
            None => Value::Null,
        };
        let status = InventoryStatus::observe(&inventory, true, None);
        InventorySample {
            value: Arc::new(inventory),
            status,
        }
    }

    fn builtin_channel_inventory(&self) -> Value {
        let user = self
            .config
            .effective_user("local")
            .unwrap_or_else(|_| "local".into());
        self.local
            .rpc(
                "human_channels_list",
                &json!({}),
                Some(&crate::core::identity::principal(&user)),
            )
            .unwrap_or_else(|e| json!({"status":"error","detail":e}))
    }

    fn channel_settings_snapshot(
        &self,
        hub: &str,
        order: &[String],
        samples: &HashMap<&str, HubSample>,
    ) -> (Vec<Value>, InventoryStatus, Option<String>) {
        let sample = samples.get(hub);
        let InventorySample {
            value: inventory,
            mut status,
        } = sample
            .map(|sample| sample.inventory.clone())
            .unwrap_or_else(|| self.settings_channel_inventory(hub));
        let authorized = sample.is_some_and(|sample| sample.capabilities.auth_valid());
        if sample.is_some() && !authorized {
            status = if inventory["channels"].is_array() {
                InventoryStatus::Stale
            } else {
                InventoryStatus::Unfetched
            };
        }
        let paused = sample.filter(|_| authorized).and_then(|s| {
            let slot = self.slots.get(hub)?;
            s.inbox_override
                .or_else(|| {
                    s.directory
                        .iter()
                        .find(|row| own_inbox(slot, row))
                        .map(|row| row["human_paused"].as_bool().unwrap_or(false))
                })
                .or_else(|| {
                    (s.human_current && s.capabilities.status() == "connected").then_some(false)
                })
        });
        let mut channels = inventory["channels"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let authority = self
            .slots
            .get(hub)
            .filter(|_| {
                matches!(status, InventoryStatus::Current | InventoryStatus::Stale) && authorized
            })
            .map(|slot| self.hub_authority(slot));
        for channel in &mut channels {
            channel["channel_authority"] = json!(authority);
            // Only the Hub owns the destination generation, including redacted fields.
            if status != InventoryStatus::Current {
                channel["channel_binding_revision"] = Value::Null;
                channel["service_config_generation"] = Value::Null;
            }
            // Suggestions and file paths belong to this daemon, not the target Hub.
            let icon_path = self
                .plugins
                .find_by_id(string(channel, "id"))
                .filter(|plugin| plugin.kind == "human-channel")
                .and_then(plugin_icon_path);
            if let Some(fields) = channel.as_object_mut() {
                fields.remove("reusable_binding");
                fields.insert("icon_path".into(), json!(icon_path));
            }
            if let Some(inbox_paused) = paused {
                super::channels::overlay_inbox_state(channel, inbox_paused);
            } else if status != InventoryStatus::Current {
                channel["inbox_paused"] = Value::Null;
            }
            if status != InventoryStatus::Current || !authorized {
                // Retain the row for layout, not its former grants or delivery claim.
                for key in [
                    "delivery_enabled",
                    "can_configure_hub",
                    "can_clear_hub",
                    "can_edit_personal",
                    "can_pair",
                    "can_test",
                    "can_unpair",
                ] {
                    channel[key] = json!(false);
                }
            }
        }
        if !authorized || status != InventoryStatus::Current {
            // Retained rows describe the last successful read, not the current service.
            let error = (authorized && matches!(status, InventoryStatus::Error { .. }))
                .then(|| string(&inventory, "detail").to_owned());
            return (channels, status, error);
        }
        let mut targets = channels
            .iter_mut()
            .filter(|channel| {
                channel["hub_ready"] == true
                    && channel["configured"] != true
                    && !string(channel, "service_identity").is_empty()
                    && !string(channel, "id").is_empty()
            })
            .peekable();
        if targets.peek().is_some() {
            let sources: Vec<_> = order
                .iter()
                .filter(|name| {
                    name.as_str() != hub
                        && samples
                            .get(name.as_str())
                            .is_some_and(|sample| sample.capabilities.status() == "connected")
                })
                .filter_map(|name| {
                    let inventory = &samples[name.as_str()].inventory;
                    (inventory.status == InventoryStatus::Current)
                        .then_some((name, &inventory.value))
                })
                .collect();
            for channel in targets {
                let suggestion = sources.iter().find_map(|(name, inventory)| {
                    let mut binding = super::channels::reusable_binding(channel, inventory)?;
                    binding["source_hub"] = json!(name);
                    // Echo as expected_reuse_source on Link; ordinary manual saves omit it.
                    binding["source_authority"] = self.hub_authority(self.slots.get(*name)?);
                    Some(binding)
                });
                if let Some(binding) = suggestion {
                    channel["reusable_binding"] = binding;
                }
            }
        }
        (channels, status, None)
    }

    fn effective_sharing<'a>(&'a self, saved: &'a Value) -> (&'a Value, bool, u64) {
        match self
            .host_server
            .as_ref()
            .filter(|server| server.is_running())
        {
            Some(server) => (
                self.applied_host_config.as_ref().unwrap_or(saved),
                true,
                u64::from(server.port()),
            ),
            None => (saved, false, saved["port"].as_u64().unwrap_or(4291)),
        }
    }

    fn settings_snapshot(
        &self,
        hub: &str,
        samples: &HashMap<&str, HubSample>,
        include_channels: bool,
    ) -> (Value, Vec<String>) {
        let apps = self.app_settings_snapshot();
        let (order, configured, host) = self.hub_projection_config();
        let hubs: Vec<_> = order
            .iter()
            .map(|name| {
                let config = &configured[name];
                self.hub_dto(
                    name,
                    config,
                    self.slots
                        .get(name)
                        .map(|slot| (slot, &samples[name.as_str()])),
                )
            })
            .collect();
        let projected_channels =
            include_channels.then(|| self.channel_settings_snapshot(hub, &order, samples));
        let channel_inventory_error = projected_channels
            .as_ref()
            .and_then(|(_, _, error)| error.as_deref());
        let (host, running, port) = self.effective_sharing(&host);
        let token = string(host, "token");
        let endpoint = |host: &str| {
            let authority = if host.contains(':') {
                format!("[{host}]")
            } else {
                host.to_owned()
            };
            format!("http://{authority}:{port}")
        };
        let endpoint_url = endpoint(&advertised_hub_host(string(host, "bind")));
        let invite = |url: &str| {
            let name = hub_name_from_url(url);
            let mut command = format!("cito setup --hub {name} --url {url}");
            if host_hub_auth_mode(host) == "token" && !token.is_empty() {
                if token.starts_with("--")
                    || !token
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-/=".contains(&b))
                {
                    return json!({"name":name,"url":url,"auth_mode":"token","token":token,"set_default":true}).to_string();
                }
                command.push_str(&format!(" --auth token --token {token}"));
            }
            command.push_str(" --default");
            command
        };
        let invite_command = invite(&endpoint_url);
        // Explicit binds only accept traffic on that interface. A Tailscale
        // alternative is valid only when the listener accepts all interfaces.
        let tailscale_url = if super::host_hub::unspecified_bind(string(host, "bind")) {
            tailscale_advertised_host().map(|host| endpoint(&host))
        } else {
            None
        };
        let lan_url = endpoint(&lan_advertised_host(string(host, "bind")));
        let tailscale_invite_command = tailscale_url.as_deref().map(invite);
        let lan_invite_command = invite(&lan_url);
        let mcp = |base: &str| {
            (host["enabled"] == true && running)
                .then(|| crate::core::primitives::hub_endpoint_url(base, "/mcp").ok())
                .flatten()
                .map(String::from)
        };
        let mut settings = json!({"apps":apps,"settings_hub":hub,"channel_inventory_error":channel_inventory_error,"hubs":hubs,"host_hub":{"enabled":host["enabled"].as_bool().unwrap_or(false),"running":running,"port":port,"endpoint_url":endpoint_url,"mcp_url":mcp(&endpoint_url),"tailscale_mcp_url":tailscale_url.as_deref().and_then(mcp),"lan_mcp_url":mcp(&lan_url),"tailscale_url":tailscale_url,"tailscale_invite_command":tailscale_invite_command,"lan_url":lan_url,"lan_invite_command":lan_invite_command,"token":token,"invite_command":invite_command,"auth_mode":host_hub_auth_mode(host),"trust":host["trust"].as_str().unwrap_or("untrusted"),"error":self.host_hub_error.as_ref().map(super::HostHubError::message)},"launch_at_login":inspect_profile_login_item(&self.config.state_dir, &self.config.config_path, &self.config.home_dir)});
        settings["host_hub"]["action_error"] = json!(self
            .host_hub_error
            .as_ref()
            .and_then(|error| error.action_diagnostic(running)));
        if let Some((channels, status, _)) = projected_channels {
            settings["channels"] = json!(channels);
            settings["channel_inventory_status"] = json!(status.wire());
            if let InventoryStatus::Error {
                test_request: Some(request),
            } = status
            {
                settings["channel_inventory_test_request_id"] = json!(request);
            }
        }
        let raw = self.raw_config().unwrap_or_default();
        self.project_profile_settings(&mut settings, &raw);
        settings["host_name"] = self.project_host_name(&raw);
        (settings, order)
    }

    pub(super) fn display_address(&self, hub: &str, row: &Value) -> String {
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

    pub(super) fn address_book(&self) -> HashMap<&str, Vec<Value>> {
        self.slots
            .iter()
            .map(|(name, slot)| (name.as_str(), address_peers(&self.state, slot)))
            .collect()
    }

    #[cfg(test)]
    pub(super) fn activity_dto(
        &self,
        rows: Vec<Value>,
        addresses: &HashMap<&str, Vec<Value>>,
    ) -> Vec<Value> {
        self.activity_dto_from(rows, addresses, &self.hub_samples(false))
    }

    fn activity_dto_from(
        &self,
        rows: Vec<Value>,
        addresses: &HashMap<&str, Vec<Value>>,
        samples: &HashMap<&str, HubSample>,
    ) -> Vec<Value> {
        let now = now_ms();
        let mut human_nodes = HashMap::new();
        rows.into_iter()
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

    pub(super) fn live_receivers(&self) -> Result<Vec<Value>, String> {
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

    pub fn snapshot(&self) -> Result<Value, String> {
        let mut frame = self.snapshot_from(&self.hub_samples(true), true)?;
        // Legacy get_snapshot clients read per-candidate commands. Live UI frames
        // and discovery caches carry only the harness-level authority.
        for row in frame["available"].as_array_mut().into_iter().flatten() {
            if row["needs_reload"] == true {
                if let Some(command) = self
                    .plugins
                    .find_by_id(string(row, "harness"))
                    .and_then(|p| p.reload_command.as_ref())
                {
                    row["reload_command"] = json!(command);
                }
            }
        }
        Ok(frame)
    }

    pub(super) fn project_activity_from(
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
            &self.activity_filter,
            &self.activity_hub,
            &self.activity_query,
            continuation,
        )?;
        let next = offset.saturating_add(page.rows.len() as u64);
        frame["activity_supports_sent"] = json!(true);
        frame["activity_offset"] = json!(offset);
        frame["activity_next_offset"] = json!((next < page.total).then_some(next));
        let (total, unread) = if continuation.is_none()
            && self.activity_filter == "all"
            && self.activity_hub.is_empty()
            && self.activity_query.trim().is_empty()
        {
            (page.total, page.unread)
        } else {
            self.state.scoped_activity_counts(&self.activity_hub)?
        };
        frame["activity"] = json!(self.activity_dto_from(page.rows, addresses, samples));
        frame["activity_total"] = json!(page.total);
        frame["activity_unread_count"] = json!(page.unread);
        frame["activity_has_any"] = json!(total > 0);
        frame["activity_hub"] = json!(self.activity_hub);
        frame["activity_filter"] = json!(self.activity_filter);
        frame["activity_query"] = json!(self.activity_query);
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

    pub(super) fn snapshot_from(
        &self,
        samples: &HashMap<&str, HubSample>,
        include_channels: bool,
    ) -> Result<Value, String> {
        let (settings, order) =
            self.settings_snapshot(self.selected_settings_hub(), samples, include_channels);
        let addresses = self.sample_addresses(samples);
        let sessions = self.local_sessions(samples, &addresses)?;
        let (inventory, discovery) =
            self.discovery_rows(&sessions, settings["apps"].as_array().into_iter().flatten())?;
        let online = self.directory_online_count(&order, samples);
        let fleet = self.fleet(
            &order,
            samples,
            &sessions,
            &addresses,
            string(&settings["host_name"], "effective"),
        )?;
        let harnesses:Vec<Value>=self.plugins.agent_plugins().into_iter().enumerate().map(|(order,p)|json!({"kind":"agent","id":p.id,"display_name":p.display_name,"sf_symbol":p.sf_symbol,"icon_path":plugin_icon_path(p),"tint":p.tint,"tier":p.tier,"surfaces":p.surfaces,"order":order,"pid_bound":p.pid_bound,"reload_command":p.reload_command,"idle_timeout_ms":p.auto_listen.idle_timeout_ms})).collect();
        let enabled_hubs: Vec<_> = settings["hubs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|hub| self.slots.contains_key(string(hub, "name")))
            .cloned()
            .map(|mut hub| {
                project_fleet_counts(&mut hub, &fleet);
                let counts = inventory.counts(string(&hub, "name"));
                hub["available_count"] = json!(counts.available);
                hub["needs_reload_count"] = json!(counts.needs_reload);
                hub
            })
            .collect();
        let mut frame = json!({"op":"state","status":if sessions.is_empty(){"idle"}else{"active"},"hubs":enabled_hubs,"hub":self.config.default_hub,"listeners":sessions,"available":inventory.rows,"discovery":discovery,"directory_online_count":online,"harnesses":harnesses,"settings":settings});
        frame["composer_reconcile_only"] = json!(true);
        frame["update"] = settings["update"].clone();
        frame["global_shortcut"] = settings["global_shortcut"].clone();
        frame["devices"] = json!(self.project_devices(
            &order,
            samples,
            &fleet,
            string(&settings["host_name"], "effective")
        ));
        frame["fleet"] = json!(fleet);
        frame["directory_revision"] = self.directory_invalidation(&order)?;
        self.project_approvals(&mut frame, &order, samples);
        self.project_activity_from(&mut frame, &addresses, samples, None)?;
        frame["has_sent_signal"] = json!(self.has_sent_signal()?);
        Ok(frame)
    }

    fn local_sessions(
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

    pub(super) fn directory_local_candidates(
        &self,
        hubs: &[String],
        samples: &HashMap<&str, HubSample>,
        query: &str,
        harness: Option<&str>,
    ) -> Result<(Vec<Value>, usize, Option<&'static str>), String> {
        if harness == Some("human") {
            return Ok((Vec::new(), 0, Some("not_applicable")));
        }
        if hubs.is_empty() {
            return Ok((Vec::new(), 0, Some("no_eligible_hub")));
        }
        let Some(activity) = &self.session_activity else {
            return Ok((Vec::new(), 0, Some("discovery_unavailable")));
        };
        let enabled = self.directory_enabled_hubs();
        let folded = query.to_lowercase();
        let tokens = crate::core::mcp_protocol::directory_tokens(query, &folded, |name| {
            crate::core::mcp_protocol::enabled_hub(&enabled, name).is_some()
        });
        let apps = self.app_settings_snapshot();
        let unconfigured = unconfigured_harnesses(&apps);
        let live = self.live_receivers()?;
        let host_name = self.host_name.current();
        let (rows, total) = self.state.db.read(|db| {
            let mut rows = Vec::new();
            let mut total = 0;
            for hub in hubs {
                let owner = self
                    .slots
                    .get(hub)
                    .map(|s| string(&s.identity, "owner_user"))
                    .unwrap_or(&self.config.user);
                let query = crate::core::session_activity::LocalDirectoryQuery {
                    tokens: &tokens,
                    hub,
                    hub_ready: samples.get(hub.as_str()).is_some_and(|s| {
                        s.capabilities.auth_valid() && s.capabilities.status() == "connected"
                    }),
                    unconfigured_harnesses: unconfigured.clone(),
                    harness,
                    host_id: &self.host_id,
                    host_name: samples
                        .get(hub.as_str())
                        .map_or(host_name.as_str(), |sample| {
                            sample.device_host_name(&self.host_id, true, &host_name)
                        }),
                    owner_user: owner,
                };
                let (candidates, count) =
                    activity.query_local_directory(&query, &live, |harness, session| {
                        LocalState::custom_title_on(db, harness, session)
                    })?;
                total += count;
                rows.extend(
                    candidates
                        .into_iter()
                        .map(super::companion_projection::NodeLabels::directory_candidate),
                );
            }
            Ok((rows, total))
        })?;
        let reason =
            (total == 0).then(|| {
                let selected = |id: &str| harness.is_none_or(|harness| harness == id);
                let statuses = activity.discovery_status();
                if apps
                    .iter()
                    .any(|app| selected(string(app, "id")) && app["status"] == "checking")
                {
                    "checking_setup"
                } else if statuses.iter().any(|status| {
                    selected(string(status, "harness")) && status["status"] == "scanning"
                }) {
                    "scanning"
                } else if statuses.iter().any(|status| {
                    selected(string(status, "harness")) && status["status"] == "error"
                }) || apps
                    .iter()
                    .any(|app| selected(string(app, "id")) && app["status"] == "error")
                {
                    "discovery_failed"
                } else if !apps
                    .iter()
                    .any(|app| selected(string(app, "id")) && app["configured"] == true)
                {
                    "not_configured"
                } else {
                    "no_matches"
                }
            });
        Ok((rows, total, reason))
    }

    fn discovery_rows<'a, 'b>(
        &self,
        sessions: &'a [Value],
        apps: impl IntoIterator<Item = &'b Value>,
    ) -> Result<(AvailableInventory<'a>, Vec<Value>), String> {
        let unconfigured_harnesses = unconfigured_harnesses(apps);
        let mut inventory = self
            .session_activity
            .as_ref()
            .map(|activity| {
                activity.available_inventory(sessions, self.slots.len(), &unconfigured_harnesses)
            })
            .unwrap_or_default();
        // Discovery is cached; a rename must be visible before the next tick.
        for row in &mut inventory.rows {
            if let Some(title) = self
                .state
                .custom_title(string(row, "harness"), string(row, "session_id"))?
            {
                row["title"] = json!(title);
                row["custom_title"] = json!(true);
            }
        }
        let discovery = self
            .session_activity
            .as_ref()
            .map(|a| {
                a.discovery_status()
                    .into_iter()
                    .filter(|r| !unconfigured_harnesses.contains(string(r, "harness")))
                    .collect()
            })
            .unwrap_or_default();
        Ok((inventory, discovery))
    }

    fn sample_addresses(&self, samples: &HashMap<&str, HubSample>) -> HashMap<&str, Vec<Value>> {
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

    fn fleet(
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
            let project_device = |entry, mut attachment: Value, mode: &str| {
                if attachment["is_local"] != true {
                    let name = sample.device_host_name(string(&attachment, "host_id"), false, "");
                    if !name.is_empty() {
                        attachment["host_name"] = json!(name);
                        attachment["display_name"] = json!(name);
                    }
                }
                let mut entry = Self::fleet_device_fields(entry, attachment, mode, local_name);
                self.project_session_controls(&mut entry, sample);
                entry
            };
            for row in &sample.directory {
                if !principal_ids_equal(
                    string(row, "principal_id"),
                    string(&slot.identity, "principal_id"),
                ) {
                    continue;
                }
                let node = string(row, "listener_id");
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
                            project_device(common.clone(), attachment, mode),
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
                    ),
                );
            }
            fleet.extend(devices.into_values());
        }
        Ok(fleet)
    }

    fn project_devices(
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

    fn directory_online_count(
        &self,
        order: &[String],
        samples: &HashMap<&str, HubSample>,
    ) -> usize {
        let mut online = HashSet::new();
        let now = now_ms();
        for hub in order {
            let Some(slot) = self.slots.get(hub) else {
                continue;
            };
            let sample = &samples[hub.as_str()];
            for row in &sample.directory {
                let own = crate::core::auth::principal_ids_equal(
                    string(row, "principal_id"),
                    string(&slot.identity, "principal_id"),
                );
                if row["scope"] == "self" && !own {
                    continue;
                }
                if evaluate_node_lease(row, now) == "ACTIVE" {
                    online.insert(string(row, "listener_id"));
                }
            }
        }
        online.len()
    }

    fn project_approvals(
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
            let authority = self.hub_authority(&self.slots[hub]);
            for mut row in sample.management.approvals.iter().cloned() {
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

fn agent_message_reachable(row: &Value, connected: bool) -> bool {
    connected
        && row["harness"] != "human"
        && row.get("node_availability").unwrap_or(&row["availability"]) == "ACTIVE"
}
fn directory_availability(row: &Value, now: u64) -> (&'static str, Vec<&'static str>) {
    let clock = registration_now(row, now);
    let devices = row["channels"]
        .as_object()
        .into_iter()
        .flat_map(|channels| channels.values())
        .map(|channel| attachment_availability(channel, clock))
        .collect();
    (evaluate_node_lease(row, clock), devices)
}

#[test]
fn sibling_lease_transitions_invalidate_even_when_the_node_stays_active() {
    let row = json!({"channels":{"a":{"state":"ACTIVE","updated_at_ms":1},"b":{"state":"ACTIVE","updated_at_ms":50000}}});
    let before = directory_availability(&row, 60000);
    let after = directory_availability(&row, 60001);
    assert_eq!(before.0, after.0);
    assert_eq!(before.1, ["ACTIVE", "ACTIVE"]);
    assert_eq!(after.1, ["DISCONNECTED_RETAINED", "ACTIVE"]);
}

pub(super) fn scope_generation(listener: &str, revision: u64) -> String {
    hash(&json!([listener, revision]).to_string())
}

fn project_fleet_counts(hub: &mut Value, fleet: &[Value]) {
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

fn device_attachment(
    row: &Value,
    host: &str,
    name: &str,
    availability: &str,
    is_local: bool,
) -> Value {
    json!({"channel_id":format!("{host}:{}", string(row, "harness")), "location":"device",
        "host_id":host, "host_name":name, "display_name":name, "availability":availability, "is_local":is_local})
}

impl super::HubAccess {
    pub(super) fn hub_trust(&self, hub: &str, config: &Value) -> &'static str {
        self.slots.get(hub).map_or_else(
            || {
                crate::core::config::HubTrust::from_config(
                    config.get("trust"),
                    config["url"] == LOCAL_HUB_URL,
                )
                .unwrap_or(crate::core::config::HubTrust::Untrusted)
                .as_str()
            },
            // The local daemon uses its in-process route. Share This Mac's
            // separate HTTP ingress policy is projected under host_hub.
            |slot| {
                crate::core::state::effective_trust(
                    string(&slot.config, "url"),
                    Some(0),
                    slot.route_trust(),
                )
                .as_str()
            },
        )
    }

    pub(super) fn peer_dto(
        &self,
        hub: &str,
        row: &Value,
        display: &str,
        sample: &HubSample,
    ) -> Value {
        let mut result = json!({"hub":hub,"listener_id":row["listener_id"],"public_id":row["public_id"],"scoped_id":self.scoped(hub,string(row,"public_id")),"display_address":display,"user":row["owner_user"],"host_id":string(row,"host_id"),"host_name":string(row,"host_name"),"harness":row["harness"],"session_id":row["session_id"],"listen_mode":row["listen_mode"].as_str().unwrap_or("manual"),"custom_title":row["custom_title"],"title":row["title"],"about":row["about"],"scope":row["scope"],"last_seen_at":row["updated_at_ms"].as_u64().into_iter().chain(row["channels"].as_object().into_iter().flat_map(|channels| channels.values()).filter_map(|channel| channel["updated_at_ms"].as_u64())).max().map(iso),"cwd":row["cwd"],"repo":row["repo"],"branch":row["branch"],"is_self_principal":self.slots.get(hub).is_some_and(|s|crate::core::auth::principal_ids_equal(string(row,"principal_id"),string(&s.identity,"principal_id")))});
        let now = now_ms();
        if let Some(slot) = self.slots.get(hub) {
            let url = string(&slot.config, "url");
            let verified = if url == LOCAL_HUB_URL {
                use crate::core::lease::{attachment_availability, registration_now};
                let clock = registration_now(row, now);
                let mut eligible = row["channels"]
                    .as_object()
                    .into_iter()
                    .flat_map(|c| c.values())
                    .filter(|channel| {
                        matches!(
                            attachment_availability(channel, clock),
                            "ACTIVE" | "DISCONNECTED_RETAINED"
                        )
                    });
                // Agent KV has only a record-level stamp. It cannot verify
                // independently retained siblings from an earlier write.
                if row["harness"] == "human" {
                    eligible.next().is_some_and(|first| {
                        std::iter::once(first)
                            .chain(eligible)
                            .all(|c| c["remote_ingress"].as_bool() == Some(false))
                    })
                } else {
                    eligible
                        .next()
                        .is_some_and(|c| c["host_id"].is_string() && c["host_id"] == row["host_id"])
                        && eligible.next().is_none()
                        && row["remote_ingress"].as_bool() == Some(false)
                }
            } else {
                false
            };
            result["trust"] = json!(crate::core::state::effective_trust(
                url,
                verified.then_some(0),
                slot.route_trust()
            )
            .as_str());
        }
        let attachments = attachments(row, &self.host_id, now);
        // A Human Node has no canonical device. Show the local device or an
        // unambiguous remote device without changing the Node's address.
        if row["harness"] == "human" {
            let mut devices = attachments.iter().filter(|a| a["location"] == "device");
            if let Some(device) = devices
                .clone()
                .find(|a| a["is_local"] == true)
                .or_else(|| devices.next().filter(|_| devices.next().is_none()))
            {
                result["host_id"] = device["host_id"].clone();
                result["host_name"] = device["host_name"].clone();
            }
        }
        result["channels"] = json!(attachments
            .iter()
            .filter_map(|a| a["display_name"].as_str())
            .collect::<Vec<_>>());
        result["attachments"] = json!(attachments);
        result["availability"] = json!(evaluate_node_lease(row, now));
        self.project_session_controls(&mut result, sample);
        if result["is_self_principal"] == true {
            if let Some(revision) = row["directory_kv_revision"].as_u64() {
                result["scope_generation"] =
                    json!(scope_generation(string(row, "listener_id"), revision));
            }
        }
        if row["harness"] == "human" {
            let human = self.project_human(
                Some(row),
                sample.human_current,
                result["can_set_scope"] == true && sample.capabilities.status() == "connected",
            );
            if let (Some(out), Some(fields)) = (result.as_object_mut(), human.as_object()) {
                out.extend(fields.clone());
            }
        }
        result
    }
}
impl DaemonService {
    fn project_local_session(
        &self,
        row: &mut Value,
        addresses: &HashMap<&str, Vec<Value>>,
        sample: &HubSample,
    ) -> Result<(), String> {
        let channel = format!("{}:{}", self.host_id, string(row, "harness"));
        let now = now_ms();
        let (availability, node_availability) = sample
            .directory
            .iter()
            .find(|remote| {
                remote["listener_id"] == row["listener_id"]
                    && principal_ids_equal(
                        string(remote, "principal_id"),
                        string(row, "principal_id"),
                    )
                    && crate::core::registration::remote_matches_listener(remote, row, &channel)
            })
            .map_or(("ACTIVE", "ACTIVE"), |remote| {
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
        self.project_session_controls(row, sample);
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
impl super::HubAccess {
    fn project_session_controls(&self, row: &mut Value, sample: &HubSample) {
        let slot = self.slots.get(string(row, "hub"));
        let own = slot.is_some_and(|slot| {
            crate::core::auth::principal_matches(string(row, "principal_id"), &slot.identity)
        }) || row["is_self_principal"] == true;
        let local = (row["host_id"] == self.host_id)
            .then(|| {
                self.state
                    .listener(string(row, "hub"), string(row, "listener_id"))
                    .ok()
                    .flatten()
            })
            .flatten()
            .filter(|listener| {
                listener["status"] == "ACTIVE"
                    && slot.is_some_and(|s| {
                        s.matches_endpoint(string(listener, "hub_url"))
                            && crate::core::auth::principal_matches(
                                string(listener, "principal_id"),
                                &s.identity,
                            )
                    })
            });
        if let Some(listener) = &local {
            row["listen_mode"] = listener["listen_mode"].clone();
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
        let remote_node = own && supports_hub && connected;
        let available = |row: &Value| {
            matches!(
                row["availability"].as_str(),
                Some("ACTIVE" | "DISCONNECTED_RETAINED")
            )
        };
        let host = string(row, "host_id");
        let remote_attachment = remote_node
            && !host.is_empty()
            && row["attachments"]
                .as_array()
                .filter(|routes| !routes.is_empty())
                .map_or_else(
                    || available(row),
                    |routes| {
                        routes
                            .iter()
                            .any(|route| route["host_id"] == host && available(route))
                    },
                );
        row["is_self_principal"] = json!(own);
        row["can_message"] = json!(agent_message_reachable(row, connected));
        row["can_set_scope"] = json!(
            own && connected
                && slot.is_some_and(|slot| configured_auth_mode(&slot.config) == Some("oidc"))
        );
        row["can_pin"] = json!(agent && (local_controls || remote_attachment));
        row["can_rename"] = json!(agent && connected && (local_controls || remote_node));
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

    fn project_human(&self, record: Option<&Value>, current: bool, can_set_scope: bool) -> Value {
        let Some(record) = record else {
            return json!({"human_can_set_scope":false,"human_listener_id":null,"human_paused":null,"human_ack_on_delivery":null,"human_about":null,"human_control_revision":null,"human_availability":"UNLISTENED","human_scope":null,"human_state_status":"unknown"});
        };
        json!({"human_can_set_scope":current && can_set_scope,"human_listener_id":record["listener_id"],"human_paused":record["human_paused"].as_bool().unwrap_or(false),"human_ack_on_delivery":record["human_ack_on_delivery"].as_bool().unwrap_or(true),"human_about":record["about"],"human_control_revision":record["human_control_revision"],"human_availability":crate::core::lease::evaluate_node_lease(record,now_ms()),"human_scope":record["scope"],"human_state_status":if current{"current"}else{"stale"}})
    }
}
pub(super) enum DirectoryScope {
    All(Vec<String>),
    Constrained(Result<[String; 1], HubConstraintError>, DirectoryMembership),
}

impl DirectoryScope {
    pub(super) fn hubs(&self) -> &[String] {
        match self {
            Self::All(hubs) => hubs,
            Self::Constrained(Ok(hubs), _) => hubs,
            Self::Constrained(Err(_), _) => &[],
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum DirectoryStatus {
    Ok,
    Partial,
    Unknown,
    Conflict,
    AuthRequired,
    Unavailable,
    MissingSlot,
}

impl DirectoryStatus {
    fn wire(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Partial => "partial",
            Self::Unknown => "unknown",
            Self::Conflict => "conflict",
            Self::AuthRequired => "auth_required",
            Self::Unavailable => "unavailable",
            Self::MissingSlot => "missing_slot",
        }
    }
}

impl DaemonService {
    pub(super) fn project_directory_outcome(
        &self,
        frame: &mut Value,
        scope: &DirectoryScope,
        warnings: &Value,
    ) {
        use DirectoryStatus::*;
        let failure = match scope {
            DirectoryScope::Constrained(Err(HubConstraintError::UnknownOrAmbiguous), _) => {
                Some(Unknown)
            }
            DirectoryScope::Constrained(Err(HubConstraintError::Conflict), _) => Some(Conflict),
            DirectoryScope::All(_) | DirectoryScope::Constrained(Result::Ok(_), _) => None,
        };
        let constraint = failure.map_or("resolved", DirectoryStatus::wire);
        frame["effective_scope"] =
            json!({"constraint":constraint,"hubs":scope.hubs(),"searched_hubs":[]});
        match scope {
            DirectoryScope::All(_) => frame["effective_scope"]["all_hubs"] = json!(true),
            DirectoryScope::Constrained(_, membership) => {
                frame["directory_membership"] =
                    json!({"exact":membership.exact,"folded":membership.folded});
            }
        }
        if frame["op"] == "error" {
            return;
        }
        let mut searched = Vec::new();
        let mut outcomes = Vec::new();
        let mut companion_warnings = Vec::new();
        let mut warning_kinds = Map::new();
        let mut record_warning = |hub: &str, status: DirectoryStatus, detail: &str| {
            let mode = self
                .slots
                .get(hub)
                .and_then(|slot| configured_auth_mode(&slot.config));
            let detail = super::companion_projection::diagnostic(detail, mode);
            companion_warnings.push(if hub.is_empty() {
                detail.clone()
            } else {
                format!("{hub}: {detail}")
            });
            warning_kinds.insert(hub.into(), json!(status.wire()));
            detail
        };
        let warnings: HashMap<_, _> = warnings
            .as_array()
            .into_iter()
            .flatten()
            .map(|warning| (string(warning, "hub"), string(warning, "message")))
            .collect();
        let mut statuses = Vec::new();
        for hub in scope.hubs() {
            let (status, detail) = if !self.slots.contains_key(hub) {
                (
                    MissingSlot,
                    Some("Hub is configured, but its connection is not available."),
                )
            } else {
                searched.push(hub);
                match warnings.get(hub.as_str()).copied() {
                    Some(detail)
                        if super::action::requires_auth_retry(detail)
                            || crate::core::http_boundary::is_oidc_role_denial(detail) =>
                    {
                        (AuthRequired, Some(detail))
                    }
                    Some(detail) => (Unavailable, Some(detail)),
                    None => (Ok, None),
                }
            };
            let detail = detail.map(|detail| record_warning(hub, status, detail));
            outcomes.push(json!({"hub":hub,"status":status.wire(),"detail":detail}));
            statuses.push(status);
        }
        let status = match statuses.first() {
            None => failure.unwrap_or(Unknown),
            Some(&first) if statuses.iter().all(|&status| status == first) => first,
            Some(_) if statuses.contains(&Ok) => Partial,
            Some(_) => Unavailable,
        };
        frame["effective_scope"]["searched_hubs"] = json!(searched);
        frame["query_outcome"] = json!({"status":status.wire(),"detail":null});
        frame["hub_outcomes"] = json!(outcomes);
        frame["warnings"] = json!(companion_warnings);
        frame["warning_kinds"] = json!(warning_kinds);
    }
}

/// Only an explicitly scoped Directory view can reuse the presentation address.
pub(super) fn project_directory_peers(hub: &str, listeners: Option<&mut Vec<Value>>) -> usize {
    let Some(listeners) = listeners else { return 0 };
    for row in &mut *listeners {
        let name = string(row, "hub");
        let display = string(row, "display_address");
        row["copy_address"] =
            if hub.is_empty() && split_scoped_id(display).is_none_or(|(hub, _)| hub != name) {
                json!(scoped_id(name, display, true))
            } else {
                json!(display)
            };
    }
    listeners.len()
}

impl DaemonService {
    pub(super) fn emit(&self, mut frame: Value) -> bool {
        self.ui.as_ref().is_some_and(|ui| {
            super::project_companion_frame(&mut frame, &self.config.home_dir);
            ui.emit(frame)
        })
    }

    pub(super) fn push_ui(&self) {
        self.push_ui_result(None);
    }

    /// Companion contract: compare only entries in the effective Directory Hub
    /// scope. Membership uses the resolver's keys; only All Hubs depends on order.
    fn directory_invalidation(&self, order: &[String]) -> Result<Value, String> {
        let titles = self.state.db.query(
            "SELECT * FROM session_custom_titles ORDER BY harness,session_id",
            &[],
        )?;
        let listeners = self.state.db.query("SELECT hub, listener_id, status, scope, title, cwd, repo, branch, about, binding_generation, listen_mode, user_stopped FROM local_listeners WHERE harness!='human' AND status!='FENCED_INACTIVE' ORDER BY hub,listener_id", &[])?;
        let mut listeners_by_hub = BTreeMap::<&str, Vec<&Value>>::new();
        for row in &listeners {
            listeners_by_hub
                .entry(string(row, "hub"))
                .or_default()
                .push(row);
        }
        let (enabled, saved_host) = self.directory_config();
        let (host, running, port) = self.effective_sharing(&saved_host);
        let local_revision = hash(
            &json!([
                self.discovery_revision,
                titles,
                self.setup_inspections
                    .iter()
                    .map(|(id, entry)| (id, &entry.value))
                    .collect::<BTreeMap<_, _>>(),
                self.host_name.current(),
                running,
                port,
                host["token"]
            ])
            .to_string(),
        );
        let now = now_ms();
        let by_hub: BTreeMap<_, _> = order
            .iter()
            .map(|name| {
                let remote = self.slots.get(name).map(|slot| {
                    let caps = slot.capability_state();
                    let availability: Vec<_> = slot
                        .cached_directory()
                        .iter()
                        .map(|row| directory_availability(row, now))
                        .collect();
                    json!([
                        slot.authority_id.as_ref(),
                        slot.directory_revision(),
                        caps.status(),
                        caps.auth_valid(),
                        slot.route_trust().as_str(),
                        availability
                    ])
                });
                let local = listeners_by_hub.get(name.as_str());
                let revision = hash(
                    &json!([
                        self.hub_authority_epoch(name),
                        enabled.contains(name),
                        remote,
                        local,
                        local_revision
                    ])
                    .to_string(),
                );
                (name, revision)
            })
            .collect();
        Ok(json!({"order":enabled,"by_hub":by_hub}))
    }

    pub(super) fn ui_revision(&self, settings_hub: Option<&str>) -> Result<Value, String> {
        let changes = self
            .state
            .db
            .query("SELECT total_changes() AS changes", &[])?;
        let external = self.state.db.query("PRAGMA data_version", &[])?;
        let mut hubs: Vec<_> = self
            .slots
            .iter()
            .map(|(name, slot)| {
                let managed = slot.management.lock().unwrap_or_else(|e| e.into_inner());
                json!([
                    name,
                    slot.reconnect_revision(),
                    slot.directory_revision(),
                    managed.projection_revision,
                    slot.capabilities(),
                    self.mcp_health(name)
                        .map(|health| (health.enabled, &health.url))
                ])
            })
            .collect();
        hubs.sort_by_key(Value::to_string);
        // Compare effective policy, never monotonically advancing read tokens.
        // Closed Settings must not trigger an embedded inventory read.
        let inventories: BTreeMap<_, _> = self
            .slots
            .iter()
            .map(|(name, slot)| {
                let sample = self.hub_sample(slot, settings_hub.is_some());
                let inventory = sample.inventory;
                (
                    name,
                    json!([
                        inventory.status.wire(),
                        sample.inbox_override,
                        sample.human_current,
                        hash(&inventory.value.to_string()),
                        match inventory.status {
                            InventoryStatus::Error { test_request } => test_request,
                            _ => None,
                        }
                    ]),
                )
            })
            .collect();
        let (order, configured, _) = self.hub_projection_config();
        let profiles: Vec<_> = order
            .iter()
            .map(|hub| {
                (
                    hub,
                    configured[hub]["enabled"] != false,
                    self.hub_authority_epoch(hub),
                    self.profile_generation(hub),
                )
            })
            .collect();
        let disabled_local = (settings_hub == Some("local") && !self.slots.contains_key("local"))
            .then(|| hash(&self.builtin_channel_inventory().to_string()));
        let inspections: BTreeMap<_, _> = self
            .setup_inspections
            .iter()
            .map(|(id, entry)| (id, &entry.value))
            .collect();
        let mut revision = json!({
            "inspections": inspections,
            "host_running": self.host_server.as_ref().is_some_and(HubServer::is_running),
            "inventories": inventories,
            "disabled_local_inventory": disabled_local,
            "profiles": profiles,
            "hub_errors": self
                .hubs
                .iter()
                .filter_map(|(name, hub)| hub.last_error.as_ref().map(|error| (name, error.diagnostic())))
                .collect::<BTreeMap<_, _>>(),
            "host_error": self.host_hub_error.as_ref().map(|error| (error.message(), matches!(error, super::HostHubError::Action(_)))),
            "db_changes": changes,
            "db_data_version": external,
            "hubs": hubs,
            "default_hub": self.config.default_hub,
            // Advance on cache installation, not the earlier worker wakeup.
            "activity_revision": self.discovery_revision,
            "directory_revision": self.directory_invalidation(&order)?,
            "menu_open": self.menu_open,
            "directory_open": self.directory_open,
            "settings_hub": settings_hub,
        });
        let raw = self.raw_config().unwrap_or_default();
        self.project_profile_settings(&mut revision, &raw);
        revision["host_name"] = self.project_host_name(&raw);
        Ok(revision)
    }

    fn has_sent_signal(&self) -> Result<bool, String> {
        // A recorded publication counts even after it is hidden from Activity.
        Ok(!self
            .state
            .db
            .query("SELECT 1 FROM local_outbound_activity LIMIT 1", &[])?
            .is_empty())
    }

    /// Keep the existing state wire shape while omitting histories and inventories.
    /// Closed surfaces retain their last full model until an explicit open refresh.
    fn status_frame(&self, mut frame: Value, inspections_changed: bool) -> Result<Value, String> {
        if let Some(fields) = frame.as_object_mut() {
            for key in [
                "settings",
                "activity",
                "activity_total",
                "activity_unread_count",
                "activity_filter",
                "activity_query",
                "activity_hub",
                "activity_snapshot",
                "activity_offset",
                "activity_next_offset",
                "activity_bulk",
                "ok",
                "request_id",
                "source_op",
            ] {
                fields.remove(key);
            }
        }
        let samples = self.hub_samples(false);
        let addresses = self.sample_addresses(&samples);
        let sessions = self.local_sessions(&samples, &addresses)?;
        let inventory = if inspections_changed {
            let (inventory, discovery) =
                self.discovery_rows(&sessions, &self.app_settings_snapshot())?;
            frame["available"] = json!(inventory.rows);
            frame["discovery"] = json!(discovery);
            Some(inventory)
        } else {
            None
        };
        self.sync_activity_authorities()?;
        let (total, unread) = self.state.scoped_activity_counts(&self.activity_hub)?;
        frame["unread_count"] = json!(unread);
        frame["activity_has_any"] = json!(total > 0);
        frame["has_sent_signal"] = json!(self.has_sent_signal()?);
        frame["status"] = json!(if sessions.is_empty() {
            "idle"
        } else {
            "active"
        });
        let (order, configured, _) = self.hub_projection_config();
        let online = self.directory_online_count(&order, &samples);
        let local_name = self.host_name.current();
        let fleet = self.fleet(&order, &samples, &sessions, &addresses, &local_name)?;
        frame["devices"] = json!(self.project_devices(&order, &samples, &fleet, &local_name));
        self.project_approvals(&mut frame, &order, &samples);
        frame["directory_online_count"] = json!(online);
        frame["listeners"] = json!(sessions);
        let mut hubs = self.enabled_hubs(&order, &configured, &samples);
        for hub in &mut hubs {
            project_fleet_counts(hub, &fleet);
            let name = string(hub, "name");
            if let Some(inventory) = &inventory {
                let counts = inventory.counts(name);
                hub["available_count"] = json!(counts.available);
                hub["needs_reload_count"] = json!(counts.needs_reload);
            } else if let Some(cached) = frame["hubs"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|cached| cached["name"] == name)
            {
                // Keep both counts on the revision of the cached preview.
                for field in ["available_count", "needs_reload_count"] {
                    if let Some(count) = cached.get(field) {
                        hub[field] = count.clone();
                    }
                }
            }
        }
        self.project_profile_settings(&mut frame, &self.raw_config().unwrap_or_default());
        frame["fleet"] = json!(fleet);
        frame["hubs"] = json!(hubs);
        frame["hub"] = json!(self.config.default_hub);
        frame["directory_revision"] = self.directory_invalidation(&order)?;
        Ok(frame)
    }

    pub(super) fn push_ui_result(&self, action: Option<&Value>) {
        // Channel mutations already have a correlated settings receipt.
        let receipt = action
            .filter(|action| {
                super::channels::channel_action_kind(action)
                    != Some(super::channels::ChannelActionKind::Mutation)
            })
            .map(|action| {
                let mut receipt = json!({"op":"state","ok":true,"request_id":action["request_id"],"source_op":action["op"]});
                if super::action::mutating_action(action) {
                    receipt["committed"] = json!(true);
                }
                super::companion_projection::correlate_receipt(&mut receipt, action, action["hub"].as_str(), Value::Null);
                receipt
            });
        self.push_ui_receipt(receipt, action.is_some());
    }

    pub(super) fn push_ui_receipt(&self, receipt: Option<Value>, refresh: bool) {
        if self.ui.is_none() {
            return;
        }
        let fallback = |error: &str| {
            if let Some(mut receipt) = receipt.clone() {
                if receipt["committed"] == true {
                    super::action::add_warning(
                        &mut receipt,
                        "maintenance_warning",
                        &format!("State refresh failed: {error}"),
                    );
                }
                self.emit(receipt);
            }
        };
        let revision = match self.ui_revision(self.active_settings_hub.as_deref()) {
            Ok(revision) => revision,
            Err(error) => return fallback(&error),
        };
        let inspections_changed = if let Ok(previous) = self.last_ui_revision.lock() {
            if !refresh && previous.as_ref() == Some(&revision) {
                return;
            }
            previous
                .as_ref()
                .is_none_or(|old| old["inspections"] != revision["inspections"])
        } else {
            true
        };
        let cached = self
            .last_ui_frame
            .lock()
            .ok()
            .and_then(|frame| frame.clone());
        let full = refresh
            || self.menu_open
            || self.directory_open
            || self.active_settings_hub.is_some()
            || cached.is_none();
        let result = if full {
            let include_channels = self.active_settings_hub.is_some();
            self.snapshot_from(&self.hub_samples(include_channels), include_channels)
        } else {
            self.status_frame(cached.unwrap_or_default(), inspections_changed)
        };
        match result {
            Ok(mut frame) => {
                let cache_update = (full || inspections_changed).then(|| frame.clone());
                if let (Some(fields), Some(Value::Object(receipt))) =
                    (frame.as_object_mut(), receipt.as_ref())
                {
                    fields.extend(receipt.clone());
                } else if refresh {
                    frame["ok"] = json!(true);
                }
                if !self.emit(frame) {
                    return;
                }
                if let Some(update) = cache_update {
                    if let Ok(mut cached) = self.last_ui_frame.lock() {
                        *cached = Some(update);
                    }
                }
                if let Ok(mut previous) = self.last_ui_revision.lock() {
                    *previous = Some(revision);
                }
            }
            Err(error) => fallback(&error),
        }
    }
}
