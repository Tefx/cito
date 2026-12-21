use super::{
    http_actions::{dispatch_action, dispatch_login, interactive_login, LoginRequest},
    wake_daemon, DaemonService,
};
use crate::core::identity::string;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;

pub(super) const REQUEST_LIMIT: usize = 1_048_576;

// The daemon loop owns process creation. Reopen workers can expedite an existing
// retry and sleep on the service's actual mailbox predicate without holding it.
#[derive(Default)]
pub(super) struct UiLaunch {
    pub(super) requested: AtomicBool,
    pub(super) attached: std::sync::Condvar,
}

#[derive(Default)]
pub(super) struct UiMailbox {
    pub(super) pending: Mutex<std::collections::VecDeque<(Option<String>, Vec<u8>)>>,
    ready: std::sync::Condvar,
    reopens: Mutex<HashMap<String, mpsc::Sender<()>>>,
    pub(super) closed: AtomicBool,
}

impl UiMailbox {
    pub(super) fn emit(&self, frame: Value) -> bool {
        // Passive snapshots coalesce; correlated command results stay ordered.
        let key = if frame["request_id"].is_null()
            && string(&frame, "source_op").is_empty()
            && matches!(string(&frame, "op"), "state" | "settings" | "directory")
        {
            Some(format!(
                "{}:{}",
                string(&frame, "op"),
                string(&frame, "hub")
            ))
        } else {
            None
        };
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
        if self.closed.load(Ordering::SeqCst) {
            return false;
        }
        if let Some(key) = key.as_ref() {
            pending.retain(|(old, _)| old.as_ref() != Some(key));
        }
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
        pending.push_back((key, bytes));
        self.ready.notify_one();
        true
    }
    pub(super) fn next(&self) -> Option<Vec<u8>> {
        let mut pending = self.pending.lock().ok()?;
        loop {
            if self.closed.load(Ordering::SeqCst) {
                return None;
            }
            if let Some((_, bytes)) = pending.pop_front() {
                return Some(bytes);
            }
            pending = self.ready.wait(pending).ok()?;
        }
    }
    pub(super) fn reopen(&self, request_id: Option<&Value>, deadline: std::time::Instant) -> bool {
        let Ok(id) = crate::plugins::try_random_hex(16) else {
            return false;
        };
        let (tx, rx) = mpsc::channel();
        self.reopens.lock().unwrap().insert(id.clone(), tx);
        let mut frame = json!({"op":"reopen_ui", "reopen_id":id});
        if let Some(value) = request_id {
            frame["request_id"] = value.clone();
        }
        let handled = self.emit(frame)
            && rx
                .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                .is_ok();
        self.reopens.lock().unwrap().remove(&id);
        handled
    }

    pub(super) fn acknowledge_reopen(&self, id: &str) {
        if let Some(waiter) = self.reopens.lock().unwrap().remove(id) {
            let _ = waiter.send(());
        }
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

pub(super) struct UiChild {
    pub(super) mailbox: Arc<UiMailbox>,
    pub(super) child: Child,
    pub(super) reader: thread::JoinHandle<()>,
    pub(super) writer: thread::JoinHandle<()>,
}

pub(super) fn ui_launch_enabled() -> bool {
    std::env::var("CITO_DISABLE_UI").as_deref() != Ok("1")
        && (cfg!(target_os = "macos") || std::env::var_os("CITO_UI_BINARY").is_some())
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
    let writer = super::spawn_worker(move || {
        while let Some(bytes) = output_mailbox.next() {
            if input.write_all(&bytes).and_then(|_| input.flush()).is_err() {
                output_mailbox.close();
                wake_daemon();
                break;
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
        (s.ui_generation, s.config.config_path.clone())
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
                    mailbox.acknowledge_reopen(string(&action, "reopen_id"));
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
                            s.validate_ui_generation(Some(ui_generation))?;
                            if action["op"] == "quit" {
                                // EOF revokes ordinary queued actions. An admitted Quit is
                                // terminal even while the dispatcher is reading Settings.
                                super::request_shutdown();
                            }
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
                    } else if action["op"] == "quit" || actions.try_send(action).is_err() {
                        break;
                    }
                }
            } else {
                mailbox.emit(json!({"op":"error","ok":false,"committed":false,"error_code":"INVALID_INPUT","error":"Invalid companion request"}));
            }
        }
        if let Ok(mut s) = service.lock() {
            // An old reader must never clear demand belonging to its replacement.
            if s.ui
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
            if s.ui_generation == ui_generation {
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
