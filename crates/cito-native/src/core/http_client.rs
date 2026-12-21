//! Bounded HTTP connections, response framing and outbound HTTPS deliveries.
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, LazyLock, Mutex};
use std::thread;
use std::time::{Duration, Instant};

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

    pub(super) fn check(self) -> io::Result<()> {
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

pub(super) fn socket_ready(fd: RawFd, events: i16, until: Instant) -> io::Result<bool> {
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

pub(super) static HTTP_TLS: LazyLock<Arc<rustls::ClientConfig>> = LazyLock::new(|| {
    Arc::new(
        rustls::ClientConfig::builder()
            .with_root_certificates(rustls::RootCertStore::from_iter(
                webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
            ))
            .with_no_client_auth(),
    )
});

pub(super) struct SocketIo<'a> {
    socket: TcpStream,
    deadline: HttpDeadline<'a>,
    write_gate: Option<&'a Mutex<()>>,
    streaming: Option<(Arc<crate::support::WakePipe>, Duration)>,
}

impl<'a> SocketIo<'a> {
    pub(super) fn open(
        deadline: HttpDeadline<'a>,
        write_gate: Option<&'a Mutex<()>>,
        lookup: impl FnOnce(HttpDeadline<'a>) -> io::Result<Vec<SocketAddr>>,
        tls: Option<(
            &Arc<rustls::ClientConfig>,
            rustls::pki_types::ServerName<'static>,
        )>,
    ) -> io::Result<Box<dyn HttpIo + 'a>> {
        let connecting = deadline.connecting();
        let mut addresses = lookup(connecting)?.into_iter();
        let mut error = io::Error::new(io::ErrorKind::NotConnected, "HTTP address unavailable");
        let mut handshake_error = None;
        // Fail over only before writing any HTTP bytes, never replay a request.
        while let Some(address) = addresses.next() {
            connecting.check()?;
            let last = addresses.len() == 0;
            let attempt = Duration::from_millis(if last { 1500 } else { 500 });
            let socket = match connect(
                address,
                HttpDeadline {
                    at: connecting.at.min(Instant::now() + attempt),
                    ..connecting
                },
            ) {
                Ok(socket) => socket,
                Err(e) => {
                    error = e;
                    continue;
                }
            };
            let mut io = Self {
                socket,
                deadline,
                write_gate,
                streaming: None,
            };
            let Some((config, name)) = &tls else {
                return Ok(Box::new(io));
            };
            let mut connection = rustls::ClientConnection::new((*config).clone(), name.clone())
                .map_err(io::Error::other)?;
            io.deadline = connecting;
            if !last {
                io.deadline.at = connecting
                    .at
                    .min(Instant::now() + Duration::from_millis(1500));
            }
            if let Err(e) = connection.complete_io(&mut io).and_then(|_| io.check()) {
                handshake_error = Some(e);
                continue;
            }
            io.deadline = deadline;
            return Ok(Box::new(rustls::StreamOwned::new(connection, io)));
        }
        connecting.check()?;
        Err(handshake_error.unwrap_or(error))
    }

    fn check(&self) -> io::Result<()> {
        if self.streaming.is_some() {
            check_cancelled(self.deadline.cancelled)
        } else {
            self.deadline.check()
        }
    }

    fn wait(&self, events: i16) -> io::Result<()> {
        if let Some((wake, idle)) = &self.streaming {
            let mut fds = [
                libc::pollfd {
                    fd: self.socket.as_raw_fd(),
                    events,
                    revents: 0,
                },
                libc::pollfd {
                    fd: wake.read_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            if !crate::support::poll_until(&mut fds, Some(Instant::now() + *idle))
                .map_err(io::Error::other)?
            {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if fds[1].revents != 0 {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
        } else {
            socket_ready(
                self.socket.as_raw_fd(),
                events,
                self.deadline.at.min(Instant::now() + IO_SLICE),
            )?;
        }
        self.check()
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

pub(super) trait HttpIo: Read + Write {
    fn start_streaming(&mut self, wake: Arc<crate::support::WakePipe>, idle: Duration);
}
impl HttpIo for SocketIo<'_> {
    fn start_streaming(&mut self, wake: Arc<crate::support::WakePipe>, idle: Duration) {
        self.streaming = Some((wake, idle));
    }
}
impl HttpIo for rustls::StreamOwned<rustls::ClientConnection, SocketIo<'_>> {
    fn start_streaming(&mut self, wake: Arc<crate::support::WakePipe>, idle: Duration) {
        self.sock.start_streaming(wake, idle);
    }
}

pub(super) struct HttpResponse<R> {
    pub status: u16,
    event_stream: bool,
    retry_after: Option<String>,
    pub(super) body: ResponseBody<R>,
}

impl HttpResponse<Box<dyn HttpIo + '_>> {
    pub(super) fn start_event_stream(
        &mut self,
        wake: Arc<crate::support::WakePipe>,
        idle: Duration,
    ) -> io::Result<()> {
        if !self.event_stream {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid event stream media type",
            ));
        }
        self.body.reader.get_mut().start_streaming(wake, idle);
        Ok(())
    }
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

pub(super) struct ResponseBody<R> {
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
    // Interim and final headers share a byte budget and a single buffered reader.
    let mut headers = reader.by_ref().take(HEADER_LIMIT);
    let mut line = String::new();
    loop {
        line.clear();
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
            (_, _, 101) => return Err(invalid("HTTP protocol upgrades are not supported")),
            (_, _, 100..=199) => continue,
            (_, _, 204 | 304) => Framing::Length(0),
            (true, None, _) => Framing::Chunked(Chunks::default()),
            (false, Some(n), _) => Framing::Length(n),
            (false, None, _) => Framing::CloseDelimited,
        };
        return Ok(HttpResponse {
            status,
            event_stream: event_stream.unwrap_or(false),
            retry_after,
            body: ResponseBody { reader, framing },
        });
    }
}

pub(super) fn exchange<'a>(
    url: &url::Url,
    method: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    deadline: HttpDeadline<'a>,
    tls: &Arc<rustls::ClientConfig>,
    write_gate: Option<&'a Mutex<()>>,
) -> io::Result<HttpResponse<Box<dyn HttpIo + 'a>>> {
    exchange_via(url, method, headers, body, deadline, tls, |tls| {
        SocketIo::open(deadline, write_gate, |d| resolve(url, d), tls)
    })
}

