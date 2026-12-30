//! Registration storage, directory reconciliation and Human attachment ownership.
use super::*;

pub(super) fn kv_wire(row: &Value) -> Result<Value, String> {
    Ok(kv_entry(
        s(row, "key"),
        n(row, "revision"),
        n(row, "created_ms"),
        &stored_bytes(row, "value")?,
    ))
}
// Legacy registrations need not have an exact listener ID or an attachment map.
pub(super) fn is_registration(value: &Value) -> bool {
    [
        "harness",
        "listener_id",
        "channels",
        "state",
        "remote_ingress",
    ]
    .iter()
    .any(|key| value.get(key).is_some())
}

// Project only at the read boundary. Use the envelope's owner, not the body.
fn redact_registration(reg: &mut Value, owner: &str, caller: Option<&Value>) -> bool {
    fn strip(value: &mut Value) -> bool {
        let mut removed = false;
        match value {
            Value::Object(fields) => {
                removed = fields.remove("owner_token").is_some();
                for child in fields.values_mut() {
                    removed |= strip(child);
                }
            }
            Value::Array(items) => {
                for item in items {
                    removed |= strip(item);
                }
            }
            _ => {}
        }
        removed
    }

    !owns_principal(owner, caller) && is_registration(reg) && strip(reg)
}

pub(super) fn project_kv_read(
    wire: &mut Value,
    owner: &str,
    caller: Option<&Value>,
) -> Result<(), String> {
    let payload = s(wire, "value_b64");
    if !payload.is_empty() && !owns_principal(owner, caller) {
        let raw = B64.decode(payload).map_err(|e| e.to_string())?;
        let mut reg = payload_metadata(&raw);
        if redact_registration(&mut reg, owner, caller) {
            wire["value_b64"] = json!(encoded(&reg));
        }
    }
    Ok(())
}

pub(super) fn projected_kv_wire(
    row: &Value,
    reg: &mut Value,
    caller: Option<&Value>,
    overlaid: bool,
) -> Result<Value, String> {
    if redact_registration(reg, s(row, "principal_id"), caller) || overlaid {
        Ok(kv_entry(
            s(row, "key"),
            n(row, "revision"),
            n(row, "created_ms"),
            reg.to_string().as_bytes(),
        ))
    } else {
        kv_wire(row)
    }
}

pub(super) fn effective_device_host_name<'a>(
    custom_host_name: Option<&'a str>,
    reported_display_host_name: Option<&'a str>,
    reported_host_name: Option<&'a str>,
) -> Option<&'a str> {
    [
        custom_host_name,
        reported_display_host_name,
        reported_host_name,
    ]
    .into_iter()
    .flatten()
    .find(|name| !name.is_empty())
}

#[derive(Default)]
pub(super) struct ReportedDeviceNames<'a> {
    pub display: Option<&'a str>,
    pub host: Option<&'a str>,
}

impl<'a> ReportedDeviceNames<'a> {
    pub(super) fn read(reg: &'a Value, route: &'a Value) -> Self {
        let host_id = s(route, "host_id");
        if reg["harness"] == "human" && !host_id.is_empty() && host_id != "hub" {
            return Self::human(route);
        }
        let field = |key| {
            route[key]
                .as_str()
                .filter(|name| !name.is_empty())
                .or_else(|| {
                    (reg["host_id"] == host_id)
                        .then(|| reg[key].as_str().filter(|name| !name.is_empty()))
                        .flatten()
                })
        };
        Self {
            display: field("display_host_name"),
            host: field("host_name"),
        }
    }

    pub(super) fn human(route: &'a Value) -> Self {
        // Modern Human attachments persist the advertised label as host_name
        // and the OS report separately. Before that split, host_name was raw.
        let os = crate::core::lease::raw_machine_name(&route["os_host_name"]);
        let host = route["host_name"].as_str().filter(|name| !name.is_empty());
        Self {
            display: route["display_host_name"]
                .as_str()
                .filter(|name| !name.is_empty())
                .or_else(|| {
                    host.map(|name| {
                        if os.is_some() {
                            name
                        } else {
                            crate::core::primitives::clean_host_display(name)
                        }
                    })
                }),
            host: os.or(host),
        }
    }

