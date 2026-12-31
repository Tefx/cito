//! Transactional Hub control. Only committed mutations produce invalidation hints.
use super::*;
use crate::core::http_boundary::{legacy_hub_error, ErrorCode};
use crate::core::lease::attachment_availability;
use crate::core::management::*;
use ureq::serde::{self, Deserialize, Serialize};

const APPROVAL_MS: i64 = 10 * 60_000;
const RETENTION_MS: i64 = 7 * 24 * 60 * 60_000;
const NO_BINDING: &str = "FORBIDDEN: Verified caller incarnation required";
const STOPPED: &str = "FORBIDDEN: Attachment was stopped; use explicit Listen";
const STALE: &str = "CONTROL_REVISION_CONFLICT: Control target changed";

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(crate = "ureq::serde")]
pub(super) enum Policy {
    Off,
    Ask,
    Allow,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[serde(crate = "ureq::serde")]
enum Proof {
    Native {
        listener_id: String,
        host_id: String,
        owner_token: String,
    },
    Hosted {
        listener_id: String,
        cloud_binding_proof: String,
    },
}

// Incarnation credentials never enter the directory, approval delivery, or SSE.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(crate = "ureq::serde")]
enum Actor {
    Human,
    Native {
        listener_id: String,
        host_id: String,
        owner_token_hash: String,
    },
    Hosted {
        listener_id: String,
        proof_hash: String,
    },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "ureq::serde")]
struct FrozenTarget {
    target: ResolvedTarget,
    stamp: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    affected: Vec<Affected>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "ureq::serde")]
struct Affected {
    listener_id: String,
    stamp: String,
}

fn encode(v: &impl Serialize) -> Result<String, String> {
    serde_json::to_string(v).map_err(|_| "STATE_ERROR: Cannot encode management state".into())
}
fn decode<T: serde::de::DeserializeOwned>(v: &Value) -> Result<T, String> {
    serde_json::from_value(v.clone()).map_err(|e| format!("INVALID_INPUT: {e}"))
}
fn stored<T: serde::de::DeserializeOwned>(r: &Value, col: &str) -> Result<T, String> {
    serde_json::from_str(s(r, col))
        .map_err(|_| "STATE_ERROR: Invalid stored management state".into())
}
fn bounded(p: &Value, key: &str) -> Result<String, String> {
    let value = required(p, key)?;
    check_id(value)?;
    Ok(value.to_owned())
}
fn check_id(value: &str) -> Result<(), String> {
    if value.trim().is_empty()
        || value.len() > 1024
        || value
            .chars()
            .any(crate::core::identity::is_single_line_control)
    {
        return Err("INVALID_INPUT: Invalid management identifier".into());
    }
    Ok(())
}
pub(super) fn canonical(pid: &str) -> String {
    crate::core::identity::normalize_legacy_principal(pid).unwrap_or_else(|| pid.to_owned())
}
fn same(pid: &str, reg: &Value) -> bool {
    principal_ids_equal(pid, s(reg, "principal_id"))
}
fn agent(reg: &Value) -> bool {
    !s(reg, "harness").is_empty() && reg["harness"] != "human" && !s(reg, "session_id").is_empty()
}
fn scope_value(scope: Scope) -> &'static str {
    match scope {
        Scope::SelfOnly => "self",
        Scope::Workspace => "workspace",
    }
}
fn policy(c: &Connection, pid: &str, fallback: Policy) -> Result<Policy, String> {
    one(
        c,
        "SELECT policy FROM hub_management_policy WHERE principal_id=?",
        &[json!(pid)],
    )?
    .map(|row| decode(&row["policy"]))
    .transpose()
    .map(|p| p.unwrap_or(fallback))
}

fn owned_node(c: &Connection, pid: &str, id: &str) -> Result<(String, Value), String> {
    let row = kv_row(c, id)?.ok_or("LISTENER_NOT_FOUND: Control target not found")?;
    let reg = parse(&row, "value");
    if !agent(&reg) || !same(pid, &row) || !same(pid, &reg) {
        return Err("FORBIDDEN: Control target belongs to another principal".into());
    }
    Ok((s(&row, "key").to_owned(), reg))
}

