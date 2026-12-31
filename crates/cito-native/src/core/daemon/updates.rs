//! Update discovery, staged installation and restart confirmation.
use super::*;

/// Release discovery and operation progress are independent: a failed install
/// does not erase the version or release notes the user selected.
pub(super) struct DaemonUpdates {
    pub(super) ownership: Option<InstallOwnership>,
    pub(super) known: Option<UpdateState>,
    pub(super) phase: UpdatePhase,
    pub(super) next_check: Instant,
}

pub(super) enum UpdateCommand {
    Check,
    Install {
        version: String,
        confirm_major: bool,
        verifying: Arc<AtomicBool>,
        restart_id: String,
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

pub(super) enum UpdateOutcome {
    Check(InstallOwnership, Result<(UpdateState, Duration), String>),
    Install(InstallOwnership, Result<updater::StagedUpdate, String>),
}

pub(super) enum UpdatePhase {
    Idle,
    Running {
        command: UpdateCommand,
        request: Option<(u64, Value)>,
        worker: thread::JoinHandle<UpdateOutcome>,
    },
    Staged(updater::Handover, RestartRequest),
    Recovering(updater::Handover),
    Restarting(updater::Handover, RestartDecision),
    RestartSettled(RestartResolution),
    Failed(String),
}

pub(super) enum RestartDecision {
    Confirmed,
    Cancelled,
    SendFailed(String),
}

pub(super) enum RestartResolution {
    Completed,
    Cancelled,
    Recovered,
    Failed(String),
}

pub(super) struct RestartRequest {
    id: String,
    input: std::process::ChildStdin,
    expires: Instant,
}

impl RestartDecision {
    fn send(input: &mut std::process::ChildStdin) -> (Self, Result<(), String>) {
        match std::io::Write::write_all(input, b"restart\n") {
            Ok(()) => (Self::Confirmed, Ok(())),
            Err(error) => {
                let error = error.to_string();
                (Self::SendFailed(error.clone()), Err(error))
            }
        }
    }
}

impl DaemonUpdates {
    pub(super) const INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

    pub(super) fn new() -> Self {
        Self {
            ownership: None,
            known: None,
            phase: UpdatePhase::Idle,
            next_check: Instant::now(),
        }
    }

    pub(super) fn projection(&self) -> Value {
        let (owner, unmanaged_reason) = match self.ownership {
            Some(InstallOwnership::Unmanaged(reason)) => (Some("unmanaged"), Some(reason)),
            Some(InstallOwnership::HomebrewManaged) => (Some("homebrew_managed"), None),
            Some(InstallOwnership::StandaloneManaged) => (Some("standalone_managed"), None),
            None => (None, None),
        };
        // Unmanaged availability follows current ownership, not an older check.
        let (availability, release) = match (unmanaged_reason, self.known.as_ref()) {
            (Some(_), _) => ("unmanaged", None),
            (_, Some(UpdateState::Current(r))) => ("current", Some(r)),
            (_, Some(UpdateState::Available(r))) => ("available", Some(r)),
            (_, Some(UpdateState::HomebrewAvailable(r))) => ("homebrew_available", Some(r)),
            (_, Some(UpdateState::ConfirmationRequired(r))) => ("confirmation_required", Some(r)),
            (_, Some(UpdateState::Unmanaged) | None) => ("unchecked", None),
        };
        let (progress, error) = match &self.phase {
            UpdatePhase::Idle
            | UpdatePhase::RestartSettled(
                RestartResolution::Completed
                | RestartResolution::Cancelled
                | RestartResolution::Recovered,
            ) => ("idle", None),
            UpdatePhase::Running {
                command: UpdateCommand::Check,
                ..
            } => ("checking", None),
            UpdatePhase::Running {
                command: UpdateCommand::Install { verifying, .. },
                ..
            } if verifying.load(Ordering::Acquire) => ("verifying", None),
            UpdatePhase::Running { .. } => ("installing", None),
            UpdatePhase::Staged(..)
            | UpdatePhase::Recovering(_)
            | UpdatePhase::Restarting(_, RestartDecision::Confirmed | RestartDecision::Cancelled) => {
                ("staged", None)
            }
            UpdatePhase::Restarting(_, RestartDecision::SendFailed(error))
            | UpdatePhase::RestartSettled(RestartResolution::Failed(error))
            | UpdatePhase::Failed(error) => ("failed", Some(error)),
        };
        fn major(s: &str) -> Option<(usize, &str)> {
            crate::core::primitives::parse_semver(s).map(|v| v[0])
        }
        let (restart_status, restart_request) = match &self.phase {
            UpdatePhase::Staged(_, request) => (Some("awaiting_confirmation"), Some(&request.id)),
            UpdatePhase::Recovering(_) => (Some("recovering"), None),
            UpdatePhase::Restarting(_, RestartDecision::Confirmed) => (Some("confirmed"), None),
            UpdatePhase::Restarting(_, RestartDecision::Cancelled) => (Some("cancelling"), None),
            UpdatePhase::Restarting(_, RestartDecision::SendFailed(_))
            | UpdatePhase::RestartSettled(RestartResolution::Failed(_)) => (Some("failed"), None),
            UpdatePhase::RestartSettled(RestartResolution::Cancelled) => (Some("cancelled"), None),
            UpdatePhase::RestartSettled(RestartResolution::Completed) => (Some("completed"), None),
            UpdatePhase::RestartSettled(RestartResolution::Recovered) => (Some("recovered"), None),
            _ => (None, None),
        };
        let mut update = json!({"restart_status":restart_status,"restart_request":restart_request,"install_ownership":owner,"current_version":CITO_VERSION,"state":availability,"progress":progress,"error":error,
            "latest_version":release.map(|r| &r.latest_version), "release_url":release.map(|r| &r.release_url),
            "major_jump":release.is_some_and(|r| major(&r.latest_version) > major(CITO_VERSION))});
        if let Some(reason) = unmanaged_reason {
            update["unmanaged_reason"] = json!(match reason {
                updater::UnmanagedReason::UnsignedOrDevBuild => "unsigned_or_dev_build",
                #[cfg(any(target_os = "macos", test))]
                updater::UnmanagedReason::OutsideApplications => "outside_applications",
            });
        }
        update
    }

    pub(super) fn observe_restart_recovery(&mut self, worker: updater::Handover) {
        self.phase = UpdatePhase::Recovering(worker);
    }

    pub(super) fn fail_restart_recovery(&mut self, error: String) {
        self.phase = UpdatePhase::RestartSettled(RestartResolution::Failed(error));
        self.next_check = Instant::now() + Self::INTERVAL;
    }

    /// Withdraw only an unconfirmed offer. A confirmed helper must outlive
    /// the old daemon; an observing replacement owns no approval pipe.
    pub(super) fn cancel_staged_restart(&mut self) {
        if matches!(&self.phase, UpdatePhase::Staged(..)) {
            if let UpdatePhase::Staged(worker, pending) =
                std::mem::replace(&mut self.phase, UpdatePhase::Idle)
            {
                drop(pending);
                self.phase = UpdatePhase::Restarting(worker, RestartDecision::Cancelled);
            }
        }
    }

    pub(super) fn expire_restart_offer(&mut self, now: Instant) {
        if matches!(&self.phase, UpdatePhase::Staged(_, request) if now >= request.expires) {
            self.cancel_staged_restart();
        }
    }

    pub(super) fn drain_cancelled_restart(&mut self) {
        self.cancel_staged_restart();
        if matches!(
            self.phase,
            UpdatePhase::Restarting(
                _,
                RestartDecision::Cancelled | RestartDecision::SendFailed(_)
            )
        ) {
            self.settle_restart();
        }
    }

    fn settle_restart(&mut self) {
        let (worker, success) = match std::mem::replace(&mut self.phase, UpdatePhase::Idle) {
            UpdatePhase::Recovering(worker) => (worker, RestartResolution::Recovered),
            UpdatePhase::Staged(worker, _) => (
                worker,
                RestartResolution::Failed(
                    "Update helper exited before restart confirmation".into(),
                ),
            ),
            UpdatePhase::Restarting(worker, RestartDecision::Confirmed) => {
                (worker, RestartResolution::Completed)
            }
            UpdatePhase::Restarting(worker, RestartDecision::Cancelled) => {
                (worker, RestartResolution::Cancelled)
            }
            UpdatePhase::Restarting(worker, RestartDecision::SendFailed(error)) => {
                (worker, RestartResolution::Failed(error))
            }
            _ => unreachable!(),
        };
        let settled = match (worker.join(), success) {
            (Ok(Ok(())), success) => success,
            (Ok(Err(error)), _) => RestartResolution::Failed(error),
            (Err(_), _) => RestartResolution::Failed("Update helper waiter stopped".into()),
        };
        self.phase = UpdatePhase::RestartSettled(settled);
        self.next_check = Instant::now() + Self::INTERVAL;
    }

    fn start(
        &mut self,
        command: UpdateCommand,
        request: Option<(u64, Value)>,
        state_dir: std::path::PathBuf,
    ) -> Result<(), String> {
        if matches!(
            self.phase,
            UpdatePhase::Running { .. }
                | UpdatePhase::Staged(..)
                | UpdatePhase::Restarting(..)
                | UpdatePhase::Recovering(_)
        ) {
            return Err("Update already in progress".into());
        }
        let install = match &command {
            UpdateCommand::Check => None,
            UpdateCommand::Install {
                version,
                confirm_major,
                verifying,
                ..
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

impl DaemonService {
    pub(super) fn poll_updates(&mut self) {
        if self.lifecycle != DaemonLifecycle::Running {
            return;
        }
        if matches!(&self.updates.phase, UpdatePhase::Running { worker, .. } if worker.is_finished())
        {
            self.finish_update();
        }
        self.updates.expire_restart_offer(Instant::now());
        if matches!(&self.updates.phase, UpdatePhase::Staged(worker, _) | UpdatePhase::Restarting(worker, _) | UpdatePhase::Recovering(worker) if worker.is_finished())
        {
            self.updates.settle_restart();
        }
        if self.updates.next_check <= Instant::now()
            && matches!(
                self.updates.phase,
                UpdatePhase::Idle | UpdatePhase::Failed(_) | UpdatePhase::RestartSettled(_)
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

    pub(super) fn finish_update(&mut self) {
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
                        .is_some_and(|(g, _)| *g == self.companion.generation);
                    if !current
                        || self.lifecycle.is_closing()
                        || self
                            .companion
                            .mailbox
                            .as_ref()
                            .is_some_and(|ui| ui.closed.load(Ordering::Acquire))
                    {
                        drop(input);
                        self.updates.phase =
                            UpdatePhase::Restarting(helper, RestartDecision::Cancelled);
                    } else if self.companion.mailbox.is_some() {
                        let UpdateCommand::Install { restart_id, .. } = command else {
                            return Err("Unexpected update install outcome".into());
                        };
                        self.updates.phase = UpdatePhase::Staged(
                            helper,
                            RestartRequest {
                                id: restart_id,
                                input,
                                expires: Instant::now() + Duration::from_secs(600),
                            },
                        );
                    } else {
                        let (decision, sent) = RestartDecision::send(&mut input);
                        self.updates.phase = UpdatePhase::Restarting(helper, decision);
                        sent?;
                    }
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
            if !matches!(self.updates.phase, UpdatePhase::Restarting(..)) {
                self.updates.phase = UpdatePhase::Failed(error);
            }
        }
        if let Some((_, id)) =
            request.filter(|(generation, _)| *generation == self.companion.generation)
        {
            receipt["request_id"] = id;
            receipt["update"] = self.updates.projection();
            self.emit(receipt);
        }
    }

    pub(super) fn retire_update_check(&mut self) -> Option<thread::JoinHandle<UpdateOutcome>> {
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
            if let Some((_, id)) = request.filter(|(g, _)| *g == self.companion.generation) {
                self.emit(json!({"op":"error", "request_id":id,"source_op":command.op(), "error":"Update check superseded by local data reset"}));
            }
            Some(worker)
        } else {
            None
        }
    }

    pub(super) fn check_update_reset(&self) -> Result<(), String> {
        if matches!(
            self.updates.phase,
            UpdatePhase::Running {
                command: UpdateCommand::Install { .. },
                ..
            } | UpdatePhase::Staged(..)
                | UpdatePhase::Restarting(..)
                | UpdatePhase::Recovering(_)
        ) {
            Err("Update in progress; wait before deleting local data".into())
        } else {
            Ok(())
        }
    }

    pub(super) fn confirm_staged_restart(
        &mut self,
        action: &Value,
        generation: Option<u64>,
    ) -> Result<Value, String> {
        let accept = action["confirm"]
            .as_bool()
            .ok_or("INVALID_INPUT: confirm must be boolean")?;
        let UpdatePhase::Staged(_, request) = &self.updates.phase else {
            return Err("No staged update".into());
        };
        if generation != Some(self.companion.generation)
            || self
                .companion
                .mailbox
                .as_ref()
                .is_none_or(|ui| ui.closed.load(Ordering::SeqCst))
            || action["restart_request"] != request.id
            || Instant::now() >= request.expires
        {
            return Err("Stale restart confirmation".into());
        }
        if accept {
            let UpdatePhase::Staged(worker, mut request) =
                std::mem::replace(&mut self.updates.phase, UpdatePhase::Idle)
            else {
                unreachable!();
            };
            let (decision, sent) = RestartDecision::send(&mut request.input);
            self.updates.phase = UpdatePhase::Restarting(worker, decision);
            sent?;
        } else {
            self.updates.cancel_staged_restart();
        }
        let mut receipt = json!({"op":"state","source_op":"confirm_staged_restart",
            "ok":true,"committed":accept,"request_id":action["request_id"],
            "restart_request":action["restart_request"],"update":self.updates.projection()});
        super::companion_projection::correlate_receipt(&mut receipt, action, None, Value::Null);
        self.emit(receipt.clone());
        Ok(receipt)
    }

    pub(super) fn request_update(&mut self, action: &Value) -> Result<Value, String> {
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
                // Entropy refusal must happen before spawning the install helper.
                restart_id: crate::support::try_random_uuid_v4()?,
            }
        };
        self.updates.start(
            command,
            Some((self.companion.generation, action["request_id"].clone())),
            self.access.config.state_dir.clone(),
        )?;
        Ok(
            json!({"accepted":true,"ok":true,"source_op":action["op"],"request_id":action["request_id"]}),
        )
    }
}
