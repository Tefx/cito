//! Activity persistence transitions; HTTP/UI callers only select operations and project results.
use super::*;
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::{BTreeSet, HashSet},
};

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

type ActivitySelection<'a> = (&'a str, &'a str, &'a str);

fn optional_string<'a>(action: &'a Value, key: &str) -> Result<&'a str, String> {
    action.get(key).map_or(Ok(""), |value| {
        value
            .as_str()
            .ok_or_else(|| format!("INVALID_INPUT: {key} must be a string"))
    })
}

fn exact_ack_ids<'a>(
    action: &'a Value,
    hub: &'a str,
) -> Result<HashSet<(&'a str, &'a str)>, String> {
    let missing = "INVALID_INPUT: A Hub and signal ID are required";
    if action.get("signal_id").is_some() {
        let id = optional_string(action, "signal_id")?;
        if hub.is_empty() || id.trim().is_empty() || action.get("signal_ids").is_some() {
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
                id.split_once(':')
            } else {
                Some((hub, id))
            };
            pair.filter(|(hub, id)| !hub.is_empty() && !id.trim().is_empty())
                .ok_or_else(|| missing.into())
        })
        .collect()
}

pub(super) struct ActivityScope {
    epoch: String,
    // None only until a daemon publishes its slots; an empty map admits no history.
    authorities: Option<HashMap<String, (String, String)>>,
    // Disabled profiles have no slot. Their endpoint and revision fence exact local ACKs only.
    disabled: HashMap<String, (String, Option<String>, String)>,
}

impl ActivityScope {
    pub(super) fn new() -> Self {
        Self {
            epoch: crate::support::random_uuid_v4(),
            authorities: None,
            disabled: HashMap::new(),
        }
    }

    pub(super) fn row_authority_is_current(&self, row: &Value) -> bool {
        let url = string(row, "hub_url");
        let principal = string(row, "principal_id");
        !url.is_empty()
            && !principal.is_empty()
            && self.authorities.as_ref().is_none_or(|map| {
                map.get(string(row, "hub"))
                    .is_some_and(|(endpoint, owner)| {
                        same_canonical_hub_endpoint(url, endpoint)
                            && principal_ids_equal(principal, owner)
                    })
            })
    }

    fn invalidate_activity_snapshots(&mut self) {
        self.epoch = crate::support::random_uuid_v4();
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
    signal_id: &str,
    mut visit: impl FnMut(Value) -> Result<(), String>,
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
        ",message,from_user,'You',from_host_name,'','human',target_user,target_title"
    };
    // Hub names are ASCII. Keep the picker exact and the search facet case-insensitive.
    let sql = format!("SELECT s.hub,s.signal_id,s.listener_id,s.seq,s.acknowledged_at_ms,l.harness AS target_harness,
            {ACTIVITY_ORIGIN},s.created_at,0 AS outbound,s.rowid AS activity_row_id{search}
        FROM local_signals s JOIN local_listeners l ON l.hub=s.hub AND l.listener_id=s.listener_id
        WHERE s.activity_hidden=0 AND (?1!='me' OR l.harness='human')
          AND (?1!='unread' OR (l.harness='human' AND s.acknowledged_at_ms IS NULL))
          AND (?2='' OR s.hub=?2) AND s.rowid<=?3 AND (?4='' OR s.signal_id=?4)
          AND (?6 IS NULL OR s.hub=?6 COLLATE NOCASE)
        UNION ALL SELECT hub,signal_id,listener_id,NULL,NULL,target_harness,hub_url,principal_id,NULL,NULL,NULL,created_at,1,id{sent_search}
        FROM local_outbound_activity WHERE ?1 NOT IN ('me','unread')
          AND (?2='' OR hub=?2) AND id<=?5 AND (?4='' OR signal_id=?4)
          AND (?6 IS NULL OR hub=?6 COLLATE NOCASE)
        ORDER BY created_at DESC,signal_id ASC,hub ASC");
    let args = [
        json!(filter),
        json!(hub),
        json!(ceiling.0),
        json!(signal_id),
        json!(ceiling.1),
        json!(facet),
    ];
    c.query_while(&sql, &args, |row| {
        let current = if row["outbound"] == 1 {
            scope.row_authority_is_current(&row)
        } else {
            joined_signal_is_current(&row)
        };
        if current && (query.is_empty() || matches_activity(&row, &query)) {
            visit(row)?;
        }
        Ok(true)
    })
}

fn activity_membership(filter: &str, hub: &str, query: &str) -> Sha256 {
    let mut digest = Sha256::new();
    digest.update(json!([filter, hub, query]).to_string());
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
    fn add(&mut self, scope: &ActivityScope, row: &Value, unread: bool) -> bool {
        if !scope.row_authority_is_current(row) {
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
        "seq":row["seq"], "hub_url":row["hub_url"], "principal_id":row["principal_id"]})
}

fn is_human_unread(row: &Value) -> bool {
    row["outbound"] != 1 && row["target_harness"] == "human" && row["acknowledged_at_ms"].is_null()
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
    }

