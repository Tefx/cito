//! Poll scheduling, listener heartbeats and endpoint probes.
use super::*;

impl DaemonService {
    pub fn poll(&mut self) -> Result<(), String> {
        if self.lifecycle.purge_in_flight() {
            return Ok(());
        }
        self.hub_workers.events.retain(|event| !event.is_finished());
        self.refresh_setup_inspections();
        self.reload_current()?;
        self.poll_current_slots()
    }

    pub(super) fn poll_current_slots(&mut self) -> Result<(), String> {
        // Successful background RPCs or event reconnection supersede transport
        // errors, but cannot resolve a rejected configuration edit.
        for (hub, runtime) in &mut self.hub_workers.hubs {
            if runtime.last_error.as_ref().is_some_and(|issue| {
                issue.diagnostic().1
                    && self
                        .access
                        .slot(hub)
                        .is_ok_and(|slot| slot.connection_status() == "connected")
            }) {
                runtime.last_error = None;
            }
        }
        self.hub_workers
            .hubs
            .retain(|_, runtime| !runtime.is_empty());
        let finished: Vec<_> = self
            .hub_workers
            .workers
            .iter()
            .filter(|(_, worker)| worker.is_finished())
            .map(|(key, _)| key.clone())
            .collect();
        let projection_finished = finished.iter().any(|(_, kind)| {
            matches!(
                kind,
                HubWorker::Channels | HubWorker::McpHealth | HubWorker::Management
            )
        });
        for key in finished {
            if let Some(worker) = self.hub_workers.workers.remove(&key) {
                let _ = worker.join();
            }
        }
        self.flush_acks();
        // The registry owns background tasks; the per-hub owner serializes these
        // tasks with explicit reads and mutations outside the service mutex.
        if let Some(selected) = &self.companion.active_settings_hub {
            let slots: Vec<_> = self
                .slots
                .values()
                .filter_map(|slot| {
                    let selected = &slot.name == selected;
                    let key = (slot.name.clone(), HubWorker::Channels);
                    (slot.local.is_none()
                        && (selected || slot.auth_valid())
                        && !self.hub_workers.workers.contains_key(&key))
                    .then(|| (key, slot.clone(), selected))
                })
                .collect();
            for (key, slot, selected) in slots {
                let inventory = self.channel_inventory(&slot);
                let (due, observed_gen) = {
                    let cached = inventory.cached.lock().map_err(|e| e.to_string())?;
                    (cached.refresh_due(&slot, selected), cached.completed_gen)
                };
                if due {
                    self.hub_workers.workers.insert(
                        key,
                        spawn_worker(move || {
                            let _ = inventory.refresh(&slot, observed_gen);
                            wake_daemon();
                        })?,
                    );
                }
            }
        }
        self.schedule_hub_observations()?;
        self.schedule_probes()?;
        let active = self.state.active()?;
        let active_listeners: HashSet<(String, String)> = active
            .iter()
            .map(|row| {
                (
                    string(row, "hub").to_owned(),
                    string(row, "listener_id").to_owned(),
                )
            })
            .collect();
        for (hub, runtime) in &mut self.hub_workers.hubs {
            let live_slot = self.access.slots.contains_key(hub);
            runtime.observations.retain(|kind, _| match kind {
                HubWorker::Directory | HubWorker::Management => live_slot,
                HubWorker::Listener(id) => active_listeners.contains(&(hub.clone(), id.clone())),
                _ => false,
            });
        }
        let machine_name = os_host_name();
        for row in active {
            let hub = string(&row, "hub");
            let key = (
                hub.to_owned(),
                HubWorker::Listener(string(&row, "listener_id").to_owned()),
            );
            if self.hub_workers.workers.contains_key(&key) {
                continue;
            }
            let Ok(slot) = self.slot(hub).cloned() else {
                continue;
            };
            if !slot.can_schedule_rpc() {
                continue;
            }
            let revision = slot.event_revision();
            let retry_due = self
                .state
                .db
                .query(
                    "SELECT retry_at_ms FROM wake_retries WHERE hub=? AND listener_id=?",
                    &[row["hub"].clone(), row["listener_id"].clone()],
                )?
                .first()
                .and_then(|r| r["retry_at_ms"].as_u64())
                .is_some_and(|at| at <= now_ms());
            let channel = format!("{}:{}", self.host_id, string(&row, "harness"));
            let heartbeat_due = slot
                .cached_directory()
                .iter()
                .find(|remote| remote["listener_id"] == row["listener_id"])
                .and_then(|remote| remote["channels"][&channel]["updated_at_ms"].as_u64())
                .is_some_and(|at| slot.server_now().saturating_sub(at) >= 20_000);
            if !retry_due
                && !heartbeat_due
                && self
                    .hub_workers
                    .hubs
                    .get(hub)
                    .and_then(|runtime| runtime.observations.get(&key.1))
                    .is_some_and(|(seen, at)| *seen == revision && *at > Instant::now())
            {
                continue;
            }
            let state = self.state.clone();
            let state_dir = self.config.state_dir.clone();
            let host_id = self.host_id.clone();
            let plugin = self.plugins.find_by_id(string(&row, "harness")).cloned();
            let access = self.access.clone();
            let machine_name = machine_name.clone();
            let host_name = self.host_name.clone();
            let worker = spawn_worker(move || {
                if row["harness"] == "human" {
                    let Ok(lock) = state.registration_lock(&slot.name) else {
                        return;
                    };
                    let Ok(_guard) = lock.lock() else {
                        return;
                    };
                    let Ok(Some(current)) = state.listener(&slot.name, string(&row, "listener_id"))
                    else {
                        return;
                    };
                    if slot.closed.load(Ordering::Acquire)
                        || current["status"] != "ACTIVE"
                        || current["binding_generation"] != row["binding_generation"]
                        || current["owner_token"] != row["owner_token"]
                    {
                        return;
                    }
                    if let Err(error) = Self::heartbeat_human(
                        &slot,
                        &host_id,
                        &row,
                        &machine_name,
                        &host_name.current(),
                    ) {
                        if error.starts_with("STALE_GENERATION:") {
                            let _ = slot.with_current(|| {
                                state.fence_listener_for(&row, "fenced_before_dispatch")
                            });
                        }
                        return;
                    }
                } else {
                    let channel = format!("{}:{}", host_id, string(&row, "harness"));
                    if !Self::heartbeat_agent(&state, &slot, &host_id, &channel, &row, || {
                        // Closed surfaces do not need a full provider scan just
                        // to update one bound listener's metadata.
                        let mut meta = json!({"expected_harness":row["harness"],
                            "expected_session_id":row["session_id"]});
                        if row["endpoint_pid"].is_number() {
                            meta["endpoint_pid"] = row["endpoint_pid"].clone();
                        }
                        access.caller(&meta, true).ok().flatten()
                    })
                    .unwrap_or(false)
                    {
                        return;
                    }
                }
                if let Err(error) =
                    poll_listener(&state, &slot, &row, plugin.as_ref(), &state_dir, |_| {})
                {
                    if !slot.closed.load(Ordering::SeqCst) {
                        eprintln!("cito receiver {}: {error}", slot.name);
                    }
                }
            })?;
            self.hub_workers
                .hubs
                .entry(key.0.clone())
                .or_default()
                .observations
                .insert(
                    key.1.clone(),
                    (revision, Instant::now() + Duration::from_secs(30)),
                );
            self.hub_workers.workers.insert(key, worker);
        }
        self.update_discovery_demand();
        let live = self.live_receivers()?;
        let changed = self
            .discovery
            .session_activity
            .as_mut()
            .map(|activity| activity.tick(&self.access.state, &live))
            .transpose()?
            .unwrap_or(false);
        self.discovery.revision = self.discovery.revision.wrapping_add(u64::from(changed));
        self.auto_listen()?;
        if changed
            || projection_finished
            || self.companion.last_push.elapsed() >= Duration::from_secs(1)
        {
            if self.should_poll_push_ui() {
                self.push_ui();
            }
            self.companion.last_push = Instant::now();
        }
        Ok(())
    }

