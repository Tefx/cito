use super::{alive, poll_until, process_command, state, Result};
use serde_json::{json, Value};
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

pub fn error(code: &str, message: impl ToString) -> Value {
    json!({"ok":false,"error_code":code,"message":message.to_string()})
}
pub fn try_emit(v: &Value) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{v}")?;
    out.flush()
}

pub fn emit(v: &Value) {
    let _ = try_emit(v);
}
/// Read one JSON request. Clean EOF between frames returns `None`; EOF in a
/// nonempty frame is an error even if its bytes happen to form valid JSON.
pub fn read_stdin_frame(reader: &mut impl BufRead) -> io::Result<Option<Value>> {
    let mut frame = Vec::new();
    if reader.read_until(b'\n', &mut frame)? == 0 {
        return Ok(None);
    }
    if frame.pop() != Some(b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "Plugin input closed before newline",
        ));
    }
    serde_json::from_slice(&frame)
        .map(Some)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

pub fn one_shot(handler: fn(&Value) -> Result<Value>) {
    let result = read_stdin_frame(&mut io::stdin().lock())
        .map_err(|e| e.to_string())
        .and_then(|frame| frame.ok_or_else(|| "Missing plugin request".into()))
        .and_then(|request| handler(&request));
    emit(&result.unwrap_or_else(|e| error("PLUGIN_EXEC_FAILED", e)));
}

fn socket_io_error(error: std::io::Error) -> String {
    if matches!(
        error.kind(),
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
    ) {
        "Socket request timed out".into()
    } else {
        error.to_string()
    }
}

fn socket_identity(path: &Path) -> Option<(u64, u64, i64, i64)> {
    fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.file_type().is_socket())
        .map(|m| (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()))
}

// Lock the directory, not the replaceable socket. Hold only for the local
// pathname operations; a slow endpoint must not block other bridge starts.
fn socket_directory_lock(path: &Path) -> std::io::Result<fs::File> {
    let dir = fs::File::open(path.parent().unwrap_or(Path::new(".")))?;
    dir.lock()?;
    Ok(dir)
}

/// Stop only the listener this process published. A successor may already
/// own the same pathname by the time a shutdown handler runs.
pub fn remove_owned_bridge(path: &Path, inode: (u64, u64)) {
    if let Ok(_lock) = socket_directory_lock(path) {
        if socket_identity(path).is_some_and(|(dev, ino, _, _)| (dev, ino) == inode) {
            let _ = fs::remove_file(path);
        }
    }
}

// Call under the directory lock. Inodes and even ctime can be reused between probes.
fn socket_refuses_connect(path: &Path) -> bool {
    let mut refused = false;
    let _ = connect_unix_socket_inner(path, None, |kind| {
        refused = kind == io::ErrorKind::ConnectionRefused
    });
    #[cfg(target_os = "macos")]
    if refused {
        // Darwin also refuses a stream connect when the listening queue is full.
        // A datagram connect to a live stream fails on type before considering
        // the backlog (EPROTOTYPE); an abandoned vnode still returns ECONNREFUSED.
        refused = std::os::unix::net::UnixDatagram::unbound()
            .and_then(|socket| {
                socket.set_nonblocking(true)?;
                socket.connect(path)
            })
            .is_err_and(|error| error.kind() == io::ErrorKind::ConnectionRefused);
    }
    refused
}

pub fn bind_bridge(path: &Path) -> Result<UnixListener> {
    let diagnostic = |error: io::Error| {
        format!(
            "{error} (kind={:?}, errno={:?})",
            error.kind(),
            error.raw_os_error()
        )
    };
    let _lock = socket_directory_lock(path).map_err(diagnostic)?;
    match UnixListener::bind(path) {
        Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
            let Some(original) = socket_identity(path) else {
                return Err(diagnostic(e));
            };
            if !socket_refuses_connect(path) || socket_identity(path) != Some(original) {
                return Err(format!(
                    "An existing endpoint already owns the socket: {}",
                    diagnostic(e)
                ));
            }
            fs::remove_file(path).map_err(diagnostic)?;
            UnixListener::bind(path).map_err(diagnostic)
        }
        result => result.map_err(diagnostic),
    }
}

