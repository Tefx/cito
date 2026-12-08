use super::{
    http_boundary::{coded_error, ErrorCode},
    identity::{format_signal_reference, iso, string},
    registration::remote_matches_listener,
    state::{
        check_listener, current_listener, isolate_foreign_work, mark_signal_acknowledged,
        reconcile_wake_retry, LocalState,
    },
    transport::HubClient,
};
use crate::plugins::{now_ms, PluginDescriptor};
use serde_json::{json, Value};
use std::time::Duration;

// LocalState operations such as admit and finish_wake_batch own their SQLite
// transactions. Fence those short commits against slot retirement without ever
// draining the network registration lock.
impl HubClient {
    pub(super) fn with_current<T>(
        &self,
        f: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let _guard = self
            .commit_gate
            .lock()
            .map_err(|_| "STATE_ERROR: Local commit lock poisoned")?;
        self.check_current()?;
        f()
    }
    pub(super) fn check_current(&self) -> Result<(), String> {
        if self.closed.load(std::sync::atomic::Ordering::Acquire) {
            Err("STALE_GENERATION: Hub authority replaced".into())
        } else {
            Ok(())
        }
    }
    pub(super) fn close_and_drain(&self) -> Result<(), String> {
        self.close();
        // A writer admitted before close must finish before replacement/purge.
        drop(
            self.commit_gate
                .lock()
                .map_err(|_| "STATE_ERROR: Local commit lock poisoned")?,
        );
        Ok(())
    }
}

pub fn plugin_request(
    plugin: &PluginDescriptor,
    request: &Value,
    renew: Option<(&HubClient, &Value)>,
    fence: Option<(&LocalState, &Value)>,
) -> Result<Value, String> {
    plugin_request_owned(plugin, request, renew, fence, Duration::from_secs(10))
        .map_err(|e| e.message)
}