// One host attachment may contain the hosted pull route plus several push routes.
// For a legacy pre-attachment record the registration itself owns the lease.
fn routes<'a>(reg: &'a Value, host: &'a str) -> impl Iterator<Item = (&'a str, &'a Value)> {
    reg["channels"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.iter())
        .filter(move |(_, route)| route["host_id"] == host)
        .map(|(id, route)| (id.as_str(), route))
        .chain((reg.get("channels").is_none() && reg["host_id"] == host).then_some(("", reg)))
}
fn live(route: &Value, now: i64) -> bool {
    matches!(
        attachment_availability(route, now as u64),
        "ACTIVE" | "DISCONNECTED_RETAINED"
    )
}
fn hosts(reg: &Value, now: i64) -> std::collections::BTreeSet<&str> {
    reg["channels"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
        .chain((reg.get("channels").is_none()).then_some(reg))
        .filter(|route| live(route, now))
        .map(|route| s(route, "host_id"))
        .filter(|host| !host.is_empty())
        .collect()
}
fn attachment_stamp(reg: &Value, host: &str, now: i64) -> Option<String> {
    let mut bind: Vec<_> = routes(reg, host)
        .filter(|(_, r)| live(r, now))
        .map(|(id, r)| json!([id, hash(s(r, "owner_token")), r["binding_generation"]]))
        .collect();
    bind.sort_by_key(Value::to_string);
    (!bind.is_empty()).then(|| hash(&json!([reg["binding_generation"], bind]).to_string()))
}

impl HubEngine {
    /// Stable registration authority, not the revision of the last lease write.
    pub(in crate::core) fn directory_scope_generation(reg: &Value) -> String {
        hash(
            &json!([
                reg["listener_id"],
                canonical(s(reg, "principal_id")),
                reg["owner_user"],
                reg["harness"],
                reg["session_id"],
                reg["binding_generation"],
                reg["owner_token"],
                reg["scope"],
                reg["scope_explicit"],
                reg["human_control_revision"],
                reg["node_control_revision"]
            ])
            .to_string(),
        )
    }

    /// Freeze the exact device attachment (all its routes), or the Hub-owned
    /// name of the Node. The summary host is not authority for either target.
    pub(in crate::core) fn directory_node_review(
        reg: &Value,
        host: Option<&str>,
        now: u64,
    ) -> Option<Value> {
        if !agent(reg) {
            return None;
        }
        let node = json!([
            reg["listener_id"],
            canonical(s(reg, "principal_id")),
            reg["owner_user"],
            reg["harness"],
            reg["session_id"],
            reg["scope"],
            reg["scope_explicit"]
        ]);
        let (kind, preimage) = if let Some(host) = host {
            if host.is_empty() || host == "hub" {
                return None;
            }
            let mut routes: Vec<_> = routes(reg, host)
                .filter(|(_, r)| live(r, now as i64))
                .map(|(id, route)| {
                    json!([
                        id,
                        route["binding_generation"]
                            .as_u64()
                            .or_else(|| reg["binding_generation"].as_u64()),
                        route["owner_token"]
                            .as_str()
                            .or_else(|| reg["owner_token"].as_str()),
                        route["listen_mode"],
                        route["attachment_control_revision"]
                    ])
                })
                .collect();
            if routes.is_empty() {
                return None;
            }
            routes.sort_by(|a, b| a[0].as_str().cmp(&b[0].as_str()));
            ("attachment", json!([host, routes]))
        } else {
            (
                "node",
                json!([
                    reg["binding_generation"],
                    reg["owner_token"],
                    reg["title"],
                    reg["custom_title"],
                    reg["node_control_revision"]
                ]),
            )
        };
        let stamp = hash(&json!([kind, node, preimage]).to_string());
        Some(json!({"stamp":stamp,"host_id":host}))
    }
}

fn candidate(proof: &Value) -> Result<Actor, String> {
    match decode(proof)? {
        Proof::Native {
            listener_id,
            host_id,
            owner_token,
        } => {
            for value in [&listener_id, &host_id, &owner_token] {
                check_id(value)?;
            }
            if host_id == "hub" {
                return Err(NO_BINDING.into());
            }
            Ok(Actor::Native {
                listener_id,
                host_id,
                owner_token_hash: hash(&owner_token),
            })
        }
        Proof::Hosted {
            listener_id,
            cloud_binding_proof,
        } => {
            check_id(&listener_id)?;
            check_id(&cloud_binding_proof)?;
            Ok(Actor::Hosted {
                listener_id,
                proof_hash: hash(&cloud_binding_proof),
            })
        }
    }
}
fn constant_eq(a: &str, b: &str) -> bool {
    crate::core::mcp_protocol::constant_time_eq(a.as_bytes(), b.as_bytes())
}
fn actor_live(c: &Connection, pid: &str, actor: &Actor, now: i64) -> Result<bool, String> {
    let id = match actor {
        Actor::Human => return Ok(false),
        Actor::Hosted { listener_id, .. } | Actor::Native { listener_id, .. } => listener_id,
    };
    let Some(row) = kv_row(c, id)? else {
        return Ok(false);
    };
    let reg = parse(&row, "value");
    if !agent(&reg) || !same(pid, &row) || !same(pid, &reg) {
        return Ok(false);
    }
    match actor {
        Actor::Native {
            host_id,
            owner_token_hash,
            ..
        } => Ok(reg["harness"] != "mcp"
            && routes(&reg, host_id).any(|(_, r)| {
                live(r, now)
                    && !s(r, "owner_token").is_empty()
                    && constant_eq(&hash(s(r, "owner_token")), owner_token_hash)
            })),
        Actor::Hosted { proof_hash, .. } => Ok(reg["harness"] == "mcp"
            && routes(&reg, "hub").any(|(_, r)| live(r, now))
            && cloud_binding(c, pid, id)?.is_some_and(|b| {
                b["generation"] == reg["binding_generation"]
                    && constant_eq(s(&b, "proof_hash"), proof_hash)
            })),
        Actor::Human => unreachable!(),
    }
}
fn actor(p: &Value, principal: &Value) -> Result<Actor, String> {
    match p.get("caller") {
        Some(proof) => {
            let actor = candidate(proof)?;
            if principal["management_mcp"] == true && !matches!(actor, Actor::Hosted { .. }) {
                return Err(NO_BINDING.into());
            }
            Ok(actor)
        }
        None if principal["management_mcp"] != true => Ok(Actor::Human),
        None => Err(NO_BINDING.into()),
    }
}
fn human(p: &Value, principal: &Value) -> Result<(), String> {
    if p.get("caller").is_some() || principal["management_mcp"] == true {
        Err("FORBIDDEN: Human management authority required".into())
    } else {
        Ok(())
    }
}
fn self_control(actor: &Actor, target: &ResolvedTarget) -> bool {
    match (actor, target) {
        (
            Actor::Native {
                listener_id,
                host_id,
                ..
            },
            ResolvedTarget::Attachment {
                listener_id: id,
                host_id: host,
                ..
            },
        ) => listener_id == id && host_id == host,
        (
            Actor::Hosted { listener_id, .. },
            ResolvedTarget::Attachment {
                listener_id: id,
                host_id,
                ..
            },
        ) => listener_id == id && host_id == "hub",
        (
            Actor::Native { listener_id, .. } | Actor::Hosted { listener_id, .. },
            ResolvedTarget::Node {
                listener_id: id, ..
            },
        ) => listener_id == id,
        _ => false,
    }
}
fn revoke_attachment_grants(
    c: &Connection,
    pid: &str,
    id: &str,
    host_id: &str,
) -> Result<(), String> {
    c.execute("DELETE FROM hub_session_grants WHERE principal_id=? AND json_extract(incarnation,'$.listener_id')=? AND (json_extract(incarnation,'$.host_id')=? OR (?='hub' AND json_extract(incarnation,'$.kind')='hosted'))", &[json!(pid),json!(id),json!(host_id),json!(host_id)])?;
    Ok(())
}
fn prune_grants(
    c: &Connection,
    pid: Option<&str>,
    id: Option<&str>,
    now: i64,
) -> Result<(), String> {
    for row in c.query("SELECT principal_id,incarnation FROM hub_session_grants WHERE (?1 IS NULL OR principal_id=?1) AND (?2 IS NULL OR json_extract(incarnation,'$.listener_id')=?2)", &[json!(pid),json!(id)])? {
        let principal = s(&row,"principal_id");
        if !actor_live(c, principal, &stored(&row,"incarnation")?, now)? {
            c.execute("DELETE FROM hub_session_grants WHERE principal_id=? AND incarnation=?", &[row["principal_id"].clone(),row["incarnation"].clone()])?;
        }
    }
    Ok(())
}

pub(super) fn prune_control(c: &Connection, now: i64) -> Result<(), String> {
    c.execute("UPDATE hub_management_approvals SET decision_status='expired' WHERE decision_status='pending' AND expires_at_ms<=?", &[json!(now)])?;
    c.execute(
        "DELETE FROM hub_management_approvals WHERE retain_until_ms<=?",
        &[json!(now)],
    )?;
    c.execute(
        "DELETE FROM hub_approval_updates WHERE retain_until_ms<=?",
        &[json!(now)],
    )?;
    prune_grants(c, None, None, now)
}

fn attachment_key(reg: &Value, host: &str) -> [Value; 4] {
    [
        json!(canonical(s(reg, "principal_id"))),
        reg["harness"].clone(),
        reg["session_id"].clone(),
        json!(host),
    ]
}
fn attachment_control(c: &Connection, reg: &Value, host: &str) -> Result<Value, String> {
    Ok(one(c,"SELECT stop_revision,listen_mode,revision FROM hub_attachment_control WHERE principal_id=? AND harness=? AND session_id=? AND host_id=?",&attachment_key(reg,host))?.unwrap_or(Value::Null))
}
fn node_control(c: &Connection, pid: &str, id: &str) -> Result<Value, String> {
    Ok(one(
        c,
        "SELECT title,scope,revision FROM hub_node_control WHERE principal_id=? AND listener_id=?",
        &[json!(pid), json!(id)],
    )?
    .unwrap_or(Value::Null))
}

/// Apply the Hub-owned fields after parsing or changing client-managed metadata.
pub(super) fn project_managed(
    c: &Connection,
    id: &str,
    reg: &mut Value,
) -> Result<Option<String>, String> {
    if !agent(reg) {
        return Ok(None);
    }
    let node = node_control(c, &canonical(s(reg, "principal_id")), id)?;
    if node["title"].is_string() {
        reg["title"] = node["title"].clone();
        reg["custom_title"] = json!(true);
    }
    if node["scope"].is_string() {
        reg["scope"] = node["scope"].clone();
        reg["scope_explicit"] = json!(true);
    }
    let summary = attachment_control(c, reg, s(reg, "host_id"))?;
    let updates = reg["channels"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.iter())
        .filter(|(_, route)| route.is_object())
        .map(|(id, r)| Ok((id.clone(), attachment_control(c, reg, s(r, "host_id"))?)))
        .collect::<Result<Vec<_>, String>>()?;
    fn project_revision(value: &mut Value, key: &str, revision: &Value) {
        if revision.is_i64() {
            value[key] = revision.clone();
        } else if let Some(fields) = value.as_object_mut() {
            fields.remove(key);
        }
    }
    for (id, control) in updates {
        let route = &mut reg["channels"][id];
        if control["listen_mode"].is_string() {
            route["listen_mode"] = control["listen_mode"].clone();
        }
        project_revision(route, "attachment_control_revision", &control["revision"]);
    }
    if summary["listen_mode"].is_string() {
        reg["listen_mode"] = summary["listen_mode"].clone();
    }
    // Pre-attachment registrations are their own route; there is no channel to stamp.
    let legacy_revision = if reg.get("channels").is_none() {
        &summary["revision"]
    } else {
        &Value::Null
    };
    project_revision(reg, "attachment_control_revision", legacy_revision);
    project_revision(reg, "node_control_revision", &node["revision"]);
    Ok(node["title"].as_str().map(str::to_owned))
}

pub(super) fn stop_revision(
    c: &Connection,
    reg: &Value,
    host: &str,
) -> Result<Option<i64>, String> {
    Ok(attachment_control(c, reg, host)?["stop_revision"].as_i64())
}
fn restore_manual(
    c: &Connection,
    reg: &Value,
    host: &str,
    expected: Option<i64>,
) -> Result<(), String> {
    let mut args = attachment_key(reg, host).to_vec();
    args.extend([json!(expected), json!(next_revision(c)?)]);
    if c.execute("UPDATE hub_attachment_control SET stop_revision=NULL,listen_mode='manual',revision=?6 WHERE principal_id=?1 AND harness=?2 AND session_id=?3 AND host_id=?4 AND stop_revision IS ?5",&args)? != 1 {
        return Err(STALE.into());
    }
    Ok(())
}

// Native explicit Listen commits the fence supersession and registration together.
// The trusted desktop/daemon supplies the one selected host and the observed fence.
pub(super) fn guard_native_write(
    c: &Connection,
    caller: Option<&Value>,
    p: &Value,
    reg: &Value,
    previous: &Value,
    explicit: bool,
) -> Result<(), String> {
    let admitted_host = if explicit {
        let principal = caller.ok_or("FORBIDDEN: Explicit Listen requires a principal")?;
        human(p, principal)?;
        if !agent(reg) || !same(s(principal, "principal_id"), reg) {
            return Err("FORBIDDEN: Invalid explicit Listen principal".into());
        }
        let fence: ExplicitListenFence = decode(p)?;
        if p.get("expected_stop_revision").is_none() {
            return Err("INVALID_INPUT: expected_stop_revision is required".into());
        }
        let host = fence.host_id;
        check_id(&host)?;
        let Some((_, route)) = routes(reg, &host).find(|(_, r)| r["state"] == "ACTIVE") else {
            return Err("INVALID_INPUT: Explicit Listen requires an active attachment".into());
        };
        if host == "hub" || route["listen_mode"] != "manual" || s(route, "owner_token").is_empty() {
            return Err(
                "INVALID_INPUT: Explicit Listen requires a manual native attachment".into(),
            );
        }
        let siblings = |r: &Value| {
            r["channels"]
                .as_object()
                .into_iter()
                .flat_map(|m| m.iter())
                .filter(|(_, a)| a["host_id"] != host)
                .map(|(id, a)| (id.clone(), a.clone()))
                .collect::<serde_json::Map<_, _>>()
        };
        let prior_siblings = siblings(previous);
        // Retained siblings keep their routes, but only active leases pin the
        // shared generation (the same rule as native registration).
        let now = now_ms() as u64;
        if siblings(reg) != prior_siblings
            || prior_siblings
                .values()
                .any(|r| attachment_availability(r, now) == "ACTIVE")
                && reg["binding_generation"] != previous["binding_generation"]
        {
            return Err("INVALID_INPUT: Explicit Listen cannot change sibling attachments".into());
        }
        let control = attachment_control(c, reg, &host)?;
        let stopped = control["stop_revision"].as_i64();
        if fence.expected_stop_revision != stopped {
            return Err(STALE.into());
        }
        if stopped.is_some()
            && routes(previous, &host).any(|(_, old)| old["owner_token"] == route["owner_token"])
        {
            return Err(
                "INVALID_INPUT: Explicit Listen requires a new attachment incarnation".into(),
            );
        }
        // A manual Listen supersedes an earlier Unpin even without a stop fence.
        if stopped.is_some() || control["listen_mode"] == "auto" {
            restore_manual(c, reg, &host, stopped)?;
        }
        Some(host)
    } else {
        None
    };
    if !agent(reg) {
        return Ok(());
    }
    let now = now_ms();
    for host in active_hosts(reg) {
        let control = attachment_control(c, reg, host)?;
        if control["stop_revision"].is_i64() {
            return Err(STOPPED.into());
        }
        for (_, route) in routes(reg, host).filter(|(_, r)| r["state"] == "ACTIVE") {
            let token = s(route, "owner_token");
            if !token.is_empty() {
                let mut args = attachment_key(reg, host).to_vec();
                args.push(json!(hash(token)));
                if one(c,"SELECT 1 FROM hub_retired_attachment_owners WHERE principal_id=? AND harness=? AND session_id=? AND host_id=? AND owner_token_hash=?",&args)?.is_some() {
                    return Err("FORBIDDEN: Attachment incarnation was stopped".into());
                }
            }
        }
        if admitted_host.as_deref() == Some(host) {
            continue;
        }
        let device = device_row(c, &canonical(s(reg, "principal_id")), host)?;
        if device["desired_auto_listen"] == 0
            && routes(reg, host).any(|(id, r)| {
                r["state"] == "ACTIVE"
                    && !routes(previous, host).any(|(old_id, old)| {
                        if old_id != id {
                            return false;
                        }
                        // A retained pin belongs to this attachment, not to a
                        // new registration claiming to be manual. Stop fences
                        // and retired-owner checks above still apply to restores.
                        let restores_pin = host != "hub"
                            && !s(r, "owner_token").is_empty()
                            && r["listen_mode"] == "manual"
                            && control["listen_mode"]
                                .as_str()
                                .or_else(|| old["listen_mode"].as_str())
                                == Some("manual");
                        old == r
                            || restores_pin
                            || live(old, now)
                                && !s(old, "owner_token").is_empty()
                                && old["owner_token"] == r["owner_token"]
                                && reg["binding_generation"] == previous["binding_generation"]
                    })
            })
        {
            return Err("FORBIDDEN: Automatic listening is disabled on this device".into());
        }
    }
    Ok(())
}
pub(super) fn guard_hosted_write(c: &Connection, reg: &Value) -> Result<(), String> {
    if reg["harness"] == "mcp"
        && active_hosts(reg).contains("hub")
        && stop_revision(c, reg, "hub")?.is_some()
    {
        return Err(STOPPED.into());
    }
    Ok(())
}
pub(super) fn recheck_grants(
    c: &Connection,
    id: &str,
    previous: &Value,
    now: i64,
) -> Result<(), String> {
    if agent(previous) {
        prune_grants(
            c,
            Some(&canonical(s(previous, "principal_id"))),
            Some(id),
            now,
        )?;
    }
    Ok(())
}

pub(super) fn legacy_scope(
    c: &Connection,
    principal: &Value,
    key: &str,
    scope: &str,
    events: &mut Vec<Value>,
) -> Result<i64, String> {
    let pid = canonical(required(principal, "principal_id")?);
    let command = ControlCommand::Node(NodeCommand {
        listener_id: key.into(),
        device: None,
        action: NodeAction::SetScope {
            scope: decode(&json!(scope))?,
        },
    });
    let now = now_ms();
    let frozen = resolve_target(c, &pid, &command, now, None)?;
    let visible = kv_row(c, key)?.is_some_and(|row| row["scope"] == "workspace");
    apply(c, &pid, &command, &frozen, now)?;
    let row = kv_row(c, key)?.ok_or("STATE_ERROR: Control target disappeared")?;
    let mut event = kv_wire(&row)?;
    event["type"] = json!("kv");
    event["scope"] = row["scope"].clone();
    event["principal_id"] = row["principal_id"].clone();
    let revision = n(&event, "revision");
    events.push(event);
    if visible && scope == "self" {
        hint(events);
    }
    Ok(revision)
}

fn active_hosts(reg: &Value) -> std::collections::BTreeSet<&str> {
    reg["channels"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
        .chain((reg.get("channels").is_none()).then_some(reg))
        .filter(|r| r["state"] == "ACTIVE")
        .map(|r| s(r, "host_id"))
        .filter(|h| !h.is_empty())
        .collect()
}

fn cloud_binding(c: &Connection, pid: &str, id: &str) -> Result<Option<Value>, String> {
    one(c,"SELECT proof_hash,generation FROM hub_cloud_bindings WHERE principal_id=? AND listener_id=?",&[json!(pid),json!(id)])
}
pub(super) fn update_cloud_binding(
    c: &Connection,
    id: &str,
    reg: &Value,
    presented: &Value,
    explicit: bool,
    replaced: bool,
) -> Result<Option<String>, String> {
    let pid = canonical(s(reg, "principal_id"));
    let previous = cloud_binding(c, &pid, id)?;
    let verified = previous.as_ref().is_some_and(|b| {
        presented
            .as_str()
            .is_some_and(|raw| raw.len() <= 1024 && constant_eq(s(b, "proof_hash"), &hash(raw)))
    });
    if let Some(revision) = stop_revision(c, reg, "hub")? {
        if !explicit || !verified {
            return Err(STOPPED.into());
        }
        restore_manual(c, reg, "hub", Some(revision))?;
    }
    if replaced {
        revoke_attachment_grants(c, &pid, id, "hub")?;
    }
    if explicit && (replaced || previous.is_none()) {
        let proof = random_id("cb_")?;
        c.execute("INSERT INTO hub_cloud_bindings(principal_id,listener_id,proof_hash,generation) VALUES(?,?,?,?) ON CONFLICT(principal_id,listener_id) DO UPDATE SET proof_hash=excluded.proof_hash,generation=excluded.generation",&[json!(pid),json!(id),json!(hash(&proof)),reg["binding_generation"].clone()])?;
        Ok(Some(proof))
    } else if explicit && verified {
        Ok(presented.as_str().map(str::to_owned))
    } else {
        if replaced {
            c.execute(
                "DELETE FROM hub_cloud_bindings WHERE principal_id=? AND listener_id=?",
                &[json!(pid), json!(id)],
            )?;
        }
        Ok(None)
    }
}

fn device_row(c: &Connection, pid: &str, host: &str) -> Result<Value, String> {
    Ok(one(
        c,
        "SELECT * FROM hub_device_control WHERE principal_id=? AND host_id=?",
        &[json!(pid), json!(host)],
    )?
    .unwrap_or(Value::Null))
}
fn device_incarnation(
    c: &Connection,
    principal: &Value,
    host: &str,
    now: i64,
) -> Result<Option<(String, Value)>, String> {
    if host == "hub" {
        return Ok(None);
    }
    let (_, human) = find_human(c, principal)?;
    Ok(human
        .as_ref()
        .and_then(|reg| device_route(reg, host, now))
        .map(|(incarnation, route)| (incarnation, route.clone())))
}
fn human_device_attachment<'a>(reg: &'a Value, host: &str) -> Option<&'a Value> {
    let route = &reg["channels"][format!("{host}:human")];
    (host != "hub" && route["host_id"] == host && !s(route, "owner_token").is_empty())
        .then_some(route)
}
fn device_route<'a>(reg: &'a Value, host: &str, now: i64) -> Option<(String, &'a Value)> {
    let route = human_device_attachment(reg, host)?;
    let token = s(route, "owner_token");
    if attachment_availability(route, now as u64) != "ACTIVE" {
        return None;
    }
    Some((
        hash(&json!([route["binding_generation"], hash(token)]).to_string()),
        route,
    ))
}
fn principal_wire(pid: &str) -> Value {
    json!({"principal_id":pid})
}
pub(super) fn withdraw_capability(
    c: &Connection,
    record: &Value,
    host: &Value,
) -> Result<(), String> {
    c.execute("UPDATE hub_device_control SET capability_epoch=capability_epoch+supports_remote_management,
        supports_remote_management=0,reported_auto_listen=NULL WHERE principal_id=? AND host_id=? AND (supports_remote_management!=0 OR reported_auto_listen IS NOT NULL)",
        &[json!(canonical(required(record,"principal_id")?)),host.clone()])?;
    Ok(())
}
fn device_stamp(inc: String, row: &Value) -> String {
    // Re-advertising after rollback must not revive an old review.
    if n(row, "capability_epoch") == 0 {
        inc
    } else {
        hash(&json!([inc, row["capability_epoch"]]).to_string())
    }
}

