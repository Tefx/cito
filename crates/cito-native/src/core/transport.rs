use super::http_boundary::{legacy_hub_error, ErrorCode, OIDC_ROLE_DENIAL};
use super::hub::HubEngine;
use super::identity::{principal, string};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, LazyLock, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(test)]
#[path = "transport_tests.rs"]
mod tests;

fn hub_error(code: &str, message: &str) -> String {
    if message.starts_with(&format!("{code}:")) {
        message.into()
    } else {
        format!("{code}: {message}")
    }
}

fn authorization(bearer: Option<&str>) -> io::Result<Option<String>> {
    bearer
        .map(|token| {
            if super::config::valid_hub_token(token) {
                Ok(format!("Bearer {token}"))
            } else {
                Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Invalid Hub bearer token",
                ))
            }
        })
        .transpose()
}

const IO_SLICE: Duration = Duration::from_millis(50);
const HEADER_LIMIT: u64 = 65_536;
pub(super) const RPC_BODY_LIMIT: u64 = 8 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(super) struct HttpDeadline<'a> {
    pub at: Instant,
    pub connect_at: Option<Instant>,
    pub cancelled: Option<&'a dyn Fn() -> bool>,
}

impl HttpDeadline<'_> {
    pub(super) fn uncancelled(at: Instant) -> Self {
        Self {
            at,
            connect_at: None,
            cancelled: None,
        }
    }

    fn connecting(self) -> Self {
        Self {
            at: self.connect_at.map_or(self.at, |at| self.at.min(at)),
            ..self
        }
    }

    fn check(self) -> io::Result<()> {
        if Instant::now() >= self.at {
            return Err(io::ErrorKind::TimedOut.into());
        }
        check_cancelled(self.cancelled)
    }
}

fn check_cancelled(cancelled: Option<&dyn Fn() -> bool>) -> io::Result<()> {
    if cancelled.is_some_and(|check| check()) {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionAborted,
            "HTTP request cancelled",
        ));
    }
    Ok(())
}

fn resolve(url: &url::Url, deadline: HttpDeadline<'_>) -> io::Result<Vec<SocketAddr>> {
    deadline.check()?;
    let address = |ip| {
        Ok(vec![SocketAddr::new(
            ip,
            url.port_or_known_default()
                .ok_or(io::ErrorKind::InvalidInput)?,
        )])
    };
    match url.host() {
        Some(url::Host::Ipv4(ip)) => return address(ip.into()),
        Some(url::Host::Ipv6(ip)) => return address(ip.into()),
        Some(url::Host::Domain(_)) => {}
        None => return Err(io::ErrorKind::InvalidInput.into()),
    }

    // The system resolver can block inside getaddrinfo. Bound outstanding lookups
    // without queuing work that would outlive the caller's deadline.
    static RESOLVERS: AtomicUsize = AtomicUsize::new(0);
    struct Reservation;
    impl Drop for Reservation {
        fn drop(&mut self) {
            RESOLVERS.fetch_sub(1, Ordering::Relaxed);
        }
    }
    let mut n = RESOLVERS.load(Ordering::Relaxed);
    loop {
        if n >= 16 {
            return Err(io::Error::other("HTTP resolver busy"));
        }
        match RESOLVERS.compare_exchange_weak(n, n + 1, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(actual) => n = actual,
        }
    }
    let reservation = Reservation;
    let url = url.clone();
    let (send, receive) = mpsc::sync_channel(1);
    thread::Builder::new().spawn(move || {
        let _reservation = reservation;
        let _ = send.send(url.socket_addrs(|| None));
    })?;
    loop {
        deadline.check()?;
        let slice = deadline
            .at
            .saturating_duration_since(Instant::now())
            .min(IO_SLICE);
        match receive.recv_timeout(slice) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(io::Error::other("HTTP resolver stopped"))
            }
        }
    }
}

fn socket_ready(fd: RawFd, events: i16, until: Instant) -> io::Result<bool> {
    crate::support::poll_until(
        &mut [libc::pollfd {
            fd,
            events,
            revents: 0,
        }],
        Some(until),
    )
    .map_err(io::Error::other)
}

fn connect(address: SocketAddr, deadline: HttpDeadline<'_>) -> io::Result<TcpStream> {
    deadline.check()?;
    if deadline.cancelled.is_none() {
        let now = Instant::now();
        if now >= deadline.at {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let socket = TcpStream::connect_timeout(&address, deadline.at - now)?;
        socket.set_nonblocking(true)?;
        deadline.check()?;
        return Ok(socket);
    }
    let domain = if address.is_ipv4() {
        libc::AF_INET
    } else {
        libc::AF_INET6
    };
    let kind = libc::SOCK_STREAM;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let kind = kind | libc::SOCK_CLOEXEC;
    // SAFETY: only scalar socket parameters are passed; on success the new fd is owned here.
    let fd = unsafe { libc::socket(domain, kind, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd is a new and exclusively owned TCP socket.
    let socket = unsafe { TcpStream::from_raw_fd(fd) };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    // SAFETY: socket owns fd; F_SETFD takes an integer argument and retains ownership.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    #[cfg(target_vendor = "apple")]
    {
        let on: libc::c_int = 1;
        // SAFETY: socket owns fd; on is readable for the exact option length.
        if unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_NOSIGPIPE,
                (&on as *const libc::c_int).cast(),
                std::mem::size_of_val(&on) as libc::socklen_t,
            )
        } < 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    socket.set_nonblocking(true)?;
    deadline.check()?;
    let initiation = |ptr: *const libc::sockaddr, len: libc::socklen_t| {
        // SAFETY: each caller supplies a live, initialized sockaddr of the matching family and length;
        // socket owns fd and connect does not retain the pointer or take ownership.
        if unsafe { libc::connect(fd, ptr, len) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    };
    let result = match address {
        SocketAddr::V4(address) => {
            // SAFETY: zero is valid for every integer field and initializes platform-specific padding.
            let mut raw: libc::sockaddr_in = unsafe { std::mem::zeroed() };
            raw.sin_family = libc::AF_INET as libc::sa_family_t;
            raw.sin_port = address.port().to_be();
            raw.sin_addr.s_addr = u32::from_ne_bytes(address.ip().octets());
            let len = std::mem::size_of_val(&raw) as libc::socklen_t;
            #[cfg(target_vendor = "apple")]
            {
                raw.sin_len = len as u8;
            }
            initiation((&raw as *const libc::sockaddr_in).cast(), len)
        }
        SocketAddr::V6(address) => {
            // SAFETY: zero is valid for every integer field and initializes platform-specific padding.
            let mut raw: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
            raw.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            raw.sin6_port = address.port().to_be();
            raw.sin6_flowinfo = address.flowinfo().to_be();
            raw.sin6_scope_id = address.scope_id();
            raw.sin6_addr.s6_addr = address.ip().octets();
            let len = std::mem::size_of_val(&raw) as libc::socklen_t;
            #[cfg(target_vendor = "apple")]
            {
                raw.sin6_len = len as u8;
            }
            initiation((&raw as *const libc::sockaddr_in6).cast(), len)
        }
    };
    match result {
        Ok(()) => {}
        Err(e)
            if e.raw_os_error() == Some(libc::EINPROGRESS)
                || e.kind() == io::ErrorKind::Interrupted =>
        {
            loop {
                deadline.check()?;
                if socket_ready(
                    socket.as_raw_fd(),
                    libc::POLLOUT,
                    deadline.at.min(Instant::now() + IO_SLICE),
                )? {
                    if let Some(error) = socket.take_error()? {
                        return Err(error);
                    }
                    break;
                }
            }
        }
        Err(e) => return Err(e),
    }
    deadline.check()?;
    Ok(socket)
}

fn connect_http<'a>(
    deadline: HttpDeadline<'a>,
    lookup: impl FnOnce(HttpDeadline<'a>) -> io::Result<Vec<SocketAddr>>,
) -> io::Result<TcpStream> {
    let addresses = lookup(deadline)?;
    let attempt = Duration::from_millis(if addresses.len() == 1 { 1500 } else { 500 });
    let mut error = io::Error::new(io::ErrorKind::NotConnected, "HTTP address unavailable");
    for address in addresses {
        deadline.check()?;
        match connect(
            address,
            HttpDeadline {
                at: deadline.at.min(Instant::now() + attempt),
                ..deadline
            },
        ) {
            Ok(socket) => return Ok(socket),
            Err(e) => error = e,
        }
    }
    deadline.check()?;
    Err(error)
}

pub(super) static HTTP_TLS: LazyLock<Arc<rustls::ClientConfig>> = LazyLock::new(|| {
    Arc::new(
        rustls::ClientConfig::builder()
            .with_root_certificates(rustls::RootCertStore::from_iter(
                webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
            ))
            .with_no_client_auth(),
    )
});

struct SocketIo<'a> {
    socket: TcpStream,
    deadline: HttpDeadline<'a>,
    write_gate: Option<&'a Mutex<()>>,
    streaming: bool,
}

impl<'a> SocketIo<'a> {
    fn open(
        deadline: HttpDeadline<'a>,
        write_gate: Option<&'a Mutex<()>>,
        lookup: impl FnOnce(HttpDeadline<'a>) -> io::Result<Vec<SocketAddr>>,
    ) -> io::Result<Self> {
        Ok(Self {
            socket: connect_http(deadline.connecting(), lookup)?,
            deadline,
            write_gate,
            streaming: false,
        })
    }

    fn check(&self) -> io::Result<()> {
        if self.streaming {
            check_cancelled(self.deadline.cancelled)
        } else {
            self.deadline.check()
        }
    }

    fn wait(&self, events: i16) -> io::Result<()> {
        let slice = Instant::now() + IO_SLICE;
        let until = if self.streaming {
            slice
        } else {
            slice.min(self.deadline.at)
        };
        let ready = socket_ready(self.socket.as_raw_fd(), events, until)?;
        self.check()?;
        if self.streaming && !ready {
            // Let the SSE consumer apply its own idle policy after the bounded prelude.
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(())
    }
}

impl Read for SocketIo<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        loop {
            self.check()?;
            match self.socket.read(bytes) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => self.wait(libc::POLLIN)?,
                result => return result,
            }
        }
    }
}

impl Write for SocketIo<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        loop {
            let result = {
                // Slot close and the actual nonblocking write share this fence, including TLS writes.
                let _guard = self
                    .write_gate
                    .map(|gate| gate.lock())
                    .transpose()
                    .map_err(|_| io::Error::other("HTTP write gate poisoned"))?;
                self.check()?;
                self.socket.write(bytes)
            };
            match result {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => self.wait(libc::POLLOUT)?,
                result => return result,
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.check()
    }
}

trait HttpIo: Read + Write {
    fn start_streaming(&mut self);
}
impl HttpIo for SocketIo<'_> {
    fn start_streaming(&mut self) {
        self.streaming = true;
    }
}
impl HttpIo for rustls::StreamOwned<rustls::ClientConnection, SocketIo<'_>> {
    fn start_streaming(&mut self) {
        self.sock.streaming = true;
    }
}

