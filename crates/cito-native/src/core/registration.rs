//! Shared registration serializes background enrollment with explicit local intent.
use super::http_boundary::{coded_error, ErrorCode};
pub use super::primitives::validate_title;
use super::{
    auth::{principal_ids_equal, principal_matches},
    hub::{configured_auth_mode, default_registration_scope},
    identity::{
        effective_host_name, listener_id, listener_id_candidates, os_host_name, public_listener_id,
        string,
    },
    lease::{attachment_availability, reconcile_registration_state},
    state::{current_listener, endpoint_takeover_allowed, handoff_confirmed_dispatch, LocalState},
    transport::HubClient,
};
use crate::support::{now_ms, try_random_uuid_v4};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::sync::Mutex;

/// Shared by captured requests and the daemon. The lock covers local commits,
/// never Hub I/O, so a late registration cannot undo a local rename.
#[derive(Default)]
pub(super) struct HostName(Mutex<Option<String>>);

impl HostName {
    fn with_current<T>(&self, use_name: impl FnOnce(&str) -> T) -> T {
        let current = self.0.lock().unwrap_or_else(|error| error.into_inner());
        match current.as_deref() {
            Some(name) => use_name(name),
            None => use_name(&effective_host_name(None)),
        }
    }

    pub(super) fn current(&self) -> String {
        self.with_current(str::to_owned)
    }

    pub(super) fn update(
        &self,
        state: &LocalState,
        host_id: &str,
        name: String,
    ) -> Result<bool, String> {
        let mut current = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if current.as_ref() == Some(&name) {
            return Ok(false);
        }
        state.db.execute(
            "UPDATE local_listeners SET host_name=? WHERE host_id=? AND status='ACTIVE' AND host_name IS NOT ?",
            &[json!(name), json!(host_id), json!(name)],
        )?;
        *current = Some(name);
        Ok(true)
    }
}

/// Reconcile durable naming intent without replacing another host's binding.
#[cfg(test)]
pub(super) fn sync_custom_title(
    state: &LocalState,
    client: &HubClient,
    host_id: &str,
    row: &Value,
) -> Result<(), String> {
    let registration = state.registration_lock(&client.name)?;
    let _registration = registration
        .lock()
        .map_err(|_| "STATE_ERROR: Registration lock poisoned")?;
    sync_custom_title_locked(state, client, host_id, row)
}

fn sync_custom_title_locked(
    state: &LocalState,
    client: &HubClient,
    host_id: &str,
    row: &Value,
) -> Result<(), String> {
    let title = state.db.transaction(|db| {
        client.check_current()?;
        let Some(title) = LocalState::custom_title_on(db, string(row, "harness"), string(row, "session_id"))? else { return Ok(None); };
        let changed = db.execute("UPDATE local_listeners SET title=? WHERE hub=? AND listener_id=? AND binding_generation=? AND owner_token=? AND status='ACTIVE'", &[json!(title),row["hub"].clone(),row["listener_id"].clone(),row["binding_generation"].clone(),row["owner_token"].clone()])?;
        Ok((changed > 0).then_some(title))
    })?;
    let Some(title) = title else {
        return Ok(());
    };
    let channel = format!("{host_id}:{}", string(row, "harness"));
    for _ in 0..3 {
        let Some((mut remote, revision)) = client.kv_get(string(row, "listener_id"))? else {
            return Ok(());
        };
        if remote["title"] == title && remote["custom_title"] == true {
            return Ok(());
        }
        if remote["human_paused"] == true
            || attachment_availability(&remote["channels"][&channel], client.server_now())
                != "ACTIVE"
            || !remote_matches_listener(&remote, row, &channel)
        {
            return Ok(());
        }
        remote["title"] = json!(title);
        remote["custom_title"] = json!(true);
        match client.kv_save(string(row, "listener_id"), &remote, Some(revision)) {
            Ok(_) => return Ok(()),
            Err(e) if e.starts_with("10071:") => continue,
            Err(e) => return Err(e),
        }
    }
    Err("STALE_GENERATION: Title CAS retries exhausted".into())
}

pub fn local_node(
    state: &LocalState,
    client: &HubClient,
    harness: &str,
    session: &str,
) -> Result<Option<Value>, String> {
    Ok(state.db.query(
        "SELECT * FROM local_listeners WHERE hub=? AND harness=? AND session_id=? AND status!='FENCED_INACTIVE' ORDER BY status='ACTIVE' DESC,binding_generation DESC",
        &[json!(client.name), json!(harness), json!(session)],
    )?.into_iter().find(|row| (row["hub_url"].is_null() || client.matches_endpoint(string(row,"hub_url"))) && principal_matches(string(row,"principal_id"), &client.identity)))
}

/// Companion action fence for a local binding. The owner token never leaves
/// the daemon; the opaque revision distinguishes replacement owners as well as generations.
pub(super) fn binding_stamp(row: Option<&Value>) -> Value {
    row.map_or(Value::Null, |row| {
        json!({
            "listener_id":row["listener_id"],"generation":row["binding_generation"],
            "status":row["status"],"revision":super::identity::hash(string(row, "owner_token"))
        })
    })
}

pub fn local_node_id(
    state: &LocalState,
    client: &HubClient,
    harness: &str,
    session: &str,
) -> Result<String, String> {
    Ok(local_node(state, client, harness, session)?
        .map(|row| string(&row, "listener_id").to_string())
        .unwrap_or_else(|| listener_id(string(&client.identity, "principal_id"), harness, session)))
}

pub(super) fn remote_matches_listener(remote: &Value, row: &Value, channel: &str) -> bool {
    (if remote["harness"] == "human" {
        &remote["channels"][channel]["binding_generation"]
    } else {
        &remote["binding_generation"]
    }) == &row["binding_generation"]
        && remote["channels"][channel]["owner_token"]
            .as_str()
            // Registrations written before channel-scoped ownership use the Node token.
            .or_else(|| remote["owner_token"].as_str())
            .is_some_and(|owner| row["owner_token"] == owner)
}

// Callers hold the Hub registration lock across the authoritative read/write
// and projection, so an older snapshot cannot overwrite a newer policy result.
pub(super) fn reconcile_human_scope(
    state: &LocalState,
    client: &HubClient,
    host_id: &str,
    remote: &Value,
) -> Result<(), String> {
    if remote["harness"] == "human" && !client.closed.load(Ordering::SeqCst) {
        if let Some(row) = state.listener(&client.name, string(remote, "listener_id"))? {
            project_listener_scope(state, client, &format!("{host_id}:human"), &row, remote)?;
        }
    }
    Ok(())
}

pub(super) fn reconcile_directory_scope(
    state: &LocalState,
    client: &HubClient,
    host_id: &str,
    remote: &Value,
) -> Result<(), String> {
    if client.closed.load(Ordering::SeqCst) {
        return Ok(());
    }
    let Some(row) = state.listener(&client.name, string(remote, "listener_id"))? else {
        return Ok(());
    };
    // An idempotent observation is not a user policy write. Avoid touching
    // SQLite or waking the companion for unchanged Human policy.
    if row["harness"] == "human" && row["scope"] == remote["scope"] {
        return Ok(());
    }
    project_listener_scope(
        state,
        client,
        &format!("{host_id}:{}", string(&row, "harness")),
        &row,
        remote,
    )
}

pub(super) fn project_listener_scope(
    state: &LocalState,
    client: &HubClient,
    channel: &str,
    row: &Value,
    remote: &Value,
) -> Result<(), String> {
    if row["status"] != "ACTIVE"
        || row["harness"] != remote["harness"]
        || !client.matches_endpoint(string(row, "hub_url"))
        || !principal_ids_equal(
            string(row, "principal_id"),
            string(&client.identity, "principal_id"),
        )
        || !remote_matches_listener(remote, row, channel)
        || (row["harness"] != "human" && remote["channels"][channel]["state"] != "ACTIVE")
    {
        return Ok(());
    }
    let scope = match remote["scope"].as_str() {
        Some("self")
            if row["harness"] != "human"
                && remote["scope_explicit"] != true
                && client.identity["oidc"] != true
                && default_registration_scope(
                    configured_auth_mode(&client.config).unwrap_or_default(),
                ) == "workspace" =>
        {
            "workspace"
        }
        Some(scope @ ("self" | "workspace")) => scope,
        _ => return Ok(()),
    };
    if row["harness"] == "human" || row["scope"] != scope {
        state.db.transaction(|db| {
            client.check_current()?;
            db.execute("UPDATE local_listeners SET scope=? WHERE hub=? AND listener_id=? AND status='ACTIVE' AND binding_generation=? AND owner_token=?", &[json!(scope),row["hub"].clone(),row["listener_id"].clone(),row["binding_generation"].clone(),row["owner_token"].clone()])?;
            Ok(())
        })?;
    }
    Ok(())
}

pub(super) fn settle_hard_exit(
    c: &super::database::Connection,
    row: &Value,
    reason: &str,
) -> Result<(), String> {
    let target = [row["hub"].clone(), row["listener_id"].clone()];
    c.execute(
        "DELETE FROM wake_retries WHERE hub=? AND listener_id=?",
        &target,
    )?;
    c.execute("UPDATE local_signals SET state='STORED_PASSIVE',held_reason=?,dispatcher_token=NULL WHERE hub=? AND listener_id=? AND state IN ('RECEIVED','DISPATCHING')", &[json!(reason),target[0].clone(),target[1].clone()])?;
    c.execute("INSERT INTO pending_hub_detaches(hub,listener_id,hub_url) SELECT hub,listener_id,hub_url FROM local_listeners WHERE hub=? AND listener_id=? ON CONFLICT(hub,listener_id) DO UPDATE SET hub_url=excluded.hub_url", &target)?;
    Ok(())
}

