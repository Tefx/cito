//! Signal publication, stream visibility, consumer cursors, claims and ACKs.
use super::*;

pub(super) fn matches(subject: &str, filter: &str) -> bool {
    filter.is_empty()
        || filter == ">"
        || filter == "*"
        || subject == filter
        || filter.strip_suffix(".*").is_some_and(|p| {
            subject
                .strip_prefix(&format!("{p}."))
                .is_some_and(|x| !x.contains('.'))
        })
        || filter
            .strip_suffix(".>")
            .is_some_and(|p| subject.starts_with(&format!("{p}.")))
}
pub(super) fn subject_target(subject: &str) -> Option<&str> {
    subject
        .strip_prefix("cito.signal.")
        .or_else(|| subject.strip_prefix("cito.ack."))
}
pub(super) fn check_subject(subject: &str, wildcard: bool) -> Result<(), String> {
    let target = subject_target(subject).ok_or("PERMISSIONS_VIOLATION: invalid subject")?;
    if target.is_empty()
        || !target.bytes().all(|b| {
            b.is_ascii_alphanumeric() || b"_-".contains(&b) || (wildcard && b".*>".contains(&b))
        })
    {
        return Err("PERMISSIONS_VIOLATION: invalid subject".into());
    }
    Ok(())
}

pub(super) fn signal_wire(row: &Value) -> Result<Value, String> {
    Ok(
        json!({"seq":row["seq"],"subject":row["subject"],"created_ms":row["created_ms"],"data_b64":B64.encode(stored_bytes(row,"data")?),"acked_at_ms":row["acked_at_ms"],"remote_ingress":stored_remote_ingress(row)}),
    )
}
pub(super) fn default_stream(name: &str) -> Value {
    if name == KV_STREAM {
        json!({"name":name,"subjects":["$KV.cito_listeners.>"],"max_msgs_per_subject":1,"max_age":0,"retention":"limits","storage":"file","discard":"old"})
    } else {
        json!({"name":name,"subjects":["cito.signal.*"],"retention":"limits","max_age":1_800_000_000_000i64,"duplicate_window":1_800_000_000_000i64,"storage":"file","discard":"old"})
    }
}
pub(super) fn stream_config(c: &Connection, name: &str) -> Result<Value, String> {
    let row = one(
        c,
        "SELECT json_val FROM hub_meta WHERE key=?",
        &[json!(format!("stream:{name}"))],
    )?;
    if let Some(row) = row {
        Ok(parse(&row, "json_val"))
    } else if matches!(name, SIGNALS | KV_STREAM) {
        Ok(default_stream(name))
    } else {
        Err(format!("10059: stream not found: {name}"))
    }
}
pub(super) fn stream_info(c: &Connection, name: &str) -> Result<Value, String> {
    let config = stream_config(c, name)?;
    let state = if name == KV_STREAM {
        let count = one(c, "SELECT COUNT(*) AS messages FROM hub_kv", &[])?.unwrap_or(Value::Null);
        let rev =
            one(c, "SELECT int_val FROM hub_meta WHERE key='kv_seq'", &[])?.unwrap_or(Value::Null);
        json!({"messages":count["messages"],"last_seq":rev["int_val"],"first_seq":if n(&count,"messages")==0{0}else{1},"bytes":0,"consumer_count":0})
    } else if name == SIGNALS {
        one(c,"SELECT COUNT(*) AS messages,COALESCE(MAX(seq),0) AS last_seq,COALESCE(MIN(seq),0) AS first_seq,0 AS bytes,(SELECT COUNT(*) FROM hub_consumers) AS consumer_count FROM hub_signals WHERE created_ms>=?",&[json!(signal_cutoff(&config, now_ms()))])?.unwrap_or(Value::Null)
    } else {
        json!({"messages":0,"last_seq":0,"first_seq":0,"bytes":0,"consumer_count":0})
    };
    Ok(json!({"config":config,"state":state,"ts":crate::core::identity::iso(now_ms() as u64)}))
}
pub(super) fn signal_cutoff(config: &Value, now: i64) -> i64 {
    let age_ns = config["max_age"].as_i64().unwrap_or(1_800_000_000_000);
    if age_ns <= 0 {
        return i64::MIN;
    }
    // With millisecond timestamps, floor((age_ns - 1) / 1_000_000) is
    // the largest elapsed time strictly below the nanosecond expiry.
    now.saturating_sub((age_ns - 1) / 1_000_000)
}
pub(super) fn duplicate_cutoff(config: &Value, now: i64) -> i64 {
    now - (config["duplicate_window"]
        .as_i64()
        .unwrap_or(1_800_000_000_000)
        / 1_000_000)
        .max(0)
}
pub(super) fn signal_readable(
    c: &Connection,
    row: &Value,
    p: Option<&Value>,
) -> Result<bool, String> {
    if !oidc(p) {
        return Ok(true);
    }
    if owns_principal(s(row, "sender_principal_id"), p) {
        return Ok(true);
    }
    let target = subject_target(s(row, "subject")).unwrap_or("");
    let Some(reg) = kv_row(c, target)? else {
        return Ok(false);
    };
    Ok(owns_principal(s(&reg, "principal_id"), p))
}
pub(super) fn can_consume(c: &Connection, target: &str, p: Option<&Value>) -> Result<bool, String> {
    if !oidc(p) {
        return Ok(true);
    }
    Ok(kv_row(c, target)?.is_some_and(|r| owns_principal(s(&r, "principal_id"), p)))
}
pub(super) fn event_allowed(
    c: &Connection,
    event: &Value,
    p: Option<&Value>,
) -> Result<bool, String> {
    if !oidc(p) {
        return Ok(true);
    }
    match s(event, "type") {
        "kv" => Ok(visible(event, p)),
        "receipt" => {
            match one(
                c,
                "SELECT subject,sender_principal_id FROM hub_signals WHERE seq=?",
                &[event["seq"].clone()],
            )? {
                Some(row) => signal_readable(c, &row, p),
                None => Ok(false),
            }
        }
        "nc" | "node_ack" => can_consume(
            c,
            subject_target(s(event, "subject")).unwrap_or(s(event, "node_id")),
            p,
        ),
        "msg" | "signal" => can_consume(c, subject_target(s(event, "subject")).unwrap_or(""), p),
        _ => Ok(false),
    }
}
pub(super) const IDEMPOTENCY_CONFLICT: &str =
    "IDEMPOTENCY_CONFLICT: Key previously used for another publication";

