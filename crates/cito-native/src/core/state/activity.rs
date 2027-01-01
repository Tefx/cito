//! Activity persistence transitions; HTTP/UI callers only select operations and project results.
use super::*;
use crate::core::identity::valid_raw_id;
use crate::core::primitives::split_scoped_id;
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::{BTreeSet, HashSet},
    sync::Arc,
};

#[cfg_attr(test, derive(Clone))]
pub(in crate::core) struct ActivityPage {
    pub rows: Vec<Value>,
    pub total: u64,
    pub unread: u64,
    pub eligible_unread: u64,
    pub skipped_unread: u64,
    pub snapshot: String,
    pub mark_read_snapshot: Option<String>,
    pub clear_history_snapshot: Option<String>,
    pub mark_read_hubs: BTreeSet<String>,
    pub clear_history_hubs: BTreeSet<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::core) enum ActivityBulk {
    MarkRead,
    ClearHistory,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::core) enum ActivityFilter {
    Me,
    Unread,
    Sent,
    All,
}

impl ActivityFilter {
    fn parse(filter: &str) -> Result<Self, String> {
        match filter {
            "me" => Ok(Self::Me),
            "unread" => Ok(Self::Unread),
            "sent" => Ok(Self::Sent),
            "all" => Ok(Self::All),
            _ => Err("INVALID_INPUT: Unknown Activity filter".into()),
        }
    }

    pub(in crate::core) fn from_action(action: &Value, default: &str) -> Result<Self, String> {
        Self::parse(if action.get("filter").is_some() {
            optional_string(action, "filter")?
        } else {
            default
        })
    }

    pub(in crate::core) fn as_str(self) -> &'static str {
        match self {
            Self::Me => "me",
            Self::Unread => "unread",
            Self::Sent => "sent",
            Self::All => "all",
        }
    }
}

type ActivitySelection<'a> = (ActivityFilter, &'a str, &'a str);

fn optional_string<'a>(action: &'a Value, key: &str) -> Result<&'a str, String> {
    action.get(key).map_or(Ok(""), |value| {
        value
            .as_str()
            .ok_or_else(|| format!("INVALID_INPUT: {key} must be a string"))
    })
}

fn bulk_flag(action: &Value, field: &str, incompatible: &[&str]) -> Result<bool, String> {
    let bulk = action
        .get(field)
        .map_or(Some(false), Value::as_bool)
        .ok_or_else(|| format!("INVALID_INPUT: {field} must be a boolean"))?;
    if incompatible.iter().any(|key| action.get(*key).is_some())
        || (bulk
            && [
                "signal_id",
                "signal_ids",
                "seq",
                "outbound",
                "expected_row_generation",
            ]
            .iter()
            .any(|key| action.get(*key).is_some()))
    {
        return Err("INVALID_INPUT: Conflicting Activity selectors".into());
    }
    Ok(bulk)
}

// New publications carry a Hub sequence on both sides of the local ledger.
// Older callers may omit the sequence if their selector is unambiguous.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::core) enum ActivityPublication {
    Legacy,
    Received(i64),
    Outbound,
    OutboundAt(i64),
}

impl ActivityPublication {
    fn parse(action: &Value) -> Result<Self, String> {
        match (action.get("seq"), action.get("outbound")) {
            (None, None) => Ok(Self::Legacy),
            (None, Some(Value::Bool(true))) => Ok(Self::Outbound),
            (Some(seq), outbound @ (None | Some(Value::Bool(true))))
                if action["signal_id"].is_string() =>
            {
                seq.as_i64()
                    .filter(|n| *n > 0)
                    .map(if outbound.is_some() {
                        Self::OutboundAt
                    } else {
                        Self::Received
                    })
                    .ok_or_else(|| "INVALID_INPUT: Invalid Activity sequence".into())
            }
            _ => Err("INVALID_INPUT: Conflicting Activity selectors".into()),
        }
    }

    fn matches(self, row: &Value) -> bool {
        match self {
            Self::Legacy => true,
            Self::Received(seq) => row["outbound"] != 1 && row["seq"] == seq,
            Self::Outbound => row["outbound"] == 1,
            Self::OutboundAt(seq) => row["outbound"] == 1 && row["seq"] == seq,
        }
    }
}

// Each variant carries only the selectors and confirmation data it consumes.
pub(in crate::core) enum ActivityMutation<'a> {
    ExactAck {
        hub: &'a str,
        ids: HashSet<(&'a str, &'a str)>,
        publication: ActivityPublication,
        generation: Option<&'a str>,
    },
    LegacyAck {
        hub: &'a str,
        query: &'a str,
    },
    ExactClear {
        hub: &'a str,
        id: &'a str,
        publication: ActivityPublication,
        snapshot: &'a str,
    },
    LegacyClear {
        selection: ActivitySelection<'a>,
        snapshot: &'a str,
    },
    ProtectedBulk {
        operation: ActivityBulk,
        selection: ActivitySelection<'a>,
        snapshot: &'a str,
    },
}