/// Share bridge-clear settlement while each plugin supplies its process identity policy.
pub fn update_badge(
    req: &Value,
    path: &Path,
    pid: u32,
    session: &str,
    matches: impl Fn(&str) -> bool,
) -> Result<Value> {
    let clearing = req["badge"].is_null();
    let original = clearing.then(|| socket_identity(path)).flatten();
    if clearing && original.is_none() && !path.exists() {
        return Ok(json!({"ok":true}));
    }
    let mut frame = json!({"op":"status","session_id":session,"badge":req["badge"]});
    if let Some(count) = req.get("unread_count") {
        frame["unread_count"] = count.clone();
    }
    let mut refused = false;
    match socket_call_observe_connect(path, &frame, |kind| {
        refused = kind == std::io::ErrorKind::ConnectionRefused;
    }) {
        Ok(reply) if clearing && reply["error"] == "SESSION_MISMATCH" => Ok(json!({"ok":true})),
        Err(_) if clearing && !process_command(pid).is_ok_and(|command| matches(&command)) => {
            // Neither a lost reply nor a replacement at the same name proves a stale socket.
            if refused && original.is_some() {
                if let Ok(_lock) = socket_directory_lock(path) {
                    if socket_refuses_connect(path) && original == socket_identity(path) {
                        let _ = fs::remove_file(path);
                    }
                }
            }
            Ok(json!({"ok":true}))
        }
        reply => reply,
    }
}

pub fn live_bridge(req: &Value, harness: &str, pid: u32) -> bool {
    let path = state(req).join(format!("sockets/{harness}-pid-{pid}.sock"));
    path.exists()
        && socket_call(&path, &json!({"op":"ping"})).is_ok_and(|reply| reply["ok"] == true)
}
pub fn socket_call(path: &Path, req: &Value) -> Result<Value> {
    socket_call_observe_connect(path, req, |_| {})
}

/// Report connect failures separately from protocol failures or timeouts after connecting.
pub fn socket_call_observe_connect(
    path: &Path,
    req: &Value,
    connect_failed: impl FnMut(std::io::ErrorKind),
) -> Result<Value> {
    socket_call_observe_connect_with_timeout(path, req, Duration::from_millis(750), connect_failed)
}

/// Connect a nonblocking Unix stream without assuming a wire protocol.
/// Only a connect syscall or SO_ERROR failure notifies `connect_failed`.
pub fn connect_unix_socket(
    path: &Path,
    deadline: Instant,
    connect_failed: impl FnMut(io::ErrorKind),
) -> io::Result<UnixStream> {
    connect_unix_socket_inner(path, Some(deadline), connect_failed)
}

// A missing deadline is an immediate probe, never a wait for a busy listener.
fn connect_unix_socket_inner(
    path: &Path,
    deadline: Option<Instant>,
    mut connect_failed: impl FnMut(io::ErrorKind),
) -> io::Result<UnixStream> {
    use std::os::fd::FromRawFd;
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: sockaddr_un contains only integer fields. Reserve the trailing NUL.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let bytes = path.as_os_str().as_bytes();
    if bytes.is_empty() || bytes.contains(&0) || bytes.len() >= addr.sun_path.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid Unix socket path",
        ));
    }
    addr.sun_family = libc::AF_UNIX as _;
    for (dst, &src) in addr.sun_path.iter_mut().zip(bytes) {
        *dst = src as _;
    }
    let len =
        (std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1) as libc::socklen_t;
    #[cfg(target_os = "macos")]
    {
        addr.sun_len = len as _;
    }
    // SAFETY: a successful socket call returns a new owned descriptor. Transfer
    // it immediately to UnixStream so every early return closes it.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let s = unsafe { UnixStream::from_raw_fd(fd) };
    // SAFETY: fd is live until s drops. No inherited connection is needed.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    s.set_nonblocking(true)?;
    if deadline.is_some_and(|at| super::remaining_budget(at).is_none()) {
        return Err(io::ErrorKind::TimedOut.into());
    }
    // SAFETY: addr holds len initialized bytes and a terminated pathname.
    if unsafe { libc::connect(fd, (&addr as *const libc::sockaddr_un).cast(), len) } < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINPROGRESS) {
            connect_failed(error.kind());
            return Err(error);
        }
        let Some(deadline) = deadline else {
            return Err(error);
        };
        wait_socket_ready(fd, libc::POLLOUT, deadline)?;
        if super::remaining_budget(deadline).is_none() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if let Some(error) = s.take_error()? {
            connect_failed(error.kind());
            return Err(error);
        }
    }
    Ok(s)
}

