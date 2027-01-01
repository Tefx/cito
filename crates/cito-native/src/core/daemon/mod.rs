use self::channels::ChannelInventory;
use self::http_actions::{handle_http, respond, InteractiveLogin};
use self::ui_ipc::{spawn_ui, UiChild, UiLaunch, UiMailbox};
use crate::core::primitives::scoped_id;
use crate::core::{
    config::{
        probe_hub_health, repair_default_hub, same_effective_hub_config,
        same_effective_hub_config_ignoring_trust, ConfigSnapshot, HubProbeOutcome,
    },
    host_hub,
    hub::HubEngine,
    identity::{effective_host_name, format_signal_reference, os_host_name, string},
    primitives::{canonical_hub_endpoint, same_canonical_hub_endpoint, CITO_VERSION},
    receiver::poll_listener,
    registration::{self, detach_channel_expected, HostName},
    signals::{handle_daemon_sig, request_shutdown, shutdown_requested, wake_daemon, SIGNAL_PIPE},
    state::LocalState,
    transport::HubClient,
    updater::{self, InstallOwnership, UpdateState},
};
use crate::plugins::{now_ms, LoadedPlugins, NativeConfig};
use crate::setup::ensure_cli_shims_native;
use crate::support::random_uuid_v4;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::net::TcpListener;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
mod discovery;
mod enrollment;
mod poll;
mod runtime;
mod slots;
mod updates;
pub use runtime::run_daemon;
#[cfg(test)]
use runtime::{poll_deadline, run_daemon_inner};
use updates::{DaemonUpdates, UpdatePhase};
#[cfg(test)]
use updates::{UpdateCommand, UpdateOutcome};

mod action;
mod channels;
pub(crate) mod companion_projection;
#[cfg(test)]
mod event_tests;
mod host_server;
mod http_actions;
mod hub_control;
mod mcp;
mod projection;
pub use companion_projection::project_companion_frame;
#[cfg(test)]
pub(super) mod tests;
#[cfg(test)]
use super::identity::listener_id;
mod ui_ipc;

// Local HTTP and companion requests share the same frame budget.
const REQUEST_LIMIT: usize = 1_048_576;

fn ui_launch_enabled() -> bool {
    std::env::var("CITO_DISABLE_UI").as_deref() != Ok("1")
        && (cfg!(target_os = "macos") || std::env::var_os("CITO_UI_BINARY").is_some())
}

fn spawn_worker<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<thread::JoinHandle<T>, String> {
    thread::Builder::new()
        .spawn(work)
        .map_err(|e| format!("Cannot start daemon worker: {e}"))
}

#[cfg(test)]
fn test_worker<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> thread::JoinHandle<T> {
    spawn_worker(work).expect("start fixture worker")
}

fn try_registration(lock: &Mutex<()>) -> Result<Option<std::sync::MutexGuard<'_, ()>>, String> {
    match lock.try_lock() {
        Ok(guard) => Ok(Some(guard)),
        Err(std::sync::TryLockError::WouldBlock) => Ok(None),
        Err(std::sync::TryLockError::Poisoned(_)) => {
            Err("STATE_ERROR: Registration lock poisoned".into())
        }
    }
}

struct OidcRecovery {
    config: Value,
    rejected: Option<String>,
    cancelled: Arc<super::login::Cancellation>,
    worker: thread::JoinHandle<Result<(String, Value), String>>,
}

fn same_profile_authority(before: &Value, after: &Value) -> bool {
    same_canonical_hub_endpoint(string(before, "url"), string(after, "url"))
        && ["authMode", "issuer", "clientId"]
            .iter()
            .all(|key| before[*key] == after[*key])
}

#[derive(Default)]
struct HubControl {
    authority_epoch: u64,
    static_token_hash: Option<String>,
    profile: Option<slots::ProfileRevision>,
    login_cancelled_at: Option<Instant>,
    login_authority_changed_at: Option<Instant>,
    login: Option<Arc<InteractiveLogin>>,
    recovery: Option<OidcRecovery>,
    backoff: crate::support::RetryBackoff,
    auth_retry_at: u64,
    discovery_stop: Arc<AtomicU64>,
}

