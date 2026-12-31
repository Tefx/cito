//! Directory membership, peer rows, local candidates, and invalidation.

use super::super::{DaemonService, HubAccess};
use super::{fleet::device_attachment, scope_generation, HubSample};
use crate::core::{
    hub::configured_auth_mode,
    identity::{hash, iso, string},
    lease::{attachment_availability, attachments, evaluate_node_lease, registration_now},
    mcp_protocol::{DirectoryMembership, HubConstraintError},
    primitives::{scoped_id, split_scoped_id, LOCAL_HUB_URL},
    session_activity::AvailableInventory,
    state::LocalState,
};
use crate::plugins::now_ms;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

pub(in crate::core::daemon) fn directory_identity(row: &Value) -> (String, String) {
    (string(row, "hub").into(), string(row, "listener_id").into())
}

fn unconfigured_harnesses<'a>(apps: impl IntoIterator<Item = &'a Value>) -> HashSet<&'a str> {
    apps.into_iter()
        .filter(|app| app["configured"] == false && app["status"] != "error")
        .filter_map(|app| app["id"].as_str())
        .collect()
}

fn directory_availability(row: &Value, now: u64) -> (&'static str, Vec<&'static str>) {
    let clock = registration_now(row, now);
    let devices = row["channels"]
        .as_object()
        .into_iter()
        .flat_map(|channels| channels.values())
        .map(|channel| attachment_availability(channel, clock))
        .collect();
    (evaluate_node_lease(row, clock), devices)
}

#[test]
fn sibling_lease_transitions_invalidate_even_when_the_node_stays_active() {
    let row = json!({"channels":{"a":{"state":"ACTIVE","updated_at_ms":1},"b":{"state":"ACTIVE","updated_at_ms":50000}}});
    let before = directory_availability(&row, 60000);
    let after = directory_availability(&row, 60001);
    assert_eq!(before.0, after.0);
    assert_eq!(before.1, ["ACTIVE", "ACTIVE"]);
    assert_eq!(after.1, ["DISCONNECTED_RETAINED", "ACTIVE"]);
}

pub(in crate::core::daemon) enum DirectoryScope {
    All(Vec<String>),
    Constrained(Result<[String; 1], HubConstraintError>, DirectoryMembership),
}