const SENDER_MISMATCH: &str = "PERMISSIONS_VIOLATION: sender identity mismatch";
const REPLY_GRANT_TTL_MS: i64 = 7 * 86_400_000;
const REPLY_GRANT_CAP: i64 = 4096;
pub(super) const PRIVATE_TARGET: &str = "FORBIDDEN_TARGET_SCOPE: target is private";

pub(super) fn canonical_reply_node_id(route: &str) -> Result<String, String> {
    let key = route
        .split_once(':')
        .filter(|(prefix, _)| {
            prefix.split_once('/').is_some_and(|(owner, harness)| {
                !owner.is_empty() && crate::core::primitives::validate_harness_id(harness)
            })
        })
        .map_or(route, |(_, key)| key);
    crate::core::identity::canonical_node_id(key)
}

fn verified_sender(
    c: &Connection,
    from: &Value,
    caller: &Value,
) -> Result<Option<(String, Value)>, String> {
    use crate::core::identity::{listener_id_candidates, public_listener_id};
    let denied = SENDER_MISMATCH;
    if !principal_matches(s(from, "principal_id"), caller)
        || from
            .get("user")
            .is_some_and(|user| user != &caller["owner_user"])
    {
        return Err(denied.into());
    }
    if from["listener_id"].is_null() {
        return Ok(None);
    }
    let supplied = from["listener_id"].as_str().ok_or(denied)?;
    let id = canonical_reply_node_id(supplied).map_err(|_| denied)?;
    let Some(row) = kv_row(c, &id)? else {
        return Ok(None);
    };
    let reg = parse(&row, "value");
    let owner = s(caller, "owner_user");
    let harness = required(&reg, "harness")?;
    if supplied != id
        && supplied != public_listener_id(owner, &id)
        && supplied != format!("{owner}/{harness}:{id}")
    {
        return Err(denied.into());
    }
    if !principal_matches(s(&row, "principal_id"), caller)
        || !principal_matches(s(&reg, "principal_id"), caller)
        || reg["listener_id"] != id
        || ["harness", "session_id"]
            .iter()
            .any(|field| from.get(*field).is_some_and(|value| value != &reg[*field]))
        || from
            .get("public_id")
            .is_some_and(|value| value != &public_listener_id(s(caller, "owner_user"), &id))
        || !listener_id_candidates(
            caller,
            required(&reg, "harness")?,
            required(&reg, "session_id")?,
        )
        .contains(&id)
    {
        return Err(denied.into());
    }
    Ok(Some((id, reg)))
}

fn canonical_principal(id: &str) -> std::borrow::Cow<'_, str> {
    crate::core::identity::normalize_legacy_principal(id).map_or_else(|| id.into(), Into::into)
}

