//! Inbound channel pairing and replies, return addresses and reply publication.
use super::*;

impl HubEngine {
    #[cfg(test)]
    pub(super) fn redeem(&self, id: &str, f: &Value) -> Result<Value, String> {
        self.redeem_pair(id, f, false)
    }
    pub(super) fn redeem_pair(
        &self,
        id: &str,
        f: &Value,
        from_reader: bool,
    ) -> Result<Value, String> {
        let plugin = self.plugin(id)?;
        // A detached reader may already be inside its callback when shutdown
        // begins. Serialize its entire binding commit with checked removal.
        let processes = self
            .inner
            .processes
            .lock()
            .map_err(|_| "Process lock poisoned")?;
        let process = processes.get(id).cloned();
        if from_reader && process.is_none() {
            return Err("UNAVAILABLE: Channel reader is stopping".into());
        }
        let mut events = Vec::new();
        let mut ack_frames = Vec::new();
        let (mut result, changed) = self.inner.db.transaction(|c| {
            if f["is_private_chat"] != true {
                return Err("FORBIDDEN: pairing requires a private conversation".into());
            }
            let chat = required(f, "external_chat_id")?;
            let user = required(f, "external_user_id")?;
            let code = required(f, "code")?.trim();
            let row = one(c, "SELECT * FROM hub_pairing_codes WHERE code=? AND plugin_id=?",
                &[json!(code), json!(id)])?.ok_or("INVALID_INPUT: expired or consumed pairing code")?;
            if parse(&row, "redemption_json") == json!([chat, user]) {
                return Ok((json!({"op":"pair_ack","code":code,"ok":true,"duplicate":true,"owner_user":row["owner_user"],"error":null}), false));
            }
            if !row["consumed_ms"].is_null() || n(&row, "expires_ms") <= now_ms() {
                return Err("INVALID_INPUT: expired or consumed pairing code".into());
            }
            validate_config(&plugin, &f["user_config_patch"], "user")?;
            let pid = s(&row,"principal_id");
            let old = channel_binding(c,id,pid)?;
            let binding_pid = old.as_ref().map_or(pid, |b| s(b,"principal_id"));
            let mut config = old.as_ref().map(|b| parse(b, "user_config_json")).unwrap_or(json!({}));
            merge_channel_config(&plugin, "user", &mut config, &f["user_config_patch"], false);
            config["_external_chat_id"] = json!(chat);
            config["_external_user_id"] = json!(user);
            if plugin.channel.pairing["manualOutboundOnly"] == true {
                config["_paired"] = json!(true);
            }
            let updated_ms = retire_channel_warnings(c, id, binding_pid, None)?;
            let (service_cfg, _) = service(c, id)?;
            let active = ready(&plugin, &service_cfg, "hub") && ready(&plugin, &config, "user");
            let boundary = if let Some(old) = old.as_ref().filter(|old| n(old,"enabled") != 0) { n(old,"last_delivered_seq") } else { max_seq(c)? };
            c.execute("INSERT INTO hub_human_channels(principal_id,plugin_id,owner_user,enabled,user_config_json,display_label,last_delivered_seq,updated_ms,remote_ingress) VALUES(?,?,?,1,?,?,?,?,?) ON CONFLICT(principal_id,plugin_id) DO UPDATE SET binding_generation=binding_generation+1,remote_ingress=excluded.remote_ingress,enabled=1,user_config_json=excluded.user_config_json,display_label=excluded.display_label,last_delivered_seq=excluded.last_delivered_seq,updated_ms=MAX(updated_ms,excluded.updated_ms)",
                &[json!(binding_pid), json!(id), row["owner_user"].clone(), json!(channel_config_json(&config)?), f["display_label"].clone(), json!(boundary), json!(updated_ms),row["remote_ingress"].clone()])?;
            let candidates = replace_destination(c, &plugin, binding_pid, old.as_ref().map(|b|parse(b,"user_config_json")).as_ref(), &config)?;
            c.execute("UPDATE hub_channel_deliveries SET status='failed',attempts=0,next_retry_ms=0,last_error=NULL WHERE plugin_id=? AND principal_id IN (?,?) AND status='failed_permanent'", &[json!(id),json!(binding_pid),json!(alternate_oidc_principal(binding_pid))])?;
            verify_delivery(c, id, binding_pid, updated_ms)?;
            c.execute("UPDATE hub_pairing_codes SET consumed_ms=?,redemption_json=? WHERE code=?", &[json!(now_ms()), json!(json!([chat,user]).to_string()), json!(code)])?;
            let binding = one(c, "SELECT * FROM hub_human_channels WHERE principal_id=? AND plugin_id=?",
                &[json!(binding_pid), json!(id)])?.ok_or("Binding missing")?;
            attach(c, &binding, active, self.inner.default_human_scope, Some(&plugin))?;
            self.settle_fanout_acks(c, id, &candidates, &mut events, &mut ack_frames)?;
            Ok((json!({"op":"pair_ack","code":code,"ok":true,"owner_user":row["owner_user"],"error":null}), true))
        })?;
        drop(processes);
        self.publish_post_commit(events, ack_frames);
        if !changed {
            return Ok(result);
        }
        self.emit(json!({"type":"kv"}));
        // The callback runs on the child's reader thread; configure is a one-way write.
        if let Some(p) = process {
            if let Err(error) = self.configure_process(id, &p) {
                result["maintenance_warning"] = json!(error);
            }
        }
        Ok(result)
    }
    pub(super) fn chat_started(&self, id: &str, frame: &Value) -> Result<Value, String> {
        let update = required(frame, "update_id")?;
        let plugin = self.plugin(id)?;
        let (duplicate, matched) = self.inner.db.transaction(|c| {
            let (_, state) = service(c, id)?;
            if reply_already_processed(c, id, update, &state)? {
                return Ok((true, false));
            }
            let mut matched = false;
            if inbound_mode(&state) != "outbound_only" {
                let chat = required(frame, "external_chat_id")?;
                let user = required(frame, "external_user_id")?;
                for binding in c.query(
                    "SELECT principal_id,user_config_json FROM hub_human_channels WHERE plugin_id=?",
                    &[json!(id)],
                )? {
                    let cfg = parse(&binding, "user_config_json");
                    if (s(&cfg, "_external_chat_id") == chat && s(&cfg, "_external_user_id") == user)
                        || (cfg.get("_external_chat_id").is_none() && cfg.get("_external_user_id").is_none()
                            && chat == user && private_identity(&plugin, &cfg).as_deref() == Some(chat))
                    {
                        let pid = s(&binding, "principal_id");
                        verify_delivery(c, id, pid, next_outcome_ms(c, id, pid)?)?;
                        retire_channel_warnings(c, id, pid, None)?;
                        matched = true;
                    }
                }
            }
            record_processed_reply(c, id, update)?;
            Ok((false, matched))
        })?;
        if matched {
            self.emit(json!({"type":"kv"}));
        }
        Ok(
            json!({"op":"reply_ack","update_id":update,"ok":true,"duplicate":duplicate,"error":null}),
        )
    }
    pub(super) fn inbound_reply(&self, id: &str, f: &Value) -> Result<Value, String> {
        let mut events = Vec::new();
        let mut ack_frames = Vec::new();
        let thread = f
            .get("reply_to_external_msg_id")
            .filter(|v| !v.is_null())
            .map(|v| {
                v.as_str()
                    .filter(|_| valid_external_message_id(v))
                    .ok_or("INVALID_INPUT: reply_to_external_msg_id must be a non-empty string")
            })
            .transpose()?;
        let result=self.inner.db.transaction(|c|{
        let update=required(f,"update_id")?;
        let (_,state) = service(c,id)?;
        if inbound_mode(&state) == "outbound_only" { return Err("INVALID_INPUT: Replies are disabled for this channel".into()); }
        if reply_already_processed(c, id, update, &state)? {
            return Ok(json!({"op":"reply_ack","update_id":update,"ok":true,"duplicate":true,"error":null}));
        }
        let chat=required(f,"external_chat_id")?;
        let user=required(f,"external_user_id")?;
        let now = now_ms();
        let (binding, target) = channel_return(c, id, chat, user, thread, now)?;
        let request=json!({"to":required(&target,"from_listener_id")?,"message":required(f,"text")?,"in_reply_to":target["signal_id"],"in_reply_to_is_raw":true,"pruned_parent_receipt":true});
        let context = Caller { principal: Some(&binding), remote_ingress: stored_remote_ingress(&binding) };
        let (reply, request)=publish_human_reply_at(c,context,id,&request,Some(n(&target,"seq")),now,&mut events)?;
        if let Some(request)=request { ack_frames=Self::ack_frames(c,&request)?; }
        record_processed_reply(c, id, update)?;
        Ok(json!({"op":"reply_ack","update_id":update,"ok":true,"signal_id":reply["signal_id"],"error":null}))
        })?;
        self.publish_post_commit(events, ack_frames);
        Ok(result)
    }
}