pub(super) struct HttpResponse<R> {
    pub status: u16,
    event_stream: bool,
    retry_after: Option<String>,
    body: ResponseBody<R>,
}

impl<R: Read> HttpResponse<R> {
    pub(super) fn read_body(mut self, limit: u64) -> io::Result<Vec<u8>> {
        let too_large =
            || io::Error::new(io::ErrorKind::FileTooLarge, "HTTP body exceeds frame limit");
        if matches!(self.body.framing, Framing::Length(n) if n > limit) {
            return Err(too_large());
        }
        let mut bytes = Vec::new();
        self.body.by_ref().take(limit + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(too_large());
        }
        Ok(bytes)
    }
}

struct ResponseBody<R> {
    reader: BufReader<R>,
    framing: Framing,
}

enum Framing {
    Length(u64),
    CloseDelimited,
    Chunked(Chunks),
}

#[derive(Default)]
struct Chunks {
    remaining: u64,
    terminator: bool,
    trailers: Option<u64>,
    line: Vec<u8>,
}

impl Chunks {
    // Preserve partial framing across SSE idle timeouts. The trailer budget
    // bounds metadata after the last chunk separately from decoded body bytes.
    fn read(&mut self, reader: &mut impl BufRead, out: &mut [u8]) -> io::Result<usize> {
        while self.remaining == 0 {
            let budget = self.trailers.unwrap_or(8192);
            reader
                .by_ref()
                .take(budget - self.line.len() as u64)
                .read_until(b'\n', &mut self.line)?;
            let line = self
                .line
                .strip_suffix(b"\n")
                .ok_or(io::ErrorKind::InvalidData)?;
            if let Some(left) = &mut self.trailers {
                *left -= self.line.len() as u64;
                if line.is_empty() || line == b"\r" {
                    return Ok(0);
                }
            } else if self.terminator {
                if line != b"\r" {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                self.terminator = false;
            } else {
                let digits = line.split(|b| *b == b';').next().unwrap_or_default();
                self.remaining = std::str::from_utf8(digits)
                    .ok()
                    .and_then(|s| u64::from_str_radix(s.trim(), 16).ok())
                    .ok_or(io::ErrorKind::InvalidData)?;
                if self.remaining == 0 {
                    self.trailers = Some(HEADER_LIMIT);
                }
            }
            self.line.clear();
        }
        let n = read_exact_fragment(reader, out, &mut self.remaining)?;
        self.terminator = self.remaining == 0;
        Ok(n)
    }
}

fn read_exact_fragment(
    reader: &mut impl Read,
    out: &mut [u8],
    remaining: &mut u64,
) -> io::Result<usize> {
    let limit = (*remaining).min(out.len() as u64) as usize;
    if limit == 0 {
        return Ok(0);
    }
    let n = reader.read(&mut out[..limit])?;
    if n == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    *remaining -= n as u64;
    Ok(n)
}

impl<R: Read> Read for ResponseBody<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        match &mut self.framing {
            Framing::Length(left) => read_exact_fragment(&mut self.reader, out, left),
            Framing::CloseDelimited => self.reader.read(out),
            Framing::Chunked(chunks) => {
                let n = chunks.read(&mut self.reader, out)?;
                if n == 0 {
                    self.framing = Framing::Length(0);
                }
                Ok(n)
            }
        }
    }
}

pub(super) fn read_response<R: Read>(stream: R) -> io::Result<HttpResponse<R>> {
    let invalid = |message| io::Error::new(io::ErrorKind::InvalidData, message);
    let mut reader = BufReader::new(stream);
    let mut headers = reader.by_ref().take(HEADER_LIMIT);
    let mut line = String::new();
    if headers.read_line(&mut line)? == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            super::http_boundary::PEER_CLOSED,
        ));
    }
    let truncated = || invalid("Truncated or oversized HTTP headers");
    if !line.ends_with('\n') {
        return Err(truncated());
    }
    let mut parts = line.split_whitespace();
    if !matches!(parts.next(), Some("HTTP/1.0" | "HTTP/1.1")) {
        return Err(invalid("Invalid HTTP version"));
    }
    let status = parts
        .next()
        .filter(|s| s.len() == 3)
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|s| (100..600).contains(s))
        .ok_or_else(|| invalid("Invalid HTTP status"))?;
    let mut length = None;
    let mut chunked = false;
    let mut event_stream = None;
    let mut retry_after = None;
    loop {
        line.clear();
        headers.read_line(&mut line)?;
        if !line.ends_with('\n') {
            return Err(truncated());
        }
        if matches!(line.as_str(), "\r\n" | "\n") {
            break;
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| invalid("Invalid HTTP header"))?;
        if name.eq_ignore_ascii_case("content-length") {
            let n = value
                .trim()
                .parse::<u64>()
                .map_err(|_| invalid("Invalid Content-Length"))?;
            if length.replace(n).is_some() {
                return Err(invalid("Duplicate Content-Length"));
            }
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            if chunked || !value.trim().eq_ignore_ascii_case("chunked") {
                return Err(invalid("Invalid Transfer-Encoding"));
            }
            chunked = true;
        } else if name.eq_ignore_ascii_case("retry-after") {
            retry_after = Some(value.trim().to_owned());
        } else if name.eq_ignore_ascii_case("content-type") {
            event_stream = Some(
                event_stream.is_none()
                    && value.split(';').next().is_some_and(|media| {
                        media.trim().eq_ignore_ascii_case("text/event-stream")
                    }),
            );
        }
    }
    let framing = match (chunked, length, status) {
        (true, Some(_), _) => return Err(invalid("Conflicting HTTP body framing")),
        (_, _, 100..=199 | 204 | 304) => Framing::Length(0),
        (true, None, _) => Framing::Chunked(Chunks::default()),
        (false, Some(n), _) => Framing::Length(n),
        (false, None, _) => Framing::CloseDelimited,
    };
    Ok(HttpResponse {
        status,
        event_stream: event_stream.unwrap_or(false),
        retry_after,
        body: ResponseBody { reader, framing },
    })
}

