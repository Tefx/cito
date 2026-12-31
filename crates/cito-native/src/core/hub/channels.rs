//! Human channel administration, pairing preparation and inventory.
use super::*;
use crate::core::hub_plugins::RequestError;

pub(super) fn encode_pair_token(bytes: [u8; 6]) -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    // Six random bytes provide 48 bits. RFC 4648 Base32 adds two zero padding
    // bits to the final symbol, producing ten characters without '=' padding.
    let bits = bytes
        .iter()
        .fold(0u64, |value, byte| (value << 8) | u64::from(*byte))
        << 2;
    (0..10)
        .rev()
        .map(|i| ALPHABET[((bits >> (i * 5)) & 31) as usize] as char)
        .collect()
}
pub(super) fn pair_code() -> Result<String, String> {
    let mut bytes = [0u8; 6];
    getrandom::getrandom(&mut bytes).map_err(|e| e.to_string())?;
    Ok(format!("cito-{}", encode_pair_token(bytes)))
}
fn hub_patch_guard(p: &Value, caller: &Value, reset_hub: bool) -> Result<bool, String> {
    let hub_patch = reset_hub
        || p["clear_hub_config"] == true
        || p.get("hub_config")
            .is_some_and(|v| v.as_object().is_none_or(|m| !m.is_empty()));
    if hub_patch || p.get("inbound_mode").is_some() {
        admin(Some(caller))?;
    }
    Ok(hub_patch)
}