    fn schedule_hub_observations(&mut self) -> Result<(), String> {
        let now = Instant::now();
        for (hub, slot) in &self.access.slots {
            if !slot.can_schedule_rpc() {
                continue;
            }
            let revision = slot.event_revision();
            let management_inputs = (slot.directory_revision(), slot.reconnect_revision());
            let runtime = self.hub_workers.hubs.entry(hub.clone()).or_default();
            for kind in [HubWorker::Directory, HubWorker::Management] {
                let key = (hub.clone(), kind.clone());
                let management_changed =
                    kind == HubWorker::Management && runtime.management_inputs != management_inputs;
                if self.hub_workers.workers.contains_key(&key)
                    || (!management_changed
                        && runtime
                            .observations
                            .get(&kind)
                            .is_some_and(|(seen, at)| *seen == revision && *at > now))
                {
                    continue;
                }
                let slot = slot.clone();
                let access = self.access.clone();
                let worker = if kind == HubWorker::Directory {
                    spawn_worker(move || {
                        let _ = access.refresh_directory_scope(&slot);
                        wake_daemon();
                    })?
                } else {
                    spawn_worker(move || {
                        let _ = access.poll_management(&slot);
                        wake_daemon();
                    })?
                };
                if kind == HubWorker::Management {
                    runtime.management_inputs = management_inputs;
                }
                runtime
                    .observations
                    .insert(kind, (revision, now + Duration::from_secs(30)));
                self.hub_workers.workers.insert(key, worker);
            }
        }
        Ok(())
    }