fn affected_enrollments(
    c: &Connection,
    pid: &str,
    host: &str,
    now: i64,
    preview: bool,
) -> Result<Option<Vec<Affected>>, String> {
    const LIMIT: usize = 512;
    let mut affected = Vec::new();
    let mut complete = true;
    let sql = "SELECT key,CAST(value AS TEXT) AS value FROM hub_kv WHERE principal_id IN (?,?) ORDER BY key";
    c.query_while(
        sql,
        &[json!(pid), json!(alternate_oidc_principal(pid))],
        |row| {
            let reg = parse(&row, "value");
            if agent(&reg) && same(pid, &reg) {
                if let Some(stamp) = attachment_stamp(&reg, host, now) {
                    // A legacy route without an owner must not acquire a reviewable
                    // incarnation from the channel name or a shared node generation.
                    if affected.len() == LIMIT
                        || (preview
                            && routes(&reg, host)
                                .any(|(_, r)| live(r, now) && s(r, "owner_token").is_empty()))
                    {
                        complete = false;
                        return Ok(false);
                    }
                    affected.push(Affected {
                        listener_id: s(&row, "key").into(),
                        stamp,
                    });
                }
            }
            Ok(true)
        },
    )?;
    Ok(complete.then_some(affected))
}

// The Human attachment is the primary report for the device (including a
// detached profile). Devices without one may still have active agent sessions.
fn agent_device_report(
    c: &Connection,
    pid: &str,
    host: &str,
    now: i64,
) -> Result<Option<(Value, Value)>, String> {
    let mut report = None;
    visit_owned(c, pid, |reg| {
        if agent(&reg) {
            if let Some((_, route)) = routes(&reg, host).find(|(_, r)| live(r, now)) {
                report = Some((reg.clone(), route.clone()));
                return Ok(false);
            }
        }
        Ok(true)
    })?;
    Ok(report)
}

fn device_name_view(
    host: &str,
    custom: Option<&str>,
    names: ReportedDeviceNames<'_>,
    known: bool,
) -> Value {
    json!({"host_id":host,"host_name":names.effective(custom),
        "custom_host_name":custom,"reported_host_name":names.host,
        "reported_display_host_name":names.display,"supports_device_rename":host != "hub" && known})
}

fn device_name_status(
    c: &Connection,
    pid: &str,
    host: &str,
    now: i64,
    human: Option<&Value>,
    retained: bool,
    custom: Option<&str>,
) -> Result<Value, String> {
    if let Some(route) = human.and_then(|reg| human_device_attachment(reg, host)) {
        return Ok(device_name_view(
            host,
            custom,
            ReportedDeviceNames::human(route),
            true,
        ));
    }
    if host != "hub" {
        if let Some((reg, route)) = agent_device_report(c, pid, host, now)? {
            return Ok(device_name_view(
                host,
                custom,
                ReportedDeviceNames::read(&reg, &route),
                true,
            ));
        }
    }
    Ok(device_name_view(
        host,
        custom,
        ReportedDeviceNames::default(),
        retained,
    ))
}

fn device_status(c: &Connection, pid: &str, host: &str) -> Result<Value, String> {
    let now = now_ms();
    let (_, human) = find_human(c, &principal_wire(pid))?;
    let device = human.as_ref().and_then(|reg| device_route(reg, host, now));
    let row = device_row(c, pid, host)?;
    let mut status =
        project_device_status(&row, host, device.as_ref().map(|(inc, _)| inc.as_str()));
    let names = device_name_status(
        c,
        pid,
        host,
        now,
        human.as_ref(),
        !row.is_null(),
        row["custom_host_name"].as_str(),
    )?;
    merge(&mut status, &names);
    if status["supports_remote_management"] == true {
        if let Some(affected) = affected_enrollments(c, pid, host, now, true)? {
            status["affected_enrollments"] = wire(&affected)?;
        }
    }
    Ok(status)
}
fn project_device_status(row: &Value, host: &str, incarnation: Option<&str>) -> Value {
    let live = incarnation.is_some_and(|inc| row["device_incarnation"] == inc);
    let supported = live && row["supports_remote_management"] == 1;
    json!({"host_id":host,"desired_auto_listen":row["desired_auto_listen"].as_i64().map(|n| n != 0),
        "desired_revision":n(row,"desired_revision"),"stop_all_revision":n(row,"stop_all_revision"),"enrollment_cutoff":row["enrollment_cutoff"],
        "reported_auto_listen":live.then(||row["reported_auto_listen"].as_i64().map(|n|n != 0)).flatten(),
        "applied_revision":if live {n(row,"applied_revision")} else {0},"attempted_revision":if live {n(row,"attempted_revision")} else {0},
        "last_error":if live {row["last_error"].clone()} else {Value::Null},"supports_remote_management":supported,
        "supports_policy_cas":incarnation.is_none() || supported,
        "device_incarnation":supported.then(||device_stamp(s(row,"device_incarnation").into(), row))})
}

