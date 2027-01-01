//! Discovery demand, available sessions and automatic enrollment policy.
use super::*;
use crate::core::{primitives::LOCAL_HUB_URL, registration, state::endpoint_takeover_allowed};

fn dead_active_endpoint(prior: &Value, candidate: &Value) -> bool {
    prior["status"] == "ACTIVE"
        && prior["user_stopped"] != 1
        && endpoint_takeover_allowed(prior, candidate)
}

fn control_ready(slot: &HubClient) -> bool {
    slot.management.lock().is_ok_and(|cache| {
        cache
            .ready
            .is_some_and(|seen| seen == slot.event_revision())
    })
}

impl DaemonService {
    pub(super) fn normalized_hub_profile(
        &self,
        raw: &Value,
        hub: &str,
    ) -> Result<Option<Value>, String> {
        let (_, mut hubs, _) =
            crate::core::config::try_normalize_existing_config(Some(&raw.to_string()))?;
        hubs.remove(hub)
            .map(|mut profile| {
                crate::plugins::apply_hub_url_override(
                    hub,
                    &self.config.default_hub,
                    &mut profile,
                )?;
                Ok(profile)
            })
            .transpose()
    }

    pub(super) fn auto_listen_profile(&self, hub: &str) -> Result<Value, String> {
        match self.slot(hub) {
            Ok(slot) => Ok(slot.config.clone()),
            Err(_) => self
                .normalized_hub_profile(&self.raw_config()?, hub)?
                .ok_or_else(|| format!("INVALID_INPUT: Unknown hub: {hub}")),
        }
    }

    pub(super) fn stop_discovery(&mut self, hub: &str) {
        self.hub_control_mut(hub)
            .discovery_stop
            .fetch_max(now_ms(), Ordering::Release);
    }

    // Bulk stop already owns every retirement. Publish policy without also
    // running the single-toggle projection over the same listeners.
    pub(super) fn publish_auto_listen_locked(
        &mut self,
        hub: &str,
        enabled: bool,
        expected: &Value,
    ) -> Result<Result<(), crate::support::AtomicWriteError>, String> {
        // Compare before changing the shape of the implicit local profile.
        let publication = self.mutate_config_checked(
            |v| {
                if self.normalized_hub_profile(v, hub)?.as_ref() != Some(expected) {
                    return Err("STALE_GENERATION: Hub configuration changed; retry".into());
                }
                if v["hubs"][hub].is_null() && hub == "local" {
                    v["hubs"][hub] = json!({"url":LOCAL_HUB_URL});
                }
                v["hubs"][hub]["autoListen"] = json!(enabled);
                Ok(())
            },
            |_| {
                // Stage the authority-bound CAS before publishing either local action.
                if let Some(slot) = self.slots.get(hub) {
                    self.queue_device_policy(slot, enabled)?;
                }
                Ok(())
            },
        )?;
        if let Some(slot) = self.slots.get_mut(hub) {
            slot.config["autoListen"] = json!(enabled);
        }
        if !enabled {
            self.stop_discovery(hub);
        }
        // Directory demand and pending device-policy replay are independent.
        if let Some(runtime) = self.hub_workers.hubs.get_mut(hub) {
            runtime.observations.remove(&HubWorker::Management);
        }
        Ok(publication)
    }

    pub(super) fn set_auto_listen_locked(
        &mut self,
        hub: &str,
        enabled: bool,
        expected: &Value,
        detaches: &mut mcp::Detaches,
    ) -> Result<Value, String> {
        let publication = self.publish_auto_listen_locked(hub, enabled, expected)?;
        self.hub_workers
            .hubs
            .entry(hub.into())
            .or_default()
            .observations
            .remove(&HubWorker::Directory);
        wake_daemon();
        super::http_actions::settle_publication(publication, || {
            if !enabled {
                return self.retire_auto_listeners(hub, detaches);
            }
            if let Some(activity) = self.discovery.session_activity.as_mut() {
                for plugin in self.access.plugins.agent_plugins() {
                    activity.mark_stale(&plugin.id);
                }
                activity.refresh_discovery();
            }
            Ok(())
        })
    }

