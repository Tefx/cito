//! Shared browser boundary for the native HTTP listeners.
use std::collections::HashMap;
use std::io::{BufRead, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};
use url::{Host, Url};

pub(super) const PEER_CLOSED: &str = "Connection closed by peer before HTTP response";

pub(super) struct RequestHead {
    pub method: String,
    pub target: String,
    pub headers: HashMap<String, String>,
    pub length: usize,
}

pub(super) fn read_head(
    reader: &mut impl BufRead,
    header_limit: u64,
) -> Result<RequestHead, (u16, &'static str)> {
    let mut line = String::new();
    reader
        .by_ref()
        .take(8193)
        .read_line(&mut line)
        .map_err(|_| (400, "Invalid request line"))?;
    if line.is_empty() {
        return Err((400, PEER_CLOSED));
    }
    if line.len() > 8192 {
        return Err((400, "Request line too long"));
    }
    let parts = line.split_whitespace().collect::<Vec<_>>();
    if parts.len() != 3 || parts[2] != "HTTP/1.1" {
        return Err((400, "Malformed HTTP request"));
    }
    let (path, query) = parts[1].split_once('?').unwrap_or((parts[1], ""));
    if url::form_urlencoded::parse(query.as_bytes()).any(|(name, _)| {
        matches!(
            name.to_ascii_lowercase().as_str(),
            "token"
                | "access_token"
                | "refresh_token"
                | "id_token"
                | "bearer"
                | "bearer_token"
                | "hub_token"
                | "client_secret"
                | "client_assertion"
                | "api-key"
                | "api_key"
                | "apikey"
                | "authorization"
                | "password"
                | "credential"
                | "code"
                | "x-cito-token"
        )
    }) {
        return Err((400, "Credentials are not allowed in the request URL"));
    }
    let mcp = path.ends_with("/mcp");
    let header_limit = header_limit.min(65_536);
    let method = parts[0].to_owned();
    let target = parts[1].to_owned();
    let mut headers = HashMap::new();
    let mut size = 0;
    loop {
        let mut line = String::new();
        let bytes = reader
            .by_ref()
            .take(header_limit - size + 1)
            .read_line(&mut line)
            .map_err(|_| (400, "Invalid HTTP header"))?;
        size += bytes as u64;
        if size > header_limit {
            return Err((431, "Headers too large"));
        }
        if bytes == 0 {
            return Err((400, "Truncated HTTP headers"));
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        let (key, value) = line.split_once(':').ok_or((400, "Malformed HTTP header"))?;
        if key.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
        {
            return Err((400, "Invalid HTTP header name"));
        }
        let key = key.to_ascii_lowercase();
        if key == "transfer-encoding" {
            return Err((
                if mcp { 413 } else { 400 },
                "Transfer-Encoding is not supported",
            ));
        }
        let value = value
            .strip_suffix('\n')
            .ok_or((400, "Truncated HTTP header"))?;
        let value = value
            .strip_suffix('\r')
            .unwrap_or(value)
            .trim_matches([' ', '\t']);
        if value.bytes().any(|b| b.is_ascii_control() && b != b'\t') {
            return Err((400, "Invalid HTTP header value"));
        }
        if headers.insert(key, value.to_owned()).is_some() {
            return Err((400, "Duplicate header"));
        }
    }
    let length = headers
        .get("content-length")
        .map(|value| {
            value
                .parse::<usize>()
                .ok()
                .filter(|_| !value.starts_with('+'))
                .ok_or((400, "Invalid Content-Length"))
        })
        .transpose()?
        .unwrap_or(0);
    if mcp && length > 1_048_576 {
        return Err((413, "Request body exceeds 1 MiB"));
    }
    Ok(RequestHead {
        method,
        target,
        headers,
        length,
    })
}

// Keep the wire spelling and HTTP mapping together. Only the legacy HubEngine
// and verifier adapters decode string prefixes; unknown errors fail closed.
macro_rules! error_codes {
    ($($variant:ident => $wire:literal, $status:literal;)*) => {
        #[derive(Clone, Copy, PartialEq, Eq)]
        pub(super) enum ErrorCode { $($variant),* }

        impl ErrorCode {
            pub(super) fn from_wire(code: &str) -> Option<Self> {
                match code {
                    $($wire => Some(Self::$variant),)*
                    _ => None,
                }
            }

            pub(super) fn wire(self) -> &'static str {
                match self { $(Self::$variant => $wire,)* }
            }

            pub(super) fn status(self) -> u16 {
                match self { $(Self::$variant => $status,)* }
            }
        }
    };
}