/// Report connect failures while sharing one budget across connect, write, and reply.
pub fn socket_call_observe_connect_with_timeout(
    path: &Path,
    req: &Value,
    timeout: Duration,
    connect_failed: impl FnMut(std::io::ErrorKind),
) -> Result<Value> {
    let deadline = Instant::now() + timeout;
    let mut s = connect_unix_socket(path, deadline, connect_failed).map_err(socket_io_error)?;
    let mut frame = serde_json::to_vec(req).map_err(|e| e.to_string())?;
    frame.push(b'\n');
    let mut rest = frame.as_slice();
    while !rest.is_empty() {
        wait_socket_ready(s.as_raw_fd(), libc::POLLOUT, deadline).map_err(socket_io_error)?;
        match s.write(rest) {
            Ok(0) => return Err("Socket closed before write".into()),
            Ok(n) => rest = &rest[n..],
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                ) =>
            {
                continue
            }
            Err(e) => return Err(socket_io_error(e)),
        }
    }
    drop(frame);
    read_bridge_frame(&mut s, deadline)
}

fn wait_socket_ready(
    fd: std::os::fd::RawFd,
    events: libc::c_short,
    deadline: Instant,
) -> io::Result<()> {
    if super::remaining_budget(deadline).is_none()
        || !poll_until(
            &mut [libc::pollfd {
                fd,
                events,
                revents: 0,
            }],
            Some(deadline),
        )
        .map_err(io::Error::other)?
    {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Ok(())
}

/// Read a single newline-terminated JSON frame from a nonblocking bridge stream.
pub fn read_bridge_frame(stream: &mut UnixStream, deadline: Instant) -> Result<Value> {
    const FRAME_LIMIT: usize = 4 * 1024 * 1024;
    let mut frame = Vec::new();
    let mut chunk = [0; 8192];
    while frame.len() < FRAME_LIMIT {
        // A hangup can accompany readable data; let read drain it before declaring EOF.
        wait_socket_ready(stream.as_raw_fd(), libc::POLLIN, deadline).map_err(socket_io_error)?;
        let cap = chunk.len().min(FRAME_LIMIT - frame.len());
        match stream.read(&mut chunk[..cap]) {
            Ok(0) => return Err("Socket closed before newline".into()),
            Ok(n) => {
                if let Some(end) = chunk[..n].iter().position(|&b| b == b'\n') {
                    frame.extend_from_slice(&chunk[..end]);
                    let object = serde_json::from_slice(&frame).map_err(|e| e.to_string())?;
                    return Ok(Value::Object(object));
                }
                frame.extend_from_slice(&chunk[..n]);
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                ) =>
            {
                continue
            }
            Err(e) => return Err(socket_io_error(e)),
        }
    }
    Err("Socket frame exceeds 4 MiB".into())
}
// Inspect sibling bridges with at most eight workers sharing a dynamic queue.
// Return completed results in PID order within the provider's discovery budget;
// unfinished socket calls may finish independently, but cannot hold up siblings.
pub fn inspect_socket_endpoints<T: Send + 'static>(
    req: &Value,
    prefix: &str,
    inspect: impl Fn(u32, &Path) -> Option<T> + Send + Sync + 'static,
) -> Result<Vec<(u32, T)>> {
    use std::hash::{BuildHasher, RandomState};
    use std::sync::LazyLock;
    // Discovery also runs in short-lived CLI processes. Randomize the initial
    // position across processes and rotate subsequent scans in the same one.
    static CURSOR: LazyLock<AtomicUsize> =
        LazyLock::new(|| AtomicUsize::new(RandomState::new().hash_one(()) as usize));
    inspect_socket_endpoints_rotating(req, prefix, inspect, &CURSOR, Duration::from_millis(1100))
}

