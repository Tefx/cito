//! Hub invite review, profile edits, rename history and teardown.
use super::*;
use crate::core::config::PendingHubRename;
use crate::core::primitives::{
    valid_saved_hub_name, validate_hub_name, LOCAL_HUB_REQUIRED, LOCAL_HUB_URL,
};
use crate::support::{fsync_dir, AtomicWriteError};

const HUB_TABLES: &[&str] = &[
    "local_signals",
    "local_outbound_activity",
    "local_listeners",
    "pending_hub_acks",
    "pending_hub_detaches",
    "local_sent_idempotency",
    "wake_retries",
];

pub(super) fn edited_hub(action: &Value) -> Option<String> {
    if action["edit"] != true {
        return None;
    }
    action["original_name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            let name = string(action, "name").trim();
            if valid_saved_hub_name(name) {
                Some(name.to_owned())
            } else {
                resolve_explicit_hub_name(name)
            }
        })
}

pub(super) fn preview_hub_invite(
    action: &Value,
    raw: &Value,
    remote_default: bool,
    state_dir: &Path,
) -> Result<Value, String> {
    let text = string(action, "invite").trim();
    // A reviewed URL carries the same (possibly empty) changes as its confirmation.
    // A plain URL in Manual setup needs a name suggestion, not a join revision.
    let mut preview = if action.get("changes").is_some()
        || text.starts_with('{')
        || text
            .strip_prefix("cito")
            .is_some_and(|s| s.starts_with(char::is_whitespace))
    {
        // Filling a redacted token must not silently renew a stale review.
        if action.get("revision").is_some() && action["changes"].get("token").is_some() {
            let original = admit_invite_review(&json!({"invite":text}), raw)?;
            original.check_review(action, raw, state_dir)?;
        }
        let invite = admit_invite_review(action, raw)?;
        let mut preview = invite.summary(raw);
        let has_token = |profile: &Value| {
            profile["token"]
                .as_str()
                .is_some_and(crate::core::config::valid_hub_token)
        };
        preview["review"] = json!({
            "revision": invite.review_revision(raw, state_dir),
            "rejoin": invite.base.is_some(),
            "auth_mode_pinned": preview["auth_mode"] != "auto",
            "enabled": hub_enabled(&invite.draft),
            "has_saved_token": invite.base.is_some_and(has_token),
            "has_invite_token": has_token(&invite.patch),
        });
        for key in ["url", "user", "issuer", "clientId"] {
            if let Some(value) = invite.draft.get(key).filter(|value| !value.is_null()) {
                if !value.is_string() {
                    return Err(format!("INVALID_INPUT: Hub {key} must be a string"));
                }
                preview[key] = value.clone();
            }
        }
        preview["endpoint"] = json!(canonical_hub_endpoint(string(&invite.draft, "url"))?);
        preview["name"] = json!(invite.target);
        preview["redirect_port"] = invite.draft["redirectPort"].clone();
        preview["set_default"] = json!(!remote_default && invite.patch["set_default"] == true);
        preview
    } else {
        // Live URL typing and rename hints are not submitted joins.
        match canonical_hub_endpoint(text) {
            Ok(endpoint) => {
                let editing = action["original_name"].as_str().filter(|s| !s.is_empty());
                let name = available_hub_name(
                    None,
                    raw["hubs"].as_object(),
                    &json!(text),
                    editing.map_or(HubNameUse::Automatic, HubNameUse::Rename),
                );
                if endpoint == LOCAL_HUB_URL {
                    json!({"url":endpoint,"endpoint":endpoint,"resolved_name":name,"trust":"trusted","auth_mode":"none"})
                } else {
                    let trust = resolve_hub_trust(
                        raw["hubs"].get(editing.unwrap_or(&name)),
                        &endpoint,
                        None,
                    )?;
                    json!({"url":text,"endpoint":endpoint,"resolved_name":name,"trust":trust.as_str(),"auth_mode":"auto"})
                }
            }
            Err(_) => json!({"url":text,"endpoint":""}),
        }
    };
    let saved_url = action["original_name"]
        .as_str()
        .and_then(|name| raw["hubs"].get(name))
        .map(configured_hub_url);
    if let Some(comparison) = action.get("comparison_url") {
        let comparison = comparison
            .as_str()
            .ok_or("INVALID_INPUT: comparison_url must be a string")?;
        preview["same_endpoint"] = json!(same_canonical_hub_endpoint(
            comparison,
            string(&preview, "url")
        ));
    } else if let Some(saved_url) = saved_url {
        preview["same_endpoint"] = json!(same_canonical_hub_endpoint(
            saved_url,
            string(&preview, "url")
        ));
    }
    preview["has_enabled_remote_default"] = json!(remote_default);
    Ok(preview)
}

pub(super) fn apply_reviewed_endpoint_spelling(
    draft: &mut Value,
    url: &Value,
) -> Result<(), String> {
    let url = url
        .as_str()
        .ok_or("INVALID_INPUT: reviewed_url must be a string")?;
    let validated = crate::core::primitives::validate_nats_url(url)?;
    if !same_canonical_hub_endpoint(configured_hub_url(draft), validated.as_str()) {
        return Err("STALE_GENERATION: Hub destination changed. Review the invite for the new URL before joining.".into());
    }
    draft["url"] = json!(validated);
    Ok(())
}

pub(super) fn check_last_enabled_hub(raw: &Value, replaced: &str) -> Result<(), String> {
    let (_, hubs, _) = crate::core::config::try_normalize_existing_config(Some(&raw.to_string()))?;
    // Match CLI setup: reject a transition to zero, not a legacy pre-image
    // that already has no enabled Hub. Count the same implicit Hub as readers.
    if hubs.get(replaced).is_some_and(hub_enabled)
        && !hubs
            .iter()
            .any(|(name, hub)| name != replaced && hub_enabled(hub))
    {
        return Err("INVALID_INPUT: At least one Hub must remain enabled".into());
    }
    Ok(())
}

