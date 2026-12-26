//! Cached discovery and serialized, endpoint-local badge effects. No worker owns a DB lock.
use super::{
    identity::{normalize_hub_name, normalize_slug, string},
    mcp_protocol::{rank_text, DirectoryToken, MatchTier},
    registration::is_generic_session_label,
    state::LocalState,
};
use crate::plugins::{
    now_ms, plugin_request_with_progress, selected_plugin_dir, LoadedPlugins, NativeConfig,
    PluginDescriptor,
};
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const DISCOVERY_TIMEOUT: Duration = Duration::from_millis(1500);
const REFRESH_INTERVAL: Duration = Duration::from_secs(30);
const BADGE_TIMEOUT: Duration = Duration::from_millis(1500);
const BADGE_RETRY: Duration = Duration::from_millis(250);
const MAX_WORKERS: usize = 4;
const HISTORICAL_BADGES: usize = 64;
const INACTIVE_FAILURE_LIMIT: u32 = 7;
fn badge_retry(failures: u32) -> Duration {
    (BADGE_RETRY * (1u32 << failures.saturating_sub(1).min(6))).min(Duration::from_secs(15))
}

type Worker<T> = JoinHandle<Result<T, String>>;

struct Discovery {
    plugin: PluginDescriptor,
    cached: Vec<Value>,
    stale: bool,
    refreshed_at: u64,
    revision: Option<Arc<AtomicU64>>,
    requested_generation: u64,
    cancelled: Arc<AtomicBool>,
    error: Option<String>,
    seen_revision: u64,
    refreshed_revision: u64,
    due: Instant,
    flight: DiscoveryFlight,
    badges_initialized: bool,
}

struct DiscoveryFlight {
    started_at: u64,
    started_revision: u64,
    started_generation: u64,
    worker: Option<Worker<Vec<Value>>>,
    complete: Arc<AtomicBool>,
}

/// A PID addresses one endpoint even when it changes sessions. Without a PID the
/// plugin addresses the session itself. Both cases serialize old and new intent.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Endpoint {
    Pid(u64),
    Session(String),
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Target {
    harness: String,
    endpoint: Endpoint,
}
impl Target {
    fn of(row: &Value) -> Self {
        Self {
            harness: string(row, "harness").to_string(),
            endpoint: match endpoint_pid(row) {
                Some(pid) => Endpoint::Pid(pid),
                None => Endpoint::Session(string(row, "session_id").to_string()),
            },
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Intent {
    session_id: String,
    endpoint_pid: Option<u64>,
    badge: Option<BadgeContent>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct BadgeContent {
    text: String,
    unread_count: u64,
}
impl Intent {
    fn badge_text(&self) -> Option<&str> {
        self.badge.as_ref().map(|badge| badge.text.as_str())
    }

    fn badge_differs(&self, observation: &Value) -> bool {
        observation.get("badge").is_some_and(|observed| {
            *observed != json!(self.badge_text())
                || observation.get("unread_count").is_some_and(|count| {
                    *count != json!(self.badge.as_ref().map(|badge| badge.unread_count))
                })
        })
    }
}
struct Badge {
    plugin: PluginDescriptor,
    cancelled: Arc<AtomicBool>,
    desired: Intent,
    sent: Option<Intent>,
    retry_at: Instant,
    worker: Option<Worker<Intent>>,
    attempted: Option<Intent>,
    failures: u32,
}

impl Badge {
    fn observe(&mut self, observation: &Value) {
        if self.desired.session_id == string(observation, "session_id")
            && self.desired.badge_differs(observation)
        {
            self.sent = None;
            self.retry_at = Instant::now();
        }
    }
}

#[derive(Default)]
pub(super) struct AvailableInventory<'a> {
    pub(super) rows: Vec<Value>,
    // Hubs with no live listeners share the same eligibility cohort (None).
    counts: HashMap<Option<&'a str>, AvailableCounts>,
}

#[derive(Clone, Copy, Default)]
pub(super) struct AvailableCounts {
    pub(super) available: usize,
    pub(super) needs_reload: usize,
}

impl AvailableInventory<'_> {
    pub(super) fn counts(&self, hub: &str) -> AvailableCounts {
        self.counts
            .get(&Some(hub))
            .or_else(|| self.counts.get(&None))
            .copied()
            .unwrap_or_default()
    }
}

/// In-memory inputs supplied by the Directory, not by MCP or CLI find.
#[derive(Default)]
pub(super) struct LocalDirectoryQuery<'a, 'query> {
    pub tokens: &'query [DirectoryToken<'query>],
    /// The canonical enrollment Hub, or empty if no Hub is enabled.
    pub hub: &'a str,
    pub hub_ready: bool,
    pub unconfigured_harnesses: HashSet<&'query str>,
    /// The resolved facet: `None` means all, `Some("human")` means People,
    /// and `Some("all")` selects the literal plugin ID `all`.
    pub harness: Option<&'query str>,
    pub host_name: &'query str,
    pub host_id: &'query str,
    pub owner_user: &'query str,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct LocalDirectoryCandidate<'a> {
    pub harness: &'a str,
    pub harness_label: &'a str,
    pub session_id: &'a str,
    pub title: &'a str,
    pub custom_title: Option<String>,
    pub cwd: &'a str,
    pub repo: &'a str,
    pub branch: &'a str,
    pub hub: &'a str,
    pub endpoint_pid: Option<u64>,
    /// Whether the target Hub has a connected, authenticated route.
    pub hub_ready: bool,
    /// Whether the candidate satisfies its plugin's endpoint requirement.
    pub endpoint_ready: bool,
    pub needs_reload: bool,
    pub reload_command: Option<&'a str>,
    pub last_active_ms: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ListenReadiness {
    Ready,
    HubUnavailable,
    NeedsReload,
    EndpointUnavailable,
}

impl ListenReadiness {
    pub(super) fn wire(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::HubUnavailable => "hub_unavailable",
            Self::NeedsReload => "needs_reload",
            Self::EndpointUnavailable => "endpoint_unavailable",
        }
    }
}

impl LocalDirectoryCandidate<'_> {
    pub(super) fn listen_readiness(&self) -> ListenReadiness {
        if !self.hub_ready {
            ListenReadiness::HubUnavailable
        } else if self.needs_reload {
            ListenReadiness::NeedsReload
        } else if !self.endpoint_ready {
            ListenReadiness::EndpointUnavailable
        } else {
            ListenReadiness::Ready
        }
    }

    pub fn ready_to_listen(&self) -> bool {
        self.listen_readiness() == ListenReadiness::Ready
    }
}

/// Call `tick` after receiver reconciliation and after admission/ack/unlisten/
/// restore/switch changes. `live_active` must contain only rows with a live client
/// and a current, non-cancelled receiver (including its owner and generation).
/// Also tick periodically for expiry, retry, and discovery refresh. Four requests
/// per class may run concurrently; each provider has a 1500 ms discovery deadline.
pub struct SessionActivity {
    state_dir: std::path::PathBuf,
    refresh_interval: Duration,
    env: Value,
    discovery: Vec<Discovery>,
    badges: BTreeMap<Target, Badge>,
    badge_inputs: Option<(i32, Vec<Value>, Instant)>,
    stopping: Arc<AtomicBool>,
    closed: bool,
    background_discovery: bool,
    configured: Option<HashSet<String>>,
    completion: Arc<(std::sync::Mutex<u64>, std::sync::Condvar)>,
}
pub(super) struct CompletionNotice {
    pub(super) done: Arc<AtomicBool>,
    pub(super) completion: Arc<(std::sync::Mutex<u64>, std::sync::Condvar)>,
}
impl Drop for CompletionNotice {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        let mut version = self
            .completion
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *version = version.wrapping_add(1);
        self.completion.1.notify_all();
        crate::core::signals::wake_daemon();
    }
}
impl SessionActivity {
    pub fn new(config: &NativeConfig, plugins: &LoadedPlugins) -> Self {
        Self::with_refresh_interval(config, plugins, REFRESH_INTERVAL)
    }
    fn with_refresh_interval(
        config: &NativeConfig,
        plugins: &LoadedPlugins,
        refresh_interval: Duration,
    ) -> Self {
        Self {
            refresh_interval,
            state_dir: config.state_dir.clone(),
            env: json!({"HOME":config.home_dir,"CITO_STATE_DIR":config.state_dir,
                "CITO_CONFIG_PATH":config.config_path}),
            discovery: plugins
                .agent_plugins()
                .into_iter()
                .filter(|p| !plugins.rejected_ids.contains(&p.id))
                .map(|p| Discovery {
                    plugin: p.clone(),
                    cached: Vec::new(),
                    stale: false,
                    refreshed_at: 0,
                    revision: None,
                    requested_generation: 0,
                    cancelled: Arc::new(AtomicBool::new(false)),
                    error: None,
                    seen_revision: 0,
                    refreshed_revision: 0,
                    due: Instant::now(),
                    badges_initialized: false,
                    flight: DiscoveryFlight {
                        started_at: 0,
                        started_revision: 0,
                        started_generation: 0,
                        worker: None,
                        complete: Arc::new(AtomicBool::new(false)),
                    },
                })
                .collect(),
            badges: BTreeMap::new(),
            badge_inputs: None,
            stopping: Arc::new(AtomicBool::new(false)),
            closed: false,
            background_discovery: true,
            configured: None,
            completion: Arc::new((std::sync::Mutex::new(0), std::sync::Condvar::new())),
        }
    }

    /// Install current descriptor values without losing unrelated in-flight work.
    /// Removed providers are drained outside the service lock by the caller.
    pub(super) fn reload(
        &mut self,
        config: &NativeConfig,
        plugins: &LoadedPlugins,
        changed: &HashSet<String>,
    ) -> Self {
        let mut retired = Self::new(config, plugins);
        let next = std::mem::take(&mut retired.discovery);
        for fresh in next {
            let id = &fresh.plugin.id;
            if let Some(index) = self.discovery.iter().position(|p| &p.plugin.id == id) {
                if changed.contains(id)
                    || self.discovery[index].plugin.supports_badges()
                        != fresh.plugin.supports_badges()
                {
                    self.remove_candidates(id);
                    let provider = &mut self.discovery[index];
                    provider.cancelled.store(true, Ordering::Release);
                    provider.cancelled = fresh.cancelled.clone();
                    provider.requested_generation = provider.requested_generation.wrapping_add(1);
                    provider.badges_initialized = false;
                    for (target, badge) in &mut self.badges {
                        if &target.harness == id {
                            badge.plugin = fresh.plugin.clone();
                            badge.cancelled = fresh.cancelled.clone();
                            badge.sent = None;
                            badge.attempted = None;
                            badge.failures = 0;
                            badge.retry_at = Instant::now();
                        }
                    }
                }
                self.discovery[index].plugin = fresh.plugin;
            } else {
                self.discovery.push(fresh);
            }
        }
        let active: HashSet<_> = plugins
            .agent_plugins()
            .into_iter()
            .filter(|p| !plugins.rejected_ids.contains(&p.id))
            .map(|p| &p.id)
            .collect();
        let (kept, removed) = std::mem::take(&mut self.discovery)
            .into_iter()
            .partition(|p| active.contains(&p.plugin.id));
        self.discovery = kept;
        retired.discovery = removed;
        for p in &retired.discovery {
            p.cancelled.store(true, Ordering::Release);
            if let Some(revision) = &p.revision {
                revision.fetch_add(1, Ordering::SeqCst);
            }
        }
        retired.badges = self
            .badges
            .extract_if(.., |target, _| !active.contains(&target.harness))
            .collect();
        retired
    }

    /// Targeted probes observe endpoint-local state even with discovery disabled.
    pub(super) fn observe_badge(&mut self, observation: &Value) {
        self.reap_badges();
        if let Some(badge) = self.badges.get_mut(&Target::of(observation)) {
            badge.observe(observation);
        }
    }

    pub fn discovery_demand(&mut self, background: bool, configured: HashSet<String>) {
        self.background_discovery = background;
        self.configured = Some(configured);
    }
    pub fn completion_revision(&self) -> u64 {
        self.completion.0.lock().map(|v| *v).unwrap_or(0)
    }
    pub fn wait_for_completion(&self, observed: u64, deadline: Instant) {
        if let Ok(version) = self.completion.0.lock() {
            let _ = self.completion.1.wait_timeout_while(
                version,
                deadline.saturating_duration_since(Instant::now()),
                |v| *v == observed,
            );
        }
    }

    /// Mark discovery due without spawning, waiting, or duplicating in-flight work.
    pub fn refresh_discovery(&mut self) {
        for provider in &mut self.discovery {
            provider.requested_generation = provider.requested_generation.wrapping_add(1);
            provider.due = Instant::now();
        }
    }
    pub fn remove_candidates(&mut self, harness: &str) {
        self.mark_stale(harness);
        for provider in self.discovery.iter_mut().filter(|p| p.plugin.id == harness) {
            provider.cached.clear();
            provider.error = None;
            provider.refreshed_at = 0;
        }
    }
    fn discovery_due(&self, p: &Discovery, now: Instant) -> bool {
        p.flight.worker.is_none()
            && p.due <= now
            && self
                .configured
                .as_ref()
                .is_none_or(|ids| ids.contains(&p.plugin.id))
            && (self.background_discovery || p.requested_generation != p.flight.started_generation)
    }
    pub fn discovery_status(&self) -> Vec<Value> {
        self.discovery
            .iter()
            .map(|p| {
                let status = if p.error.is_some() {
                    "error"
                } else if p.refreshed_at == 0
                    && (p.flight.worker.is_some() || self.discovery_due(p, Instant::now()))
                {
                    "scanning"
                } else {
                    "ready"
                };
                json!({"harness":p.plugin.id,"status":status,"error":p.error})
            })
            .collect()
    }