pub fn detach_channel_expected(
    client: &HubClient,
    id: &str,
    channel: &str,
    captured: &Value,
) -> Result<(), String> {
    if channel.ends_with(":human") {
        client.human_request("human_device_detach", &json!({"node_id":id,"channel_id":channel,"binding_generation":captured["binding_generation"],"owner_token":captured["owner_token"]}))?;
        return Ok(());
    }
    for _ in 0..3 {
        let Some((mut remote, revision)) = client.kv_get(id)? else {
            return Ok(());
        };
        if !remote.is_object() {
            return Err("INVALID_INPUT: Listener must be an object".into());
        }
        if !remote_matches_listener(&remote, captured, channel) {
            return Err("STALE_GENERATION: Listener changed during channel detach".into());
        }
        if let Some(ch) = remote["channels"]
            .as_object_mut()
            .and_then(|c| c.get_mut(channel))
        {
            ch.as_object_mut()
                .ok_or("INVALID_INPUT: Listener channel must be an object")?
                .insert("state".into(), json!("UNLISTENED"));
        }
        reconcile_registration_state(&mut remote, client.server_now());
        match client.kv_save(id, &remote, Some(revision)) {
            Ok(_) => return Ok(()),
            Err(error)
                if ErrorCode::from_wire(coded_error(&error).0)
                    == Some(ErrorCode::KvRevisionConflict) => {}
            Err(error) => return Err(error),
        }
    }
    Err("STALE_GENERATION: Channel detach CAS retries exhausted".into())
}

// The registration lock still excludes a replacement. A closed slot must not
// cancel compensation for its own successful remote write. Never reopen the
// live authority; use only the captured credentials and token-fenced detach.
fn compensate_registration(
    client: &HubClient,
    id: &str,
    channel: &str,
    generation: u64,
    token: &str,
) {
    let mut cleanup = client.clone();
    cleanup.closed = Default::default();
    if let Err(error) = detach_channel_expected(
        &cleanup,
        id,
        channel,
        &json!({"binding_generation":generation,"owner_token":token}),
    ) {
        eprintln!("cito registration cleanup {}: {error}", client.name);
    }
}

/// Endpoint switch settlement shares the enrollment lock with registration.
/// A failed secondary retirement must preserve the already committed binding.
/// Only token-fenced remote detaches can outlive this exclusion interval.
#[cfg(test)]
pub(super) fn register_endpoint(
    state: &LocalState,
    client: &HubClient,
    host: &str,
    args: &Value,
    caller: &Value,
) -> Result<Value, String> {
    register_endpoint_with_host_name(state, client, host, &HostName::default(), args, caller)
}

#[cfg(test)]
pub(super) fn register_endpoint_with_host_name(
    state: &LocalState,
    client: &HubClient,
    host: &str,
    host_name: &HostName,
    args: &Value,
    caller: &Value,
) -> Result<Value, String> {
    let lock = state.registration_lock(&client.name)?;
    let _guard = lock
        .lock()
        .map_err(|_| "STATE_ERROR: Registration lock poisoned")?;
    register_endpoint_locked(state, client, host, host_name, args, caller)
}

pub(super) fn register_endpoint_locked(
    state: &LocalState,
    client: &HubClient,
    host: &str,
    host_name: &HostName,
    args: &Value,
    caller: &Value,
) -> Result<Value, String> {
    let mut result = register_locked(state, client, host, host_name, args, caller)?;
    if caller["endpoint_pid"].as_u64().is_none() || caller["harness"] == "human" {
        return Ok(result);
    }
    let retirement = state.db.transaction(|c| {
        if client.closed.load(std::sync::atomic::Ordering::Acquire) || c.query("SELECT 1 FROM local_listeners WHERE hub=? AND listener_id=? AND binding_generation=? AND endpoint_pid=? AND session_id=? AND status='ACTIVE' AND hub_url=?", &[json!(client.name),result["canonical_listener_id"].clone(),result["binding_generation"].clone(),caller["endpoint_pid"].clone(),caller["session_id"].clone(),json!(client.binding_url())])?.is_empty() { return Err("STALE_GENERATION: Endpoint registration replaced".into()); }
        retire_previous_endpoints(c,client,caller)
    }).and_then(|changed| if changed { state.invalidate_discovery(string(caller,"harness")).map(|_| ()) } else { Ok(()) });
    if let Err(error) = retirement {
        result["committed"] = json!(true);
        result["warning"] = json!(match result["warning"].as_str() {
            Some(existing) => format!("{existing}; {error}"),
            None => error,
        });
    }
    Ok(result)
}

fn retire_previous_endpoints(
    c: &super::database::Connection,
    client: &HubClient,
    caller: &Value,
) -> Result<bool, String> {
    let Some(pid) = caller["endpoint_pid"].as_u64() else {
        return Ok(false);
    };
    let previous = c.query("SELECT hub,listener_id,hub_url,principal_id FROM local_listeners WHERE hub=? AND harness=? AND session_id<>? AND endpoint_pid=? AND status='ACTIVE' AND hub_url=?", &[json!(client.name),caller["harness"].clone(),caller["session_id"].clone(),json!(pid),json!(client.binding_url())])?;
    let mut changed = false;
    for row in previous
        .iter()
        .filter(|r| principal_matches(string(r, "principal_id"), &client.identity))
    {
        c.execute("UPDATE local_listeners SET status='UNLISTENED',retirement_reason='hard_exit',dispatcher_token=NULL,lease_until_ms=0,updated_at=? WHERE hub=? AND listener_id=?", &[json!(now_ms()),row["hub"].clone(),row["listener_id"].clone()])?;
        settle_hard_exit(c, row, "unlistened")?;
        changed = true;
    }
    Ok(changed)
}

/// Whether an available session has an autogenerated title that should fall back.
pub(crate) fn available_session_uses_title_fallback(
    row: &Value,
    user: &str,
    home_basename: &str,
) -> bool {
    row["custom_title"] != true
        && is_generic_session_label(string(row, "title"), user, home_basename)
}

pub(super) fn is_generic_session_label(label: &str, user: &str, home_basename: &str) -> bool {
    let label = label.trim().to_lowercase();
    let identity = label.strip_prefix('@').unwrap_or(&label);
    let user = user.trim().to_lowercase();
    let home = home_basename.trim().to_lowercase();
    label.is_empty()
        || identity == user
        || identity == home
        || label == format!("you (@{user})")
        || label == format!("@{user} (me)")
        || [
            "human",
            "human node",
            "human channel",
            "human receiver",
            "you",
            "session",
            "coding session",
            "default",
            "agent",
            "agent session",
            "cli session",
        ]
        .contains(&label.as_str())
}

pub(super) fn distinct_label<'a>(
    label: &'a str,
    title: &str,
    user: &str,
    home: &str,
) -> Option<&'a str> {
    let label = label.trim();
    (!is_generic_session_label(label, user, home)
        && label.to_lowercase() != title.trim().to_lowercase())
    .then_some(label)
}

pub fn register_automatic_human(
    state: &LocalState,
    client: &HubClient,
    host_id: &str,
    args: &Value,
    caller: &Value,
) -> Result<Value, String> {
    register_automatic_human_with_host_name(
        state,
        client,
        host_id,
        &HostName::default(),
        args,
        caller,
    )
}

pub(super) fn register_automatic_human_with_host_name(
    state: &LocalState,
    client: &HubClient,
    host_id: &str,
    host_name: &HostName,
    args: &Value,
    caller: &Value,
) -> Result<Value, String> {
    let registration = state.registration_lock(&client.name)?;
    let _registration = registration
        .lock()
        .map_err(|_| "STATE_ERROR: Registration lock poisoned")?;
    register_automatic_human_locked(state, client, host_id, host_name, args, caller)
}

pub(super) fn register_automatic_human_locked(
    state: &LocalState,
    client: &HubClient,
    host_id: &str,
    host_name: &HostName,
    args: &Value,
    caller: &Value,
) -> Result<Value, String> {
    if local_node(state, client, "human", "default")?
        .is_some_and(|row| row["status"] == "UNLISTENED")
    {
        return Err("BINDING_REQUIRED: Device enrollment was explicitly disabled".into());
    }
    register_locked(state, client, host_id, host_name, args, caller)
}

pub(super) fn attach_human_device(
    client: &HubClient,
    host_id: &str,
    machine_name: &str,
    host_name: &str,
    node_id: Option<&str>,
    generation: u64,
    token: &str,
) -> Result<Value, String> {
    // Older Hubs use host_name as the machine supersession key.
    let mut request = json!({"channel_id":format!("{host_id}:human"),"host_id":host_id,"host_name":machine_name,"os_host_name":machine_name,"display_host_name":host_name,"binding_generation":generation,"owner_token":token,"remote_management_v1":true,"auto_listen":client.config["autoListen"] == true});
    if let Some(id) = node_id {
        request["node_id"] = json!(id);
    }
    client.human_request("human_device_attach", &request)
}