pub(super) struct HubMcpHealth {
    pub(super) enabled: bool,
    pub(super) url: Option<String>,
}

impl HubMcpHealth {
    pub(super) fn from_probe(outcome: HubProbeOutcome) -> Option<Self> {
        let HubProbeOutcome::Healthy {
            mcp_enabled,
            mcp_url,
            ..
        } = outcome
        else {
            return None;
        };
        Some(Self {
            enabled: mcp_enabled?,
            url: mcp_url,
        })
    }
}

struct McpObservation {
    started: Instant,
    reconnect: u64,
    health: Option<HubMcpHealth>,
}

type McpResult = (String, Arc<AtomicBool>, Instant, u64, HubProbeOutcome);

enum HubIssue {
    Reported { message: String, transient: bool },
    UnresolvedEndpoint(String),
    ConflictingEndpoint(String),
}

impl HubIssue {
    fn diagnostic(&self) -> (&str, bool) {
        match self {
            Self::Reported { message, transient } => (message, *transient),
            Self::UnresolvedEndpoint(message) | Self::ConflictingEndpoint(message) => {
                (message, false)
            }
        }
    }
}

#[derive(Default)]
struct HubRuntime {
    control: Option<HubControl>,
    last_error: Option<HubIssue>,
    channel_inventory: Option<Arc<ChannelInventory>>,
    mcp_health: Option<McpObservation>,
    observations: HashMap<HubWorker, (u64, Instant)>,
    management_inputs: (u64, u64),
}

impl HubRuntime {
    fn record_mcp(&mut self, observation: McpObservation) {
        if self
            .mcp_health
            .as_ref()
            .is_none_or(|last| last.started <= observation.started)
        {
            self.mcp_health = Some(observation);
        }
    }

    fn is_empty(&self) -> bool {
        self.control.is_none()
            && self.last_error.is_none()
            && self.channel_inventory.is_none()
            && self.mcp_health.is_none()
            && self.observations.is_empty()
    }
}

fn discovered_after_stop(candidate: &Value, stop: &AtomicU64) -> bool {
    let stop = stop.load(Ordering::Acquire);
    stop == 0
        || candidate["discovered_at"]
            .as_u64()
            .is_some_and(|at| at > stop)
}

// Both schedulers run under the service owner, so counting their active
// handles before admission gives one shared limit without thread-side locks.
const SETUP_AND_PROBE_WORKER_LIMIT: usize = 8;

#[derive(PartialEq, Eq, PartialOrd, Ord, Hash)]
struct ProbeEndpoint {
    harness: String,
    session: String,
    cwd: String,
    pid: Option<u32>,
    reported_identity: Option<String>,
    observed_start: Option<String>,
}

#[derive(PartialEq, Eq)]
struct ProbeBinding {
    hub: String,
    listener: String,
    generation: u64,
    owner: String,
    pending: bool,
}

type ProbeWorker = thread::JoinHandle<Option<Value>>;

struct EndpointProbe {
    due: Instant,
    calm: u32,
    bindings: Vec<ProbeBinding>,
    worker: Option<ProbeWorker>,
}

pub(super) struct HubWorkerDrain {
    workers: Vec<thread::JoinHandle<()>>,
    probes: Vec<ProbeWorker>,
}

impl HubWorkerDrain {
    pub(super) fn join(self) {
        for worker in self.workers {
            let _ = worker.join();
        }
        for probe in self.probes {
            let _ = probe.join();
        }
    }
}

type SetupResult = Result<(bool, bool, Vec<String>), String>;

#[derive(Default)]
struct SetupInspection {
    generation: u64,
    value: Option<SetupResult>,
    done: Arc<AtomicBool>,
    worker: Option<(u64, thread::JoinHandle<SetupResult>)>,
}

impl SetupInspection {
    fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if self.worker.is_none() {
            self.done.store(false, Ordering::SeqCst);
        }
    }
}

