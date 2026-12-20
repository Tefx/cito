//! Interactive sign-in, profile capture, cancellation and credential publication.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LoginIntent {
    Login,
    SelectAccount,
}

#[cfg_attr(test, derive(Default))]
pub(in crate::core::daemon) struct InteractiveLogin {
    pub(in crate::core::daemon) cancelled: crate::core::login::Cancellation,
    profile: Value,
    pub(super) published: Mutex<Option<LoginIntent>>,
}

pub(in crate::core::daemon) struct LoginRequest {
    pub(super) received_at: Instant,
    pub(super) profile: Value,
    intent: Mutex<Option<LoginIntent>>,
}

impl LoginRequest {
    pub(in crate::core::daemon) fn capture(
        path: &Path,
        hub: &str,
        action: &Value,
    ) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            received_at: Instant::now(),
            profile: login_profile(path, hub)?,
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
        let mut intent = self.intent.lock().unwrap();
        let Some(current) = intent.as_mut() else {
            return false;
        };
        if action["action"] == "switch_account" {
            *current = LoginIntent::SelectAccount;
        }
        true
    }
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

pub(in crate::core::daemon) fn login_authority_current(
    path: &Path,
    hub: &str,
    profile: &Value,
) -> bool {
    login_profile(path, hub)
        .is_ok_and(|current| hub_enabled(&current) && same_profile_authority(profile, &current))
}