    /// Revoke cached enrollment authority while preserving presentation and workers.
    pub fn mark_stale(&mut self, harness: &str) {
        for provider in self.discovery.iter_mut().filter(|p| p.plugin.id == harness) {
            if let Some(revision) = &provider.revision {
                revision.fetch_add(1, Ordering::SeqCst);
            }
            provider.stale = true;
            provider.due = Instant::now();
        }
    }

    pub fn discovery_pending(&self) -> bool {
        self.discovery
            .iter()
            .any(|provider| provider.flight.worker.is_some())
    }

    /// Freshly confirmed endpoints eligible for automatic enrollment. Retained
    /// inventories remain visible through available(), but cannot establish identity.
    pub fn candidates(&self) -> impl Iterator<Item = Value> + '_ {
        self.discovery
            .iter()
            .filter(|provider| {
                !provider.stale
                    && provider.requested_generation == provider.flight.started_generation
                    && provider.flight.worker.is_none()
                    && provider.revision.as_ref().is_none_or(|revision| {
                        revision.load(Ordering::SeqCst) == provider.refreshed_revision
                    })
            })
            .flat_map(|provider| {
                provider.cached.iter().map(move |candidate| {
                    let mut candidate = candidate.clone();
                    candidate["discovered_at"] = json!(provider.refreshed_at);
                    candidate["discovery_revision"] = json!(provider.refreshed_revision);
                    candidate
                })
            })
    }

    /// Rank the full retained discovery cache for Directory presentation only.
    /// All rows are local, so the Directory's Mine scope uses the same result.
    /// `live_active` must be the authoritative live receiver snapshot, not peers
    /// or retained Hub registrations. Enrollment still validates the endpoint.
    pub(super) fn query_local_directory<'a>(
        &'a self,
        query: &LocalDirectoryQuery<'a, '_>,
        live_active: &[Value],
        mut lookup_title: impl FnMut(&str, &str) -> Result<Option<String>, String>,
    ) -> Result<(Vec<LocalDirectoryCandidate<'a>>, usize), String> {
        const LIMIT: usize = 50;
        let hub = query.hub;
        let tokens = query.tokens;
        let text: Vec<_> = tokens.iter().filter_map(DirectoryToken::text).collect();
        if query.harness == Some("human") || text.contains(&"hub:") {
            return Ok((Vec::new(), 0));
        }
        let mut live_sessions = HashSet::new();
        let mut live_endpoints = HashSet::new();
        for row in live_active
            .iter()
            .filter(|row| !hub.is_empty() && row["hub"] == hub)
        {
            let harness = string(row, "harness");
            live_sessions.insert((harness, string(row, "session_id")));
            if let Some(pid) = endpoint_pid(row) {
                live_endpoints.insert((harness, pid));
            }
        }
        let host_fields = [query.host_name, query.host_id].map(str::to_lowercase);
        let host_matches = |term: &str| host_fields.iter().any(|field| field.contains(term));
        let mut matched = Vec::new();
        for provider in &self.discovery {
            let harness = provider.plugin.id.as_str();
            if query.unconfigured_harnesses.contains(harness)
                || query.harness.is_some_and(|id| id != harness)
            {
                continue;
            }
            for row in &provider.cached {
                let session_id = string(row, "session_id");
                let pid = endpoint_pid(row);
                let repo = string(row, "repo");
                if live_sessions.contains(&(harness, session_id))
                    || pid.is_some_and(|pid| live_endpoints.contains(&(harness, pid)))
                    || !tokens.iter().all(|token| {
                        matches!(token, DirectoryToken::ExactField("scope", "mine"))
                            || token.matches_facets(
                                |_| false,
                                host_matches,
                                |key| match key {
                                    "harness" => harness,
                                    "repo" => repo,
                                    "owner_user" => query.owner_user,
                                    "scope" => "self",
                                    _ => "",
                                },
                            )
                    })
                {
                    continue;
                }
                let title = crate::support::session_title(row, string(row, "about"));
                let custom_title = lookup_title(harness, session_id)?;
                let cwd = string(row, "cwd");
                let branch = string(row, "branch");
                let harness_label = provider.plugin.display_name.as_str();
                let tier = if text.is_empty() {
                    MatchTier::IdentityPrefix
                } else {
                    let Some((tier, _)) = rank_text(
                        &text,
                        [
                            custom_title.as_deref().unwrap_or(title),
                            repo,
                            repo.rsplit('/').next().unwrap_or_default(),
                        ],
                        [session_id],
                        [cwd, branch, hub, harness, harness_label],
                        string(row, "about"),
                        host_matches,
                    ) else {
                        continue;
                    };
                    tier
                };
                let needs_reload = row["needs_reload"] == true;
                matched.push((
                    tier,
                    LocalDirectoryCandidate {
                        harness,
                        harness_label,
                        session_id,
                        title,
                        custom_title,
                        cwd,
                        repo,
                        branch,
                        hub,
                        endpoint_pid: pid,
                        hub_ready: query.hub_ready,
                        endpoint_ready: pid.map_or(!provider.plugin.pid_bound, |pid| {
                            u32::try_from(pid).is_ok_and(crate::support::alive)
                        }),
                        needs_reload,
                        reload_command: provider
                            .plugin
                            .reload_command
                            .as_deref()
                            .filter(|_| needs_reload),
                        last_active_ms: row["updated_at_ms"].as_u64(),
                    },
                ));
            }
        }
        matched.sort_by_key(|(tier, row)| {
            (
                row.harness,
                row.session_id,
                row.needs_reload || !row.endpoint_ready,
                *tier,
                Reverse(row.last_active_ms),
                row.endpoint_pid,
            )
        });
        matched.dedup_by(|(_, a), (_, b)| (a.harness, a.session_id) == (b.harness, b.session_id));
        let total = matched.len();
        matched.sort_by_key(|(tier, row)| {
            (
                *tier,
                Reverse(row.last_active_ms),
                row.harness,
                row.session_id,
            )
        });
        Ok((
            matched
                .into_iter()
                .take(LIMIT)
                .map(|(_, row)| row)
                .collect(),
            total,
        ))
    }

    /// Return the bounded display rows from the retained discovery inventory.
    pub fn available(&self, live_active: &[Value], total_hubs: usize) -> Vec<Value> {
        self.available_inventory(live_active, total_hubs, &HashSet::new())
            .rows
    }

    /// Refilter the retained cache against current live rows. Count every eligible
    /// session and pending reload in the same pass that ranks the bounded display rows.
    pub(super) fn available_inventory<'a>(
        &self,
        live_active: &'a [Value],
        total_hubs: usize,
        unconfigured_harnesses: &HashSet<&str>,
    ) -> AvailableInventory<'a> {
        let mut counts: HashMap<_, _> = live_active
            .iter()
            .filter_map(|row| row["hub"].as_str())
            .map(|hub| (Some(hub), AvailableCounts::default()))
            .collect();
        if counts.len() < total_hubs.max(1) {
            counts.insert(None, AvailableCounts::default());
        }
        let mut seen = HashSet::new();
        let mut result = Vec::new();
        for (provider_index, provider) in self.discovery.iter().enumerate() {
            if unconfigured_harnesses.contains(provider.plugin.id.as_str()) {
                continue;
            }
            let mut group = Vec::new();
            for candidate in &provider.cached {
                let mut hubs = Vec::new();
                let mut unscoped = false;
                for row in live_active.iter().filter(|row| {
                    string(row, "harness") == provider.plugin.id
                        && (row["session_id"] == candidate["session_id"]
                            || endpoint_pid(candidate)
                                .is_some_and(|pid| endpoint_pid(row) == Some(pid)))
                }) {
                    if let Some(hub) = row["hub"].as_str() {
                        if !hubs.iter().any(|h| h == hub) {
                            hubs.push(hub.to_string());
                        }
                    } else {
                        unscoped = true;
                    }
                }
                if unscoped || hubs.len() >= total_hubs.max(1) {
                    continue;
                }
                if !seen.insert((
                    provider.plugin.id.clone(),
                    string(candidate, "session_id").to_string(),
                    endpoint_pid(candidate),
                )) {
                    continue;
                }
                let mut candidate = candidate.clone();
                candidate["title"] = json!(crate::support::session_title(
                    &candidate,
                    string(&candidate, "about")
                ));
                if let Some(object) = candidate.as_object_mut() {
                    object.remove("listening_hubs");
                    object.remove("title_is_fallback");
                    if !hubs.is_empty() {
                        object.insert("listening_hubs".into(), json!(hubs));
                    }
                }
                group.push(candidate);
            }
            if provider
                .cached
                .iter()
                .any(|row| endpoint_pid(row).is_some())
            {
                group.sort_by(|a, b| {
                    b["updated_at_ms"]
                        .as_u64()
                        .unwrap_or(0)
                        .cmp(&a["updated_at_ms"].as_u64().unwrap_or(0))
                        .then_with(|| {
                            endpoint_pid(b)
                                .unwrap_or(0)
                                .cmp(&endpoint_pid(a).unwrap_or(0))
                        })
                });
            }
            let mut quotas: Vec<_> = counts
                .iter_mut()
                .map(|(&hub, count)| (hub, 0, count))
                .collect();
            // Hub quotas determine membership, never order. The Menu interleaves
            // providers again after filtering the union for its selected Hub.
            for (group_index, candidate) in group.into_iter().enumerate() {
                let needs_reload = usize::from(candidate["needs_reload"] == true);
                let mut admitted = false;
                for (hub, rank, count) in &mut quotas {
                    if hub.is_none_or(|name| {
                        !candidate["listening_hubs"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .any(|hub| hub == name)
                    }) {
                        count.available += 1;
                        count.needs_reload += needs_reload;
                        if *rank < 8 {
                            admitted = true;
                            *rank += 1;
                        }
                    }
                }
                if admitted {
                    result.push(((group_index, provider_index), candidate));
                }
            }
        }
        result.sort_unstable_by_key(|(order, _)| *order);
        AvailableInventory {
            rows: result.into_iter().map(|(_, candidate)| candidate).collect(),
            counts,
        }
    }

    /// Returns whether a completed discovery changed the cache. DB reads and
    /// thread admission are synchronous; all plugin requests run on owned workers.
    pub fn tick(&mut self, state: &LocalState, live_active: &[Value]) -> Result<bool, String> {
        if self.closed {
            return Ok(false);
        }
        for provider in &mut self.discovery {
            if provider.revision.is_none() {
                provider.revision = Some(state.discovery_revision(&provider.plugin.id)?);
            }
            let revision = provider
                .revision
                .as_ref()
                .map(|revision| revision.load(Ordering::SeqCst))
                .unwrap_or(0);
            if revision != provider.seen_revision {
                provider.seen_revision = revision;
                provider.stale = true;
                provider.due = Instant::now();
            }
        }
        self.reap_badges();
        let changed = self.reap_discovery();
        self.reconcile_badges(state, live_active)?;
        let capacity = MAX_WORKERS.saturating_sub(
            self.discovery
                .iter()
                .filter(|p| p.flight.worker.is_some())
                .count(),
        );
        let now = Instant::now();
        // Oldest due first: repeated refreshes must not starve queued cold scans.
        let mut queue: Vec<_> = self
            .discovery
            .iter()
            .enumerate()
            .filter(|(_, p)| self.discovery_due(p, now))
            .map(|(i, p)| (p.due, i))
            .collect();
        queue.sort_unstable();
        for (_, index) in queue.into_iter().take(capacity) {
            let provider = &mut self.discovery[index];
            let started_revision = provider
                .revision
                .as_ref()
                .map(|revision| revision.load(Ordering::SeqCst))
                .unwrap_or(0);
            let started_at = now_ms();
            let plugin = provider.plugin.clone();
            // Restoration must not depend on a provider's recent/display slices.
            let retained: Vec<Value> = state.db.query(
                "SELECT DISTINCT session_id FROM local_listeners WHERE harness=? AND user_stopped=0 AND (status='ACTIVE' OR retirement_reason IN ('hard_exit','disconnected'))",
                &[json!(plugin.id)],
            )?.into_iter().map(|row| row["session_id"].clone()).collect();
            let listening: std::collections::BTreeSet<_> = live_active
                .iter()
                .filter(|row| row["harness"] == plugin.id)
                .filter_map(|row| row["session_id"].as_str())
                .collect();
            let request = json!({"op":"discover_sessions","state_dir":self.state_dir,"env":self.env,
                "retained_session_ids":retained,"listening_session_ids":listening,
                "recent_window_ms":plugin.auto_listen.recent_window_ms.unwrap_or(900_000),"plugin_dir":selected_plugin_dir(&self.state_dir, &plugin)});
            let stopping = self.stopping.clone();
            let cancelled = provider.cancelled.clone();
            let complete = Arc::new(AtomicBool::new(false));
            let done = complete.clone();
            let completion = self.completion.clone();
            let worker = Some(
                thread::Builder::new()
                    .name("cito-discovery".into())
                    .spawn(move || {
                        let _finished = CompletionNotice { done, completion };
                        let response = plugin_request_with_progress(
                            &plugin,
                            &request,
                            DISCOVERY_TIMEOUT,
                            |_| check_running(&stopping).and_then(|()| check_running(&cancelled)),
                        )?;
                        if response["ok"] != true {
                            return Err(crate::support::response_diagnostic(
                                &response,
                                "Session discovery failed",
                            ));
                        }
                        let rows = response["sessions"]
                            .as_array()
                            .ok_or("Invalid discovery sessions")?;
                        Ok(rows
                            .iter()
                            .filter(|row| {
                                row.is_object()
                                    && string(row, "harness") == plugin.id
                                    && !string(row, "session_id").is_empty()
                                    && !string(row, "cwd").trim().is_empty()
                            })
                            .cloned()
                            .map(|mut row| {
                                // Commands belong to harness metadata, never to session discovery.
                                if let Some(fields) = row.as_object_mut() {
                                    fields.remove("reload_command");
                                }
                                if row["needs_reload"] == true {
                                    if let Some(hint) = &plugin.reload_hint {
                                        row["reload_hint"] = json!(hint);
                                    }
                                }
                                row["title"] = json!(string(&row, "title")
                                    .trim()
                                    .chars()
                                    .take(500)
                                    .collect::<String>());
                                row
                            })
                            .collect())
                    })
                    .map_err(|e| format!("Cannot start discovery worker: {e}"))?,
            );
            // Only an admitted worker can consume an explicit refresh generation.
            provider.flight = DiscoveryFlight {
                started_at,
                started_revision,
                started_generation: provider.requested_generation,
                worker,
                complete,
            };
        }
        Ok(changed)
    }

    fn reconcile_badges(
        &mut self,
        state: &LocalState,
        live_active: &[Value],
    ) -> Result<(), String> {
        let providers: HashMap<_, _> = self
            .discovery
            .iter()
            .filter(|p| p.plugin.supports_badges())
            .map(|p| (p.plugin.id.as_str(), p))
            .collect();
        if !providers.is_empty() {
            // Reconcile expiry even without DB mutations or discovery demand.
            let revision = state.db.mutation_revision()?;
            if self.background_discovery
                || providers.values().any(|p| !p.badges_initialized)
                || self
                    .badge_inputs
                    .as_ref()
                    .is_none_or(|(previous, live, at)| {
                        *previous != revision
                            || live != live_active
                            || at.elapsed() >= self.refresh_interval
                    })
            {
                let desired = desired_badges(
                    state,
                    live_active,
                    providers.values().any(|p| !p.badges_initialized),
                    |id| providers.contains_key(id),
                )?;
                self.badge_inputs = Some((revision, live_active.to_vec(), Instant::now()));
                for (target, badge) in &mut self.badges {
                    if !desired.contains_key(target) && badge.desired.badge.is_some() {
                        badge.desired.badge = None;
                        badge.failures = 0;
                        badge.retry_at = Instant::now();
                    }
                }
                for (target, intent) in desired {
                    if let Some(badge) = self.badges.get_mut(&target) {
                        if badge.desired != intent {
                            badge.desired = intent;
                            badge.failures = 0;
                            badge.retry_at = Instant::now();
                        }
                    } else {
                        let provider = providers[target.harness.as_str()];
                        // Clear historical endpoints once per provider generation, not on every scan.
                        if intent.badge.is_some() || !provider.badges_initialized {
                            self.badges.insert(
                                target,
                                Badge {
                                    plugin: provider.plugin.clone(),
                                    cancelled: provider.cancelled.clone(),
                                    desired: intent,
                                    sent: None,
                                    retry_at: Instant::now(),
                                    worker: None,
                                    attempted: None,
                                    failures: 0,
                                },
                            );
                        }
                    }
                }
                for provider in &mut self.discovery {
                    provider.badges_initialized = true;
                }
            }
        }
        self.badges.retain(|_, badge| {
            badge.worker.is_some()
                || (badge.plugin.supports_badges()
                    && (badge.desired.badge.is_some()
                        || (badge.sent.as_ref() != Some(&badge.desired)
                            && badge.failures < INACTIVE_FAILURE_LIMIT)))
        });
        self.start_badges()
    }

    fn reap_discovery(&mut self) -> bool {
        let mut changed = false;
        for provider in &mut self.discovery {
            if provider.flight.worker.is_none()
                || (!provider.flight.complete.load(Ordering::Acquire)
                    && !provider
                        .flight
                        .worker
                        .as_ref()
                        .is_some_and(|worker| worker.is_finished()))
            {
                continue;
            }
            if let Some(worker) = provider.flight.worker.take() {
                let completion = worker.join();
                // Keep retained display data, but never use a superseded refresh
                // to authorize enrollment while its replacement waits for a worker.
                if provider.requested_generation != provider.flight.started_generation
                    || provider.revision.as_ref().is_some_and(|revision| {
                        revision.load(Ordering::SeqCst) != provider.flight.started_revision
                    })
                {
                    provider.stale = true;
                    provider.due = Instant::now();
                    continue;
                }
                let previous_error = provider.error.take();
                let rows = match completion {
                    Ok(Ok(rows)) => Some(rows),
                    Ok(Err(error)) => {
                        eprintln!("cito discovery {}: {error}", provider.plugin.id);
                        provider.error = Some(error);
                        None
                    }
                    Err(_) => {
                        eprintln!("cito discovery {}: worker panicked", provider.plugin.id);
                        provider.error = Some("Discovery worker panicked".into());
                        None
                    }
                };
                provider.stale = rows.is_none()
                    || provider.revision.as_ref().is_some_and(|revision| {
                        revision.load(Ordering::SeqCst) != provider.flight.started_revision
                    });
                let invalidated = provider.stale && rows.is_some();
                changed |= previous_error != provider.error;
                if rows.is_none() {
                    changed |= !provider.cached.is_empty();
                    provider.cached.clear();
                }
                if let Some(rows) = rows {
                    // A refresh already in flight at revocation is not newer evidence,
                    // even if its result is joined after the revocation transaction.
                    changed |= provider.refreshed_at == 0 && !provider.stale;
                    provider.refreshed_at = provider.flight.started_at;
                    provider.refreshed_revision = provider.flight.started_revision;
                    if !provider.stale {
                        // Only fresh observations from this provider can revoke its sent badges.
                        if provider.plugin.supports_badges() {
                            for row in rows.iter().filter(|row| row.get("badge").is_some()) {
                                if let Some(badge) = self.badges.get_mut(&Target::of(row)) {
                                    badge.observe(row);
                                }
                            }
                        }
                        changed |= provider.cached != rows;
                        provider.cached = rows;
                    }
                }
                provider.due = Instant::now()
                    + if invalidated {
                        Duration::ZERO
                    } else {
                        self.refresh_interval
                    };
            }
        }
        changed
    }
    fn reap_badges(&mut self) {
        for badge in self.badges.values_mut() {
            if !badge.worker.as_ref().is_some_and(|w| w.is_finished()) {
                continue;
            }
            if let Some(worker) = badge.worker.take() {
                let completion = worker.join();
                // The sink was replaced during this call; only the new sink can acknowledge it.
                if badge.attempted.is_none() {
                    continue;
                }
                match completion {
                    Ok(Ok(sent)) => {
                        badge.sent = Some(sent);
                        badge.failures = 0;
                    }
                    result => {
                        // A failed call may already have applied an effect. Its
                        // previous acknowledged value cannot suppress a retry.
                        badge.sent = None;
                        if badge.attempted.as_ref() == Some(&badge.desired) {
                            badge.failures = badge.failures.saturating_add(1);
                            badge.retry_at = Instant::now() + badge_retry(badge.failures);
                            eprintln!("cito badge {}: {:?}", badge.plugin.id, result);
                        }
                        // An obsolete failed intent never delays its replacement.
                    }
                }
            }
        }
    }
    fn start_badges(&mut self) -> Result<(), String> {
        let mut capacity =
            MAX_WORKERS.saturating_sub(self.badges.values().filter(|b| b.worker.is_some()).count());
        let mut queued: Vec<_> = self.badges.values_mut().collect();
        queued.sort_by_key(|b| b.desired.badge.is_none());
        for badge in queued {
            if capacity == 0 {
                break;
            }
            if !badge.plugin.supports_badges()
                || badge.worker.is_some()
                || badge.sent.as_ref() == Some(&badge.desired)
                || badge.retry_at > Instant::now()
            {
                continue;
            }
            let plugin = badge.plugin.clone();
            let intent = badge.desired.clone();
            let request = badge_request(&self.state_dir, &self.env, &intent);
            let stopping = self.stopping.clone();
            let cancelled = badge.cancelled.clone();
            badge.worker = Some(
                thread::Builder::new()
                    .name("cito-badge".into())
                    .spawn(move || {
                        send_badge(&plugin, &request, |_| {
                            check_running(&stopping).and_then(|()| check_running(&cancelled))
                        })?;
                        Ok(intent)
                    })
                    .map_err(|e| format!("Cannot start badge worker: {e}"))?,
            );
            badge.attempted = Some(badge.desired.clone());
            capacity -= 1;
        }
        Ok(())
    }

    /// Cancel and join every in-flight request, then clear possibly applied badges
    /// under one deadline without replaying historical cleanup. Call after stopping receivers, outside the
    /// service lock; no DB access is needed. Idempotent; Drop provides a fallback.
    pub fn shutdown(&mut self) -> Result<(), String> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        self.stopping.store(true, Ordering::Release);
        for provider in &mut self.discovery {
            if let Some(worker) = provider.flight.worker.take() {
                let _ = worker.join();
            }
        }
        for badge in self.badges.values_mut() {
            if let Some(worker) = badge.worker.take() {
                badge.sent = worker
                    .join()
                    .ok()
                    .and_then(Result::ok)
                    .filter(|_| badge.attempted.is_some());
            }
        }
        let clears: Vec<_> = self
            .badges
            .values()
            .filter(|badge| {
                badge.plugin.supports_badges()
                    && (badge.desired.badge.is_some()
                        || badge.sent.as_ref().is_some_and(|i| i.badge.is_some())
                        || badge.attempted.as_ref().is_some_and(|i| i.badge.is_some()))
            })
            .filter_map(|badge| {
                let mut intent = badge.desired.clone();
                intent.badge = None;
                (badge.sent.as_ref() != Some(&intent)).then(|| {
                    (
                        &badge.plugin,
                        badge_request(&self.state_dir, &self.env, &intent),
                    )
                })
            })
            .collect();
        Self::clear_badges(&clears)
    }

    /// Offline retirement has no running receivers. Clear once per endpoint,
    /// using the newest binding first, without starting discovery or retries.
    pub(super) fn clear_retired_badges(&self, retired: &[Value]) -> Result<(), String> {
        let mut seen = std::collections::BTreeSet::new();
        let clears: Vec<_> = retired
            .iter()
            .filter_map(|row| {
                let target = Target::of(row);
                let provider = self
                    .discovery
                    .iter()
                    .find(|p| p.plugin.id == target.harness)?;
                if !provider.plugin.supports_badges() || !seen.insert(target) {
                    return None;
                }
                let intent = Intent {
                    session_id: string(row, "session_id").into(),
                    endpoint_pid: endpoint_pid(row),
                    badge: None,
                };
                Some((
                    &provider.plugin,
                    badge_request(&self.state_dir, &self.env, &intent),
                ))
            })
            .collect();
        Self::clear_badges(&clears)
    }

    fn clear_badges(clears: &[(&PluginDescriptor, Value)]) -> Result<(), String> {
        let mut errors = Vec::new();
        let deadline = Instant::now() + BADGE_TIMEOUT;
        for chunk in clears.chunks(MAX_WORKERS) {
            if Instant::now() >= deadline {
                errors.push("Badge shutdown deadline exceeded".into());
                break;
            }
            thread::scope(|scope| {
                let mut workers = Vec::new();
                for (plugin, request) in chunk {
                    match thread::Builder::new()
                        .name("cito-badge-clear".into())
                        .spawn_scoped(scope, move || {
                            send_badge(plugin, request, |_| {
                                if Instant::now() >= deadline {
                                    Err("Badge shutdown deadline exceeded".into())
                                } else {
                                    Ok(())
                                }
                            })
                        }) {
                        Ok(worker) => workers.push(worker),
                        Err(error) => {
                            errors.push(format!("Cannot start badge clear worker: {error}"))
                        }
                    }
                }
                for worker in workers {
                    match worker.join() {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => errors.push(error),
                        Err(_) => errors.push("Badge shutdown worker panicked".into()),
                    }
                }
            });
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }
}
impl Drop for SessionActivity {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}
fn check_running(stopping: &AtomicBool) -> Result<(), String> {
    if stopping.load(Ordering::Acquire) {
        Err("Session activity stopped".into())
    } else {
        Ok(())
    }
}
fn endpoint_pid(row: &Value) -> Option<u64> {
    row["endpoint_pid"].as_u64().filter(|pid| *pid > 0)
}
fn badge_request(state_dir: &std::path::Path, env: &Value, intent: &Intent) -> Value {
    json!({"op":"update_badge","endpoint_pid":intent.endpoint_pid,"session_id":intent.session_id,
        "badge":intent.badge_text(),"unread_count":intent.badge.as_ref().map(|badge| badge.unread_count),
        "state_dir":state_dir,"env":env})
}
fn send_badge(
    plugin: &PluginDescriptor,
    request: &Value,
    progress: impl FnMut(Duration) -> Result<(), String>,
) -> Result<(), String> {
    let response = plugin_request_with_progress(plugin, request, BADGE_TIMEOUT, progress)?;
    if response["ok"] == true {
        Ok(())
    } else {
        Err(crate::support::response_diagnostic(
            &response,
            "Session badge update failed",
        ))
    }
}