    pub(super) fn effective(&self, custom: Option<&'a str>) -> Option<&'a str> {
        effective_device_host_name(custom, self.display, self.host)
    }
}

// Overlay only read-side directory records. kv_get and registration writes
// retain the original reported names. Caller-specific redaction is separate.
pub(super) fn overlay_directory_names(
    c: &Connection,
    row: &Value,
    reg: &mut Value,
    names: &mut std::collections::BTreeMap<(String, String), Option<String>>,
) -> Result<bool, String> {
    let owner = s(row, "principal_id");
    if owner.is_empty()
        || !principal_ids_equal(s(reg, "principal_id"), owner)
        || reg["listener_id"] != row["key"]
        || s(reg, "harness").is_empty()
    {
        return Ok(false);
    }
    let pid = management::canonical(owner);
    let mut name_for = |route: &Value| -> Result<Option<_>, String> {
        let host = s(route, "host_id");
        if host.is_empty() || host == "hub" {
            return Ok(None);
        }
        let key = (pid.clone(), host.to_owned());
        let custom = match names.entry(key) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let (pid, host) = entry.key();
                let value = one(c,
                    "SELECT custom_host_name FROM hub_device_control WHERE principal_id=? AND host_id=?",
                    &[json!(pid), json!(host)])?
                    .and_then(|mut row| row["custom_host_name"].take().as_str().map(str::to_owned));
                entry.insert(value)
            }
        };
        let reported = ReportedDeviceNames::read(reg, route);
        let custom = custom.as_deref().filter(|name| !name.is_empty());
        // Baseline fields already carry the report. Legacy Human routes are
        // cleaned by lease::attachments, rather than losing their raw name here.
        if custom.is_none()
            && route.get("display_host_name").is_none()
            && (reg["harness"] == "human" || reg.get("display_host_name").is_none())
        {
            return Ok(None);
        }
        Ok(reported
            .effective(custom)
            .map(|name| (json!(name), json!(reported.host), json!(reported.display))))
    };
    let summary = name_for(reg)?;
    let mut channels = Vec::new();
    if let Some(routes) = reg["channels"].as_object() {
        for (id, route) in routes {
            if let Some(names) = name_for(route)? {
                channels.push((id.clone(), names));
            }
        }
    }
    if summary.is_none() && channels.is_empty() {
        return Ok(false);
    }
    let overlay = |route: &mut Value, (name, raw, display): (Value, Value, Value)| {
        route["host_name"] = name;
        route["reported_host_name"] = raw;
        route["reported_display_host_name"] = display;
    };
    if let Some(names) = summary {
        overlay(reg, names);
    }
    for (id, names) in channels {
        let channel = &mut reg["channels"][&id];
        channel["display_name"] = names.0.clone();
        overlay(channel, names);
    }
    Ok(true)
}

fn kv_entry(key: &str, revision: i64, now: i64, raw: &[u8]) -> Value {
    json!({"key":key,"revision":revision,"created_ms":now,"value_b64":B64.encode(raw),"operation":"PUT"})
}
// Reserve the last key for next_cursor, but charge only entries to the running total.
pub(super) fn snapshot_page_bytes(used: usize, entry: &Value) -> Option<usize> {
    snapshot_page_size(used, entry.to_string().len(), &entry["key"])
}

// Bound the candidate batch before reconciliation, without materializing a
// base64 envelope that will be replaced by the final read projection.
pub(super) fn stored_snapshot_page_bytes(used: usize, row: &Value) -> Option<usize> {
    let base64_bytes = (s(row, "value_hex").len() / 2).div_ceil(3) * 4;
    let envelope = kv_entry(s(row, "key"), n(row, "revision"), n(row, "created_ms"), &[]);
    snapshot_page_size(
        used,
        envelope.to_string().len() + base64_bytes,
        &envelope["key"],
    )
}

