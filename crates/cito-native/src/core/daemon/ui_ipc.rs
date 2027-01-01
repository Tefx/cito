use super::{
    http_actions::{
        cancel_companion_login, dispatch_action, dispatch_login, interactive_login, LoginRequest,
    },
    ui_launch_enabled, wake_daemon, DaemonService, REQUEST_LIMIT,
};
use crate::core::identity::string;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

/// Absolute boot-clock nanoseconds, in the same timebase as macOS DispatchTime.
#[derive(Clone, Copy)]
pub(super) struct UiDeadline(u64);

impl UiDeadline {
    fn now() -> Option<u64> {
        #[cfg(target_os = "macos")]
        let clock = libc::CLOCK_UPTIME_RAW;
        #[cfg(not(target_os = "macos"))]
        let clock = libc::CLOCK_MONOTONIC;
        let mut stamp = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: the pointer references one live, uniquely borrowed timespec;
        // clock_gettime writes to it only for the duration of the call.
        if unsafe { libc::clock_gettime(clock, &mut stamp) } != 0 {
            return None;
        }
        u64::try_from(stamp.tv_sec)
            .ok()?
            .checked_mul(1_000_000_000)?
            .checked_add(u64::try_from(stamp.tv_nsec).ok()?)
    }

    pub(super) fn after(budget: Duration) -> Option<Self> {
        Some(Self(
            Self::now()?.checked_add(budget.as_nanos().try_into().ok()?)?,
        ))
    }

    pub(super) fn remaining(self) -> Duration {
        Duration::from_nanos(Self::now().map_or(0, |now| self.0.saturating_sub(now)))
    }
}

pub(super) enum Delivery {
    Ordinary,
    Passive(String, String),
    Reopen(UiDeadline),
    Quit(UiDeadline),
}

impl Delivery {
    fn expired(&self) -> bool {
        match self {
            Self::Reopen(deadline) | Self::Quit(deadline) => deadline.remaining().is_zero(),
            Self::Ordinary | Self::Passive(..) => false,
        }
    }
}

type Pending = (Delivery, Vec<u8>);

struct Reopen {
    deadline: UiDeadline,
    generation: u64,
    ack: mpsc::Sender<()>,
}

// The daemon loop owns process creation. Reopen workers can expedite an existing
// retry and sleep on the service's actual mailbox predicate without holding it.
#[derive(Default)]
pub(super) struct UiLaunch {
    pub(super) requested: AtomicBool,
    pub(super) attached: std::sync::Condvar,
}

#[derive(Default)]
pub(super) struct UiMailbox {
    pub(super) pending: Mutex<std::collections::VecDeque<Pending>>,
    ready: std::sync::Condvar,
    reopens: Mutex<HashMap<String, Reopen>>,
    pub(super) closed: AtomicBool,
}

impl UiMailbox {
    pub(super) fn emit(&self, frame: Value) -> bool {
        // Passive snapshots coalesce; correlated command results stay ordered.
        let delivery = if frame["request_id"].is_null()
            && frame["committed"].is_null()
            && frame["operation"].is_null()
            && string(&frame, "source_op").is_empty()
            && matches!(string(&frame, "op"), "state" | "settings" | "directory")
        {
            Delivery::Passive(
                string(&frame, "op").to_owned(),
                string(&frame, "hub").to_owned(),
            )
        } else {
            Delivery::Ordinary
        };
        self.enqueue(frame, delivery, || true)
    }

    pub(super) fn emit_login_browser(
        &self,
        frame: Value,
        cancelled: &crate::core::login::Cancellation,
    ) -> bool {
        self.enqueue(frame, Delivery::Ordinary, || {
            !cancelled.load(Ordering::SeqCst)
        })
    }

    fn enqueue(&self, frame: Value, delivery: Delivery, current: impl FnOnce() -> bool) -> bool {
        let mut bytes = match serde_json::to_vec(&frame) {
            Ok(bytes) => bytes,
            Err(error) => {
                eprintln!("cito-ui: Cannot encode frame: {error}");
                self.close();
                wake_daemon();
                return false;
            }
        };
        bytes.push(b'\n');
        let Ok(mut pending) = self.pending.lock() else {
            return false;
        };
        if self.closed.load(Ordering::SeqCst) || !current() {
            return false;
        }
        pending.retain(|(old, _)| {
            !old.expired()
                && !matches!((old, &delivery),
                (Delivery::Passive(op, hub), Delivery::Passive(next_op, next_hub))
                    if op == next_op && hub == next_hub)
        });
        // Do not evict receipts or block under service. A stalled UI must
        // reconnect and resynchronize rather than continue after a lost result.
        if pending.len() >= 256
            || pending.iter().map(|(_, frame)| frame.len()).sum::<usize>() + bytes.len()
                > 32 * 1024 * 1024
        {
            self.close_locked();
            wake_daemon();
            return false;
        }
        pending.push_back((delivery, bytes));
        self.ready.notify_one();
        true
    }
    fn next_delivery(&self) -> Option<(Vec<u8>, Delivery)> {
        let mut pending = self.pending.lock().ok()?;
        loop {
            if self.closed.load(Ordering::Acquire) {
                return None;
            }
            if let Some((delivery, bytes)) = pending.pop_front() {
                if !delivery.expired() {
                    return Some((bytes, delivery));
                }
                continue;
            }
            pending = self.ready.wait(pending).ok()?;
        }
    }

