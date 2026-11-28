//! Activity persistence transitions; HTTP/UI callers only select operations and project results.
use super::*;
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

impl LocalState {
    pub(in crate::core) fn query_activity(
        &self,
        filter: &str,
        hub: &str,
        query: &str,
    ) -> Result<ActivityPage, String> {
        let predicate = " FROM local_signals s LEFT JOIN local_listeners l ON l.hub=s.hub AND l.listener_id=s.listener_id WHERE s.activity_hidden=0 AND (?1!='me' OR l.harness='human') AND (?1!='unread' OR s.acknowledged_at_ms IS NULL) AND (?2='' OR s.hub=?2) AND s.rowid<=?3";
        let query = query.trim().to_lowercase();
        self.db.read(|c| {
            let ceiling = c.query("SELECT COALESCE(MAX(rowid),0) AS ceiling FROM local_signals", &[])?[0]["ceiling"].as_i64().ok_or("STATE_ERROR: Invalid Activity ceiling")?;
            let snapshot = self.activity_snapshot(ceiling)?;
            let params = [json!(filter), json!(hub), json!(ceiling)];
            let mut rows = Vec::new();
            let (mut total, mut unread) = (0, 0);
            // Filter before pagination and counts; only retain the visible page.
            let search = if query.is_empty() { "" } else { ACTIVITY_SEARCH };
            c.query_while(&format!("SELECT s.hub,s.signal_id,s.listener_id,s.acknowledged_at_ms,l.harness AS target_harness,{ACTIVITY_ORIGIN}{search}{predicate} ORDER BY s.created_at DESC,s.signal_id ASC,s.hub ASC"), &params, |row| {
                if !joined_signal_is_current(&row) || (!query.is_empty() && !matches_activity(&row, &query)) { return Ok(true); }
                total += 1;
                unread += u64::from(row["acknowledged_at_ms"].is_null());
                if rows.len() < 80 {
                    // The outer statement pins the read snapshot while we fetch this page row.
                    rows.extend(c.query("SELECT * FROM local_signals WHERE hub=? AND signal_id=?", &[row["hub"].clone(), row["signal_id"].clone()])?);
                }
                Ok(true)
            })?;
            Ok(ActivityPage {rows, total, unread, snapshot})
        })
    }

    // Ordinary inserts allocate above MAX(rowid), even with a backdated created_at.
    // Purge can allow reuse, so the daemon invalidates ceilings before deleting rows.
    pub(in crate::core) fn invalidate_activity_snapshots(&self) -> Result<(), String> {
        *self
            .activity_epoch
            .lock()
            .map_err(|_| "Activity epoch lock poisoned")? = crate::plugins::random_uuid_v4();
        Ok(())
    }

    fn activity_snapshot(&self, ceiling: i64) -> Result<String, String> {
        let epoch = self
            .activity_epoch
            .lock()
            .map_err(|_| "Activity epoch lock poisoned")?;
        Ok(format!(
            "{ceiling}:{}",
            hash(&json!([*epoch, ceiling]).to_string())
        ))
    }

    fn activity_ceiling(&self, action: &Value) -> Result<i64, String> {
        let snapshot = optional_string(action, "activity_snapshot")?;
        let ceiling = snapshot
            .split_once(':')
            .and_then(|(rowid, _)| rowid.parse().ok())
            .ok_or("INVALID_INPUT: Activity snapshot is required")?;
        if snapshot != self.activity_snapshot(ceiling)? {
            return Err("STALE_GENERATION: Activity snapshot has expired".into());
        }
        Ok(ceiling)
    }

