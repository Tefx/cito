//! Channel settings, service identity, binding versions and delivery fences.
use super::*;

// A manual destination can be outbound-only even when private pairing is supported.
pub(super) fn private_identity(plugin: &ChannelPlugin, config: &Value) -> Option<String> {
    let pairing = &plugin.channel.pairing;
    if pairing["manualOutboundOnly"] == true {
        return None;
    }
    let key = pairing["privateIdentityField"].as_str()?;
    let raw = config[key].as_str()?.trim();
    match pairing.get("privateIdentityFormat") {
        None => (!raw.is_empty()).then(|| raw.to_owned()),
        Some(format) if format == "positiveInteger" => raw
            .parse::<i64>()
            .ok()
            .filter(|n| *n > 0)
            .map(|n| n.to_string()),
        _ => None,
    }
}

// Older writers stored identical inbound IDs for manual and redeemed destinations.
// Upgrade before maintenance expires the receipts; never reconstruct IDs from a destination.
pub(super) fn migrate_pairing_proofs(c: &Connection, plugin: &ChannelPlugin) -> Result<(), String> {
    let field = plugin.channel.pairing["privateIdentityField"].as_str();
    for binding in c.query(
        "SELECT principal_id,user_config_json,updated_ms,binding_generation
         FROM hub_human_channels WHERE plugin_id=?
         AND json_type(user_config_json,'$._paired') IS NOT 'true'
         AND (json_extract(user_config_json,'$._external_chat_id') IS NOT NULL
              OR json_extract(user_config_json,'$._external_user_id') IS NOT NULL)",
        &[json!(plugin.id)],
    )? {
        let pid = s(&binding, "principal_id");
        let mut config = parse(&binding, "user_config_json");
        let chat = s(&config, "_external_chat_id");
        let user = s(&config, "_external_user_id");
        let verified = !chat.is_empty()
            && !user.is_empty()
            && field.is_some_and(|key| config[key] == chat)
            && one(
                c,
                // Redemption writes the binding before consuming the code. A later Save
                // can recreate the very same IDs; delivery verification is not pairing.
                // Legacy audits don't identify resets, so fail closed on a tied Save
                // unless generation zero proves no personal rewrite. A service-only
                // Save can advance updated_ms without touching the binding generation.
                "SELECT redemption_json FROM hub_pairing_codes
                 WHERE plugin_id=?1 AND principal_id IN (?2,?3) AND consumed_ms IS NOT NULL
                   AND redemption_json IS NOT NULL AND (?5=0 OR (consumed_ms>=?4 AND NOT EXISTS (
                       SELECT 1 FROM hub_audit_log WHERE action='channel_configure'
                         AND target_id=?1 AND principal_id IN (?2,?3) AND ts_ms>=consumed_ms
                   ))) ORDER BY consumed_ms DESC,rowid DESC LIMIT 1",
                &[
                    json!(plugin.id),
                    json!(pid),
                    json!(alternate_oidc_principal(pid)),
                    binding["updated_ms"].clone(),
                    binding["binding_generation"].clone(),
                ],
            )?
            .is_some_and(|row| parse(&row, "redemption_json") == json!([chat, user]));
        if verified {
            config["_paired"] = json!(true);
        } else if let Some(fields) = config.as_object_mut() {
            fields.remove("_external_chat_id");
            fields.remove("_external_user_id");
            retire_pairing_receipts(c, &plugin.id, pid)?;
        }
        c.execute(
            "UPDATE hub_human_channels SET user_config_json=?,binding_generation=binding_generation+1
             WHERE plugin_id=? AND principal_id=?",
            &[json!(channel_config_json(&config)?), json!(plugin.id), json!(pid)],
        )?;
    }
    Ok(())
}