fn desired_badges(
    state: &LocalState,
    live_active: &[Value],
    include_history: bool,
    supports_badges: impl Fn(&str) -> bool,
) -> Result<BTreeMap<Target, Intent>, String> {
    // Probe every live key independently of the bounded, one-time startup sweep.
    let keys: Vec<_> = live_active
        .iter()
        .map(|r| [&r["hub"], &r["listener_id"]])
        .collect();
    let rows = state.db.query(
        "SELECT l.*, EXISTS(SELECT 1 FROM session_custom_titles t
            WHERE t.harness=l.harness AND t.session_id=l.session_id) AS custom_title
         FROM local_listeners l WHERE harness != 'human' AND l.rowid IN (
             SELECT rowid FROM (SELECT rowid FROM local_listeners WHERE harness!='human' ORDER BY rowid DESC LIMIT ?)
             UNION SELECT a.rowid FROM json_each(?) k CROSS JOIN local_listeners a
             WHERE a.hub=json_extract(k.value,'$[0]') AND a.listener_id=json_extract(k.value,'$[1]'))
         ORDER BY (status='ACTIVE') DESC,binding_generation DESC,hub ASC,listener_id ASC",
        &[json!(if include_history { HISTORICAL_BADGES } else { 0 }),json!(json!(keys).to_string())],
    )?;
    let is_live = |row: &Value| {
        row["status"] == "ACTIVE"
            && live_active.iter().any(|live| {
                [
                    "hub",
                    "listener_id",
                    "owner_token",
                    "binding_generation",
                    "harness",
                    "session_id",
                    "endpoint_pid",
                ]
                .iter()
                .all(|key| live[*key] == row[*key])
            })
    };
    let mut groups: BTreeMap<Target, Vec<&Value>> = BTreeMap::new();
    for row in rows
        .iter()
        .filter(|row| supports_badges(string(row, "harness")))
    {
        groups.entry(Target::of(row)).or_default().push(row);
    }
    let mut desired = BTreeMap::new();
    for (key, rows) in groups {
        // Input ordering preserves the baseline's ACTIVE/generation/hub tie-break.
        // A live session outranks historical rows sharing a switched endpoint.
        let mut live = rows.iter().copied().filter(|row| is_live(row)).peekable();
        let (target, badge) = if let Some(target) = live.peek().copied() {
            let mut unread = 0;
            for row in live.filter(|row| row["session_id"] == target["session_id"]) {
                unread +=
                    state.unread_count(string(row, "hub"), string(row, "listener_id"), true)?;
            }
            (
                target,
                Some(BadgeContent {
                    text: format_badge(target, unread),
                    unread_count: unread,
                }),
            )
        } else {
            (rows[0], None)
        };
        desired.insert(
            key,
            Intent {
                session_id: string(target, "session_id").into(),
                endpoint_pid: endpoint_pid(target),
                badge,
            },
        );
    }
    Ok(desired)
}