pub(super) fn set_profile_enabled(
    service: &DaemonService,
    raw: &mut Value,
    name: &str,
    enabled: bool,
) -> Result<(), String> {
    let hub = raw["hubs"][name]
        .as_object_mut()
        .ok_or("INVALID_INPUT: Hub must be an object")?;
    hub.insert("enabled".into(), json!(enabled));
    hub.remove("disabled");
    service.validate_endpoints(raw, Some(name))?;
    repair_default_hub(raw);
    Ok(())
}

// Resolve against the same snapshot that the locked write must still match.
pub(super) struct HubSaveTarget {
    pub(super) name: String,
    pub(super) original: Option<String>,
    reset_name: bool,
}

impl HubSaveTarget {
    pub(super) fn resolve(
        action: &Value,
        before: &Value,
        invited: Option<String>,
        replay: Option<&str>,
    ) -> Result<Self, String> {
        let original = edited_hub(action);
        if action["edit"] == true && original.is_none() {
            return Err("INVALID_INPUT: Unknown hub to edit".into());
        }
        let reset_requested = action["reset_name"] == true && original.is_some();
        let reset_name = reset_requested
            && original.as_ref().is_some_and(|old| {
                old != "local"
                    && (replay.is_some()
                        || configured_hub_url(&before["hubs"][old]) != LOCAL_HUB_URL)
            });
        let requested = string(action, "name").trim();
        let cfg = &action["config"];
        let name = if let Some(invited) = invited {
            invited
        } else if !reset_requested
            && (original.is_some() || action["name_explicit"] == true)
            && !requested.is_empty()
        {
            if original.as_deref() == Some(requested)
                && valid_saved_hub_name(requested)
                && before["hubs"][requested].is_object()
            {
                requested.to_owned()
            } else {
                resolve_explicit_hub_name(requested).ok_or("INVALID_INPUT: Invalid hub name")?
            }
        } else if let Some(replay) = replay {
            replay.to_owned()
        } else if let Some(old) = original.as_ref().filter(|_| !reset_name) {
            old.clone()
        } else {
            available_hub_name(
                cfg["discovered_name"].as_str().map(str::to_owned),
                before["hubs"].as_object(),
                &cfg["url"],
                original
                    .as_deref()
                    .map_or(HubNameUse::Automatic, HubNameUse::Rename),
            )
        };
        if name == "local" && cfg["url"] != LOCAL_HUB_URL {
            return Err(format!("INVALID_INPUT: {LOCAL_HUB_REQUIRED}"));
        }
        Ok(Self {
            name,
            original,
            reset_name,
        })
    }
}

pub(super) fn save_hub_base(
    service: &DaemonService,
    before: &Value,
    action: &Value,
    replay: &mut Option<String>,
    rejoin: &mut Option<String>,
) -> Result<Value, String> {
    let check_endpoint = |profile: &Value| -> Result<(), String> {
        let current = configured_hub_url(profile);
        for expected in [&action["expected_url"], &action["config"]["expected_url"]] {
            if expected.is_null() {
                continue;
            }
            let expected = expected
                .as_str()
                .ok_or("INVALID_INPUT: expected_url must be a string")?;
            if !(expected == current || same_canonical_hub_endpoint(expected, current)) {
                return Err(
                    "INVALID_INPUT: Hub URL changed while editing; reopen and confirm".into(),
                );
            }
        }
        Ok(())
    };
    let checked = |base: &Value| {
        check_endpoint(base)?;
        Ok(base.clone())
    };
    let hubs = &before["hubs"];
    let Some(original) = edited_hub(action) else {
        let mut patch = action
            .get("config")
            .filter(|v| v.is_object())
            .unwrap_or(action)
            .clone();
        crate::core::config::canonicalize_hub_aliases(&mut patch);
        let url = configured_hub_url(&patch);
        if url != LOCAL_HUB_URL && patch["url"].is_string() {
            *rejoin = if action["name_explicit"] == true {
                resolve_explicit_hub_name(string(action, "name")).filter(|name| {
                    hubs.get(name).is_some_and(|profile| {
                        same_canonical_hub_endpoint(configured_hub_url(profile), url)
                    })
                })
            } else {
                crate::core::config::unique_hub_at_endpoint(hubs.as_object(), &patch)?
                    .map(str::to_owned)
            };
        }
        return checked(rejoin.as_ref().map_or(&Value::Null, |name| &hubs[name]));
    };
    service.check_profile_generation(action, before, &original)?;
    if let Some(source) = hubs.get(&original) {
        return checked(source);
    }
    if original == "local" {
        return checked(&json!({"url":LOCAL_HUB_URL}));
    }

    // The rename pre-image, not a profile guessed from its endpoint, supplies
    // the base for replaying a partial patch against a missing source.
    let unknown = "INVALID_INPUT: Unknown hub to edit";
    let receipt = service
        .state
        .db
        .query(
            "SELECT target_hub, source_config FROM local_hub_aliases
         WHERE alias=? AND target_hub IS NOT NULL AND source_config <> 'null' LIMIT 1",
            &[json!(original)],
        )?
        .pop()
        .ok_or(unknown)?;
    let target = receipt["target_hub"].as_str().ok_or(unknown)?;
    let saved: Value = serde_json::from_str(receipt["source_config"].as_str().ok_or(unknown)?)
        .map_err(|_| unknown)?;
    if saved["reset_name"] != (action["reset_name"] == true)
        || !hubs.get(target).is_some_and(Value::is_object)
    {
        return Err(unknown.into());
    }
    check_endpoint(&hubs[target])?;
    *replay = Some(target.to_owned());
    checked(&saved["profile"])
}