error_codes! {
    AmbiguousCaller => "AMBIGUOUS_CALLER", 400;
    AmbiguousReply => "AMBIGUOUS_REPLY", 400;
    AuthUnavailable => "AUTH_UNAVAILABLE", 503;
    AuthorizationViolation => "AUTHORIZATION_VIOLATION", 401;
    BindingRequired => "BINDING_REQUIRED", 400;
    ChannelAuthorityMismatch => "CHANNEL_AUTHORITY_MISMATCH", 409;
    Conflict => "CONFLICT", 400;
    ControlRevisionConflict => "CONTROL_REVISION_CONFLICT", 409;
    DestinationInUse => "DESTINATION_IN_USE", 400;
    DeviceUpgradeRequired => "DEVICE_UPGRADE_REQUIRED", 400;
    Forbidden => "FORBIDDEN", 403;
    ForbiddenTargetScope => "FORBIDDEN_TARGET_SCOPE", 403;
    HostHubBindFailed => "HOST_HUB_BIND_FAILED", 400;
    HubDisabled => "HUB_DISABLED", 400;
    HubUnavailable => "HUB_UNAVAILABLE", 400;
    IdempotencyConflict => "IDEMPOTENCY_CONFLICT", 400;
    InternalError => "INTERNAL_ERROR", 500;
    InvalidInput => "INVALID_INPUT", 400;
    MessageNotFound => "10037", 404;
    StreamNotFound => "10059", 404;
    KvRevisionConflict => "10071", 409;
    ListenerNotFound => "LISTENER_NOT_FOUND", 404;
    ListenerExpired => "LISTENER_EXPIRED", 404;
    NotFound => "NOT_FOUND", 404;
    OidcLoginTimeout => "OIDC_LOGIN_TIMEOUT", 400;
    PermissionsViolation => "PERMISSIONS_VIOLATION", 403;
    PluginExecFailed => "PLUGIN_EXEC_FAILED", 400;
    ResourceLimit => "RESOURCE_LIMIT", 400;
    SelfSendForbidden => "SELF_SEND_FORBIDDEN", 400;
    StaleDiscovery => "STALE_DISCOVERY", 400;
    StaleGeneration => "STALE_GENERATION", 400;
    StateError => "STATE_ERROR", 500;
    Unauthorized => "UNAUTHORIZED", 401;
    Unavailable => "UNAVAILABLE", 503;
}

pub(super) const OIDC_ROLE_DENIAL: &str = "Account lacks required OIDC role";

pub(super) fn is_oidc_role_denial(error: &str) -> bool {
    let (code, message) = coded_error(error);
    code == ErrorCode::Forbidden.wire() && message.trim() == OIDC_ROLE_DENIAL
}

// HubEngine still returns legacy string errors for in-process callers.
pub(super) fn legacy_hub_error(error: &str) -> (ErrorCode, Option<serde_json::Value>) {
    let (prefix, detail) = coded_error(error);
    let code = ErrorCode::from_wire(prefix).unwrap_or(ErrorCode::InternalError);
    let snapshot = if code == ErrorCode::ControlRevisionConflict {
        serde_json::from_str(detail)
            .ok()
            .filter(serde_json::Value::is_object)
    } else {
        None
    };
    (code, snapshot)
}

// The daemon's public MCP error envelope also carries codes outside the Hub RPC domain.
pub(super) fn coded_error(error: &str) -> (&str, &str) {
    error
        .split_once(':')
        .filter(|(code, _)| {
            !code.is_empty()
                && code
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        })
        .unwrap_or(("INTERNAL_ERROR", error))
}

