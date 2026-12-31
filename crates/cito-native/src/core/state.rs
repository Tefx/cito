use super::primitives::same_canonical_hub_endpoint;
use super::{
    auth::principal_ids_equal,
    config::HubTrust,
    database::{Connection, Database},
    identity::{
        canonical_node_id, format_signal_reference, hash, normalize_slug, public_listener_id,
        string,
    },
    mcp_protocol::{format_wake_payload, trust_label},
};
use crate::core::primitives::split_scoped_id;
use crate::core::primitives::LOCAL_HUB_URL;
use crate::support::now_ms;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

mod activity;
pub(super) use activity::{
    record_outbound_activity, ActivityBulk, ActivityFilter, ActivityMutation, ActivityProfile,
};

pub(super) const SINGLE_ROW_RESERVE: usize = 1024;
pub(super) const INBOX_SIGNAL_BYTES: usize = 7 * 1024 * 1024 - SINGLE_ROW_RESERVE;
const MAX_WAKE_CARD_BYTES: usize = 512 * 1024;
pub(super) const WAKE_LEASE_MS: u64 = 30_000;
const DIRECTORY_MRU_LIMIT: usize = 128;
const LOCAL_SIGNALS_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS local_signals (
    hub TEXT NOT NULL DEFAULT 'default', signal_id TEXT NOT NULL, listener_id TEXT NOT NULL, seq INTEGER NOT NULL,
    binding_generation INTEGER NOT NULL, from_user TEXT NOT NULL, from_host_name TEXT NOT NULL, from_harness TEXT,
    from_listener_id TEXT, from_title TEXT NOT NULL, from_about TEXT, message TEXT NOT NULL, held_reason TEXT,
    in_reply_to TEXT, created_at TEXT NOT NULL, expires_at_ms INTEGER NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('RECEIVED','DISPATCHING','DISPATCHED','STORED_PASSIVE','EXPIRED_UNSENT')),
    batch_id TEXT, batch_expires_at_ms INTEGER, dispatcher_token TEXT, queue_written INTEGER NOT NULL DEFAULT 0,
    acknowledged_at_ms INTEGER, batch_card TEXT, PRIMARY KEY(hub,signal_id,seq));";
const PENDING_ACK_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS pending_hub_acks(
    hub TEXT NOT NULL,node_id TEXT NOT NULL,signal_id TEXT NOT NULL,seq INTEGER,channel_id TEXT NOT NULL,
    acked_at_ms INTEGER NOT NULL,hub_url TEXT,principal_id TEXT,PRIMARY KEY(hub,node_id,signal_id,seq));";
const PARENT_SEQ_COLUMN: (&str, &str) = ("parent_seq", "INTEGER");
const OUTBOUND_TABLE: &str = "CREATE TABLE IF NOT EXISTS local_outbound_activity (
    id INTEGER PRIMARY KEY AUTOINCREMENT, hub TEXT NOT NULL, hub_url TEXT NOT NULL, principal_id TEXT NOT NULL,
    signal_id TEXT NOT NULL, listener_id TEXT NOT NULL, target_public_id TEXT NOT NULL, target_user TEXT NOT NULL,
    target_harness TEXT NOT NULL, target_title TEXT NOT NULL, from_user TEXT NOT NULL, from_host_name TEXT NOT NULL,
    message TEXT NOT NULL, in_reply_to TEXT, created_at TEXT NOT NULL)";
const OUTBOUND_COLUMNS: &[(&str, &str)] = &[
    PARENT_SEQ_COLUMN,
    ("seq", "INTEGER CHECK(seq IS NULL OR seq > 0)"),
    ("from_harness", "TEXT DEFAULT 'human'"),
    ("from_listener_id", "TEXT"),
    ("from_title", "TEXT NOT NULL DEFAULT ''"),
    ("delivery_hint", "TEXT"),
    ("activity_hidden", "INTEGER NOT NULL DEFAULT 0"),
];
const OUTBOUND_INDEXES: [&str; 2] = [
    "CREATE UNIQUE INDEX outbound_by_pub ON local_outbound_activity(hub, signal_id, seq) WHERE seq IS NOT NULL",
    "CREATE UNIQUE INDEX outbound_legacy ON local_outbound_activity(hub, signal_id) WHERE seq IS NULL",
];
const STATE_SCHEMA_VERSION: i64 = 8;
const FROM_HOST_ID: (&str, &str) = ("from_host_id", "TEXT");
const PREVIOUS_POLICY_KEY: (&str, &str) = ("previous_key", "TEXT");
const EXPLICIT_HUB_TITLE: (&str, &str) = ("hub_title_explicit", "INTEGER NOT NULL DEFAULT 0");
const ADDED_SIGNAL_COLUMNS: &[(&str, &str)] = &[
    PARENT_SEQ_COLUMN,
    ("remote_ingress", "INTEGER DEFAULT NULL"),
    ("card_trust", "TEXT DEFAULT NULL"),
    ("batch_submitted", "INTEGER NOT NULL DEFAULT 0"),
    // A successful and an unknown insertion both set queue_written.
    ("queue_confirmed", "INTEGER NOT NULL DEFAULT 0"),
    ("activity_hidden", "INTEGER NOT NULL DEFAULT 0"),
    ("retired_signal_id", "TEXT"),
    ("retired_hub_url", "TEXT"),
    ("delivered_at_ms", "INTEGER"),
    ("wake_not_before_ms", "INTEGER NOT NULL DEFAULT 0"),
    ("hub_url", "TEXT"),
    ("principal_id", "TEXT"),
    (
        "hub_ack_source",
        "TEXT CHECK(hub_ack_source IN ('live','tombstone'))",
    ),
];
const SENT_RECEIPT_COLUMNS: &[(&str, &str)] =
    &[("human_context", "TEXT"), ("delivery_hint", "TEXT")];
const HUB_ALIAS_COLUMNS: &[(&str, &str)] = &[
    ("route_url", "TEXT NOT NULL DEFAULT ''"),
    ("target_hub", "TEXT"),
    ("source_config", "TEXT"),
];

fn has_columns(rows: &[Value], required: &[(&str, &str)]) -> bool {
    required
        .iter()
        .all(|(name, _)| rows.iter().any(|r| r["name"] == *name))
}

fn add_missing_columns(
    c: &Connection,
    table: &str,
    additions: &[(&str, &str)],
) -> Result<(), String> {
    let columns = c.query(&format!("PRAGMA table_info({table})"), &[])?;
    for &(name, definition) in additions {
        if !columns.iter().any(|r| r["name"] == name) {
            c.execute(
                &format!("ALTER TABLE {table} ADD COLUMN {name} {definition}"),
                &[],
            )?;
        }
    }
    Ok(())
}