fn format_badge(row: &Value, unread: u64) -> String {
    let owner = row["owner_user"]
        .as_str()
        .filter(|user| !user.trim().is_empty())
        .unwrap_or_else(|| string(row, "user"));
    let owner_slug = normalize_slug(owner);
    // A canonical owner-based ID does not describe the session.
    let slug = string(row, "public_id")
        .rsplit_once('-')
        .filter(|(prefix, _)| !prefix.is_empty() && *prefix != owner_slug)
        .map(|(prefix, _)| prefix.to_owned())
        .unwrap_or_else(|| {
            let repo = string(row, "repo").rsplit('/').next().unwrap_or("");
            let cwd = std::path::Path::new(string(row, "cwd"))
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            let title = string(row, "title");
            // SQLite projects EXISTS as an integer; projected JSON rows use a boolean.
            let custom = row["custom_title"] == true || row["custom_title"] == 1;
            [
                Some(string(row, "tag")),
                custom.then_some(title),
                Some(repo),
                Some(cwd),
                (!is_generic_session_label(title, owner, "")).then_some(title),
            ]
            .into_iter()
            .flatten()
            .filter_map(normalize_hub_name)
            .map(|slug| slug.to_ascii_lowercase())
            .find(|slug| slug != "session" && *slug != owner_slug)
            .unwrap_or_else(|| string(row, "harness").to_owned())
        });
    let short: String = slug.chars().take(12).collect();
    let short = short.trim_end_matches('-');
    let short = if short.is_empty() {
        string(row, "harness")
    } else {
        short
    };
    if unread > 0 {
        format!("Cito · {short} ({unread})")
    } else {
        format!("Cito · {short}")
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf};

    // Actual one-request NDJSON executable: the existing runner owns all pipes,
    // deadlines, process groups and cleanup. Options vary behavior, not the seam.
    const PROVIDER: &str = r#"
import json, os, pathlib, subprocess, sys, time
root = pathlib.Path(__file__).parent
opts = json.loads((root / 'options.json').read_text())
req = json.loads(sys.stdin.readline())
assert req['plugin_dir'] == str(root)
for key in ['HOME', 'CITO_STATE_DIR', 'CITO_CONFIG_PATH']:
    assert os.environ[key] == req['env'][key]
    assert str(root.parent) in os.environ[key]
def record(stage, **rest):
    with (root / 'calls.jsonl').open('a') as log:
        log.write(json.dumps(dict(stage=stage, pid=os.getpid(), at=time.time(), req=req, **rest)) + '\n')
record('start')
if req['op'] == 'update_badge':
    previous = root / ('active-pid-' + str(req.get('endpoint_pid') or req['session_id']))
    if previous.exists():
        try:
            os.kill(int(previous.read_text()), 0)
        except ProcessLookupError:
            pass
        else:
            record('overlap')
            raise RuntimeError('overlapping badge requests')
    previous.write_text(str(os.getpid()))
if opts.get('descendant') and req['op'] == 'discover_sessions':
    child = subprocess.Popen(['/bin/sleep', '30'])
    record('child', child_pid=child.pid)
time.sleep(opts.get('discovery_delay' if req['op'] == 'discover_sessions' else 'badge_delay', 0))
if req['op'] == 'discover_sessions':
    response = dict(ok=True, sessions=opts.get('sessions', []))
    if opts.get('malformed'):
        print('invalid json', flush=True)
        sys.exit(0)
else:
    (root / 'effect.json').write_text(json.dumps(req))
    fail = opts.get('fail_once') and not (root / 'failed').exists()
    if fail:
        (root / 'failed').touch()
    response = dict(ok=not fail)
    previous.unlink(missing_ok=True)
response = opts.get('response', response)
record('end', response=response)
print(json.dumps(response), flush=True)
"#;

    struct Fixture {
        dir: PathBuf,
        config: NativeConfig,
        state: LocalState,
        plugins: LoadedPlugins,
    }
    impl Fixture {
        fn new() -> Result<Self, String> {
            let dir = std::env::temp_dir().join(format!(
                "cito-session-activity-{}",
                crate::plugins::random_uuid_v4()
            ));
            fs::create_dir_all(dir.join("home")).map_err(|e| e.to_string())?;
            fs::write(dir.join("config.json"), "{}").map_err(|e| e.to_string())?;
            let config = NativeConfig {
                state_dir: dir.join("state"),
                config_path: dir.join("config.json"),
                home_dir: dir.join("home"),
                daemon_port: 0,
                user: "alice".into(),
                default_hub: "local".into(),
            };
            let state = LocalState::open(&config.state_dir)?;
            Ok(Self {
                dir,
                config,
                state,
                plugins: LoadedPlugins {
                    plugins: Vec::new(),
                    rejected_ids: HashSet::new(),
                },
            })
        }
        fn provider(&mut self, id: &str, options: Value) -> Result<(), String> {
            let path = self.dir.join(id);
            fs::create_dir_all(&path).map_err(|e| e.to_string())?;
            fs::write(path.join("provider.py"), PROVIDER).map_err(|e| e.to_string())?;
            fs::write(path.join("options.json"), options.to_string()).map_err(|e| e.to_string())?;
            let mut manifest = json!({
                "id":id,"kind":"agent","displayName":id,"sfSymbol":"bolt","tint":"blue",
                "reloadHint":options["reloadHint"],"pidBound":options["pidBound"],
                "command":["/usr/bin/env", format!("HOME={}", self.config.home_dir.display()),
                    format!("CITO_STATE_DIR={}", self.config.state_dir.display()),
                    format!("CITO_CONFIG_PATH={}", self.config.config_path.display()),
                    "/usr/bin/python3",path.join("provider.py")],
            });
            for field in ["reloadCommand", "supportsBadges"] {
                if let Some(value) = options.get(field) {
                    manifest[field] = value.clone();
                }
            }
            self.plugins
                .plugins
                .push(crate::plugins::parse_manifest(&path, false, &manifest)?);
            Ok(())
        }
        fn records(&self, id: &str) -> Vec<Value> {
            fs::read_to_string(self.dir.join(id).join("calls.jsonl"))
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect()
        }
        fn calls(&self, id: &str, op: &str) -> Vec<Value> {
            self.records(id)
                .into_iter()
                .filter(|row| row["stage"] == "start" && row["req"]["op"] == op)
                .collect()
        }
        fn effect(&self, id: &str) -> Option<Value> {
            fs::read_to_string(self.dir.join(id).join("effect.json"))
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
        }
        fn listener(
            &self,
            hub: &str,
            session: &str,
            pid: Option<u64>,
            generation: u64,
        ) -> Result<Value, String> {
            self.state.db.execute("INSERT INTO local_listeners(hub,listener_id,public_id,principal_id,owner_user,host_id,host_name,harness,session_id,endpoint_pid,cwd,title,about,scope,status,binding_generation,owner_token,hub_url) VALUES(?,'c_abcdefghijkl','abcdefghijk--more-abcdefghijkl','none#alice','alice','host','host','agent',?,?,'/workspace','Target','','workspace','ACTIVE',?,'owner','local://')",&[json!(hub),json!(session),json!(pid),json!(generation)])?;
            self.state
                .listener(hub, "c_abcdefghijkl")?
                .ok_or_else(|| "Missing listener".into())
        }
        fn seed(
            &self,
            hub: &str,
            id: &str,
            state: &str,
            acked: Value,
            expires: u64,
        ) -> Result<(), String> {
            self.state.db.execute("INSERT INTO local_signals(hub,signal_id,listener_id,seq,binding_generation,from_user,from_host_name,from_title,message,created_at,expires_at_ms,state,acknowledged_at_ms,hub_url,principal_id) VALUES(?,?,'c_abcdefghijkl',1,1,'bob','remote','Sender','hello','2026-01-01T00:00:00.000Z',?,?,?,'local://','none#alice')",&[json!(hub),json!(id),json!(expires),json!(state),acked])?;
            Ok(())
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
    fn pump(
        activity: &mut SessionActivity,
        f: &Fixture,
        live: &[Value],
        ready: impl Fn(&SessionActivity) -> bool,
    ) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            activity.tick(&f.state, live)?;
            if ready(activity) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("Session activity test timed out".into());
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
    fn alive(pid: u64) -> bool {
        // SAFETY: signal zero only checks the fixture-owned process's existence.
        unsafe { libc::kill(pid as i32, 0) == 0 }
    }
    fn assert_reaped(f: &Fixture) {
        let pids: HashSet<_> = f
            .plugins
            .plugins
            .iter()
            .flat_map(|p| f.records(&p.id))
            .flat_map(|row| [row["pid"].as_u64(), row["child_pid"].as_u64()])
            .flatten()
            .collect();
        let deadline = Instant::now() + Duration::from_secs(2);
        while pids.iter().any(|pid| alive(*pid)) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            pids.iter().all(|pid| !alive(*pid)),
            "Fixture process survived shutdown: {pids:?}"
        );
    }

    #[test]
    fn paused_badges_skip_idle_sql_but_reconcile_mutations_liveness_and_expiry(
    ) -> Result<(), String> {
        let mut f = Fixture::new()?;
        f.provider("agent", json!({}))?;
        let mut activity = SessionActivity::new(&f.config, &f.plugins);
        activity.discovery_demand(false, HashSet::new());
        activity.tick(&f.state, &[])?;
        // DDL does not change SQLite's row-mutation counter. A scan now would
        // fail, making this sensitive to accidental unconditional reconciliation.
        f.state.db.execute(
            "ALTER TABLE local_listeners RENAME TO hidden_listeners",
            &[],
        )?;
        for _ in 0..5 {
            activity.tick(&f.state, &[])?;
        }
        f.state
            .db
            .execute("INSERT INTO daemon_owner VALUES(1,42,1234)", &[])?;
        assert!(
            activity.tick(&f.state, &[]).is_err(),
            "A local mutation must request reconciliation"
        );
        f.state.db.execute(
            "ALTER TABLE hidden_listeners RENAME TO local_listeners",
            &[],
        )?;
        activity.tick(&f.state, &[])?;
        f.state.db.execute(
            "ALTER TABLE local_listeners RENAME TO hidden_listeners",
            &[],
        )?;
        assert!(
            activity
                .tick(&f.state, &[json!({"listener_id":"new"})])
                .is_err(),
            "Liveness changes must request reconciliation"
        );

        f.state.db.execute(
            "ALTER TABLE hidden_listeners RENAME TO local_listeners",
            &[],
        )?;
        let mut expiring =
            SessionActivity::with_refresh_interval(&f.config, &f.plugins, Duration::ZERO);
        expiring.discovery_demand(false, HashSet::new());
        expiring.tick(&f.state, &[])?;
        f.state.db.execute(
            "ALTER TABLE local_listeners RENAME TO hidden_listeners",
            &[],
        )?;
        assert!(
            expiring.tick(&f.state, &[]).is_err(),
            "Expiry requires fallback reconciliation without mutation or liveness changes"
        );
        Ok(())
    }

    #[test]
    fn badge_capability_reload_leaves_other_providers_settled() -> Result<(), String> {
        let mut f = Fixture::new()?;
        f.provider("agent", json!({}))?; // Legacy manifest: still supports badges.
        f.provider(
            "other",
            json!({"supportsBadges":false,"sessions":[
                {"harness":"other","session_id":"s","cwd":"/workspace"}
            ]}),
        )?;
        f.listener("local", "historical", Some(42), 1)?;
        let mut other = f.listener("work", "s", Some(42), 1)?;
        f.state.db.execute(
            "UPDATE local_listeners SET harness='other' WHERE hub='work'",
            &[],
        )?;
        other["harness"] = json!("other");
        let live = &[other];
        let mut activity = SessionActivity::new(&f.config, &f.plugins);
        pump(&mut activity, &f, live, |a| {
            a.badges.is_empty() && a.candidates().any(|row| row["harness"] == "other")
        })?;
        assert_eq!(f.calls("agent", "update_badge").len(), 1);
        assert!(f.calls("other", "update_badge").is_empty());

        f.plugins.plugins.retain(|p| p.id != "other");
        f.provider("other", json!({"supportsBadges":true}))?;
        drop(activity.reload(&f.config, &f.plugins, &HashSet::from(["other".into()])));
        pump(&mut activity, &f, live, |a| {
            a.badges
                .get(&Target::of(&live[0]))
                .is_some_and(|b| b.sent.as_ref() == Some(&b.desired))
        })?;
        assert_eq!(f.calls("agent", "update_badge").len(), 1);
        assert_eq!(f.calls("other", "update_badge").len(), 1);

        f.plugins.plugins.retain(|p| p.id != "other");
        f.provider("other", json!({"supportsBadges":false}))?;
        drop(activity.reload(&f.config, &f.plugins, &HashSet::from(["other".into()])));
        activity.tick(&f.state, live)?;
        activity.shutdown()?;
        assert_eq!(f.calls("agent", "update_badge").len(), 1);
        assert_eq!(f.calls("other", "update_badge").len(), 1);
        Ok(())
    }

    #[test]
    fn discovery_projects_manifest_reload_hint_and_preserves_legacy_copy() -> Result<(), String> {
        let mut f = Fixture::new()?;
        f.provider("agent", json!({"reloadCommand":"/refresh", "reloadHint":"Reload the integration", "sessions":[
            {"harness":"agent","cwd":"/repo","session_id":"pending","needs_reload":true,"reload_hint":"Provider-local copy"},
            {"harness":"agent","cwd":"/repo","session_id":"ready","needs_reload":false,"reload_command":"obsolete"}
        ]}))?;
        f.provider("legacy", json!({"sessions":[
            {"harness":"legacy","cwd":"/repo","session_id":"legacy","needs_reload":true,"reload_hint":"Legacy reload instructions"}
        ]}))?;
        let mut activity = SessionActivity::new(&f.config, &f.plugins);
        pump(&mut activity, &f, &[], |a| a.candidates().count() == 3)?;
        let hint = |id| {
            activity
                .candidates()
                .find(|row| row["session_id"] == id)
                .unwrap()["reload_hint"]
                .clone()
        };
        assert_eq!(hint("pending"), "Reload the integration");
        assert_eq!(hint("ready"), Value::Null);
        assert_eq!(hint("legacy"), "Legacy reload instructions");
        for row in activity.candidates() {
            assert!(row.get("reload_command").is_none());
        }
        activity.shutdown()?;
        Ok(())
    }

    #[test]
    fn discovery_badge_observation_repairs_a_reloaded_endpoint() -> Result<(), String> {
        let mut f = Fixture::new()?;
        let candidate = json!({"harness":"agent","session_id":"s","cwd":"/repo","endpoint_pid":42,"badge":"Cito · abcdefghijk"});
        f.provider("agent", json!({"sessions":[candidate]}))?;
        f.provider("other", json!({}))?;
        let live = vec![f.listener("local", "s", Some(42), 1)?];
        let mut activity = SessionActivity::new(&f.config, &f.plugins);
        pump(&mut activity, &f, &live, |a| {
            !a.discovery_pending()
                && a.badges
                    .values()
                    .all(|badge| badge.sent.as_ref() == Some(&badge.desired))
        })?;
        let before = f.calls("agent", "update_badge").len();
        fs::write(f.dir.join("agent/options.json"),json!({"sessions":[{"harness":"agent","session_id":"s","cwd":"/repo","endpoint_pid":42,"badge":null}]}).to_string()).map_err(|e|e.to_string())?;
        activity.refresh_discovery();
        pump(&mut activity, &f, &live, |a| {
            !a.discovery_pending()
                && f.calls("agent", "update_badge").len() > before
                && a.badges
                    .values()
                    .all(|badge| badge.sent.as_ref() == Some(&badge.desired))
        })?;
        assert_eq!(f.effect("agent").unwrap()["badge"], "Cito · abcdefghijk");

        // The old mismatch is still cached. An unrelated provider completing a
        // scan must not replay that observation against the now-settled badge.
        let settled = f.calls("agent", "update_badge").len();
        activity.mark_stale("other");
        pump(&mut activity, &f, &live, |a| !a.discovery_pending())?;
        let badge = &activity.badges[&Target::of(&live[0])];
        assert!(badge.worker.is_none());
        assert_eq!(badge.sent.as_ref(), Some(&badge.desired));
        assert_eq!(f.calls("agent", "update_badge").len(), settled);
        activity.shutdown()?;
        Ok(())
    }

    #[test]
    fn discovery_concurrent_deadline_failure_isolation_and_cache_only_read() -> Result<(), String> {
        let mut f = Fixture::new()?;
        f.provider(
            "fast",
            json!({"discovery_delay":0.2,"sessions":[{"harness":"fast","cwd":"/repo","session_id":"one"}]}),
        )?;
        f.provider("slow", json!({"discovery_delay":30,"descendant":true}))?;
        f.provider("invalid", json!({"malformed":true}))?;
        f.provider(
            "other",
            json!({"discovery_delay":0.2,"sessions":[{"harness":"other","cwd":"/repo","session_id":"two"}]}),
        )?;
        let mut activity = SessionActivity::new(&f.config, &f.plugins);
        let started = Instant::now();
        activity.tick(&f.state, &[])?;
        assert!(started.elapsed() < Duration::from_millis(200));
        pump(&mut activity, &f, &[], |a| a.available(&[], 1).len() == 2).map_err(|e| {
            format!(
                "{e}; fast={:?}; other={:?}",
                f.records("fast"),
                f.records("other")
            )
        })?;
        assert!(
            started.elapsed() < Duration::from_millis(1400),
            "Fast providers waited for slow provider"
        );
        let read = Instant::now();
        for _ in 0..100 {
            assert_eq!(activity.available(&[], 1).len(), 2);
        }
        assert!(read.elapsed() < Duration::from_millis(100));
        pump(&mut activity, &f, &[], |a| {
            a.discovery.iter().all(|p| p.flight.worker.is_none())
        })?;
        assert!(started.elapsed() < Duration::from_secs(3));
        assert_eq!(f.calls("fast", "discover_sessions").len(), 1);
        assert_eq!(f.calls("other", "discover_sessions").len(), 1);
        let fast_end = f
            .records("fast")
            .into_iter()
            .find(|r| r["stage"] == "end")
            .ok_or("Missing completion")?["at"]
            .as_f64()
            .ok_or("Missing time")?;
        let other_start = f.calls("other", "discover_sessions")[0]["at"]
            .as_f64()
            .ok_or("Missing time")?;
        assert!(other_start < fast_end, "Providers ran sequentially");
        activity.shutdown()?;
        assert_reaped(&f);
        Ok(())
    }

    #[test]
    fn discovery_status_only_scans_on_cold_start_and_preserves_errors_during_retry(
    ) -> Result<(), String> {
        let mut f = Fixture::new()?;
        f.provider(
            "agent",
            json!({"response":{"ok":false,"message":"Provider unavailable"}}),
        )?;
        let mut activity = SessionActivity::with_refresh_interval(
            &f.config,
            &f.plugins,
            Duration::from_millis(100),
        );
        activity.tick(&f.state, &[])?;
        assert_eq!(activity.discovery[0].refreshed_at, 0);
        assert!(activity.discovery[0].flight.worker.is_some());
        assert_eq!(activity.discovery_status()[0]["status"], "scanning");
        pump(&mut activity, &f, &[], |a| !a.discovery_pending())?;
        assert_eq!(activity.discovery[0].refreshed_at, 0);
        assert_eq!(activity.discovery_status()[0]["status"], "error");
        let error = activity.discovery_status()[0]["error"].clone();
        assert_eq!(error, "Provider unavailable");

        let sessions =
            vec![json!({"harness":"agent","session_id":"one","cwd":"/repo","title":"Current"})];
        fs::write(
            f.dir.join("agent/options.json"),
            json!({"sessions":sessions}).to_string(),
        )
        .map_err(|e| e.to_string())?;
        activity.refresh_discovery();
        activity.tick(&f.state, &[])?;
        assert!(activity.discovery[0].flight.worker.is_some());
        assert_eq!(activity.discovery_status()[0]["status"], "error");
        assert_eq!(activity.discovery_status()[0]["error"], error);
        pump(&mut activity, &f, &[], |a| !a.discovery_pending())?;
        assert!(activity.discovery[0].refreshed_at > 0);
        assert_eq!(activity.discovery_status()[0]["status"], "ready");
        assert!(activity.discovery_status()[0]["error"].is_null());
        assert_eq!(activity.available(&[], 1), sessions);

        // Both explicit refresh and periodic discovery retain the visible inventory.
        for explicit in [true, false] {
            if explicit {
                activity.refresh_discovery();
            }
            pump(&mut activity, &f, &[], |a| a.discovery_pending())?;
            assert_eq!(activity.discovery_status()[0]["status"], "ready");
            assert_eq!(activity.discovery[0].cached, sessions);
            assert_eq!(activity.available(&[], 1), sessions);
            pump(&mut activity, &f, &[], |a| !a.discovery_pending())?;
            assert_eq!(activity.discovery_status()[0]["status"], "ready");
        }

        activity.remove_candidates("agent");
        assert_eq!(activity.discovery[0].refreshed_at, 0);
        assert!(activity.discovery[0].cached.is_empty());
        assert!(activity.discovery[0].error.is_none());
        activity.tick(&f.state, &[])?;
        assert!(activity.discovery[0].flight.worker.is_some());
        assert_eq!(activity.discovery_status()[0]["status"], "scanning");
        pump(&mut activity, &f, &[], |a| !a.discovery_pending())?;
        assert_eq!(activity.discovery_status()[0]["status"], "ready");
        assert_eq!(activity.available(&[], 1), sessions);
        activity.shutdown()?;
        Ok(())
    }

    #[test]
    fn reload_cancels_changed_discovery_without_interrupting_an_unrelated_provider(
    ) -> Result<(), String> {
        let mut f = Fixture::new()?;
        f.provider("changed", json!({"discovery_delay":1.2}))?;
        f.provider("unchanged", json!({"discovery_delay":0.4}))?;
        let mut activity = SessionActivity::new(&f.config, &f.plugins);
        pump(&mut activity, &f, &[], |_| {
            ["changed", "unchanged"]
                .into_iter()
                .all(|id| !f.calls(id, "discover_sessions").is_empty())
        })?;
        let original = f.calls("changed", "discover_sessions")[0]["pid"].clone();
        fs::write(f.dir.join("changed/options.json"), json!({"sessions":[{"harness":"changed","session_id":"replacement","cwd":"/workspace"}]}).to_string()).map_err(|e| e.to_string())?;
        drop(activity.reload(&f.config, &f.plugins, &HashSet::from(["changed".into()])));
        pump(&mut activity, &f, &[], |a| {
            !a.discovery_pending() && a.candidates().any(|row| row["session_id"] == "replacement")
        })?;
        assert!(!f
            .records("changed")
            .iter()
            .any(|r| r["pid"] == original && r["stage"] == "end"));
        assert_eq!(f.calls("unchanged", "discover_sessions").len(), 1);
        assert!(f.records("unchanged").iter().any(|r| r["stage"] == "end"));
        activity.shutdown()?;
        assert_reaped(&f);
        Ok(())
    }

    #[test]
    fn refresh_during_inflight_discovery_runs_the_new_generation_without_reap_delay(
    ) -> Result<(), String> {
        let mut f = Fixture::new()?;
        f.provider(
            "agent",
            json!({"discovery_delay":0.08,"sessions":[{"harness":"agent","session_id":"old","cwd":"/repo"}]}),
        )?;
        let mut activity = SessionActivity::new(&f.config, &f.plugins);
        pump(&mut activity, &f, &[], |_| {
            !f.calls("agent", "discover_sessions").is_empty()
        })?;
        fs::write(
            f.dir.join("agent/options.json"),
            json!({"sessions":[{"harness":"agent","session_id":"new","cwd":"/repo"}]}).to_string(),
        )
        .map_err(|e| e.to_string())?;
        activity.refresh_discovery();
        // With the provider temporarily ineligible for a new worker, reaping
        // the old completion must not make its candidate enrollable or visible.
        activity.discovery_demand(false, HashSet::new());
        pump(&mut activity, &f, &[], |a| !a.discovery_pending())?;
        assert_eq!(f.calls("agent", "discover_sessions").len(), 1);
        assert_eq!(activity.candidates().count(), 0);
        assert!(activity.available(&[], 1).is_empty());
        activity.discovery_demand(false, HashSet::from(["agent".to_owned()]));
        pump(&mut activity, &f, &[], |a| {
            a.candidates().any(|r| r["session_id"] == "new")
        })?;
        assert_eq!(f.calls("agent", "discover_sessions").len(), 2);
        assert!(!activity.candidates().any(|r| r["session_id"] == "old"));
        assert_eq!(activity.discovery_status()[0]["status"], "ready");
        activity.shutdown()?;
        Ok(())
    }
    #[test]
    fn subprocess_discovery_badge_and_setup_use_canonical_diagnostics() -> Result<(), String> {
        let mut f = Fixture::new()?;
        let rejection = json!({"ok":false,"error_code":"PROVIDER_OFFLINE","message":"The provider is unavailable","extra":{"private":"not displayed"}});
        f.provider("agent", json!({"response":rejection}))?;
        let mut activity = SessionActivity::new(&f.config, &f.plugins);
        pump(&mut activity, &f, &[], |a| {
            a.discovery_status()[0]["status"] == "error"
        })?;
        assert_eq!(
            activity.discovery_status()[0]["error"],
            "PROVIDER_OFFLINE: The provider is unavailable"
        );
        let request = badge_request(
            &f.config.state_dir,
            &activity.env,
            &Intent {
                session_id: "session".into(),
                endpoint_pid: None,
                badge: Some(BadgeContent {
                    text: "1".into(),
                    unread_count: 1,
                }),
            },
        );
        assert_eq!(
            send_badge(&f.plugins.plugins[0], &request, |_| Ok(())).unwrap_err(),
            "PROVIDER_OFFLINE: The provider is unavailable"
        );
        activity.remove_candidates("agent");
        assert!(activity.discovery_status()[0]["error"].is_null());
        fs::write(
            f.dir.join("agent/options.json"),
            json!({"response":{"sessions":[]}}).to_string(),
        )
        .map_err(|e| e.to_string())?;
        activity.refresh_discovery();
        pump(&mut activity, &f, &[], |a| {
            a.discovery_status()[0]["status"] == "error"
        })?;
        assert_eq!(
            activity.discovery_status()[0]["error"],
            "Session discovery failed",
            "A missing ok is not success"
        );
        assert_eq!(
            send_badge(&f.plugins.plugins[0], &request, |_| Ok(())).unwrap_err(),
            "Session badge update failed"
        );
        activity.shutdown()?;
        let mut plugin = f.plugins.plugins[0].clone();
        plugin.command = vec![
            "/usr/bin/python3".into(),
            "-c".into(),
            format!(
                "import json,sys; json.load(sys.stdin); print({:?})",
                rejection.to_string()
            ),
        ];
        assert_eq!(
            crate::setup::try_inspect_plugin_setup(&plugin).unwrap_err(),
            "PROVIDER_OFFLINE: The provider is unavailable"
        );
        assert_eq!(
            crate::setup::apply_plugin_setup(&plugin, false, false).unwrap_err(),
            "PROVIDER_OFFLINE: The provider is unavailable"
        );
        let status = crate::setup::inspect_setup_json(
            &f.config.state_dir,
            &f.config.config_path,
            &f.config.home_dir,
            &LoadedPlugins {
                plugins: vec![plugin],
                rejected_ids: HashSet::new(),
            },
        );
        assert_eq!(status["harnesses"][0]["status"], "error");
        assert!(status["harnesses"][0]["configured"].is_null());
        assert!(status["harnesses"][0]["error"]
            .as_str()
            .unwrap()
            .contains("provider is unavailable"));
        Ok(())
    }
    #[test]
    fn discovery_failure_revocation_and_recovery_use_provider_results() -> Result<(), String> {
        let mut f = Fixture::new()?;
        let candidate = json!({"harness":"agent","session_id":"kept","cwd":"/repo","title":"Work"});
        f.provider("agent", json!({"sessions":[candidate]}))?;
        let mut activity = SessionActivity::new(&f.config, &f.plugins);
        activity.discovery_demand(false, HashSet::from(["agent".into()]));
        let refresh = |a: &mut SessionActivity, options: Value| -> Result<(), String> {
            fs::write(f.dir.join("agent/options.json"), options.to_string())
                .map_err(|e| e.to_string())?;
            a.refresh_discovery();
            a.tick(&f.state, &[])?;
            assert!(a.discovery_pending());
            assert_eq!(a.candidates().count(), 0);
            Ok(())
        };
        for failure in [json!({"malformed":true}), json!({"response":{"ok":false}})] {
            let started = now_ms();
            refresh(&mut activity, json!({"sessions":[candidate]}))?;
            let launched = now_ms();
            pump(&mut activity, &f, &[], |a| !a.discovery_pending())?;
            let fresh = activity
                .candidates()
                .next()
                .ok_or("Missing confirmed candidate")?;
            assert!((started..=launched).contains(&fresh["discovered_at"].as_u64().unwrap()));
            assert_eq!(activity.available(&[], 1), vec![candidate.clone()]);
            refresh(&mut activity, failure)?;
            pump(&mut activity, &f, &[], |a| !a.discovery_pending())?;
            assert_eq!(activity.discovery_status()[0]["status"], "error");
            assert!(activity.available(&[], 1).is_empty());
            assert_eq!(activity.candidates().count(), 0);
        }
        let long = "é".repeat(501);
        let mut replacement = candidate.clone();
        replacement["title"] = json!(format!("  {long}  "));
        refresh(&mut activity, json!({"sessions":[replacement]}))?;
        pump(&mut activity, &f, &[], |a| !a.discovery_pending())?;
        replacement["title"] = json!("é".repeat(500));
        assert_eq!(activity.available(&[], 1), vec![replacement.clone()]);
        f.state.clone().invalidate_discovery("agent")?;
        assert_eq!(activity.candidates().count(), 0);
        refresh(&mut activity, json!({"sessions":[candidate]}))?;
        f.state.invalidate_discovery("agent")?;
        pump(&mut activity, &f, &[], |a| !a.discovery_pending())?;
        assert_eq!(activity.candidates().count(), 0);
        assert_eq!(activity.available(&[], 1), vec![replacement]);
        refresh(&mut activity, json!({"sessions":[]}))?;
        pump(&mut activity, &f, &[], |a| !a.discovery_pending())?;
        assert_eq!(activity.discovery_status()[0]["status"], "ready");
        assert!(activity.available(&[], 1).is_empty());
        Ok(())
    }

    #[test]
    fn failed_discovery_preparation_leaves_explicit_refresh_pending() -> Result<(), String> {
        let mut f = Fixture::new()?;
        f.provider(
            "agent",
            json!({"sessions":[{"harness":"agent","session_id":"ready","cwd":"/repo"}]}),
        )?;
        let mut activity = SessionActivity::new(&f.config, &f.plugins);
        activity.discovery_demand(false, HashSet::from(["agent".into()]));
        activity.tick(&f.state, &[])?;
        activity.refresh_discovery();

        // DDL does not advance the row-mutation counter, so badge reconciliation
        // stays idle and the retained-session query fails during discovery admission.
        f.state.db.execute(
            "ALTER TABLE local_listeners RENAME TO hidden_listeners",
            &[],
        )?;
        assert!(activity
            .tick(&f.state, &[])
            .is_err_and(|error| error.contains("no such table: local_listeners")));
        assert!(!activity.discovery_pending());
        assert!(f.calls("agent", "discover_sessions").is_empty());
        f.state.db.execute(
            "ALTER TABLE hidden_listeners RENAME TO local_listeners",
            &[],
        )?;

        // Recover without another refresh request or enabling background scans.
        activity.tick(&f.state, &[])?;
        assert!(
            activity.discovery_pending(),
            "The failed admission consumed the refresh"
        );
        pump(&mut activity, &f, &[], |a| !a.discovery_pending())?;
        assert!(activity
            .candidates()
            .any(|row| row["session_id"] == "ready"));
        activity.tick(&f.state, &[])?;
        assert!(!activity.discovery_pending());
        assert_eq!(f.calls("agent", "discover_sessions").len(), 1);
        Ok(())
    }

    #[test]
    fn discovery_worker_bound_and_forced_refresh() -> Result<(), String> {
        let mut f = Fixture::new()?;
        for i in 0..6 {
            f.provider(&format!("agent{i}"), json!({"discovery_delay":0.2}))?;
        }
        let mut activity = SessionActivity::new(&f.config, &f.plugins);
        activity.tick(&f.state, &[])?;
        assert_eq!(
            activity
                .discovery
                .iter()
                .filter(|p| p.flight.worker.is_some())
                .count(),
            MAX_WORKERS
        );
        assert!(activity
            .discovery_status()
            .iter()
            .all(|s| s["status"] == "scanning"));
        assert!(activity.discovery[4..]
            .iter()
            .all(|p| p.flight.worker.is_none()));
        pump(&mut activity, &f, &[], |a| {
            a.discovery
                .iter()
                .all(|p| p.flight.worker.is_none() && p.due > Instant::now())
        })?;
        for i in 0..6 {
            assert_eq!(f.calls(&format!("agent{i}"), "discover_sessions").len(), 1);
        }
        activity.refresh_discovery();
        pump(&mut activity, &f, &[], |a| {
            a.discovery
                .iter()
                .all(|p| p.flight.worker.is_none() && p.due > Instant::now())
        })?;
        for i in 0..6 {
            assert_eq!(f.calls(&format!("agent{i}"), "discover_sessions").len(), 2);
        }
        activity.shutdown()?;
        assert_reaped(&f);
        Ok(())
    }

    #[test]
    fn available_interleaves_configured_harnesses_after_hub_eligibility() -> Result<(), String> {
        let mut f = Fixture::new()?;
        for (harness, count) in [
            ("editor", 16),
            ("terminal", 16),
            ("viewer", 1),
            ("writer", 1),
        ] {
            let sessions: Vec<_> = (0..count).map(|i| json!({"harness":harness,"session_id":format!("s{i}"),"cwd":"/workspace","title":format!("Project {i}")})).collect();
            f.provider(harness, json!({"sessions":sessions}))?;
        }
        let mut activity = SessionActivity::new(&f.config, &f.plugins);
        activity.discovery_demand(
            true,
            ["editor", "terminal", "viewer", "writer"]
                .map(str::to_owned)
                .into(),
        );
        let listening: Vec<_> = (0..8)
            .map(|i| json!({"harness":"terminal","session_id":format!("s{i}"),"hub":"east"}))
            .collect();
        pump(&mut activity, &f, &listening, |a| {
            a.available(&listening, 2).len() == 26
        })?;
        let available = activity.available(&listening, 2);
        let providers = ["editor", "terminal", "viewer", "writer"];
        assert_eq!(
            available[..4]
                .iter()
                .map(|r| string(r, "harness"))
                .collect::<Vec<_>>(),
            providers
        );
        // The union preserves each provider's order, even when the two Hubs
        // need entirely disjoint previews from one provider.
        for (hub, start) in [("east", 8), ("west", 0)] {
            for harness in providers {
                let sessions: Vec<_> = available
                    .iter()
                    .filter(|r| r["harness"] == harness && r["listening_hubs"] != json!([hub]))
                    .take(8)
                    .map(|r| string(r, "session_id"))
                    .collect();
                let first = if harness == "terminal" { start } else { 0 };
                let count = if matches!(harness, "viewer" | "writer") {
                    1
                } else {
                    8
                };
                assert_eq!(
                    sessions,
                    (first..first + count)
                        .map(|i| format!("s{i}"))
                        .collect::<Vec<_>>(),
                    "{hub}: {harness}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn discovery_filters_live_session_and_endpoint_per_hub_then_caps_eight() -> Result<(), String> {
        let mut f = Fixture::new()?;
        let mut sessions: Vec<_> = (0..14)
            .map(|i| {
                json!({"harness":"agent","session_id":format!("s{i}"),
            "cwd":"/workspace","endpoint_pid":100+i,"updated_at_ms":i,"listening_hubs":["forged"]})
            })
            .collect();
        sessions.push(sessions[13].clone());
        for invalid in [Value::Null, json!(4), json!(" \t")] {
            sessions.push(
                json!({"harness":"agent","session_id":"invalid","cwd":invalid,"updated_at_ms":999}),
            );
        }
        sessions.push(json!({"harness":"different","session_id":"forged"}));
        f.provider("agent", json!({"sessions":sessions}))?;
        f.provider("rejected", json!({"sessions":[]}))?;
        f.plugins.rejected_ids.insert("rejected".into());
        let mut activity = SessionActivity::new(&f.config, &f.plugins);
        pump(&mut activity, &f, &[], |a| !a.available(&[], 2).is_empty())?;
        let live = vec![
            json!({"harness":"agent","session_id":"s13","hub":"east"}),
            json!({"harness":"agent","session_id":"changed","endpoint_pid":113,"hub":"west"}),
            json!({"harness":"agent","session_id":"s12","hub":"east"}),
        ];
        let available = activity.available(&live, 2);
        assert_eq!(available.len(), 9);
        assert_eq!(
            available
                .iter()
                .filter(|r| r["listening_hubs"] != json!(["east"]))
                .count(),
            8
        );
        assert_eq!(available.last().unwrap()["session_id"], "s4");
        assert!(available
            .iter()
            .all(|row| row["title"].is_string() && row["cwd"] == "/workspace"));
        assert_eq!(available[0]["session_id"], "s12");
        assert_eq!(available[0]["listening_hubs"], json!(["east"]));
        assert!(available[1].get("listening_hubs").is_none());
        let available = activity.available(&live, 3);
        assert_eq!(available[0]["session_id"], "s13");
        assert_eq!(available[0]["listening_hubs"], json!(["east", "west"]));
        assert_eq!(
            available
                .iter()
                .filter(|r| r["session_id"] == "s13")
                .count(),
            1
        );
        assert!(activity
            .available(&[json!({"harness":"agent","session_id":"s13"})], 3)
            .iter()
            .all(|r| r["session_id"] != "s13"));
        assert!(f.calls("rejected", "discover_sessions").is_empty());
        activity.shutdown()?;
        Ok(())
    }

    #[test]
    fn directory_search_ranks_the_full_cache_before_its_own_cap() -> Result<(), String> {
        use super::super::mcp_protocol::directory_tokens;

        let mut f = Fixture::new()?;
        let mut sessions: Vec<_> = (0..60)
            .map(|i| {
                json!({"harness":"agent","session_id":format!("session-{i}"),
                    "title":"Notebook","cwd":"/workspace","about":"Review notes",
                    "endpoint_pid":100+i,"updated_at_ms":i})
            })
            .collect();
        sessions[1]["branch"] = json!("review");
        sessions[2]["title"] = json!("Archived notebook");
        f.provider("agent", json!({"sessions":sessions}))?;
        let mut activity = SessionActivity::new(&f.config, &f.plugins);
        pump(&mut activity, &f, &[], |a| a.candidates().count() == 60)?;
        let menu = activity.available(&[], 1);
        assert_eq!(menu.len(), 8);
        assert_eq!(menu[0]["session_id"], "session-59");
        assert!(menu.iter().all(|row| row["session_id"] != "session-0"));
        // Rename after discovery so this exercises the query-time overlay, not a scan.
        f.state
            .set_custom_title("agent", "session-0", "Review notes")?;
        f.state
            .set_custom_title("agent", "session-2", "Unique title")?;
        activity.tick(&f.state, &[])?;
        assert!(activity
            .candidates()
            .any(|row| row["session_id"] == "session-2"
                && row["title"] == "Archived notebook"
                && row.get("custom_title").is_none()));
        let search = |query| {
            activity.query_local_directory(
                &LocalDirectoryQuery {
                    tokens: &directory_tokens(query, query, |_| false),
                    ..Default::default()
                },
                &[],
                |harness, session| f.state.custom_title(harness, session),
            )
        };
        let (unfiltered, total) = search("")?;
        assert_eq!(total, 60);
        assert!(unfiltered.iter().all(|row| row.session_id != "session-0"));
        let (rows, total) = search("review")?;
        assert_eq!((rows.len(), total), (50, 60));
        assert_eq!(rows[0].session_id, "session-0");
        assert_eq!(rows[1].session_id, "session-1");
        assert_eq!(rows[2].session_id, "session-59");
        let (unique, total) = search("unique")?;
        assert_eq!((unique.len(), total), (1, 1));
        assert_eq!(unique[0].session_id, "session-2");
        assert_eq!(unique[0].custom_title.as_deref(), Some("Unique title"));
        assert_eq!(search("archived")?, (Vec::new(), 0));
        assert_eq!(activity.available(&[], 1), menu);
        Ok(())
    }

    #[test]
    fn directory_search_filters_local_facets_and_receivers_on_the_target_hub() -> Result<(), String>
    {
        use super::super::mcp_protocol::directory_tokens;

        let mut f = Fixture::new()?;
        let pid = u64::from(std::process::id());
        f.provider(
            "all",
            json!({"reloadCommand":"/refresh", "sessions":[
                {"harness":"all","session_id":"target","title":"Review notebook","cwd":"/workspace",
                 "repo":"acme/service","branch":"topic","endpoint_pid":pid,"updated_at_ms":123,
                 "needs_reload":true,"reload_command":"Not authoritative"}
            ]}),
        )?;
        f.provider(
            "agent",
            json!({"pidBound":false,"sessions":[{"harness":"agent","session_id":"other","cwd":"/workspace"}]}),
        )?;
        let mut activity = SessionActivity::new(&f.config, &f.plugins);
        pump(&mut activity, &f, &[], |a| a.candidates().count() == 2)?;
        let live = [
            json!({"harness":"all","session_id":"target","hub":"personal"}),
            json!({"harness":"agent","session_id":"switched","endpoint_pid":42,"hub":"work"}),
        ];
        let search = |hub, query, harness| {
            activity.query_local_directory(
                &LocalDirectoryQuery {
                    hub,
                    hub_ready: !hub.is_empty(),
                    tokens: &directory_tokens(query, query, |_| false),
                    harness,
                    owner_user: "alice",
                    host_name: "Studio",
                    host_id: "device-1",
                    ..Default::default()
                },
                &live,
                |_, _| Ok(None),
            )
        };
        let (rows, total) = search("personal", "", None)?;
        assert_eq!((rows.len(), total), (1, 1));
        assert_eq!((rows[0].harness, rows[0].hub), ("agent", "personal"));
        assert_eq!(rows[0].endpoint_pid, None);
        assert!(rows[0].ready_to_listen());
        let (rows, _) = search("", "", None)?;
        assert_eq!(rows.len(), 2);
        assert!(rows
            .iter()
            .all(|r| r.hub.is_empty() && !r.ready_to_listen()));
        let all_plugin = Some("all");
        assert!(search("personal", "", all_plugin)?.0.is_empty());
        for query in [
            "hub:",
            "host:remote",
            "is:al",
            "repo:other",
            "user:bob",
            "scope:workspace",
            "@alice",
        ] {
            assert!(search("work", query, all_plugin)?.0.is_empty(), "{query}");
        }
        assert!(search("work", "", Some("human"))?.0.is_empty());
        let (filtered, total) = search(
            "work",
            "host:studio repo:acme harness:al is:all user:alice scope:mine review",
            all_plugin,
        )?;
        assert_eq!(
            filtered,
            [LocalDirectoryCandidate {
                harness: "all",
                harness_label: "all",
                session_id: "target",
                title: "Review notebook",
                custom_title: None,
                cwd: "/workspace",
                repo: "acme/service",
                branch: "topic",
                hub: "work",
                endpoint_pid: Some(pid),
                hub_ready: true,
                endpoint_ready: true,
                needs_reload: true,
                reload_command: Some("/refresh"),
                last_active_ms: Some(123),
            }]
        );
        assert!(!filtered[0].ready_to_listen());
        assert_eq!(total, 1);
        assert_eq!(search("work", "scope:self", None)?.1, 2);
        let (rows, _) = activity.query_local_directory(
            &LocalDirectoryQuery {
                hub: "work",
                hub_ready: true,
                unconfigured_harnesses: HashSet::from(["all"]),
                ..Default::default()
            },
            &[],
            |harness, _| {
                assert_eq!(
                    harness, "agent",
                    "Excluded rows must not reach title lookup"
                );
                Ok(None)
            },
        )?;
        assert_eq!(rows.len(), 1);
        assert!(rows[0].ready_to_listen());
        let switched =
            [json!({"harness":"all","session_id":"switched","endpoint_pid":pid,"hub":"work"})];
        assert!(activity
            .query_local_directory(
                &LocalDirectoryQuery {
                    hub: "work",
                    harness: all_plugin,
                    ..Default::default()
                },
                &switched,
                |_, _| Ok(None),
            )?
            .0
            .is_empty());
        Ok(())
    }

    #[test]
    fn badges_aggregate_all_live_hubs_include_passive_and_waking_and_preserve_zero(
    ) -> Result<(), String> {
        let mut f = Fixture::new()?;
        f.provider("agent", json!({}))?;
        let east = f.listener("east", "session", Some(42), 1)?;
        let west = f.listener("west", "session", Some(42), 1)?;
        f.listener("ghost", "session", Some(42), 2)?;
        f.seed("east", "e", "RECEIVED", Value::Null, now_ms() + 60_000)?;
        f.seed("east", "d", "DISPATCHING", Value::Null, now_ms() + 60_000)?;
        f.seed(
            "west",
            "w",
            "STORED_PASSIVE",
            Value::Null,
            now_ms() + 60_000,
        )?;
        f.seed("west", "sent", "DISPATCHED", Value::Null, now_ms() + 60_000)?;
        f.seed(
            "west",
            "acked",
            "RECEIVED",
            json!(now_ms()),
            now_ms() + 60_000,
        )?;
        f.seed("west", "expired", "STORED_PASSIVE", Value::Null, 1)?;
        f.seed(
            "west",
            "unsent",
            "EXPIRED_UNSENT",
            Value::Null,
            now_ms() + 60_000,
        )?;
        f.seed(
            "ghost",
            "g",
            "STORED_PASSIVE",
            Value::Null,
            now_ms() + 60_000,
        )?;
        let mut activity = SessionActivity::new(&f.config, &f.plugins);
        let live = vec![east.clone(), west.clone()];
        pump(&mut activity, &f, &live, |a| {
            a.badges
                .values()
                .all(|b| b.sent.as_ref() == Some(&b.desired))
        })?;
        let effect = f.effect("agent").ok_or("Missing badge")?;
        assert_eq!(effect["badge"], "Cito · abcdefghijk (4)");
        assert_eq!(effect["unread_count"], 4);
        let count = f.calls("agent", "update_badge").len();
        for _ in 0..10 {
            activity.tick(&f.state, &live)?;
        }
        assert_eq!(
            f.calls("agent", "update_badge").len(),
            count,
            "Unchanged badge was sent twice"
        );
        f.state.db.execute(
            "UPDATE local_listeners SET status='UNLISTENED' WHERE hub='east'",
            &[],
        )?;
        pump(&mut activity, &f, std::slice::from_ref(&west), |a| {
            a.badges
                .values()
                .all(|b| b.sent.as_ref() == Some(&b.desired))
        })?;
        assert_eq!(
            f.effect("agent").ok_or("Missing badge")?["badge"],
            "Cito · abcdefghijk (2)"
        );
        f.state.db.execute(
            "UPDATE local_signals SET acknowledged_at_ms=? WHERE hub='west'",
            &[json!(now_ms())],
        )?;
        pump(&mut activity, &f, std::slice::from_ref(&west), |a| {
            a.badges
                .values()
                .all(|b| b.sent.as_ref() == Some(&b.desired))
        })?;
        let effect = f.effect("agent").ok_or("Missing badge")?;
        assert_eq!(effect["badge"], "Cito · abcdefghijk");
        assert_eq!(effect["unread_count"], 0);
        pump(&mut activity, &f, &[], |a| {
            a.badges
                .values()
                .all(|b| b.sent.as_ref() == Some(&b.desired))
        })?;
        let effect = f.effect("agent").ok_or("Missing badge")?;
        assert!(effect["badge"].is_null());
        assert!(effect["unread_count"].is_null());
        let count = f.calls("agent", "update_badge").len();
        activity.shutdown()?;
        assert_eq!(
            f.calls("agent", "update_badge").len(),
            count,
            "Shutdown repeated known null"
        );
        assert_reaped(&f);
        Ok(())
    }

    #[test]
    fn badge_failure_retries_and_session_switch_serializes_latest_intent() -> Result<(), String> {
        let mut f = Fixture::new()?;
        f.provider("agent", json!({"badge_delay":0.15,"fail_once":true}))?;
        let old = f.listener("east", "old", Some(42), 1)?;
        let mut activity = SessionActivity::new(&f.config, &f.plugins);
        activity.tick(&f.state, std::slice::from_ref(&old))?;
        // A second DB handle remains usable while the actual provider sleeps.
        let other = LocalState::open(&f.config.state_dir)?;
        assert_eq!(other.active()?.len(), 1);
        pump(&mut activity, &f, std::slice::from_ref(&old), |_| {
            !f.calls("agent", "update_badge").is_empty()
        })?;
        f.state.db.execute("UPDATE local_listeners SET session_id='new',binding_generation=2,public_id='new-session-abcdefghijkl' WHERE hub='east'",&[])?;
        let new = f
            .state
            .listener("east", "c_abcdefghijkl")?
            .ok_or("Missing listener")?;
        for _ in 0..5 {
            activity.tick(&f.state, std::slice::from_ref(&new))?;
        }
        pump(&mut activity, &f, std::slice::from_ref(&new), |a| {
            a.badges
                .values()
                .all(|b| b.sent.as_ref() == Some(&b.desired))
        })?;
        let calls = f.calls("agent", "update_badge");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["req"]["session_id"], "old");
        assert_eq!(calls[1]["req"]["session_id"], "new");
        assert_eq!(
            f.effect("agent").ok_or("Missing badge")?["badge"],
            "Cito · new-session"
        );
        assert!(!f.records("agent").iter().any(|r| r["stage"] == "overlap"));
        let first_end = f
            .records("agent")
            .into_iter()
            .find(|r| r["stage"] == "end" && r["req"]["op"] == "update_badge")
            .ok_or("Missing completion")?;
        assert!(first_end["at"].as_f64() <= calls[1]["at"].as_f64());
        activity.shutdown()?;
        assert!(f.effect("agent").ok_or("Missing clear")?["badge"].is_null());
        assert_reaped(&f);
        Ok(())
    }

    #[test]
    fn stale_success_cannot_replace_newer_desired_and_shutdown_reaps_inflight() -> Result<(), String>
    {
        let mut f = Fixture::new()?;
        f.provider(
            "agent",
            json!({"badge_delay":0.2,"discovery_delay":30,"descendant":true}),
        )?;
        let row = f.listener("east", "session", Some(42), 1)?;
        let mut activity = SessionActivity::new(&f.config, &f.plugins);
        pump(&mut activity, &f, std::slice::from_ref(&row), |_| {
            !f.calls("agent", "update_badge").is_empty()
                && f.records("agent").iter().any(|r| r["stage"] == "child")
        })?;
        f.seed(
            "east",
            "new",
            "STORED_PASSIVE",
            Value::Null,
            now_ms() + 60_000,
        )?;
        pump(&mut activity, &f, std::slice::from_ref(&row), |a| {
            a.badges
                .values()
                .all(|b| b.sent.as_ref() == Some(&b.desired))
        })?;
        let calls = f.calls("agent", "update_badge");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["req"]["badge"], "Cito · abcdefghijk");
        assert_eq!(calls[1]["req"]["badge"], "Cito · abcdefghijk (1)");
        let started = Instant::now();
        activity.shutdown()?;
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(activity.discovery.iter().all(|p| p.flight.worker.is_none()));
        assert!(activity.badges.values().all(|p| p.worker.is_none()));
        assert_reaped(&f);
        Ok(())
    }

    #[test]
    fn only_live_agent_badges_read_signals() -> Result<(), String> {
        let f = Fixture::new()?;
        let agent = f.listener("work", "session", Some(42), 1)?;
        f.seed("work", "one", "RECEIVED", Value::Null, now_ms() + 60_000)?;
        f.seed(
            "work",
            "two",
            "STORED_PASSIVE",
            Value::Null,
            now_ms() + 60_000,
        )?;
        f.listener("personal", "default", None, 1)?;
        f.state.db.execute(
            "UPDATE local_listeners SET harness='human' WHERE hub='personal'",
            &[],
        )?;
        let human = f
            .state
            .listener("personal", "c_abcdefghijkl")?
            .ok_or("Missing human")?;
        let fenced = f.listener("old", "previous", None, 1)?;
        f.state.fence_listener_for(&fenced, "disconnected")?;
        let live = [agent.clone(), human];
        let desired = desired_badges(&f.state, &live, true, |_| true)?;
        assert_eq!(
            desired[&Target::of(&agent)].badge_text(),
            Some("Cito · abcdefghijk (2)")
        );

        f.state.pause_listener_for(&agent)?;
        // Any unread lookup now fails, even one whose result would be discarded.
        f.state
            .db
            .execute("ALTER TABLE local_signals RENAME TO hidden_signals", &[])?;
        let desired = desired_badges(&f.state, &live, true, |_| true)?;
        assert_eq!(desired[&Target::of(&agent)].badge, None);
        assert_eq!(desired[&Target::of(&fenced)].badge, None);
        assert!(!desired.contains_key(&Target::of(&live[1])));
        Ok(())
    }

    #[test]
    fn startup_history_is_bounded_without_evicting_an_older_live_endpoint() -> Result<(), String> {
        let mut f = Fixture::new()?;
        f.provider("agent", json!({}))?;
        let live = [f.listener("first", "live", None, 1)?];
        for i in 0..HISTORICAL_BADGES + 2 {
            f.listener(&format!("h{i}"), &format!("s{i}"), None, 1)?;
        }
        let mut activity = SessionActivity::new(&f.config, &f.plugins);
        activity.tick(&f.state, &live)?;
        assert_eq!(activity.badges.len(), HISTORICAL_BADGES + 1);
        assert!(activity.badges[&Target::of(&live[0])].worker.is_some());
        activity.shutdown()?;
        assert!(f.calls("agent", "update_badge").len() <= MAX_WORKERS + 1);
        Ok(())
    }

    #[test]
    fn badge_restore_fences_stale_owner_and_uses_separate_endpoints() -> Result<(), String> {
        let mut f = Fixture::new()?;
        f.provider("agent", json!({}))?;
        let row = f.listener("east", "session", None, 1)?;
        let second = f.listener("west", "session", Some(44), 1)?;
        f.seed(
            "east",
            "e",
            "STORED_PASSIVE",
            Value::Null,
            now_ms() + 60_000,
        )?;
        f.seed(
            "west",
            "w",
            "STORED_PASSIVE",
            Value::Null,
            now_ms() + 60_000,
        )?;
        let mut stale = row.clone();
        stale["owner_token"] = json!("previous");
        let desired = desired_badges(&f.state, &[stale, second.clone()], true, |_| true)?;
        assert_eq!(desired[&Target::of(&row)].badge, None);
        assert_eq!(
            desired[&Target::of(&second)].badge_text(),
            Some("Cito · abcdefghijk (1)")
        );
        let desired = desired_badges(&f.state, &[row.clone(), second], true, |_| true)?;
        assert_eq!(
            desired[&Target::of(&row)].badge_text(),
            Some("Cito · abcdefghijk (1)")
        );
        let mut activity = SessionActivity::new(&f.config, &f.plugins);
        // Restoring one session counts its persisted unread even without a new
        // admission; persisted ACTIVE rows for other endpoints remain inactive.
        pump(&mut activity, &f, std::slice::from_ref(&row), |a| {
            a.badges
                .values()
                .all(|b| b.sent.as_ref() == Some(&b.desired))
        })?;
        assert_eq!(
            activity.badges.len(),
            1,
            "The acknowledged inactive endpoint must retire"
        );
        assert!(f
            .calls("agent", "update_badge")
            .iter()
            .any(|r| r["req"]["endpoint_pid"] == 44 && r["req"]["badge"].is_null()));
        assert!(activity.badges[&Target::of(&row)]
            .sent
            .as_ref()
            .is_some_and(|i| i.badge.is_some()));
        activity.shutdown()?;
        Ok(())
    }

    #[test]
    fn failed_badge_retries_unchanged_desired_after_possible_effect() -> Result<(), String> {
        let mut f = Fixture::new()?;
        f.provider("agent", json!({"fail_once":true}))?;
        let row = f.listener("east", "session", Some(42), 1)?;
        let mut activity = SessionActivity::new(&f.config, &f.plugins);
        pump(&mut activity, &f, std::slice::from_ref(&row), |a| {
            a.badges
                .values()
                .all(|b| b.sent.as_ref() == Some(&b.desired))
        })?;
        let calls = f.calls("agent", "update_badge");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["req"], calls[1]["req"]);
        assert!(
            calls[1]["at"].as_f64().ok_or("Missing time")?
                - calls[0]["at"].as_f64().ok_or("Missing time")?
                >= BADGE_RETRY.as_secs_f64()
        );
        assert_eq!(
            f.effect("agent").ok_or("Missing effect")?["badge"],
            "Cito · abcdefghijk"
        );
        activity.shutdown()?;
        assert_reaped(&f);
        Ok(())
    }

    #[test]
    fn shutdown_cancels_badge_worker_and_reaps_failed_final_clear() -> Result<(), String> {
        let mut f = Fixture::new()?;
        f.provider(
            "agent",
            json!({"badge_delay":30,"discovery_delay":30,"descendant":true}),
        )?;
        let row = f.listener("east", "session", Some(42), 1)?;
        let mut activity = SessionActivity::new(&f.config, &f.plugins);
        pump(&mut activity, &f, std::slice::from_ref(&row), |_| {
            !f.calls("agent", "update_badge").is_empty()
                && f.records("agent").iter().any(|r| r["stage"] == "child")
        })?;
        let started = Instant::now();
        assert!(
            activity.shutdown().is_err(),
            "A hanging final clear must report failure"
        );
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(activity.badges.values().all(|b| b.worker.is_none()));
        assert!(activity.discovery.iter().all(|p| p.flight.worker.is_none()));
        assert!(!f.records("agent").iter().any(|r| r["stage"] == "overlap"));
        assert_reaped(&f);
        let calls = f.calls("agent", "update_badge").len();
        activity.shutdown()?;
        assert_eq!(f.calls("agent", "update_badge").len(), calls);
        Ok(())
    }

    #[test]
    fn badge_backoff_is_exponential_capped_and_inactive_failures_retire() -> Result<(), String> {
        assert_eq!(
            (1..=9)
                .map(|n| badge_retry(n).as_millis())
                .collect::<Vec<_>>(),
            vec![250, 500, 1000, 2000, 4000, 8000, 15000, 15000, 15000]
        );
        let mut f = Fixture::new()?;
        f.provider("agent", json!({}))?;
        let row = f.listener("east", "session", Some(42), 1)?;
        let mut activity = SessionActivity::new(&f.config, &f.plugins);
        pump(&mut activity, &f, std::slice::from_ref(&row), |a| {
            a.badges
                .values()
                .all(|b| b.sent.as_ref() == Some(&b.desired))
        })?;
        fs::write(
            f.dir.join("agent/options.json"),
            json!({"response":{"ok":false}}).to_string(),
        )
        .map_err(|e| e.to_string())?;
        let mut observation = row.clone();
        observation["badge"] = json!("outdated badge");
        for failures in 1..=3 {
            activity.observe_badge(&observation);
            pump(&mut activity, &f, std::slice::from_ref(&row), |a| {
                a.badges[&Target::of(&row)].failures == failures
            })?;
            assert!(
                activity.badges[&Target::of(&row)].retry_at
                    > Instant::now() + badge_retry(failures) - Duration::from_millis(50)
            );
        }
        f.seed(
            "east",
            "new",
            "STORED_PASSIVE",
            Value::Null,
            now_ms() + 60_000,
        )?;
        activity.tick(&f.state, std::slice::from_ref(&row))?;
        assert_eq!(
            activity.badges[&Target::of(&row)].failures,
            0,
            "New intent resets retry history"
        );
        pump(&mut activity, &f, &[], |a| {
            a.badges[&Target::of(&row)].failures == 1
        })?;
        for failures in 2..=INACTIVE_FAILURE_LIMIT {
            activity.observe_badge(&observation);
            pump(&mut activity, &f, &[], |a| {
                match a.badges.get(&Target::of(&row)) {
                    Some(b) => failures < INACTIVE_FAILURE_LIMIT && b.failures == failures,
                    None => failures == INACTIVE_FAILURE_LIMIT,
                }
            })?;
        }
        assert_eq!(
            f.calls("agent", "update_badge")
                .iter()
                .filter(|call| call["req"]["badge"].is_null())
                .count(),
            INACTIVE_FAILURE_LIMIT as usize
        );
        let count = f.calls("agent", "update_badge").len();
        for _ in 0..3 {
            activity.tick(&f.state, &[])?;
        }
        assert!(activity.badges.is_empty());
        assert_eq!(f.calls("agent", "update_badge").len(), count);
        activity.shutdown()?;
        assert_reaped(&f);
        Ok(())
    }

    #[test]
    fn badges_prefer_session_metadata_to_an_owner_based_public_id() -> Result<(), String> {
        let f = Fixture::new()?;
        f.listener("work", "active", Some(42), 1)?;
        f.state.db.execute(
            "UPDATE local_listeners SET public_id='alice-0123456789abcdef', repo='acme/service'",
            &[],
        )?;
        let badge = || -> Result<_, String> {
            let row = f
                .state
                .listener("work", "c_abcdefghijkl")?
                .ok_or("Missing listener")?;
            Ok(
                desired_badges(&f.state, std::slice::from_ref(&row), true, |_| true)?
                    [&Target::of(&row)]
                    .badge_text()
                    .map(str::to_owned),
            )
        };
        assert_eq!(badge()?.as_deref(), Some("Cito · service"));
        f.state.set_custom_title("agent", "active", "Review Desk")?;
        assert_eq!(badge()?.as_deref(), Some("Cito · review-desk"));
        f.state
            .db
            .execute("UPDATE local_listeners SET tag='Priority'", &[])?;
        assert_eq!(badge()?.as_deref(), Some("Cito · priority"));
        Ok(())
    }

    #[test]
    fn badge_formatter_skips_generic_and_owner_labels_before_harness() {
        let mut row = json!({
            "user":"Alice.Smith", "public_id":"alice-smith-0123456789abcdef",
            "tag":"Session", "title":"Alice Smith", "custom_title":true,
            "repo":"acme/alice-smith", "cwd":"/work/checkout", "harness":"agent"
        });
        assert_eq!(format_badge(&row, 2), "Cito · checkout (2)");
        row["cwd"] = json!("/work/alice-smith");
        row["custom_title"] = json!(false);
        row["title"] = json!("Code Review");
        assert_eq!(format_badge(&row, 0), "Cito · code-review");
        row["title"] = json!("Coding Session");
        assert_eq!(format_badge(&row, 0), "Cito · agent");
        row["owner_user"] = json!("Alice Smith");
        row["user"] = json!("bob");
        row["tag"] = json!("Work");
        for public in [
            "alice-smith-0123456789abcdef",
            "-0123456789abcdef",
            "malformed",
        ] {
            row["public_id"] = json!(public);
            assert_eq!(format_badge(&row, 0), "Cito · work");
        }
        row["public_id"] = json!("topic-name-0123456789abcdef");
        assert_eq!(format_badge(&row, 0), "Cito · topic-name");
    }

    #[test]
    fn badge_formatter_preserves_public_slug_fallback_truncation_and_zero() {
        for public in ["topic-name-abcdefghijkl", "topic-name-0123456789abcdef"] {
            assert_eq!(
                format_badge(&json!({"public_id":public,"harness":"agent"}), 0),
                "Cito · topic-name"
            );
        }
        assert_eq!(
            format_badge(
                &json!({"public_id":"------------x-abcdefghijkl","harness":"agent"}),
                5
            ),
            "Cito · agent (5)"
        );
        assert_eq!(
            format_badge(
                &json!({"tag":"___","repo":"acme/some-repo","cwd":"/work/other","harness":"agent"}),
                0
            ),
            "Cito · some-repo"
        );
        assert_eq!(
            format_badge(&json!({"tag":"abcdefghijkl-long","harness":"agent"}), 2),
            "Cito · abcdefghijkl (2)"
        );
    }
}
