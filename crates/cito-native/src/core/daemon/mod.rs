use self::channels::ChannelInventory;
use self::http_actions::{handle_http, respond, InteractiveLogin};
use self::ui_ipc::{spawn_ui, UiChild, UiLaunch, UiMailbox};
use crate::core::{
    config::{
        probe_hub_health, repair_default_hub, same_effective_hub_config,
        same_effective_hub_config_ignoring_trust, ConfigSnapshot, HubProbeOutcome,
    },
    hub::HubEngine,
    identity::{effective_host_name, format_signal_reference, os_host_name, string},
    receiver::{detach_channel_expected, poll_listener},
    registration::{self, HostName},
    state::LocalState,
    transport::HubClient,
    updater::{self, InstallOwnership, UpdateState},
};
use crate::plugins::{
    canonical_hub_endpoint, now_ms, random_uuid_v4, same_canonical_hub_endpoint, LoadedPlugins,
    NativeConfig, CITO_VERSION, UNRESOLVED_HUB_URL_ERROR,
};
use crate::setup::ensure_cli_shims_native;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::net::TcpListener;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
mod channels;
pub(crate) mod companion_projection;
#[cfg(test)]
mod event_tests;
pub(crate) mod host_hub;
mod http_actions;
mod mcp;
mod projection;
pub use companion_projection::project_companion_frame;
#[cfg(test)]
mod tests;
#[cfg(test)]
use super::identity::listener_id;
mod ui_ipc;

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

static SIGNAL_PIPE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn handle_daemon_sig(_: libc::c_int) {
    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
    let fd = SIGNAL_PIPE.load(Ordering::Relaxed);
    if fd >= 0 {
        // SAFETY: write is async-signal-safe; the nonblocking self-pipe stays open
        // until all handlers are restored at shutdown. No locks or allocations occur.
        unsafe {
            libc::write(fd, b"x".as_ptr().cast(), 1);
        }
    }
}

fn request_shutdown() {
    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
}

pub(crate) fn wake_daemon() {
    let fd = SIGNAL_PIPE.load(Ordering::SeqCst);
    if fd >= 0 {
        // SAFETY: the daemon owns this nonblocking descriptor until its workers join.
        unsafe {
            libc::write(fd, [1u8].as_ptr().cast(), 1);
        }
    }
}