/// Wrap a blocking connection *below* its BufReader so fragmented lines and bodies
/// share an absolute cutoff, rather than starting a fresh timeout for each syscall.
/// Use a separate deadline for the response on a connection that will be closed.
pub(super) struct DeadlineStream<'a> {
    pub stream: &'a TcpStream,
    pub until: Instant,
}

impl<'a> DeadlineStream<'a> {
    /// Convert a verified JWT's Unix expiration to a monotonic deadline once per frame.
    pub(super) fn clamped(stream: &'a TcpStream, until: Instant, expires_at: Option<f64>) -> Self {
        let now = Instant::now();
        let until = expires_at.map_or(until, |exp| {
            let remaining = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|time| exp - time.as_secs_f64())
                .unwrap_or_default();
            let budget = until.saturating_duration_since(now);
            if remaining >= budget.as_secs_f64() {
                until
            } else {
                now + Duration::try_from_secs_f64(remaining).unwrap_or_default()
            }
        });
        Self { stream, until }
    }

    fn remaining(&self) -> std::io::Result<Duration> {
        self.until
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| std::io::ErrorKind::TimedOut.into())
    }
}
impl Read for DeadlineStream<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.stream.set_read_timeout(Some(self.remaining()?))?;
        self.stream.read(buf)
    }
}
impl Write for DeadlineStream<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.stream.set_write_timeout(Some(self.remaining()?))?;
        self.stream.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.remaining()?;
        self.stream.flush()
    }
}

pub(super) fn write_json(stream: &mut TcpStream, status: u16, body: &[u8]) -> std::io::Result<()> {
    let timeout = stream.write_timeout()?.unwrap_or(Duration::from_secs(2));
    let mut stream = DeadlineStream::clamped(stream, Instant::now() + timeout, None);
    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Unknown Status",
    };
    write!(stream, "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n", body.len())?;
    stream.write_all(body)?;
    stream.flush()
}