pub(in crate::core::daemon) fn prune_hub_aliases(
    db: &Connection,
    remaining: &Map<String, Value>,
    default_hub: &str,
) -> Result<(), String> {
    let mut effective = remaining.get(default_hub).cloned();
    if let Some(profile) = &mut effective {
        apply_hub_url_override(default_hub, default_hub, profile)?;
    }
    let raw_urls: HashSet<_> = remaining
        .values()
        .chain(&effective)
        .map(configured_hub_url)
        .collect();
    let endpoints: HashSet<_> = raw_urls
        .iter()
        .filter_map(|url| canonical_hub_endpoint(url).ok())
        .collect();
    for row in db.query(
        "SELECT hub_url, alias, route_url, target_hub FROM local_hub_aliases",
        &[],
    )? {
        let retained = row["target_hub"]
            .as_str()
            .is_some_and(|target| remaining.contains_key(target))
            || ["hub_url", "route_url"].into_iter().any(|key| {
                let raw = string(&row, key);
                row["route_url"] != ""
                    && (raw_urls.contains(raw)
                        || canonical_hub_endpoint(raw)
                            .is_ok_and(|endpoint| endpoints.contains(&endpoint)))
            });
        if !retained {
            db.execute(
                "DELETE FROM local_hub_aliases WHERE hub_url=? AND alias=?",
                &[row["hub_url"].clone(), row["alias"].clone()],
            )?;
        }
    }
    Ok(())
}

// A configured spelling takes precedence without removing another profile's history.
pub(in crate::core::daemon) fn retire_reused_aliases(
    db: &Connection,
    original: &str,
    name: &str,
) -> Result<(), String> {
    let args = [json!(original), json!(name)];
    db.execute("DELETE FROM local_hub_aliases WHERE target_hub=?1 AND alias=?2 AND route_url IN ('','repointed')", &args)?;
    db.execute("UPDATE local_hub_aliases SET target_hub=NULL, source_config=NULL WHERE target_hub=?1 AND alias=?2", &args)?;
    db.execute("UPDATE local_hub_aliases SET route_url='', source_config='null'
        WHERE alias IN (?1,?2) AND target_hub<>?1 AND (route_url<>'' OR source_config IS NOT 'null')", &args)?;
    Ok(())
}

pub(in crate::core::daemon) fn remove_hub_alias_owner(
    db: &Connection,
    hub: &str,
) -> Result<(), String> {
    db.execute("DELETE FROM local_hub_aliases WHERE (target_hub=?1 OR (alias=?1 AND target_hub IS NULL)) AND route_url IN ('','repointed')", &[json!(hub)])?;
    db.execute("UPDATE local_hub_aliases SET target_hub=NULL, source_config=NULL WHERE target_hub=?1 OR (alias=?1 AND target_hub IS NULL)", &[json!(hub)])?;
    Ok(())
}

pub(super) fn remove_hub<S: std::borrow::BorrowMut<DaemonService>>(
    owner: &Mutex<S>,
    action: &Value,
    ui: Option<u64>,
) -> Result<Value, String> {
    let hub = action_hub(action)?;
    if hub == "local" {
        return Err("INVALID_INPUT: Cannot remove the local hub".into());
    }
    let (access, ingress, before) = {
        let mut guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
        let s = (*guard).borrow_mut();
        s.check_action(ui)?;
        let raw = s.raw_config()?;
        s.check_profile_generation(action, &raw, hub)?;
        (s.access.clone(), s.companion.generation, raw)
    };
    let path = &access.config.config_path;
    let target = crate::support::publication_target(path)?;
    let (publication, expected) = if let Some(backup) = action.get("removed_from") {
        let backup = backup
            .as_str()
            .filter(|path| {
                target
                    .to_str()
                    .and_then(|p| path.strip_prefix(p))
                    .is_some_and(|suffix| {
                        suffix.starts_with(".bak.") && crate::support::owned_sidecar(suffix)
                    })
            })
            .ok_or("INVALID_INPUT: Invalid Hub removal backup")?;
        let backup = Path::new(backup);
        if backup.is_symlink()
            || !configured_hubs(&ConfigSnapshot::read(backup)?)?.contains_key(hub)
        {
            return Err("NOT_FOUND: Unknown hub".into());
        }
        // The CLI already published this removal. Also support backup-only
        // older CLIs, while pinning the generation we observed at ingress.
        (Ok(()), removal_generation(&before, hub)?.map(str::to_owned))
    } else {
        let next = crate::support::try_random_hex(16)?;
        let publication = publish_profile_edit(
            owner,
            path,
            &target,
            |check| {
                HubAccess::mutate_config_locked(
                    &target,
                    |raw| {
                        if !unchanged_since_discovery(&before, raw) {
                            return Err(STALE_HUB.into());
                        }
                        if raw["hubs"].get(hub).is_none() {
                            return Err("NOT_FOUND: Unknown hub".into());
                        }
                        check_last_enabled_hub(raw, hub)?;
                        raw["hubs"]
                            .as_object_mut()
                            .ok_or("Invalid Hubs")?
                            .remove(hub);
                        if let Some(order) = raw.get_mut("hub_order").and_then(Value::as_array_mut)
                        {
                            order.retain(|entry| entry.as_str() != Some(hub));
                        }
                        let pending = raw
                            .as_object_mut()
                            .ok_or("Expected config object")?
                            .entry(ConfigSnapshot::PENDING_HUB_REMOVALS)
                            .or_insert_with(|| json!({}));
                        pending
                            .as_object_mut()
                            .ok_or("Invalid pending Hub removals")?
                            .insert(hub.into(), json!(next));
                        repair_default_hub(raw);
                        Ok(())
                    },
                    |target, bytes| HubAccess::publish_config(target, bytes, |_| check()),
                )
            },
            |s| {
                s.check_action(
                    ui.or_else(|| action.get("expected_profile_generation").map(|_| ingress)),
                )?;
                s.check_profile_generation(action, &before, hub)
            },
        )?;
        (publication, Some(next))
    };
    super::settle_publication(publication, || {
        // A later setup may have reused the name. Pin the current file through
        // teardown and never wait for service under a config publication lock.
        let cleanup = crate::core::config::with_config_lock(&target, || {
            let mut guard = owner.try_lock().map_err(|_| "Hub cleanup deferred")?;
            let s = (*guard).borrow_mut();
            s.check_action(None)?;
            let snapshot = ConfigSnapshot::read(path)?;
            s.reconcile_hub_removal_locked(&snapshot, &target, hub, expected.as_deref())
        });
        let reload = (*owner.lock().map_err(|_| "Daemon lock poisoned")?)
            .borrow_mut()
            .reload_current();
        match (cleanup, reload) {
            (Ok(()), result) | (result, Ok(())) => result,
            (Err(cleanup), Err(reload)) => Err(format!("{cleanup}; {reload}")),
        }
    })
}

pub(super) fn removal_generation<'a>(raw: &'a Value, hub: &str) -> Result<Option<&'a str>, String> {
    let Some(marker) = raw.get(ConfigSnapshot::PENDING_HUB_REMOVALS) else {
        return Ok(None);
    };
    marker
        .as_object()
        .ok_or("Invalid pending Hub removals")?
        .get(hub)
        .map(|generation| {
            generation
                .as_str()
                .filter(|generation| {
                    generation.len() == 32
                        && generation
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                })
                .ok_or_else(|| "Invalid pending Hub removal generation".into())
        })
        .transpose()
}