#[derive(Clone, Copy, PartialEq)]
enum ClaimLoss {
    AlreadyAcked,
    AlreadyClaimed,
}
struct WakeFailure {
    message: String,
    claim_loss: Option<ClaimLoss>,
}
fn plugin_request_owned(
    plugin: &PluginDescriptor,
    request: &Value,
    renew: Option<(&HubClient, &Value)>,
    fence: Option<(&LocalState, &Value)>,
    renewal_interval: Duration,
) -> Result<Value, WakeFailure> {
    let mut claim_loss = None;
    let mut last_renew = Duration::ZERO;
    let mut checked_remote = false;
    let mut progress = |elapsed: Duration| {
        if super::daemon::shutdown_requested() {
            return Err("Daemon is shutting down".into());
        }
        if let Some((client, _)) = renew {
            if client.closed.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("HUB_UNAVAILABLE: Hub disconnected during wake".into());
            }
        }
        if let Some((state, row)) = fence {
            let current = state
                .listener(string(row, "hub"), string(row, "listener_id"))?
                .ok_or("STALE_GENERATION: Listener removed")?;
            if current["status"] != "ACTIVE"
                || current["binding_generation"] != row["binding_generation"]
                || current["owner_token"] != row["owner_token"]
            {
                return Err("STALE_GENERATION: Listener changed during wake".into());
            }
            if let Some(batch) = row.get("wake_batch") {
                state.check_dispatch_in_flight(row, batch, false)?;
            }
        }
        let renewal_due = elapsed.saturating_sub(last_renew) >= renewal_interval;
        if !checked_remote || renewal_due {
            if let (Some((client, claim)), Some((state, row))) = (renew, fence) {
                let channel = string(claim, "channel_id");
                let Some((mut remote, revision)) =
                    client.kv_get(string(row, "listener_id"))?.filter(|(r, _)| {
                        r.is_object()
                            && r["state"] == "ACTIVE"
                            && remote_matches_listener(r, row, channel)
                            && r["channels"][channel]["state"] == "ACTIVE"
                    })
                else {
                    client
                        .with_current(|| state.fence_listener_for(row, "fenced_before_dispatch"))?;
                    return Err("STALE_GENERATION: Remote listener changed during wake".into());
                };
                if renewal_due {
                    if let Some(ch) = remote["channels"].get_mut(channel) {
                        let now = client.server_now();
                        ch.as_object_mut()
                            .ok_or("INVALID_INPUT: Listener channel must be an object")?
                            .insert("updated_at_ms".into(), json!(now));
                        remote["updated_at_ms"] = json!(now);
                        client.kv_save(string(row, "listener_id"), &remote, Some(revision))?;
                    }
                }
            }
            checked_remote = true;
        }
        if renewal_due {
            if let Some((client, claim)) = renew {
                // The preceding network calls can consume the rest of the batch lifetime.
                if let Some((state, row)) = fence {
                    if let Some(batch) = row.get("wake_batch") {
                        state.check_dispatch_in_flight(row, batch, false)?;
                    }
                }
                match client.rpc("signal_claim_dispatch", claim) {
                    Ok(v) if v["claimed"] == true => {}
                    Ok(v) => {
                        if let Some((state, row)) = fence {
                            client.with_current(|| state.reconcile_claim_acks(row, claim, &v))?;
                        }
                        claim_loss = Some(if v["reason"] == "already_acked" {
                            ClaimLoss::AlreadyAcked
                        } else {
                            ClaimLoss::AlreadyClaimed
                        });
                        return Err(
                            "Wake lease renewal lost; delivery is at-least-once under partition"
                                .into(),
                        );
                    }
                    Err(error)
                        if ErrorCode::from_wire(coded_error(&error).0)
                            == Some(ErrorCode::StaleGeneration) =>
                    {
                        if let Some((state, row)) = fence {
                            client.with_current(|| {
                                state.fence_listener_for(row, "fenced_before_dispatch")
                            })?;
                        }
                        return Err(error);
                    }
                    Err(_) => {
                        return Err(
                            "Wake lease renewal failed; delivery is at-least-once under partition"
                                .into(),
                        )
                    }
                }
            }
            if let Some((state, row)) = fence {
                if let Some(batch) = row.get("wake_batch") {
                    if let Some((client, _)) = renew {
                        client.with_current(|| state.check_dispatch_in_flight(row, batch, true))?;
                    } else {
                        state.check_dispatch_in_flight(row, batch, true)?;
                    }
                }
            }
            last_renew = elapsed;
        }
        Ok(())
    };
    // Validate ownership before spawning, as well as before every pipe operation.
    progress(Duration::ZERO).map_err(|message| WakeFailure {
        message,
        claim_loss: None,
    })?;
    if let (Some((state, row)), Some((client, _))) = (fence, renew) {
        if let Some(batch) = row.get("wake_batch") {
            client
                .with_current(|| state.submit_wake_batch(row, batch, client.route_trust()))
                .map_err(|message| WakeFailure {
                    message,
                    claim_loss: None,
                })?;
        }
    }
    let result = crate::plugins::plugin_request_with_progress(
        plugin,
        request,
        // Wake completion can outlive the ordinary one-shot budget. Renew the
        // 30-second Hub claim every 10 seconds while this child remains owned.
        if renew.is_some() {
            Duration::from_secs(120)
        } else {
            Duration::from_secs(10)
        },
        progress,
    );
    result.map_err(|message| WakeFailure {
        message,
        claim_loss,
    })
}