use super::session_activity::CompletionNotice;

enum HostHubError {
    Reload(String),
    Action(String),
}
impl HostHubError {
    fn message(&self) -> &str {
        match self {
            Self::Reload(s) | Self::Action(s) => s,
        }
    }

    fn action_diagnostic(&self, running: bool) -> Option<&str> {
        match self {
            Self::Action(error) => Some(error),
            Self::Reload(error) if running => Some(error),
            Self::Reload(_) => None,
        }
    }
}

/// Immutable request view. Cloned clients share the live authority's close fence;
/// a worker owns no runtime registry, UI state, or background task handles.
#[derive(Clone)]
pub struct HubAccess {
    pub config: NativeConfig,
    pub plugins: LoadedPlugins,
    pub state: LocalState,
    pub slots: HashMap<String, HubClient>,
    host_id: String,
    host_name: Arc<HostName>,
    caller_cache: Arc<Mutex<HashMap<u64, Value>>>,
    directory_flights: Arc<mcp::DirectoryFlights>,
}

impl std::ops::Deref for DaemonService {
    type Target = HubAccess;
    fn deref(&self) -> &HubAccess {
        &self.access
    }
}
impl std::ops::DerefMut for DaemonService {
    fn deref_mut(&mut self) -> &mut HubAccess {
        &mut self.access
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum HubWorker {
    Listener(String),
    Directory,
    Management,
    McpHealth,
    Channels,
    AutoHuman,
    AutoAgent,
    Acks,
}

type HubWorkerKey = (String, HubWorker);

struct HubWorkers {
    hubs: HashMap<String, HubRuntime>,
    last_authority_epoch: u64,
    events: Vec<thread::JoinHandle<()>>,
    workers: HashMap<HubWorkerKey, thread::JoinHandle<()>>,
    mcp_results: (
        std::sync::mpsc::Sender<McpResult>,
        std::sync::mpsc::Receiver<McpResult>,
    ),
    ack_backoff: Arc<Mutex<HashMap<String, mcp::AckRetry>>>,
}

struct DiscoveryState {
    probes: HashMap<ProbeEndpoint, EndpointProbe>,
    session_activity: Option<super::session_activity::SessionActivity>,
    revision: u64,
}

#[derive(Clone, Copy)]
struct ActivitySelector<'a> {
    filter: &'a str,
    hub: &'a str,
    query: &'a str,
}

#[derive(Default)]
enum DirectoryOwner {
    #[default]
    Closed,
    Legacy,
    Companion,
    CompanionFind,
}

#[derive(Default)]
struct DirectoryState {
    owner: DirectoryOwner,
    // A legacy visit or a companion Find uses this stamp until superseded.
    epoch: u64,
    pending: Option<http_actions::DirectoryRequest>,
}

struct CompanionState {
    mailbox: Option<Arc<UiMailbox>>,
    launch: Arc<UiLaunch>,
    generation: u64,
    last_push: Instant,
    active_settings_hub: Option<String>,
    menu_open: bool,
    directory: DirectoryState,
    directory_worker: Option<thread::JoinHandle<()>>,
    last_revision: Mutex<Option<Value>>,
    last_frame: Mutex<Option<Value>>,
    activity_filter: String,
    activity_hub: String,
    activity_query: String,
}

impl CompanionState {
    fn activity_selector(&self) -> ActivitySelector<'_> {
        ActivitySelector {
            filter: &self.activity_filter,
            hub: &self.activity_hub,
            query: &self.activity_query,
        }
    }

    fn select_activity(&mut self, selector: ActivitySelector<'_>) {
        self.activity_filter = selector.filter.into();
        self.activity_hub = selector.hub.into();
        self.activity_query = selector.query.into();
    }

    fn directory_is_open(&self) -> bool {
        !matches!(self.directory.owner, DirectoryOwner::Closed)
    }

