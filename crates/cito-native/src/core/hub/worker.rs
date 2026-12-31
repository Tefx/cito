//! Channel supervision, subprocess lifecycle and plugin frame dispatch.
use super::*;

impl HubEngine {
    pub(super) fn worker_delay(&self) -> Result<Duration, String> {
        self.inner.db.read(|c| {
            let now = now_ms();
            let maintenance = one(c, "SELECT int_val FROM hub_meta WHERE key='last_maintenance_ms'", &[])?
                .map(|r| n(&r, "int_val") + 60_000).unwrap_or(now);
            let retry = one(c, "SELECT MIN(CASE WHEN status='in_flight' THEN delivered_ms+60001 ELSE next_retry_ms END) AS due FROM hub_channel_deliveries WHERE (status='in_flight' AND delivered_ms+60001>?) OR (status='failed' AND next_retry_ms>?)", &[json!(now),json!(now)])?
                .and_then(|r| r["due"].as_i64()).unwrap_or(maintenance);
            let due = self.inner.push.deadline(c,now)?.unwrap_or(maintenance);
            let approval = one(c, "SELECT MIN(deadline) AS due FROM (
                SELECT MIN(next_retry_ms) AS deadline FROM hub_approval_cards WHERE next_retry_ms>?1
                UNION ALL SELECT MIN(expires_at_ms) FROM hub_management_approvals WHERE decision_status='pending' AND expires_at_ms>?1)", &[json!(now)])?.and_then(|r| r["due"].as_i64()).unwrap_or(maintenance);
            Ok(Duration::from_millis(maintenance.min(retry).min(due).min(approval).saturating_sub(now).max(1) as u64))
        })
    }
    pub(super) fn plugin(&self, id: &str) -> Result<ChannelPlugin, String> {
        self.inner
            .plugins
            .lock()
            .map_err(|_| "Plugin registry lock poisoned")?
            .iter()
            .find(|p| p.id == id)
            .cloned()
            .ok_or_else(|| format!("INVALID_INPUT: Unknown human channel plugin: {id}"))
    }
    pub(super) fn seed_environment(&self) -> Result<(), String> {
        let plugins = self
            .inner
            .plugins
            .lock()
            .map_err(|_| "Plugin registry lock poisoned")?
            .clone();
        let mut events = Vec::new();
        let mut ack_frames = Vec::new();
        self.inner.db.transaction(|c| {
            let mut fenced = Vec::new();
            for plugin in plugins {
                if plugin.channel.pairing["manualOutboundOnly"] == true {
                    migrate_pairing_proofs(c, &plugin)?;
                }
                let (mut cfg, _) = service(c, &plugin.id)?;
                let old = cfg.clone();
                for field in &plugin.fields {
                    if s(field, "scope") != "hub" {
                        continue;
                    }
                    let key = s(field, "key");
                    let mut snake = String::new();
                    for (i, ch) in key.chars().enumerate() {
                        if ch.is_uppercase() && i > 0 {
                            snake.push('_')
                        }
                        snake.extend(ch.to_uppercase());
                    }
                    let prefix = plugin.id.to_uppercase().replace('-', "_");
                    if let Some(value) = env_value(&format!("CITO_PLUGIN_{prefix}_{snake}"))
                        .or_else(|| {
                            env_value(&format!("CITO_PLUGIN_{prefix}_{}", key.to_uppercase()))
                        })
                    {
                        cfg[key] = json!(value);
                    }
                }
                if old != cfg {
                    retire_service_warnings(c, &plugin.id)?;
                }
                let candidates = save_channel_service(c, &plugin, &cfg)?;
                if let Some(raw) = plugin
                    .channel
                    .inbound_mode_env
                    .as_deref()
                    .and_then(env_value)
                {
                    let mode = validate_inbound_mode(&plugin, Some(&raw))?;
                    save_inbound_mode(c, &plugin.id, mode)?;
                }
                fenced.push((plugin.id, candidates));
            }
            for (id, candidates) in fenced {
                self.settle_fanout_acks(c, &id, &candidates, &mut events, &mut ack_frames)?;
            }
            Ok(())
        })?;
        self.publish_post_commit(events, ack_frames);
        Ok(())
    }
    pub(super) fn restore_attachments(&self) -> Result<(), String> {
        self.inner.db.transaction(|c| {
            for b in c.query("SELECT * FROM hub_human_channels WHERE enabled=1", &[])? {
                let active = match self.plugin(s(&b, "plugin_id")) {
                    Ok(plugin) => {
                        let (cfg, _) = service(c, &plugin.id)?;
                        ready(&plugin, &cfg, "hub")
                            && ready(&plugin, &parse(&b, "user_config_json"), "user")
                    }
                    Err(_) => false,
                };
                attach(
                    c,
                    &b,
                    active,
                    self.inner.default_human_scope,
                    self.plugin(s(&b, "plugin_id")).ok().as_ref(),
                )?;
            }
            Ok(())
        })
    }
    pub(super) fn ensure_process(
        &self,
        plugin: &ChannelPlugin,
    ) -> Result<Arc<ChannelProcess>, String> {
        if !self.inner.channels_active.load(Ordering::SeqCst) {
            return Err("HUB_DISABLED: Local Hub is disabled".into());
        }
        let mut processes = self
            .inner
            .processes
            .lock()
            .map_err(|_| "Plugin process lock poisoned")?;
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err("UNAVAILABLE: Hub is closing".into());
        }
        if let Some(p) = processes.get(&plugin.id) {
            if p.alive() {
                return Ok(p.clone());
            }
        }
        // `alive` also excludes retired transports, even when a timed-out
        // child has not exited yet. Reap before configuring a replacement.
        let old = processes.remove(&plugin.id);
        drop(processes);
        if let Some(old) = old {
            old.shutdown();
        }
        let mut processes = self
            .inner
            .processes
            .lock()
            .map_err(|_| "Plugin process lock poisoned")?;
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err("UNAVAILABLE: Hub is closing".into());
        }
        if let Some(process) = processes.get(&plugin.id).filter(|process| process.alive()) {
            return Ok(process.clone());
        }
        if !self.inner.channels_active.load(Ordering::SeqCst) {
            return Err("HUB_DISABLED: Local Hub is disabled".into());
        }
        // Every replacement owns recovery, including a replacement requested by Send Test.
        let mut events = Vec::new();
        let mut ack_frames = Vec::new();
        self.inner.db.transaction(|c| {
            let candidates = fence_in_flight(
                c,
                &plugin.id,
                None,
                "Channel process exited before confirming delivery",
            )?;
            self.settle_fanout_acks(c, &plugin.id, &candidates, &mut events, &mut ack_frames)
        })?;
        let weak = Arc::downgrade(&self.inner);
        let id = plugin.id.clone();
        let callback = Arc::new(move |frame: Value| {
            let inner = weak.upgrade()?;
            if inner.closed.load(Ordering::SeqCst) {
                return None;
            }
            let engine = HubEngine { inner };
            engine.plugin_frame(&id, &frame)
        });
        let spawned = ChannelProcess::spawn(plugin, callback).map(Arc::new);
        if let Ok(process) = &spawned {
            processes.insert(plugin.id.clone(), process.clone());
        }
        drop(processes);
        // The fence committed even if spawning or configuring its replacement fails.
        let result = spawned.and_then(|process| {
            if let Err(error) = self.configure_process(&plugin.id, &process) {
                if let Ok(mut processes) = self.inner.processes.lock() {
                    if processes
                        .get(&plugin.id)
                        .is_some_and(|current| Arc::ptr_eq(current, &process))
                    {
                        processes.remove(&plugin.id);
                    }
                }
                process.shutdown();
                return Err(error);
            }
            Ok(process)
        });
        self.publish_post_commit(events, ack_frames);
        result.map_err(|error| self.process_error(&plugin.id, error))
    }
    fn process_error(&self, id: &str, error: String) -> String {
        match self.set_poll_error(id, Some(&error)) {
            Ok(()) => error,
            Err(_) => format!("{error}; channel health persistence failed"),
        }
    }
    pub(super) fn set_poll_error(&self, id: &str, error: Option<&str>) -> Result<(), String> {
        self.inner
            .db
            .diagnostic_transaction(|c| Self::persist_poll_error(c, id, error))
    }
    fn persist_poll_error(c: &Connection, id: &str, error: Option<&str>) -> Result<(), String> {
        let (cfg, mut state) = service(c, id)?;
        let previous = state.clone();
        if let Some(error) = error {
            state["poll_error"] = json!(error);
        } else if let Some(state) = state.as_object_mut() {
            state.remove("poll_error");
            state.remove("process_retry_at_ms");
        }
        if state != previous {
            save_service(c, id, &cfg)?;
            write_service_state(c, id, &state)?;
        }
        Ok(())
    }
    pub(super) fn configure_process(
        &self,
        id: &str,
        process: &ChannelProcess,
    ) -> Result<(), String> {
        let frame = self.inner.db.transaction(|c| {
            let (cfg, state) = service(c, id)?;
            save_service(c, id, &cfg)?;
            let bindings = c.query("SELECT principal_id,owner_user,user_config_json FROM hub_human_channels WHERE plugin_id=? AND enabled=1", &[json!(id)])?
                .iter().map(|b| json!({"principal_id":b["principal_id"],"user":b["owner_user"],"config":parse(b,"user_config_json")})).collect::<Vec<_>>();
            Ok(json!({
                "op":"configure", "hub_config":cfg, "bindings":bindings, "cursor":state["cursor"],
                "cursor_last_update_ms":state["cursor_last_update_ms"],
                "cursor_cutoff_ms":state["cursor_cutoff_ms"],
                "cursor_legacy_cursor":state["cursor_legacy_cursor"],
                "inbound_mode":inbound_mode(&state)
            }))
        })?;
        process.send(&frame)?;
        self.inner.db.diagnostic_transaction(|c| {
            // Serialize with the reader's terminal health update. An exit after this
            // check is recorded after this transaction releases the database.
            if !process.alive() {
                return Err("PLUGIN_EXEC_FAILED: Plugin subprocess exited".into());
            }
            if service(c, id)?.1.get("process_retry_at_ms").is_some() {
                Self::persist_poll_error(c, id, None)?;
            }
            Ok(())
        })
    }
    pub(super) fn stop_process(&self, id: &str) -> Result<(), String> {
        self.stop_process_if(id, || Ok(()))
    }
    pub(super) fn stop_process_if(
        &self,
        id: &str,
        admit: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        // Same registry -> database order as spawn and pairing redemption. Removal
        // revokes callback admission; never join a reader while holding either lock.
        let mut processes = self
            .inner
            .processes
            .lock()
            .map_err(|_| "Process lock poisoned")?;
        admit()?;
        let old = processes.remove(id);
        drop(processes);
        if let Some(process) = old {
            process.shutdown();
        }
        Ok(())
    }
    pub(super) fn tick(&self) -> Result<(), String> {
        #[cfg(test)]
        self.inner.worker_ticks.fetch_add(1, Ordering::SeqCst);
        let push = self.inner.push.dispatch_due(self);
        let channels = self
            .inner
            .lifecycle
            .lock()
            .map_err(|_| "Channel lifecycle lock poisoned".to_string())
            .and_then(|_lifecycle| self.tick_channels());
        // Report failures to the worker's retry loop without skipping either stage.
        match (push, channels) {
            (Err(push), Err(channels)) => {
                Err(format!("Event dispatch: {push}; channels: {channels}"))
            }
            (push, channels) => push.and(channels),
        }
    }
    pub(super) fn tick_channels(&self) -> Result<(), String> {
        if self.inner.closed.load(Ordering::SeqCst) {
            return Ok(());
        }
        let plugins = self
            .inner
            .plugins
            .lock()
            .map_err(|_| "Registry lock poisoned")?
            .clone();
        let active = self.inner.channels_active.load(Ordering::SeqCst);
        if !active {
            // Quiesce children before any fallible SQLite maintenance.
            for plugin in &plugins {
                self.stop_process(&plugin.id)?;
            }
        }
        self.inner.db.transaction(maintain)?;
        if !active {
            return Ok(());
        }
        let mut first_error = None;
        for plugin in plugins {
            let (should_run,retry_at)=self.inner.db.transaction(|c|{let(cfg,state)=service(c,&plugin.id)?;let bound=one(c,"SELECT 1 AS n FROM hub_human_channels WHERE plugin_id=? AND enabled=1 LIMIT 1",&[json!(plugin.id)])?.is_some();let pairing=one(c,"SELECT 1 AS n FROM hub_pairing_codes WHERE plugin_id=? AND consumed_ms IS NULL AND expires_ms>? LIMIT 1",&[json!(plugin.id),json!(now_ms())])?.is_some();Ok((ready(&plugin,&cfg,"hub")&&(cfg.as_object().is_some_and(|m|m.values().any(configured))||bound||pairing),n(&state,"process_retry_at_ms")))})?;
            if !should_run {
                if self
                    .inner
                    .processes
                    .lock()
                    .map_err(|_| "Process lock poisoned")?
                    .get(&plugin.id)
                    .is_some_and(|p| p.has_pending_requests())
                {
                    continue;
                }
                self.stop_process(&plugin.id)?;
                self.set_poll_error(&plugin.id, None)?;
                continue;
            }
            if (1..=CHANNEL_RETRY_DELAY.as_millis() as i64)
                .contains(&retry_at.saturating_sub(now_ms()))
            {
                first_error
                    .get_or_insert_with(|| "Plugin subprocess exited; waiting to restart".into());
                continue;
            }
            if let Err(error) = self.ensure_process(&plugin).and_then(|process| {
                self.replay_approvals(&plugin, &process)?;
                self.replay(&plugin, &process)
            }) {
                if !self.inner.channels_active.load(Ordering::SeqCst) {
                    break;
                }
                self.set_poll_error(&plugin.id, Some(&error))?;
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }
    pub(super) fn plugin_frame(&self, id: &str, frame: &Value) -> Option<Value> {
        let result=match s(frame,"op"){
        "cursor_save"=>self.inner.db.transaction(|c|{
            let(_,mut state)=service(c,id)?;
            let numeric = |v:&Value| v.as_u64().or_else(||v.as_str().and_then(|s|s.parse::<u64>().ok()));
            if let Some(cursor) = numeric(&frame["cursor"]).filter(|n|*n <= i64::MAX as u64) {
                let previous = numeric(&state["reply_floor"]).unwrap_or(0);
                let rollover = frame["rollover"] == true;
                if rollover && frame.get("req_id").is_some() {
                    let cutoff = frame["cutoff_ms"].as_u64().ok_or("INVALID_INPUT: Missing cursor cutoff")?;
                    if state["cursor_cutoff_ms"] == cutoff && state["cursor_legacy_cursor"] == frame["legacy_cursor"] {
                        // Retransmitting an already committed reset must not delete new rows.
                        return Ok(json!({"op":"cursor_ack","req_id":frame["req_id"],"ok":true}));
                    }
                    if cursor != 0 || frame["last_update_ms"].as_u64() != cutoff.checked_add(1)
                        || !frame["legacy_cursor"].is_u64() || state["cursor_last_update_ms"].as_u64().is_some_and(|seen| seen > cutoff)
                    {
                        return Err("INVALID_INPUT: Stale or invalid cursor rollover".into());
                    }
                }
                let floor = if rollover { cursor } else { cursor.max(previous) };
                state["cursor"]=json!(floor); state["reply_floor"]=json!(floor);
                if cursor >= previous || rollover {
                    if let Some(seen) = frame["last_update_ms"].as_u64() {
                        state["cursor_last_update_ms"] = json!(seen);
                    }
                }
                if rollover {
                    c.execute("DELETE FROM hub_processed_replies WHERE plugin_id=?", &[json!(id)])?;
                    c.execute("DELETE FROM hub_approval_updates WHERE plugin_id=?", &[json!(id)])?;
                } else {
                    c.execute("DELETE FROM hub_processed_replies WHERE plugin_id=? AND update_id!='' AND update_id NOT GLOB '*[^0-9]*' AND CAST(update_id AS INTEGER)<?",&[json!(id),json!(floor)])?;
                }
            } else { state["cursor"]=frame["cursor"].clone(); }
            // Optional generation markers are a snapshot, not a merge patch.
            for (key, field) in [("cursor_cutoff_ms", "cutoff_ms"), ("cursor_legacy_cursor", "legacy_cursor")] {
                if let Some(value) = frame[field].as_u64() {
                    state[key] = json!(value);
                } else if let Some(fields) = state.as_object_mut() {
                    fields.remove(key);
                }
            }
            let saved = c.execute("UPDATE hub_plugin_services SET service_state_json=?,updated_ms=? WHERE plugin_id=?",&[json!(state.to_string()),json!(now_ms()),json!(id)])?;
            if frame.get("req_id").is_none() { return Ok(Value::Null); }
            if saved != 1 { return Err("STATE_ERROR: Missing cursor service".into()); }
            Ok(json!({"op":"cursor_ack","req_id":frame["req_id"],"ok":true}))
        }),
        "health" | "process_exit" => self.inner.db.diagnostic_transaction(|c| {
            let (cfg,mut state)=service(c,id)?;
            let previous = state.clone();
            if frame["op"] == "process_exit" {
                let retry = n(frame,"retry_ms").clamp(0,CHANNEL_RETRY_DELAY.as_millis() as i64);
                state["process_retry_at_ms"] = json!(now_ms()+retry);
            }
            if let Some(error) = frame.get("error") {
                if error.is_null() {
                    if let Some(fields) = state.as_object_mut() {
                        fields.remove("poll_error");
                        fields.remove("process_retry_at_ms");
                    }
                } else if error.is_string() {
                    state["poll_error"] = error.clone();
                }
            }
            if let Some(label) = frame["service_label"].as_str().filter(|s| !s.is_empty()) {
                if frame["delivery_unverified"] == true && state["service_label"] != label {
                    state["delivery_unverified_since_ms"] = json!(now_ms());
                    invalidate_delivery_verification(c, id, None)?;
                }
                state["service_label"] = json!(label);
            }
            let changed = previous != state;
            if changed {
                save_service(c,id,&cfg)?;
                write_service_state(c,id,&state)?;
            }
            Ok(changed)
        }).map(|changed| {
            if changed {
                self.emit(json!({"type":"kv"}));
            }
            Value::Null
        }),
        "delivery_check" => return Some(json!({"op":"delivery_permit", "delivery_id":frame["delivery_id"],
            "allowed":self.inner.channels_active.load(Ordering::Acquire) && self.inner.db.read(|c| Self::delivery_allowed(c,id,frame)).unwrap_or(false)})),
        "approval_check" => return Some(json!({"op":"approval_permit","req_id":frame["req_id"],
            "allowed":self.approval_allowed(id,frame).unwrap_or(false)})),
        "delivered"=>self.delivery_result(id,frame),
        "pair_redeem"=>self.redeem_pair(id,frame,true),
        "inbound_reply"=>self.inbound_reply(id,frame),
        "approval_delivered" | "approval_settled_ack" => self.approval_receipt(id,frame),
        "approval_decision"=>self.approval_decision_frame(id,frame),
        "chat_started"=>self.chat_started(id,frame),
        _=>Ok(Value::Null),
    };
        self.wake_worker();
        match result {
            Ok(v) if v.is_null() => None,
            Ok(v) => Some(v),
            Err(err) => {
                eprintln!("cito hub plugin {id}: {err}");
                let mut ack = match s(frame, "op") {
                    "cursor_save" if frame.get("req_id").is_some() => {
                        json!({"op":"cursor_ack","req_id":frame["req_id"],"ok":false})
                    }
                    "pair_redeem" => json!({"op":"pair_ack","code":frame["code"],"ok":false}),
                    "approval_decision" => {
                        json!({"op":"approval_decision_ack","update_id":frame["update_id"],"ok":false})
                    }
                    "inbound_reply" | "chat_started" => {
                        json!({"op":"reply_ack","update_id":frame["update_id"],"ok":false})
                    }
                    _ => return None,
                };
                // SQLite errors, including failures at BEGIN and COMMIT, are not
                // business rejections and must not advance an inbound cursor.
                if crate::core::http_boundary::legacy_hub_error(&err)
                    .0
                    .status()
                    >= 500
                {
                    ack["retryable"] = json!(true);
                    ack["error"] = json!("Channel storage temporarily unavailable");
                } else {
                    ack["error"] = json!(err);
                }
                Some(ack)
            }
        }
    }
}