fn set_device_host_name(
    c: &Connection,
    pid: &str,
    principal: &Value,
    p: &Value,
    now: i64,
    events: &mut Vec<Value>,
) -> Result<Value, String> {
    human(p, principal)?;
    let host = bounded(p, "host_id")?;
    let requested = p
        .get("host_name")
        .ok_or("INVALID_INPUT: host_name is required")?;
    let custom = if requested.is_null() {
        None
    } else {
        crate::core::config::validate_host_name(requested)?
            .map(str::trim)
            .filter(|name| !name.is_empty())
    };
    let row = device_row(c, pid, &host)?;
    let (_, human) = find_human(c, principal)?;
    let receipt = device_name_status(c, pid, &host, now, human.as_ref(), !row.is_null(), custom)?;
    if receipt["supports_device_rename"] != true {
        return Err("NOT_FOUND: Device not found".into());
    }
    c.execute(
        "INSERT INTO hub_device_control(principal_id,host_id,custom_host_name) VALUES(?,?,?)
        ON CONFLICT(principal_id,host_id) DO UPDATE SET custom_host_name=excluded.custom_host_name",
        &[json!(pid), json!(host), json!(custom)],
    )?;
    hint(events);
    Ok(receipt)
}
fn report_device(
    c: &Connection,
    pid: &str,
    principal: &Value,
    p: &Value,
    now: i64,
) -> Result<(Value, bool), String> {
    human(p, principal)?;
    let host = bounded(p, "host_id")?;
    let token = bounded(p, "owner_token")?;
    let (inc, route) = device_incarnation(c, principal, &host, now)?
        .ok_or("FORBIDDEN: Active device incarnation required")?;
    if route["binding_generation"] != p["binding_generation"]
        || !constant_eq(&hash(s(&route, "owner_token")), &hash(&token))
    {
        return Err("FORBIDDEN: Device incarnation was replaced".into());
    }
    let remote = p["remote_management_v1"]
        .as_bool()
        .ok_or("INVALID_INPUT: remote_management_v1 must be boolean")?;
    let auto = p["auto_listen"]
        .as_bool()
        .ok_or("INVALID_INPUT: auto_listen must be boolean")?;
    let old = device_row(c, pid, &host)?;
    let same_inc = old["device_incarnation"] == inc;
    let mut revisions = [0; 2];
    for (key, out) in ["applied_revision", "attempted_revision"]
        .into_iter()
        .zip(&mut revisions)
    {
        let prev = if same_inc { n(&old, key) } else { 0 };
        *out = match p.get(key) {
            None => prev,
            Some(v) => v
                .as_i64()
                .filter(|r| {
                    *r >= prev
                        && *r <= n(&old, "desired_revision").max(n(&old, "stop_all_revision"))
                })
                .ok_or(STALE)?,
        };
    }
    if revisions[0] > revisions[1] {
        return Err("INVALID_INPUT: Applied revision exceeds attempted revision".into());
    }
    let last_error = match p.get("last_error") {
        None if same_inc => old["last_error"].clone(),
        None | Some(Value::Null) => Value::Null,
        Some(Value::String(v)) if v.len() <= 1024 => json!(v),
        _ => return Err("INVALID_INPUT: Invalid device error".into()),
    };
    let changed = !same_inc
        || old["reported_auto_listen"] != i64::from(auto)
        || old["supports_remote_management"] != i64::from(remote)
        || old["last_error"] != last_error
        || n(&old, "applied_revision") != revisions[0]
        || n(&old, "attempted_revision") != revisions[1];
    if changed {
        c.execute("INSERT INTO hub_device_control(principal_id,host_id,device_incarnation,reported_auto_listen,applied_revision,attempted_revision,last_error,supports_remote_management) VALUES(?,?,?,?,?,?,?,?) ON CONFLICT(principal_id,host_id) DO UPDATE SET device_incarnation=excluded.device_incarnation,reported_auto_listen=excluded.reported_auto_listen,applied_revision=excluded.applied_revision,attempted_revision=excluded.attempted_revision,last_error=excluded.last_error,capability_epoch=capability_epoch+(supports_remote_management=1 AND excluded.supports_remote_management=0),supports_remote_management=excluded.supports_remote_management",&[json!(pid),json!(host),json!(inc),json!(auto),json!(revisions[0]),json!(revisions[1]),last_error,json!(remote)])?;
    }
    // Heartbeats need policy progress, not a scan of every enrollment.
    let row = if changed {
        device_row(c, pid, &host)?
    } else {
        old
    };
    let mut status = project_device_status(&row, &host, Some(&inc));
    merge(
        &mut status,
        &device_name_view(
            &host,
            row["custom_host_name"].as_str(),
            ReportedDeviceNames::human(&route),
            true,
        ),
    );
    Ok((status, changed))
}

fn resolve_target(
    c: &Connection,
    pid: &str,
    command: &ControlCommand,
    now: i64,
    previous: Option<&FrozenTarget>,
) -> Result<FrozenTarget, String> {
    let (target, stamp, affected) = match command {
        ControlCommand::Node(NodeCommand {
            listener_id,
            device,
            action,
        }) => {
            check_id(listener_id)?;
            let (id, reg) = owned_node(c, pid, listener_id)?;
            let revision = n(&node_control(c, pid, &id)?, "revision");
            match action {
                NodeAction::SetScope { .. } | NodeAction::Rename { .. } => {
                    let attachment = device
                        .as_ref()
                        .map(|device| {
                            attachment_stamp(&reg, device, now)
                                .ok_or("LISTENER_NOT_FOUND: Device attachment not found")
                        })
                        .transpose()?;
                    if let NodeAction::Rename { title } = action {
                        if title.trim().is_empty()
                            || title.chars().count() > 128
                            || title
                                .chars()
                                .any(crate::core::identity::is_single_line_control)
                        {
                            return Err("INVALID_INPUT: Invalid Hub title".into());
                        }
                    }
                    let mut binding = vec![
                        reg["binding_generation"].clone(),
                        reg["harness"].clone(),
                        reg["session_id"].clone(),
                        reg["scope"].clone(),
                        reg["title"].clone(),
                    ];
                    if let Some(attachment) = attachment {
                        binding.push(json!(attachment));
                    }
                    let stamp = hash(&json!(binding).to_string());
                    (
                        ResolvedTarget::Node {
                            listener_id: id,
                            revision,
                        },
                        stamp,
                        Vec::new(),
                    )
                }
                _ => {
                    let eligible = hosts(&reg, now);
                    let selected = match previous.map(|snapshot| &snapshot.target) {
                        Some(ResolvedTarget::Attachment { host_id, .. }) => Some(host_id),
                        _ => device.as_ref(),
                    };
                    let host = match selected {
                        Some(host) if eligible.contains(host.as_str()) => host.clone(),
                        Some(_) => {
                            return Err("LISTENER_NOT_FOUND: Device attachment not found".into())
                        }
                        None if eligible.len() == 1 => eligible.first().unwrap().to_string(),
                        None if eligible.is_empty() => {
                            return Err(
                                "LISTENER_NOT_FOUND: No active or retained attachment".into()
                            )
                        }
                        None => return Err("INVALID_INPUT: Specify device for this session".into()),
                    };
                    let stamp = hash(
                        &json!([
                            attachment_stamp(&reg, &host, now),
                            attachment_control(c, &reg, &host)?
                        ])
                        .to_string(),
                    );
                    (
                        ResolvedTarget::Attachment {
                            listener_id: id,
                            host_id: host,
                            revision,
                        },
                        stamp,
                        Vec::new(),
                    )
                }
            }
        }
        ControlCommand::Device(DeviceCommand { host_id, action }) => {
            check_id(host_id)?;
            let row = device_row(c, pid, host_id)?;
            let (inc, _) = device_incarnation(c, &principal_wire(pid), host_id, now)?
                .ok_or("FORBIDDEN: Active device incarnation required")?;
            if row["device_incarnation"] != inc || row["supports_remote_management"] != 1 {
                return Err(format!(
                    "{}: Device has not advertised remote management",
                    ErrorCode::DeviceUpgradeRequired.wire()
                ));
            }
            let revision = n(&row, "desired_revision").max(n(&row, "stop_all_revision"));
            let (cutoff, affected) = match previous {
                Some(FrozenTarget {
                    target:
                        ResolvedTarget::Device {
                            enrollment_cutoff, ..
                        },
                    affected,
                    ..
                }) => (*enrollment_cutoff, affected.clone()),
                _ => (
                    n(
                        &one(c, "SELECT int_val FROM hub_meta WHERE key='kv_seq'", &[])?
                            .unwrap_or(Value::Null),
                        "int_val",
                    ),
                    if *action == DeviceAction::StopAll {
                        affected_enrollments(c, pid, host_id, now, false)?
                            .ok_or("RESOURCE_LIMIT: Too many device attachments for one control")?
                    } else {
                        Vec::new()
                    },
                ),
            };
            (
                ResolvedTarget::Device {
                    host_id: host_id.clone(),
                    revision,
                    enrollment_cutoff: cutoff,
                },
                device_stamp(inc, &row),
                affected,
            )
        }
    };
    Ok(FrozenTarget {
        target,
        stamp,
        affected,
    })
}

fn stop_attachment(
    c: &Connection,
    pid: &str,
    id: &str,
    reg: &mut Value,
    host: &str,
    revision: i64,
    now: i64,
) -> Result<(), String> {
    let mut args = attachment_key(reg, host).to_vec();
    args.push(json!(revision));
    c.execute("INSERT INTO hub_attachment_control(principal_id,harness,session_id,host_id,stop_revision,revision) VALUES(?1,?2,?3,?4,?5,?5) ON CONFLICT(principal_id,harness,session_id,host_id) DO UPDATE SET stop_revision=excluded.stop_revision,revision=excluded.revision",&args)?;
    for (_, route) in routes(reg, host) {
        let token = s(route, "owner_token");
        if !token.is_empty() {
            args[4] = json!(hash(token));
            c.execute("INSERT OR IGNORE INTO hub_retired_attachment_owners(principal_id,harness,session_id,host_id,owner_token_hash) VALUES(?,?,?,?,?)",&args)?;
        }
    }
    if let Some(channels) = reg["channels"].as_object_mut() {
        for route in channels.values_mut().filter(|r| r["host_id"] == host) {
            route["state"] = json!("UNLISTENED");
        }
    } else {
        reg["state"] = json!("UNLISTENED");
    }
    if host == "hub" {
        c.execute(
            "DELETE FROM hub_event_subscriptions WHERE node_id=?",
            &[json!(id)],
        )?;
    }
    revoke_attachment_grants(c, pid, id, host)?;
    save_registration(c, id, reg, now)?;
    Ok(())
}
fn apply(
    c: &Connection,
    pid: &str,
    command: &ControlCommand,
    frozen: &FrozenTarget,
    now: i64,
) -> Result<i64, String> {
    let revision = next_revision(c)?;
    match (command, &frozen.target) {
        (
            ControlCommand::Node(NodeCommand { action, .. }),
            ResolvedTarget::Node { listener_id, .. },
        ) => {
            let (_, mut reg) = owned_node(c, pid, listener_id)?;
            let (title, scope) = match action {
                NodeAction::Rename { title } => (Some(title), None),
                NodeAction::SetScope { scope } => (None, Some(scope_value(*scope))),
                _ => return Err(STALE.into()),
            };
            c.execute("INSERT INTO hub_node_control(principal_id,listener_id,title,scope,revision) VALUES(?,?,?,?,?) ON CONFLICT(principal_id,listener_id) DO UPDATE SET title=COALESCE(excluded.title,title),scope=COALESCE(excluded.scope,scope),revision=excluded.revision",&[json!(pid),json!(listener_id),json!(title),json!(scope),json!(revision)])?;
            save_registration(c, listener_id, &mut reg, now)?;
        }
        (
            ControlCommand::Node(NodeCommand { action, .. }),
            ResolvedTarget::Attachment {
                listener_id,
                host_id,
                ..
            },
        ) => {
            let (_, mut reg) = owned_node(c, pid, listener_id)?;
            match action {
                NodeAction::Stop => {
                    stop_attachment(c, pid, listener_id, &mut reg, host_id, revision, now)?
                }
                NodeAction::Pin | NodeAction::Unpin => {
                    let mut args = attachment_key(&reg, host_id).to_vec();
                    args.push(json!(if *action == NodeAction::Pin {
                        "manual"
                    } else {
                        "auto"
                    }));
                    args.push(json!(revision));
                    c.execute("INSERT INTO hub_attachment_control(principal_id,harness,session_id,host_id,listen_mode,revision) VALUES(?,?,?,?,?,?) ON CONFLICT(principal_id,harness,session_id,host_id) DO UPDATE SET listen_mode=excluded.listen_mode,revision=excluded.revision",&args)?;
                    save_registration(c, listener_id, &mut reg, now)?;
                }
                _ => return Err(STALE.into()),
            }
        }
        (
            ControlCommand::Device(DeviceCommand { action, .. }),
            ResolvedTarget::Device {
                host_id,
                enrollment_cutoff,
                ..
            },
        ) => match action {
            DeviceAction::SetAutoListen { enabled } => {
                c.execute("UPDATE hub_device_control SET desired_auto_listen=?,desired_revision=? WHERE principal_id=? AND host_id=?",&[json!(enabled),json!(revision),json!(pid),json!(host_id)])?;
            }
            DeviceAction::StopAll => {
                for affected in &frozen.affected {
                    let id = &affected.listener_id;
                    let Some(row) = kv_row(c, id)? else {
                        continue;
                    };
                    let mut reg = parse(&row, "value");
                    if same(pid, &row)
                        && same(pid, &reg)
                        && agent(&reg)
                        && attachment_stamp(&reg, host_id, now).as_deref() == Some(&affected.stamp)
                    {
                        stop_attachment(c, pid, id, &mut reg, host_id, revision, now)?;
                    }
                }
                c.execute("UPDATE hub_device_control SET stop_all_revision=?,enrollment_cutoff=? WHERE principal_id=? AND host_id=?",&[json!(revision),json!(enrollment_cutoff),json!(pid),json!(host_id)])?;
            }
        },
        _ => return Err(STALE.into()),
    }
    Ok(revision)
}