/// Finish a response on a connection that will not be reused.
pub(super) fn finish_http(stream: &mut TcpStream) {
    // Send the response and FIN before draining the kernel receive queue.
    // Unread bytes there can turn the final close into a reset.
    if stream.shutdown(Shutdown::Write).is_err() || stream.set_nonblocking(true).is_err() {
        return;
    }
    let deadline = Instant::now() + Duration::from_millis(100);
    let mut buffer = [0; 8192];
    let mut remaining = 128 * 1024;
    let mut readable = [libc::pollfd {
        fd: stream.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    }];
    while remaining > 0 && Instant::now() < deadline {
        let size = remaining.min(buffer.len());
        match stream.read(&mut buffer[..size]) {
            Ok(0) => break,
            Ok(count) => remaining -= count,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                if !crate::support::poll_until(&mut readable, Some(deadline)).unwrap_or(false) {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

/// Unlike ordinary URL navigation, security configuration must not silently
/// repair malformed URLs or discard an empty userinfo component.
pub(super) fn strict_url(raw: &str) -> Option<Url> {
    let invalid = std::cell::Cell::new(false);
    let url = Url::options()
        .syntax_violation_callback(Some(&|_| invalid.set(true)))
        .parse(raw)
        .ok()?;
    (!invalid.get()
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

pub(super) fn authority(value: &str) -> Option<Url> {
    if value.contains(['/', '?', '#', '@', '\\']) {
        return None;
    }
    strict_url(&format!("http://{value}"))
}

pub(super) fn host_matches_ip(host: &Url, local: SocketAddr) -> bool {
    let local = local.ip().to_canonical();
    match host.host() {
        Some(Host::Ipv4(ip)) => local == ip,
        Some(Host::Ipv6(ip)) => local == std::net::IpAddr::V6(ip).to_canonical(),
        Some(Host::Domain("localhost")) => local.is_loopback() || local.is_unspecified(),
        _ => false,
    }
}

pub(super) fn validate_hub(
    bound: SocketAddr,
    method: &str,
    host: Option<&str>,
    origin: Option<&str>,
    content_type: Option<&str>,
    authenticated: bool,
) -> Result<(), (u16, &'static str)> {
    let host = host.and_then(authority).ok_or((403, "Forbidden Host"))?;
    let destination_allowed = bound.ip().is_unspecified() || host_matches_ip(&host, bound);
    if !authenticated
        && (!destination_allowed || host.port_or_known_default() != Some(bound.port()))
    {
        return Err((403, "Forbidden Host"));
    }
    if let Some(origin) = origin {
        let allowed = Url::parse(origin).ok().is_some_and(|url| {
            url.scheme() == host.scheme()
                && url.host() == host.host()
                && url.port_or_known_default() == host.port_or_known_default()
                && url.username().is_empty()
                && url.password().is_none()
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none()
        });
        if !allowed {
            return Err((403, "Forbidden Origin"));
        }
    }
    validate_content_type(method, content_type)
}

pub(super) fn validate_content_type(
    method: &str,
    content_type: Option<&str>,
) -> Result<(), (u16, &'static str)> {
    if method == "POST"
        && !content_type.is_some_and(|value| {
            value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/json")
        })
    {
        return Err((415, "Content-Type must be application/json"));
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn accept_test_client(
    listener: &std::net::TcpListener,
) -> Result<std::net::TcpStream, String> {
    let mut fd = [libc::pollfd {
        fd: listener.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    }];
    if !crate::support::poll_until(
        &mut fd,
        Some(std::time::Instant::now() + std::time::Duration::from_secs(5)),
    )? {
        return Err("Timed out waiting for fixture connection".into());
    }
    listener
        .accept()
        .map(|(stream, _)| stream)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn framing_rejects_transfer_encoding_duplicates_and_truncation() {
        for limit in [16384, 65536] {
            assert_eq!(
                read_head(&mut &b""[..], limit).err(),
                Some((400, PEER_CLOSED))
            );
            assert_eq!(
                read_head(&mut &b"GET"[..], limit).err(),
                Some((400, "Malformed HTTP request"))
            );
            for headers in [
                "Transfer-Encoding: chunked\r\n\r\n",
                "Content-Length: 1\r\ncontent-length: 2\r\n\r\n",
                "Content-Length: invalid\r\n\r\n",
                "Content-Length: +2\r\n\r\n",
                "Content-Length : 2\r\n\r\n",
                "Host\t: localhost\r\n\r\n",
                " Transfer-Encoding: chunked\r\n\r\n",
                "Host: localhost\r\n",
            ] {
                let request = format!("POST /control HTTP/1.1\r\n{headers}");
                assert_eq!(
                    read_head(&mut std::io::Cursor::new(request), limit)
                        .err()
                        .unwrap()
                        .0,
                    400
                );
            }
            let oversized = format!(
                "GET / HTTP/1.1\r\nX: {}\r\n\r\n",
                "x".repeat(limit as usize)
            );
            assert_eq!(
                read_head(&mut std::io::Cursor::new(oversized), limit).err(),
                Some((431, "Headers too large"))
            );
            let mut request =
                std::io::Cursor::new("POST /control HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}");
            let head = read_head(&mut request, limit).unwrap();
            assert_eq!(head.length, 2);
            assert_eq!(head.target, "/control");
            let mut body = String::new();
            request.read_to_string(&mut body).unwrap();
            assert_eq!(body, "{}");
        }
    }
    #[test]
    fn mcp_framing_rejects_query_credentials_before_headers_or_body() {
        for key in [
            "token",
            "access_token",
            "%61ccess%5Ftoken",
            "ID_TOKEN",
            "client_secret",
        ] {
            let req = format!("GET /work/mcp?view=1&{key}=private HTTP/1.1\r\n");
            assert_eq!(
                read_head(&mut req.as_bytes(), 65_536).err(),
                Some((400, "Credentials are not allowed in the request URL"))
            );
        }
        for path in ["/mcp", "/teams/work/mcp?view=1"] {
            let request = |framing| format!("POST {path} HTTP/1.1\r\n{framing}\r\n\r\n");
            for framing in ["Transfer-Encoding: chunked", "Content-Length: 1048577"] {
                assert_eq!(
                    read_head(&mut request(framing).as_bytes(), u64::MAX)
                        .err()
                        .unwrap()
                        .0,
                    413
                );
            }
            assert_eq!(
                read_head(&mut request("Content-Length: 1048576").as_bytes(), u64::MAX)
                    .unwrap()
                    .length,
                1_048_576
            );
        }
        let headers = |n| format!("GET /mcp HTTP/1.1\r\nX: {}\r\n\r\n", "x".repeat(n));
        assert!(read_head(&mut headers(65_536 - 7).as_bytes(), u64::MAX).is_ok());
        assert_eq!(
            read_head(&mut headers(65_536 - 6).as_bytes(), u64::MAX)
                .err()
                .unwrap()
                .0,
            431
        );
    }

    #[test]
    fn mcp_origin_uses_configured_authority_even_for_preflight() {
        let bound = "127.0.0.1:4291".parse().unwrap();
        for mode in ["oidc", "token", "none"] {
            let mut auth = super::super::auth::HubAuth::new(
                mode,
                Some("shared".into()),
                Some("https://id.example.com".into()),
                Some("client".into()),
            )
            .unwrap();
            auth.set_mcp_config(Some("https://hub.example:8443/work"), None)
                .unwrap();
            for method in ["POST", "OPTIONS", "DELETE"] {
                let mut headers = HashMap::from([
                    ("host".into(), "127.0.0.1:4291".into()),
                    ("content-type".into(), "application/json".into()),
                    ("x-forwarded-host".into(), "untrusted.example".into()),
                ]);
                assert!(auth.validate_mcp_request(bound, method, &headers).is_ok());
                headers.insert("mcp-protocol-version".into(), "invalid".into());
                assert_eq!(
                    auth.validate_mcp_request(bound, method, &headers)
                        .unwrap_err()
                        .0,
                    400
                );
                headers.insert("mcp-protocol-version".into(), "2025-11-25".into());
                assert!(auth
                    .validate_mcp_request(
                        "[::ffff:127.0.0.1]:4291".parse().unwrap(),
                        method,
                        &headers
                    )
                    .is_ok());
                for allowed in ["https://hub.example:8443", "http://127.0.0.1:4291"] {
                    headers.insert("origin".into(), allowed.into());
                    assert!(auth.validate_mcp_request(bound, method, &headers).is_ok());
                }
                for denied in [
                    "https://hub.example",
                    "https://hub.example:8443/work",
                    "null",
                    "https://untrusted.example",
                    "https://@hub.example:8443",
                ] {
                    headers.insert("origin".into(), denied.into());
                    assert_eq!(
                        auth.validate_mcp_request(bound, method, &headers)
                            .unwrap_err()
                            .0,
                        403
                    );
                }
                headers.insert("host".into(), "untrusted.example:4291".into());
                headers.insert("origin".into(), "http://untrusted.example:4291".into());
                assert_eq!(
                    auth.validate_mcp_request(bound, method, &headers)
                        .unwrap_err()
                        .0,
                    403
                );
                headers.remove("origin");
                assert_eq!(
                    auth.validate_mcp_request(bound, method, &headers).is_ok(),
                    mode != "none"
                );
            }
        }
    }

    #[test]
    fn deadline_fences_buffered_reads_and_writes_even_when_socket_is_ready() {
        use std::io::BufReader;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (socket, _) = listener.accept().unwrap();
        let mut io = DeadlineStream {
            stream: &socket,
            until: Instant::now() + Duration::from_secs(2),
        };
        client.write_all(b"GET /mcp HTTP/1.1\r\n\r\n").unwrap();
        assert_eq!(
            read_head(&mut BufReader::new(&mut io), 65536)
                .unwrap()
                .target,
            "/mcp"
        );
        let bound = io.until;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        assert_eq!(
            DeadlineStream::clamped(&socket, bound, Some(now + 60.0)).until,
            bound
        );
        assert!(DeadlineStream::clamped(&socket, bound, Some(now + 0.5)).until < bound);
        let mut expired = DeadlineStream::clamped(&socket, bound, Some(now));
        assert_eq!(
            expired.write_all(b"event").unwrap_err().kind(),
            std::io::ErrorKind::TimedOut
        );
        assert!(expired.flush().is_err());
        io.write_all(b"ok").unwrap();
        io.until = Instant::now();
        client.write_all(b"x").unwrap();
        assert_eq!(
            io.read(&mut [0]).unwrap_err().kind(),
            std::io::ErrorKind::TimedOut
        );
        assert_eq!(
            io.write(b"x").unwrap_err().kind(),
            std::io::ErrorKind::TimedOut
        );
    }

    #[test]
    fn authenticated_proxy_authorities_preserve_the_browser_boundary() {
        for bound in ["127.0.0.1:4291", "0.0.0.0:4291", "[::]:4291"] {
            let bound = bound.parse().unwrap();
            for host in ["cito.example.com", "cito.example.com:8443", "[::1]"] {
                assert!(validate_hub(bound, "GET", Some(host), None, None, true).is_ok());
                assert_eq!(
                    validate_hub(
                        bound,
                        "GET",
                        Some(host),
                        Some("http://other.example.com"),
                        None,
                        true
                    )
                    .unwrap_err()
                    .0,
                    403
                );
                assert!(validate_hub(bound, "GET", Some(host), None, None, false).is_err());
            }
            for bad in [
                "alice@cito.example.com",
                "cito.example.com/path",
                "cito.example.com/",
                "cito.example.com\\",
                "cito.example.com#x",
                "",
            ] {
                assert!(validate_hub(bound, "GET", Some(bad), None, None, true).is_err());
            }
        }
    }

    #[test]
    fn browser_boundary_checks_authority_origin_and_media_type() {
        let bound = "127.0.0.1:4291".parse().unwrap();
        let mapped = "[::ffff:127.0.0.1]:4291".parse().unwrap();
        for local in [bound, mapped] {
            for host in [
                "127.0.0.1:4291",
                "[::ffff:127.0.0.1]:4291",
                "localhost:4291",
            ] {
                assert!(validate_hub(local, "GET", Some(host), None, None, false).is_ok());
            }
            for host in ["127.0.0.1:4291/", "[::ffff:127.0.0.2]:4291"] {
                assert!(validate_hub(local, "GET", Some(host), None, None, false).is_err());
            }
        }
        let check =
            |host, origin, media| validate_hub(bound, "POST", Some(host), origin, media, false);
        assert!(check(
            "127.0.0.1:4291",
            None,
            Some("application/json; charset=utf-8")
        )
        .is_ok());
        assert!(check(
            "127.0.0.1:4291",
            Some("http://127.0.0.1:4291"),
            Some("application/json")
        )
        .is_ok());
        for origin in [
            "http://127.0.0.1:4292",
            "https://127.0.0.1:4291",
            "http://localhost:4291",
            "null",
        ] {
            assert_eq!(
                check("127.0.0.1:4291", Some(origin), Some("application/json"))
                    .unwrap_err()
                    .0,
                403
            );
        }
        for host in [
            "attacker.example:4291",
            "127.0.0.1:4292",
            "127.0.0.1:4291/path",
            "alice@127.0.0.1:4291",
        ] {
            assert_eq!(
                check(host, None, Some("application/json")).unwrap_err().0,
                403
            );
        }
        assert_eq!(
            check("127.0.0.1:4291", None, Some("text/plain"))
                .unwrap_err()
                .0,
            415
        );
        for bind in ["0.0.0.0:4291", "[::]:4291"] {
            for host in [
                "192.168.1.10:4291",
                "100.64.0.1:4291",
                "127.0.0.1:4291",
                "[::1]:4291",
                "hub.example:4291",
            ] {
                assert!(
                    validate_hub(bind.parse().unwrap(), "GET", Some(host), None, None, false)
                        .is_ok()
                );
            }
        }
    }
}
