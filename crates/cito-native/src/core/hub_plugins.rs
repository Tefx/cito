//! Persistent, generic HumanChannel NDJSON subprocess transport.
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::{
    atomic::{AtomicU8, Ordering},
    mpsc, Arc, Mutex,
};
use std::thread;
use std::time::{Duration, Instant};

use super::plugins::{load_plugins_from_roots, plugin_command, PluginDescriptor};

pub fn discover(
    roots: &[(PathBuf, bool)],
    user_root: Option<&Path>,
) -> Result<Vec<PluginDescriptor>, String> {
    if let Some(state) = user_root.and_then(Path::parent) {
        super::plugins::cleanup_retired_companion(state)?;
    }
    let mut plugins =
        load_plugins_from_roots(roots, user_root, true, |plugin| plugin.channel.hub_scoped).plugins;
    plugins.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(plugins)
}

#[cfg(test)]
#[path = "../../tests/hub/hub_plugin_cases.rs"]
mod tests;

#[cfg(test)]
pub(super) fn test_descriptor(
    dir: &Path,
    id: &str,
    command: Vec<String>,
    mut manifest: Value,
) -> PluginDescriptor {
    manifest["id"] = json!(id);
    manifest["kind"] = json!("human-channel");
    if manifest["displayName"].is_null() {
        manifest["displayName"] = json!(id);
    }
    manifest["command"] = if command.is_empty() {
        json!(["./unused"])
    } else {
        json!(command)
    };
    let mut descriptor = super::plugins::parse_manifest(&dir.join(id), false, &manifest).unwrap();
    descriptor.plugin_dir = dir.to_path_buf();
    descriptor
}

type Pending = Arc<Mutex<HashMap<String, mpsc::SyncSender<Result<Value, RequestError>>>>>;
// Monotonic: either pipe can fail; only an intentional shutdown suppresses the exit wake.
const RUNNING: u8 = 0;
const DRAINING: u8 = 1;
const CANCELLING: u8 = 2;
const STOPPING: u8 = 3;
pub(super) const CHANNEL_RETRY_DELAY: Duration = Duration::from_secs(5);
const MAX_STDOUT_LINE_BYTES: usize = 8 * 1024 * 1024;

fn read_stdout_line(reader: &mut impl BufRead, line: &mut Vec<u8>) -> io::Result<usize> {
    // A WouldBlock retains the prefix. Allow one sentinel byte to distinguish
    // an oversized frame without reading the rest of it.
    let remaining = MAX_STDOUT_LINE_BYTES + 1 - line.len();
    let result = reader.take(remaining as u64).read_until(b'\n', line);
    if line.len() > MAX_STDOUT_LINE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Plugin frame exceeds 8 MiB",
        ));
    }
    result
}

#[derive(Clone, Debug)]
pub(super) enum RequestError {
    NotSent(String),
    Cancelled(String),
    EffectUnknown(String),
}