pub(super) fn channel_return(
    c: &Connection,
    plugin: &str,
    chat: &str,
    user: &str,
    quote: Option<&str>,
    now: i64,
) -> Result<(Value, Value), String> {
    let bindings = c.query(
        &format!("SELECT * FROM ({EXTERNAL_BINDINGS}) WHERE plugin_id=? AND chat=? AND user=?"),
        &[json!(plugin), json!(chat), json!(user)],
    )?;
    if bindings.is_empty() {
        return Err("FORBIDDEN: external account is not bound".into());
    }
    let cutoff = now - REPLY_WINDOW_MS;
    if let Some(ext) = quote {
        const INVALID_QUOTE: &str =
            "LISTENER_NOT_FOUND: Message reference expired; reply to a recent message";
        let mut mapped = None;
        for binding in bindings {
            // Count orphaned mappings retained by prune before checking eligibility.
            // Otherwise a stale quote could select a different binding's delivery.
            let parts = c.query(
                "SELECT m.seq,m.signal_id,m.from_listener_id,d.from_listener_id AS delivery_sender,
                        d.status,d.outcome_ms
                 FROM hub_channel_delivery_msgs m LEFT JOIN hub_channel_deliveries d
                 USING (plugin_id,principal_id,seq,signal_id)
                 WHERE m.plugin_id=? AND m.principal_id=? AND m.external_msg_id=? LIMIT 2",
                &[json!(plugin), binding["principal_id"].clone(), json!(ext)],
            )?;
            if parts.len() > 1 || mapped.is_some() && !parts.is_empty() {
                return Err("AMBIGUOUS_REPLY: This quote identifies multiple deliveries".into());
            }
            if let Some(part) = parts.into_iter().next() {
                mapped = Some((binding, part));
            }
        }
        let (binding, part) = mapped.ok_or(INVALID_QUOTE)?;
        if n(&binding, "enabled") != 1 {
            return Err("FORBIDDEN: external account is paused".into());
        }
        let eligible = part["outcome_ms"]
            .as_i64()
            .map_or(part["status"] == "in_flight", |ms| ms >= cutoff);
        if !eligible
            || s(&part, "from_listener_id").is_empty()
            || part["from_listener_id"] != part["delivery_sender"]
        {
            return Err(INVALID_QUOTE.into());
        }
        return Ok((binding, part));
    }
    let [binding] = bindings.as_slice() else {
        return Err("AMBIGUOUS_REPLY: External account has duplicate bindings; reply to the specific message to choose its sender".into());
    };
    if n(binding, "enabled") != 1 {
        return Err("FORBIDDEN: external account is paused".into());
    }
    let latest = one(
        c,
        "SELECT seq,signal_id,from_listener_id FROM hub_channel_deliveries
         WHERE plugin_id=? AND principal_id=? AND status='delivered' AND outcome_ms>=?
         ORDER BY outcome_ms DESC,rowid DESC LIMIT 1",
        &[
            json!(plugin),
            binding["principal_id"].clone(),
            json!(cutoff),
        ],
    )?
    .ok_or("LISTENER_NOT_FOUND: No recent sender; reply to a specific message")?;
    if s(&latest, "from_listener_id").is_empty() {
        return Err("LISTENER_NOT_FOUND: Latest notification has no return address; reply to a specific message".into());
    }
    Ok((binding.clone(), latest))
}