fn inspect_socket_endpoints_rotating<T: Send + 'static>(
    req: &Value,
    prefix: &str,
    inspect: impl Fn(u32, &Path) -> Option<T> + Send + Sync + 'static,
    cursor: &AtomicUsize,
    budget: Duration,
) -> Result<Vec<(u32, T)>> {
    use std::sync::{mpsc, Arc};
    let deadline = Instant::now() + budget;
    let entries = match fs::read_dir(state(req).join("sockets")) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    let mut endpoints = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        if let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_prefix(prefix))
            .and_then(|name| name.strip_suffix(".sock"))
            .and_then(|pid| pid.parse::<u32>().ok())
        {
            endpoints.push((pid, entry.path()));
        }
    }
    if endpoints.is_empty() {
        return Ok(Vec::new());
    }
    endpoints.sort_by_key(|(pid, _)| *pid);
    let start = cursor.fetch_add(1, Ordering::Relaxed) % endpoints.len();
    endpoints.rotate_left(start);
    let endpoints = Arc::new(endpoints);
    let next = Arc::new(AtomicUsize::new(0));
    let inspect = Arc::new(inspect);
    let (tx, rx) = mpsc::channel();
    for _ in 0..endpoints.len().min(8) {
        let endpoints = endpoints.clone();
        let next = next.clone();
        let inspect = inspect.clone();
        let tx = tx.clone();
        std::thread::Builder::new()
            .name("endpoint-inspection".into())
            .spawn(move || {
                while Instant::now() < deadline {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some((pid, path)) = endpoints.get(index) else {
                        break;
                    };
                    let result = inspect(*pid, path);
                    if Instant::now() >= deadline || tx.send((*pid, result)).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| format!("Cannot start endpoint inspection worker: {e}"))?;
    }
    drop(tx);
    let mut results = Vec::new();
    while let Ok((pid, value)) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
    {
        if let Some(value) = value {
            results.push((pid, value));
        }
        if Instant::now() >= deadline {
            break;
        }
    }
    results.sort_by_key(|(pid, _)| *pid);
    Ok(results)
}

/// Only a live, timed-out endpoint admits a caller-validated cached response.
pub fn socket_response_or_cached(
    response: Result<Value>,
    pid: u32,
    cached: impl FnOnce() -> Result<Value>,
) -> Result<Value> {
    match response {
        Err(error) if error == "Socket request timed out" && alive(pid) => cached(),
        other => other,
    }
}

// Persistent plugins keep stdin independent of blocking network work. EOF kills all owned threads.
pub fn stdin_events<T: Send + 'static>(tx: std::sync::mpsc::Sender<T>, wrap: fn(Value) -> T) {
    std::thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        loop {
            match read_stdin_frame(&mut stdin) {
                Ok(Some(value)) => {
                    if tx.send(wrap(value)).is_err() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    eprintln!("Invalid plugin request: {error}");
                    if error.kind() != io::ErrorKind::InvalidData {
                        break;
                    }
                }
            }
        }
        std::process::exit(0);
    });
}

