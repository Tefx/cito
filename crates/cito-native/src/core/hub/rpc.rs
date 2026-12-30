//! Hub RPC admission, transaction dispatch and post-commit notification.
use super::*;

pub(super) const MAX_CONSUMERS: usize = 16_384;
const MAX_PRINCIPAL_CONSUMERS: usize = 1024;

fn caller_is_mcp(principal: Option<&Value>) -> bool {
    principal.is_some_and(|p| p["management_mcp"] == true)
}

impl HubEngine {
    pub(in crate::core) fn is_read_rpc(op: &str, params: &Value) -> bool {
        // kv_get and kv_snapshot can persist lazy registration reconciliation.
        matches!(
            op,
            "stream_info"
                | "stream_get_message"
                | "kv_keys"
                | "nc_subscribe_check"
                | "consumer_backlog"
                | "account_info"
                | "sent_receipt"
        ) || management::is_read_rpc(op, params)
    }

    pub fn rpc(
        &self,
        op: &str,
        params: &Value,
        principal: Option<&Value>,
    ) -> Result<Value, String> {
        self.rpc_with_caller(
            op,
            params,
            Caller {
                principal,
                remote_ingress: Some(false),
            },
        )
    }

    pub(super) fn rpc_with_caller(
        &self,
        op: &str,
        params: &Value,
        context: Caller<'_>,
    ) -> Result<Value, String> {
        let principal = context.principal;
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err("UNAVAILABLE: Hub is closing".into());
        }
        if caller_is_mcp(principal) && !management::is_management_rpc(op) {
            return Err("FORBIDDEN: MCP audience is not authorized for legacy Hub RPCs".into());
        }
        if op.starts_with("human_channel") {
            return self.human_rpc(op, params, context);
        }
        let mut events = Vec::new();
        let (result, ack_request) = if Self::is_read_rpc(op, params) {
            self.inner
                .db
                .read_transaction(|c| self.rpc_conn(c, op, params, context, &mut events))
        } else {
            self.inner.db.transaction(|c| {
                maintain(c)?;
                self.rpc_conn(c, op, params, context, &mut events)
            })
        }?;
        for event in events {
            self.emit(event)
        }
        if result["control_revision_conflict"] == true {
            return Err(format!("CONTROL_REVISION_CONFLICT: {}", result));
        }
        if op == "signal_ack" {
            if let Err(error) = self.notify_ack(&result) {
                eprintln!("Post-commit acknowledgment notification failed: {error}");
            }
        }
        if let Some(request) = ack_request {
            if let Err(error) = self.notify_ack(&request) {
                eprintln!("Post-commit acknowledgment notification failed: {error}");
            }
        }
        Ok(result)
    }
    fn rpc_conn(
        &self,
        c: &Connection,
        op: &str,
        p: &Value,
        context: Caller<'_>,
        events: &mut Vec<Value>,
    ) -> Result<(Value, Option<Value>), String> {
        let caller = context.principal;
        if matches!(
            op,
            "consumer_add"
                | "consumer_next"
                | "consumer_backlog"
                | "consumer_ack"
                | "consumer_delete"
        ) && p.get("stream").is_some_and(|stream| stream != SIGNALS)
        {
            return Err("INVALID_INPUT: Unsupported consumer stream".into());
        }
        let result = match op {
            op if management::is_management_rpc(op) => {
                self.management_rpc(c, op, p, caller, events)
            }
            "human_device_attach"
            | "human_device_heartbeat"
            | "human_device_detach"
            | "human_inbox_update" => {
                let mut receipt =
                    human_operation(c, op, p, context, self.inner.default_human_scope, events)?;
                if matches!(op, "human_device_attach" | "human_device_heartbeat") {
                    let channel = required(p, "channel_id")?;
                    let host = &receipt["record"]["channels"][channel]["host_id"];
                    if p.get("remote_management_v1").is_none() || p.get("auto_listen").is_none() {
                        // The lease operation already verified this exact owner. A
                        // legacy renewal is not a renewal of a prior capability.
                        management::withdraw_capability(c, &receipt["record"], host)?;
                    } else {
                        let mut report = p.clone();
                        report["host_id"] = host.clone();
                        receipt["device_control"] = self.management_rpc(
                            c,
                            "device_control_report",
                            &report,
                            caller,
                            events,
                        )?;
                    }
                }
                Ok(receipt)
            }
            "mcp_set_scope" => {
                let caller = caller.ok_or("FORBIDDEN: Authenticated principal required")?;
                let key = required(p, "key")?;
                let scope = required(p, "scope")?;
                if !matches!(scope, "self" | "workspace") {
                    return Err("INVALID_INPUT: Invalid scope".into());
                }
                let row =
                    kv_row(c, key)?.ok_or("LISTENER_NOT_FOUND: Session is no longer listening")?;
                let reg = parse(&row, "value");
                if reg["harness"] != "mcp" {
                    return Err("FORBIDDEN: Expected a Hub MCP listener".into());
                }
                if !owns_principal(s(&row, "principal_id"), Some(caller))
                    || !owns_principal(s(&reg, "principal_id"), Some(caller))
                {
                    return Err("FORBIDDEN: Listener belongs to another principal".into());
                }
                if row["revision"]
                    .as_u64()
                    .is_none_or(|revision| p["revision"].as_u64() != Some(revision))
                {
                    return Err(format!(
                        "{}: wrong last sequence",
                        crate::core::http_boundary::ErrorCode::KvRevisionConflict.wire()
                    ));
                }
                let revision = management::legacy_scope(c, caller, key, scope, events)?;
                audit(
                    c,
                    principal_id(Some(caller)),
                    op,
                    key,
                    &json!({"revision":revision,"scope":scope}),
                )?;
                Ok(json!({"ok":true,"revision":revision,"scope":scope}))
            }
            "sent_receipt" => {
                let id = required(p, "signal_id")?;
                if id.len() > 128 {
                    return Err("INVALID_INPUT: signal_id exceeds 128 bytes".into());
                }
                let row = one(c, "SELECT signal_id,seq,sender_principal_id FROM hub_signals WHERE signal_id=? AND created_ms>=? ORDER BY seq LIMIT 1", &[json!(id),json!(signal_cutoff(&stream_config(c,SIGNALS)?,now_ms()))])?;
                Ok(row
                    .filter(|r| owns_principal(s(r, "sender_principal_id"), caller))
                    .map(|r| json!({"signal_id":r["signal_id"],"seq":r["seq"]}))
                    .unwrap_or(Value::Null))
            }
            "stream_info" => stream_info(c, required(p, "stream")?),
            "stream_add" | "stream_update" => {
                admin(caller)?;
                let (name, patch) = if op == "stream_add" {
                    (required(&p["config"], "name")?, &p["config"])
                } else {
                    (required(p, "stream")?, &p["patch"])
                };
                if name.len() > MAX_STREAM_IDENTIFIER_BYTES {
                    return Err("INVALID_INPUT: stream name exceeds 256 bytes".into());
                }
                if let Some(subjects) = patch.get("subjects") {
                    let subjects = subjects
                        .as_array()
                        .ok_or("INVALID_INPUT: subjects must be an array")?;
                    if !subjects.iter().all(|s| {
                        s.as_str()
                            .is_some_and(|s| s.len() <= MAX_STREAM_IDENTIFIER_BYTES)
                    }) {
                        return Err(
                            "INVALID_INPUT: subjects must be strings of at most 256 bytes".into(),
                        );
                    }
                }
                if !patch.is_object() {
                    return Err("INVALID_INPUT: Stream config must be an object".into());
                }
                for key in ["max_age", "duplicate_window"] {
                    if patch
                        .get(key)
                        .is_some_and(|v| v.as_i64().is_none_or(|n| n < 0))
                    {
                        return Err(format!(
                            "INVALID_INPUT: {key} must be a nonnegative integer"
                        ));
                    }
                }
                if patch.to_string().len() > MAX_STREAM_CONFIG_BYTES {
                    return Err("INVALID_INPUT: stream config exceeds 64 KiB".into());
                }
                let row = one(
                    c,
                    "SELECT json_val FROM hub_meta WHERE key=?",
                    &[json!(format!("stream:{name}"))],
                )?;
                let mut cfg = row
                    .as_ref()
                    .map(|r| parse(r, "json_val"))
                    .unwrap_or_else(|| default_stream(name));
                if op == "stream_update" || row.is_none() {
                    merge(&mut cfg, patch);
                    cfg["name"] = json!(name);
                    let config_json = cfg.to_string();
                    if config_json.len() > MAX_STREAM_CONFIG_BYTES {
                        return Err("INVALID_INPUT: stream config exceeds 64 KiB".into());
                    }
                    c.execute("INSERT INTO hub_meta(key,json_val) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET json_val=excluded.json_val",&[json!(format!("stream:{name}")),json!(config_json)])?;
                }
                stream_info(c, name)
            }
            "stream_get_message" => {
                if s(p, "stream") != SIGNALS {
                    return Err("10037: no message found".into());
                }
                let cutoff = json!(signal_cutoff(&stream_config(c, SIGNALS)?, now_ms()));
                if let Some(seqs) = p.get("seqs") {
                    let seqs = seqs
                        .as_array()
                        .filter(|s| !s.is_empty() && s.len() <= 128 && s.iter().all(valid_seq))
                        .ok_or("INVALID_INPUT: seqs must contain 1..128 sequence numbers")?;
                    let params = [
                        json!(json!(seqs).to_string()),
                        cutoff,
                        json!(p["include_ack_tombstones"] == true),
                        json!(now_ms() - ACK_RETENTION_MS),
                    ];
                    let mut messages = Vec::new();
                    let mut bytes = PAGE_OVERHEAD;
                    c.query_while(
                        "SELECT seq,subject,signal_id,acked_at_ms,sender_principal_id,0 AS tombstoned
                         FROM hub_signals WHERE seq IN (SELECT value FROM json_each(?1)) AND created_ms>=?2
                         UNION ALL SELECT seq,subject,signal_id,acked_at_ms,sender_principal_id,1
                         FROM hub_ack_tombstones t WHERE ?3 AND acked_at_ms>=?4 AND seq IN (SELECT value FROM json_each(?1))
                         AND NOT EXISTS (SELECT 1 FROM hub_signals s WHERE s.seq=t.seq AND s.created_ms>=?2)
                         ORDER BY seq",
                        &params, |row| {
                        if !signal_readable(c, &row, caller)? {
                            return Err("FORBIDDEN: signal is private".into());
                        }
                        let mut receipt = json!({"seq":row["seq"],"signal_id":row["signal_id"],"acked_at_ms":row["acked_at_ms"]});
                        if row["tombstoned"] == 1 {
                            receipt["tombstoned"] = json!(true);
                        }
                        bytes += receipt.to_string().len() + 1;
                        if bytes > MAX_RPC_BYTES {
                            return Err("INVALID_INPUT: Receipt batch exceeds response budget; request fewer sequences".into());
                        }
                        messages.push(receipt);
                        Ok(true)
                    })?;
                    return Ok((json!({"messages":messages}), None));
                }
                if !valid_seq(&p["seq"]) {
                    return Err("INVALID_INPUT: seq must be a positive integer".into());
                }
                let row = one(
                    c,
                    &format!("{SIGNAL_SELECT} WHERE seq=? AND created_ms>=?"),
                    &[p["seq"].clone(), cutoff],
                )?
                .ok_or("10037: no message found")?;
                if !signal_readable(c, &row, caller)? {
                    return Err("FORBIDDEN: signal is private".into());
                }
                let mut result = signal_wire(&row)?;
                result["received"] = json!(one(
                    c,
                    "SELECT 1 AS received FROM hub_consumer_acks WHERE seq=? LIMIT 1",
                    &[p["seq"].clone()]
                )?
                .is_some());
                if PAGE_OVERHEAD + result.to_string().len() > MAX_RPC_BYTES {
                    return Err("INVALID_INPUT: Signal exceeds response frame budget".into());
                }
                Ok(result)
            }
            "kv_get" => {
                let Some(row) = kv_row(c, required(p, "key")?)? else {
                    return Ok((Value::Null, None));
                };
                if !visible(&row, caller) {
                    return Ok((json!({"forbidden_scope":true}), None));
                }
                let (row, mut reg) =
                    reconcile_directory_row(c, row, self.inner.default_human_scope, events)?;
                let mut wire = projected_kv_wire(&row, &mut reg, caller, false)?;
                wire["server_now_ms"] = json!(now_ms());
                Ok(wire)
            }
            "kv_keys" | "kv_snapshot" => {
                let limit = p["limit"]
                    .as_u64()
                    .unwrap_or(if op == "kv_keys" { 1024 } else { 256 })
                    .clamp(1, 1024) as usize;
                let params = [json!(s(p, "after_key"))];
                if op == "kv_keys" {
                    let mut keys = Vec::new();
                    let mut bytes = PAGE_OVERHEAD;
                    let mut cursor = None;
                    c.query_while(
                        "SELECT key,principal_id,scope FROM hub_kv WHERE key>? ORDER BY key",
                        &params,
                        |row| {
                            if visible(&row, caller) && matches(s(&row, "key"), s(p, "key")) {
                                let key = &row["key"];
                                let size = key.to_string().len();
                                if keys.len() == limit || bytes + size * 2 + 1 > MAX_RPC_BYTES {
                                    cursor = Some(
                                        keys.last()
                                            .cloned()
                                            .ok_or("INVALID_INPUT: Key exceeds response budget")?,
                                    );
                                    return Ok(false);
                                }
                                bytes += size + 1;
                                keys.push(key.clone());
                            }
                            Ok(true)
                        },
                    )?;
                    Ok(json!({"keys":keys,"next_cursor":cursor}))
                } else {
                    let sql = format!("{KV_SELECT} WHERE key>? ORDER BY key");
                    let mut rows = Vec::new();
                    let mut bytes = PAGE_OVERHEAD;
                    let mut more = false;
                    c.query_while(&sql, &params, |row| {
                        if !visible(&row, caller) || !matches(s(&row, "key"), s(p, "key")) {
                            return Ok(true);
                        }
                        if rows.len() >= limit {
                            more = true;
                            return Ok(false);
                        }
                        let Some(total) = stored_snapshot_page_bytes(bytes, &row) else {
                            more = true;
                            return Ok(false);
                        };
                        bytes = total;
                        rows.push(row);
                        Ok(true)
                    })?;
                    // Reconciliation may write hub_kv. The SELECT cursor must be
                    // dropped before any connection re-entry or mutation.
                    let mut entries = Vec::new();
                    let mut names = std::collections::BTreeMap::new();
                    bytes = PAGE_OVERHEAD;
                    for row in rows {
                        let (row, mut reg) = reconcile_directory_row(
                            c,
                            row,
                            self.inner.default_human_scope,
                            events,
                        )?;
                        let overlaid = overlay_directory_names(c, &row, &mut reg, &mut names)?;
                        let mut wire = projected_kv_wire(&row, &mut reg, caller, overlaid)?;
                        let mut total = snapshot_page_bytes(bytes, &wire);
                        // Only a projection too large for an empty page may fall back
                        // to reported names, never to unredacted credentials. Otherwise
                        // defer to the next page to keep effective device names.
                        if entries.is_empty() && total.is_none() && overlaid {
                            wire = kv_wire(&row)?;
                            project_kv_read(&mut wire, s(&row, "principal_id"), caller)?;
                            total = snapshot_page_bytes(bytes, &wire);
                        }
                        let Some(total) = total else {
                            more = true;
                            break;
                        };
                        bytes = total;
                        entries.push(wire);
                    }
                    if more && entries.is_empty() {
                        return Err(
                            "INVALID_INPUT: Registration exceeds snapshot page budget".into()
                        );
                    }
                    let next_cursor = if more {
                        entries.last().map(|entry: &Value| entry["key"].clone())
                    } else {
                        None
                    };
                    Ok(
                        json!({"entries":entries,"next_cursor":next_cursor,"server_now_ms":now_ms()}),
                    )
                }
            }
            "kv_create" | "kv_update" | "kv_put" | "kv_delete" | "attachment_listen_explicit" => {
                let explicit = op == "attachment_listen_explicit";
                let key = required(p, "key")?;
                if crate::core::lease::is_hub_mcp_channel(key) {
                    return Err("FORBIDDEN: Reserved Hub channel".into());
                }
                if op != "kv_delete" && key.len() > 1024 {
                    return Err("INVALID_INPUT: Registration key exceeds 1024 bytes".into());
                }
                let existing = kv_row(c, key)?;
                if oidc(caller)
                    && existing.as_ref().is_some_and(|r| {
                        (!s(r, "principal_id").is_empty()
                            || crate::core::identity::canonical_node_id(key).is_ok())
                            && !owns_principal(s(r, "principal_id"), caller)
                    })
                {
                    return Err(
                        "PERMISSIONS_VIOLATION: registration belongs to another principal".into(),
                    );
                }
                if op == "kv_create" && existing.is_some()
                    || op == "kv_update"
                        && existing
                            .as_ref()
                            .is_none_or(|r| n(r, "revision") != n(p, "revision"))
                    || explicit
                        && (p["revision"].as_i64()
                            != Some(existing.as_ref().map_or(0, |r| n(r, "revision"))))
                {
                    return Err("10071: wrong last sequence".into());
                }
                let mut raw = if op == "kv_delete" {
                    Vec::new()
                } else {
                    decode_payload(p)?
                };
                let mut data = payload_metadata(&raw);
                if data
                    .get("scope")
                    .is_some_and(|scope| !matches!(scope.as_str(), Some("self" | "workspace")))
                {
                    return Err(
                        "INVALID_INPUT: Registration scope must be self or workspace".into(),
                    );
                }
                let previous = existing
                    .as_ref()
                    .map(|row| parse(row, "value"))
                    .unwrap_or(Value::Null);
                if [&data, &previous].iter().any(|reg| {
                    reg["harness"] == "mcp"
                        || reg["channels"].as_object().is_some_and(|channels| {
                            channels
                                .keys()
                                .any(|id| crate::core::lease::is_hub_mcp_channel(id))
                        })
                }) {
                    return Err(
                        "FORBIDDEN: Hub MCP registrations require Hub MCP operations".into(),
                    );
                }
                if data["harness"] == "human" || previous["harness"] == "human" {
                    return Err(
                        "FORBIDDEN: Human records require explicit Human RPC operations".into(),
                    );
                }
                if op != "kv_delete" {
                    if ["principal_id", "harness", "session_id"]
                        .iter()
                        .all(|key| !s(&previous, key).is_empty())
                        && (!principal_ids_equal(
                            s(&previous, "principal_id"),
                            s(&data, "principal_id"),
                        ) || previous["harness"] != data["harness"]
                            || previous["session_id"] != data["session_id"])
                    {
                        return Err("PERMISSIONS_VIOLATION: listener_id tuple collision".into());
                    }
                    if oidc(caller)
                        && data["principal_id"]
                            .as_str()
                            .is_some_and(|pid| !owns_principal(pid, caller))
                    {
                        return Err("PERMISSIONS_VIOLATION: registration principal mismatch".into());
                    }
                }
                let now = now_ms();
                let mut explicit_title = None;
                if op != "kv_delete" {
                    validate_client_registration(key, &data, &previous, caller)?;
                    management::guard_native_write(c, caller, p, &data, &previous, explicit)?;
                    explicit_title = management::project_managed(c, key, &mut data)?;
                    if let Some(fields) = data.as_object_mut() {
                        fields.remove("server_now_ms");
                    }
                    if data["state"] == "ACTIVE" && data.get("channels").is_none() {
                        data["updated_at_ms"] =
                            json!(data["updated_at_ms"].as_i64().unwrap_or(now).min(now));
                    }
                }
                // Only changed attachments renew. Unmodified siblings retain their leases.
                let mut renewed = false;
                if let Some(channels) = data.get_mut("channels").and_then(Value::as_object_mut) {
                    for (id, channel) in channels {
                        if let Some(fields) = channel.as_object_mut() {
                            fields.remove("remote_ingress");
                        }
                        if channel["state"] == "ACTIVE" && *channel != previous["channels"][id] {
                            channel["updated_at_ms"] = json!(now);
                            renewed = true;
                        }
                    }
                }
                if renewed {
                    if data["updated_at_ms"] != previous["updated_at_ms"] {
                        data["updated_at_ms"] = json!(now);
                    }
                    crate::core::lease::reconcile_registration_state(&mut data, now.max(0) as u64);
                }
                // Non-registration KV blobs retain their opaque wire representation.
                if is_registration(&data) {
                    data["remote_ingress"] = json!(context.remote_ingress);
                    check_reconciled_budget(
                        key,
                        &mut data,
                        caller.unwrap_or(&Value::Null),
                        self.inner.default_human_scope,
                        now,
                    )?;
                    raw = serde_json::to_vec(&data).map_err(|e| e.to_string())?;
                }
                let owner = if op == "kv_delete" {
                    existing
                        .as_ref()
                        .and_then(|r| r["principal_id"].as_str())
                        .map(str::to_owned)
                } else {
                    data["principal_id"]
                        .as_str()
                        .or_else(|| caller.and_then(|p| p["principal_id"].as_str()))
                        .map(str::to_owned)
                };
                management::recheck_grants(c, key, &previous, now)?;
                let event = if op == "kv_delete" {
                    let revision = next_revision(c)?;
                    c.execute("DELETE FROM hub_kv WHERE key=?", &[json!(key)])?;
                    json!({"type":"kv","key":key,"revision":revision,"created_ms":now,"value_b64":"","operation":"DEL","principal_id":owner,"scope":existing.as_ref().map(|r| &r["scope"])})
                } else {
                    write_kv(c, key, now, &raw, &json!(owner), &data["scope"])?
                };
                audit(
                    c,
                    principal_id(caller),
                    if op == "kv_delete" || data["state"] == "UNLISTENED" {
                        "unlisten"
                    } else {
                        "register"
                    },
                    key,
                    &json!({"revision":event["revision"]}),
                )?;
                management::recheck_grants(c, key, &previous, now)?;
                let revision = event["revision"].clone();
                events.push(event);
                if previous["scope"] == "workspace" && data["scope"] == "self" {
                    events.push(json!({"type":"kv"}));
                }
                Ok(if op == "kv_delete" {
                    json!({"deleted":true})
                } else if let Some(title) = explicit_title {
                    json!({"revision":revision,"explicit_title":title})
                } else {
                    json!({"revision":revision})
                })
            }
            "js_publish" | "stream_publish" | "nc_publish" => {
                let subject = required(p, "subject")?;
                check_subject(subject, false)?;
                let scoped_reply =
                    match p.get("scoped_reply") {
                        None | Some(Value::Bool(false)) => false,
                        Some(Value::Bool(true))
                            if op == "js_publish" && subject.starts_with("cito.signal.") =>
                        {
                            true
                        }
                        _ => return Err(
                            "INVALID_INPUT: scoped_reply is only supported for js_publish signals"
                                .into(),
                        ),
                    };
                let mut msg_id = None;
                for (object, key) in [(&p["opts"], "msgID"), (&p["opts"], "msg_id"), (p, "msg_id")]
                {
                    if let Some(value) = object.get(key) {
                        let id = value
                            .as_str()
                            .filter(|s| !s.trim().is_empty())
                            .ok_or("INVALID_INPUT: message ID must be a non-empty string")?;
                        if id.starts_with("mcp-idem:") {
                            return Err("FORBIDDEN: Reserved Hub MCP message ID".into());
                        }
                        msg_id.get_or_insert(id);
                    }
                }
                let raw = decode_payload(p)?;
                if subject.starts_with("cito.ack.") {
                    own(c, subject_target(subject).unwrap_or(""), caller)?;
                    events.push(json!({"type":"nc","subject":subject,"data_b64":B64.encode(&raw)}));
                    return Ok((
                        if op == "nc_publish" {
                            json!({"ok":true})
                        } else {
                            json!({"seq":0,"duplicate":false,"stream":""})
                        },
                        None,
                    ));
                }
                if p.get("parent_seq").is_some() {
                    return Err("INVALID_INPUT: parent_seq belongs in the reply payload".into());
                }
                let data = if scoped_reply {
                    serde_json::from_slice::<Value>(&raw)
                        .map_err(|_| "INVALID_INPUT: scoped_reply requires a JSON signal")?
                } else {
                    payload_metadata(&raw)
                };
                let msg_id = msg_id.map(|id| {
                    let pid = principal_id(caller);
                    let canonical = crate::core::identity::normalize_legacy_principal(pid);
                    format!(
                        "rpc-idem:{}",
                        hash(
                            &json!([canonical.as_deref().unwrap_or(pid), subject, id]).to_string()
                        )
                    )
                });
                let mode = if scoped_reply {
                    PublishMode::ScopedReply(Some(&raw))
                } else {
                    PublishMode::Legacy(Some(&raw))
                };
                let result = publish(
                    c,
                    Publication {
                        subject,
                        data: &data,
                        mode,
                        msg_id: msg_id.as_deref(),
                    },
                    context,
                    now_ms(),
                    events,
                )?
                .receipt;
                Ok(if op == "nc_publish" {
                    json!({"ok":true})
                } else {
                    result
                })
            }
            "nc_subscribe_check" => {
                let subject = required(p, "subject")?;
                check_subject(subject, true)?;
                if oidc(caller) {
                    if subject.contains('*') || subject.contains('>') {
                        return Err("FORBIDDEN: wildcard subscription denied".into());
                    }
                    own(c, subject_target(subject).unwrap_or(""), caller)?;
                }
                Ok(json!({"ok":true}))
            }
            "consumer_add" => {
                let cfg = &p["config"];
                for key in ["name", "durable_name", "filter_subject"] {
                    if s(cfg, key).len() > MAX_STREAM_IDENTIFIER_BYTES {
                        return Err(format!("INVALID_INPUT: {key} exceeds 256 bytes"));
                    }
                }
                if cfg.to_string().len() > MAX_STREAM_CONFIG_BYTES {
                    return Err("INVALID_INPUT: consumer config exceeds 64 KiB".into());
                }
                for key in ["name", "durable_name"] {
                    if cfg
                        .get(key)
                        .is_some_and(|v| v.as_str().is_none_or(|s| s.trim().is_empty()))
                    {
                        return Err(format!("INVALID_INPUT: {key} must be a nonempty string"));
                    }
                }
                let name = match cfg["durable_name"]
                    .as_str()
                    .or_else(|| cfg["name"].as_str())
                {
                    Some(name) => name.to_owned(),
                    None => random_id("consumer_")?,
                };
                let filter = cfg
                    .get("filter_subject")
                    .map(|v| {
                        v.as_str()
                            .ok_or("INVALID_INPUT: filter_subject must be a string")
                    })
                    .transpose()?
                    .unwrap_or("");
                if !filter.is_empty() {
                    check_subject(filter, true)?;
                    if !filter.contains('*') && !filter.contains('>') {
                        own(c, subject_target(filter).unwrap_or(""), caller)?;
                    }
                }
                if let Some(row) = one(
                    c,
                    "SELECT principal_id,stream FROM hub_consumers WHERE name=?",
                    &[json!(name)],
                )? {
                    consumer_owner(&row, caller)?;
                } else {
                    let pid = principal_id(caller);
                    let counts = one(c, "SELECT COUNT(*) AS total, COUNT(CASE WHEN principal_id IN (?,?) THEN 1 END) AS owned FROM hub_consumers", &[json!(pid),json!(alternate_oidc_principal(pid))])?.ok_or("Missing consumer count")?;
                    if n(&counts, "total") >= MAX_CONSUMERS as i64
                        || (oidc(caller) && n(&counts, "owned") >= MAX_PRINCIPAL_CONSUMERS as i64)
                    {
                        return Err("UNAVAILABLE: Durable consumer limit reached".into());
                    }
                }
                let start = if cfg["deliver_policy"] == "by_start_sequence" {
                    n(cfg, "opt_start_seq").max(1)
                } else {
                    1
                };
                let stream = SIGNALS;
                c.execute("INSERT INTO hub_consumers(name,stream,filter_subject,start_seq,cursor_seq,principal_id) VALUES(?,?,?,?,?,?) ON CONFLICT(name) DO UPDATE SET stream=excluded.stream,filter_subject=excluded.filter_subject,start_seq=excluded.start_seq,cursor_seq=excluded.cursor_seq WHERE hub_consumers.stream IS NOT excluded.stream OR hub_consumers.filter_subject IS NOT excluded.filter_subject OR hub_consumers.start_seq IS NOT excluded.start_seq",&[json!(name),json!(stream),json!(filter),json!(start),json!(start),caller.map(|p|p["principal_id"].clone()).unwrap_or(Value::Null)])?;
                let row = consumer(c, &name, caller)?;
                let mut result = json!({"name":name,"stream_name":stream,"config":cfg,"backlog":[],"server_now_ms":now_ms()});
                let budget = MAX_RPC_BYTES - PAGE_OVERHEAD - result.to_string().len();
                let mut backlog =
                    backlog_from(c, &row, caller, n(&row, "start_seq"), budget, usize::MAX)?;
                result["backlog"] = backlog["backlog"].take();
                result["server_now_ms"] = backlog["server_now_ms"].take();
                Ok(result)
            }
            "consumer_backlog" => {
                let row = consumer(c, required(p, "name")?, caller)?;
                backlog_from(
                    c,
                    &row,
                    caller,
                    n(&row, "start_seq"),
                    MAX_RPC_BYTES,
                    usize::MAX,
                )
            }
            "consumer_next" => {
                let name = required(p, "name")?;
                let row = consumer(c, name, caller)?;
                let mut rows = backlog_from(
                    c,
                    &row,
                    caller,
                    n(&row, "start_seq").max(n(&row, "cursor_seq")),
                    MAX_RPC_BYTES,
                    1,
                )?;
                let item = rows["backlog"]
                    .as_array_mut()
                    .and_then(Vec::pop)
                    .unwrap_or(Value::Null);
                if !item.is_null() {
                    c.execute(
                        "UPDATE hub_consumers SET cursor_seq=? WHERE name=?",
                        &[json!(n(&item, "seq") + 1), json!(name)],
                    )?;
                }
                Ok(item)
            }
            "consumer_ack" | "consumer_delete" => {
                let name = required(p, "name")?;
                let row = consumer(c, name, caller)?;
                if op == "consumer_delete" {
                    c.execute("DELETE FROM hub_consumers WHERE name=?", &[json!(name)])?;
                    c.execute("DELETE FROM hub_consumer_acks WHERE name=?", &[json!(name)])?;
                    Ok(json!({"deleted":true}))
                } else {
                    if !valid_seq(&p["seq"]) {
                        return Err("INVALID_INPUT: seq must be a positive integer".into());
                    }
                    let sig = one(
                        c,
                        "SELECT subject FROM hub_signals WHERE seq=? AND created_ms>=?",
                        &[
                            p["seq"].clone(),
                            json!(signal_cutoff(&stream_config(c, SIGNALS)?, now_ms())),
                        ],
                    )?
                    .ok_or("NOT_FOUND: signal not found")?;
                    if !matches(s(&sig, "subject"), s(&row, "filter_subject"))
                        || !can_consume(
                            c,
                            subject_target(s(&sig, "subject")).unwrap_or(""),
                            caller,
                        )?
                    {
                        return Err("FORBIDDEN: signal outside consumer authority".into());
                    }
                    let inserted = c.execute(
                        "INSERT OR IGNORE INTO hub_consumer_acks(name,seq) VALUES(?,?)",
                        &[json!(name), p["seq"].clone()],
                    )?;
                    if inserted > 0 {
                        events.push(json!({"type":"receipt","seq":p["seq"]}));
                    }
                    Ok(json!({"acked":true}))
                }
            }
            "send_exact_reply_from_human" | "send_reply_from_human" => {
                if op == "send_exact_reply_from_human" && p.get("parent_seq").is_none() {
                    return Err("INVALID_INPUT: Exact reply requires parent_seq".into());
                }
                return publish_human_reply(c, context, "human", p, None, events);
            }
            "signal_claim_dispatch" => claim(c, p, caller),
            "signal_ack" => ack(c, p, caller, events),
            "account_info" => {
                let consumers =
                    one(c, "SELECT COUNT(*) AS n FROM hub_consumers", &[])?.unwrap_or(Value::Null);
                let streams = one(
                    c,
                    "SELECT COUNT(*) AS n FROM hub_meta WHERE key LIKE 'stream:%'",
                    &[],
                )?
                .unwrap_or(Value::Null);
                let mut info = json!({"streams":streams["n"],"consumers":consumers["n"],"memory":0,"storage":0,"supports_scoped_reply_grant":true});
                if let Some(p) = caller {
                    merge(
                        &mut info,
                        &crate::core::auth::account_status(p, admin(caller).is_ok()),
                    );
                }
                Ok(info)
            }
            _ => Err(format!("INVALID_INPUT: Unknown hub RPC op: {op}")),
        }?;
        Ok((result, None))
    }
}
