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
    Staged(updater::Handover, Option<RestartRequest>),
    Failed(String),
}

pub(super) struct RestartRequest {
    id: String,
    input: std::process::ChildStdin,
    expires: Instant,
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
        fn major(s: &str) -> Option<(usize, &str)> {
            crate::core::primitives::parse_semver(s).map(|v| v[0])
        }
        let restart_request = match &self.phase {
            UpdatePhase::Staged(_, Some(request)) => Some(&request.id),
            _ => None,
        };
        let mut update = json!({"restart_request":restart_request,"install_ownership":owner,"current_version":CITO_VERSION,"state":availability,"progress":progress,"error":error,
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
                    let pending = if !current || self.lifecycle.is_closing() {
                        None // Dropping the pipe without confirmation cancels staging.
                    } else if self.companion.mailbox.is_some() {
                        let UpdateCommand::Install { restart_id, .. } = command else {
                            return Err("Unexpected update install outcome".into());
                        };
                        Some(RestartRequest {
                            id: restart_id,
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
        let UpdatePhase::Staged(_, pending) = &mut self.updates.phase else {
            return Err("No staged update".into());
        };
        if generation != Some(self.companion.generation)
            || self
                .companion
                .mailbox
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
