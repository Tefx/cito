//! Send admission, idempotent publication and local receipt settlement.
use super::*;
use crate::core::primitives::split_scoped_id;
use crate::core::primitives::LOCAL_HUB_URL;

fn target_visible(row: &Value, own_principal: bool) -> bool {
    row["scope"] == "workspace" || own_principal
}

// Older Hubs use acked_at_ms for both retained and pruned parents. Newer
// Hubs distinguish them on request. Neither receipt queues another ACK.
fn human_reply_read_time(result: &Value) -> Option<i64> {
    ["acked_at_ms", "parent_pruned_at_ms"]
        .into_iter()
        .find_map(|key| result[key].as_i64().filter(|&at| at > 0))
}

#[cfg(test)]
#[test]
fn human_reply_read_time_accepts_both_hub_receipt_generations() {
    assert_eq!(human_reply_read_time(&json!({"acked_at_ms":10})), Some(10));
    assert_eq!(
        human_reply_read_time(&json!({"acked_at_ms":null,"parent_pruned_at_ms":20})),
        Some(20)
    );
    assert_eq!(
        human_reply_read_time(&json!({"acked_at_ms":10,"parent_pruned_at_ms":20})),
        Some(10)
    );
    assert_eq!(
        human_reply_read_time(&json!({"acked_at_ms":null,"parent_pruned_at_ms":"invalid"})),
        None
    );
}

/// Stream ACKs identify the submitted signal by sequence; Human replies also
/// return the canonical signal ID, which can differ on idempotent replay.
fn publication_receipt(result: &Value, submitted: Option<&Value>) -> Result<(String, u64), String> {
    let seq = result["seq"]
        .as_u64()
        .filter(|n| (1..=i64::MAX as u64).contains(n))
        .ok_or("INVALID_INPUT: Invalid publication sequence")?;
    let id = result
        .get("signal_id")
        .or(submitted)
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
        .ok_or("INVALID_INPUT: Published signal ID missing")?;
    Ok((id.to_owned(), seq))
}

#[cfg(test)]
#[test]
fn publication_receipts_require_sqlite_sequences_and_signal_identity() {
    let submitted = json!("original");
    for seq in [Value::Null, json!(0), json!(-1), json!(i64::MAX as u64 + 1)] {
        assert!(publication_receipt(&json!({"seq":seq,"signal_id":"sent"}), None).is_err());
    }
    let stream = json!({"seq":i64::MAX});
    assert_eq!(
        publication_receipt(&stream, Some(&submitted)).unwrap(),
        ("original".into(), i64::MAX as u64)
    );
    assert!(publication_receipt(&stream, None).is_err());
    for id in [Value::Null, json!(12), json!("  ")] {
        assert!(publication_receipt(&json!({"seq":1,"signal_id":id}), Some(&submitted)).is_err());
    }
    assert_eq!(
        publication_receipt(&json!({"seq":1,"signal_id":"canonical"}), None).unwrap(),
        ("canonical".into(), 1)
    );
}

#[derive(Clone, Copy)]
struct SendCaller<'a> {
    identity: &'a Value,
    mcp_meta: Option<&'a Value>,
}

struct SendTarget {
    row: Value,
    scoped_reply: bool,
}

impl SendTarget {
    fn exact_reply(id: &str, mut row: Value) -> Self {
        if row.is_null() {
            row = json!({"listener_id":id,"public_id":id});
        }
        Self {
            row,
            scoped_reply: true,
        }
    }
}

struct SendReceipt {
    value: Value,
    hub: String,
    scoped_signal_id: String,
}

pub(super) fn implicit_send(args: &Value, caller: Option<&Value>) -> bool {
    args["hub"].is_null()
        && args["in_reply_to"].is_null()
        && !string(args, "to").contains(':')
        && caller.is_none_or(|c| c["harness"] != "human")
}

// Alias history stores the original URL bytes, which older reservations hashed.
fn legacy_route_aliases(
    db: &crate::core::database::Connection,
    slot: &crate::core::transport::HubClient,
) -> Result<Vec<Value>, String> {
    if slot.endpoint() == LOCAL_HUB_URL {
        return Ok(Vec::new());
    }
    let mut aliases = db.query(
        "SELECT alias, route_url FROM local_hub_aliases WHERE hub_url <> ? AND route_url <> '' ORDER BY alias",
        &[json!(LOCAL_HUB_URL)],
    )?;
    aliases.retain(|row| {
        crate::core::primitives::canonical_hub_endpoint(string(row, "route_url")).as_deref()
            == Ok(slot.endpoint())
    });
    Ok(aliases)
}

// Persisted and wire dedup IDs include the resolved listener. On a miss (or an
// offline alias), probe using stored targets rather than consulting the directory.
fn sent_reservation(
    db: &crate::core::database::Connection,
    hub: &str,
    target: Option<&str>,
    now: u64,
    slot: &crate::core::transport::HubClient,
    scoped_key: impl Fn(&str, &str, &str) -> String,
) -> Result<Option<Value>, String> {
    let principal = string(&slot.identity, "principal_id");
    let aliases = std::cell::OnceCell::new();
    let find = |id: &str| {
        let lookup = |url| {
            db.query(
            "SELECT * FROM local_sent_idempotency WHERE hub=? AND dedup_id=? AND expires_at_ms>?",
            &[json!(hub), json!(scoped_key(principal, url, id)), json!(now)],
        ).map(|mut rows| rows.pop())
        };
        let endpoint = slot.endpoint();
        let raw = string(&slot.config, "url");
        if let Some(row) = lookup(endpoint)? {
            return Ok(Some(row));
        }
        if raw != endpoint {
            if let Some(row) = lookup(raw)? {
                return Ok(Some(row));
            }
        }
        for alias in aliases
            .get_or_init(|| legacy_route_aliases(db, slot))
            .as_ref()
            .map_err(Clone::clone)?
        {
            let route = string(alias, "route_url");
            if route != endpoint && route != raw {
                if let Some(row) = lookup(route)? {
                    return Ok(Some(row));
                }
            }
        }
        Ok::<_, String>(None)
    };
    if let Some(id) = target {
        if let Some(old) = find(id)? {
            return Ok(Some(old));
        }
    }
    let mut old = None;
    db.query_while(
        "SELECT DISTINCT to_listener_id FROM local_sent_idempotency WHERE hub=? AND expires_at_ms>? AND to_listener_id IS NOT ?",
        &[json!(hub), json!(now), json!(target)],
        |row| {
            old = find(string(&row, "to_listener_id"))?;
            if old.is_some() && target.is_some() {
                return Err("IDEMPOTENCY_KEY_CONFLICT: Different target".into());
            }
            Ok(old.is_none())
        },
    )?;
    Ok(old)
}