pub(super) fn run_login(
    service: &Arc<Mutex<DaemonService>>,
    action: &Value,
    ui_generation: Option<u64>,
    LoginRequest {
        received_at,
        profile: config,
        intent,
    }: &LoginRequest,
) -> Result<Value, String> {
    let (hub, config_path, state_dir, attempt, force_account_select, recovery) = {
        let mut s = service.lock().map_err(|_| "Daemon lock poisoned")?;
        s.check_action(ui_generation)?;
        let hub = action_hub(action)?.to_owned();
        let config_path = s.config.config_path.clone();
        // Even if the profile has since been restored, a committed cancellation
        // applies to requests already queued at ingress, not just active workers.
        if s.hub_control(&hub)
            .and_then(|c| c.login_cancelled_at)
            .is_some_and(|at| *received_at <= at)
        {
            return Err("STALE_GENERATION: Hub changed during login".into());
        }
        if config["authMode"] != "oidc" {
            return Err("INVALID_INPUT: Hub does not use OIDC sign-in".into());
        }
        // RPC and SSE gate a rejected OIDC bearer through the same state.
        // Do not silently refresh that account on an explicit interactive login.
        let force_account_select = s.slot(&hub).is_ok_and(|slot| {
            same_profile_authority(config, &slot.config) && slot.rejection().is_some()
        });
        s.mutate_config(|v| {
            if !same_effective_hub_config_ignoring_trust(
                config,
                &login_profile(&config_path, &hub)?,
            ) {
                return Err("STALE_GENERATION: Hub changed during login".into());
            }
            if !v["hubs"].is_object() || !v["hubs"][&hub].is_object() {
                return Err("INVALID_INPUT: Unknown hub".into());
            }
            set_profile_enabled(
                v,
                &hub,
                true,
                s.host_server.as_ref().map(|server| server.address),
            )
        })?;
        s.reload_slots()?;
        if !same_profile_authority(config, &s.slot(&hub)?.config) {
            return Err("STALE_GENERATION: Hub changed during login".into());
        }
        let control = s.hub_control_mut(&hub);
        let recovery = control.recovery.take();
        if let Some(recovery) = &recovery {
            recovery.cancelled.store(true, Ordering::SeqCst);
        }
        if let Some(retired) = control
            .login
            .as_ref()
            .filter(|attempt| !same_profile_authority(&attempt.profile, config))
        {
            retired.cancelled.store(true, Ordering::SeqCst);
            control.login = None;
        }
        let attempt = control
            .login
            .get_or_insert_with(|| {
                Arc::new(InteractiveLogin {
                    profile: config.clone(),
                    cancelled: Default::default(),
                    published: Mutex::new(None),
                })
            })
            .clone();
        (
            hub,
            config_path,
            s.config.state_dir.clone(),
            attempt,
            force_account_select,
            recovery,
        )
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
    let result = (|| {
        if let Some(recovery) = recovery {
            let _ = recovery.worker.join();
        }
        let path = crate::core::login::cache_path(&state_dir, &hub)?;
        let cache: Option<Value> = published
            .is_none()
            .then(|| fs::File::open(path).ok())
            .flatten()
            .and_then(|file| serde_json::from_reader(file).ok());
        let rejected = cache
            .as_ref()
            .and_then(|cache| cache["token_sha256"].as_str());
        let mut select =
            force_account_select || *intent.lock().unwrap() == Some(LoginIntent::SelectAccount);
        let recover = |select| {
            crate::core::login::recover_cancellable(
                (&state_dir, &config_path),
                &hub,
                config,
                rejected,
                true,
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
        if intent.lock().unwrap().take() == Some(LoginIntent::SelectAccount) && !select {
            select = true;
            result = recover(select);
        }
        if result.is_ok() && (select || published.is_none()) {
            *published = Some(if select {
                LoginIntent::SelectAccount
            } else {
                LoginIntent::Login
            });
        }
        result
    })();
    // Release per-Hub publication before re-entering the service mutex. Purge
    // may hold service while cancelling and waiting for this publication lock.
    drop(published);
    let mut s = service.lock().map_err(|_| "Daemon lock poisoned")?;
    let current = s
        .hubs
        .get_mut(&hub)
        .and_then(|h| h.control.as_mut())
        .is_some_and(|control| {
            let current = control
                .login
                .as_ref()
                .is_some_and(|login| Arc::ptr_eq(login, &attempt));
            if current && Arc::strong_count(&attempt) == 2 {
                control.login = None;
            }
            current
        });
    if !current || attempt.cancelled.load(Ordering::SeqCst) || s.closing || shutdown_requested() {
        return Err("OIDC_LOGIN_TIMEOUT: OIDC login cancelled".into());
    }
    let reload = s.reload_slots();
    if !authority_current() {
        return Err("OIDC_LOGIN_TIMEOUT: Hub changed during login".into());
    }
    let (token, identity) = result?;
    // The credential cache has been published. Local reconciliation can fail
    // without turning a completed sign-in into a second login attempt.
    let maintenance = reload.and_then(|()| {
        if !s
            .slots
            .get(&hub)
            .is_some_and(|slot| same_profile_authority(config, &slot.config))
        {
            return Err("Hub authority changed after sign-in".into());
        }
        let fenced = s.remove_slot(&hub).and_then(|()| {
            for row in s.state.active()?.into_iter().filter(|row| {
                row["hub"] == hub
                    && !crate::core::auth::principal_ids_equal(
                        string(row, "principal_id"),
                        string(&identity, "principal_id"),
                    )
            }) {
                s.state.fence_listener_for(&row, "fenced_before_dispatch")?;
            }
            Ok(())
        });
        let reload = s.reload_slots();
        fenced.and(reload)
    });
    let receipt = committed_projection(
        json!({"ok":true,"user":identity["owner_user"],"authenticated":!token.is_empty()}),
        maintenance,
    );
    let mut frame = json!({"op":"state","ok":true,"committed":true,"source_op":action["op"],"request_id":action["request_id"],"warning":receipt["warning"]});
    // A committed login can outlive a failed reload. Only stamp a slot that
    // actually represents the published account and profile.
    let authority = s
        .slots
        .get(&hub)
        .filter(|slot| {
            same_profile_authority(config, &slot.config)
                && slot.identity["principal_id"] == identity["principal_id"]
        })
        .map_or(Value::Null, |slot| s.hub_authority(slot));
    correlate_receipt(&mut frame, action, Some(&hub), authority);
    s.push_ui_receipt(Some(frame), true);
    Ok(receipt)
}

impl DaemonService {
    pub(super) fn stop_hub_recovery(&mut self, hub: &str) {
        if let Some(pending) = self
            .hubs
            .get_mut(hub)
            .and_then(|h| h.control.as_mut()?.recovery.take())
        {
            pending.cancelled.store(true, Ordering::SeqCst);
            self.retired_auth.push(pending);
        }
        // A retired credential writer must exit before a cache is moved or deleted.
        for pending in self.retired_auth.drain(..) {
            let _ = pending.worker.join();
        }
    }

    pub(super) fn cancel_hub_interaction(&mut self, hub: &str) {
        let control = self.hub_control_mut(hub);
        control.login_cancelled_at = Some(Instant::now());
        if let Some(attempt) = control.login.take() {
            attempt.cancelled.store(true, Ordering::SeqCst);
            // Drain the attempt before moving or deleting its credential cache.
            drop(attempt.published.lock().unwrap_or_else(|e| e.into_inner()));
        }
    }
}