pub(super) fn configured(v: &Value) -> bool {
    match v {
        Value::String(s) => !s.trim().is_empty(),
        Value::Null => false,
        _ => true,
    }
}
pub(super) fn ready(plugin: &ChannelPlugin, config: &Value, scope: &str) -> bool {
    plugin
        .fields
        .iter()
        .filter(|f| s(f, "scope") == scope && f["required"] == true)
        .all(|f| configured(&config[s(f, "key")]))
}
// Check patches and their final stored form: merges and pairing metadata can grow either scope.
pub(super) fn channel_config_json(config: &Value) -> Result<String, String> {
    let fields = config
        .as_object()
        .ok_or("INVALID_INPUT: channel config must be an object")?;
    if fields
        .values()
        .filter_map(Value::as_str)
        .any(|s| s.len() > 64 * 1024)
    {
        return Err("INVALID_INPUT: channel config field exceeds 64 KiB".into());
    }
    let encoded = config.to_string();
    if encoded.len() > 256 * 1024 {
        return Err("INVALID_INPUT: channel config exceeds 256 KiB".into());
    }
    Ok(encoded)
}
pub(super) fn validate_config(
    plugin: &ChannelPlugin,
    patch: &Value,
    scope: &str,
) -> Result<(), String> {
    channel_config_json(patch)?;
    let patch = patch
        .as_object()
        .ok_or("INVALID_INPUT: channel config must be an object")?;
    for (key, value) in patch {
        let field = plugin
            .fields
            .iter()
            .find(|f| s(f, "key") == key && s(f, "scope") == scope)
            .ok_or_else(|| format!("INVALID_INPUT: unknown {scope} field: {key}"))?;
        if !(value.is_null()
            || value.is_string()
            || s(field, "type") == "boolean" && value.is_boolean())
        {
            return Err(format!("INVALID_INPUT: wrong type for {key}"));
        }
    }
    Ok(())
}
pub(super) fn service(c: &Connection, id: &str) -> Result<(Value, Value), String> {
    let row = one(
        c,
        "SELECT config_json,service_state_json FROM hub_plugin_services WHERE plugin_id=?",
        &[json!(id)],
    )?;
    Ok(row
        .as_ref()
        .map(|r| (parse(r, "config_json"), parse(r, "service_state_json")))
        .unwrap_or((json!({}), json!({}))))
}
fn service_identity(plugin: &ChannelPlugin, cfg: &Value) -> Value {
    let identity = &plugin.channel.service_identity;
    let Some(field) = identity["field"].as_str() else {
        return cfg.clone();
    };
    let value = s(cfg, field);
    json!(identity["separator"]
        .as_str()
        .filter(|separator| !separator.is_empty())
        .and_then(|separator| value.split_once(separator).map(|(prefix, _)| prefix))
        .filter(|prefix| !prefix.is_empty())
        .unwrap_or(value))
}
pub(super) fn public_service_identity(plugin: &ChannelPlugin, cfg: &Value) -> Value {
    let identity = &plugin.channel.service_identity;
    let prefix = identity["field"].as_str().and_then(|field| {
        let separator = identity["separator"].as_str().filter(|s| !s.is_empty())?;
        let (prefix, rest) = cfg[field].as_str()?.split_once(separator)?;
        if prefix.is_empty() || rest.trim().is_empty() || rest.contains(separator) {
            return None;
        }
        match identity.get("publicFormat") {
            None => Some(prefix),
            Some(format)
                if format == "positiveInteger"
                    && prefix.bytes().all(|b| b.is_ascii_digit())
                    && prefix.parse::<i64>().is_ok_and(|n| n > 0) =>
            {
                Some(prefix)
            }
            _ => None,
        }
    });
    json!(prefix)
}

pub(super) fn validate_inbound_mode(
    plugin: &ChannelPlugin,
    raw: Option<&str>,
) -> Result<&'static str, String> {
    match raw {
        Some("primary") => Ok("primary"),
        Some("outbound_only") if plugin.channel.supports_outbound_only => Ok("outbound_only"),
        _ => Err("INVALID_INPUT: Unsupported inbound_mode".into()),
    }
}