/// Scope admission only. Do not inspect pause or lease here. Test ambiguity
/// before the generation fence, so a stale sibling cannot disambiguate a reply.
fn admit_scoped_reply(
    c: &Connection,
    row: &Value,
    reg: &Value,
    reply: &Value,
    caller: Option<&Value>,
    now: i64,
) -> Result<i64, String> {
    let caller = caller.filter(|_| oidc(caller)).ok_or(PRIVATE_TARGET)?;
    let parent = reply["in_reply_to"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(PRIVATE_TARGET)?;
    let seq = &reply["parent_seq"];
    if reply.get("parent_seq").is_some_and(|seq| !valid_seq(seq)) {
        return Err(PRIVATE_TARGET.into());
    }
    let grants = c.query(
        "SELECT parent_seq,sender_generation FROM hub_reply_grants
         WHERE signal_id=?1 AND sender_node_id=?2 AND sender_principal_id=?3
           AND recipient_principal_id=?4 AND expires_at_ms>=?5 AND (?6 IS NULL OR parent_seq=?6) LIMIT 2",
        &[json!(parent),row["key"].clone(),json!(canonical_principal(s(row,"principal_id"))),
          json!(canonical_principal(s(caller,"principal_id"))),json!(now),seq.clone()],
    )?;
    match grants.as_slice() {
        [grant]
            if grant["sender_generation"].is_null()
                || grant["sender_generation"] == reg["binding_generation"] =>
        {
            Ok(n(grant, "parent_seq"))
        }
        _ => Err(PRIVATE_TARGET.into()),
    }
}

/// A public exact reply must reverse the endpoints of a retained publication.
/// Unlike a private reply grant, this does not authorize access to a hidden node.
fn admit_public_exact_reply(
    c: &Connection,
    data: &Value,
    sender: &str,
    target: &str,
    registration: &Value,
    now: i64,
) -> Result<(), String> {
    let invalid = "INVALID_INPUT: parent_seq does not identify a reply parent for these nodes";
    let sender = canonical_reply_node_id(sender).map_err(|_| invalid)?;
    let cutoff = signal_cutoff(&stream_config(c, SIGNALS)?, now);
    let parent = one(
        c,
        "SELECT sender_principal_id, CAST(data AS TEXT) AS data FROM hub_signals
         WHERE seq=?1 AND signal_id=?2 AND subject=?3 AND created_ms>=?4",
        &[
            data["parent_seq"].clone(),
            data["in_reply_to"].clone(),
            json!(format!("cito.signal.{sender}")),
            json!(cutoff),
        ],
    )?
    .ok_or(invalid)?;
    let original = parse(&parent, "data");
    if canonical_reply_node_id(s(&original["from"], "listener_id")).as_deref() != Ok(target)
        || (oidc(Some(registration))
            && !principal_ids_equal(
                s(&parent, "sender_principal_id"),
                s(registration, "principal_id"),
            ))
    {
        return Err(invalid.into());
    }
    if let Some(reg) = kv_row(c, &sender)?.map(|row| parse(&row, "value")) {
        if !original["target_generation"].is_null()
            && !mcp_node::matches_generation(&original, &reg)
        {
            return Err(invalid.into());
        }
    }
    Ok(())
}

fn issue_reply_grant(
    c: &Connection,
    publication: &Value,
    seq: &Value,
    sender: &(String, Value),
    target: &Value,
    now: i64,
) -> Result<(), String> {
    let (id, reg) = sender;
    let pid = canonical_principal(s(reg, "principal_id"));
    let recipient = canonical_principal(s(target, "principal_id"));
    let generation = if reg["harness"] == "human" {
        Value::Null
    } else {
        reg["binding_generation"].clone()
    };
    c.execute("INSERT INTO hub_reply_grants(signal_id,parent_seq,sender_node_id,sender_principal_id,sender_generation,recipient_principal_id,created_ms,expires_at_ms) VALUES(?,?,?,?,?,?,?,?)",
        &[publication["signal_id"].clone(), seq.clone(),json!(id),json!(pid),generation,json!(recipient),json!(now),json!(now + REPLY_GRANT_TTL_MS)])?;
    c.execute(
        "DELETE FROM hub_reply_grants WHERE rowid IN (
        SELECT rowid FROM hub_reply_grants WHERE sender_principal_id=? AND expires_at_ms>=?
        ORDER BY created_ms DESC,parent_seq DESC LIMIT -1 OFFSET ?)",
        &[json!(pid), json!(now), json!(REPLY_GRANT_CAP)],
    )?;
    Ok(())
}

pub(super) fn require_live_target(
    reg: &mut Value,
    now: i64,
    scoped_reply: bool,
) -> Result<(), String> {
    if reg["human_paused"] == true {
        return Err("LISTENER_NOT_FOUND: Human inbox is paused".into());
    }
    match authoritative_lease(reg, now as u64) {
        "ACTIVE" | "DISCONNECTED_RETAINED" => Ok(()),
        "EXPIRED" if scoped_reply => Err("LISTENER_EXPIRED: target lease expired".into()),
        _ => Err("LISTENER_NOT_FOUND: target is inactive".into()),
    }
}

pub(super) fn copy_grant_receipt(
    c: &Connection,
    receipt: &mut Value,
    now: i64,
) -> Result<(), String> {
    if let Some(grant) = one(c,"SELECT expires_at_ms FROM hub_reply_grants WHERE parent_seq=?1 AND signal_id=(SELECT signal_id FROM hub_signals WHERE seq=?1) AND expires_at_ms>=?2", &[receipt["seq"].clone(),json!(now)])? {
        receipt["reply_grant_expires_at_ms"] = grant["expires_at_ms"].clone();
    }
    Ok(())
}

// Compare the submitted bytes, not parsed JSON or the Hub's delivery projection.
fn same_intent(row: &Value, bytes: &[u8]) -> Result<bool, String> {
    Ok(stored_bytes(row, "data")? == bytes)
}

pub(super) fn copy_delivery_hint(receipt: &mut Value, source: &Value) {
    if let Some(hint) = source["delivery_hint"].as_str() {
        receipt["delivery_hint"] = json!(hint);
    }
}

fn attachment_delivery_hint(reg: &Value, now: u64) -> &'static str {
    use crate::core::lease::{attachment_availability, is_hub_mcp_channel, legacy_registration};

    let mut live_stream = false;
    if let Some(channels) = reg["channels"].as_object() {
        for (id, channel) in channels {
            if attachment_availability(channel, now) != "ACTIVE" {
                continue;
            }
            match channel["host_id"].as_str() {
                Some("hub") if reg["harness"] == "human" && !is_hub_mcp_channel(id) => {
                    return "push_queued";
                }
                Some(host) if host != "hub" && !host.is_empty() => live_stream = true,
                _ => (),
            }
        }
    } else if legacy_registration(reg)
        && reg["host_id"]
            .as_str()
            .is_some_and(|host| host != "hub" && !host.is_empty())
    {
        live_stream = attachment_availability(reg, now) == "ACTIVE";
    }
    if live_stream {
        "live_stream"
    } else {
        "inbox_only"
    }
}