    #[cfg(test)]
    pub(super) fn next(&self) -> Option<Vec<u8>> {
        self.next_delivery().map(|(bytes, _)| bytes)
    }

    pub(super) fn reopen(
        &self,
        request_id: Option<&Value>,
        generation: u64,
        deadline: UiDeadline,
    ) -> bool {
        let Ok(id) = crate::support::try_random_hex(16) else {
            return false;
        };
        let (ack, rx) = mpsc::channel();
        self.reopens.lock().unwrap().insert(
            id.clone(),
            Reopen {
                deadline,
                generation,
                ack,
            },
        );
        let mut frame = json!({"op":"reopen_ui", "reopen_id":id,
            "ui_generation":generation, "deadline_uptime_ns":deadline.0});
        if let Some(value) = request_id {
            frame["request_id"] = value.clone();
        }
        let handled = self.enqueue(frame, Delivery::Reopen(deadline), || true)
            && rx.recv_timeout(deadline.remaining()).is_ok();
        self.reopens.lock().unwrap().remove(&id);
        handled
    }

    fn settle_reopen(&self, id: &str, generation: Option<u64>) {
        let mut pending = self.reopens.lock().unwrap();
        if pending.get(id).is_some_and(|waiter| {
            generation.is_none_or(|generation| generation == waiter.generation)
                && !waiter.deadline.remaining().is_zero()
                && !self.closed.load(Ordering::Acquire)
        }) {
            // The nonce is only sent on this pipe; its ACK proves frame delivery.
            if let Some(waiter) = pending.remove(id) {
                let _ = waiter.ack.send(());
            }
        }
    }

    #[cfg(test)]
    pub(super) fn acknowledge_reopen(&self, id: &str) {
        self.settle_reopen(id, None);
    }

    pub(super) fn close(&self) {
        // The predicate and wait share this mutex so shutdown cannot lose its wake.
        let _pending = self.pending.lock();
        self.close_locked();
    }

    fn close_locked(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.reopens.lock().unwrap().clear();
        self.ready.notify_all();
    }
}

pub(super) enum QuitAdmission {
    Legacy,
    AwaitDelivery,
}

pub(super) fn admit_quit(
    service: &Mutex<DaemonService>,
    mailbox: &UiMailbox,
    generation: u64,
    action: &Value,
) -> Result<QuitAdmission, String> {
    let s = service.lock().map_err(|_| "Daemon lock poisoned")?;
    if action["request_id"].is_null() && action.get("deadline_uptime_ns").is_none() {
        // Legacy quit has no receipt: the writer can hit EPIPE before the
        // reader drains the request, without replacing the companion.
        if generation != s.companion.generation {
            return Err("UI connection replaced".into());
        }
        s.check_action(None)?;
        super::request_shutdown();
        return Ok(QuitAdmission::Legacy);
    }
    s.check_action(Some(generation))?;
    if action["request_id"].is_null() {
        return Err("INVALID_INPUT: Quit requires a request ID".into());
    }
    let deadline = UiDeadline(
        action["deadline_uptime_ns"]
            .as_u64()
            .ok_or("INVALID_INPUT: Quit requires a monotonic deadline")?,
    );
    let remaining = deadline.remaining();
    if remaining.is_zero() || remaining > Duration::from_secs(5) {
        return Err("INVALID_INPUT: Quit deadline expired or out of range".into());
    }
    if !mailbox.enqueue(
        json!({"op":"state","source_op":"quit","operation":"quit",
        "request_id":action["request_id"],"ui_generation":generation,
        "deadline_uptime_ns":deadline.0,"ok":true,"quit_status":"accepted"}),
        Delivery::Quit(deadline),
        || true,
    ) {
        return Err("UNAVAILABLE: Quit receipt could not be delivered".into());
    }
    Ok(QuitAdmission::AwaitDelivery)
}

