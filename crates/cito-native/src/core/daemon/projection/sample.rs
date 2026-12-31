//! Per-Hub observations shared by projection surfaces.

use super::super::DaemonService;
use crate::core::{
    auth::principal_ids_equal,
    identity::string,
    state::LocalState,
    transport::{HubCapabilities, HubClient},
};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc, time::Instant};

pub(in crate::core::daemon) struct HubSample {
    pub(in crate::core::daemon) directory: Vec<Value>,
    pub(super) capabilities: HubCapabilities,
    pub(super) human_current: bool,
    pub(super) inbox_override: Option<bool>,
    pub(super) inventory: InventorySample,
    pub(super) management: crate::core::transport::ManagementObservation,
}

#[derive(Clone, Default)]
pub(super) struct InventorySample {
    pub(super) value: Arc<Value>,
    pub(super) status: InventoryStatus,
}

pub(in crate::core::daemon) fn own_inbox(slot: &HubClient, row: &Value) -> bool {
    row["harness"] == "human"
        && crate::core::auth::principal_matches(string(row, "principal_id"), &slot.identity)
}

impl InventorySample {
    pub(super) fn cached(
        cached: &super::super::channels::CachedChannelInventory,
        slot: &HubClient,
        now: Instant,
    ) -> Self {
        Self {
            value: cached.value.clone(),
            status: match cached.validity_at(slot, now) {
                super::super::channels::InventoryValidity::Current => InventoryStatus::Current,
                super::super::channels::InventoryValidity::Failed => InventoryStatus::Error {
                    test_request: cached.failed_test_refresh.clone(),
                },
                _ => InventoryStatus::unverified(&cached.value),
            },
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

    pub(super) fn device_host_name<'a>(
        &'a self,
        host: &str,
        is_local: bool,
        fallback: &'a str,
    ) -> &'a str {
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

    pub(super) fn project_name_fields(&self, host: &str, row: &mut Value) {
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

    pub(super) fn device_control(&self, host: &str, agent: bool, host_name: &str) -> Option<Value> {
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

    pub(super) fn observed(slot: &HubClient, inventory: InventorySample, now: Instant) -> Self {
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

    pub(in crate::core::daemon) fn capture_directory(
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

    pub(in crate::core::daemon) fn capture(slot: &HubClient, directory: Vec<Value>) -> Self {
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
    let fixture = super::super::event_tests::Fixture::new()?;
    for include in [false, true, false] {
        let samples = fixture.service.hub_samples(include);
        let inventory = &samples["local"].inventory;
        assert_eq!(inventory.value["channels"].is_array(), include);
        assert_eq!(inventory.status == InventoryStatus::Current, include);
        assert_eq!(inventory.status == InventoryStatus::Unfetched, !include);
    }
    Ok(())
}

#[derive(Clone, Default, PartialEq)]
pub(in crate::core::daemon) enum InventoryStatus {
    #[default]
    Unfetched,
    Stale,
    Current,
    Error {
        test_request: Option<Value>,
    },
}

impl InventoryStatus {
    pub(super) fn wire(&self) -> &'static str {
        match self {
            Self::Unfetched => "unfetched",
            Self::Stale => "stale",
            Self::Current => "current",
            Self::Error { .. } => "error",
        }
    }

    fn unverified(inventory: &Value) -> Self {
        if inventory["channels"].is_array() {
            Self::Stale
        } else {
            Self::Unfetched
        }
    }
}

impl DaemonService {
    pub(super) fn hub_sample(&self, slot: &HubClient, include_channels: bool) -> HubSample {
        let inventory = if slot.local.is_some() && !include_channels {
            InventorySample::default()
        } else {
            self.settings_channel_inventory(&slot.name)
        };
        HubSample::observed(slot, inventory, Instant::now())
    }

    pub(in crate::core::daemon) fn hub_samples(
        &self,
        include_channels: bool,
    ) -> HashMap<&str, HubSample> {
        self.slots
            .iter()
            .map(|(h, s)| (h.as_str(), self.hub_sample(s, include_channels)))
            .collect()
    }

    pub(super) fn settings_channel_inventory(&self, hub: &str) -> InventorySample {
        let inventory = match self.slots.get(hub) {
            Some(slot) if slot.local.is_some() => match slot.observe_channels() {
                Ok(inventory) => inventory,
                Err(error) => {
                    // Local reads are live; recover with the same retained failure
                    // observation as remote reads while that diagnostic still applies.
                    if let Some(sample) = self.cached_channel_sample(slot).filter(|sample| {
                        matches!(sample.status, InventoryStatus::Error { .. })
                            && sample.value["detail"] == error
                    }) {
                        return sample;
                    }
                    json!({"status":"error","detail":error})
                }
            },
            Some(slot) => return self.cached_channel_sample(slot).unwrap_or_default(),
            None if hub == "local" => self.builtin_channel_inventory(),
            None => Value::Null,
        };
        let status = if inventory["status"] == "error" {
            InventoryStatus::Error { test_request: None }
        } else if inventory["channels"].is_array() {
            InventoryStatus::Current
        } else {
            InventoryStatus::Unfetched
        };
        InventorySample {
            value: Arc::new(inventory),
            status,
        }
    }

    fn cached_channel_sample(&self, slot: &HubClient) -> Option<InventorySample> {
        let inventory = self
            .hub_workers
            .hubs
            .get(&slot.name)?
            .channel_inventory
            .as_ref()?;
        if inventory.authority != slot.authority_id {
            return None;
        }
        let cached = inventory.cached.lock().ok()?;
        Some(InventorySample::cached(&cached, slot, Instant::now()))
    }

    pub(super) fn builtin_channel_inventory(&self) -> Value {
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
}