fn exchange_via<'a>(
    url: &url::Url,
    method: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    deadline: HttpDeadline<'a>,
    tls: &Arc<rustls::ClientConfig>,
    open: impl FnOnce(
        Option<(
            &Arc<rustls::ClientConfig>,
            rustls::pki_types::ServerName<'static>,
        )>,
    ) -> io::Result<Box<dyn HttpIo + 'a>>,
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
    let mut stream = if url.scheme() == "https" {
        // URL hosts bracket IPv6 literals; rustls expects the unbracketed IP.
        let host = url
            .host_str()
            .ok_or(io::ErrorKind::InvalidInput)?
            .trim_matches(['[', ']']);
        let name =
            rustls::pki_types::ServerName::try_from(host.to_owned()).map_err(io::Error::other)?;
        open(Some((tls, name)))?
    } else {
        open(None)?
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
pub(super) fn public_egress_ip(ip: IpAddr) -> bool {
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
        self.post_with_options(url, headers, body, None, true, |d| resolve(url, d))
    }

    /// Like [`Self::post`], but aborts with `ConnectionAborted` when `cancelled` returns true.
    pub fn post_cancellable(
        &self,
        url: &url::Url,
        headers: &[(&str, &str)],
        body: &[u8],
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<EgressResponse> {
        self.post_with_options(url, headers, body, Some(cancelled), true, |d| {
            resolve(url, d)
        })
    }

    /// Settle on the final status and headers without consuming a success body.
    pub(super) fn post_status(
        &self,
        url: &url::Url,
        headers: &[(&str, &str)],
        body: &[u8],
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<EgressResponse> {
        self.post_with_options(url, headers, body, Some(cancelled), false, |d| {
            resolve(url, d)
        })
    }

    #[cfg(test)]
    pub(super) fn post_with_lookup(
        &self,
        url: &url::Url,
        headers: &[(&str, &str)],
        body: &[u8],
        lookup: impl FnOnce(HttpDeadline<'_>) -> io::Result<Vec<SocketAddr>>,
    ) -> io::Result<EgressResponse> {
        self.post_with_options(url, headers, body, None, true, lookup)
    }

    fn post_with_options(
        &self,
        url: &url::Url,
        headers: &[(&str, &str)],
        body: &[u8],
        cancelled: Option<&dyn Fn() -> bool>,
        read_body: bool,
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
        let response = exchange_via(
            url,
            "POST",
            headers,
            Some(body),
            deadline,
            &self.tls,
            |tls| {
                SocketIo::open(
                    deadline,
                    None,
                    |d| {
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
                    },
                    tls,
                )
            },
        )?;
        let outcome = if (200..300).contains(&response.status) {
            EgressResponse::Success(if read_body {
                response.read_body(64 * 1024)?
            } else {
                Vec::new()
            })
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
