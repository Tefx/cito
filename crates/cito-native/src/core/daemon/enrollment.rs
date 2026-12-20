//! Automatic Human enrollment and durable detach reconciliation.
use super::*;

impl DaemonService {
    pub(in crate::core) fn reconcile_unlistened(
        state: &LocalState,
        client: &HubClient,
        host_id: &str,
    ) -> Result<(), String> {
        // Re-read durable intent under the enrollment lock: an explicit re-enable
        // supersedes any pending detach before this worker can mutate the Hub.
        let registration = state.registration_lock(&client.name)?;
        let _registration = registration
            .lock()
            .map_err(|_| "STATE_ERROR: Registration lock poisoned")?;
        Self::reconcile_unlistened_locked(state, client, host_id)
    }

    pub(super) fn reconcile_unlistened_locked(
        state: &LocalState,
        client: &HubClient,
        host_id: &str,
    ) -> Result<(), String> {
        let mut errors = Vec::new();
        for pending in state.db.query(
            "SELECT listener_id FROM pending_hub_detaches WHERE hub=? ORDER BY listener_id",
            &[json!(client.name)],
        )? {
            let id = string(&pending, "listener_id");
            let result = (|| {
                let target = state.db.read(|db| {
                    crate::core::state::DetachTarget::pending_on(db, &client.name, id)
                })?;
                let Some(target) = target else {
                    state.db.execute("DELETE FROM pending_hub_detaches WHERE hub=?1 AND listener_id=?2 AND NOT EXISTS (SELECT 1 FROM local_listeners WHERE hub=?1 AND listener_id=?2 AND status='UNLISTENED')", &[json!(client.name),json!(id)])?;
                    return Ok(());
                };
                if target
                    .endpoint
                    .as_deref()
                    .is_some_and(|url| url != client.endpoint())
                    || !crate::core::auth::principal_matches(&target.principal, &client.identity)
                {
                    return Ok(());
                }
                Self::reconcile_detach_locked(state, client, host_id, &target)
            })();
            if let Err(error) = result {
                errors.push(format!("{id}: {error}"));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(format!("DETACH_PENDING: {}", errors.join("; ")))
        }
    }

    pub(super) fn reconcile_detach_locked(
        state: &LocalState,
        client: &HubClient,
        host_id: &str,
        target: &crate::core::state::DetachTarget,
    ) -> Result<(), String> {
        if state
            .db
            .read(|db| crate::core::state::DetachTarget::pending_on(db, &target.hub, &target.id))?
            .as_ref()
            != Some(target)
        {
            return Ok(()); // This exact intent has already settled or been superseded.
        }
        let clear = || {
            state.clear_pending_detach_if_current(
                &target.hub,
                &target.id,
                target.generation,
                &target.owner,
            )
        };
        // An opt-out recorded before enrollment has no remote owner to retire.
        if target.generation == 0 || target.owner.is_empty() || target.endpoint.is_none() {
            return clear();
        }
        let row = state
            .listener(&target.hub, &target.id)?
            .ok_or("STATE_ERROR: Missing detach binding")?;
        if client.closed.load(Ordering::Acquire)
            || target.hub != client.name
            || target.endpoint.as_deref() != Some(client.endpoint())
            || !client.matches_endpoint(string(&row, "hub_url"))
            || !crate::core::auth::principal_matches(&target.principal, &client.identity)
            || row["host_id"] != host_id
        {
            return Err("STALE_GENERATION: Detach target authority changed".into());
        }
        let channel = format!("{host_id}:{}", string(&row, "harness"));
        if let Some((remote, _)) = client.kv_get(&target.id)? {
            if crate::core::registration::remote_matches_listener(&remote, &row, &channel)
                && remote["channels"][&channel]["state"] == "ACTIVE"
            {
                detach_channel_expected(client, &target.id, &channel, &row)?;
            }
        }
        clear()
    }

    pub(super) fn sync_local_host_name(&mut self, configured: Option<&str>) -> Result<(), String> {
        if self
            .host_name
            .update(&self.state, &self.host_id, effective_host_name(configured))?
        {
            // Reconsider every active binding on the next poll, without waiting
            // for the lease refresh interval or issuing RPCs from the edit.
            for hub in self.hubs.values_mut() {
                hub.observations
                    .retain(|kind, _| !matches!(kind, HubWorker::Listener(_)));
            }
            wake_daemon();
        }
        Ok(())
    }

    pub(super) fn ensure_human_nodes(&mut self) -> Result<(), String> {
        for (slot_name, client) in self.slots.clone() {
            let registration = self.state.registration_lock(&slot_name)?;
            let _local_guard = if client.local.is_some() {
                let Some(guard) = try_registration(&registration)? else {
                    continue;
                };
                let _ = Self::reconcile_unlistened_locked(&self.state, &client, &self.host_id);
                Some(guard)
            } else {
                None
            };
            if !client.can_schedule_rpc() {
                continue;
            }
            if crate::core::registration::local_node(&self.state, &client, "human", "default")?
                .is_some_and(|r| matches!(r["status"].as_str(), Some("ACTIVE" | "UNLISTENED")))
            {
                continue;
            }
            let args = json!({"about":"Human receiver"});
            let caller = json!({"harness":"human","session_id":"default","cwd":"","title":"Human"});
            if client.local.is_some() {
                match crate::core::registration::register_automatic_human_locked(
                    &self.state,
                    &client,
                    &self.host_id,
                    &self.host_name,
                    &args,
                    &caller,
                ) {
                    // A Hub-wide pause can predate this local profile. Enrollment is
                    // optional; preserving that pause must not reject unrelated settings.
                    Err(error) if error.starts_with("BINDING_REQUIRED:") => {}
                    result => {
                        result?;
                    }
                }
                continue;
            }
            let key = (slot_name, HubWorker::AutoHuman);
            if self.workers.contains_key(&key) {
                continue;
            }
            let state = self.state.clone();
            let host = self.host_id.clone();
            let host_name = self.host_name.clone();
            self.workers.insert(
                key,
                thread::Builder::new()
                    .spawn(move || {
                        let _ = registration::register_automatic_human_with_host_name(
                            &state, &client, &host, &host_name, &args, &caller,
                        );
                    })
                    .map_err(|e| format!("Cannot start Human enrollment: {e}"))?,
            );
        }
        Ok(())
    }
}