    fn legacy_directory_visit(&self) -> Option<u64> {
        match self.directory.owner {
            DirectoryOwner::Closed | DirectoryOwner::Legacy => Some(self.directory.epoch),
            DirectoryOwner::Companion | DirectoryOwner::CompanionFind => None,
        }
    }

    fn own_directory(&mut self, find: Option<http_actions::DirectoryRequest>) {
        if self.legacy_directory_visit().is_some() {
            self.reset_activity_selector();
        }
        self.directory.owner = if find.is_some() {
            DirectoryOwner::CompanionFind
        } else {
            DirectoryOwner::Companion
        };
        self.directory.pending = find;
    }

    fn close_directory(&mut self) {
        if self.legacy_directory_visit().is_none() {
            self.reset_activity_selector();
        }
        self.directory.owner = DirectoryOwner::Closed;
        self.directory.epoch += 1;
        self.directory.pending = None;
    }

    fn reset_activity_selector(&mut self) {
        self.select_activity(ActivitySelector {
            filter: "all",
            hub: "",
            query: "",
        });
    }
}

#[derive(Default)]
struct HostServerState {
    server: Option<super::hub::HubServer>,
    draining: bool,
    checks: HashMap<host_hub::HostLookup, bool>,
    applied_config: Option<Value>,
    error: Option<HostHubError>,
}

struct SetupState {
    serial: Arc<Mutex<()>>,
    retired_auth: Vec<OidcRecovery>,
    inspections: HashMap<String, SetupInspection>,
    completion: Arc<(Mutex<u64>, std::sync::Condvar)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DaemonLifecycle {
    Running,
    Purging,
    Closing,
    // Shutdown can fence admission while an already-admitted purge is outside
    // the service lock. That call retains its purge fence until it settles.
    ClosingWithPurgeDrain,
}

impl DaemonLifecycle {
    fn is_closing(self) -> bool {
        matches!(self, Self::Closing | Self::ClosingWithPurgeDrain)
    }

    fn purge_in_flight(self) -> bool {
        matches!(self, Self::Purging | Self::ClosingWithPurgeDrain)
    }

    fn begin_shutdown(&mut self) {
        *self = if self.purge_in_flight() {
            Self::ClosingWithPurgeDrain
        } else {
            Self::Closing
        };
    }

    fn fence_purge(&mut self) {
        *self = if self.is_closing() {
            Self::ClosingWithPurgeDrain
        } else {
            Self::Purging
        };
    }

    fn release_purge(&mut self) {
        *self = if self.is_closing() {
            Self::Closing
        } else {
            Self::Running
        };
    }
}

pub struct DaemonService {
    updates: DaemonUpdates,
    access: HubAccess,
    pub local: Arc<HubEngine>,
    lifecycle: DaemonLifecycle,
    hub_workers: HubWorkers,
    discovery: DiscoveryState,
    companion: CompanionState,
    host: HostServerState,
    setup: SetupState,
}

impl DaemonService {
    fn open_databases(config: &NativeConfig) -> Result<(LocalState, Arc<HubEngine>), String> {
        let state = LocalState::open(&config.state_dir)?;
        state.db.set_commit_notifier(wake_daemon)?;
        state.recover_dispatch_leases()?;
        let local = HubEngine::open_with_channels(&config.state_dir, "none", false)?;
        Ok((state, Arc::new(local)))
    }