    pub(in crate::core) fn acknowledge_activity(
        &self,
        action: &Value,
        default_filter: &str,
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
        let (filter, query) = if bulk {
            (
                action["filter"].as_str().unwrap_or(default_filter),
                query.trim().to_lowercase(),
            )
        } else {
            ("all", String::new())
        };
        // Only a text search needs the payload. Finish the selection before
        // modifying any indexed unread state.
        let search = if query.is_empty() {
            ""
        } else {
            ACTIVITY_SEARCH
        };
        self.db.transaction(|c| {
            let mut groups = HashMap::<_,Vec<Value>>::new();
            c.query_each(&format!("SELECT s.hub,s.listener_id,s.signal_id,l.harness AS target_harness,{ACTIVITY_ORIGIN}{search} FROM local_signals s JOIN local_listeners l ON l.hub=s.hub AND l.listener_id=s.listener_id WHERE s.activity_hidden=0 AND s.acknowledged_at_ms IS NULL AND (?1='' OR s.hub=?1) AND (?2!='me' OR l.harness='human')"), &[json!(hub),json!(filter)], |row| {
                let hub = string(&row,"hub");
                let id = string(&row,"signal_id");
                if (bulk || exact.contains(&(hub,id))) && joined_signal_is_current(&row) && (query.is_empty() || matches_activity(&row,&query)) {
                    let node = string(&row,"listener_id");
                    groups.entry((hub.to_owned(),node.to_owned(),format!("{host_id}:{}",string(&row,"target_harness")))).or_default().push(row["signal_id"].clone());
                }
            })?;
            for ((hub,node,channel),selected) in groups {
                for id in selected { acknowledge_current(c,&hub,&node,&id,&channel)?; }
                reconcile_wake_retry(c,&hub,&node)?;
            }
            Ok(())
        })
    }
    pub(in crate::core) fn activity_message(
        &self,
        hub: &str,
        signal_id: &Value,
    ) -> Result<Value, String> {
        let row = self.db
            .query(
                "SELECT s.*,l.hub_url AS target_hub_url,l.principal_id AS target_principal_id,l.status AS target_status FROM local_signals s LEFT JOIN local_listeners l ON s.hub=l.hub AND s.listener_id=l.listener_id WHERE s.hub=? AND s.signal_id=?",
                &[json!(hub), signal_id.clone()],
            )?
            .into_iter()
            .next()
            .filter(crate::core::state::joined_signal_is_current)
            .ok_or("LISTENER_NOT_FOUND: Message no longer available")?;
        Ok(row)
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
        let search = if query.is_empty() {
            ""
        } else {
            ACTIVITY_SEARCH
        };
        self.db.transaction(|c| {
            let ceiling = self.activity_ceiling(action)?;
            let mut groups = HashMap::<_,Vec<_>>::new();
            c.query_each(&format!("SELECT s.hub,s.listener_id,s.signal_id,s.acknowledged_at_ms,l.harness AS target_harness,{ACTIVITY_ORIGIN}{search} FROM local_signals s LEFT JOIN local_listeners l ON l.hub=s.hub AND l.listener_id=s.listener_id WHERE s.activity_hidden=0 AND (?1='' OR s.hub=?1) AND (?2='' OR s.signal_id=?2) AND (?3!='me' OR l.harness='human') AND (?3!='unread' OR s.acknowledged_at_ms IS NULL) AND s.rowid<=?4"), &[json!(hub),json!(signal_id),json!(filter),json!(ceiling)],|row| {
                if joined_signal_is_current(&row) && (query.is_empty() || matches_activity(&row,query)) {
                    groups.entry((string(&row,"hub").to_owned(), string(&row,"listener_id").to_owned())).or_default().push((row["signal_id"].clone(), row["target_harness"] == "human" && row["acknowledged_at_ms"].is_null()));
                }
            })?;
            for ((hub,node), rows) in groups {
                for (id, ack) in rows {
                    if ack { acknowledge_current(c,&hub,&node,&id,&format!("{host_id}:human"))?; }
                    c.execute("UPDATE local_signals SET activity_hidden=1 WHERE hub=? AND signal_id=?", &[json!(hub),id])?;
                }
                reconcile_wake_retry(c, &hub, &node)?;
            }
            Ok(())
        })
    }
}
