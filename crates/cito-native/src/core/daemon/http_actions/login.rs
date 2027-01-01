//! Interactive sign-in, profile capture, cancellation and credential publication.
use super::*;
use crate::core::config::with_config_lock_cancellable;
use crate::core::login::{self, HeadlessCallback, LoginMode, LOGIN_TIMEOUT, MAX_CALLBACK_URL};
use std::sync::{MutexGuard, TryLockError};

pub(super) const BROWSER_HANDOFF_UNAVAILABLE: &str =
    "AUTH_UNAVAILABLE: Cannot hand off sign-in to the companion";
const LOGIN_CANCELLED: &str = "OIDC_LOGIN_TIMEOUT: OIDC login cancelled";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LoginIntent {
    Login,
    SelectAccount,
}

#[cfg_attr(test, derive(Default))]
pub(in crate::core::daemon) struct InteractiveLogin {
    pub(in crate::core::daemon) cancelled: crate::core::login::Cancellation,
    profile: Value,
    headless: Option<(String, HeadlessCallback)>,
    pub(super) published: Mutex<Option<LoginIntent>>,
}

enum RequestedLoginMode {
    Companion,
    LegacyDesktop,
    Session(String),
}

pub(in crate::core::daemon) struct LoginRequest {
    received_at: Instant,
    pub(super) profile: Value,
    mode: RequestedLoginMode,
    expected_profile_generation: Option<Value>,
    intent: Mutex<Option<LoginIntent>>,
}

impl LoginRequest {
    pub(in crate::core::daemon) fn capture(
        path: &Path,
        hub: &str,
        action: &Value,
    ) -> Result<Arc<Self>, String> {
        let received_at = Instant::now();
        validate_action_flags(action)?;
        let mode = match action.get("login_mode") {
            None => RequestedLoginMode::Companion,
            Some(mode) if mode == "desktop" => RequestedLoginMode::LegacyDesktop,
            Some(mode) if mode == "headless" => {
                RequestedLoginMode::Session(session_id(action)?.to_owned())
            }
            Some(_) => return Err("INVALID_INPUT: Unknown login mode".into()),
        };
        let profile = match login_profile(path, hub) {
            Err(error)
                if action.get("expected_profile_generation").is_some()
                    && action_error_code(&error) == Some(ErrorCode::NotFound) =>
            {
                return Err(STALE_HUB.into())
            }
            other => other?,
        };
        if profile["authMode"] != "oidc" && action.get("expected_profile_generation").is_some() {
            return Err(STALE_HUB.into());
        }
        if profile["authMode"] != "oidc" {
            return Err("INVALID_INPUT: Hub does not use OIDC sign-in".into());
        }
        Ok(Arc::new(Self {
            received_at,
            profile,
            mode,
            expected_profile_generation: action.get("expected_profile_generation").cloned(),
            intent: Mutex::new(Some(if action["action"] == "switch_account" {
                LoginIntent::SelectAccount
            } else {
                LoginIntent::Login
            })),
        }))
    }

    // Upgrade the pending request in place. Once the worker has sealed its
    // outcome a new switch needs its own request, not a coalesced receipt.
    pub(in crate::core::daemon) fn coalesce(&self, action: &Value) -> bool {
        if validate_action_flags(action).is_err()
            || self.expected_profile_generation.as_ref()
                != action.get("expected_profile_generation")
        {
            return false;
        }
        let mut intent = self.intent.lock().unwrap();
        let Some(current) = intent.as_mut() else {
            return false;
        };
        if action["action"] == "switch_account" {
            *current = LoginIntent::SelectAccount;
        }
        true
    }

    fn is_headless(&self) -> bool {
        matches!(self.mode, RequestedLoginMode::Session(_))
    }

    pub(super) fn cancellation_error(
        &self,
        control: &super::super::HubControl,
    ) -> Option<&'static str> {
        let supersedes = |at: Instant| self.received_at <= at;
        if control.login_authority_changed_at.is_some_and(supersedes) {
            return Some("STALE_GENERATION: Hub changed during login");
        }
        (!self.is_headless() && control.login_cancelled_at.is_some_and(supersedes))
            .then_some(LOGIN_CANCELLED)
    }

    pub(in crate::core::daemon) fn cancel(&self) -> bool {
        !self.is_headless() && self.intent.lock().unwrap().take().is_some()
    }
}

pub(in crate::core::daemon) fn cancel_companion_login(
    service: &Mutex<DaemonService>,
    generation: u64,
    action: &Value,
    seal_pending: impl FnOnce(&str) -> bool,
) -> Result<(), String> {
    let mut s = service.lock().map_err(|_| "Daemon lock poisoned")?;
    s.check_action(Some(generation))?;
    let hub = action_hub(action)?;
    let pending = seal_pending(hub);
    let active = s
        .hub_control(hub)
        .and_then(|control| control.login.as_ref())
        .filter(|attempt| attempt.headless.is_none());
    if let Some(attempt) = active {
        attempt.cancelled.store(true, Ordering::SeqCst);
    }
    if pending || active.is_some() {
        s.hub_control_mut(hub).login_cancelled_at = Some(Instant::now());
    }
    Ok(())
}