    pub(super) fn should_poll_push_ui(&self) -> bool {
        if self.companion.mailbox.is_none() {
            return false;
        }
        if self.companion.active_settings_hub.is_some() {
            return true;
        }
        let Ok(previous) = self.companion.last_revision.lock() else {
            return true;
        };
        // Closed Settings cannot be invalidated by embedded channel inventories.
        previous
            .as_ref()
            .is_none_or(|old| !self.ui_revision(None).is_ok_and(|new| new == *old))
    }

    fn heartbeat_human(
        slot: &HubClient,
        host_id: &str,
        row: &Value,
        machine_name: &str,
        host_name: &str,
    ) -> Result<(), String> {
        let id = string(row, "listener_id");
        let channel = format!("{host_id}:human");
        let cached = slot.cached_directory();
        let mut attachment = cached
            .iter()
            .find(|record| record["listener_id"] == id)
            .and_then(|record| record["channels"].get(&channel));
        let legacy_drift = |ch: &Value| {
            crate::core::lease::raw_machine_name(&ch["reported_host_name"]).is_none()
                && crate::core::lease::raw_machine_name(&ch["os_host_name"]).is_none()
                && ch["host_name"] != machine_name
        };
        let observed;
        if attachment.is_some_and(legacy_drift) {
            // Baseline Hubs only renew the lease on heartbeat. Repair the raw
            // name with an idempotent attach, but only on the still-owned device.
            observed = slot.kv_get(id)?;
            attachment = None;
            if let Some((remote, _)) = &observed {
                let ch = &remote["channels"][&channel];
                if ch["state"] == "ACTIVE"
                    && registration::remote_matches_listener(remote, row, &channel)
                {
                    if legacy_drift(ch) {
                        let generation = row["binding_generation"]
                            .as_u64()
                            .ok_or("STATE_ERROR: Invalid Human binding generation")?;
                        registration::attach_human_device(
                            slot,
                            host_id,
                            machine_name,
                            host_name,
                            Some(id),
                            generation,
                            string(row, "owner_token"),
                        )?;
                        return Ok(());
                    }
                    attachment = Some(ch);
                }
            }
        }
        if attachment.is_none_or(|ch| {
            // The embedded Hub always accepts both names. A baseline remote Hub
            // can return only host_name even after a successful modern attach.
            let raw = crate::core::lease::raw_machine_name(&ch["reported_host_name"])
                .or_else(|| crate::core::lease::raw_machine_name(&ch["os_host_name"]));
            let display = ch["reported_display_host_name"]
                .as_str()
                .unwrap_or_else(|| string(ch, "host_name"));
            let metadata_drift = (slot.local.is_some() || raw.is_some())
                && (raw != Some(machine_name) || display != host_name);
            metadata_drift
                || ch["updated_at_ms"]
                    .as_u64()
                    .is_none_or(|updated| slot.server_now().saturating_sub(updated) >= 20_000)
        }) {
            // The Hub admits the metadata update only on the still-owned, live binding.
            slot.human_request("human_device_heartbeat", &json!({"node_id":row["listener_id"],"channel_id":channel,"binding_generation":row["binding_generation"],"owner_token":row["owner_token"],"host_name":machine_name,"os_host_name":machine_name,"display_host_name":host_name,"remote_management_v1":true,"auto_listen":slot.config["autoListen"] == true}))?;
        }
        Ok(())
    }