fn snapshot_page_size(used: usize, entry_size: usize, key: &Value) -> Option<usize> {
    let total = used + entry_size + 1;
    (total + key.to_string().len() <= MAX_SNAPSHOT_BYTES).then_some(total)
}

fn check_entry_budget(entry: &Value) -> Result<(), String> {
    snapshot_page_bytes(PAGE_OVERHEAD, entry)
        .map(|_| ())
        .ok_or_else(|| "INVALID_INPUT: Registration exceeds snapshot page budget".into())
}

pub(super) fn write_kv(
    c: &Connection,
    key: &str,
    now: i64,
    raw: &[u8],
    owner: &Value,
    scope: &Value,
) -> Result<Value, String> {
    let revision = next_revision(c)?;
    let mut entry = kv_entry(key, revision, now, raw);
    check_entry_budget(&entry)?;
    c.execute(&format!("INSERT INTO hub_kv(key,revision,created_ms,value,principal_id,scope) VALUES(?,?,?,{},?,?) ON CONFLICT(key) DO UPDATE SET revision=excluded.revision,created_ms=excluded.created_ms,value=excluded.value,principal_id=excluded.principal_id,scope=excluded.scope",blob_literal(raw)),&[json!(key),json!(revision),json!(now),owner.clone(),json!(scope.as_str())])?;
    entry["type"] = json!("kv");
    entry["principal_id"] = owner.clone();
    entry["scope"] = scope.clone();
    Ok(entry)
}
pub(super) fn kv_row(c: &Connection, key: &str) -> Result<Option<Value>, String> {
    one(c, &format!("{KV_SELECT} WHERE key=?"), &[json!(key)])
}
pub(super) fn next_revision(c: &Connection) -> Result<i64, String> {
    c.execute(
        "UPDATE hub_meta SET int_val=int_val+1 WHERE key='kv_seq'",
        &[],
    )?;
    Ok(
        one(c, "SELECT int_val FROM hub_meta WHERE key='kv_seq'", &[])?
            .map(|v| n(&v, "int_val"))
            .unwrap_or(1),
    )
}
// Reconcile and publish the same registration image under the caller's transaction.
// The row key is authoritative even for legacy registrations with a different listener_id.
pub(super) fn save_registration(
    c: &Connection,
    id: &str,
    reg: &mut Value,
    now: i64,
) -> Result<Value, String> {
    management::guard_hosted_write(c, reg)?;
    management::project_managed(c, id, reg)?;
    crate::core::lease::reconcile_registration_state(reg, now.max(0) as u64);
    write_kv(
        c,
        id,
        now,
        reg.to_string().as_bytes(),
        &reg["principal_id"],
        &reg["scope"],
    )
}

// Check the next lazy reconciliation before admitting the private image. Visibility
// and the revision still change only when discovery actually reconciles this row.
pub(super) fn check_reconciled_budget(
    key: &str,
    reg: &mut Value,
    owner: &Value,
    default_scope: &str,
    now: i64,
) -> Result<(), String> {
    if normalize_agent_scope(reg, owner, default_scope, now) {
        check_entry_budget(&kv_entry(
            key,
            i64::MAX,
            i64::MAX,
            reg.to_string().as_bytes(),
        ))?;
        reg["scope"] = json!("self");
    }
    Ok(())
}