pub(super) fn register_human_device(
    state: &LocalState,
    client: &HubClient,
    host: &str,
    name: &HostName,
) -> Result<Value, String> {
    client.check_current()?;
    let previous = local_node(state, client, "human", "default")?;
    // The Hub owns Human identity, including retained keys and verified aliases.
    let matches = |record: &Value| {
        record["harness"] == "human"
            && record["session_id"] == "default"
            && principal_matches(string(record, "principal_id"), &client.identity)
    };
    let known_id = previous
        .as_ref()
        .map(|row| string(row, "listener_id").to_owned())
        .unwrap_or_else(|| {
            listener_id(string(&client.identity, "principal_id"), "human", "default")
        });
    let remote = match client
        .kv_get(&known_id)?
        .map(|(record, _)| record)
        .filter(matches)
    {
        Some(record) => record,
        None => client
            .directory()?
            .into_iter()
            .find(matches)
            .unwrap_or(Value::Null),
    };
    let channel = format!("{host}:human");
    let reuse = previous
        .as_ref()
        .filter(|r| r["status"] == "ACTIVE" && remote_matches_listener(&remote, r, &channel));
    let generation = if let Some(row) = reuse {
        row["binding_generation"].as_u64().unwrap_or(1)
    } else {
        previous
            .as_ref()
            .and_then(|r| r["binding_generation"].as_u64())
            .unwrap_or(0)
            .max(
                remote["channels"][&channel]["binding_generation"]
                    .as_u64()
                    .unwrap_or(0),
            )
            .max(
                remote["device_generation_fences"][&channel]
                    .as_u64()
                    .unwrap_or(0),
            )
            .checked_add(1)
            .filter(|g| *g <= i64::MAX as u64)
            .ok_or("STALE_GENERATION: Device generation exhausted")?
    };
    let token = match reuse {
        Some(row) => string(row, "owner_token").to_owned(),
        None => try_random_uuid_v4()?,
    };
    let result = attach_human_device(
        client,
        host,
        &os_host_name(),
        &name.current(),
        None,
        generation,
        &token,
    )?;
    let record = &result["record"];
    let id = record["listener_id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or("STATE_ERROR: Hub returned no Human identity")?;
    let public = record["public_id"].clone();
    name.with_current(|host_name| state.db.transaction(|c| {
        if client.closed.load(std::sync::atomic::Ordering::SeqCst) { return Err("HUB_UNAVAILABLE: Hub disconnected during enrollment".into()); }
        c.execute("INSERT INTO local_listeners(hub,listener_id,public_id,principal_id,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status,binding_generation,owner_token,hub_url,updated_at) VALUES(?,?,?,?,?,?,?,'human','default','','Human',?,?,'ACTIVE',?,?,?,?) ON CONFLICT(hub,listener_id) DO UPDATE SET public_id=excluded.public_id,principal_id=excluded.principal_id,owner_user=excluded.owner_user,host_id=excluded.host_id,host_name=excluded.host_name,about=excluded.about,scope=excluded.scope,status='ACTIVE',binding_generation=excluded.binding_generation,owner_token=excluded.owner_token,hub_url=excluded.hub_url,updated_at=excluded.updated_at", &[json!(client.name),json!(id),public.clone(),client.identity["principal_id"].clone(),client.identity["owner_user"].clone(),json!(host),json!(host_name),record["about"].clone(),record["scope"].clone(),json!(generation),json!(token),json!(client.binding_url()),json!(now_ms())])?;
        c.execute("DELETE FROM pending_hub_detaches WHERE hub=? AND listener_id=?", &[json!(client.name),json!(id)])?;
        Ok(())
    })).inspect_err(|_| {
        if reuse.is_none() {
            compensate_registration(client, id, &channel, generation, &token);
        }
    })?;
    Ok(
        json!({"ok":true,"status":"listening","hub":client.name,"listener_id":public,"canonical_listener_id":id,"binding_generation":generation,"harness":"human","session_id":"default","title":record["title"],"scope":record["scope"],"about":record["about"]}),
    )
}

pub(super) fn endpoint_pid(row: &Value) -> Option<u32> {
    row["endpoint_pid"]
        .as_u64()
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|pid| *pid > 0 && *pid <= i32::MAX as u32)
}

const DISCOVERY_CUTOFF_SQL: &str =
    "SELECT listener_id,status,binding_generation,owner_token,user_stopped,endpoint_pid,process_identity,updated_at FROM local_listeners WHERE harness=?1 AND session_id=?2 AND hub=?4 AND (status='UNLISTENED' OR (status='ACTIVE' AND endpoint_pid>0 AND ?3>0 AND (endpoint_pid!=?3 OR ?5)))";

enum RegistrationCommit {
    Committed { concurrent_title: Option<String> },
    Retry,
    StaleDiscovery,
}