fn wire(v: &impl Serialize) -> Result<Value, String> {
    serde_json::to_value(v).map_err(|_| "STATE_ERROR: Cannot encode management response".into())
}
fn settlement(row: &Value, now: i64) -> Result<SettlementStatus, String> {
    let mut decision_status = decode(&row["decision_status"])?;
    let expires_at_ms = n(row, "expires_at_ms");
    if decision_status == DecisionStatus::Pending && expires_at_ms <= now {
        decision_status = DecisionStatus::Expired;
    }
    Ok(SettlementStatus {
        approval_id: s(row, "approval_id").into(),
        decision_status,
        execution_status: decode(&row["execution_status"])?,
        grant_status: decode(&row["grant_status"])?,
        control_revision: row["control_revision"].as_i64(),
        expires_at_ms,
    })
}
fn approval(c: &Connection, id: &str, now: i64) -> Result<Value, String> {
    one(
        c,
        "SELECT * FROM hub_management_approvals WHERE approval_id=? AND retain_until_ms>?",
        &[json!(id), json!(now)],
    )?
    .ok_or_else(|| "NOT_FOUND: Approval not found".into())
}
fn approval_view(row: &Value, now: i64) -> Result<Value, String> {
    let command: ControlCommand = stored(row, "command")?;
    let frozen: FrozenTarget = stored(row, "target")?;
    let mut view = json!({"settlement":settlement(row,now)?,"command":command,"target":frozen.target,"consequence":describe_consequence(&command,&frozen.target)});
    let receipt: Value = stored(row, "receipt")?;
    for field in ["reason", "requester_title"] {
        if let Some(value) = receipt.get(field) {
            view[field] = value.clone();
        }
    }
    match stored::<Actor>(row, "incarnation")? {
        Actor::Native {
            listener_id,
            host_id,
            ..
        } => {
            view["requester_listener_id"] = json!(listener_id);
            view["requester_host_id"] = json!(host_id);
        }
        Actor::Hosted { listener_id, .. } => view["requester_listener_id"] = json!(listener_id),
        Actor::Human => {}
    }
    Ok(view)
}
fn hint(events: &mut Vec<Value>) {
    events.push(json!({"type":"kv"}));
}