pub(super) fn publish_payload(
    c: &Connection,
    subject: &str,
    data: &Value,
    raw: Option<&[u8]>,
    msg_id: Option<&str>,
    context: Caller<'_>,
    events: &mut Vec<Value>,
) -> Result<Value, String> {
    Ok(publish(
        c,
        Publication {
            subject,
            data,
            mode: PublishMode::Legacy(raw),
            msg_id,
        },
        context,
        now_ms(),
        events,
    )?
    .receipt)
}

#[derive(Clone, Copy)]
pub(super) enum PublishMode<'a> {
    Legacy(Option<&'a [u8]>),
    ScopedReply(Option<&'a [u8]>),
}

pub(super) struct Publication<'a> {
    pub(super) subject: &'a str,
    pub(super) data: &'a Value,
    pub(super) mode: PublishMode<'a>,
    pub(super) msg_id: Option<&'a str>,
}

pub(super) struct Published {
    pub(super) receipt: Value,
    pub(super) granted_parent_seq: Option<i64>,
}

pub(super) fn publish(
    c: &Connection,
    publication: Publication<'_>,
    context: Caller<'_>,
    now: i64,
    events: &mut Vec<Value>,
) -> Result<Published, String> {
    let Publication {
        subject,
        data,
        mode,
        msg_id,
    } = publication;
    let caller = context.principal;
    let (scoped_reply, raw) = match mode {
        PublishMode::Legacy(raw) => (false, raw),
        PublishMode::ScopedReply(raw) => (true, raw),
    };
    if scoped_reply && data["in_reply_to"].as_str().is_none_or(str::is_empty) {
        return Err("INVALID_INPUT: scoped_reply requires in_reply_to".into());
    }
    check_subject(subject, false)?;
    let target = subject
        .strip_prefix("cito.signal.")
        .ok_or("INVALID_INPUT: expected signal subject")?;
    if crate::core::identity::same_node_id(s(&data["from"], "listener_id"), target) {
        return Err("SELF_SEND_FORBIDDEN: Cannot send to your own node".into());
    }
    let verified =
        if let Some(sender) = caller.filter(|_| oidc(caller) && data.get("from").is_some()) {
            match verified_sender(c, &data["from"], sender) {
                Ok(None) if raw.is_some() && !data["from"]["listener_id"].is_null() => {
                    return Err(SENDER_MISMATCH.into())
                }
                Err(err) if raw.is_none() && err == SENDER_MISMATCH => None,
                result => result?,
            }
        } else {
            None
        };
    if verified.as_ref().is_some_and(|(id, _)| id == target) {
        return Err("SELF_SEND_FORBIDDEN: Cannot send to your own node".into());
    }
    let bytes = raw
        .map(std::borrow::Cow::Borrowed)
        .unwrap_or_else(|| std::borrow::Cow::Owned(data.to_string().into_bytes()));
    if bytes.len().div_ceil(3) * 4 + subject.len() * 2 + 4096 > MAX_RPC_BYTES {
        return Err("INVALID_INPUT: Signal exceeds response frame budget".into());
    }
    for key in ["signal_id", "in_reply_to"] {
        if let Some(value) = data
            .get(key)
            .filter(|v| key != "in_reply_to" || !v.is_null())
        {
            if !value.as_str().is_some_and(|id| {
                crate::core::identity::valid_raw_id(id)
                    && !id
                        .chars()
                        .any(crate::core::identity::is_single_line_control)
            }) {
                return Err(format!(
                    "INVALID_INPUT: {key} must be a string of 1..128 bytes without control or directional formatting characters"
                ));
            }
        }
    }
    // Ordinary wire publications have no exact-parent authority. Reject the
    // selector before either replay lookup, including for pre-upgrade rows.
    // The Human reply writer supplies its own source selection and ACK logic.
    if raw.is_some() && !scoped_reply && !data["parent_seq"].is_null() {
        return Err("INVALID_INPUT: parent_seq requires an exact reply operation".into());
    }
    let signal_id = data["signal_id"].as_str();
    let sender = caller
        .map(|p| s(p, "principal_id"))
        .or_else(|| data["from"]["principal_id"].as_str());
    if let Some(mid) = msg_id {
        let config = stream_config(c, SIGNALS)?;
        c.execute(
            "UPDATE hub_signals SET msg_id=NULL WHERE msg_id=? AND created_ms<?",
            &[json!(mid), json!(duplicate_cutoff(&config, now))],
        )?;
        if let Some(row) = one(c,"SELECT seq,subject,signal_id,sender_principal_id,delivery_hint, scoped_reply_intent IS NOT NULL AS scoped, hex(COALESCE(scoped_reply_intent,data)) AS data_hex FROM hub_signals WHERE msg_id=?", &[json!(mid)])? {
            if row["subject"] != subject || row["sender_principal_id"] != json!(sender) && !owns_principal(s(&row,"sender_principal_id"),caller) {
                return Err(IDEMPOTENCY_CONFLICT.into());
            }
            if (n(&row,"scoped") != 0) != scoped_reply || !same_intent(&row,&bytes)? {
                if signal_id.is_some() && row["signal_id"] == data["signal_id"] {
                    return Err("INVALID_INPUT: signal_id already belongs to a different publication".into());
                }
                return Err(IDEMPOTENCY_CONFLICT.into());
            }
            let mut receipt = json!({"stream":SIGNALS,"seq":row["seq"],"signal_id":row["signal_id"],"duplicate":true});
            copy_delivery_hint(&mut receipt, &row);
            copy_grant_receipt(c, &mut receipt, now)?;
            return Ok(Published {receipt, granted_parent_seq: None});
        }
    }
    // BEGIN IMMEDIATE serializes admission across all writers, including upgraded databases.
    if let Some(id) = signal_id {
        if let Some(row) = one(c,"SELECT seq,subject,sender_principal_id,delivery_hint, scoped_reply_intent IS NOT NULL AS scoped, hex(COALESCE(scoped_reply_intent,data)) AS data_hex FROM hub_signals WHERE signal_id=? ORDER BY seq LIMIT 1", &[json!(id)])? {
            if row["subject"] != subject || (n(&row,"scoped") != 0) != scoped_reply || !same_intent(&row,&bytes)? || oidc(caller) && !owns_principal(s(&row,"sender_principal_id"),caller) {
                return Err("INVALID_INPUT: signal_id already belongs to a different publication".into());
            }
            let mut receipt = json!({"stream":SIGNALS,"seq":row["seq"],"duplicate":true});
            if msg_id.is_some() {receipt["signal_id"] = json!(id);}
            copy_delivery_hint(&mut receipt, &row);
            copy_grant_receipt(c, &mut receipt, now)?;
            return Ok(Published {receipt, granted_parent_seq: None});
        }
    }
    let target_row = kv_row(c, target)?;
    if scoped_reply && target_row.is_none() {
        return Err(PRIVATE_TARGET.into());
    }
    let mut registration = target_row.as_ref().map(|row| parse(row, "value"));
    let mut granted_parent_seq = None;
    if let Some((row, reg)) = target_row.as_ref().zip(registration.as_ref()) {
        if row["scope"] == "self"
            && (oidc(caller)
                || scoped_reply
                || raw.is_some() && data.get("target_generation").is_some())
            && !caller.map_or_else(
                || principal_ids_equal(s(row, "principal_id"), s(&data["from"], "principal_id")),
                |p| principal_matches(s(row, "principal_id"), p),
            )
        {
            if !scoped_reply {
                return Err(PRIVATE_TARGET.into());
            }
            granted_parent_seq = Some(admit_scoped_reply(c, row, reg, data, caller, now)?);
        }
    }
    // Scoped and Human replies cannot publish an unusable exact reference.
    if let Some(seq) = data
        .get("parent_seq")
        .filter(|seq| scoped_reply || !seq.is_null())
    {
        if !data["in_reply_to"].is_string() || !valid_seq(seq) {
            return Err("INVALID_INPUT: parent_seq requires an exact reply parent".into());
        }
        if scoped_reply && raw.is_some() && granted_parent_seq.is_none() {
            admit_public_exact_reply(
                c,
                data,
                s(&data["from"], "listener_id"),
                target,
                registration.as_ref().ok_or(PRIVATE_TARGET)?,
                now,
            )?;
        }
    }
    let mcp_target = registration
        .as_ref()
        .is_some_and(|reg| reg["harness"] == "mcp");
    let versioned = raw.is_some() && data.get("target_generation").is_some();
    if mcp_target || versioned || scoped_reply {
        require_live_target(
            registration
                .as_mut()
                .ok_or("LISTENER_NOT_FOUND: target registration disappeared")?,
            now,
            scoped_reply,
        )?;
    } else if registration
        .as_ref()
        .is_some_and(|reg| reg["human_paused"] == true)
    {
        return Err("LISTENER_NOT_FOUND: Human inbox is paused".into());
    }
    let mut delivered = std::borrow::Cow::Borrowed(data);
    if let Some(reg) = registration.as_ref() {
        if scoped_reply {
            if raw.is_some() && !valid_seq(&reg["binding_generation"]) {
                return Err(
                    "STALE_GENERATION: target registration has no binding generation".into(),
                );
            }
            if !data["target_generation"].is_null() && !mcp_node::matches_generation(data, reg) {
                return Err("STALE_GENERATION: target registration was replaced".into());
            }
            delivered.to_mut()["target_generation"] = reg["binding_generation"].clone();
            if let Some(seq) = granted_parent_seq {
                delivered.to_mut()["parent_seq"] = json!(seq);
            }
        } else if versioned && !mcp_target && !mcp_node::matches_generation(data, reg) {
            return Err("STALE_GENERATION: target registration was replaced".into());
        }
        if mcp_target {
            mcp_node::admit_signal(reg, &delivered, sender)?;
        }
    }
    let (wire_bytes, intent) = if scoped_reply {
        let wire = delivered.to_string().into_bytes();
        if wire.len().div_ceil(3) * 4 + subject.len() * 2 + 4096 > MAX_RPC_BYTES {
            return Err("INVALID_INPUT: Signal exceeds response frame budget".into());
        }
        (std::borrow::Cow::Owned(wire), blob_literal(&bytes))
    } else {
        (bytes, "NULL".into())
    };
    let scoped_reply_recipient = granted_parent_seq
        .and(target_row.as_ref())
        .map(|row| canonical_principal(s(row, "principal_id")));
    let mut hint = registration.as_ref().map_or("inbox_only", |reg| {
        attachment_delivery_hint(reg, now as u64)
    });
    c.execute(
        &format!(
            "INSERT INTO hub_signals(subject,msg_id,signal_id,created_ms,sender_principal_id,remote_ingress,delivery_hint,scoped_reply_recipient,data,scoped_reply_intent) VALUES(?,?,?,?,?,?,?,?,{},{intent})",
            blob_literal(&wire_bytes)
        ),
        &[json!(subject), json!(msg_id), json!(signal_id), json!(now), json!(sender),json!(context.remote_ingress),json!(hint),json!(scoped_reply_recipient)],
    )?;
    let seq =
        one(c, "SELECT last_insert_rowid() AS seq", &[])?.unwrap_or(Value::Null)["seq"].clone();
    let grant_issued = if let Some((verified, target)) = verified
        .as_ref()
        .zip(target_row.as_ref())
        .filter(|((_, reg), target)| {
            signal_id.is_some()
                && oidc(Some(target))
                && !principal_ids_equal(s(reg, "principal_id"), s(target, "principal_id"))
        }) {
        issue_reply_grant(c, data, &seq, verified, target, now)?;
        true
    } else {
        false
    };
    if let Some(id) = signal_id.filter(|_| mcp_target) {
        let queued = c.execute("INSERT INTO hub_event_deliveries(subscription_id,signal_id,event_id,status,next_retry_ms,created_at_ms,updated_at_ms) SELECT subscription_id,?,'msg_'||lower(hex(randomblob(16))),'pending',?,?,? FROM hub_event_subscriptions WHERE node_id=? AND binding_generation=? AND status='active' AND expires_at_ms>?", &[json!(id),json!(now),json!(now),json!(now),json!(target),delivered["target_generation"].clone(),json!(now)])?;
        if queued > 0 {
            // The queue insert and this receipt update commit together.
            hint = "push_queued";
            c.execute(
                "UPDATE hub_signals SET delivery_hint=? WHERE seq=?",
                &[json!(hint), seq.clone()],
            )?;
        }
    }
    audit(c, principal_id(caller), "send", target, &json!({"seq":seq}))?;
    events.push(json!({"type":"signal","seq":seq,"subject":subject,"created_ms":now,"data_b64":B64.encode(&wire_bytes),"acked_at_ms":null,"remote_ingress":context.remote_ingress}));
    let mut receipt = json!({"stream":SIGNALS,"seq":seq,"duplicate":false,"delivery_hint":hint});
    if msg_id.is_some() {
        receipt["signal_id"] = json!(signal_id);
    }
    if grant_issued {
        receipt["reply_grant_expires_at_ms"] = json!(now + REPLY_GRANT_TTL_MS);
    }
    Ok(Published {
        receipt,
        granted_parent_seq,
    })
}
pub(super) fn consumer_owner(row: &Value, p: Option<&Value>) -> Result<(), String> {
    if row["stream"] != SIGNALS {
        return Err("INVALID_INPUT: Unsupported consumer stream".into());
    }
    if oidc(p) && !owns_principal(s(row, "principal_id"), p) {
        Err("FORBIDDEN: consumer belongs to another principal".into())
    } else {
        Ok(())
    }
}
pub(super) fn consumer(c: &Connection, name: &str, p: Option<&Value>) -> Result<Value, String> {
    let row = one(
        c,
        "SELECT * FROM hub_consumers WHERE name=?",
        &[json!(name)],
    )?
    .ok_or("NOT_FOUND: consumer not found")?;
    consumer_owner(&row, p)?;
    Ok(row)
}
pub(super) fn backlog_from(
    c: &Connection,
    row: &Value,
    p: Option<&Value>,
    min_seq: i64,
    budget: usize,
    limit: usize,
) -> Result<Value, String> {
    let mut items = Vec::new();
    let mut page_bytes = 0;
    let filter = s(row, "filter_subject");
    let cutoff = signal_cutoff(&stream_config(c, SIGNALS)?, now_ms());
    let wildcard = filter.is_empty() || filter.contains('*') || filter.contains('>');
    c.query_while(&format!("{SIGNAL_SELECT} WHERE created_ms>=? AND seq>=? AND (? OR subject=?) AND seq NOT IN(SELECT seq FROM hub_consumer_acks WHERE name=?) ORDER BY seq"),&[json!(cutoff),json!(min_seq),json!(wildcard),json!(filter),row["name"].clone()],|item| {
        if matches(s(&item, "subject"), s(row, "filter_subject"))
            && can_consume(c, subject_target(s(&item, "subject")).unwrap_or(""), p)?
        {
            let wire = signal_wire(&item)?;
            let size = wire.to_string().len() + 1;
            // Apply the caller's sequence floor before byte pagination so unread pages
            // cannot hide later items from sequential consumers.
            if page_bytes + size > budget || (!items.is_empty() && page_bytes + size > 4 * 1024 * 1024) { return Ok(false); }
            page_bytes += size;
            items.push(wire);
        }
        // Wildcard and principal checks must run before counting toward the limit.
        Ok(items.len() < limit)
    })?;
    Ok(
        json!({"filterSubject":row["filter_subject"],"startSeq":row["start_seq"],"backlog":items,"server_now_ms":now_ms()}),
    )
}
pub(super) fn ids(p: &Value) -> Result<Vec<String>, String> {
    let array = p["signal_ids"]
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or("INVALID_INPUT: signal_ids must contain at least one ID")?;
    if array.len() > 1024 {
        return Err("INVALID_INPUT: signal_ids exceeds 1024 IDs".into());
    }
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for id in array {
        let id = id
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("INVALID_INPUT: signal ID must be a string")?;
        if seen.insert(id) {
            out.push(id.to_owned())
        }
    }
    Ok(out)
}
// Exact writers can omit signal_ids entirely, so an older Hub rejects rather
// than silently performing a bare-ID read. A legacy request by itself cannot
// distinguish a stale ID from a fresh publication reusing that ID.
fn exact_signals(p: &Value) -> Result<Option<Vec<Value>>, String> {
    let rows = if let Some(rows) = p.get("signals") {
        if p.get("seq").is_some() {
            return Err("INVALID_INPUT: Conflicting ACK selectors".into());
        }
        rows.as_array()
            .filter(|rows| (1..=1024).contains(&rows.len()))
            .ok_or("INVALID_INPUT: signals must contain 1..1024 entries")?
            .clone()
    } else if let Some(seq) = p.get("seq") {
        let ids = ids(p)?;
        if ids.len() != 1 {
            return Err("INVALID_INPUT: seq requires exactly one signal ID".into());
        }
        vec![json!({"signal_id":ids[0],"seq":seq})]
    } else {
        return Ok(None);
    };
    if !rows.iter().all(|row| {
        valid_seq(&row["seq"])
            && row["signal_id"]
                .as_str()
                .is_some_and(crate::core::identity::valid_raw_id)
    }) {
        return Err("INVALID_INPUT: Expected signal ID and positive seq".into());
    }
    Ok(Some(rows))
}