fn removal_inventory(
    snapshot: &ConfigSnapshot,
    path: &Path,
    target: &Path,
    hub: &str,
) -> Result<(String, Map<String, Value>), String> {
    snapshot.check_current(path)?;
    let (default, remaining, _) = snapshot.normalized()?;
    let raw = snapshot.raw_config()?;
    if crate::support::publication_target(path)? != target
        || remaining.contains_key(hub)
        || crate::core::config::pending_hub_rename(
            raw.as_object().ok_or("Expected config object")?,
        )?
        .is_some_and(|intent| intent.from == hub)
    {
        return Err("STALE_GENERATION: Hub changed after removal".into());
    }
    let default = std::env::var("CITO_HUB")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .unwrap_or(default);
    Ok((default, remaining))
}

fn aliases_at_endpoint(db: &Connection, alias: &str, url: &str) -> Result<Vec<Value>, String> {
    let mut rows = db.query(
        "SELECT hub_url,target_hub FROM local_hub_aliases WHERE alias=? ORDER BY hub_url",
        &[json!(alias)],
    )?;
    rows.retain(|row| same_canonical_hub_endpoint(string(row, "hub_url"), url));
    Ok(rows)
}

// Keep legacy route bytes in their own rows, without qualifier ownership.
// JSON null marks tombstones without a rename receipt; SQL NULL with an empty
// route would make the released schema backfill an endpoint into route_url.
pub(in crate::core::daemon) fn repoint_hub_aliases(
    db: &Connection,
    original: &str,
    name: &str,
    url: &str,
) -> Result<(), String> {
    for row in db.query(
        "SELECT hub_url,alias,route_url FROM local_hub_aliases WHERE target_hub=? AND alias<>?",
        &[json!(original), json!(name)],
    )? {
        let raw = string(&row, "hub_url");
        let alias = string(&row, "alias");
        let key = [json!(raw), json!(alias)];
        if same_canonical_hub_endpoint(raw, url) {
            if original != name {
                db.execute(
                    "UPDATE local_hub_aliases SET target_hub=?3 WHERE hub_url=?1 AND alias=?2",
                    &[json!(raw), json!(alias), json!(name)],
                )?;
            }
            continue;
        }
        let destination = aliases_at_endpoint(db, alias, url)?;
        if destination
            .iter()
            .filter_map(|row| row["target_hub"].as_str())
            .any(|owner| owner != original && owner != name)
        {
            // A third owner blocks the move across every spelling of this endpoint.
            db.execute("UPDATE local_hub_aliases SET route_url='',target_hub=?3,source_config='null' WHERE hub_url=?1 AND alias=?2", &[json!(raw), json!(alias), json!(name)])?;
            continue;
        }
        if !destination.iter().any(|row| row["target_hub"].is_string()) {
            let key_url = destination
                .first()
                .map_or(url, |row| string(row, "hub_url"));
            db.execute("INSERT INTO local_hub_aliases(hub_url,alias,route_url,target_hub,source_config) VALUES(?,?,'',?,'null')
                ON CONFLICT(hub_url,alias) DO UPDATE SET route_url='',target_hub=excluded.target_hub,source_config='null'", &[json!(key_url), json!(alias), json!(name)])?;
        }
        if matches!(string(&row, "route_url"), "" | "repointed") {
            db.execute(
                "DELETE FROM local_hub_aliases WHERE hub_url=? AND alias=?",
                &key,
            )?;
        } else {
            db.execute("UPDATE local_hub_aliases SET target_hub=NULL,source_config=NULL WHERE hub_url=? AND alias=?", &key)?;
        }
    }
    Ok(())
}

pub(super) enum HubSave {
    Durable { maintenance: Result<(), String> },
    Unverified(AtomicWriteError),
    Superseded(String),
}

pub(super) struct PreparedHubSave {
    candidate: Value,
    saved_config: Value,
    before_profile: Option<Value>,
    after: Option<(String, Map<String, Value>, Option<Value>)>,
    rename: Option<PendingHubRename>,
    policy: Option<(crate::core::transport::HubClient, bool)>,
}

impl PreparedHubSave {
    pub(super) fn publish(
        &self,
        access: &HubAccess,
        config_target: &Path,
        target: &HubSaveTarget,
        before: &Value,
        review: Option<&Value>,
        validate: impl FnOnce() -> Result<(), String>,
    ) -> Result<Result<(), AtomicWriteError>, String> {
        HubAccess::mutate_config_locked(
            config_target,
            |raw| {
                if !unchanged_since_discovery(before, raw) {
                    return Err(
                        "INVALID_INPUT: Configuration changed during discovery; retry".into(),
                    );
                }
                let journal = raw.get(ConfigSnapshot::PENDING_HUB_REMOVALS).cloned();
                *raw = self.candidate.clone();
                let fields = raw.as_object_mut().ok_or("Expected config object")?;
                if let Some(journal) = journal {
                    fields.insert(ConfigSnapshot::PENDING_HUB_REMOVALS.into(), journal);
                } else {
                    fields.remove(ConfigSnapshot::PENDING_HUB_REMOVALS);
                }
                Ok(())
            },
            |path, bytes| {
                HubAccess::publish_config(path, bytes, |_| {
                    validate()?;
                    if self.rename.is_some() {
                        let token =
                            crate::core::login::cache_path(&access.config.state_dir, &target.name)?;
                        match fs::symlink_metadata(token) {
                            Ok(_) => {
                                return Err(
                                    "INVALID_INPUT: Destination Hub credentials already exist"
                                        .into(),
                                )
                            }
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                            Err(error) => return Err(error.to_string()),
                        }
                    }
                    // The config lock still pins the pre-edit account, not the proposed access mode.
                    if let Some(intent) = review {
                        let invite = admit_invite_review(intent, before)?;
                        if invite.oidc_target().is_some() {
                            invite.check_review(intent, before, &access.config.state_dir)?;
                        }
                    }
                    if let Some((slot, enabled)) = &self.policy {
                        slot.check_current()?;
                        access.queue_device_policy(slot, *enabled)?;
                    }
                    Ok(())
                })
            },
        )
    }
}

impl DaemonService {
    pub(super) fn validate_endpoints(
        &self,
        raw: &Value,
        edited: Option<&str>,
    ) -> Result<(), String> {
        let address = self.host.server.as_ref().map(|server| server.address);
        super::super::host_hub::validate_hub_endpoints_with(raw, edited, |url| {
            super::super::host_server::own_host(&self.host.checks, url, address)
        })
    }

    fn teardown_hub_runtime(&mut self, hub: &str) -> Result<(), String> {
        if self.companion.active_settings_hub.as_deref() == Some(hub) {
            self.companion.active_settings_hub = None;
        }
        self.cancel_hub_interaction(hub);
        self.remove_slot(hub)?;
        self.stop_hub_recovery(hub);
        self.clear_hub_error(hub);
        Ok(())
    }

    /// Reload can observe a removal from a file edit. Pin the fresh file
    /// before deleting state, without waiting behind a config writer.
    pub(in crate::core::daemon) fn purge_hub_state(
        &mut self,
        hub: &str,
        remaining: &Map<String, Value>,
        default_hub: &str,
    ) -> Result<(), String> {
        let path = self.config.config_path.clone();
        let target = crate::support::publication_target(&path)?;
        let deadline = Instant::now() + Duration::from_millis(10);
        crate::core::config::with_config_lock_cancellable(
            &target,
            || {
                if Instant::now() >= deadline {
                    return Err("UNAVAILABLE: Hub removal is waiting for the config lock".into());
                }
                Ok(())
            },
            || {
                let snapshot = ConfigSnapshot::read(&path)?;
                let raw = snapshot.raw_config()?;
                let (current_default, current) = removal_inventory(&snapshot, &path, &target, hub)?;
                // Journaled removals belong to the reconciler, including retries
                // after startup. Reload need only revoke the old live authority.
                if removal_generation(&raw, hub)?.is_some() {
                    self.teardown_hub_runtime(hub)?;
                    self.hub_workers.hubs.remove(hub);
                    return Ok(());
                }
                if &current != remaining || current_default != default_hub {
                    return Err(STALE_HUB.into());
                }
                self.purge_hub_state_locked(hub, remaining, default_hub)
            },
        )
    }

    pub(super) fn reconcile_hub_removal_locked(
        &mut self,
        snapshot: &ConfigSnapshot,
        target: &Path,
        hub: &str,
        expected: Option<&str>,
    ) -> Result<(), String> {
        let path = self.config.config_path.clone();
        let (default, remaining) = removal_inventory(snapshot, &path, target, hub)?;
        if removal_generation(&snapshot.raw_config()?, hub)? != expected {
            return Err("STALE_GENERATION: Hub removal generation changed".into());
        }
        if expected.is_some() {
            fsync_dir(target.parent().ok_or("Missing config directory")?)
                .map_err(|e| format!("Cannot sync Hub removal journal: {e}"))?;
        }
        self.purge_hub_state_locked(hub, &remaining, &default)?;
        if let Some(generation) = expected {
            fsync_dir(&self.config.state_dir)
                .map_err(|e| format!("Cannot sync Hub credential directory: {e}"))?;
            snapshot.complete_hub_removal_locked(&path, target, hub, generation)?;
        }
        Ok(())
    }

    fn purge_hub_state_locked(
        &mut self,
        hub: &str,
        remaining: &Map<String, Value>,
        default_hub: &str,
    ) -> Result<(), String> {
        let token = crate::core::login::cache_path(&self.config.state_dir, hub)?;
        self.teardown_hub_runtime(hub)?;
        self.state.db.transaction(|db| {
            self.state.invalidate_activity_snapshots()?;
            for table in HUB_TABLES {
                db.execute(&format!("DELETE FROM {table} WHERE hub=?"), &[json!(hub)])?;
            }
            remove_hub_alias_owner(db, hub)?;
            prune_hub_aliases(db, remaining, default_hub)
        })?;
        self.hub_workers.hubs.remove(hub);
        // APFS may resolve a lowercase lookup to another Hub's unmigrated
        // legacy credential. Only the actual directory spelling proves ownership.
        let _publication = crate::core::login::ACCOUNT_PUBLICATION
            .lock()
            .map_err(|_| "Login lock poisoned")?;
        for entry in fs::read_dir(&self.config.state_dir).map_err(|e| e.to_string())? {
            let path = entry.map_err(|e| e.to_string())?.path();
            if path == token {
                return crate::core::update_work::if_present(fs::remove_file(path));
            }
        }
        Ok(())
    }

    pub(super) fn prepare_hub_save(
        &self,
        action: &Value,
        target: &HubSaveTarget,
        replay_destination: Option<&str>,
        before: &Value,
        trust_choice: Option<&Value>,
    ) -> Result<PreparedHubSave, String> {
        let editing = target.original.is_some();
        let original = target.original.clone().unwrap_or_default();
        let reset_name = target.reset_name;
        let mut cfg = action["config"].clone();
        let source_profile = before["hubs"][&original].clone();
        let before_profile = self.normalized_hub_profile(before, &original)?;
        let before_effective = before_profile
            .as_ref()
            .and_then(|profile| profile["url"].as_str().map(str::to_owned));
        let canonical_endpoint =
            |url: Option<&str>| url.and_then(|url| canonical_hub_endpoint(url).ok());
        let before_endpoint = canonical_endpoint(before_effective.as_deref());
        let mut saved_config = Value::Null;
        let mut after = None;
        // Endpoint validation can block in DNS. Prepare against the captured
        // pre-image without holding either credential publication fence.
        let prepare = |v: &mut Value| -> Result<(), String> {
            // Materialize the implicit local Hub before saving/editing a
            // first explicit Hub, so first-run edits cannot discard it.
            if v["hubs"].is_null()
                || (original == "local" && before_profile.is_some() && source_profile.is_null())
            {
                v["hubs"]["local"] = json!({"url":LOCAL_HUB_URL});
            }
            let hubs = v["hubs"]
                .as_object()
                .ok_or("INVALID_INPUT: Hubs must be an object")?;
            let source_exists = hubs.get(&original).is_some_and(Value::is_object);
            let name = target.name.clone();
            let retaining_saved = source_exists && editing && name == original;
            if !(validate_hub_name(&name) || retaining_saved && valid_saved_hub_name(&name)) {
                return Err("INVALID_INPUT: Invalid hub name".into());
            }
            if editing && original == "local" && name != "local" {
                return Err("INVALID_INPUT: Cannot rename the local hub".into());
            }
            if cfg["user"].is_null() {
                if let Some(m) = cfg.as_object_mut() {
                    m.remove("user");
                }
            }
            let set_default = action["set_default"]
                .as_bool()
                .or_else(|| cfg["set_default"].as_bool())
                .unwrap_or(false);
            let enabled = hub_enabled(&cfg);
            if let Some(m) = cfg.as_object_mut() {
                if m.remove("disabled").is_some() {
                    m.insert("enabled".to_string(), json!(enabled));
                }
                for k in [
                    "op",
                    "name",
                    "hub",
                    "set_default",
                    "edit",
                    "original_name",
                    "reset_name",
                    "name_explicit",
                    "discovered_name",
                    "request_id",
                    "expected_url",
                    "expected_profile_generation",
                    "expected_name",
                    "trust_url",
                    "token_url",
                    "rediscover_auth",
                    "reviewed_url",
                ] {
                    m.remove(k);
                }
            }
            let destination = string(&cfg, "url").to_owned();
            let saved = if editing && source_exists {
                hubs.get(&original)
            } else {
                hubs.get(&name)
            };
            cfg["trust"] = json!(resolve_hub_trust(saved, &destination, trust_choice)?.as_str());
            if editing && !source_exists {
                let default_matches = !set_default || v["default_hub"] == name;
                if replay_destination == Some(name.as_str())
                    && original != name
                    && hubs
                        .get(&name)
                        .is_some_and(|saved| same_effective_hub_config(saved, &cfg))
                    && default_matches
                {
                    // Reject a replay if retained source rows indicate an unresolved move.
                    for table in HUB_TABLES {
                        if !self
                            .state
                            .db
                            .query(
                                &format!("SELECT 1 FROM {table} WHERE hub=? LIMIT 1"),
                                &[json!(original)],
                            )?
                            .is_empty()
                        {
                            return Err("INVALID_INPUT: Source Hub rename is not settled".into());
                        }
                    }
                    return Ok(());
                }
                return Err("INVALID_INPUT: Unknown hub to edit".into());
            }
            if (!editing && name == "local")
                || hubs.iter().any(|(other, existing)| {
                    other.eq_ignore_ascii_case(&name)
                        && if editing {
                            other != &original
                        } else {
                            other != &name
                                || !same_canonical_hub_endpoint(
                                    configured_hub_url(existing),
                                    &destination,
                                )
                        }
                })
            {
                return Err("INVALID_INPUT: Hub name already exists".into());
            }
            if !enabled {
                check_last_enabled_hub(v, if editing { &original } else { &name })?;
            }
            if editing && original != name {
                for table in HUB_TABLES {
                    if !self
                        .state
                        .db
                        .query(
                            &format!("SELECT 1 FROM {table} WHERE hub=? LIMIT 1"),
                            &[json!(name)],
                        )?
                        .is_empty()
                    {
                        return Err(
                            "INVALID_INPUT: Destination Hub name has retained local data".into(),
                        );
                    }
                }
                if let Some(h) = v["hubs"].as_object_mut() {
                    h.remove(&original);
                }
                if let Some(order) = v.get_mut("hub_order").and_then(Value::as_array_mut) {
                    // The destination was not configured, so ignore any stale entry for it.
                    order.retain(|entry| entry.as_str() != Some(name.as_str()));
                    for entry in order.iter_mut() {
                        if entry.as_str() == Some(original.as_str()) {
                            *entry = json!(name);
                        }
                    }
                }
                let default = v
                    .get("default_hub")
                    .or_else(|| v.get("defaultHub"))
                    .and_then(Value::as_str);
                if default == Some(original.as_str()) {
                    v["default_hub"] = json!(name);
                    if let Some(m) = v.as_object_mut() {
                        m.remove("defaultHub");
                    }
                }
            }
            saved_config = cfg.clone();
            v["hubs"][&name] = cfg;
            if set_default {
                v["default_hub"] = json!(name);
                if let Some(m) = v.as_object_mut() {
                    m.remove("defaultHub");
                }
            }
            self.validate_endpoints(v, Some(&name))?;
            repair_default_hub(v);
            if editing {
                let (default, hubs, _) =
                    crate::core::config::try_normalize_existing_config(Some(&v.to_string()))?;
                let after_default_hub = std::env::var("CITO_HUB")
                    .ok()
                    .filter(|hub| !hub.trim().is_empty())
                    .unwrap_or(default);
                let after_effective = hubs
                    .get(&name)
                    .map(|profile| {
                        let mut after_profile = profile.clone();
                        apply_hub_url_override(&name, &after_default_hub, &mut after_profile)?;
                        Ok::<_, String>(after_profile)
                    })
                    .transpose()?;
                after = Some((after_default_hub, hubs, after_effective));
            }
            Ok(())
        };
        let mut candidate = before.clone();
        prepare(&mut candidate)?;
        let rename = if editing && original != target.name && source_profile.is_object() {
            let url = configured_hub_url(&saved_config);
            if self
                .state
                .db
                .read(|db| aliases_at_endpoint(db, &original, url))?
                .iter()
                .any(|row| {
                    row["target_hub"]
                        .as_str()
                        .is_some_and(|owner| owner != target.name)
                })
            {
                return Err(
                    "INVALID_INPUT: Another Hub owns this historical name at the destination"
                        .into(),
                );
            }
            let after_url = after
                .as_ref()
                .and_then(|(_, _, profile)| profile.as_ref())
                .map(configured_hub_url);
            let route_url = before_effective
                .as_ref()
                .filter(|_| {
                    before_endpoint.is_some() && before_endpoint == canonical_endpoint(after_url)
                })
                .cloned()
                .unwrap_or_default();
            let intent = PendingHubRename {
                from: original.clone(),
                to: target.name.clone(),
                source_profile: source_profile.clone(),
                reset_name,
                route_url,
            };
            candidate["pending_hub_rename"] = intent.to_value();
            Some(intent)
        } else {
            None
        };
        let policy_slot = self
            .slots
            .get(if editing { &original } else { &target.name });
        let policy = if let Some(slot) = policy_slot {
            self.normalized_hub_profile(&candidate, &target.name)?
                .filter(|profile| {
                    same_profile_authority(&slot.config, profile)
                        && slot.config["user"]
                            .as_str()
                            .unwrap_or(&self.config.user)
                            .eq_ignore_ascii_case(
                                profile["user"].as_str().unwrap_or(&self.config.user),
                            )
                        && (slot.config["autoListen"] == true) != (profile["autoListen"] == true)
                })
                .map(|profile| (slot.clone(), profile["autoListen"] == true))
        } else {
            None
        };
        Ok(PreparedHubSave {
            candidate,
            saved_config,
            before_profile,
            after,
            rename,
            policy,
        })
    }

    pub(super) fn finish_hub_save(
        &mut self,
        prepared: PreparedHubSave,
        target: &HubSaveTarget,
        before: &Value,
        publication: Result<(), AtomicWriteError>,
    ) -> Result<HubSave, String> {
        let PreparedHubSave {
            candidate,
            saved_config,
            before_profile,
            after,
            rename,
            ..
        } = prepared;
        let editing = target.original.is_some();
        let original = target.original.clone().unwrap_or_default();
        let source_profile = &before["hubs"][&original];
        let before_effective = before_profile
            .as_ref()
            .and_then(|profile| profile["url"].as_str().map(str::to_owned));
        let canonical_endpoint =
            |url: Option<&str>| url.and_then(|url| canonical_hub_endpoint(url).ok());
        let before_endpoint = canonical_endpoint(before_effective.as_deref());
        match publication {
            Ok(()) => (),
            Err(AtomicWriteError::NotPublished(error)) => return Err(error),
            Err(error @ AtomicWriteError::Published { .. }) => {
                return Ok(HubSave::Unverified(error));
            }
        }
        let maintenance = self.raw_config().and_then(|raw| {
            if ["hubs", "default_hub", "user"]
                .iter()
                .any(|&key| raw[key] != candidate[key])
            {
                return Err(STALE_HUB.into());
            }
            Ok(())
        });
        if let Err(error) = maintenance {
            return Ok(HubSave::Superseded(error));
        }
        if editing && original != "local" && !source_profile.is_object() {
            // The committed rename was verified above; no runtime work to repeat.
            return Ok(HubSave::Durable {
                maintenance: Ok(()),
            });
        }
        {
            let name = &target.name;
            let after_profile = after.as_ref().and_then(|(_, _, profile)| profile.as_ref());
            let policy_only = name == &original
                && before_profile
                    .as_ref()
                    .zip(after_profile)
                    .is_some_and(|(old, new)| same_effective_hub_config_ignoring_trust(old, new));
            if !policy_only {
                self.cancel_hub_interaction(name);
            }
            let after_effective = after_profile.map(configured_hub_url);
            let after_endpoint = canonical_endpoint(after_effective);
            let same_effective_endpoint = before_endpoint
                .as_deref()
                .is_some_and(|url| Some(url) == after_endpoint.as_deref());
            if !editing || *name == original {
                let after_url = configured_hub_url(&saved_config);
                let maintenance = self.state.db.transaction(|db| {
                    // A spelling-only edit leaves the renamed profile and its replay receipt valid.
                    if configured_hub_url(source_profile) == after_url || !same_effective_hub_config(source_profile, &saved_config) {
                        db.execute(
                            "UPDATE local_hub_aliases SET source_config=CASE WHEN route_url='' THEN 'null' END WHERE target_hub=?1",
                            &[json!(name)],
                        )?;
                    }
                    retire_reused_aliases(db, name, name)?;
                    if let Some((default, remaining, _)) = &after {
                        if before_endpoint != after_endpoint {
                            repoint_hub_aliases(db, name, name, after_url)?;
                            prune_hub_aliases(db, remaining, default)?;
                        } else if same_effective_endpoint && before_effective.as_deref() != after_effective {
                            db.execute(
                                "INSERT INTO local_hub_aliases(hub_url,alias,route_url) VALUES(?,?,?)
                                 ON CONFLICT(hub_url,alias) DO UPDATE SET route_url=excluded.route_url
                                 WHERE local_hub_aliases.target_hub IS NULL",
                                &[json!(after_url), json!(name), json!(before_effective)],
                            )?;
                        }
                    }
                    Ok(())
                });
                return Ok(HubSave::Durable { maintenance });
            }
        }
        // Complete the journaled move before reloading either name. Keep the
        // cleanup write's durability separate from failures moving local state.
        let maintenance = match rename {
            Some(intent) => match self.publish_hub_rename_cleanup(intent) {
                Ok(Ok(())) => Ok(()),
                Ok(Err(AtomicWriteError::NotPublished(error))) | Err(error) => Err(error),
                Ok(Err(error @ AtomicWriteError::Published { .. })) => {
                    return Ok(HubSave::Unverified(error));
                }
            },
            None => Ok(()),
        };
        Ok(HubSave::Durable { maintenance })
    }

    pub(in crate::core::daemon) fn complete_hub_rename(
        &mut self,
        before: &Value,
        intent: PendingHubRename,
    ) -> Result<(), String> {
        self.finish_hub_rename(before, intent)?
            .map_err(|error| error.to_string())
    }

    fn publish_hub_rename_cleanup(
        &mut self,
        intent: PendingHubRename,
    ) -> Result<Result<(), AtomicWriteError>, String> {
        let before = self.raw_config()?;
        if before.get("pending_hub_rename") != Some(&intent.to_value()) {
            return Err("STALE_GENERATION: Configuration changed during Hub rename".into());
        }
        self.finish_hub_rename(&before, intent)
    }

    fn finish_hub_rename(
        &mut self,
        before: &Value,
        intent: PendingHubRename,
    ) -> Result<Result<(), AtomicWriteError>, String> {
        let PendingHubRename {
            from: original,
            to: name,
            source_profile,
            reset_name,
            route_url,
        } = &intent;
        let saved_config = &before["hubs"][name];
        self.teardown_hub_runtime(original)?;
        let old_token = crate::core::login::cache_path(&self.config.state_dir, original)?;
        let new_token = crate::core::login::cache_path(&self.config.state_dir, name)?;
        // Keep the marker durable through both commits. An interrupted cleanup
        // replays the same keyed updates and never overwrites a second credential.
        let path = &self.config.config_path;
        let target = crate::support::publication_target(path)?;
        let migrate = |target: &Path| {
            if crate::support::publication_target(path)? != target {
                return Err(STALE_HUB.into());
            }
            // The journal may be visible after an earlier publication whose
            // directory sync failed. Make it durable before moving any state.
            let config_dir = target.parent().ok_or("Missing config directory")?;
            fsync_dir(config_dir).map_err(|e| format!("Cannot sync Hub rename journal: {e}"))?;
            self.state.db.transaction(|db| {
                for table in HUB_TABLES {
                    db.execute(
                        &format!("UPDATE {table} SET hub=? WHERE hub=?"),
                        &[json!(name), json!(original)],
                    )?;
                }
                retire_reused_aliases(db, original, name)?;
                if !route_url.is_empty() {
                    db.execute(
                        "UPDATE local_hub_aliases SET target_hub=?1, source_config=CASE WHEN route_url='' THEN 'null' END WHERE target_hub=?2",
                        &[json!(name), json!(original)],
                    )?;
                } else {
                    repoint_hub_aliases(db, original, name, configured_hub_url(saved_config))?;
                }
                // A repoint still has an HTTP replay receipt, but no fallback route lineage.
                let url = configured_hub_url(saved_config);
                if aliases_at_endpoint(db, original, url)?.iter().any(|row| row["target_hub"].as_str().is_some_and(|owner| owner != name)) {
                    return Err("INVALID_INPUT: Another Hub owns this historical name at the destination".into());
                }
                db.execute(
                    "INSERT INTO local_hub_aliases(hub_url,alias,route_url,target_hub,source_config) VALUES(?,?,?,?,?)
                     ON CONFLICT(hub_url,alias) DO UPDATE SET route_url=excluded.route_url,target_hub=excluded.target_hub,source_config=excluded.source_config",
                    &[json!(url), json!(original), json!(route_url),
                        json!(name), json!(json!({"profile": source_profile, "reset_name": reset_name}).to_string())],
                )?;
                crate::core::state::LocalState::release_renamed_batches(db, name)
            })?;
            match old_token.symlink_metadata() {
                Ok(_) => {
                    match new_token.symlink_metadata() {
                        Ok(_) => return Err("Destination Hub credentials already exist".into()),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                        Err(e) => return Err(e.to_string()),
                    }
                    fs::rename(&old_token, &new_token).map_err(|e| e.to_string())?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.to_string()),
            }
            // Also sync on replay, when the old entry may already be gone.
            fsync_dir(&self.config.state_dir)
                .map_err(|e| format!("Cannot sync Hub credential directory: {e}"))
        };
        // Recovery holds service. An external writer must not block service;
        // leave the durable intent for the next reload if the file is busy.
        let deadline = Instant::now() + Duration::from_millis(10);
        let publication = crate::core::config::with_config_lock_cancellable(
            &target,
            || {
                if Instant::now() >= deadline {
                    return Err(
                        "UNAVAILABLE: Hub rename cleanup is waiting for the config lock".into(),
                    );
                }
                Ok(())
            },
            || {
                HubAccess::mutate_config_locked(
                    &target,
                    |raw| {
                        if !unchanged_since_discovery(before, raw) {
                            return Err(
                                "STALE_GENERATION: Configuration changed during Hub rename".into(),
                            );
                        }
                        raw.as_object_mut().unwrap().remove("pending_hub_rename");
                        Ok(())
                    },
                    |target, bytes| HubAccess::publish_config(target, bytes, migrate),
                )
            },
        )?;
        if let Err(AtomicWriteError::NotPublished(error)) = publication {
            return Err(error);
        }
        if let Some(previous) = self
            .hub_workers
            .hubs
            .remove(original)
            .and_then(|hub| hub.control)
        {
            self.hub_control_mut(name).discovery_stop = previous.discovery_stop;
        }
        if self.companion.activity_hub == *original {
            self.companion.activity_hub.clone_from(name);
        }
        Ok(publication)
    }
}