pub(super) fn login_profile(path: &Path, hub: &str) -> Result<Value, String> {
    let (default, mut hubs, _) = ConfigSnapshot::read(path)?.normalized()?;
    let default = std::env::var("CITO_HUB")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .unwrap_or(default);
    let mut profile = hubs.remove(hub).ok_or("NOT_FOUND: Unknown hub")?;
    apply_hub_url_override(hub, &default, &mut profile)?;
    Ok(profile)
}

pub(super) fn whoami(
    hub: &str,
    profile: &Value,
    slot: Option<&crate::core::transport::HubClient>,
) -> Result<Value, String> {
    use crate::core::{config::default_session_scope, hub::configured_auth_mode};
    let auth_mode = configured_auth_mode(profile);
    let slot = slot.filter(|_| hub_enabled(profile));
    let account = slot.and_then(|slot| slot.rpc("account_info", &json!({})).ok());
    let status = if !hub_enabled(profile) {
        "disabled"
    } else {
        slot.map_or("disconnected", |slot| slot.capability_state().status())
    };
    let human_scope = slot.filter(|_| account.is_some()).and_then(|slot| {
        slot.directory()
            .ok()?
            .into_iter()
            .find(|row| super::super::projection::own_inbox(slot, row))?["scope"]
            .as_str()
            .filter(|scope| matches!(*scope, "self" | "workspace"))
            .map(str::to_owned)
    });
    Ok(json!({
        "hub": hub,
        "endpoint": canonical_hub_endpoint(configured_hub_url(profile))?,
        "auth_mode": auth_mode,
        "status": status,
        "user": slot.and_then(|slot| slot.identity["owner_user"].as_str()).or_else(|| profile["user"].as_str()),
        "subject": account.as_ref().filter(|_| auth_mode == Some("oidc")).and_then(|row| row["sub"].as_str()),
        "principal_id": account.as_ref().and_then(|row| row["principal_id"].as_str())
            .or_else(|| slot.and_then(|slot| slot.identity["principal_id"].as_str())),
        "is_admin": account.as_ref().and_then(|row| row["can_configure_hub"].as_bool()),
        "human_scope": human_scope,
        "default_session_scope": default_session_scope(profile),
    }))
}

pub(in crate::core::daemon) fn login_authority_current(
    path: &Path,
    hub: &str,
    profile: &Value,
) -> bool {
    login_profile(path, hub)
        .is_ok_and(|current| hub_enabled(&current) && same_profile_authority(profile, &current))
}

fn session_id(action: &Value) -> Result<&str, String> {
    action["session"]
        .as_str()
        .filter(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| "INVALID_INPUT: Invalid login session".into())
}

pub(super) fn login_session(
    service: &Arc<Mutex<DaemonService>>,
    action: &Value,
    ui_generation: Option<u64>,
) -> Result<Value, String> {
    let id = session_id(action)?;
    let attempt = {
        let s = service.lock().map_err(|_| "Daemon lock poisoned")?;
        s.check_action(ui_generation)?;
        s.hub_control(action_hub(action)?)
            .and_then(|c| c.login.as_ref())
            .filter(|attempt| !attempt.cancelled.load(Ordering::Acquire))
            .cloned()
    };
    let session = attempt
        .as_ref()
        .and_then(|a| a.headless.as_ref())
        .filter(|(current, _)| current == id)
        .map(|(_, session)| session);
    match action["action"].as_str() {
        Some("status") => session.map_or_else(
            || Ok(json!({"ok":true,"active":false})),
            HeadlessCallback::status,
        ),
        Some("paste") => {
            let raw = action["redirect_url"]
                .as_str()
                .filter(|url| url.len() <= MAX_CALLBACK_URL)
                .ok_or("INVALID_INPUT: Invalid callback URL")?;
            let accepted = session
                .map(|session| session.paste(raw))
                .transpose()?
                .unwrap_or(false);
            Ok(json!({"ok":true,"active":session.is_some(),"accepted":accepted}))
        }
        Some("cancel") => {
            if let Some(attempt) = attempt.as_ref().filter(|_| session.is_some()) {
                attempt.cancelled.store(true, Ordering::SeqCst);
            }
            Ok(json!({"ok":true,"active":session.is_some()}))
        }
        _ => Err("INVALID_INPUT: Unknown login session action".into()),
    }
}

fn login_preflight<'a>(
    service: &'a Mutex<DaemonService>,
    action: &Value,
    (ui_generation, handoff): (Option<u64>, bool),
    request: &LoginRequest,
    hub: &str,
) -> Result<
    (
        MutexGuard<'a, DaemonService>,
        Result<(), crate::support::AtomicWriteError>,
    ),
    String,
