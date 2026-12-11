//! Activity persistence transitions; HTTP/UI callers only select operations and project results.
use super::*;
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub(in crate::core) struct ActivityPage {
    pub rows: Vec<Value>,
    pub total: u64,
    pub unread: u64,
    pub snapshot: String,
}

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
}

impl ActivityScope {
    pub(super) fn new() -> Self {
        Self {
            epoch: crate::plugins::random_uuid_v4(),
            authorities: None,
        }
    }

    pub(super) fn outbound_is_current(&self, row: &Value) -> bool {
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
        self.epoch = crate::plugins::random_uuid_v4();
    }
}

fn visit_activity(
    scope: &ActivityScope,
    c: &Connection,
    (filter, hub, query): (&str, &str, &str),
    ceiling: (i64, i64),
    signal_id: &str,
    mut visit: impl FnMut(Value) -> Result<(), String>,
) -> Result<(), String> {
    let search = if query.is_empty() {
        ""
    } else {
        ACTIVITY_SEARCH
    };
    let sent_search = if query.is_empty() {
        ""
    } else {
        ",message,from_user,'You',from_host_name,'','human',target_user,target_title"
    };
    c.query_while(&format!("SELECT s.hub,s.signal_id,s.listener_id,s.seq,s.acknowledged_at_ms,l.harness AS target_harness,{ACTIVITY_ORIGIN},s.created_at,0 AS outbound{search} FROM local_signals s JOIN local_listeners l ON l.hub=s.hub AND l.listener_id=s.listener_id WHERE s.activity_hidden=0 AND (?1!='me' OR l.harness='human') AND (?1!='unread' OR (l.harness='human' AND s.acknowledged_at_ms IS NULL)) AND (?2='' OR s.hub=?2) AND s.rowid<=?3 AND (?4='' OR s.signal_id=?4)
        UNION ALL SELECT hub,signal_id,listener_id,NULL,NULL,target_harness,hub_url,principal_id,NULL,NULL,NULL,created_at,1{sent_search} FROM local_outbound_activity WHERE ?1 NOT IN ('me','unread') AND (?2='' OR hub=?2) AND id<=?5 AND (?4='' OR signal_id=?4)
        ORDER BY created_at DESC,signal_id ASC,hub ASC"), &[json!(filter),json!(hub),json!(ceiling.0),json!(signal_id),json!(ceiling.1)], |row| {
        let current = if row["outbound"] == 1 { scope.outbound_is_current(&row) } else { joined_signal_is_current(&row) };
        if current && (query.is_empty() || matches_activity(&row, query)) {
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

fn activity_signal_key(row: &Value) -> Value {
    json!({"hub":row["hub"], "listener_id":row["listener_id"], "signal_id":row["signal_id"],
        "seq":row["seq"], "hub_url":row["hub_url"], "principal_id":row["principal_id"]})
}

fn is_human_unread(row: &Value) -> bool {
    row["outbound"] != 1 && row["target_harness"] == "human" && row["acknowledged_at_ms"].is_null()
}

impl LocalState {
    pub(in crate::core) fn query_activity(
        &self,
        filter: &str,
        hub: &str,
        query: &str,
    ) -> Result<ActivityPage, String> {
        let query = query.trim().to_lowercase();
        self.db.read(|c| {
            let limits = c.query("SELECT (SELECT COALESCE(MAX(rowid),0) FROM local_signals) AS received,(SELECT COALESCE(MAX(id),0) FROM local_outbound_activity) AS sent", &[])?;
            let ceiling = (limits[0]["received"].as_i64().unwrap_or_default(), limits[0]["sent"].as_i64().unwrap_or_default());
            let scope = self.activity_scope()?;
            let snapshot = scope.activity_snapshot(ceiling);
            let mut membership = activity_membership(filter, hub, &query);
            let mut rows = Vec::new();
            let (mut total, mut unread) = (0, 0);
            // Bind the entire filtered membership, not just the displayed page.
            visit_activity(&scope, c, (filter, hub, &query), ceiling, "", |row| {
                add_activity_member(&mut membership, &row);
                total += 1;
                unread += u64::from(is_human_unread(&row));
                if rows.len() < 80 {
                    // The outer statement pins the read snapshot while we fetch this page row.
                    rows.extend(c.query(
                        if row["outbound"] == 1 { "SELECT *,1 AS outbound FROM local_outbound_activity WHERE hub=? AND signal_id=?" } else { "SELECT * FROM local_signals WHERE hub=? AND signal_id=?" },
                        &[row["hub"].clone(), row["signal_id"].clone()],
                    )?);
                }
                Ok(())
            })?;
            let snapshot = format!("{snapshot}:{:x}", membership.finalize());
            Ok(ActivityPage {
                rows,
                total,
                unread,
                snapshot,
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

    pub(in crate::core) fn sync_activity_authorities(
        &self,
        authorities: HashMap<String, (String, String)>,
    ) -> Result<(), String> {
        let mut scope = self.activity_scope()?;
        if scope.authorities.as_ref() != Some(&authorities) {
            scope.invalidate_activity_snapshots();
            scope.authorities = Some(authorities);
        }
        Ok(())
    }
}

impl ActivityScope {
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

impl LocalState {
    pub(in crate::core) fn acknowledge_activity(
        &self,
        action: &Value,
        _default_filter: &str,
        host_id: &str,
        bulk: bool,
    ) -> Result<(), String> {
        let hub = optional_string(action, "hub")?;
        let query = optional_string(action, "query")?;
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
        let channel = format!("{host_id}:human");
        // Only a text search needs the payload. Finish the selection before
        // modifying any indexed unread state.
        let search = if query.is_empty() {
            ""
        } else {
            ACTIVITY_SEARCH
        };
        self.db.transaction(|c| {
            let mut groups = HashMap::<_,Vec<Value>>::new();
            c.query_each(&format!("SELECT s.hub,s.listener_id,s.signal_id,s.seq,l.harness AS target_harness,{ACTIVITY_ORIGIN}{search} FROM local_signals s JOIN local_listeners l ON l.hub=s.hub AND l.listener_id=s.listener_id WHERE s.activity_hidden=0 AND s.acknowledged_at_ms IS NULL AND l.harness='human' AND (?1='' OR s.hub=?1)"), &[json!(hub)], |row| {
                let hub = string(&row,"hub");
                let id = string(&row,"signal_id");
                if (bulk || exact.contains(&(hub,id))) && joined_signal_is_current(&row) && (query.is_empty() || matches_activity(&row,&query)) {
                    let node = string(&row,"listener_id");
                    groups.entry((hub.to_owned(),node.to_owned())).or_default().push(activity_signal_key(&row));
                }
            })?;
            for ((hub,node),selected) in groups {
                for signal in selected { acknowledge_current(c,&signal,&channel)?; }
                reconcile_wake_retry(c,&hub,&node)?;
            }
            Ok(())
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
                "SELECT s.*,l.hub_url AS target_hub_url,l.principal_id AS target_principal_id,l.status AS target_status FROM local_signals s LEFT JOIN local_listeners l ON s.hub=l.hub AND s.listener_id=l.listener_id WHERE s.hub=? AND s.signal_id=? AND s.activity_hidden=0",
                &key,
            )?.pop().filter(joined_signal_is_current);
            if let Some(row) = received {
                return Ok(row);
            }
            db.query("SELECT *,1 AS outbound FROM local_outbound_activity WHERE hub=? AND signal_id=?", &key)?
                .pop()
                .filter(|row| scope.outbound_is_current(row))
                .ok_or_else(|| "LISTENER_NOT_FOUND: Message no longer available".into())
        })
    }
    pub(in crate::core) fn clear_activity_history(
        &self,
        action: &Value,
        default_filter: &str,
        host_id: &str,
    ) -> Result<(), String> {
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
            let mut groups = HashMap::<_, Vec<_>>::new();
            let mut outbound = Vec::new();
            visit_activity(&scope, c, (filter, hub, query), ceiling, signal_id, |row| {
                if let Some(digest) = &mut membership {
                    add_activity_member(digest, &row);
                }
                if row["outbound"] == 1 {
                    outbound.push([row["hub"].clone(),row["signal_id"].clone(),row["hub_url"].clone(),row["principal_id"].clone()]);
                    return Ok(());
                }
                let ack = is_human_unread(&row);
                groups
                    .entry((
                        string(&row, "hub").to_owned(),
                        string(&row, "listener_id").to_owned(),
                    ))
                    .or_default()
                    .push((activity_signal_key(&row), ack));
                Ok(())
            })?;
            if membership
                .is_some_and(|digest| format!("{:x}", digest.finalize()) != confirmed_membership)
            {
                return Err("STALE_GENERATION: Activity selection has changed".into());
            }
            for key in outbound {
                c.execute("DELETE FROM local_outbound_activity WHERE hub=? AND signal_id=? AND hub_url=? AND principal_id=?", &key)?;
            }
            let channel = format!("{host_id}:human");
            for ((hub, node), rows) in groups {
                for (signal, ack) in rows {
                    if ack {
                        acknowledge_current(c, &signal, &channel)?;
                    }
                    c.execute(
                        "UPDATE local_signals SET activity_hidden=1 WHERE hub=? AND signal_id=? AND hub_url=? AND principal_id=?",
                        &[json!(hub), signal["signal_id"].clone(), signal["hub_url"].clone(), signal["principal_id"].clone()],
                    )?;
                }
                reconcile_wake_retry(c, &hub, &node)?;
            }
            Ok(())
        })
    }
}