fn migrate_outbound_activity(c: &Connection) -> Result<(), String> {
    c.execute(OUTBOUND_TABLE, &[])?;
    add_missing_columns(c, "local_outbound_activity", OUTBOUND_COLUMNS)?;
    if c.query("PRAGMA index_list(local_outbound_activity)", &[])?
        .iter()
        .any(|row| row["origin"] == "u")
    {
        // SQLite cannot drop the autoindex backing the v7 table constraint.
        let columns = c.query("PRAGMA table_info(local_outbound_activity)", &[])?;
        let fields = columns
            .iter()
            .map(|row| format!("\"{}\"", string(row, "name").replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(",");
        c.execute(
            "ALTER TABLE local_outbound_activity RENAME TO old_local_outbound_activity",
            &[],
        )?;
        c.execute(OUTBOUND_TABLE, &[])?;
        add_missing_columns(c, "local_outbound_activity", OUTBOUND_COLUMNS)?;
        c.execute(&format!("INSERT INTO local_outbound_activity({fields}) SELECT {fields} FROM old_local_outbound_activity; DROP TABLE old_local_outbound_activity"), &[])?;
    }
    for (name, definition) in ["outbound_by_pub", "outbound_legacy"]
        .into_iter()
        .zip(OUTBOUND_INDEXES)
    {
        if c.query(
            "SELECT 1 FROM sqlite_master WHERE name=? AND sql=?",
            &[json!(name), json!(definition)],
        )?
        .is_empty()
        {
            c.execute(&format!("DROP INDEX IF EXISTS {name}; {definition}"), &[])?;
        }
    }
    Ok(())
}

fn migrate_signal_keys(c: &Connection) -> Result<(), String> {
    let columns = c.query("PRAGMA table_info(local_signals)", &[])?;
    if columns.iter().any(|r| r["name"] == "seq" && r["pk"] == 0) {
        c.execute("ALTER TABLE local_signals RENAME TO old_local_signals", &[])?;
        c.execute(LOCAL_SIGNALS_SCHEMA, &[])?;
        add_missing_columns(c, "local_signals", ADDED_SIGNAL_COLUMNS)?;
        let fields = "rowid,hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_harness,from_listener_id,from_title,from_about,message,held_reason,in_reply_to,created_at,expires_at_ms,state,batch_id,batch_expires_at_ms,dispatcher_token,queue_written,acknowledged_at_ms,batch_card";
        let added = ADDED_SIGNAL_COLUMNS
            .iter()
            .map(|(name, _)| *name)
            .collect::<Vec<_>>()
            .join(",");
        c.execute(&format!("INSERT INTO local_signals({fields},{added}) SELECT {fields},{added} FROM old_local_signals; DROP TABLE old_local_signals"), &[])?;
    }
    add_missing_columns(
        c,
        "pending_hub_acks",
        &[("hub_url", "TEXT"), ("principal_id", "TEXT")],
    )?;
    if !c
        .query("PRAGMA table_info(pending_hub_acks)", &[])?
        .iter()
        .any(|r| r["name"] == "seq")
    {
        c.execute(
            "ALTER TABLE pending_hub_acks RENAME TO old_pending_hub_acks",
            &[],
        )?;
        c.execute(PENDING_ACK_SCHEMA, &[])?;
        // Recover the publication only from a matching local commit. A missing
        // or differently bound copy gives no evidence of the original sequence.
        c.execute("INSERT INTO pending_hub_acks(hub,node_id,signal_id,seq,channel_id,acked_at_ms,hub_url,principal_id)
            SELECT a.hub,a.node_id,a.signal_id,
                CASE WHEN count(s.seq)=1 THEN min(s.seq) END,a.channel_id,a.acked_at_ms,a.hub_url,a.principal_id
            FROM old_pending_hub_acks a LEFT JOIN local_signals s
            ON s.hub=a.hub AND s.listener_id=a.node_id AND s.signal_id=a.signal_id AND s.seq>0
               AND s.hub_url=a.hub_url AND s.principal_id=a.principal_id AND s.acknowledged_at_ms=a.acked_at_ms
            GROUP BY a.rowid; DROP TABLE old_pending_hub_acks", &[])?;
    }
    Ok(())
}

/// The route policy is the receiving remote profile's trust or, on the embedded
/// route, the local host's policy for HTTP and unknown-origin signals.
pub fn effective_trust(url: &str, remote_ingress: Option<i64>, route_trust: HubTrust) -> HubTrust {
    if url == LOCAL_HUB_URL && remote_ingress == Some(0) {
        HubTrust::Trusted
    } else {
        route_trust
    }
}
const ADDED_LISTENER_COLUMNS: &[(&str, &str)] = &[
    ("hub_url", "TEXT"),
    ("updated_at", "INTEGER NOT NULL DEFAULT 0"),
    ("ack_scan_seq", "INTEGER NOT NULL DEFAULT 0"),
    (
        "listen_mode",
        "TEXT NOT NULL DEFAULT 'manual' CHECK(listen_mode IN ('manual','auto'))",
    ),
    ("user_stopped", "INTEGER NOT NULL DEFAULT 0"),
    ("process_identity", "TEXT"),
    ("wake_child_pid", "INTEGER"),
    ("wake_child_start", "TEXT"),
    ("retirement_reason", "TEXT"),
    // TEXT preserves all u64 revisions, including values above SQLite's signed range.
    ("retired_activity_revision", "TEXT"),
    ("last_activity_at_ms", "INTEGER"),
    ("last_activity_revision", "TEXT"),
];
const ACTIVITY_ORIGIN: &str = "s.hub_url,s.principal_id,l.hub_url AS target_hub_url,l.principal_id AS target_principal_id,l.status AS target_status";

/// The inbox embeds serialized JSON inside an MCP text string. Budget for both
/// escapes, fully qualified IDs and the longest subsequent wake disposition.
fn fits_inbox(hub: &str, signal: &Value, seq: u64, created: &str) -> Result<bool, String> {
    let from = &signal["from"];
    if [
        &signal["in_reply_to"],
        &from["harness"],
        &from["listener_id"],
        &from["about"],
    ]
    .iter()
    .any(|v| !v.is_null() && !v.is_string())
    {
        return Ok(false);
    }
    let reserved = format!("{hub:x<32}");
    let hub = reserved.as_str();
    let wire = json!({"hub":hub, "trust":"untrusted", "signal_id":format_signal_reference(hub,string(signal,"signal_id"),true), "seq":seq,
        "from":{"user":from["user"],"host_name":from["host_name"],"harness":from["harness"],"listener_id":from["listener_id"],"title":string(from,"title"),"about":from["about"]},
        "message":signal["message"], "in_reply_to":signal["in_reply_to"].as_str().map(|id|format_signal_reference(hub,id,true)),
        "created_at":created,"held_reason":"unlistened_before_dispatch"});
    Ok(serde_json::to_vec(&wire.to_string())
        .map_err(|e| e.to_string())?
        .len()
        <= INBOX_SIGNAL_BYTES)
}

#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;

/// Provider activity is source-owned. Effects and malformed revisions never renew leases.
pub(super) fn qualifying_activity(candidate: &Value) -> Option<(u64, u64)> {
    let activity = &candidate["activity"];
    if !matches!(activity["kind"].as_str(), Some("user_turn" | "unknown")) {
        return None;
    }
    Some((activity["revision"].as_u64()?, activity["at_ms"].as_u64()?))
}
pub(super) fn activity_revision(row: &Value, key: &str) -> Option<u64> {
    row[key]
        .as_str()
        .and_then(|s| s.parse().ok())
        .or_else(|| row[key].as_u64())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Retirement {
    HubStop,
    LocalStop,
    AutoDisabled,
}

enum WakeSettlement {
    Preserve,
    RebatchUnread,
    RejectedBeforeEffect,
    LostClaim,
}

enum DispatchCheck<'a> {
    Unread,
    InFlight,
    Submit(HubTrust, u32, &'a str),
}

// A child reserves its dispatch slot until the group is gone or the original
// generation can be safely reclaimed. The lease deadline survives restart.
fn wake_child_released(row: &Value, expired: bool) -> Result<bool, String> {
    if row["wake_child_pid"].is_null() && row["wake_child_start"].is_null() {
        return Ok(true);
    }
    let pid = row["wake_child_pid"]
        .as_u64()
        .filter(|pid| (2..=i32::MAX as u64).contains(pid))
        .ok_or("STATE_ERROR: Invalid wake child PID")? as u32;
    let started = row["wake_child_start"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("STATE_ERROR: Invalid wake child start time")?;
    crate::support::reclaim_process_group(pid, started, expired)
}

/// Whether a verified live candidate can replace a previous endpoint whose
/// process is gone or whose PID was demonstrably reused (including same-PID
/// takeover). Listener/session authority must be checked separately.
pub fn endpoint_takeover_allowed(previous: &Value, candidate: &Value) -> bool {
    let pid = |row: &Value| {
        row["endpoint_pid"]
            .as_u64()
            .and_then(|p| u32::try_from(p).ok())
            .filter(|p| (1..=i32::MAX as u32).contains(p))
    };
    let start = |row: &Value| {
        let identity = &row["process_identity"];
        if let Some(encoded) = identity.as_str() {
            serde_json::from_str::<Value>(encoded)
                .ok()
                .and_then(|value| value["started_at"].as_str().map(str::to_owned))
        } else {
            identity["started_at"].as_str().map(str::to_owned)
        }
    };
    let (Some(old), Some(new), Some(next)) = (pid(previous), pid(candidate), start(candidate))
    else {
        return false;
    };
    let same = crate::support::same_process_instance;
    if !crate::support::process_instance_matches(new, &next) {
        return false;
    }
    !crate::support::alive(old)
        || start(previous).is_some_and(|old_start| {
            crate::support::process_start(old)
                .is_some_and(|live| same(old, &old_start, old, &live) == Some(false))
        })
}

/// Identity of one committed local detach, not all work on its Hub.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct DetachTarget {
    pub(super) hub: String,
    pub(super) id: String,
    pub(super) endpoint: Option<String>,
    pub(super) principal: String,
    pub(super) generation: u64,
    pub(super) owner: String,
}

impl DetachTarget {
    pub(super) fn capture(row: &Value, url: &Value) -> Self {
        Self {
            hub: string(row, "hub").into(),
            id: string(row, "listener_id").into(),
            endpoint: url
                .as_str()
                .and_then(|url| crate::core::primitives::canonical_hub_endpoint(url).ok()),
            principal: string(row, "principal_id").into(),
            generation: row["binding_generation"].as_u64().unwrap_or(0),
            owner: string(row, "owner_token").into(),
        }
    }

    pub(super) fn pending_on(db: &Connection, hub: &str, id: &str) -> Result<Option<Self>, String> {
        Ok(db.query("SELECT l.*, p.hub_url AS detach_url FROM pending_hub_detaches p JOIN local_listeners l USING (hub, listener_id) WHERE p.hub=? AND p.listener_id=? AND l.status='UNLISTENED'", &[json!(hub),json!(id)])?
            .first().map(|row| Self::capture(row, &row["detach_url"])))
    }
}

#[derive(Clone)]
pub struct LocalState {
    pub db: Database,
    pub(super) instance_id: Arc<str>,
    activity_scope: Arc<Mutex<activity::ActivityScope>>,
    discovery_revisions: Arc<Mutex<HashMap<String, Arc<AtomicU64>>>>,
    registration_locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
}
impl LocalState {
    pub fn open(dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(dir.join("sockets")).map_err(|e| e.to_string())?;
        for path in [dir.to_path_buf(), dir.join("sockets")] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| e.to_string())?;
        }
        let db = Database::open(&dir.join("state.sqlite"))?;
        let current = db
            .query("PRAGMA user_version", &[])?
            .first()
            .and_then(|v| v["user_version"].as_i64())
            .unwrap_or(0);
        let schema_complete = |c: &Connection| -> Result<bool, String> {
            let listeners = c.query("PRAGMA table_info(local_listeners)", &[])?;
            let signals = c.query("PRAGMA table_info(local_signals)", &[])?;
            let pending = c.query("PRAGMA table_info(pending_hub_acks)", &[])?;
            Ok(has_columns(&listeners, ADDED_LISTENER_COLUMNS)
                && has_columns(&signals, ADDED_SIGNAL_COLUMNS)
                && signals.iter().any(|r| r["name"] == "seq" && r["pk"] == 3)
                && pending.iter().any(|r| r["name"] == "seq" && r["pk"] == 4)
                && c.query("SELECT 1 FROM sqlite_master WHERE type='index' AND name IN ('signals_activity_page','pending_hub_acks_binding','signals_ack_page')", &[])?.len() == 3
                && c.query("PRAGMA table_info(local_sent_idempotency)", &[])?
                    .iter()
                    .any(|r| r["name"] == "fallback_key")
                && c.query("SELECT 1 FROM sqlite_master WHERE type='table' AND name IN ('local_instance','directory_mru','local_outbound_activity')", &[])?.len() == 3
                && has_columns(&c.query("PRAGMA table_info(local_hub_aliases)", &[])?, HUB_ALIAS_COLUMNS)
                && c.query(
                    "SELECT 1 FROM local_hub_aliases WHERE route_url='' AND source_config IS NULL LIMIT 1",
                    &[],
                )?
                .is_empty())
        };
        let has_additions = |c: &Connection| -> Result<bool, String> {
            Ok(has_columns(
                &c.query("PRAGMA table_info(local_signals)", &[])?,
                &[FROM_HOST_ID],
            ) && has_columns(
                &c.query("PRAGMA table_info(local_sent_idempotency)", &[])?,
                SENT_RECEIPT_COLUMNS,
            ) && has_columns(
                &c.query("PRAGMA table_info(local_device_control)", &[])?,
                &[PREVIOUS_POLICY_KEY],
            ) && has_columns(
                &c.query("PRAGMA table_info(local_listeners)", &[])?,
                &[EXPLICIT_HUB_TITLE],
            ) && has_columns(
                &c.query("PRAGMA table_info(local_outbound_activity)", &[])?,
                OUTBOUND_COLUMNS,
            ) && c
                .query(
                    "SELECT 1 FROM sqlite_master WHERE sql IN (?,?)",
                    &OUTBOUND_INDEXES.map(|sql| json!(sql)),
                )?
                .len()
                == OUTBOUND_INDEXES.len()
                && !c
                    .query("PRAGMA index_list(local_outbound_activity)", &[])?
                    .iter()
                    .any(|row| row["origin"] == "u"))
        };
        let ensure_additions = |c: &Connection| -> Result<(), String> {
            add_missing_columns(c, "local_signals", &[FROM_HOST_ID])?;
            add_missing_columns(c, "local_sent_idempotency", SENT_RECEIPT_COLUMNS)?;
            c.execute("CREATE TABLE IF NOT EXISTS local_device_control (
                endpoint TEXT NOT NULL, principal_id TEXT NOT NULL, host_id TEXT NOT NULL,
                applied_revision INTEGER NOT NULL DEFAULT 0, desired_revision INTEGER NOT NULL DEFAULT 0,
                pending_key TEXT, pending_auto_listen INTEGER,
                CHECK((pending_key IS NULL AND pending_auto_listen IS NULL) OR (pending_key IS NOT NULL AND pending_auto_listen IS NOT NULL AND pending_auto_listen IN (0,1))),
                PRIMARY KEY(endpoint,principal_id,host_id)
            )", &[])?;
            add_missing_columns(c, "local_device_control", &[PREVIOUS_POLICY_KEY])?;
            add_missing_columns(c, "local_listeners", &[EXPLICIT_HUB_TITLE])?;
            migrate_outbound_activity(c)?;
            c.execute(&format!("PRAGMA user_version={STATE_SCHEMA_VERSION}"), &[])?;
            Ok(())
        };
        if current > STATE_SCHEMA_VERSION {
            return Err(format!("Unsupported state schema version {current}"));
        }
        if current != STATE_SCHEMA_VERSION
            || !db.read(|c| Ok(schema_complete(c)? && has_additions(c)?))?
        {
            db.transaction(|c| {
            let version=c.query("PRAGMA user_version",&[])?.first().and_then(|v|v["user_version"].as_i64()).unwrap_or(0);
            if version > STATE_SCHEMA_VERSION { return Err(format!("Unsupported state schema version {version}")); }
            if schema_complete(c)? { return ensure_additions(c); }
            if version < 4 {
                c.execute("DROP TABLE IF EXISTS local_pairwise_wakes; DROP TABLE IF EXISTS local_signals; DROP TABLE IF EXISTS local_listeners; DROP TABLE IF EXISTS local_sent_idempotency; DROP TABLE IF EXISTS pending_hub_acks; DROP TABLE IF EXISTS pending_hub_detaches; DROP TABLE IF EXISTS wake_retries; DROP TABLE IF EXISTS daemon_owner;", &[])?;
            }
            c.execute(LOCAL_SIGNALS_SCHEMA, &[])?;
            c.execute(PENDING_ACK_SCHEMA, &[])?;
            c.execute("CREATE TABLE IF NOT EXISTS local_listeners (
                hub TEXT NOT NULL DEFAULT 'default', listener_id TEXT NOT NULL, public_id TEXT NOT NULL DEFAULT '', tag TEXT,
                principal_id TEXT NOT NULL, owner_user TEXT NOT NULL, host_id TEXT NOT NULL, host_name TEXT NOT NULL,
                harness TEXT NOT NULL CHECK(length(harness)>0), session_id TEXT NOT NULL, endpoint_pid INTEGER,
                cwd TEXT NOT NULL, repo TEXT, branch TEXT, title TEXT NOT NULL, about TEXT NOT NULL,
                scope TEXT NOT NULL CHECK(scope IN ('self','workspace')),
                status TEXT NOT NULL CHECK(status IN ('ACTIVE','REBINDING','UNLISTENED','FENCED_INACTIVE')),
                binding_generation INTEGER NOT NULL DEFAULT 0, owner_token TEXT NOT NULL DEFAULT '',
                persisted_seq INTEGER NOT NULL DEFAULT 0, consecutive_probe_failures INTEGER NOT NULL DEFAULT 0,
                replay_gap_detected INTEGER NOT NULL DEFAULT 0, replay_gap_range TEXT, dispatcher_token TEXT,
                lease_until_ms INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(hub,listener_id));
                CREATE INDEX IF NOT EXISTS listeners_by_session ON local_listeners(harness,session_id);
                CREATE TABLE IF NOT EXISTS session_custom_titles(harness TEXT NOT NULL,session_id TEXT NOT NULL,title TEXT NOT NULL,PRIMARY KEY(harness,session_id));
                CREATE TABLE IF NOT EXISTS local_sent_idempotency (
                hub TEXT NOT NULL DEFAULT 'default', dedup_id TEXT NOT NULL, request_hash TEXT NOT NULL,
                signal_id TEXT NOT NULL, seq INTEGER NOT NULL DEFAULT 0, to_listener_id TEXT NOT NULL, status TEXT NOT NULL,
                held_reason TEXT, expires_at_iso TEXT NOT NULL, expires_at_ms INTEGER NOT NULL, PRIMARY KEY(hub,dedup_id));
                CREATE TABLE IF NOT EXISTS local_hub_aliases(hub_url TEXT NOT NULL, alias TEXT NOT NULL, route_url TEXT NOT NULL DEFAULT '', target_hub TEXT, source_config TEXT, PRIMARY KEY(hub_url, alias));
                CREATE TABLE IF NOT EXISTS daemon_owner(singleton INTEGER PRIMARY KEY CHECK(singleton=1),pid INTEGER NOT NULL,port INTEGER NOT NULL);
                CREATE TABLE IF NOT EXISTS pending_hub_detaches(hub TEXT NOT NULL,listener_id TEXT NOT NULL,hub_url TEXT,PRIMARY KEY(hub,listener_id));
                CREATE TABLE IF NOT EXISTS wake_retries(hub TEXT NOT NULL,listener_id TEXT NOT NULL,retry_at_ms INTEGER NOT NULL,PRIMARY KEY(hub,listener_id));
                CREATE TABLE IF NOT EXISTS directory_mru(scoped_id TEXT PRIMARY KEY, last_referenced_at_ms INTEGER NOT NULL)",&[])?;
            add_missing_columns(c, "local_hub_aliases", HUB_ALIAS_COLUMNS)?;
            // Legacy aliases can still lack route identity after the column was added.
            c.execute("UPDATE local_hub_aliases SET route_url = hub_url WHERE route_url = '' AND source_config IS NULL", &[])?;
            // Leave migrated reservation keys NULL: their original route is unknown. New local
            // rows store a logical fallback hash or a disjoint direct:<dedup_id> marker.
            if !c.query("PRAGMA table_info(local_sent_idempotency)", &[])?.iter().any(|r| r["name"] == "fallback_key") {
                c.execute("ALTER TABLE local_sent_idempotency ADD COLUMN fallback_key TEXT;
                    ALTER TABLE local_sent_idempotency ADD COLUMN fallback_to TEXT;
                    ALTER TABLE local_sent_idempotency ADD COLUMN fallback_public_id TEXT;
                    CREATE UNIQUE INDEX sent_fallback_key ON local_sent_idempotency(fallback_key) WHERE fallback_key IS NOT NULL", &[])?;
            }
            // Neither signal rows nor pending acknowledgments can inherit the
            // current listener's origin: the profile may have been replaced.
            add_missing_columns(c, "local_listeners", ADDED_LISTENER_COLUMNS)?;
            add_missing_columns(c, "local_signals", ADDED_SIGNAL_COLUMNS)?;
            migrate_signal_keys(c)?;
            c.execute("UPDATE local_signals SET batch_submitted=1 WHERE batch_id IS NOT NULL AND card_trust IS NULL AND (state='DISPATCHING' OR queue_written<>0)", &[])?;
            c.execute("CREATE INDEX IF NOT EXISTS signals_listener ON local_signals(hub,listener_id,state,seq);
                CREATE INDEX IF NOT EXISTS signals_ack_page ON local_signals(hub,listener_id,seq) WHERE acknowledged_at_ms IS NULL;
                CREATE INDEX IF NOT EXISTS signals_batch ON local_signals(hub,batch_id);
                CREATE INDEX IF NOT EXISTS pending_hub_acks_binding ON pending_hub_acks(hub,hub_url,principal_id,acked_at_ms);
                CREATE UNIQUE INDEX IF NOT EXISTS pending_hub_acks_legacy ON pending_hub_acks(hub,node_id,signal_id) WHERE seq IS NULL", &[])?;
            c.execute("CREATE TABLE IF NOT EXISTS local_instance(singleton INTEGER PRIMARY KEY CHECK(singleton=1), id TEXT NOT NULL);
                CREATE INDEX IF NOT EXISTS signals_activity_page ON local_signals(activity_hidden,created_at DESC,signal_id,hub,listener_id,hub_url,principal_id,acknowledged_at_ms)", &[])?;
            c.execute("INSERT OR IGNORE INTO local_instance VALUES(1,?)", &[json!(crate::support::random_uuid_v4())])?;
            // Opening another handle must never steal a live dispatch lease. Frozen
            // rows recover after lease expiry, or the daemon's explicit startup hook.
            ensure_additions(c)
        })?;
        }
        let instance_id = db
            .query("SELECT id FROM local_instance WHERE singleton=1", &[])?
            .first()
            .and_then(|row| row["id"].as_str())
            .map(Arc::from)
            .ok_or("STATE_ERROR: Local database instance ID is missing")?;
        Ok(Self {
            db,
            instance_id,
            activity_scope: Arc::new(Mutex::new(activity::ActivityScope::new())),
            discovery_revisions: Arc::new(Mutex::new(HashMap::new())),
            registration_locks: Arc::new(Mutex::new(HashMap::new())),
        })
    }
    /// Hub authority outlives client replacement, reconnect, and disable/enable.
    pub fn registration_lock(&self, hub: &str) -> Result<Arc<Mutex<()>>, String> {
        let mut locks = self
            .registration_locks
            .lock()
            .map_err(|_| "STATE_ERROR: Registration registry lock poisoned")?;
        Ok(locks.entry(hub.to_owned()).or_default().clone())
    }
    /// Only a confirmed Hub stop has already retired the remote route.
    pub(super) fn retire_managed_attachment(
        &self,
        slot: &super::transport::HubClient,
        row: &Value,
        reason: Retirement,
    ) -> Result<(), String> {
        let stopped = reason != Retirement::AutoDisabled;
        slot.with_current(|| self.db.transaction(|c| {
            let binding = [row["hub"].clone(), row["listener_id"].clone(), row["binding_generation"].clone(), row["owner_token"].clone(), json!(now_ms()), json!(stopped), row["status"].clone()];
            if c.execute("UPDATE local_listeners SET status='UNLISTENED',updated_at=?5,user_stopped=MAX(user_stopped,?6),retirement_reason=CASE WHEN ?6 THEN 'user' ELSE 'auto_disabled' END,dispatcher_token=NULL,lease_until_ms=0 WHERE hub=?1 AND listener_id=?2 AND binding_generation=?3 AND owner_token=?4 AND status!='FENCED_INACTIVE' AND (?6 OR (status='ACTIVE' AND listen_mode='auto')) AND status=?7", &binding)? == 0 {
                if reason == Retirement::LocalStop { return Err("STALE_GENERATION: Local binding changed".into()); }
                return Ok(());
            }
            let key = &binding[..2];
            c.execute("DELETE FROM wake_retries WHERE hub=? AND listener_id=?", key)?;
            c.execute("UPDATE local_signals SET state='STORED_PASSIVE',held_reason='unlistened',dispatcher_token=NULL WHERE hub=? AND listener_id=? AND acknowledged_at_ms IS NULL AND state IN ('RECEIVED','DISPATCHING')", key)?;
            if reason == Retirement::HubStop {
                c.execute("DELETE FROM pending_hub_detaches WHERE hub=? AND listener_id=?", key)?;
            } else {
                c.execute("INSERT INTO pending_hub_detaches(hub,listener_id,hub_url) SELECT hub,listener_id,hub_url FROM local_listeners WHERE hub=? AND listener_id=? AND hub_url<>'' ON CONFLICT(hub,listener_id) DO UPDATE SET hub_url=excluded.hub_url", key)?;
            }
            Ok(())
        }))?;
        self.invalidate_discovery(string(row, "harness"))
    }

    /// Retire only the local incarnation whose remote cleanup just completed.
    pub fn clear_pending_detach_if_current(
        &self,
        hub: &str,
        id: &str,
        generation: u64,
        owner: &str,
    ) -> Result<(), String> {
        self.db.execute(
            "DELETE FROM pending_hub_detaches WHERE hub=?1 AND listener_id=?2 AND EXISTS (SELECT 1 FROM local_listeners WHERE hub=?1 AND listener_id=?2 AND status='UNLISTENED' AND binding_generation=?3 AND COALESCE(owner_token,'')=?4)",
            &[json!(hub),json!(id),json!(generation),json!(owner)],
        )?;
        Ok(())
    }
    /// Share provider invalidation with receiver clones, without sharing worker ownership.
    pub(super) fn discovery_revision(&self, harness: &str) -> Result<Arc<AtomicU64>, String> {
        let mut revisions = self
            .discovery_revisions
            .lock()
            .map_err(|_| "Discovery revision lock poisoned")?;
        Ok(revisions.entry(harness.to_owned()).or_default().clone())
    }
    pub(super) fn invalidate_discovery(&self, harness: &str) -> Result<(), String> {
        let revisions = self
            .discovery_revisions
            .lock()
            .map_err(|_| "Discovery revision lock poisoned")?;
        if let Some(revision) = revisions.get(harness) {
            revision.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }
    pub fn custom_title(&self, harness: &str, session: &str) -> Result<Option<String>, String> {
        self.db.read(|c| Self::custom_title_on(c, harness, session))
    }
    pub(super) fn custom_title_on(
        c: &Connection,
        harness: &str,
        session: &str,
    ) -> Result<Option<String>, String> {
        Ok(c.query(
            "SELECT title FROM session_custom_titles WHERE harness=? AND session_id=?",
            &[json!(harness), json!(session)],
        )?
        .first()
        .and_then(|row| row["title"].as_str())
        .map(str::to_owned))
    }
    pub fn set_custom_title(
        &self,
        harness: &str,
        session: &str,
        title: &str,
    ) -> Result<(), String> {
        crate::core::primitives::validate_title(title)?;
        self.db
            .transaction(|c| Self::write_custom_title(c, harness, session, title))
    }
    pub(super) fn write_custom_title(
        c: &Connection,
        harness: &str,
        session: &str,
        title: &str,
    ) -> Result<(), String> {
        c.execute("INSERT INTO session_custom_titles(harness,session_id,title) VALUES(?,?,?) ON CONFLICT(harness,session_id) DO UPDATE SET title=excluded.title", &[json!(harness),json!(session),json!(title)])?;
        c.execute(
            "UPDATE local_listeners SET title=? WHERE harness=? AND session_id=?",
            &[json!(title), json!(harness), json!(session)],
        )?;
        Ok(())
    }
    pub(super) fn sync_agent_metadata(
        &self,
        slot: &super::transport::HubClient,
        row: &Value,
        metadata: &Value,
    ) -> Result<(), String> {
        self.db.transaction(|db| {
            slot.check_current()?;
            let title = if row["hub_title_explicit"] == 1
                || Self::custom_title_on(db, string(row, "harness"), string(row, "session_id"))?.is_some()
            {
                Value::Null
            } else {
                metadata["title"].clone()
            };
            if ["cwd", "repo", "branch", "about"].iter().all(|key| row[*key] == metadata[*key])
                && (title.is_null() || row["title"] == title)
            {
                return Ok(());
            }
            // Metadata is not a registration or activity transition: leave its timestamps alone.
            db.execute("UPDATE local_listeners SET cwd=?,repo=?,branch=?,about=?,title=CASE WHEN hub_title_explicit=0 THEN COALESCE(?,title) ELSE title END WHERE hub=? AND listener_id=? AND status='ACTIVE' AND binding_generation=? AND owner_token=? AND hub_url=?", &[
                metadata["cwd"].clone(), metadata["repo"].clone(), metadata["branch"].clone(), metadata["about"].clone(), title,
                row["hub"].clone(), row["listener_id"].clone(), row["binding_generation"].clone(), row["owner_token"].clone(), row["hub_url"].clone(),
            ])?;
            Ok(())
        })
    }
    fn decode_listener(mut row: Value) -> Result<Value, String> {
        if let Some(encoded) = row["process_identity"].as_str() {
            row["process_identity"] = serde_json::from_str(encoded)
                .map_err(|e| format!("Invalid persisted process identity: {e}"))?;
        }
        Ok(row)
    }
    pub fn listener(&self, hub: &str, id: &str) -> Result<Option<Value>, String> {
        self.db
            .query(
                "SELECT * FROM local_listeners WHERE hub=? AND listener_id=?",
                &[json!(hub), json!(id)],
            )?
            .into_iter()
            .next()
            .map(Self::decode_listener)
            .transpose()
    }
    pub fn active(&self) -> Result<Vec<Value>, String> {
        self.db
            .query(
                "SELECT * FROM local_listeners WHERE status='ACTIVE' ORDER BY hub, listener_id",
                &[],
            )?
            .into_iter()
            .map(Self::decode_listener)
            .collect()
    }

    /// Most recently referenced addresses first, with stable ordering for ties.
    pub fn directory_mru(&self) -> Result<Vec<Value>, String> {
        self.db.query(
            "SELECT scoped_id, last_referenced_at_ms FROM directory_mru
             ORDER BY last_referenced_at_ms DESC, scoped_id",
            &[],
        )
    }

    /// Record a reference and prune the shared history in the same transaction.
    pub fn record_directory_reference(&self, scoped_id: &str, at_ms: u64) -> Result<(), String> {
        let at_ms = i64::try_from(at_ms).map_err(|_| "Invalid directory reference timestamp")?;
        self.db.transaction(|c| {
            c.execute(
                "INSERT INTO directory_mru(scoped_id, last_referenced_at_ms) VALUES(?,?)
                 ON CONFLICT(scoped_id) DO UPDATE SET last_referenced_at_ms = excluded.last_referenced_at_ms
                 WHERE excluded.last_referenced_at_ms > directory_mru.last_referenced_at_ms",
                &[json!(scoped_id), json!(at_ms)],
            )?;
            c.execute(
                "DELETE FROM directory_mru WHERE scoped_id IN (
                     SELECT scoped_id FROM directory_mru
                     ORDER BY last_referenced_at_ms DESC, scoped_id LIMIT -1 OFFSET ?
                 )",
                &[json!(DIRECTORY_MRU_LIMIT)],
            )?;
            Ok(())
        })
    }

    /// Convert the Hub's remaining lifetime once; all local queues and badge
    /// expiry queries then use this local deadline without client clock skew.
    pub(super) fn signal_deadline(
        created: u64,
        hub_now: u64,
        local_now: u64,
        max_age_ns: u64,
    ) -> u64 {
        // Zero disables Hub expiry. Round up to match the Hub's strict cutoff
        // when its nanosecond max_age is not a whole number of milliseconds.
        let sqlite_max = i64::MAX as u64;
        if max_age_ns == 0 {
            return sqlite_max;
        }
        local_now
            .saturating_add(
                created
                    .saturating_add(max_age_ns.div_ceil(1_000_000))
                    .saturating_sub(hub_now),
            )
            .min(sqlite_max)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Preserve the existing typed persistence transition API."
    )]
    pub fn admit(
        &self,
        hub: &str,
        listener: &Value,
        signal: &Value,
        seq: u64,
        created: &str,
        expires: u64,
        acked: &Value,
    ) -> Result<bool, String> {
        self.db.transaction(|c| {
            let current = current_listener(c, hub, string(listener, "listener_id"))?;
            check_listener(&current, listener)?;
            let previous = c.query("SELECT hub,listener_id,signal_id,seq,hub_url,principal_id FROM local_signals WHERE hub=? AND signal_id=? AND seq=?", &[json!(hub), signal["signal_id"].clone(),json!(seq)])?.pop();
            let duplicate = previous.as_ref().filter(|row| signal_matches_listener(row, &current));
            if duplicate.is_some_and(|row| row["listener_id"] != current["listener_id"]) {
                return Ok(false);
            }
            if duplicate.is_none() && ((current["scope"] != "workspace"
                && !principal_ids_equal(string(&signal["from"], "principal_id"), string(&current, "principal_id")))
                || !fits_inbox(hub, signal, seq, created)?) {
                // Settle invalid and private deliveries without blocking the transport cursor.
                return Ok(false);
            }
            if let Some(retired) = previous.as_ref().filter(|_| duplicate.is_none()) {
                partition_retired_signal(c, retired, &current)?;
            }
            // Human device generations fence attachment ownership, not the shared inbox.
            let stale = current["harness"] != "human"
                && signal["target_generation"] != current["binding_generation"];
            let already_acked = acked.as_i64().is_some_and(|at| at >= 0);
            // Older Hubs accepted arbitrary parent metadata. Only NULL permits legacy
            // ID lookup; zero fails exact lookup without SQLite coercing e.g. "7" to 7.
            let parent_seq = match &signal["parent_seq"] {
                Value::Null => Value::Null,
                seq if signal["in_reply_to"].is_string() && seq.as_i64().is_some_and(|n| n > 0) => seq.clone(),
                _ => json!(0),
            };
            let publication = json!({"hub":hub,"signal_id":signal["signal_id"],"seq":seq,
                "listener_id":current["listener_id"],"hub_url":current["hub_url"],"principal_id":current["principal_id"]});
            let hidden = activity::outbound_echo(c, &publication)?.is_some_and(|row| row["activity_hidden"] == 1);
            let changed = c.execute("INSERT OR IGNORE INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_host_id,from_harness,from_listener_id,from_title,from_about,message,held_reason,in_reply_to,parent_seq,created_at,expires_at_ms,state,acknowledged_at_ms,hub_url,principal_id,remote_ingress,hub_ack_source,activity_hidden) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)", &[
                json!(hub), signal["signal_id"].clone(), listener["listener_id"].clone(), json!(seq), current["binding_generation"].clone(),
                signal["from"]["user"].clone(), signal["from"]["host_name"].clone(), json!(signal["from"]["host_id"].as_str()), signal["from"]["harness"].clone(), signal["from"]["listener_id"].clone(),
                json!(string(&signal["from"], "title")), signal["from"]["about"].clone(), signal["message"].clone(),
                if stale { json!("stale_generation") } else { Value::Null },
                signal["in_reply_to"].clone(), parent_seq, json!(created), json!(expires), json!(if stale || already_acked { "STORED_PASSIVE" } else { "RECEIVED" }),
                if already_acked { acked.clone() } else { Value::Null },
                current["hub_url"].clone(), current["principal_id"].clone(), json!(signal["remote_ingress"].as_bool()), json!(already_acked.then_some("live")), json!(i64::from(hidden))
            ])?;
            if changed > 0 && !stale && !already_acked && current["harness"] != "human" {
                c.execute("UPDATE local_listeners SET last_activity_at_ms=MAX(COALESCE(last_activity_at_ms,0),?) WHERE hub=? AND listener_id=?", &[json!(now_ms()),json!(hub),listener["listener_id"].clone()])?;
            }
            if already_acked {
                if let Some(previous) = duplicate {
                    apply_hub_ack(c, previous, &json!({"seq":seq,"signal_id":signal["signal_id"],"acked_at_ms":acked}))?;
                }
            }
            // Only wakeable duplicates recover scheduling. A redelivery must not
            // shorten a losing channel's 30.5-second passive fallback.
            if current["harness"] != "human" {
                c.execute("INSERT INTO wake_retries(hub,listener_id,retry_at_ms) SELECT ?,?,? WHERE EXISTS(SELECT 1 FROM local_signals WHERE hub=? AND signal_id=? AND seq=? AND state='RECEIVED' AND acknowledged_at_ms IS NULL AND held_reason IS NULL) ON CONFLICT(hub,listener_id) DO UPDATE SET retry_at_ms=MIN(retry_at_ms,excluded.retry_at_ms)", &[json!(hub), listener["listener_id"].clone(), json!(now_ms()+1500), json!(hub), signal["signal_id"].clone(),json!(seq)])?;
            }
            reconcile_wake_retry(c, hub, string(listener, "listener_id"))?;
            Ok(changed > 0)
        })
    }
    /// Only the daemon holding the exclusive global lock may call this at startup.
    /// Ordinary opens leave active leases intact, including independent DB handles.
    pub fn recover_dispatch_leases(&self) -> Result<(), String> {
        self.db.transaction(|c| {
            // The exclusive daemon lock disproves an old dispatcher without a
            // child. Preserve a surviving child's actual expiry for reclamation.
            let now = now_ms();
            for row in c.query("SELECT hub,listener_id,lease_until_ms,wake_child_pid,wake_child_start FROM local_listeners WHERE dispatcher_token IS NOT NULL OR lease_until_ms<>0 OR wake_child_pid IS NOT NULL OR wake_child_start IS NOT NULL", &[])? {
                // Attempt expired orphans even on inactive listeners. A failed
                // OS operation leaves the persisted fence in place; an active
                // listener reports/retries that failure on claim.
                let expired = row["lease_until_ms"].as_u64().unwrap_or(0) <= now;
                if wake_child_released(&row, false)? || (expired && wake_child_released(&row, true).unwrap_or(false)) {
                    c.execute("UPDATE local_listeners SET dispatcher_token=NULL,lease_until_ms=0,wake_child_pid=NULL,wake_child_start=NULL WHERE hub=? AND listener_id=?", &[row["hub"].clone(),row["listener_id"].clone()])?;
                }
            }
            Ok(())
        })
    }
    /// Validate a historical qualifier against the receiving Hub's current
    /// name and physical endpoint. A currently configured qualifier takes precedence.
    pub fn matches_hub_alias(
        &self,
        alias: &str,
        target: &str,
        endpoint: &str,
    ) -> Result<bool, String> {
        Ok(self
            .db
            .query(
                "SELECT route_url FROM local_hub_aliases WHERE alias=? AND target_hub=?",
                &[json!(alias), json!(target)],
            )?
            .iter()
            .any(|row| {
                crate::core::primitives::same_canonical_hub_endpoint(
                    string(row, "route_url"),
                    endpoint,
                )
            }))
    }

    pub(super) fn release_renamed_batches(c: &Connection, hub: &str) -> Result<(), String> {
        // Submitted bytes belong to the plugin's checkpoint. Others are
        // formatted and size-checked under the new name on their next claim.
        c.execute("UPDATE local_signals SET state=CASE WHEN state='DISPATCHING' THEN 'RECEIVED' ELSE state END,batch_id=NULL,batch_card=NULL,card_trust=NULL,batch_expires_at_ms=NULL,dispatcher_token=NULL WHERE hub=? AND batch_id IS NOT NULL AND batch_submitted=0 AND queue_written=0 AND NOT (card_trust IS NULL AND state='DISPATCHING')", &[json!(hub)])?;
        Ok(())
    }

    pub fn claim_wake_batch_for(
        &self,
        hub: &str,
        captured: &Value,
        qualify_ids: bool,
        route_trust: HubTrust,
    ) -> Result<Vec<Value>, String> {
        let id = string(captured, "listener_id");
        self.db.transaction(|c| {
            let listener = current_listener(c, hub, id)?;
            check_listener(&listener, captured)?;
            let now = now_ms();
            let expired = listener["lease_until_ms"].as_u64().unwrap_or(0) <= now;
            if (!expired && !listener["dispatcher_token"].is_null()) || !wake_child_released(&listener, expired)? {
                reconcile_wake_retry(c, hub, id)?;
                return Ok(Vec::new());
            }
            if !listener["dispatcher_token"].is_null() || !listener["wake_child_pid"].is_null() || listener["lease_until_ms"] != 0 {
                c.execute("UPDATE local_listeners SET dispatcher_token=NULL,lease_until_ms=0,wake_child_pid=NULL,wake_child_start=NULL WHERE hub=? AND listener_id=?", &[json!(hub),json!(id)])?;
            }
            let trust = |row: &Value| effective_trust(string(&listener, "hub_url"), row["remote_ingress"].as_i64(), route_trust);
            // A rollback writer can insert legacy rows even after schema migration.
            c.execute("UPDATE local_signals SET batch_submitted=1 WHERE hub=? AND listener_id=? AND batch_id IS NOT NULL AND batch_submitted=0 AND card_trust IS NULL AND (state='DISPATCHING' OR queue_written<>0)", &[json!(hub),json!(id)])?;
            isolate_foreign_work(c, &listener)?;
            // Batch expiry is the minimum member expiry. Never partially deliver
            // a recovered batch merely because another member lives longer.
            c.execute("UPDATE local_signals SET state='EXPIRED_UNSENT',dispatcher_token=NULL WHERE hub=? AND listener_id=? AND state IN ('RECEIVED','DISPATCHING','STORED_PASSIVE') AND batch_id IS NOT NULL AND batch_expires_at_ms<=?", &[json!(hub), json!(id), json!(now)])?;
            c.execute("UPDATE local_signals SET state='EXPIRED_UNSENT',dispatcher_token=NULL WHERE hub=? AND listener_id=? AND state='RECEIVED' AND batch_id IS NULL AND expires_at_ms<=?", &[json!(hub), json!(id), json!(now)])?;
            c.execute("UPDATE local_signals SET state='STORED_PASSIVE',held_reason='stale_generation',dispatcher_token=NULL WHERE hub=? AND listener_id=? AND binding_generation<>? AND state IN ('RECEIVED','DISPATCHING')", &[json!(hub), json!(id), listener["binding_generation"].clone()])?;
            // Unsubmitted work can be rebatched after an ack. Submitted survivors
            // claim only unread IDs but retain the plugin's original ID and bytes.
            c.execute("UPDATE local_signals SET state='STORED_PASSIVE',dispatcher_token=NULL WHERE hub=? AND listener_id=? AND state='DISPATCHING' AND acknowledged_at_ms IS NOT NULL", &[json!(hub), json!(id)])?;
            c.execute("UPDATE local_signals SET state='RECEIVED',batch_id=NULL,batch_card=NULL,card_trust=NULL,batch_expires_at_ms=NULL,dispatcher_token=NULL WHERE hub=? AND listener_id=? AND batch_submitted=0 AND queue_written=0 AND state IN ('RECEIVED','DISPATCHING') AND acknowledged_at_ms IS NULL AND batch_id IN (SELECT batch_id FROM local_signals WHERE hub=? AND listener_id=? AND acknowledged_at_ms IS NOT NULL)", &[json!(hub), json!(id), json!(hub), json!(id)])?;
            let old = c.query("SELECT * FROM local_signals WHERE hub=? AND listener_id=? AND binding_generation=? AND state IN ('DISPATCHING','RECEIVED') AND batch_id IS NOT NULL AND acknowledged_at_ms IS NULL AND held_reason IS NULL AND wake_not_before_ms<=? ORDER BY seq LIMIT 1", &[json!(hub), json!(id), listener["binding_generation"].clone(), json!(now)])?.into_iter().next();
            let recovered = if let Some(old) = old {
                let rows = c.query("SELECT * FROM local_signals WHERE hub=? AND listener_id=? AND batch_id=? AND state IN ('DISPATCHING','RECEIVED') AND held_reason IS NULL AND acknowledged_at_ms IS NULL AND wake_not_before_ms<=? ORDER BY seq", &[json!(hub), json!(id), old["batch_id"].clone(), json!(now)])?;
                if rows.iter().all(|r| r["batch_submitted"] == 0 && r["queue_written"] == 0)
                    && (rows.iter().any(|r| r["card_trust"] != old["card_trust"] || old["card_trust"] != trust(r).as_str())
                        // Old writers may have frozen different bytes at the same trust level.
                        || old["batch_card"].as_str() != Some(render_wake_card(&listener, &rows, hub, qualify_ids, trust(&old)).as_str())) {
                    c.execute("UPDATE local_signals SET state='RECEIVED',batch_id=NULL,batch_card=NULL,card_trust=NULL,batch_expires_at_ms=NULL,dispatcher_token=NULL WHERE hub=? AND listener_id=? AND batch_id=? AND state IN ('DISPATCHING','RECEIVED')", &[json!(hub), json!(id), old["batch_id"].clone()])?;
                    None
                } else if let Some(card) = old["batch_card"].as_str() {
                    let expires = old["batch_expires_at_ms"].as_u64().unwrap_or_else(|| earliest_expiry(&rows));
                    Some((rows, old["batch_id"].clone(), expires, card.to_owned(), old["card_trust"].clone()))
                } else {
                    // A submitted legacy checkpoint with missing bytes cannot safely be retried.
                    c.execute("UPDATE local_signals SET state='STORED_PASSIVE',held_reason='missing_checkpoint',dispatcher_token=NULL WHERE hub=? AND listener_id=? AND batch_id=? AND state IN ('DISPATCHING','RECEIVED')", &[json!(hub),json!(id),old["batch_id"].clone()])?;
                    None
                }
            } else { None };
            let (rows, batch, expires, card, card_trust) = if let Some(batch) = recovered { batch } else {
                let mut rows: Vec<Value> = Vec::new();
                let mut oversized = Vec::new();
                let mut card = String::new();
                c.query_while("SELECT * FROM local_signals WHERE hub=? AND listener_id=? AND binding_generation=? AND state='RECEIVED' AND batch_id IS NULL AND acknowledged_at_ms IS NULL AND held_reason IS NULL AND expires_at_ms>?4 AND wake_not_before_ms<=?4 ORDER BY seq LIMIT 50", &[json!(hub), json!(id), listener["binding_generation"].clone(), json!(now)], |row| {
                    // A plugin request has one insertion checkpoint for the whole batch.
                    if rows.first().is_some_and(|r| r["queue_written"] != row["queue_written"] || r["queue_confirmed"] != row["queue_confirmed"] || trust(r) != trust(&row)) { return Ok(true); }
                    let card_trust = trust(&row);
                    rows.push(row);
                    let candidate = render_wake_card(&listener, &rows, hub, qualify_ids, card_trust);
                    if fits_wake_card(&candidate)? {
                        card = candidate;
                        return Ok(true);
                    }
                    if rows.len() == 1 { oversized.push((rows[0]["signal_id"].clone(), rows[0]["seq"].clone())); }
                    rows.pop();
                    Ok(rows.is_empty())
                })?;
                for (signal_id, seq) in oversized {
                    c.execute("UPDATE local_signals SET state='STORED_PASSIVE',held_reason='card_oversize' WHERE hub=? AND signal_id=? AND seq=?", &[json!(hub),signal_id,seq])?;
                }
                let Some(first) = rows.first() else {
                    reconcile_wake_retry(c, hub, id)?;
                    return Ok(Vec::new());
                };
                // A middle-member acknowledgment can leave first/last seq intact.
                // Include all members and the card so that re-batching cannot reuse
                // an identity for a different immutable payload.
                // A singleton's seq is already in the batch ID. Preserve its
                // predecessor fingerprint; only multi-row interior needs extra identity.
                let members = if rows.len() == 1 { json!([first["signal_id"]]) } else {
                    json!(rows.iter().map(|r| (&r["signal_id"], &r["seq"])).collect::<Vec<_>>())
                };
                let fingerprint = hash(&json!([listener["hub_url"], listener["principal_id"], members, card]).to_string());
                let batch = json!(format!("batch_{hub}_{id}_{}_{}_{}_{}", first["seq"], rows[rows.len()-1]["seq"], listener["binding_generation"], &fingerprint[..16]));
                let expires = earliest_expiry(&rows);
                let card_trust = json!(trust(first).as_str());
                (rows, batch, expires, card, card_trust)
            };
            let token = json!(crate::support::try_random_uuid_v4()?);
            c.execute("UPDATE local_listeners SET dispatcher_token=?,lease_until_ms=?,wake_child_pid=NULL,wake_child_start=NULL WHERE hub=? AND listener_id=?", &[token.clone(), json!(now+WAKE_LEASE_MS), json!(hub), json!(id)])?;
            for row in &rows {
                c.execute("UPDATE local_signals SET state='DISPATCHING',batch_id=?,batch_card=?,card_trust=?,batch_expires_at_ms=?,dispatcher_token=? WHERE hub=? AND signal_id=? AND seq=?", &[batch.clone(), json!(card), card_trust.clone(), json!(expires), token.clone(), json!(hub), row["signal_id"].clone(), row["seq"].clone()])?;
            }
            c.query("SELECT * FROM local_signals WHERE hub=? AND listener_id=? AND batch_id=? AND dispatcher_token=? ORDER BY seq", &[json!(hub), json!(id), batch, token])
        })
    }
    pub fn check_dispatch(
        &self,
        listener: &Value,
        batch: &Value,
        renew: bool,
    ) -> Result<(), String> {
        self.check_dispatch_state(listener, batch, renew, DispatchCheck::Unread)
    }
    /// The caller holds the same slot commit gate used to publish trust changes.
    pub(super) fn submit_wake_batch(
        &self,
        listener: &Value,
        batch: &Value,
        route_trust: HubTrust,
        pid: u32,
    ) -> Result<String, String> {
        let start = crate::support::process_start(pid)
            .ok_or("DISPATCH_STOPPED: Cannot identify wake child")?;
        self.check_dispatch_state(
            listener,
            batch,
            false,
            DispatchCheck::Submit(route_trust, pid, &start),
        )?;
        Ok(start)
    }

    /// Run after the owned subprocess runner returns (and has reaped its
    /// child), including after a listener or slot revocation cleared the token.
    pub(super) fn clear_reaped_wake_child(
        &self,
        listener: &Value,
        pid: u32,
        start: &str,
    ) -> Result<(), String> {
        let key = [
            json!(pid),
            json!(start),
            listener["hub"].clone(),
            listener["listener_id"].clone(),
        ];
        if self.db.execute("UPDATE local_listeners SET wake_child_pid=NULL,wake_child_start=NULL WHERE wake_child_pid=? AND wake_child_start=? AND hub=? AND listener_id=?", &key)? == 0 {
            // A Hub rename can move the row, but cannot transfer child ownership.
            self.db.execute("UPDATE local_listeners SET wake_child_pid=NULL,wake_child_start=NULL WHERE wake_child_pid=? AND wake_child_start=?", &key[..2])?;
        }
        Ok(())
    }

    /// Resource cleanup is not a delivery commit. A retired Hub slot can
    /// release its exact lease but may not mutate any signal or successor.
    pub(super) fn release_wake_lease(&self, batch: &Value) -> Result<(), String> {
        // The lease UUID identifies the acquired resource even after a Hub
        // rename. A successor dispatch always acquires a new UUID.
        self.db.execute("UPDATE local_listeners SET dispatcher_token=NULL,lease_until_ms=0,wake_child_pid=NULL,wake_child_start=NULL WHERE dispatcher_token=?", &[batch["dispatcher_token"].clone()])?;
        Ok(())
    }

    /// A business ack may race a single already-submitted effect's completion.
    /// Preserve that completion; ownership loss, expiry and remote renewal loss
    /// still cancel the child. A separate effect needs a fresh unread preflight.
    pub fn check_dispatch_in_flight(
        &self,
        listener: &Value,
        batch: &Value,
        renew: bool,
    ) -> Result<(), String> {
        self.check_dispatch_state(listener, batch, renew, DispatchCheck::InFlight)
    }
    fn check_dispatch_state(
        &self,
        listener: &Value,
        batch: &Value,
        renew: bool,
        check: DispatchCheck<'_>,
    ) -> Result<(), String> {
        self.db.transaction(|c| {
            let hub = string(listener, "hub");
            let current = current_listener(c, hub, string(listener, "listener_id"))?;
            check_listener(&current, listener)?;
            if current["dispatcher_token"] != batch["dispatcher_token"]
                || current["lease_until_ms"].as_u64().unwrap_or(0) <= now_ms()
                || batch["batch_expires_at_ms"].as_u64().unwrap_or(0) <= now_ms()
                || c.query("SELECT 1 FROM local_signals WHERE hub=? AND batch_id=? AND dispatcher_token=? AND state='DISPATCHING' LIMIT 1", &[json!(hub), batch["batch_id"].clone(), batch["dispatcher_token"].clone()])?.is_empty() {
                return Err("DISPATCH_STOPPED: Batch expired, acknowledged or ownership lost".into());
            }
            let claimed = [json!(hub), batch["batch_id"].clone(), batch["dispatcher_token"].clone()];
            if !matches!(check, DispatchCheck::InFlight) && !c.query("SELECT 1 FROM local_signals WHERE hub=? AND batch_id=? AND dispatcher_token=? AND acknowledged_at_ms IS NOT NULL LIMIT 1", &claimed)?.is_empty() {
                c.execute("UPDATE local_signals SET state=CASE WHEN acknowledged_at_ms IS NULL THEN 'RECEIVED' ELSE 'STORED_PASSIVE' END,dispatcher_token=NULL WHERE hub=? AND batch_id=? AND dispatcher_token=? AND state='DISPATCHING'", &[json!(hub),batch["batch_id"].clone(),batch["dispatcher_token"].clone()])?;
                c.execute("UPDATE local_listeners SET dispatcher_token=NULL,lease_until_ms=0 WHERE hub=? AND listener_id=?", &[json!(hub),listener["listener_id"].clone()])?;
                reconcile_wake_retry(c, hub, string(listener,"listener_id"))?;
                return Ok(false);
            }
            if let DispatchCheck::Submit(policy, pid, started) = check {
                let rows = c.query("SELECT remote_ingress,card_trust FROM local_signals WHERE hub=? AND batch_id=? AND dispatcher_token=? AND batch_submitted=0 AND queue_written=0", &claimed)?;
                if rows.iter().any(|r| r["card_trust"] != batch["card_trust"] || batch["card_trust"] != effective_trust(string(&current, "hub_url"), r["remote_ingress"].as_i64(), policy).as_str()) {
                    return Err("DISPATCH_STOPPED: Trust changed before submission".into());
                }
                c.execute("UPDATE local_listeners SET wake_child_pid=?,wake_child_start=? WHERE hub=? AND listener_id=?", &[json!(pid),json!(started),json!(hub),listener["listener_id"].clone()])?;
                c.execute("UPDATE local_signals SET batch_submitted=1 WHERE hub=? AND batch_id=? AND dispatcher_token=?", &claimed)?;
            }
            if renew {
                let now = now_ms();
                if current["lease_until_ms"].as_u64().unwrap_or(0) <= now || batch["batch_expires_at_ms"].as_u64().unwrap_or(0) <= now {
                    return Err("DISPATCH_STOPPED: Wake lease expired during renewal".into());
                }
                c.execute("UPDATE local_listeners SET lease_until_ms=? WHERE hub=? AND listener_id=? AND dispatcher_token=?", &[json!(now+WAKE_LEASE_MS), json!(hub), listener["listener_id"].clone(), batch["dispatcher_token"].clone()])?;
            }
            Ok(true)
        })?.then_some(()).ok_or_else(|| "DISPATCH_STOPPED: Batch acknowledged before dispatch".into())
    }
    /// Commit only the owning dispatch's result. A stale child cannot mutate its
    /// successor's rows or clear its lease. Acks always survive completion.
    #[expect(
        clippy::too_many_arguments,
        reason = "Preserve the existing typed persistence transition API."
    )]
    pub fn finish_wake_batch(
        &self,
        listener: &Value,
        batch: &Value,
        state: &str,
        reason: Option<&str>,
        queue_written: bool,
        queue_confirmed: bool,
        delivered: bool,
        re_batch: bool,
    ) -> Result<bool, String> {
        self.settle_wake_batch(
            listener,
            batch,
            state,
            reason,
            queue_written,
            queue_confirmed,
            delivered,
            if re_batch {
                WakeSettlement::RebatchUnread
            } else {
                WakeSettlement::Preserve
            },
        )
    }

    pub(super) fn defer_lost_wake_claim(
        &self,
        listener: &Value,
        batch: &Value,
    ) -> Result<bool, String> {
        self.settle_wake_batch(
            listener,
            batch,
            "STORED_PASSIVE",
            None,
            false,
            false,
            false,
            WakeSettlement::LostClaim,
        )
    }

    pub(super) fn reject_wake_submission(
        &self,
        listener: &Value,
        batch: &Value,
    ) -> Result<bool, String> {
        self.settle_wake_batch(
            listener,
            batch,
            "STORED_PASSIVE",
            Some("driver_unavailable"),
            false,
            false,
            false,
            WakeSettlement::RejectedBeforeEffect,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Settle independent delivery facts atomically."
    )]
    fn settle_wake_batch(
        &self,
        listener: &Value,
        batch: &Value,
        state: &str,
        reason: Option<&str>,
        queue_written: bool,
        queue_confirmed: bool,
        delivered: bool,
        settlement: WakeSettlement,
    ) -> Result<bool, String> {
        self.db.transaction(|c| {
            let hub = string(listener, "hub");
            let current = current_listener(c, hub, string(listener, "listener_id"))?;
            if current["dispatcher_token"].is_null() || current["binding_generation"] != listener["binding_generation"] || current["owner_token"] != listener["owner_token"] || current["dispatcher_token"] != batch["dispatcher_token"] {
                return Ok(false);
            }
            let accepted = current["status"] == "ACTIVE";
            let reason = if !accepted { Some(if current["status"] == "UNLISTENED" { "unlistened_before_dispatch" } else { "fenced_before_dispatch" }) } else { reason };
            let state = if accepted { state } else { "STORED_PASSIVE" };
            let delivered = delivered && state == "DISPATCHED";
            if matches!(settlement, WakeSettlement::RejectedBeforeEffect) {
                c.execute("UPDATE local_signals SET batch_submitted=0 WHERE hub=? AND batch_id=? AND dispatcher_token=? AND state='DISPATCHING' AND queue_written=0", &[json!(hub), batch["batch_id"].clone(), batch["dispatcher_token"].clone()])?;
            }
            let now = now_ms();
            let not_before = if matches!(settlement, WakeSettlement::LostClaim) { now + WAKE_LEASE_MS + 500 } else { 0 };
            c.execute("UPDATE local_signals SET state=CASE WHEN batch_expires_at_ms<=?1 AND ?2<>'DISPATCHED' THEN 'EXPIRED_UNSENT' WHEN acknowledged_at_ms IS NOT NULL AND ?2<>'DISPATCHED' THEN 'STORED_PASSIVE' ELSE ?2 END,held_reason=?,queue_written=MAX(queue_written,?),queue_confirmed=MAX(queue_confirmed,?),acknowledged_at_ms=CASE WHEN ? THEN COALESCE(acknowledged_at_ms,?1) ELSE acknowledged_at_ms END,wake_not_before_ms=?,dispatcher_token=NULL WHERE hub=? AND batch_id=? AND dispatcher_token=? AND state='DISPATCHING'", &[json!(now), json!(state), json!(reason), json!(queue_written), json!(queue_confirmed), json!(delivered), json!(not_before), json!(hub), batch["batch_id"].clone(), batch["dispatcher_token"].clone()])?;
            if state == "DISPATCHED" {
                // COALESCE makes post-delivery grace a one-time credit per signal.
                c.execute("UPDATE local_signals SET delivered_at_ms=COALESCE(delivered_at_ms,?) WHERE hub=? AND batch_id=? AND state='DISPATCHED'", &[json!(now_ms()),json!(hub),batch["batch_id"].clone()])?;
            }
            if delivered {
                c.execute("INSERT OR IGNORE INTO pending_hub_acks(hub,node_id,signal_id,seq,channel_id,acked_at_ms,hub_url,principal_id) SELECT s.hub,s.listener_id,s.signal_id,s.seq,?,s.acknowledged_at_ms,s.hub_url,s.principal_id FROM local_signals s WHERE s.hub=? AND s.batch_id=? AND s.acknowledged_at_ms IS NOT NULL", &[json!(format!("{}:{}", string(listener, "host_id"), string(listener, "harness"))), json!(hub), batch["batch_id"].clone()])?;
            }
            if matches!(settlement, WakeSettlement::RebatchUnread) {
                c.execute("UPDATE local_signals SET batch_id=NULL,batch_card=NULL,card_trust=NULL,batch_expires_at_ms=NULL WHERE batch_submitted=0 AND queue_written=0 AND hub=? AND batch_id=? AND state='RECEIVED' AND acknowledged_at_ms IS NULL", &[json!(hub), batch["batch_id"].clone()])?;
            }
            c.execute("UPDATE local_listeners SET dispatcher_token=NULL,lease_until_ms=0,wake_child_pid=NULL,wake_child_start=NULL WHERE hub=? AND listener_id=? AND dispatcher_token=?", &[json!(hub), listener["listener_id"].clone(), batch["dispatcher_token"].clone()])?;
            reconcile_wake_retry(c, hub, string(listener, "listener_id"))?;
            Ok(accepted)
        })
    }
    pub fn fence_listener_for(&self, listener: &Value, reason: &str) -> Result<bool, String> {
        self.deactivate_listener_for(listener, "FENCED_INACTIVE", reason)
    }
    pub fn pause_listener_for(&self, listener: &Value) -> Result<bool, String> {
        if listener["status"] != "ACTIVE" {
            return Ok(false);
        }
        self.deactivate_listener_for(listener, "UNLISTENED", "unlistened")
    }
    fn deactivate_listener_for(
        &self,
        listener: &Value,
        status: &str,
        reason: &str,
    ) -> Result<bool, String> {
        let changed = self.db.transaction(|c| {
            let hub=string(listener,"hub");
            let current=current_listener(c,hub,string(listener,"listener_id"))?;
            // A retained pause can be fenced for a changed profile, but a stale
            // active receiver must never overwrite a more recent pause or resume.
            if current["status"] != listener["status"] || current["status"] == "FENCED_INACTIVE" || current["binding_generation"] != listener["binding_generation"] || current["owner_token"] != listener["owner_token"] { return Ok(false); }
            c.execute("UPDATE local_listeners SET status=?,updated_at=?,dispatcher_token=NULL,lease_until_ms=0 WHERE hub=? AND listener_id=? AND binding_generation=? AND COALESCE(owner_token,'')=? AND status=?", &[json!(status),json!(now_ms()),json!(hub),listener["listener_id"].clone(),listener["binding_generation"].clone(),listener["owner_token"].clone(),listener["status"].clone()])?;
            c.execute("UPDATE local_signals SET state='STORED_PASSIVE',held_reason=?,dispatcher_token=NULL WHERE hub=? AND listener_id=? AND binding_generation<=? AND state IN ('RECEIVED','DISPATCHING')", &[json!(reason),json!(hub),listener["listener_id"].clone(),listener["binding_generation"].clone()])?;
            c.execute("DELETE FROM wake_retries WHERE hub=? AND listener_id=?", &[json!(hub), listener["listener_id"].clone()])?;
            Ok(true)
        })?;
        if changed {
            self.invalidate_discovery(string(listener, "harness"))?;
        }
        Ok(changed)
    }
    pub fn restore_passive(&self, hub: &str, listener: &Value) -> Result<(), String> {
        self.db.transaction(|c| {
        let current = current_listener(c,hub,string(listener,"listener_id"))?;
        check_listener(&current,listener)?;
        isolate_foreign_work(c,&current)?;
        c.execute("UPDATE local_signals SET state='RECEIVED',held_reason=NULL WHERE hub=? AND listener_id=? AND binding_generation=? AND state='STORED_PASSIVE' AND acknowledged_at_ms IS NULL AND wake_not_before_ms<=?4 AND (COALESCE(held_reason,'')='' OR (held_reason='driver_unavailable' AND NOT EXISTS(SELECT 1 FROM wake_retries w WHERE w.hub=local_signals.hub AND w.listener_id=local_signals.listener_id AND w.retry_at_ms>?4))) AND EXISTS(SELECT 1 FROM local_listeners WHERE hub=? AND listener_id=? AND status='ACTIVE' AND binding_generation=? AND owner_token=?)", &[json!(hub), listener["listener_id"].clone(), listener["binding_generation"].clone(), json!(now_ms()), json!(hub), listener["listener_id"].clone(), listener["binding_generation"].clone(), listener["owner_token"].clone()])?;
        Ok(())
        })
    }
    pub fn schedule_wake_retry_for(&self, listener: &Value, delay: u64) -> Result<(), String> {
        self.db.transaction(|c| {
            c.execute("INSERT INTO wake_retries(hub,listener_id,retry_at_ms) SELECT hub,listener_id,? FROM local_listeners WHERE hub=? AND listener_id=? AND status='ACTIVE' AND harness<>'human' AND binding_generation=? AND owner_token=? ON CONFLICT(hub,listener_id) DO UPDATE SET retry_at_ms=excluded.retry_at_ms", &[json!(now_ms()+delay), listener["hub"].clone(), listener["listener_id"].clone(), listener["binding_generation"].clone(), listener["owner_token"].clone()])?;
            reconcile_wake_retry(c, string(listener, "hub"), string(listener, "listener_id"))?;
            Ok(())
        })
    }
    // A rejected Hub claim reports business acknowledgments, not new local
    // acknowledgments to send back. Bind the response to the request's listener.
    pub(super) fn reconcile_claim_acks(
        &self,
        listener: &Value,
        claim: &Value,
        result: &Value,
    ) -> Result<(), String> {
        let acked = result["acknowledgments"].as_array();
        let missing = result["missing"].as_array();
        if acked.is_none_or(Vec::is_empty) && missing.is_none_or(Vec::is_empty) {
            return Ok(());
        }
        let hub = string(listener, "hub");
        let node = string(listener, "listener_id");
        self.db.transaction(|c| {
            let current = current_listener(c, hub, node)?;
            check_listener(&current, listener)?;
            for (entries, expired) in [(acked, false), (missing, true)] {
                for receipt in entries.into_iter().flatten() {
                    if !claim["signals"].as_array().into_iter().flatten().any(|item|
                        item["seq"] == receipt["seq"] && item["signal_id"] == receipt["signal_id"]) { continue; }
                    let key = [json!(hub),json!(node),receipt["signal_id"].clone(),receipt["seq"].clone()];
                    for signal in c.query("SELECT hub,listener_id,signal_id,seq,hub_url,principal_id FROM local_signals WHERE hub=? AND listener_id=? AND signal_id=? AND seq=?", &key)? {
                        if !signal_matches_listener(&signal, listener) { continue; }
                        if expired {
                            c.execute("UPDATE local_signals SET state='EXPIRED_UNSENT',dispatcher_token=NULL WHERE hub=? AND listener_id=? AND signal_id=? AND seq=? AND acknowledged_at_ms IS NULL AND state='DISPATCHING'", &key)?;
                        } else {
                            apply_hub_ack(c, &signal, receipt)?;
                        }
                    }
                }
            }
            reconcile_wake_retry(c, hub, node)?;
            Ok(())
        })
    }
    pub fn acknowledge(
        &self,
        hub: &str,
        node: &str,
        ids: &[Value],
        channel: &str,
    ) -> Result<(), String> {
        self.db.transaction(|c| {
            let listener = current_listener(c, hub, node)?;
            for id in ids {
                let rows = c.query("SELECT hub,listener_id,signal_id,seq,hub_url,principal_id FROM local_signals WHERE hub=? AND listener_id=? AND signal_id=? AND retired_signal_id IS NULL", &[json!(hub),json!(node),id.clone()])?;
                let mut current = rows.iter().filter(|signal| signal_matches_listener(signal, &listener));
                if let Some(signal) = current.next() {
                    if current.next().is_some() {
                        return Err(super::identity::AMBIGUOUS_ACK_PUBLICATION.into());
                    }
                    acknowledge_current(c, signal, channel)?;
                }
            }
            reconcile_wake_retry(c, hub, node)?;
            Ok(())
        })
    }
    pub fn unread_count(&self, hub: &str, node: &str, live_only: bool) -> Result<u64, String> {
        let Some(listener) = self.listener(hub, node)? else {
            return Ok(0);
        };
        let mut count = 0;
        self.db.read(|db| db.query_each(
            "SELECT hub_url,principal_id FROM local_signals WHERE hub=? AND listener_id=? AND acknowledged_at_ms IS NULL AND (?=0 OR (expires_at_ms>? AND state!='EXPIRED_UNSENT'))",
            &[json!(hub),json!(node),json!(live_only),json!(now_ms())],
            |row| { if signal_matches_listener(&row, &listener) { count += 1; } },
        ))?;
        Ok(count)
    }

    /// Count all visible current history and human unread without loading message payloads.
    pub fn activity_counts(&self) -> Result<(u64, u64), String> {
        self.scoped_activity_counts("")
    }
    // The Activity affordance follows the selected Hub; the menu badge is global.
    pub(super) fn scoped_activity_counts(&self, hub: &str) -> Result<(u64, u64), String> {
        self.db.read(|db| {
            let scope = self.activity_scope()?;
            let rows = db.query(
                &format!("SELECT s.hub,{ACTIVITY_ORIGIN},0 AS outbound,
                    sum(?1='' OR s.hub=?1) AS total,sum(l.harness='human' AND s.acknowledged_at_ms IS NULL) AS unread
                 FROM local_signals s JOIN local_listeners l ON l.hub=s.hub AND l.listener_id=s.listener_id
                 WHERE s.activity_hidden=0
                 GROUP BY s.hub,s.hub_url,s.principal_id,l.hub_url,l.principal_id,l.status"), &[json!(hub)])?;
            let (received, unread) = rows.iter().filter(|row| scope.admits(row)).fold((0, 0), |(total, unread), row| {
                (total + row["total"].as_u64().unwrap_or(0), unread + row["unread"].as_u64().unwrap_or(0))
            });
            Ok((received + scope.count_outbound_without_echo(db, hub)?, unread))
        })
    }
}

/// Transfer unread confirmed insertion checkpoints during an authorized
/// endpoint handoff. Call in the transaction that installs `next`, with
/// `previous` captured before replacement, after fencing the old dispatcher.
/// Keep the immutable batch and queue facts so the next wake never reinserts it.
pub fn handoff_confirmed_dispatch(
    c: &Connection,
    previous: &Value,
    next: &Value,
) -> Result<usize, String> {
    let hub = string(next, "hub");
    let id = string(next, "listener_id");
    let current = current_listener(c, hub, id)?;
    check_listener(&current, next)?;
    if previous["hub"] != next["hub"]
        || previous["listener_id"] != next["listener_id"]
        || previous["status"] != "ACTIVE"
        || previous["binding_generation"].as_u64().is_none_or(|old| {
            next["binding_generation"]
                .as_u64()
                .is_none_or(|new| new < old)
        })
        || !signal_matches_listener(previous, &current)
    {
        return Err("STALE_GENERATION: Handoff listener authority changed".into());
    }
    let now = json!(now_ms());
    let rows = c.query("SELECT signal_id,seq,hub_url,principal_id FROM local_signals WHERE hub=? AND listener_id=? AND binding_generation<=? AND state='DISPATCHING' AND queue_confirmed=1 AND acknowledged_at_ms IS NULL AND expires_at_ms>?4 AND batch_expires_at_ms>?4 AND batch_id IS NOT NULL AND batch_card IS NOT NULL", &[json!(hub), json!(id), previous["binding_generation"].clone(), now])?;
    let mut changed = 0;
    for row in rows
        .iter()
        .filter(|row| signal_matches_listener(row, previous))
    {
        changed += c.execute("UPDATE local_signals SET binding_generation=?,state='RECEIVED',held_reason=NULL,dispatcher_token=NULL WHERE hub=? AND signal_id=? AND seq=?", &[next["binding_generation"].clone(), json!(hub), row["signal_id"].clone(), row["seq"].clone()])?;
    }
    Ok(changed)
}

/// Settle plugin queue batches locally when the daemon cannot confirm ACKs.
/// Each batch is checked and committed against one listener-authority snapshot.
pub fn acknowledge_queued_batches<'a>(
    state_dir: &Path,
    harness: &str,
    batches: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<(), String> {
    let local = LocalState::open(state_dir)?;
    for (session, batch) in batches {
        local.db.transaction(|c| {
            let rows = c.query(
                "SELECT s.hub,s.listener_id,s.signal_id,s.seq,s.hub_url,s.principal_id FROM local_signals s JOIN local_listeners l ON l.hub=s.hub AND l.listener_id=s.listener_id WHERE s.batch_id=? AND l.harness=?",
                &[json!(batch), json!(harness)],
            )?;
            if rows.is_empty() {
                return Err("ACK continuation has no matching local batch".into());
            }
            for row in rows {
                let hub = string(&row, "hub");
                let node = string(&row, "listener_id");
                let listener = current_listener(c, hub, node)?;
                if listener["session_id"] != session {
                    return Err("ACK session mismatch".into());
                }
                if !signal_matches_listener(&row, &listener) {
                    return Err("ACK signal authority changed".into());
                }
                let channel = format!("{}:{harness}", string(&listener, "host_id"));
                acknowledge_current(c, &row, &channel)?;
                reconcile_wake_retry(c, hub, node)?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

/// A retry belongs to current, unexpired, wakeable unread work, never merely
/// to a previous attempt. Use inside the same transaction as terminal updates.
pub(super) fn reconcile_wake_retry(c: &Connection, hub: &str, id: &str) -> Result<bool, String> {
    let listener = c
        .query(
            "SELECT * FROM local_listeners WHERE hub=? AND listener_id=?",
            &[json!(hub), json!(id)],
        )?
        .into_iter()
        .next();
    let mut earliest = None;
    if let Some(listener) =
        listener.filter(|row| row["status"] == "ACTIVE" && row["harness"] != "human")
    {
        let now = now_ms();
        c.query_while("SELECT hub_url,principal_id,wake_not_before_ms FROM local_signals WHERE hub=? AND listener_id=? AND binding_generation=? AND acknowledged_at_ms IS NULL AND state IN ('RECEIVED','DISPATCHING','STORED_PASSIVE') AND COALESCE(held_reason,'') IN ('','driver_unavailable') AND expires_at_ms>?4 AND (batch_expires_at_ms IS NULL OR batch_expires_at_ms>?4)",
            &[json!(hub), json!(id), listener["binding_generation"].clone(), json!(now)], |signal| {
                if signal_matches_listener(&signal, &listener) {
                    let at = signal["wake_not_before_ms"].as_u64().unwrap_or(0);
                    earliest = Some(earliest.map_or(at, |previous: u64| previous.min(at)));
                    return Ok(at > now);
                }
                Ok(true)
            })?;
        // This row is only a listener scheduling hint. When all work is
        // deferred, project the first eligible batch instead of spinning.
        if let Some(at) = earliest.filter(|&at| at > now) {
            c.execute("INSERT INTO wake_retries(hub,listener_id,retry_at_ms) VALUES(?,?,?) ON CONFLICT(hub,listener_id) DO UPDATE SET retry_at_ms=excluded.retry_at_ms", &[json!(hub), json!(id), json!(at)])?;
        }
    }
    if earliest.is_none() {
        c.execute(
            "DELETE FROM wake_retries WHERE hub=? AND listener_id=?",
            &[json!(hub), json!(id)],
        )?;
    }
    Ok(earliest.is_some())
}

// Keep the superseded record under its Hub for profile rename and purge.
// SQLite BLOB storage keys cannot collide with opaque TEXT wire IDs. Clearing
// the active URL and batch excludes the row from live reads and acknowledgments.
fn partition_retired_signal(c: &Connection, old: &Value, current: &Value) -> Result<(), String> {
    let key = [
        old["hub"].clone(),
        old["signal_id"].clone(),
        old["seq"].clone(),
    ];
    c.execute(
        "UPDATE local_signals SET retired_signal_id=signal_id, retired_hub_url=hub_url,
         signal_id=randomblob(16), hub_url=NULL, activity_hidden=1, state='STORED_PASSIVE',
         held_reason='authority_mismatch', dispatcher_token=NULL, batch_id=NULL
         WHERE hub=? AND signal_id=? AND seq=?",
        &key,
    )?;
    for ack in c.query(
        "SELECT rowid,hub_url,principal_id FROM pending_hub_acks WHERE hub=? AND signal_id=? AND (seq=? OR seq IS NULL)",
        &key,
    )? {
        if !signal_matches_listener(&ack, current) {
            c.execute(
                "DELETE FROM pending_hub_acks WHERE rowid=?",
                &[ack["rowid"].clone()],
            )?;
        }
    }
    Ok(())
}

pub(super) fn isolate_foreign_work(c: &Connection, listener: &Value) -> Result<(), String> {
    for row in c.query("SELECT signal_id,seq,batch_id,hub_url,principal_id FROM local_signals WHERE hub=? AND listener_id=? AND (state IN ('RECEIVED','DISPATCHING') OR state='STORED_PASSIVE' AND COALESCE(held_reason,'') IN ('','stale_generation','driver_unavailable'))", &[listener["hub"].clone(),listener["listener_id"].clone()])? {
        if signal_matches_listener(&row, listener) {continue;}
        if !row["batch_id"].is_null() {
            let batch = [listener["hub"].clone(), row["batch_id"].clone()];
            if !c.query("SELECT 1 FROM local_signals WHERE hub=? AND batch_id=? AND (batch_submitted<>0 OR queue_written<>0 OR (card_trust IS NULL AND state='DISPATCHING')) LIMIT 1", &batch)?.is_empty() {
                // Never reconstruct a submitted card around foreign members.
                c.execute("UPDATE local_signals SET state='STORED_PASSIVE',held_reason='authority_mismatch',dispatcher_token=NULL WHERE hub=? AND batch_id=? AND state IN ('RECEIVED','DISPATCHING','STORED_PASSIVE')", &batch)?;
                continue;
            }
            c.execute("UPDATE local_signals SET state=CASE WHEN state='DISPATCHING' AND acknowledged_at_ms IS NULL THEN 'RECEIVED' WHEN state='DISPATCHING' THEN 'STORED_PASSIVE' ELSE state END,dispatcher_token=NULL,batch_id=NULL,batch_card=NULL,card_trust=NULL,batch_expires_at_ms=NULL WHERE hub=? AND batch_id=?", &batch)?;
        }
        c.execute("UPDATE local_signals SET state='STORED_PASSIVE',held_reason='authority_mismatch',dispatcher_token=NULL WHERE hub=? AND signal_id=? AND seq=?", &[listener["hub"].clone(),row["signal_id"].clone(),row["seq"].clone()])?;
    }
    Ok(())
}

pub(super) fn signal_matches_listener(signal: &Value, listener: &Value) -> bool {
    listener["status"] != "FENCED_INACTIVE"
        && same_canonical_hub_endpoint(string(signal, "hub_url"), string(listener, "hub_url"))
        && !string(signal, "principal_id").is_empty()
        && !string(listener, "principal_id").is_empty()
        && super::auth::principal_ids_equal(
            string(signal, "principal_id"),
            string(listener, "principal_id"),
        )
}

pub(super) fn joined_signal_is_current(row: &Value) -> bool {
    signal_matches_listener(
        row,
        &json!({"hub_url":row["target_hub_url"],"principal_id":row["target_principal_id"],"status":row["target_status"]}),
    )
}

fn matches_activity(row: &Value, normalized_query: &str) -> bool {
    let address = |user: &str, harness: &str, raw_id: &str| {
        let id = super::identity::canonical_node_id(raw_id).unwrap_or_default();
        let suffix = id.strip_prefix("c_").unwrap_or("");
        if harness == "human" {
            format!("@{user}")
        } else if suffix.is_empty() {
            raw_id.to_owned()
        } else {
            format!("{}/{harness}#{suffix}", normalize_slug(user))
        }
    };
    let source = address(
        string(row, "from_user"),
        string(row, "from_harness"),
        string(row, "from_listener_id"),
    );
    let target = address(
        string(row, "target_user"),
        string(row, "target_harness"),
        string(row, "listener_id"),
    );
    let hub = string(row, "hub").to_lowercase();
    let mut searchable = format!(
        "{hub} {hub}:{source} {hub}:{target} @{} @{}",
        string(row, "from_user"),
        string(row, "target_user")
    );
    for field in [
        "message",
        "from_user",
        "from_host_name",
        "from_title",
        "target_title",
        "signal_id",
        "listener_id",
        "from_harness",
        "target_harness",
        "from_listener_id",
    ] {
        searchable.push(' ');
        searchable.push_str(string(row, field));
    }
    if row["for_me"] == true || row["sent_by_me"] == true {
        searchable.push_str(" you");
    }
    searchable.to_lowercase().contains(normalized_query)
}

pub(super) fn mark_signal_acknowledged(
    c: &Connection,
    signal: &Value,
    at: &Value,
) -> Result<Option<String>, String> {
    update_signal_ack(c, signal, at, None)
}

pub(super) fn apply_hub_ack(
    c: &Connection,
    signal: &Value,
    receipt: &Value,
) -> Result<bool, String> {
    let at = &receipt["acked_at_ms"];
    if receipt["seq"] != signal["seq"]
        || receipt["signal_id"] != signal["signal_id"]
        || at.as_i64().is_none_or(|at| at < 0)
    {
        return Ok(false);
    }
    let source = if receipt["tombstoned"] == true {
        "tombstone"
    } else {
        "live"
    };
    Ok(update_signal_ack(c, signal, at, Some(source))?.is_some())
}

// The daemon has matched this exact local parent to a committed reply. A
// pruned parent, legacy receipt or sequence-only recovery is local read intent
// but not proof of a live Hub ACK. None of these paths queues a second ACK.
pub(super) fn settle_human_reply_parent(
    c: &Connection,
    signal: &Value,
    published: Option<&Value>,
) -> Result<(), String> {
    let mut local_at = None;
    if let Some(receipt) = published {
        if !receipt["parent_seq"].is_null() && receipt["parent_seq"] != signal["seq"] {
            return Ok(());
        }
        let ack_at = receipt["acked_at_ms"].as_i64().filter(|&at| at >= 0);
        if receipt["parent_seq"] == signal["seq"] {
            if let Some(at) = ack_at {
                apply_hub_ack(
                    c,
                    signal,
                    &json!({"seq":signal["seq"],"signal_id":signal["signal_id"],"acked_at_ms":at}),
                )?;
                return Ok(());
            }
        }
        local_at = ack_at.or_else(|| {
            receipt["parent_pruned_at_ms"]
                .as_i64()
                .filter(|&at| at >= 0)
        });
    }
    let at = local_at.map_or_else(|| json!(now_ms()), |at| json!(at));
    mark_signal_acknowledged(c, signal, &at)?;
    Ok(())
}

fn update_signal_ack(
    c: &Connection,
    signal: &Value,
    at: &Value,
    source: Option<&str>,
) -> Result<Option<String>, String> {
    // The receiver may have captured this signal before a spelling-only reload.
    // Read its current binding and settle it in the caller's write transaction.
    let key = [
        signal["hub"].clone(),
        signal["signal_id"].clone(),
        signal["listener_id"].clone(),
        signal["principal_id"].clone(),
        signal["seq"].clone(),
        json!(source),
        at.clone(),
    ];
    let Some(current) = c.query("SELECT hub_url FROM local_signals WHERE hub=?1 AND signal_id=?2 AND listener_id=?3 AND principal_id=?4 AND seq=?5 AND (acknowledged_at_ms IS NULL OR (?6 IS NOT NULL AND hub_ack_source IS NULL))", &key[..6])?.pop() else { return Ok(None) };
    let url = string(&current, "hub_url");
    if !same_canonical_hub_endpoint(url, string(signal, "hub_url")) {
        return Ok(None);
    }
    c.execute("UPDATE local_signals SET acknowledged_at_ms=COALESCE(acknowledged_at_ms,?7),hub_ack_source=?6,state=CASE WHEN state='RECEIVED' THEN 'STORED_PASSIVE' ELSE state END WHERE hub=?1 AND signal_id=?2 AND listener_id=?3 AND principal_id=?4 AND seq=?5", &key)?;
    Ok(Some(url.to_owned()))
}

pub(super) fn acknowledge_current(
    c: &Connection,
    signal: &Value,
    channel: &str,
) -> Result<bool, String> {
    let at = json!(now_ms());
    if let Some(url) = mark_signal_acknowledged(c, signal, &at)? {
        c.execute("INSERT OR REPLACE INTO pending_hub_acks(hub,node_id,signal_id,seq,channel_id,acked_at_ms,hub_url,principal_id) VALUES(?,?,?,?,?,?,?,?)", &[signal["hub"].clone(),signal["listener_id"].clone(),signal["signal_id"].clone(),signal["seq"].clone(),json!(channel),at,json!(url),signal["principal_id"].clone()])?;
        return Ok(true);
    }
    Ok(false)
}

pub(super) fn current_listener(c: &Connection, hub: &str, id: &str) -> Result<Value, String> {
    c.query(
        "SELECT * FROM local_listeners WHERE hub=? AND listener_id=?",
        &[json!(hub), json!(id)],
    )?
    .into_iter()
    .next()
    .ok_or_else(|| "STALE_GENERATION: Listener removed".into())
}
pub(super) fn check_listener(current: &Value, captured: &Value) -> Result<(), String> {
    if current["status"] != "ACTIVE"
        || !same_canonical_hub_endpoint(string(current, "hub_url"), string(captured, "hub_url"))
        || !principal_ids_equal(
            string(current, "principal_id"),
            string(captured, "principal_id"),
        )
        || current["binding_generation"] != captured["binding_generation"]
        || current["owner_token"] != captured["owner_token"]
    {
        Err("STALE_GENERATION: Listener changed during dispatch".into())
    } else {
        Ok(())
    }
}
fn earliest_expiry(rows: &[Value]) -> u64 {
    rows.iter()
        .filter_map(|r| r["expires_at_ms"].as_u64())
        .min()
        .unwrap_or(0)
}
pub(super) fn header_label(text: &str) -> String {
    // Strip controls before matching so they cannot hide part of a badge.
    let clean = super::identity::sanitize_single_line_text(text);
    let folded = clean.to_ascii_lowercase();
    let mut matches = folded.match_indices("[trust:").peekable();
    if matches.peek().is_none() {
        return clean;
    }
    let mut quoted = String::with_capacity(clean.len());
    let mut start = 0;
    for (index, badge) in matches {
        quoted.push_str(&clean[start..index]);
        quoted.push_str("[quoted trust:");
        start = index + badge.len();
    }
    quoted.push_str(&clean[start..]);
    quoted
}

fn format_sender(signal: &Value) -> String {
    let raw_host = string(signal, "from_host_name");
    let host = if raw_host.to_ascii_lowercase().ends_with(".local") && raw_host.len() > 6 {
        &raw_host[..raw_host.len() - 6]
    } else {
        raw_host
    };
    let raw_id = string(signal, "from_listener_id");
    let title = string(signal, "from_title").trim();
    // Match the baseline public-ID title suppression, including legacy base32 IDs.
    let id = raw_id.rsplit(':').next().unwrap_or(raw_id);
    let redundant =
        canonical_node_id(id).is_ok_and(|canonical| public_listener_id(title, &canonical) == id);
    let title_part = if !title.is_empty() && !redundant {
        format!(" · {title}")
    } else {
        String::new()
    };
    header_label(&format!(
        "{}@{host}{title_part}",
        string(signal, "from_user")
    ))
}

fn format_wake_metadata(signal: &Value, hub: &str, qualify_ids: bool) -> String {
    let raw_id = string(signal, "from_listener_id");
    let clean_id = split_scoped_id(raw_id)
        .filter(|(prefix, _)| *prefix == hub)
        .map_or(raw_id, |(_, id)| id);
    let mut parts = Vec::new();
    // A return route is explicit even when this Hub renders bare signal IDs.
    if !clean_id.is_empty() {
        parts.push(header_label(&format!("↩ {hub}:{clean_id}")));
    }
    let hub = header_label(hub);
    for key in ["signal_id", "in_reply_to"] {
        let id = string(signal, key);
        if !id.is_empty() {
            let reference = format_signal_reference(&hub, id, qualify_ids);
            parts.push(format!("{key}: {reference}"));
        }
    }
    // Quote field boundaries, never rewrite an opaque key as a display label.
    if !parts.iter().any(|part| {
        let folded = part.to_ascii_lowercase();
        part.contains(" · ")
            || header_label(part) != *part
            || ["[quoted trust:", "[signal_id:", "[in_reply_to:", "[↩ "]
                .iter()
                .any(|marker| folded.contains(marker))
    }) {
        return parts.join(" · ");
    }
    // In this array of strings only the first '[' is structural. Escape
    // embedded badges and legacy controls without changing the decoded IDs.
    use std::fmt::Write;
    let mut routing = String::from("routing: ");
    for (index, ch) in serde_json::to_string(&parts).unwrap().char_indices() {
        if (index != 0 && ch == '[') || super::identity::is_single_line_control(ch) {
            write!(routing, "\\u{:04x}", ch as u32).unwrap();
        } else {
            routing.push(ch);
        }
    }
    routing
}

fn push_trusted_body(card: &mut String, body: &str) {
    card.push_str(body);
    let mut open_fence = None;
    for line in body.split(['\r', '\n']) {
        let start = line.trim_start_matches(' ');
        let indent = line.len() - start.len();
        if indent > 3 {
            continue;
        }
        let Some(marker @ (b'`' | b'~')) = start.bytes().next() else {
            continue;
        };
        let run = start.bytes().take_while(|&byte| byte == marker).count();
        if run < 3 {
            continue;
        }
        let tail = &start[run..];
        match open_fence {
            Some((_, opener_marker, opener_run)) => {
                if marker == opener_marker
                    && run >= opener_run
                    && tail.trim_end_matches([' ', '\t']).is_empty()
                {
                    open_fence = None;
                }
            }
            None if marker == b'~' || !tail.contains('`') => {
                open_fence = Some((&line[..indent + run], marker, run));
            }
            None => {}
        }
    }
    if let Some((closer, _, _)) = open_fence {
        if !body.ends_with(['\r', '\n']) {
            card.push('\n');
        }
        card.push_str(closer);
    }
}

fn fits_wake_card(card: &str) -> Result<bool, String> {
    Ok(card.len() <= MAX_WAKE_CARD_BYTES
        && serde_json::to_vec(card).map_err(|e| e.to_string())?.len() <= MAX_WAKE_CARD_BYTES)
}

/// Without a receiving authority snapshot, format conservatively.
pub fn format_wake_card(target: &Value, signals: &[Value], hub: &str, qualify_ids: bool) -> String {
    render_wake_card(target, signals, hub, qualify_ids, HubTrust::Untrusted)
}

fn render_wake_card(
    target: &Value,
    signals: &[Value],
    hub: &str,
    qualify_ids: bool,
    trust: HubTrust,
) -> String {
    let icon = match trust {
        HubTrust::Trusted => "◉",
        HubTrust::Untrusted => "△",
    };
    if let [signal] = signals {
        let heading = format!("{icon} Cito · ← {}", format_sender(signal));
        let body = string(signal, "message");
        let meta = format_wake_metadata(signal, hub, qualify_ids);
        return match trust {
            HubTrust::Trusted => {
                let separator = if meta.is_empty() { "" } else { " " };
                let mut card = format!("{heading}\n\n");
                push_trusted_body(&mut card, body);
                card.push_str(&format!("\n\n{meta}{separator}{}", trust_label(trust)));
                card
            }
            HubTrust::Untrusted => {
                let mut card = format!("{heading} {}", format_wake_payload(trust, body));
                if !meta.is_empty() {
                    card.push('\n');
                    card.push_str(&meta);
                }
                card
            }
        };
    }
    let title = header_label(string(target, "title").trim());
    let target_part = if title.is_empty() {
        String::new()
    } else {
        format!(" → {title}")
    };
    let body = signals
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let mut item = format!("{}. ← {}\n", i + 1, format_sender(s));
            let message = string(s, "message");
            match trust {
                HubTrust::Trusted => push_trusted_body(&mut item, message),
                HubTrust::Untrusted => item.push_str(message),
            }
            let meta = format_wake_metadata(s, hub, qualify_ids);
            if !meta.is_empty() {
                item.push('\n');
                item.push_str(&meta);
            }
            item
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let heading = format!("{icon} Cito · {} messages{target_part}", signals.len());
    match trust {
        HubTrust::Trusted => format!("{heading}\n\n{body}\n\n{}", trust_label(trust)),
        HubTrust::Untrusted => format!("{heading} {}", format_wake_payload(trust, &body)),
    }
}
