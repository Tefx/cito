//! Daemon admission, listener loop, UI supervision and shutdown ordering.
use super::*;

const ACCEPT_BATCH: usize = 16;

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

pub(super) fn poll_deadline(last_poll: Instant) -> Instant {
    let due = last_poll + Duration::from_secs(1);
    let now = Instant::now();
    if due <= now {
        now + Duration::from_millis(50)
    } else {
        due
    }
}

pub(super) fn run_daemon_inner(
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
    // Ordinary starts participate in bundle-wide admission. Only a launcher
    // admitted by the updating profile's version permit bypasses this fence.
    #[cfg(target_os = "macos")]
    let bundle_gate = if gate.is_some() {
        crate::setup::bundle_install::admit_bundle_daemon()?
    } else {
        None
    };
    let _lock = crate::setup::acquire_daemon_owner(&config.state_dir)?;
    fs::set_permissions(&config.state_dir, fs::Permissions::from_mode(0o700))
        .map_err(|e| e.to_string())?;
    let listener =
        TcpListener::bind(("127.0.0.1", config.daemon_port)).map_err(|e| e.to_string())?;
    crate::core::login::migrate_legacy_cache_names(&config.state_dir)?;
    let endpoint = Arc::new(http_actions::HttpEndpoint::publish(config)?);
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
    service.record_owner()?;
    // Do not consume an interruption receipt on a startup that fails to open.
    // A permitted replacement observes the helper without blocking startup.
    let handover = if gate.is_none() {
        updater::observe_handover(&config.state_dir).map(Some)
    } else {
        match updater::take_handover_error(&config.state_dir) {
            Ok(None) => Ok(None),
            Ok(Some(error)) | Err(error) => Err(error),
        }
    };
    drop(gate);
    #[cfg(target_os = "macos")]
    drop(bundle_gate);
    match handover {
        Ok(Some(receipt)) => service.updates.observe_restart_recovery(receipt),
        Ok(None) => (),
        Err(error) => service.updates.fail_restart_recovery(error),
    }
    let ui_demand = service.companion.launch.clone();
    let service = Arc::new(Mutex::new(service));
    crate::core::signals::start(write_pipe.as_raw_fd());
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
    let mut calls: Vec<thread::JoinHandle<()>> = Vec::new();
    let mut last_poll = Instant::now();
    let mut poll_requested = true;
    let mut poll_worker: Option<thread::JoinHandle<()>> = None;
    let mut host_worker: Option<thread::JoinHandle<Option<Instant>>> = None;
    let mut next_advertisement = None;
    let mut ui_backoff = crate::support::RetryBackoff::default();
    let mut ui_retry = ui_launch_enabled().then(Instant::now);
    let mut ui_started = Instant::now();
    #[cfg(debug_assertions)]
    let test_owner = std::env::var("CITO_TEST_OWNER_PID")
        .ok()
        .and_then(|pid| pid.parse::<u32>().ok())
        .and_then(|pid| libc::pid_t::try_from(pid).ok())
        .filter(|&pid| pid > 0);
    let serving = 'running: loop {
        #[cfg(debug_assertions)]
        if test_owner.is_some_and(|pid| {
            // SAFETY: a positive PID and signal zero only query process existence.
            (unsafe { libc::kill(pid, 0) } != 0
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH))
                || !config.state_dir.exists()
        }) {
            break Ok(());
        }
        if shutdown_requested() {
            break Ok(());
        }
        for _ in 0..ACCEPT_BATCH {
            if shutdown_requested() {
                break 'running Ok(());
            }
            match accept(&listener) {
                Ok((stream, _)) => {
                    let s = service.clone();
                    // Reserve framing capacity for health when all 64 work slots
                    // are occupied. Every connection still has a hard outer bound.
                    if calls.iter().filter(|call| !call.is_finished()).count() >= 80 {
                        let mut stream = stream;
                        let _ = stream.set_nonblocking(true);
                        respond(
                            &mut stream,
                            503,
                            &json!({"error":"Too many daemon connections"}),
                        );
                    } else {
                        let endpoint = endpoint.clone();
                        match spawn_worker(move || handle_http(stream, s, &endpoint)) {
                            Ok(call) => calls.push(call),
                            Err(error) => {
                                eprintln!("cito HTTP: {error}");
                                break;
                            }
                        }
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
        if host_worker
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            if let Some(worker) = host_worker.take() {
                next_advertisement = worker.join().ok().flatten();
            }
        }
        if (poll_requested || last_poll.elapsed() >= Duration::from_secs(1))
            && poll_worker.is_none()
        {
            if host_worker.is_none() {
                let service = Arc::clone(&service);
                host_worker = spawn_worker(move || {
                    if let Err(error) = host_server::refresh_host(&service) {
                        eprintln!("cito host refresh: {error}");
                    }
                    http_actions::reconcile_hub_removals(&service);
                    if next_advertisement.is_some_and(|at| at > Instant::now()) {
                        return next_advertisement;
                    }
                    host_hub::refresh_tailscale_advertisement(|| {
                        let Ok(s) = service.lock() else {
                            return false;
                        };
                        if s.lifecycle.is_closing() {
                            return false;
                        }
                        if let Some(server) = s.host.server.as_ref().filter(|s| s.is_running()) {
                            return server.address.ip().is_unspecified();
                        }
                        let (_, _, saved) = s.hub_projection_config();
                        host_hub::unspecified_bind(string(&saved, "bind"))
                    })
                })
                .inspect_err(|error| eprintln!("cito host refresh: {error}"))
                .ok();
            }
            let service = Arc::clone(&service);
            poll_worker = spawn_worker(move || {
                if let Ok(mut s) = service.lock() {
                    s.poll_updates();
                    if let Err(e) = s.poll() {
                        eprintln!("cito poll: {e}");
                    }
                }
            })
            .inspect_err(|error| eprintln!("cito poll: {error}"))
            .ok();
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
                !s.lifecycle.is_closing() && !shutdown_requested()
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
            match spawn_worker(move || {
                let _ = ready.send(spawn_ui(service));
                wake_daemon();
            }) {
                Ok(worker) => ui_launch = Some(worker),
                Err(error) => {
                    eprintln!("cito UI: {error}");
                    ui_retry = Some(Instant::now() + ui_backoff.failed());
                }
            }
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
            // SAFETY: the read end is live and nonblocking. Bound wake work
            // too: further bytes keep the pipe readable on the next tick.
            unsafe {
                libc::read(
                    read_pipe.as_raw_fd(),
                    bytes.as_mut_ptr().cast(),
                    bytes.len(),
                );
            }
            poll_requested = true;
        }
    };
    request_shutdown();
    drop(listener);
    if let Some(worker) = poll_worker {
        let _ = worker.join();
    }
    if let Some(worker) = host_worker {
        // This worker also owns advertisement probing. The shutdown fence
        // cancels the probe; join outside the service and advertisement locks.
        let _ = worker.join();
    }
    // Set closing before draining calls, then close the final host server after drain.
    let directory_worker = service.lock().ok().and_then(|mut s| {
        s.lifecycle.begin_shutdown();
        // Never join an approved helper here: it waits for daemon exit.
        s.updates.cancel_staged_restart();
        s.companion.launch.attached.notify_all();
        s.companion.close_directory();
        s.cancel_logins();
        s.companion.directory_worker.take()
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
    // Closing is already fenced. Cancel the shared engine and drain its server
    // and plugin processes without holding the action mutex.
    let (engine, listener) = {
        let mut s = service.lock().unwrap_or_else(|e| e.into_inner());
        (s.local.clone(), s.host.server.take())
    };
    engine.shutdown_before(|| drop(listener));
    let mut session_activity = service.lock().ok().and_then(|mut s| {
        s.shutdown();
        s.discovery.session_activity.take()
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
