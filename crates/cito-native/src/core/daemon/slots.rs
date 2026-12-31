//! Hub profile reconciliation, authority lifetimes and health observations.
use super::*;
use crate::core::primitives::LOCAL_HUB_URL;
use crate::core::state::ActivityProfile;

// The saved profile outlives the slot. Track its observed incarnation separately
// so even a disabled profile and an edit followed by a revert invalidate old forms.
pub(super) struct ProfileRevision {
    fingerprint: String,
    generation: String,
    retained_binding: (String, Option<String>),
}

fn profile_inventory(raw: &Value) -> String {
    let names = raw["hubs"]
        .as_object()
        .into_iter()
        .flat_map(|profiles| profiles.keys())
        .collect::<Vec<_>>();
    crate::core::identity::hash(
        &json!([
            raw["user"],
            raw["default_hub"],
            raw["defaultHub"],
            raw["hub_order"],
            names
        ])
        .to_string(),
    )
}

fn profile_fingerprint(raw: &Value, name: &str, inventory: &str) -> String {
    crate::core::identity::hash(&json!([inventory, name, raw["hubs"][name]]).to_string())
}

fn jwt_exp(token: &str) -> Option<u64> {
    crate::core::login::unverified_payload(token).ok()?["exp"]
        .as_f64()
        .map(|exp| exp as u64)
}

impl DaemonService {
    pub(super) fn remove_slot(&mut self, name: &str) -> Result<(), String> {
        let closed = self.retire_slot(name);
        self.reconcile_local_channels_active();
        closed
    }

    pub(super) fn hub_control(&self, name: &str) -> Option<&HubControl> {
        self.hub_workers
            .hubs
            .get(name)
            .and_then(|hub| hub.control.as_ref())
    }

    pub(super) fn hub_authority_epoch(&self, name: &str) -> u64 {
        self.hub_control(name)
            .map_or(1, |c| c.authority_epoch.max(1))
    }

    pub(super) fn profile_generation(&self, name: &str) -> Option<String> {
        let revision = self.hub_control(name)?.profile.as_ref()?;
        let instance = self.slots.get(name).map(|slot| slot.authority_id.as_ref());
        Some(crate::core::identity::hash(
            &json!([revision.generation, instance]).to_string(),
        ))
    }

    pub(super) fn check_profile_generation(
        &self,
        action: &Value,
        raw: &Value,
        name: &str,
    ) -> Result<(), String> {
        if let Some(expected) = action.get("expected_profile_generation") {
            if !self
                .hub_control(name)
                .and_then(|c| c.profile.as_ref())
                .is_some_and(|p| {
                    p.fingerprint == profile_fingerprint(raw, name, &profile_inventory(raw))
                        && self
                            .profile_generation(name)
                            .is_some_and(|token| *expected == token)
                })
            {
                return Err(action::STALE_HUB.into());
            }
        }
        Ok(())
    }

    pub(super) fn hub_authority(&self, slot: &HubClient) -> Value {
        json!({"hub":slot.name,"endpoint":slot.endpoint(),"epoch":self.hub_authority_epoch(&slot.name),
            "principal_id":slot.identity["principal_id"],"auth_mode":crate::core::hub::configured_auth_mode(&slot.config),
            "instance":slot.authority_id.as_ref()})
    }

    pub(super) fn hub_authority_matches(&self, slot: &HubClient, expected: &Value) -> bool {
        expected["epoch"] == self.hub_authority_epoch(&slot.name)
            && expected["endpoint"] == slot.endpoint()
            && expected["auth_mode"].as_str()
                == crate::core::hub::configured_auth_mode(&slot.config)
            && expected.get("hub").is_none_or(|hub| *hub == slot.name)
            && expected
                .get("instance")
                .is_none_or(|id| *id == slot.authority_id.as_ref())
            && crate::core::auth::principal_matches(
                string(expected, "principal_id"),
                &slot.identity,
            )
    }

    pub(super) fn hub_control_mut(&mut self, name: &str) -> &mut HubControl {
        self.hub_workers
            .hubs
            .entry(name.to_owned())
            .or_default()
            .control
            .get_or_insert_with(HubControl::default)
    }

    fn hub_issue(&self, name: &str) -> Option<&HubIssue> {
        self.hub_workers.hubs.get(name)?.last_error.as_ref()
    }