    pub(super) fn retire_auto_listeners(
        &self,
        hub: &str,
        detaches: &mut mcp::Detaches,
    ) -> Result<(), String> {
        let mut errors = Vec::new();
        for row in
            self.state.active()?.into_iter().filter(|r| {
                r["hub"] == hub && r["harness"] != "human" && r["listen_mode"] == "auto"
            })
        {
            if let Err(error) =
                detaches.retire(self, hub, string(&row, "listener_id"), "auto_disabled")
            {
                errors.push(error);
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(format!("DETACH_PENDING: {}", errors.join("; ")))
        }
    }

    /// Reconcile source activity independently of discovery scans and Hub heartbeats.
    pub(super) fn auto_listen(&mut self) -> Result<(), String> {
        use crate::core::state::{activity_revision, qualifying_activity};
        use crate::plugins::AutoListenMode;
        let candidates: Vec<Value> = self
            .discovery
            .session_activity
            .as_ref()
            .map(|a| a.candidates().collect())
            .unwrap_or_default();
        for row in self
            .state
            .active()?
            .into_iter()
            .filter(|r| r["harness"] != "human")
        {
            if let Some((revision, at)) = candidates
                .iter()
                .find(|c| c["harness"] == row["harness"] && c["session_id"] == row["session_id"])
                .and_then(qualifying_activity)
                .filter(|(revision, _)| {
                    activity_revision(&row, "last_activity_revision")
                        .is_none_or(|old| *revision > old)
                })
            {
                self.state.db.execute("UPDATE local_listeners SET last_activity_revision=?,last_activity_at_ms=MAX(COALESCE(last_activity_at_ms,0),?) WHERE hub=? AND listener_id=? AND status='ACTIVE'", &[json!(revision.to_string()),json!(at.min(now_ms())),row["hub"].clone(),row["listener_id"].clone()])?;
            }
        }
        // Retirement and dispatch claims share the registration and SQLite locks.
        for row in self
            .state
            .active()?
            .into_iter()
            .filter(|r| r["harness"] != "human" && r["listen_mode"] == "auto")
        {
            let Some(timeout) = self
                .plugins
                .find_by_id(string(&row, "harness"))
                .and_then(|p| p.auto_listen.idle_timeout_ms)
            else {
                continue;
            };
            let hub = string(&row, "hub");
            let lock = self.state.registration_lock(hub)?;
            let Some(_guard) = try_registration(&lock)? else {
                continue;
            };
            let retired = self.state.db.transaction(|c| {
                let now = now_ms();
                let changed = c.execute("UPDATE local_listeners SET status='UNLISTENED',retirement_reason='idle',retired_activity_revision=last_activity_revision,updated_at=?1 WHERE hub=?2 AND listener_id=?3 AND status='ACTIVE' AND listen_mode='auto' AND ?1-COALESCE(last_activity_at_ms,?1)>?4 AND lease_until_ms<=?1 AND NOT EXISTS(SELECT 1 FROM local_signals s WHERE s.hub=?2 AND s.listener_id=?3 AND (((s.state IN ('RECEIVED','DISPATCHING') AND s.held_reason IS NULL OR s.state='STORED_PASSIVE' AND COALESCE(s.held_reason,'') IN ('','driver_unavailable') AND s.binding_generation=local_listeners.binding_generation AND s.hub_url=local_listeners.hub_url AND COALESCE(s.batch_expires_at_ms,s.expires_at_ms)>?1) AND s.acknowledged_at_ms IS NULL AND s.expires_at_ms>?1) OR s.delivered_at_ms+300000>?1))", &[json!(now),json!(hub),row["listener_id"].clone(),json!(timeout)])?;
                if changed > 0 {
                    c.execute("INSERT INTO pending_hub_detaches(hub,listener_id,hub_url) VALUES(?,?,?) ON CONFLICT(hub,listener_id) DO UPDATE SET hub_url=excluded.hub_url", &[json!(hub),row["listener_id"].clone(),row["hub_url"].clone()])?;
                    crate::core::state::reconcile_wake_retry(c, hub, string(&row, "listener_id"))?;
                }
                Ok(changed > 0)
            })?;
            if retired {
                self.state.invalidate_discovery(string(&row, "harness"))?;
                if let Ok(slot) = self.slot(hub) {
                    if slot.local.is_some() {
                        Self::reconcile_unlistened_locked(&self.state, slot, &self.host_id)?;
                    } else {
                        // The directory worker drains remote detaches outside the service mutex.
                        if let Some(runtime) = self.hub_workers.hubs.get_mut(hub) {
                            runtime.observations.remove(&HubWorker::Directory);
                        }
                    }
                }
            }
        }
        let mut stale = HashSet::new();
        let mut remote = HashMap::<String, Vec<(Value, Value)>>::new();
        let mut admission = HashMap::new();
        for candidate in candidates {
            let harness = string(&candidate, "harness");
            let Some(plugin) = self.plugins.find_by_id(harness) else {
                continue;
            };
            if self
                .setup
                .inspections
                .get(harness)
                .is_none_or(|e| e.worker.is_some())
                || !matches!(self.inspect_setup(plugin), Some(Ok((_, true, _))))
                || candidate["needs_reload"] == true
            {
                continue;
            }
            let endpoint_alive = candidate["endpoint_pid"]
                .as_u64()
                .and_then(|p| u32::try_from(p).ok())
                .is_some_and(crate::support::alive);
            if (plugin.auto_listen.mode == AutoListenMode::Endpoint
                || candidate["endpoint_pid"].is_number())
                && !endpoint_alive
            {
                continue;
            }
            for (hub, slot) in &self.slots {
                if slot.connection_status() != "connected"
                    || self.hub_control(hub).is_some_and(|control| {
                        !discovered_after_stop(&candidate, &control.discovery_stop)
                    })
                {
                    continue;
                }
                let Some(device_auto_listen) = *admission.entry(hub).or_insert_with(|| {
                    if slot.local.is_some() {
                        // Embedded calls need no network worker. Refuse a new
                        // enrollment until the background worker has replayed
                        // the latest bulk stop, even before the hint is read.
                        let Ok(device) =
                            slot.rpc("device_control_get", &json!({"host_id":self.host_id}))
                        else {
                            return None;
                        };
                        let applied = slot
                            .management
                            .lock()
                            .ok()
                            .and_then(|cache| cache.applied_revision)
                            .unwrap_or(0);
                        device["stop_all_revision"]
                            .as_i64()
                            .filter(|stop| *stop <= applied)
                            .map(|_| device["desired_auto_listen"] != false)
                    } else {
                        // The remote Hub authorizes each attachment write.
                        control_ready(slot).then_some(true)
                    }
                }) else {
                    continue;
                };
                let prior = registration::local_node(
                    &self.state,
                    slot,
                    harness,
                    string(&candidate, "session_id"),
                )?;
                let takeover = prior
                    .as_ref()
                    .filter(|r| dead_active_endpoint(r, &candidate));
                if takeover.is_none()
                    && prior
                        .as_ref()
                        .is_some_and(|r| r["status"] == "ACTIVE" || r["user_stopped"] == 1)
                {
                    continue;
                }
                if prior.as_ref().is_some_and(|r| {
                    r["retirement_reason"] == "idle"
                        && !qualifying_activity(&candidate).is_some_and(|(revision, _)| {
                            activity_revision(r, "retired_activity_revision")
                                .is_none_or(|old| revision > old)
                        })
                }) {
                    continue;
                }
                let restoring = takeover.is_some()
                    || prior.as_ref().is_some_and(|r| {
                        matches!(
                            r["retirement_reason"].as_str(),
                            Some("hard_exit" | "disconnected")
                        )
                    });
                let manual =
                    restoring && prior.as_ref().is_some_and(|r| r["listen_mode"] == "manual");
                // Auto-Listen gates ambient enrollment, not recovery of a pin.
                // The bulk-stop fence above still applies to both paths.
                if !manual && (!device_auto_listen || slot.config["autoListen"] != true) {
                    continue;
                }
                if restoring
                    && !manual
                    && plugin.auto_listen.idle_timeout_ms.is_some_and(|ttl| {
                        prior
                            .as_ref()
                            .and_then(|r| r["last_activity_at_ms"].as_u64())
                            .is_some_and(|at| now_ms().saturating_sub(at) > ttl)
                    })
                {
                    let advanced = qualifying_activity(&candidate).is_some_and(|(revision, at)| {
                        now_ms().saturating_sub(at)
                            <= plugin.auto_listen.recent_window_ms.unwrap_or(900_000)
                            && prior
                                .as_ref()
                                .and_then(|r| activity_revision(r, "last_activity_revision"))
                                .is_none_or(|old| revision > old)
                    });
                    if !advanced {
                        continue;
                    }
                }
                if plugin.auto_listen.mode == AutoListenMode::Activity && !manual {
                    let fresh = qualifying_activity(&candidate).is_some_and(|(revision, at)| {
                        now_ms().saturating_sub(at)
                            <= plugin.auto_listen.recent_window_ms.unwrap_or(900_000)
                            && prior
                                .as_ref()
                                .and_then(|r| activity_revision(r, "retired_activity_revision"))
                                .is_none_or(|old| revision > old)
                    });
                    let unexpired = restoring
                        && prior
                            .as_ref()
                            .and_then(|r| r["last_activity_at_ms"].as_u64())
                            .is_some_and(|at| {
                                plugin
                                    .auto_listen
                                    .idle_timeout_ms
                                    .is_none_or(|ttl| now_ms().saturating_sub(at) <= ttl)
                            });
                    if !fresh && !unexpired {
                        continue;
                    }
                }
                let title = string(&candidate, "title");
                let about = prior
                    .as_ref()
                    .filter(|row| {
                        restoring && (takeover.is_some() || manual || row["about"] != row["title"])
                    })
                    .map(|row| string(row, "about"))
                    .filter(|about| !about.trim().is_empty())
                    .or_else(|| {
                        candidate["about"].as_str().filter(|s| {
                            !s.trim().is_empty()
                                && s.trim() != title.trim()
                                && s.chars().count() <= 500
                        })
                    })
                    .unwrap_or_else(|| {
                        let fallback = mcp::default_session_title(&candidate, "");
                        if fallback.is_empty() {
                            "Session"
                        } else {
                            fallback
                        }
                    });
                let mut args = json!({"about":about,"discovered_at":candidate["discovered_at"],"_auto":true,"_restore":restoring,"_expected_revision":candidate["discovery_revision"]});
                if let Some(row) = takeover {
                    args["_takeover_binding"] = registration::binding_stamp(Some(row));
                }
                {
                    // Pass the resolved about to the same registration path as MCP Listen.
                    let caller = candidate.clone();
                    if slot.local.is_none() {
                        remote.entry(hub.clone()).or_default().push((args, caller));
                    } else {
                        let lock = self.state.registration_lock(hub)?;
                        let Some(_guard) = try_registration(&lock)? else {
                            continue;
                        };
                        match crate::core::registration::register_endpoint_locked(
                            &self.state,
                            slot,
                            &self.host_id,
                            &self.host_name,
                            &args,
                            &caller,
                        ) {
                            Ok(result) => {
                                if let Some(warning) = result["warning"].as_str() {
                                    eprintln!("cito auto-listen {hub}: {warning}");
                                }
                                Self::reconcile_unlistened_locked(
                                    &self.state,
                                    slot,
                                    &self.host_id,
                                )?;
                                let _ = slot.directory();
                            }
                            Err(error) if error.starts_with("STALE_DISCOVERY") => {
                                stale.insert(harness.to_owned());
                            }
                            Err(error) => eprintln!("cito auto-listen {hub}: {error}"),
                        }
                    }
                }
            }
        }
        for (hub, jobs) in remote {
            let key = (hub.clone(), HubWorker::AutoAgent);
            if self
                .hub_workers
                .workers
                .get(&key)
                .is_some_and(|w| !w.is_finished())
            {
                continue;
            }
            let slot = self.slot(&hub)?.clone();
            let state = self.state.clone();
            let host = self.host_id.clone();
            let host_name = self.host_name.clone();
            let stop = self.hub_control_mut(&hub).discovery_stop.clone();
            let lock = state.registration_lock(&hub)?;
            self.hub_workers.workers.insert(
                key,
                thread::Builder::new()
                    .spawn(move || {
                        for (args, caller) in jobs {
                            let Ok(_guard) = lock.lock() else { break };
                            if slot.closed.load(Ordering::SeqCst) {
                                break;
                            }
                            if !control_ready(&slot) || !discovered_after_stop(&args, &stop) {
                                continue;
                            }
                            if let Err(error) = crate::core::registration::register_endpoint_locked(
                                &state, &slot, &host, &host_name, &args, &caller,
                            )
                            .map(|result| {
                                if let Some(warning) = result["warning"].as_str() {
                                    eprintln!("cito auto-listen {hub}: {warning}");
                                }
                            }) {
                                if error.starts_with("STALE_DISCOVERY") {
                                    let _ = state.invalidate_discovery(string(&caller, "harness"));
                                } else {
                                    eprintln!("cito auto-listen {hub}: {error}");
                                }
                            }
                        }
                    })
                    .map_err(|e| format!("Cannot start Auto-Listen worker: {e}"))?,
            );
        }
        if let Some(activity) = self.discovery.session_activity.as_mut() {
            for harness in stale {
                activity.mark_stale(&harness);
            }
        }
        Ok(())
    }

    /// Give fast providers a bounded first-render opportunity. Workers retain
    /// ownership after the deadline and are reaped by the regular poll path.
    pub(super) fn update_discovery_demand(&mut self) {
        let configured: HashSet<String> = self
            .plugins
            .agent_plugins()
            .into_iter()
            .filter(|plugin| {
                self.setup
                    .inspections
                    .get(&plugin.id)
                    .is_some_and(|e| e.worker.is_none())
                    && matches!(self.inspect_setup(plugin), Some(Ok((_, true, _))))
            })
            .map(|plugin| plugin.id.clone())
            .collect();
        let background = self.companion.menu_open
            || self.companion.directory_is_open()
            || self.companion.active_settings_hub.is_some()
            || self
                .slots
                .iter()
                .any(|(hub, slot)| slot.config["autoListen"] == true || self.state.db.query(
                    "SELECT harness FROM local_listeners WHERE hub=? AND status='UNLISTENED' AND user_stopped=0 AND listen_mode='manual' AND retirement_reason='hard_exit'",
                    &[json!(hub)],
                ).is_ok_and(|rows| rows.iter().any(|row| configured.contains(string(row, "harness")))));
        if let Some(activity) = self.discovery.session_activity.as_mut() {
            activity.discovery_demand(background, configured);
        }
    }

    pub(super) fn refresh_available(&mut self) -> Result<(), String> {
        self.refresh_available_until(Instant::now() + Duration::from_millis(1500))
    }

    pub(super) fn refresh_initial_setup_until(&mut self, deadline: Instant) {
        // A first snapshot shares its discovery deadline with the initial inspection.
        let completion = self.setup.completion.clone();
        loop {
            let before = *completion.0.lock().unwrap_or_else(|e| e.into_inner());
            self.refresh_setup_inspections();
            if !self
                .setup
                .inspections
                .values()
                .any(|e| e.generation == 0 && e.worker.is_some())
                || Instant::now() >= deadline
                || shutdown_requested()
            {
                return;
            }
            let revision = completion.0.lock().unwrap_or_else(|e| e.into_inner());
            let _ = completion
                .1
                .wait_timeout_while(
                    revision,
                    deadline.saturating_duration_since(Instant::now()),
                    |v| *v == before,
                )
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    pub(super) fn refresh_available_until(&mut self, deadline: Instant) -> Result<(), String> {
        self.refresh_initial_setup_until(deadline);
        self.update_discovery_demand();
        let live = self.live_receivers()?;
        if let Some(activity) = self.discovery.session_activity.as_mut() {
            activity.refresh_discovery();
            loop {
                let observed = activity.completion_revision();
                if activity.tick(&self.access.state, &live)? {
                    self.discovery.revision = self.discovery.revision.wrapping_add(1);
                }
                if !activity.discovery_pending()
                    || Instant::now() >= deadline
                    || shutdown_requested()
                {
                    break;
                }
                activity.wait_for_completion(observed, deadline);
            }
        }
        self.auto_listen()
    }
}