fn exchange<'a>(
    url: &url::Url,
    method: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    deadline: HttpDeadline<'a>,
    tls: &Arc<rustls::ClientConfig>,
    write_gate: Option<&'a Mutex<()>>,
) -> io::Result<HttpResponse<Box<dyn HttpIo + 'a>>> {
    exchange_via(url, method, headers, body, tls, || {
        SocketIo::open(deadline, write_gate, |d| resolve(url, d))
    })
}

fn exchange_via<'a>(
    url: &url::Url,
    method: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    tls: &Arc<rustls::ClientConfig>,
    open: impl FnOnce() -> io::Result<SocketIo<'a>>,
) -> io::Result<HttpResponse<Box<dyn HttpIo + 'a>>> {
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let authority = &url[url::Position::BeforeHost..url::Position::AfterPort];
    let target = &url[url::Position::BeforePath..url::Position::AfterQuery];
    let mut request = format!("{method} {target} HTTP/1.1\r\nHost: {authority}\r\nAccept-Encoding: identity\r\nConnection: close\r\n");
    for (key, value) in headers {
        if key.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
            || value.bytes().any(|b| b.is_ascii_control())
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        use std::fmt::Write as _;
        let _ = write!(request, "{key}: {value}\r\n");
    }
    if let Some(body) = body {
        use std::fmt::Write as _;
        let _ = write!(request, "Content-Length: {}\r\n", body.len());
    }
    request.push_str("\r\n");
    let mut socket = open()?;
    let deadline = socket.deadline;
    let mut stream: Box<dyn HttpIo> = if url.scheme() == "https" {
        // URL hosts bracket IPv6 literals; rustls expects the unbracketed IP.
        let host = url
            .host_str()
            .ok_or(io::ErrorKind::InvalidInput)?
            .trim_matches(['[', ']']);
        let name =
            rustls::pki_types::ServerName::try_from(host.to_owned()).map_err(io::Error::other)?;
        let mut connection =
            rustls::ClientConnection::new(tls.clone(), name).map_err(io::Error::other)?;
        socket.deadline = deadline.connecting();
        connection.complete_io(&mut socket)?;
        socket.check()?;
        socket.deadline = deadline;
        Box::new(rustls::StreamOwned::new(connection, socket))
    } else {
        Box::new(socket)
    };
    deadline.check()?;
    stream.write_all(request.as_bytes())?;
    if let Some(body) = body {
        stream.write_all(body)?;
    }
    stream.flush()?;
    read_response(stream)
}

/// A non-2xx reply is a rejection, not a successful delivery. Never follow Location.
#[derive(Debug)]
pub enum EgressResponse {
    Success(Vec<u8>),
    Rejected {
        status: u16,
        retry_after: Option<String>,
    },
}

/// For status displays only. Never feed the redacted URL back into the dialer.
pub fn redacted_egress_url(url: &url::Url) -> String {
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return "[invalid endpoint]".into();
    }
    format!(
        "{}://{}",
        url.scheme(),
        &url[url::Position::BeforeHost..url::Position::AfterPath]
    )
}

/// Only ordinary globally routed unicast addresses are eligible for outbound push.
fn public_egress_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_documentation()
                && !matches!(
                    ip.octets(),
                    [0 | 224..=255, ..]
                        | [100, 64..=127, ..]
                        | [192, 0, 0, _]
                        | [192, 88, 99, _]
                        | [198, 18..=19, ..]
                )
        }
        IpAddr::V6(ip) => {
            let [a, b, ..] = ip.segments();
            // Fail closed outside global unicast (including translation prefixes), and
            // exclude protocol assignments, documentation, 6to4 and retired 6bone space.
            (0x2000..=0x3fff).contains(&a)
                && !matches!(
                    (a, b),
                    (0x2001, 0..=0x1ff | 0xdb8) | (0x2002 | 0x3ffe, _) | (0x3fff, 0..=0xfff)
                )
        }
    }
}

/// HTTPS POST transport for verification challenges and signed or bearer deliveries.
pub struct EgressClient {
    pub(super) timeout: Duration,
    tls: Arc<rustls::ClientConfig>,
    #[cfg(test)]
    allow_loopback: bool,
}

impl Default for EgressClient {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(10),
            tls: HTTP_TLS.clone(),
            #[cfg(test)]
            allow_loopback: false,
        }
    }
}

impl EgressClient {
    #[cfg(test)]
    pub(crate) fn for_loopback_tests(tls: Arc<rustls::ClientConfig>) -> Self {
        Self {
            tls,
            allow_loopback: true,
            ..Self::default()
        }
    }

    pub fn post(
        &self,
        url: &url::Url,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> io::Result<EgressResponse> {
        self.post_with_options(url, headers, body, None, |d| resolve(url, d))
    }

    /// Like [`Self::post`], but aborts with `ConnectionAborted` when `cancelled` returns true.
    pub fn post_cancellable(
        &self,
        url: &url::Url,
        headers: &[(&str, &str)],
        body: &[u8],
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<EgressResponse> {
        self.post_with_options(url, headers, body, Some(cancelled), |d| resolve(url, d))
    }

    #[cfg(test)]
    fn post_with_lookup(
        &self,
        url: &url::Url,
        headers: &[(&str, &str)],
        body: &[u8],
        lookup: impl FnOnce(HttpDeadline<'_>) -> io::Result<Vec<SocketAddr>>,
    ) -> io::Result<EgressResponse> {
        self.post_with_options(url, headers, body, None, lookup)
    }

    fn post_with_options(
        &self,
        url: &url::Url,
        headers: &[(&str, &str)],
        body: &[u8],
        cancelled: Option<&dyn Fn() -> bool>,
        lookup: impl FnOnce(HttpDeadline<'_>) -> io::Result<Vec<SocketAddr>>,
    ) -> io::Result<EgressResponse> {
        let start = Instant::now();
        let deadline = HttpDeadline {
            at: start + self.timeout,
            connect_at: Some(start + Duration::from_secs(5)),
            cancelled,
        };
        if url.scheme() != "https" || url.port() == Some(0) || url.fragment().is_some() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let response = exchange_via(url, "POST", headers, Some(body), &self.tls, || {
            SocketIo::open(deadline, None, |d| {
                let addresses = lookup(d)?;
                for addr in &addresses {
                    #[cfg(test)]
                    if self.allow_loopback && addr.ip().to_canonical().is_loopback() {
                        continue;
                    }
                    if !public_egress_ip(addr.ip()) {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "Blocked egress address",
                        ));
                    }
                }
                Ok(addresses)
            })
        })?;
        let outcome = if (200..300).contains(&response.status) {
            EgressResponse::Success(response.read_body(64 * 1024)?)
        } else {
            EgressResponse::Rejected {
                status: response.status,
                retry_after: response.retry_after,
            }
        };
        deadline.check()?;
        Ok(outcome)
    }
}

pub(super) fn http_request<'a>(
    url: &url::Url,
    method: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    deadline: HttpDeadline<'a>,
    tls: &Arc<rustls::ClientConfig>,
) -> io::Result<HttpResponse<impl Read + 'a>> {
    let response = exchange(url, method, headers, body, deadline, tls, None)?;
    deadline.check()?;
    Ok(response)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HubAuthState {
    Valid,
    MissingToken,
    OidcSignInRequired,
    OidcRoleForbidden,
    TokenRejected,
    AnonymousRejected,
}

#[derive(Clone, Copy)]
enum RpcStatus {
    Idle,
    Connected,
    Disconnected,
}

impl RpcStatus {
    fn wire(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Connected => "connected",
            Self::Disconnected => "disconnected",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct HubCapabilities {
    auth: HubAuthState,
    rpc_status: RpcStatus,
    sse_live: bool,
    pub(super) observation_current: bool,
}

impl HubCapabilities {
    pub(super) fn auth_valid(self) -> bool {
        self.auth == HubAuthState::Valid
    }

    pub(super) fn role_denied(self) -> bool {
        self.auth == HubAuthState::OidcRoleForbidden
    }

    pub(super) fn status(self) -> &'static str {
        if !self.auth_valid() {
            "auth_required"
        } else if self.sse_live {
            "connected"
        } else {
            match self.rpc_status {
                RpcStatus::Idle => "connecting",
                status => status.wire(),
            }
        }
    }

    pub(super) fn into_json(self) -> Value {
        json!({
            "status": self.status(),
            "auth_valid": self.auth_valid(),
            "auth_reason": match self.auth {
                HubAuthState::Valid => None,
                HubAuthState::MissingToken => Some("token_missing"),
                HubAuthState::OidcSignInRequired => Some("oidc_sign_in"),
                HubAuthState::OidcRoleForbidden => Some("oidc_role_denied"),
                HubAuthState::TokenRejected => Some("token_rejected"),
                HubAuthState::AnonymousRejected => Some("anonymous_rejected"),
            },
            "role_denied": self.role_denied(),
            "rpc_status": self.rpc_status.wire(),
            "sse_live": self.sse_live,
            "observation_current": self.observation_current,
        })
    }
}

struct RpcError {
    message: String,
    snapshot: Option<Value>,
}

impl From<String> for RpcError {
    fn from(message: String) -> Self {
        Self {
            message,
            snapshot: None,
        }
    }
}

impl RpcError {
    fn from_legacy(message: String) -> Self {
        let (_, snapshot) = legacy_hub_error(&message);
        Self { message, snapshot }
    }
}

fn oidc_role_denied(status: u16, error: &Value) -> bool {
    status == 403
        && error["code"].as_str().and_then(ErrorCode::from_wire) == Some(ErrorCode::Forbidden)
        && error["message"].as_str().is_some_and(|message| {
            super::http_boundary::is_oidc_role_denial(&hub_error(
                ErrorCode::Forbidden.wire(),
                message,
            ))
        })
}

#[derive(Clone)]
pub(super) struct CredentialRejection {
    pub(super) hash: String,
    role_denied: bool,
}

enum RequestRejection {
    Anonymous,
    Token(CredentialRejection),
}

struct ActiveCredential {
    bearer: Option<String>,
    expires_at: u64,
    rejection: Option<RequestRejection>,
}

impl ActiveCredential {
    fn rejected_token(&self) -> Option<&CredentialRejection> {
        match &self.rejection {
            Some(RequestRejection::Token(token)) => Some(token),
            _ => None,
        }
    }