    pub(super) fn hub_error(&self, name: &str) -> Option<(&str, bool)> {
        self.hub_issue(name).map(HubIssue::diagnostic)
    }

    fn set_hub_issue(&mut self, name: &str, issue: HubIssue) {
        self.hub_workers
            .hubs
            .entry(name.to_owned())
            .or_default()
            .last_error = Some(issue);
    }

    pub(super) fn set_hub_error(&mut self, name: &str, error: String, transient: bool) {
        self.set_hub_issue(
            name,
            HubIssue::Reported {
                message: error,
                transient,
            },
        );
    }

    pub(super) fn clear_hub_error(&mut self, name: &str) {
        if let Some(hub) = self.hub_workers.hubs.get_mut(name) {
            hub.last_error = None;
            if hub.is_empty() {
                self.hub_workers.hubs.remove(name);
            }
        }
    }

    pub(super) fn refresh_hub_mcp_health(&mut self) {
        for (name, authority, started, reconnect, probe) in
            self.hub_workers.mcp_results.1.try_iter()
        {
            let Some(slot) = self
                .access
                .slots
                .get(&name)
                .filter(|slot| Arc::ptr_eq(&authority, &slot.closed))
            else {
                continue;
            };
            if let HubProbeOutcome::Healthy {
                supports_scoped_reply_grant,
                ..
            } = &probe
            {
                slot.observe_scoped_reply_capability(started, *supports_scoped_reply_grant);
            }
            self.hub_workers
                .hubs
                .entry(name)
                .or_default()
                .record_mcp(McpObservation {
                    started,
                    reconnect,
                    health: HubMcpHealth::from_probe(probe),
                });
        }
        let started = Instant::now();
        for (name, slot) in &self.access.slots {
            if slot.local.is_some() {
                continue;
            }
            let reconnect = slot.reconnect_revision();
            if self
                .hub_workers
                .hubs
                .get(name)
                .and_then(|hub| hub.mcp_health.as_ref())
                .is_some_and(|last| {
                    let ttl = if last.reconnect != reconnect {
                        1
                    } else if last.health.is_none() {
                        5
                    } else {
                        60
                    };
                    started.duration_since(last.started) < Duration::from_secs(ttl)
                })
            {
                continue;
            }
            if let std::collections::hash_map::Entry::Vacant(entry) = self
                .hub_workers
                .workers
                .entry((name.clone(), HubWorker::McpHealth))
            {
                let results = self.hub_workers.mcp_results.0.clone();
                let authority = slot.closed.clone();
                let url = string(&slot.config, "url").to_owned();
                let name = name.clone();
                match spawn_worker(move || {
                    let probe = probe_hub_health(&url, true);
                    let _ = results.send((name, authority, started, reconnect, probe));
                    wake_daemon();
                }) {
                    Ok(worker) => {
                        entry.insert(worker);
                    }
                    Err(error) => eprintln!("cito health probe: {error}"),
                }
            }
        }
    }

    // Reload reconciles channel activity after publishing the replacement, so a
    // same-engine swap does not briefly take the embedded channels offline.
    fn retire_slot(&mut self, name: &str) -> Result<(), String> {
        let slot = self.slots.remove(name);
        let closed = slot.as_ref().map_or(Ok(()), HubClient::close_and_drain);
        let synced = if slot.is_some() {
            self.sync_activity_authorities()
        } else {
            Ok(())
        };
        if let Some(hub) = self.hub_workers.hubs.get_mut(name) {
            hub.channel_inventory = None;
            hub.mcp_health = None;
            hub.observations.clear();
        }
        let workers: Vec<_> = self
            .hub_workers
            .workers
            .keys()
            // Let the bounded health request settle before starting its successor.
            .filter(|(hub, kind)| hub == name && *kind != HubWorker::McpHealth)
            .cloned()
            .collect();
        for key in workers {
            // Retire the old generation without delaying admission of its successor.
            self.hub_workers
                .events
                .extend(self.hub_workers.workers.remove(&key));
        }
        closed.and(synced)
    }

