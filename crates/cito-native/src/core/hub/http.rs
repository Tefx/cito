//! HTTP/SSE serving and listener lifetime for the shared engine.
use super::*;
use crate::core::{
    config::advertised_name,
    http_boundary::{DeadlineStream, ErrorCode, RequestHead},
    login::CITO_CARD_STYLE,
};
use std::io::{BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;

pub(super) const MAX_RPC_WORKERS: usize = 256;
const MAX_SSE_WORKERS: usize = 256;
const MAX_HEALTH_WORKERS: usize = 4;

enum RequestLane {
    Rpc,
    HealthOnly,
}

impl RequestLane {
    fn header_timeout(&self) -> Duration {
        match self {
            Self::Rpc => Duration::from_secs(10),
            Self::HealthOnly => Duration::from_secs(1),
        }
    }
}
type SseWorkers = Arc<Mutex<Vec<JoinHandle<()>>>>;

struct ConnectionSlot {
    id: u64,
    sockets: Arc<Mutex<HashMap<u64, TcpStream>>>,
}
impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        if let Ok(mut sockets) = self.sockets.lock() {
            sockets.remove(&self.id);
        }
    }
}

fn reap_finished(workers: &mut Vec<JoinHandle<()>>) {
    for i in (0..workers.len()).rev() {
        if workers[i].is_finished() {
            let _ = workers.swap_remove(i).join();
        }
    }
}

/// Stopping the listener never closes its shared engine.
pub struct HubServer {
    pub address: SocketAddr,
    listener: std::sync::Weak<TcpListener>,
    running: Arc<AtomicBool>,
    pub(super) wake: Arc<crate::support::WakePipe>,
    sockets: Arc<Mutex<HashMap<u64, TcpStream>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}
struct ListenerLifetime(Arc<AtomicBool>, Arc<crate::support::WakePipe>);
impl Drop for ListenerLifetime {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
        self.1.notify();
    }
}
impl HubServer {
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }
    pub(super) fn wait_for_stop(&self, requested: &AtomicBool) -> Result<(), String> {
        while !requested.load(Ordering::SeqCst) {
            if !self.is_running() {
                return Err("Hub listener stopped unexpectedly".into());
            }
            crate::support::poll_until(
                &mut [libc::pollfd {
                    fd: self.wake.read_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                }],
                None,
            )?;
        }
        Ok(())
    }
    pub fn shutdown(&self) {
        self.running.store(false, Ordering::Release);
        self.wake.notify();
        if let Ok(sockets) = self.sockets.lock() {
            for socket in sockets.values() {
                let _ = socket.shutdown(Shutdown::Both);
            }
        }
        if let Ok(mut thread) = self.thread.lock() {
            if let Some(thread) = thread.take() {
                let _ = thread.join();
            }
        }
    }
    pub fn port(&self) -> u16 {
        self.address.port()
    }
}
impl Drop for HubServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}
impl HubEngine {
    pub fn start_server(
        &self,
        bind: &str,
        port: u16,
        auth: impl Into<Arc<HubAuth>>,
    ) -> Result<HubServer, String> {
        let listener = TcpListener::bind((bind, port)).map_err(|e| e.to_string())?;
        Ok(PreparedHubServer::new(Arc::new(listener), auth.into())?.start(self))
    }
}

#[derive(Debug)]
pub(in crate::core) enum PrepareHubError {
    Bind(std::io::Error),
    Start(String),
}

impl PrepareHubError {
    pub(in crate::core) fn into_control_diagnostic(self) -> String {
        match self {
            // Control carries a string diagnostic; preserve the code and detail separately.
            Self::Bind(error) => json!({
                "error_code": ErrorCode::HostHubBindFailed.wire(),
                "message": error.to_string(),
            })
            .to_string(),
            Self::Start(error) => error,
        }
    }
}