pub struct ChannelProcess {
    child: Mutex<Child>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    state: Arc<AtomicU8>,
    pending: Pending,
    reader: Mutex<Option<thread::JoinHandle<()>>>,
    shutdown_wake: Arc<crate::support::WakePipe>,
}
impl ChannelProcess {
    pub fn spawn(
        plugin: &PluginDescriptor,
        callback: Arc<dyn Fn(Value) -> Option<Value> + Send + Sync>,
    ) -> Result<Self, String> {
        let shutdown_wake = Arc::new(crate::support::WakePipe::new()?);
        let child = plugin_command(plugin)?
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .process_group(0)
            .spawn()
            .map_err(|e| format!("PLUGIN_EXEC_FAILED: {}: {e}", plugin.id))?;
        Self::attach(child, shutdown_wake, callback, thread::Builder::new())
    }
    fn attach(
        mut child: Child,
        shutdown_wake: Arc<crate::support::WakePipe>,
        callback: Arc<dyn Fn(Value) -> Option<Value> + Send + Sync>,
        builder: thread::Builder,
    ) -> Result<Self, String> {
        let (Some(input), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = crate::support::teardown_child_group(&mut child);
            return Err("PLUGIN_EXEC_FAILED: missing channel pipes".into());
        };
        for fd in [input.as_raw_fd(), stdout.as_raw_fd()] {
            // SAFETY: both pipes are exclusively owned here. Nonblocking I/O
            // lets the shared wake interrupt a stalled read or write.
            unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFL);
                if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                    let error = std::io::Error::last_os_error();
                    let _ = crate::support::teardown_child_group(&mut child);
                    return Err(error.to_string());
                }
            }
        }
        let stdin = Arc::new(Mutex::new(Some(input)));
        let exited = match crate::support::child_exit_fd(child.id()) {
            Ok(fd) => Some(fd),
            Err(_) if matches!(super::plugins::peek_plugin_exit(child.id()), Ok(Some(_))) => None,
            Err(error) => {
                let _ = crate::support::teardown_child_group(&mut child);
                return Err(error);
            }
        };
        let reader_wake = shutdown_wake.clone();
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let state = Arc::new(AtomicU8::new(if exited.is_some() {
            RUNNING
        } else {
            DRAINING
        }));
        let (si, p, reader_state) = (stdin.clone(), pending.clone(), state.clone());
        let started = Instant::now();
        let reader = builder.name("cito-channel".into()).spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = Vec::new();
            let mut drain = None;
            let mut partial_until = None;
            loop {
                match reader_state.load(Ordering::SeqCst) {
                    RUNNING => {}
                    DRAINING if drain.is_none() => {
                        // Snapshot queued bytes once: an inherited writer must not
                        // prolong the drain by keeping the pipe readable.
                        let mut queued = 0i32;
                        // SAFETY: stdout is still owned by reader and FIONREAD writes one int.
                        if unsafe {
                            libc::ioctl(reader.get_ref().as_raw_fd(), libc::FIONREAD, &mut queued)
                        } != 0
                        {
                            queued = 0;
                        }
                        drain = Some(reader.buffer().len() as u64 + queued.max(0) as u64);
                    }
                    DRAINING => {}
                    _ => break,
                }
                let read = if let Some(remaining) = &mut drain {
                    let mut queued = (&mut reader).take(*remaining);
                    let result = read_stdout_line(&mut queued, &mut line);
                    *remaining = queued.limit();
                    result
                } else {
                    read_stdout_line(&mut reader, &mut line)
                };
                match read {
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock && drain.is_none() => {
                        let mut fds = [
                            libc::pollfd {
                                fd: reader.get_ref().as_raw_fd(),
                                events: libc::POLLIN,
                                revents: 0,
                            },
                            libc::pollfd {
                                fd: reader_wake.read_fd(),
                                events: libc::POLLIN,
                                revents: 0,
                            },
                            libc::pollfd {
                                fd: exited.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                                events: libc::POLLIN,
                                revents: 0,
                            },
                        ];
                        if !line.is_empty() { partial_until.get_or_insert_with(|| Instant::now() + Duration::from_secs(2)); }
                        if partial_until.is_some_and(|end| Instant::now() >= end) || !matches!(crate::support::poll_until(&mut fds, partial_until), Ok(true)) {
                            break;
                        }
                        if fds[2].revents != 0 {
                            reader_state.fetch_max(DRAINING, Ordering::SeqCst);
                        }
                        continue;
                    }
                    Ok(_) if line.ends_with(b"\n") => {}
                    Ok(_) | Err(_) => break,
                }
                partial_until = None;
                let parsed = serde_json::from_slice::<Value>(&line);
                line.clear();
                let Ok(frame) = parsed else {
                    continue;
                };
                if frame["op"] == "rpc_result" {
                    if let Some(id) = frame["req_id"].as_str() {
                        if let Ok(mut map) = p.lock() {
                            if let Some(tx) = map.remove(id) {
                                let _ = tx.send(Ok(frame));
                            }
                        }
                    }
                } else if reader_state.load(Ordering::SeqCst) < CANCELLING {
                    if let Some(reply) = callback(frame) {
                        if reader_state.load(Ordering::SeqCst) == RUNNING
                            && send_line(&si, &reply, &reader_wake, &reader_state).is_err()
                        {
                            reader_state.fetch_max(DRAINING, Ordering::SeqCst);
                        }
                    }
                }
            }
            let unexpected_exit = reader_state.fetch_max(DRAINING, Ordering::SeqCst) < CANCELLING;
            // On intentional cancellation the shutdown writer owns stdin and
            // pending request settlement; the reader can wake before either.
            if unexpected_exit {
                if let Ok(mut si) = si.lock() {
                    si.take();
                }
                settle_pending(&p, RequestError::EffectUnknown("PLUGIN_EXEC_FAILED: Plugin subprocess exited".into()));
                // Preserve the supervisor's failed-process retry interval if the
                // replacement itself exits immediately. Long-lived exits wake it now.
                let retry = CHANNEL_RETRY_DELAY.saturating_sub(started.elapsed());
                callback(
                    json!({"op":"process_exit","error":"Plugin subprocess exited","retry_ms":retry.as_millis() as u64}),
                );
            }
        }).map_err(|e| {
            let _ = crate::support::teardown_child_group(&mut child);
            format!("PLUGIN_EXEC_FAILED: Cannot start channel reader: {e}")
        })?;
        Ok(Self {
            child: Mutex::new(child),
            stdin,
            state,
            pending,
            reader: Mutex::new(Some(reader)),
            shutdown_wake,
        })
    }
    pub fn alive(&self) -> bool {
        self.state.load(Ordering::SeqCst) == RUNNING
            && self
                .child
                .lock()
                .is_ok_and(|child| super::plugins::peek_plugin_exit(child.id()) == Ok(None))
    }
    pub fn send(&self, value: &Value) -> Result<(), String> {
        self.send_tracked(value).map_err(|(_, error)| error)
    }
    /// The boolean records whether any bytes reached the child pipe.
    pub(super) fn send_tracked(&self, value: &Value) -> Result<(), (bool, String)> {
        if !self.alive() {
            return Err((false, "PLUGIN_EXEC_FAILED: Plugin subprocess exited".into()));
        }
        send_line(&self.stdin, value, &self.shutdown_wake, &self.state)
    }
    pub fn request(&self, value: Value) -> Result<Value, String> {
        self.request_after_send(value, || {})
            .map_err(|error| match error {
                RequestError::NotSent(error)
                | RequestError::Cancelled(error)
                | RequestError::EffectUnknown(error) => error,
            })
    }
    pub(super) fn request_after_send(
        &self,
        mut value: Value,
        after_send: impl FnOnce(),
    ) -> Result<Value, RequestError> {
        let id = crate::support::try_random_hex(16).map_err(RequestError::NotSent)?;
        value["req_id"] = json!(id);
        let (tx, rx) = mpsc::sync_channel(1);
        {
            let mut pending = self
                .pending
                .lock()
                .map_err(|_| RequestError::NotSent("Plugin pending lock poisoned".into()))?;
            if self.state.load(Ordering::SeqCst) != RUNNING {
                return Err(RequestError::NotSent(
                    "PLUGIN_EXEC_FAILED: Plugin subprocess exited".into(),
                ));
            }
            pending.insert(id.clone(), tx);
        }
        if let Err((started, error)) = self.send_tracked(&value) {
            if let Ok(mut p) = self.pending.lock() {
                p.remove(&id);
            }
            return Err(if started {
                RequestError::EffectUnknown(error)
            } else {
                RequestError::NotSent(error)
            });
        }
        after_send();
        // The reader or shutdown owns pending-map cleanup after submission.
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(result) => result,
            Err(error) => {
                let message = match error {
                    mpsc::RecvTimeoutError::Timeout => {
                        "PLUGIN_EXEC_FAILED: plugin request timed out"
                    }
                    mpsc::RecvTimeoutError::Disconnected => {
                        "PLUGIN_EXEC_FAILED: Plugin subprocess exited"
                    }
                };
                // Fence reuse before teardown. A timed-out child can still be
                // alive, and other submitted requests have lost their receipts too.
                let error = RequestError::EffectUnknown(message.into());
                self.interrupt_requests(error.clone());
                self.shutdown();
                Err(error)
            }
        }
    }
    pub(super) fn has_pending_requests(&self) -> bool {
        self.pending.lock().is_ok_and(|p| !p.is_empty())
    }
    pub(super) fn cancel_requests(&self) {
        self.interrupt_requests(RequestError::Cancelled(
            "UNAVAILABLE: Channel process is stopping".into(),
        ));
    }
    fn interrupt_requests(&self, error: RequestError) {
        self.state.fetch_max(CANCELLING, Ordering::SeqCst);
        self.shutdown_wake.notify();
        settle_pending(&self.pending, error);
    }
    pub fn shutdown(&self) {
        let Ok(mut reader) = self.reader.lock() else {
            return;
        };
        if reader.is_none() {
            return;
        }
        let exited = self
            .child
            .lock()
            .is_ok_and(|child| matches!(super::plugins::peek_plugin_exit(child.id()), Ok(Some(_))));
        // A replacement can observe OS exit before the reader settles its
        // receipts. Let the reader drain before reaping or fencing delivery.
        let draining = exited && self.state.fetch_max(DRAINING, Ordering::SeqCst) < CANCELLING;
        if !draining {
            let previous = self.state.swap(STOPPING, Ordering::SeqCst);
            self.cancel_requests();
            // Best-effort atomic shutdown frame; never wait for pipe space on teardown.
            if let Ok(mut stdin) = self.stdin.lock() {
                if let Some(mut input) = stdin
                    .take()
                    .filter(|_| matches!(previous, RUNNING | CANCELLING))
                {
                    let _ = input.write(b"{\"op\":\"shutdown\"}\n");
                }
            }
        }
        self.shutdown_wake.notify();
        // No cursor, pairing, or delivery callback may outlive a stopped process.
        // Callers release the process registry and database locks before shutdown.
        if let Some(handle) = reader.take() {
            if handle.thread().id() != thread::current().id() {
                let _ = handle.join();
            }
        }
        if let Ok(mut child) = self.child.lock() {
            // waitid also recognizes an exited child after its kqueue exit event
            // has passed. ECHILD prevents signaling after an external reap.
            if !exited {
                let _ = crate::support::wait_child_exit(&child, Duration::from_millis(200));
            }
            if super::plugins::peek_plugin_exit(child.id()).is_ok() {
                let _ = crate::support::teardown_child_group(&mut child);
            }
        }
    }
}
#[cfg(all(test, target_pointer_width = "64"))]
#[test]
fn reader_spawn_failure_reaps_the_already_started_child() {
    let wake = Arc::new(crate::support::WakePipe::new().unwrap());
    let child = std::process::Command::new("/bin/sh")
        .args(["-c", "exec sleep 30"])
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = child.id();
    // An unaddressable stack fails this pthread_create without changing any
    // process-wide resource limit or disturbing concurrent tests.
    let result = ChannelProcess::attach(
        child,
        wake,
        Arc::new(|_| None),
        thread::Builder::new().stack_size(1usize << 60),
    );
    assert!(result.is_err_and(|e| e.contains("Cannot start channel reader")));
    assert!(super::plugins::peek_plugin_exit(pid).is_err());
}
impl Drop for ChannelProcess {
    fn drop(&mut self) {
        self.shutdown();
    }
}
fn settle_pending(pending: &Pending, error: RequestError) {
    if let Ok(mut pending) = pending.lock() {
        for (_, tx) in pending.drain() {
            let _ = tx.send(Err(error.clone()));
        }
    }
}