pub(super) fn publish_human_reply(
    c: &Connection,
    context: Caller<'_>,
    channel: &str,
    p: &Value,
    parent_seq: Option<i64>,
    events: &mut Vec<Value>,
) -> Result<(Value, Option<Value>), String> {
    publish_human_reply_at(c, context, channel, p, parent_seq, now_ms(), events)
}

pub(super) fn publish_human_reply_at(
    c: &Connection,
    context: Caller<'_>,
    channel: &str,
    p: &Value,
    parent_seq: Option<i64>,
    now: i64,
    events: &mut Vec<Value>,
) -> Result<(Value, Option<Value>), String> {
    let sender = context
        .principal
        .ok_or("FORBIDDEN: Human identity required")?;
    let target = p["to_listener_id"]
        .as_str()
        .or_else(|| p["to"].as_str())
        .ok_or("INVALID_INPUT: to_listener_id is required")?;
    let text = p["message"]
        .as_str()
        .or_else(|| p["text"].as_str())
        .ok_or("INVALID_INPUT: message is required")?;
    let in_reply_to = p
        .get("in_reply_to")
        .filter(|v| !v.is_null())
        .or_else(|| p.get("signal_id").filter(|v| !v.is_null()))
        .map(|v| {
            v.as_str()
                .filter(|s| !s.is_empty())
                .ok_or("INVALID_INPUT: in_reply_to must be a non-empty string")
        })
        .transpose()?;
    let parent_seq = match p.get("parent_seq") {
        None => parent_seq,
        Some(seq) if valid_seq(seq) && in_reply_to.is_some() && parent_seq.is_none() => {
            seq.as_i64()
        }
        Some(_) => return Err("INVALID_INPUT: parent_seq requires an exact reply parent".into()),
    };
    let pid = required(sender, "principal_id")?;
    let owner = required(sender, "owner_user")?;
    let destination = ReferenceClass::Listener.split_qualified(target);
    let raw_target = destination.map_or(target, |(_, id)| id);
    let canonical = canonical_reply_node_id(raw_target).ok();
    let key = canonical.as_deref().unwrap_or(raw_target);
    let source = if p["in_reply_to_is_raw"] == true {
        None
    } else {
        match in_reply_to.and_then(crate::core::identity::parse_marked_signal_reference) {
            Some(parsed) => Some(parsed?),
            // An exact stored key takes precedence only over legacy qualification,
            // including when its payload has expired but the grant still exists.
            None => match in_reply_to.and_then(|id| ReferenceClass::Signal.split_qualified(id)) {
                Some(prefix)
                    if one(
                        c,
                        "SELECT 1 FROM hub_signals WHERE signal_id=?1
                         UNION ALL SELECT 1 FROM hub_reply_grants
                         WHERE signal_id=?1 AND sender_node_id=?2 AND recipient_principal_id IN (?3,?4)
                           AND (?5 IS NULL OR parent_seq=?5) LIMIT 1",
                        &[json!(in_reply_to),json!(key),json!(pid),json!(alternate_oidc_principal(pid)),json!(parent_seq)],
                    )?
                    .is_none() =>
                {
                    Some(prefix)
                }
                _ => None,
            },
        }
    };
    if destination
        .zip(source)
        .is_some_and(|((a, _), (b, _))| a != b)
    {
        return Err("INVALID_INPUT: Reply target and source refer to different Hubs".into());
    }
    // The daemon and channel delivery mappings already supply the raw source ID.
    let in_reply_to = source.map(|(_, id)| id).or(in_reply_to);
    let text = crate::core::identity::sanitize_message(text)?;
    let host_id = p["host_id"].as_str().unwrap_or("hub");
    let host_name = p["host_name"].as_str().unwrap_or(channel);
    let msg_id = p
        .get("msg_id")
        .filter(|v| !v.is_null())
        .map(|_| required(p, "msg_id"))
        .transpose()?
        .map(|key_id| hash(&json!([pid, host_id, "human", key, key_id]).to_string()));
    // The daemon can reserve the reply ID durably before its first attempt.
    let supplied_sig = p
        .get("reply_signal_id")
        .filter(|v| !v.is_null())
        .map(|id| {
            id.as_str()
                .filter(|s| !s.is_empty())
                .ok_or("INVALID_INPUT: reply_signal_id must be a non-empty string")
        })
        .transpose()?;
    if supplied_sig.is_some_and(|sig| sig.starts_with("mcp-idem:") || sig.starts_with("rpc-idem:"))
    {
        return Err("FORBIDDEN: Reserved Hub message ID".into());
    }
    let stream = stream_config(c, SIGNALS)?;
    let cutoff = signal_cutoff(&stream, now);
    let pruned_field = if p["pruned_parent_receipt"] == true {
        "parent_pruned_at_ms"
    } else {
        "acked_at_ms"
    };
    // A replay reports existing settlement without ACKing a reused parent ID.
    let replay_parent = |receipt: &mut Value| -> Result<(), String> {
        let Some(parent) = in_reply_to else {
            return Ok(());
        };
        let (human, _) = find_human(c, sender)?;
        let row = one(c, "SELECT reply.created_ms, source.seq, source.acked_at_ms
            FROM hub_signals reply LEFT JOIN hub_signals source
              ON source.signal_id=?1 AND source.subject=?2 AND source.seq<reply.seq AND source.created_ms>=?3
              AND source.seq=COALESCE(CASE WHEN json_valid(CAST(reply.data AS TEXT)) THEN json_extract(CAST(reply.data AS TEXT),'$.parent_seq') END,?4,source.seq)
            WHERE reply.seq=?5 ORDER BY source.seq LIMIT 1",
            &[json!(parent),json!(format!("cito.signal.{human}")),json!(cutoff),json!(parent_seq),receipt["seq"].clone()])?
            .ok_or("STATE_ERROR: Committed reply receipt is missing")?;
        if row["seq"].is_null() {
            receipt[pruned_field] = row["created_ms"].clone();
        } else {
            receipt["parent_seq"] = row["seq"].clone();
            receipt["acked_at_ms"] = row["acked_at_ms"].clone();
        }
        Ok(())
    };
    // Receipt lookup must not depend on the current route.
    if let Some(mid) = msg_id.as_deref().or(supplied_sig) {
        if let Some(row) = one(c,"SELECT seq,signal_id,subject,sender_principal_id,delivery_hint,CAST(COALESCE(scoped_reply_intent,data) AS TEXT) AS data FROM hub_signals WHERE msg_id=? AND created_ms>=?",&[json!(mid), json!(duplicate_cutoff(&stream,now))])? {
            let stored = parse(&row,"data");
            // This RPC supplies structured reply arguments rather than a payload
            // blob. Match the caller-controlled payload fields; generated node
            // metadata and an omitted signal ID come from the original receipt.
            if !principal_matches(s(&row,"sender_principal_id"),sender) || row["subject"] != format!("cito.signal.{key}") || stored["from"]["host_id"] != host_id || stored["from"]["host_name"] != host_name || stored["from"]["harness"] != "human" || stored["message"] != text || stored["in_reply_to"] != json!(in_reply_to) || stored["parent_seq"] != json!(parent_seq) || supplied_sig.is_some_and(|sig| row["signal_id"] != sig) {
                return Err("IDEMPOTENCY_CONFLICT: reply payload differs".into());
            }
            let mut receipt = json!({"ok":true,"seq":row["seq"],"signal_id":row["signal_id"],"acked_at_ms":null,"error":null});
            super::streams::copy_delivery_hint(&mut receipt, &row);
            copy_grant_receipt(c, &mut receipt, now)?;
            replay_parent(&mut receipt)?;
            return Ok((receipt,None));
        }
    }
    let scoped_reply = oidc(Some(sender)) && in_reply_to.is_some() && canonical.is_some();
    let target_row =
        resolve_registration(c, key)?.ok_or(if oidc(Some(sender)) && canonical.is_some() {
            PRIVATE_TARGET
        } else {
            "LISTENER_NOT_FOUND: reply target not found"
        })?;
    let mut registration = parse(&target_row, "value");
    if !scoped_reply {
        if target_row["scope"] == "self"
            && !principal_matches(s(&target_row, "principal_id"), sender)
        {
            return Err(PRIVATE_TARGET.into());
        }
        require_live_target(&mut registration, now, false)?;
    }
    let (human, _) = find_human(c, sender)?;
    let target_id = s(&target_row, "key");
    if human == target_id {
        return Err("SELF_SEND_FORBIDDEN: cannot reply to the same node".into());
    }
    let retained_parent = |exact_seq: Option<i64>,
                           reply_seq: &Value|
     -> Result<Option<i64>, String> {
        let Some(source) = in_reply_to else {
            return Ok(None);
        };
        let Some(row) = one(
            c,
            "SELECT seq,subject,CAST(data AS TEXT) AS data FROM hub_signals WHERE signal_id=?1 AND created_ms>=?2 AND (?3 IS NULL OR seq=?3) AND seq<?4",
            &[json!(source),json!(cutoff),json!(exact_seq),reply_seq.clone()],
        )? else { return Ok(None); };
        let data = parse(&row, "data");
        let from = s(&data["from"], "listener_id");
        let from = ReferenceClass::Listener
            .split_qualified(from)
            .map_or(from, |(_, id)| id);
        if s(&row, "subject") != format!("cito.signal.{human}")
            || !(canonical_reply_node_id(from).is_ok_and(|id| id == target_id)
                || from == raw_target
                || from == target_id)
        {
            return Err("FORBIDDEN: Reply target must be the source signal sender".into());
        }
        Ok(row["seq"].as_i64())
    };
    let sig = supplied_sig.map_or_else(|| random_id("sig_"), |sig| Ok(sig.to_owned()))?;
    let mut payload = json!({"signal_id":sig,"to":target_id,"sender_endpoint_key":format!("{pid}|{host_id}|human|default"),"from":{"principal_id":pid,"user":owner,"host_id":host_id,"host_name":host_name,"harness":"human","listener_id":crate::core::identity::public_listener_id(owner, &human),"title":"Human","about":"Human channel"},"message":text,"in_reply_to":in_reply_to});
    if let Some(seq) = parent_seq {
        payload["parent_seq"] = json!(seq);
    }
    let mode = if scoped_reply {
        PublishMode::ScopedReply(None)
    } else {
        payload["target_generation"] = registration["binding_generation"].clone();
        PublishMode::Legacy(None)
    };
    let published = publish(
        c,
        Publication {
            subject: &format!("cito.signal.{target_id}"),
            data: &payload,
            mode,
            msg_id: msg_id.as_deref().or(Some(&sig)),
        },
        context,
        now,
        events,
    )?;
    // For a private target, even a bare reply is tied to the exact grant parent.
    // The enclosing transaction rolls back publication on a retained mismatch.
    let retained_seq = if published.receipt["duplicate"] == true {
        None
    } else {
        retained_parent(
            published.granted_parent_seq.or(parent_seq),
            &published.receipt["seq"],
        )?
    };
    let published = published.receipt;
    let signal_id = &published["signal_id"];
    let (ack_request, acked_at_ms) = if let Some((source, seq)) = in_reply_to.zip(retained_seq) {
        // Use the selection clock through settlement. A missing live ACK for
        // this exact retained parent must roll back the reply, not report success.
        let request = json!({"node_id":human,"signal_ids":[source],"seq":seq,"channel_id":format!("{host_id}:{channel}")});
        let acked = ack_with_audit(c, &request, None, pid, (now, cutoff), events)?;
        let at = acked["acked_at_ms"]
            .as_i64()
            .ok_or("STATE_ERROR: Retained reply parent acknowledgment did not settle")?;
        (Some(acked), json!(at))
    } else {
        (None, Value::Null)
    };
    let mut receipt = json!({"ok":true,"seq":published["seq"],"signal_id":signal_id,"acked_at_ms":acked_at_ms,"error":null});
    super::streams::copy_delivery_hint(&mut receipt, &published);
    if let Some(expires) = published.get("reply_grant_expires_at_ms") {
        receipt["reply_grant_expires_at_ms"] = expires.clone();
    }
    if published["duplicate"] == true {
        replay_parent(&mut receipt)?;
    } else if let Some(seq) = retained_seq {
        receipt["parent_seq"] = json!(seq);
    } else if in_reply_to.is_some() {
        // The legacy field is a compatibility timestamp, not a Hub ACK.
        receipt[pruned_field] = json!(now);
    }
    Ok((receipt, ack_request))
}

fn reply_already_processed(
    c: &Connection,
    id: &str,
    update: &str,
    state: &Value,
) -> Result<bool, String> {
    if update
        .parse::<u64>()
        .ok()
        .is_some_and(|n| n < state["reply_floor"].as_u64().unwrap_or(0))
    {
        return Ok(true);
    }
    Ok(one(
        c,
        "SELECT 1 FROM hub_processed_replies WHERE plugin_id=? AND update_id=?",
        &[json!(id), json!(update)],
    )?
    .is_some())
}

fn record_processed_reply(c: &Connection, id: &str, update: &str) -> Result<(), String> {
    c.execute(
        "INSERT INTO hub_processed_replies(plugin_id,update_id,processed_at_ms) VALUES(?,?,?)",
        &[json!(id), json!(update), json!(now_ms())],
    )?;
    Ok(())
}