fn exact_ack_ids<'a>(
    action: &'a Value,
    hub: &'a str,
) -> Result<HashSet<(&'a str, &'a str)>, String> {
    let missing = "INVALID_INPUT: A Hub and signal ID are required";
    if action.get("signal_id").is_some() {
        let id = optional_string(action, "signal_id")?;
        if hub.is_empty() || !valid_raw_id(id) || action.get("signal_ids").is_some() {
            return Err(missing.into());
        }
        return Ok(HashSet::from([(hub, id)]));
    }
    action["signal_ids"]
        .as_array()
        .filter(|ids| !ids.is_empty())
        .ok_or(missing)?
        .iter()
        .map(|id| {
            let id = id.as_str().ok_or("INVALID_INPUT: Invalid signal ID")?;
            let pair = if hub.is_empty() {
                split_scoped_id(id)
            } else {
                Some((hub, id))
            };
            pair.filter(|(hub, id)| !hub.is_empty() && valid_raw_id(id))
                .ok_or_else(|| missing.into())
        })
        .collect()
}

#[derive(PartialEq, Eq)]
pub(in crate::core) enum ActivityProfile {
    Established {
        endpoint: String,
        principal: String,
    },
    Retained {
        endpoint: String,
        principal: Option<String>,
        revision: String,
    },
}

impl ActivityProfile {
    pub(in crate::core) fn matches_principal(&self, principal: &str) -> bool {
        match self {
            Self::Established {
                principal: owner, ..
            } => principal_ids_equal(principal, owner),
            Self::Retained {
                principal: owner, ..
            } => owner
                .as_ref()
                .is_none_or(|owner| principal_ids_equal(principal, owner)),
        }
    }