    pub(super) fn heartbeat_agent(
        state: &LocalState,
        slot: &HubClient,
        host_id: &str,
        channel: &str,
        queued: &Value,
        observe_metadata: impl FnOnce() -> Option<Value>,
    ) -> Result<bool, String> {
        let id = string(queued, "listener_id");
        let lock = state.registration_lock(&slot.name)?;
        let _guard = lock
            .lock()
            .map_err(|_| "STATE_ERROR: Registration lock poisoned")?;
        let Some(row) = state.listener(&slot.name, id)?.filter(|row| {
            row["status"] == "ACTIVE"
                && row["binding_generation"] == queued["binding_generation"]
                && row["owner_token"] == queued["owner_token"]
        }) else {
            return Ok(false);
        };
        slot.check_current()?;
        if let Ok(Some((mut remote, revision))) = slot.kv_get(id) {
            if !crate::core::registration::remote_matches_listener(&remote, &row, channel)
                || remote["channels"][channel]["state"] != "ACTIVE"
            {
                if slot
                    .attachment_control(
                        host_id,
                        string(&row, "harness"),
                        string(&row, "session_id"),
                    )?
                    .is_some_and(|control| control["stop_revision"].is_number())
                {
                    state.retire_managed_attachment(
                        slot,
                        &row,
                        crate::core::state::Retirement::HubStop,
                    )?;
                } else {
                    slot.with_current(|| state.fence_listener_for(&row, "fenced_before_dispatch"))?;
                }
                return Ok(false);
            }
            registration::project_listener_scope(state, slot, channel, &row, &remote)?;
            let host_name = &row["host_name"];
            let mode = row["listen_mode"].as_str().unwrap_or("manual");
            let mut changed = false;
            if remote["host_id"] == host_id && remote["listen_mode"] != mode {
                remote["listen_mode"] = json!(mode);
                changed = true;
            }
            if remote["host_id"] == host_id && &remote["host_name"] != host_name {
                remote["host_name"] = host_name.clone();
                changed = true;
            }
            let custom = state.custom_title(string(&row, "harness"), string(&row, "session_id"))?;
            if let Some(title) = &custom {
                // A failed naming-intent save leaves the newly committed binding title intact.
                if row["title"] == *title
                    && (remote["title"] != *title || remote["custom_title"] != true)
                {
                    remote["title"] = json!(title);
                    remote["custom_title"] = json!(true);
                    changed = true;
                }
            }
            let now = slot.server_now();
            let renew = now.saturating_sub(
                remote["channels"][channel]["updated_at_ms"]
                    .as_u64()
                    .unwrap_or(0),
            ) >= 20_000;
            // Piggyback on the lease renewal's revision-fenced write; neither
            // event hints nor user-triggered Directory reads accelerate sync.
            let metadata = renew.then(observe_metadata).flatten().filter(|candidate| {
                !string(candidate, "cwd").trim().is_empty()
                    && candidate["endpoint_pid"] == row["endpoint_pid"]
                    && candidate["process_identity"] == row["process_identity"]
                    && candidate["session_id"] == row["session_id"]
                    && candidate["harness"] == row["harness"]
            }).map(|mut source| {
                for key in ["branch", "repo"] {
                    if source.get(key).is_none() {
                        source[key] = row[key].clone();
                    }
                }
                let about = source["about"].as_str()
                    .filter(|s| !s.trim().is_empty() && s.chars().count() <= 500)
                    .unwrap_or_else(|| string(&row, "about"));
                let title = (custom.is_none() && row["hub_title_explicit"] != 1 && remote["custom_title"] != true)
                    .then(|| crate::support::session_title(&source, about));
                json!({"cwd":source["cwd"],"repo":source["repo"],"branch":source["branch"],"about":about,"title":title})
            });
            if let Some(metadata) = metadata.as_ref().filter(|_| remote["host_id"] == host_id) {
                for key in ["cwd", "repo", "branch", "about", "title"] {
                    if (key != "title" || metadata[key].is_string()) && remote[key] != metadata[key]
                    {
                        remote[key] = metadata[key].clone();
                        changed = true;
                    }
                }
            }
            if let Some(ch) = remote["channels"]
                .get_mut(channel)
                .and_then(Value::as_object_mut)
            {
                if ch.get("listen_mode").and_then(Value::as_str) != Some(mode) {
                    ch.insert("listen_mode".into(), json!(mode));
                    changed = true;
                }
                if ch.get("host_name") != Some(host_name) {
                    ch.insert("host_name".into(), host_name.clone());
                    changed = true;
                }
                if renew {
                    ch.insert("updated_at_ms".into(), json!(now));
                    changed = true;
                }
            }
            if changed {
                if let Ok(saved) = slot.kv_save(id, &remote, Some(revision)) {
                    if let Some(mut metadata) = metadata {
                        if saved["explicit_title"].is_string() {
                            metadata["title"] = Value::Null;
                        }
                        state.sync_agent_metadata(slot, &row, &metadata)?;
                    }
                }
            }
        }
        Ok(true)
    }