fn normalize_agent_scope(reg: &mut Value, owner: &Value, default_scope: &str, now: i64) -> bool {
    if default_scope == "workspace"
        && reg["scope"] == "self"
        && reg["scope_explicit"] != true
        && !s(reg, "harness").is_empty()
        && reg["harness"] != "human"
        && !oidc(Some(reg))
        && !oidc(Some(owner))
    {
        let stamp = reg
            .as_object_mut()
            .and_then(|fields| fields.remove("server_now_ms"));
        if crate::core::lease::evaluate_node_lease(reg, now.max(0) as u64) == "ACTIVE" {
            reg["scope"] = json!(default_scope);
            return true;
        }
        if let Some(stamp) = stamp {
            reg["server_now_ms"] = stamp;
        }
    }
    false
}

pub(super) fn validate_client_registration(
    key: &str,
    reg: &Value,
    previous: &Value,
    caller: Option<&Value>,
) -> Result<(), String> {
    use crate::core::identity::{canonical_node_id, listener_id_candidates, public_listener_id};
    if reg["host_id"] == "hub"
        || reg["channels"].as_object().is_some_and(|channels| {
            channels
                .iter()
                .any(|(id, ch)| id.starts_with("hub:") || ch["host_id"] == "hub")
        })
    {
        return Err("FORBIDDEN: Reserved Hub channel".into());
    }
    if reg.get("channels").is_some_and(|channels| {
        !channels.is_object()
            || channels
                .as_object()
                .is_some_and(|m| m.is_empty() && reg["state"] != "UNLISTENED")
    }) || previous.get("channels").is_some() && reg.get("channels").is_none()
    {
        return Err("INVALID_INPUT: Invalid registration attachments".into());
    }
    let Some(caller) = caller.filter(|_| oidc(caller)) else {
        return Ok(());
    };
    let canonical = canonical_node_id(key).is_ok();
    if !canonical && reg.get("listener_id").is_none() && reg.get("public_id").is_none() {
        return Ok(());
    }
    let harness = required(reg, "harness")?;
    let session = required(reg, "session_id")?;
    let pid = required(caller, "principal_id")?;
    // Never mint a legacy (delimiter-ambiguous) digest. Re-enrollment may keep
    // one only after the prior owner and exact tuple have been checked.
    let valid_key = key == listener_id(pid, harness, session)
        || (previous["harness"] == harness
            && previous["session_id"] == session
            && principal_matches(s(previous, "principal_id"), caller)
            && listener_id_candidates(caller, harness, session)
                .iter()
                .any(|id| id == key));
    if !valid_key
        || reg["listener_id"] != key
        || !principal_matches(s(reg, "principal_id"), caller)
        || reg
            .get("owner_user")
            .is_some_and(|user| user != &caller["owner_user"])
        || reg
            .get("public_id")
            .is_some_and(|id| id != &public_listener_id(s(caller, "owner_user"), key))
    {
        return Err("PERMISSIONS_VIOLATION: registration identity mismatch".into());
    }
    Ok(())
}

pub(super) fn reconcile_directory_row(
    c: &Connection,
    row: Value,
    default_scope: &str,
    events: &mut Vec<Value>,
) -> Result<(Value, Value), String> {
    let mut reg = parse(&row, "value");
    let key = s(&row, "key");
    if reg["harness"] != "human" {
        let now = now_ms();
        if row["scope"] == "self" && normalize_agent_scope(&mut reg, &row, default_scope, now) {
            events.push(write_kv(
                c,
                key,
                now,
                reg.to_string().as_bytes(),
                &row["principal_id"],
                &reg["scope"],
            )?);
            let row = kv_row(c, key)?.ok_or("STATE_ERROR: Agent record disappeared")?;
            return Ok((row, reg));
        }
        return Ok((row, reg));
    }
    // Opaque or malformed legacy records remain readable, without a Human write-back.
    if validate_human(&row, &reg, &row).is_err() {
        return Ok((row, reg));
    }
    let before = reg.clone();
    if reg["human_control_revision"].is_null() {
        reg["human_control_revision"] = json!(1);
    }
    let now = now_ms();
    crate::core::lease::reconcile_registration_state(&mut reg, now.max(0) as u64);
    if reg != before {
        events.push(save_registration(c, key, &mut reg, now)?);
        let row = kv_row(c, key)?.ok_or("STATE_ERROR: Human record disappeared")?;
        return Ok((row, reg));
    }
    Ok((row, reg))
}