    fn heal_non_pid_bound_listeners(
        state: &LocalState,
        plugins: &LoadedPlugins,
    ) -> Result<(), String> {
        use crate::support::{alive, process_command, process_match_in};

        // Read raw identities: a malformed legacy identity must not block its own repair.
        for row in state.db.query(
            "SELECT hub,listener_id,harness,endpoint_pid,process_identity FROM local_listeners
             WHERE status='ACTIVE' AND endpoint_pid IS NOT NULL",
            &[],
        )? {
            let Some(plugin) = plugins
                .find_by_id(string(&row, "harness"))
                .filter(|plugin| !plugin.pid_bound)
            else {
                continue;
            };
            let matches = |command: &str| {
                process_match_in(plugins, command).is_some_and(|(id, _)| id == plugin.id)
            };
            let stored_matches = row["process_identity"]
                .as_str()
                .and_then(|encoded| serde_json::from_str::<Value>(encoded).ok())
                .is_some_and(|identity| identity["command"].as_str().is_some_and(matches));
            if !stored_matches
                || registration::endpoint_pid(&row).is_none_or(|pid| {
                    !alive(pid) || process_command(pid).is_ok_and(|cmd| !matches(&cmd))
                })
            {
                state.db.execute(
                    "UPDATE local_listeners SET endpoint_pid=NULL, process_identity=NULL
                     WHERE hub=? AND listener_id=? AND status='ACTIVE' AND endpoint_pid IS ?",
                    &[
                        row["hub"].clone(),
                        row["listener_id"].clone(),
                        row["endpoint_pid"].clone(),
                    ],
                )?;
            }
        }
        Ok(())
    }

    fn record_owner(&self) -> Result<(), String> {
        self.state.db.execute(
            "INSERT OR REPLACE INTO daemon_owner VALUES(1,?,?)",
            &[json!(std::process::id()), json!(self.config.daemon_port)],
        )?;
        Ok(())
    }

    pub fn open(config: &NativeConfig, plugins: &LoadedPlugins) -> Result<Self, String> {
        ensure_cli_shims_native(&config.state_dir, plugins)?;
        let discovered = crate::plugins::load_plugins(&config.state_dir);
        let mut active_plugins = plugins.clone();
        for plugin in &mut active_plugins.plugins {
            if plugin.plugin_dir.join("plugin.json").is_file() {
                if let Some(current) = discovered.find_by_id(&plugin.id) {
                    *plugin = current.clone();
                }
            }
        }
        let plugins = &active_plugins;
        let (state, local) = Self::open_databases(config)?;
        Self::heal_non_pid_bound_listeners(&state, plugins)?;
        let host_id = crate::plugins::ensure_host_id(&config.state_dir)?;
        let mut service = Self {
            updates: DaemonUpdates::new(),
            access: HubAccess {
                config: config.clone(),
                plugins: plugins.clone(),
                state,
                slots: HashMap::new(),
                host_id,
                host_name: Arc::default(),
                caller_cache: Arc::default(),
                directory_flights: Arc::default(),
            },
            local,
            lifecycle: DaemonLifecycle::Running,
            hub_workers: HubWorkers {
                hubs: HashMap::new(),
                last_authority_epoch: 0,
                events: Vec::new(),
                workers: HashMap::new(),
                mcp_results: std::sync::mpsc::channel(),
                ack_backoff: Arc::default(),
            },
            discovery: DiscoveryState {
                probes: HashMap::new(),
                session_activity: Some(super::session_activity::SessionActivity::new(
                    config, plugins,
                )),
                revision: 0,
            },
            companion: CompanionState {
                mailbox: None,
                launch: Arc::default(),
                generation: 0,
                last_push: Instant::now() - Duration::from_secs(1),
                active_settings_hub: None,
                menu_open: false,
                directory: DirectoryState::default(),
                directory_worker: None,
                last_revision: Mutex::new(None),
                last_frame: Mutex::new(None),
                activity_filter: "all".into(),
                activity_hub: String::new(),
                activity_query: String::new(),
            },
            host: HostServerState::default(),
            setup: SetupState {
                serial: Arc::default(),
                retired_auth: Vec::new(),
                // The first poll or on-demand refresh starts inspections after publication.
                inspections: plugins
                    .agent_plugins()
                    .into_iter()
                    .map(|p| (p.id.clone(), SetupInspection::default()))
                    .collect(),
                completion: Arc::new((Mutex::new(0), std::sync::Condvar::new())),
            },
        };
        service.reload_slots()?;
        Ok(service)
    }

    fn inspect_setup(&self, plugin: &crate::plugins::PluginDescriptor) -> Option<&SetupResult> {
        self.setup.inspections.get(&plugin.id)?.value.as_ref()
    }