    fn reject_token(&mut self, bearer: &str, role_denied: bool) -> bool {
        let hash = super::identity::hash(bearer);
        if self
            .rejected_token()
            .is_some_and(|r| r.hash == hash && (r.role_denied || !role_denied))
        {
            return false;
        }
        self.rejection = Some(RequestRejection::Token(CredentialRejection {
            hash,
            role_denied,
        }));
        true
    }
}

// Keep the latest proof of each value: a round trip can invalidate a control
// revision even when the final value agrees with the Directory again.
#[derive(Default)]
struct InboxObservations {
    credential_revision: u64,
    paused: u64,
    resumed: u64,
}

#[derive(Clone)]
pub struct HubClient {
    pub name: String,
    pub config: Value,
    endpoint: String,
    binding_url: Arc<Mutex<String>>,
    pub identity: Value,
    pub(super) authority_id: Arc<str>,
    route_trusted: Arc<AtomicBool>,
    directory_cache: Arc<Mutex<(u64, Vec<Value>)>>,
    observation_sequence: Arc<AtomicU64>,
    inbox_observations: Arc<Mutex<InboxObservations>>,
    directory_revision: Arc<AtomicU64>,
    // Serialize network writers without holding the cache lock used by UI projections.
    directory_updates: Arc<Mutex<()>>,
    server_clock: Arc<Mutex<Option<(u64, Instant)>>>,
    pub local: Option<Arc<HubEngine>>,
    // RPC reachability is independent of the optional event-stream hint.
    rpc_status: Arc<Mutex<RpcStatus>>,
    stream_live: Arc<AtomicBool>,
    reconnect_revision: Arc<AtomicU64>,
    channel_connection_revision: Arc<AtomicU64>,
    credential_revision: Arc<AtomicU64>,
    event_revision: Arc<AtomicU64>,
    event_wait: Arc<(Mutex<()>, std::sync::Condvar)>,
    local_event_wake: Arc<Mutex<Option<Arc<crate::support::WakePipe>>>>,
    directory_observed_at: Arc<Mutex<Option<Instant>>>,
    human_observed_at: Arc<Mutex<Option<Instant>>>,
    credentials: Arc<Mutex<ActiveCredential>>,
    pub closed: Arc<AtomicBool>,
    pub(super) commit_gate: Arc<Mutex<()>>,
    tls: Arc<rustls::ClientConfig>,
}
impl HubClient {
    pub fn new(name: String, config: Value, user: &str, local: Option<Arc<HubEngine>>) -> Self {
        let bearer = config["token"]
            .as_str()
            .filter(|token| config["authMode"] != "none" && super::config::valid_hub_token(token))
            .map(str::to_owned);
        let rpc_status = if local.is_some() {
            RpcStatus::Connected
        } else {
            RpcStatus::Idle
        };
        let endpoint = super::config::hub_authority_url(&config);
        Self {
            name,
            route_trusted: Arc::new(AtomicBool::new(
                endpoint != "local://" && config["trust"] == "trusted",
            )),
            binding_url: Arc::new(Mutex::new(
                super::config::configured_hub_url(&config).to_owned(),
            )),
            config,
            endpoint,
            identity: principal(user),
            authority_id: Arc::from(crate::plugins::random_uuid_v4()),
            credentials: Arc::new(Mutex::new(ActiveCredential {
                bearer,
                expires_at: u64::MAX,
                rejection: None,
            })),
            directory_cache: Arc::default(),
            observation_sequence: Arc::default(),
            inbox_observations: Arc::default(),
            directory_revision: Arc::new(AtomicU64::new(0)),
            directory_updates: Arc::new(Mutex::new(())),
            server_clock: Arc::new(Mutex::new(None)),
            local,
            rpc_status: Arc::new(Mutex::new(rpc_status)),
            stream_live: Arc::new(AtomicBool::new(false)),
            reconnect_revision: Arc::default(),
            channel_connection_revision: Arc::default(),
            credential_revision: Arc::default(),
            event_revision: Arc::new(AtomicU64::new(1)),
            event_wait: Arc::new((Mutex::new(()), std::sync::Condvar::new())),
            local_event_wake: Arc::new(Mutex::new(None)),
            directory_observed_at: Arc::new(Mutex::new(None)),
            human_observed_at: Arc::new(Mutex::new(None)),
            closed: Arc::new(AtomicBool::new(false)),
            commit_gate: Arc::default(),
            tls: HTTP_TLS.clone(),
        }
    }
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn binding_url(&self) -> String {
        self.lock_binding_url().clone()
    }
    pub(super) fn lock_binding_url(&self) -> std::sync::MutexGuard<'_, String> {
        self.binding_url.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub(super) fn matches_endpoint(&self, url: &str) -> bool {
        crate::plugins::canonical_hub_endpoint(url).as_deref() == Ok(self.endpoint())
    }

    pub fn route_trust(&self) -> super::config::HubTrust {
        if self.route_trusted.load(Ordering::Acquire) {
            super::config::HubTrust::Trusted
        } else {
            super::config::HubTrust::Untrusted
        }
    }
    pub(super) fn set_route_trust(&self, policy: super::config::HubTrust) {
        let trusted = policy == super::config::HubTrust::Trusted;
        if self.route_trusted.load(Ordering::Acquire) != trusted {
            let _guard = self.commit_gate.lock().unwrap_or_else(|e| e.into_inner());
            if self.route_trusted.swap(trusted, Ordering::AcqRel) != trusted {
                self.mutation();
            }
        }
    }
    pub fn rpc(&self, op: &str, params: &Value) -> Result<Value, String> {
        self.rpc_inner(op, params).map_err(|error| error.message)
    }