// The caller saves the service row in this same transaction before setting its mode.
pub(super) fn save_inbound_mode(c: &Connection, id: &str, mode: &str) -> Result<(), String> {
    let (_, mut state) = service(c, id)?;
    if inbound_mode(&state) != mode {
        c.execute("UPDATE hub_plugin_services SET config_generation=lower(hex(randomblob(16))) WHERE plugin_id=?", &[json!(id)])?;
    }
    state["inbound_mode"] = json!(mode);
    if mode == "outbound_only" {
        if let Some(fields) = state.as_object_mut() {
            fields.remove("poll_error");
            fields.remove("process_retry_at_ms");
        }
        c.execute(
            "UPDATE hub_pairing_codes SET consumed_ms=? WHERE plugin_id=? AND consumed_ms IS NULL",
            &[json!(now_ms()), json!(id)],
        )?;
    }
    write_service_state(c, id, &state)
}

pub(super) fn inbound_mode(state: &Value) -> &str {
    state["inbound_mode"].as_str().unwrap_or("primary")
}

pub(in crate::core) fn channel_display_label(label: &Value) -> Option<&str> {
    label
        .as_str()
        .map(str::trim)
        .filter(|s| (1..=128).contains(&s.len()))
}

// Plugin protocol compatibility: older implementations supply only bot_username.
pub(super) fn result_service_label(result: &Value) -> Option<&str> {
    ["service_label", "bot_username"]
        .into_iter()
        .filter_map(|key| result[key].as_str())
        .find(|label| !label.is_empty())
}

pub(super) fn write_service_state(c: &Connection, id: &str, state: &Value) -> Result<(), String> {
    c.execute(
        "UPDATE hub_plugin_services SET service_state_json=? WHERE plugin_id=?",
        &[json!(state.to_string()), json!(id)],
    )?;
    Ok(())
}

pub(super) fn persist_service_label(
    c: &Connection,
    id: &str,
    result: &Value,
) -> Result<bool, String> {
    let Some(label) = result_service_label(result) else {
        return Ok(false);
    };
    let (cfg, mut state) = service(c, id)?;
    if state["service_label"] == label {
        return Ok(false);
    }
    save_service(c, id, &cfg)?;
    state["service_label"] = json!(label);
    write_service_state(c, id, &state)?;
    Ok(true)
}

type FanoutCandidates = Vec<(String, i64)>;