/// Each operation owns one explicit write set under the Hub database transaction.
pub(super) fn human_operation(
    c: &Connection,
    op: &str,
    p: &Value,
    context: Caller<'_>,
    default_scope: &'static str,
    events: &mut Vec<Value>,
) -> Result<Value, String> {
    let caller = context
        .principal
        .ok_or("FORBIDDEN: Authenticated principal required")?;
    let pid = required(caller, "principal_id")?;
    let (id, existing) = find_human(c, caller)?;
    if p.get("node_id").is_some_and(|node| node != &id) {
        return Err("FORBIDDEN: Human operation belongs to another principal".into());
    }
    let mut reg = if let Some(old) = existing {
        old
    } else {
        if !matches!(op, "human_device_attach" | "human_inbox_update") {
            return Err("LISTENER_NOT_FOUND: Human inbox not found".into());
        }
        json!({"listener_id":id,"public_id":crate::core::identity::public_listener_id(s(caller,"owner_user"),&id),"principal_id":pid,"owner_user":caller["owner_user"],"harness":"human","session_id":"default","title":"Human","about":"Human","scope":default_scope,"human_paused":false,"human_ack_on_delivery":true,"human_control_revision":1,"binding_generation":1,"channels":{}})
    };
    let (machine, display, legacy) = if matches!(
        op,
        "human_device_attach" | "human_device_heartbeat"
    ) {
        let (machine, display, legacy) = (
            p.get("os_host_name"),
            p.get("display_host_name"),
            p.get("host_name"),
        );
        if [machine, display, legacy]
            .into_iter()
            .flatten()
            .any(|name| !name.is_string())
        {
            return Err("INVALID_INPUT: Device host names must be strings".into());
        }
        if machine.is_some_and(|name| {
            crate::core::lease::raw_machine_name(name).is_none() || display.or(legacy).is_none()
        }) {
            return Err("INVALID_INPUT: A raw OS host name must be non-blank and accompanied by a display host name".into());
        }
        if op == "human_device_attach"
            && machine.is_none()
            && display.is_none()
            && legacy
                .and_then(crate::core::lease::raw_machine_name)
                .is_none()
        {
            return Err("INVALID_INPUT: Device attachment requires a raw host name".into());
        }
        (machine, display, legacy)
    } else {
        (None, None, None)
    };
    if reg["human_control_revision"].is_null() {
        reg["human_control_revision"] = json!(1);
    }
    let now = now_ms();
    let previous_scope = reg["scope"].clone();
    crate::core::lease::reconcile_registration_state(&mut reg, now.max(0) as u64);
    if op == "human_inbox_update" {
        let fields = [
            ("paused", "human_paused"),
            ("ack_on_delivery", "human_ack_on_delivery"),
            ("scope", "scope"),
            ("about", "about"),
        ]
        .into_iter()
        .filter_map(|(input, field)| p.get(input).map(|value| (input, field, value)));
        for (input, _, value) in fields.clone() {
            let valid = match input {
                "paused" | "ack_on_delivery" => value.is_boolean(),
                "scope" => matches!(value.as_str(), Some("self" | "workspace")),
                _ => value
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= 500),
            };
            if !valid {
                return Err(format!("INVALID_INPUT: Invalid {input}"));
            }
        }
        let revision = reg["human_control_revision"]
            .as_u64()
            .ok_or("STATE_ERROR: Invalid Human control revision")?;
        if p["expected_control_revision"].as_u64() != Some(revision) {
            // Initialize legacy revisions even when the requested update conflicts.
            // The current state travels with the error; callers must ask the user again.
            events.push(save_registration(c, &id, &mut reg, now)?);
            return Ok(json!({"control_revision_conflict":true,"record":reg,"server_now_ms":now}));
        }
        for (_, field, value) in fields {
            reg[field] = value.clone();
        }
        reg["human_control_revision"] = json!(revision
            .checked_add(1)
            .filter(|n| *n <= i64::MAX as u64)
            .ok_or("STATE_ERROR: Human revision exhausted")?);
    } else {
        let channel = required(p, "channel_id")?;
        if crate::core::lease::is_hub_mcp_channel(channel) {
            return Err("FORBIDDEN: Reserved Hub channel".into());
        }
        let generation = p["binding_generation"]
            .as_u64()
            .filter(|n| *n > 0 && *n <= i64::MAX as u64)
            .ok_or("INVALID_INPUT: binding_generation required")?;
        let token = required(p, "owner_token")?;
        let existing = &reg["channels"][channel];
        let same = existing["binding_generation"] == generation && existing["owner_token"] == token;
        let attach_host = if op == "human_device_attach" {
            let host = required(p, "host_id")?;
            if host == "hub" || channel != format!("{host}:human") {
                return Err("INVALID_INPUT: Device channel must match host_id".into());
            }
            if generation
                <= reg["device_generation_fences"][channel]
                    .as_u64()
                    .unwrap_or(0)
                || (same && existing["state"] != "ACTIVE")
                || (!existing.is_null()
                    && !same
                    && generation <= existing["binding_generation"].as_u64().unwrap_or(0))
            {
                return Err("STALE_GENERATION: Human device attachment superseded".into());
            }
            Some(host)
        } else {
            if !same {
                return Err("STALE_GENERATION: Human device attachment superseded".into());
            }
            if op == "human_device_heartbeat" && existing["state"] != "ACTIVE" {
                return Err("STALE_GENERATION: Human device attachment is inactive".into());
            }
            None
        };
        let display_only = display.is_some() && machine.is_none();
        if display_only
            && (!same || crate::core::lease::raw_machine_name(&existing["os_host_name"]).is_none())
        {
            return Err("INVALID_INPUT: Display host name requires a raw OS host name".into());
        }
        if let Some(host) = attach_host {
            let mut attachment = json!({"channel_id":channel,"host_id":host,"kind":"human","delivery_mode":"notify_fanout","priority":100,"state":"ACTIVE","updated_at_ms":now,"binding_generation":generation,"owner_token":token});
            if display_only {
                attachment["os_host_name"] = existing["os_host_name"].clone();
            }
            if !reg["channels"].is_object() {
                reg["channels"] = json!({});
            }
            attachment["remote_ingress"] = json!(context.remote_ingress);
            reg["remote_ingress"] = json!(context.remote_ingress);
            reg["channels"][channel] = attachment;
        } else if op == "human_device_heartbeat" {
            reg["channels"][channel]["updated_at_ms"] = json!(now);
        } else {
            reg["channels"][channel]["state"] = json!("UNLISTENED");
        }
        let attachment = &mut reg["channels"][channel];
        if let Some(machine) = machine {
            attachment["os_host_name"] = machine.clone();
        }
        // Legacy heartbeats with no modern metadata only renew the lease.
        let label = if op == "human_device_attach" || machine.is_some() {
            display.or(legacy)
        } else {
            display
        };
        if let Some(label) = label {
            attachment["host_name"] = label.clone();
        }
    }
    events.push(save_registration(c, &id, &mut reg, now)?);
    if previous_scope == "workspace" && reg["scope"] == "self" {
        events.push(json!({"type":"kv"}));
    }
    audit(
        c,
        pid,
        op,
        &id,
        &json!({"human_control_revision":reg["human_control_revision"]}),
    )?;
    Ok(json!({"record":reg,"server_now_ms":now}))
}

