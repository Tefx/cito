//! Inbox selection, local acknowledgements and Hub delivery.
use super::*;
use crate::core::primitives::scoped_id;

pub(in crate::core::daemon) struct AckRetry {
    authority: Arc<str>,
    due: Instant,
    backoff: crate::support::RetryBackoff,
}

type InboxQualifiers<'a> = HashMap<&'a str, QualifierResolution>;

#[test]
fn legacy_single_row_without_room_for_reply_does_not_auto_ack() -> Result<(), String> {
    use crate::core::state::{INBOX_SIGNAL_BYTES, SINGLE_ROW_RESERVE};
    let mut f = super::super::event_tests::Fixture::new()?;
    let s = &mut f.service;
    let caller = json!({"harness":"agent","session_id":"initial","title":"Review"});
    let node = s.listen("local", &json!({"about":"Review"}), &caller)?;
    let id = &node["canonical_listener_id"];
    let sender = crate::core::identity::listener_id("none#bob", "agent", "other");
    s.state.db.execute("INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_harness,from_listener_id,from_title,message,created_at,expires_at_ms,state,hub_url,principal_id) SELECT hub,'prior',listener_id,1,binding_generation,'bob','host','agent',?,'Sender','','now',?,'RECEIVED',hub_url,principal_id FROM local_listeners WHERE hub='local' AND listener_id=?", &[json!(sender),json!(now_ms()+60_000),id.clone()])?;
    let mut base =
        s.inbox("local", &json!({"hub":"local","ack_all":false}), &caller)?["signals"][0].take();
    let from = base["from"].as_object_mut().unwrap();
    assert!(from.remove("reply_address").is_some());
    from.remove("display_address");
    let size = INBOX_SIGNAL_BYTES + SINGLE_ROW_RESERVE - json!(base.to_string()).to_string().len();
    s.state.db.execute(
        "UPDATE local_signals SET message=? WHERE signal_id='prior'",
        &[json!("x".repeat(size))],
    )?;
    let result = s.inbox("local", &json!({"hub":"local"}), &caller)?;
    assert_eq!(
        result["signals"][0]["message"].as_str().unwrap().len(),
        size
    );
    assert!(result["signals"][0]["from"].get("reply_address").is_none());
    assert_eq!(result["acknowledged_count"], 0);
    assert_eq!(
        s.inbox("local", &json!({"hub":"local","ack_all":true}), &caller)?["acknowledged_count"],
        1
    );
    Ok(())
}

impl DaemonService {
    pub(super) fn inbox(&self, hub: &str, args: &Value, caller: &Value) -> Result<Value, String> {
        let limit = args
            .get("limit")
            .map_or(Some(50), json_integer_u64)
            .filter(|&n| n <= 1000)
            .ok_or("INVALID_INPUT: limit must be 1..1000")?;
        let mut bindings = serde_json::Map::new();
        let mut addresses = HashMap::new();
        let mut warnings = Vec::new();
        for (name, slot) in &self.slots {
            if args["hub"].is_string() && name != hub {
                continue;
            }
            if !slot.auth_valid() {
                let message = "UNAUTHORIZED: Hub requires authentication";
                if args["hub"].is_string() {
                    return Err(message.into());
                }
                warnings.push(json!({"hub":name,"message":message}));
                continue;
            }
            let id = crate::core::registration::local_node_id(
                &self.state,
                slot,
                string(caller, "harness"),
                string(caller, "session_id"),
            )?;
            bindings.insert(name.clone(), json!(id));
            addresses.insert(
                name.as_str(),
                super::super::projection::address_peers(&self.state, slot),
            );
        }
        let mut qualifiers = HashMap::new();
        if let Some(ids) = args["ack_ids"].as_array().filter(|ids| !ids.is_empty()) {
            let (_, configs, _) = self.hub_projection_config();
            for selector in ids {
                let Some(raw) = InboxAckSelector::reference(selector) else {
                    continue;
                };
                let reference = if selector.is_string() {
                    raw.strip_prefix("batch/").unwrap_or(raw)
                } else {
                    raw
                };
                let prefix =
                    reference_qualifier(reference.strip_prefix("signal/").unwrap_or(reference));
                if let Some(prefix) = prefix.filter(|prefix| !qualifiers.contains_key(prefix)) {
                    qualifiers.insert(prefix, self.reference_hub(prefix, &configs)?);
                }
            }
        }
        let bindings = Value::String(Value::Object(bindings).to_string());
        let channel = format!("{}:{}", self.host_id, string(caller, "harness"));
        let mut result = self.state.db.transaction(|db| {
            self.read_and_ack_inbox(
                db,
                args,
                &bindings,
                &channel,
                limit as usize,
                (&addresses, &qualifiers),
            )
        })?;
        // A HashMap iteration must not reorder diagnostics across identical inbox reads.
        warnings.sort_unstable_by(|a, b| string(a, "hub").cmp(string(b, "hub")));
        result["warnings"] = json!(warnings);
        Ok(result)
    }