pub(super) fn save_channel_service(
    c: &Connection,
    plugin: &ChannelPlugin,
    cfg: &Value,
) -> Result<FanoutCandidates, String> {
    if plugin.channel.service_identity["field"].as_str().is_none() {
        save_service(c, &plugin.id, cfg)?;
        return Ok(Vec::new());
    }
    let (old, _) = service(c, &plugin.id)?;
    let change = if service_identity(plugin, &old) != service_identity(plugin, cfg) {
        ServiceChange::Identity
    } else {
        ServiceChange::SameIdentity
    };
    let (changed, candidates) = save_service_state(c, &plugin.id, cfg, change)?;
    if changed
        && matches!(change, ServiceChange::Identity)
        && [
            "deliveryVerificationHelpText",
            "outboundOnlyDeliveryVerificationHelpText",
        ]
        .iter()
        .any(|key| !s(&plugin.channel.pairing, key).is_empty())
        && ready(plugin, &old, "hub")
        && ready(plugin, cfg, "hub")
    {
        let (_, mut state) = service(c, &plugin.id)?;
        state["delivery_unverified_since_ms"] = json!(now_ms());
        write_service_state(c, &plugin.id, &state)?;
    }
    Ok(candidates)
}
pub(super) fn save_service(c: &Connection, id: &str, cfg: &Value) -> Result<bool, String> {
    save_service_state(c, id, cfg, ServiceChange::Configuration).map(|(changed, _)| changed)
}
#[derive(Clone, Copy)]
enum ServiceChange {
    Configuration,
    SameIdentity,
    Identity,
}
fn save_service_state(
    c: &Connection,
    id: &str,
    cfg: &Value,
    change: ServiceChange,
) -> Result<(bool, FanoutCandidates), String> {
    let (old, state) = service(c, id)?;
    let changed = old != *cfg;
    if !changed
        && one(
            c,
            "SELECT 1 FROM hub_plugin_services WHERE plugin_id=?",
            &[json!(id)],
        )?
        .is_some()
    {
        return Ok((false, Vec::new()));
    }
    let state = match change {
        ServiceChange::SameIdentity => state,
        // Keep the inbound role when replacing credentials, too: otherwise a
        // credential edit could silently start a duplicate poller.
        _ => state
            .get("inbound_mode")
            .map_or_else(|| json!({}), |mode| json!({"inbound_mode":mode})),
    };
    c.execute("INSERT INTO hub_plugin_services(plugin_id,config_json,service_state_json,updated_ms) VALUES(?,?,?,?) ON CONFLICT(plugin_id) DO UPDATE SET config_json=excluded.config_json,service_state_json=excluded.service_state_json,updated_ms=excluded.updated_ms", &[json!(id),json!(channel_config_json(cfg)?),json!(state.to_string()),json!(now_ms())])?;
    let candidates = if matches!(change, ServiceChange::Identity) {
        let candidates = fence_in_flight(
            c,
            id,
            None,
            "Service identity replaced during delivery; check the previous account",
        )?;
        invalidate_delivery_verification(c, id, None)?;
        c.execute(
            "DELETE FROM hub_channel_delivery_msgs WHERE plugin_id=?",
            &[json!(id)],
        )?;
        c.execute("UPDATE hub_channel_deliveries SET external_msg_id=NULL,from_listener_id=NULL,reservation_id=NULL WHERE plugin_id=?", &[json!(id)])?;
        candidates
    } else {
        Vec::new()
    };
    if !matches!(change, ServiceChange::SameIdentity) {
        c.execute(
            "DELETE FROM hub_processed_replies WHERE plugin_id=?",
            &[json!(id)],
        )?;
        // Approval callbacks share the service's update namespace, not the
        // lifetime of the installed plugin or of an individual pairing.
        c.execute(
            "DELETE FROM hub_approval_updates WHERE plugin_id=?",
            &[json!(id)],
        )?;
        // Generic configuration edits retain confirmed chunks; identity replacement fences them.
        c.execute(
            "UPDATE hub_pairing_codes SET consumed_ms=? WHERE plugin_id=? AND consumed_ms IS NULL",
            &[json!(now_ms()), json!(id)],
        )?;
    }
    Ok((changed, candidates))
}
pub(super) const REDACTED_SECRET: &str = "••••••••";
pub(super) fn merge_channel_config(
    plugin: &ChannelPlugin,
    scope: &str,
    base: &mut Value,
    patch: &Value,
    allow_clear_secret: bool,
) {
    if let Some(patch) = patch.as_object() {
        for (key, value) in patch {
            let secret = plugin
                .fields
                .iter()
                .any(|f| s(f, "key") == key && s(f, "scope") == scope && s(f, "type") == "secret");
            if secret
                && (value.as_str() == Some(REDACTED_SECRET)
                    || (!configured(value) && !allow_clear_secret))
            {
                continue;
            }
            if !configured(value) {
                if let Some(m) = base.as_object_mut() {
                    m.remove(key);
                }
            } else {
                base[key] = value.clone();
            }
        }
    }
}
// Destination replacement retires reservation tokens atomically with the binding.
// Unknown effects remain terminal; confirmed delivery cursors never move backwards.
pub(super) fn replace_destination(
    c: &Connection,
    plugin: &ChannelPlugin,
    pid: &str,
    old: Option<&Value>,
    config: &Value,
) -> Result<FanoutCandidates, String> {
    let id = &plugin.id;
    let identity = |v: &Value| {
        (
            v["_external_chat_id"].as_str().map(str::to_owned),
            v["_external_user_id"].as_str().map(str::to_owned),
        )
    };
    let next = identity(config);
    if next.0.is_some() && next.1.is_some() {
        for binding in c.query(
            "SELECT * FROM hub_human_channels WHERE plugin_id=?",
            &[json!(id)],
        )? {
            if !principal_ids_equal(s(&binding, "principal_id"), pid)
                && identity(&parse(&binding, "user_config_json")) == next
            {
                return Err("DESTINATION_IN_USE: This external account belongs to another user, including paused accounts; unpair it first".into());
            }
        }
    }
    let replaced = old.is_some_and(|old| {
        identity(old) != next
            || next.0.is_none()
                && next.1.is_none()
                && plugin.channel.pairing["privateIdentityField"]
                    .as_str()
                    .map(|key| old[key] != config[key])
                    .unwrap_or(old != config)
    });
    if replaced || config.as_object().is_some_and(|fields| fields.is_empty()) {
        retire_pairing_receipts(c, id, pid)?;
    }
    if replaced {
        let alias = json!(alternate_oidc_principal(pid));
        c.execute(
            "DELETE FROM hub_channel_delivery_msgs WHERE plugin_id=? AND principal_id IN (?,?)",
            &[json!(id), json!(pid), alias.clone()],
        )?;
        let candidates = fence_in_flight(
            c,
            id,
            Some(pid),
            "Destination replaced while delivery was in flight; check the previous destination",
        )?;
        invalidate_delivery_verification(c, id, Some(pid))?;
        c.execute("UPDATE hub_channel_deliveries SET external_msg_id=NULL,reservation_id=NULL,from_listener_id=NULL,status=CASE WHEN status='failed_permanent' THEN 'failed' ELSE status END,last_error=CASE WHEN status IN ('failed','failed_permanent') THEN NULL ELSE last_error END,attempts=CASE WHEN status IN ('failed','failed_permanent') THEN 0 ELSE attempts END,next_retry_ms=CASE WHEN status IN ('failed','failed_permanent') THEN 0 ELSE next_retry_ms END WHERE plugin_id=? AND principal_id IN (?,?)", &[json!(id),json!(pid),alias])?;
        return Ok(candidates);
    }
    Ok(Vec::new())
}
// Pairing compatibility: retain the old receipt column and wire field for
// released peers. Neither is authority for the account or the service label.
pub(super) fn save_pairing_receipt(
    c: &Connection,
    id: &str,
    caller: &Value,
    code: &str,
    expires: i64,
    result: &Value,
    remote_ingress: Option<bool>,
) -> Result<(), String> {
    c.execute("INSERT INTO hub_pairing_codes(code,plugin_id,principal_id,owner_user,created_ms,expires_ms,instruction,pairing_command,pairing_url,bot_username,remote_ingress) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
        &[json!(code), json!(id), caller["principal_id"].clone(), caller["owner_user"].clone(),
        json!(now_ms()), json!(expires), result["instruction"].clone(), result["pairing_command"].clone(),
        result["pairing_url"].clone(), result["bot_username"].clone(), json!(remote_ingress)])?;
    Ok(())
}

