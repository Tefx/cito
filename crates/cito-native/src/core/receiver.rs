pub use super::registration::detach_channel_expected;
use super::{
    http_boundary::{coded_error, ErrorCode},
    identity::{format_signal_reference, iso, string},
    registration::{remote_matches_listener, settle_hard_exit},
    state::{
        apply_hub_ack, check_listener, current_listener, isolate_foreign_work,
        reconcile_wake_retry, LocalState, WAKE_LEASE_MS,
    },
    transport::HubClient,
};
use crate::plugins::{now_ms, PluginDescriptor};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

// HubClient::rpc can consume ten seconds. Do not start another blocking hop
// unless the entire call fits strictly inside the current claim window.
fn admit_lease_rpc(age: Duration) -> Result<(), String> {
    if age + Duration::from_secs(10) >= Duration::from_millis(WAKE_LEASE_MS) {
        return Err("DISPATCH_STOPPED: Insufficient wake lease for Hub RPC".into());
    }
    Ok(())
}

pub fn plugin_request(
    plugin: &PluginDescriptor,
    request: &Value,
    renew: Option<(&HubClient, &Value)>,
    fence: Option<(&LocalState, &Value)>,
) -> Result<Value, String> {
    plugin_request_owned(
        plugin,
        request,
        renew,
        fence,
        Duration::from_secs(10),
        Instant::now(),
    )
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
    mut lease_start: Instant,
) -> Result<Value, WakeFailure> {
    let mut claim_loss = None;
    let mut checked_remote = false;
    let mut check_progress = || {
        if crate::core::signals::shutdown_requested() {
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
        let renewal_due = lease_start.elapsed() >= renewal_interval;
        if renewal_due {
            // Renew ownership before the two heartbeat RPCs, not after them.
            // Charge the entire round trip to the new lease, including preflight.
            let started = Instant::now();
            if let Some((client, claim)) = renew {
                admit_lease_rpc(lease_start.elapsed())?;
                match client.rpc("signal_claim_dispatch", claim) {
                    Ok(v) if v["claimed"] == true => {
                        if lease_start.elapsed() >= Duration::from_millis(WAKE_LEASE_MS) {
                            return Err("DISPATCH_STOPPED: Wake renewal completed too late".into());
                        }
                    }
                    Ok(v) => {
                        if let Some((state, row)) = fence {
                            client.with_current(|| state.reconcile_claim_acks(row, claim, &v))?;
                        }
                        claim_loss = Some(
                            if matches!(v["reason"].as_str(), Some("already_acked" | "missing")) {
                                ClaimLoss::AlreadyAcked
                            } else {
                                ClaimLoss::AlreadyClaimed
                            },
                        );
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
            lease_start = started;
        }
        if !checked_remote || renewal_due {
            if let (Some((client, claim)), Some((state, row))) = (renew, fence) {
                admit_lease_rpc(lease_start.elapsed())?;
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
                    let now = client.server_now();
                    remote["channels"][channel]["updated_at_ms"] = json!(now);
                    remote["updated_at_ms"] = json!(now);
                    admit_lease_rpc(lease_start.elapsed())?;
                    client.kv_save(string(row, "listener_id"), &remote, Some(revision))?;
                }
                admit_lease_rpc(lease_start.elapsed())?;
            }
            checked_remote = true;
        }
        Ok(())
    };
    // Preflight before spawn. The subprocess runner calls progress again only
    // after spawn succeeds, before it can write the wake request to stdin.
    if let Err(message) = check_progress() {
        return Err(WakeFailure {
            message,
            claim_loss,
        });
    }
    let mut submitted = false;
    let mut wake_child = None;
    let progress = |_, pid| {
        check_progress()?;
        if !submitted {
            if let (Some((state, row)), Some((client, _))) = (fence, renew) {
                if let Some(batch) = row.get("wake_batch") {
                    let start = client.with_current(|| {
                        state.submit_wake_batch(row, batch, client.route_trust(), pid)
                    })?;
                    wake_child = Some((pid, start));
                }
            }
            submitted = true;
        }
        Ok(())
    };
    let result = crate::plugins::plugin_request_with_child(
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
    let cleanup = match (fence, wake_child) {
        (Some((state, row)), Some((pid, start))) => state.clear_reaped_wake_child(row, pid, &start),
        _ => Ok(()),
    };
    result
        .and_then(|response| cleanup.map(|()| response))
        .map_err(|message| WakeFailure {
            message,
            claim_loss,
        })
}

const ACK_PAGE: &str = "SELECT hub,listener_id,seq,signal_id,hub_url,principal_id FROM local_signals
    WHERE hub=? AND listener_id=? AND acknowledged_at_ms IS NULL AND seq BETWEEN ? AND ? ORDER BY seq DESC";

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
        crate::core::registration::reconcile_human_scope(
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
        if let Err(error) = client.rpc(
            "consumer_ack",
            &json!({"stream":"CITO_SIGNALS","name":name,"seq":seq}),
        ) {
            // NOT_FOUND can also mean a deleted consumer. Continue only if
            // the Hub confirms retention removed this row since the fetch.
            if ErrorCode::from_wire(coded_error(&error).0) != Some(ErrorCode::NotFound)
                || !client.rpc(
                    "stream_get_message",
                    &json!({"stream":"CITO_SIGNALS","seqs":[seq]}),
                )?["messages"]
                    .as_array()
                    .is_some_and(Vec::is_empty)
            {
                return Err(error);
            }
        }
    }
    // Business acknowledgments can arrive after transport cursor advancement. Reconcile
    // unread rows from durable stream metadata even when no new backlog item is emitted.
    // Sweep downwards, wrapping at the oldest sequence. New arrivals cannot
    // extend the current sweep indefinitely and starve earlier unread signals.
    let pending = local.db.read(|db| {
        let listener = current_listener(db, hub, id)?;
        check_listener(&listener, row)?;
        let mut page = Vec::new();
        let cursor = listener["ack_scan_seq"].as_i64().unwrap_or(0);
        for (low, high) in [(1, cursor.saturating_sub(1)), (cursor.max(1), i64::MAX)] {
            if low > high || page.len() == 128 {
                continue;
            }
            db.query_while(
                ACK_PAGE,
                &[json!(hub), json!(id), json!(low), json!(high)],
                |s| {
                    if super::state::signal_matches_listener(&s, &listener) {
                        page.push(s);
                    }
                    Ok(page.len() < 128)
                },
            )?;
        }
        Ok(page)
    })?;
    if !pending.is_empty() {
        if let Ok(remote) = client.rpc("stream_get_message",&json!({"stream":"CITO_SIGNALS","include_ack_tombstones":row["harness"]=="human","seqs":pending.iter().map(|r|r["seq"].clone()).collect::<Vec<_>>()})) {
            client.with_current(|| local.db.transaction(|db| {
                check_listener(&current_listener(db, hub, id)?, row)?;
                let mut changed = false;
                for message in remote["messages"].as_array().into_iter().flatten() {
                    if let Some(signal) = pending.iter().find(|p| p["seq"] == message["seq"] && p["signal_id"] == message["signal_id"]) {
                        changed |= apply_hub_ack(db, signal, message)?;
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

pub(super) fn apply_observed_probe(
    local: &LocalState,
    client: &HubClient,
    row: &Value,
    result: &Value,
    pid: Option<u32>,
    start: Option<&str>,
) -> Result<bool, String> {
    apply_probe_inner(local, client, row, result, Some((pid, start)))
}

#[cfg(test)]
pub(super) fn apply_probe(
    local: &LocalState,
    client: &HubClient,
    row: &Value,
    result: &Value,
) -> Result<(), String> {
    apply_probe_inner(local, client, row, result, None).map(|_| ())
}

fn apply_probe_inner(
    local: &LocalState,
    client: &HubClient,
    row: &Value,
    result: &Value,
    observed: Option<(Option<u32>, Option<&str>)>,
) -> Result<bool, String> {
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
    // For a worker observation, hold the same registration guard from revision
    // validation through the counter update and any retirement/detach.
    let registration = local.registration_lock(&client.name)?;
    let _registration = if observed.is_some() || revoke {
        Some(
            registration
                .lock()
                .map_err(|_| "STATE_ERROR: Registration lock poisoned")?,
        )
    } else {
        None
    };
    if observed.is_some() {
        let Some(current) = local.listener(&client.name, string(row, "listener_id"))? else {
            return Ok(false);
        };
        if current["status"] != "ACTIVE"
            || [
                "endpoint_pid",
                "process_identity",
                "cwd",
                "binding_generation",
                "owner_token",
                "consecutive_probe_failures",
            ]
            .into_iter()
            .any(|key| current[key] != row[key])
        {
            return Ok(false);
        }
    }
    let (applied, revoked) = local.db.transaction(|c| {
        client.check_current()?;
        if let Some((Some(pid), start)) = observed {
            let stale = match start {
                Some(start) => !crate::support::process_instance_matches(pid, start),
                None => crate::support::process_start(pid).is_some(),
            };
            if stale {
                return Ok((false, false));
            }
        }
        let changed = c.execute("UPDATE local_listeners SET consecutive_probe_failures=CASE WHEN ?=0 THEN 0 ELSE consecutive_probe_failures+1 END WHERE hub=? AND listener_id=? AND binding_generation=? AND owner_token=? AND status='ACTIVE'", &[json!(failures),row["hub"].clone(),row["listener_id"].clone(),row["binding_generation"].clone(),row["owner_token"].clone()])?;
        if changed == 0 {
            return Ok((false, false));
        }
        if revoke {
            let changed = c.execute("UPDATE local_listeners SET status='UNLISTENED',retirement_reason='hard_exit',dispatcher_token=NULL,lease_until_ms=0,updated_at=?1 WHERE hub=?2 AND listener_id=?3 AND binding_generation=?4 AND owner_token=?5 AND status='ACTIVE' AND (?6 OR (lease_until_ms<=?1 AND NOT EXISTS(SELECT 1 FROM local_signals s WHERE s.hub=?2 AND s.listener_id=?3 AND s.state='DISPATCHING' AND s.dispatcher_token IS NOT NULL AND s.acknowledged_at_ms IS NULL)))", &[json!(now_ms()),row["hub"].clone(),row["listener_id"].clone(),row["binding_generation"].clone(),row["owner_token"].clone(),json!(definitive)])?;
            if changed > 0 {
                settle_hard_exit(c,row,"unlistened")?;
            }
            return Ok((true, changed > 0));
        }
        Ok((true, false))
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
    Ok(applied)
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
    let qualify = qualify_reply_ids(state_dir, hub)?;
    let lease_start = Instant::now();
    let batch = client
        .with_current(|| local.claim_wake_batch_for(hub, row, qualify, client.route_trust()))?;
    if batch.is_empty() {
        // A competing dispatcher can leave a due retry behind. Defer only that
        // due work, never shorten an already scheduled passive fallback.
        client.with_current(|| local.db.execute("UPDATE wake_retries SET retry_at_ms=?1+1500 WHERE hub=?2 AND listener_id=?3 AND retry_at_ms<=?1 AND EXISTS(SELECT 1 FROM local_listeners WHERE hub=?2 AND listener_id=?3 AND binding_generation=?4 AND owner_token=?5 AND ((dispatcher_token IS NOT NULL AND lease_until_ms>?1) OR wake_child_pid IS NOT NULL))", &[json!(now_ms()),json!(hub),json!(id),row["binding_generation"].clone(),row["owner_token"].clone()]))?;
        return Ok(());
    }
    let result = dispatch_batch(
        local,
        client,
        row,
        plugin,
        state_dir,
        renewal_interval,
        lease_start,
        qualify,
        &batch,
    );
    // The child runner has returned and reaped its group. Settlement can lose
    // the slot or binding at any hop, but resource cleanup must still run.
    if result.is_err() {
        let cleanup = local.release_wake_lease(&batch[0]);
        return result.and(cleanup);
    }
    result
}

#[expect(
    clippy::too_many_arguments,
    reason = "Keep the same lease clock and caller context through dispatch settlement."
)]
fn dispatch_batch(
    local: &LocalState,
    client: &HubClient,
    row: &Value,
    plugin: &PluginDescriptor,
    state_dir: &std::path::Path,
    renewal_interval: Duration,
    lease_start: Instant,
    qualify: bool,
    batch: &[Value],
) -> Result<(), String> {
    let hub = &client.name;
    let id = string(row, "listener_id");
    let channel = format!("{}:{}", string(row, "host_id"), string(row, "harness"));
    let first = &batch[0];
    let ids: Vec<Value> = batch.iter().map(|r| r["signal_id"].clone()).collect();
    let signals: Vec<_> = batch
        .iter()
        .map(|item| json!({"signal_id":item["signal_id"],"seq":item["seq"]}))
        .collect();
    let claim = json!({"node_id":id,"signal_ids":ids,"signals":signals,"channel_id":channel,"lease_ms":WAKE_LEASE_MS,"owner_token":row["owner_token"],"binding_generation":row["binding_generation"]});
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
    let claimed = match admit_lease_rpc(lease_start.elapsed())
        .and_then(|_| client.rpc("signal_claim_dispatch", &claim))
    {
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
            let re_batch = matches!(
                claimed["reason"].as_str(),
                Some("already_acked" | "missing")
            );
            if re_batch {
                local.finish_wake_batch(row, first, "RECEIVED", None, false, false, false, true)?;
                local.schedule_wake_retry_for(row, 0)
            } else {
                local.defer_lost_wake_claim(row, first)?;
                Ok(())
            }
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
                    "retired_signal_id",
                    "retired_hub_url",
                    "batch_submitted",
                    "batch_expires_at_ms",
                    "acknowledged_at_ms",
                    "hub_ack_source",
                    "parent_seq",
                    "queue_written",
                    "queue_confirmed",
                    "wake_not_before_ms",
                ] {
                    row.remove(key);
                }
            }
            row
        })
        .collect();
    let request = json!({"op":"wake","session_id":row["session_id"],"cwd":row["cwd"],"endpoint_pid":row["endpoint_pid"],"process_identity":plugin.pid_bound.then_some(&row["process_identity"]),"batch_id":first["batch_id"],"wake":true,"checkpoint_only":true,"trust":trust,"text":first["batch_card"],"signals":payloads,"queue_written":queued,"queue_confirmed":confirmed,"state_dir":state_dir,"env":{}});
    let mut fenced = row.clone();
    fenced["wake_batch"] = first.clone();
    let delivery = plugin_request_owned(
        plugin,
        &request,
        Some((client, &claim)),
        Some((local, &fenced)),
        renewal_interval,
        lease_start,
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
            let outcome = string(&result, "outcome");
            if outcome == "unknown"
                || (outcome == "delivered_unconfirmed"
                    && result["insertion_unknown"] == true
                    && result["open_confirmed"] != true)
            {
                // An effect may have happened. Keep it unread without adding a
                // delivery timestamp, fabricating an ACK, or attempting replay.
                local.finish_wake_batch(
                    row,
                    first,
                    "STORED_PASSIVE",
                    Some("wake_outcome_unknown"),
                    written,
                    written
                        && result["queue_confirmed"] == true
                        && result["insertion_unknown"] != true,
                    false,
                    false,
                )?;
                return Ok(());
            }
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
            match outcome {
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
                        let changed=c.execute("UPDATE local_listeners SET status='UNLISTENED',retirement_reason='hard_exit',dispatcher_token=NULL,lease_until_ms=0,wake_child_pid=NULL,wake_child_start=NULL,updated_at=? WHERE hub=? AND listener_id=? AND status='ACTIVE' AND binding_generation=? AND owner_token=? AND dispatcher_token=?", &[json!(now_ms()),json!(hub), json!(id), row["binding_generation"].clone(), row["owner_token"].clone(),first["dispatcher_token"].clone()])?;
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
                    } else {
                        local.release_wake_lease(first)?;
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
                "driver_unavailable"
                    if result["submission_rejected"] == true
                        && batch.iter().all(|row| {
                            row["batch_submitted"] == 0 && row["queue_written"] == 0
                        }) =>
                {
                    // A provider may prove rejection of this effect, but cannot
                    // roll back an earlier attempt whose outcome was uncertain.
                    local.reject_wake_submission(row, first)?;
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
            if lost_claim && !inactive {
                local.defer_lost_wake_claim(row, first)?;
            } else {
                let next = if inactive {
                    "STORED_PASSIVE"
                } else if re_batch {
                    "RECEIVED"
                } else {
                    "DISPATCHING"
                };
                local.finish_wake_batch(row, first, next, reason, false, false, false, re_batch)?;
                local.schedule_wake_retry_for(row, if re_batch { 0 } else { 1500 })?;
            }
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
    let Ok((configured_default, hubs, _)) =
        crate::core::config::try_normalize_existing_config(config)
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