    pub(in crate::core) fn query_activity_page(
        &self,
        filter: &str,
        hub: &str,
        query: &str,
        continuation: Option<(u64, &str)>,
    ) -> Result<ActivityPage, String> {
        let query = query.trim().to_lowercase();
        self.db.read(|c| {
            let scope = self.activity_scope()?;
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
            visit_activity(&scope, c, selection, ceiling, "", |row| {
                let is_unread = is_human_unread(&row);
                add_activity_member(&mut membership, &row);
                let eligible = protected.add(&scope, &row, is_unread);
                let name = string(&row, "hub");
                if eligible && !mark_read_hubs.contains(name) { mark_read_hubs.insert(name.to_owned()); }
                if protected.history.is_some() && !clear_history_hubs.contains(name) { clear_history_hubs.insert(name.to_owned()); }
                total += 1;
                unread += u64::from(is_unread);
                if total > offset && rows.len() < 80 {
                    // The outer statement pins the read snapshot while we fetch this page row.
                    let mut item = c.query(
                        if row["outbound"] == 1 {
                            "SELECT hub,signal_id,listener_id,hub_url,principal_id,from_user,from_host_name,
                                    target_public_id,target_harness,target_user,target_title,message,in_reply_to,created_at,1 AS outbound
                             FROM local_outbound_activity WHERE id=?"
                        } else {
                            "SELECT hub,signal_id,listener_id,hub_url,principal_id,from_user,from_host_name,
                                    from_harness,from_listener_id,from_title,from_about,message,in_reply_to,created_at,
                                    state,held_reason,acknowledged_at_ms FROM local_signals WHERE rowid=?"
                        },
                        std::slice::from_ref(&row["activity_row_id"]),
                    )?.pop().ok_or("STATE_ERROR: Activity row missing")?;
                    if is_unread {
                        if let Some(token) = scope.row_generation(&row) { item["row_generation"] = json!(token); }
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
            let snapshot = format!("{snapshot}:{:x}", membership.finalize());
            if continuation.is_some_and(|(_, token)| token != snapshot) {
                return Err("STALE_GENERATION: Activity page changed. Refresh the list.".into());
            }
            Ok(ActivityPage {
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
            })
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
        self.sync_activity_profiles(authorities, HashMap::new())
    }

    pub(in crate::core) fn sync_activity_profiles(
        &self,
        authorities: HashMap<String, (String, String)>,
        disabled: HashMap<String, (String, Option<String>, String)>,
    ) -> Result<(), String> {
        let mut scope = self.activity_scope()?;
        if scope.authorities.as_ref() != Some(&authorities) {
            scope.invalidate_activity_snapshots();
            scope.authorities = Some(authorities);
        }
        scope.disabled = disabled;
        Ok(())
    }
}

impl ActivityScope {
    fn row_generation(&self, row: &Value) -> Option<String> {
        // visit_activity already checked the retained listener's endpoint and principal.
        let revision = if self.row_authority_is_current(row) {
            ""
        } else {
            let (endpoint, principal, revision) = self.disabled.get(string(row, "hub"))?;
            if !same_canonical_hub_endpoint(string(row, "hub_url"), endpoint)
                || principal
                    .as_ref()
                    .is_some_and(|owner| !principal_ids_equal(string(row, "principal_id"), owner))
            {
                return None;
            }
            revision.as_str()
        };
        Some(hash(&format!(
            "{}:{revision}:{}",
            self.epoch,
            activity_identity(row)
        )))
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
    outbound: Vec<[Value; 4]>,
}

impl ActivityChanges {
    fn add(&mut self, row: &Value, unread: bool) {
        if row["outbound"] == 1 {
            self.outbound.push([
                row["hub"].clone(),
                row["signal_id"].clone(),
                row["hub_url"].clone(),
                row["principal_id"].clone(),
            ]);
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
                c.execute("DELETE FROM local_outbound_activity WHERE hub=? AND signal_id=? AND hub_url=? AND principal_id=?", &key)?;
            }
        }
        for ((hub, node), rows) in self.received {
            for (signal, unread) in rows {
                if unread {
                    acknowledged += usize::from(acknowledge_current(c, &signal, &channel)?);
                }
                if operation == ActivityBulk::ClearHistory {
                    c.execute(
                        "UPDATE local_signals SET activity_hidden=1 WHERE hub=? AND signal_id=? AND hub_url=? AND principal_id=?",
                        &[json!(hub), signal["signal_id"].clone(), signal["hub_url"].clone(), signal["principal_id"].clone()],
                    )?;
                }
            }
            reconcile_wake_retry(c, &hub, &node)?;
        }
        Ok(acknowledged)
    }
}

impl LocalState {
    pub(in crate::core) fn apply_protected_activity(
        &self,
        action: &Value,
        host_id: &str,
        operation: ActivityBulk,
    ) -> Result<(), String> {
        let required = |key| {
            action[key]
                .as_str()
                .ok_or_else(|| format!("INVALID_INPUT: {key} must be a string"))
        };
        let (filter, hub, query) = (required("filter")?, required("hub")?, required("query")?);
        if !matches!(filter, "all" | "me" | "unread")
            || ["signal_id", "signal_ids", "bulk", "ack_all"]
                .iter()
                .any(|key| action.get(key).is_some())
        {
            return Err(
                "INVALID_INPUT: Protected bulk Activity requires an exact view scope".into(),
            );
        }
        let query = query.trim().to_lowercase();
        let snapshot = required("activity_snapshot")?;
        self.db.transaction(|c| {
            let scope = self.activity_scope()?;
            let (ceiling, confirmed) = scope.validate_activity_snapshot(snapshot)?;
            let mut membership = ProtectedMembership::new(&scope.activity_snapshot(ceiling), (filter, hub, &query));
            let mut changes = ActivityChanges::default();
            let selected_filter = match operation {
                ActivityBulk::MarkRead => "unread",
                ActivityBulk::ClearHistory => filter,
            };
            visit_activity(&scope, c, (selected_filter, hub, &query), ceiling, "", |row| {
                let unread = is_human_unread(&row);
                let eligible = membership.add(&scope, &row, unread);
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
            changes.apply(c, host_id, operation).map(|_| ())
        })
    }

    pub(in crate::core) fn acknowledge_activity(
        &self,
        action: &Value,
        _default_filter: &str,
        host_id: &str,
        bulk: bool,
    ) -> Result<(), String> {
        let hub = optional_string(action, "hub")?;
        let query = optional_string(action, "query")?;
        let expected = action.get("expected_row_generation");
        if expected.is_some() && (bulk || !action["signal_id"].is_string()) {
            return Err("INVALID_INPUT: A row generation requires an exact signal".into());
        }
        let exact = if bulk {
            HashSet::new()
        } else {
            exact_ack_ids(action, hub)?
        };
        // All Activity filters have the same acknowledgment scope: unread human rows.
        let query = if bulk {
            query.trim().to_lowercase()
        } else {
            String::new()
        };
        // Legacy actions have no snapshot ceiling, but select the same unread rows.
        self.db.transaction(|c| {
            let mut changes = ActivityChanges::default();
            let scope = self.activity_scope()?;
            visit_activity(
                &scope,
                c,
                ("unread", hub, &query),
                (i64::MAX, i64::MAX),
                "",
                |row| {
                    if bulk || exact.contains(&(string(&row, "hub"), string(&row, "signal_id"))) {
                        if expected.is_some_and(|token| {
                            !scope
                                .row_generation(&row)
                                .is_some_and(|generation| *token == generation)
                        }) {
                            return Err("STALE_GENERATION: Activity message changed".into());
                        }
                        changes.add(&row, true);
                    }
                    Ok(())
                },
            )?;
            if expected.is_some() && changes.received.is_empty() {
                return Err("STALE_GENERATION: Activity message no longer unread".into());
            }
            changes
                .apply(c, host_id, ActivityBulk::MarkRead)
                .map(|_| ())
        })
    }
    pub(in crate::core) fn activity_message(
        &self,
        hub: &str,
        signal_id: &Value,
        snapshot: Option<&str>,
    ) -> Result<Value, String> {
        self.db.read(|db| {
            let scope = self.activity_scope()?;
            if let Some(snapshot) = snapshot {
                scope.validate_activity_snapshot(snapshot)?;
            }
            let key = [json!(hub), signal_id.clone()];
            let received = db.query(
                &format!("SELECT s.message,{ACTIVITY_ORIGIN} FROM local_signals s LEFT JOIN local_listeners l ON s.hub=l.hub AND s.listener_id=l.listener_id WHERE s.hub=? AND s.signal_id=? AND s.activity_hidden=0"),
                &key,
            )?.pop().filter(joined_signal_is_current);
            if let Some(row) = received {
                return Ok(row);
            }
            db.query("SELECT hub,hub_url,principal_id,message FROM local_outbound_activity WHERE hub=? AND signal_id=?", &key)?
                .pop()
                .filter(|row| scope.row_authority_is_current(row))
                .ok_or_else(|| "LISTENER_NOT_FOUND: Message no longer available".into())
        })
    }
    pub(in crate::core) fn clear_activity_history(
        &self,
        action: &Value,
        default_filter: &str,
        host_id: &str,
    ) -> Result<usize, String> {
        let hub = optional_string(action, "hub")?;
        let signal_id = optional_string(action, "signal_id")?;
        let bulk = action["bulk"] == true;
        if (bulk && action.get("signal_id").is_some())
            || (!bulk && (signal_id.trim().is_empty() || hub.is_empty()))
        {
            return Err("INVALID_INPUT: Specify bulk: true or an exact Hub and signal ID".into());
        }
        let query = optional_string(action, "query")?.trim().to_lowercase();
        let (filter, query) = if bulk {
            (
                action["filter"].as_str().unwrap_or(default_filter),
                query.as_str(),
            )
        } else {
            ("all", "")
        };
        let snapshot = optional_string(action, "activity_snapshot")?;
        self.db.transaction(|c| {
            let scope = self.activity_scope()?;
            let (ceiling, confirmed_membership) = scope.validate_activity_snapshot(snapshot)?;
            let mut membership = bulk.then(|| activity_membership(filter, hub, query));
            let mut changes = ActivityChanges::default();
            visit_activity(&scope, c, (filter, hub, query), ceiling, signal_id, |row| {
                if let Some(digest) = &mut membership {
                    add_activity_member(digest, &row);
                }
                changes.add(&row, is_human_unread(&row));
                Ok(())
            })?;
            if membership
                .is_some_and(|digest| format!("{:x}", digest.finalize()) != confirmed_membership)
            {
                return Err("STALE_GENERATION: Activity selection has changed".into());
            }
            changes.apply(c, host_id, ActivityBulk::ClearHistory)
        })
    }
}