pub fn poll_listener(
    local: &LocalState,
    client: &HubClient,
    row: &Value,
    plugin: Option<&PluginDescriptor>,
    state_dir: &std::path::Path,
    mut on_admit: impl FnMut(&Value),
) -> Result<(), String> {
    let id = string(row, "listener_id");
    let hub = &client.name;
    if !client.matches_endpoint(string(row, "hub_url"))
        || !super::auth::principal_ids_equal(
            string(row, "principal_id"),
            string(&client.identity, "principal_id"),
        )
    {
        return Err("STALE_GENERATION: Listener authority changed".into());
    }
    client.with_current(|| {
        local.db.transaction(|db| {
            let current = current_listener(db, hub, id)?;
            check_listener(&current, row)?;
            isolate_foreign_work(db, &current)
        })
    })?;
    let name = format!("{}_{}_{}", string(row, "host_id"), id, local.instance_id);
    // Consumer enrollment already returns the first unconsumed page. A deleted
    // registration can deny enrollment, so still check the binding in that case.
    let backlog=client.rpc("consumer_add",&json!({"stream":"CITO_SIGNALS","config":{"durable_name":name,"filter_subject":format!("cito.signal.{id}"),"deliver_policy":"all"}}));
    if backlog.as_ref().is_err_and(|error| {
        ErrorCode::from_wire(coded_error(error).0) != Some(ErrorCode::Forbidden)
    }) {
        return backlog.map(|_| ());
    }
    let observed = std::time::Instant::now();
    let registration = local.registration_lock(hub)?;
    let registration_guard = registration
        .lock()
        .map_err(|_| "STATE_ERROR: Registration lock poisoned")?;
    // Read policy after the backlog: a remote promotion may have enabled these
    // very signals. A pre-backlog snapshot can silently drop and acknowledge them.
    let channel = format!("{}:{}", string(row, "host_id"), string(row, "harness"));
    let Some((remote, _)) = client.kv_get(id)?.filter(|(remote, _)| {
        remote_matches_listener(remote, row, &channel)
            && remote["channels"][&channel]["state"] == "ACTIVE"
    }) else {
        client.with_current(|| local.fence_listener_for(row, "fenced_before_dispatch"))?;
        return Err("STALE_GENERATION: Listener attachment missing or superseded".into());
    };
    let backlog = backlog?;
    let (hub_now, observed) = match backlog["server_now_ms"].as_u64() {
        Some(now) => (now, observed),
        None => (client.server_now(), std::time::Instant::now()),
    };
    if row["harness"] == "human" {
        super::daemon::DaemonService::reconcile_human_scope(
            local,
            client,
            string(row, "host_id"),
            &remote,
        )?;
    } else {
        client.with_current(|| local.db.execute(
            "UPDATE local_listeners SET scope=?1 WHERE hub=?2 AND listener_id=?3 AND status='ACTIVE' AND binding_generation=?4 AND owner_token=?5 AND scope IS NOT ?1",
            &[remote["scope"].clone(),json!(hub),json!(id),row["binding_generation"].clone(),row["owner_token"].clone()],
        ))?;
    }
    drop(registration_guard);
    let mut max_age_ns = None;
    for item in backlog["backlog"].as_array().into_iter().flatten() {
        use base64::{engine::general_purpose::STANDARD, Engine};
        // An unaddressable envelope cannot be acknowledged; still drain its peers.
        let Some(seq) = item["seq"].as_u64().filter(|s| *s > 0) else {
            continue;
        };
        let signal = STANDARD
            .decode(string(item, "data_b64"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        if let Some(mut signal) = signal.filter(|s| {
            super::identity::canonical_node_id(string(s, "to")).as_deref() == Ok(id)
                && !string(s, "signal_id").is_empty()
                && s["message"].is_string()
                && s["from"]["host_name"].is_string()
                && s["from"]["user"].is_string()
        }) {
            signal["to"] = json!(id);
            // Only the Hub's transport envelope attests ingress, never the sender's payload.
            signal["remote_ingress"] = json!(item["remote_ingress"].as_bool());
            let max_age = match max_age_ns {
                Some(age) => age,
                None => {
                    let info = client.rpc("stream_info", &json!({"stream":"CITO_SIGNALS"}))?;
                    let age = info["config"]["max_age"].as_u64().ok_or(
                        "INVALID_INPUT: Signal stream max_age must be a nonnegative integer",
                    )?;
                    max_age_ns = Some(age);
                    age
                }
            };
            let admission_hub_now =
                hub_now.saturating_add(observed.elapsed().as_millis().min(u64::MAX as u128) as u64);
            let created = item["created_ms"].as_u64();
            let local_now = now_ms();
            let deadline = created.map_or(local_now, |created| {
                LocalState::signal_deadline(created, admission_hub_now, local_now, max_age)
            });
            let acked = &item["acked_at_ms"];
            let admitted = client.with_current(|| {
                local.admit(
                    hub,
                    row,
                    &signal,
                    seq,
                    &iso(created.unwrap_or(admission_hub_now)),
                    deadline,
                    acked,
                )
            })?;
            if admitted && acked.as_i64().is_none_or(|at| at < 0) {
                on_admit(&signal);
            }
        }
        // Transport settlement also consumes malformed or misaddressed payloads.
        client.rpc(
            "consumer_ack",
            &json!({"stream":"CITO_SIGNALS","name":name,"seq":seq}),
        )?;
    }
    // Business acknowledgments can arrive after transport cursor advancement. Reconcile
    // unread rows from durable stream metadata even when no new backlog item is emitted.
    // Sweep downwards, wrapping at the oldest sequence. New arrivals cannot
    // extend the current sweep indefinitely and starve earlier unread signals.
    let pending = local.db.read(|db| {
        let listener = current_listener(db, hub, id)?;
        check_listener(&listener, row)?;
        let mut page = Vec::new();
        db.query_while("SELECT hub,listener_id,seq,signal_id,hub_url,principal_id FROM local_signals WHERE hub=? AND listener_id=? AND acknowledged_at_ms IS NULL ORDER BY seq>=?,seq DESC", &[json!(hub),json!(id),listener["ack_scan_seq"].clone()], |s| {
            if super::state::signal_matches_listener(&s, &listener) { page.push(s); }
            Ok(page.len() < 128)
        })?;
        Ok(page)
    })?;
    if !pending.is_empty() {
        if let Ok(remote) = client.rpc("stream_get_message",&json!({"stream":"CITO_SIGNALS","seqs":pending.iter().map(|r|r["seq"].clone()).collect::<Vec<_>>()})) {
            client.with_current(|| local.db.transaction(|db| {
                check_listener(&current_listener(db, hub, id)?, row)?;
                let mut changed = false;
                for message in remote["messages"].as_array().into_iter().flatten() {
                    let at = &message["acked_at_ms"];
                    if at.as_i64().is_some_and(|at| at >= 0) {
                        if let Some(signal) = pending.iter().find(|p| p["seq"] == message["seq"] && p["signal_id"] == message["signal_id"]) {
                            changed |= mark_signal_acknowledged(db, signal, at)?.is_some();
                        }
                    }
                }
                if changed { reconcile_wake_retry(db, hub, id)?; }
                db.execute("UPDATE local_listeners SET ack_scan_seq=? WHERE hub=? AND listener_id=?",&[pending.last().map(|r|r["seq"].clone()).unwrap_or(json!(0)),json!(hub),json!(id)])?;
                Ok(())
            }))?;
        }
    }
    let now = now_ms();
    let retries = local.db.query(
        "SELECT retry_at_ms FROM wake_retries WHERE hub=? AND listener_id=?",
        &[json!(hub), json!(id)],
    )?;
    if retries
        .first()
        .and_then(|v| v["retry_at_ms"].as_u64())
        .unwrap_or(0)
        > now
    {
        return Ok(());
    }
    // A losing channel retries after the remote claim lease, preserving unread state.
    client.with_current(|| local.restore_passive(hub, row))?;
    if string(row, "harness") == "human" {
        return Ok(());
    }
    let Some(plugin) = plugin else {
        return Ok(());
    };
    dispatch_listener(
        local,
        client,
        row,
        plugin,
        state_dir,
        Duration::from_secs(10),
    )
}

pub(super) fn settle_hard_exit(
    c: &super::database::Connection,
    row: &Value,
    reason: &str,
) -> Result<(), String> {
    let target = [row["hub"].clone(), row["listener_id"].clone()];
    c.execute(
        "DELETE FROM wake_retries WHERE hub=? AND listener_id=?",
        &target,
    )?;
    c.execute("UPDATE local_signals SET state='STORED_PASSIVE',held_reason=?,dispatcher_token=NULL WHERE hub=? AND listener_id=? AND state IN ('RECEIVED','DISPATCHING')", &[json!(reason),target[0].clone(),target[1].clone()])?;
    c.execute("INSERT INTO pending_hub_detaches(hub,listener_id,hub_url) SELECT hub,listener_id,hub_url FROM local_listeners WHERE hub=? AND listener_id=? ON CONFLICT(hub,listener_id) DO UPDATE SET hub_url=excluded.hub_url", &target)?;
    Ok(())
}

pub(super) fn apply_probe(
    local: &LocalState,
    client: &HubClient,
    row: &Value,
    result: &Value,
) -> Result<(), String> {
    let status = if result["ok"] == true {
        string(result, "status")
    } else {
        "unknown"
    };
    let failures = if status == "alive" {
        0
    } else {
        row["consecutive_probe_failures"].as_u64().unwrap_or(0) + 1
    };
    let definitive = matches!(
        status,
        "switched" | "closed_definitive" | "session_switched"
    );
    let revoke = definitive || failures >= 3;
    // Never hold the local database mutex while waiting for registration authority.
    let registration = local.registration_lock(&client.name)?;
    let _registration = if revoke {
        Some(
            registration
                .lock()
                .map_err(|_| "STATE_ERROR: Registration lock poisoned")?,
        )
    } else {
        None
    };
    let revoked = local.db.transaction(|c| {
        client.check_current()?;
        c.execute("UPDATE local_listeners SET consecutive_probe_failures=CASE WHEN ?=0 THEN 0 ELSE consecutive_probe_failures+1 END WHERE hub=? AND listener_id=? AND binding_generation=? AND owner_token=? AND status='ACTIVE'", &[json!(failures),row["hub"].clone(),row["listener_id"].clone(),row["binding_generation"].clone(),row["owner_token"].clone()])?;
        if revoke {
            let changed = c.execute("UPDATE local_listeners SET status='UNLISTENED',retirement_reason='hard_exit',dispatcher_token=NULL,lease_until_ms=0,updated_at=?1 WHERE hub=?2 AND listener_id=?3 AND binding_generation=?4 AND owner_token=?5 AND status='ACTIVE' AND (?6 OR (lease_until_ms<=?1 AND NOT EXISTS(SELECT 1 FROM local_signals s WHERE s.hub=?2 AND s.listener_id=?3 AND s.state='DISPATCHING' AND s.dispatcher_token IS NOT NULL AND s.acknowledged_at_ms IS NULL)))", &[json!(now_ms()),row["hub"].clone(),row["listener_id"].clone(),row["binding_generation"].clone(),row["owner_token"].clone(),json!(definitive)])?;
            if changed > 0 {
                settle_hard_exit(c,row,"unlistened")?;
            }
            return Ok(changed > 0);
        }
        Ok(false)
    })?;
    if revoked {
        local.invalidate_discovery(string(row, "harness"))?;
        let channel = format!("{}:{}", string(row, "host_id"), string(row, "harness"));
        if detach_channel_expected(client, string(row, "listener_id"), &channel, row).is_ok() {
            local.clear_pending_detach_if_current(
                string(row, "hub"),
                string(row, "listener_id"),
                row["binding_generation"].as_u64().unwrap_or(0),
                string(row, "owner_token"),
            )?;
        }
    }
    Ok(())
}

fn dispatch_listener(
    local: &LocalState,
    client: &HubClient,
    row: &Value,
    plugin: &PluginDescriptor,
    state_dir: &std::path::Path,
    renewal_interval: Duration,
) -> Result<(), String> {
    let id = string(row, "listener_id");
    let hub = &client.name;
    let channel = format!("{}:{}", string(row, "host_id"), string(row, "harness"));
    let qualify = qualify_reply_ids(state_dir, hub)?;
    let batch = client
        .with_current(|| local.claim_wake_batch_for(hub, row, qualify, client.route_trust()))?;
    if batch.is_empty() {
        return Ok(());
    }
    let first = &batch[0];
    let ids: Vec<Value> = batch.iter().map(|r| r["signal_id"].clone()).collect();
    let claim = json!({"node_id":id,"signal_ids":ids,"channel_id":channel,"lease_ms":30_000,"owner_token":row["owner_token"],"binding_generation":row["binding_generation"]});
    // The frozen batch carries the shortest remaining Hub lifetime, converted
    // at admission. Recheck it before contacting the Hub; the claim also checks
    // current Hub retention policy atomically with ownership.
    if let Err(error) = client.with_current(|| local.check_dispatch(row, first, false)) {
        client.with_current(|| {
            local.finish_wake_batch(row, first, "RECEIVED", None, false, false, false, false)
        })?;
        return Err(error);
    }
    // This RPC is unconditional, even with one channel. Transport errors fail closed.
    let claimed = match client.rpc("signal_claim_dispatch", &claim) {
        Ok(v) => v,
        Err(error)
            if ErrorCode::from_wire(coded_error(&error).0) == Some(ErrorCode::StaleGeneration) =>
        {
            client.with_current(|| local.fence_listener_for(row, "fenced_before_dispatch"))?;
            return Err(error);
        }
        Err(e) => {
            client.with_current(|| {
                local
                    .finish_wake_batch(row, first, "RECEIVED", None, false, false, false, false)?;
                local.schedule_wake_retry_for(row, 1500)
            })?;
            return Err(e);
        }
    };
    if claimed["claimed"] != true {
        return client.with_current(|| {
            local.reconcile_claim_acks(row, &claim, &claimed)?;
            let re_batch = claimed["reason"] == "already_acked";
            local.finish_wake_batch(
                row,
                first,
                if re_batch {
                    "RECEIVED"
                } else {
                    "STORED_PASSIVE"
                },
                None,
                false,
                false,
                false,
                re_batch,
            )?;
            local.schedule_wake_retry_for(row, if re_batch { 0 } else { 30_500 })
        });
    }
    let queued = batch
        .iter()
        .all(|r| r["queue_written"].as_i64().unwrap_or(0) != 0);
    let confirmed = batch
        .iter()
        .all(|r| r["queue_confirmed"].as_i64().unwrap_or(0) != 0);
    // A legacy checkpoint has no trust assertion; never upgrade it on retry.
    let trust = first["card_trust"].as_str().unwrap_or("untrusted");
    let payloads: Vec<_> = batch
        .iter()
        .map(|row| {
            let mut row = row.clone();
            row["trust"] = json!(trust);
            // Only the plugin-facing references are scoped. Hub claim/ack keys stay raw.
            for field in ["signal_id", "in_reply_to"] {
                if let Some(id) = row[field].as_str() {
                    row[field] = json!(format_signal_reference(hub, id, qualify));
                }
            }
            if let Some(row) = row.as_object_mut() {
                for key in [
                    "state",
                    "dispatcher_token",
                    "batch_card",
                    "card_trust",
                    "remote_ingress",
                    "batch_submitted",
                    "batch_expires_at_ms",
                    "acknowledged_at_ms",
                    "queue_written",
                    "queue_confirmed",
                ] {
                    row.remove(key);
                }
            }
            row
        })
        .collect();
    let request = json!({"op":"wake","session_id":row["session_id"],"cwd":row["cwd"],"endpoint_pid":row["endpoint_pid"],"batch_id":first["batch_id"],"wake":true,"checkpoint_only":true,"trust":trust,"text":first["batch_card"],"signals":payloads,"queue_written":queued,"queue_confirmed":confirmed,"state_dir":state_dir,"env":{}});
    let mut fenced = row.clone();
    fenced["wake_batch"] = first.clone();
    let delivery = plugin_request_owned(
        plugin,
        &request,
        Some((client, &claim)),
        Some((local, &fenced)),
        renewal_interval,
    );
    let commit = client
        .commit_gate
        .lock()
        .map_err(|_| "STATE_ERROR: Local commit lock poisoned")?;
    client.check_current()?;
    match delivery {
        Ok(result) if result["ok"] == true => {
            // One request produces one final response. These checkpoints cannot
            // cover a process death between queue insertion and that response.
            // Multi-effect plugins return continue_wake after insertion. The next
            // request repeats ownership and unreadness checks before a later effect.
            // Completion of a single submitted effect may race a business ack.
            let written = result["queue_written"] == true;
            let insertion_confirmed = written
                && result["insertion_unknown"] != true
                && result["queue_confirmed"].as_bool().unwrap_or(!queued);
            if result["continue_wake"] == true && written {
                local.finish_wake_batch(
                    row,
                    first,
                    "DISPATCHING",
                    None,
                    written,
                    insertion_confirmed,
                    false,
                    false,
                )?;
                local.schedule_wake_retry_for(row, 0)?;
                return Ok(());
            }
            match string(&result, "outcome") {
                "delivered" | "delivered_unconfirmed" => {
                    // A retry of a confirmed queue insertion can acknowledge only
                    // when the independent open effect also reports confirmation.
                    let retry = result["delivered"] == false;
                    let delivered = !retry
                        && (result["outcome"] == "delivered"
                            || ((confirmed || insertion_confirmed)
                                && result["open_confirmed"] == true));
                    local.finish_wake_batch(
                        row,
                        first,
                        if retry { "DISPATCHING" } else { "DISPATCHED" },
                        None,
                        written,
                        insertion_confirmed,
                        delivered,
                        false,
                    )?;
                    if retry {
                        local.schedule_wake_retry_for(row, 1500)?;
                    }
                }
                "session_switched" => {
                    drop(commit);
                    // Serialize terminal revocation and detach with registration.
                    let registration = local.registration_lock(&client.name)?;
                    let _registration = registration
                        .lock()
                        .map_err(|_| "STATE_ERROR: Registration lock poisoned")?;
                    let changed=local.db.transaction(|c| {
                        client.check_current()?;
                        let changed=c.execute("UPDATE local_listeners SET status='UNLISTENED',retirement_reason='hard_exit',dispatcher_token=NULL,lease_until_ms=0,updated_at=? WHERE hub=? AND listener_id=? AND status='ACTIVE' AND binding_generation=? AND owner_token=? AND dispatcher_token=?", &[json!(now_ms()),json!(hub), json!(id), row["binding_generation"].clone(), row["owner_token"].clone(),first["dispatcher_token"].clone()])?;
                        if changed>0 {
                            c.execute("UPDATE local_signals SET queue_written=MAX(queue_written,?),queue_confirmed=MAX(queue_confirmed,?) WHERE hub=? AND batch_id=? AND dispatcher_token=?", &[json!(written),json!(insertion_confirmed),json!(hub),first["batch_id"].clone(),first["dispatcher_token"].clone()])?;
                            settle_hard_exit(c,row,"session_switched")?;
                        }
                        Ok(changed)
                    })?;
                    if changed > 0 {
                        local.invalidate_discovery(string(row, "harness"))?;
                        detach_channel_expected(client, id, &channel, row)?;
                        local.clear_pending_detach_if_current(
                            hub,
                            id,
                            row["binding_generation"].as_u64().unwrap_or(0),
                            string(row, "owner_token"),
                        )?;
                    }
                }
                "driver_unavailable" if written => {
                    // The final response confirms insertion but could not finish
                    // the remaining wake effect. Preserve its checkpoint for retry.
                    local.finish_wake_batch(
                        row,
                        first,
                        "DISPATCHING",
                        None,
                        written,
                        insertion_confirmed,
                        false,
                        false,
                    )?;
                    local.schedule_wake_retry_for(row, 1500)?;
                }
                "driver_unavailable" => {
                    local.finish_wake_batch(
                        row,
                        first,
                        "STORED_PASSIVE",
                        Some("driver_unavailable"),
                        written,
                        insertion_confirmed,
                        false,
                        false,
                    )?;
                    local.schedule_wake_retry_for(row, 1500)?;
                }
                _ => {
                    local.finish_wake_batch(
                        row,
                        first,
                        "DISPATCHING",
                        None,
                        written,
                        insertion_confirmed,
                        false,
                        false,
                    )?;
                    local.schedule_wake_retry_for(row, 1500)?;
                }
            }
        }
        Err(e) => {
            let current = local.listener(hub, id)?;
            let inactive = current.as_ref().is_none_or(|r| r["status"] != "ACTIVE");
            let reason = if current
                .as_ref()
                .is_some_and(|r| r["status"] == "UNLISTENED")
            {
                Some("unlistened_before_dispatch")
            } else if inactive {
                Some("fenced_before_dispatch")
            } else {
                None
            };
            let re_batch = e.claim_loss == Some(ClaimLoss::AlreadyAcked);
            let lost_claim = e.claim_loss == Some(ClaimLoss::AlreadyClaimed);
            let next = if inactive || lost_claim {
                "STORED_PASSIVE"
            } else if re_batch {
                "RECEIVED"
            } else {
                "DISPATCHING"
            };
            local.finish_wake_batch(row, first, next, reason, false, false, false, re_batch)?;
            local.schedule_wake_retry_for(
                row,
                if lost_claim {
                    30_500
                } else if re_batch {
                    0
                } else {
                    1500
                },
            )?;
            return Err(e.message);
        }
        Ok(result) => {
            local.finish_wake_batch(row, first, "DISPATCHING", None, false, false, false, false)?;
            local.schedule_wake_retry_for(row, 1500)?;
            return Err(crate::support::response_diagnostic(
                &result,
                "Session delivery failed",
            ));
        }
    }
    Ok(())
}
pub fn detach_channel_expected(
    client: &HubClient,
    id: &str,
    channel: &str,
    captured: &Value,
) -> Result<(), String> {
    if channel.ends_with(":human") {
        client.human_request("human_device_detach", &json!({"node_id":id,"channel_id":channel,"binding_generation":captured["binding_generation"],"owner_token":captured["owner_token"]}))?;
        return Ok(());
    }
    for _ in 0..3 {
        let Some((mut remote, revision)) = client.kv_get(id)? else {
            return Ok(());
        };
        if !remote.is_object() {
            return Err("INVALID_INPUT: Listener must be an object".into());
        }
        if !remote_matches_listener(&remote, captured, channel) {
            return Err("STALE_GENERATION: Listener changed during channel detach".into());
        }
        if let Some(ch) = remote["channels"]
            .as_object_mut()
            .and_then(|c| c.get_mut(channel))
        {
            ch.as_object_mut()
                .ok_or("INVALID_INPUT: Listener channel must be an object")?
                .insert("state".into(), json!("UNLISTENED"));
        }
        super::lease::reconcile_registration_state(&mut remote, client.server_now());
        match client.kv_save(id, &remote, Some(revision)) {
            Ok(_) => return Ok(()),
            Err(error)
                if ErrorCode::from_wire(coded_error(&error).0)
                    == Some(ErrorCode::KvRevisionConflict) => {}
            Err(error) => return Err(error),
        }
    }
    Err("STALE_GENERATION: Channel detach CAS retries exhausted".into())
}

fn qualify_reply_ids(state_dir: &std::path::Path, hub: &str) -> Result<bool, String> {
    let path = crate::plugins::env_path("CITO_CONFIG_PATH")?
        .unwrap_or_else(|| state_dir.join("config.json"));
    Ok(qualify_on_hub(
        hub,
        std::fs::read_to_string(path).ok().as_deref(),
        std::env::var("CITO_HUB").ok().as_deref(),
    ))
}

fn qualify_on_hub(hub: &str, config: Option<&str>, selected: Option<&str>) -> bool {
    let Ok((configured_default, hubs, _)) = super::config::try_normalize_existing_config(config)
    else {
        return true;
    };
    let enabled = hubs.values().filter(|h| h["enabled"] != false).count();
    let count = if enabled == 0 { hubs.len() } else { enabled };
    let default = selected
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&configured_default);
    count != 1 || hub != default || !matches!(hub, "local" | "default")
}

#[cfg(test)]
#[path = "receiver_tests.rs"]
mod tests;