/// Extract a bounded protocol diagnostic without exposing the JSON envelope.
pub fn response_diagnostic(response: &Value, fallback: &str) -> String {
    let error = &response["error"];
    let code = response["error_code"]
        .as_str()
        .or_else(|| error["code"].as_str())
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 64
                && s.bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        });
    let message = response["message"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| error.as_str())
        .or_else(|| error["message"].as_str())
        .unwrap_or(fallback);
    let message = bounded_diagnostic(message, fallback);
    code.map(|c| format!("{c}: {message}")).unwrap_or(message)
}
pub fn bounded_diagnostic(message: &str, fallback: &str) -> String {
    let message = message.trim();
    if message.starts_with('{') || message.starts_with('[') {
        return fallback.into();
    }
    let text: String = message
        .chars()
        .filter(|c| !c.is_control() || c.is_whitespace())
        .take(512)
        .collect();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        fallback.into()
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn badge_cleanup_never_unlinks_a_replacement_socket() {
        use std::os::unix::net::UnixListener;
        let path = std::path::PathBuf::from("/tmp").join(super::super::random_uuid_v4());
        drop(UnixListener::bind(&path).unwrap());
        let replacement = std::cell::OnceCell::new();
        let result = update_badge(&json!({}), &path, std::process::id(), "session", |_| {
            fs::remove_file(&path).unwrap();
            replacement.set(UnixListener::bind(&path).unwrap()).unwrap();
            false
        });
        assert_eq!(result.unwrap()["ok"], true);
        assert!(UnixStream::connect(&path).is_ok());
        drop(replacement);
        update_badge(&json!({}), &path, std::process::id(), "session", |_| false).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn stdin_rejects_final_frame_without_a_newline() {
        for partial in ["{\"op\":\"approve\"}", "{\"op\":", " "] {
            let (mut producer, consumer) = UnixStream::pair().unwrap();
            let first = json!({"op":"status"});
            writeln!(producer, "{first}").unwrap();
            producer.write_all(partial.as_bytes()).unwrap();
            drop(producer);
            let mut reader = io::BufReader::new(consumer);
            assert_eq!(read_stdin_frame(&mut reader).unwrap(), Some(first));
            assert_eq!(
                read_stdin_frame(&mut reader).unwrap_err().kind(),
                io::ErrorKind::UnexpectedEof
            );
            assert_eq!(read_stdin_frame(&mut reader).unwrap(), None);
        }
        let mut input = &b"{oops}\n{}\r\n"[..];
        assert_eq!(
            read_stdin_frame(&mut input).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(read_stdin_frame(&mut input).unwrap(), Some(json!({})));
        assert_eq!(read_stdin_frame(&mut input).unwrap(), None);
    }

    #[test]
    fn bridge_requires_an_object_before_mutating_endpoint_fields() {
        for frame in [
            json!(null),
            json!(42),
            json!(false),
            json!("text"),
            json!([]),
            json!({"ok":true}),
        ] {
            let (mut client, mut server) = UnixStream::pair().unwrap();
            client.set_nonblocking(true).unwrap();
            writeln!(server, "{frame}").unwrap();
            let reply = read_bridge_frame(&mut client, Instant::now() + Duration::from_secs(1));
            assert_eq!(reply.is_ok(), frame.is_object());
        }
    }

    #[test]
    fn structured_diagnostics_bound_envelopes_and_control_characters() {
        assert_eq!(
            response_diagnostic(
                &json!({"ok":false,"error_code":"OFFLINE","message":"Retry\n later"}),
                "Failed"
            ),
            "OFFLINE: Retry later"
        );
        assert_eq!(
            response_diagnostic(
                &json!({"error":{"code":"UNAVAILABLE","message":"Unavailable"}}),
                "Failed"
            ),
            "UNAVAILABLE: Unavailable"
        );
        assert_eq!(
            response_diagnostic(&json!({"error":{"unexpected":[1,2]}}), "Failed"),
            "Failed"
        );
        assert_eq!(bounded_diagnostic(&"x".repeat(10000), "Failed").len(), 512);
    }

    #[test]
    fn endpoint_scan_rotates_past_a_saturated_low_pid_batch() {
        use std::sync::{Arc, Condvar, Mutex};
        let root = Path::new("/tmp").join(super::super::random_uuid_v4());
        fs::create_dir_all(root.join("sockets")).unwrap();
        let _listeners: Vec<_> = (1..=9)
            .map(|pid| {
                UnixListener::bind(root.join(format!("sockets/fixture-{pid}.sock"))).unwrap()
            })
            .collect();
        let req = json!({"state_dir":root});
        let cursor = AtomicUsize::new(0);
        let run_scan = || {
            let gate = Arc::new((Mutex::new(false), Condvar::new()));
            let wait = Arc::clone(&gate);
            let (finished_tx, finished_rx) = std::sync::mpsc::channel::<()>();
            let results = inspect_socket_endpoints_rotating(
                &req,
                "fixture-",
                move |pid, path| {
                    let _worker_lifetime = &finished_tx;
                    let _stream = UnixStream::connect(path).unwrap();
                    if pid <= 8 {
                        let _guard = wait
                            .1
                            .wait_timeout_while(
                                wait.0.lock().unwrap(),
                                Duration::from_secs(2),
                                |released| !*released,
                            )
                            .unwrap();
                    }
                    Some(pid)
                },
                &cursor,
                Duration::from_millis(150),
            );
            *gate.0.lock().unwrap() = true;
            gate.1.notify_all();
            assert_eq!(
                finished_rx.recv_timeout(Duration::from_secs(3)),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
            );
            results.unwrap()
        };
        assert!(run_scan().is_empty());
        assert_eq!(run_scan(), vec![(9, 9)]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn endpoint_inspection_budget_preserves_healthy_siblings_in_pid_order() {
        use std::sync::{mpsc, Arc, Condvar, Mutex};
        use std::time::Instant;
        let root = std::env::temp_dir().join(format!(
            "cito-endpoints-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("sockets")).unwrap();
        for pid in (1..=9).rev() {
            fs::write(root.join(format!("sockets/fixture-{pid}.sock")), "").unwrap();
        }
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let blocked = gate.clone();
        let (finished_tx, finished_rx) = mpsc::channel();
        let started = Instant::now();
        let result = inspect_socket_endpoints(
            &json!({"env":{"CITO_STATE_DIR":root}}),
            "fixture-",
            move |pid, _| {
                if pid <= 3 {
                    let (lock, wake) = &*blocked;
                    let _guard = wake
                        .wait_timeout_while(
                            lock.lock().unwrap(),
                            Duration::from_secs(2),
                            |released| !*released,
                        )
                        .unwrap();
                    finished_tx.send(()).unwrap();
                }
                Some(json!(pid))
            },
        );
        let elapsed = started.elapsed();
        // Release and observe every pending callback before assertions or cleanup.
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        for _ in 0..3 {
            finished_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        }
        fs::remove_dir_all(root).unwrap();
        assert!(elapsed < Duration::from_millis(1500), "{elapsed:?}");
        assert_eq!(
            result.unwrap(),
            (4..=9).map(|pid| (pid, json!(pid))).collect::<Vec<_>>()
        );
    }
}