    fn rpc_inner(&self, op: &str, params: &Value) -> Result<Value, RpcError> {
        if self.closed.load(Ordering::SeqCst) {
            return Err("HUB_UNAVAILABLE: Hub disconnected".to_owned().into());
        }
        if let Some(local) = &self.local {
            return local
                .rpc(op, params, Some(&self.identity))
                .map_err(RpcError::from_legacy);
        }
        let bearer = {
            let credential = self
                .credentials
                .lock()
                .map_err(|_| "STATE_ERROR: Credentials lock poisoned".to_owned())?;
            self.admit_credentials(&credential)?;
            credential.bearer.clone()
        };
        let auth = authorization(bearer.as_deref()).map_err(|e| format!("INVALID_INPUT: {e}"))?;
        let url = crate::plugins::hub_endpoint_url(string(&self.config, "url"), "/v1/rpc")
            .map_err(|e| self.disconnected(e))?;
        let mut headers = vec![
            ("Content-Type", "application/json"),
            ("X-Cito-User", string(&self.identity, "owner_user")),
        ];
        if let Some(value) = auth.as_deref() {
            headers.push(("Authorization", value));
        }
        let cancelled = || self.request_cancelled();
        let deadline = HttpDeadline {
            at: Instant::now() + Duration::from_secs(if url.scheme() == "http" { 10 } else { 5 }),
            connect_at: None,
            cancelled: Some(&cancelled),
        };
        let body = json!({"op":op,"params":params}).to_string();
        let response = exchange(
            &url,
            "POST",
            &headers,
            Some(body.as_bytes()),
            deadline,
            &self.tls,
            Some(&self.event_wait.0),
        )
        .map_err(|e| self.disconnected(e))?;
        let status = response.status;
        if status == 401 {
            self.reject_request(bearer.as_deref(), false);
            let bytes = response.read_body(RPC_BODY_LIMIT).unwrap_or_default();
            return self.parse_rpc_response(status, &bytes, &bearer);
        }
        deadline.check().map_err(|e| self.disconnected(e))?;
        let bytes = if status == 202 && url.scheme() == "http" {
            Vec::new()
        } else {
            response
                .read_body(RPC_BODY_LIMIT)
                .map_err(|e| self.disconnected(e))?
        };
        deadline.check().map_err(|e| self.disconnected(e))?;
        self.parse_rpc_response(status, &bytes, &bearer)
    }
    fn request_cancelled(&self) -> bool {
        super::daemon::shutdown_requested() || self.closed.load(Ordering::SeqCst)
    }
    fn disconnected(&self, error: impl std::fmt::Display) -> String {
        if let Ok(mut status) = self.rpc_status.lock() {
            self.set_rpc_status(&mut status, RpcStatus::Disconnected);
        }
        format!("HUB_UNAVAILABLE: {error}")
    }
    fn parse_rpc_response(
        &self,
        status: u16,
        bytes: &[u8],
        bearer: &Option<String>,
    ) -> Result<Value, RpcError> {
        let response = serde_json::from_slice::<Value>(bytes).unwrap_or_default();
        let error = &response["error"];
        let detail = || {
            error["message"]
                .as_str()
                .or_else(|| response["message"].as_str())
                .unwrap_or("Hub rejected request")
        };
        // A rejected request cannot become an outage or a revision conflict via its body.
        if status == 401 {
            let (_, message) = super::http_boundary::coded_error(detail());
            return Err(hub_error(ErrorCode::Unauthorized.wire(), message.trim_start()).into());
        }
        let code = error["code"].as_str().and_then(ErrorCode::from_wire);
        let role_denial = self.config["authMode"] == "oidc" && oidc_role_denied(status, error);
        if role_denial {
            self.reject_request(bearer.as_deref(), true);
        } else if let Ok(mut state) = self.rpc_status.lock() {
            let next = if status < 500
                && code != Some(ErrorCode::AuthUnavailable)
                && (response["ok"] == true
                    || error["code"].is_string()
                    || error["message"].is_string())
            {
                RpcStatus::Connected
            } else {
                RpcStatus::Disconnected
            };
            self.set_rpc_status(&mut state, next);
        }
        if status != 200 || response["ok"] == false || !error.is_null() {
            let fallback = match status {
                403 => ErrorCode::Forbidden,
                200 | 500..=599 => ErrorCode::HubUnavailable,
                _ => ErrorCode::InvalidInput,
            };
            let message = hub_error(error["code"].as_str().unwrap_or(fallback.wire()), detail());
            if code == Some(ErrorCode::ControlRevisionConflict) && error["snapshot"].is_object() {
                return Err(RpcError {
                    message,
                    snapshot: Some(error["snapshot"].clone()),
                });
            }
            return Err(RpcError::from_legacy(message));
        }
        if response["ok"] != true {
            return Err("HUB_UNAVAILABLE: Invalid Hub RPC envelope"
                .to_owned()
                .into());
        }
        let result = response
            .get("result")
            .cloned()
            .ok_or_else(|| "HUB_UNAVAILABLE: Missing Hub RPC result".to_owned())?;
        self.accept_static_token(bearer);
        Ok(result)
    }
    fn set_rpc_status(&self, current: &mut RpcStatus, next: RpcStatus) {
        match (*current, next) {
            (RpcStatus::Idle | RpcStatus::Connected, RpcStatus::Disconnected) => {
                self.channel_connection_revision
                    .fetch_add(1, Ordering::Release);
                super::daemon::wake_daemon();
            }
            (RpcStatus::Disconnected, RpcStatus::Connected) => {
                self.reconnect_revision.fetch_add(1, Ordering::Release);
                super::daemon::wake_daemon();
            }
            _ => {}
        }
        *current = next;
    }