    fn reject_slot_authority(&mut self, name: &str, error: String) -> Result<(), String> {
        self.set_hub_issue(name, HubIssue::ConflictingEndpoint(error));
        self.retire_slot(name)?;
        for row in self.state.db.query(
            "SELECT * FROM local_listeners WHERE hub=? AND status='ACTIVE'",
            &[json!(name)],
        )? {
            self.state
                .fence_listener_for(&row, "fenced_before_dispatch")?;
        }
        Ok(())
    }

    pub(super) fn reconcile_local_channels_active(&self) {
        let active = self.slots.values().any(|slot| slot.local.is_some())
            || self
                .host
                .server
                .as_ref()
                .is_some_and(crate::core::hub::HubServer::is_running);
        self.local.set_channels_active(active);
    }

    pub(super) fn established(slot: &HubClient) -> bool {
        slot.config["authMode"] != "oidc"
            || (slot.identity["oidc"] == true && !string(&slot.identity, "principal_id").is_empty())
    }

    fn activity_profile(slot: &HubClient, saved: Option<&ProfileRevision>) -> ActivityProfile {
        // An offline OIDC identity still scopes retained listeners and incoming mail.
        // It does not grant access to the outgoing ledger or protected bulk actions.
        let principal = string(&slot.identity, "principal_id");
        let owner = (Self::established(slot) && !principal.is_empty()).then_some(principal);
        let endpoint = slot.endpoint().to_owned();
        match owner {
            Some(owner) if slot.config["authMode"] != "oidc" || slot.auth_valid() => {
                ActivityProfile::Established {
                    endpoint,
                    principal: owner.to_owned(),
                }
            }
            _ => ActivityProfile::Retained {
                endpoint,
                principal: owner.map(str::to_owned),
                revision: saved.map_or_else(String::new, |profile| profile.generation.clone()),
            },
        }
    }

    pub(super) fn sync_activity_authorities(&self) -> Result<(), String> {
        let mut profiles: HashMap<_, _> = self
            .hub_workers
            .hubs
            .iter()
            .filter_map(|(name, runtime)| {
                let saved = runtime.control.as_ref()?.profile.as_ref()?;
                let (endpoint, principal) = &saved.retained_binding;
                Some((
                    name.clone(),
                    ActivityProfile::Retained {
                        endpoint: endpoint.clone(),
                        principal: principal.clone(),
                        revision: saved.generation.clone(),
                    },
                ))
            })
            .collect();
        for (name, slot) in self.slots.iter() {
            let saved = self
                .hub_control(name)
                .and_then(|control| control.profile.as_ref());
            profiles.insert(name.clone(), Self::activity_profile(slot, saved));
        }
        self.state.sync_activity_profiles(profiles)
    }

    // Standalone owners can prepare the listener synchronously. Shared
    // dispatchers use reload_current; the poll owner handles listener changes.
    pub fn reload_slots(&mut self) -> Result<(), String> {
        host_server::refresh_host(&Mutex::new(&mut *self))?;
        self.reload_current()
    }

    pub(super) fn reload_current(&mut self) -> Result<(), String> {
        self.reload_slots_with_login(None)
    }

    pub(super) fn reload_slots_with_login(
        &mut self,
        login: Option<(&str, &Value, (String, Value))>,
    ) -> Result<(), String> {
        let result = self.reload_slot_authorities(login);
        // A failed reload may still have published or retired some slots.
        self.sync_activity_authorities()?;
        if result.is_ok() && !self.lifecycle.is_closing() {
            self.refresh_hub_mcp_health();
        }
        self.reconcile_local_channels_active();
        result
    }

    fn sync_hub_binding(&self, name: &str, url: &str) -> Result<(), String> {
        let Ok(endpoint) = canonical_hub_endpoint(url) else {
            return Ok(());
        };
        let slot = self
            .slots
            .get(name)
            .filter(|slot| slot.endpoint() == endpoint);
        if slot.is_some_and(|slot| slot.binding_url() == url) {
            // This slot already admitted the durable rows; all its writers share the spelling.
            return Ok(());
        }
        let binding = self.state.db.transaction(|db| {
            for table in [
                "local_listeners",
                "local_signals",
                "pending_hub_acks",
                "pending_hub_detaches",
            ] {
                let select =
                    format!("SELECT DISTINCT hub_url FROM {table} WHERE hub=? AND hub_url<>?");
                for row in db.query(&select, &[json!(name), json!(url)])? {
                    let raw = string(&row, "hub_url");
                    if canonical_hub_endpoint(raw).as_ref() == Ok(&endpoint) {
                        db.execute(
                            &format!("UPDATE {table} SET hub_url=? WHERE hub=? AND hub_url=?"),
                            &[json!(url), json!(name), json!(raw)],
                        )?;
                    }
                }
            }
            // Writers read the spelling inside their SQLite transaction. Take the
            // lock in that order and hold it past COMMIT before publishing to clones.
            Ok(slot.map(HubClient::lock_binding_url))
        })?;
        if let Some(mut binding) = binding {
            url.clone_into(&mut binding);
        }
        Ok(())
    }