pub(super) fn project_legacy_pairing_fields(receipt: &mut Value, source: &Value) {
    receipt["bot_username"] = source["bot_username"].clone();
}

pub(super) fn pending_pair(c: &Connection, id: &str, pid: &str) -> Result<Value, String> {
    Ok(one(c,"SELECT code,instruction,pairing_command,pairing_url,bot_username,expires_ms AS expires_at_ms FROM hub_pairing_codes WHERE principal_id IN (?,?) AND plugin_id=? AND consumed_ms IS NULL AND expires_ms>? ORDER BY created_ms DESC, rowid DESC LIMIT 1", &[json!(pid),json!(alternate_oidc_principal(pid)),json!(id),json!(now_ms())])?.unwrap_or(Value::Null))
}

// Service credentials can rotate underneath the same public account. Keep this
// token independent of runtime service health, cursors and personal edits.
pub(super) fn service_config_generation(c: &Connection, id: &str) -> Result<Value, String> {
    Ok(one(
        c,
        "SELECT config_generation FROM hub_plugin_services WHERE plugin_id=?",
        &[json!(id)],
    )?
    .map_or(Value::Null, |mut row| row["config_generation"].take()))
}

/// Personal writes, including redacted edits and pairing callbacks, advance the
/// generation. Delivery diagnostics, verification and Inbox edits do not.
pub(super) fn channel_binding_revision(
    plugin: &ChannelPlugin,
    cfg: &Value,
    health: &Value,
    binding: &Value,
    pair: &Value,
    is_admin: bool,
) -> String {
    crate::core::identity::hash(
        &json!([
            plugin.id,
            public_service_identity(plugin, cfg),
            ready(plugin, cfg, "hub"),
            binding["binding_generation"],
            pair["code"],
            inbound_mode(health),
            is_admin
        ])
        .to_string(),
    )
}