pub(super) fn claim(c: &Connection, p: &Value, caller: Option<&Value>) -> Result<Value, String> {
    let node = required(p, "node_id")?;
    let channel = required(p, "channel_id")?;
    own(c, node, caller)?;
    let exact = exact_signals(p)?;
    let targets = match &exact {
        Some(rows) => rows.clone(),
        None => ids(p)?
            .into_iter()
            .map(|id| json!({"signal_id":id}))
            .collect(),
    };
    let now = now_ms();
    let mut registration = kv_row(c, node)?.map(|row| parse(&row, "value"));
    let incarnation = registration.as_ref().and_then(|reg| {
        let attachment = reg["channels"].get(channel)?;
        let owner = attachment["owner_token"]
            .as_str()
            .filter(|token| !token.is_empty())?;
        let generation = attachment
            .get("binding_generation")
            .unwrap_or(&reg["binding_generation"]);
        generation.as_u64().filter(|g| *g > 0)?;
        Some((attachment, owner, generation))
    });
    // Older clients omit the expected incarnation. Still bind their stored lease
    // to the attachment present at admission so its successor cannot reuse it.
    let key = if let Some((attachment, owner, generation)) = incarnation {
        if crate::core::lease::attachment_availability(attachment, now as u64) != "ACTIVE"
            || p.get("owner_token").is_some_and(|token| token != owner)
            || p.get("binding_generation")
                .is_some_and(|expected| expected != generation)
        {
            return Err("STALE_GENERATION: Wake attachment is inactive or was replaced".into());
        }
        format!(
            "incarnation:{}",
            hash(&json!([channel, owner, generation]).to_string())
        )
    } else {
        if p.get("owner_token").is_some()
            || p.get("binding_generation").is_some()
            || !registration.as_mut().is_some_and(|reg| {
                crate::core::lease::legacy_registration(reg)
                    && authoritative_lease(reg, now as u64) == "ACTIVE"
            })
        {
            return Err("STALE_GENERATION: Wake attachment not found".into());
        }
        channel.to_owned()
    };
    let mut rows = Vec::new();
    let mut acked = Vec::new();
    let mut missing = Vec::new();
    let mut conflict = false;
    let cutoff = signal_cutoff(&stream_config(c, SIGNALS)?, now);
    let subject = json!(format!("cito.signal.{node}"));
    for target in &targets {
        // An expired row is logically missing even if maintenance hasn't pruned it yet.
        let row=one(c,"SELECT seq,signal_id,claimed_by_channel,claim_until_ms,acked_at_ms FROM hub_signals WHERE subject=?1 AND signal_id=?2 AND created_ms>=?3 AND (?4 IS NULL OR seq=?4)",&[subject.clone(),target["signal_id"].clone(),json!(cutoff),target["seq"].clone()])?;
        match row {
            Some(row) if row["acked_at_ms"].is_null() => {
                if !row["claimed_by_channel"].is_null()
                    && s(&row, "claimed_by_channel") != key
                    && n(&row, "claim_until_ms") > now
                {
                    conflict = true;
                }
                rows.push(row)
            }
            Some(row) => acked.push(json!({"signal_id":row["signal_id"],"seq":row["seq"],"acked_at_ms":row["acked_at_ms"]})),
            // Legacy clients use acked_ids as the ordered set of IDs no longer
            // dispatchable, including missing ones. It is not a receipt.
            None if exact.is_none() => acked.push(target.clone()),
            None => missing.push(target),
        }
    }
    if !missing.is_empty() || !acked.is_empty() {
        let acked_ids: Vec<_> = acked.iter().map(|row| &row["signal_id"]).collect();
        if exact.is_none() {
            return Ok(
                json!({"claimed":false,"reason":"already_acked","claimed_ids":[],"acked_ids":acked_ids}),
            );
        }
        return Ok(
            json!({"claimed":false,"reason":if acked.is_empty() {"missing"} else {"already_acked"},"claimed_ids":[],"acked_ids":acked_ids,"acknowledgments":acked,"missing":missing}),
        );
    }
    if conflict {
        return Ok(
            json!({"claimed":false,"reason":"already_claimed","claimed_ids":[],"acked_ids":[]}),
        );
    }
    let lease = p["lease_ms"]
        .as_i64()
        .unwrap_or(30_000)
        .clamp(1000, 300_000);
    for row in rows {
        c.execute(
            "UPDATE hub_signals SET claimed_by_channel=?,claim_until_ms=? WHERE seq=?",
            &[json!(key), json!(now + lease), row["seq"].clone()],
        )?;
    }
    Ok(
        json!({"claimed":true,"reason":null,"claimed_ids":targets.iter().map(|row| &row["signal_id"]).collect::<Vec<_>>(),"acked_ids":[]}),
    )
}
pub(super) fn ack(
    c: &Connection,
    p: &Value,
    caller: Option<&Value>,
    events: &mut Vec<Value>,
) -> Result<Value, String> {
    ack_at(c, p, caller, principal_id(caller), now_ms(), events)
}