fn store_sent_receipt(
    c: &crate::core::database::Connection,
    slot: &crate::core::transport::HubClient,
    row: &Value,
    signal_id: &str,
    seq: u64,
    delivery_hint: Option<&str>,
    context: &OutboundSendContext,
) -> Result<(), String> {
    if slot.closed.load(Ordering::Acquire) {
        return Err(STALE_HUB.into());
    }
    // Keep the first known hint regardless of when sequence-only recovery settles.
    let changed = c.execute(
        "UPDATE local_sent_idempotency SET signal_id=?1,seq=?2,status='wake_accepted',delivery_hint=COALESCE(delivery_hint,?3),human_context=CASE WHEN ?5 THEN ?4 ELSE COALESCE(human_context,?4) END WHERE hub=?6 AND dedup_id=?7 AND signal_id=?8",
        &[json!(signal_id),json!(seq),json!(delivery_hint),json!(serde_json::to_string(context).map_err(|e| e.to_string())?),json!(context.reply_grant.is_some()),row["hub"].clone(),row["dedup_id"].clone(),row["signal_id"].clone()],
    )?;
    if changed == 0 {
        return Err("Sent reservation was replaced".into());
    }
    Ok(())
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(crate = "ureq::serde")]
enum ReplyGrantReceipt {
    NotIssued,
    Issued(i64),
}

// A recovered receipt has no sender binding or target display metadata. The
// historical human_context column now holds the pre-publication context for every caller.
#[derive(Debug, Serialize, Deserialize)]
#[serde(crate = "ureq::serde")]
struct OutboundSendContext {
    #[serde(default)]
    from_id: Option<String>,
    #[serde(default = "legacy_human_harness")]
    from_harness: Option<String>,
    #[serde(default)]
    from_listener_id: Option<String>,
    #[serde(default)]
    from_title: String,
    #[serde(default)]
    parent_seq: Option<i64>,
    #[serde(default)]
    scoped_reply: bool,
    #[serde(default)]
    only_me: bool,
    #[serde(default)]
    cross_principal: bool,
    #[serde(default)]
    reply_grant: Option<ReplyGrantReceipt>,
    host_name: String,
    target_harness: String,
    target_title: String,
    target_user: String,
}

fn legacy_human_harness() -> Option<String> {
    Some("human".into())
}

#[cfg(test)]
#[test]
fn outbound_context_preserves_legacy_human_default_and_explicit_unbound_null() {
    let mut saved = json!({"from_id":"c_1","host_name":"desk","target_harness":"fixture",
        "target_title":"Review","target_user":"alice"});
    let legacy: OutboundSendContext = serde_json::from_value(saved.clone()).unwrap();
    assert_eq!(legacy.from_harness.as_deref(), Some("human"));
    assert_eq!(legacy.from_id.as_deref(), Some("c_1"));
    assert!(legacy.from_listener_id.is_none());
    assert!(legacy.from_title.is_empty());
    saved["from_id"] = Value::Null;
    saved["from_harness"] = Value::Null;
    let unbound: OutboundSendContext = serde_json::from_value(saved).unwrap();
    assert!(unbound.from_harness.is_none());
    assert!(unbound.from_id.is_none());
    assert_eq!(
        serde_json::to_value(unbound).unwrap().get("from_harness"),
        Some(&Value::Null)
    );
}

impl OutboundSendContext {
    fn capture(
        access: &HubAccess,
        slot: &crate::core::transport::HubClient,
        caller: Option<&Value>,
        from_id: Option<String>,
        target: &Value,
    ) -> Result<Self, String> {
        let local_sender = from_id
            .as_deref()
            .map(|id| access.state.listener(&slot.name, id))
            .transpose()?
            .flatten();
        let from_harness = caller
            .and_then(|row| row["harness"].as_str())
            .map(str::to_owned);
        let from_listener_id = from_id
            .as_deref()
            .filter(|_| from_harness.as_deref().is_some_and(|h| h != "human"))
            .map(|id| {
                local_sender
                    .as_ref()
                    .and_then(|row| row["public_id"].as_str())
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        crate::core::identity::public_listener_id(
                            string(&slot.identity, "owner_user"),
                            id,
                        )
                    })
            });
        let from_title = if let Some(caller) = caller {
            access
                .state
                .custom_title(string(caller, "harness"), string(caller, "session_id"))?
                .or_else(|| {
                    local_sender
                        .as_ref()
                        .and_then(|row| row["title"].as_str())
                        .filter(|title| !title.is_empty())
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| string(caller, "title").to_owned())
        } else {
            String::new()
        };
        let human_scope = (from_harness.as_deref() == Some("human"))
            .then(|| {
                slot.cached_directory()
                    .into_iter()
                    .find(|row| super::super::projection::own_inbox(slot, row))
            })
            .flatten();
        Ok(Self {
            from_id,
            from_harness,
            from_listener_id,
            from_title,
            parent_seq: None,
            scoped_reply: false,
            only_me: configured_auth_mode(&slot.config) == Some("oidc")
                && human_scope
                    .as_ref()
                    .or(local_sender.as_ref())
                    .is_some_and(|row| row["scope"] == "self"),
            cross_principal: configured_auth_mode(&slot.config) == Some("oidc")
                && !string(target, "principal_id").is_empty()
                && !crate::core::auth::principal_matches(
                    string(target, "principal_id"),
                    &slot.identity,
                ),
            reply_grant: None,
            target_user: string(target, "owner_user").into(),
            target_harness: string(target, "harness").into(),
            target_title: string(target, "title").into(),
            host_name: access.host_name.current(),
        })
    }
}

fn local_reply_parent(
    db: &crate::core::database::Connection,
    slot: &crate::core::transport::HubClient,
    node: &str,
    parent: &str,
    canonical_sender: &str,
    (exact_seq, before_seq): (Option<i64>, Option<u64>),
) -> Result<Option<Value>, String> {
    let hub = &slot.name;
    let mut rows = db.query("SELECT s.hub,s.listener_id,s.signal_id,s.seq,s.hub_url,s.principal_id,s.from_listener_id,l.hub_url AS target_hub_url,l.principal_id AS target_principal_id,l.status AS target_status FROM local_signals s JOIN local_listeners l ON s.hub=l.hub AND s.listener_id=l.listener_id WHERE s.hub=?1 AND s.listener_id=?2 AND s.signal_id=?3 AND (?4 IS NULL OR s.seq=?4) AND (?5 IS NULL OR s.seq<?5)", &[json!(hub),json!(node),json!(parent),json!(exact_seq),json!(before_seq)])?.into_iter().filter(|row| {
        crate::core::state::joined_signal_is_current(row)
            && slot.matches_endpoint(string(row, "hub_url"))
            && crate::core::auth::principal_matches(string(row, "principal_id"), &slot.identity)
            && super::super::projection::sender_route(hub, row["from_listener_id"].as_str())
                .as_deref()
                == Some(canonical_sender)
    });
    let row = rows.next();
    if rows.next().is_some() {
        return Err("INVALID_INPUT: Ambiguous reply parent ID across publications".into());
    }
    Ok(row)
}