fn send_line(
    stdin: &Mutex<Option<ChildStdin>>,
    value: &Value,
    wake: &crate::support::WakePipe,
    state: &AtomicU8,
) -> Result<(), (bool, String)> {
    let mut offset = 0;
    let mut guard = stdin
        .lock()
        .map_err(|_| (false, "Plugin stdin lock poisoned".to_string()))?;
    let result = (|| -> Result<(), String> {
        let stdin = guard
            .as_mut()
            .ok_or("PLUGIN_EXEC_FAILED: Plugin subprocess exited")?;
        let mut bytes = serde_json::to_vec(value).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        let until = Instant::now() + Duration::from_secs(2);
        while offset < bytes.len() {
            if state.load(Ordering::Acquire) != RUNNING {
                return Err("UNAVAILABLE: Channel process is stopping".into());
            }
            if Instant::now() >= until {
                return Err("PLUGIN_EXEC_FAILED: channel input timed out".into());
            }
            match stdin.write(&bytes[offset..]) {
                Ok(0) => return Err("PLUGIN_EXEC_FAILED: closed stdin".into()),
                Ok(n) => offset += n,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    crate::support::poll_until(
                        &mut [
                            libc::pollfd {
                                fd: stdin.as_raw_fd(),
                                events: libc::POLLOUT,
                                revents: 0,
                            },
                            libc::pollfd {
                                fd: wake.read_fd(),
                                events: libc::POLLIN,
                                revents: 0,
                            },
                        ],
                        Some(until),
                    )?;
                }
                Err(e) => return Err(format!("PLUGIN_EXEC_FAILED: {e}")),
            }
        }
        stdin
            .flush()
            .map_err(|e| format!("PLUGIN_EXEC_FAILED: {e}"))
    })();
    result.map_err(|e| {
        // Retire a partial frame before releasing the writer lock. A sibling must
        // never append its request (or even a shutdown newline) to this prefix.
        guard.take();
        state.fetch_max(DRAINING, Ordering::SeqCst);
        wake.notify();
        (offset != 0, e)
    })
}