    fn read_and_ack_inbox(
        &self,
        db: &crate::core::database::Connection,
        args: &Value,
        bindings: &Value,
        channel: &str,
        limit: usize,
        (addresses, qualifiers): (&HashMap<&str, Vec<Value>>, &InboxQualifiers<'_>),
    ) -> Result<Value, String> {
        let ack_all = args["ack_all"]
            .as_bool()
            .unwrap_or(args["ack_ids"].is_null());
        // Sort metadata only. Load payloads by primary key until the wire page is full.
        let bound = "SELECT s.hub,s.listener_id,s.signal_id,s.seq,s.hub_url,s.principal_id,s.acknowledged_at_ms,l.harness AS target_harness,l.hub_url AS target_hub_url,l.status AS target_status,l.principal_id AS target_principal_id FROM json_each(?1) b JOIN local_signals s ON s.hub=b.key AND s.listener_id=b.value JOIN local_listeners l ON l.hub=s.hub AND l.listener_id=s.listener_id AND s.retired_signal_id IS NULL";
        let unread = format!("{bound} WHERE s.acknowledged_at_ms IS NULL");
        let is_current = |row: &Value| {
            self.slots.get(string(row, "hub")).is_some_and(|slot| {
                slot.matches_endpoint(string(row, "target_hub_url"))
                    && crate::core::auth::principal_matches(
                        string(row, "target_principal_id"),
                        &slot.identity,
                    )
                    && crate::core::state::joined_signal_is_current(row)
            })
        };
        let mut selected =
            std::collections::BTreeMap::<(String, String), BTreeMap<(String, i64), Value>>::new();
        let mut select = |r: &Value| {
            selected
                .entry((string(r, "hub").into(), string(r, "listener_id").into()))
                .or_default()
                .insert(
                    (
                        string(r, "signal_id").into(),
                        r["seq"].as_i64().unwrap_or_default(),
                    ),
                    r.clone(),
                );
        };
        // MCP embeds the JSON payload as a string. Count the escaped wire bytes;
        // reserve 1 MiB for the request ID and headroom for framing and metadata.
        use std::fmt::Write;
        let mut remaining = INBOX_SIGNAL_BYTES;
        let mut signals = Vec::new();
        let mut oversized = crate::core::mcp_protocol::InboxOversized::default();
        db.query_while(&format!("{unread} ORDER BY s.created_at,s.hub,s.seq,s.signal_id"), std::slice::from_ref(bindings), |key| {
            if !is_current(&key) { return Ok(true); }
            let row = db.query("SELECT * FROM local_signals WHERE hub=? AND signal_id=? AND seq=?", &[key["hub"].clone(),key["signal_id"].clone(),key["seq"].clone()])?.pop().ok_or("STATE_ERROR: Inbox row missing")?;
            let hub = string(&row, "hub");
            let slot = self.slot(hub)?;
            let trust = crate::core::state::effective_trust(string(&slot.config, "url"), row["remote_ingress"].as_i64(), slot.route_trust());
            let reference = self.scoped_signal(hub, string(&row, "signal_id"));
            let mut signal = json!({"hub":hub,"trust":trust.as_str(),"signal_id":reference,"seq":row["seq"],"from":{"user":row["from_user"],"host_name":row["from_host_name"],"harness":row["from_harness"],"listener_id":row["from_listener_id"],"title":row["from_title"],"about":row["from_about"]},"message":row["message"],"in_reply_to":row["in_reply_to"].as_str().map(|id|self.scoped_signal(hub,id)),"created_at":row["created_at"],"held_reason":row["held_reason"]});
            // Reserve the two outer quotes counted by single-row admission.
            // This also covers the comma between consecutive rows in a page.
            let reserve = if signals.is_empty() { SINGLE_ROW_RESERVE } else { 0 };
            let mut budget = TextBudget(remaining.saturating_sub(2) + reserve);
            if write!(budget, "{signal}").is_err() {
                let mut empty_budget = TextBudget(INBOX_SIGNAL_BYTES + SINGLE_ROW_RESERVE - 2);
                if signals.is_empty() || write!(empty_budget, "{signal}").is_err() {
                    oversized.record(hub, string(&signal, "signal_id"), &key["seq"]);
                    return Ok(true);
                }
                return Ok(false);
            }
            let address = json!(super::super::projection::sender_display_address(
                hub, &self.config.default_hub, row["from_listener_id"].as_str(),
                string(&row, "from_user"), string(&row, "from_harness"),
                addresses.get(hub).map(Vec::as_slice).unwrap_or_default(), &slot.identity,
            ));
            // Never spend the last bytes on a label and implicitly acknowledge a
            // replyable signal without its route. Retry a partial page on the next read.
            let route = super::super::projection::sender_route(hub, row["from_listener_id"].as_str());
            let mut route_omitted = false;
            if let Some(route) = route {
                let reply = json!(scoped_id(hub, &route, true));
                if write!(budget, ",\"reply_address\":{reply}").is_ok() {
                    signal["from"]["reply_address"] = reply;
                } else if !signals.is_empty() {
                    return Ok(false);
                } else {
                    route_omitted = true;
                }
            }
            if !route_omitted && write!(budget, ",\"display_address\":{address}").is_ok() {
                remaining = budget.0.saturating_sub(reserve);
                signal["from"]["display_address"] = address;
            } else if signals.is_empty() {
                // A legacy base row can spend the reserve itself. Omit the
                // optional address rather than charging a second reserve.
                remaining = 0;
            } else {
                return Ok(false);
            }
            let explicit_ack = args["ack_all"] == true;
            if ack_all && (key["target_harness"] != "human" || explicit_ack) && (!route_omitted || explicit_ack) { select(&key); }
            signals.push(signal);
            Ok(remaining > 0 && signals.len() < limit)
        })?;
        for raw in args["ack_ids"].as_array().into_iter().flatten() {
            let explicit = args["hub"].as_str();
            let selector = InboxAckSelector::parse_value(raw, |name| {
                qualifiers
                    .get(name)
                    .is_some_and(QualifierResolution::recognized)
            })
            .ok_or("INVALID_INPUT: Invalid ack ID or publication selector")?;
            // Resolve against retained authority-bound rows, then select only unread
            // matches. Replaying a bare ACK must not silently move to another Hub.
            let (scoped_hub, id, seq, columns): (_, _, _, &[_]) = match selector {
                InboxAckSelector::Signal { hub, id, seq } => (hub, id, seq, &["signal_id"]),
                InboxAckSelector::Batch { hub, id } => (Some(hub), id, None, &["batch_id"]),
                InboxAckSelector::LegacyBatchOrSignal { hub, id } => {
                    (hub, id, None, &["batch_id", "signal_id"])
                }
            };
            let scoped_hub = match scoped_hub {
                Some(name) => match qualifiers.get(name) {
                    Some(QualifierResolution::StaleHistorical) => {
                        return Err("INVALID_INPUT: Ack hub outside inbox".into())
                    }
                    Some(QualifierResolution::Resolved(target)) => Some(target.as_str()),
                    Some(QualifierResolution::Unknown) | None => Some(name),
                },
                None => None,
            };
            if scoped_hub
                .zip(explicit)
                .is_some_and(|(prefix, hub)| prefix != hub)
            {
                return Err("INVALID_INPUT: Ack hub outside inbox".into());
            }
            let params = [
                bindings.clone(),
                json!(scoped_hub.or(explicit)),
                json!(id),
                json!(seq),
            ];
            let mut matched_hub = None;
            let mut namespaces = 0;
            for column in columns {
                let mut found = false;
                db.query_while(
                    &format!("{bound} WHERE (?2 IS NULL OR s.hub=?2) AND s.{column}=?3 AND (?4 IS NULL OR s.seq=?4)"),
                    &params,
                    |row| {
                        if is_current(&row) {
                            if found && *column == "signal_id" && matched_hub.as_ref() == Some(&row["hub"]) {
                                return Err(crate::core::identity::AMBIGUOUS_ACK_PUBLICATION.into());
                            }
                            found = true;
                            if matched_hub.get_or_insert_with(|| row["hub"].clone()) != &row["hub"]
                            {
                                return Err(
                                    "INVALID_INPUT: Ambiguous ack ID; use hub prefix".into()
                                );
                            }
                            if row["acknowledged_at_ms"].is_null() {
                                select(&row);
                            }
                        }
                        Ok(true)
                    },
                )?;
                namespaces += usize::from(found);
            }
            if namespaces > 1 {
                return Err("INVALID_INPUT: Ambiguous batch_ ack ID; use signal/<hub>:<id> or batch/<hub>:<id>".into());
            }
        }
        let mut count = 0;
        for ((hub, node), rows) in selected {
            for row in rows.values() {
                count += usize::from(crate::core::state::acknowledge_current(db, row, channel)?);
            }
            crate::core::state::reconcile_wake_retry(db, &hub, &node)?;
        }
        let mut result = json!({"ok":true,"signals":signals,"acknowledged_count":count,"replay_gap_detected":false,"replay_gap_range":null});
        oversized.append_to(&mut result);
        Ok(result)
    }

    pub(in crate::core::daemon) fn flush_acks(&mut self) {
        if let Ok(mut retries) = self.hub_workers.ack_backoff.lock() {
            retries.retain(|hub, retry| {
                self.slots.get(hub).is_some_and(|slot| {
                    slot.authority_id == retry.authority && !slot.closed.load(Ordering::Acquire)
                })
            });
        }
        for (hub, slot) in &self.access.slots {
            if !slot.can_schedule_rpc() {
                continue;
            }
            if self.hub_workers.ack_backoff.lock().is_ok_and(|retries| {
                retries
                    .get(hub)
                    .is_some_and(|retry| retry.due > Instant::now())
            }) {
                continue;
            }
            let worker_key = (hub.clone(), HubWorker::Acks);
            if self
                .hub_workers
                .workers
                .get(&worker_key)
                .is_some_and(|w| !w.is_finished())
            {
                continue;
            }
            // A migrated intent with no proven publication remains on disk,
            // but must never be sent (or consume a slot in the sendable page).
            const PENDING: &str =
                "FROM pending_hub_acks WHERE hub=? AND hub_url=? AND principal_id IN (?,?) AND seq>0";
            let authority = [
                json!(hub),
                json!(slot.binding_url()),
                slot.identity["principal_id"].clone(),
                slot.identity["legacy_principal_id"].clone(),
            ];
            if !self
                .state
                .db
                .query(&format!("SELECT 1 {PENDING} LIMIT 1"), &authority)
                .is_ok_and(|rows| !rows.is_empty())
            {
                continue;
            }
            let slot = slot.clone();
            let db = self.state.db.clone();
            let backoff = self.hub_workers.ack_backoff.clone();
            let flush = move || {
                // Filter by authority before paging; retired profiles must not
                // starve the current one, even when their rows sort first.
                let Ok(rows) = db.read(|c| {
                    let mut authority = authority;
                    authority[1] = json!(slot.binding_url());
                    c.query(
                        &format!("SELECT * {PENDING} ORDER BY acked_at_ms LIMIT 256"),
                        &authority,
                    )
                }) else {
                    return;
                };
                // A Hub ACK carries one node and one source channel. Keep the oldest
                // batch first even when newer signals for that node are interleaved.
                let mut batches = BTreeMap::<_, Vec<_>>::new();
                for row in &rows {
                    batches
                        .entry((string(row, "node_id"), string(row, "channel_id")))
                        .or_default()
                        .push(row);
                }
                let mut batches: Vec<_> = batches.into_iter().collect();
                batches.sort_by_key(|(_, batch)| batch[0]["acked_at_ms"].as_u64());
                let mut failed = false;
                for ((node, channel), batch) in batches {
                    let signals = batch
                        .iter()
                        .map(|row| json!({"signal_id":row["signal_id"],"seq":row["seq"]}))
                        .collect::<Vec<_>>();
                    let request = json!({"node_id":node,"channel_id":channel,"signals":signals});
                    let receipt = match slot.rpc("signal_ack", &request) {
                        Ok(result) if result["acknowledgments"].is_array() => result,
                        Ok(_) => {
                            failed = true;
                            continue;
                        }
                        // This targeted 403 means the deleted registration cannot
                        // accept its ACK. Unrelated auth failures remain retryable.
                        Err(e)
                            if {
                                let (code, detail) = coded_error(&e);
                                ErrorCode::from_wire(code) == Some(ErrorCode::Forbidden)
                                    && detail == " target registration not found"
                            } =>
                        {
                            Value::Null
                        }
                        Err(_) => {
                            failed = true;
                            continue;
                        }
                    };
                    // Reload may have synchronized the spelling while the ACK was in flight.
                    if db.transaction(|c| {
                        if slot.closed.load(Ordering::Acquire) {
                            return Err(STALE_HUB.into());
                        }
                        let url = json!(slot.binding_url());
                        for row in batch {
                            if let Some(ack) = receipt["acknowledgments"].as_array().into_iter().flatten()
                                .find(|ack| ack["seq"] == row["seq"] && ack["signal_id"] == row["signal_id"]) {
                                let signal = json!({"hub":row["hub"],"listener_id":row["node_id"],"signal_id":row["signal_id"],"seq":row["seq"],"hub_url":url,"principal_id":row["principal_id"]});
                                crate::core::state::apply_hub_ack(c, &signal, ack)?;
                            }
                            c.execute("DELETE FROM pending_hub_acks WHERE hub=? AND node_id=? AND signal_id=? AND seq IS ? AND hub_url=? AND principal_id=? AND acked_at_ms=? AND channel_id=?", &[row["hub"].clone(),row["node_id"].clone(),row["signal_id"].clone(),row["seq"].clone(),url.clone(),row["principal_id"].clone(),row["acked_at_ms"].clone(),row["channel_id"].clone()])?;
                        }
                        Ok(())
                    }).is_err() {
                        failed = true;
                        break;
                    }
                }
                if let Ok(mut retries) = backoff.lock() {
                    if slot.closed.load(Ordering::Acquire) {
                        return;
                    }
                    if failed {
                        let retry = retries
                            .entry(slot.name.clone())
                            .or_insert_with(|| AckRetry {
                                authority: slot.authority_id.clone(),
                                due: Instant::now(),
                                backoff: Default::default(),
                            });
                        retry.due = Instant::now() + retry.backoff.failed();
                    } else {
                        retries.remove(&slot.name);
                    }
                }
            };
            match thread::Builder::new().spawn(flush) {
                Ok(worker) => {
                    self.hub_workers.workers.insert(worker_key, worker);
                }
                Err(error) => eprintln!("cito: cannot start ACK flush: {error}"),
            }
        }
    }
}