pub(super) fn channel_binding(
    c: &Connection,
    id: &str,
    pid: &str,
) -> Result<Option<Value>, String> {
    one(c, "SELECT * FROM hub_human_channels WHERE plugin_id=? AND principal_id IN (?,?) ORDER BY principal_id DESC LIMIT 1", &[json!(id),json!(pid),json!(alternate_oidc_principal(pid))])
}

// Warning text is independent of the delivery status, which fences replay.
pub(super) fn retire_channel_warnings(
    c: &Connection,
    id: &str,
    pid: &str,
    exclude_seq: Option<i64>,
) -> Result<i64, String> {
    let args = [
        json!(id),
        json!(pid),
        json!(alternate_oidc_principal(pid)),
        json!(exclude_seq),
    ];
    c.execute("UPDATE hub_channel_deliveries SET last_error=NULL WHERE plugin_id=?1 AND principal_id IN (?2,?3) AND (?4 IS NULL OR seq<>?4) AND last_error IS NOT NULL", &args)?;
    Ok(now_ms())
}

pub(super) fn retire_service_warnings(c: &Connection, id: &str) -> Result<(), String> {
    for row in c.query(
        "SELECT DISTINCT principal_id FROM hub_channel_deliveries WHERE plugin_id=?",
        &[json!(id)],
    )? {
        let pid = s(&row, "principal_id");
        let updated_ms = retire_channel_warnings(c, id, pid, None)?;
        c.execute("UPDATE hub_human_channels SET updated_ms=MAX(updated_ms,?) WHERE plugin_id=? AND principal_id IN (?,?)", &[json!(updated_ms),json!(id),json!(pid),json!(alternate_oidc_principal(pid))])?;
    }
    Ok(())
}

pub(super) fn next_outcome_ms(c: &Connection, id: &str, pid: &str) -> Result<i64, String> {
    let binding = channel_binding(c, id, pid)?;
    let watermark = binding.map_or(0, |b| {
        n(&b, "updated_ms").max(n(&b, "delivery_verified_ms"))
    });
    Ok(now_ms().max(watermark))
}

pub(super) fn verify_delivery(
    c: &Connection,
    id: &str,
    pid: &str,
    verified_ms: i64,
) -> Result<(), String> {
    c.execute("UPDATE hub_human_channels SET delivery_verified_ms=? WHERE plugin_id=? AND principal_id IN (?,?)", &[json!(verified_ms),json!(id),json!(pid),json!(alternate_oidc_principal(pid))])?;
    Ok(())
}