    pub(super) fn schedule_probes(&mut self) -> Result<(), String> {
        let mut capacity = self.setup_and_probe_capacity();
        let mut groups = std::collections::BTreeMap::<ProbeEndpoint, Vec<Value>>::new();
        for row in self
            .state
            .active()?
            .into_iter()
            .filter(|row| row["harness"] != "human")
        {
            let pid = registration::endpoint_pid(&row);
            let key = ProbeEndpoint {
                harness: string(&row, "harness").to_owned(),
                session: string(&row, "session_id").to_owned(),
                cwd: string(&row, "cwd").to_owned(),
                pid,
                reported_identity: (!row["process_identity"].is_null())
                    .then(|| row["process_identity"].to_string()),
                observed_start: pid.and_then(crate::support::process_start),
            };
            groups.entry(key).or_default().push(row);
        }
        self.discovery.probes.retain(|key, probe| {
            groups.contains_key(key)
                || probe
                    .worker
                    .as_ref()
                    .is_some_and(|worker| !worker.is_finished())
        });
        // Oldest due groups go first, including groups deferred at capacity.
        let mut groups: Vec<_> = groups.into_iter().collect();
        let now = Instant::now();
        groups.sort_by_key(|(key, _)| {
            self.discovery
                .probes
                .get(key)
                .map_or(now, |probe| probe.due)
        });
        for (key, rows) in groups {
            let bindings: Vec<_> = rows
                .iter()
                .map(|row| -> Result<ProbeBinding, String> {
                    let pending = !self.state.db.query("SELECT 1 FROM local_signals WHERE hub=? AND listener_id=? AND state IN ('RECEIVED','DISPATCHING') LIMIT 1", &[row["hub"].clone(),row["listener_id"].clone()])?.is_empty();
                    Ok(ProbeBinding {
                        hub: string(row, "hub").to_owned(),
                        listener: string(row, "listener_id").to_owned(),
                        generation: row["binding_generation"].as_u64().unwrap_or_default(),
                        owner: string(row, "owner_token").to_owned(),
                        pending,
                    })
                })
                .collect::<Result<_,_>>()?;
            let pid = key.pid;
            let start = key.observed_start.clone();
            let probe = self
                .discovery
                .probes
                .entry(key)
                .or_insert_with(|| EndpointProbe {
                    due: Instant::now(),
                    calm: 0,
                    bindings: Vec::new(),
                    worker: None,
                });
            if probe
                .worker
                .as_ref()
                .is_some_and(|worker| worker.is_finished())
            {
                let observation = probe
                    .worker
                    .take()
                    .and_then(|worker| worker.join().ok().flatten());
                let quiet = observation.is_some();
                if let (Some(activity), Some(observation)) =
                    (&mut self.discovery.session_activity, observation)
                {
                    activity.observe_badge(&observation);
                }
                probe.calm = if quiet {
                    probe.calm.saturating_add(1).min(5)
                } else {
                    0
                };
                probe.due = Instant::now() + Duration::from_secs((1u64 << probe.calm).min(30));
            }
            if bindings != probe.bindings {
                probe.bindings = bindings;
                probe.due = Instant::now();
                probe.calm = 0;
            }
            if capacity == 0 || probe.worker.is_some() || probe.due > Instant::now() {
                continue;
            }
            let Some(plugin) = self
                .access
                .plugins
                .find_by_id(string(&rows[0], "harness"))
                .cloned()
            else {
                continue;
            };
            let state = self.access.state.clone();
            let dir = self.access.config.state_dir.clone();
            let targets: Vec<_> = rows
                .into_iter()
                .filter_map(|row| {
                    self.access
                        .slots
                        .get(string(&row, "hub"))
                        .cloned()
                        .map(|client| (row, client))
                })
                .collect();
            if targets.is_empty() {
                continue;
            }
            probe.worker = Some(spawn_worker(move || {
                let row = &targets[0].0;
                let result = crate::core::receiver::plugin_request(
                    &plugin,
                    &json!({"op":"probe","session_id":row["session_id"],"endpoint_pid":row["endpoint_pid"],"process_identity":row["process_identity"],"cwd":row["cwd"],"state_dir":dir}),
                    None,
                    None,
                );
                let quiet = result
                    .as_ref()
                    .is_ok_and(|result| result["ok"] == true && result["status"] == "alive");
                let result = result.unwrap_or_else(|error| json!({"ok":false,"error":error}));
                let mut observation = None;
                for (row, client) in targets {
                    if crate::core::receiver::apply_observed_probe(
                        &state,
                        &client,
                        &row,
                        &result,
                        pid,
                        start.as_deref(),
                    )
                    .unwrap_or(false)
                        && quiet
                        && observation.is_none()
                    {
                        let mut observed = row;
                        for field in ["badge", "unread_count"] {
                            if let Some(value) = result.get(field) {
                                observed[field] = value.clone();
                            }
                        }
                        observation = Some(observed);
                    }
                }
                wake_daemon();
                observation
            })?);
            capacity -= 1;
        }
        Ok(())
    }
}

impl HubAccess {
    fn refresh_directory_scope(&self, slot: &HubClient) -> Result<(), String> {
        self.directory_flights.refresh(slot)?;
        let registration = self.state.registration_lock(&slot.name)?;
        let _guard = registration
            .lock()
            .map_err(|_| "STATE_ERROR: Registration lock poisoned")?;
        slot.check_current()?;
        // A Human policy write may have advanced the cache while we waited.
        for remote in slot.cached_directory() {
            registration::reconcile_directory_scope(&self.state, slot, &self.host_id, &remote)?;
        }
        Ok(())
    }

    fn poll_management(&self, slot: &HubClient) -> Result<(), String> {
        let local = (|| {
            let registration = self.state.registration_lock(&slot.name)?;
            let _guard = registration
                .lock()
                .map_err(|_| "STATE_ERROR: Registration lock poisoned")?;
            slot.check_current()?;
            let policy = self.reconcile_management_locked(slot);
            let detaches =
                DaemonService::reconcile_unlistened_locked(&self.state, slot, &self.host_id);
            let names = slot.refresh_device_names();
            policy.and(detaches).and(names)
        })();
        let projection = self.refresh_management_projection(slot);
        local.and(projection)
    }
}