fn submit(
    c: &Connection,
    p: &Value,
    principal: &Value,
    pid: &str,
    op: &str,
    fallback: Policy,
    events: &mut Vec<Value>,
) -> Result<Value, String> {
    let now = now_ms();
    let who = actor(p, principal)?;
    let incarnation = encode(&who)?;
    let mut command: ControlCommand = decode(&p["command"])?;
    let reviewed = op == "node_control_reviewed";
    let node_review = reviewed.then(|| &p["review"]);
    if reviewed {
        human(p, principal)?;
    }
    let agent_tool = op == "agent_control";
    if agent_tool && who == Actor::Human {
        return Err(NO_BINDING.into());
    }
    if !agent_tool
        && !matches!(
            (op, &command),
            (
                "node_control" | "node_control_reviewed",
                ControlCommand::Node(_)
            ) | ("host_control", ControlCommand::Device(_))
        )
    {
        return Err("INVALID_INPUT: Command kind does not match control operation".into());
    }
    let intent = encode(&command)?;
    let review_stamp = p
        .get("expected_stop")
        .map(|review| hash(&review.to_string()));
    let node_review_stamp = node_review.map(|review| hash(&review.to_string()));
    let reason = match p.get("reason").filter(|_| agent_tool) {
        None | Some(Value::Null) => Value::Null,
        Some(Value::String(reason)) if reason.chars().count() <= 300 => json!(reason),
        _ => return Err("INVALID_INPUT: reason must be at most 300 characters".into()),
    };
    let key = bounded(p, "idempotency_key")?;
    let args = [json!(pid), json!(incarnation), json!(key)];
    if let Some(old) = one(c,"SELECT * FROM hub_management_approvals WHERE principal_id=? AND incarnation=? AND idempotency_key=?",&args)? {
        if n(&old,"retain_until_ms") > now {
            let mut receipt: Value = stored(&old, "receipt")?;
            let matches = if agent_tool {
                receipt["requested_command"] == intent && receipt["reason"] == reason
            } else {
                receipt["requested_command"].is_null() && old["command"] == intent
                    && receipt["stop_review_stamp"].as_str() == review_stamp.as_deref()
                    && receipt["node_review_stamp"].as_str() == node_review_stamp.as_deref()
            };
            if !matches {
                return Err("IDEMPOTENCY_CONFLICT: Key already used for another control".into());
            }
            if agent_tool && matches!(who, Actor::Hosted { .. }) {
                // Match the original request, but report the current decision and execution.
                let current = wire(&settlement(&old, now)?)?;
                let (Value::Object(fields), Value::Object(status)) = (&mut receipt, current) else {
                    return Err("STATE_ERROR: Invalid control receipt".into());
                };
                fields.extend(status);
            }
            return Ok(receipt);
        }
        c.execute("DELETE FROM hub_management_approvals WHERE principal_id=? AND incarnation=? AND idempotency_key=?",&args)?;
    }
    if who != Actor::Human && !actor_live(c, pid, &who, now)? {
        return Err(NO_BINDING.into());
    }
    if agent_tool {
        match &mut command {
            ControlCommand::Node(node) => {
                node.listener_id = resolve_node_address(c, pid, &node.listener_id)?;
                if let Some(device) = &mut node.device {
                    *device = resolve_device_name(c, pid, device, now)?;
                }
            }
            ControlCommand::Device(device) => {
                device.host_id = resolve_device_name(c, pid, &device.host_id, now)?;
            }
        }
    }
    if matches!(
        &command,
        ControlCommand::Node(NodeCommand {
            action: NodeAction::SetScope { .. },
            ..
        })
    ) && fallback != Policy::Ask
    {
        return Err("INVALID_INPUT: Scope management requires OIDC".into());
    }
    if let Some(expected) = p.get("expected_revision").filter(|value| !value.is_null()) {
        let ControlCommand::Device(DeviceCommand { host_id, action }) = &command else {
            return Err("INVALID_INPUT: expected_revision requires a device command".into());
        };
        let expected = expected
            .as_i64()
            .filter(|r| *r >= 0)
            .ok_or("INVALID_INPUT: Invalid expected_revision")?;
        let row = device_row(c, pid, host_id)?;
        let desired = n(&row, "desired_revision");
        let current = match action {
            DeviceAction::SetAutoListen { .. } => desired,
            DeviceAction::StopAll => desired.max(n(&row, "stop_all_revision")),
        };
        if current != expected {
            return Err(STALE.into());
        }
    }
    if let ControlCommand::Node(node) = &command {
        if matches!(
            node.action,
            NodeAction::Rename { .. } | NodeAction::SetScope { .. }
        ) {
            if !agent_tool && node.device.is_some() {
                return Err("INVALID_INPUT: Node control does not accept device".into());
            }
            if agent_tool
                && node.device.is_none()
                && hosts(&owned_node(c, pid, &node.listener_id)?.1, now).len() > 1
            {
                return Err("INVALID_INPUT: Specify device for this session".into());
            }
        }
    }
    if let (Some(review), ControlCommand::Node(node)) = (node_review, &command) {
        let (_, reg) = owned_node(c, pid, &node.listener_id)?;
        let current = match &node.action {
            NodeAction::SetScope { .. } => Some(json!(HubEngine::directory_scope_generation(&reg))),
            NodeAction::Rename { .. } => HubEngine::directory_node_review(&reg, None, now as u64),
            NodeAction::Stop | NodeAction::Pin | NodeAction::Unpin => node
                .device
                .as_deref()
                .and_then(|host| HubEngine::directory_node_review(&reg, Some(host), now as u64)),
        };
        if current.as_ref() != Some(review) {
            return Err(STALE.into());
        }
    }
    let frozen = resolve_target(c, pid, &command, now, None)?;
    // A reviewed desktop stop also disables Auto-Listen. Legacy bulk stops
    // only fence attachments. Compare the review inside the write transaction.
    let reviewed_host = if let Some(review) = p.get("expected_stop") {
        human(p, principal)?;
        let ControlCommand::Device(DeviceCommand {
            host_id,
            action: DeviceAction::StopAll,
        }) = &command
        else {
            return Err("INVALID_INPUT: Stop review requires a bulk stop".into());
        };
        let row = device_row(c, pid, host_id)?;
        let auto = row["desired_auto_listen"]
            .as_i64()
            .or_else(|| row["reported_auto_listen"].as_i64())
            .ok_or(STALE)?
            != 0;
        if review["device_incarnation"] != frozen.stamp
            || review["affected_enrollments"] != wire(&frozen.affected)?
            || review["desired_revision"] != n(&row, "desired_revision")
            || review["stop_all_revision"] != n(&row, "stop_all_revision")
            || review["auto_listen"] != auto
        {
            return Err(STALE.into());
        }
        Some(host_id)
    } else {
        None
    };
    // Capture the verified requester before execution can rename or retire it.
    let requester_title = match &who {
        Actor::Native { listener_id, .. } | Actor::Hosted { listener_id, .. } => {
            owned_node(c, pid, listener_id)?.1["title"]
                .as_str()
                .map(str::to_owned)
        }
        Actor::Human => None,
    };
    let pending = if who == Actor::Human || self_control(&who, &frozen.target) {
        false
    } else {
        match policy(c, pid, fallback)? {
            Policy::Off => return Err("FORBIDDEN: Cross-session management is off".into()),
            Policy::Allow => false,
            Policy::Ask => one(
                c,
                "SELECT 1 FROM hub_session_grants WHERE principal_id=? AND incarnation=?",
                &args[..2],
            )?
            .is_none(),
        }
    };
    let revision = if pending {
        None
    } else {
        let revision = apply(c, pid, &command, &frozen, now)?;
        if let Some(host) = reviewed_host {
            c.execute("UPDATE hub_device_control SET desired_auto_listen=0,desired_revision=? WHERE principal_id=? AND host_id=?", &[json!(revision),json!(pid),json!(host)])?;
        }
        Some(revision)
    };
    let status = SettlementStatus {
        approval_id: random_id("ap_")?,
        decision_status: if pending {
            DecisionStatus::Pending
        } else {
            DecisionStatus::NotRequired
        },
        execution_status: if pending {
            ExecutionStatus::NotExecuted
        } else {
            ExecutionStatus::Committed
        },
        grant_status: GrantStatus::Unchanged,
        control_revision: revision,
        expires_at_ms: now + APPROVAL_MS,
    };
    let mut receipt = wire(&status)?;
    if let Some(stamp) = review_stamp {
        receipt["stop_review_stamp"] = json!(stamp);
    }
    if let Some(stamp) = node_review_stamp {
        receipt["node_review_stamp"] = json!(stamp);
    }
    if let Some(title) = requester_title {
        receipt["requester_title"] = json!(title);
    }
    if !reason.is_null() {
        receipt["reason"] = reason;
    }
    if agent_tool {
        // Replays match the submitted spelling, even if a stopped device's
        // name no longer resolves. Settlement always uses the frozen target.
        receipt["requested_command"] = json!(intent);
    }
    c.execute("INSERT INTO hub_management_approvals(approval_id,principal_id,incarnation,idempotency_key,command,target,receipt,expires_at_ms,retain_until_ms,decision_status,execution_status,grant_status,control_revision) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)",&[json!(status.approval_id),json!(pid),json!(incarnation),json!(key),json!(encode(&command)?),json!(encode(&frozen)?),json!(encode(&receipt)?),json!(status.expires_at_ms),json!(now+RETENTION_MS),receipt["decision_status"].clone(),receipt["execution_status"].clone(),receipt["grant_status"].clone(),json!(revision)])?;
    hint(events);
    Ok(receipt)
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[serde(crate = "ureq::serde")]
enum Decision {
    Deny,
    Approve,
    Trust,
}
fn decide(
    c: &Connection,
    row: &Value,
    choice: Decision,
    fallback: Policy,
    now: i64,
    events: &mut Vec<Value>,
) -> Result<Value, String> {
    let mut status = settlement(row, now)?;
    if status.decision_status != DecisionStatus::Pending {
        return Err("INVALID_INPUT: Approval is no longer pending".into());
    }
    let pid = s(row, "principal_id");
    let who: Actor = stored(row, "incarnation")?;
    if choice == Decision::Deny {
        status.decision_status = DecisionStatus::Denied;
    } else {
        status.decision_status = DecisionStatus::Approved;
        let command = stored(row, "command")?;
        let frozen: FrozenTarget = stored(row, "target")?;
        status.execution_status = ExecutionStatus::Superseded;
        if policy(c, pid, fallback)? != Policy::Off && actor_live(c, pid, &who, now)? {
            let unchanged = match resolve_target(c, pid, &command, now, Some(&frozen)) {
                Ok(current) => current == frozen,
                Err(e)
                    if matches!(
                        legacy_hub_error(&e).0,
                        ErrorCode::ListenerNotFound
                            | ErrorCode::Forbidden
                            | ErrorCode::InvalidInput
                            | ErrorCode::DeviceUpgradeRequired
                    ) =>
                {
                    false
                }
                Err(e) => return Err(e),
            };
            if unchanged {
                status.control_revision = Some(apply(c, pid, &command, &frozen, now)?);
                status.execution_status = ExecutionStatus::Committed;
                if choice == Decision::Trust && actor_live(c, pid, &who, now)? {
                    c.execute("INSERT OR IGNORE INTO hub_session_grants(principal_id,incarnation,granted_ms) VALUES(?,?,?)",&[json!(pid),row["incarnation"].clone(),json!(now)])?;
                    status.grant_status = GrantStatus::Granted;
                }
            }
        }
    }
    let response = wire(&status)?;
    c.execute("UPDATE hub_management_approvals SET decision_status=?,execution_status=?,grant_status=?,control_revision=? WHERE approval_id=?",&[response["decision_status"].clone(),response["execution_status"].clone(),response["grant_status"].clone(),response["control_revision"].clone(),json!(status.approval_id)])?;
    if stored::<Value>(row, "receipt")?["requested_command"].is_string() {
        c.execute("SAVEPOINT approval_wake", &[])?;
        let before = events.len();
        if let Err(error) = wake_requester(c, pid, &who, now, events) {
            c.execute("ROLLBACK TO approval_wake", &[])?;
            events.truncate(before);
            eprintln!(
                "Could not enqueue management settlement wake: {}",
                legacy_hub_error(&error).0.wire()
            );
        }
        c.execute("RELEASE approval_wake", &[])?;
    }
    hint(events);
    Ok(response)
}

fn wake_requester(
    c: &Connection,
    pid: &str,
    who: &Actor,
    now: i64,
    events: &mut Vec<Value>,
) -> Result<(), String> {
    let (id, host) = match who {
        Actor::Native {
            listener_id,
            host_id,
            ..
        } => (listener_id, host_id.as_str()),
        Actor::Hosted { listener_id, .. } => (listener_id, "hub"),
        Actor::Human => return Ok(()),
    };
    if !actor_live(c, pid, who, now)? {
        return Ok(());
    }
    let (_, reg) = owned_node(c, pid, id)?;
    if !routes(&reg, host).any(|(_, route)| {
        attachment_availability(route, now as u64) == "ACTIVE"
            && match who {
                Actor::Native {
                    owner_token_hash, ..
                } => constant_eq(&hash(s(route, "owner_token")), owner_token_hash),
                _ => true,
            }
    }) {
        return Ok(());
    }
    // The normal signal pipeline wakes native and hosted listeners. Do not put
    // the approval ID, decision or reason on a shared Node's signaling routes.
    let data = json!({"signal_id":random_id("sig_")?, "to":id,
        "target_generation":reg["binding_generation"],
        "from":{"principal_id":pid,"user":"cito","host_name":"Hub","title":"Cito Hub"},
        "message":"A management request settled. Check cito_devices for its receipt."});
    let principal = principal_wire(pid);
    publish_payload(
        c,
        &format!("cito.signal.{id}"),
        &data,
        None,
        None,
        Caller {
            principal: Some(&principal),
            remote_ingress: Some(true),
        },
        events,
    )?;
    Ok(())
}

pub(super) fn mcp_rpc(op: &str) -> bool {
    matches!(
        op,
        "node_control" | "host_control" | "approvals" | "agent_inventory" | "agent_control"
    )
}
pub(super) fn is_management_rpc(op: &str) -> bool {
    mcp_rpc(op)
        || matches!(
            op,
            "management_policy"
                | "session_grants"
                | "approval_decide"
                | "device_control_get"
                | "device_control_report"
                | "device_set_host_name"
                | "attachment_control_get"
                | "node_control_reviewed"
        )
}
pub(super) fn is_read_rpc(op: &str, params: &Value) -> bool {
    match op {
        "agent_inventory" | "approvals" | "device_control_get" | "attachment_control_get" => true,
        "management_policy" => params.get("policy").is_none(),
        "session_grants" => params.get("revoke_grant_id").is_none(),
        _ => false,
    }
}

// Walk only this account's authoritative records, including the older OIDC key.
fn visit_owned(
    c: &Connection,
    pid: &str,
    mut visit: impl FnMut(Value) -> Result<bool, String>,
) -> Result<(), String> {
    c.query_while("SELECT key,CAST(value AS TEXT) AS value FROM hub_kv WHERE principal_id IN (?,?) ORDER BY key",
        &[json!(pid),json!(alternate_oidc_principal(pid))], |row| {
            let reg = parse(&row,"value");
            if reg["listener_id"] == row["key"] && same(pid, &reg) {
                return visit(reg);
            }
            Ok(true)
        })
}

fn inventory_routes(reg: &Value, now: i64) -> impl Iterator<Item = &Value> {
    reg["channels"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
        .chain((reg.get("channels").is_none()).then_some(reg))
        .filter(move |route| live(route, now) && !s(route, "host_id").is_empty())
}

fn resolve_device_name(
    c: &Connection,
    pid: &str,
    selector: &str,
    now: i64,
) -> Result<String, String> {
    check_id(selector)?;
    if selector.eq_ignore_ascii_case("local") {
        return Err("INVALID_INPUT: Select an exact device ID or name, not local".into());
    }
    let (mut exact, mut matching, mut ambiguous) = (false, None::<String>, false);
    visit_owned(c, pid, |reg| {
        for route in inventory_routes(&reg, now) {
            let host = s(route, "host_id");
            if host == selector {
                exact = true;
                return Ok(false);
            }
            let control = device_row(c, pid, host)?;
            if ReportedDeviceNames::read(&reg, route)
                .effective(control["custom_host_name"].as_str())
                .is_some_and(|name| name.eq_ignore_ascii_case(selector))
            {
                if matching.as_deref().is_some_and(|other| other != host) {
                    ambiguous = true;
                }
                matching.get_or_insert_with(|| host.to_owned());
            }
        }
        Ok(true)
    })?;
    if exact {
        Ok(selector.into())
    } else if ambiguous {
        Err("INVALID_INPUT: Ambiguous device name; specify its device ID".into())
    } else {
        Ok(matching.unwrap_or_else(|| selector.into()))
    }
}

fn resolve_node_address(c: &Connection, pid: &str, selector: &str) -> Result<String, String> {
    use crate::core::mcp_protocol::NodeAddress;
    match NodeAddress::parse(selector) {
        Some(NodeAddress::Canonical(id)) => Ok(id),
        Some(address @ NodeAddress::Alias(..)) => {
            let mut found = None;
            let mut ambiguous = false;
            visit_owned(c, pid, |reg| {
                if !agent(&reg) || !address.matches(&reg, true) {
                    return Ok(true);
                }
                let id = s(&reg, "listener_id");
                if address.exact_legacy_match(id) {
                    // visit_owned visits authoritative, unique keys.
                    found = Some(id.to_owned());
                    ambiguous = false;
                    return Ok(false);
                }
                if found.is_some() {
                    ambiguous = true;
                } else {
                    found = Some(id.to_owned());
                }
                Ok(true)
            })?;
            if ambiguous {
                return Err("INVALID_INPUT: Ambiguous target; specify its listener ID".into());
            }
            found.ok_or_else(|| "LISTENER_NOT_FOUND: Control target not found".into())
        }
        _ => Err("INVALID_INPUT: Invalid agent target address".into()),
    }
}

fn agent_inventory(
    c: &Connection,
    p: &Value,
    principal: &Value,
    pid: &str,
    fallback: Policy,
    now: i64,
) -> Result<Value, String> {
    const LIST_LIMIT: usize = 50;
    const INVENTORY_BUDGET: usize = 2 * 1024 * 1024;
    let who = p.get("caller").map(|_| actor(p, principal)).transpose()?;
    let mut pending = Vec::new();
    let mut recent = Vec::new();
    let mut trusted_manager = false;
    let exact = p.get("approval_id").is_some();
    if let Some(who) = who {
        let incarnation = encode(&who)?;
        let args = [json!(pid), json!(incarnation)];
        trusted_manager = actor_live(c, pid, &who, now)?
            && one(
                c,
                "SELECT 1 FROM hub_session_grants WHERE principal_id=? AND incarnation=?",
                &args,
            )?
            .is_some();
        if p.get("approval_id").is_some() {
            let row = self::approval(c, &bounded(p, "approval_id")?, now)?;
            if row["principal_id"] != pid || !constant_eq(s(&row, "incarnation"), &incarnation) {
                return Err("NOT_FOUND: Approval not found".into());
            }
            let view = approval_view(&row, now)?;
            if view["settlement"]["decision_status"] == "pending" {
                pending.push(view);
            } else {
                recent.push(view);
            }
        } else {
            let params = [
                args[0].clone(),
                args[1].clone(),
                json!(now),
                json!(LIST_LIMIT),
            ];
            for (list, predicate) in [
                (
                    &mut pending,
                    "decision_status='pending' AND expires_at_ms>?3",
                ),
                (
                    &mut recent,
                    "NOT (decision_status='pending' AND expires_at_ms>?3)",
                ),
            ] {
                c.query_while(&format!("SELECT * FROM hub_management_approvals WHERE principal_id=?1 AND incarnation=?2 AND retain_until_ms>?3 AND ({predicate}) ORDER BY expires_at_ms DESC, rowid DESC LIMIT ?4"), &params, |row| {
                    list.push(approval_view(&row,now)?);
                    Ok(true)
                })?;
            }
        }
    } else if p.get("approval_id").is_some() {
        return Err("NOT_FOUND: Approval not found".into());
    }
    let mut devices = std::collections::BTreeMap::<String, Value>::new();
    // An exact receipt is intentionally independent of the size or health of Fleet.
    if !exact {
        let (_, human) = find_human(c, &principal_wire(pid))?;
        let mut remaining = INVENTORY_BUDGET;
        visit_owned(c, pid, |reg| {
            if !agent(&reg) && reg["harness"] != "human" {
                return Ok(true);
            }
            let mut seen = std::collections::BTreeSet::new();
            for route in inventory_routes(&reg, now) {
                let host = s(route, "host_id");
                if !seen.insert(host) {
                    continue;
                }
                let budget = |remaining: &mut usize, row: &Value| -> Result<(), String> {
                    *remaining = remaining
                        .checked_sub(row.to_string().len() + 1)
                        .ok_or("RESOURCE_LIMIT: Device inventory exceeds response budget")?;
                    Ok(())
                };
                let device = match devices.entry(host.to_owned()) {
                    std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        let control = device_row(c, pid, host)?;
                        let incarnation =
                            human.as_ref().and_then(|reg| device_route(reg, host, now));
                        let status = project_device_status(
                            &control,
                            host,
                            incarnation.as_ref().map(|(inc, _)| inc.as_str()),
                        );
                        let names = human
                            .as_ref()
                            .and_then(|reg| {
                                human_device_attachment(reg, host)
                                    .map(|route| ReportedDeviceNames::read(reg, route))
                            })
                            .unwrap_or_else(|| ReportedDeviceNames::read(&reg, route));
                        let mut row = device_name_view(
                            host,
                            control["custom_host_name"].as_str(),
                            names,
                            true,
                        );
                        // Preserve the original inventory type for legacy clients.
                        if row["host_name"].is_null() {
                            row["host_name"] = json!("");
                        }
                        merge(
                            &mut row,
                            &json!({"capabilities":{"remote_management":status["supports_remote_management"]},
                            "desired_auto_listen":status["desired_auto_listen"],"reported_auto_listen":status["reported_auto_listen"],"sessions":[]}),
                        );
                        budget(&mut remaining, &row)?;
                        entry.insert(row)
                    }
                };
                if agent(&reg) {
                    let session = json!({"listener_id":reg["listener_id"],"public_id":reg["public_id"],"harness":reg["harness"],
                        "session_id":reg["session_id"],"title":reg["title"],"scope":reg["scope"],"listen_mode":route["listen_mode"],
                        "availability":attachment_availability(route,now as u64)});
                    budget(&mut remaining, &session)?;
                    if let Some(sessions) = device["sessions"].as_array_mut() {
                        sessions.push(session);
                    }
                }
            }
            Ok(true)
        })?;
    }
    Ok(
        json!({"agent_management_policy":policy(c,pid,fallback)?,"trusted_manager":trusted_manager,
        "devices":devices.into_values().collect::<Vec<_>>(),"pending_approvals":pending,"recent_approvals":recent}),
    )
}

pub(super) fn hosted_proof(
    c: &Connection,
    principal: &Value,
    listener: Option<&str>,
    proof: &Value,
    approval_id: &Value,
) -> Result<Option<Value>, String> {
    let Some(proof) = proof.as_str() else {
        return Ok(None);
    };
    check_id(proof)?;
    let pid = canonical(required(principal, "principal_id")?);
    let proof_hash = hash(proof);
    let from_receipt = if let Some(id) = approval_id.as_str() {
        let row = approval(c, id, now_ms())?;
        match stored::<Actor>(&row, "incarnation")? {
            Actor::Hosted {
                listener_id,
                proof_hash: stored,
            } if row["principal_id"] == pid && constant_eq(&stored, &proof_hash) => {
                Some(listener_id)
            }
            _ => return Err("NOT_FOUND: Approval not found".into()),
        }
    } else {
        None
    };
    let id = match (listener, from_receipt) {
        (Some(listener), Some(id)) if id != listener => {
            return Err("NOT_FOUND: Approval not found".into())
        }
        (Some(listener), _) => listener.into(),
        (_, Some(id)) => id,
        _ => one(
            c,
            "SELECT listener_id FROM hub_cloud_bindings WHERE principal_id=? AND proof_hash=?",
            &[json!(pid), json!(proof_hash)],
        )?
        .and_then(|row| row["listener_id"].as_str().map(str::to_owned))
        .ok_or(NO_BINDING)?,
    };
    Ok(Some(
        json!({"kind":"hosted","listener_id":id,"cloud_binding_proof":proof}),
    ))
}

fn management_summary(
    c: &Connection,
    pid: &str,
    fallback: Policy,
    now: i64,
) -> Result<Value, String> {
    let mut count = 0_u64;
    c.query_while(
        "SELECT incarnation FROM hub_session_grants WHERE principal_id=?",
        &[json!(pid)],
        |row| {
            count += u64::from(actor_live(c, pid, &stored(&row, "incarnation")?, now)?);
            Ok(true)
        },
    )?;
    Ok(
        json!({"management_policy":policy(c,pid,fallback)?, "trusted_manager":count > 0, "active_grant_count":count}),
    )
}

impl HubEngine {
    /// Read the embedded Hub's effective policy and live grants.
    /// Projection must not prune grants or go through a mutating RPC transaction.
    pub(in crate::core) fn management_summary(&self, principal: &Value) -> Result<Value, String> {
        human(&Value::Null, principal)?;
        let pid = canonical(required(principal, "principal_id")?);
        self.inner.db.read_transaction(|c| {
            management_summary(c, &pid, self.inner.management_default, now_ms())
        })
    }

    pub(super) fn management_rpc(
        &self,
        c: &Connection,
        op: &str,
        p: &Value,
        caller: Option<&Value>,
        events: &mut Vec<Value>,
    ) -> Result<Value, String> {
        let principal = caller.ok_or("FORBIDDEN: Authenticated principal required")?;
        // Hosted token MCP deliberately has one stable principal. Shared-bearer humans
        // can manage that principal without rewriting their legacy native registrations.
        let pid = match p.get("principal_id") {
            None => canonical(required(principal, "principal_id")?),
            Some(v)
                if v == "token#hub"
                    && principal["auth_mode"] == "token"
                    && !matches!(
                        op,
                        "host_control"
                            | "device_control_get"
                            | "device_control_report"
                            | "device_set_host_name"
                    )
                    && principal["management_mcp"] != true =>
            {
                "token#hub".into()
            }
            _ => return Err("FORBIDDEN: Management principal mismatch".into()),
        };
        let fallback = self.inner.management_default;
        let now = now_ms();
        match op {
            "node_control" | "node_control_reviewed" | "host_control" | "agent_control" => {
                submit(c, p, principal, &pid, op, fallback, events)
            }
            "agent_inventory" => agent_inventory(c, p, principal, &pid, fallback, now),
            "management_policy" => {
                human(p, principal)?;
                if let Some(requested) = p.get("policy") {
                    let requested: Policy = decode(requested)?;
                    c.execute("INSERT INTO hub_management_policy(principal_id,policy) VALUES(?,?) ON CONFLICT(principal_id) DO UPDATE SET policy=excluded.policy",&[json!(pid),wire(&requested)?])?;
                    hint(events);
                }
                Ok(
                    json!({"policy":policy(c,&pid,fallback)?,"trust_domain":if fallback == Policy::Ask {"oidc_audience"} else {"cooperative"}}),
                )
            }
            "session_grants" => {
                human(p, principal)?;
                let revoke = p
                    .get("revoke_grant_id")
                    .map(|_| bounded(p, "revoke_grant_id"))
                    .transpose()?;
                let mut entries = Vec::new();
                for row in c.query("SELECT incarnation,granted_ms FROM hub_session_grants WHERE principal_id=? ORDER BY granted_ms DESC",&[json!(pid)])? {
                    if !actor_live(c, &pid, &stored(&row,"incarnation")?, now)? { continue; }
                    let id = hash(s(&row,"incarnation"));
                    if revoke.as_deref() == Some(&id) {
                        c.execute("DELETE FROM hub_session_grants WHERE principal_id=? AND incarnation=?",&[json!(pid),row["incarnation"].clone()])?;
                        hint(events);
                    } else {
                        let incarnation = parse(&row,"incarnation");
                        entries.push(json!({"grant_id":id,"listener_id":incarnation["listener_id"],"host_id":incarnation["host_id"],"kind":incarnation["kind"],"granted_ms":row["granted_ms"]}));
                    }
                }
                Ok(json!({"grants":entries,"policy":policy(c,&pid,fallback)?}))
            }
            "approvals" => {
                if p.get("approval_id").is_some() {
                    let row = approval(c, &bounded(p, "approval_id")?, now)?;
                    let who = actor(p, principal)?;
                    if row["principal_id"] != pid
                        || who != Actor::Human
                            && !constant_eq(s(&row, "incarnation"), &encode(&who)?)
                    {
                        return Err("NOT_FOUND: Approval not found".into());
                    }
                    return approval_view(&row, now);
                }
                human(p, principal)?;
                let after = p
                    .get("after_approval_id")
                    .map(|_| bounded(p, "after_approval_id"))
                    .transpose()?
                    .unwrap_or_default();
                let rows = c.query("SELECT * FROM hub_management_approvals WHERE principal_id=? AND approval_id>? AND retain_until_ms>? ORDER BY approval_id LIMIT 51",&[json!(pid),json!(after),json!(now)])?;
                let entries = rows
                    .iter()
                    .take(50)
                    .map(|row| approval_view(row, now))
                    .collect::<Result<Vec<_>, _>>()?;
                let mut inventory = if after.is_empty() {
                    management_summary(c, &pid, fallback, now)?
                } else {
                    json!({})
                };
                inventory["approvals"] = json!(entries);
                inventory["next_cursor"] =
                    json!((rows.len() > 50).then(|| &rows[49]["approval_id"]));
                Ok(inventory)
            }
            "approval_decide" => {
                human(p, principal)?;
                let row = approval(c, &bounded(p, "approval_id")?, now)?;
                if row["principal_id"] != pid {
                    return Err("NOT_FOUND: Approval not found".into());
                }
                decide(c, &row, decode(&p["decision"])?, fallback, now, events)
            }
            "attachment_control_get" => {
                human(p, principal)?;
                let host = bounded(p, "host_id")?;
                let harness = bounded(p, "harness")?;
                let session = bounded(p, "session_id")?;
                Ok(attachment_control(
                    c,
                    &json!({"principal_id":pid,"harness":harness,"session_id":session}),
                    &host,
                )?)
            }
            "device_control_get" => {
                human(p, principal)?;
                device_status(c, &pid, &bounded(p, "host_id")?)
            }
            "device_set_host_name" => set_device_host_name(c, &pid, principal, p, now, events),
            "device_control_report" => {
                let (report, changed) = report_device(c, &pid, principal, p, now)?;
                if changed {
                    hint(events);
                }
                Ok(report)
            }
            _ => unreachable!("Management RPC admission and dispatch differ"),
        }
    }
}

struct Primary {
    stamp: String,
    chat: Value,
    user: Value,
    config: Value,
}

fn primary(c: &Connection, plugin: &ChannelPlugin, pid: &str) -> Result<Option<Primary>, String> {
    let (service_cfg, state) = service(c, &plugin.id)?;
    if !plugin.channel.interactive_approvals
        || inbound_mode(&state) != "primary"
        || !ready(plugin, &service_cfg, "hub")
    {
        return Ok(None);
    }
    let Some(binding) = channel_binding(c, &plugin.id, pid)?.filter(|r| r["enabled"] == 1) else {
        return Ok(None);
    };
    let config = parse(&binding, "user_config_json");
    if s(&config, "_external_chat_id").is_empty()
        || s(&config, "_external_user_id").is_empty()
        || !ready(plugin, &config, "user")
    {
        return Ok(None);
    }
    let epoch = one(
        c,
        "SELECT config_generation FROM hub_plugin_services WHERE plugin_id=?",
        &[json!(plugin.id)],
    )?
    .ok_or("STATE_ERROR: Missing approval service")?;
    let stamp = hash(
        &json!([
            epoch["config_generation"],
            binding["principal_id"],
            binding["binding_generation"],
            config["_external_chat_id"],
            config["_external_user_id"]
        ])
        .to_string(),
    );
    Ok(Some(Primary {
        stamp,
        chat: config["_external_chat_id"].clone(),
        user: config["_external_user_id"].clone(),
        config,
    }))
}

fn issued_card(
    c: &Connection,
    plugin: &ChannelPlugin,
    row: &Value,
    frame: &Value,
) -> Result<Value, String> {
    for field in ["card_id", "external_chat_id", "external_user_id"] {
        check_id(required(frame, field)?)?;
    }
    let destination = primary(c, plugin, s(row, "principal_id"))?
        .ok_or("FORBIDDEN: Enabled Primary binding required")?;
    let issued = one(
        c,
        "SELECT * FROM hub_approval_cards WHERE approval_id=? AND plugin_id=?",
        &[row["approval_id"].clone(), json!(plugin.id)],
    )?
    .ok_or("FORBIDDEN: Approval card was not issued")?;
    if issued["card_id"] != frame["card_id"]
        || issued["binding_stamp"] != destination.stamp
        || destination.chat != frame["external_chat_id"]
        || destination.user != frame["external_user_id"]
    {
        return Err(
            "FORBIDDEN: Approval card or sender no longer matches its Primary binding".into(),
        );
    }
    Ok(issued)
}

impl HubEngine {
    pub(super) fn replay_approvals(
        &self,
        plugin: &ChannelPlugin,
        process: &ChannelProcess,
    ) -> Result<(), String> {
        if !plugin.channel.interactive_approvals {
            return Ok(());
        }
        let candidates = self.inner.db.read(|c| {
            let mut ids = Vec::new();
            let mut destinations = HashMap::new();
            let now = now_ms();
            c.query_while("SELECT a.approval_id,a.principal_id,d.binding_stamp,d.sent,d.next_retry_ms,(a.decision_status='pending' AND a.expires_at_ms>?2) AS pending FROM hub_management_approvals a LEFT JOIN hub_approval_cards d ON d.approval_id=a.approval_id AND d.plugin_id=?1 WHERE a.retain_until_ms>?2 AND ((a.decision_status='pending' AND a.expires_at_ms>?2) OR (d.sent=1 AND d.notified=0)) ORDER BY a.expires_at_ms",&[json!(plugin.id),json!(now)], |r| {
                let pid = s(&r,"principal_id");
                let current = match destinations.entry(pid.to_owned()) {
                    std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::hash_map::Entry::Vacant(entry) => entry.insert(primary(c,plugin,pid)?.map(|dest|dest.stamp)),
                };
                if current.as_ref().is_some_and(|stamp| {
                    if r["binding_stamp"] != *stamp { return r["pending"] == 1; }
                    (r["pending"] == 0 || r["sent"] != 1) && n(&r,"next_retry_ms") <= now
                }) {
                    ids.push(s(&r,"approval_id").to_owned());
                }
                Ok(ids.len()<32)
            })?;
            Ok(ids)
        })?;
        for id in &candidates {
            let Some(frame) = self.inner.db.transaction(|c| {
                let now = now_ms();
                let row = approval(c,id,now)?;
                let Some(destination) = primary(c,plugin,s(&row,"principal_id"))? else { return Ok(None); };
                let card = one(c,"SELECT * FROM hub_approval_cards WHERE approval_id=? AND plugin_id=?",&[json!(id),json!(plugin.id)])?.unwrap_or(Value::Null);
                let status = settlement(&row,now)?;
                let pending = status.decision_status == DecisionStatus::Pending;
                let card_id = if card["binding_stamp"] != destination.stamp {
                    if !pending { return Ok(None); }
                    let token = random_id("card_")?;
                    c.execute("INSERT INTO hub_approval_cards(approval_id,plugin_id,card_id,binding_stamp) VALUES(?,?,?,?) ON CONFLICT(approval_id,plugin_id) DO UPDATE SET card_id=excluded.card_id,binding_stamp=excluded.binding_stamp,sent=0,notified=0,external_message_ref=NULL,attempts=0",&[json!(id),json!(plugin.id),json!(token),json!(destination.stamp)])?;
                    token
                } else {
                    let needs_delivery = card["sent"] != 1;
                    if n(&card,"next_retry_ms") > now || card["notified"] == 1 || needs_delivery != pending { return Ok(None); }
                    s(&card,"card_id").to_owned()
                };
                // Reserve an attempt, not a delivery. A missing receipt (including
                // a process exit) releases the reservation after a bounded lease.
                c.execute("UPDATE hub_approval_cards SET next_retry_ms=?, attempts=attempts+1 WHERE approval_id=? AND plugin_id=?", &[json!(now+15_000),json!(id),json!(plugin.id)])?;
                let view = approval_view(&row,now)?;
                let attempt = if card["card_id"] == card_id { n(&card,"attempts") + 1 } else { 1 };
                let mut frame = json!({"approval_id":id,"card_id":card_id,"external_chat_id":destination.chat,"external_user_id":destination.user,"consequence":view["consequence"],"expires_at_ms":status.expires_at_ms,"attempt":attempt,"claim_until_ms":now+15_000});
                if pending {
                    frame["op"] = json!("deliver_approval");
                    frame["user_config"] = destination.config;
                } else {
                    frame["op"] = json!("on_approval_settled");
                    frame["external_message_ref"] = card["external_message_ref"].clone();
                    frame["settlement"] = json!(status);
                }
                Ok(Some(frame))
            })? else { continue };
            process.send(&frame)?;
        }
        Ok(())
    }

    pub(super) fn approval_allowed(&self, id: &str, frame: &Value) -> Result<bool, String> {
        let plugin = self.plugin(id)?;
        let approval_id = bounded(frame, "approval_id")?;
        self.inner.db.read_transaction(|c| {
            if !self.inner.channels_active.load(Ordering::Acquire) {
                return Ok(false);
            }
            let now = now_ms();
            let row = approval(c, &approval_id, now)?;
            let card = issued_card(c, &plugin, &row, frame)?;
            Ok(
                settlement(&row, now)?.decision_status == DecisionStatus::Pending
                    && card["sent"] == 0
                    && n(&card, "attempts") > 0
                    && card["attempts"] == frame["attempt"]
                    && card["next_retry_ms"] == frame["claim_until_ms"]
                    && n(&card, "next_retry_ms") > now,
            )
        })
    }

    pub(super) fn approval_receipt(&self, id: &str, frame: &Value) -> Result<Value, String> {
        let plugin = self.plugin(id)?;
        let approval_id = bounded(frame, "approval_id")?;
        let delivery = frame["op"] == "approval_delivered";
        self.inner.db.transaction(|c| {
            if !self.inner.channels_active.load(Ordering::Acquire) { return Err("FORBIDDEN: Human channels are disabled".into()); }
            let now = now_ms();
            let row = approval(c,&approval_id,now)?;
            let card = issued_card(c,&plugin,&row,frame)?;
            if card["notified"] == 1 || delivery && card["sent"] == 1 { return Ok(Value::Null); }
            if frame.get("attempt").is_some() && (card["attempts"] != frame["attempt"] || card["next_retry_ms"] != frame["claim_until_ms"]) { return Ok(Value::Null); }
            if !delivery && (card["sent"] != 1 || card["external_message_ref"] != frame["external_message_ref"] || settlement(&row,now)?.decision_status == DecisionStatus::Pending) {
                return Err("FORBIDDEN: Invalid approval settlement receipt".into());
            }
            let key = [json!(approval_id),json!(id)];
            if frame["ok"] == false {
                let delay = (500_i64 << (n(&card,"attempts")-1).clamp(0,6)).max(n(frame,"retry_after_ms"));
                let next = if frame["retryable"] == true { now + delay.min(600_000) } else { n(&row,"retain_until_ms") };
                c.execute("UPDATE hub_approval_cards SET next_retry_ms=?3 WHERE approval_id=?1 AND plugin_id=?2", &[key[0].clone(),key[1].clone(),json!(next)])?;
            } else if frame["ok"] != true {
                return Err("INVALID_INPUT: Missing approval outcome".into());
            } else if delivery {
                let handle = bounded(frame,"external_message_ref")?;
                c.execute("UPDATE hub_approval_cards SET sent=1,external_message_ref=?,next_retry_ms=0,attempts=0 WHERE approval_id=? AND plugin_id=?", &[json!(handle),json!(approval_id),json!(id)])?;
            } else {
                c.execute("UPDATE hub_approval_cards SET notified=1,next_retry_ms=0,attempts=0 WHERE approval_id=? AND plugin_id=?", &key)?;
            }
            Ok(Value::Null)
        })
    }

    pub(super) fn approval_decision_frame(&self, id: &str, frame: &Value) -> Result<Value, String> {
        let plugin = self.plugin(id)?;
        let update = bounded(frame, "update_id")?;
        let approval_id = bounded(frame, "approval_id")?;
        let choice = decode(&frame["decision"])?;
        let mut events = Vec::new();
        let receipt = self.inner.db.transaction(|c| {
            if !self.inner.channels_active.load(Ordering::Acquire) { return Err("FORBIDDEN: Human channels are disabled".into()); }
            let now = now_ms();
            let row = approval(c,&approval_id,now)?;
            issued_card(c,&plugin,&row,frame)?;
            let inserted = c.execute("INSERT OR IGNORE INTO hub_approval_updates(plugin_id,update_id,retain_until_ms) VALUES(?,?,?)",&[json!(id),json!(update),json!(now+RETENTION_MS)])?;
            let status = settlement(&row, now)?;
            let duplicate = inserted == 0 || status.decision_status != DecisionStatus::Pending;
            let receipt = if duplicate {
                wire(&status)?
            } else {
                decide(c,&row,choice,self.inner.management_default,now,&mut events)?
            };
            Ok((duplicate, receipt))
        })?;
        for e in events {
            self.emit(e);
        }
        Ok(
            json!({"op":"approval_decision_ack","ok":true,"update_id":update,"duplicate":receipt.0,"settlement":receipt.1}),
        )
    }
}