    fn reject_request(&self, bearer: Option<&str>, role_denied: bool) {
        // An old in-flight request must not reject a newly verified credential.
        let changed = self.credentials.lock().is_ok_and(|mut credential| {
            if credential.bearer.as_deref() != bearer {
                return false;
            }
            let changed = match bearer {
                Some(token) => credential.reject_token(token, role_denied),
                None if matches!(credential.rejection, Some(RequestRejection::Anonymous)) => false,
                None => {
                    credential.rejection = Some(RequestRejection::Anonymous);
                    true
                }
            };
            if changed {
                self.credential_revision.fetch_add(1, Ordering::Release);
            }
            changed
        });
        if changed {
            self.mutation();
        }
    }
    fn accept_static_token(&self, bearer: &Option<String>) {
        if self.config["authMode"] == "oidc" {
            return;
        }
        let cleared = self.credentials.lock().is_ok_and(|mut credential| {
            credential.bearer == *bearer && credential.rejection.take().is_some()
        });
        if cleared {
            self.mutation();
        }
    }
    pub fn has_bearer(&self) -> bool {
        self.credentials
            .lock()
            .is_ok_and(|credential| credential.bearer.is_some())
    }
    pub fn expires_at(&self) -> u64 {
        self.credentials
            .lock()
            .map(|credential| credential.expires_at)
            .unwrap_or(0)
    }
    pub(super) fn rejection(&self) -> Option<CredentialRejection> {
        self.credentials
            .lock()
            .ok()
            .and_then(|credential| credential.rejected_token().cloned())
    }
    #[cfg(test)]
    pub(crate) fn bearer(&self) -> Option<String> {
        self.credentials
            .lock()
            .ok()
            .and_then(|credential| credential.bearer.clone())
    }
    pub fn set_credentials(&self, bearer: Option<String>, expires_at: u64) {
        if let Ok(mut credential) = self.credentials.lock() {
            if credential.bearer != bearer {
                if self.credential_state(&credential) != HubAuthState::Valid || bearer.is_none() {
                    self.credential_revision.fetch_add(1, Ordering::Release);
                }
                credential.rejection = None;
            }
            credential.bearer = bearer;
            credential.expires_at = expires_at;
        }
    }
    pub(super) fn clear_credentials(
        &self,
        rejection: Option<CredentialRejection>,
    ) -> Result<(), String> {
        let mut credential = self
            .credentials
            .lock()
            .map_err(|_| "STATE_ERROR: Credentials lock poisoned")?;
        self.credential_revision.fetch_add(1, Ordering::Release);
        credential.bearer = None;
        credential.expires_at = 0;
        credential.rejection = rejection.map(RequestRejection::Token);
        Ok(())
    }
    /// Preserve the authority-owned observations and running stream on renewal.
    pub fn inherit_authority(&mut self, old: &Self) {
        let staged = self
            .credentials
            .lock()
            .map(|credential| (credential.bearer.clone(), credential.expires_at))
            .unwrap_or((None, 0));
        self.authority_id = old.authority_id.clone();
        self.binding_url = old.binding_url.clone();
        self.directory_cache = old.directory_cache.clone();
        self.observation_sequence = old.observation_sequence.clone();
        self.inbox_observations = old.inbox_observations.clone();
        self.directory_revision = old.directory_revision.clone();
        self.directory_updates = old.directory_updates.clone();
        self.server_clock = old.server_clock.clone();
        self.rpc_status = old.rpc_status.clone();
        self.stream_live = old.stream_live.clone();
        self.reconnect_revision = old.reconnect_revision.clone();
        self.channel_connection_revision = old.channel_connection_revision.clone();
        self.credential_revision = old.credential_revision.clone();
        self.event_revision = old.event_revision.clone();
        self.event_wait = old.event_wait.clone();
        self.local_event_wake = old.local_event_wake.clone();
        self.directory_observed_at = old.directory_observed_at.clone();
        self.human_observed_at = old.human_observed_at.clone();
        self.closed = old.closed.clone();
        self.commit_gate = old.commit_gate.clone();
        let policy = self.route_trust();
        self.route_trusted = old.route_trusted.clone();
        self.set_route_trust(policy);
        self.credentials = old.credentials.clone();
        self.set_credentials(staged.0, staged.1);
        let _guard = self.event_wait.0.lock().unwrap_or_else(|e| e.into_inner());
        self.event_wait.1.notify_all();
    }
    fn observation_recent(&self, now: Instant) -> bool {
        self.directory_observed_at.lock().is_ok_and(|at| {
            // A local Hub is reachable immediately, but absence is not evidence
            // until a complete directory snapshot has been observed.
            at.is_some_and(|at| {
                self.local.is_some() || now.duration_since(at) < Duration::from_secs(60)
            })
        })
    }
    pub(super) fn human_observation_current(&self, now: Instant) -> bool {
        self.auth_valid()
            && (self.local.is_some()
                || self.human_observed_at.lock().is_ok_and(|at| {
                    at.is_some_and(|at| now.duration_since(at) < Duration::from_secs(60))
                }))
    }
    pub(super) fn can_schedule_rpc(&self) -> bool {
        self.rpc_admission().is_ok()
    }

    pub(super) fn rpc_admission(&self) -> Result<(), String> {
        if self.local.is_some() {
            return Ok(());
        }
        let credential = self
            .credentials
            .lock()
            .map_err(|_| "STATE_ERROR: Credentials lock poisoned")?;
        self.admit_credentials(&credential)
    }

    fn admit_credentials(&self, credential: &ActiveCredential) -> Result<(), String> {
        match self.credential_state(credential) {
            HubAuthState::MissingToken => {
                Err("UNAUTHORIZED: Check the Hub access token in Settings → Hubs & Network".into())
            }
            HubAuthState::OidcRoleForbidden => Err(format!("FORBIDDEN: {OIDC_ROLE_DENIAL}")),
            HubAuthState::OidcSignInRequired => {
                Err("UNAUTHORIZED: Sign in to this Hub in Cito".into())
            }
            // Static and anonymous access can recover through validated server success.
            HubAuthState::Valid | HubAuthState::TokenRejected | HubAuthState::AnonymousRejected => {
                Ok(())
            }
        }
    }
    fn credential_state(&self, credential: &ActiveCredential) -> HubAuthState {
        if credential.rejected_token().is_some_and(|r| r.role_denied) {
            HubAuthState::OidcRoleForbidden
        } else if self.config["authMode"] == "token" && credential.bearer.is_none() {
            HubAuthState::MissingToken
        } else if self.config["authMode"] == "oidc"
            && (credential.bearer.is_none()
                || credential.rejection.is_some()
                || credential.expires_at <= crate::plugins::now_ms() / 1000)
        {
            HubAuthState::OidcSignInRequired
        } else if credential.rejection.is_none() {
            HubAuthState::Valid
        } else if credential.bearer.is_some() {
            HubAuthState::TokenRejected
        } else {
            HubAuthState::AnonymousRejected
        }
    }
    fn auth_state(&self) -> HubAuthState {
        if self.local.is_some() {
            return HubAuthState::Valid;
        }
        match self.credentials.lock() {
            Ok(credential) => self.credential_state(&credential),
            Err(_) => match self.config["authMode"].as_str() {
                Some("oidc") => HubAuthState::OidcSignInRequired,
                Some("token") => HubAuthState::TokenRejected,
                _ => HubAuthState::AnonymousRejected,
            },
        }
    }
    pub(super) fn auth_valid(&self) -> bool {
        self.auth_state() == HubAuthState::Valid
    }
    pub fn capabilities(&self) -> Value {
        self.capability_state().into_json()
    }
    pub(super) fn capability_state(&self) -> HubCapabilities {
        self.capabilities_at(Instant::now())
    }
    pub(super) fn carry_rpc_observation(&mut self, old: &Self) {
        // Copy rather than share: a cancelled old request cannot change the new slot.
        self.rpc_status = Arc::new(Mutex::new(old.rpc_observation()));
    }
    fn rpc_observation(&self) -> RpcStatus {
        self.rpc_status
            .lock()
            .map(|status| *status)
            .unwrap_or(RpcStatus::Disconnected)
    }
    fn capabilities_at(&self, now: Instant) -> HubCapabilities {
        let auth = self.auth_state();
        HubCapabilities {
            auth,
            rpc_status: self.rpc_observation(),
            sse_live: self.stream_live.load(Ordering::SeqCst),
            observation_current: auth == HubAuthState::Valid && self.observation_recent(now),
        }
    }
    pub fn connection_status(&self) -> String {
        self.capability_state().status().into()
    }
    pub fn cached_directory(&self) -> Vec<Value> {
        self.directory_observation().1
    }

    pub(super) fn directory_observation(&self) -> (u64, Vec<Value>) {
        self.directory_cache
            .lock()
            .map(|cache| {
                let (sequence, rows) = &*cache;
                let mut rows = rows.clone();
                if let Ok(clock) = self.server_clock.lock() {
                    if let Some((now, observed)) = *clock {
                        for row in &mut rows {
                            row["server_now_ms"] = json!(now.saturating_add(
                                observed.elapsed().as_millis().min(u64::MAX as u128) as u64
                            ));
                        }
                    }
                }
                (*sequence, rows)
            })
            .unwrap_or_default()
    }

    /// Authority-local observation order, never a clock comparison across Hubs.
    pub(super) fn observe_channels(&self) -> Result<Value, String> {
        let _update = self
            .directory_updates
            .lock()
            .map_err(|_| "STATE_ERROR: Directory update lock poisoned")?;
        let credential_revision = self.credential_revision.load(Ordering::Acquire);
        let result = self.rpc("human_channels_list", &json!({}))?;
        let rows = result["channels"]
            .as_array()
            .filter(|items| items.iter().all(Value::is_object))
            .ok_or("INVALID_INPUT: Channel inventory must contain an array of objects")?;
        let paused = rows.iter().find_map(|row| row["inbox_paused"].as_bool());
        if let Some(paused) = paused.filter(|_| result["status"] != "error" && self.auth_valid()) {
            let mut policy = self.inbox_observations.lock().map_err(|e| e.to_string())?;
            if policy.credential_revision != credential_revision {
                *policy = InboxObservations {
                    credential_revision,
                    ..Default::default()
                };
            }
            if paused {
                policy.paused = self.next_observation();
            } else {
                policy.resumed = self.next_observation();
            }
        }
        Ok(result)
    }

    pub(super) fn inbox_override(&self, directory: u64, prior: Option<bool>) -> Option<bool> {
        let policy = self.inbox_observations.lock().ok()?;
        if !self.auth_valid()
            || policy.credential_revision != self.credential_revision.load(Ordering::Acquire)
        {
            return None;
        }
        let contradicted = (policy.paused > directory && prior != Some(true))
            || (policy.resumed > directory && prior != Some(false));
        contradicted.then_some(policy.paused > policy.resumed)
    }