impl DirectoryScope {
    pub(in crate::core::daemon) fn hubs(&self) -> &[String] {
        match self {
            Self::All(hubs) => hubs,
            Self::Constrained(Ok(hubs), _) => hubs,
            Self::Constrained(Err(_), _) => &[],
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum DirectoryStatus {
    Ok,
    Partial,
    Unknown,
    Conflict,
    AuthRequired,
    Unavailable,
    MissingSlot,
}

impl DirectoryStatus {
    fn wire(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Partial => "partial",
            Self::Unknown => "unknown",
            Self::Conflict => "conflict",
            Self::AuthRequired => "auth_required",
            Self::Unavailable => "unavailable",
            Self::MissingSlot => "missing_slot",
        }
    }
}

/// Only an explicitly scoped Directory view can reuse the presentation address.
pub(in crate::core::daemon) fn project_directory_peers(
    hub: &str,
    listeners: Option<&mut Vec<Value>>,
) -> usize {
    let Some(listeners) = listeners else { return 0 };
    for row in &mut *listeners {
        let name = string(row, "hub");
        let display = string(row, "display_address");
        row["copy_address"] =
            if hub.is_empty() && split_scoped_id(display).is_none_or(|(hub, _)| hub != name) {
                json!(scoped_id(name, display, true))
            } else {
                json!(display)
            };
    }
    listeners.len()
}

impl HubAccess {
    pub(in crate::core::daemon) fn directory_enabled_hubs(&self) -> Vec<String> {
        self.directory_config().0
    }

    fn directory_config(&self) -> (Vec<String>, Value) {
        let (mut order, configured, host) = self.hub_projection_config();
        order.retain(|name| configured[name]["enabled"] != false);
        (order, host)
    }

    pub(in crate::core::daemon) fn peer_dto(
        &self,
        hub: &str,
        row: &Value,
        display: &str,
        sample: &HubSample,
    ) -> Value {
        let mut result = json!({"hub":hub,"listener_id":row["listener_id"],"public_id":row["public_id"],"scoped_id":self.scoped(hub,string(row,"public_id")),"display_address":display,"user":row["owner_user"],"host_id":string(row,"host_id"),"host_name":string(row,"host_name"),"harness":row["harness"],"session_id":row["session_id"],"listen_mode":row["listen_mode"].as_str().unwrap_or("manual"),"custom_title":row["custom_title"],"title":row["title"],"about":row["about"],"scope":row["scope"],"last_seen_at":row["updated_at_ms"].as_u64().into_iter().chain(row["channels"].as_object().into_iter().flat_map(|channels| channels.values()).filter_map(|channel| channel["updated_at_ms"].as_u64())).max().map(iso),"cwd":row["cwd"],"repo":row["repo"],"branch":row["branch"],"is_self_principal":self.slots.get(hub).is_some_and(|s|crate::core::auth::principal_ids_equal(string(row,"principal_id"),string(&s.identity,"principal_id")))});
        let now = now_ms();
        if let Some(slot) = self.slots.get(hub) {
            let url = string(&slot.config, "url");
            let verified = if url == LOCAL_HUB_URL {
                let clock = registration_now(row, now);
                let mut eligible = row["channels"]
                    .as_object()
                    .into_iter()
                    .flat_map(|c| c.values())
                    .filter(|channel| {
                        matches!(
                            attachment_availability(channel, clock),
                            "ACTIVE" | "DISCONNECTED_RETAINED"
                        )
                    });
                // Agent KV has only a record-level stamp. It cannot verify
                // independently retained siblings from an earlier write.
                if row["harness"] == "human" {
                    eligible.next().is_some_and(|first| {
                        std::iter::once(first)
                            .chain(eligible)
                            .all(|c| c["remote_ingress"].as_bool() == Some(false))
                    })
                } else {
                    eligible
                        .next()
                        .is_some_and(|c| c["host_id"].is_string() && c["host_id"] == row["host_id"])
                        && eligible.next().is_none()
                        && row["remote_ingress"].as_bool() == Some(false)
                }
            } else {
                false
            };
            result["trust"] = json!(crate::core::state::effective_trust(
                url,
                verified.then_some(0),
                slot.route_trust()
            )
            .as_str());
        }
        let mut attachments = attachments(row, &self.host_id, now);
        if crate::core::lease::legacy_registration(row) && row["harness"] != "human" {
            let host = string(row, "host_id");
            let availability = evaluate_node_lease(row, now);
            if !host.is_empty()
                && host != "hub"
                && matches!(availability, "ACTIVE" | "DISCONNECTED_RETAINED")
            {
                attachments.push(device_attachment(
                    row,
                    host,
                    string(row, "host_name"),
                    availability,
                    host == self.host_id,
                ));
            }
        }
        // A Human Node has no canonical device. Show the local device or an
        // unambiguous remote device without changing the Node's address.
        if row["harness"] == "human" {
            let mut devices = attachments.iter().filter(|a| a["location"] == "device");
            if let Some(device) = devices
                .clone()
                .find(|a| a["is_local"] == true)
                .or_else(|| devices.next().filter(|_| devices.next().is_none()))
            {
                result["host_id"] = device["host_id"].clone();
                result["host_name"] = device["host_name"].clone();
            }
        }
        result["channels"] = json!(attachments
            .iter()
            .filter_map(|a| a["display_name"].as_str())
            .collect::<Vec<_>>());
        result["attachments"] = json!(attachments);
        result["availability"] = json!(evaluate_node_lease(row, now));
        self.project_session_controls(&mut result, sample, Some(row), None);
        if result["is_self_principal"] == true && row["directory_kv_revision"].is_u64() {
            result["scope_generation"] = json!(scope_generation(row));
        }
        if row["harness"] == "human" {
            let human = self.project_human(
                Some(row),
                sample.human_current,
                result["can_set_scope"] == true && sample.capabilities.status() == "connected",
            );
            if let (Some(out), Some(fields)) = (result.as_object_mut(), human.as_object()) {
                out.extend(fields.clone());
            }
        }
        result
    }
}

impl DaemonService {
    pub(in crate::core::daemon) fn directory_local_candidates(
        &self,
        hubs: &[String],
        samples: &HashMap<&str, HubSample>,
        query: &str,
        harness: Option<&str>,
    ) -> Result<(Vec<Value>, usize, Option<&'static str>), String> {
        if harness == Some("human") {
            return Ok((Vec::new(), 0, Some("not_applicable")));
        }
        if hubs.is_empty() {
            return Ok((Vec::new(), 0, Some("no_eligible_hub")));
        }
        let Some(activity) = &self.discovery.session_activity else {
            return Ok((Vec::new(), 0, Some("discovery_unavailable")));
        };
        let enabled = self.directory_enabled_hubs();
        let folded = query.to_lowercase();
        let tokens = crate::core::mcp_protocol::directory_tokens(query, &folded, |name| {
            crate::core::mcp_protocol::enabled_hub(&enabled, name).is_some()
        });
        let apps = self.app_settings_snapshot();
        let unconfigured = unconfigured_harnesses(&apps);
        let live = self.live_receivers()?;
        let host_name = self.host_name.current();
        let (rows, total) = self.state.db.read(|db| {
            let mut rows = Vec::new();
            let mut total = 0;
            for hub in hubs {
                let owner = self
                    .slots
                    .get(hub)
                    .map(|s| string(&s.identity, "owner_user"))
                    .unwrap_or(&self.config.user);
                let query = crate::core::session_activity::LocalDirectoryQuery {
                    tokens: &tokens,
                    hub,
                    hub_ready: samples.get(hub.as_str()).is_some_and(|s| {
                        s.capabilities.auth_valid() && s.capabilities.status() == "connected"
                    }),
                    unconfigured_harnesses: unconfigured.clone(),
                    harness,
                    host_id: &self.host_id,
                    host_name: samples
                        .get(hub.as_str())
                        .map_or(host_name.as_str(), |sample| {
                            sample.device_host_name(&self.host_id, true, &host_name)
                        }),
                    owner_user: owner,
                };
                let (candidates, count) =
                    activity.query_local_directory(&query, &live, |harness, session| {
                        LocalState::custom_title_on(db, harness, session)
                    })?;
                total += count;
                rows.extend(
                    candidates
                        .into_iter()
                        .map(super::super::companion_projection::NodeLabels::directory_candidate),
                );
            }
            Ok((rows, total))
        })?;
        let reason =
            (total == 0).then(|| {
                let selected = |id: &str| harness.is_none_or(|harness| harness == id);
                let statuses = activity.discovery_status();
                if apps
                    .iter()
                    .any(|app| selected(string(app, "id")) && app["status"] == "checking")
                {
                    "checking_setup"
                } else if statuses.iter().any(|status| {
                    selected(string(status, "harness")) && status["status"] == "scanning"
                }) {
                    "scanning"
                } else if statuses.iter().any(|status| {
                    selected(string(status, "harness")) && status["status"] == "error"
                }) || apps
                    .iter()
                    .any(|app| selected(string(app, "id")) && app["status"] == "error")
                {
                    "discovery_failed"
                } else if !apps
                    .iter()
                    .any(|app| selected(string(app, "id")) && app["configured"] == true)
                {
                    "not_configured"
                } else {
                    "no_matches"
                }
            });
        Ok((rows, total, reason))
    }

    pub(super) fn discovery_rows<'a, 'b>(
        &self,
        sessions: &'a [Value],
        apps: impl IntoIterator<Item = &'b Value>,
    ) -> Result<(AvailableInventory<'a>, Vec<Value>), String> {
        let unconfigured_harnesses = unconfigured_harnesses(apps);
        let mut inventory = self
            .discovery
            .session_activity
            .as_ref()
            .map(|activity| {
                activity.available_inventory(sessions, self.slots.len(), &unconfigured_harnesses)
            })
            .unwrap_or_default();
        // Discovery is cached; a rename must be visible before the next tick.
        for row in &mut inventory.rows {
            if let Some(title) = self
                .state
                .custom_title(string(row, "harness"), string(row, "session_id"))?
            {
                row["title"] = json!(title);
                row["custom_title"] = json!(true);
            }
        }
        let discovery = self
            .discovery
            .session_activity
            .as_ref()
            .map(|a| {
                a.discovery_status()
                    .into_iter()
                    .filter(|r| !unconfigured_harnesses.contains(string(r, "harness")))
                    .collect()
            })
            .unwrap_or_default();
        Ok((inventory, discovery))
    }

    pub(super) fn directory_online_count(
        &self,
        order: &[String],
        samples: &HashMap<&str, HubSample>,
    ) -> usize {
        let mut online = HashSet::new();
        let now = now_ms();
        for hub in order {
            let Some(slot) = self.slots.get(hub) else {
                continue;
            };
            let sample = &samples[hub.as_str()];
            for row in &sample.directory {
                let own = crate::core::auth::principal_ids_equal(
                    string(row, "principal_id"),
                    string(&slot.identity, "principal_id"),
                );
                if row["scope"] == "self" && !own {
                    continue;
                }
                if evaluate_node_lease(row, now) == "ACTIVE" {
                    online.insert(string(row, "listener_id"));
                }
            }
        }
        online.len()
    }

    pub(in crate::core::daemon) fn project_directory_outcome(
        &self,
        frame: &mut Value,
        scope: &DirectoryScope,
        warnings: &Value,
    ) {
        use DirectoryStatus::*;
        let failure = match scope {
            DirectoryScope::Constrained(Err(HubConstraintError::UnknownOrAmbiguous), _) => {
                Some(Unknown)
            }
            DirectoryScope::Constrained(Err(HubConstraintError::Conflict), _) => Some(Conflict),
            DirectoryScope::All(_) | DirectoryScope::Constrained(Result::Ok(_), _) => None,
        };
        let constraint = failure.map_or("resolved", DirectoryStatus::wire);
        frame["effective_scope"] =
            json!({"constraint":constraint,"hubs":scope.hubs(),"searched_hubs":[]});
        match scope {
            DirectoryScope::All(_) => frame["effective_scope"]["all_hubs"] = json!(true),
            DirectoryScope::Constrained(_, membership) => {
                frame["directory_membership"] =
                    json!({"exact":membership.exact,"folded":membership.folded});
            }
        }
        if frame["op"] == "error" {
            return;
        }
        let mut searched = Vec::new();
        let mut outcomes = Vec::new();
        let mut companion_warnings = Vec::new();
        let mut warning_kinds = Map::new();
        let mut record_warning = |hub: &str, status: DirectoryStatus, detail: &str| {
            let mode = self
                .slots
                .get(hub)
                .and_then(|slot| configured_auth_mode(&slot.config));
            let detail = super::super::companion_projection::diagnostic(detail, mode);
            companion_warnings.push(if hub.is_empty() {
                detail.clone()
            } else {
                format!("{hub}: {detail}")
            });
            warning_kinds.insert(hub.into(), json!(status.wire()));
            detail
        };
        let warnings: HashMap<_, _> = warnings
            .as_array()
            .into_iter()
            .flatten()
            .map(|warning| (string(warning, "hub"), string(warning, "message")))
            .collect();
        let mut statuses = Vec::new();
        for hub in scope.hubs() {
            let (status, detail) = if !self.slots.contains_key(hub) {
                (
                    MissingSlot,
                    Some("Hub is configured, but its connection is not available."),
                )
            } else {
                searched.push(hub);
                match warnings.get(hub.as_str()).copied() {
                    Some(detail)
                        if super::super::action::requires_auth_retry(detail)
                            || crate::core::http_boundary::is_oidc_role_denial(detail) =>
                    {
                        (AuthRequired, Some(detail))
                    }
                    Some(detail) => (Unavailable, Some(detail)),
                    None => (Ok, None),
                }
            };
            let detail = detail.map(|detail| record_warning(hub, status, detail));
            outcomes.push(json!({"hub":hub,"status":status.wire(),"detail":detail}));
            statuses.push(status);
        }
        let status = match statuses.first() {
            None => failure.unwrap_or(Unknown),
            Some(&first) if statuses.iter().all(|&status| status == first) => first,
            Some(_) if statuses.contains(&Ok) => Partial,
            Some(_) => Unavailable,
        };
        frame["effective_scope"]["searched_hubs"] = json!(searched);
        frame["query_outcome"] = json!({"status":status.wire(),"detail":null});
        frame["hub_outcomes"] = json!(outcomes);
        frame["warnings"] = json!(companion_warnings);
        frame["warning_kinds"] = json!(warning_kinds);
    }

    /// Companion contract: compare only entries in the effective Directory Hub
    /// scope. Membership uses the resolver's keys; only All Hubs depends on order.
    pub(super) fn directory_invalidation(&self, order: &[String]) -> Result<Value, String> {
        let titles = self.state.db.query(
            "SELECT * FROM session_custom_titles ORDER BY harness,session_id",
            &[],
        )?;
        let listeners = self.state.db.query("SELECT hub, listener_id, principal_id, owner_user, host_id, owner_token, status, scope, title, cwd, repo, branch, about, binding_generation, listen_mode, user_stopped FROM local_listeners WHERE harness!='human' AND status!='FENCED_INACTIVE' ORDER BY hub,listener_id", &[])?;
        let mut listeners_by_hub = BTreeMap::<&str, Vec<&Value>>::new();
        for row in &listeners {
            listeners_by_hub
                .entry(string(row, "hub"))
                .or_default()
                .push(row);
        }
        let (enabled, saved_host) = self.directory_config();
        let (host, running, port) = self.effective_sharing(&saved_host);
        let local_revision = hash(
            &json!([
                self.discovery.revision,
                titles,
                self.setup
                    .inspections
                    .iter()
                    .map(|(id, entry)| (id, &entry.value))
                    .collect::<BTreeMap<_, _>>(),
                self.host_name.current(),
                running,
                port,
                host["token"]
            ])
            .to_string(),
        );
        let now = now_ms();
        let by_hub: BTreeMap<_, _> = order
            .iter()
            .map(|name| {
                let remote = self.slots.get(name).map(|slot| {
                    let caps = slot.capability_state();
                    let availability: Vec<_> = slot
                        .cached_directory()
                        .iter()
                        .map(|row| directory_availability(row, now))
                        .collect();
                    json!([
                        slot.authority_id.as_ref(),
                        slot.directory_revision(),
                        caps.status(),
                        caps.auth_valid(),
                        slot.route_trust().as_str(),
                        slot.identity["principal_id"],
                        slot.identity["owner_user"],
                        configured_auth_mode(&slot.config),
                        slot.local.is_some()
                            || slot
                                .management
                                .lock()
                                .is_ok_and(|m| m.supported || m.summary.is_some()),
                        availability
                    ])
                });
                let local = listeners_by_hub.get(name.as_str());
                let revision = hash(
                    &json!([
                        self.hub_authority_epoch(name),
                        enabled.contains(name),
                        // Only the old and new defaults can change address qualification.
                        *name == self.config.default_hub,
                        remote,
                        local,
                        local_revision
                    ])
                    .to_string(),
                );
                (name, revision)
            })
            .collect();
        Ok(json!({"order":enabled,"by_hub":by_hub}))
    }
}
