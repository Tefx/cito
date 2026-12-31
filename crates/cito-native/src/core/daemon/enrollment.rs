//! Automatic Human enrollment and durable detach reconciliation.
use super::*;
use crate::core::primitives::LOCAL_HUB_URL;

use crate::core::config::hub_enabled;
use crate::core::http_boundary::ErrorCode;
use crate::core::management::{DeviceAction, DeviceCommand, ExecutionStatus};
use crate::core::{ControlCommand, ResolvedTarget, SettlementStatus};
use ureq::serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
#[serde(crate = "ureq::serde")]
struct ApprovalView {
    settlement: SettlementStatus,
    command: ControlCommand,
    target: ResolvedTarget,
    consequence: String,
    reason: Option<String>,
    requester_title: Option<String>,
    requester_listener_id: Option<String>,
    requester_host_id: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(crate = "ureq::serde")]
struct Enrollment {
    listener_id: String,
    stamp: String,
}

#[derive(Deserialize, Serialize)]
#[serde(crate = "ureq::serde")]
pub(super) struct DeviceStatus {
    host_id: String,
    desired_auto_listen: Option<bool>,
    desired_revision: i64,
    stop_all_revision: i64,
    enrollment_cutoff: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    device_incarnation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    affected_enrollments: Option<Vec<Enrollment>>,
    reported_auto_listen: Option<bool>,
    applied_revision: i64,
    attempted_revision: i64,
    last_error: Option<String>,
    supports_remote_management: bool,
    #[serde(default)]
    pub(super) supports_policy_cas: bool,
}

impl DeviceStatus {
    pub(super) fn read(slot: &HubClient, host: &str) -> Result<Self, String> {
        Self::decode(
            slot.rpc("device_control_get", &json!({"host_id":host}))?,
            host,
        )
    }

    fn decode(value: Value, host: &str) -> Result<Self, String> {
        let invalid = "HUB_UNAVAILABLE: Invalid device control response";
        let status: Self = serde_json::from_value(value).map_err(|_| invalid)?;
        if status.host_id != host
            || status.desired_revision < 0
            || status.stop_all_revision < 0
            || status.applied_revision < 0
            || status.applied_revision > status.attempted_revision
            || status.attempted_revision > status.revision()
            || (status.desired_revision > 0 && status.desired_auto_listen.is_none())
        {
            return Err(invalid.into());
        }
        Ok(status)
    }

    pub(super) fn supports_stop_review(&self) -> bool {
        self.can_submit_policy()
            && self
                .device_incarnation
                .as_ref()
                .is_some_and(|id| !id.is_empty())
            && self.affected_enrollments.is_some()
    }

    fn can_submit_policy(&self) -> bool {
        self.supports_remote_management && self.supports_policy_cas
    }

    fn revision(&self) -> i64 {
        self.desired_revision.max(self.stop_all_revision)
    }
}

impl HubAccess {
    fn device_key(&self, slot: &HubClient) -> [Value; 3] {
        [
            json!(slot.endpoint()),
            slot.identity["principal_id"].clone(),
            json!(self.host_id),
        ]
    }

