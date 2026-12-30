//! Delivery reservation, replay, fanout settlement and ACK notifications.
use super::*;

impl HubEngine {
    // A queued delivery can outlive the binding, the inbox policy or its reservation.
    // Apply the same fence at handoff and when a worker asks to start another part.
    pub(super) fn delivery_allowed(
        c: &Connection,
        id: &str,
        frame: &Value,
    ) -> Result<bool, String> {
        let cutoff = signal_cutoff(&stream_config(c, SIGNALS)?, now_ms());
        let Some(current) = one(c, "SELECT s.subject,s.sender_principal_id,s.scoped_reply_recipient,b.principal_id FROM hub_channel_deliveries d JOIN hub_signals s ON s.seq=d.seq AND s.signal_id=d.signal_id JOIN hub_human_channels b ON b.plugin_id=d.plugin_id AND b.principal_id=d.principal_id WHERE d.plugin_id=? AND d.reservation_id=? AND d.status='in_flight' AND b.enabled=1 AND b.binding_generation=? AND s.acked_at_ms IS NULL AND s.created_ms>=?", &[json!(id),frame["delivery_id"].clone(),frame["binding_generation"].clone(),json!(cutoff)])? else { return Ok(false); };
        let node = subject_target(s(&current, "subject")).ok_or("Invalid delivery subject")?;
        Ok(kv_row(c, node)?.is_none_or(|row| {
            let reg = parse(&row, "value");
            reg["human_paused"] != true
                && reg["state"] != "UNLISTENED"
                && principal_ids_equal(s(&row, "principal_id"), s(&current, "principal_id"))
                && (s(&row, "scope") != "self"
                    || principal_ids_equal(
                        s(&row, "principal_id"),
                        s(&current, "sender_principal_id"),
                    )
                    || principal_ids_equal(
                        s(&row, "principal_id"),
                        s(&current, "scoped_reply_recipient"),
                    ))
        }))
    }
    pub(super) fn replay(
        &self,
        plugin: &ChannelPlugin,
        process: &ChannelProcess,
    ) -> Result<(), String> {
        // Reserve only the frame about to cross the pipe. Eligibility and reservation
        // commit together: a busy writer cannot strand any unsent tail in flight.
        for _ in 0..32 {
            let send = self.inner.db.transaction(|c| {
                let Some(send) = Self::reserve(c, plugin, 1)?.pop() else { return Ok(None); };
                let token = &send["delivery_id"];
                let allowed = Self::delivery_allowed(c, &plugin.id, &send)?;
                if !allowed {
                    if send["unsettled_retry"] == true {
                        Self::release_unsettled_reservation(c, &plugin.id, token)?;
                    } else {
                        c.execute("UPDATE hub_channel_deliveries SET status='failed',reservation_id=NULL,next_retry_ms=0 WHERE plugin_id=? AND reservation_id=? AND status='in_flight'", &[json!(plugin.id),token.clone()])?;
                    }
                }
                Ok(allowed.then_some(send))
            })?;
            let Some(send) = send else { break };
            if let Err((started, error)) = process.send_tracked(&send) {
                if started {
                    self.delivery_result(&plugin.id, &json!({"delivery_id":send["delivery_id"],"effect_unknown":true,"error":error}))?;
                } else if send["unsettled_retry"] == true {
                    self.inner.db.transaction(|c| {
                        Self::release_unsettled_reservation(c, &plugin.id, &send["delivery_id"])
                    })?;
                } else {
                    self.delivery_result(&plugin.id, &json!({"delivery_id":send["delivery_id"],"retryable":true,"effect_unknown":false,"error":"Delivery stopped before send"}))?;
                }
                return Err(error);
            }
        }
        Ok(())
    }
    fn release_unsettled_reservation(
        c: &Connection,
        id: &str,
        token: &Value,
    ) -> Result<(), String> {
        // Not sending this reservation says nothing about its predecessor's effect.
        c.execute("UPDATE hub_channel_deliveries SET reservation_id=NULL,delivered_ms=0,next_retry_ms=0 WHERE plugin_id=? AND reservation_id=? AND status='in_flight'", &[json!(id),token.clone()])?;
        Ok(())
    }
    #[cfg(test)]
    pub(super) fn reserve_deliveries(&self, plugin: &ChannelPlugin) -> Result<Vec<Value>, String> {
        self.inner.db.transaction(|c| Self::reserve(c, plugin, 32))
    }
    fn reserve(c: &Connection, plugin: &ChannelPlugin, limit: usize) -> Result<Vec<Value>, String> {
        let (service_cfg, _) = service(c, &plugin.id)?;
        if !ready(plugin, &service_cfg, "hub") {
            return Ok(Vec::new());
        }
        let mut remaining = MAX_RPC_BYTES;
        let now = now_ms();
        let cutoff = signal_cutoff(&stream_config(c, SIGNALS)?, now);
        let mut sends = Vec::new();
        let in_flight=one(c,"SELECT COUNT(*) AS count FROM hub_channel_deliveries WHERE plugin_id=? AND status='in_flight' AND delivered_ms>?",&[json!(plugin.id),json!(now-60_000)])?.map(|row|n(&row,"count")).unwrap_or(0);
        let capacity = 32usize.saturating_sub(in_flight.max(0) as usize).min(limit);
        if capacity == 0 {
            return Ok(sends);
        }
        c.query_while("SELECT principal_id,owner_user,user_config_json,last_delivered_seq,binding_generation FROM hub_human_channels WHERE plugin_id=? AND enabled=1", &[json!(plugin.id)], |b| {
            let config = parse(&b, "user_config_json");
            if !ready(plugin, &config, "user") { return Ok(true); }
            let (node, reg) = find_human(c, &b)?;
            if reg
                .as_ref()
                .is_some_and(|reg| reg["human_paused"] == true || reg["state"] == "UNLISTENED")
            {
                return Ok(true);
            }
            let private = reg.as_ref().is_some_and(|reg| reg["scope"] == "self");
            // Fetch only metadata until the payload fits. Never materialize the entire
            // payload page, or the hex projection used by the opaque stream API.
            let rows=c.query("SELECT seq,signal_id,created_ms,length(CAST(data AS BLOB)) AS bytes FROM hub_signals WHERE created_ms>=?1 AND subject=?2 AND seq>?3 AND acked_at_ms IS NULL AND signal_id<>'' AND (NOT ?4 OR sender_principal_id IN (?5,?6) OR scoped_reply_recipient IN (?5,?6)) AND NOT EXISTS(SELECT 1 FROM hub_channel_deliveries d WHERE d.plugin_id=?7 AND d.principal_id IN (?5,?6) AND d.seq=hub_signals.seq AND d.signal_id=hub_signals.signal_id AND (d.status IN ('delivered','failed_permanent','effect_unknown') OR d.status='in_flight' AND d.delivered_ms>?8 OR d.status='failed' AND d.next_retry_ms>?9)) ORDER BY seq LIMIT ?10",&[json!(cutoff),json!(format!("cito.signal.{node}")),b["last_delivered_seq"].clone(),json!(private),b["principal_id"].clone(),json!(alternate_oidc_principal(s(&b,"principal_id"))),json!(plugin.id),json!(now-60_000),json!(now),json!(capacity-sends.len())])?;
            for row in rows {
                let id = s(&row, "signal_id");
                let size = n(&row,"bytes") as usize + s(&b,"user_config_json").len();
                if size > remaining && !sends.is_empty() { return Ok(false); }
                remaining = remaining.checked_sub(size).ok_or("Delivery exceeds reservation budget")?;
                let mut already_sent_ids = Vec::new();
                let mut fits = true;
                c.query_while("SELECT external_msg_id FROM hub_channel_delivery_msgs WHERE plugin_id=? AND principal_id=? AND seq=? AND signal_id=? ORDER BY rowid", &[json!(plugin.id),b["principal_id"].clone(),row["seq"].clone(),json!(id)], |mut part| {
                    let bytes = s(&part,"external_msg_id").len() + 1;
                    fits = bytes <= remaining && already_sent_ids.len() < 8192;
                    if fits { remaining -= bytes; already_sent_ids.push(part["external_msg_id"].take()); }
                    Ok(fits)
                })?;
                if !fits {
                    if sends.is_empty() { return Err("Delivery receipts exceed reservation budget".into()); }
                    return Ok(false);
                }
                let raw = one(c, "SELECT CAST(data AS TEXT) AS data FROM hub_signals WHERE seq=?", &[row["seq"].clone()])?.ok_or("Missing delivery payload")?;
                let data = parse(&raw, "data");
                let token = random_id("delivery_")?;
                let reserved_ms = now_ms();
                let prior = one(c,
                "SELECT status FROM hub_channel_deliveries WHERE plugin_id=? AND principal_id=? AND seq=? AND signal_id=?",
                &[json!(plugin.id),b["principal_id"].clone(),row["seq"].clone(),json!(id)],
            )?;
                // Retire superseded predecessor warnings before refreshing the reservation timestamp.
                let reservation = one(c,
                "INSERT INTO hub_channel_deliveries(plugin_id,principal_id,signal_id,seq,status,from_listener_id,delivered_ms,reservation_id)
                 VALUES(?1,?2,?3,?4,'in_flight',?5,?6,?7)
                 ON CONFLICT(plugin_id,principal_id,seq,signal_id) DO UPDATE SET
                   status='in_flight',delivered_ms=MAX(hub_channel_deliveries.delivered_ms, excluded.delivered_ms),reservation_id=excluded.reservation_id,from_listener_id=excluded.from_listener_id,
                   last_error=CASE
                     WHEN hub_channel_deliveries.delivered_ms < COALESCE((
                       SELECT MAX(ch.updated_ms, COALESCE(ch.delivery_verified_ms, 0))
                       FROM hub_human_channels ch
                       WHERE ch.plugin_id=hub_channel_deliveries.plugin_id AND ch.principal_id IN (?8,?9)
                       ORDER BY ch.principal_id DESC LIMIT 1
                     ), 0) OR EXISTS (
                       SELECT 1 FROM hub_channel_deliveries newer
                       WHERE newer.plugin_id=hub_channel_deliveries.plugin_id AND newer.principal_id IN (?8,?9)
                         AND newer.seq<>hub_channel_deliveries.seq
                         AND (newer.delivered_ms>hub_channel_deliveries.delivered_ms
                              OR (newer.delivered_ms=hub_channel_deliveries.delivered_ms AND newer.rowid>hub_channel_deliveries.rowid))
                         AND (newer.status='delivered' OR COALESCE(newer.last_error, '') <> '')
                     ) THEN NULL ELSE hub_channel_deliveries.last_error END
                 RETURNING attempts",
                &[json!(plugin.id),b["principal_id"].clone(),json!(id),row["seq"].clone(),data["from"]["listener_id"].clone(),json!(reserved_ms),json!(token),b["principal_id"].clone(),json!(alternate_oidc_principal(s(&b,"principal_id")))],
            )?.ok_or("Delivery reservation was not persisted")?;
                let mut payload = data;
                payload["created_at_ms"] = row["created_ms"].clone();
                payload["to"] = json!({"listener_id":node});
                let mut frame = json!({"op":"deliver","seq":row["seq"],"claim_until_ms":reserved_ms+60_000,"already_sent_ids":already_sent_ids,"delivery_id":token,"binding_generation":b["binding_generation"],"principal_id":b["principal_id"],"user":b["owner_user"],"config":config,"signal":payload});
                match prior.as_ref().map(|row| s(row, "status")) {
                    Some("failed") => frame["retry_safe"] = json!(true),
                    Some("in_flight") => frame["unsettled_retry"] = json!(true),
                    _ => {}
                }
                if n(&reservation, "attempts") > 0 {
                    frame["attempt_spent"] = json!(true);
                }
                sends.push(frame);
            }
            Ok(sends.len() < capacity)
        })?;
        Ok(sends)
    }
    pub(super) fn delivery_result(&self, id: &str, f: &Value) -> Result<Value, String> {
        let mut events = Vec::new();
        let mut ack_frames = Vec::new();
        let settlement = self.inner.db.transaction(|c| {
            let token = required(f, "delivery_id")?;
            let Some(row) = one(c, "SELECT * FROM hub_channel_deliveries WHERE plugin_id=? AND reservation_id=? AND status='in_flight'", &[json!(id),json!(token)])? else { return Ok(Value::Null); };
            let now = now_ms();
            let pid = s(&row, "principal_id");
            let invalid_ids = f.get("external_msg_ids").is_some_and(|ids| !ids.as_array().is_some_and(|ids| ids.iter().all(valid_external_message_id)))
                || f.get("external_msg_id").is_some_and(|id| !id.is_null() && !valid_external_message_id(id));
            let effect = effect_unknown(f);
            if !invalid_ids && effect.is_ok() {
                let mut external = f["external_msg_ids"].as_array().cloned().unwrap_or_default();
                if let Some(primary) = f["external_msg_id"].as_str() {
                    if !external.contains(&json!(primary)) { external.push(json!(primary)); }
                }
                for ext in external {
                    let ext = ext.as_str().ok_or("INVALID_INPUT: external message IDs must be strings")?;
                    c.execute("INSERT INTO hub_channel_delivery_msgs(plugin_id,principal_id,external_msg_id,signal_id,from_listener_id,seq) VALUES(?,?,?,?,?,?) ON CONFLICT DO NOTHING",
                        &[json!(id),row["principal_id"].clone(),json!(ext),row["signal_id"].clone(),json!(s(&row,"from_listener_id")),row["seq"].clone()])?;
                }
                if f["progress"] == true && effect == Ok(false) {
                    c.execute("UPDATE hub_channel_deliveries SET delivered_ms=MAX(delivered_ms, ?) WHERE plugin_id=? AND reservation_id=? AND status='in_flight'", &[json!(now),json!(id),json!(token)])?;
                    return Ok(Value::Null);
                }
            }
            // Older workers only identified local backpressure by its diagnostic.
            let not_sent = effect == Ok(false) && f["retryable"] == true && f["ok"] != true
                && (f["deferred"] == true || matches!(s(f, "error"), "Outbound queue is full" | "Delivery reservation expired before send" | "Delivery stopped before send"));
            let (status, retry_at, error, attempts_spent, reservation) = if let Err(reason) = effect {
                ("effect_unknown", 0, json!(reason), 0, Some(token))
            } else if invalid_ids {
                ("effect_unknown", 0, json!("Channel returned invalid delivery message IDs"), 0, Some(token))
            } else if not_sent {
                ("failed", retry_time(f, 0, now), f["error"].clone(), 0, None)
            } else {
                let (status, retry_at) = delivery_transition(f, n(&row, "attempts").max(0), now);
                let error = match status {
                    "delivered" => Value::Null,
                    "effect_unknown" if f["error"].as_str().is_none() => json!("Channel returned no valid delivery status"),
                    _ => f["error"].clone(),
                };
                (status, retry_at, error, 1, Some(token))
            };
            retire_channel_warnings(c, id, pid, Some(n(&row, "seq")))?;
            let delivered_ms = next_outcome_ms(c, id, pid)?;
            // Warning watermarks and reservations cannot extend the return window.
            let outcome_ms = if not_sent && status == "failed" { row["outcome_ms"].clone() } else { json!(now) };
            c.execute("UPDATE hub_channel_deliveries SET rowid=(SELECT MAX(rowid)+1 FROM hub_channel_deliveries),status=?,delivered_ms=?,outcome_ms=?,attempts=attempts+?,next_retry_ms=?,last_error=?,reservation_id=? WHERE plugin_id=? AND reservation_id=?",
                &[json!(status),json!(delivered_ms),outcome_ms,json!(attempts_spent),json!(retry_at),error,json!(reservation),json!(id),json!(token)])?;
            if status == "delivered" {
                verify_delivery(c, id, pid, delivered_ms)?;
            }
            if matches!(status, "delivered" | "failed_permanent" | "effect_unknown") {
                let candidates = [(pid.to_owned(), n(&row, "seq"))];
                self.settle_fanout_acks(c, id, &candidates, &mut events, &mut ack_frames)?;
            }
            Ok(if f["acknowledge_settlement"] == true {
                json!({"op":"delivery_settled","delivery_id":token,"principal_id":pid,"signal_id":s(&row,"signal_id"),"status":status})
            } else {
                Value::Null
            })
        })?;
        self.publish_post_commit(events, ack_frames);
        Ok(settlement)
    }
    pub(super) fn settle_fanout_acks(
        &self,
        c: &Connection,
        id: &str,
        candidates: &[(String, i64)],
        events: &mut Vec<Value>,
        ack_frames: &mut Vec<(String, Value)>,
    ) -> Result<(), String> {
        let mut seen = std::collections::HashSet::new();
        for (pid, seq) in candidates {
            let (human_id, reg) = find_human(c, &json!({"principal_id":pid}))?;
            if reg.is_some_and(|r| r["human_ack_on_delivery"].as_bool().unwrap_or(true))
                && seen.insert((human_id.clone(), seq))
                && self.delivery_fanout_succeeded(c, pid, &human_id, *seq)?
            {
                let Some(row) = one(
                    c,
                    "SELECT signal_id FROM hub_signals WHERE seq=?",
                    &[json!(seq)],
                )?
                else {
                    continue;
                };
                let signal_id = &row["signal_id"];
                let request = json!({"node_id":human_id,"signal_ids":[signal_id],"channel_id":format!("hub:{id}")});
                let receipt = ack(c, &request, None, events)?;
                ack_frames.extend(Self::ack_frames(c, &receipt)?);
            }
        }
        Ok(())
    }
    pub(super) fn publish_post_commit(&self, events: Vec<Value>, ack_frames: Vec<(String, Value)>) {
        for event in events {
            self.emit(event);
        }
        if let Err(error) = self.send_ack_frames(ack_frames) {
            eprintln!("Post-commit acknowledgment notification failed: {error}");
        }
    }
    fn delivery_fanout_succeeded(
        &self,
        c: &Connection,
        pid: &str,
        human_id: &str,
        seq: i64,
    ) -> Result<bool, String> {
        let alias = alternate_oidc_principal(pid);
        let bindings = c.query(
            "SELECT b.plugin_id, b.user_config_json,
                    (SELECT d.status FROM hub_channel_deliveries d
                     WHERE d.plugin_id=b.plugin_id AND d.principal_id IN (?1,?2)
                       AND d.seq=s.seq AND d.signal_id=s.signal_id
                       AND d.status IN ('delivered','failed_permanent','effect_unknown')
                     ORDER BY (d.status='delivered') DESC LIMIT 1) AS outcome
             FROM hub_signals s JOIN hub_human_channels b ON s.seq>b.last_delivered_seq
             WHERE s.subject=?3 AND s.seq=?4 AND s.acked_at_ms IS NULL
               AND b.principal_id IN (?1,?2) AND b.enabled=1",
            &[
                json!(pid),
                json!(alias),
                json!(format!("cito.signal.{human_id}")),
                json!(seq),
            ],
        )?;
        let mut delivered = false;
        for binding in bindings {
            let Ok(plugin) = self.plugin(s(&binding, "plugin_id")) else {
                continue;
            };
            let (service_cfg, _) = service(c, &plugin.id)?;
            if !ready(&plugin, &service_cfg, "hub")
                || !ready(&plugin, &parse(&binding, "user_config_json"), "user")
            {
                continue;
            }
            if binding["outcome"].is_null() {
                return Ok(false);
            }
            delivered |= binding["outcome"] == "delivered";
        }
        // A terminal failure can finish fanout, but only a successful delivery earns an ack.
        Ok(delivered)
    }
    pub(super) fn ack_frames(c: &Connection, p: &Value) -> Result<Vec<(String, Value)>, String> {
        let Some(node) = kv_row(c, s(p, "node_id"))? else {
            return Ok(Vec::new());
        };
        if parse(&node, "value")["harness"] != "human" {
            return Ok(Vec::new());
        }
        let mut groups = std::collections::BTreeMap::<i64, Vec<Value>>::new();
        for row in c.query("SELECT signal_id,seq,acked_at_ms FROM hub_signals WHERE subject=? AND acked_at_ms IS NOT NULL AND created_ms>=? AND seq IN (SELECT value FROM json_each(?)) ORDER BY seq",
            &[json!(format!("cito.signal.{}",s(p,"node_id"))),json!(signal_cutoff(&stream_config(c,SIGNALS)?,now_ms())),json!(p["seqs"].to_string())])? {
            groups.entry(n(&row,"acked_at_ms")).or_default().push(row);
        }
        if groups.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for b in c.query("SELECT * FROM hub_human_channels WHERE enabled=1", &[])? {
            if !principal_ids_equal(s(&b, "principal_id"), s(&node, "principal_id")) {
                continue;
            }
            for (at, rows) in &groups {
                let seqs = rows.iter().map(|row| &row["seq"]).collect::<Vec<_>>();
                let ids = rows.iter().map(|row| &row["signal_id"]).collect::<Vec<_>>();
                let ext = c.query("SELECT m.external_msg_id FROM hub_channel_delivery_msgs m JOIN hub_signals s USING(seq,signal_id) WHERE m.plugin_id=? AND m.principal_id=? AND m.seq IN (SELECT value FROM json_each(?)) ORDER BY m.rowid",
                    &[b["plugin_id"].clone(), b["principal_id"].clone(), json!(json!(seqs).to_string())])?.into_iter().map(|mut row|row["external_msg_id"].take()).collect::<Vec<_>>();
                out.push((s(&b,"plugin_id").to_owned(),json!({"op":"on_acked","principal_id":b["principal_id"],"signal_ids":ids,"seqs":seqs,"acked_at_ms":at,"external_msg_ids":ext,"user_config":parse(&b,"user_config_json")})));
            }
        }
        Ok(out)
    }
    pub(super) fn notify_ack(&self, p: &Value) -> Result<(), String> {
        let frames = self.inner.db.transaction(|c| Self::ack_frames(c, p))?;
        self.send_ack_frames(frames)
    }
    fn send_ack_frames(&self, frames: Vec<(String, Value)>) -> Result<(), String> {
        let mut first_error = None;
        for (id, frame) in frames {
            let proc = self
                .inner
                .processes
                .lock()
                .map_err(|_| "Process lock poisoned")?
                .get(&id)
                .cloned();
            if let Some(proc) = proc {
                if let Err(error) = proc.send(&frame) {
                    first_error.get_or_insert(error);
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

pub(super) fn valid_external_message_id(value: &Value) -> bool {
    value.as_str().is_some_and(|id| {
        !id.trim().is_empty()
            && !id
                .chars()
                .any(crate::core::identity::is_single_line_control)
    })
}

pub(super) fn effect_unknown(frame: &Value) -> Result<bool, &'static str> {
    match frame.get("effect_unknown") {
        None => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        _ => Err("Channel returned invalid effect_unknown"),
    }
}
pub(super) fn delivery_transition(frame: &Value, attempts: i64, now: i64) -> (&'static str, i64) {
    if effect_unknown(frame) != Ok(false) || frame["ok"].as_bool().is_none() {
        ("effect_unknown", 0)
    } else if frame["ok"] == true {
        ("delivered", 0)
    } else if frame.get("retryable").is_some_and(|retry| *retry != true) || attempts >= 5 {
        ("failed_permanent", 0)
    } else {
        ("failed", retry_time(frame, attempts, now))
    }
}

fn retry_time(frame: &Value, attempts: i64, now: i64) -> i64 {
    let delay = frame["retry_after"]
        .as_u64()
        .unwrap_or(0)
        .saturating_mul(1000)
        .min(i64::MAX as u64) as i64;
    now.saturating_add((2_000_i64 << attempts.clamp(0, 5)).min(60_000).max(delay))
}