impl HubAccess {
    fn resolve_send_target(
        &self,
        hub: &str,
        to: &str,
        fallback: Option<&str>,
        reserved_target: Option<&str>,
        exact_reply: bool,
    ) -> Result<SendTarget, String> {
        let slot = self.slot(hub)?;
        let mut directory = slot.directory()?;
        if fallback.is_some() {
            directory.retain(|row| {
                crate::core::lease::evaluate_node_lease(row, slot.server_now()) == "ACTIVE"
            });
        }
        let alias = crate::core::identity::readable_alias(to);
        let canonical_target = if to.starts_with('@') || alias.is_some() {
            None
        } else {
            Some(crate::core::identity::canonical_node_id(to)?)
        };
        let handle = to.strip_prefix('@');
        let own_handle = handle.is_some_and(|handle| {
            handle.eq_ignore_ascii_case("self")
                || handle.eq_ignore_ascii_case(string(&slot.identity, "owner_user"))
        });
        if fallback.is_none()
            && reserved_target.is_none()
            && own_handle
            && !directory.iter().any(|row| {
                row["harness"] == "human"
                    && crate::core::auth::principal_ids_equal(
                        string(row, "principal_id"),
                        string(&slot.identity, "principal_id"),
                    )
            })
        {
            let disabled =
                crate::core::registration::local_node(&self.state, slot, "human", "default")?
                    .is_some_and(|row| row["status"] == "UNLISTENED");
            if !disabled {
                crate::core::registration::register_automatic_human_with_host_name(
                    &self.state,
                    slot,
                    &self.host_id,
                    &self.host_name,
                    &json!({"about":"Human receiver"}),
                    &json!({"harness":"human","session_id":"default","cwd":"","title":"Human"}),
                )?;
                directory = slot.directory()?;
            }
        }
        let mut matches: Vec<Value> = if let Some(handle) = handle {
            let rank = |row: &Value| {
                crate::core::identity::match_human_handle(
                    handle,
                    row,
                    crate::core::auth::principal_matches(
                        string(row, "principal_id"),
                        &slot.identity,
                    ),
                )
            };
            let best = directory.iter().filter_map(rank).max();
            directory
                .into_iter()
                .filter(|row| best.is_some() && rank(row) == best)
                .collect()
        } else if let Some((user, harness, prefix)) = alias {
            let address = NodeAddress::Alias(user, harness, prefix);
            let mut found: Vec<_> = directory
                .into_iter()
                .filter(|row| {
                    // Alias parity is independent of the reserved target's lease.
                    (reserved_target == row["listener_id"].as_str()
                        || matches!(
                            crate::core::lease::evaluate_node_lease(row, slot.server_now()),
                            "ACTIVE" | "DISCONNECTED_RETAINED"
                        ))
                        && address.matches(row, false)
                        && target_visible(
                            row,
                            crate::core::auth::principal_matches(
                                string(row, "principal_id"),
                                &slot.identity,
                            ),
                        )
                })
                .collect();
            // Bare harness aliases prefer the caller's principal; ambiguity within
            // that chosen scope still requires a full canonical ID.
            if harness.is_none()
                && found.iter().any(|row| {
                    string(row, "harness") == user
                        && crate::core::auth::principal_ids_equal(
                            string(row, "principal_id"),
                            string(&slot.identity, "principal_id"),
                        )
                })
            {
                found.retain(|row| {
                    string(row, "harness") == user
                        && crate::core::auth::principal_ids_equal(
                            string(row, "principal_id"),
                            string(&slot.identity, "principal_id"),
                        )
                });
            }
            let exact = |row: &Value| address.exact_legacy_match(string(row, "listener_id"));
            if found.iter().any(exact) {
                found.retain(exact);
            }
            found
        } else {
            directory
                .into_iter()
                .filter(|row| Some(string(row, "listener_id")) == canonical_target.as_deref())
                .collect()
        };
        if matches.is_empty() {
            if let Some(error) = fallback {
                return Err(error.to_owned());
            }
            if let Some(id) = canonical_target.as_deref() {
                if exact_reply {
                    return if slot.supports_scoped_reply_grant() {
                        Ok(SendTarget::exact_reply(id, Value::Null))
                    } else {
                        Err(
                            "FORBIDDEN_TARGET_SCOPE: Hub does not support thread-scoped replies"
                                .into(),
                        )
                    };
                }
                match slot.kv_get(id) {
                    Ok(Some((row, _))) => matches.push(row),
                    Ok(None) => {}
                    Err(error) if legacy_code(&error) == Some(ErrorCode::Forbidden) => {
                        return Err("FORBIDDEN_TARGET_SCOPE: Target is private".into())
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        if handle.is_some() && matches.len() > 1 {
            let now = slot.server_now();
            let is_live = |row: &Value| {
                matches!(
                    crate::core::lease::evaluate_node_lease(row, now),
                    "ACTIVE" | "DISCONNECTED_RETAINED"
                )
            };
            if matches.iter().any(is_live) {
                matches.retain(is_live);
            }
        }
        if matches.len() > 1 {
            if handle.is_none() {
                return Err("INVALID_INPUT: Ambiguous target; use full listener_id".into());
            }
            let principal = string(&matches[0], "principal_id");
            if matches.iter().any(|row| {
                !crate::core::auth::principal_ids_equal(principal, string(row, "principal_id"))
            }) {
                return Err("INVALID_INPUT: Ambiguous target; use full listener_id".into());
            }
            let preferred =
                crate::core::registration::local_node_id(&self.state, slot, "human", "default")?;
            matches.sort_by_key(|row| row["listener_id"] != preferred);
        }
        let target = matches.into_iter().next();
        if reserved_target
            .is_some_and(|id| target.as_ref().is_none_or(|row| row["listener_id"] != id))
        {
            return Err("IDEMPOTENCY_KEY_CONFLICT: Different target".into());
        }
        target
            .map(|row| SendTarget {
                row,
                scoped_reply: false,
            })
            .ok_or_else(|| "LISTENER_NOT_FOUND: Target listener does not exist".into())
    }

    fn admit_send(
        &self,
        hub: &str,
        target: &SendTarget,
        sender: Option<SendCaller<'_>>,
    ) -> Result<Option<String>, ToolError> {
        let slot = self.slot(hub)?;
        let scoped_reply = target.scoped_reply;
        let target = &target.row;
        let own_principal =
            crate::core::auth::principal_matches(string(target, "principal_id"), &slot.identity);
        if !scoped_reply {
            if !target_visible(target, own_principal) {
                return Err("FORBIDDEN_TARGET_SCOPE: Target is private".into());
            }
            if target["harness"] == "human" && target["human_paused"] == true {
                return Err("LISTENER_NOT_FOUND: Human inbox is paused".into());
            }
            match crate::core::lease::evaluate_node_lease(target, slot.server_now()) {
                "UNLISTENED" => {
                    return Err("LISTENER_NOT_FOUND: Target listener was revoked".into())
                }
                "EXPIRED" => return Err("LISTENER_EXPIRED: Target listener expired".into()),
                _ => {}
            }
        }
        let canonical = string(target, "listener_id");
        let caller = sender.map(|sender| sender.identity);
        let mut from_id = caller
            .map(|caller| {
                crate::core::registration::local_node_id(
                    &self.state,
                    slot,
                    string(caller, "harness"),
                    string(caller, "session_id"),
                )
            })
            .transpose()?;
        if from_id.as_deref() == Some(canonical)
            || caller.is_some_and(|caller| {
                own_principal
                    && caller["harness"] == target["harness"]
                    && caller["session_id"] == target["session_id"]
            })
        {
            return Err("SELF_SEND_FORBIDDEN: Cannot send to your own session".into());
        }
        if scoped_reply {
            // Verify self-send above even for an unbound caller, but never
            // claim its computed ID as a return route before enrollment.
            return match caller {
                Some(caller) if caller["harness"] != "human" => {
                    crate::core::registration::local_node(
                        &self.state,
                        slot,
                        string(caller, "harness"),
                        string(caller, "session_id"),
                    )
                    .map(|row| row.and_then(|row| row["listener_id"].as_str().map(str::to_owned)))
                    .map_err(Into::into)
                }
                _ => Ok(from_id),
            };
        }
        if let Some(caller) = caller.filter(|c| {
            !string(c, "harness").is_empty()
                && c["harness"] != "human"
                && !string(c, "session_id").is_empty()
        }) {
            if crate::core::registration::local_node(
                &self.state,
                slot,
                string(caller, "harness"),
                string(caller, "session_id"),
            )?
            .is_none()
            {
                // A permissive lookup can identify a closed session, but only a live
                // resolution of the same sender can authorize implicit enrollment.
                let meta = sender
                    .and_then(|sender| sender.mcp_meta)
                    .ok_or("BINDING_REQUIRED: Open caller resolution is required for enrollment")?;
                let mut caller = self
                    .caller_until(meta, true, Instant::now() + Duration::from_millis(1500))?
                    .filter(|open| {
                        open["harness"] == caller["harness"]
                            && open["session_id"] == caller["session_id"]
                    })
                    .ok_or("BINDING_REQUIRED: Caller session changed before enrollment")?;
                let title = string(&caller, "title")
                    .trim()
                    .chars()
                    .take(500)
                    .collect::<String>();
                caller["title"] = json!(if title.is_empty() {
                    "Agent session"
                } else {
                    &title
                });
                let binding = self.listen(hub, &json!({"about":caller["title"]}), &caller)?;
                // Enrollment can recover a legacy identity rather than the computed ID.
                from_id = Some(string(&binding, "canonical_listener_id").to_owned());
            }
        }
        Ok(from_id)
    }

    /// The UI action boundary supplies Human authority directly, never through MCP metadata.
    pub(in crate::core::daemon) fn send_from(
        &self,
        default: &str,
        args: &Value,
        caller: Option<Value>,
        mode: SendMode,
    ) -> Result<Value, String> {
        self.send_with_caller(
            default,
            args,
            mode,
            caller.as_ref().map(|identity| SendCaller {
                identity,
                mcp_meta: None,
            }),
        )
        .map(|mut receipt| {
            receipt.value["hub"] = json!(receipt.hub);
            receipt.value["scoped_signal_id"] = json!(receipt.scoped_signal_id);
            receipt.value
        })
        .map_err(|error| error.to_string())
    }

    pub(super) fn send_from_mcp(
        &self,
        default: &str,
        args: &Value,
        caller: Option<&Value>,
        meta: &Value,
    ) -> Result<Value, ToolError> {
        self.send_with_caller(
            default,
            args,
            SendMode::Publish,
            caller.map(|identity| SendCaller {
                identity,
                mcp_meta: Some(meta),
            }),
        )
        .map(|receipt| receipt.value)
    }

    fn send_with_caller(
        &self,
        default: &str,
        args: &Value,
        mode: SendMode,
        sender: Option<SendCaller<'_>>,
    ) -> Result<SendReceipt, ToolError> {
        let caller = sender.map(|sender| sender.identity);
        let human = caller.filter(|c| c["harness"] == "human");
        let message = sanitize_message(
            args["message"]
                .as_str()
                .ok_or("INVALID_INPUT: message is required")?,
        )?;
        let raw = string(args, "to");
        if raw.is_empty() {
            return Err("INVALID_INPUT: to is required".into());
        }
        let (hub, to) = split_scoped_id(raw).unwrap_or((default, raw));
        if args["hub"].is_string() && hub != default {
            return Err("INVALID_INPUT: Conflicting hub prefixes".into());
        }
        let mut qualifier = QualifierResolution::Unknown;
        let reply = args["in_reply_to"]
            .as_str()
            .map(|id| {
                if let Some(prefix) = reference_qualifier(id.strip_prefix("signal/").unwrap_or(id)) {
                    let (_, configs, _) = self.hub_projection_config();
                    qualifier = self.reference_hub(prefix, &configs)?;
                }
                if matches!(qualifier, QualifierResolution::StaleHistorical) {
                    return Err("INVALID_INPUT: Reply belongs to another Hub".into());
                }
                signal_reference(id, |_| qualifier.recognized())
                .ok_or_else(|| "INVALID_INPUT: in_reply_to must contain 1..128 UTF-8 bytes after removing the Hub prefix".to_owned())
            })
            .transpose()?;
        let reply_hub = reply.and_then(|(name, _)| qualifier.resolved_name().or(name));
        if reply_hub.is_some_and(|name| name != hub) {
            return Err("INVALID_INPUT: Reply belongs to another Hub".into());
        }
        let reply_to = json!(reply.map(|(_, id)| id));
        // Explicit publication selectors are part of the retry intent. Keep the
        // legacy hash for reservations made without one.
        let parent_seq = args["parent_seq"].as_i64();
        let request_hash = match parent_seq {
            Some(seq) => hash(&json!([message, reply_to, seq]).to_string()),
            None => hash(&json!([message, reply_to]).to_string()),
        };
        let requested_key = args["idempotency_key"].as_str();
        let key = requested_key
            .map(str::to_owned)
            .unwrap_or_else(random_uuid_v4);
        let host = self.host_id.as_str();
        let harness = caller.map_or("unbound", |c| string(c, "harness"));
        let session = caller.map_or("default", |c| string(c, "session_id"));
        let scoped_key = |principal: &str, url: &str, canonical: &str| {
            hash(&json!([principal, host, harness, session, url, canonical, key]).to_string())
        };
        let dedup_id = |slot: &crate::core::transport::HubClient, canonical: &str| {
            scoped_key(
                string(&slot.identity, "principal_id"),
                slot.endpoint(),
                canonical,
            )
        };
        let check_payload = |row: &Value, hub: &str| {
            if row["request_hash"] != request_hash || reply_hub.is_some_and(|name| name != hub) {
                Err("IDEMPOTENCY_KEY_CONFLICT: Different payload".to_string())
            } else {
                Ok(())
            }
        };
        let reserved = |db: &crate::core::database::Connection,
                        hub: &str,
                        target: Option<&str>,
                        now|
         -> Result<Option<Value>, String> {
            if requested_key.is_none() {
                return Ok(None);
            }
            let slot = self.slot(hub)?;
            let old = sent_reservation(db, hub, target, now, slot, scoped_key)?;
            if let Some(row) = &old {
                check_payload(row, hub)?;
            }
            Ok(old)
        };
        let id = match NodeAddress::parse(to) {
            Some(NodeAddress::Canonical(id)) => Some(id),
            _ => None,
        };
        let guard_fallback = |db: &crate::core::database::Connection, error: &str, now| {
            if reserved(db, hub, id.as_deref(), now)?.is_some() {
                Err(error.to_owned())
            } else {
                Ok(())
            }
        };
        let implicit_default =
            hub != "local" && hub == self.config.default_hub && implicit_send(args, caller);
        let local_slot = self.slot("local").ok().filter(|slot| {
            implicit_default
                && slot.local.is_some()
                && !slot.closed.load(Ordering::Acquire)
                && slot.connection_status() == "connected"
        });
        // The logical route, not the eventual local target, owns a fallback retry.
        // Use the endpoint, not the editable Hub alias, as the logical target.
        let route_slot = (implicit_default && requested_key.is_some())
            .then(|| self.slot(hub))
            .transpose()?;
        let fallback_key = route_slot.map(|slot| {
            let endpoint = slot.endpoint();
            scoped_key(string(&slot.identity, "principal_id"), endpoint, endpoint)
        });
        let legacy_principals = std::cell::OnceCell::new();
        let local_reservation = |db: &crate::core::database::Connection, now| {
            let Some((slot, key)) = route_slot.zip(fallback_key.as_ref()) else {
                return Ok(None);
            };
            let lookup = |key: &str| {
                db.query(
                    "SELECT * FROM local_sent_idempotency WHERE fallback_key=? AND expires_at_ms>?",
                    &[json!(key), json!(now)],
                )
                .map(|mut rows| rows.pop())
            };
            let mut old = lookup(key)?;
            let principal = string(&slot.identity, "principal_id");
            let raw = string(&slot.config, "url");
            let canonical = slot.endpoint();
            if old.is_none() && canonical != raw {
                old = lookup(&scoped_key(principal, raw, raw))?;
                if old.is_none() {
                    old = lookup(&scoped_key(principal, raw, hub))?;
                }
            }
            if old.is_none() {
                old = lookup(&dedup_id(slot, hub))?;
            }
            if old.is_none() {
                for row in legacy_route_aliases(db, slot)? {
                    let route = string(&row, "route_url");
                    let alias = string(&row, "alias");
                    old = lookup(&dedup_id(slot, alias))?;
                    if old.is_none() {
                        old = lookup(&scoped_key(principal, route, alias))?;
                        if old.is_none() {
                            old = lookup(&scoped_key(principal, route, route))?;
                        }
                    }
                    if old.is_some() {
                        break;
                    }
                }
            }
            if old.is_none() {
                db.query_while(
                    "SELECT * FROM local_sent_idempotency WHERE hub='local' AND fallback_key IS NULL AND expires_at_ms>?",
                    &[json!(now)],
                    |row| {
                        let principals = legacy_principals.get_or_init(|| -> Result<Vec<Value>, String> {
                            if let Some(slot) = local_slot {
                                return Ok(vec![slot.identity.clone()]);
                            }
                            // Disabling a slot removes its client, not its local:// send history.
                            // Retained principals can fence publication, never authorize a replay.
                            let user = self.config.effective_user("local")?;
                            db.query("SELECT DISTINCT principal_id FROM local_listeners WHERE hub='local' AND hub_url=? UNION SELECT ? AS principal_id", &[json!(LOCAL_HUB_URL), crate::core::identity::principal(&user)["principal_id"].clone()])
                        }).as_ref().map_err(Clone::clone)?;
                        if principals.iter().any(|identity| scoped_key(string(identity, "principal_id"), LOCAL_HUB_URL, string(&row, "to_listener_id")) == row["dedup_id"]) {
                            if local_slot.is_none() {
                                return Err("HUB_UNAVAILABLE: Original local reservation cannot be verified while the local Hub is unavailable".into());
                            }
                            old = Some(row);
                        }
                        Ok(old.is_none())
                    },
                )?;
            }
            if let Some(row) = &old {
                check_payload(row, "local")?;
            }
            Ok::<_, String>(old)
        };
        let fallback_dedup =
            |route: &str, physical: String| hash(&json!([route, physical]).to_string());
        let exact_reply = reply_to.is_string() && id.is_some();
        let exact_target = |slot: &crate::core::transport::HubClient, id: &str| {
            let row = slot
                .cached_directory()
                .into_iter()
                .find(|row| row["listener_id"] == id)
                .unwrap_or(Value::Null);
            SendTarget::exact_reply(id, row)
        };
        let prepare = |hub: &str, error: Option<&str>| {
            let slot = self.slot(hub)?;
            let target = match id.as_deref() {
                Some(id)
                    if exact_reply
                        && human.is_some()
                        && slot.supports_scoped_reply_grant()
                        && configured_auth_mode(&slot.config) == Some("oidc") =>
                {
                    exact_target(slot, id)
                }
                _ => self.resolve_send_target(hub, to, error, None, exact_reply)?,
            };
            let from_id = self.admit_send(hub, &target, sender)?;
            Ok::<_, ToolError>((target, from_id))
        };
        let local = if fallback_key.is_some() {
            self.state.db.read(|db| local_reservation(db, now_ms()))?
        } else {
            None
        };
        let direct_reservation = |db: &crate::core::database::Connection, now| {
            if requested_key.is_some() && self.slot(hub).is_ok_and(|slot| slot.auth_valid()) {
                reserved(db, hub, id.as_deref(), now)
            } else {
                Ok(None)
            }
        };
        let direct = if local.is_none() && requested_key.is_some() {
            self.state.db.read(|db| direct_reservation(db, now_ms()))?
        } else {
            None
        };
        // Reconciliation is a receipt lookup, never permission to reserve or publish.
        // Only the submitted route on this exact authority can prove the intent.
        const UNKNOWN: &str =
            "Send outcome unknown. Check Activity or edit the draft to send a new message.";
        let (mut reservation, prepared) = if mode == SendMode::ReconcileOnly {
            let slot = self.slot(hub)?;
            let row = direct
                .filter(|row| {
                    row["fallback_to"] == to
                        && row["dedup_id"] == dedup_id(slot, string(row, "to_listener_id"))
                        && row["fallback_public_id"].is_string()
                        && valid_raw_id(string(row, "signal_id"))
                })
                .ok_or(UNKNOWN)?;
            (row, None)
        } else if let Some(row) = local.or(direct) {
            (row, None)
        } else {
            let preparation = (|| {
                let (route, prepared, fallback_error) = match prepare(hub, None) {
                    Ok(prepared) => (hub, prepared, None),
                    Err(ToolError::Legacy(error))
                        if local_slot.is_some()
                            && legacy_code(&error) == Some(ErrorCode::HubUnavailable) =>
                    {
                        self.state
                            .db
                            .read(|db| guard_fallback(db, &error, now_ms()))?;
                        ("local", prepare("local", Some(&error))?, Some(error))
                    }
                    Err(error) => return Err(error),
                };
                // Host-name updates take the host-name lock before the database lock.
                let mut context = OutboundSendContext::capture(
                    self,
                    self.slot(route)?,
                    caller,
                    prepared.1.clone(),
                    &prepared.0.row,
                )?;
                context.scoped_reply = prepared.0.scoped_reply;
                context.parent_seq = parent_seq;
                Ok((route, prepared, fallback_error, context))
            })();
            self.state.db.transaction(|c| {
                let now = now_ms();
                // Preparation can race publication or retirement. An existing
                // reservation owns the outcome, even if preparation failed.
                if let Some(old) = local_reservation(c, now)? {
                    return Ok(Ok((old, None)));
                }
                if let Some(old) = direct_reservation(c, now)? {
                    return Ok(Ok((old, None)));
                }
                let (hub, prepared, fallback_error, mut context) = match preparation {
                    Ok(prepared) => prepared,
                    Err(error) => return Ok(Err(error)),
                };
                let slot = self.slot(hub)?;
                if slot.closed.load(Ordering::Acquire) {
                    return Err(STALE_HUB.into());
                }
                if let Some(error) = &fallback_error {
                    guard_fallback(c, error, now)?;
                }
                c.execute("DELETE FROM local_sent_idempotency WHERE expires_at_ms<=?", &[json!(now)])?;
                let canonical = string(&prepared.0.row, "listener_id");
                if let Some((from_id, parent)) = human.and(context.from_id.as_deref()).zip(reply_to.as_str())
                    .filter(|_| !context.scoped_reply || parent_seq.is_some())
                {
                    context.parent_seq = local_reply_parent(c, slot, from_id, parent, canonical, (parent_seq, None))?
                        .and_then(|row| row["seq"].as_i64());
                    if parent_seq.is_some() && context.parent_seq.is_none() {
                        return Err("STALE_GENERATION: Reply parent no longer available".into());
                    }
                }
                let context = serde_json::to_string(&context).map_err(|e| e.to_string())?;
                let origin = fallback_key.as_ref().filter(|_| fallback_error.is_some());
                let physical = dedup_id(slot, canonical);
                let dedup = match origin {
                    Some(route) => fallback_dedup(route, physical),
                    None => physical,
                };
                let id = format!("sig_{}", random_uuid_v4().replace('-', ""));
                let expires = now + 1_800_000;
                let route_key = origin.cloned().or_else(|| (hub == "local").then(|| format!("direct:{dedup}")));
                // Keep the submitted spelling and receipt address independently of
                // the fallback route key, for replay after target retirement.
                c.execute("INSERT INTO local_sent_idempotency(hub,dedup_id,request_hash,signal_id,to_listener_id,status,expires_at_iso,expires_at_ms,fallback_key,fallback_to,fallback_public_id,human_context) VALUES(?,?,?,?,?,'PENDING_PUBLISH',?,?,?,?,?,?)", &[json!(hub),json!(dedup),json!(request_hash),json!(id),json!(canonical),json!(iso(expires)),json!(expires),json!(route_key),json!(to),prepared.0.row["public_id"].clone(),json!(context)])?;
                let row = c.query("SELECT * FROM local_sent_idempotency WHERE hub=? AND dedup_id=?", &[json!(hub), json!(dedup)])?.pop().ok_or("Sent reservation missing")?;
                Ok(Ok((row, Some(prepared))))
            })??
        };
        let from_fallback = string(&reservation, "hub") != hub;
        let fallback_authority = local_slot.filter(|slot| {
            reservation["fallback_key"].is_null()
                || fallback_dedup(
                    string(&reservation, "fallback_key"),
                    dedup_id(slot, string(&reservation, "to_listener_id")),
                ) == reservation["dedup_id"]
        });
        let reserved_hub = string(&reservation, "hub");
        let reserved_target = string(&reservation, "to_listener_id");
        let same_target = reservation["fallback_to"] == to
            || reservation["fallback_public_id"] == to
            || id.as_deref() == Some(reserved_target);
        let authority_unavailable =
            prepared.is_none() && from_fallback && fallback_authority.is_none();
        let verified_alias = if prepared.is_none() && !same_target {
            // Validate a new spelling before any settlement, but do not require
            // the reserved recipient to still admit new publications.
            if authority_unavailable || id.is_some() {
                return Err("IDEMPOTENCY_KEY_CONFLICT: Different target".into());
            }
            Some(self.resolve_send_target(reserved_hub, to, None, Some(reserved_target), false)?)
        } else {
            None
        };
        if authority_unavailable && reservation["status"] == "PENDING_PUBLISH" {
            return Err("HUB_UNAVAILABLE: Local fallback publication is still pending".into());
        }
        let outbound_context = |slot: &crate::core::transport::HubClient,
                                row: &Value,
                                prepared: Option<(&Value, Option<String>)>|
         -> Result<OutboundSendContext, String> {
            if let Some(context) = row["human_context"].as_str() {
                return serde_json::from_str(context).map_err(|e| e.to_string());
            }
            // Legacy pending reservations may lack context. Retry ownership is
            // already bound to the caller; do not infer authorship from a receipt.
            if let Some((target, from_id)) = prepared {
                return OutboundSendContext::capture(self, slot, caller, from_id, target);
            }
            let target = slot
                .cached_directory()
                .into_iter()
                .find(|target| target["listener_id"] == row["to_listener_id"])
                .unwrap_or(Value::Null);
            let from_id = caller
                .map(|caller| {
                    crate::core::registration::local_node_id(
                        &self.state,
                        slot,
                        string(caller, "harness"),
                        string(caller, "session_id"),
                    )
                })
                .transpose()?;
            OutboundSendContext::capture(self, slot, caller, from_id, &target)
        };
        let settle = |slot: &crate::core::transport::HubClient,
                      reservation: &Value,
                      signal_id: &str,
                      seq: u64,
                      context: &OutboundSendContext,
                      published: Option<&Value>| {
            let hub = string(reservation, "hub");
            let canonical = string(reservation, "to_listener_id");
            self.state.db.transaction(|c| {
                let delivery_hint = published.and_then(|result| result["delivery_hint"].as_str());
                store_sent_receipt(c, slot, reservation, signal_id, seq, delivery_hint, context)?;
                let public_id = reservation["fallback_public_id"].as_str().unwrap_or(canonical);
                let parent_seq = context.parent_seq.or_else(|| published?["parent_seq"].as_i64());
                crate::core::state::record_outbound_activity(c, &json!({
                    "hub":hub,"hub_url":slot.endpoint(),"principal_id":slot.identity["principal_id"],
                    "signal_id":signal_id,"seq":seq,"listener_id":canonical,"target_public_id":public_id,
                    "target_user":context.target_user,"target_harness":context.target_harness,"target_title":context.target_title,
                    "from_user":slot.identity["owner_user"],"from_host_name":context.host_name,"from_harness":context.from_harness,
                    "from_listener_id":context.from_listener_id,"from_title":context.from_title,
                    "message":message,"in_reply_to":reply_to,"parent_seq":parent_seq,"created_at":iso(now_ms()),
                    "delivery_hint":delivery_hint,
                }))?;
                if let Some(((from_id, parent), parent_seq)) = human.and(context.from_id.as_deref()).zip(reply_to.as_str()).zip(parent_seq) {
                    if let Some(row) = local_reply_parent(c, slot, from_id, parent, canonical, (Some(parent_seq), None))? {
                        if let Some(remote) = published.filter(|r| r["parent_seq"] == parent_seq) {
                            crate::core::state::apply_hub_ack(c, &row, &json!({"seq":parent_seq,"signal_id":parent,"acked_at_ms":remote["acked_at_ms"]}))?;
                        } else if let Some(at) = published.map_or_else(|| Some(now_ms() as i64), human_reply_read_time) {
                            // An explicit reply is local read intent even when the Hub had no live parent.
                            crate::core::state::mark_signal_acknowledged(c, &row, &json!(at))?;
                        }
                        crate::core::state::reconcile_wake_retry(c, hub, from_id)?;
                    }
                }
                Ok(())
            })
        };
        const HISTORY_WARNING: &str = "Message sent; local sent history could not be refreshed";
        let mut maintenance_warning = None;
        // A pre-context committed reservation can prove the reply but cannot
        // reconstruct the original outbound Activity record.
        let legacy_parent = human.zip(reply_to.as_str()).filter(|_| {
            reservation["status"] == "wake_accepted" && reservation["human_context"].is_null()
        });
        if prepared.is_none() && reservation["status"] == "PENDING_PUBLISH" {
            let slot = self.slot(string(&reservation, "hub"))?;
            let signal_id = string(&reservation, "signal_id");
            if let Some(seq) = slot.sent_sequence(signal_id)? {
                // sent_receipt proves publication but carries no read timestamp or delivery hint.
                if reservation["expires_at_ms"]
                    .as_u64()
                    .is_none_or(|expiry| expiry <= now_ms())
                {
                    return Err(UNKNOWN.into());
                }
                if outbound_context(slot, &reservation, None)
                    .and_then(|context| settle(slot, &reservation, signal_id, seq, &context, None))
                    .is_err()
                {
                    maintenance_warning = Some(HISTORY_WARNING);
                }
                reservation["seq"] = json!(seq);
                reservation["status"] = json!("wake_accepted");
            }
        }
        let hub = string(&reservation, "hub");
        let receipt = |public_id: &str,
                       signal_id: &str,
                       seq: u64,
                       warning: Option<&str>,
                       publication: &Value,
                       context: Option<&OutboundSendContext>| {
            let mut value = json!({
                "ok": true, "signal_id": self.scoped_signal(hub, signal_id), "seq": seq,
                "to": self.scoped(hub, public_id), "status": "wake_accepted", "held_reason": null,
                "expires_at": reservation["expires_at_iso"], "maintenance_warning": warning
            });
            if let Some(hint) = publication["delivery_hint"].as_str() {
                value["delivery_hint"] = json!(hint);
            }
            if let Some((context, grant)) =
                context.and_then(|context| Some((context, context.reply_grant.as_ref()?)))
            {
                let issued = match grant {
                    ReplyGrantReceipt::NotIssued => false,
                    ReplyGrantReceipt::Issued(expires) => {
                        value["reply_grant_expires_at_ms"] = json!(expires);
                        true
                    }
                };
                if context.only_me && (context.cross_principal || issued) {
                    let warning = crate::core::mcp_protocol::only_me_send_warning(issued);
                    value["warnings"] = json!([warning]);
                    value["warning"] = json!(warning);
                }
            }
            if self.record_directory_reference(hub, public_id).is_err() {
                add_warning(
                    &mut value,
                    "maintenance_warning",
                    "Message sent; directory history could not be updated",
                );
            }
            SendReceipt {
                value,
                hub: hub.to_owned(),
                scoped_signal_id: format_signal_reference(hub, signal_id, true),
            }
        };
        let pending = reservation["status"] == "PENDING_PUBLISH";
        if mode == SendMode::ReconcileOnly {
            // sent_sequence can return None (including on older Hubs), or the
            // reservation may expire during that RPC. Neither permits a send.
            let slot = self.slot(hub)?;
            if reservation["status"] != "wake_accepted"
                || !slot.auth_valid()
                || slot.closed.load(Ordering::Acquire)
                || reservation["expires_at_ms"]
                    .as_u64()
                    .is_none_or(|expiry| expiry <= now_ms())
            {
                return Err(UNKNOWN.into());
            }
        }
        if !pending {
            let (signal_id, seq) = publication_receipt(&reservation, None)?;
            let slot = if authority_unavailable {
                if !reservation["fallback_public_id"].is_string() {
                    return Err("HUB_UNAVAILABLE: Original local receipt cannot be verified".into());
                }
                None
            } else {
                let slot = self.slot(hub)?;
                if !slot.auth_valid() {
                    return Err("UNAUTHORIZED: Hub requires authentication".into());
                }
                Some(slot)
            };
            let canonical = string(&reservation, "to_listener_id");
            let retained_target = if reservation["fallback_public_id"].is_null()
                && verified_alias.is_none()
                && !authority_unavailable
            {
                // Older reservations did not store the public address. Prefer
                // its retained spelling, but never reject a proven receipt over it.
                self.resolve_send_target(hub, to, None, Some(canonical), false)
                    .ok()
            } else {
                None
            };
            let public_id = reservation["fallback_public_id"]
                .as_str()
                .or_else(|| {
                    verified_alias
                        .as_ref()
                        .or(retained_target.as_ref())
                        .and_then(|target| target.row["public_id"].as_str())
                })
                .unwrap_or(canonical);
            if let Some(((caller, parent), slot)) = legacy_parent.zip(slot) {
                let settled = crate::core::registration::local_node_id(
                    &self.state,
                    slot,
                    "human",
                    string(caller, "session_id"),
                )
                .and_then(|node| {
                    self.state.db.transaction(|c| {
                        if slot.closed.load(Ordering::Acquire) {
                            return Err(STALE_HUB.into());
                        }
                        if let Some(row) = local_reply_parent(
                            c,
                            slot,
                            &node,
                            parent,
                            canonical,
                            (parent_seq, Some(seq)),
                        )? {
                            crate::core::state::mark_signal_acknowledged(
                                c,
                                &row,
                                &json!(now_ms()),
                            )?;
                            crate::core::state::reconcile_wake_retry(c, &slot.name, &node)?;
                        }
                        Ok(())
                    })
                });
                if settled.is_err() {
                    maintenance_warning = Some(HISTORY_WARNING);
                }
            }
            let context = reservation["human_context"]
                .as_str()
                .and_then(|stored| serde_json::from_str(stored).ok());
            return Ok(receipt(
                public_id,
                &signal_id,
                seq,
                maintenance_warning,
                &reservation,
                context.as_ref(),
            ));
        }
        let slot = self.slot(hub)?;
        let (target, from_id) = match prepared {
            Some(prepared) => prepared,
            None => {
                let context = reservation["human_context"]
                    .as_str()
                    .map(serde_json::from_str::<OutboundSendContext>)
                    .transpose()
                    .map_err(|e| e.to_string())?;
                let canonical = string(&reservation, "to_listener_id");
                if let Some(context) = context.filter(|context| context.scoped_reply) {
                    (exact_target(slot, canonical), context.from_id)
                } else {
                    let target = match verified_alias {
                        Some(target) => target,
                        None => {
                            self.resolve_send_target(hub, to, None, Some(canonical), exact_reply)?
                        }
                    };
                    if target.scoped_reply {
                        return Err(
                            "FORBIDDEN_TARGET_SCOPE: Original publication was not a scoped reply"
                                .into(),
                        );
                    }
                    let from_id = self.admit_send(hub, &target, sender)?;
                    (target, from_id)
                }
            }
        };
        let canonical = string(&target.row, "listener_id");
        let dedup = string(&reservation, "dedup_id");
        let endpoint = json!([slot.identity["principal_id"], host, harness, session]).to_string();
        let signal_id = string(&reservation, "signal_id");
        let mut context = outbound_context(slot, &reservation, Some((&target.row, from_id)))?;
        if context.scoped_reply && !slot.supports_scoped_reply_grant() {
            return Err(
                "FORBIDDEN_TARGET_SCOPE: Hub does not support thread-scoped replies".into(),
            );
        }
        let published = if human.is_some() {
            // The Hub owns reply publication and source acknowledgment in one
            // transaction. Human sends without a source use the same publication path.
            let mut request = json!({"to":canonical,"message":message,"in_reply_to":reply_to,"in_reply_to_is_raw":true,"reply_signal_id":signal_id,"msg_id":dedup,"host_id":self.host_id,"host_name":context.host_name,"pruned_parent_receipt":true});
            if let Some(parent_seq) = context.parent_seq {
                // A legacy Hub ignores unknown fields and ACKs by bare ID. A
                // distinct operation fails before publication there; never retry
                // an exact request through the legacy operation.
                request["parent_seq"] = json!(parent_seq);
                slot.rpc("send_exact_reply_from_human", &request)?
            } else {
                slot.rpc("send_reply_from_human", &request)?
            }
        } else {
            let local_sender = match context.from_id.as_deref() {
                Some(id) => self.state.listener(hub, id)?,
                None => None,
            };
            let mut signal = json!({"signal_id":signal_id,"to":canonical,"sender_endpoint_key":endpoint,"from":{"principal_id":slot.identity["principal_id"],"user":slot.identity["owner_user"],"host_id":self.host_id,"host_name":context.host_name,"harness":context.from_harness,"listener_id":context.from_listener_id,"title":context.from_title,"about":local_sender.as_ref().map(|s|s["about"].clone())},"message":message,"in_reply_to":reply_to});
            if let Some(seq) = parent_seq {
                signal["parent_seq"] = json!(seq);
            }
            if context.scoped_reply {
                slot.publish_scoped_reply(canonical, &signal, dedup)?
            } else {
                signal["target_generation"] = target.row["binding_generation"].clone();
                slot.rpc("js_publish",&json!({"subject":format!("cito.signal.{canonical}"),"data_b64":STANDARD.encode(serde_json::to_vec(&signal).map_err(|e|e.to_string())?),"opts":{"msgID":dedup}}))?
            }
        };
        context.reply_grant = Some(
            published["reply_grant_expires_at_ms"]
                .as_i64()
                .filter(|&at| at > 0)
                .map_or(ReplyGrantReceipt::NotIssued, ReplyGrantReceipt::Issued),
        );
        let (signal_id, seq) = publication_receipt(
            &published,
            human.is_none().then_some(&reservation["signal_id"]),
        )?;
        // Publication is committed. Local maintenance must not invite duplicate retries.
        if settle(
            slot,
            &reservation,
            &signal_id,
            seq,
            &context,
            Some(&published),
        )
        .is_err()
        {
            maintenance_warning = Some(HISTORY_WARNING);
        }
        Ok(receipt(
            reservation["fallback_public_id"]
                .as_str()
                .unwrap_or_else(|| string(&target.row, "public_id")),
            &signal_id,
            seq,
            maintenance_warning,
            &published,
            Some(&context),
        ))
    }
}