pub(super) struct UiChild {
    pub(super) mailbox: Arc<UiMailbox>,
    pub(super) child: Child,
    pub(super) reader: thread::JoinHandle<()>,
    pub(super) writer: thread::JoinHandle<()>,
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn resolve_ui_binary(
    root: &std::path::Path,
    explicit: Option<std::path::PathBuf>,
) -> Option<std::path::PathBuf> {
    explicit
        .into_iter()
        .chain([
            root.join("Helpers/cito-ui"),
            root.join("bin/cito-ui-darwin-arm64"),
        ])
        .find(|path| path.is_file())
}

pub(super) fn spawn_ui(service: Arc<Mutex<DaemonService>>) -> Option<UiChild> {
    if !ui_launch_enabled() {
        return None;
    }
    let explicit = std::env::var_os("CITO_UI_BINARY").map(std::path::PathBuf::from);
    #[cfg(target_os = "macos")]
    let bin = resolve_ui_binary(&crate::plugins::resolve_package_root(), explicit)?;
    #[cfg(not(target_os = "macos"))]
    let bin = explicit.filter(|path| path.is_file())?;
    spawn_ui_binary(service, &bin)
}

pub(super) fn spawn_ui_binary(
    service: Arc<Mutex<DaemonService>>,
    bin: &std::path::Path,
) -> Option<UiChild> {
    let mut child = crate::plugins::stdio_only_command(bin)
        .ok()?
        .arg("--daemon-stdio")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut input = child.stdin.take()?;
    let output = child.stdout.take()?;
    let mailbox = Arc::new(UiMailbox::default());
    let output_mailbox = mailbox.clone();
    let writer_service = Arc::clone(&service);
    let writer = super::spawn_worker(move || {
        while let Some((bytes, delivery)) = output_mailbox.next_delivery() {
            if input.write_all(&bytes).and_then(|_| input.flush()).is_err() {
                output_mailbox.close();
                wake_daemon();
                break;
            }
            if let Delivery::Quit(deadline) = delivery {
                if let Ok(s) = writer_service.lock() {
                    if !deadline.remaining().is_zero()
                        && !output_mailbox.closed.load(Ordering::Acquire)
                        && s.companion
                            .mailbox
                            .as_ref()
                            .is_some_and(|active| Arc::ptr_eq(active, &output_mailbox))
                        && s.check_action(None).is_ok()
                    {
                        super::request_shutdown();
                        break;
                    }
                }
            }
        }
    });
    let Ok(writer) = writer else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    let (ui_generation, config_path) = if let Ok(mut s) = service.lock() {
        s.set_ui(mailbox.clone());
        (s.companion.generation, s.config.config_path.clone())
    } else {
        mailbox.close();
        let _ = child.kill();
        let _ = child.wait();
        let _ = writer.join();
        return None;
    };
    let child_mailbox = mailbox.clone();
    let reader_service = service.clone();
    let reader = super::spawn_worker(move || {
        let service = reader_service;
        // An acknowledgement is a transport receipt, not the next UI action:
        // keep reading it even while the preceding action waits on a Hub.
        let (actions, requests) = mpsc::sync_channel(256);
        let action_service = Arc::clone(&service);
        let Ok(dispatcher) = super::spawn_worker(move || {
            for action in requests {
                let _ = dispatch_action(&action_service, &action, Some(ui_generation));
            }
        }) else {
            mailbox.close();
            wake_daemon();
            return;
        };
        let mut reader = BufReader::new(output);
        let mut logins: Vec<(String, Option<Arc<LoginRequest>>, thread::JoinHandle<()>)> =
            Vec::new();
        loop {
            let mut line = Vec::new();
            match reader
                .by_ref()
                .take((REQUEST_LIMIT + 1) as u64)
                .read_until(b'\n', &mut line)
            {
                Ok(0) | Err(_) => break,
                _ => {}
            }
            let complete = line.last() == Some(&b'\n');
            if complete {
                line.pop();
            }
            if line.len() > REQUEST_LIMIT {
                // Discard the rest without allocating or interpreting a partial UTF-8 action.
                let drained = reader.skip_until(b'\n');
                // No trustworthy correlation fields exist until a complete frame
                // has been decoded. The companion preflights its own request ID.
                mailbox.emit(json!({"op":"error","ok":false,"committed":false,"error_code":"RESOURCE_LIMIT","error":"Message is too large to send"}));
                if drained.is_err() {
                    break;
                }
                continue;
            }
            if !complete {
                break;
            }
            if let Ok(action) = serde_json::from_slice::<Value>(&line) {
                if action["op"] == "reopen_ack" {
                    // Missing generation is the shipped consumer's ACK. It is
                    // still tied to this particular mailbox and unpredictable nonce.
                    if action.get("ui_generation").is_none_or(Value::is_u64) {
                        mailbox.settle_reopen(
                            string(&action, "reopen_id"),
                            action["ui_generation"].as_u64(),
                        );
                    }
                    continue;
                }
                if let Err(error) = super::action::validate_request_id(&action) {
                    mailbox.emit(json!({"op":"error","ok":false,"committed":false,
                        "error_code":"INVALID_INPUT","error":error,"source_op":action["op"]}));
                    continue;
                }
                if action["op"] == "quit" {
                    match admit_quit(&service, &mailbox, ui_generation, &action) {
                        Ok(QuitAdmission::Legacy) => break,
                        Ok(QuitAdmission::AwaitDelivery) => continue,
                        Err(error) => {
                            mailbox.emit(json!({"op":"error","ok":false,"committed":false,
                                "source_op":"quit","request_id":action["request_id"],"error":error}));
                            continue;
                        }
                    }
                }
                if action["op"] == "hub_action" && action["action"] == "cancel_login" {
                    let result = cancel_companion_login(&service, ui_generation, &action, |hub| {
                        let mut sealed = false;
                        for (name, request, _) in &logins {
                            if name == hub && request.as_ref().is_some_and(|r| r.cancel()) {
                                sealed = true;
                            }
                        }
                        sealed
                    });
                    if result.is_err() || !action["request_id"].is_null() {
                        let mut frame = json!({"op":"settings","ok":true,"committed":false,
                            "source_op":"hub_action","request_id":action["request_id"],"hub":action["hub"]});
                        if let Err(error) = result {
                            let (code, detail) = crate::core::http_boundary::coded_error(&error);
                            frame["op"] = json!("error");
                            frame["ok"] = json!(false);
                            frame["error"] = json!(detail);
                            frame["error_code"] = json!(code);
                        }
                        super::companion_projection::correlate_receipt(
                            &mut frame,
                            &action,
                            action["hub"].as_str(),
                            Value::Null,
                        );
                        mailbox.emit(frame);
                    }
                    continue;
                }
                if let (true, Some(hub)) = (
                    interactive_login(&action),
                    action["hub"].as_str().filter(|hub| !hub.trim().is_empty()),
                ) {
                    for (_, _, worker) in
                        logins.extract_if(.., |(_, _, worker)| worker.is_finished())
                    {
                        let _ = worker.join();
                    }
                    // Reserve at ingress; duplicate requests don't start a worker
                    // or compete for the credential publication lock.
                    if logins.iter().any(|(name, pending, _)| {
                        name == hub && pending.as_ref().is_some_and(|r| r.coalesce(&action))
                    }) {
                        if !action["request_id"].is_null() {
                            mailbox.emit(json!({"op":"settings","ok":true,"committed":false,"coalesced":true,"hub":hub,
                                "request_id":action["request_id"],"source_op":action["op"]}));
                        }
                        continue;
                    }
                    let request = LoginRequest::capture(&config_path, hub, &action);
                    let pending = request.as_ref().ok().cloned();
                    let hub = hub.to_owned();
                    let service = Arc::clone(&service);
                    let receipt = json!({"op":"error","source_op":action["op"],"request_id":action["request_id"],"hub":hub});
                    match thread::Builder::new().spawn(move || {
                        let _ = dispatch_login(&service, &action, Some(ui_generation), request);
                    }) {
                        Ok(worker) => {
                            logins.push((hub, pending, worker));
                        }
                        Err(error) => {
                            let mut receipt = receipt;
                            receipt["error"] = json!(format!("Cannot start Hub sign-in: {error}"));
                            mailbox.emit(receipt);
                        }
                    }
                } else {
                    let bound = service
                        .lock()
                        .map_err(|_| "Daemon lock poisoned".to_owned())
                        .and_then(|s| {
                            s.check_action(Some(ui_generation))?;
                            s.validate_companion_action(&action)
                        });
                    if let Err(error) = bound {
                        let mut frame = json!({"op":"error","ok":false,"committed":false,"error":error,
                            "source_op":action["op"],"request_id":action["request_id"],"hub":action["hub"]});
                        super::companion_projection::correlate_receipt(
                            &mut frame,
                            &action,
                            action["hub"].as_str(),
                            action["expected_authority"].clone(),
                        );
                        mailbox.emit(frame);
                    } else if actions.try_send(action).is_err() {
                        break;
                    }
                }
            } else {
                mailbox.emit(json!({"op":"error","ok":false,"committed":false,"error_code":"INVALID_INPUT","error":"Invalid companion request"}));
            }
        }
        mailbox.close();
        if let Ok(mut s) = service.lock() {
            // An old reader must never clear demand belonging to its replacement.
            if s.companion
                .mailbox
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &mailbox))
            {
                s.disconnect_ui();
            }
        }
        wake_daemon();
        drop(actions);
        let _ = dispatcher.join();
        for (_, _, login) in logins {
            let _ = login.join();
        }
    });
    let Ok(reader) = reader else {
        child_mailbox.close();
        if let Ok(mut s) = service.lock() {
            if s.companion.generation == ui_generation {
                s.disconnect_ui();
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        let _ = writer.join();
        return None;
    };
    Some(UiChild {
        mailbox: child_mailbox,
        child,
        reader,
        writer,
    })
}