pub(super) fn ack_at(
    c: &Connection,
    p: &Value,
    caller: Option<&Value>,
    audit_pid: &str,
    now: i64,
    events: &mut Vec<Value>,
) -> Result<Value, String> {
    let cutoff = signal_cutoff(&stream_config(c, SIGNALS)?, now);
    ack_with_audit(c, p, caller, audit_pid, (now, cutoff), events)
}

pub(super) fn ack_with_audit(
    c: &Connection,
    p: &Value,
    caller: Option<&Value>,
    audit_pid: &str,
    (now, cutoff): (i64, i64),
    events: &mut Vec<Value>,
) -> Result<Value, String> {
    let node = required(p, "node_id")?;
    own(c, node, caller)?;
    let exact = exact_signals(p)?;
    let (selector, targets) = match &exact {
        Some(rows) => ("(seq,signal_id) IN (SELECT json_extract(value,'$.seq'),json_extract(value,'$.signal_id') FROM json_each(?3))", json!(rows)),
        None => ("signal_id IN (SELECT value FROM json_each(?3))", json!(ids(p)?)),
    };
    let subject = json!(format!("cito.signal.{node}"));
    let targets = json!(targets.to_string());
    let cutoff = json!(cutoff);
    let rows = c.query(&format!("UPDATE hub_signals SET acked_at_ms=COALESCE(acked_at_ms,?1),claimed_by_channel=NULL,claim_until_ms=NULL WHERE subject=?2 AND {selector} AND created_ms>=?4 RETURNING seq,signal_id,acked_at_ms"),
        &[json!(now),subject.clone(),targets.clone(),cutoff.clone()])?;
    let mut groups = std::collections::BTreeMap::<i64, Vec<&Value>>::new();
    for row in &rows {
        groups
            .entry(n(row, "acked_at_ms"))
            .or_default()
            .push(&row["signal_id"]);
    }
    if !rows.is_empty() {
        audit(
            c,
            audit_pid,
            "ack",
            node,
            &json!({"acked_count":rows.len()}),
        )?;
    }
    for (at, ids) in &groups {
        let data = json!({"type":"node_ack","node_id":node,"signal_ids":ids,"acked_at_ms":at,"channel_id":p["channel_id"]});
        events.push(
            json!({"type":"nc","subject":format!("cito.ack.{node}"),"data_b64":encoded(&data)}),
        );
    }
    let mut result = json!({"acked_count":rows.len(),"acked_at_ms":groups.keys().next_back(),"signal_ids":rows.iter().map(|row|&row["signal_id"]).collect::<Vec<_>>(),"node_id":node,"seqs":rows.iter().map(|row|&row["seq"]).collect::<Vec<_>>()});
    if exact.is_some() {
        let mut receipts = rows;
        for mut row in c.query(&format!("SELECT seq,signal_id,acked_at_ms FROM hub_ack_tombstones t WHERE acked_at_ms>=?1 AND subject=?2 AND {selector}
            AND NOT EXISTS (SELECT 1 FROM hub_signals s WHERE s.seq=t.seq AND s.created_ms>=?4)"),
            &[json!(now-ACK_RETENTION_MS), subject, targets, cutoff])? {
            row["tombstoned"] = json!(true);
            receipts.push(row);
        }
        result["acknowledgments"] = json!(receipts);
    }
    Ok(result)
}

pub(super) fn max_seq(c: &Connection) -> Result<i64, String> {
    Ok(one(
        c,
        "SELECT COALESCE(MAX(seq),0) AS seq FROM hub_signals",
        &[],
    )?
    .map(|r| n(&r, "seq"))
    .unwrap_or(0))
}