impl HubEngine {
    pub(super) fn human_rpc(
        &self,
        op: &str,
        p: &Value,
        context: Caller<'_>,
    ) -> Result<Value, String> {
        if !p.is_object() {
            return Err("INVALID_INPUT: Channel params must be an object".into());
        }
        let enabled_patch = p
            .get("enabled")
            .map(|enabled| {
                enabled
                    .as_bool()
                    .ok_or("INVALID_INPUT: enabled must be a boolean")
            })
            .transpose()?;
        if op == "human_channel_pair_cancel" {
            let mut patch = p.clone();
            patch["cancel_pair"] = json!(true);
            return self.human_rpc("human_channels_configure", &patch, context);
        }
        let local = principal(
            &env_value("CITO_USER")
                .or_else(|| env_value("USER"))
                .unwrap_or_else(|| "local".into()),
        );
        let caller = context.principal.unwrap_or(&local);
        let pid = s(caller, "principal_id");
        if op == "human_channels_list" {
            return self.channel_list(caller);
        }
        let destructive = op == "human_channel_disconnect";
        let expected = p.get("expected_service_identity");
        if destructive
            && (p.get("expected_authority").is_none()
                || expected
                    .is_none_or(|v| !v.is_null() && v.as_str().is_none_or(|s| s.trim().is_empty())))
        {
            return Err(
                "INVALID_INPUT: A captured channel authority and service identity are required"
                    .into(),
            );
        }
        if p.get("expected_authority").is_some_and(|authority| {
            !crate::core::auth::principal_matches(s(authority, "principal_id"), caller)
        }) {
            return Err("CHANNEL_AUTHORITY_MISMATCH: The authenticated Hub account changed after confirmation.".into());
        }
        let id = required(p, "plugin_id")?;
        let plugin = self.plugin(id)?;
        if ["reset_hub", "reset_user"]
            .iter()
            .any(|key| p.get(key).is_some_and(|value| !value.is_boolean()))
        {
            return Err("INVALID_INPUT: Channel reset flags must be boolean".into());
        }
        let reset_hub = p["reset_hub"] == true;
        let hub_patch = hub_patch_guard(p, caller, reset_hub)?;
        // Serialize configuration and supervisor work; never hold this lock in child callbacks.
        let lifecycle = self
            .inner
            .lifecycle
            .lock()
            .map_err(|_| "Channel lifecycle lock poisoned")?;
        let clear_hub_secret = p["clear_hub_config"] == true || reset_hub;
        let clear_user_secret = clear_hub_secret || p["reset"] == true;
        for scope in ["hub", "user"] {
            if let Some(patch) = p.get(format!("{scope}_config")) {
                validate_config(&plugin, patch, scope)?;
            }
        }
        let reset_user = p["reset_user"] == true || (reset_hub && p["reset_user"] != false);
        if destructive && !reset_user && !reset_hub {
            return Err("INVALID_INPUT: Channel disconnect requires a reset target".into());
        }
        // Pairing redemption and another Mac's edits can race the daemon's read.
        // Compare the same row that channel_list projects, inside the write transaction.
        let check_binding = |c: &Connection| -> Result<(), String> {
            if let Some(expected) = p.get("expected_service_config_generation") {
                if !expected.is_string() || *expected != service_config_generation(c, id)? {
                    return Err("CHANNEL_AUTHORITY_MISMATCH: Channel service configuration changed. Review it before retrying.".into());
                }
            }
            if let Some(expected) = p.get("expected_channel_binding") {
                let (cfg, health) = service(c, id)?;
                let binding = channel_binding(c, id, pid)?.unwrap_or(Value::Null);
                let pair = pending_pair(c, id, pid)?;
                if *expected
                    != channel_binding_revision(
                        &plugin,
                        &cfg,
                        &health,
                        &binding,
                        &pair,
                        admin(Some(caller)).is_ok(),
                    )
                {
                    return Err("CHANNEL_AUTHORITY_MISMATCH: Channel binding changed. Review it before retrying.".into());
                }
            }
            Ok(())
        };
        let stop_reader = || {
            self.stop_process_if(id, || self.inner.db.read(check_binding))?;
            // Reconcile the live service even if the subsequent transaction conflicts.
            self.wake_worker();
            Ok::<_, String>(())
        };
        let reconcile_bindings = |c: &Connection,
                                  cfg: &Value,
                                  changed: bool|
         -> Result<(), String> {
            if changed {
                c.execute("UPDATE hub_channel_deliveries SET status='failed',attempts=0,next_retry_ms=0,last_error=NULL WHERE plugin_id=? AND status IN ('failed','failed_permanent')", &[json!(id)])?;
            } else if p.get("user_config").is_some() {
                // A personal Save can reopen a terminal error but must not bypass an active cooldown.
                c.execute("UPDATE hub_channel_deliveries SET status='failed',attempts=0,next_retry_ms=0,last_error=NULL WHERE plugin_id=? AND principal_id IN (?,?) AND status='failed_permanent'", &[json!(id),json!(pid),json!(alternate_oidc_principal(pid))])?;
            }
            for b in c.query(
                "SELECT * FROM hub_human_channels WHERE plugin_id=?",
                &[json!(id)],
            )? {
                let active = n(&b, "enabled") == 1
                    && ready(&plugin, cfg, "hub")
                    && ready(&plugin, &parse(&b, "user_config_json"), "user");
                attach(c, &b, active, self.inner.default_human_scope, Some(&plugin))?;
            }
            Ok(())
        };
        if op == "human_channels_configure" || destructive {
            let mode = p
                .get("inbound_mode")
                .map(|mode| validate_inbound_mode(&plugin, mode.as_str()))
                .transpose()?;
            let display_label = p
                .get("display_label")
                .map(|label| {
                    if label.is_null() {
                        return Ok(Value::Null);
                    }
                    channel_display_label(label)
                        .map(|label| json!(label))
                        .ok_or(
                        "INVALID_INPUT: display_label must contain 1 to 128 bytes after trimming",
                    )
                })
                .transpose()?;
            let edit_user = reset_user
                || enabled_patch.is_some()
                || p.get("user_config").is_some()
                || display_label.is_some();
            let destination = |old: Option<&Value>| -> Result<_, String> {
                let identity = plugin.channel.pairing["privateIdentityField"].as_str();
                let mut config = old
                    .map(|b| parse(b, "user_config_json"))
                    .unwrap_or(json!({}));
                let mut label = old
                    .map(|b| b["display_label"].clone())
                    .unwrap_or(Value::Null);
                let mut identity_changed = reset_user;
                if reset_user {
                    config = json!({});
                    label = Value::Null;
                } else if let Some(patch) = p.get("user_config") {
                    let prev = config.clone();
                    merge_channel_config(&plugin, "user", &mut config, patch, clear_user_secret);
                    if let Some(key) = identity {
                        if let Some(value) = config[key].as_str() {
                            config[key] = json!(value.trim());
                        }
                    }
                    identity_changed =
                        identity
                            .map(|key| prev[key] != config[key])
                            .unwrap_or_else(|| {
                                plugin.fields.iter().any(|f| {
                                    s(f, "scope") == "user"
                                        && prev[s(f, "key")] != config[s(f, "key")]
                                })
                            });
                    if identity_changed {
                        let cleared = identity.is_some_and(|key| s(&config, key).is_empty());
                        if let Some(m) = config.as_object_mut() {
                            for key in ["_external_chat_id", "_external_user_id", "_paired"] {
                                if patch.get(key).is_none() || cleared {
                                    m.remove(key);
                                }
                            }
                        }
                        label = Value::Null;
                    }
                }
                if let Some(identity) = identity {
                    if identity_changed && !s(&config, identity).is_empty() {
                        let private = private_identity(&plugin, &config);
                        label = match private {
                            Some(id) => {
                                config["_external_chat_id"] = json!(id);
                                config["_external_user_id"] = json!(id);
                                json!(plugin.channel.pairing["privateIdentityLabelPrefix"]
                                    .as_str()
                                    .map(|prefix| format!("{prefix}{id}")))
                            }
                            None => json!("Outbound only"),
                        };
                    }
                }
                let serialized = channel_config_json(&config)?;
                Ok((config, serialized, display_label.clone().unwrap_or(label)))
            };
            // Disconnect has its own confirmation requirements. Service Save
            // carries both captured authority and generation, checked above and
            // by check_binding; scope, mode and patches only describe the edit.
            let reviewed_service = destructive
                || (p.get("expected_authority").is_some()
                    && p.get("expected_service_config_generation").is_some());
            let check_identity = |expected: &Value, cfg: &Value| -> Result<(), String> {
                if reviewed_service {
                    return if public_service_identity(&plugin, cfg) == *expected {
                        Ok(())
                    } else {
                        Err("CHANNEL_AUTHORITY_MISMATCH: The channel service changed after confirmation. Review the current channel and try again.".into())
                    };
                }
                let expected = expected
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("CONFLICT: expected_service_identity must be a non-empty string")?;
                if public_service_identity(&plugin, cfg).as_str() != Some(expected) {
                    return Err("CONFLICT: Channel service identity changed before Link completed; refresh and try again.".into());
                }
                Ok(())
            };
            let (cfg, changed, mode_changed) = self.inner.db.transaction(|c| {
                check_binding(c)?;
                let (old, state) = service(c, id)?;
                if let Some(expected) = expected {
                    check_identity(expected, &old)?;
                }
                let mut cfg = if reset_hub { json!({}) } else { old.clone() };
                if !reset_hub {
                    if let Some(patch) = p.get("hub_config") {
                        merge_channel_config(&plugin, "hub", &mut cfg, patch, clear_hub_secret);
                    }
                }
                channel_config_json(&cfg)?;
                let changed = reset_hub || old != cfg;
                if changed && edit_user {
                    destination(channel_binding(c, id, pid)?.as_ref())?;
                }
                let mode_changed = mode.is_some_and(|mode| mode != inbound_mode(&state));
                Ok((cfg, changed, mode_changed))
            })?;
            // Reap the previous reader (and any outstanding poll) before switching modes or credentials.
            if changed || mode_changed {
                stop_reader()?;
            }
            let mut events = Vec::new();
            let mut ack_frames = Vec::new();
            self.inner.db.transaction(|c| {
                check_binding(c)?;
                if let Some(expected) = expected {
                    check_identity(expected, &service(c, id)?.0)?;
                }
                let hub_saved = changed || hub_patch;
                if hub_saved { retire_service_warnings(c, id)?; }
                // Persist the personal watermark before either replacement can produce a warning.
                let destination_edit = if edit_user {
                    let old = channel_binding(c, id, pid)?;
                    let binding_pid = old.as_ref().map_or(pid, |b| s(b,"principal_id"));
                    let (config, serialized, label) = destination(old.as_ref())?;
                    let remote_ingress = match &old {
                        Some(binding) if !reset_user && serialized == s(binding, "user_config_json") => {
                            binding["remote_ingress"].clone()
                        }
                        _ => json!(context.remote_ingress),
                    };
                    let updated_ms = if hub_saved && old.is_some() {
                        now_ms() // The upsert preserves the existing Hub Save watermark.
                    } else {
                        retire_channel_warnings(c, id, binding_pid, None)?
                    };
                    let enabled = !reset_user && enabled_patch.unwrap_or_else(|| old.as_ref().is_none_or(|b| n(b,"enabled")==1));
                    let boundary = if enabled && old.as_ref().is_none_or(|b| n(b,"enabled")==0) { max_seq(c)? } else { old.as_ref().map(|b| n(b,"last_delivered_seq")).unwrap_or(0) };
                    c.execute("INSERT INTO hub_human_channels(principal_id,plugin_id,owner_user,enabled,user_config_json,display_label,last_delivered_seq,updated_ms,remote_ingress) VALUES(?,?,?,?,?,?,?,?,?) ON CONFLICT(principal_id,plugin_id) DO UPDATE SET binding_generation=binding_generation+1,remote_ingress=excluded.remote_ingress,owner_user=excluded.owner_user,enabled=excluded.enabled,user_config_json=excluded.user_config_json,display_label=excluded.display_label,last_delivered_seq=excluded.last_delivered_seq,updated_ms=MAX(updated_ms,excluded.updated_ms)",
                        &[json!(binding_pid),json!(id),caller["owner_user"].clone(),json!(if enabled{1}else{0}),json!(serialized),label,json!(boundary),json!(updated_ms),remote_ingress])?;
                    Some((binding_pid.to_owned(), old.as_ref().map(|b|parse(b,"user_config_json")), config))
                } else {
                    None
                };
                let mut candidates = if hub_saved {
                    save_channel_service(c, &plugin, &cfg)?
                } else {
                    Vec::new()
                };
                if reset_hub {
                    c.execute("UPDATE hub_plugin_services SET service_state_json='{}' WHERE plugin_id=?", &[json!(id)])?;
                    c.execute("UPDATE hub_pairing_codes SET consumed_ms=COALESCE(consumed_ms,?),redemption_json=NULL WHERE plugin_id=?", &[json!(now_ms()), json!(id)])?;
                }
                if let Some(mode) = mode {
                    save_service(c, id, &cfg)?;
                    save_inbound_mode(c, id, mode)?;
                }
                if reset_user || p["cancel_pair"] == true { cancel_pair(c, id, pid)?; }
                if let Some((binding_pid, old, config)) = destination_edit {
                    candidates.extend(replace_destination(c, &plugin, &binding_pid, old.as_ref(), &config)?);
                }
                reconcile_bindings(c, &cfg, changed)?;
                self.settle_fanout_acks(c, id, &candidates, &mut events, &mut ack_frames)?;
                audit(c,s(caller,"principal_id"),"channel_configure",id,&json!({"enabled":p["enabled"]}))?;
                Ok(())
            })?;
            self.publish_post_commit(events, ack_frames);
            self.emit(json!({"type":"kv"}));
            let mut result = json!({"ok":true,"committed":true});
            let maintenance = (|| {
                let process = self
                    .inner
                    .processes
                    .lock()
                    .map_err(|_| "Process lock poisoned")?
                    .get(id)
                    .cloned();
                if let Some(process) = process {
                    self.configure_process(id, &process)?;
                }
                self.tick_channels()
            })();
            if let Err(error) = maintenance {
                result["maintenance_warning"] = json!(error);
            }
            match self.channel_list(caller) {
                Ok(inventory) => result["channels"] = inventory["channels"].clone(),
                Err(error) => result["inventory_warning"] = json!(error),
            }
            return Ok(result);
        }
        if op == "human_channel_poll" {
            self.inner.db.read(check_binding)?;
            self.tick_channels()?;
            return Ok(json!({"ok":true}));
        }
        if op != "human_channels_test" && op != "human_channel_pair_start" {
            return Err(format!("INVALID_INPUT: Unknown hub RPC op: {op}"));
        }
        if op == "human_channel_pair_start" && plugin.channel.pairing["supported"] != true {
            return Err("INVALID_INPUT: pairing is not supported".into());
        }
        let (cfg, user, changed, saved_user_ready) = self.inner.db.transaction(|c| {
            check_binding(c)?;
            let (old, state) = service(c, id)?;
            if op == "human_channel_pair_start" && inbound_mode(&state) == "outbound_only" {
                return Err("INVALID_INPUT: Pairing requires Replies enabled (Primary mode); link an existing account or enter your destination manually".into());
            }
            let mut cfg = old.clone();
            if let Some(patch) = p.get("hub_config") {
                merge_channel_config(&plugin, "hub", &mut cfg, patch, clear_hub_secret);
            }
            let saved_user = channel_binding(c, id, pid)?.map(|b| parse(&b, "user_config_json"));
            let mut user = saved_user.clone().unwrap_or(json!({}));
            if let Some(patch) = p.get("user_config") {
                merge_channel_config(&plugin, "user", &mut user, patch, clear_user_secret);
            }
            channel_config_json(&cfg)?;
            channel_config_json(&user)?;
            let changed = cfg != old;
            let saved_user_ready =
                saved_user.as_ref() == Some(&user) && ready(&plugin, &user, "user");
            Ok((cfg, user, changed, saved_user_ready))
        })?;
        if op == "human_channels_test" {
            let process = self.ensure_process(&plugin)?;
            let result = process.request_after_send(
                json!({"op":"test","user":caller["owner_user"],"hub_config":cfg,"user_config":user}),
                || drop(lifecycle),
            );
            self.wake_worker();
            let mut result = match result {
                Ok(result) => result,
                Err(RequestError::NotSent(error) | RequestError::Cancelled(error)) => {
                    return Err(error);
                }
                Err(RequestError::EffectUnknown(error)) => {
                    return Ok(json!({"ok":false,"effect_unknown":true,"error":error}));
                }
            };
            match (result["ok"].as_bool(), effect_unknown(&result)) {
                (Some(false), Ok(_)) => return Ok(result),
                (Some(true), Ok(false)) => {}
                _ => {
                    return Ok(
                        json!({"ok":false,"effect_unknown":true,"error":"Channel test returned no valid delivery status"}),
                    )
                }
            }
            // A test can preview unsaved credentials; do not label a different saved service.
            if !changed {
                match self.inner.db.diagnostic_transaction(|c| {
                    if service(c, id)?.0 != cfg || !process.alive() {
                        return Ok(false);
                    }
                    let label_changed = persist_service_label(c, id, &result)?;
                    // A successful draft test must not verify a saved destination. Recheck the
                    // binding as config and pairing can change while the child sends the test.
                    if !saved_user_ready {
                        return Ok(label_changed);
                    }
                    let Some(binding) = channel_binding(c, id, pid)?
                        .filter(|b| parse(b, "user_config_json") == user)
                    else {
                        return Ok(label_changed);
                    };
                    let binding_pid = s(&binding, "principal_id");
                    let verified_ms = retire_channel_warnings(c, id, binding_pid, None)?;
                    verify_delivery(c, id, binding_pid, verified_ms)?;
                    Ok(true)
                }) {
                    Ok(true) => self.emit(json!({"type":"kv"})),
                    Ok(false) => {}
                    Err(error) => result["maintenance_warning"] = json!(error),
                }
            }
            return Ok(result);
        }
        // Prepare on the current reader with the draft credentials in the request.
        // Do not retire it before a pending redemption can win during preparation.
        let process = self.ensure_process(&plugin)?;
        self.configure_process(id, &process)?;
        let code = pair_code()?;
        let expires = now_ms() + 600_000;
        let result = process.request(json!({"op":"format_pair","code":code,"hub_config":cfg}))?;
        if result["ok"] != true {
            return Err(format!("PLUGIN_EXEC_FAILED: {}", s(&result, "error")));
        }
        let instruction = required(&result, "instruction")?;
        if changed {
            stop_reader()?;
        }
        let mut events = Vec::new();
        let mut ack_frames = Vec::new();
        self.inner.db.transaction(|c| {
            check_binding(c)?;
            if changed || hub_patch {
                retire_service_warnings(c, id)?;
                let candidates = save_channel_service(c, &plugin, &cfg)?;
                reconcile_bindings(c, &cfg, changed)?;
                self.settle_fanout_acks(c, id, &candidates, &mut events, &mut ack_frames)?;
            }
            persist_service_label(c, id, &result)?;
            cancel_pair(c, id, pid)?;
            save_pairing_receipt(
                c,
                id,
                caller,
                &code,
                expires,
                &result,
                context.remote_ingress,
            )
        })?;
        self.publish_post_commit(events, ack_frames);
        self.emit(json!({"type":"kv"}));
        let mut receipt = json!({"ok":true,"committed":true,"code":code,"instruction":instruction,"pairing_command":result["pairing_command"],"pairing_url":result["pairing_url"],"service_label":result_service_label(&result),"expires_at_ms":expires});
        project_legacy_pairing_fields(&mut receipt, &result);
        if let Err(error) = self.ensure_process(&plugin) {
            receipt["maintenance_warning"] = json!(error);
        }
        Ok(receipt)
    }
    pub(super) fn channel_list(&self, caller: &Value) -> Result<Value, String> {
        let plugins = self
            .inner
            .plugins
            .lock()
            .map_err(|_| "Registry lock poisoned")?
            .clone();
        let is_admin = admin(Some(caller)).is_ok();
        self.inner.db.read_transaction(|c| {
            let inbox_paused = find_human(c,caller)?.1.is_some_and(|reg| reg["human_paused"] == true);
            let account = crate::core::auth::account_status(caller,is_admin);
            let mut channels=Vec::new();
            let mut bytes = PAGE_OVERHEAD + account.to_string().len();
            let pid = s(caller,"principal_id");
            for plugin in &plugins {
                let (cfg,health) = service(c,&plugin.id)?;
                let binding=channel_binding(c,&plugin.id,pid)?.unwrap_or(Value::Null);
                let user=parse(&binding,"user_config_json");
                let has_hub_service=plugin.fields.iter().any(|f|s(f,"scope")=="hub");
                let can_configure_hub=has_hub_service && is_admin;
                let hub_configured_any=plugin.fields.iter().any(|f|s(f,"scope")=="hub" && configured(&cfg[s(f,"key")]));
                let can_edit_personal=plugin.fields.iter().any(|f|s(f,"scope")=="user");
                let pairing_supported=plugin.channel.pairing["supported"]==true;
                let mode=inbound_mode(&health);
                let outbound_only=mode == "outbound_only";
                let pairing_enabled=pairing_supported && !outbound_only;
                let hub_ready=ready(plugin,&cfg,"hub");
                let user_ready=ready(plugin,&user,"user");
                let enabled=!binding.is_null() && n(&binding,"enabled")==1 && user_ready;
                let pair = pending_pair(c, &plugin.id, pid)?;
                let status=if hub_ready && !pair.is_null() && !user_ready { "pairing_pending" }
                    else if hub_ready && user_ready && enabled { "ready" }
                    else if hub_ready && user_ready { "paused" }
                    else if hub_ready { "hub_ready" } else { "not_configured" };
                let label=binding["display_label"].as_str().filter(|s| !s.is_empty());
                let mut detail=match status {
                    "ready" | "paused" if inbox_paused=>"Delivery is paused while the Human Inbox is paused".into(),
                    "ready"=>label.map(|l|format!("Connected as {l} · Ready for notifications")).unwrap_or("Connected and ready for notifications".into()),
                    "paused"=>label.map(|l|format!("Paused ({l}) · Enable to resume notifications")).unwrap_or("Paused · Enable to resume notifications".into()),
                    "pairing_pending"=>"Pairing in progress · Send the pairing command below to finish linking".into(),
                    "hub_ready" if pairing_enabled=>"Service ready · Pair your account with one click".into(),
                    "hub_ready"=>"Service ready · Enter your personal destination fields below".into(),
                    _ if !can_configure_hub=>"Not yet enabled by Hub administrator".into(),
                    _ if pairing_enabled=>"Configure service credentials and pair your account".into(),
                    _=>"Configure service credentials and enter your destination".into(),
                };
                let mut warning = false;
                let mut error_origin: Option<&str> = None;
                let warning_since = n(&binding, "updated_ms").max(n(&binding, "delivery_verified_ms"));
                // Legacy successes can still mask older warnings after verification is invalidated.
                if let Some(failed) = one(c,
                    "WITH latest_warning AS (
                         SELECT rowid,status,last_error,delivered_ms FROM hub_channel_deliveries
                         WHERE plugin_id=?1 AND principal_id IN (?2,?3)
                           AND delivered_ms >= ?4
                           AND status IN ('failed','failed_permanent','effect_unknown','in_flight')
                           AND COALESCE(last_error, '') <> ''
                         ORDER BY delivered_ms DESC, rowid DESC LIMIT 1
                     )
                     SELECT status,last_error FROM latest_warning w WHERE NOT EXISTS (
                         SELECT 1 FROM hub_channel_deliveries d WHERE d.plugin_id=?1 AND d.principal_id IN (?2,?3)
                           AND d.status='delivered'
                           AND (d.delivered_ms>w.delivered_ms OR (d.delivered_ms=w.delivered_ms AND d.rowid>w.rowid))
                     )",
                    &[json!(plugin.id), json!(pid), json!(alternate_oidc_principal(pid)), json!(warning_since)],
                )? {
                    warning = true;
                    error_origin = Some("user");
                    detail = if failed["status"] == "effect_unknown" {
                        format!("Delivery outcome unknown; automatic replay stopped to avoid duplicates. {}", s(&failed, "last_error"))
                    } else {
                        s(&failed, "last_error").into()
                    };
                }
                let mut delivery_unverified = false;
                if let Some(since) = health["delivery_unverified_since_ms"].as_i64().filter(|_| enabled && hub_ready) {
                    if n(&binding,"delivery_verified_ms") < since {
                        delivery_unverified = true;
                        let guide = s(&plugin.channel.pairing,if outbound_only {"outboundOnlyDeliveryVerificationHelpText"} else {"deliveryVerificationHelpText"});
                        let label = health["service_label"].as_str().unwrap_or("the new service");
                        let mut guidance = format!("Delivery unverified for {label}.");
                        if !guide.is_empty() { guidance.push(' '); guidance.push_str(guide); }
                        if warning { detail.push(' '); detail.push_str(&guidance); } else { detail = guidance; }
                        warning = true;
                        error_origin = Some("user");
                    }
                }
                if let Some(error) = health["poll_error"].as_str() { warning = true; error_origin = Some("hub"); if delivery_unverified { detail.push(' '); detail.push_str(error); } else { detail = error.into(); } }
                let fs=plugin.fields.iter().map(|f| {
                    let hub=s(f,"scope")=="hub";
                    let val=if hub { &cfg[s(f,"key")] } else { &user[s(f,"key")] };
                    let is_secret=s(f,"type")=="secret";
                    let hidden=hub && !is_admin;
                    let redacted=hidden || is_secret;
                    let value=if redacted || val.is_null() { String::new() } else { val.as_str().map(str::to_owned).unwrap_or_else(||val.to_string()) };
                    let placeholder=outbound_only.then(|| f["outboundOnlyPlaceholder"].as_str()).flatten().unwrap_or_else(|| s(f,"placeholder"));
                    json!({"key":f["key"],"scope":f["scope"],"label":f["label"],"type":f["type"],"required":f["required"].as_bool().unwrap_or(false),
                        "placeholder":placeholder,"configured_placeholder":f["configuredPlaceholder"].as_str().unwrap_or(if is_secret{"•••••••• (Saved — enter new value to replace)"}else{placeholder}),
                        "help_text":f["helpText"].as_str(),"value":value,"configured":configured(val),"hidden":hidden,"redacted":redacted})
                }).collect::<Vec<_>>();
                let mut channel = json!({"id":plugin.id,"display_name":plugin.display_name,
                    "sf_symbol":plugin.sf_symbol,"tint":plugin.tint,
                    "has_hub_service":has_hub_service,"hub_ready":hub_ready,"can_configure_hub":can_configure_hub,
                    "can_clear_hub":can_configure_hub&&hub_configured_any,"can_edit_personal":can_edit_personal,
                    "can_pair":pairing_enabled&&(hub_ready||can_configure_hub),
                    "supports_outbound_only":plugin.channel.supports_outbound_only,
                    "inbound_mode":(is_admin || hub_ready).then_some(mode),"service_label":hub_ready.then_some(&health["service_label"]),"service_identity":public_service_identity(plugin,&cfg),
                    "can_test":((hub_ready&&user_ready)||can_edit_personal)&&(hub_ready||can_configure_hub),
                    "can_unpair":user_ready||!pair.is_null(),"error_origin":error_origin,
                    "enabled":enabled,"configured":hub_ready&&user_ready,"inbox_paused":inbox_paused,"delivery_enabled":enabled&&hub_ready&&user_ready&&!inbox_paused,"status":status,"detail":detail,"display_label":binding["display_label"],
                    "hub_provided":hub_ready&&has_hub_service,
                    "setup_guide":plugin.channel.setup_guide,"setup_guide_url":plugin.channel.setup_guide_url,
                    "pairing_help_text":plugin.channel.pairing[if outbound_only {"outboundOnlyHelpText"} else {"helpText"}].as_str(),
                    "pairing_supported":pairing_supported,
                    "pairing_action_label":plugin.channel.pairing["actionLabel"].as_str().unwrap_or("Pair Account…"),
                    "warning":warning,"delivery_unverified":delivery_unverified,"pairing_manual_disclosure":plugin.channel.pairing["manualDisclosure"]==true,"pairing_open_url_label":plugin.channel.pairing["openUrlLabel"],"pairing_pending":!pair.is_null(),"pairing_code":pair["code"],"pairing_instruction":pair["instruction"],"pairing_command":pair["pairing_command"],"pairing_url":pair["pairing_url"],"fields":fs});
                project_legacy_pairing_fields(&mut channel, &pair);
                channel["interactive_approvals"] = json!(plugin.channel.interactive_approvals);
                for (key, label) in [
                    ("service_save_label", &plugin.channel.service_actions.save),
                    ("service_change_label", &plugin.channel.service_actions.change),
                    ("service_clear_label", &plugin.channel.service_actions.clear),
                ] {
                    if let Some(label) = label {
                        channel[key] = json!(label);
                    }
                }
                channel["channel_binding_revision"] = json!(channel_binding_revision(plugin, &cfg, &health, &binding, &pair, is_admin));
                channel["expires_at_ms"] = pair["expires_at_ms"].clone();
                if can_configure_hub {
                    channel["service_config_generation"] = service_config_generation(c, &plugin.id)?;
                }
                bytes += channel.to_string().len() + 1;
                if bytes >= MAX_RPC_BYTES {
                    return Err("RESOURCE_LIMIT: Channel inventory exceeds response frame budget".into());
                }
                channels.push(channel);
            }
            Ok(json!({"channels":channels,"account":account}))
        })
    }
}
