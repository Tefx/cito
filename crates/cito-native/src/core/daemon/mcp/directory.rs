//! Directory flights, candidate ranking and per-Hub route selection.
use super::super::projection::{include_local_peers, HubSample};
use super::*;
use crate::core::primitives::scoped_id;
use crate::core::transport::HubClient;

struct DirectoryCandidate {
    row: Value,
    active: bool,
    tier: MatchTier,
    mru_rank: usize,
}

type DirectoryId = (String, String);
type DirectoryRank = (bool, MatchTier, usize, u8);
type DirectoryRoute<'a> = (
    &'a DirectoryId,
    &'a DirectoryCandidate,
    &'a [DirectoryCandidate],
);

type DirectorySnapshot<'a> = (&'a HubClient, Result<HubSample, String>);

fn max_hub_coverage(upcoming: &[&VecDeque<DirectoryRoute<'_>>], excluded: &DirectoryId) -> usize {
    fn augment<'a>(
        hub: usize,
        upcoming: &[&VecDeque<DirectoryRoute<'a>>],
        excluded: &DirectoryId,
        visited: &mut HashSet<&'a DirectoryId>,
        owners: &mut HashMap<&'a DirectoryId, usize>,
    ) -> bool {
        // A later edge cannot be necessary: fewer than this many distinct
        // IDs are occupied by other Hubs, so an earlier edge can replace it.
        for id in upcoming[hub]
            .iter()
            .map(|(id, _, _)| *id)
            .filter(|id| *id != excluded)
            .take(upcoming.len() + 1)
        {
            if visited.insert(id)
                && owners
                    .get(id)
                    .copied()
                    .is_none_or(|other| augment(other, upcoming, excluded, visited, owners))
            {
                owners.insert(id, hub);
                return true;
            }
        }
        false
    }

    let mut owners = HashMap::new();
    for hub in 0..upcoming.len() {
        augment(hub, upcoming, excluded, &mut HashSet::new(), &mut owners);
    }
    owners.len()
}

type DirectoryFlight = Arc<OnceLock<Result<Vec<Value>, String>>>;
#[derive(Default)]
pub(in crate::core::daemon) struct DirectoryFlights(
    Mutex<BTreeMap<(String, usize), DirectoryFlight>>,
);

impl DirectoryFlights {
    pub(in crate::core::daemon) fn refresh(&self, slot: &HubClient) -> Result<Vec<Value>, String> {
        let key = (slot.name.clone(), Arc::as_ptr(&slot.closed) as usize);
        let flight = self
            .0
            .lock()
            .map_err(|_| "Directory flights lock poisoned")?
            .entry(key.clone())
            .or_default()
            .clone();
        let result = flight.get_or_init(|| slot.directory());
        if let Ok(mut flights) = self.0.lock() {
            if flights
                .get(&key)
                .is_some_and(|current| Arc::ptr_eq(current, &flight))
            {
                flights.remove(&key);
            }
        }
        result.clone()
    }
}

#[cfg(test)]
#[test]
fn search_address_facets_require_a_matching_hub_node() {
    let query = "work:alice/agent#0123 is:agent repo:acme";
    let tokens = directory_tokens(query, query, |_| true);
    assert_eq!(tokens[0].hub(), Some("work"));
    let row = json!({"owner_user":"Alice","harness":"agent","repo":"acme/service","listener_id":"c_0123456789ab"});
    let matches = |row: &Value| {
        tokens.iter().all(|token| {
            token.matches_facets(
                |address| address.matches(row, false),
                |_| false,
                |field| string(row, field),
            )
        })
    };
    assert!(matches(&row));
    let mut different = row;
    different["listener_id"] = json!("c_aaaa456789ab");
    assert!(!matches(&different));
}

fn fit_find_page(result: &mut Value, rows: &mut Vec<Value>, cap: usize) -> Result<(), String> {
    use std::fmt::Write;
    const TOO_LARGE: &str =
        "INVALID_INPUT: Directory result exceeds the MCP response limit; narrow your search";
    let mut budget = TextBudget(cap);
    write!(budget, "{result}").map_err(|_| TOO_LARGE)?;
    for (index, row) in rows.iter().enumerate() {
        let separator = if index == 0 { "" } else { "," };
        if write!(budget, "{separator}{row}").is_err() {
            if index == 0 {
                return Err(TOO_LARGE.into());
            }
            rows.truncate(index);
            result["shown_count"] = json!(index);
            break;
        }
    }
    Ok(())
}

#[test]
fn find_page_counts_the_escaped_wire_and_never_splits_a_row() {
    let row = json!({"title":"a\"é\\\n".repeat(12)});
    let mut rows = vec![row.clone(), row.clone()];
    let mut result = json!({"shown_count":2,"matched_count":9,"listeners":[],"warnings":["\\"]});
    let expected = json!({"shown_count":1,"matched_count":9,"listeners":[row],"warnings":["\\"]});
    let cap = json!(expected.to_string()).to_string().len() - 2;
    assert!(fit_find_page(&mut result, &mut rows, cap - 1).is_err());
    fit_find_page(&mut result, &mut rows, cap).unwrap();
    result["listeners"] = Value::Array(rows);
    assert_eq!(result, expected);
}

impl HubAccess {
    pub(super) fn find_listeners(
        &self,
        args: &Value,
        ui_filters: Option<(Option<&str>, bool)>,
        settle: impl FnOnce(&mut [DirectorySnapshot<'_>]) -> Result<(), String>,
    ) -> Result<(Value, bool), String> {
        let limit = args
            .get("limit")
            .map_or(Some(20), json_integer_u64)
            .filter(|&n| n <= 50)
            .ok_or("INVALID_INPUT: limit must be 1..50")?;
        let (order, configured, _) = self.hub_projection_config();
        let enabled: Vec<_> = order
            .iter()
            .filter(|name| configured[*name]["enabled"] != false)
            .map(String::as_str)
            .collect();
        let ranks: BTreeMap<_, _> = order
            .iter()
            .enumerate()
            .map(|(rank, name)| (name.as_str(), rank))
            .collect();
        let hub_rank = |name: &str| ranks.get(name).copied().unwrap_or(usize::MAX);
        let default_priority = |name: &str| ui_filters.is_none() && name != self.config.default_hub;
        let query = string(args, "query");
        let folded = query.to_lowercase();
        let tokens = directory_tokens(query, &folded, |name| enabled_hub(&enabled, name).is_some());
        // UI requests already carry the canonical constrained route resolved at ingress.
        let route = if ui_filters.is_some() {
            Ok(args["hub"].as_str())
        } else {
            directory_hub_constraint(&enabled, args["hub"].as_str(), &tokens)
        };
        // All address tokens must match; distinct 12-character prefixes cannot
        // both match a row, so only one legacy prefix can narrow the result.
        let legacy_prefix = tokens.iter().find_map(|token| match token {
            DirectoryToken::Address(_, NodeAddress::Alias(_, _, prefix)) if prefix.len() == 12 => {
                Some(*prefix)
            }
            _ => None,
        });
        let text: Vec<_> = tokens.iter().filter_map(DirectoryToken::text).collect();
        let searching = !text.is_empty();
        let labels = searching
            .then(|| super::super::companion_projection::NodeLabels::new(&self.config.home_dir));
        let history = if ui_filters.is_some() {
            self.state.directory_mru()?
        } else {
            Vec::new()
        };
        let mru: HashMap<_, _> = history
            .iter()
            .enumerate()
            .map(|(rank, row)| (string(row, "scoped_id"), rank))
            .collect();
        let mru_rank = |hub: &str, row: &Value| {
            // Presentation IDs can omit the Hub; history keys never do.
            if mru.is_empty() {
                return usize::MAX;
            }
            mru.get(scoped_id(hub, string(row, "public_id"), true).as_str())
                .copied()
                .unwrap_or(usize::MAX)
        };
        let mut groups = BTreeMap::<_, Vec<DirectoryCandidate>>::new();
        let mut warnings = Vec::new();
        if let Err(error) = route {
            use crate::core::mcp_protocol::HubConstraintError;
            let message = match error {
                HubConstraintError::UnknownOrAmbiguous => {
                    "Unknown, disabled or ambiguous Hub filter"
                }
                HubConstraintError::Conflict => "Conflicting Hub filters",
            };
            warnings
                .push(json!({"hub":args["hub"].as_str().unwrap_or_default(),"message":message}));
        }
        let mut retry_auth = false;
        let mut snapshots = thread::scope(|scope| {
            let workers: Vec<_> = self
                .slots
                .iter()
                .filter(|(name, _)| {
                    route.is_ok_and(|target| target.is_none_or(|hub| hub == name.as_str()))
                })
                .map(|(_, slot)| {
                    let worker = thread::Builder::new().spawn_scoped(scope, move || {
                        let directory = self.directory_flights.refresh(slot)?;
                        HubSample::capture_directory(
                            slot,
                            directory,
                            &self.state,
                            &self.host_id,
                            &self.host_name.current(),
                        )
                    });
                    (slot, worker)
                })
                .collect();
            workers
                .into_iter()
                .map(|(slot, worker)| {
                    (
                        slot,
                        worker
                            .map_err(|e| {
                                format!("HUB_UNAVAILABLE: Cannot start directory worker: {e}")
                            })
                            .and_then(|worker| {
                                worker.join().unwrap_or_else(|_| {
                                    Err("HUB_UNAVAILABLE: Directory worker failed".into())
                                })
                            }),
                    )
                })
                .collect::<Vec<_>>()
        });
        let hub_order = |name: &str| (default_priority(name), hub_rank(name));
        let qualify = ui_filters.is_none() && self.slots.len() > 1;
        // Keep alternatives in Hub order before prioritizing reachable routes.
        snapshots.sort_by_key(|(slot, _)| hub_order(&slot.name));
        settle(&mut snapshots)?;
        for (slot, snapshot) in snapshots {
            let name = slot.name.as_str();
            match snapshot {
                Ok(sample) => {
                    let peers = include_local_peers(&self.state, slot, sample.directory.clone());
                    let hub_name = name.to_ascii_lowercase();
                    let mut hub_candidates = Vec::new();
                    for row in &sample.directory {
                        let now = now_ms();
                        let availability = crate::core::lease::evaluate_node_lease(row, now);
                        let own = crate::core::auth::principal_ids_equal(
                            string(row, "principal_id"),
                            string(&slot.identity, "principal_id"),
                        );
                        if !matches!(availability, "ACTIVE" | "DISCONNECTED_RETAINED")
                            || (row["scope"] == "self" && !own)
                            || ui_filters.is_some_and(|(harness, mine)| {
                                harness.is_some_and(|h| row["harness"] != h) || (mine && !own)
                            })
                        {
                            continue;
                        }
                        let attachments = std::cell::OnceCell::new();
                        let host_matches = |term: &str| {
                            let contains = |source: &Value, key: &str| {
                                crate::core::mcp_protocol::directory_contains(
                                    string(source, key),
                                    term,
                                )
                            };
                            if row["channels"].as_object().is_none_or(|c| c.is_empty()) {
                                return contains(row, "host_name") || contains(row, "host_id");
                            }
                            attachments
                                .get_or_init(|| crate::core::lease::attachments(row, "", now))
                                .iter()
                                .any(|attachment| {
                                    ["display_name", "host_name", "host_id"]
                                        .iter()
                                        .any(|key| contains(attachment, key))
                                })
                        };
                        if ["user", "harness", "repo", "host"].iter().any(|key| {
                            let filter = string(args, key);
                            if *key == "host" {
                                return !filter.is_empty() && !host_matches(filter);
                            }
                            if *key == "harness" {
                                return !filter.is_empty() && string(row, "harness") != filter;
                            }
                            let field = if *key == "user" { "owner_user" } else { key };
                            !filter.is_empty()
                                && !crate::core::mcp_protocol::directory_contains(
                                    string(row, field),
                                    filter,
                                )
                        }) {
                            continue;
                        }
                        if !tokens.iter().all(|token| {
                            token.matches_facets(
                                |address| address.matches(row, own),
                                host_matches,
                                |key| string(row, key),
                            )
                        }) {
                            continue;
                        }
                        let display_address = crate::core::identity::display_address_for(
                            name,
                            &self.config.default_hub,
                            row,
                            &peers,
                            &slot.identity,
                        );
                        let qualified_address =
                            crate::core::identity::qualify_address(name, display_address.clone());
                        let display_address = if qualify {
                            &qualified_address
                        } else {
                            &display_address
                        };
                        let (tier, prose_match) = if let Some(labels) = &labels {
                            let user = string(row, "owner_user");
                            let id = string(row, "listener_id");
                            let fingerprint = id.strip_prefix("c_").unwrap_or(id);
                            let harness = string(row, "harness");
                            let full_alias =
                                format!("{}/{harness}#{fingerprint}", normalize_slug(user));
                            let title = labels.title(row, user, own);
                            let repo = string(row, "repo");
                            let raw_title = string(row, "title");
                            let primary = [
                                title.as_deref().unwrap_or_default(),
                                // Keep legacy raw names searchable, but don't give
                                // placeholder titles the rank of a session name.
                                if row["custom_title"] != true
                                    && is_generic_session_label(raw_title, user, "")
                                {
                                    ""
                                } else {
                                    raw_title
                                },
                                repo,
                                repo.rsplit('/').next().unwrap_or_default(),
                                display_address,
                                &qualified_address,
                                &full_alias,
                                user,
                            ];
                            let scoped_id = self.scoped(name, string(row, "public_id"));
                            let session_id = if ui_filters.is_some() {
                                string(row, "session_id")
                            } else {
                                ""
                            };
                            let ids = [
                                fingerprint,
                                id,
                                string(row, "public_id"),
                                &scoped_id,
                                session_id,
                            ];
                            let context = [
                                string(row, "cwd"),
                                string(row, "branch"),
                                &hub_name,
                                harness,
                            ];
                            let Some(matched) = rank_text(
                                &text,
                                primary,
                                ids,
                                context,
                                string(row, "about"),
                                host_matches,
                            ) else {
                                continue;
                            };
                            matched
                        } else {
                            (MatchTier::IdentityPrefix, None)
                        };
                        let mut dto = self.peer_dto(name, row, display_address, &sample);
                        if let Some(matched) = prose_match.filter(|_| ui_filters.is_some()) {
                            let about = string(row, "about");
                            if distinct_label(
                                about,
                                string(row, "title"),
                                string(row, "owner_user"),
                                "",
                            )
                            .is_some()
                            {
                                // The ranker's byte offsets belong to the untrimmed source.
                                dto["display_about"] = json!(about_snippet(about, matched));
                            }
                        }
                        hub_candidates.push(DirectoryCandidate {
                            mru_rank: mru_rank(name, &dto),
                            row: dto,
                            active: availability == "ACTIVE",
                            tier,
                        });
                    }
                    if let Some(exact_id) = legacy_prefix
                        .and_then(|prefix| {
                            exact_legacy_alias(
                                prefix,
                                hub_candidates.iter().map(|c| string(&c.row, "listener_id")),
                            )
                        })
                        .map(str::to_owned)
                    {
                        hub_candidates.retain(|c| c.row["listener_id"] == exact_id);
                    }
                    for candidate in hub_candidates {
                        let (hub, id) = directory_identity(&candidate.row);
                        let key = (
                            if ui_filters.is_some() {
                                hub
                            } else {
                                String::new()
                            },
                            id,
                        );
                        let group = groups.entry(key).or_default();
                        if let Some(previous) = group
                            .last_mut()
                            .filter(|previous| previous.row["hub"] == name)
                        {
                            if (!candidate.active, candidate.tier)
                                < (!previous.active, previous.tier)
                            {
                                *previous = candidate;
                            }
                        } else {
                            group.push(candidate);
                        }
                    }
                }
                Err(e) => {
                    retry_auth |= slot.config["authMode"] == "oidc" && requires_auth_retry(&e);
                    warnings.push(json!({"hub":name,"message":e}));
                }
            }
        }
        let matched_count = groups.len();
        let mut online_count = 0;
        let rank = |candidate: &DirectoryCandidate| -> DirectoryRank {
            let class = match (
                candidate.row["harness"] == "human",
                candidate.row["is_self_principal"] == true,
                candidate.active,
            ) {
                (true, true, _) => 0,
                (true, false, _) => 1,
                (false, _, true) => 2,
                (false, _, false) => 3,
            };
            if searching {
                (!candidate.active, candidate.tier, candidate.mru_rank, class)
            } else {
                (false, MatchTier::IdentityPrefix, 0, class)
            }
        };
        let mut bands = BTreeMap::<_, BTreeMap<_, Vec<DirectoryRoute<'_>>>>::new();
        for (id, group) in &groups {
            online_count += usize::from(group.iter().any(|candidate| candidate.active));
            let route_rank = |candidate: &DirectoryCandidate| (rank(candidate), !candidate.active);
            // A Node may take a turn on any Hub tied for its best route rank.
            if let Some(best) = group.iter().map(route_rank).min() {
                let band = bands.entry(searching.then_some(best.0)).or_default();
                for candidate in group
                    .iter()
                    .filter(|candidate| route_rank(candidate) == best)
                {
                    let name = string(&candidate.row, "hub");
                    band.entry((hub_order(name), name))
                        .or_default()
                        .push((id, candidate, group));
                }
            }
        }
        let mut rows = Vec::new();
        // Discovery takes turns across Hubs regardless of class. Text search
        // takes turns only among routes tied on the preceding global keys.
        for band in bands.into_values() {
            if rows.len() == limit as usize {
                break;
            }
            let mut round_remaining: VecDeque<_> = band
                .into_values()
                .map(|mut queue| {
                    queue.sort_by_cached_key(|(id, candidate, _)| {
                        (
                            rank(candidate),
                            candidate.mru_rank,
                            ui_filters.is_none() && !candidate.active,
                            *id,
                        )
                    });
                    VecDeque::from(queue)
                })
                .collect();
            let mut next_round = VecDeque::new();
            let mut seen = HashSet::new();
            while rows.len() < limit as usize {
                if ui_filters.is_none() {
                    for queues in [&mut round_remaining, &mut next_round] {
                        queues.retain_mut(|queue| {
                            queue.retain(|(id, _, _)| !seen.contains(id));
                            !queue.is_empty()
                        });
                    }
                }
                if round_remaining.is_empty() {
                    round_remaining = std::mem::take(&mut next_round);
                }
                let Some(mut queue) = round_remaining.pop_front() else {
                    break;
                };
                let remaining_budget = limit as usize - rows.len() - 1;
                let chosen = if ui_filters.is_some() || remaining_budget == 0 || queue.len() == 1 {
                    queue.pop_front()
                } else {
                    let unserved_target = remaining_budget.min(round_remaining.len());
                    let later_count = remaining_budget
                        .saturating_sub(round_remaining.len())
                        .min(next_round.len());
                    let upcoming: Vec<_> = round_remaining
                        .iter()
                        .chain(next_round.iter().take(later_count))
                        .collect();
                    let unserved = &upcoming[..round_remaining.len()];
                    let total_target = remaining_budget.min(upcoming.len());
                    let mut best = (0, (0, 0));
                    // Protect this round's unserved Hubs before considering later turns.
                    // Keep route order among equally good choices.
                    for (idx, (id, _, _)) in queue.iter().take(upcoming.len() + 1).enumerate() {
                        let unserved_cov = max_hub_coverage(unserved, id).min(remaining_budget);
                        let total_cov = if later_count > 0 {
                            max_hub_coverage(&upcoming, id).min(remaining_budget)
                        } else {
                            unserved_cov
                        };
                        let coverage = (unserved_cov, total_cov);
                        if coverage > best.1 {
                            best = (idx, coverage);
                        }
                        if coverage == (unserved_target, total_target) {
                            break;
                        }
                    }
                    queue.remove(best.0)
                };
                if let Some((id, selected, group)) = chosen {
                    let mut row = selected.row.clone();
                    if ui_filters.is_none() {
                        seen.insert(id);
                        let routes = group.iter().map(|peer| {
                        let name = string(&peer.row, "hub");
                        (peer.active, peer.row["hub"] == selected.row["hub"], json!({
                            "hub": name,
                            "display_address": crate::core::identity::qualify_address(name, string(&peer.row, "display_address").into()),
                            "scoped_id": scoped_id(name, string(&peer.row, "public_id"), true),
                            "trust": peer.row["trust"],
                            "availability": if peer.active { "ACTIVE" } else { "DISCONNECTED_RETAINED" }
                        }))
                    });
                        if args["hub"].is_null() {
                            row["hubs"] = json!(group
                                .iter()
                                .map(|peer| &peer.row["hub"])
                                .collect::<Vec<_>>());
                        }
                        let mut routes: Vec<_> = routes.collect();
                        routes.sort_by_key(|(active, primary, _)| (!active, !primary));
                        row["addresses"] = json!(routes
                            .into_iter()
                            .map(|(_, _, route)| route)
                            .collect::<Vec<_>>());
                        if let Some(fields) = row.as_object_mut() {
                            fields.retain(|key, _| {
                                !key.starts_with("can_") && key != "human_can_set_scope"
                            });
                        }
                    }
                    rows.push(row);
                }
                if !queue.is_empty() {
                    next_round.push_back(queue);
                }
            }
        }
        let mut result = json!({"ok":true,"shown_count":rows.len(),"listeners":[],"warnings":warnings,"matched_count":matched_count,"online_count":online_count});
        if ui_filters.is_none() {
            // Leave room for the largest request ID and the JSON-RPC envelope.
            let cap = crate::core::http_client::RPC_BODY_LIMIT as usize
                - super::super::REQUEST_LIMIT
                - 1024;
            fit_find_page(&mut result, &mut rows, cap)?;
        }
        result["listeners"] = Value::Array(rows);
        Ok((result, retry_auth))
    }
}