    fn invalidate_setup(&mut self, id: &str) {
        if self.plugins.find_by_id(id).is_none() {
            return;
        }
        self.setup
            .inspections
            .entry(id.to_owned())
            .or_default()
            .invalidate();
        self.refresh_setup_inspections();
    }

    fn setup_and_probe_capacity(&self) -> usize {
        let setup = self.setup.inspections.values().filter_map(|entry| {
            entry
                .worker
                .as_ref()
                .map(|(_, worker)| worker.is_finished())
        });
        let probes = self
            .discovery
            .probes
            .values()
            .filter_map(|entry| entry.worker.as_ref().map(|worker| worker.is_finished()));
        SETUP_AND_PROBE_WORKER_LIMIT
            .saturating_sub(setup.chain(probes).filter(|finished| !finished).count())
    }

    fn refresh_setup_inspections(&mut self) {
        let mut capacity = self.setup_and_probe_capacity();
        let mut changed = false;
        for (id, entry) in &mut self.setup.inspections {
            if entry.worker.as_ref().is_some_and(|(_, worker)| {
                !entry.done.load(Ordering::SeqCst) && !worker.is_finished()
            }) {
                continue;
            }
            if let Some((generation, worker)) = entry.worker.take() {
                let value = worker
                    .join()
                    .unwrap_or_else(|_| Err("Setup inspection worker panicked".into()));
                if generation == entry.generation {
                    entry.value = Some(value);
                    changed = true;
                    continue;
                }
            } else if entry.done.load(Ordering::SeqCst) {
                continue;
            }
            // A superseded completion does not make the pending generation done,
            // even if the shared pool is full and the replacement must wait.
            entry.done.store(false, Ordering::SeqCst);
            if capacity == 0 {
                continue;
            }
            // First inspection, explicit invalidation, or superseded worker.
            if let Some(plugin) = self.access.plugins.find_by_id(id).cloned() {
                let generation = entry.generation;
                let notice = CompletionNotice {
                    done: entry.done.clone(),
                    completion: self.setup.completion.clone(),
                };
                match thread::Builder::new().spawn(move || {
                    let _notice = notice;
                    super::setup::try_inspect_plugin_setup(&plugin)
                }) {
                    Ok(worker) => {
                        capacity -= 1;
                        entry.worker = Some((generation, worker));
                    }
                    Err(error) => {
                        entry.value = Some(Err(format!("Cannot start setup inspection: {error}")));
                        changed = true;
                    }
                }
            }
        }
        if changed && self.companion.mailbox.is_some() {
            self.emit(json!({"op":"settings","settings":self.ui_settings()}));
        }
    }
}
impl HubAccess {
    fn raw_config(&self) -> Result<Value, String> {
        self.config_snapshot()?.raw_config()
    }

    fn config_snapshot(&self) -> Result<ConfigSnapshot, String> {
        ConfigSnapshot::read(&self.config.config_path)
    }
}
impl DaemonService {
    pub fn get_effective_user(&self) -> Result<String, String> {
        self.global_user(&self.raw_config()?)
    }
}

impl HubAccess {
    fn global_user(&self, raw: &Value) -> Result<String, String> {
        let user = std::env::var("CITO_USER")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| raw["user"].as_str().map(str::to_string))
            .unwrap_or_else(|| self.config.user.clone());
        if !crate::core::primitives::validate_user(&user) {
            return Err("INVALID_INPUT: Invalid user".into());
        }
        Ok(user.to_ascii_lowercase())
    }

    fn slot(&self, name: &str) -> Result<&HubClient, String> {
        self.slots
            .get(name)
            .ok_or_else(|| format!("INVALID_INPUT: Unknown or disabled hub: {name}"))
    }

    fn record_directory_reference(&self, hub: &str, public_id: &str) -> Result<(), String> {
        // Unlike a displayed address, history must stay scoped when another
        // Hub is connected or the default changes.
        self.state
            .record_directory_reference(&scoped_id(hub, public_id, true), now_ms())
    }