impl From<PrepareHubError> for String {
    fn from(error: PrepareHubError) -> Self {
        match error {
            // Keep the standalone command's existing terminal diagnostic.
            PrepareHubError::Bind(error) => {
                format!("INVALID_INPUT: Cannot bind host hub listener: {error}")
            }
            PrepareHubError::Start(error) => error,
        }
    }
}

/// Own the bound port and wake pipe before committing a configuration change.
/// No connections are served with candidate credentials until `start`.
pub(in crate::core) struct PreparedHubServer {
    pub(in crate::core) address: SocketAddr,
    // Drop the sender before joining the parked listener if preparation is abandoned.
    activate: mpsc::Sender<HubEngine>,
    server: HubServer,
}
impl PreparedHubServer {
    pub(in crate::core) fn prepare(
        address: SocketAddr,
        auth: Arc<HubAuth>,
        current: Option<&HubServer>,
    ) -> Result<Self, PrepareHubError> {
        let listener = match current
            .filter(|s| s.address == address && s.is_running())
            .and_then(|s| s.listener.upgrade())
        {
            Some(listener) => listener,
            None => Arc::new(TcpListener::bind(address).map_err(PrepareHubError::Bind)?),
        };
        Self::new(listener, auth).map_err(PrepareHubError::Start)
    }
    #[cfg(test)]
    pub(in crate::core) fn from_listener(
        listener: Arc<TcpListener>,
        auth: Arc<HubAuth>,
    ) -> Result<Self, String> {
        Self::new(listener, auth)
    }
    fn new(listener: Arc<TcpListener>, auth: Arc<HubAuth>) -> Result<Self, String> {
        let address = listener.local_addr().map_err(|e| e.to_string())?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let wake = Arc::new(crate::support::WakePipe::new()?);
        let (activate, start) = mpsc::channel::<HubEngine>();
        let bound = Arc::downgrade(&listener);
        let running = Arc::new(AtomicBool::new(true));
        let sockets = Arc::new(Mutex::new(HashMap::<u64, TcpStream>::new()));
        let (lifetime, ss) = (
            ListenerLifetime(running.clone(), wake.clone()),
            sockets.clone(),
        );
        let handle = thread::Builder::new()
            .name("cito-hub-listener".into())
            .spawn(move || {
                let Ok(engine) = start.recv() else { return };
                let mut workers = Vec::new();
                let mut health_workers = Vec::new();
                let sse_workers = SseWorkers::default();
                let mut next_socket = 0u64;
                while lifetime.0.load(Ordering::Acquire) {
                    let mut ready = [
                        libc::pollfd {
                            fd: listener.as_raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        },
                        libc::pollfd {
                            fd: lifetime.1.read_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        },
                    ];
                    if crate::support::poll_until(&mut ready, None).is_err()
                        || !lifetime.0.load(Ordering::Acquire)
                    {
                        break;
                    }
                    reap_finished(&mut workers);
                    match listener.accept() {
                        Ok((stream, _)) => {
                            if !lifetime.0.load(Ordering::Acquire) {
                                let _ = stream.shutdown(Shutdown::Both);
                                break;
                            }
                            let (lane, group) = if workers.len() < MAX_RPC_WORKERS {
                                (RequestLane::Rpc, &mut workers)
                            } else {
                                // Keep bounded header admission available even if every RPC
                                // worker is waiting on a body, authentication, or storage.
                                reap_finished(&mut health_workers);
                                if health_workers.len() >= MAX_HEALTH_WORKERS {
                                    let mut stream = stream;
                                    // An overload response must never block the accept loop.
                                    if stream.set_nonblocking(true).is_ok() {
                                        too_many_connections(&mut stream);
                                    }
                                    continue;
                                }
                                (RequestLane::HealthOnly, &mut health_workers)
                            };
                            next_socket += 1;
                            let socket_id = next_socket;
                            let Ok(clone) = stream.try_clone() else {
                                continue;
                            };
                            let Ok(mut list) = ss.lock() else {
                                break;
                            };
                            list.insert(socket_id, clone);
                            drop(list);
                            let (e, a, s) = (engine.clone(), auth.clone(), lifetime.0.clone());
                            let shutdown_wake = lifetime.1.clone();
                            let sse = sse_workers.clone();
                            let connection = ConnectionSlot {
                                id: socket_id,
                                sockets: ss.clone(),
                            };
                            match thread::Builder::new().name("cito-hub-rpc".into()).spawn(
                                move || {
                                    handle_http(
                                        stream,
                                        e,
                                        a,
                                        s,
                                        address,
                                        (lane, shutdown_wake, &sse, connection),
                                    );
                                },
                            ) {
                                Ok(worker) => group.push(worker),
                                Err(error) => {
                                    eprintln!("cito hub: cannot start request worker: {error}")
                                }
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                        Err(e) => {
                            eprintln!("cito hub: accept: {e}");
                            break;
                        }
                    }
                }
                drop(lifetime);
                if let Ok(sockets) = ss.lock() {
                    for socket in sockets.values() {
                        let _ = socket.shutdown(Shutdown::Both);
                    }
                }
                for worker in workers.into_iter().chain(health_workers) {
                    let _ = worker.join();
                }
                // No RPC worker can hand off another stream after this point.
                let streams =
                    std::mem::take(&mut *sse_workers.lock().unwrap_or_else(|e| e.into_inner()));
                for worker in streams {
                    let _ = worker.join();
                }
            })
            .map_err(|e| format!("Cannot start Hub listener: {e}"))?;
        let server = HubServer {
            address,
            listener: bound,
            running,
            wake,
            sockets,
            thread: Mutex::new(Some(handle)),
        };
        Ok(Self {
            address,
            activate,
            server,
        })
    }
    pub(in crate::core) fn start(self, engine: &HubEngine) -> HubServer {
        let _ = self.activate.send(engine.clone());
        self.server
    }
}
// A response write is terminal. A short write closes the socket; never append a second status line.
fn http_json(stream: &mut TcpStream, status: u16, body: &Value) {
    let _ = crate::core::http_boundary::write_json(stream, status, body.to_string().as_bytes());
}

fn frame_writer(stream: &TcpStream, expires_at: Option<f64>) -> DeadlineStream<'_> {
    DeadlineStream::clamped(
        stream,
        std::time::Instant::now() + Duration::from_secs(2),
        expires_at,
    )
}

fn authenticated_response(
    stream: &TcpStream,
    expires_at: Option<f64>,
    body: Option<Value>,
) -> std::io::Result<()> {
    let (status, body) = match body {
        Some(value) => ("200 OK", value.to_string()),
        None => ("202 Accepted", String::new()),
    };
    let mut out = frame_writer(stream, expires_at);
    write!(out, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n", body.len())?;
    out.write_all(body.as_bytes())
}

fn http_error(stream: &mut TcpStream, err: &str) {
    let (code, snapshot) = crate::core::http_boundary::legacy_hub_error(err);
    let message = if matches!(code, ErrorCode::InternalError | ErrorCode::StateError) {
        "Hub internal error"
    } else {
        err
    };
    write_error(stream, code, message, snapshot);
}

fn write_error(stream: &mut TcpStream, code: ErrorCode, message: &str, snapshot: Option<Value>) {
    let mut error = json!({"code":code.wire(),"message":message});
    if let Ok(number) = code.wire().parse::<u64>() {
        error["api_error"] = json!({"err_code":number});
    }
    if let Some(snapshot) = snapshot {
        error["snapshot"] = snapshot;
    }
    http_json(stream, code.status(), &json!({"ok":false,"error":error}));
}
fn too_many_connections(stream: &mut TcpStream) {
    write_error(stream, ErrorCode::Unavailable, "Too many connections", None);
}

pub(super) fn sse_wait(expires_at: Option<f64>, now: i64) -> Duration {
    let seconds = expires_at
        .map(|expires| (expires - now.max(0) as f64 / 1000.0).clamp(0.0, 30.0))
        .unwrap_or(30.0);
    Duration::from_secs_f64(seconds)
}
fn serve_mcp(
    stream: &mut TcpStream,
    reader: &mut impl Read,
    engine: &HubEngine,
    auth: &HubAuth,
    head: &RequestHead,
    path: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    let boundary = auth.validate_mcp_request(
        stream.local_addr().map_err(|e| e.to_string())?,
        &head.method,
        &head.headers,
    );
    let error = |stream: &mut TcpStream, status, message| {
        http_json(stream, status, &json!({"error":message}));
        Ok(())
    };
    if let Err((status @ 403, message)) = boundary {
        return error(stream, status, message);
    }
    if auth.mode == "oidc" && auth.mcp_url().is_none() {
        return error(stream, 503, "MCP requires CITO_HUB_PUBLIC_URL in oidc mode");
    }
    let empty = |stream: &TcpStream, status: &str, headers: &str| {
        let _ = write!(
            frame_writer(stream, None),
            "HTTP/1.1 {status}\r\n{headers}Content-Length: 0\r\nConnection: close\r\n\r\n"
        );
        Ok(())
    };
    if path != "/mcp" && auth.mcp_url().is_none_or(|url| path != url.path()) {
        let Some(body) = auth.protected_resource_metadata(path) else {
            return error(stream, 404, "Protected resource metadata not found");
        };
        return match head.method.as_str() {
            "GET" => {
                http_json(stream, 200, &body);
                Ok(())
            }
            "OPTIONS" => empty(stream, "204 No Content", "Allow: GET, OPTIONS\r\n"),
            _ => empty(stream, "405 Method Not Allowed", "Allow: GET, OPTIONS\r\n"),
        };
    }
    if head.method == "OPTIONS" {
        return empty(stream, "204 No Content", "Allow: POST, OPTIONS\r\n");
    }
    let principal = match auth.authenticate_mcp_cancellable(&head.headers, cancelled) {
        Ok(principal) => principal,
        Err(err)
            if crate::core::http_boundary::legacy_hub_error(&err).0
                == ErrorCode::AuthorizationViolation =>
        {
            return empty(
                stream,
                "401 Unauthorized",
                &format!("WWW-Authenticate: {}\r\n", auth.mcp_challenge()),
            )
        }
        Err(err) => return Err(err),
    };
    if head.method != "POST" {
        return empty(stream, "405 Method Not Allowed", "Allow: POST, OPTIONS\r\n");
    }
    if let Err((status, message)) = boundary {
        return error(stream, status, message);
    }
    let mut body = vec![0; head.length];
    reader
        .read_exact(&mut body)
        .map_err(|_| "INVALID_INPUT: Incomplete MCP body")?;
    let expires_at = principal["token_expires_at"].as_f64();
    if expires_at.is_some_and(|exp| sse_wait(Some(exp), now_ms()).is_zero()) {
        return Err("AUTHORIZATION_VIOLATION: Token expired".into());
    }
    // Boundary validation above admitted this request's header; there is no session state.
    let version = head.headers.get("mcp-protocol-version").map(String::as_str);
    let response = mcp::dispatch(engine, auth, &principal, &body, version);
    let _ = authenticated_response(stream, expires_at, response);
    Ok(())
}

fn handle_http(
    mut stream: TcpStream,
    engine: HubEngine,
    auth: Arc<HubAuth>,
    running: Arc<AtomicBool>,
    bound: SocketAddr,
    (lane, shutdown_wake, sse_workers, connection): (
        RequestLane,
        Arc<crate::support::WakePipe>,
        &SseWorkers,
        ConnectionSlot,
    ),
) {
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let mut connection = Some(connection);
    let result = (|| -> Result<(), String> {
        // Darwin accept() inherits the listener's O_NONBLOCK. Client workers use
        // blocking reads with timeouts, including between fragmented headers.
        stream.set_nonblocking(false).map_err(|e| e.to_string())?;
        let input = stream.try_clone().map_err(|e| e.to_string())?;
        let mut reader = BufReader::new(DeadlineStream {
            stream: &input,
            until: std::time::Instant::now() + lane.header_timeout(),
        });
        let invalid = |stream: &mut TcpStream, status, message: &str| {
            http_json(
                stream,
                status,
                &json!({"ok":false,"error":{"code":"INVALID_INPUT","message":format!("INVALID_INPUT: {message}")}}),
            );
            Ok(())
        };
        let head = match crate::core::http_boundary::read_head(&mut reader, 65_536) {
            Ok(head) => head,
            Err((status, message)) => return invalid(&mut stream, status, message),
        };
        let path = head.target.split('?').next().unwrap_or("/");
        let is_health = path == "/health" && head.method == "GET";
        if matches!(lane, RequestLane::HealthOnly) && !is_health {
            too_many_connections(&mut stream);
            return Ok(());
        }
        let cancelled = || {
            !running.load(Ordering::Acquire)
                || engine.inner.closed.load(Ordering::Acquire)
                || crate::core::signals::shutdown_requested()
        };
        if path == "/mcp"
            || auth.mcp_url().is_some_and(|url| path == url.path())
            || path == "/.well-known/oauth-protected-resource"
            || path.starts_with("/.well-known/oauth-protected-resource/")
        {
            return serve_mcp(
                &mut stream,
                &mut reader,
                &engine,
                &auth,
                &head,
                path,
                &cancelled,
            );
        }
        let method = head.method;
        let headers = head.headers;
        let length = head.length;
        if let Err((status, message)) = crate::core::http_boundary::validate_hub(
            bound,
            &method,
            headers.get("host").map(String::as_str),
            headers.get("origin").map(String::as_str),
            headers.get("content-type").map(String::as_str),
            matches!(auth.mode.as_str(), "token" | "oidc"),
        ) {
            http_json(
                &mut stream,
                status,
                &json!({"ok":false,"error":{"message":message}}),
            );
            return Ok(());
        }
        if path == "/" && method == "GET" {
            let health = auth.health();
            // Advertised names are validated slugs, safe to render as HTML text.
            let name = advertised_name(&health)
                .map(|name| format!("<p><strong>{name}</strong></p>"))
                .unwrap_or_default();
            let body = format!(
                r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Cito Hub</title><style>{CITO_CARD_STYLE}</style></head>
<body><main><h1>Cito Hub</h1>{name}
<p>This Hub is running. To connect, open <strong>Cito → Settings → Hubs &amp; Network</strong> on your Mac.</p>
<p><strong>Have an invite?</strong> Copy it, choose <strong>Join from Clipboard</strong>, and review the Hub before joining.</p>
<p><strong>Have a Hub URL?</strong> Choose <strong>Add Hub</strong>, enter the Hub URL, and use the access method provided by your operator.</p>
</main></body></html>"#
            );
            let _ = write!(frame_writer(&stream,None), "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            return Ok(());
        }
        if is_health {
            http_json(&mut stream, 200, &auth.health());
            return Ok(());
        }
        if path == "/v1/events" && method == "GET" {
            let principal = auth.authenticate_cancellable(&headers, &cancelled)?;
            if principal["management_mcp"] == true {
                return Err("FORBIDDEN: MCP audience is not authorized for Hub events".into());
            }
            let mut workers = sse_workers.lock().map_err(|_| "SSE worker lock poisoned")?;
            reap_finished(&mut workers);
            if workers.len() >= MAX_SSE_WORKERS || !running.load(Ordering::Acquire) {
                return Err("UNAVAILABLE: Event stream capacity unavailable".into());
            }
            let expires_at = principal["token_expires_at"].as_f64();
            let events = engine.subscribe(Some(principal))?;
            let mut stream = stream.try_clone().map_err(|e| e.to_string())?;
            let connection = connection.take();
            workers.push(
                thread::Builder::new()
                    .name("cito-hub-sse".into())
                    .spawn(move || {
                        let _connection = connection;
                        let _ = serve_events(
                            &mut stream,
                            engine,
                            running,
                            shutdown_wake,
                            events,
                            expires_at,
                        );
                    })
                    .map_err(|e| format!("UNAVAILABLE: Cannot start event worker: {e}"))?,
            );
            return Ok(());
        }
        let is_rpc = path == "/v1/rpc" && method == "POST";
        // Reject oversized declarations without reading the body or contacting an issuer.
        if is_rpc && length > MAX_RPC_BYTES {
            return invalid(&mut stream, 413, "RPC body exceeds 8 MiB");
        }
        let principal = match auth.authenticate_cancellable(&headers, &cancelled) {
            Ok(principal) => principal,
            Err(err)
                if is_rpc
                    && auth.mode == "oidc"
                    && auth.mcp_url().is_some()
                    && crate::core::http_boundary::legacy_hub_error(&err).0
                        == ErrorCode::AuthorizationViolation =>
            {
                auth.authenticate_management_mcp(&headers, &cancelled)?
            }
            Err(err) => return Err(err),
        };
        if !is_rpc {
            return Err("NOT_FOUND: Not found".into());
        }
        let mut body = vec![0u8; length];
        reader
            .read_exact(&mut body)
            .map_err(|e| format!("INVALID_INPUT: incomplete body: {e}"))?;
        let body: Value =
            serde_json::from_slice(&body).map_err(|_| "INVALID_INPUT: Invalid JSON body")?;
        let op = required(&body, "op")?;
        let params = body.get("params").unwrap_or(&body);
        if !params.is_object() {
            return Err("INVALID_INPUT: RPC params must be an object".into());
        }
        // Bind the hosted shared-bearer caller to the same stable principal as /mcp.
        let principal = if auth.mode != "oidc"
            && management::is_management_rpc(op)
            && params["caller"]["kind"] == "hosted"
        {
            auth.authenticate_management_mcp(&headers, &cancelled)?
        } else {
            principal
        };
        if principal["token_expires_at"]
            .as_f64()
            .is_some_and(|exp| sse_wait(Some(exp), now_ms()).is_zero())
        {
            return Err("AUTHORIZATION_VIOLATION: Token expired".into());
        }
        let result = engine.rpc_with_caller(
            op,
            params,
            Caller {
                principal: Some(&principal),
                remote_ingress: Some(true),
            },
        )?;
        let _ = authenticated_response(
            &stream,
            principal["token_expires_at"].as_f64(),
            Some(json!({"ok":true,"result":result})),
        );
        Ok(())
    })();
    if let Err(err) = result {
        http_error(&mut stream, &err);
    } else if connection.is_none() {
        return; // The SSE worker now owns the connection.
    }
    crate::core::http_boundary::finish_http(&mut stream);
}

fn serve_events(
    stream: &mut TcpStream,
    engine: HubEngine,
    running: Arc<AtomicBool>,
    shutdown_wake: Arc<crate::support::WakePipe>,
    events: Subscription,
    expires_at: Option<f64>,
) -> Result<(), String> {
    frame_writer(stream, expires_at).write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nCache-Control: no-cache, no-transform\r\nConnection: keep-alive\r\n\r\n:ok\n\n").map_err(|e|e.to_string())?;
    while running.load(Ordering::Acquire)
        && !engine.inner.closed.load(Ordering::SeqCst)
        && expires_at.is_none_or(|exp| now_ms().max(0) as f64 / 1000.0 < exp)
    {
        let wait = sse_wait(expires_at, now_ms());
        let mut fds = [
            libc::pollfd {
                fd: events.wake.read_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: stream.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: shutdown_wake.read_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let event = match events.try_recv() {
            Ok(frame) => Ok(frame),
            Err(mpsc::TryRecvError::Disconnected) => Err(mpsc::TryRecvError::Disconnected),
            Err(mpsc::TryRecvError::Empty) => {
                events.wake.drain();
                // Recheck after draining so a concurrent commit cannot lose its wake byte.
                match events.try_recv() {
                    Ok(frame) => Ok(frame),
                    Err(mpsc::TryRecvError::Disconnected) => Err(mpsc::TryRecvError::Disconnected),
                    Err(mpsc::TryRecvError::Empty) => {
                        crate::support::poll_until(
                            &mut fds,
                            Some(std::time::Instant::now() + wait),
                        )?;
                        if fds[1].revents != 0 || !running.load(Ordering::Acquire) {
                            break;
                        }
                        events.try_recv()
                    }
                }
            }
        }
        .map_err(|error| match error {
            mpsc::TryRecvError::Empty => mpsc::RecvTimeoutError::Timeout,
            mpsc::TryRecvError::Disconnected => mpsc::RecvTimeoutError::Disconnected,
        });
        if expires_at.is_some_and(|exp| now_ms().max(0) as f64 / 1000.0 >= exp) {
            break;
        }
        let mut stream = frame_writer(stream, expires_at);
        match event {
            Ok(frame) => {
                write!(stream, "data: {frame}\n\n").map_err(|e| e.to_string())?;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                stream
                    .write_all(b":keepalive\n\n")
                    .map_err(|e| e.to_string())?;
            }
            Err(_) => break,
        }
        stream.flush().map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod error_tests {
    use super::*;
    #[test]
    fn expired_frames_never_start_and_remote_protocol_is_validated() {
        let dir = TestDirectory(std::env::temp_dir().join(crate::support::random_uuid_v4()));
        let engine = TestEngine(HubEngine::open(&dir).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut socket, _) = listener.accept().unwrap();
        for body in [None, Some(json!({"result":"private"}))] {
            assert_eq!(
                authenticated_response(&socket, Some(0.0), body)
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::TimedOut
            );
        }
        assert!(serve_events(
            &mut socket,
            engine.0.clone(),
            Arc::new(AtomicBool::new(true)),
            Arc::new(crate::support::WakePipe::new().unwrap()),
            engine.subscribe(None).unwrap(),
            Some(0.0)
        )
        .is_err());
        drop(socket);
        assert_eq!(client.read(&mut [0; 1]).unwrap(), 0);
        let server = engine
            .start_server(
                "127.0.0.1",
                0,
                HubAuth::new("none", None, None, None).unwrap(),
            )
            .unwrap();
        for (version, expected) in [("2025-11-25", 200), ("unsupported", 400)] {
            let mut client = TcpStream::connect(server.address).unwrap();
            write!(client,"POST /mcp HTTP/1.1\r\nHost: {}\r\nMCP-Protocol-Version: {version}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}",server.address).unwrap();
            assert_eq!(
                crate::plugins::read_http_response(&mut client)
                    .unwrap()
                    .status,
                expected
            );
        }
    }

    #[test]
    fn shared_hub_attributes_the_writer_not_the_reader_or_claimed_origin() {
        let dir = TestDirectory(std::env::temp_dir().join(crate::support::random_uuid_v4()));
        let engine = TestEngine(HubEngine::open(&dir).unwrap());
        let server = engine
            .start_server(
                "127.0.0.1",
                0,
                HubAuth::new("token", Some("secret".into()), None, None).unwrap(),
            )
            .unwrap();
        let client = crate::core::transport::HubClient::new(
            "work".into(),
            json!({"url":format!("http://{}",server.address),"authMode":"token","token":"secret"}),
            "alice",
            None,
        );
        for remote in [true, false] {
            let rpc = |op: &str, params: Value| {
                if remote {
                    client.rpc(op, &params)
                } else {
                    engine.rpc(op, &params, Some(&principal("alice")))
                }
            };
            let raw = format!(
                "{{ \"signal_id\": \"{remote}\", \"remote_ingress\" : {} }}\n",
                !remote
            );
            let params = json!({"subject":"cito.signal.target", "data_b64":B64.encode(&raw), "remote_ingress":!remote});
            let result = rpc("js_publish", params.clone()).unwrap();
            let dup = if remote {
                engine.rpc("js_publish", &params, None)
            } else {
                client.rpc("js_publish", &params)
            }
            .unwrap();
            assert_eq!(dup["seq"], result["seq"]);
            assert_eq!(dup["duplicate"], true);
            let name = format!("reader-{remote}");
            let backlog = client.rpc("consumer_add", &json!({"config":{"name":name,"deliver_policy":"by_start_sequence","opt_start_seq":result["seq"]}})).unwrap();
            let next = engine
                .rpc("consumer_next", &json!({"name":name}), None)
                .unwrap();
            assert_eq!(next, backlog["backlog"][0]);
            assert_eq!(next["remote_ingress"], remote);
            assert_eq!(next["data_b64"], params["data_b64"]);
            rpc("kv_put", json!({"key":"agent","data":{"harness":"agent","remote_ingress":!remote,"about":"unchanged","channels":{"a":{"remote_ingress":!remote}}}})).unwrap();
            let registration = engine.rpc("kv_get", &json!({"key":"agent"}), None).unwrap();
            let registration: Value = serde_json::from_slice(
                &B64.decode(registration["value_b64"].as_str().unwrap())
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(registration["remote_ingress"], remote);
            assert_eq!(registration["about"], "unchanged");
            assert!(registration["channels"]["a"]
                .get("remote_ingress")
                .is_none());
            let attached = rpc("human_device_attach", json!({"host_id":"mac","host_name":"mac.local","channel_id":"mac:human","owner_token":"token","binding_generation":1,"remote_ingress":!remote})).unwrap();
            assert_eq!(attached["record"]["remote_ingress"], remote);
            assert_eq!(
                attached["record"]["channels"]["mac:human"]["remote_ingress"],
                remote
            );
        }
    }

    #[test]
    fn sqlite_failure_is_redacted_at_the_http_boundary() {
        let dir = TestDirectory(std::env::temp_dir().join(crate::support::random_uuid_v4()));
        let engine = TestEngine(HubEngine::open(&dir).unwrap());
        let auth = HubAuth::new("none", None, None, None).unwrap();
        let server = engine.start_server("127.0.0.1", 0, auth).unwrap();
        engine.inner.db.execute("DROP TABLE hub_kv", &[]).unwrap();
        assert!(engine
            .rpc("kv_keys", &json!({}), None)
            .unwrap_err()
            .contains("hub_kv"));
        let client = crate::core::transport::HubClient::new(
            "work".into(),
            json!({"url":format!("http://{}",server.address)}),
            "alice",
            None,
        );
        assert_eq!(
            client.rpc("kv_keys", &json!({})).unwrap_err(),
            "INTERNAL_ERROR: Hub internal error"
        );
    }

    #[test]
    fn errors_preserve_valid_codes_and_classify_unstructured_failures_as_internal() {
        for (error, status, code) in [
            ("10071: Conflict", 409, "10071"),
            ("INVALID_INPUT: Invalid", 400, "INVALID_INPUT"),
            ("sqlite: I/O failed", 500, "INTERNAL_ERROR"),
            ("SQLITE_IOERR: private detail", 500, "INTERNAL_ERROR"),
            ("INTERNAL_ERROR: private detail", 500, "INTERNAL_ERROR"),
            ("STATE_ERROR: private detail", 500, "STATE_ERROR"),
            (": empty", 500, "INTERNAL_ERROR"),
            ("lower_case: failed", 500, "INTERNAL_ERROR"),
            ("Unclassified failure", 500, "INTERNAL_ERROR"),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let (mut server, _) = listener.accept().unwrap();
            http_error(&mut server, error);
            drop(server);
            let response = crate::plugins::read_http_response(&mut client).unwrap();
            assert_eq!(response.status, status, "{error}");
            let body: Value = serde_json::from_str(&response.body).unwrap();
            assert_eq!(body["error"]["code"], code);
            assert_eq!(
                body["error"]["message"],
                if status == 500 {
                    "Hub internal error"
                } else {
                    error
                }
            );
        }
    }
}