fn validate_human(row: &Value, reg: &Value, principal: &Value) -> Result<(), String> {
    if !reg.is_object() {
        return Err("INVALID_INPUT: Listener must be an object".into());
    }
    if reg["harness"] != "human"
        || reg["session_id"] != "default"
        || !principal_matches(s(row, "principal_id"), principal)
        || !principal_matches(s(reg, "principal_id"), principal)
    {
        return Err("FORBIDDEN: Human registration identity mismatch".into());
    }
    Ok(())
}
pub(super) fn find_human(
    c: &Connection,
    principal: &Value,
) -> Result<(String, Option<Value>), String> {
    let id = listener_id(required(principal, "principal_id")?, "human", "default");
    let mut principals = Vec::new();
    for key in ["principal_id", "legacy_principal_id"] {
        let value = s(principal, key);
        if value.is_empty() {
            continue;
        }
        principals.push(json!(value));
        if let Some(alias) = crate::core::identity::alternate_oidc_principal(value) {
            principals.push(json!(alias));
        }
    }
    let placeholders = vec!["?"; principals.len()].join(",");
    let mut found = None;
    c.query_while(
        &format!("SELECT key,principal_id,CAST(value AS TEXT) AS value FROM hub_kv WHERE principal_id IN ({placeholders}) ORDER BY revision DESC"),
        &principals, |row| {
            let reg = parse(&row,"value");
            if reg["harness"] == "human" && validate_human(&row,&reg,principal).is_ok() {
                found = Some((s(&row,"key").into(),Some(reg)));
                return Ok(false);
            }
            Ok(true)
        })?;
    if let Some(found) = found {
        return Ok(found);
    }
    if let Some(row) = kv_row(c, &id)? {
        let reg = parse(&row, "value");
        validate_human(&row, &reg, principal)?;
        return Ok((id, Some(reg)));
    }
    Ok((id, None))
}
pub(super) fn resolve_registration(c: &Connection, id: &str) -> Result<Option<Value>, String> {
    if let Some(row) = kv_row(c, id)? {
        return Ok(Some(row));
    }
    for row in c.query(KV_SELECT, &[])? {
        let v = parse(&row, "value");
        if s(&v, "public_id") == id {
            return Ok(Some(row));
        }
    }
    Ok(None)
}
pub(super) fn attach(
    c: &Connection,
    b: &Value,
    enabled: bool,
    default_scope: &str,
    plugin: Option<&ChannelPlugin>,
) -> Result<(), String> {
    let pid = required(b, "principal_id")?;
    let (id, existing) = find_human(c, b)?;
    let mut reg=existing.unwrap_or_else(||json!({"listener_id":id,"public_id":crate::core::identity::public_listener_id(s(b,"owner_user"), &id),"principal_id":pid,"owner_user":b["owner_user"],"host_id":"hub","host_name":"Hub","harness":"human","session_id":"default","cwd":"","repo":null,"branch":null,"title":"Human","about":"Human","human_paused":false,"human_ack_on_delivery":true,"human_control_revision":1,"scope":default_scope,"state":"ACTIVE","binding_generation":1,"owner_token":"hub","channels":{}}));
    if !reg["channels"].is_object() {
        reg["channels"] = json!({})
    }
    if reg["human_control_revision"].is_null() {
        reg["human_control_revision"] = json!(1);
    }
    let now = now_ms();
    let channel = format!("hub:{}", s(b, "plugin_id"));
    reg["channels"][&channel] = json!({"channel_id":channel,"kind":"human","host_id":"hub","host_name":"Hub","display_name":plugin.map(|p|json!(p.display_name)).unwrap_or_else(||b["plugin_id"].clone()),"display_label":b["display_label"],"remote_ingress":stored_remote_ingress(b),"delivery_mode":"notify_fanout","priority":100,"state":if enabled{"ACTIVE"}else{"UNLISTENED"},"updated_at_ms":now});
    reg["updated_at_ms"] = json!(now);
    save_registration(c, &id, &mut reg, now)?;
    Ok(())
}