    fn qualify_reference(&self, hub: &str) -> bool {
        self.slots.len() != 1
            || hub != self.config.default_hub
            || !matches!(hub, "local" | "default")
    }

    fn scoped_signal(&self, hub: &str, id: &str) -> String {
        format_signal_reference(hub, id, self.qualify_reference(hub))
    }

    fn scoped(&self, hub: &str, id: &str) -> String {
        scoped_id(hub, id, self.qualify_reference(hub))
    }
}
impl DaemonService {
    fn set_ui(&mut self, mailbox: Arc<UiMailbox>) {
        if self.lifecycle.is_closing() || shutdown_requested() {
            mailbox.close();
            return;
        }
        self.disconnect_ui();
        self.companion.generation += 1;
        self.companion.mailbox = Some(mailbox);
        self.companion.launch.attached.notify_all();
        if let Ok(mut previous) = self.companion.last_revision.lock() {
            *previous = None;
        }
        if let Ok(mut previous) = self.companion.last_frame.lock() {
            *previous = None;
        }
        self.push_ui();
    }

    fn validate_ui_generation(&self, generation: Option<u64>) -> Result<(), String> {
        if generation.is_some_and(|generation| {
            generation != self.companion.generation
                || self
                    .companion
                    .mailbox
                    .as_ref()
                    .is_some_and(|mailbox| mailbox.closed.load(Ordering::Acquire))
        }) {
            return Err("UI connection replaced".into());
        }
        Ok(())
    }

    fn disconnect_ui(&mut self) {
        self.updates.cancel_staged_restart();
        self.companion.generation += 1;
        if let Some(mailbox) = self.companion.mailbox.take() {
            mailbox.close();
        }
        self.companion.menu_open = false;
        self.companion.close_directory();
        self.companion.active_settings_hub = None;
        self.update_discovery_demand();
    }
}

impl HubAccess {
    #[cfg(test)]
    fn mutate_config(
        &self,
        action: impl FnOnce(&mut Value) -> Result<(), String>,
    ) -> Result<(), String> {
        self.mutate_config_outcome(action)?
            .map_err(|error| error.to_string())
    }

    fn mutate_config_checked(
        &self,
        action: impl FnOnce(&mut Value) -> Result<(), String>,
        before_publish: impl FnOnce(&Path) -> Result<(), String>,
    ) -> Result<Result<(), crate::support::AtomicWriteError>, String> {
        self.mutate_config_with_publisher(action, |target, bytes| {
            Self::publish_config(target, bytes, before_publish)
        })
    }

    fn mutate_config_outcome(
        &self,
        action: impl FnOnce(&mut Value) -> Result<(), String>,
    ) -> Result<Result<(), crate::support::AtomicWriteError>, String> {
        self.mutate_config_checked(action, |_| Ok(()))
    }

    fn mutate_config_with_publisher<T>(
        &self,
        action: impl FnOnce(&mut Value) -> Result<(), String>,
        publish: impl FnOnce(&Path, &[u8]) -> Result<T, String>,
    ) -> Result<T, String> {
        if let Some(parent) = self.config.config_path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let target = crate::support::publication_target(&self.config.config_path)?;
        crate::core::config::with_config_lock(&target, || {
            Self::mutate_config_locked(&target, action, publish)
        })
    }

    fn mutate_config_locked<T>(
        target: &Path,
        action: impl FnOnce(&mut Value) -> Result<(), String>,
        publish: impl FnOnce(&Path, &[u8]) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut raw = ConfigSnapshot::read(target)?.raw_config()?;
        let validate = |config: &Value| -> Result<(), String> {
            let map = config
                .as_object()
                .ok_or("INVALID_INPUT: Config must be an object")?;
            crate::core::config::try_normalize_existing_config(Some(&config.to_string()))
                .and_then(|(_, hubs, _)| {
                    crate::plugins::validate_saved_profile_for_mutation(&hubs, map)
                })
                .map_err(|error| format!("INVALID_INPUT: {error}"))
        };
        // A mutation may remove or replace a profile. Validate the pre-image
        // before allowing it to discard anything, then admit the candidate.
        validate(&raw)?;
        action(&mut raw)?;
        validate(&raw)?;
        let has_retired_keys = ["defaultHub", "hostHub", "defaultScope"]
            .iter()
            .any(|key| raw.get(*key).is_some())
            || raw["hubs"].as_object().is_some_and(|hubs| {
                hubs.values().any(|hub| {
                    ["natsUrl", "defaultScope", "default_session_scope"]
                        .iter()
                        .any(|key| hub.get(*key).is_some())
                })
            });
        if has_retired_keys {
            repair_default_hub(&mut raw);
        }
        let rendered = serde_json::to_string_pretty(&raw).map_err(|e| e.to_string())?;
        publish(target, rendered.as_bytes())
    }