fn register_locked(
    state: &LocalState,
    client: &HubClient,
    host_id: &str,
    name: &HostName,
    args: &Value,
    caller: &Value,
) -> Result<Value, String> {
    let hub = &client.name;
    let discovered_at = args["discovered_at"].as_u64().unwrap_or(0);
    let candidate_pid = caller["endpoint_pid"].as_u64().unwrap_or(0);
    let about = string(args, "about");
    if about.trim().is_empty() || about.chars().count() > 500 {
        return Err("INVALID_INPUT: about must contain 1..500 characters".into());
    }
    if let Some(tag) = args.get("tag") {
        if !tag
            .as_str()
            .is_some_and(|t| !t.trim().is_empty() && t.chars().count() <= 64)
        {
            return Err("INVALID_INPUT: tag must contain 1..64 characters".into());
        }
    }
    let harness = string(caller, "harness");
    let session = string(caller, "session_id");
    let expected_takeover = args.get("_takeover_binding");
    let is_dead_takeover = |row: &Value| {
        row["status"] == "ACTIVE"
            && row["user_stopped"] != 1
            && expected_takeover.is_some_and(|stamp| *stamp == binding_stamp(Some(row)))
            && endpoint_takeover_allowed(row, caller)
    };
    let discovery_cutoff = |connection: &super::database::Connection| -> Result<u64, String> {
        if discovered_at == 0 {
            return Ok(0);
        }
        Ok(connection
            .query(
                DISCOVERY_CUTOFF_SQL,
                &[
                    json!(harness),
                    json!(session),
                    json!(candidate_pid),
                    json!(hub),
                    json!(expected_takeover.is_some()),
                ],
            )?
            .iter()
            .filter(|row| !is_dead_takeover(row))
            .filter_map(|row| row["updated_at"].as_u64())
            .max()
            .unwrap_or(0))
    };
    if !crate::core::primitives::validate_harness_id(harness)
        || session.trim().is_empty()
        || (harness == "human" && session != "default")
    {
        return Err("INVALID_INPUT: Invalid Node session identity".into());
    }
    if harness == "human" {
        return register_human_device(state, client, host_id, name);
    }
    let requested_title = args
        .get("title")
        .map(|title| {
            let title = title
                .as_str()
                .ok_or("INVALID_INPUT: title must be a string")?;
            validate_title(title)?;
            Ok::<_, String>(title)
        })
        .transpose()?;
    let initial_title = state.custom_title(harness, session)?;
    let requested_custom_title = requested_title.or(initial_title.as_deref());
    let default_title = crate::support::session_title(caller, about);
    let process_identity = caller["process_identity"]
        .as_object()
        .map(|identity| json!(identity).to_string());
    let initial_local = local_node(state, client, harness, session)?;
    let automatic = args["_auto"] == true;
    let revision = state.discovery_revision(harness)?;
    let revoked = || {
        args["_expected_revision"]
            .as_u64()
            .is_some_and(|v| revision.load(std::sync::atomic::Ordering::Acquire) != v)
    };
    let restoring = args["_restore"] == true;
    // Capture once: a KV retry must not adopt a stop committed after Listen began.
    let control = client.attachment_control(host_id, harness, session)?;
    let stop_revision = control.as_ref().and_then(|v| v["stop_revision"].as_i64());
    if automatic && stop_revision.is_some() {
        return Err("STALE_DISCOVERY: Attachment was stopped on this Hub".into());
    }
    let fence = (!automatic && control.is_some()).then(|| super::management::ExplicitListenFence {
        host_id: host_id.to_owned(),
        expected_stop_revision: stop_revision,
    });
    if automatic
        && initial_local
            .as_ref()
            .is_some_and(|r| r["user_stopped"] == 1)
    {
        return Err("STALE_DISCOVERY: Session was stopped".into());
    }
    let listen_mode = if !automatic {
        "manual"
    } else if restoring {
        control
            .as_ref()
            .and_then(|row| row["listen_mode"].as_str())
            .or_else(|| {
                initial_local
                    .as_ref()
                    .and_then(|row| row["listen_mode"].as_str())
            })
            .unwrap_or("auto")
    } else {
        "auto"
    };
    if automatic
        && discovered_at > 0
        && restoring
        && listen_mode != "manual"
        && client.config["autoListen"] != true
    {
        return Err(
            "STALE_DISCOVERY: Auto-Listen is disabled and the attachment is not pinned".into(),
        );
    }
    let mut id = initial_local
        .as_ref()
        .map(|row| string(row, "listener_id").to_string())
        .unwrap_or_else(|| listener_id(string(&client.identity, "principal_id"), harness, session));
    let mut initial_remote = client.kv_get(&id)?;
    if initial_local.is_none() && initial_remote.is_none() {
        for legacy in listener_id_candidates(&client.identity, harness, session) {
            if legacy == id {
                continue;
            }
            if let Some(remote) = client.kv_get(&legacy)? {
                id = legacy;
                initial_remote = Some(remote);
                break;
            }
        }
    }
    let tag = args
        .get("tag")
        .cloned()
        .or_else(|| initial_local.as_ref().map(|row| row["tag"].clone()))
        .unwrap_or(Value::Null);
    let public = public_listener_id(string(&client.identity, "owner_user"), &id);
    let channel = format!("{host_id}:{harness}");
    let auth_mode = configured_auth_mode(&client.config).unwrap_or_default();
    let oidc = auth_mode == "oidc" || client.identity["oidc"] == true;
    let default_scope = super::config::default_session_scope(&client.config)
        .unwrap_or_else(|| default_registration_scope(if oidc { "oidc" } else { auth_mode }));
    let requested_scope = args
        .get("scope")
        .filter(|value| !value.is_null())
        .map(|value| {
            value
                .as_str()
                .filter(|scope| matches!(*scope, "self" | "workspace"))
                .ok_or("INVALID_INPUT: Invalid scope")
        })
        .transpose()?;
    for attempt in 0..3 {
        if client.closed.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("HUB_UNAVAILABLE: Hub disconnected during registration".into());
        }
        let remote = if attempt == 0 {
            initial_remote.take()
        } else {
            client.kv_get(&id)?
        };
        let previous = remote
            .as_ref()
            .map(|r| r.0.clone())
            .unwrap_or_else(|| json!({}));
        if !previous.is_object() {
            return Err("INVALID_INPUT: Listener must be an object".into());
        }
        if remote.is_some()
            && (!principal_ids_equal(
                string(&previous, "principal_id"),
                string(&client.identity, "principal_id"),
            ) || string(&previous, "harness") != harness
                || string(&previous, "session_id") != session
                || (!string(&previous, "listener_id").is_empty() && previous["listener_id"] != id))
        {
            return Err("STALE_GENERATION: Listener collision".into());
        }
        let local = local_node(state, client, harness, session)?;
        let takeover = local.as_ref().filter(|row| is_dead_takeover(row));
        if expected_takeover.is_some() && takeover.is_none() {
            return Err("STALE_DISCOVERY: Endpoint changed before takeover".into());
        }
        let previous_scope = previous["scope"].as_str();
        let explicit_scope = requested_scope
            .or_else(|| previous_scope.filter(|_| previous["scope_explicit"] == true));
        let retained_scope = || local.as_ref().and_then(|row| row["scope"].as_str());
        let scope = if oidc {
            explicit_scope.or(previous_scope)
        } else {
            // Old non-OIDC defaults (including local-only state) are not explicit choices.
            explicit_scope
                .or_else(|| takeover.and_then(|row| row["scope"].as_str()))
                .or_else(|| {
                    (listen_mode == "manual")
                        .then(|| {
                            previous_scope
                                .or_else(retained_scope)
                                .filter(|scope| *scope != "self")
                        })
                        .flatten()
                })
        }
        .unwrap_or(default_scope);
        if !matches!(scope, "self" | "workspace") {
            return Err("INVALID_INPUT: Invalid scope".into());
        }
        let hub_now = client.server_now();
        let sibling = previous["channels"].as_object().is_some_and(|channels| {
            channels.iter().any(|(key, value)| {
                key != &channel && attachment_availability(value, hub_now) == "ACTIVE"
            })
        });
        let same_binding = local.as_ref().filter(|row| {
            row["status"] == "ACTIVE"
                && attachment_availability(&previous["channels"][&channel], hub_now) == "ACTIVE"
                && previous["channels"][&channel]["owner_token"] == row["owner_token"]
                && remote_matches_listener(&previous, row, &channel)
                && row["endpoint_pid"] == caller["endpoint_pid"]
                && row["process_identity"].as_str() == process_identity.as_deref()
        });
        let retain = (sibling || same_binding.is_some())
            && previous["binding_generation"]
                .as_u64()
                .is_some_and(|v| v > 0);
        let generation = if retain {
            previous["binding_generation"].as_u64().unwrap_or(0)
        } else {
            previous["binding_generation"]
                .as_u64()
                .unwrap_or(0)
                .max(
                    local
                        .as_ref()
                        .and_then(|row| row["binding_generation"].as_u64())
                        .unwrap_or(0),
                )
                .checked_add(1)
                .filter(|v| *v <= i64::MAX as u64)
                .ok_or("STALE_GENERATION: Binding generation exhausted")?
        };
        let owner = match same_binding {
            Some(row) => string(row, "owner_token").to_owned(),
            None => try_random_uuid_v4()?,
        };
        // Keep legacy sibling owners valid while replacing only this channel's token.
        let node_owner = if sibling {
            previous["owner_token"].clone()
        } else {
            json!(owner)
        };
        let mut channels = previous["channels"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        let host_name = name.current();
        channels.insert(channel.clone(),json!({"channel_id":channel,"kind":harness,"host_id":host_id,"host_name":host_name,"listen_mode":listen_mode,"delivery_mode":"wake_exclusive","priority":100,"state":"ACTIVE","owner_token":owner,"updated_at_ms":hub_now}));
        let retained_title = (previous["custom_title"] == true)
            .then(|| previous["title"].as_str())
            .flatten();
        let custom_title = requested_custom_title.or(retained_title);
        let title = custom_title
            .or_else(|| takeover.and_then(|row| row["title"].as_str()))
            .unwrap_or(default_title);
        let mut value = json!({"listener_id":id,"public_id":public,"tag":tag,"principal_id":client.identity["principal_id"],"owner_user":client.identity["owner_user"],"host_id":host_id,"host_name":host_name,"harness":harness,"session_id":session,"cwd":string(caller,"cwd"),"repo":caller["repo"],"branch":caller["branch"],"title":title,"about":about,"scope":scope,"state":"ACTIVE","binding_generation":generation,"owner_token":node_owner,"channels":channels});
        if explicit_scope.is_some() {
            value["scope_explicit"] = json!(true);
        }
        value["custom_title"] = json!(custom_title.is_some());
        value["listen_mode"] = json!(listen_mode);
        // Explicit Listen must present the KV siblings unchanged. The Hub prunes
        // expired routes on its own clock after checking the registration CAS.
        if fence.is_none() {
            reconcile_registration_state(&mut value, hub_now);
        }
        if revoked() || (discovered_at > 0 && discovered_at <= state.db.read(discovery_cutoff)?) {
            return Err("STALE_DISCOVERY: Candidate was revoked before registration".into());
        }
        let saved = match client.save_registration(&id, &value, remote.map(|r| r.1), fence.as_ref())
        {
            Ok(saved) => saved,
            Err(error) if error.starts_with("10071:") => continue,
            Err(error) => return Err(error),
        };
        let explicit = saved["explicit_title"].as_str();
        let title = explicit.unwrap_or(title);
        if same_binding.is_some()
            && (previous["scope"] != value["scope"]
                || (previous["scope_explicit"] == true) != explicit_scope.is_some())
        {
            // The cached record still matches the retained owner and generation.
            let _ = client.directory();
        }
        let committed = name.with_current(|host_name| state.db.transaction(|connection| {
            // Close precedes profile fencing under this same database mutex.
            if client.closed.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("HUB_UNAVAILABLE: Hub disconnected during registration".into());
            }
            // Recheck the takeover pre-image after Hub I/O, before replacing it.
            if expected_takeover.is_some() && !is_dead_takeover(&current_listener(connection, hub, &id)?) {
                return Err("STALE_DISCOVERY: Endpoint changed during takeover".into());
            }
            // Admission and cross-Hub revocation share the same SQLite write lock.
            let cutoff = discovery_cutoff(connection)?;
            let stale = revoked() || cutoff > 0 && discovered_at <= cutoff;
            // The remote CAS cannot authorize reuse after a concurrent local revocation.
            if !stale && same_binding.is_some() && connection.query(
                "SELECT 1 FROM local_listeners WHERE hub=? AND listener_id=? AND status='ACTIVE' AND binding_generation=? AND COALESCE(owner_token,'')=?",
                &[json!(hub), json!(id), json!(generation), json!(owner)],
            )?.is_empty() { return Ok(RegistrationCommit::Retry); }
            let current_title = LocalState::custom_title_on(connection, harness, session)?;
            let concurrent_title = current_title.filter(|s| Some(s) != initial_title.as_ref());
            let committed_title = concurrent_title.as_deref().unwrap_or(title);
            let changed = connection.execute(
                "INSERT INTO local_listeners(hub,listener_id,public_id,tag,principal_id,owner_user,host_id,host_name,harness,session_id,endpoint_pid,process_identity,cwd,repo,branch,title,about,scope,status,binding_generation,owner_token,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(hub,listener_id) DO UPDATE SET consecutive_probe_failures=CASE WHEN status!='ACTIVE' OR owner_token!=excluded.owner_token OR endpoint_pid IS NOT excluded.endpoint_pid OR process_identity IS NOT excluded.process_identity THEN 0 ELSE consecutive_probe_failures END,public_id=excluded.public_id,tag=excluded.tag,owner_user=excluded.owner_user,host_id=excluded.host_id,host_name=excluded.host_name,endpoint_pid=excluded.endpoint_pid,process_identity=excluded.process_identity,cwd=excluded.cwd,repo=excluded.repo,branch=excluded.branch,title=excluded.title,about=excluded.about,scope=excluded.scope,status=excluded.status,binding_generation=excluded.binding_generation,owner_token=excluded.owner_token,updated_at=MAX(local_listeners.updated_at,excluded.updated_at) WHERE local_listeners.status!='ACTIVE' OR local_listeners.binding_generation<=excluded.binding_generation",
                &[json!(hub),json!(id),json!(public),tag.clone(),client.identity["principal_id"].clone(),client.identity["owner_user"].clone(),json!(host_id),json!(host_name),json!(harness),json!(session),caller["endpoint_pid"].clone(),json!(process_identity),json!(string(caller,"cwd")),caller["repo"].clone(),caller["branch"].clone(),json!(committed_title),json!(about),json!(scope),json!(if stale { "UNLISTENED" } else { "ACTIVE" }),json!(generation),json!(owner),json!(now_ms().max(cutoff))],
            )?;
            if changed == 0 { return Err("STALE_GENERATION: Local binding was replaced".into()); }
            connection.execute("UPDATE local_listeners SET hub_url=?,hub_title_explicit=? WHERE hub=? AND listener_id=?", &[json!(client.binding_url()),json!(explicit.is_some() || retained_title.is_some()),json!(hub),json!(id)])?;
            if stale {
                // Preserve local stop/recovery intent while retaining the published owner for cleanup.
                connection.execute("INSERT INTO pending_hub_detaches(hub,listener_id,hub_url) VALUES(?,?,?) ON CONFLICT(hub,listener_id) DO UPDATE SET hub_url=excluded.hub_url", &[json!(hub),json!(id),json!(client.binding_url())])?;
                return Ok(RegistrationCommit::StaleDiscovery);
            }
            if let Some(previous) = local.as_ref().filter(|row| {
                (row["status"] == "ACTIVE" && same_binding.is_none()
                    || row["status"] == "UNLISTENED" && row["retirement_reason"] == "hard_exit")
                    && row["user_stopped"] == 0
                    && client.matches_endpoint(string(row,"hub_url"))
                    && principal_ids_equal(string(row, "principal_id"), string(&client.identity, "principal_id"))
            }) {
                let handover = previous["status"] == "ACTIVE";
                let recover_dispatch = handover && (takeover.is_some() || endpoint_takeover_allowed(previous, caller));
                let unread = connection.query("SELECT signal_id,seq,hub_url,principal_id FROM local_signals WHERE hub=?1 AND listener_id=?2 AND binding_generation<=?3 AND acknowledged_at_ms IS NULL AND expires_at_ms>?4 AND (batch_expires_at_ms IS NULL OR batch_expires_at_ms>?4) AND ((state='STORED_PASSIVE' AND COALESCE(held_reason,'') IN ('','driver_unavailable','unlistened','session_switched')) OR (?5 AND state='RECEIVED') OR (?6 AND state='DISPATCHING' AND COALESCE(queue_confirmed,0)=0))", &[json!(hub),json!(id),previous["binding_generation"].clone(),json!(now_ms()),json!(handover),json!(recover_dispatch)])?;
                if recover_dispatch {
                    // The schema represents an absent lease as zero, not NULL.
                    connection.execute("UPDATE local_listeners SET dispatcher_token=NULL,lease_until_ms=0 WHERE hub=? AND listener_id=?", &[json!(hub),json!(id)])?;
                    let next = current_listener(connection, hub, &id)?;
                    handoff_confirmed_dispatch(connection, previous, &next)?;
                }
                for signal in unread.iter().filter(|signal| super::state::signal_matches_listener(signal, previous)) {
                    // Retain batch identity and insertion checkpoints; only dispatch authority changes.
                    connection.execute("UPDATE local_signals SET binding_generation=?,state='RECEIVED',held_reason=NULL,dispatcher_token=NULL WHERE hub=? AND signal_id=? AND seq=?", &[json!(generation),json!(hub),signal["signal_id"].clone(),signal["seq"].clone()])?;
                }
                if handover && previous["binding_generation"] == generation {
                    // A live sibling can retain the Hub generation. Fence the old
                    // endpoint's remaining in-flight work even in that case.
                    connection.execute("UPDATE local_signals SET state='STORED_PASSIVE',held_reason='stale_generation',dispatcher_token=NULL WHERE hub=? AND listener_id=? AND binding_generation=? AND state='DISPATCHING'", &[json!(hub),json!(id),json!(generation)])?;
                }
            }
            let source = super::state::qualifying_activity(caller);
            let seeded = source.map(|(_, at)| at.min(now_ms())).unwrap_or_else(now_ms);
            let advancing = source.filter(|(revision,_)| local.as_ref().and_then(|r|super::state::activity_revision(r,"last_activity_revision")).is_none_or(|old|*revision>old));
            // Preserve a retained clock and concurrent inbound credits. A genuinely
            // advancing user turn may renew it; reopening the provider alone cannot.
            connection.execute("UPDATE local_listeners SET listen_mode=?,user_stopped=0,retirement_reason=NULL,retired_activity_revision=NULL,last_activity_at_ms=CASE WHEN ? THEN MAX(COALESCE(last_activity_at_ms,?),?) ELSE ? END WHERE hub=? AND listener_id=?", &[json!(listen_mode),json!(automatic),json!(seeded),json!(advancing.map(|(_,at)|at.min(now_ms())).unwrap_or(0)),json!(seeded),json!(hub),json!(id)])?;
            if let Some((revision, _)) = advancing {
                connection.execute("UPDATE local_listeners SET last_activity_revision=? WHERE hub=? AND listener_id=?", &[json!(revision.to_string()),json!(hub),json!(id)])?;
            }
            connection.execute("DELETE FROM pending_hub_detaches WHERE hub=? AND listener_id=?", &[json!(hub),json!(id)])?;
            if super::state::reconcile_wake_retry(connection, hub, &id)? {
                connection.execute("INSERT OR IGNORE INTO wake_retries(hub,listener_id,retry_at_ms) VALUES(?,?,?)", &[json!(hub),json!(id),json!(now_ms())])?;
            }
            Ok(RegistrationCommit::Committed { concurrent_title })
        })).inspect_err(|_| {
            if same_binding.is_none() {
                compensate_registration(client, &id, &channel, generation, &owner);
            }
        })?;
        let concurrent_title = match committed {
            RegistrationCommit::Retry => continue,
            RegistrationCommit::StaleDiscovery => {
                // Drop the database lock before IO; fence cleanup to this channel's token.
                state.invalidate_discovery(harness)?;
                if detach_channel_expected(
                    client,
                    &id,
                    &channel,
                    &json!({"binding_generation":generation,"owner_token":owner}),
                )
                .is_ok()
                {
                    state.clear_pending_detach_if_current(hub, &id, generation, &owner)?;
                }
                return Err("STALE_DISCOVERY: Candidate was revoked during registration".into());
            }
            RegistrationCommit::Committed { concurrent_title } => concurrent_title,
        };
        let committed_title = concurrent_title.as_deref().unwrap_or(title);
        let mut result = json!({"ok":true,"committed":true,"status":"listening","hub":hub,"listener_id":public,"canonical_listener_id":id,"binding_generation":generation,"user":client.identity["owner_user"],"host_id":host_id,"host_name":host_name,"harness":harness,"session_id":session,"listen_mode":listen_mode,"about":about,"repo":caller["repo"],"branch":caller["branch"],"title":committed_title,"scope":scope,"lease_ttl_seconds":60});
        let maintenance = if concurrent_title.is_some() {
            sync_custom_title_locked(
                state,
                client,
                host_id,
                &json!({"harness":harness,"session_id":session,"hub":hub,"listener_id":id,"binding_generation":generation,"owner_token":owner}),
            )
        } else if requested_title.is_some() {
            state.db.transaction(|db| {
                if LocalState::custom_title_on(db, harness, session)? == initial_title {
                    LocalState::write_custom_title(db, harness, session, committed_title)?;
                }
                Ok(())
            })
        } else {
            Ok(())
        };
        if maintenance.is_err() {
            result["maintenance_warning"] =
                json!("Listening committed; session title maintenance is incomplete");
            result["warning"] = result["maintenance_warning"].clone();
        }
        if (discovered_at == 0
            || takeover.is_some()
            || local
                .as_ref()
                .is_some_and(|row| row["endpoint_pid"] != caller["endpoint_pid"]))
            && state.invalidate_discovery(harness).is_err()
        {
            let warning = "Listening committed; session discovery could not be refreshed";
            result["warning"] = json!(result["warning"].as_str().map_or_else(
                || warning.to_owned(),
                |previous| format!("{previous}; {warning}")
            ));
        }
        return Ok(result);
    }
    Err("STALE_GENERATION: Listener CAS retries exhausted".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::hub::HubEngine;
    use crate::support::random_uuid_v4;
    use std::{fs, sync::Arc};

    #[test]
    fn discovery_stop_only_fences_the_hub_that_revoked_the_session() -> Result<(), String> {
        let root = std::env::temp_dir().join(format!("cito-registration-{}", random_uuid_v4()));
        let result = (|| {
            let state = LocalState::open(&root.join("state"))?;
            let client = |hub: &str| -> Result<HubClient, String> {
                let engine = HubEngine::open(&root.join(hub))?;
                engine.set_plugin_roots(&[])?;
                Ok(HubClient::new(
                    hub.into(),
                    json!({"url":"local://"}),
                    "alice",
                    Some(Arc::new(engine)),
                ))
            };
            let work = client("work")?;
            let personal = client("personal")?;
            let caller = json!({"harness":"fixture","session_id":"same","title":"Review"});
            let bound =
                register_endpoint(&state, &work, "host", &json!({"about":"Review"}), &caller)?;
            let id = string(&bound, "canonical_listener_id");
            state.db.execute("UPDATE local_listeners SET status='UNLISTENED',updated_at=200 WHERE hub='work' AND listener_id=?", &[json!(id)])?;
            let discovery = json!({"about":"Review","_auto":true,"discovered_at":100});
            assert!(
                register_endpoint(&state, &work, "host", &discovery, &caller)
                    .unwrap_err()
                    .starts_with("STALE_DISCOVERY:")
            );
            let discovered = register_endpoint(&state, &personal, "host", &discovery, &caller)?;
            assert_eq!(discovered["canonical_listener_id"], id);
            assert_eq!(
                state
                    .listener("personal", id)?
                    .ok_or("Missing personal listener")?["status"],
                "ACTIVE"
            );
            assert_eq!(
                state.listener("work", id)?.ok_or("Missing work listener")?["status"],
                "UNLISTENED"
            );
            Ok(())
        })();
        fs::remove_dir_all(root).map_err(|e| e.to_string())?;
        result
    }

    #[test]
    fn local_node_selects_current_principal_and_ignores_fenced_history() -> Result<(), String> {
        let root = std::env::temp_dir().join(format!("cito-registration-{}", random_uuid_v4()));
        let result = (|| {
            let state = LocalState::open(&root)?;
            let client = HubClient::new("work".into(), json!({"url":"local://"}), "alice", None);
            for (id, status, generation, principal) in [
                ("c_1111111111111111", "UNLISTENED", 1, "none#alice"),
                ("c_2222222222222222", "UNLISTENED", 2, "none#alice"),
                ("c_3333333333333333", "FENCED_INACTIVE", 99, "none#alice"),
                ("c_4444444444444444", "ACTIVE", 100, "none#bob"),
            ] {
                state.db.execute("INSERT INTO local_listeners(hub,listener_id,principal_id,owner_user,host_id,host_name,harness,session_id,cwd,title,about,scope,status,binding_generation) VALUES('work',?,?,'alice','host','host','human','default','','Human','Review approvals','self',?,?)",
                    &[json!(id), json!(principal), json!(status), json!(generation)])?;
            }
            let row =
                local_node(&state, &client, "human", "default")?.ok_or("Missing paused row")?;
            assert_eq!(row["listener_id"], "c_2222222222222222");
            assert_eq!(row["status"], "UNLISTENED");
            state.db.execute("UPDATE local_listeners SET hub_url='https://old.example.com',status='ACTIVE' WHERE listener_id=?", &[row["listener_id"].clone()])?;
            assert_eq!(
                local_node(&state, &client, "human", "default")?.unwrap()["listener_id"],
                "c_1111111111111111"
            );
            state.db.execute("UPDATE local_listeners SET status='FENCED_INACTIVE' WHERE principal_id='none#alice'", &[])?;
            assert!(local_node(&state, &client, "human", "default")?.is_none());
            for (label, generic) in [
                (" @ÉLODIE ", true),
                ("You (@ÉLODIE)", true),
                (" @ÉLODIE (Me) ", true),
                ("@bob (Me)", false),
                ("Élodie notes", false),
                (" default ", true),
            ] {
                assert_eq!(is_generic_session_label(label, "élodie", "home"), generic);
            }
            assert_eq!(distinct_label(" CAFÉ ", "café", "alice", "home"), None);
            assert_eq!(distinct_label(" @BOB (mE) ", "", " Bob ", "home"), None);
            assert_eq!(
                distinct_label("Bob reviews", "", "bob", "home"),
                Some("Bob reviews")
            );
            Ok(())
        })();
        fs::remove_dir_all(root).map_err(|e| e.to_string())?;
        result
    }

    #[test]
    fn human_title_defaults_reach_response_local_state_and_hub_without_changing_custom_titles(
    ) -> Result<(), String> {
        let root = std::env::temp_dir().join(format!("cito-registration-{}", random_uuid_v4()));
        let engine = Arc::new(HubEngine::open(&root.join("hub"))?);
        engine.set_plugin_roots(&[])?;
        let result = (|| {
            let state = LocalState::open(&root.join("state"))?;
            let client = HubClient::new(
                "work".into(),
                json!({"url":"local://"}),
                "alice",
                Some(engine.clone()),
            );
            for (harness, title, expected) in [
                ("human", Value::Null, "Human"),
                ("human", json!(""), "Human"),
                ("human", json!(" \n\t"), "Human"),
                ("human", json!("Review desk"), "Human"),
                ("fixture", json!(""), "Human receiver"),
                ("fixture", json!("Agent title"), "Agent title"),
            ] {
                let response = register_endpoint(
                    &state,
                    &client,
                    "host",
                    &json!({"about":"Human receiver"}),
                    &json!({"harness":harness,"session_id":"default","title":title}),
                )?;
                let id = string(&response, "canonical_listener_id");
                assert_eq!(response["title"], expected);
                assert_eq!(
                    state.listener("work", id)?.ok_or("Missing local row")?["title"],
                    expected
                );
                assert_eq!(
                    client.kv_get(id)?.ok_or("Missing hub row")?.0["title"],
                    expected
                );
            }
            let caller =
                json!({"harness":"fixture","session_id":"default","title":"Discovered title"});
            register_endpoint(
                &state,
                &client,
                "host",
                &json!({"about":"Work","title":"alice"}),
                &caller,
            )?;
            let reopened = LocalState::open(&root.join("state"))?;
            let response = register_endpoint(
                &reopened,
                &client,
                "host",
                &json!({"about":"Work"}),
                &caller,
            )?;
            assert_eq!(response["title"], "alice");
            assert_eq!(
                reopened.custom_title("fixture", "default")?.as_deref(),
                Some("alice")
            );
            let remote = client
                .kv_get(string(&response, "canonical_listener_id"))?
                .ok_or("Missing renamed row")?
                .0;
            assert_eq!(remote["title"], "alice");
            assert_eq!(remote["custom_title"], true);
            let id = string(&response, "canonical_listener_id").to_string();
            reopened.db.execute("UPDATE local_listeners SET consecutive_probe_failures=2 WHERE hub=? AND listener_id=?", &[json!("work"),json!(id)])?;
            register_endpoint(
                &reopened,
                &client,
                "host",
                &json!({"about":"Work"}),
                &caller,
            )?;
            let row = reopened
                .listener("work", &id)?
                .ok_or("Missing idempotent binding")?;
            assert_eq!(
                row["consecutive_probe_failures"], 2,
                "Idempotent registration retains the current budget"
            );
            let transient = json!({"ok":true,"status":"transient_error"});
            super::super::receiver::apply_probe(&reopened, &client, &row, &transient)?;
            let revoked = reopened
                .listener("work", &id)?
                .ok_or("Missing revoked binding")?;
            assert_eq!(revoked["consecutive_probe_failures"], 3);
            assert_eq!(revoked["status"], "UNLISTENED");
            register_endpoint(
                &reopened,
                &client,
                "host",
                &json!({"about":"Work"}),
                &caller,
            )?;
            let fresh = reopened
                .listener("work", &id)?
                .ok_or("Missing replacement binding")?;
            assert_eq!(fresh["consecutive_probe_failures"], 0);
            super::super::receiver::apply_probe(&reopened, &client, &fresh, &transient)?;
            let probed = reopened
                .listener("work", &id)?
                .ok_or("Missing probed replacement")?;
            assert_eq!(probed["consecutive_probe_failures"], 1);
            assert_eq!(probed["status"], "ACTIVE");
            // Hold an independent SQLite writer so revocation lands after the remote
            // CAS but before registration can acquire its local write transaction.
            let writer = super::super::database::Database::open(&root.join("state/state.sqlite"))?;
            let replacement = std::thread::scope(|scope| -> Result<Value, String> {
                let pending=writer.transaction(|connection| {
                    let pending=std::thread::Builder::new().spawn_scoped(scope, ||register_endpoint(&reopened,&client,"host",&json!({"about":"Concurrent refresh"}),&caller)).map_err(|e| e.to_string())?;
                    let deadline=std::time::Instant::now()+std::time::Duration::from_secs(3);
                    loop {
                        if client.kv_get(&id)?.is_some_and(|(remote,_)|remote["about"]=="Concurrent refresh") { break; }
                        if std::time::Instant::now()>=deadline { return Err("Registration did not publish its remote CAS".into()); }
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    assert_eq!(connection.execute("UPDATE local_listeners SET status='UNLISTENED',updated_at=? WHERE hub=? AND listener_id=? AND status='ACTIVE' AND binding_generation=? AND owner_token=?", &[json!(now_ms()),json!("work"),json!(id),probed["binding_generation"].clone(),probed["owner_token"].clone()])?,1);
                    Ok(pending)
                })?;
                pending.join().map_err(|_| "Registration worker panicked")?
            })?;
            let final_row = reopened
                .listener("work", &id)?
                .ok_or("Missing transaction-fenced replacement")?;
            assert_eq!(final_row["status"], "ACTIVE");
            assert!(
                replacement["binding_generation"].as_u64() > probed["binding_generation"].as_u64()
            );
            assert_ne!(final_row["owner_token"], probed["owner_token"]);
            let before_detach = client.kv_get(&id)?;
            let stale = detach_channel_expected(&client, &id, "host:fixture", &probed);
            assert!(stale.is_err_and(|error| error.starts_with("STALE_GENERATION:")));
            assert_eq!(
                client.kv_get(&id)?,
                before_detach,
                "An old revocation cannot detach the retried binding"
            );
            Ok(())
        })();
        engine.shutdown();
        fs::remove_dir_all(root).map_err(|e| e.to_string())?;
        result
    }

    #[test]
    fn closed_registration_compensates_only_its_captured_channel() -> Result<(), String> {
        let root = crate::core::hub::TestDirectory(std::env::temp_dir().join(random_uuid_v4()));
        let engine = Arc::new(HubEngine::open(&root.join("hub"))?);
        let state = LocalState::open(&root.join("local"))?;
        let server = engine.start_server(
            "127.0.0.1",
            0,
            crate::core::auth::HubAuth::new("none", None, None, None)?,
        )?;
        let slot = || {
            HubClient::new(
                "work".into(),
                json!({"url":format!("http://{}",server.address),"authMode":"none"}),
                "alice",
                None,
            )
        };
        for harness in ["fixture", "human"] {
            let client = slot();
            let caller = json!({"harness":harness,"session_id":"default","title":"Review"});
            let args = json!({"about":"Review"});
            let channel = format!("host:{harness}");
            state.db.execute("CREATE TRIGGER fail_local BEFORE INSERT ON local_listeners BEGIN SELECT RAISE(ABORT,'local registration failed'); END", &[])?;
            let failed = register_endpoint(&state, &client, "host", &args, &caller).unwrap_err();
            assert!(failed.contains("local registration failed"), "{failed}");
            state.db.execute("DROP TRIGGER fail_local", &[])?;
            let id = listener_id("none#alice", harness, "default");
            assert_eq!(
                client.kv_get(&id)?.unwrap().0["channels"][&channel]["state"],
                "UNLISTENED"
            );
            let binding = register_endpoint(&state, &client, "host", &args, &caller)?;
            let id = string(&binding, "canonical_listener_id");
            let captured = state.listener("work", id)?.unwrap();
            // Simulate the failed local transaction: no committed pre-image
            // remains to authorize reuse of the detached token.
            state.db.execute(
                "DELETE FROM local_listeners WHERE listener_id=?",
                &[json!(id)],
            )?;
            client.close();
            compensate_registration(
                &client,
                id,
                &channel,
                captured["binding_generation"].as_u64().unwrap(),
                string(&captured, "owner_token"),
            );
            assert!(client.check_current().is_err());
            let current = slot();
            assert_ne!(
                current.kv_get(id)?.unwrap().0["channels"][&channel]["state"],
                "ACTIVE"
            );
            register_endpoint(&state, &current, "host", &args, &caller)?;
            compensate_registration(
                &client,
                id,
                &channel,
                captured["binding_generation"].as_u64().unwrap(),
                string(&captured, "owner_token"),
            );
            assert_eq!(
                current.kv_get(id)?.unwrap().0["channels"][&channel]["state"],
                "ACTIVE"
            );
        }
        engine.shutdown();
        Ok(())
    }

    #[test]
    fn agent_registration_reuses_only_live_hub_bindings() -> Result<(), String> {
        let root = crate::core::hub::TestDirectory(std::env::temp_dir().join(random_uuid_v4()));
        let engine = Arc::new(HubEngine::open(&root.join("hub"))?);
        let db = super::super::database::Database::open(&root.join("hub/hub.sqlite"))?;
        let client = HubClient::new(
            "work".into(),
            json!({"url":"local://"}),
            "alice",
            Some(engine.clone()),
        );
        let first = LocalState::open(&root.join("first"))?;
        let second = LocalState::open(&root.join("second"))?;
        let caller = json!({"harness":"fixture","session_id":"review","title":"Original"});
        let args = json!({"about":"Review"});
        let enroll = |state, host| register_endpoint(state, &client, host, &args, &caller);
        let initial = enroll(&first, "first")?;
        let id = string(&initial, "canonical_listener_id");
        let read_remote = || -> Result<Value, String> {
            client
                .kv_get(id)?
                .map(|(row, _)| row)
                .ok_or("Missing Hub binding".into())
        };
        let save_history = |row: &Value| {
            db.execute(
                "UPDATE hub_kv SET value=CAST(? AS BLOB) WHERE key=?",
                &[json!(row.to_string()), json!(id)],
            )
        };
        let mut remote = read_remote()?;
        let original_owner = remote["owner_token"].clone();
        // Simulate a stored compatibility summary lagging behind live attachments.
        remote["state"] = json!("UNLISTENED");
        save_history(&remote)?;
        assert_eq!(
            enroll(&first, "first")?["binding_generation"],
            initial["binding_generation"]
        );
        assert_eq!(
            read_remote()?["channels"]["first:fixture"]["owner_token"],
            original_owner
        );
        assert_eq!(
            enroll(&second, "second")?["binding_generation"],
            initial["binding_generation"]
        );
        let mut remote = read_remote()?;
        assert_eq!(remote["owner_token"], original_owner);
        let second_owner = remote["channels"]["second:fixture"]["owner_token"].clone();

        // Restore a historical row without going through a write that renews attachments.
        let retained_at = client.server_now() - 90_000;
        for host in ["first:fixture", "second:fixture"] {
            remote["channels"][host]["updated_at_ms"] = json!(retained_at);
            assert_eq!(remote["channels"][host]["state"], "ACTIVE");
        }
        assert_eq!(remote["state"], "ACTIVE");
        save_history(&remote)?;
        let row = second
            .listener("work", id)?
            .ok_or("Missing local binding")?;
        second.set_custom_title("fixture", "review", "Updated")?;
        sync_custom_title(&second, &client, "second", &row)?;
        assert_eq!(read_remote()?["title"], "Original");

        let replacement = enroll(&second, "second")?;
        assert_eq!(replacement["binding_generation"], 2);
        let remote = read_remote()?;
        assert_ne!(remote["owner_token"], original_owner);
        assert_ne!(
            remote["channels"]["second:fixture"]["owner_token"],
            second_owner
        );
        assert_eq!(
            remote["channels"]["second:fixture"]["owner_token"],
            remote["owner_token"]
        );
        assert_eq!(
            remote["channels"]["first:fixture"]["updated_at_ms"],
            retained_at
        );
        assert_eq!(remote["title"], "Updated");
        client.rpc(
            "node_control",
            &json!({"idempotency_key":"unpin-second",
            "command":{"kind":"node","listener_id":id,"device":"second","action":"unpin"}}),
        )?;
        let mut remote = read_remote()?;
        assert_eq!(remote["channels"]["second:fixture"]["listen_mode"], "auto");
        remote["channels"]["first:fixture"]["updated_at_ms"] =
            json!(client.server_now() - 1_900_000);
        save_history(&remote)?;
        assert_eq!(enroll(&second, "second")?["binding_generation"], 2);
        let remote = read_remote()?;
        assert!(remote["channels"].get("first:fixture").is_none());
        assert_eq!(
            remote["channels"]["second:fixture"]["listen_mode"],
            "manual"
        );
        assert_eq!(
            client
                .attachment_control("second", "fixture", "review")?
                .unwrap()["listen_mode"],
            "manual"
        );
        engine.shutdown();
        Ok(())
    }

    #[test]
    fn delayed_endpoint_detach_preserves_the_latest_registration() -> Result<(), String> {
        let root = crate::core::hub::TestDirectory(
            std::env::temp_dir().join(format!("cito-endpoint-switch-{}", random_uuid_v4())),
        );
        let engine = Arc::new(HubEngine::open(&root.join("hub"))?);
        let state = LocalState::open(&root.join("state"))?;
        let client = HubClient::new(
            "work".into(),
            json!({"url":"local://"}),
            "alice",
            Some(engine.clone()),
        );
        let enroll = |session: &str| {
            register_endpoint(
                &state,
                &client,
                "host",
                &json!({"about":"Review"}),
                &json!({"session_id":session,"harness":"fixture","endpoint_pid":42}),
            )
        };
        let old_a = enroll("a")?;
        let a = string(&old_a, "canonical_listener_id");
        let b = enroll("b")?;
        let b = string(&b, "canonical_listener_id");
        assert_eq!(state.listener("work", a)?.unwrap()["status"], "UNLISTENED");
        // Delay B's remote settlement until A has reclaimed the same endpoint.
        let new_a = enroll("a")?;
        assert_ne!(old_a["binding_generation"], new_a["binding_generation"]);
        crate::core::daemon::DaemonService::reconcile_unlistened(&state, &client, "host")?;
        assert_eq!(state.listener("work", a)?.unwrap()["status"], "ACTIVE");
        assert_eq!(state.listener("work", b)?.unwrap()["status"], "UNLISTENED");
        assert_eq!(
            client.kv_get(a)?.unwrap().0["channels"]["host:fixture"]["state"],
            "ACTIVE"
        );
        assert_ne!(
            client.kv_get(b)?.unwrap().0["channels"]["host:fixture"]["state"],
            "ACTIVE"
        );
        assert!(state
            .db
            .query("SELECT 1 FROM pending_hub_detaches", &[])?
            .is_empty());
        engine.shutdown();
        Ok(())
    }

    #[test]
    fn agent_registration_uses_hub_scope_default_and_preserves_explicit_scope() -> Result<(), String>
    {
        let root = crate::core::hub::TestDirectory(std::env::temp_dir().join(random_uuid_v4()));
        for (name, mode, config, default_scope) in [
            (
                "local",
                "none",
                json!({"url":"local://","defaultScope":"self"}),
                "workspace",
            ),
            (
                "token",
                "token",
                json!({"url":"https://work.example.com","authMode":"token","auth_mode":"oidc","defaultScope":"self"}),
                "workspace",
            ),
            (
                "none",
                "none",
                json!({"url":"https://work.example.com","authMode":"none","defaultScope":"self"}),
                "workspace",
            ),
            (
                "oidc",
                "oidc",
                json!({"url":"https://work.example.com","auth_mode":"oidc","defaultScope":"workspace"}),
                "self",
            ),
        ] {
            let engine = Arc::new(HubEngine::open_with_auth_mode(
                &root.join(name).join("hub"),
                mode,
            )?);
            let state = LocalState::open(&root.join(name).join("state"))?;
            let client = HubClient::new(name.into(), config, "alice", Some(engine.clone()));
            for (session, refresh) in [
                ("manual", json!({"about":"Review"})),
                (
                    "restore",
                    json!({"about":"Review","_auto":true,"_restore":true}),
                ),
                ("auto", json!({"about":"Review","_auto":true})),
            ] {
                let caller = json!({"harness":"fixture","session_id":session});
                let enroll = |args: &Value, expected, explicit| -> Result<String, String> {
                    let result = register_endpoint(&state, &client, "host", args, &caller)?;
                    let id = string(&result, "canonical_listener_id");
                    let local = state.listener(name, id)?.ok_or("Missing local binding")?;
                    let (remote, _) = client.kv_get(id)?.ok_or("Missing Hub registration")?;
                    for row in [&result, &local, &remote] {
                        assert_eq!(row["scope"], expected, "{name}/{session}");
                    }
                    assert_eq!(remote.get("scope_explicit"), explicit, "{name}/{session}");
                    Ok(id.into())
                };
                let id = enroll(&refresh, default_scope, None)?;
                let before = client
                    .directory()?
                    .into_iter()
                    .find(|row| row["listener_id"] == id)
                    .ok_or("Missing directory registration")?;
                let explicit_self = json!({"about":"Review","scope":"self"});
                let explicit = json!(true);
                assert_eq!(enroll(&explicit_self, "self", Some(&explicit))?, id);
                let cached = client
                    .cached_directory()
                    .into_iter()
                    .find(|row| row["listener_id"] == id)
                    .ok_or("Missing cached registration")?;
                assert_eq!(cached["binding_generation"], before["binding_generation"]);
                assert_eq!(cached["scope"], "self", "{name}/{session}");
                assert_eq!(cached["scope_explicit"], true, "{name}/{session}");
                enroll(&refresh, "self", Some(&explicit))?;

                // Emulate a pre-upgrade Hub row and local binding that both defaulted to self.
                let (mut legacy, revision) =
                    client.kv_get(&id)?.ok_or("Missing Hub registration")?;
                legacy.as_object_mut().unwrap().remove("scope_explicit");
                client.kv_save(&id, &legacy, Some(revision))?;
                enroll(&refresh, default_scope, None)?;
            }
            engine.shutdown();
        }
        Ok(())
    }

    #[test]
    fn oidc_session_scope_is_not_recomputed_on_renewal_or_reenrollment() -> Result<(), String> {
        let root = crate::core::hub::TestDirectory(std::env::temp_dir().join(random_uuid_v4()));
        let engine = Arc::new(HubEngine::open_with_auth_mode(&root.join("hub"), "oidc")?);
        let state = LocalState::open(&root.join("state"))?;
        let mut client = HubClient::new(
            "work".into(),
            json!({"url":"https://hub.example.com","authMode":"oidc"}),
            "alice",
            Some(engine),
        );
        client.identity =
            json!({"oidc":true,"principal_id":"https://id.example.com#alice","owner_user":"alice"});
        let toggle = |mode| json!({"about":"Review","_auto":mode});
        let enroll = |client: &HubClient,
                      session,
                      args: &Value,
                      scope,
                      explicit|
         -> Result<String, String> {
            let row = register_endpoint(
                &state,
                client,
                "host",
                args,
                &json!({"harness":"fixture","session_id":session}),
            )?;
            let id = string(&row, "canonical_listener_id");
            let remote = client.kv_get(id)?.ok_or("Missing Hub registration")?.0;
            assert_eq!(row["scope"], scope);
            assert_eq!(remote["scope"], scope);
            assert_eq!(
                remote["scope_explicit"].as_bool().unwrap_or(false),
                explicit
            );
            Ok(id.to_owned())
        };
        let manual = enroll(&client, "manual", &toggle(false), "self", false)?;
        let automatic = enroll(&client, "automatic", &toggle(true), "self", false)?;
        let automatic_binding = state
            .listener("work", &automatic)?
            .ok_or("Missing automatic binding")?;
        detach_channel_expected(&client, &automatic, "host:fixture", &automatic_binding)?;
        let (retained, _) = client
            .kv_get(&automatic)?
            .ok_or("Missing retained registration")?;
        assert_eq!(
            crate::core::lease::evaluate_node_lease(&retained, now_ms()),
            "UNLISTENED"
        );
        client.config["defaultSessionScope"] = json!("workspace");
        let remote = client
            .directory()?
            .into_iter()
            .find(|row| row["listener_id"] == manual)
            .ok_or("Missing manual directory row")?;
        reconcile_directory_scope(&state, &client, "host", &remote)?;
        assert_eq!(state.listener("work", &manual)?.unwrap()["scope"], "self");
        assert_eq!(
            enroll(&client, "manual", &toggle(false), "self", false)?,
            manual
        );
        assert_eq!(
            enroll(&client, "automatic", &toggle(true), "self", false)?,
            automatic
        );
        enroll(&client, "new", &toggle(true), "workspace", false)?;
        enroll(
            &client,
            "manual",
            &json!({"about":"Review","scope":"workspace"}),
            "workspace",
            true,
        )?;
        client.config["defaultSessionScope"] = json!("self");
        enroll(&client, "manual", &toggle(false), "workspace", true)?;
        enroll(&client, "new", &toggle(true), "workspace", false)?;
        Ok(())
    }

    #[test]
    fn human_control_conflict_refreshes_cached_registration_without_replaying() -> Result<(), String>
    {
        let root = crate::core::hub::TestDirectory(std::env::temp_dir().join(random_uuid_v4()));
        let engine = Arc::new(HubEngine::open(&root.join("hub"))?);
        engine.set_plugin_roots(&[])?;
        let server = engine.start_server(
            "127.0.0.1",
            0,
            super::super::auth::HubAuth::new("none", None, None, None)?,
        )?;
        let client = HubClient::new(
            "work".into(),
            json!({"url":format!("http://{}", server.address),"authMode":"none"}),
            "alice",
            None,
        );
        let state = LocalState::open(&root.join("state"))?;
        let initial = register_endpoint(
            &state,
            &client,
            "host",
            &json!({"about":"Human receiver"}),
            &json!({"harness":"human","session_id":"default"}),
        )?;
        let id = string(&initial, "canonical_listener_id");
        let cached = || {
            client
                .cached_directory()
                .into_iter()
                .find(|row| row["listener_id"] == id)
                .ok_or("Missing cached Human registration")
        };
        let before = cached()?;
        let revision = before["human_control_revision"].clone();
        assert_eq!(revision, 1);
        let updated = engine.rpc(
            "human_inbox_update",
            &json!({"node_id":id,"expected_control_revision":revision,"paused":true,"about":"Review: approvals"}),
            Some(&client.identity),
        )?;
        // The cached registration stays unchanged; its projected Hub clock advances.
        let unchanged = cached()?;
        let mut expected = before.clone();
        assert!(
            unchanged["server_now_ms"].as_u64().unwrap()
                >= before["server_now_ms"].as_u64().unwrap()
        );
        expected["server_now_ms"] = unchanged["server_now_ms"].clone();
        assert_eq!(unchanged, expected);
        let conflict = client.human_request(
            "human_inbox_update",
            &json!({"node_id":id,"expected_control_revision":revision,"paused":false}),
        );
        assert!(conflict.is_err(), "A stale revision must not be replayed");
        let after = cached()?;
        assert_eq!(after["human_control_revision"], 2);
        assert_eq!(after["human_paused"], true);
        assert_eq!(after["about"], "Review: approvals");
        assert_eq!(after["channels"], before["channels"]);
        assert_eq!(
            client.kv_get(id)?.ok_or("Missing Human registration")?.0,
            updated["record"]
        );
        server.shutdown();
        engine.shutdown();
        Ok(())
    }

    #[test]
    fn automatic_second_host_preserves_remote_scope() -> Result<(), String> {
        let root = std::env::temp_dir().join(format!("cito-human-devices-{}", random_uuid_v4()));
        let engine = Arc::new(HubEngine::open(&root.join("hub"))?);
        engine.set_plugin_roots(&[])?;
        let result = (|| {
            let first = LocalState::open(&root.join("first"))?;
            let second = LocalState::open(&root.join("second"))?;
            let client = HubClient::new(
                "work".into(),
                json!({"url":"local://"}),
                "alice",
                Some(engine.clone()),
            );
            let caller = json!({"harness":"human","session_id":"default","title":"Human"});
            let initial = register_endpoint(
                &first,
                &client,
                "first-host",
                &json!({"about":"Ignored device description"}),
                &caller,
            )?;
            let id = string(&initial, "canonical_listener_id");
            client.human_request("human_inbox_update",&json!({"node_id":id,"expected_control_revision":1,"paused":true,"scope":"self","about":"Release approvals"}))?;
            let attached = register_automatic_human(
                &second,
                &client,
                "second-host",
                &json!({"about":"Must not overwrite","scope":"workspace"}),
                &caller,
            )?;
            assert_eq!(attached["scope"], "self");
            assert_eq!(attached["about"], "Release approvals");
            let record = client.kv_get(id)?.ok_or("Missing Human")?.0;
            assert_eq!(record["human_paused"], true);
            assert_eq!(record["human_control_revision"], 2);
            let first_row = first.listener("work", id)?.ok_or("Missing device")?;
            detach_channel_expected(&client, id, "first-host:human", &first_row)?;
            assert!(first.pause_listener_for(&first_row)?);
            client.human_request(
                "human_inbox_update",
                &json!({"node_id":id,"expected_control_revision":2,"paused":false}),
            )?;
            assert!(
                register_automatic_human(
                    &first,
                    &client,
                    "first-host",
                    &json!({"about":"Human"}),
                    &caller
                )
                .is_err(),
                "A shared Resume must not reattach an explicitly detached device"
            );
            let resumed = client.kv_get(id)?.ok_or("Missing Human")?.0;
            assert_eq!(resumed["about"], "Release approvals");
            assert!(resumed["channels"].get("first-host:human").is_none());
            assert!(resumed["device_generation_fences"]["first-host:human"]
                .as_u64()
                .is_some());
            assert_eq!(resumed["channels"]["second-host:human"]["state"], "ACTIVE");
            register_endpoint(
                &first,
                &client,
                "first-host",
                &json!({"about":"Human"}),
                &caller,
            )?;
            let final_record = client.kv_get(id)?.ok_or("Missing Human")?.0;
            assert_eq!(final_record["human_control_revision"], 3);
            assert_eq!(final_record["scope"], "self");
            assert_eq!(
                final_record["channels"]["first-host:human"]["binding_generation"],
                2
            );
            assert_eq!(
                final_record["channels"]["second-host:human"]["binding_generation"],
                1
            );
            client.rpc("js_publish", &json!({"subject":format!("cito.signal.{id}"),"data":{"signal_id":"after-reattach","to":id,"target_generation":final_record["binding_generation"],"from":{"principal_id":client.identity["principal_id"],"user":"alice","host_name":"desktop","title":"Sender"},"message":"Fresh Human message"}}))?;
            for state in [&first, &second] {
                let row = state.listener("work", id)?.ok_or("Missing local Human")?;
                super::super::receiver::poll_listener(state, &client, &row, None, &root, |_| {})?;
                let signals = state.db.query(
                    "SELECT state,held_reason FROM local_signals WHERE signal_id='after-reattach'",
                    &[],
                )?;
                assert_eq!(signals.len(), 1);
                assert_eq!(signals[0]["state"], "RECEIVED");
                assert!(signals[0]["held_reason"].is_null());
            }
            assert_eq!(
                final_record["channels"]["first-host:human"]["state"],
                "ACTIVE"
            );
            Ok(())
        })();
        engine.shutdown();
        fs::remove_dir_all(root).map_err(|e| e.to_string())?;
        result
    }
}