    fn next_observation(&self) -> u64 {
        self.observation_sequence.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub(super) fn channel_authority_revision(&self) -> (u64, u64) {
        (
            self.channel_connection_revision.load(Ordering::Acquire),
            self.credential_revision.load(Ordering::Acquire),
        )
    }

    pub(super) fn channel_rpc_current(&self) -> bool {
        !self.closed.load(Ordering::Acquire)
            && self.auth_valid()
            && matches!(self.rpc_observation(), RpcStatus::Connected)
    }

    pub fn server_now(&self) -> u64 {
        self.server_clock
            .lock()
            .ok()
            .and_then(|clock| *clock)
            .map(|(now, observed)| {
                now.saturating_add(observed.elapsed().as_millis().min(u64::MAX as u128) as u64)
            })
            .unwrap_or(0)
    }
    fn observe_server_clock(&self, response: &Value) {
        if let Some(now) = response["server_now_ms"].as_u64() {
            if let Ok(mut clock) = self.server_clock.lock() {
                let previous = clock
                    .map(|(time, observed)| {
                        time.saturating_add(
                            observed.elapsed().as_millis().min(u64::MAX as u128) as u64
                        )
                    })
                    .unwrap_or(0);
                *clock = Some((now.max(previous), Instant::now()));
            }
        }
    }
    pub fn directory_revision(&self) -> u64 {
        self.directory_revision.load(Ordering::Acquire)
    }
    pub(super) fn reconnect_revision(&self) -> u64 {
        self.reconnect_revision.load(Ordering::Acquire)
    }
    pub fn event_revision(&self) -> u64 {
        self.event_revision.load(Ordering::Acquire)
    }
    fn mutation(&self) {
        {
            let _guard = self.event_wait.0.lock().unwrap_or_else(|e| e.into_inner());
            self.event_revision.fetch_add(1, Ordering::Release);
            self.event_wait.1.notify_all();
        }
        super::daemon::wake_daemon();
    }
    pub fn wait_for_event(&self, revision: u64, deadline: Instant) {
        let guard = self.event_wait.0.lock().unwrap_or_else(|e| e.into_inner());
        let _ = self
            .event_wait
            .1
            .wait_timeout_while(
                guard,
                deadline.saturating_duration_since(Instant::now()),
                |_| self.event_revision() == revision && !self.closed.load(Ordering::SeqCst),
            )
            .unwrap_or_else(|e| e.into_inner());
    }
    pub fn close(&self) {
        if let Ok(_guard) = self.event_wait.0.lock() {
            self.closed.store(true, Ordering::SeqCst);
            self.event_wait.1.notify_all();
            if let Ok(wake) = self.local_event_wake.lock() {
                if let Some(wake) = &*wake {
                    wake.notify();
                }
            }
        }
    }
    fn open_events<'a>(
        &'a self,
        url: &url::Url,
        bearer: Option<&str>,
        tls: &Arc<rustls::ClientConfig>,
        cancelled: &'a dyn Fn() -> bool,
    ) -> io::Result<HttpResponse<Box<dyn HttpIo + 'a>>> {
        let auth = authorization(bearer)?;
        let mut headers = vec![
            ("Accept", "text/event-stream"),
            ("X-Cito-User", string(&self.identity, "owner_user")),
        ];
        if let Some(value) = auth.as_deref() {
            headers.push(("Authorization", value));
        }
        let deadline = HttpDeadline {
            at: Instant::now() + Duration::from_secs(5),
            connect_at: None,
            cancelled: Some(cancelled),
        };
        let mut response = exchange(
            url,
            "GET",
            &headers,
            None,
            deadline,
            tls,
            Some(&self.event_wait.0),
        )?;
        if response.status == 200 {
            deadline.check()?;
            if !response.event_stream {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Invalid event stream media type",
                ));
            }
            response.body.reader.get_mut().start_streaming();
        }
        Ok(response)
    }
    pub fn start_events(&self) -> Option<thread::JoinHandle<()>> {
        self.start_events_with(Duration::from_secs(90), self.tls.clone())
    }
    fn start_events_with(
        &self,
        idle_timeout: Duration,
        tls: Arc<rustls::ClientConfig>,
    ) -> Option<thread::JoinHandle<()>> {
        if let Some(local) = &self.local {
            let mut subscription = local.subscribe(Some(self.identity.clone())).ok()?;
            if let Ok(mut wake) = self.local_event_wake.lock() {
                *wake = Some(subscription.wake.clone());
            }
            let client = self.clone();
            client.stream_live.store(true, Ordering::SeqCst);
            return Some(thread::spawn(move || {
                while !client.closed.load(Ordering::SeqCst) {
                    let mut fds = [libc::pollfd {
                        fd: subscription.wake.read_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    }];
                    let _ = crate::support::poll_until(&mut fds, None);
                    subscription.wake.drain();
                    let mut changed = false;
                    let disconnected = loop {
                        match subscription.try_recv() {
                            Ok(_) => changed = true,
                            Err(std::sync::mpsc::TryRecvError::Empty) => break false,
                            Err(std::sync::mpsc::TryRecvError::Disconnected) => break true,
                        }
                    };
                    if changed {
                        client.mutation();
                    }
                    if disconnected && !client.closed.load(Ordering::SeqCst) {
                        let Some(local) = &client.local else {
                            client.mutation();
                            break;
                        };
                        let Ok(next) = local.subscribe(Some(client.identity.clone())) else {
                            client.mutation();
                            break;
                        };
                        client
                            .channel_connection_revision
                            .fetch_add(1, Ordering::Release);
                        subscription = next;
                        if let Ok(mut wake) = client.local_event_wake.lock() {
                            *wake = Some(subscription.wake.clone());
                            if client.closed.load(Ordering::SeqCst) {
                                subscription.wake.notify();
                            }
                        }
                        client.mutation();
                    }
                }
                client.stream_live.store(false, Ordering::SeqCst);
            }));
        }
        let url =
            crate::plugins::hub_endpoint_url(string(&self.config, "url"), "/v1/events").ok()?;
        let client = self.clone();
        Some(thread::spawn(move || {
            let mut backoff = crate::support::RetryBackoff::default();
            let mut reconnect = false;
            let cancelled = || client.request_cancelled();
            while !client.request_cancelled() {
                let bearer = {
                    let guard = client
                        .event_wait
                        .0
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    let _guard = client
                        .event_wait
                        .1
                        .wait_while(guard, |_| {
                            !cancelled()
                                && client.credentials.lock().is_ok_and(|credential| {
                                    client.admit_credentials(&credential).is_err()
                                })
                        })
                        .unwrap_or_else(|e| e.into_inner());
                    if cancelled() {
                        break;
                    }
                    let Ok(credential) = client.credentials.lock() else {
                        break;
                    };
                    if client.admit_credentials(&credential).is_err() {
                        continue;
                    }
                    credential.bearer.clone()
                };
                let response = client.open_events(&url, bearer.as_deref(), &tls, &cancelled);
                let status = response.as_ref().ok().map(|response| response.status);
                if status == Some(401) {
                    client.reject_request(bearer.as_deref(), false);
                }
                let body = match response {
                    Ok(response) if response.status == 200 => Some(response.body),
                    Ok(response)
                        if response.status == 403 && client.config["authMode"] == "oidc" =>
                    {
                        if response
                            .read_body(64 * 1024)
                            .ok()
                            .and_then(|body| serde_json::from_slice::<Value>(&body).ok())
                            .is_some_and(|value| oidc_role_denied(403, &value["error"]))
                        {
                            client.reject_request(bearer.as_deref(), true);
                            reconnect = true;
                            continue;
                        }
                        None
                    }
                    _ => None,
                };
                if let Some(body) = body {
                    client.stream_live.store(true, Ordering::SeqCst);
                    client.accept_static_token(&bearer);
                    if reconnect {
                        client.reconnect_revision.fetch_add(1, Ordering::Release);
                        client
                            .channel_connection_revision
                            .fetch_add(1, Ordering::Release);
                        client.mutation();
                    }
                    let mut reader = BufReader::new(body);
                    let connected = Instant::now();
                    let mut last_input = connected;
                    // Only the SSE field name matters. Consume each fragment before
                    // checking cancellation, even for an unterminated data line.
                    let mut prefix = Vec::with_capacity(5);
                    while !client.closed.load(Ordering::SeqCst)
                        && last_input.elapsed() < idle_timeout
                    {
                        let bytes = match reader.fill_buf() {
                            Ok([]) => break,
                            Ok(bytes) => bytes,
                            Err(e)
                                if matches!(
                                    e.kind(),
                                    io::ErrorKind::TimedOut
                                        | io::ErrorKind::WouldBlock
                                        | io::ErrorKind::Interrupted
                                ) =>
                            {
                                continue
                            }
                            Err(_) => break,
                        };
                        last_input = Instant::now();
                        let newline = bytes.iter().position(|b| *b == b'\n');
                        let n = newline.map_or(bytes.len(), |i| i + 1);
                        prefix.extend_from_slice(&bytes[..n.min(5 - prefix.len())]);
                        reader.consume(n);
                        if newline.is_some() {
                            if prefix == b"data:" {
                                backoff.reset();
                                client.mutation();
                            } else if connected.elapsed() >= Duration::from_secs(30) {
                                backoff.reset();
                            }
                            prefix.clear();
                        }
                    }
                }
                client.stream_live.store(false, Ordering::SeqCst);
                reconnect = true;
                if matches!(status, Some(401 | 409)) {
                    let guard = client
                        .event_wait
                        .0
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    let _guard = client
                        .event_wait
                        .1
                        .wait_while(guard, |_| {
                            !client.closed.load(Ordering::SeqCst)
                                && client.credentials.lock().is_ok_and(|credential| {
                                    credential.bearer == bearer
                                        && (status != Some(401) || credential.rejection.is_some())
                                })
                        })
                        .unwrap_or_else(|e| e.into_inner());
                    continue;
                }
                if client.closed.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(guard) = client.event_wait.0.lock() {
                    let _ = client
                        .event_wait
                        .1
                        .wait_timeout_while(guard, backoff.failed(), |_| {
                            !client.closed.load(Ordering::SeqCst)
                        });
                }
            }
        }))
    }
    pub fn human_request(&self, op: &str, params: &Value) -> Result<Value, String> {
        let _update = self
            .directory_updates
            .lock()
            .map_err(|_| "STATE_ERROR: Directory update lock poisoned")?;
        let result = match self.rpc_inner(op, params) {
            Ok(value) => value,
            Err(error) => {
                if let Some(state) = error.snapshot {
                    self.cache_human(&state);
                }
                return Err(error.message);
            }
        };
        if !result["record"].is_object() || !result["record"]["listener_id"].is_string() {
            return Err("HUB_UNAVAILABLE: Invalid Human response".into());
        }
        self.cache_human(&result);
        Ok(result)
    }
    fn cache_human(&self, result: &Value) {
        if !result["record"]["listener_id"].is_string() {
            return;
        }
        self.observe_server_clock(result);
        if let Ok(mut observed) = self.human_observed_at.lock() {
            *observed = Some(Instant::now());
        }
        if result["record"].is_object() {
            let mut record = result["record"].clone();
            if let Some(fields) = record.as_object_mut() {
                fields.remove("server_now_ms");
            }
            if let Ok(mut cache) = self.directory_cache.lock() {
                cache.0 = self.next_observation();
                cache
                    .1
                    .retain(|row| row["listener_id"] != record["listener_id"]);
                cache.1.push(record);
                self.directory_revision.fetch_add(1, Ordering::Release);
            }
        }
    }
    pub(super) fn sent_sequence(&self, signal_id: &str) -> Result<Option<u64>, String> {
        let row = match self.rpc("sent_receipt", &json!({"signal_id":signal_id})) {
            Ok(row) if !row.is_null() => row,
            Ok(_) => return Ok(None),
            // Older Hubs reject this operation. With no proof of publication,
            // use ordinary target admission and idempotent publish on the same Hub.
            Err(e) if legacy_hub_error(&e).0 == ErrorCode::InvalidInput => return Ok(None),
            Err(e) => return Err(e),
        };
        row["seq"]
            .as_i64()
            .filter(|&n| n > 0 && row["signal_id"] == signal_id)
            .map(|n| Some(n as u64))
            .ok_or_else(|| "HUB_UNAVAILABLE: Invalid sent receipt".into())
    }
    pub fn kv_get(&self, id: &str) -> Result<Option<(Value, u64)>, String> {
        let value = self.rpc("kv_get", &json!({"key":id}))?;
        self.observe_server_clock(&value);
        if value.is_null() {
            return Ok(None);
        }
        if value["forbidden_scope"] == true {
            return Err("FORBIDDEN_TARGET_SCOPE: Target is private".into());
        }
        let bytes = STANDARD
            .decode(string(&value, "value_b64"))
            .map_err(|e| e.to_string())?;
        let record: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        Ok(Some((record, value["revision"].as_u64().unwrap_or(0))))
    }
    pub fn kv_save(&self, id: &str, value: &Value, revision: Option<u64>) -> Result<Value, String> {
        let mut value = value.clone();
        if let Some(fields) = value.as_object_mut() {
            fields.remove("server_now_ms");
        }
        let data = STANDARD.encode(serde_json::to_vec(&value).map_err(|e| e.to_string())?);
        self.rpc(
            if revision.is_some() {
                "kv_update"
            } else {
                "kv_create"
            },
            &json!({"key":id,"data_b64":data,"revision":revision.unwrap_or(0)}),
        )
    }
    pub fn directory(&self) -> Result<Vec<Value>, String> {
        let _update = self
            .directory_updates
            .lock()
            .map_err(|_| "STATE_ERROR: Directory update lock poisoned")?;
        let mut cursor: Option<String> = None;
        let mut rows = Vec::new();
        let server_now = loop {
            let raw = self.rpc("kv_snapshot", &json!({"after_key":cursor}))?;
            if !raw["next_cursor"].is_null() && !raw["next_cursor"].is_string() {
                return Err("HUB_UNAVAILABLE: Invalid snapshot cursor".into());
            }
            let items = raw
                .as_array()
                .or_else(|| raw["entries"].as_array())
                .ok_or("HUB_UNAVAILABLE: Missing directory entries")?;
            for item in items {
                if let Some(id) = item["listener_id"].as_str() {
                    if !id.is_empty() {
                        rows.push(item.clone());
                    }
                    continue;
                }
                if raw.is_array() && item.get("value_b64").is_none() {
                    continue;
                }
                let data = STANDARD
                    .decode(
                        item["value_b64"]
                            .as_str()
                            .ok_or("HUB_UNAVAILABLE: Missing directory record")?,
                    )
                    .map_err(|e| e.to_string())?;
                // KV also carries arbitrary bytes and non-registration JSON.
                if let Ok(row) = serde_json::from_slice::<Value>(&data) {
                    if row["listener_id"].as_str().is_some_and(|id| !id.is_empty()) {
                        rows.push(row);
                    }
                }
            }
            let next = raw["next_cursor"].as_str().map(str::to_owned);
            if next.is_some() && next <= cursor {
                return Err("HUB_UNAVAILABLE: Snapshot cursor did not advance".into());
            }
            cursor = next;
            if cursor.is_none() {
                self.observe_server_clock(&raw);
                break raw["server_now_ms"].as_u64();
            }
        };
        if server_now.is_some() {
            for fields in rows.iter_mut().filter_map(Value::as_object_mut) {
                fields.remove("server_now_ms");
            }
        }
        if let Ok(mut cache) = self.directory_cache.lock() {
            cache.0 = self.next_observation();
            if cache.1 != rows {
                cache.1 = rows.clone();
                self.directory_revision.fetch_add(1, Ordering::Release);
            }
        }
        let now = Instant::now();
        if let Ok(mut observed) = self.directory_observed_at.lock() {
            *observed = Some(now);
        }
        if let Ok(mut observed) = self.human_observed_at.lock() {
            *observed = Some(now);
        }
        if let Some(now) = server_now {
            for row in &mut rows {
                row["server_now_ms"] = json!(now);
            }
        }
        Ok(rows)
    }
}