pub(crate) fn shutdown_requested() -> bool {
    SHUTDOWN_REQUESTED.load(Ordering::SeqCst)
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
    login_cancelled_at: Option<Instant>,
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

type McpResult = (String, Arc<AtomicBool>, McpObservation);

#[derive(Default)]
struct HubRuntime {
    control: Option<HubControl>,
    last_error: Option<(String, bool)>,
    channel_inventory: Option<Arc<ChannelInventory>>,
    mcp_health: Option<McpObservation>,
    observations: HashMap<HubWorker, (u64, Instant)>,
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

struct EndpointProbe {
    due: Instant,
    calm: u32,
    bindings: Vec<String>,
    worker: Option<thread::JoinHandle<Option<Value>>>,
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
    McpHealth,
    Channels,
    AutoHuman,
    AutoAgent,
    Acks,
}

type HubWorkerKey = (String, HubWorker);

/// Release discovery and operation progress are independent: a failed install
/// does not erase the version or release notes the user selected.
struct DaemonUpdates {
    ownership: Option<InstallOwnership>,
    known: Option<UpdateState>,
    phase: UpdatePhase,
    next_check: Instant,
}

enum UpdateCommand {
    Check,
    Install {
        version: String,
        confirm_major: bool,
        verifying: Arc<AtomicBool>,
    },
}

impl UpdateCommand {
    fn op(&self) -> &'static str {
        match self {
            Self::Check => "check_for_updates",
            Self::Install { .. } => "install_update",
        }
    }
}

enum UpdateOutcome {
    Check(InstallOwnership, Result<(UpdateState, Duration), String>),
    Install(InstallOwnership, Result<updater::StagedUpdate, String>),
}

enum UpdatePhase {
    Idle,
    Running {
        command: UpdateCommand,
        request: Option<(u64, Value)>,
        worker: thread::JoinHandle<UpdateOutcome>,
    },
    Staged(updater::Handover, Option<RestartRequest>),
    Failed(String),
}

struct RestartRequest {
    id: String,
    input: std::process::ChildStdin,
    expires: Instant,
}

impl DaemonUpdates {
    const INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

    fn new() -> Self {
        Self {
            ownership: None,
            known: None,
            phase: UpdatePhase::Idle,
            next_check: Instant::now(),
        }
    }

    fn projection(&self) -> Value {
        let (availability, release) = match self.known.as_ref() {
            Some(UpdateState::Unmanaged) => ("unmanaged", None),
            Some(UpdateState::Current(r)) => ("current", Some(r)),
            Some(UpdateState::Available(r)) => ("available", Some(r)),
            Some(UpdateState::HomebrewAvailable(r)) => ("homebrew_available", Some(r)),
            Some(UpdateState::ConfirmationRequired(r)) => ("confirmation_required", Some(r)),
            None if self.ownership == Some(InstallOwnership::Unmanaged) => ("unmanaged", None),
            None => ("unchecked", None),
        };
        let (progress, error) = match &self.phase {
            UpdatePhase::Idle => ("idle", None),
            UpdatePhase::Running {
                command: UpdateCommand::Check,
                ..
            } => ("checking", None),
            UpdatePhase::Running {
                command: UpdateCommand::Install { verifying, .. },
                ..
            } if verifying.load(Ordering::Acquire) => ("verifying", None),
            UpdatePhase::Running { .. } => ("installing", None),
            UpdatePhase::Staged(..) => ("staged", None),
            UpdatePhase::Failed(error) => ("failed", Some(error)),
        };
        let owner = self.ownership.map(|owner| match owner {
            InstallOwnership::Unmanaged => "unmanaged",
            InstallOwnership::HomebrewManaged => "homebrew_managed",
            InstallOwnership::StandaloneManaged => "standalone_managed",
        });
        fn major(s: &str) -> Option<(usize, &str)> {
            crate::plugins::parse_semver(s).map(|v| v[0])
        }
        let restart_request = match &self.phase {
            UpdatePhase::Staged(_, Some(request)) => Some(&request.id),
            _ => None,
        };
        json!({"restart_request":restart_request,"install_ownership":owner,"current_version":CITO_VERSION,"state":availability,"progress":progress,"error":error,
            "latest_version":release.map(|r| &r.latest_version), "release_url":release.map(|r| &r.release_url),
            "major_jump":release.is_some_and(|r| major(&r.latest_version) > major(CITO_VERSION))})
    }

    fn start(
        &mut self,
        command: UpdateCommand,
        request: Option<(u64, Value)>,
        state_dir: std::path::PathBuf,
    ) -> Result<(), String> {
        if matches!(
            self.phase,
            UpdatePhase::Running { .. } | UpdatePhase::Staged(..)
        ) {
            return Err("Update already in progress".into());
        }
        let install = match &command {
            UpdateCommand::Check => None,
            UpdateCommand::Install {
                version,
                confirm_major,
                verifying,
            } => Some((version.clone(), *confirm_major, verifying.clone())),
        };
        let worker = thread::Builder::new()
            .name("release-updater".into())
            .spawn(move || {
                let outcome = match install {
                    None => {
                        let (owner, check) = updater::check_update(&state_dir);
                        UpdateOutcome::Check(owner, check)
                    }
                    Some((version, confirm, verifying)) => {
                        let (owner, install) =
                            updater::install_update(&state_dir, &version, confirm, || {
                                verifying.store(true, Ordering::Release);
                                wake_daemon();
                            });
                        UpdateOutcome::Install(owner, install)
                    }
                };
                wake_daemon();
                outcome
            })
            .map_err(|e| e.to_string())?;
        self.phase = UpdatePhase::Running {
            command,
            request,
            worker,
        };
        Ok(())
    }
}

pub struct DaemonService {
    updates: DaemonUpdates,
    access: HubAccess,
    pub local: Arc<HubEngine>,
    hubs: HashMap<String, HubRuntime>,
    last_authority_epoch: u64,
    events: Vec<thread::JoinHandle<()>>,
    workers: HashMap<HubWorkerKey, thread::JoinHandle<()>>,
    mcp_results: (
        std::sync::mpsc::Sender<McpResult>,
        std::sync::mpsc::Receiver<McpResult>,
    ),
    probes: HashMap<String, EndpointProbe>,
    session_activity: Option<super::session_activity::SessionActivity>,
    discovery_revision: u64,
    ui: Option<Arc<UiMailbox>>,
    ui_launch: Arc<UiLaunch>,
    ui_generation: u64,
    last_ui: Instant,
    closing: bool,
    purging: bool,
    host_server: Option<super::hub::HubServer>,
    applied_host_config: Option<Value>,
    active_settings_hub: Option<String>,
    menu_open: bool,
    directory_open: bool,
    directory_request: u64,
    directory_pending: Option<(u64, u64, Value)>,
    directory_worker: Option<thread::JoinHandle<()>>,
    last_ui_revision: Mutex<Option<Value>>,
    last_ui_frame: Mutex<Option<Value>>,
    ack_backoff: Arc<Mutex<HashMap<String, (Instant, crate::support::RetryBackoff)>>>,
    setup_serial: Arc<Mutex<()>>,
    retired_auth: Vec<OidcRecovery>,
    setup_inspections: HashMap<String, SetupInspection>,
    setup_completion: Arc<(Mutex<u64>, std::sync::Condvar)>,
    host_hub_error: Option<HostHubError>,
    activity_filter: String,
    activity_hub: String,
    activity_query: String,
}

pub fn run_daemon(config: &NativeConfig, plugins: &LoadedPlugins) {
    if let Err(e) = run_daemon_inner(
        config,
        plugins,
        TcpListener::accept,
        crate::support::poll_until,
    ) {
        eprintln!("cito daemon: {e}");
        std::process::exit(1);
    }
}

fn jwt_exp(token: &str) -> Option<u64> {
    super::login::unverified_payload(token).ok()?["exp"]
        .as_f64()
        .map(|exp| exp as u64)
}

fn poll_deadline(last_poll: Instant) -> Instant {
    let due = last_poll + Duration::from_secs(1);
    let now = Instant::now();
    if due <= now {
        now + Duration::from_millis(50)
    } else {
        due
    }
}

fn run_daemon_inner(
    config: &NativeConfig,
    plugins: &LoadedPlugins,
    accept: impl Fn(&TcpListener) -> std::io::Result<(std::net::TcpStream, std::net::SocketAddr)>,
    wait: impl Fn(&mut [libc::pollfd], Option<Instant>) -> Result<bool, String>,
) -> Result<(), String> {
    let crate::plugins::DaemonAdmission::Start(gate) =
        crate::plugins::handover_stale_daemon(config)?
    else {
        return Ok(());
    };
    let _lock = crate::setup::acquire_daemon_owner(&config.state_dir)?;
    fs::set_permissions(&config.state_dir, fs::Permissions::from_mode(0o700))
        .map_err(|e| e.to_string())?;
    let listener =
        TcpListener::bind(("127.0.0.1", config.daemon_port)).map_err(|e| e.to_string())?;
    // Reusing a published-version permit means this daemon is the replacement,
    // not the owner of the helper Child. Observe its fence without blocking startup.
    let handover = match &gate {
        None => updater::observe_handover(&config.state_dir).map(Some),
        Some(_) => match updater::take_handover_error(&config.state_dir) {
            Ok(None) => Ok(None),
            Ok(Some(error)) | Err(error) => Err(error),
        },
    };
    drop(gate); // Listener and daemon owner now exclude a competing start.
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let mut pipe = [-1; 2];
    // SAFETY: pipe points at two writable descriptors; flags keep signal writes nonblocking.
    if unsafe { libc::pipe(pipe.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let read_pipe = unsafe { std::fs::File::from_raw_fd(pipe[0]) };
    let write_pipe = unsafe { std::fs::File::from_raw_fd(pipe[1]) };
    unsafe {
        libc::fcntl(write_pipe.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK);
        libc::fcntl(read_pipe.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK);
        libc::fcntl(write_pipe.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
        libc::fcntl(read_pipe.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
    }
    let mut service = DaemonService::open(config, plugins)?;
    match handover {
        Ok(Some(receipt)) => service.updates.phase = UpdatePhase::Staged(receipt, None),
        Ok(None) => (),
        Err(error) => {
            service.updates.phase = UpdatePhase::Failed(error);
            service.updates.next_check = Instant::now() + DaemonUpdates::INTERVAL;
        }
    }
    service.record_owner()?;
    let ui_demand = service.ui_launch.clone();
    let service = Arc::new(Mutex::new(service));
    SHUTDOWN_REQUESTED.store(false, Ordering::SeqCst);
    SIGNAL_PIPE.store(write_pipe.as_raw_fd(), Ordering::SeqCst);
    let previous_term = unsafe {
        libc::signal(
            libc::SIGTERM,
            handle_daemon_sig as *const () as libc::sighandler_t,
        )
    };
    let previous_int = unsafe {
        libc::signal(
            libc::SIGINT,
            handle_daemon_sig as *const () as libc::sighandler_t,
        )
    };
    let mut ui: Option<UiChild> = None;
    let mut ui_launch: Option<thread::JoinHandle<()>> = None;
    let (ui_ready, ui_result) = std::sync::mpsc::channel();
    let mut retired_ui: Vec<UiChild> = Vec::new();
    let health = Arc::new(
        json!({"ok":true,"pid":std::process::id(),"stateDir":config.state_dir,"version":CITO_VERSION}),
    );
    let mut calls: Vec<thread::JoinHandle<()>> = Vec::new();
    let mut last_poll = Instant::now();
    let mut poll_requested = true;
    let mut poll_worker: Option<thread::JoinHandle<()>> = None;
    let mut ui_backoff = crate::support::RetryBackoff::default();
    let mut ui_retry = (std::env::var("CITO_DISABLE_UI").as_deref() != Ok("1")).then(Instant::now);
    let mut ui_started = Instant::now();
    let serving = 'running: loop {
        if shutdown_requested() {
            break Ok(());
        }
        loop {
            match accept(&listener) {
                Ok((stream, _)) => {
                    let s = service.clone();
                    // Reserve framing capacity for health when all 64 work slots
                    // are occupied. Every connection still has a hard outer bound.
                    if calls.iter().filter(|call| !call.is_finished()).count() >= 80 {
                        let mut stream = stream;
                        respond(
                            &mut stream,
                            503,
                            &json!({"error":"Too many daemon connections"}),
                        );
                    } else {
                        let health = health.clone();
                        calls.push(thread::spawn(move || handle_http(stream, s, health)));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => break 'running Err(format!("accept: {e}")),
            }
        }
        if poll_worker.as_ref().is_some_and(|w| w.is_finished()) {
            if let Some(worker) = poll_worker.take() {
                let _ = worker.join();
            }
        }
        if (poll_requested || last_poll.elapsed() >= Duration::from_secs(1))
            && poll_worker.is_none()
        {
            let service = Arc::clone(&service);
            poll_worker = Some(thread::spawn(move || {
                if let Ok(mut s) = service.lock() {
                    s.poll_updates();
                    if let Err(e) = s.poll() {
                        eprintln!("cito poll: {e}");
                    }
                }
            }));
            last_poll = Instant::now();
            poll_requested = false;
        }
        let mut pending = Vec::new();
        for call in calls.drain(..) {
            if call.is_finished() {
                let _ = call.join();
            } else {
                pending.push(call);
            }
        }
        calls = pending;
        if ui.as_mut().is_some_and(|u| {
            if u.mailbox.closed.load(Ordering::SeqCst) {
                let _ = u.child.kill();
            }
            u.child.try_wait().ok().flatten().is_some()
        }) {
            let restart = if let Ok(mut s) = service.try_lock() {
                s.disconnect_ui();
                !s.closing && !shutdown_requested()
            } else {
                false
            };
            if restart {
                if let Some(old) = ui.take() {
                    retired_ui.push(old);
                }
                if ui_started.elapsed() >= Duration::from_secs(30) {
                    ui_backoff.reset();
                }
                ui_retry = Some(Instant::now() + ui_backoff.failed());
            }
        }
        let next_ui = ui_result.try_recv().ok().or_else(|| {
            // A failed worker must not leave the launch permanently in flight.
            ui_launch.as_ref().filter(|worker| worker.is_finished())?;
            Some(ui_result.try_recv().ok().flatten())
        });
        if let Some(next) = next_ui {
            if let Some(worker) = ui_launch.take() {
                let _ = worker.join();
            }
            ui = next;
            ui_started = Instant::now();
            ui_retry = ui.is_none().then(|| ui_started + ui_backoff.failed());
        }
        let expedite = ui_demand.requested.swap(false, Ordering::AcqRel);
        if ui_retry.is_some_and(|at| expedite || at <= Instant::now()) {
            ui_retry = None;
            let service = service.clone();
            let ready = ui_ready.clone();
            // Process creation and waiting to attach the mailbox must not hold
            // up the accept loop, even if another request owns the service lock.
            ui_launch = Some(thread::spawn(move || {
                let _ = ready.send(spawn_ui(service));
                wake_daemon();
            }));
        }
        let mut pending_ui = Vec::new();
        for old in retired_ui.drain(..) {
            if old.reader.is_finished() && old.writer.is_finished() {
                let _ = old.reader.join();
                let _ = old.writer.join();
            } else {
                pending_ui.push(old);
            }
        }
        retired_ui = pending_ui;
        let mut fds = [
            libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: read_pipe.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let next = poll_deadline(if poll_worker.is_some() {
            Instant::now()
        } else {
            last_poll
        });
        let deadline = ui_retry.unwrap_or(next).min(next);
        if let Err(error) = wait(&mut fds, Some(deadline)) {
            break Err(format!("poll: {error}"));
        }
        if fds[1].revents != 0 {
            let mut bytes = [0u8; 256];
            // SAFETY: the read end is live and nonblocking; coalesced hints are drained together.
            while unsafe {
                libc::read(
                    read_pipe.as_raw_fd(),
                    bytes.as_mut_ptr().cast(),
                    bytes.len(),
                )
            } > 0
            {}
            poll_requested = true;
        }
    };
    request_shutdown();
    drop(listener);
    if let Some(worker) = poll_worker {
        let _ = worker.join();
    }
    // Set closing before draining calls, then close the final host server after drain.
    let directory_worker = service.lock().ok().and_then(|mut s| {
        s.closing = true;
        s.ui_launch.attached.notify_all();
        s.directory_pending = None;
        s.cancel_logins();
        s.directory_worker.take()
    });
    if let Some(worker) = ui_launch {
        let _ = worker.join();
        ui = ui_result.try_recv().ok().flatten();
    }
    if let Some(worker) = directory_worker {
        let _ = worker.join();
    }
    for call in calls {
        let _ = call.join();
    }
    let mut session_activity = service.lock().ok().and_then(|mut s| {
        s.shutdown();
        s.session_activity.take()
    });
    // Plugin workers drain after receivers stop, without retaining the service mutex.
    if let Some(activity) = session_activity.as_mut() {
        if let Err(error) = activity.shutdown() {
            eprintln!("cito badge cleanup: {error}");
        }
    }
    for mut ui in ui.take().into_iter().chain(retired_ui) {
        if ui.child.try_wait().ok().flatten().is_none() {
            let _ = ui.child.kill();
        }
        let _ = ui.child.wait();
        let _ = ui.reader.join();
        let _ = ui.writer.join();
    }
    drop(service);
    unsafe {
        libc::signal(libc::SIGTERM, previous_term);
        libc::signal(libc::SIGINT, previous_int);
    }
    SIGNAL_PIPE.store(-1, Ordering::SeqCst);
    drop(write_pipe);
    drop(read_pipe);
    serving
}

pub use super::cli::run_cli_command;

impl DaemonService {
    fn open_databases(config: &NativeConfig) -> Result<(LocalState, Arc<HubEngine>), String> {
        let state = LocalState::open(&config.state_dir)?;
        state.db.set_commit_notifier(wake_daemon)?;
        state.recover_dispatch_leases()?;
        let local = HubEngine::open_with_channels(&config.state_dir, "none", false)?;
        Ok((state, Arc::new(local)))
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
        let host_path = config.state_dir.join("host-id");
        let host_id = match fs::read_to_string(&host_path) {
            Ok(s) => s.trim().to_string(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let s = random_uuid_v4();
                fs::write(&host_path, &s).map_err(|e| e.to_string())?;
                s
            }
            Err(e) => return Err(e.to_string()),
        };
        if !crate::is_valid_transcript_uuid(&host_id) {
            return Err("Invalid host-id UUID".into());
        }
        fs::set_permissions(&host_path, fs::Permissions::from_mode(0o600))
            .map_err(|e| e.to_string())?;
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
            hubs: HashMap::new(),
            last_authority_epoch: 0,
            events: Vec::new(),
            workers: HashMap::new(),
            mcp_results: std::sync::mpsc::channel(),
            probes: HashMap::new(),
            session_activity: Some(super::session_activity::SessionActivity::new(
                config, plugins,
            )),
            discovery_revision: 0,
            ui: None,
            ui_launch: Arc::default(),
            ui_generation: 0,
            last_ui: Instant::now() - Duration::from_secs(1),
            closing: false,
            purging: false,
            host_server: None,
            applied_host_config: None,
            active_settings_hub: None,
            menu_open: false,
            directory_open: false,
            directory_request: 0,
            directory_pending: None,
            directory_worker: None,
            last_ui_revision: Mutex::new(None),
            last_ui_frame: Mutex::new(None),
            ack_backoff: Arc::default(),
            setup_serial: Arc::default(),
            retired_auth: Vec::new(),
            // The first poll or on-demand refresh starts inspections after publication.
            setup_inspections: plugins
                .agent_plugins()
                .into_iter()
                .map(|p| (p.id.clone(), SetupInspection::default()))
                .collect(),
            setup_completion: Arc::new((Mutex::new(0), std::sync::Condvar::new())),
            host_hub_error: None,
            activity_filter: "all".into(),
            activity_hub: String::new(),
            activity_query: String::new(),
        };
        service.reload_slots()?;
        Ok(service)
    }

    fn inspect_setup(&self, plugin: &crate::plugins::PluginDescriptor) -> Option<&SetupResult> {
        self.setup_inspections.get(&plugin.id)?.value.as_ref()
    }

    fn invalidate_setup(&mut self, id: &str) {
        if self.plugins.find_by_id(id).is_none() {
            return;
        }
        self.setup_inspections
            .entry(id.to_owned())
            .or_default()
            .invalidate();
        self.refresh_setup_inspections();
    }

    fn refresh_setup_inspections(&mut self) {
        let mut changed = false;
        for (id, entry) in &mut self.setup_inspections {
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
            // First inspection, explicit invalidation, or superseded worker.
            if let Some(plugin) = self.access.plugins.find_by_id(id).cloned() {
                let generation = entry.generation;
                entry.done.store(false, Ordering::SeqCst);
                let notice = CompletionNotice {
                    done: entry.done.clone(),
                    completion: self.setup_completion.clone(),
                };
                entry.worker = Some((
                    generation,
                    thread::spawn(move || {
                        let _notice = notice;
                        super::setup::try_inspect_plugin_setup(&plugin)
                    }),
                ));
            }
        }
        if changed && self.ui.is_some() {
            self.emit(json!({"op":"settings","settings":self.settings()}));
        }
    }
}
impl HubAccess {
    fn raw_config(&self) -> Result<Value, String> {
        serde_json::from_slice(self.config_snapshot()?.bytes()?)
            .map_err(|e| format!("Invalid config.json: {e}"))
    }

    fn config_snapshot(&self) -> Result<ConfigSnapshot, String> {
        ConfigSnapshot::read(&self.config.config_path)
    }
}
impl DaemonService {
    pub fn get_effective_user(&self) -> Result<String, String> {
        self.global_user(&self.raw_config()?)
    }

    fn global_user(&self, raw: &Value) -> Result<String, String> {
        let user = std::env::var("CITO_USER")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| raw["user"].as_str().map(str::to_string))
            .unwrap_or_else(|| self.config.user.clone());
        if !crate::plugins::validate_user(&user) {
            return Err("INVALID_INPUT: Invalid user".into());
        }
        Ok(user.to_ascii_lowercase())
    }

    fn remove_slot(&mut self, name: &str) -> Result<(), String> {
        let closed = self.retire_slot(name);
        self.reconcile_local_channels_active();
        closed
    }

    fn hub_control(&self, name: &str) -> Option<&HubControl> {
        self.hubs.get(name).and_then(|hub| hub.control.as_ref())
    }

    fn hub_authority_epoch(&self, name: &str) -> u64 {
        self.hub_control(name)
            .map_or(1, |c| c.authority_epoch.max(1))
    }

    fn hub_authority(&self, slot: &HubClient) -> Value {
        json!({"hub":slot.name,"endpoint":slot.endpoint(),"epoch":self.hub_authority_epoch(&slot.name),
            "principal_id":slot.identity["principal_id"],"auth_mode":super::hub::configured_auth_mode(&slot.config),
            "instance":slot.authority_id.as_ref()})
    }

    fn hub_authority_matches(&self, slot: &HubClient, expected: &Value) -> bool {
        expected["epoch"] == self.hub_authority_epoch(&slot.name)
            && expected["endpoint"] == slot.endpoint()
            && expected["auth_mode"].as_str() == super::hub::configured_auth_mode(&slot.config)
            && expected.get("hub").is_none_or(|hub| *hub == slot.name)
            && expected
                .get("instance")
                .is_none_or(|id| *id == slot.authority_id.as_ref())
            && super::auth::principal_matches(string(expected, "principal_id"), &slot.identity)
    }

    fn hub_control_mut(&mut self, name: &str) -> &mut HubControl {
        self.hubs
            .entry(name.to_owned())
            .or_default()
            .control
            .get_or_insert_with(HubControl::default)
    }

    fn hub_error(&self, name: &str) -> Option<&(String, bool)> {
        self.hubs.get(name).and_then(|hub| hub.last_error.as_ref())
    }

    fn set_hub_error(&mut self, name: &str, error: String, transient: bool) {
        self.hubs.entry(name.to_owned()).or_default().last_error = Some((error, transient));
    }

    fn clear_hub_error(&mut self, name: &str) {
        if let Some(hub) = self.hubs.get_mut(name) {
            hub.last_error = None;
            if hub.is_empty() {
                self.hubs.remove(name);
            }
        }
    }

    fn refresh_hub_mcp_health(&mut self) {
        for (name, authority, observation) in self.mcp_results.1.try_iter() {
            if self
                .access
                .slots
                .get(&name)
                .is_some_and(|slot| Arc::ptr_eq(&authority, &slot.closed))
            {
                self.hubs.entry(name).or_default().record_mcp(observation);
            }
        }
        let started = Instant::now();
        for (name, slot) in &self.access.slots {
            if slot.local.is_some() {
                continue;
            }
            let reconnect = slot.reconnect_revision();
            if self
                .hubs
                .get(name)
                .and_then(|hub| hub.mcp_health.as_ref())
                .is_some_and(|last| {
                    let ttl = if last.reconnect != reconnect {
                        1
                    } else if last.health.is_none() {
                        5
                    } else {
                        60
                    };
                    started.duration_since(last.started) < Duration::from_secs(ttl)
                })
            {
                continue;
            }
            self.workers
                .entry((name.clone(), HubWorker::McpHealth))
                .or_insert_with(|| {
                    let results = self.mcp_results.0.clone();
                    let authority = slot.closed.clone();
                    let url = string(&slot.config, "url").to_owned();
                    let name = name.clone();
                    thread::spawn(move || {
                        let health = HubMcpHealth::from_probe(probe_hub_health(&url, true));
                        let _ = results.send((
                            name,
                            authority,
                            McpObservation {
                                started,
                                reconnect,
                                health,
                            },
                        ));
                        wake_daemon();
                    })
                });
        }
    }

    // Reload reconciles channel activity after publishing the replacement, so a
    // same-engine swap does not briefly take the embedded channels offline.
    fn retire_slot(&mut self, name: &str) -> Result<(), String> {
        let slot = self.slots.remove(name);
        if slot.is_some() {
            self.sync_activity_authorities()?;
        }
        let closed = slot.as_ref().map_or(Ok(()), HubClient::close_and_drain);
        if let Some(hub) = self.hubs.get_mut(name) {
            hub.channel_inventory = None;
            hub.mcp_health = None;
            hub.observations.clear();
        }
        let workers: Vec<_> = self
            .workers
            .keys()
            // Let the bounded health request settle before starting its successor.
            .filter(|(hub, kind)| hub == name && *kind != HubWorker::McpHealth)
            .cloned()
            .collect();
        for key in workers {
            // Retire the old generation without delaying admission of its successor.
            self.events.extend(self.workers.remove(&key));
        }
        closed
    }

    fn reject_slot_authority(&mut self, name: &str, error: String) -> Result<(), String> {
        self.set_hub_error(name, error, false);
        self.retire_slot(name)?;
        for row in self.state.db.query(
            "SELECT * FROM local_listeners WHERE hub=? AND status='ACTIVE'",
            &[json!(name)],
        )? {
            self.state
                .fence_listener_for(&row, "fenced_before_dispatch")?;
        }
        Ok(())
    }

    pub(super) fn reconcile_local_channels_active(&self) {
        let active = self.slots.values().any(|slot| slot.local.is_some())
            || self
                .host_server
                .as_ref()
                .is_some_and(super::hub::HubServer::is_running);
        self.local.set_channels_active(active);
    }

    fn established(slot: &HubClient) -> bool {
        slot.config["authMode"] != "oidc"
            || (slot.identity["oidc"] == true && !string(&slot.identity, "principal_id").is_empty())
    }

    fn sync_activity_authorities(&self) -> Result<(), String> {
        self.state.sync_activity_authorities(
            self.slots
                .iter()
                .filter_map(|(name, slot)| {
                    let owner = string(&slot.identity, "principal_id");
                    (Self::established(slot) && !owner.is_empty())
                        .then(|| (name.clone(), (slot.endpoint().to_owned(), owner.to_owned())))
                })
                .collect(),
        )
    }

    pub fn reload_slots(&mut self) -> Result<(), String> {
        let result = self.reload_slot_authorities();
        // A failed reload may still have published or retired some slots.
        self.sync_activity_authorities()?;
        if result.is_ok() && !self.closing {
            self.refresh_hub_mcp_health();
        }
        self.reconcile_local_channels_active();
        result
    }

    fn sync_hub_binding(&self, name: &str, url: &str) -> Result<(), String> {
        let Ok(endpoint) = canonical_hub_endpoint(url) else {
            return Ok(());
        };
        let slot = self
            .slots
            .get(name)
            .filter(|slot| slot.endpoint() == endpoint);
        if slot.is_some_and(|slot| slot.binding_url() == url) {
            // This slot already admitted the durable rows; all its writers share the spelling.
            return Ok(());
        }
        let binding = self.state.db.transaction(|db| {
            for table in [
                "local_listeners",
                "local_signals",
                "pending_hub_acks",
                "pending_hub_detaches",
            ] {
                let select =
                    format!("SELECT DISTINCT hub_url FROM {table} WHERE hub=? AND hub_url<>?");
                for row in db.query(&select, &[json!(name), json!(url)])? {
                    let raw = string(&row, "hub_url");
                    if canonical_hub_endpoint(raw).as_ref() == Ok(&endpoint) {
                        db.execute(
                            &format!("UPDATE {table} SET hub_url=? WHERE hub=? AND hub_url=?"),
                            &[json!(url), json!(name), json!(raw)],
                        )?;
                    }
                }
            }
            // Writers read the spelling inside their SQLite transaction. Take the
            // lock in that order and hold it past COMMIT before publishing to clones.
            Ok(slot.map(HubClient::lock_binding_url))
        })?;
        if let Some(mut binding) = binding {
            url.clone_into(&mut binding);
        }
        Ok(())
    }

    fn reload_slot_authorities(&mut self) -> Result<(), String> {
        if self.purging {
            return Err("STATE_ERROR: Local data reset in progress".into());
        }
        if self.closing {
            return Ok(());
        }
        self.retired_auth
            .retain(|recovery| !recovery.worker.is_finished());
        let raw = self.raw_config()?;
        let (default, hubs, rest) =
            crate::plugins::try_normalize_existing_config(Some(&raw.to_string()))?;
        let map = raw
            .as_object()
            .ok_or("INVALID_INPUT: Config must be an object")?;
        crate::plugins::validate_saved_profile(&hubs, map)?;
        self.config.user = self.global_user(&raw)?;
        self.sync_local_host_name(rest.get("host_name").and_then(Value::as_str))?;
        let host = rest.get("host_hub").unwrap_or(&Value::Null);
        let _ = self.sync_host_hub(host);
        let address = self.host_server.as_ref().map(|server| server.address);
        self.config.default_hub = std::env::var("CITO_HUB")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or(default);
        // Reconcile file edits (including CLI setup while offline) with the same
        // profile-owned tombstones as an interactive rename or repoint.
        self.state.db.transaction(|db| {
            let mut prune = false;
            for row in db.query("SELECT alias,hub_url,route_url,target_hub FROM local_hub_aliases WHERE target_hub IS NOT NULL", &[])? {
                let alias = string(&row, "alias");
                let target = string(&row, "target_hub");
                if hubs.contains_key(alias) {
                    http_actions::retire_reused_aliases(db, alias, alias)?;
                }
                if let Some(mut profile) = hubs.get(target).cloned() {
                    crate::plugins::apply_hub_url_override(target, &self.config.default_hub, &mut profile)?;
                    let url = super::config::configured_hub_url(&profile);
                    let route = string(&row, "route_url");
                    let tombstone = matches!(route, "" | "repointed");
                    let previous = if tombstone { string(&row, "hub_url") } else { route };
                    if canonical_hub_endpoint(url).is_ok() && !same_canonical_hub_endpoint(previous, url) {
                        // A tombstone retained at a blocked key is not evidence of a new repoint.
                        if tombstone && db.query(
                            "SELECT hub_url FROM local_hub_aliases WHERE alias=?1 AND target_hub IS NOT NULL AND target_hub<>?2",
                            &[json!(alias), json!(target)],
                        )?.iter().any(|other| same_canonical_hub_endpoint(string(other, "hub_url"), url)) {
                            continue;
                        }
                        http_actions::repoint_hub_aliases(db, target, target, url)?;
                        prune = true;
                    }
                } else {
                    http_actions::remove_hub_alias_owner(db, target)?;
                    prune = true;
                }
            }
            if prune { http_actions::prune_hub_aliases(db, &hubs, &self.config.default_hub)?; }
            Ok(())
        })?;
        // Only a previously configured profile proves removal. Unconfigured
        // legacy recovery rows are retained; disabled profiles remain configured.
        let removed: Vec<_> = self
            .hubs
            .iter()
            .filter(|(name, runtime)| runtime.control.is_some() && !hubs.contains_key(*name))
            .map(|(name, _)| name.clone())
            .collect();
        if !removed.is_empty() {
            let default_hub = self.config.default_hub.clone();
            for name in removed {
                self.purge_hub_state(&name, &hubs, &default_hub)?;
            }
        }
        // Settle non-admissible profiles first: a single file edit can hand a
        // live endpoint to a sibling that sorts before its previous owner.
        let mut candidates = Vec::with_capacity(hubs.len());
        for (name, mut hub) in hubs {
            let file_url = hub["url"].clone();
            crate::plugins::apply_hub_url_override(&name, &self.config.default_hub, &mut hub)?;
            let effective_url = string(&hub, "url");
            let binding_url = file_url
                .as_str()
                .filter(|&url| {
                    url == effective_url || same_canonical_hub_endpoint(url, effective_url)
                })
                .unwrap_or(effective_url);
            if hub["enabled"] == false && self.slots.contains_key(&name) {
                self.retire_slot(&name)?;
            }
            self.sync_hub_binding(&name, binding_url)?;
            let control = self
                .hubs
                .entry(name.clone())
                .or_default()
                .control
                .get_or_insert_with(HubControl::default);
            // Profile authority outlives a connected slot. Only a static token
            // in active use is an authority coordinate not already in the DTO.
            let fingerprint = hub["token"]
                .as_str()
                .filter(|_| hub["authMode"] == "token")
                .filter(|token| !token.is_empty())
                .map(super::identity::hash);
            if control.authority_epoch == 0 || control.static_token_hash != fingerprint {
                // A removed and re-created profile must not reuse its old epoch.
                self.last_authority_epoch += 1;
                control.authority_epoch = self.last_authority_epoch;
                control.static_token_hash = fingerprint;
            }
            if hub["enabled"] == false {
                if let Some(attempt) = control.login.take() {
                    attempt.cancelled.store(true, Ordering::SeqCst);
                }
                if self
                    .hub_error(&name)
                    .is_some_and(|(e, _)| e.starts_with(UNRESOLVED_HUB_URL_ERROR))
                {
                    self.clear_hub_error(&name);
                }
                continue;
            }
            if let Err(error) = canonical_hub_endpoint(effective_url) {
                self.set_hub_error(&name, error, false);
                self.retire_slot(&name)?;
                continue;
            }
            if name != "local" && host_hub::is_own_host_hub_url(string(&hub, "url"), address) {
                self.reject_slot_authority(&name, host_hub::OWN_HUB_ERROR.into())?;
                continue;
            }
            let binding_override = (binding_url != effective_url).then(|| binding_url.to_owned());
            candidates.push((name, hub, binding_override));
        }
        let mut keep = HashSet::new();
        for (name, hub, binding_override) in candidates {
            let control = self
                .hubs
                .get_mut(&name)
                .and_then(|h| h.control.as_mut())
                .expect("configured candidate has authority control");
            // Trust is receiver policy, not a transport or credential generation.
            // Keep the published config current without replacing the stream.
            if let Some(slot) = self.access.slots.get_mut(&name) {
                if slot.config != hub
                    && same_effective_hub_config_ignoring_trust(&slot.config, &hub)
                {
                    if slot.config["trust"] != hub["trust"] && slot.local.is_none() {
                        slot.set_route_trust(crate::plugins::HubTrust::from_config(
                            hub.get("trust"),
                            false,
                        )?);
                    }
                    slot.config = hub.clone();
                }
            }
            if let Some(pending) = control
                .recovery
                .as_mut()
                .filter(|pending| same_effective_hub_config_ignoring_trust(&pending.config, &hub))
            {
                pending.config = hub.clone();
            }
            let access = &self.access;
            let old_slot = access.slots.get(&name);
            let same_config = |old: &HubClient| same_effective_hub_config(&old.config, &hub);
            if control.login.is_some() && old_slot.is_some_and(same_config) {
                keep.insert(name);
                continue;
            }
            let auth = string(&hub, "authMode");
            let user = match &hub["user"] {
                Value::Null => access.config.user.clone(),
                Value::String(user) if crate::plugins::validate_user(user) => {
                    user.to_ascii_lowercase()
                }
                _ => return Err(format!("Invalid user for hub {name}")),
            };
            keep.insert(name.clone());
            let rejection = old_slot
                .filter(|old| same_config(old))
                .and_then(HubClient::rejection);
            let rejected_hash = rejection.as_ref().map(|r| r.hash.clone());
            let mut recovered = None;
            if let Some(pending) = control.recovery.take() {
                if !same_effective_hub_config(&pending.config, &hub)
                    || pending.rejected != rejected_hash
                {
                    pending.cancelled.store(true, Ordering::SeqCst);
                    self.retired_auth.push(pending);
                } else if pending.worker.is_finished() {
                    recovered = Some(pending.worker.join().unwrap_or_else(|_| {
                        Err("AUTH_UNAVAILABLE: recovery worker panicked".into())
                    }));
                } else {
                    control.recovery = Some(pending);
                    if old_slot.is_some_and(|old| {
                        same_config(old)
                            && rejected_hash.is_none()
                            && old.expires_at() > now_ms() / 1000
                    }) {
                        continue;
                    }
                }
            }
            if recovered.is_none()
                && old_slot.is_some_and(|old| {
                    let expires_at = old.expires_at();
                    same_config(old)
                        && (auth == "oidc" || string(&old.identity, "owner_user") == user)
                        && (auth != "oidc"
                            || (control.auth_retry_at > now_ms()
                                && (expires_at == 0
                                    || (rejected_hash.is_none() && expires_at > now_ms() / 1000)))
                            || (rejected_hash.is_none() && expires_at > now_ms() / 1000 + 30))
                })
            {
                continue;
            }
            let mut client = HubClient::new(
                name.clone(),
                hub.clone(),
                &user,
                if hub["url"] == "local://" {
                    Some(self.local.clone())
                } else {
                    None
                },
            );
            if let Some(url) = binding_override {
                *client.lock_binding_url() = url;
            }
            let previous = old_slot.cloned();
            let mut retired_rows = Vec::new();
            if let Some(old) = &previous {
                let changed = old.endpoint() != client.endpoint()
                    || (auth != "oidc"
                        && !super::auth::principal_ids_equal(
                            string(&old.identity, "principal_id"),
                            &format!("none#{user}"),
                        ));
                if changed {
                    for row in access
                        .state
                        .active()?
                        .into_iter()
                        .filter(|r| r["hub"] == name)
                    {
                        if old.local.is_some() {
                            let channel = format!("{}:{}", access.host_id, string(&row, "harness"));
                            let _ = detach_channel_expected(
                                old,
                                string(&row, "listener_id"),
                                &channel,
                                &row,
                            );
                        } else {
                            retired_rows.push(row.clone());
                        }
                        access
                            .state
                            .fence_listener_for(&row, "fenced_before_dispatch")?;
                    }
                }
            }
            if client.local.is_some() {
                client.set_route_trust(crate::plugins::HubTrust::from_config(
                    host.get("trust"),
                    false,
                )?);
            }
            if auth == "oidc" {
                if recovered.is_none() && control.recovery.is_none() {
                    let dir = self.access.config.state_dir.clone();
                    let hub_name = name.clone();
                    let config = hub.clone();
                    let rejected = rejected_hash.clone();
                    let cancelled = Arc::new(super::login::Cancellation::default());
                    let cancel = cancelled.clone();
                    let worker = thread::spawn(move || {
                        super::login::recover_cancellable(
                            &dir,
                            &hub_name,
                            &config,
                            rejected.as_deref(),
                            false,
                            false,
                            (
                                &|| cancel.load(Ordering::SeqCst) || shutdown_requested(),
                                Some(cancel.fd()?),
                            ),
                        )
                    });
                    control.recovery = Some(OidcRecovery {
                        config: hub.clone(),
                        rejected: rejected_hash.clone(),
                        cancelled,
                        worker,
                    });
                }
                let failed = recovered.as_ref().is_some_and(|result| result.is_err());
                let retry_delay = if failed {
                    control.backoff.failed().as_millis() as u64
                } else {
                    1000
                };
                // A background refresh cannot revoke an unexpired, accepted credential.
                if recovered.as_ref().is_none_or(|result| result.is_err())
                    && rejected_hash.is_none()
                    && previous.as_ref().is_some_and(|old| {
                        same_config(old) && old.expires_at() > now_ms() / 1000 && old.has_bearer()
                    })
                {
                    control.auth_retry_at = now_ms() + retry_delay;
                    continue;
                }
                match recovered.unwrap_or_else(|| Err("AUTH_UNAVAILABLE: recovery pending".into()))
                {
                    Ok((token, identity)) => {
                        control.backoff.reset();
                        control.auth_retry_at = 0;
                        let expires_at = jwt_exp(&token).unwrap_or(0);
                        client.set_credentials(Some(token), expires_at);
                        client.identity = identity;
                    }
                    Err(_) => {
                        control.auth_retry_at = now_ms() + retry_delay;
                        client.clear_credentials(rejection)?;
                        if let Some(identity) =
                            super::login::offline_identity(&self.config.state_dir, &name, &hub)
                        {
                            client.identity = identity;
                        }
                    }
                }
            }
            // Retained slots already passed admission; check newly resolved identities
            // before publishing a replacement or starting its event stream.
            // An OIDC client starts with the static user's placeholder identity.
            // Both sides of a collision must have an established principal.
            if let Some(endpoint) =
                host_hub::remote_endpoint(&hub).filter(|_| Self::established(&client))
            {
                if let Some(existing) = self.slots.values().find(|slot| {
                    slot.name != name
                        && Self::established(slot)
                        && host_hub::remote_endpoint(&slot.config).as_ref() == Some(&endpoint)
                        && super::auth::principal_ids_equal(
                            string(&slot.identity, "principal_id"),
                            string(&client.identity, "principal_id"),
                        )
                }) {
                    self.reject_slot_authority(
                        &name,
                        host_hub::duplicate_hub_error(&existing.name),
                    )?;
                    continue;
                }
            }
            // A formerly suppressed slot has recovered. Preserve unrelated
            // diagnostics from rejected edits on disabled or disconnected hubs.
            if previous.is_none()
                && self.hub_error(&name).is_some_and(|(err, _)| {
                    err == host_hub::OWN_HUB_ERROR
                        || err.starts_with(host_hub::DUPLICATE_HUB_ERROR)
                        || err.starts_with(UNRESOLVED_HUB_URL_ERROR)
                })
            {
                self.clear_hub_error(&name);
            }
            let now = now_ms() / 1000;
            let same_authority = previous.as_ref().filter(|old| {
                !old.closed.load(Ordering::Acquire)
                    && same_profile_authority(&old.config, &client.config)
                    && Self::established(old)
                    && Self::established(&client)
                    && super::auth::principal_ids_equal(
                        string(&old.identity, "principal_id"),
                        string(&client.identity, "principal_id"),
                    )
            });
            let retained = same_authority.is_some_and(|old| {
                if auth == "oidc" {
                    rejected_hash.is_none()
                        && old.auth_valid()
                        && old.expires_at() > now
                        && client.expires_at() > now
                } else {
                    old.config["token"].as_str() == client.config["token"].as_str()
                }
            });
            if let Some(old) = previous.as_ref().filter(|_| retained) {
                client.inherit_authority(old);
            } else {
                if let Some(old) = same_authority.filter(|_| auth == "oidc") {
                    client.carry_rpc_observation(old);
                }
                // A failed fence must leave the replacement eligible for retry.
                self.retire_slot(&name)?;
            }
            // Cleanup uses the old profile and channel token. Tie cancellation to
            // the replacement's lifetime so a further switch or shutdown reaps it.
            if let Some(mut cleanup) = previous.clone().filter(|_| !retired_rows.is_empty()) {
                cleanup.closed = client.closed.clone();
                let host = self.host_id.clone();
                self.events.push(thread::spawn(move || {
                    for row in retired_rows {
                        if cleanup.closed.load(Ordering::Acquire) {
                            break;
                        }
                        let channel = format!("{host}:{}", string(&row, "harness"));
                        let _ = detach_channel_expected(
                            &cleanup,
                            string(&row, "listener_id"),
                            &channel,
                            &row,
                        );
                    }
                }));
            }
            // Old writers check the close fence inside their SQLite transaction.
            // This query observes any commit admitted before close.
            // Disabled profiles have no previous slot. Durable binding identity must
            // still be checked before any receiver can use the replacement client.
            for row in self.state.db.query(
                "SELECT * FROM local_listeners WHERE hub=? AND status != \'FENCED_INACTIVE\'",
                &[json!(name)],
            )? {
                let changed = !super::auth::principal_ids_equal(
                    string(&row, "principal_id"),
                    string(&client.identity, "principal_id"),
                ) || row["hub_url"]
                    .as_str()
                    .is_some_and(|url| !client.matches_endpoint(url));
                if changed {
                    self.state
                        .fence_listener_for(&row, "fenced_before_dispatch")?;
                } else if row["hub_url"].is_null() {
                    // Legacy bindings predate URL persistence; record the first known profile.
                    self.state.db.execute("UPDATE local_listeners SET hub_url=? WHERE hub=? AND listener_id=? AND hub_url IS NULL", &[json!(client.binding_url()),row["hub"].clone(),row["listener_id"].clone()])?;
                }
            }
            if !retained && client.can_schedule_rpc() {
                if let Some(events) = client.start_events() {
                    self.events.push(events);
                }
            }
            self.slots.insert(name.clone(), client);
        }
        for (name, runtime) in &mut self.hubs {
            if keep.contains(name) {
                continue;
            }
            if let Some(pending) = runtime.control.as_mut().and_then(|c| c.recovery.take()) {
                pending.cancelled.store(true, Ordering::SeqCst);
                self.retired_auth.push(pending);
            }
        }
        if self
            .active_settings_hub
            .as_ref()
            .is_some_and(|hub| self.hub_control(hub).is_none())
        {
            self.active_settings_hub = None;
        }
        self.ensure_human_nodes()
    }

    pub(super) fn reconcile_unlistened(
        state: &LocalState,
        client: &HubClient,
        host_id: &str,
    ) -> Result<(), String> {
        // Re-read durable intent under the enrollment lock: an explicit re-enable
        // supersedes any pending detach before this worker can mutate the Hub.
        let registration = state.registration_lock(&client.name)?;
        let _registration = registration
            .lock()
            .map_err(|_| "STATE_ERROR: Registration lock poisoned")?;
        Self::reconcile_unlistened_locked(state, client, host_id)
    }

    fn reconcile_unlistened_locked(
        state: &LocalState,
        client: &HubClient,
        host_id: &str,
    ) -> Result<(), String> {
        let mut errors = Vec::new();
        for pending in state.db.query(
            "SELECT listener_id FROM pending_hub_detaches WHERE hub=? ORDER BY listener_id",
            &[json!(client.name)],
        )? {
            let id = string(&pending, "listener_id");
            let result = (|| {
                let target = state
                    .db
                    .read(|db| super::state::DetachTarget::pending_on(db, &client.name, id))?;
                let Some(target) = target else {
                    state.db.execute("DELETE FROM pending_hub_detaches WHERE hub=?1 AND listener_id=?2 AND NOT EXISTS (SELECT 1 FROM local_listeners WHERE hub=?1 AND listener_id=?2 AND status='UNLISTENED')", &[json!(client.name),json!(id)])?;
                    return Ok(());
                };
                if target
                    .endpoint
                    .as_deref()
                    .is_some_and(|url| url != client.endpoint())
                    || !super::auth::principal_matches(&target.principal, &client.identity)
                {
                    return Ok(());
                }
                Self::reconcile_detach_locked(state, client, host_id, &target)
            })();
            if let Err(error) = result {
                errors.push(format!("{id}: {error}"));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(format!("DETACH_PENDING: {}", errors.join("; ")))
        }
    }

    pub(super) fn reconcile_detach_locked(
        state: &LocalState,
        client: &HubClient,
        host_id: &str,
        target: &super::state::DetachTarget,
    ) -> Result<(), String> {
        if state
            .db
            .read(|db| super::state::DetachTarget::pending_on(db, &target.hub, &target.id))?
            .as_ref()
            != Some(target)
        {
            return Ok(()); // This exact intent has already settled or been superseded.
        }
        let clear = || {
            state.clear_pending_detach_if_current(
                &target.hub,
                &target.id,
                target.generation,
                &target.owner,
            )
        };
        // An opt-out recorded before enrollment has no remote owner to retire.
        if target.generation == 0 || target.owner.is_empty() || target.endpoint.is_none() {
            return clear();
        }
        let row = state
            .listener(&target.hub, &target.id)?
            .ok_or("STATE_ERROR: Missing detach binding")?;
        if client.closed.load(Ordering::Acquire)
            || target.hub != client.name
            || target.endpoint.as_deref() != Some(client.endpoint())
            || !client.matches_endpoint(string(&row, "hub_url"))
            || !super::auth::principal_matches(&target.principal, &client.identity)
            || row["host_id"] != host_id
        {
            return Err("STALE_GENERATION: Detach target authority changed".into());
        }
        let channel = format!("{host_id}:{}", string(&row, "harness"));
        if let Some((remote, _)) = client.kv_get(&target.id)? {
            if super::registration::remote_matches_listener(&remote, &row, &channel)
                && remote["channels"][&channel]["state"] == "ACTIVE"
            {
                detach_channel_expected(client, &target.id, &channel, &row)?;
            }
        }
        clear()
    }

    // Callers hold the Hub registration lock across the authoritative read/write
    // and projection, so an older snapshot cannot overwrite a newer policy result.
    pub(super) fn reconcile_human_scope(
        state: &LocalState,
        client: &HubClient,
        host_id: &str,
        remote: &Value,
    ) -> Result<(), String> {
        if remote["harness"] == "human" {
            Self::reconcile_directory_scope(state, client, host_id, remote)?;
        }
        Ok(())
    }

    fn reconcile_directory_scope(
        state: &LocalState,
        client: &HubClient,
        host_id: &str,
        remote: &Value,
    ) -> Result<(), String> {
        if client.closed.load(Ordering::SeqCst) {
            return Ok(());
        }
        let Some(row) = state.listener(&client.name, string(remote, "listener_id"))? else {
            return Ok(());
        };
        Self::project_listener_scope(
            state,
            client,
            &format!("{host_id}:{}", string(&row, "harness")),
            &row,
            remote,
        )
    }

    fn project_listener_scope(
        state: &LocalState,
        client: &HubClient,
        channel: &str,
        row: &Value,
        remote: &Value,
    ) -> Result<(), String> {
        if row["status"] != "ACTIVE"
            || row["harness"] != remote["harness"]
            || !client.matches_endpoint(string(row, "hub_url"))
            || !super::auth::principal_ids_equal(
                string(row, "principal_id"),
                string(&client.identity, "principal_id"),
            )
            || !super::registration::remote_matches_listener(remote, row, channel)
            || (row["harness"] != "human" && remote["channels"][channel]["state"] != "ACTIVE")
        {
            return Ok(());
        }
        let scope = match remote["scope"].as_str() {
            Some("self")
                if row["harness"] != "human"
                    && remote["scope_explicit"] != true
                    && super::hub::default_registration_scope(
                        super::hub::configured_auth_mode(&client.config).unwrap_or_default(),
                    ) == "workspace" =>
            {
                "workspace"
            }
            Some(scope @ ("self" | "workspace")) => scope,
            _ => return Ok(()),
        };
        if row["harness"] == "human" || row["scope"] != scope {
            state.db.transaction(|db| {
                client.check_current()?;
                db.execute("UPDATE local_listeners SET scope=? WHERE hub=? AND listener_id=? AND status='ACTIVE' AND binding_generation=? AND owner_token=?", &[json!(scope),row["hub"].clone(),row["listener_id"].clone(),row["binding_generation"].clone(),row["owner_token"].clone()])?;
                Ok(())
            })?;
        }
        Ok(())
    }

    fn sync_local_host_name(&mut self, configured: Option<&str>) -> Result<(), String> {
        if self
            .host_name
            .update(&self.state, &self.host_id, effective_host_name(configured))?
        {
            // Reconsider every active binding on the next poll, without waiting
            // for the lease refresh interval or issuing RPCs from the edit.
            for hub in self.hubs.values_mut() {
                hub.observations
                    .retain(|kind, _| !matches!(kind, HubWorker::Listener(_)));
            }
            wake_daemon();
        }
        Ok(())
    }

    fn ensure_human_nodes(&mut self) -> Result<(), String> {
        for (slot_name, client) in self.slots.clone() {
            let registration = self.state.registration_lock(&slot_name)?;
            let _local_guard = if client.local.is_some() {
                let Some(guard) = try_registration(&registration)? else {
                    continue;
                };
                let _ = Self::reconcile_unlistened_locked(&self.state, &client, &self.host_id);
                Some(guard)
            } else {
                None
            };
            if !client.can_schedule_rpc() {
                continue;
            }
            if super::registration::local_node(&self.state, &client, "human", "default")?
                .is_some_and(|r| matches!(r["status"].as_str(), Some("ACTIVE" | "UNLISTENED")))
            {
                continue;
            }
            let args = json!({"about":"Human receiver"});
            let caller = json!({"harness":"human","session_id":"default","cwd":"","title":"Human"});
            if client.local.is_some() {
                match super::registration::register_automatic_human_locked(
                    &self.state,
                    &client,
                    &self.host_id,
                    &self.host_name,
                    &args,
                    &caller,
                ) {
                    // A Hub-wide pause can predate this local profile. Enrollment is
                    // optional; preserving that pause must not reject unrelated settings.
                    Err(error) if error.starts_with("BINDING_REQUIRED:") => {}
                    result => {
                        result?;
                    }
                }
                continue;
            }
            let key = (slot_name, HubWorker::AutoHuman);
            if self.workers.contains_key(&key) {
                continue;
            }
            let state = self.state.clone();
            let host = self.host_id.clone();
            let host_name = self.host_name.clone();
            self.workers.insert(
                key,
                thread::spawn(move || {
                    let _ = registration::register_automatic_human_with_host_name(
                        &state, &client, &host, &host_name, &args, &caller,
                    );
                }),
            );
        }
        Ok(())
    }
}
impl HubAccess {
    fn slot(&self, name: &str) -> Result<&HubClient, String> {
        self.slots
            .get(name)
            .ok_or_else(|| format!("INVALID_INPUT: Unknown or disabled hub: {name}"))
    }

    fn record_directory_reference(&self, hub: &str, public_id: &str) -> Result<(), String> {
        // Unlike a displayed address, history must stay scoped when another
        // Hub is connected or the default changes.
        self.state
            .record_directory_reference(&format!("{hub}:{public_id}"), now_ms())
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
        if !self.qualify_reference(hub) && !id.contains(':') {
            id.into()
        } else {
            format!("{hub}:{id}")
        }
    }
}
impl DaemonService {
    fn poll_updates(&mut self) {
        if self.purging || self.closing {
            return;
        }
        if matches!(&self.updates.phase, UpdatePhase::Running { worker, .. } if worker.is_finished())
        {
            self.finish_update();
        }
        if let UpdatePhase::Staged(_, pending) = &mut self.updates.phase {
            if pending
                .as_ref()
                .is_some_and(|r| Instant::now() >= r.expires)
            {
                pending.take();
            }
        }
        if matches!(&self.updates.phase, UpdatePhase::Staged(worker, _) if worker.is_finished()) {
            let UpdatePhase::Staged(worker, _) =
                std::mem::replace(&mut self.updates.phase, UpdatePhase::Idle)
            else {
                unreachable!()
            };
            if let Err(error) = worker
                .join()
                .unwrap_or_else(|_| Err("Update helper waiter stopped".into()))
            {
                self.updates.phase = UpdatePhase::Failed(error);
                self.updates.next_check = Instant::now() + DaemonUpdates::INTERVAL;
            }
        }
        if self.updates.next_check <= Instant::now()
            && matches!(
                self.updates.phase,
                UpdatePhase::Idle | UpdatePhase::Failed(_)
            )
        {
            if let Err(error) = self.updates.start(
                UpdateCommand::Check,
                None,
                self.access.config.state_dir.clone(),
            ) {
                self.updates.phase = UpdatePhase::Failed(error);
                self.updates.next_check = Instant::now() + DaemonUpdates::INTERVAL;
            }
        }
    }

    fn finish_update(&mut self) {
        let UpdatePhase::Running {
            command,
            request,
            worker,
        } = std::mem::replace(&mut self.updates.phase, UpdatePhase::Idle)
        else {
            return;
        };
        let mut receipt = json!({"op":"state", "source_op":command.op(), "ok":true});
        let result = match worker.join() {
            Ok(UpdateOutcome::Check(owner, checked)) => {
                self.updates.ownership = Some(owner);
                let age = checked.as_ref().map_or(Duration::ZERO, |(_, age)| *age);
                self.updates.next_check =
                    Instant::now() + DaemonUpdates::INTERVAL.saturating_sub(age);
                checked.map(|(known, _)| self.updates.known = Some(known))
            }
            Ok(UpdateOutcome::Install(owner, installed)) => {
                self.updates.ownership = Some(owner);
                installed.and_then(|(mut input, helper)| {
                    let current = request
                        .as_ref()
                        .is_some_and(|(g, _)| *g == self.ui_generation);
                    let pending = if !current || self.closing {
                        None // Dropping the pipe without confirmation cancels staging.
                    } else if self.ui.is_some() {
                        Some(RestartRequest {
                            id: random_uuid_v4(),
                            input,
                            expires: Instant::now() + Duration::from_secs(600),
                        })
                    } else {
                        std::io::Write::write_all(&mut input, b"restart\n")
                            .map_err(|e| e.to_string())?;
                        None
                    };
                    self.updates.phase = UpdatePhase::Staged(helper, pending);
                    receipt["committed"] = json!(true);
                    Ok(())
                })
            }
            Err(_) => Err("Update worker stopped".into()),
        };
        if let Err(error) = result {
            receipt["ok"] = json!(false);
            receipt["op"] = json!("error");
            receipt["error"] = json!(error);
            self.updates.next_check = Instant::now() + DaemonUpdates::INTERVAL;
            self.updates.phase = UpdatePhase::Failed(error);
        }
        if let Some((_, id)) = request.filter(|(generation, _)| *generation == self.ui_generation) {
            receipt["request_id"] = id;
            receipt["update"] = self.updates.projection();
            self.emit(receipt);
        }
    }

    fn retire_update_check(&mut self) -> Option<thread::JoinHandle<UpdateOutcome>> {
        // The purge gate excludes installs. Drain discovery outside the service
        // lock before deleting its cache; a retired request cannot publish again.
        if !matches!(
            self.updates.phase,
            UpdatePhase::Running {
                command: UpdateCommand::Check,
                ..
            }
        ) {
            return None;
        }
        if let UpdatePhase::Running {
            worker,
            request,
            command,
        } = std::mem::replace(&mut self.updates.phase, UpdatePhase::Idle)
        {
            if let Some((_, id)) = request.filter(|(g, _)| *g == self.ui_generation) {
                self.emit(json!({"op":"error", "request_id":id,"source_op":command.op(), "error":"Update check superseded by local data reset"}));
            }
            Some(worker)
        } else {
            None
        }
    }

    fn check_update_reset(&self) -> Result<(), String> {
        if matches!(
            self.updates.phase,
            UpdatePhase::Running {
                command: UpdateCommand::Install { .. },
                ..
            } | UpdatePhase::Staged(..)
        ) {
            Err("Update in progress; wait before deleting local data".into())
        } else {
            Ok(())
        }
    }

    fn confirm_staged_restart(
        &mut self,
        action: &Value,
        generation: Option<u64>,
    ) -> Result<Value, String> {
        let accept = action["confirm"]
            .as_bool()
            .ok_or("INVALID_INPUT: confirm must be boolean")?;
        let UpdatePhase::Staged(_, pending) = &mut self.updates.phase else {
            return Err("No staged update".into());
        };
        if generation != Some(self.ui_generation)
            || self
                .ui
                .as_ref()
                .is_none_or(|ui| ui.closed.load(Ordering::SeqCst))
            || !pending
                .as_ref()
                .is_some_and(|r| action["restart_request"] == r.id && Instant::now() < r.expires)
        {
            return Err("Stale restart confirmation".into());
        }
        let mut request = pending.take().unwrap();
        if accept {
            std::io::Write::write_all(&mut request.input, b"restart\n")
                .map_err(|e| e.to_string())?;
        }
        Ok(json!({"ok":true}))
    }

    fn request_update(&mut self, action: &Value) -> Result<Value, String> {
        let command = if action["op"] == "check_for_updates" {
            UpdateCommand::Check
        } else {
            UpdateCommand::Install {
                version: action["version"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .ok_or("INVALID_INPUT: version required")?
                    .to_owned(),
                verifying: Arc::default(),
                confirm_major: action
                    .get("confirm_major")
                    .map(|v| {
                        v.as_bool()
                            .ok_or("INVALID_INPUT: confirm_major must be boolean")
                    })
                    .transpose()?
                    .unwrap_or(false),
            }
        };
        self.updates.start(
            command,
            Some((self.ui_generation, action["request_id"].clone())),
            self.access.config.state_dir.clone(),
        )?;
        Ok(
            json!({"accepted":true,"ok":true,"source_op":action["op"],"request_id":action["request_id"]}),
        )
    }

    pub fn poll(&mut self) -> Result<(), String> {
        if self.purging {
            return Ok(());
        }
        self.events.retain(|event| !event.is_finished());
        self.refresh_setup_inspections();
        self.reload_slots()?;
        self.poll_current_slots()
    }

    fn poll_current_slots(&mut self) -> Result<(), String> {
        // Successful background RPCs or event reconnection supersede transport
        // errors, but cannot resolve a rejected configuration edit.
        for (hub, runtime) in &mut self.hubs {
            if runtime.last_error.as_ref().is_some_and(|(_, transient)| {
                *transient
                    && self
                        .access
                        .slot(hub)
                        .is_ok_and(|slot| slot.connection_status() == "connected")
            }) {
                runtime.last_error = None;
            }
        }
        self.hubs.retain(|_, runtime| !runtime.is_empty());
        let finished: Vec<_> = self
            .workers
            .iter()
            .filter(|(_, worker)| worker.is_finished())
            .map(|(key, _)| key.clone())
            .collect();
        let projection_finished = finished
            .iter()
            .any(|(_, kind)| matches!(kind, HubWorker::Channels | HubWorker::McpHealth));
        for key in finished {
            if let Some(worker) = self.workers.remove(&key) {
                let _ = worker.join();
            }
        }
        self.flush_acks();
        // The registry owns background tasks; the per-hub owner serializes these
        // tasks with explicit reads and mutations outside the service mutex.
        if let Some(selected) = &self.active_settings_hub {
            let slots: Vec<_> = self
                .slots
                .values()
                .filter_map(|slot| {
                    let selected = &slot.name == selected;
                    let key = (slot.name.clone(), HubWorker::Channels);
                    (slot.local.is_none()
                        && (selected || slot.auth_valid())
                        && !self.workers.contains_key(&key))
                    .then(|| (key, slot.clone(), selected))
                })
                .collect();
            for (key, slot, selected) in slots {
                let inventory = self.channel_inventory(&slot);
                let (due, observed_gen) = {
                    let cached = inventory.cached.lock().map_err(|e| e.to_string())?;
                    (cached.refresh_due(&slot, selected), cached.completed_gen)
                };
                if due {
                    self.workers.insert(
                        key,
                        thread::spawn(move || {
                            let _ = inventory.refresh(&slot, observed_gen);
                            wake_daemon();
                        }),
                    );
                }
            }
        }
        for (hub, slot) in &self.access.slots {
            let key = (hub.clone(), HubWorker::Directory);
            let revision = slot.event_revision();
            let due = self
                .hubs
                .get(hub)
                .and_then(|runtime| runtime.observations.get(&HubWorker::Directory))
                .is_none_or(|(seen, at)| *seen != revision || *at <= Instant::now());
            if due && !self.workers.contains_key(&key) && slot.can_schedule_rpc() {
                self.hubs
                    .entry(hub.clone())
                    .or_default()
                    .observations
                    .insert(
                        HubWorker::Directory,
                        (revision, Instant::now() + Duration::from_secs(30)),
                    );
                let slot = slot.clone();
                let state = self.state.clone();
                let host_id = self.host_id.clone();
                let flights = self.directory_flights.clone();
                self.workers.insert(
                    key,
                    thread::spawn(move || {
                        let refreshed = (|| -> Result<(), String> {
                            flights.refresh(&slot)?;
                            let registration = state.registration_lock(&slot.name)?;
                            let _registration = registration
                                .lock()
                                .map_err(|_| "STATE_ERROR: Registration lock poisoned")?;
                            if slot.closed.load(Ordering::Acquire) {
                                return Ok(());
                            }
                            // A Human policy write may have advanced the cache while we
                            // waited. Project its current record, not the earlier RPC result.
                            for remote in slot.cached_directory() {
                                Self::reconcile_directory_scope(&state, &slot, &host_id, &remote)?;
                            }
                            Ok(())
                        })();
                        wake_daemon();
                        if refreshed.is_ok() && slot.local.is_none() {
                            let _ = Self::reconcile_unlistened(&state, &slot, &host_id);
                        }
                    }),
                );
            }
        }
        self.schedule_probes()?;
        let active = self.state.active()?;
        let active_listeners: HashSet<(String, String)> = active
            .iter()
            .map(|row| {
                (
                    string(row, "hub").to_owned(),
                    string(row, "listener_id").to_owned(),
                )
            })
            .collect();
        for (hub, runtime) in &mut self.hubs {
            let live_slot = self.access.slots.contains_key(hub);
            runtime.observations.retain(|kind, _| match kind {
                HubWorker::Directory => live_slot,
                HubWorker::Listener(id) => active_listeners.contains(&(hub.clone(), id.clone())),
                _ => false,
            });
        }
        let machine_name = os_host_name();
        for row in active {
            let hub = string(&row, "hub");
            let key = (
                hub.to_owned(),
                HubWorker::Listener(string(&row, "listener_id").to_owned()),
            );
            if self.workers.contains_key(&key) {
                continue;
            }
            let Ok(slot) = self.slot(hub).cloned() else {
                continue;
            };
            if !slot.can_schedule_rpc() {
                continue;
            }
            let revision = slot.event_revision();
            let retry_due = self
                .state
                .db
                .query(
                    "SELECT retry_at_ms FROM wake_retries WHERE hub=? AND listener_id=?",
                    &[row["hub"].clone(), row["listener_id"].clone()],
                )?
                .first()
                .and_then(|r| r["retry_at_ms"].as_u64())
                .is_some_and(|at| at <= now_ms());
            let channel = format!("{}:{}", self.host_id, string(&row, "harness"));
            let heartbeat_due = slot
                .cached_directory()
                .iter()
                .find(|remote| remote["listener_id"] == row["listener_id"])
                .and_then(|remote| remote["channels"][&channel]["updated_at_ms"].as_u64())
                .is_some_and(|at| slot.server_now().saturating_sub(at) >= 20_000);
            if !retry_due
                && !heartbeat_due
                && self
                    .hubs
                    .get(hub)
                    .and_then(|runtime| runtime.observations.get(&key.1))
                    .is_some_and(|(seen, at)| *seen == revision && *at > Instant::now())
            {
                continue;
            }
            self.hubs
                .entry(hub.to_owned())
                .or_default()
                .observations
                .insert(
                    key.1.clone(),
                    (revision, Instant::now() + Duration::from_secs(30)),
                );
            let state = self.state.clone();
            let state_dir = self.config.state_dir.clone();
            let host_id = self.host_id.clone();
            let plugin = self.plugins.find_by_id(string(&row, "harness")).cloned();
            let machine_name = machine_name.clone();
            let host_name = self.host_name.clone();
            self.workers.insert(
                key,
                thread::spawn(move || {
                    if row["harness"] == "human" {
                        let Ok(lock) = state.registration_lock(&slot.name) else {
                            return;
                        };
                        let Ok(_guard) = lock.lock() else {
                            return;
                        };
                        let Ok(Some(current)) =
                            state.listener(&slot.name, string(&row, "listener_id"))
                        else {
                            return;
                        };
                        if slot.closed.load(Ordering::Acquire)
                            || current["status"] != "ACTIVE"
                            || current["binding_generation"] != row["binding_generation"]
                            || current["owner_token"] != row["owner_token"]
                        {
                            return;
                        }
                        if let Err(error) = Self::heartbeat_human(
                            &slot,
                            &host_id,
                            &row,
                            &machine_name,
                            &host_name.current(),
                        ) {
                            if error.starts_with("STALE_GENERATION:") {
                                let _ = slot.with_current(|| {
                                    state.fence_listener_for(&row, "fenced_before_dispatch")
                                });
                            }
                            return;
                        }
                    } else {
                        let channel = format!("{}:{}", host_id, string(&row, "harness"));
                        if !Self::heartbeat_agent(&state, &slot, &host_id, &channel, &row)
                            .unwrap_or(false)
                        {
                            return;
                        }
                    }
                    if let Err(error) =
                        poll_listener(&state, &slot, &row, plugin.as_ref(), &state_dir, |_| {})
                    {
                        if !slot.closed.load(Ordering::SeqCst) {
                            eprintln!("cito receiver {}: {error}", slot.name);
                        }
                    }
                }),
            );
        }
        self.update_discovery_demand();
        let live = self.live_receivers()?;
        let changed = self
            .session_activity
            .as_mut()
            .map(|activity| activity.tick(&self.access.state, &live))
            .transpose()?
            .unwrap_or(false);
        self.discovery_revision = self.discovery_revision.wrapping_add(u64::from(changed));
        self.auto_listen()?;
        if changed || projection_finished || self.last_ui.elapsed() >= Duration::from_secs(1) {
            if self.should_poll_push_ui() {
                self.push_ui();
            }
            self.last_ui = Instant::now();
        }
        Ok(())
    }

    fn should_poll_push_ui(&self) -> bool {
        if self.ui.is_none() {
            return false;
        }
        if self.active_settings_hub.is_some() {
            return true;
        }
        let Ok(previous) = self.last_ui_revision.lock() else {
            return true;
        };
        // Closed Settings cannot be invalidated by embedded channel inventories.
        previous
            .as_ref()
            .is_none_or(|old| !self.ui_revision(None).is_ok_and(|new| new == *old))
    }

    fn heartbeat_human(
        slot: &HubClient,
        host_id: &str,
        row: &Value,
        machine_name: &str,
        host_name: &str,
    ) -> Result<(), String> {
        let id = string(row, "listener_id");
        let channel = format!("{host_id}:human");
        let cached = slot.cached_directory();
        let mut attachment = cached
            .iter()
            .find(|record| record["listener_id"] == id)
            .and_then(|record| record["channels"].get(&channel));
        let legacy_drift = |ch: &Value| {
            super::lease::raw_machine_name(&ch["os_host_name"]).is_none()
                && ch["host_name"] != machine_name
        };
        let observed;
        if attachment.is_some_and(legacy_drift) {
            // Baseline Hubs only renew the lease on heartbeat. Repair the raw
            // name with an idempotent attach, but only on the still-owned device.
            observed = slot.kv_get(id)?;
            attachment = None;
            if let Some((remote, _)) = &observed {
                let ch = &remote["channels"][&channel];
                if ch["state"] == "ACTIVE"
                    && registration::remote_matches_listener(remote, row, &channel)
                {
                    if legacy_drift(ch) {
                        let generation = row["binding_generation"]
                            .as_u64()
                            .ok_or("STATE_ERROR: Invalid Human binding generation")?;
                        registration::attach_human_device(
                            slot,
                            host_id,
                            machine_name,
                            host_name,
                            Some(id),
                            generation,
                            string(row, "owner_token"),
                        )?;
                        return Ok(());
                    }
                    attachment = Some(ch);
                }
            }
        }
        if attachment.is_none_or(|ch| {
            let metadata_drift = super::lease::raw_machine_name(&ch["os_host_name"]).is_some()
                && (ch["os_host_name"] != machine_name || ch["host_name"] != host_name);
            metadata_drift
                || ch["updated_at_ms"]
                    .as_u64()
                    .is_none_or(|updated| slot.server_now().saturating_sub(updated) >= 20_000)
        }) {
            // The Hub admits the metadata update only on the still-owned, live binding.
            slot.human_request("human_device_heartbeat", &json!({"node_id":row["listener_id"],"channel_id":channel,"binding_generation":row["binding_generation"],"owner_token":row["owner_token"],"host_name":machine_name,"os_host_name":machine_name,"display_host_name":host_name}))?;
        }
        Ok(())
    }

    fn heartbeat_agent(
        state: &LocalState,
        slot: &HubClient,
        host_id: &str,
        channel: &str,
        queued: &Value,
    ) -> Result<bool, String> {
        let id = string(queued, "listener_id");
        let lock = state.registration_lock(&slot.name)?;
        let _guard = lock
            .lock()
            .map_err(|_| "STATE_ERROR: Registration lock poisoned")?;
        let Some(row) = state.listener(&slot.name, id)?.filter(|row| {
            row["status"] == "ACTIVE"
                && row["binding_generation"] == queued["binding_generation"]
                && row["owner_token"] == queued["owner_token"]
        }) else {
            return Ok(false);
        };
        if let Ok(Some((mut remote, revision))) = slot.kv_get(id) {
            if !super::registration::remote_matches_listener(&remote, &row, channel)
                || remote["channels"][channel]["state"] != "ACTIVE"
            {
                slot.with_current(|| state.fence_listener_for(&row, "fenced_before_dispatch"))?;
                return Ok(false);
            }
            Self::project_listener_scope(state, slot, channel, &row, &remote)?;
            let host_name = &row["host_name"];
            let mode = row["listen_mode"].as_str().unwrap_or("manual");
            let mut changed = false;
            if remote["host_id"] == host_id && remote["listen_mode"] != mode {
                remote["listen_mode"] = json!(mode);
                changed = true;
            }
            if remote["host_id"] == host_id && &remote["host_name"] != host_name {
                remote["host_name"] = host_name.clone();
                changed = true;
            }
            if let Ok(Some(title)) =
                state.custom_title(string(&row, "harness"), string(&row, "session_id"))
            {
                // A failed naming-intent save leaves the newly committed binding title intact.
                if row["title"] == title
                    && (remote["title"] != title || remote["custom_title"] != true)
                {
                    remote["title"] = json!(title);
                    remote["custom_title"] = json!(true);
                    changed = true;
                }
            }
            if let Some(ch) = remote["channels"]
                .get_mut(channel)
                .and_then(Value::as_object_mut)
            {
                if ch.get("listen_mode").and_then(Value::as_str) != Some(mode) {
                    ch.insert("listen_mode".into(), json!(mode));
                    changed = true;
                }
                if ch.get("host_name") != Some(host_name) {
                    ch.insert("host_name".into(), host_name.clone());
                    changed = true;
                }
                let now = slot.server_now();
                if now.saturating_sub(ch.get("updated_at_ms").and_then(Value::as_u64).unwrap_or(0))
                    >= 20_000
                {
                    ch.insert("updated_at_ms".into(), json!(now));
                    changed = true;
                }
            }
            if changed {
                let _ = slot.kv_save(id, &remote, Some(revision));
            }
        }
        Ok(true)
    }

    fn schedule_probes(&mut self) -> Result<(), String> {
        let mut groups = std::collections::BTreeMap::<String, Vec<Value>>::new();
        for row in self
            .state
            .active()?
            .into_iter()
            .filter(|row| row["harness"] != "human")
        {
            let start = row["endpoint_pid"]
                .as_u64()
                .and_then(|pid| crate::support::process_start(pid as u32));
            let key = json!([
                row["harness"],
                row["session_id"],
                row["endpoint_pid"],
                row["process_identity"],
                row["cwd"],
                start
            ])
            .to_string();
            groups.entry(key).or_default().push(row);
        }
        self.probes.retain(|key, probe| {
            groups.contains_key(key)
                || probe
                    .worker
                    .as_ref()
                    .is_some_and(|worker| !worker.is_finished())
        });
        for (key, rows) in groups {
            let bindings: Vec<String> = rows
                .iter()
                .map(|row| -> Result<String,String> {
                    let pending = !self.state.db.query("SELECT 1 FROM local_signals WHERE hub=? AND listener_id=? AND state IN ('RECEIVED','DISPATCHING') LIMIT 1", &[row["hub"].clone(),row["listener_id"].clone()])?.is_empty();
                    Ok(json!([row["hub"], row["binding_generation"], row["owner_token"],pending]).to_string())
                })
                .collect::<Result<_,_>>()?;
            let probe = self.probes.entry(key).or_insert_with(|| EndpointProbe {
                due: Instant::now(),
                calm: 0,
                bindings: bindings.clone(),
                worker: None,
            });
            if probe
                .worker
                .as_ref()
                .is_some_and(|worker| worker.is_finished())
            {
                let observation = probe
                    .worker
                    .take()
                    .and_then(|worker| worker.join().ok().flatten());
                let quiet = observation.is_some();
                if let (Some(activity), Some(observation)) =
                    (&mut self.session_activity, observation)
                {
                    activity.observe_badge(&observation);
                }
                probe.calm = if quiet {
                    probe.calm.saturating_add(1).min(5)
                } else {
                    0
                };
                probe.due = Instant::now() + Duration::from_secs((1u64 << probe.calm).min(30));
            }
            if bindings != probe.bindings {
                probe.bindings = bindings;
                probe.due = Instant::now();
                probe.calm = 0;
            }
            if probe.worker.is_some() || probe.due > Instant::now() {
                continue;
            }
            let Some(plugin) = self
                .access
                .plugins
                .find_by_id(string(&rows[0], "harness"))
                .cloned()
            else {
                continue;
            };
            let state = self.access.state.clone();
            let dir = self.access.config.state_dir.clone();
            let targets: Vec<_> = rows
                .into_iter()
                .filter_map(|row| {
                    self.access
                        .slots
                        .get(string(&row, "hub"))
                        .cloned()
                        .map(|client| (row, client))
                })
                .collect();
            if targets.is_empty() {
                continue;
            }
            probe.worker = Some(thread::spawn(move || {
                let row = &targets[0].0;
                let result = super::receiver::plugin_request(
                    &plugin,
                    &json!({"op":"probe","session_id":row["session_id"],"endpoint_pid":row["endpoint_pid"],"process_identity":row["process_identity"],"cwd":row["cwd"],"state_dir":dir}),
                    None,
                    None,
                );
                let quiet = result
                    .as_ref()
                    .is_ok_and(|result| result["ok"] == true && result["status"] == "alive");
                let result = result.unwrap_or_else(|error| json!({"ok":false,"error":error}));
                let mut observation = targets[0].0.clone();
                if let Some(badge) = result.get("badge") {
                    observation["badge"] = badge.clone();
                }
                for (row, client) in targets {
                    let _ = super::receiver::apply_probe(&state, &client, &row, &result);
                }
                wake_daemon();
                quiet.then_some(observation)
            }));
        }
        Ok(())
    }

    pub(super) fn normalized_hub_profile(
        &self,
        raw: &Value,
        hub: &str,
    ) -> Result<Option<Value>, String> {
        let (_, mut hubs, _) =
            crate::plugins::try_normalize_existing_config(Some(&raw.to_string()))?;
        hubs.remove(hub)
            .map(|mut profile| {
                crate::plugins::apply_hub_url_override(
                    hub,
                    &self.config.default_hub,
                    &mut profile,
                )?;
                Ok(profile)
            })
            .transpose()
    }

    fn auto_listen_profile(&self, hub: &str) -> Result<Value, String> {
        match self.slot(hub) {
            Ok(slot) => Ok(slot.config.clone()),
            Err(_) => self
                .normalized_hub_profile(&self.raw_config()?, hub)?
                .ok_or_else(|| format!("INVALID_INPUT: Unknown hub: {hub}")),
        }
    }

    fn stop_discovery(&mut self, hub: &str) {
        self.hub_control_mut(hub)
            .discovery_stop
            .fetch_max(now_ms(), Ordering::Release);
    }

    // Bulk stop already owns every retirement. Publish policy without also
    // running the single-toggle projection over the same listeners.
    fn publish_auto_listen_locked(
        &mut self,
        hub: &str,
        enabled: bool,
        expected: &Value,
    ) -> Result<(), String> {
        // Compare before changing the shape of the implicit local profile.
        self.mutate_config(|v| {
            if self.normalized_hub_profile(v, hub)?.as_ref() != Some(expected) {
                return Err("STALE_GENERATION: Hub configuration changed; retry".into());
            }
            if v["hubs"][hub].is_null() && hub == "local" {
                v["hubs"][hub] = json!({"url":"local://"});
            }
            v["hubs"][hub]["autoListen"] = json!(enabled);
            Ok(())
        })?;
        if let Some(slot) = self.slots.get_mut(hub) {
            slot.config["autoListen"] = json!(enabled);
        }
        if !enabled {
            self.stop_discovery(hub);
        }
        Ok(())
    }

    // The outer result owns the config commit; the inner result owns only its
    // secondary local projection, which cannot turn a confirmed save into failure.
    fn set_auto_listen_locked(
        &mut self,
        hub: &str,
        enabled: bool,
        expected: &Value,
        detaches: &mut mcp::Detaches,
    ) -> Result<Result<(), String>, String> {
        self.publish_auto_listen_locked(hub, enabled, expected)?;
        let projection = (|| {
            if !enabled {
                let mut errors = Vec::new();
                for row in self.state.active()?.into_iter().filter(|r| {
                    r["hub"] == hub && r["harness"] != "human" && r["listen_mode"] == "auto"
                }) {
                    if let Err(error) =
                        detaches.retire(self, hub, string(&row, "listener_id"), "auto_disabled")
                    {
                        errors.push(error);
                    }
                }
                if !errors.is_empty() {
                    return Err(format!("DETACH_PENDING: {}", errors.join("; ")));
                }
            }
            if enabled {
                if let Some(activity) = self.session_activity.as_mut() {
                    for plugin in self.access.plugins.agent_plugins() {
                        activity.mark_stale(&plugin.id);
                    }
                    activity.refresh_discovery();
                }
            }
            Ok(())
        })();
        Ok(projection)
    }

    /// Reconcile source activity independently of discovery scans and Hub heartbeats.
    fn auto_listen(&mut self) -> Result<(), String> {
        use super::state::{activity_revision, qualifying_activity};
        use crate::plugins::AutoListenMode;
        let candidates: Vec<Value> = self
            .session_activity
            .as_ref()
            .map(|a| a.candidates().collect())
            .unwrap_or_default();
        for row in self
            .state
            .active()?
            .into_iter()
            .filter(|r| r["harness"] != "human")
        {
            if let Some((revision, at)) = candidates
                .iter()
                .find(|c| c["harness"] == row["harness"] && c["session_id"] == row["session_id"])
                .and_then(qualifying_activity)
                .filter(|(revision, _)| {
                    activity_revision(&row, "last_activity_revision")
                        .is_none_or(|old| *revision > old)
                })
            {
                self.state.db.execute("UPDATE local_listeners SET last_activity_revision=?,last_activity_at_ms=MAX(COALESCE(last_activity_at_ms,0),?) WHERE hub=? AND listener_id=? AND status='ACTIVE'", &[json!(revision.to_string()),json!(at.min(now_ms())),row["hub"].clone(),row["listener_id"].clone()])?;
            }
        }
        // Retirement and dispatch claims share the registration and SQLite locks.
        for row in self
            .state
            .active()?
            .into_iter()
            .filter(|r| r["harness"] != "human" && r["listen_mode"] == "auto")
        {
            let Some(timeout) = self
                .plugins
                .find_by_id(string(&row, "harness"))
                .and_then(|p| p.auto_listen.idle_timeout_ms)
            else {
                continue;
            };
            let hub = string(&row, "hub");
            let lock = self.state.registration_lock(hub)?;
            let Some(_guard) = try_registration(&lock)? else {
                continue;
            };
            let retired = self.state.db.transaction(|c| {
                let now = now_ms();
                let changed = c.execute("UPDATE local_listeners SET status='UNLISTENED',retirement_reason='idle',retired_activity_revision=last_activity_revision,updated_at=?1 WHERE hub=?2 AND listener_id=?3 AND status='ACTIVE' AND listen_mode='auto' AND ?1-COALESCE(last_activity_at_ms,?1)>?4 AND lease_until_ms<=?1 AND NOT EXISTS(SELECT 1 FROM local_signals s WHERE s.hub=?2 AND s.listener_id=?3 AND (((s.state IN ('RECEIVED','DISPATCHING') AND s.held_reason IS NULL OR s.state='STORED_PASSIVE' AND COALESCE(s.held_reason,'') IN ('','driver_unavailable') AND s.binding_generation=local_listeners.binding_generation AND s.hub_url=local_listeners.hub_url AND COALESCE(s.batch_expires_at_ms,s.expires_at_ms)>?1) AND s.acknowledged_at_ms IS NULL AND s.expires_at_ms>?1) OR s.delivered_at_ms+300000>?1))", &[json!(now),json!(hub),row["listener_id"].clone(),json!(timeout)])?;
                if changed > 0 {
                    c.execute("INSERT INTO pending_hub_detaches(hub,listener_id,hub_url) VALUES(?,?,?) ON CONFLICT(hub,listener_id) DO UPDATE SET hub_url=excluded.hub_url", &[json!(hub),row["listener_id"].clone(),row["hub_url"].clone()])?;
                    super::state::reconcile_wake_retry(c, hub, string(&row, "listener_id"))?;
                }
                Ok(changed > 0)
            })?;
            if retired {
                self.state.invalidate_discovery(string(&row, "harness"))?;
                if let Ok(slot) = self.slot(hub) {
                    if slot.local.is_some() {
                        Self::reconcile_unlistened_locked(&self.state, slot, &self.host_id)?;
                    } else {
                        // The directory worker drains remote detaches outside the service mutex.
                        if let Some(runtime) = self.hubs.get_mut(hub) {
                            runtime.observations.remove(&HubWorker::Directory);
                        }
                    }
                }
            }
        }
        let mut stale = HashSet::new();
        let mut remote = HashMap::<String, Vec<(Value, Value)>>::new();
        for candidate in candidates {
            let harness = string(&candidate, "harness");
            let Some(plugin) = self.plugins.find_by_id(harness) else {
                continue;
            };
            if self
                .setup_inspections
                .get(harness)
                .is_none_or(|e| e.worker.is_some())
                || !matches!(self.inspect_setup(plugin), Some(Ok((_, true, _))))
                || candidate["needs_reload"] == true
            {
                continue;
            }
            let endpoint_alive = candidate["endpoint_pid"]
                .as_u64()
                .and_then(|p| u32::try_from(p).ok())
                .is_some_and(crate::support::alive);
            if (plugin.auto_listen.mode == AutoListenMode::Endpoint
                || candidate["endpoint_pid"].is_number())
                && !endpoint_alive
            {
                continue;
            }
            for (hub, slot) in &self.slots {
                if slot.connection_status() != "connected"
                    || self.hub_control(hub).is_some_and(|control| {
                        !discovered_after_stop(&candidate, &control.discovery_stop)
                    })
                {
                    continue;
                }
                let prior = super::registration::local_node(
                    &self.state,
                    slot,
                    harness,
                    string(&candidate, "session_id"),
                )?;
                if prior
                    .as_ref()
                    .is_some_and(|r| r["status"] == "ACTIVE" || r["user_stopped"] == 1)
                {
                    continue;
                }
                if prior.as_ref().is_some_and(|r| {
                    r["retirement_reason"] == "idle"
                        && !qualifying_activity(&candidate).is_some_and(|(revision, _)| {
                            activity_revision(r, "retired_activity_revision")
                                .is_none_or(|old| revision > old)
                        })
                }) {
                    continue;
                }
                let restoring = prior.as_ref().is_some_and(|r| {
                    matches!(
                        r["retirement_reason"].as_str(),
                        Some("hard_exit" | "disconnected")
                    )
                });
                let manual =
                    restoring && prior.as_ref().is_some_and(|r| r["listen_mode"] == "manual");
                if !manual && slot.config["autoListen"] != true {
                    continue;
                }
                if restoring
                    && !manual
                    && plugin.auto_listen.idle_timeout_ms.is_some_and(|ttl| {
                        prior
                            .as_ref()
                            .and_then(|r| r["last_activity_at_ms"].as_u64())
                            .is_some_and(|at| now_ms().saturating_sub(at) > ttl)
                    })
                {
                    let advanced = qualifying_activity(&candidate).is_some_and(|(revision, at)| {
                        now_ms().saturating_sub(at)
                            <= plugin.auto_listen.recent_window_ms.unwrap_or(900_000)
                            && prior
                                .as_ref()
                                .and_then(|r| activity_revision(r, "last_activity_revision"))
                                .is_none_or(|old| revision > old)
                    });
                    if !advanced {
                        continue;
                    }
                }
                if plugin.auto_listen.mode == AutoListenMode::Activity && !manual {
                    let fresh = qualifying_activity(&candidate).is_some_and(|(revision, at)| {
                        now_ms().saturating_sub(at)
                            <= plugin.auto_listen.recent_window_ms.unwrap_or(900_000)
                            && prior
                                .as_ref()
                                .and_then(|r| activity_revision(r, "retired_activity_revision"))
                                .is_none_or(|old| revision > old)
                    });
                    let unexpired = restoring
                        && prior
                            .as_ref()
                            .and_then(|r| r["last_activity_at_ms"].as_u64())
                            .is_some_and(|at| {
                                plugin
                                    .auto_listen
                                    .idle_timeout_ms
                                    .is_none_or(|ttl| now_ms().saturating_sub(at) <= ttl)
                            });
                    if !fresh && !unexpired {
                        continue;
                    }
                }
                let title = string(&candidate, "title");
                let about = prior
                    .as_ref()
                    .filter(|row| restoring && (manual || row["about"] != row["title"]))
                    .map(|row| string(row, "about"))
                    .filter(|about| !about.trim().is_empty())
                    .or_else(|| {
                        candidate["about"].as_str().filter(|s| {
                            !s.trim().is_empty()
                                && s.trim() != title.trim()
                                && s.chars().count() <= 500
                        })
                    })
                    .unwrap_or(title);
                let args = json!({"about":about,"discovered_at":candidate["discovered_at"],"_auto":true,"_restore":restoring});
                {
                    let mut args = args;
                    let mut caller = candidate.clone();
                    caller["title"] = json!(mcp::default_session_title(
                        &candidate,
                        &self.config.home_dir,
                        &plugin.display_name,
                        string(&slot.identity, "owner_user"),
                        title
                    ));
                    if slot.local.is_none() {
                        args["_expected_revision"] = candidate["discovery_revision"].clone();
                        remote.entry(hub.clone()).or_default().push((args, caller));
                    } else {
                        let lock = self.state.registration_lock(hub)?;
                        let Some(_guard) = try_registration(&lock)? else {
                            continue;
                        };
                        match super::registration::register_endpoint_locked(
                            &self.state,
                            slot,
                            &self.host_id,
                            &self.host_name,
                            &args,
                            &caller,
                        ) {
                            Ok(_) => {
                                Self::reconcile_unlistened_locked(
                                    &self.state,
                                    slot,
                                    &self.host_id,
                                )?;
                                let _ = slot.directory();
                            }
                            Err(error) if error.starts_with("STALE_DISCOVERY") => {
                                stale.insert(harness.to_owned());
                            }
                            Err(error) => eprintln!("cito auto-listen {hub}: {error}"),
                        }
                    }
                }
            }
        }
        for (hub, jobs) in remote {
            let key = (hub.clone(), HubWorker::AutoAgent);
            if self.workers.get(&key).is_some_and(|w| !w.is_finished()) {
                continue;
            }
            let slot = self.slot(&hub)?.clone();
            let state = self.state.clone();
            let host = self.host_id.clone();
            let host_name = self.host_name.clone();
            let stop = self.hub_control_mut(&hub).discovery_stop.clone();
            let lock = state.registration_lock(&hub)?;
            self.workers.insert(
                key,
                thread::spawn(move || {
                    for (args, caller) in jobs {
                        let Ok(_guard) = lock.lock() else { break };
                        if slot.closed.load(Ordering::SeqCst) {
                            break;
                        }
                        if !discovered_after_stop(&args, &stop) {
                            continue;
                        }
                        if let Err(error) = super::registration::register_endpoint_locked(
                            &state, &slot, &host, &host_name, &args, &caller,
                        )
                        .map(|result| {
                            if let Some(warning) = result["warning"].as_str() {
                                eprintln!("cito auto-listen {hub}: {warning}");
                            }
                        }) {
                            if error.starts_with("STALE_DISCOVERY") {
                                let _ = state.invalidate_discovery(string(&caller, "harness"));
                            } else {
                                eprintln!("cito auto-listen {hub}: {error}");
                            }
                        }
                    }
                }),
            );
        }
        if let Some(activity) = self.session_activity.as_mut() {
            for harness in stale {
                activity.mark_stale(&harness);
            }
        }
        Ok(())
    }

    /// Give fast providers a bounded first-render opportunity. Workers retain
    /// ownership after the deadline and are reaped by the regular poll path.
    fn update_discovery_demand(&mut self) {
        let configured: HashSet<String> = self
            .plugins
            .agent_plugins()
            .into_iter()
            .filter(|plugin| {
                self.setup_inspections
                    .get(&plugin.id)
                    .is_some_and(|e| e.worker.is_none())
                    && matches!(self.inspect_setup(plugin), Some(Ok((_, true, _))))
            })
            .map(|plugin| plugin.id.clone())
            .collect();
        let background = self.menu_open
            || self.directory_open
            || self.active_settings_hub.is_some()
            || self
                .slots
                .iter()
                .any(|(hub, slot)| slot.config["autoListen"] == true || self.state.db.query(
                    "SELECT harness FROM local_listeners WHERE hub=? AND status='UNLISTENED' AND user_stopped=0 AND listen_mode='manual' AND retirement_reason='hard_exit'",
                    &[json!(hub)],
                ).is_ok_and(|rows| rows.iter().any(|row| configured.contains(string(row, "harness")))));
        if let Some(activity) = self.session_activity.as_mut() {
            activity.discovery_demand(background, configured);
        }
    }

    fn set_ui(&mut self, mailbox: Arc<UiMailbox>) {
        if self.closing || shutdown_requested() {
            mailbox.close();
            return;
        }
        self.disconnect_ui();
        self.ui_generation += 1;
        self.ui = Some(mailbox);
        self.ui_launch.attached.notify_all();
        if let Ok(mut previous) = self.last_ui_revision.lock() {
            *previous = None;
        }
        if let Ok(mut previous) = self.last_ui_frame.lock() {
            *previous = None;
        }
        self.push_ui();
    }

    fn validate_ui_generation(&self, generation: Option<u64>) -> Result<(), String> {
        if generation.is_some_and(|generation| generation != self.ui_generation) {
            return Err("UI connection replaced".into());
        }
        Ok(())
    }

    fn disconnect_ui(&mut self) {
        if let UpdatePhase::Staged(_, pending) = &mut self.updates.phase {
            pending.take();
        }
        self.ui_generation += 1;
        if let Some(mailbox) = self.ui.take() {
            mailbox.close();
        }
        self.menu_open = false;
        self.directory_open = false;
        self.directory_pending = None;
        self.active_settings_hub = None;
        self.update_discovery_demand();
    }

    fn refresh_available(&mut self) -> Result<(), String> {
        self.refresh_available_until(Instant::now() + Duration::from_millis(1500))
    }

    fn refresh_initial_setup_until(&mut self, deadline: Instant) {
        // A first snapshot shares its discovery deadline with the initial inspection.
        let completion = self.setup_completion.clone();
        loop {
            let before = *completion.0.lock().unwrap_or_else(|e| e.into_inner());
            self.refresh_setup_inspections();
            if !self
                .setup_inspections
                .values()
                .any(|e| e.generation == 0 && e.worker.is_some())
                || Instant::now() >= deadline
                || shutdown_requested()
            {
                return;
            }
            let revision = completion.0.lock().unwrap_or_else(|e| e.into_inner());
            let _ = completion
                .1
                .wait_timeout_while(
                    revision,
                    deadline.saturating_duration_since(Instant::now()),
                    |v| *v == before,
                )
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    fn refresh_available_until(&mut self, deadline: Instant) -> Result<(), String> {
        self.refresh_initial_setup_until(deadline);
        self.update_discovery_demand();
        let live = self.live_receivers()?;
        if let Some(activity) = self.session_activity.as_mut() {
            activity.refresh_discovery();
            loop {
                let observed = activity.completion_revision();
                if activity.tick(&self.access.state, &live)? {
                    self.discovery_revision = self.discovery_revision.wrapping_add(1);
                }
                if !activity.discovery_pending()
                    || Instant::now() >= deadline
                    || shutdown_requested()
                {
                    break;
                }
                activity.wait_for_completion(observed, deadline);
            }
        }
        self.auto_listen()
    }
    fn mutate_config(
        &self,
        action: impl FnOnce(&mut Value) -> Result<(), String>,
    ) -> Result<(), String> {
        if let Some(parent) = self.config.config_path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let target = crate::support::publication_target(&self.config.config_path)?;
        crate::plugins::with_config_lock(&target, || {
            let mut raw = match fs::read_to_string(&target) {
                Ok(text) => serde_json::from_str(&text)
                    .map_err(|e| format!("INVALID_INPUT: Invalid config: {e}"))?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => json!({}),
                Err(error) => return Err(error.to_string()),
            };
            let validate = |config: &Value| -> Result<(), String> {
                let map = config
                    .as_object()
                    .ok_or("INVALID_INPUT: Config must be an object")?;
                crate::plugins::try_normalize_existing_config(Some(&config.to_string()))
                    .and_then(|(_, hubs, _)| crate::plugins::validate_saved_profile(&hubs, map))
                    .map_err(|error| format!("INVALID_INPUT: {error}"))?;
                if let Some(user) = map.get("user").filter(|user| !user.is_null()) {
                    if !user.as_str().is_some_and(crate::plugins::validate_user) {
                        return Err("INVALID_INPUT: User must contain 1-64 ASCII letters, numbers, dots, underscores or hyphens".into());
                    }
                }
                Ok(())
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
                        hub.get("natsUrl").is_some() || hub.get("defaultScope").is_some()
                    })
                });
            if has_retired_keys {
                repair_default_hub(&mut raw);
            }
            let rendered = serde_json::to_string_pretty(&raw).map_err(|e| e.to_string())?;
            crate::support::atomic_write_with_mode(&target, rendered.as_bytes(), Some(0o600))?;
            Ok(())
        })
    }
    fn cancel_logins(&self) {
        // Wake callback and lock waits before joining workers. Do not acquire
        // publication locks here: login workers release them before re-entering service.
        for attempt in self
            .hubs
            .values()
            .filter_map(|hub| hub.control.as_ref()?.login.as_ref())
        {
            attempt.cancelled.store(true, Ordering::SeqCst);
        }
        for pending in self
            .hubs
            .values()
            .filter_map(|hub| hub.control.as_ref()?.recovery.as_ref())
            .chain(self.retired_auth.iter())
        {
            pending.cancelled.store(true, Ordering::SeqCst);
        }
    }

    fn join_recoveries(&mut self) {
        for pending in self
            .hubs
            .values_mut()
            .filter_map(|hub| hub.control.as_mut()?.recovery.take())
            .chain(self.retired_auth.drain(..))
        {
            let _ = pending.worker.join();
        }
    }

    fn shutdown(&mut self) {
        self.closing = true;
        if matches!(self.updates.phase, UpdatePhase::Running { .. }) {
            self.finish_update();
        }
        self.cancel_logins();
        for entry in self.setup_inspections.values_mut() {
            if let Some((_, worker)) = entry.worker.take() {
                let _ = worker.join();
            }
        }
        self.join_recoveries();
        for slot in self.slots.values() {
            let _ = slot.close_and_drain();
        }
        for (_, receiver) in self.workers.drain() {
            let _ = receiver.join();
        }
        for (_, probe) in self.probes.drain() {
            if let Some(probe) = probe.worker {
                let _ = probe.join();
            }
        }
        self.local.shutdown_before(|| drop(self.host_server.take()));
        if let Some(ui) = self.ui.take() {
            ui.close();
        }
        for event in self.events.drain(..) {
            let _ = event.join();
        }
        let _ = self.state.db.execute(
            "DELETE FROM daemon_owner WHERE pid=?",
            &[json!(std::process::id())],
        );
    }
}