> {
    let check_action = |s: &DaemonService| {
        if handoff {
            s.validate_ui_generation(ui_generation)
                .map_err(|_| BROWSER_HANDOFF_UNAVAILABLE)?;
        }
        s.check_action(ui_generation)?;
        // A committed cancellation supersedes requests queued at ingress, even
        // if the profile has since been restored to the same configuration.
        if let Some(error) = s
            .hub_control(hub)
            .and_then(|control| request.cancellation_error(control))
        {
            return Err(error.into());
        }
        Ok(())
    };
    let access = {
        let s = service.lock().map_err(|_| "Daemon lock poisoned")?;
        check_action(&s)?;
        s.access.clone()
    };
    let enabled = hub_enabled(&request.profile);
    if !enabled && !matches!(request.mode, RequestedLoginMode::Companion) {
        return Err(
            "HUB_DISABLED: Hub is disabled. Enable it explicitly before signing in.".into(),
        );
    }
    let until = Instant::now() + LOGIN_TIMEOUT;
    let check_wait = || {
        if Instant::now() >= until {
            return Err("OIDC_LOGIN_TIMEOUT: OIDC login deadline exceeded".into());
        }
        match service.try_lock() {
            Ok(s) => check_action(&s),
            Err(TryLockError::WouldBlock) => Ok(()),
            Err(TryLockError::Poisoned(_)) => Err("Daemon lock poisoned".into()),
        }
    };
    loop {
        check_wait()?;
        let mut guard = None;
        let mut contended = false;
        let check_profile = |raw: &mut Value| {
            // Other actions take service before config. Never wait in the reverse
            // order: let the other action finish before attempting admission again.
            let s = match service.try_lock() {
                Ok(s) => s,
                Err(TryLockError::Poisoned(_)) => return Err("Daemon lock poisoned".into()),
                Err(TryLockError::WouldBlock) => {
                    contended = true;
                    return Err("CONFLICT: Daemon busy during login preflight".into());
                }
            };
            check_action(&s)?;
            s.check_profile_generation(action, raw, hub)?;
            if !same_effective_hub_config_ignoring_trust(
                &request.profile,
                &login_profile(&access.config.config_path, hub)?,
            ) {
                return Err("STALE_GENERATION: Hub changed during login".into());
            }
            if !enabled {
                // The companion's explicit Sign In also enables the Hub.
                set_profile_enabled(&s, raw, hub, true)?;
            }
            guard = Some(s);
            Ok(())
        };
        let publication = if enabled {
            with_config_lock_cancellable(&access.config.config_path, check_wait, || {
                let mut check_profile = check_profile;
                check_profile(&mut access.raw_config()?)
            })
            .map(|()| Ok(()))
        } else {
            let target = crate::support::publication_target(&access.config.config_path)?;
            with_config_lock_cancellable(&target, check_wait, || {
                HubAccess::mutate_config_locked(&target, check_profile, |target, bytes| {
                    HubAccess::publish_config(target, bytes, |_| Ok(()))
                })
            })
        };
        if !contended {
            let publication = publication?;
            return Ok((guard.ok_or("Missing login preflight guard")?, publication));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub(super) fn run_login(
    service: &Arc<Mutex<DaemonService>>,
    action: &Value,
    ui_generation: Option<u64>,
    request: &LoginRequest,
    handoff: bool,
) -> Result<Value, String> {
    let LoginRequest {
        profile: config,
        mode,
        intent,
        ..
    } = request;
    let cli = !matches!(mode, RequestedLoginMode::Companion);
    let headless_id = match mode {
        RequestedLoginMode::Session(id) => Some(id),
        _ => None,
    };
    if !cli && !hub_enabled(config) {
        super::super::host_server::refresh_host(service)?;
    }
    let hub = action_hub(action)?.to_owned();
    let (config_path, state_dir, attempt, force_account_select, recovery, mailbox) = {
        let (mut s, publication) =
            login_preflight(service, action, (ui_generation, handoff), request, &hub)?;
        if publication.is_err() {
            return super::receipts::settle_publication(publication, || s.reload_current());
        }
        let mailbox = if handoff {
            Some(
                s.companion
                    .mailbox
                    .clone()
                    .ok_or(BROWSER_HANDOFF_UNAVAILABLE)?,
            )
        } else {
            None
        };
        let config_path = s.config.config_path.clone();
        // RPC and SSE gate a rejected OIDC bearer through the same state.
        // Do not silently refresh that account on an explicit interactive login.
        let force_account_select = s.slot(&hub).is_ok_and(|slot| {
            same_profile_authority(config, &slot.config) && slot.rejection().is_some()
        });
        s.reload_current()?;
        if !same_profile_authority(config, &s.slot(&hub)?.config) {
            return Err("STALE_GENERATION: Hub changed during login".into());
        }
        let control = s.hub_control_mut(&hub);
        if let Some(retired) = control.login.as_ref().filter(|attempt| {
            attempt.cancelled.load(Ordering::SeqCst)
                || !same_profile_authority(&attempt.profile, config)
        }) {
            retired.cancelled.store(true, Ordering::SeqCst);
            control.login = None;
        }
        let attempt = if let Some(attempt) = &control.login {
            if headless_id.is_some() || attempt.headless.is_some() {
                return Err("CONFLICT: Sign-in is already running for this Hub".into());
            }
            attempt.clone()
        } else {
            let headless = headless_id
                .map(|id| Ok::<_, String>((id.clone(), HeadlessCallback::new()?)))
                .transpose()?;
            let attempt = Arc::new(InteractiveLogin {
                profile: config.clone(),
                cancelled: Default::default(),
                published: Mutex::new(None),
                headless,
            });
            control.login = Some(attempt.clone());
            attempt
        };
        let recovery = control.recovery.take();
        if let Some(recovery) = &recovery {
            recovery.cancelled.store(true, Ordering::SeqCst);
        }
        (
            config_path,
            s.config.state_dir.clone(),
            attempt,
            force_account_select,
            recovery,
            mailbox,
        )
    };
    let open = |url: &url::Url| {
        // Replacing the UI closes this generation's mailbox under its queue lock.
        // Enqueue there directly: purge and profile changes may hold service
        // while draining the publication lock held by this worker.
        if mailbox.as_ref().is_some_and(|mailbox| {
            mailbox.emit_login_browser(
                json!({
                    "op":"login_browser","hub":hub,"request_id":action["request_id"],
                    "source_op":"hub_action","url":url.as_str()
                }),
                &attempt.cancelled,
            )
        }) {
            Ok(())
        } else {
            Err(BROWSER_HANDOFF_UNAVAILABLE.into())
        }
    };
    let mode = match &attempt.headless {
        Some((_, callback)) => LoginMode::Headless(callback),
        None if mailbox.is_some() => LoginMode::BrowserHandoff(&open),
        None => LoginMode::Browser,
    };
    let config = &attempt.profile;
    let authority_current = || login_authority_current(&config_path, &hub, config);
    // Browser callbacks and cache-lock waits never hold the daemon's global mutex.
    // Only a completed interactive attempt can discharge a queued account
    // switch; unrelated background cache writes cannot satisfy that intent.
    let mut published = attempt
        .published
        .lock()
        .map_err(|_| "Login lock poisoned")?;
    let (result, switch_error) = {
        if let Some(recovery) = recovery {
            let _ = recovery.worker.join();
        }
        let cache = published
            .is_none()
            .then(|| login::configured_cache(&state_dir, &hub, config))
            .flatten();
        let rejected = cache
            .as_ref()
            .and_then(|cache| cache["token_sha256"].as_str());
        let mut select =
            force_account_select || *intent.lock().unwrap() == Some(LoginIntent::SelectAccount);
        let recover = |select| {
            login::recover(
                (&state_dir, &config_path),
                &hub,
                config,
                rejected,
                mode,
                select && *published != Some(LoginIntent::SelectAccount),
                (
                    // Checked again immediately before atomic publication.
                    &|| {
                        shutdown_requested()
                            || attempt.cancelled.load(Ordering::SeqCst)
                            || !authority_current()
                    },
                    Some(attempt.cancelled.fd()?),
                ),
            )
        };
        let mut result = recover(select);
        // A switch can arrive during a normal refresh. Only successful account
        // selection (not an ordinary cache publication) satisfies that request.
        let mut switch_error = None;
        if intent.lock().unwrap().take() == Some(LoginIntent::SelectAccount) && !select {
            match recover(true) {
                Err(error) if result.is_ok() => switch_error = Some(error),
                switched => {
                    result = switched;
                    select = true;
                }
            }
        }
        if result.is_ok() && (select || published.is_none()) {
            *published = Some(if select {
                LoginIntent::SelectAccount
            } else {
                LoginIntent::Login
            });
        }
        (result, switch_error)
    };
    // Release per-Hub publication before re-entering the service mutex. Purge
    // may hold service while cancelling and waiting for this publication lock.
    drop(published);
    let mut s = service.lock().map_err(|_| "Daemon lock poisoned")?;
    let current = s
        .hub_workers
        .hubs
        .get_mut(&hub)
        .and_then(|h| h.control.as_mut())
        .is_some_and(|control| {
            let current = control
                .login
                .as_ref()
                .is_some_and(|login| Arc::ptr_eq(login, &attempt));
            if current && (attempt.headless.is_some() || Arc::strong_count(&attempt) == 2) {
                control.login = None;
            }
            current
        });
    let cancelled = !current
        || attempt.cancelled.load(Ordering::SeqCst)
        || s.lifecycle.is_closing()
        || shutdown_requested();
    let (token, identity) = match result {
        Ok(credentials) => credentials,
        Err(error) => {
            if cancelled
                && s.hub_control(&hub)
                    .and_then(|c| request.cancellation_error(c))
                    == Some(LOGIN_CANCELLED)
            {
                return Err(LOGIN_CANCELLED.into());
            }
            let _ = s.reload_current();
            return Err(if !authority_current() {
                "OIDC_LOGIN_TIMEOUT: Hub changed during login".into()
            } else if cancelled {
                LOGIN_CANCELLED.into()
            } else {
                error
            });
        }
    };
    // A post-commit cancellation/config change cannot undo the cache write.
    let maintenance = (|| {
        if cancelled
            || !authority_current()
            || !login::configured_cache(&state_dir, &hub, config)
                .is_some_and(|cache| cache["id_token"] == token)
        {
            return Err("Hub authority or credential changed after sign-in".into());
        }
        // Close old writers before their persisted rows are fenced. The normal
        // slot admission path fences stale rows before publishing new writers.
        s.remove_slot(&hub)?;
        s.reload_slots_with_login(Some((&hub, config, (token, identity.clone()))))?;
        if !s.slots.get(&hub).is_some_and(|slot| {
            same_profile_authority(config, &slot.config)
                && slot.identity["principal_id"] == identity["principal_id"]
        }) {
            return Err(s.hub_error(&hub).map_or(
                "Daemon did not adopt the saved credential".into(),
                |(error, _)| error.to_owned(),
            ));
        }
        Ok(())
    })();
    let adopted = maintenance.is_ok();
    let mut receipt = committed_projection(
        json!({"ok":true,"user":identity["owner_user"],"authenticated":true,
            "credential_saved":true,"daemon_adopted":adopted,"hub_authorization":"unconfirmed"}),
        maintenance,
    );
    if let Some(error) = switch_error {
        add_warning(
            &mut receipt,
            "warning",
            &format!("Saved credential retained; account switch failed: {error}"),
        );
    }
    let mut frame = json!({"op":"state","ok":true,"committed":true,"source_op":action["op"],"request_id":action["request_id"],"warning":receipt["warning"]});
    let slot = s.slots.get(&hub).filter(|_| adopted).cloned();
    let authority = slot
        .as_ref()
        .map_or(Value::Null, |slot| s.hub_authority(slot));
    correlate_receipt(&mut frame, action, Some(&hub), authority);
    if s.validate_ui_generation(ui_generation).is_ok() {
        s.push_ui_receipt(Some(frame), true);
    }
    // Probe with the actual adopted credential, outside the global mutex.
    drop(s);
    if let Some(slot) = slot.filter(|_| cli) {
        let probe = slot.rpc("account_info", &json!({}));
        if authority_current() {
            // The event stream or RPC can receive a rejection and trigger slot
            // retirement before this receipt. The rejected bearer still proves
            // denial; a closed slot cannot prove current access.
            receipt["hub_authorization"] = json!(if slot.capability_state().role_denied() {
                "role_denied"
            } else if slot.rejection().is_some() {
                "denied"
            } else if !slot.closed.load(Ordering::Acquire)
                && probe.is_ok_and(|account| {
                    crate::core::auth::principal_ids_equal(
                        string(&account, "principal_id"),
                        string(&identity, "principal_id"),
                    )
                })
            {
                "authorized"
            } else {
                "unconfirmed"
            });
        }
    }
    Ok(receipt)
}

impl DaemonService {
    pub(super) fn stop_hub_recovery(&mut self, hub: &str) {
        if let Some(pending) = self
            .hub_workers
            .hubs
            .get_mut(hub)
            .and_then(|h| h.control.as_mut()?.recovery.take())
        {
            pending.cancelled.store(true, Ordering::SeqCst);
            self.setup.retired_auth.push(pending);
        }
        // A retired credential writer must exit before a cache is moved or deleted.
        for pending in self.setup.retired_auth.drain(..) {
            let _ = pending.worker.join();
        }
    }

    pub(super) fn cancel_hub_interaction(&mut self, hub: &str) {
        let control = self.hub_control_mut(hub);
        control.login_authority_changed_at = Some(Instant::now());
        if let Some(attempt) = control.login.take() {
            attempt.cancelled.store(true, Ordering::SeqCst);
            // Drain the attempt before moving or deleting its credential cache.
            drop(attempt.published.lock().unwrap_or_else(|e| e.into_inner()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{daemon::ui_ipc::UiMailbox, hub::TestDirectory, login::tests::Provider};
    use std::sync::mpsc;
    use std::thread;

    struct Fixture {
        service: Arc<Mutex<DaemonService>>,
        _dir: TestDirectory,
    }

    impl Fixture {
        fn new() -> Result<Self, String> {
            let dir = TestDirectory(std::env::temp_dir().join(crate::support::random_uuid_v4()));
            fs::create_dir_all(&*dir).map_err(|e| e.to_string())?;
            let config = crate::plugins::NativeConfig {
                state_dir: dir.join("state"),
                config_path: dir.join("config.json"),
                home_dir: dir.join("home"),
                daemon_port: 0,
                user: "alice".into(),
                default_hub: "local".into(),
            };
            let plugins = crate::plugins::LoadedPlugins {
                plugins: Vec::new(),
                rejected_ids: Default::default(),
            };
            Ok(Self {
                service: Arc::new(Mutex::new(DaemonService::open(&config, &plugins)?)),
                _dir: dir,
            })
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.service
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .shutdown();
        }
    }

    fn check_config_preflight(enabled: bool) -> Result<(), String> {
        let fixture = Fixture::new()?;
        let service = &fixture.service;
        let (path, generation) = {
            let s = service.lock().unwrap();
            s.mutate_config(|raw| {
                raw["hubs"]["work"] = json!({"url":"http://127.0.0.1:1","authMode":"oidc","issuer":"http://127.0.0.1:1","clientId":"client","enabled":enabled});
                Ok(())
            })?;
            (s.config.config_path.clone(), s.companion.generation)
        };
        let action = json!({"op":"hub_action","action":"login","hub":"work"});
        let request = LoginRequest::capture(&path, "work", &action)?;
        thread::scope(|threads| {
            // This guard must drop before the scope joins even on assertion failure.
            let config = crate::support::FileLock::acquire(&path.with_extension("json.lock"))?;
            let (done, result) = mpsc::channel();
            threads.spawn(move || {
                let outcome =
                    super::super::dispatch_login(service, &action, Some(generation), Ok(request));
                let _ = done.send(outcome);
            });
            assert!(matches!(
                result.recv_timeout(Duration::from_millis(150)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ));
            let (replaced, replacement) = mpsc::channel();
            threads.spawn(move || {
                service
                    .lock()
                    .unwrap()
                    .set_ui(Arc::new(UiMailbox::default()));
                let _ = replaced.send(());
            });
            replacement
                .recv_timeout(Duration::from_secs(2))
                .expect("Config wait held the service mutex");
            if !enabled {
                // The legacy config writer can now enter, but it must reject the stale UI.
                drop(config);
            }
            assert_eq!(
                result
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap()
                    .unwrap_err(),
                "UI connection replaced"
            );
            assert_eq!(
                service.lock().unwrap().raw_config()?["hubs"]["work"]["enabled"],
                enabled
            );
            Ok(())
        })
    }

    #[test]
    fn login_config_preflight_does_not_block_service_and_observes_ui_replacement(
    ) -> Result<(), String> {
        check_config_preflight(true)?;
        check_config_preflight(false)
    }

    #[test]
    fn login_cancel_fences_config_preflight_before_registration() -> Result<(), String> {
        for enabled in [true, false] {
            let fixture = Fixture::new()?;
            let service = &fixture.service;
            let (path, generation) = {
                let mut s = service.lock().unwrap();
                s.mutate_config(|raw| {
                    raw["hubs"]["work"] = json!({"url":"http://127.0.0.1:1","authMode":"oidc",
                        "issuer":"http://127.0.0.1:1","clientId":"client","enabled":enabled});
                    Ok(())
                })?;
                s.set_ui(Arc::new(UiMailbox::default()));
                (s.config.config_path.clone(), s.companion.generation)
            };
            let action = json!({"op":"hub_action","action":"login","hub":"work"});
            let cancel = json!({"op":"hub_action","action":"cancel_login","hub":"work"});
            let request = LoginRequest::capture(&path, "work", &action)?;
            thread::scope(|threads| -> Result<(), String> {
                let _config = crate::support::FileLock::acquire(&path.with_extension("json.lock"))?;
                let (done, result) = mpsc::channel();
                let action_for_worker = &action;
                let request_for_worker = request.clone();
                threads.spawn(move || {
                    let outcome = super::super::dispatch_login(
                        service,
                        action_for_worker,
                        Some(generation),
                        Ok(request_for_worker),
                    );
                    let _ = done.send(outcome);
                });
                assert!(matches!(
                    result.recv_timeout(Duration::from_millis(100)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ));
                assert!(service
                    .lock()
                    .unwrap()
                    .hub_control("work")
                    .is_none_or(|c| c.login.is_none()));
                cancel_companion_login(service, generation, &cancel, |_| request.cancel())?;
                assert!(!request.coalesce(&action));
                assert_eq!(
                    result
                        .recv_timeout(Duration::from_millis(750))
                        .unwrap()
                        .unwrap_err(),
                    LOGIN_CANCELLED
                );
                let s = service.lock().unwrap();
                assert!(
                    s.hub_control("work").unwrap().login_cancelled_at.unwrap()
                        >= request.received_at
                );
                assert_eq!(s.raw_config()?["hubs"]["work"]["enabled"], enabled);
                Ok(())
            })?;
        }
        Ok(())
    }

    #[derive(Clone, Copy)]
    enum LoginInterruption {
        CloseMailbox,
        ReplaceCompanion,
        Cancel,
    }

    fn interrupt_queued_login(interruption: LoginInterruption) -> Result<(), String> {
        let provider = Provider::new();
        let fixture = Fixture::new()?;
        let service = &fixture.service;
        let mailbox = Arc::new(UiMailbox::default());
        let (path, generation, attempt) = {
            let mut s = service.lock().unwrap();
            let mut profile = provider.config();
            profile["url"] = json!("http://127.0.0.1:1");
            profile["authMode"] = json!("oidc");
            s.mutate_config(|raw| {
                raw["hubs"]["work"] = profile;
                Ok(())
            })?;
            s.reload_current()?;
            s.set_ui(mailbox.clone());
            let path = s.config.config_path.clone();
            let attempt = Arc::new(InteractiveLogin {
                profile: login_profile(&path, "work")?,
                ..Default::default()
            });
            s.hub_control_mut("work").login = Some(attempt.clone());
            (path, s.companion.generation, attempt)
        };
        let action = json!({"op":"hub_action","action":"login","hub":"work",
                "browser_handoff":true,"request_id":"original"});
        let request = LoginRequest::capture(&path, "work", &action)?;
        let replacement = Arc::new(UiMailbox::default());
        thread::scope(|threads| {
            let published = attempt.published.lock().unwrap();
            let (done, result) = mpsc::channel();
            let (original_action, original_request) = (&action, request.clone());
            threads.spawn(move || {
                // The Cargo test runner sets CITO_BROWSER_BIN for legacy
                // tests. Exercise the opted-in worker policy explicitly here.
                let outcome = run_login(
                    service,
                    original_action,
                    Some(generation),
                    &original_request,
                    true,
                );
                let _ = done.send(settle_action(
                    service,
                    original_action,
                    Some(generation),
                    outcome,
                    Some(&original_request),
                ));
            });
            let until = Instant::now() + Duration::from_secs(2);
            // The worker has captured the mailbox and joined this attempt,
            // but cannot reach OIDC discovery while publication is gated.
            while Arc::strong_count(&attempt) != 3 {
                if let Ok(outcome) = result.try_recv() {
                    panic!("Login settled before joining the gated attempt: {outcome:?}");
                }
                assert!(Instant::now() < until, "Login did not join the attempt");
                thread::sleep(Duration::from_millis(2));
            }
            let expected_error = match interruption {
                LoginInterruption::CloseMailbox => {
                    mailbox.close();
                    BROWSER_HANDOFF_UNAVAILABLE
                }
                LoginInterruption::ReplaceCompanion => {
                    service.lock().unwrap().set_ui(replacement.clone());
                    BROWSER_HANDOFF_UNAVAILABLE
                }
                LoginInterruption::Cancel => {
                    let cancel = json!({"op":"hub_action","action":"cancel_login","hub":"work"});
                    let (ack, cancelled) = mpsc::channel();
                    let (cancel_action, original_request) = (cancel.clone(), request.clone());
                    threads.spawn(move || {
                        let outcome =
                            cancel_companion_login(service, generation, &cancel_action, |_| {
                                original_request.cancel()
                            });
                        let _ = ack.send(outcome);
                    });
                    cancelled
                        .recv_timeout(Duration::from_millis(750))
                        .unwrap()?;
                    assert!(!request.coalesce(&action));
                    let mut retry = action.clone();
                    retry["request_id"] = json!("retry");
                    let fresh = LoginRequest::capture(&path, "work", &retry)?;
                    let (done, settled) = mpsc::channel();
                    let fresh_request = fresh.clone();
                    threads.spawn(move || {
                        let outcome =
                            run_login(service, &retry, Some(generation), &fresh_request, true);
                        let _ = done.send(outcome);
                    });
                    let until = Instant::now() + Duration::from_millis(750);
                    loop {
                        let fresh_attempt = service
                            .lock()
                            .unwrap()
                            .hub_control("work")
                            .and_then(|c| c.login.as_ref())
                            .is_some_and(|a| !Arc::ptr_eq(a, &attempt));
                        if fresh_attempt {
                            break;
                        }
                        assert!(
                            Instant::now() < until,
                            "Retry is still queued on the cancelled worker"
                        );
                        thread::sleep(Duration::from_millis(2));
                    }
                    cancel_companion_login(service, generation, &cancel, |_| fresh.cancel())?;
                    assert_eq!(
                        settled
                            .recv_timeout(Duration::from_millis(750))
                            .unwrap()
                            .unwrap_err(),
                        LOGIN_CANCELLED
                    );
                    LOGIN_CANCELLED
                }
            };
            drop(published);
            assert_eq!(
                result
                    .recv_timeout(Duration::from_secs(1))
                    .unwrap()
                    .unwrap_err(),
                expected_error
            );
            Ok::<_, String>(())
        })?;
        for mailbox in [&mailbox, &replacement] {
            for (_, bytes) in mailbox.pending.lock().unwrap().iter() {
                let frame: Value = serde_json::from_slice(bytes).unwrap();
                assert!(
                    !(frame["request_id"] == "original" && frame["op"] == "login_browser"),
                    "{frame}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn login_browser_handoff_fails_when_its_mailbox_is_lost_before_publication(
    ) -> Result<(), String> {
        interrupt_queued_login(LoginInterruption::CloseMailbox)?;
        interrupt_queued_login(LoginInterruption::ReplaceCompanion)
    }

    #[test]
    fn login_retry_does_not_wait_for_cancelled_attempt_to_release_publication() -> Result<(), String>
    {
        interrupt_queued_login(LoginInterruption::Cancel)
    }

    fn refresh_with_queued_switch(replace_ui: bool) -> Result<(), String> {
        let provider = Provider::new();
        let fixture = Fixture::new()?;
        let service = &fixture.service;
        let mailbox = Arc::new(UiMailbox::default());
        let mut profile = provider.config();
        let endpoint = "http://127.0.0.1:1";
        profile["url"] = json!(endpoint);
        profile["authMode"] = json!("oidc");
        let (config, generation, previous) = {
            let mut s = service.lock().unwrap();
            s.mutate_config(|raw| {
                raw["hubs"]["work"] = profile.clone();
                Ok(())
            })?;
            let config = s.config.clone();
            let previous =
                provider.seed_for_hub(&config.state_dir, endpoint, now_ms() / 1000 + 600);
            let profile = login_profile(&config.config_path, "work")?;
            let verified = login::recover(
                (&config.state_dir, &config.config_path),
                "work",
                &profile,
                None,
                LoginMode::Background,
                false,
                (&|| false, None),
            )?;
            s.reload_slots_with_login(Some(("work", &profile, verified)))?;
            s.set_ui(mailbox.clone());
            (config, s.companion.generation, previous)
        };
        let action =
            json!({"op":"hub_action","action":"login","hub":"work","request_id":"original"});
        let request = LoginRequest::capture(&config.config_path, "work", &action)?;
        let replacement = Arc::new(UiMailbox::default());
        let receipt = thread::scope(|threads| {
            let (reached, resume) = provider.gate_refresh_without_account_selection();
            let worker = threads.spawn(|| {
                super::super::dispatch_login(
                    service,
                    &action,
                    Some(generation),
                    Ok(request.clone()),
                )
            });
            reached.recv_timeout(Duration::from_secs(3)).unwrap();
            if replace_ui {
                service.lock().unwrap().set_ui(replacement.clone());
            } else {
                assert!(request.coalesce(&json!({"action":"switch_account"})));
            }
            resume.send(()).unwrap();
            worker.join().unwrap()
        })?;
        let saved = login::configured_cache(&config.state_dir, "work", &profile).unwrap();
        assert_ne!(saved["id_token"], previous);
        assert_eq!(saved["refresh_token"], "refresh-new");
        assert_eq!(receipt["committed"], true);
        assert_eq!(receipt["credential_saved"], true);
        assert_eq!(receipt["daemon_adopted"], true);
        let correlated = |mailbox: &UiMailbox| {
            mailbox
                .pending
                .lock()
                .unwrap()
                .iter()
                .find_map(|(_, bytes)| {
                    let frame: Value = serde_json::from_slice(bytes).unwrap();
                    (frame["request_id"] == "original").then_some(frame)
                })
        };
        if replace_ui {
            assert!(receipt["warning"]
                .as_str()
                .unwrap()
                .contains("UI connection replaced"));
            assert!(
                correlated(&replacement).is_none(),
                "Stale receipt reached the replacement UI"
            );
        } else {
            let warning = receipt["warning"].as_str().unwrap();
            assert!(warning.contains("account switch failed"), "{warning}");
            assert!(
                warning.contains("Missing authorization_endpoint"),
                "{warning}"
            );
            let frame = correlated(&mailbox).expect("Missing correlated receipt");
            assert_eq!(frame["committed"], true);
            assert_eq!(
                frame["warning"],
                "Saved credential retained; account switch failed: Missing authorization_endpoint"
            );
        }
        Ok(())
    }

    #[test]
    fn login_queued_switch_failure_reports_the_committed_refresh() -> Result<(), String> {
        refresh_with_queued_switch(false)
    }

    #[test]
    fn login_receipt_does_not_cross_mailbox_generations() -> Result<(), String> {
        refresh_with_queued_switch(true)
    }
}