    fn publish_config(
        target: &Path,
        bytes: &[u8],
        before_publish: impl FnOnce(&Path) -> Result<(), String>,
    ) -> Result<Result<(), crate::support::AtomicWriteError>, String> {
        // Take the account fence last: validation can resolve endpoints. Neither
        // DNS nor post-commit cancellation/drain may hold this mutex.
        let _publication = crate::core::login::ACCOUNT_PUBLICATION
            .lock()
            .map_err(|_| "Login lock poisoned")?;
        use crate::support::{atomic_write_target_outcome, AtomicWriteError};
        match atomic_write_target_outcome(target, bytes, Some(0o600), || before_publish(target)) {
            Err(AtomicWriteError::NotPublished(error)) => Err(error),
            publication => Ok(publication),
        }
    }
}

impl DaemonService {
    fn cancel_logins(&self) {
        // Wake callback and lock waits before joining workers. Do not acquire
        // publication locks here: login workers release them before re-entering service.
        for attempt in self
            .hub_workers
            .hubs
            .values()
            .filter_map(|hub| hub.control.as_ref()?.login.as_ref())
        {
            attempt.cancelled.store(true, Ordering::SeqCst);
        }
        for pending in self
            .hub_workers
            .hubs
            .values()
            .filter_map(|hub| hub.control.as_ref()?.recovery.as_ref())
            .chain(self.setup.retired_auth.iter())
        {
            pending.cancelled.store(true, Ordering::SeqCst);
        }
    }

    fn join_recoveries(&mut self) {
        for pending in self
            .hub_workers
            .hubs
            .values_mut()
            .filter_map(|hub| hub.control.as_mut()?.recovery.take())
            .chain(self.setup.retired_auth.drain(..))
        {
            let _ = pending.worker.join();
        }
    }

    /// Transfer all Hub/receiver workers to the caller after admission is
    /// fenced and slots are closed. Join outside the service lock during purge.
    pub(super) fn take_hub_worker_drain(&mut self) -> HubWorkerDrain {
        let mut workers = std::mem::take(&mut self.hub_workers.events);
        workers.extend(self.hub_workers.workers.drain().map(|(_, worker)| worker));
        let probes = self
            .discovery
            .probes
            .drain()
            .filter_map(|(_, probe)| probe.worker)
            .collect();
        HubWorkerDrain { workers, probes }
    }

    fn shutdown(&mut self) {
        self.lifecycle.begin_shutdown();
        if matches!(self.updates.phase, UpdatePhase::Running { .. }) {
            self.finish_update();
        }
        self.updates.drain_cancelled_restart();
        self.cancel_logins();
        for entry in self.setup.inspections.values_mut() {
            if let Some((_, worker)) = entry.worker.take() {
                let _ = worker.join();
            }
        }
        self.join_recoveries();
        for slot in self.slots.values() {
            let _ = slot.close_and_drain();
        }
        self.take_hub_worker_drain().join();
        self.local.shutdown_before(|| drop(self.host.server.take()));
        if let Some(ui) = self.companion.mailbox.take() {
            ui.close();
        }
        let _ = self.state.db.execute(
            "DELETE FROM daemon_owner WHERE pid=?",
            &[json!(std::process::id())],
        );
    }
}