    fn reload_slot_authorities(
        &mut self,
        mut login: Option<(&str, &Value, (String, Value))>,
    ) -> Result<(), String> {
        if self.lifecycle.purge_in_flight() {
            return Err("STATE_ERROR: Local data reset in progress".into());
        }
        if self.lifecycle.is_closing() {
            return Ok(());
        }
        self.setup
            .retired_auth
            .retain(|recovery| !recovery.worker.is_finished());
        let raw = self.raw_config()?;
        let (default, hubs, rest) =
            crate::core::config::try_normalize_existing_config(Some(&raw.to_string()))?;
        let map = raw
            .as_object()
            .ok_or("INVALID_INPUT: Config must be an object")?;
        crate::plugins::validate_saved_profile(&hubs, map)?;
        if let Some(intent) = crate::core::config::pending_hub_rename(map)? {
            self.complete_hub_rename(&raw, intent)?;
        }
        self.config.user = self.global_user(&raw)?;
        self.sync_local_host_name(rest.get("host_name").and_then(Value::as_str))?;
        let host = rest.get("host_hub").unwrap_or(&Value::Null);
        if self.host.draining {
            return Err("UNAVAILABLE: Shared Hub is restarting".into());
        }
        let trust = crate::core::config::HubTrust::from_config(host.get("trust"), false)?;
        for slot in self.slots.values().filter(|slot| slot.local.is_some()) {
            slot.set_route_trust(trust);
        }
        let address = self.host.server.as_ref().map(|server| server.address);
        self.config.default_hub = std::env::var("CITO_HUB")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or(default);
        // Reconcile file edits (including CLI setup while offline) with the same
        // profile-owned tombstones as an interactive rename or repoint.
        self.state.db.transaction(|db| {
            let mut prune = false;
            for row in db.query("SELECT alias,hub_url,route_url,target_hub FROM local_hub_aliases WHERE target_hub IS NOT NULL", &[])? {
                let alias = string(&row, "alias");
                let target = string(&row, "target_hub");
                if hubs.contains_key(alias) {
                    http_actions::retire_reused_aliases(db, alias, alias)?;
                }
                if let Some(mut profile) = hubs.get(target).cloned() {
                    crate::plugins::apply_hub_url_override(target, &self.config.default_hub, &mut profile)?;
                    let url = crate::core::config::configured_hub_url(&profile);
                    let route = string(&row, "route_url");
                    let tombstone = matches!(route, "" | "repointed");
                    let previous = if tombstone { string(&row, "hub_url") } else { route };
                    if canonical_hub_endpoint(url).is_ok() && !same_canonical_hub_endpoint(previous, url) {
                        // A tombstone retained at a blocked key is not evidence of a new repoint.
                        if tombstone && db.query(
                            "SELECT hub_url FROM local_hub_aliases WHERE alias=?1 AND target_hub IS NOT NULL AND target_hub<>?2",
                            &[json!(alias), json!(target)],
                        )?.iter().any(|other| same_canonical_hub_endpoint(string(other, "hub_url"), url)) {
                            continue;
                        }
                        http_actions::repoint_hub_aliases(db, target, target, url)?;
                        prune = true;
                    }
                } else {
                    http_actions::remove_hub_alias_owner(db, target)?;
                    prune = true;
                }
            }
            if prune { http_actions::prune_hub_aliases(db, &hubs, &self.config.default_hub)?; }
            Ok(())
        })?;
        // Only a previously configured profile proves removal. Unconfigured
        // legacy recovery rows are retained; disabled profiles remain configured.
        let removed: Vec<_> = self
            .hub_workers
            .hubs
            .iter()
            .filter(|(name, runtime)| runtime.control.is_some() && !hubs.contains_key(*name))
            .map(|(name, _)| name.clone())
            .collect();
        if !removed.is_empty() {
            let default_hub = self.config.default_hub.clone();
            for name in removed {
                self.purge_hub_state(&name, &hubs, &default_hub)?;
            }
        }
        // Settle non-admissible profiles first: a single file edit can hand a
        // live endpoint to a sibling that sorts before its previous owner.
        let inventory = profile_inventory(&raw);
        let mut candidates = Vec::with_capacity(hubs.len());
        for (name, mut hub) in hubs {
            let file_url = hub["url"].clone();
            crate::plugins::apply_hub_url_override(&name, &self.config.default_hub, &mut hub)?;
            let effective_url = string(&hub, "url");
            let binding_url = file_url
                .as_str()
                .filter(|&url| {
                    url == effective_url || same_canonical_hub_endpoint(url, effective_url)
                })
                .unwrap_or(effective_url);
            if hub["enabled"] == false && self.slots.contains_key(&name) {
                self.retire_slot(&name)?;
            }
            self.sync_hub_binding(&name, binding_url)?;
            // When no slot establishes a subject, the saved endpoint and (for
            // static auth) account still constrain retained listener attribution.
            let owner = (hub["authMode"] != "oidc").then(|| {
                let user = hub["user"].as_str().unwrap_or(&self.config.user);
                format!("none#{}", user.to_ascii_lowercase())
            });
            let retained_binding = (effective_url.to_owned(), owner);
            let control = self
                .hub_workers
                .hubs
                .entry(name.clone())
                .or_default()
                .control
                .get_or_insert_with(HubControl::default);
            let fingerprint = profile_fingerprint(&raw, &name, &inventory);
            if control.profile.as_ref().is_none_or(|p| {
                p.fingerprint != fingerprint || p.retained_binding != retained_binding
            }) {
                control.profile = Some(ProfileRevision {
                    fingerprint,
                    generation: random_uuid_v4(),
                    retained_binding,
                });
            }
            // Profile authority outlives a connected slot. Only a static token
            // in active use is an authority coordinate not already in the DTO.
            let fingerprint = hub["token"]
                .as_str()
                .filter(|_| hub["authMode"] == "token")
                .filter(|token| !token.is_empty())
                .map(crate::core::identity::hash);
            if control.authority_epoch == 0 || control.static_token_hash != fingerprint {
                // A removed and re-created profile must not reuse its old epoch.
                self.hub_workers.last_authority_epoch += 1;
                control.authority_epoch = self.hub_workers.last_authority_epoch;
                control.static_token_hash = fingerprint;
            }
            if hub["enabled"] == false {
                if let Some(attempt) = control.login.take() {
                    attempt.cancelled.store(true, Ordering::SeqCst);
                }
                if matches!(self.hub_issue(&name), Some(HubIssue::UnresolvedEndpoint(_))) {
                    self.clear_hub_error(&name);
                }
                continue;
            }
            if let Err(error) = canonical_hub_endpoint(effective_url) {
                self.set_hub_issue(&name, HubIssue::UnresolvedEndpoint(error));
                self.retire_slot(&name)?;
                continue;
            }
            match host_server::own_host(&self.host.checks, string(&hub, "url"), address) {
                Ok(false) => (),
                Ok(true) => {
                    self.reject_slot_authority(&name, host_hub::OWN_HUB_ERROR.into())?;
                    continue;
                }
                Err(_) => {
                    self.retire_slot(&name)?;
                    continue;
                }
            }
            let binding_override = (binding_url != effective_url).then(|| binding_url.to_owned());
            candidates.push((name, hub, binding_override));
        }
        let mut keep = HashSet::new();
        for (name, hub, binding_override) in candidates {
            let control = self
                .hub_workers
                .hubs
                .get_mut(&name)
                .and_then(|h| h.control.as_mut())
                .expect("configured candidate has authority control");
            // Trust is receiver policy, not a transport or credential generation.
            // Keep the published config current without replacing the stream.
            if let Some(slot) = self.access.slots.get_mut(&name) {
                if slot.config != hub
                    && same_effective_hub_config_ignoring_trust(&slot.config, &hub)
                {
                    if slot.config["trust"] != hub["trust"] && slot.local.is_none() {
                        slot.set_route_trust(crate::core::config::HubTrust::from_config(
                            hub.get("trust"),
                            false,
                        )?);
                    }
                    slot.config = hub.clone();
                }
            }
            if let Some(pending) = control
                .recovery
                .as_mut()
                .filter(|pending| same_effective_hub_config_ignoring_trust(&pending.config, &hub))
            {
                pending.config = hub.clone();
            }
            let access = &self.access;
            let old_slot = access.slots.get(&name);
            let same_config = |old: &HubClient| same_effective_hub_config(&old.config, &hub);
            let published_login = if login.as_ref().is_some_and(|(target, profile, _)| {
                *target == name && same_profile_authority(profile, &hub)
            }) {
                login.take().map(|(_, _, credentials)| Ok(credentials))
            } else {
                None
            };
            if published_login.is_none()
                && control.login.is_some()
                && old_slot.is_none_or(same_config)
            {
                keep.insert(name);
                continue;
            }
            let auth = string(&hub, "authMode");
            let user = match &hub["user"] {
                Value::Null => access.config.user.clone(),
                Value::String(user) if crate::core::primitives::validate_user(user) => {
                    user.to_ascii_lowercase()
                }
                _ => return Err(format!("Invalid user for hub {name}")),
            };
            keep.insert(name.clone());
            let rejection = old_slot
                .filter(|old| same_config(old))
                .and_then(HubClient::rejection);
            let rejected_hash = rejection.as_ref().map(|r| r.hash.clone());
            let mut recovered = published_login;
            if let Some(pending) = control.recovery.take() {
                if recovered.is_some()
                    || !same_effective_hub_config(&pending.config, &hub)
                    || pending.rejected != rejected_hash
                {
                    pending.cancelled.store(true, Ordering::SeqCst);
                    self.setup.retired_auth.push(pending);
                } else if pending.worker.is_finished() {
                    recovered = Some(pending.worker.join().unwrap_or_else(|_| {
                        Err("AUTH_UNAVAILABLE: recovery worker panicked".into())
                    }));
                } else {
                    control.recovery = Some(pending);
                    if old_slot.is_some_and(|old| {
                        same_config(old)
                            && rejected_hash.is_none()
                            && old.expires_at() > now_ms() / 1000
                    }) {
                        continue;
                    }
                }
            }
            if recovered.is_none()
                && old_slot.is_some_and(|old| {
                    let expires_at = old.expires_at();
                    same_config(old)
                        && (auth == "oidc" || string(&old.identity, "owner_user") == user)
                        && (auth != "oidc"
                            || (control.auth_retry_at > now_ms()
                                && (expires_at == 0
                                    || (rejected_hash.is_none() && expires_at > now_ms() / 1000)))
                            || (rejected_hash.is_none() && expires_at > now_ms() / 1000 + 30))
                })
            {
                continue;
            }
            let mut client = HubClient::new(
                name.clone(),
                hub.clone(),
                &user,
                if hub["url"] == LOCAL_HUB_URL {
                    Some(self.local.clone())
                } else {
                    None
                },
            );
            if let Some(url) = binding_override {
                *client.lock_binding_url() = url;
            }
            let previous = old_slot.cloned();
            let mut retired_rows = Vec::new();
            if let Some(old) = &previous {
                let changed = old.endpoint() != client.endpoint()
                    || (auth != "oidc"
                        && !crate::core::auth::principal_ids_equal(
                            string(&old.identity, "principal_id"),
                            &format!("none#{user}"),
                        ));
                if changed {
                    for row in access
                        .state
                        .active()?
                        .into_iter()
                        .filter(|r| r["hub"] == name)
                    {
                        if old.local.is_some() {
                            let channel = format!("{}:{}", access.host_id, string(&row, "harness"));
                            let _ = detach_channel_expected(
                                old,
                                string(&row, "listener_id"),
                                &channel,
                                &row,
                            );
                        } else {
                            retired_rows.push(row.clone());
                        }
                        access
                            .state
                            .fence_listener_for(&row, "fenced_before_dispatch")?;
                    }
                }
            }
            if client.local.is_some() {
                client.set_route_trust(crate::core::config::HubTrust::from_config(
                    host.get("trust"),
                    false,
                )?);
            }
            if auth == "oidc" {
                if recovered.is_none() && control.recovery.is_none() && control.login.is_none() {
                    let dir = self.access.config.state_dir.clone();
                    let hub_name = name.clone();
                    let config_path = self.access.config.config_path.clone();
                    let config = hub.clone();
                    let rejected = rejected_hash.clone();
                    let cancelled = Arc::new(crate::core::login::Cancellation::default());
                    let cancel = cancelled.clone();
                    let worker = spawn_worker(move || {
                        crate::core::login::recover_cancellable(
                            (&dir, &config_path),
                            &hub_name,
                            &config,
                            rejected.as_deref(),
                            false,
                            false,
                            (
                                &|| {
                                    cancel.load(Ordering::SeqCst)
                                        || shutdown_requested()
                                        || !http_actions::login_authority_current(
                                            &config_path,
                                            &hub_name,
                                            &config,
                                        )
                                },
                                Some(cancel.fd()?),
                            ),
                        )
                    });
                    match worker {
                        Ok(worker) => {
                            control.recovery = Some(OidcRecovery {
                                config: hub.clone(),
                                rejected: rejected_hash.clone(),
                                cancelled,
                                worker,
                            })
                        }
                        Err(error) => recovered = Some(Err(error)),
                    }
                }
                let failed = recovered.as_ref().is_some_and(|result| result.is_err());
                let retry_delay = if failed {
                    control.backoff.failed().as_millis() as u64
                } else {
                    1000
                };
                // A background refresh cannot revoke an unexpired, accepted credential.
                if recovered.as_ref().is_none_or(|result| result.is_err())
                    && rejected_hash.is_none()
                    && previous.as_ref().is_some_and(|old| {
                        same_config(old) && old.expires_at() > now_ms() / 1000 && old.has_bearer()
                    })
                {
                    control.auth_retry_at = now_ms() + retry_delay;
                    continue;
                }
                match recovered.unwrap_or_else(|| Err("AUTH_UNAVAILABLE: recovery pending".into()))
                {
                    Ok((token, identity)) => {
                        control.backoff.reset();
                        control.auth_retry_at = 0;
                        let expires_at = jwt_exp(&token).unwrap_or(0);
                        client.set_credentials(Some(token), expires_at);
                        client.identity = identity;
                    }
                    Err(_) => {
                        control.auth_retry_at = now_ms() + retry_delay;
                        client.clear_credentials(rejection)?;
                        if let Some(identity) = crate::core::login::offline_identity(
                            &self.config.state_dir,
                            &name,
                            &hub,
                        ) {
                            client.identity = identity;
                        }
                        // A retry with the same signed-out identity is not a
                        // slot change. Keep its public health probe and result.
                        if previous.as_ref().is_some_and(|old| {
                            same_config(old)
                                && !old.closed.load(Ordering::Acquire)
                                && !old.has_bearer()
                                && old.identity == client.identity
                        }) {
                            continue;
                        }
                    }
                }
            }
            // Retained slots already passed admission; check newly resolved identities
            // before publishing a replacement or starting its event stream.
            // An OIDC client starts with the static user's placeholder identity.
            // Both sides of a collision must have an established principal.
            if let Some(endpoint) =
                host_hub::remote_endpoint(&hub).filter(|_| Self::established(&client))
            {
                if let Some(existing) = self.slots.values().find(|slot| {
                    slot.name != name
                        && Self::established(slot)
                        && host_hub::remote_endpoint(&slot.config).as_ref() == Some(&endpoint)
                        && crate::core::auth::principal_ids_equal(
                            string(&slot.identity, "principal_id"),
                            string(&client.identity, "principal_id"),
                        )
                }) {
                    self.reject_slot_authority(
                        &name,
                        host_hub::duplicate_hub_error(&existing.name),
                    )?;
                    continue;
                }
            }
            // A formerly suppressed slot has recovered. Preserve unrelated
            // diagnostics from rejected edits on disabled or disconnected hubs.
            if previous.is_none()
                && matches!(
                    self.hub_issue(&name),
                    Some(HubIssue::UnresolvedEndpoint(_) | HubIssue::ConflictingEndpoint(_))
                )
            {
                self.clear_hub_error(&name);
            }
            let now = now_ms() / 1000;
            let same_authority = previous.as_ref().filter(|old| {
                !old.closed.load(Ordering::Acquire)
                    && same_profile_authority(&old.config, &client.config)
                    && Self::established(old)
                    && Self::established(&client)
                    && crate::core::auth::principal_ids_equal(
                        string(&old.identity, "principal_id"),
                        string(&client.identity, "principal_id"),
                    )
            });
            let retained = same_authority.is_some_and(|old| {
                if auth == "oidc" {
                    rejected_hash.is_none()
                        && old.auth_valid()
                        && old.expires_at() > now
                        && client.expires_at() > now
                } else {
                    old.config["token"].as_str() == client.config["token"].as_str()
                }
            });
            if let Some(old) = previous.as_ref().filter(|_| retained) {
                client.inherit_authority(old);
                if let Some(runtime) = self.hub_workers.hubs.get_mut(&name).filter(|_| {
                    (old.config["autoListen"] == true) != (client.config["autoListen"] == true)
                }) {
                    runtime.observations.remove(&HubWorker::Management);
                }
            } else {
                if let Some(old) = same_authority.filter(|_| auth == "oidc") {
                    client.carry_rpc_observation(old);
                }
                // A failed fence must leave the replacement eligible for retry.
                self.retire_slot(&name)?;
            }
            // Cleanup uses the old profile and channel token. Tie cancellation to
            // the replacement's lifetime so a further switch or shutdown reaps it.
            if let Some(mut cleanup) = previous.clone().filter(|_| !retired_rows.is_empty()) {
                cleanup.closed = client.closed.clone();
                cleanup.commit_gate = client.commit_gate.clone();
                let host = self.host_id.clone();
                match spawn_worker(move || {
                    for row in retired_rows {
                        if cleanup.closed.load(Ordering::Acquire) {
                            break;
                        }
                        let channel = format!("{host}:{}", string(&row, "harness"));
                        let _ = detach_channel_expected(
                            &cleanup,
                            string(&row, "listener_id"),
                            &channel,
                            &row,
                        );
                    }
                }) {
                    Ok(worker) => self.hub_workers.events.push(worker),
                    Err(error) => eprintln!("cito retired binding cleanup: {error}"),
                }
            }
            // Retirement drained old commits before this query. Retained slots
            // still share the same live authority and commit fence.
            // Disabled profiles have no previous slot. Durable binding identity must
            // still be checked before any receiver can use the replacement client.
            let activity_profile = Self::activity_profile(&client, None);
            for row in self.state.db.query(
                "SELECT * FROM local_listeners WHERE hub=? AND status != 'FENCED_INACTIVE'",
                &[json!(name)],
            )? {
                let changed = if row["hub_url"].is_null() {
                    !activity_profile.matches_principal(string(&row, "principal_id"))
                } else {
                    !activity_profile.matches(&row)
                };
                if changed {
                    self.state
                        .fence_listener_for(&row, "fenced_before_dispatch")?;
                } else if row["hub_url"].is_null() {
                    // Legacy bindings predate URL persistence; record the first known profile.
                    self.state.db.execute("UPDATE local_listeners SET hub_url=? WHERE hub=? AND listener_id=? AND hub_url IS NULL", &[json!(client.binding_url()),row["hub"].clone(),row["listener_id"].clone()])?;
                }
            }
            if !retained && client.can_schedule_rpc() {
                if let Some(events) = client.start_events() {
                    self.hub_workers.events.push(events);
                }
            }
            self.slots.insert(name.clone(), client);
        }
        for (name, runtime) in &mut self.hub_workers.hubs {
            if keep.contains(name) {
                continue;
            }
            if let Some(pending) = runtime.control.as_mut().and_then(|c| c.recovery.take()) {
                pending.cancelled.store(true, Ordering::SeqCst);
                self.setup.retired_auth.push(pending);
            }
        }
        if self
            .companion
            .active_settings_hub
            .as_ref()
            .is_some_and(|hub| self.hub_control(hub).is_none())
        {
            self.companion.active_settings_hub = None;
        }
        self.ensure_human_nodes()
    }
}
