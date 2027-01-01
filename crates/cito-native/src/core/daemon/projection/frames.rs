//! Companion frame assembly, revisions, and publication.

use super::super::DaemonService;
use super::{fleet::project_fleet_counts, settings::plugin_icon_path, HubSample, InventoryStatus};
use crate::core::{
    hub::HubServer,
    identity::{hash, string},
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

impl DaemonService {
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

    pub(in crate::core::daemon) fn snapshot_from(
        &self,
        samples: &HashMap<&str, HubSample>,
        include_channels: bool,
    ) -> Result<Value, String> {
        self.snapshot_with_directory_revision(samples, include_channels, None)
    }

    fn snapshot_with_directory_revision(
        &self,
        samples: &HashMap<&str, HubSample>,
        include_channels: bool,
        directory_revision: Option<Value>,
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
        frame["directory_revision"] = match directory_revision {
            Some(revision) => revision,
            None => self.directory_invalidation(&order)?,
        };
        self.project_approvals(&mut frame, &order, samples);
        self.project_activity_from(
            &mut frame,
            &addresses,
            samples,
            self.companion.activity_selector(),
            None,
        )?;
        frame["has_sent_signal"] = json!(self.has_sent_signal()?);
        Ok(frame)
    }

    pub(in crate::core::daemon) fn emit(&self, mut frame: Value) -> bool {
        self.companion.mailbox.as_ref().is_some_and(|ui| {
            super::super::project_companion_frame(&mut frame, &self.config.home_dir);
            ui.emit(frame)
        })
    }

    pub(in crate::core::daemon) fn push_ui(&self) {
        self.push_ui_result(None);
    }

    pub(in crate::core::daemon) fn ui_revision(
        &self,
        settings_hub: Option<&str>,
    ) -> Result<Value, String> {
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
            .setup
            .inspections
            .iter()
            .map(|(id, entry)| (id, &entry.value))
            .collect();
        let mut revision = json!({
            "inspections": inspections,
            "host_running": self.host.server.as_ref().is_some_and(HubServer::is_running),
            "inventories": inventories,
            "disabled_local_inventory": disabled_local,
            "profiles": profiles,
            "hub_errors": self
                .hub_workers.hubs
                .iter()
                .filter_map(|(name, hub)| hub.last_error.as_ref().map(|error| (name, error.diagnostic())))
                .collect::<BTreeMap<_, _>>(),
            "host_error": self.host.error.as_ref().map(|error| (error.message(), matches!(error, super::super::HostHubError::Action(_)))),
            "db_changes": changes,
            "db_data_version": external,
            "hubs": hubs,
            "default_hub": self.config.default_hub,
            // Advance on cache installation, not the earlier worker wakeup.
            "activity_revision": self.discovery.revision,
            "directory_revision": self.directory_invalidation(&order)?,
            "menu_open": self.companion.menu_open,
            "directory_open": self.companion.directory_is_open(),
            "settings_hub": settings_hub,
        });
        let raw = self.raw_config().unwrap_or_default();
        self.project_profile_settings(&mut revision, &raw);
        revision["host_name"] = self.project_host_name(&raw);
        Ok(revision)
    }

    /// Keep the existing state wire shape while omitting histories and inventories.
    /// Closed surfaces retain their last full model until an explicit open refresh.
    fn status_frame(
        &self,
        mut frame: Value,
        inspections_changed: bool,
        directory_revision: Value,
    ) -> Result<Value, String> {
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
        let (total, unread) = self
            .state
            .scoped_activity_counts(&self.companion.activity_hub)?;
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
        frame["directory_revision"] = directory_revision;
        Ok(frame)
    }

    pub(in crate::core::daemon) fn push_ui_result(&self, action: Option<&Value>) {
        // Channel mutations already have a correlated settings receipt.
        let receipt = action
            .filter(|action| {
                super::super::channels::channel_action_kind(action)
                    != Some(super::super::channels::ChannelActionKind::Mutation)
            })
            .map(|action| {
                let mut receipt = json!({"op":"state","ok":true,"request_id":action["request_id"],"source_op":action["op"]});
                if super::super::action::mutating_action(action) {
                    receipt["committed"] = json!(true);
                }
                super::super::companion_projection::correlate_receipt(&mut receipt, action, action["hub"].as_str(), Value::Null);
                receipt
            });
        self.push_ui_receipt(receipt, action.is_some());
    }

    pub(in crate::core::daemon) fn push_ui_receipt(&self, receipt: Option<Value>, refresh: bool) {
        if self.companion.mailbox.is_none() {
            return;
        }
        let fallback = |error: &str| {
            if let Some(mut receipt) = receipt.clone() {
                if receipt["committed"] == true {
                    super::super::action::add_warning(
                        &mut receipt,
                        "maintenance_warning",
                        &format!("State refresh failed: {error}"),
                    );
                }
                self.emit(receipt);
            }
        };
        let settings_hub = self.companion.active_settings_hub.as_deref();
        let revision = match self.ui_revision(settings_hub) {
            Ok(revision) => revision,
            Err(error) => return fallback(&error),
        };
        let inspections_changed = if let Ok(previous) = self.companion.last_revision.lock() {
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
            .companion
            .last_frame
            .lock()
            .ok()
            .and_then(|frame| frame.clone());
        let full = refresh
            || self.companion.menu_open
            || self.companion.directory_is_open()
            || self.companion.active_settings_hub.is_some()
            || cached.is_none();
        // Publish the Directory revision used by the admission check. Fresh
        // Hub samples below still fence time-sensitive Activity presentation.
        let directory_revision = revision["directory_revision"].clone();
        let result = if full {
            let include_channels = settings_hub.is_some();
            self.snapshot_with_directory_revision(
                &self.hub_samples(include_channels),
                include_channels,
                Some(directory_revision),
            )
        } else {
            self.status_frame(
                cached.unwrap_or_default(),
                inspections_changed,
                directory_revision,
            )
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
                    if let Ok(mut cached) = self.companion.last_frame.lock() {
                        *cached = Some(update);
                    }
                }
                if let Ok(mut previous) = self.companion.last_revision.lock() {
                    *previous = Some(revision);
                }
            }
            Err(error) => fallback(&error),
        }
    }
}