    pub(in crate::core) fn matches(&self, row: &Value) -> bool {
        let endpoint = match self {
            Self::Established { endpoint, .. } | Self::Retained { endpoint, .. } => endpoint,
        };
        same_canonical_hub_endpoint(string(row, "hub_url"), endpoint)
            && self.matches_principal(string(row, "principal_id"))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActivityAccess {
    // Can read locally, but cannot authorize a protected bulk confirmation.
    Retained,
    Established,
}

pub(super) struct ActivityScope {
    epoch: String,
    // None means a standalone store, not a daemon with zero established Hubs.
    profiles: Option<HashMap<String, ActivityProfile>>,
    head: Option<ActivityHead>,
}

// One storage page per state instance. Keep time-sensitive presentation (Hub
// capabilities, peer leases, and reply routes) outside this cache.
struct ActivityHead {
    revision: ActivityStorageRevision,
    filter: ActivityFilter,
    hub: String,
    query: String,
    page: Arc<ActivityPage>,
}

#[derive(PartialEq, Eq)]
struct ActivityStorageRevision {
    writes: i64,
    external_commits: i64,
    schema: i64,
}

impl ActivityStorageRevision {
    fn read(c: &Connection) -> Result<Option<Self>, String> {
        let rows = c.query(
            "SELECT total_changes() AS writes,
            (SELECT data_version FROM pragma_data_version) AS external_commits,
            (SELECT schema_version FROM pragma_schema_version) AS schema",
            &[],
        )?;
        Ok(rows.first().and_then(|row| {
            Some(Self {
                writes: row["writes"].as_i64()?,
                external_commits: row["external_commits"].as_i64()?,
                schema: row["schema"].as_i64()?,
            })
        }))
    }
}

impl ActivityScope {
    pub(super) fn new() -> Self {
        Self {
            epoch: crate::support::random_uuid_v4(),
            profiles: None,
            head: None,
        }
    }

    pub(super) fn admits(&self, row: &Value) -> bool {
        self.access(row).is_some()
    }

    fn access(&self, row: &Value) -> Option<ActivityAccess> {
        let received = row["outbound"] != 1;
        if string(row, "hub_url").is_empty()
            || string(row, "principal_id").is_empty()
            || (received && !joined_signal_is_current(row))
        {
            return None;
        }
        match self.profiles.as_ref() {
            None => Some(ActivityAccess::Established),
            Some(profiles) => match profiles.get(string(row, "hub")) {
                Some(profile) if !profile.matches(row) => None,
                Some(ActivityProfile::Established { .. }) => Some(ActivityAccess::Established),
                // Unconfigured legacy recovery rows are retained, too. An outbound
                // row has no listener and always needs an established authority.
                _ if received => Some(ActivityAccess::Retained),
                _ => None,
            },
        }
    }

    fn invalidate_activity_snapshots(&mut self) {
        self.epoch = crate::support::random_uuid_v4();
        self.head = None;
    }
}

// The indexed publication coordinates yield at most one candidate. Compare
// origin with the same canonical endpoint and principal rules as admission.
fn echo_candidate(c: &Connection, row: &Value, sql: &str) -> Result<Option<Value>, String> {
    if row["seq"].is_null() {
        return Ok(None);
    }
    let key = [
        row["hub"].clone(),
        row["signal_id"].clone(),
        row["seq"].clone(),
        row["listener_id"].clone(),
    ];
    Ok(c.query(sql, &key)?.pop().filter(|peer| {
        same_canonical_hub_endpoint(string(peer, "hub_url"), string(row, "hub_url"))
            && principal_ids_equal(string(peer, "principal_id"), string(row, "principal_id"))
    }))
}

pub(super) fn outbound_echo(c: &Connection, row: &Value) -> Result<Option<Value>, String> {
    echo_candidate(
        c,
        row,
        "SELECT id AS activity_row_id,hub,hub_url,principal_id,1 AS outbound,
        activity_hidden,from_harness,delivery_hint FROM local_outbound_activity
        WHERE hub=? AND signal_id=? AND seq=? AND listener_id=?",
    )
}

fn received_echo(c: &Connection, row: &Value) -> Result<Option<Value>, String> {
    echo_candidate(
        c,
        row,
        &format!(
            "SELECT s.rowid AS activity_row_id,s.hub,{ACTIVITY_ORIGIN},
        s.activity_hidden,s.held_reason,0 AS outbound FROM local_signals s
        LEFT JOIN local_listeners l ON l.hub=s.hub AND l.listener_id=s.listener_id
        WHERE s.hub=? AND s.signal_id=? AND s.seq=? AND s.listener_id=?"
        ),
    )
}

pub(in crate::core) fn record_outbound_activity(c: &Connection, row: &Value) -> Result<(), String> {
    const FIELDS: &str = "hub,hub_url,principal_id,signal_id,seq,listener_id,target_public_id,target_user,target_harness,target_title,from_user,from_host_name,from_harness,from_listener_id,from_title,message,in_reply_to,parent_seq,created_at,delivery_hint";
    if row["seq"].as_i64().is_none_or(|seq| seq <= 0) {
        return Err("INVALID_INPUT: Invalid publication sequence".into());
    }
    let mut values: Vec<_> = FIELDS.split(',').map(|field| row[field].clone()).collect();
    let hidden = received_echo(c, row)?.is_some_and(|peer| peer["activity_hidden"] == 1);
    values.push(json!(i64::from(hidden)));
    c.execute(
        &format!(
            "INSERT INTO local_outbound_activity({FIELDS},activity_hidden)
        VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
        ON CONFLICT(hub,signal_id,seq) WHERE seq IS NOT NULL DO UPDATE SET
        delivery_hint=COALESCE(local_outbound_activity.delivery_hint,excluded.delivery_hint),
        activity_hidden=MAX(local_outbound_activity.activity_hidden,excluded.activity_hidden)"
        ),
        &values,
    )?;
    Ok(())
}

impl ActivityScope {
    fn visible_received_echo(
        &self,
        c: &Connection,
        row: &Value,
        ceiling: i64,
    ) -> Result<Option<Value>, String> {
        Ok(received_echo(c, row)?.filter(|peer| {
            peer["activity_hidden"] == 0
                && peer["activity_row_id"]
                    .as_i64()
                    .is_some_and(|id| id <= ceiling)
                && self.admits(peer)
        }))
    }

    pub(super) fn count_outbound_without_echo(
        &self,
        c: &Connection,
        hub: &str,
    ) -> Result<u64, String> {
        let mut total = 0;
        c.query_while(
            "SELECT hub,hub_url,principal_id,signal_id,seq,listener_id,1 AS outbound
            FROM local_outbound_activity WHERE activity_hidden=0 AND (?1='' OR hub=?1)",
            &[json!(hub)],
            |row| {
                if self.admits(&row) && self.visible_received_echo(c, &row, i64::MAX)?.is_none() {
                    total += 1;
                }
                Ok(true)
            },
        )?;
        Ok(total)
    }
}

// The normalized query itself stays in the snapshot. Only the SQL selector and
// literal text search use this split; conflicting Hub facets admit no rows.
fn activity_search(query: &str) -> Option<(Option<&str>, Cow<'_, str>)> {
    let mut hubs = query
        .split_whitespace()
        .filter_map(|term| term.strip_prefix("hub:"));
    let Some(hub) = hubs.next() else {
        return Some((None, query.into()));
    };
    if hubs.any(|other| other != hub) {
        return None;
    }
    let text = query
        .split_whitespace()
        .filter(|term| !term.starts_with("hub:"))
        .collect::<Vec<_>>()
        .join(" ");
    Some((Some(hub), text.into()))
}

fn visit_activity(
    scope: &ActivityScope,
    c: &Connection,
    (filter, hub, query): ActivitySelection<'_>,
    ceiling: (i64, i64),
    exact: Option<(&str, ActivityPublication)>,
    mut visit: impl FnMut(Value, ActivityAccess) -> Result<(), String>,
) -> Result<(), String> {
    let Some((facet, query)) = activity_search(query) else {
        return Ok(());
    };
    let search = if query.is_empty() {
        ""
    } else {
        ",s.message,s.from_user,s.from_title,s.from_host_name,s.from_listener_id,s.from_harness,l.owner_user AS target_user,l.title AS target_title"
    };
    let sent_search = if query.is_empty() {
        ""
    } else {
        ",message,from_user,from_title,from_host_name,from_listener_id,from_harness,target_user,target_title"
    };
    // Exact body and preview reads should use the (hub, signal_id) indexes.
    let (received_id, sent_id) = if exact.is_none() {
        ("", "")
    } else {
        (
            " AND s.hub=?2 AND s.signal_id=?4",
            " AND hub=?2 AND signal_id=?4",
        )
    };
    // Hub names are ASCII. Keep the picker exact and the search facet case-insensitive.
    let sql = format!("SELECT s.hub,s.signal_id,s.listener_id,s.seq,s.acknowledged_at_ms,l.harness AS target_harness,
            {ACTIVITY_ORIGIN},s.created_at,0 AS outbound,s.rowid AS activity_row_id,NULL AS ledger_harness,NULL AS delivery_hint{search}
        FROM local_signals s JOIN local_listeners l ON l.hub=s.hub AND l.listener_id=s.listener_id
        WHERE s.activity_hidden=0 AND ?1!='sent' AND (?1!='me' OR l.harness='human')
          AND (?1!='unread' OR (l.harness='human' AND s.acknowledged_at_ms IS NULL))
          AND (?2='' OR s.hub=?2) AND s.rowid<=?3{received_id}
          AND (?6 IS NULL OR s.hub=?6 COLLATE NOCASE)
        UNION ALL SELECT hub,signal_id,listener_id,seq,NULL,target_harness,hub_url,principal_id,NULL,NULL,NULL,created_at,1,id,from_harness,delivery_hint{sent_search}
        FROM local_outbound_activity WHERE activity_hidden=0 AND (?1='all' OR (?1='sent' AND from_harness='human'))
          AND (?2='' OR hub=?2) AND id<=?5{sent_id}
          AND (?6 IS NULL OR hub=?6 COLLATE NOCASE)
        ORDER BY created_at DESC,signal_id ASC,hub ASC,seq ASC,activity_row_id ASC");
    let args = [
        json!(filter.as_str()),
        json!(hub),
        json!(ceiling.0),
        json!(exact.map(|(id, _)| id)),
        json!(ceiling.1),
        json!(facet),
    ];
    let explicit_outbound = exact.is_some_and(|(_, publication)| {
        matches!(
            publication,
            ActivityPublication::Outbound | ActivityPublication::OutboundAt(_)
        )
    });
    c.query_while(&sql, &args, |mut row| {
        let Some(access) = scope.access(&row) else {
            return Ok(true);
        };
        let outbound = row["outbound"] == 1;
        let sent_by_me = if outbound {
            if filter == ActivityFilter::All
                && !explicit_outbound
                && scope.visible_received_echo(c, &row, ceiling.0)?.is_some()
            {
                return Ok(true);
            }
            if filter == ActivityFilter::Sent {
                if let Some(peer) = scope.visible_received_echo(c, &row, i64::MAX)? {
                    row["held_reason"] = peer["held_reason"].clone();
                }
            }
            row["ledger_harness"] == "human"
        } else if access == ActivityAccess::Established {
            if let Some(peer) = outbound_echo(c, &row)?.filter(|peer| {
                peer["activity_hidden"] == 0
                    && peer["activity_row_id"]
                        .as_i64()
                        .is_some_and(|id| id <= ceiling.1)
                    && scope.admits(peer)
            }) {
                row["delivery_hint"] = peer["delivery_hint"].clone();
                peer["from_harness"] == "human"
            } else {
                false
            }
        } else {
            false
        };
        row["for_me"] = json!(!outbound && row["target_harness"] == "human");
        row["sent_by_me"] = json!(sent_by_me);
        if query.is_empty() || matches_activity(&row, &query) {
            visit(row, access)?;
        }
        Ok(true)
    })
}

fn activity_membership(filter: ActivityFilter, hub: &str, query: &str) -> Sha256 {
    let mut digest = Sha256::new();
    digest.update(json!([filter.as_str(), hub, query]).to_string());
    digest
}

fn activity_identity(row: &Value) -> String {
    json!([
        row["outbound"],
        row["activity_row_id"],
        row["hub"],
        row["signal_id"],
        row["listener_id"],
        row["seq"],
        row["hub_url"],
        row["principal_id"]
    ])
    .to_string()
}

fn add_activity_member(digest: &mut Sha256, row: &Value) {
    digest.update(
        json!([
            row["hub"],
            row["signal_id"],
            row["seq"],
            row["hub_url"],
            row["principal_id"]
        ])
        .to_string(),
    );
}

// Protected history and protected unread membership are independent: a read
// changes Clear's effects without changing which history records it removes.
struct ProtectedMembership {
    history: Option<Sha256>,
    unread: Sha256,
    eligible_unread: u64,
}

impl ProtectedMembership {
    fn new(generation: &str, (filter, hub, query): ActivitySelection<'_>) -> Self {
        let mut digest = activity_membership(filter, hub, query);
        digest.update(generation);
        Self {
            history: Some(digest.clone()),
            unread: digest,
            eligible_unread: 0,
        }
    }

    // Returns whether the row belongs to the protected Mark Read subset.
    fn add(&mut self, access: ActivityAccess, row: &Value, unread: bool) -> bool {
        if access == ActivityAccess::Retained {
            self.history = None;
            return false;
        }
        let key = activity_identity(row);
        if let Some(history) = &mut self.history {
            history.update(&key);
        }
        if unread {
            self.unread.update(key);
            self.eligible_unread += 1;
        }
        unread
    }

    fn seal(&self, operation: ActivityBulk) -> Option<String> {
        let unread = self.unread.clone().finalize();
        // Distinct formats prevent a legacy history snapshot or a confirmation
        // for the other operation from being used as a protected token.
        Some(match operation {
            ActivityBulk::MarkRead if self.eligible_unread > 0 => format!("read-{unread:x}"),
            ActivityBulk::MarkRead => return None,
            ActivityBulk::ClearHistory => {
                format!("clear-{:x}-{unread:x}", self.history.clone()?.finalize())
            }
        })
    }
}

fn activity_signal_key(row: &Value) -> Value {
    json!({"hub":row["hub"], "listener_id":row["listener_id"], "signal_id":row["signal_id"],
        "seq":row["seq"], "hub_url":row["hub_url"], "principal_id":row["principal_id"], "activity_row_id":row["activity_row_id"]})
}

fn is_human_unread(row: &Value) -> bool {
    row["for_me"] == true && row["acknowledged_at_ms"].is_null()
}

impl LocalState {
    #[cfg(test)]
    pub(in crate::core) fn query_activity(
        &self,
        filter: &str,
        hub: &str,
        query: &str,
    ) -> Result<ActivityPage, String> {
        self.query_activity_page(filter, hub, query, None)
            .map(|page| (*page).clone())
    }

    pub(in crate::core) fn query_activity_page(
        &self,
        filter: &str,
        hub: &str,
        query: &str,
        continuation: Option<(u64, &str)>,
    ) -> Result<Arc<ActivityPage>, String> {
        let filter = ActivityFilter::parse(filter)?;
        let query = query.trim().to_lowercase();
        self.db.read(|c| {
            let mut scope = self.activity_scope()?;
            // DDL on this handle advances neither write nor external commit
            // counts. Include the schema cookie so a missing ledger still
            // triggers the normal storage error and receipt fallback.
            let revision = if continuation.is_none() {
                ActivityStorageRevision::read(c)?
            } else {
                None // Continuations must validate the supplied snapshot.
            };
            if let Some(head) = &scope.head {
                if revision.as_ref() == Some(&head.revision)
                    && head.filter == filter
                    && head.hub == hub
                    && head.query == query
                {
                    return Ok(Arc::clone(&head.page));
                }
            }
            let (offset, ceiling) = match continuation {
                Some((offset, token)) => (offset, scope.validate_activity_snapshot(token)?.0),
                None => {
                    let limits = c.query("SELECT (SELECT COALESCE(MAX(rowid),0) FROM local_signals) AS received,(SELECT COALESCE(MAX(id),0) FROM local_outbound_activity) AS sent", &[])?;
                    (0, (limits[0]["received"].as_i64().unwrap_or_default(), limits[0]["sent"].as_i64().unwrap_or_default()))
                }
            };
            let snapshot = scope.activity_snapshot(ceiling);
            let selection = (filter, hub, query.as_str());
            let mut membership = activity_membership(filter, hub, &query);
            let mut protected = ProtectedMembership::new(&snapshot, selection);
            let mut rows = Vec::new();
            let mut mark_read_hubs = BTreeSet::new();
            let mut clear_history_hubs = BTreeSet::new();
            let (mut total, mut unread) = (0, 0);
            // Bind the entire filtered membership, not just the displayed page.
            visit_activity(&scope, c, selection, ceiling, None, |row, access| {
                let is_unread = is_human_unread(&row);
                add_activity_member(&mut membership, &row);
                let eligible = protected.add(access, &row, is_unread);
                let name = string(&row, "hub");
                if eligible && !mark_read_hubs.contains(name) { mark_read_hubs.insert(name.to_owned()); }
                if protected.history.is_some() && !clear_history_hubs.contains(name) { clear_history_hubs.insert(name.to_owned()); }
                total += 1;
                unread += u64::from(is_unread);
                if total > offset && rows.len() < 80 {
                    // The outer statement pins the read snapshot while we fetch this page row.
                    let mut item = c.query(
                        if row["outbound"] == 1 {
                            "SELECT hub,signal_id,seq,listener_id,hub_url,principal_id,from_user,from_host_name,
                                    from_harness,from_listener_id,from_title,target_public_id,target_harness,target_user,target_title,message,in_reply_to,parent_seq,created_at,1 AS outbound
                             FROM local_outbound_activity WHERE id=?"
                        } else {
                            "SELECT hub,signal_id,listener_id,seq,hub_url,principal_id,from_user,from_host_name,from_host_id,
                                    from_harness,from_listener_id,from_title,from_about,message,in_reply_to,parent_seq,created_at,
                                    state,held_reason,acknowledged_at_ms FROM local_signals WHERE rowid=?"
                        },
                        std::slice::from_ref(&row["activity_row_id"]),
                    )?.pop().ok_or("STATE_ERROR: Activity row missing")?;
                    for field in ["sent_by_me", "delivery_hint", "for_me"] {
                        item[field] = row[field].clone();
                    }
                    if row["outbound"] == 1 && row.get("held_reason").is_some() {
                        item["held_reason"] = row["held_reason"].clone();
                    }
                    item["body_generation"] = json!(scope.body_generation(&row));
                    if is_unread {
                        item["row_generation"] = json!(scope.row_generation(&row));
                    }
                    rows.push(item);
                }
                Ok(())
            })?;
            let mark_read_snapshot = protected.seal(ActivityBulk::MarkRead)
                .map(|seal| format!("{snapshot}:{seal}"));
            let clear_history_snapshot = (total > 0)
                .then(|| protected.seal(ActivityBulk::ClearHistory))
                .flatten()
                .map(|seal| format!("{snapshot}:{seal}"));
            // Continuations freeze both counts. Legacy clear binds history
            // membership only, so a separate Mark Read need not cancel it.
            let snapshot = format!("{snapshot}:{:x}.{unread}", membership.finalize());
            if continuation.is_some_and(|(_, token)| token != snapshot) {
                return Err("STALE_GENERATION: Activity page changed. Refresh the list.".into());
            }
            let page = Arc::new(ActivityPage {
                rows,
                mark_read_hubs,
                clear_history_hubs,
                total,
                unread,
                eligible_unread: protected.eligible_unread,
                skipped_unread: unread - protected.eligible_unread,
                snapshot,
                mark_read_snapshot,
                clear_history_snapshot,
            });
            if let Some(revision) = revision {
                scope.head = Some(ActivityHead {
                    revision,
                    filter,
                    hub: hub.to_owned(),
                    query,
                    page: Arc::clone(&page),
                });
            }
            Ok(page)
        })
    }

    // Ordinary inserts allocate above MAX(rowid), even with a backdated created_at.
    // Purge can allow reuse, so the daemon invalidates ceilings before deleting rows.
    pub(in crate::core) fn invalidate_activity_snapshots(&self) -> Result<(), String> {
        self.activity_scope()?.invalidate_activity_snapshots();
        Ok(())
    }

    pub(super) fn activity_scope(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, ActivityScope>, String> {
        self.activity_scope
            .lock()
            .map_err(|_| "Activity scope lock poisoned".into())
    }

    #[cfg(test)]
    pub(in crate::core) fn sync_activity_authorities(
        &self,
        authorities: HashMap<String, (String, String)>,
    ) -> Result<(), String> {
        self.sync_activity_profiles(
            authorities
                .into_iter()
                .map(|(hub, (endpoint, principal))| {
                    (
                        hub,
                        ActivityProfile::Established {
                            endpoint,
                            principal,
                        },
                    )
                })
                .collect(),
        )
    }

    pub(in crate::core) fn sync_activity_profiles(
        &self,
        profiles: HashMap<String, ActivityProfile>,
    ) -> Result<(), String> {
        let mut scope = self.activity_scope()?;
        if scope.profiles.as_ref() != Some(&profiles) {
            scope.invalidate_activity_snapshots();
            scope.profiles = Some(profiles);
        }
        Ok(())
    }
}

impl ActivityScope {
    // Only issued and checked after access has admitted this row.
    fn row_generation(&self, row: &Value) -> String {
        hash(&json!([self.epoch, activity_identity(row)]).to_string())
    }

    // Content transfers outlive read-state transitions, not replacement,
    // history purges, or changes to the active Hub/profile authority.
    fn body_generation(&self, row: &Value) -> String {
        hash(&json!(["body", self.epoch, activity_identity(row)]).to_string())
    }

    fn activity_snapshot(&self, ceiling: (i64, i64)) -> String {
        format!(
            "{},{}:{}",
            ceiling.0,
            ceiling.1,
            hash(&json!([self.epoch, ceiling]).to_string())
        )
    }

    fn validate_activity_snapshot<'a>(
        &self,
        snapshot: &'a str,
    ) -> Result<((i64, i64), &'a str), String> {
        let (generation, membership) = snapshot
            .rsplit_once(':')
            .ok_or("INVALID_INPUT: Activity snapshot is required")?;
        let ceiling = generation
            .split_once(':')
            .and_then(|(limits, _)| limits.split_once(','))
            .and_then(|(received, sent)| Some((received.parse().ok()?, sent.parse().ok()?)))
            .ok_or("INVALID_INPUT: Activity snapshot is required")?;
        if generation != self.activity_snapshot(ceiling) {
            return Err("STALE_GENERATION: Activity snapshot has expired".into());
        }
        Ok((ceiling, membership))
    }
}

#[derive(Default)]
struct ActivityChanges {
    received: HashMap<(String, String), Vec<(Value, bool)>>,
    outbound: Vec<Value>,
}

impl ActivityChanges {
    fn add(&mut self, row: &Value, unread: bool) {
        if row["outbound"] == 1 {
            self.outbound.push(activity_signal_key(row));
        } else {
            self.received
                .entry((
                    string(row, "hub").to_owned(),
                    string(row, "listener_id").to_owned(),
                ))
                .or_default()
                .push((activity_signal_key(row), unread));
        }
    }

    fn apply(
        self,
        c: &Connection,
        host_id: &str,
        operation: ActivityBulk,
    ) -> Result<usize, String> {
        let mut acknowledged = 0;
        let channel = format!("{host_id}:human");
        if operation == ActivityBulk::ClearHistory {
            for key in self.outbound {
                hide_activity_pair(c, &key, true)?;
            }
        }
        for ((hub, node), rows) in self.received {
            for (signal, unread) in rows {
                if unread {
                    acknowledged += usize::from(acknowledge_current(c, &signal, &channel)?);
                }
                if operation == ActivityBulk::ClearHistory {
                    hide_activity_pair(c, &signal, false)?;
                }
            }
            reconcile_wake_retry(c, &hub, &node)?;
        }
        Ok(acknowledged)
    }
}

fn hide_activity_pair(c: &Connection, row: &Value, outbound: bool) -> Result<(), String> {
    let statements = [
        "UPDATE local_signals SET activity_hidden=1 WHERE rowid=?",
        "UPDATE local_outbound_activity SET activity_hidden=1 WHERE id=?",
    ];
    c.execute(
        statements[usize::from(outbound)],
        std::slice::from_ref(&row["activity_row_id"]),
    )?;
    let peer = if outbound {
        received_echo(c, row)?
    } else {
        outbound_echo(c, row)?
    };
    if let Some(peer) = peer {
        c.execute(
            statements[usize::from(!outbound)],
            std::slice::from_ref(&peer["activity_row_id"]),
        )?;
    }
    Ok(())
}

impl<'a> ActivityMutation<'a> {
    pub(in crate::core) fn protected(
        action: &'a Value,
        operation: ActivityBulk,
    ) -> Result<Self, String> {
        let required = |key| {
            action[key]
                .as_str()
                .ok_or_else(|| format!("INVALID_INPUT: {key} must be a string"))
        };
        let (filter, hub, query) = (
            ActivityFilter::parse(required("filter")?)?,
            required("hub")?,
            required("query")?,
        );
        if [
            "signal_id",
            "signal_ids",
            "seq",
            "outbound",
            "bulk",
            "ack_all",
            "expected_row_generation",
        ]
        .iter()
        .any(|key| action.get(key).is_some())
        {
            return Err(
                "INVALID_INPUT: Protected bulk Activity requires an exact view scope".into(),
            );
        }
        Ok(Self::ProtectedBulk {
            operation,
            selection: (filter, hub, query),
            snapshot: required("activity_snapshot")?,
        })
    }

    pub(in crate::core) fn acknowledge(action: &'a Value) -> Result<Self, String> {
        if ActivityFilter::from_action(action, "all")? == ActivityFilter::Sent {
            return Err("INVALID_INPUT: Sent Activity cannot be marked read".into());
        }
        let hub = optional_string(action, "hub")?;
        let query = optional_string(action, "query")?;
        if bulk_flag(
            action,
            "ack_all",
            &["bulk", "activity_snapshot", "outbound"],
        )? {
            return Ok(Self::LegacyAck { hub, query });
        }
        let generation = action
            .get("expected_row_generation")
            .map(|value| {
                value
                    .as_str()
                    .filter(|_| action["signal_id"].is_string())
                    .ok_or("INVALID_INPUT: A row generation requires an exact signal")
            })
            .transpose()?;
        Ok(Self::ExactAck {
            hub,
            ids: exact_ack_ids(action, hub)?,
            publication: ActivityPublication::parse(action)?,
            generation,
        })
    }

    pub(in crate::core) fn clear(
        action: &'a Value,
        default_filter: &'a str,
    ) -> Result<Self, String> {
        let hub = optional_string(action, "hub")?;
        let query = optional_string(action, "query")?;
        let filter = ActivityFilter::from_action(action, default_filter)?;
        let snapshot = optional_string(action, "activity_snapshot")?;
        if bulk_flag(
            action,
            "bulk",
            &["ack_all", "signal_ids", "expected_row_generation"],
        )? {
            return Ok(Self::LegacyClear {
                selection: (filter, hub, query),
                snapshot,
            });
        }
        let id = optional_string(action, "signal_id")?;
        if !valid_raw_id(id) || hub.is_empty() {
            return Err("INVALID_INPUT: Specify bulk: true or an exact Hub and signal ID".into());
        }
        Ok(Self::ExactClear {
            hub,
            id,
            publication: ActivityPublication::parse(action)?,
            snapshot,
        })
    }
}

impl LocalState {
    pub(in crate::core) fn mutate_activity(
        &self,
        mutation: ActivityMutation<'_>,
        host_id: &str,
    ) -> Result<usize, String> {
        let ActivityMutation::ProtectedBulk {
            operation,
            selection: (filter, hub, query),
            snapshot,
        } = mutation
        else {
            return self.mutate_legacy_activity(mutation, host_id);
        };
        let query = query.trim().to_lowercase();
        self.db.transaction(|c| {
            let scope = self.activity_scope()?;
            let (ceiling, confirmed) = scope.validate_activity_snapshot(snapshot)?;
            let mut membership = ProtectedMembership::new(&scope.activity_snapshot(ceiling), (filter, hub, &query));
            let mut changes = ActivityChanges::default();
            let selected_filter = match operation {
                ActivityBulk::MarkRead if filter != ActivityFilter::Sent => ActivityFilter::Unread,
                _ => filter,
            };
            visit_activity(&scope, c, (selected_filter, hub, &query), ceiling, None, |row, access| {
                let unread = is_human_unread(&row);
                let eligible = membership.add(access, &row, unread);
                if operation == ActivityBulk::ClearHistory || eligible {
                    changes.add(&row, unread);
                }
                Ok(())
            })?;
            // Nonempty membership is consumed by the commit itself: read removes
            // it from Unread and clear removes it from visible history.
            if (changes.received.is_empty() && changes.outbound.is_empty())
                || membership.seal(operation).as_deref() != Some(confirmed)
            {
                return Err("STALE_GENERATION: Activity selection has changed. Confirm the updated selection.".into());
            }
            changes.apply(c, host_id, operation)
        })
    }

    #[cfg(test)]
    pub(in crate::core) fn acknowledge_activity(
        &self,
        action: &Value,
        host_id: &str,
    ) -> Result<(), String> {
        self.mutate_activity(ActivityMutation::acknowledge(action)?, host_id)
            .map(|_| ())
    }

    #[cfg(test)]
    pub(in crate::core) fn apply_protected_activity(
        &self,
        action: &Value,
        host_id: &str,
        operation: ActivityBulk,
    ) -> Result<(), String> {
        self.mutate_activity(ActivityMutation::protected(action, operation)?, host_id)
            .map(|_| ())
    }

    pub(in crate::core) fn activity_message(
        &self,
        hub: &str,
        action: &Value,
    ) -> Result<Value, String> {
        let id = optional_string(action, "signal_id")?;
        if hub.is_empty() || !valid_raw_id(id) {
            return Err("INVALID_INPUT: Invalid Activity message ID".into());
        }
        let publication = ActivityPublication::parse(action)?;
        let expected_body = action
            .get("expected_body_generation")
            .map(|_| optional_string(action, "expected_body_generation"))
            .transpose()?;
        self.db.read(|db| {
            let scope = self.activity_scope()?;
            let ceiling = action
                .get("activity_snapshot")
                .map(|_| {
                    scope.validate_activity_snapshot(optional_string(action, "activity_snapshot")?)
                })
                .transpose()?
                .map_or((i64::MAX, i64::MAX), |entry| entry.0);
            let mut message = None;
            visit_activity(&scope, db, (ActivityFilter::All, hub, ""), ceiling, Some((id, publication)), |row, _| {
                // An exact parent reference names a publication, not a table.
                // All has already collapsed any visible echo for that publication.
                if !(publication.matches(&row) || matches!(publication, ActivityPublication::Received(seq) if row["seq"] == seq))
                    || expected_body.is_some_and(|token| token != scope.body_generation(&row))
                {
                    return Ok(());
                }
                if message.is_some() {
                    return Err("INVALID_INPUT: Ambiguous Activity message ID".into());
                }
                let sql = if row["outbound"] == 1 {
                    "SELECT hub_url,principal_id,message FROM local_outbound_activity WHERE id=?"
                } else {
                    "SELECT hub_url,principal_id,message FROM local_signals WHERE rowid=?"
                };
                message = db
                    .query(sql, std::slice::from_ref(&row["activity_row_id"]))?
                    .pop();
                Ok(())
            })?;
            message.ok_or_else(|| {
                if expected_body.is_some() {
                    "STALE_GENERATION: Activity message no longer available"
                } else {
                    "LISTENER_NOT_FOUND: Message no longer available"
                }
                .into()
            })
        })
    }
    #[cfg(test)]
    pub(in crate::core) fn clear_activity_history(
        &self,
        action: &Value,
        default_filter: &str,
        host_id: &str,
    ) -> Result<usize, String> {
        self.mutate_activity(ActivityMutation::clear(action, default_filter)?, host_id)
    }

    fn mutate_legacy_activity(
        &self,
        mutation: ActivityMutation<'_>,
        host_id: &str,
    ) -> Result<usize, String> {
        self.db.transaction(|c| {
            let scope = self.activity_scope()?;
            let mut changes = ActivityChanges::default();
            let (operation, filter, hub, query, id, snapshot) = match &mutation {
                ActivityMutation::ExactAck { hub, .. } => (
                    ActivityBulk::MarkRead,
                    ActivityFilter::Me,
                    *hub,
                    "",
                    "",
                    None,
                ),
                ActivityMutation::LegacyAck { hub, query } => (
                    ActivityBulk::MarkRead,
                    ActivityFilter::Unread,
                    *hub,
                    *query,
                    "",
                    None,
                ),
                ActivityMutation::ExactClear {
                    hub, id, snapshot, ..
                } => (
                    ActivityBulk::ClearHistory,
                    ActivityFilter::All,
                    *hub,
                    "",
                    *id,
                    Some(*snapshot),
                ),
                ActivityMutation::LegacyClear {
                    selection: (filter, hub, query),
                    snapshot,
                } => (
                    ActivityBulk::ClearHistory,
                    *filter,
                    *hub,
                    *query,
                    "",
                    Some(*snapshot),
                ),
                ActivityMutation::ProtectedBulk { .. } => unreachable!(),
            };
            let query = query.trim().to_lowercase();
            let (ceiling, confirmed) = snapshot
                .map(|token| scope.validate_activity_snapshot(token))
                .transpose()?
                .unwrap_or(((i64::MAX, i64::MAX), ""));
            let mut membership = matches!(mutation, ActivityMutation::LegacyClear { .. })
                .then(|| activity_membership(filter, hub, &query));
            let publication = match &mutation {
                ActivityMutation::ExactAck { publication, .. }
                | ActivityMutation::ExactClear { publication, .. } => Some(*publication),
                _ => None,
            };
            let mut exact_matches = HashSet::new();
            let exact = (!id.is_empty())
                .then_some((id, publication.unwrap_or(ActivityPublication::Legacy)));
            visit_activity(
                &scope,
                c,
                (filter, hub, &query),
                ceiling,
                exact,
                |row, _| {
                    if publication.is_some_and(|key| !key.matches(&row)) {
                        return Ok(());
                    }
                    if let ActivityMutation::ExactAck {
                        ids, generation, ..
                    } = &mutation
                    {
                        if !ids.contains(&(string(&row, "hub"), string(&row, "signal_id"))) {
                            return Ok(());
                        }
                        if generation.is_some_and(|token| {
                            !is_human_unread(&row) || token != scope.row_generation(&row)
                        }) {
                            return Ok(());
                        }
                    }
                    if publication.is_some()
                        && !exact_matches.insert((row["hub"].clone(), row["signal_id"].clone()))
                    {
                        return Err("INVALID_INPUT: Ambiguous Activity message ID".into());
                    }
                    if operation == ActivityBulk::MarkRead && !is_human_unread(&row) {
                        return Ok(());
                    }
                    if let Some(digest) = &mut membership {
                        add_activity_member(digest, &row);
                    }
                    changes.add(&row, is_human_unread(&row));
                    Ok(())
                },
            )?;
            if matches!(
                mutation,
                ActivityMutation::ExactAck {
                    generation: Some(_),
                    ..
                }
            ) && changes.received.is_empty()
            {
                return Err("STALE_GENERATION: Activity message no longer unread".into());
            }
            if exact_matches.is_empty()
                && publication.is_some_and(|key| key != ActivityPublication::Legacy)
            {
                return Err("STALE_GENERATION: Activity message no longer available".into());
            }
            if membership.is_some_and(|digest| {
                let history = confirmed
                    .split_once('.')
                    .filter(|(_, count)| count.parse::<u64>().is_ok())
                    .map_or(confirmed, |(history, _)| history);
                format!("{:x}", digest.finalize()) != history
            }) {
                return Err("STALE_GENERATION: Activity selection has changed".into());
            }
            changes.apply(c, host_id, operation)
        })
    }
}