    pub(super) fn queue_device_policy(
        &self,
        slot: &HubClient,
        enabled: bool,
    ) -> Result<(), String> {
        // Only one CAS can commit at a given baseline. Keep one key per value
        // across any number of offline toggles; the config rename selects it.
        let mut args = self.device_key(slot).to_vec();
        args.extend([json!(random_uuid_v4()), json!(enabled)]);
        self.state.db.execute("INSERT INTO local_device_control(endpoint,principal_id,host_id,pending_key,pending_auto_listen) VALUES(?,?,?,?,?) ON CONFLICT(endpoint,principal_id,host_id) DO UPDATE SET
            previous_key=CASE WHEN pending_auto_listen=excluded.pending_auto_listen THEN previous_key ELSE pending_key END,
            pending_key=COALESCE(CASE WHEN pending_auto_listen=excluded.pending_auto_listen THEN pending_key ELSE previous_key END,excluded.pending_key),
            pending_auto_listen=excluded.pending_auto_listen", &args)?;
        Ok(())
    }

    // Only a CAS conflict is a settled non-commit. Transport errors leave the
    // key pending because the Hub may already have committed the command.
    fn submit_device_policy(
        &self,
        slot: &HubClient,
        enabled: bool,
        id: &str,
        expected: i64,
    ) -> Result<Option<i64>, String> {
        let command = ControlCommand::Device(DeviceCommand {
            host_id: self.host_id.clone(),
            action: DeviceAction::SetAutoListen { enabled },
        });
        match slot.submit_control(&command, id, Some(expected), None) {
            Ok(SettlementStatus {
                execution_status: ExecutionStatus::Committed,
                control_revision: Some(revision),
                ..
            }) if revision > expected => Ok(Some(revision)),
            Ok(_) => Err("HUB_UNAVAILABLE: Invalid device policy receipt".into()),
            Err(error)
                if action::action_error_code(&error)
                    == Some(ErrorCode::ControlRevisionConflict) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    pub(super) fn reconcile_management_locked(&self, slot: &HubClient) -> Result<(), String> {
        let revision = slot.event_revision();
        let read = || DeviceStatus::read(slot, &self.host_id);
        let mut device = match read() {
            Ok(device) => device,
            Err(e) if HubClient::management_unsupported(&e, "device_control_get") => {
                let mut cache = slot.management.lock().unwrap_or_else(|e| e.into_inner());
                cache.ready = Some(revision);
                cache.applied_revision = None;
                if cache.supported || !cache.devices.is_empty() {
                    cache.supported = false;
                    cache.devices.clear();
                    cache.projection_revision = cache.projection_revision.wrapping_add(1);
                }
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        let key = self.device_key(slot);
        let checkpoint = self.state.db.query("SELECT applied_revision,desired_revision,pending_key,pending_auto_listen,previous_key FROM local_device_control WHERE endpoint=? AND principal_id=? AND host_id=?", &key)?.pop().unwrap_or_default();
        let baseline = checkpoint["desired_revision"].as_i64().unwrap_or(0);
        let mut auto = slot.config["autoListen"] == true;
        let mut attempted = device.revision();
        let mut applied = device.applied_revision;
        let result = (|| -> Result<(), String> {
            auto = self.device_profile_auto_listen(slot, &self.raw_config()?)?;
            let staged = checkpoint["pending_key"].as_str();
            let previous = checkpoint["previous_key"].as_str();
            let (pending, opposite) =
                if checkpoint["pending_auto_listen"].as_i64() == Some(i64::from(auto)) {
                    (staged, previous)
                } else {
                    (previous, staged)
                };
            let clear_pending = if let Some(request_id) =
                pending.filter(|_| device.can_submit_policy())
            {
                let committed = self.submit_device_policy(slot, auto, request_id, baseline)?;
                device = read()?;
                // A stale CAS can only replay a receipt, never install an old
                // toggle. A matching value alone is not proof of authorship.
                if let Some(prior) = opposite.filter(|_| {
                    committed.is_none()
                        && device.can_submit_policy()
                        && device.desired_revision > baseline
                        && device.desired_auto_listen == Some(!auto)
                }) {
                    if self.submit_device_policy(slot, !auto, prior, baseline)?
                        == Some(device.desired_revision)
                    {
                        // Consume the predecessor before dispatch: if this reply is
                        // lost too, only the successor can have committed here.
                        let mut args = key.to_vec();
                        args.extend([
                            json!(device.desired_revision),
                            json!(request_id),
                            json!(auto),
                        ]);
                        slot.with_current(|| {
                            self.state.db.execute(
                            "UPDATE local_device_control SET desired_revision=?4,pending_key=?5,
                             pending_auto_listen=?6,previous_key=NULL
                             WHERE endpoint=?1 AND principal_id=?2 AND host_id=?3", &args)
                        })?;
                        self.submit_device_policy(slot, auto, request_id, device.desired_revision)?;
                        device = read()?;
                    }
                }
                attempted = device.revision();
                true
            } else {
                staged.is_some() && (pending.is_none() || device.desired_revision != baseline)
            };
            let desired = device.desired_revision;
            // A stop applies only where the Hub installed an exact attachment
            // fence. The latest bulk cutoff is not a list of affected bindings.
            for row in self.state.db.query("SELECT * FROM local_listeners WHERE hub=? AND host_id=? AND harness!='human' AND status!='FENCED_INACTIVE' AND (status='ACTIVE' OR user_stopped=0)", &[json!(slot.name),json!(self.host_id)])? {
                if !slot.matches_endpoint(string(&row,"hub_url"))
                    || !crate::core::auth::principal_matches(string(&row,"principal_id"), &slot.identity) {
                    continue;
                }
                self.reconcile_attachment_locked(slot, &row)?;
            }
            if desired > baseline {
                let enabled = device
                    .desired_auto_listen
                    .ok_or("HUB_UNAVAILABLE: Missing desired Auto-Listen policy")?;
                if auto != enabled {
                    self.mutate_config_checked(
                        |raw| {
                            self.device_profile_auto_listen(slot, raw)?;
                            if raw["hubs"][&slot.name].is_null() {
                                raw["hubs"][&slot.name] = json!({"url":LOCAL_HUB_URL});
                            }
                            raw["hubs"][&slot.name]["autoListen"] = json!(enabled);
                            Ok(())
                        },
                        |_| slot.check_current(),
                    )?
                    .map_err(|error| error.to_string())?;
                    auto = enabled;
                }
                if !enabled {
                    for row in self.state.active()?.into_iter().filter(|row| {
                        row["hub"] == slot.name
                            && row["host_id"] == self.host_id
                            && row["harness"] != "human"
                            && row["listen_mode"] == "auto"
                            && slot.matches_endpoint(string(row, "hub_url"))
                            && crate::core::auth::principal_matches(
                                string(row, "principal_id"),
                                &slot.identity,
                            )
                    }) {
                        self.state.retire_managed_attachment(
                            slot,
                            &row,
                            crate::core::state::Retirement::AutoDisabled,
                        )?;
                    }
                }
            }
            if desired != baseline
                || checkpoint["applied_revision"].as_i64().unwrap_or(0) != attempted
                || clear_pending
            {
                let mut args = key.to_vec();
                args.extend([json!(attempted), json!(desired), json!(clear_pending)]);
                slot.with_current(|| self.state.db.execute("INSERT INTO local_device_control(endpoint,principal_id,host_id,applied_revision,desired_revision) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(endpoint,principal_id,host_id) DO UPDATE SET applied_revision=excluded.applied_revision,desired_revision=excluded.desired_revision,pending_key=CASE WHEN ?6 THEN NULL ELSE pending_key END,pending_auto_listen=CASE WHEN ?6 THEN NULL ELSE pending_auto_listen END,previous_key=CASE WHEN ?6 THEN NULL ELSE previous_key END", &args))?;
            }
            applied = attempted;
            Ok(())
        })();
        if let Some(human) = registration::local_node(&self.state, slot, "human", "default")?
            .filter(|row| row["status"] == "ACTIVE")
        {
            // Report only a stable diagnostic, never local paths or network details.
            let last_error = result
                .as_ref()
                .err()
                .map(|_| "Local device reconciliation did not complete");
            attempted = attempted.max(device.attempted_revision);
            let report = slot.rpc(
                "device_control_report",
                &json!({"host_id":self.host_id,
                "binding_generation":human["binding_generation"],"owner_token":human["owner_token"],
                "remote_management_v1":true,"auto_listen":auto,"applied_revision":applied,
                "attempted_revision":attempted,"last_error":last_error}),
            );
            match report.and_then(|value| DeviceStatus::decode(value, &self.host_id)) {
                Ok(report) => device = report,
                Err(error) if result.is_ok() => return Err(error),
                Err(_) => {}
            }
        }
        // Publish admission independently of the optional approval/device views.
        let mut cache = slot.management.lock().unwrap_or_else(|e| e.into_inner());
        cache.ready = result.is_ok().then_some(revision);
        if result.is_ok() {
            cache.applied_revision = Some(applied);
        }
        let device = json!(device);
        if !cache.supported || cache.devices.get(&self.host_id) != Some(&device) {
            cache.supported = true;
            cache.devices.insert(self.host_id.clone(), device);
            cache.projection_revision = cache.projection_revision.wrapping_add(1);
        }
        result
    }

    pub(super) fn refresh_management_projection(&self, slot: &HubClient) -> Result<(), String> {
        let approvals = self.refresh_approvals(slot);
        let devices = self.refresh_peer_devices(slot);
        approvals.and(devices)
    }

    fn refresh_peer_devices(&self, slot: &HubClient) -> Result<(), String> {
        if !slot
            .management
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .supported
        {
            return Ok(());
        }
        let mut devices = std::collections::BTreeMap::new();
        let directory = slot.cached_directory();
        let hosts: std::collections::BTreeSet<_> = directory
            .iter()
            .filter(|row| {
                row["harness"] == "human"
                    && crate::core::auth::principal_matches(
                        string(row, "principal_id"),
                        &slot.identity,
                    )
            })
            .flat_map(|row| crate::core::lease::attachments(row, &self.host_id, now_ms()))
            .filter(|a| a["availability"] == "ACTIVE" && a["host_id"] != self.host_id)
            .filter_map(|a| a["host_id"].as_str().map(str::to_owned))
            .collect();
        let mut result = Ok(());
        for host in hosts {
            match DeviceStatus::read(slot, &host) {
                Ok(device) => {
                    devices.insert(host, json!(device));
                }
                Err(error) => result = result.and(Err(error)),
            }
        }
        slot.check_current()?;
        let mut cache = slot.management.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(local) = cache.devices.get(&self.host_id) {
            devices.insert(self.host_id.clone(), local.clone());
        }
        if cache.devices != devices {
            cache.devices = devices;
            cache.projection_revision = cache.projection_revision.wrapping_add(1);
        }
        result
    }

    fn refresh_approvals(&self, slot: &HubClient) -> Result<(), String> {
        let op = "approvals";
        let mut approvals = Vec::new();
        let mut summary = None;
        let mut cursor: Option<String> = None;
        let mut remaining = 8 * 1024 * 1024usize;
        loop {
            let params = cursor
                .as_ref()
                .map_or_else(|| json!({}), |c| json!({"after_approval_id":c}));
            let response = match slot.rpc(op, &params) {
                Err(error) if cursor.is_none() && HubClient::management_unsupported(&error, op) => {
                    return Ok(());
                }
                result => result?,
            };
            remaining = remaining
                .checked_sub(response.to_string().len())
                .ok_or("HUB_UNAVAILABLE: Approval snapshot budget exceeded")?;
            if cursor.is_none() && slot.local.is_none() {
                if let (Some(policy @ ("off" | "ask" | "allow")), Some(count)) = (
                    response["management_policy"].as_str(),
                    response["active_grant_count"].as_u64(),
                ) {
                    if response["trusted_manager"] == (count > 0) {
                        summary = Some(
                            json!({"management_policy":policy,"trusted_manager":count > 0,"active_grant_count":count}),
                        );
                    }
                }
            }
            let rows = response["approvals"]
                .as_array()
                .ok_or("HUB_UNAVAILABLE: Invalid approvals response")?;
            for row in rows {
                let view: ApprovalView = serde_json::from_value(row.clone())
                    .map_err(|_| "HUB_UNAVAILABLE: Invalid approval entry")?;
                approvals.push(json!(view));
            }
            match &response["next_cursor"] {
                Value::Null => break,
                Value::String(next)
                    if cursor.as_ref().is_none_or(|c| next > c) && approvals.len() < 10_000 =>
                {
                    cursor = Some(next.clone())
                }
                _ => {
                    return Err(
                        "HUB_UNAVAILABLE: Approval snapshot cursor or budget exceeded".into(),
                    )
                }
            }
        }
        slot.check_current()?;
        let mut cache = slot.management.lock().unwrap_or_else(|e| e.into_inner());
        if cache.summary != summary || cache.approvals.as_deref() != Some(approvals.as_slice()) {
            cache.summary = summary;
            cache.approvals = Some(approvals.into());
            cache.projection_revision = cache.projection_revision.wrapping_add(1);
        }
        Ok(())
    }

    fn device_profile_auto_listen(&self, slot: &HubClient, raw: &Value) -> Result<bool, String> {
        let (default, mut hubs, _) =
            crate::core::config::try_normalize_existing_config(Some(&raw.to_string()))?;
        let default = std::env::var("CITO_HUB")
            .ok()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or(default);
        let mut profile = hubs.remove(&slot.name).ok_or(action::STALE_HUB)?;
        crate::plugins::apply_hub_url_override(&slot.name, &default, &mut profile)?;
        if !hub_enabled(&profile)
            || !super::same_profile_authority(&profile, &slot.config)
            || profile["token"] != slot.config["token"]
        {
            return Err(action::STALE_HUB.into());
        }
        if profile["authMode"] != "oidc" {
            let user = profile["user"]
                .as_str()
                .map(str::to_ascii_lowercase)
                .map_or_else(|| self.global_user(raw), Ok)?;
            if slot.identity["owner_user"] != user {
                return Err(action::STALE_HUB.into());
            }
        }
        slot.check_current()?;
        Ok(profile["autoListen"] == true)
    }

    pub(super) fn reconcile_attachment_locked(
        &self,
        slot: &HubClient,
        row: &Value,
    ) -> Result<(), String> {
        let harness = string(row, "harness");
        let id = string(row, "listener_id");
        let Some(control) =
            slot.attachment_control(&self.host_id, harness, string(row, "session_id"))?
        else {
            return Ok(());
        };
        if control["stop_revision"].is_number() {
            if row["status"] != "UNLISTENED" || row["user_stopped"] != 1 {
                self.state.retire_managed_attachment(
                    slot,
                    row,
                    crate::core::state::Retirement::HubStop,
                )?;
            }
        } else if row["status"] == "ACTIVE" {
            let channel = format!("{}:{harness}", self.host_id);
            if let Some((remote, _)) = slot.kv_get(id)? {
                registration::project_listener_scope(&self.state, slot, &channel, row, &remote)?;
                if registration::remote_matches_listener(&remote, row, &channel)
                    && remote["channels"][&channel]["state"] == "ACTIVE"
                {
                    let mode = control["listen_mode"]
                        .as_str()
                        .and_then(|_| remote["channels"][&channel]["listen_mode"].as_str())
                        .filter(|mode| matches!(*mode, "manual" | "auto"))
                        .unwrap_or(string(row, "listen_mode"));
                    let title = remote["title"].as_str().unwrap_or(string(row, "title"));
                    let explicit = remote["custom_title"] == true;
                    if row["title"] != title
                        || row["hub_title_explicit"] != i64::from(explicit)
                        || row["listen_mode"] != mode
                    {
                        slot.with_current(|| self.state.db.execute("UPDATE local_listeners SET title=?,hub_title_explicit=?,listen_mode=?,last_activity_at_ms=CASE WHEN listen_mode='manual' AND ?='auto' THEN MAX(COALESCE(last_activity_at_ms,0),?) ELSE last_activity_at_ms END WHERE hub=? AND listener_id=? AND status='ACTIVE' AND binding_generation=? AND owner_token=?", &[json!(title),json!(explicit),json!(mode),json!(mode),json!(now_ms()),json!(slot.name),json!(id),row["binding_generation"].clone(),row["owner_token"].clone()]))?;
                    }
                }
            }
        }
        Ok(())
    }
}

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
            for hub in self.hub_workers.hubs.values_mut() {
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
            if self.hub_workers.workers.contains_key(&key) {
                continue;
            }
            let state = self.state.clone();
            let host = self.host_id.clone();
            let host_name = self.host_name.clone();
            self.hub_workers.workers.insert(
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