pub(super) fn invalidate_delivery_verification(
    c: &Connection,
    id: &str,
    pid: Option<&str>,
) -> Result<(), String> {
    let args = [
        json!(id),
        json!(pid),
        json!(pid.and_then(alternate_oidc_principal)),
    ];
    for binding in c.query("SELECT principal_id,delivery_verified_ms FROM hub_human_channels WHERE plugin_id=?1 AND (?2 IS NULL OR principal_id IN (?2,?3)) AND delivery_verified_ms IS NOT NULL", &args)? {
        let pid = s(&binding, "principal_id");
        // The same binding that hid the old warning must authorize its retirement.
        if alternate_oidc_principal(pid).is_some_and(|alias| alias.as_str() > pid)
            && channel_binding(c, id, pid)?.is_some_and(|current| current["principal_id"] != pid)
        {
            continue;
        }
        c.execute("UPDATE hub_channel_deliveries SET last_error=NULL WHERE plugin_id=? AND principal_id IN (?,?) AND delivered_ms<? AND (status<>'in_flight' OR attempts>0) AND last_error IS NOT NULL", &[json!(id),json!(pid),json!(alternate_oidc_principal(pid)),binding["delivery_verified_ms"].clone()])?;
    }
    c.execute("UPDATE hub_human_channels SET delivery_verified_ms=NULL WHERE plugin_id=?1 AND (?2 IS NULL OR principal_id IN (?2,?3)) AND delivery_verified_ms IS NOT NULL", &args)?;
    Ok(())
}

pub(super) fn fence_in_flight(
    c: &Connection,
    id: &str,
    pid: Option<&str>,
    error: &str,
) -> Result<FanoutCandidates, String> {
    let args = [
        json!(id),
        json!(pid),
        json!(pid.and_then(alternate_oidc_principal)),
    ];
    let candidates: FanoutCandidates = c.query(
        "SELECT principal_id,seq FROM hub_channel_deliveries WHERE plugin_id=?1 AND (?2 IS NULL OR principal_id IN (?2,?3)) AND status='in_flight'",
        &args,
    )?.into_iter().map(|row| (s(&row, "principal_id").to_owned(), n(&row, "seq"))).collect();
    let mut principals = std::collections::HashSet::new();
    for (pid, _) in &candidates {
        if !principals.insert(pid) {
            continue;
        }
        let binding = [json!(id), json!(pid), json!(alternate_oidc_principal(pid))];
        // An alias may already have been fenced in this batch. Keep one warning for both keys.
        let Some(warning) = one(c, "SELECT rowid FROM hub_channel_deliveries WHERE plugin_id=? AND principal_id IN (?,?) AND status='in_flight' ORDER BY rowid DESC LIMIT 1", &binding)? else {
            continue;
        };
        retire_channel_warnings(c, id, pid, None)?;
        let delivered_ms = next_outcome_ms(c, id, pid)?;
        c.execute("UPDATE hub_channel_deliveries SET status='effect_unknown',delivered_ms=?,outcome_ms=?,next_retry_ms=0 WHERE plugin_id=? AND principal_id IN (?,?) AND status='in_flight'",
            &[json!(delivered_ms), json!(now_ms()), binding[0].clone(), binding[1].clone(), binding[2].clone()])?;
        c.execute("UPDATE hub_channel_deliveries SET last_error=?,rowid=(SELECT MAX(rowid)+1 FROM hub_channel_deliveries) WHERE rowid=?", &[json!(error), warning["rowid"].clone()])?;
    }
    Ok(candidates)
}
fn retire_pairing_receipts(c: &Connection, id: &str, pid: &str) -> Result<(), String> {
    c.execute(
        "UPDATE hub_pairing_codes SET redemption_json=NULL
         WHERE plugin_id=? AND principal_id IN (?,?) AND redemption_json IS NOT NULL",
        &[json!(id), json!(pid), json!(alternate_oidc_principal(pid))],
    )?;
    Ok(())
}

pub(super) fn cancel_pair(c: &Connection, id: &str, pid: &str) -> Result<(), String> {
    c.execute("UPDATE hub_pairing_codes SET consumed_ms=? WHERE principal_id IN (?,?) AND plugin_id=? AND consumed_ms IS NULL", &[json!(now_ms()),json!(pid),json!(alternate_oidc_principal(pid)),json!(id)])?;
    Ok(())
}
