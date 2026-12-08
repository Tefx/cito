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
    let method = parts[0].to_owned();
    let target = parts[1].to_owned();
    let mut headers = HashMap::new();
    let mut size = 0;
    loop {
        let mut line = String::new();
        let bytes = reader
            .by_ref()
            .take(header_limit + 1)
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
        let key = key.trim().to_ascii_lowercase();
        if key == "transfer-encoding" {
            return Err((400, "Transfer-Encoding is not supported"));
        }
        if headers.insert(key, value.trim().to_owned()).is_some() {
            return Err((400, "Duplicate header"));
        }
    }
    let length = headers
        .get("content-length")
        .map(|value| value.parse::<usize>())
        .transpose()
        .map_err(|_| (400, "Invalid Content-Length"))?
        .unwrap_or(0);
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
    AmbiguousReply => "AMBIGUOUS_REPLY", 400;
    AuthUnavailable => "AUTH_UNAVAILABLE", 503;
    AuthorizationViolation => "AUTHORIZATION_VIOLATION", 401;
    BindingRequired => "BINDING_REQUIRED", 400;
    Conflict => "CONFLICT", 400;
    ControlRevisionConflict => "CONTROL_REVISION_CONFLICT", 409;
    DestinationInUse => "DESTINATION_IN_USE", 400;
    Forbidden => "FORBIDDEN", 403;
    ForbiddenTargetScope => "FORBIDDEN_TARGET_SCOPE", 403;
    HubDisabled => "HUB_DISABLED", 400;
    HubUnavailable => "HUB_UNAVAILABLE", 400;
    IdempotencyConflict => "IDEMPOTENCY_CONFLICT", 400;
    InternalError => "INTERNAL_ERROR", 500;
    InvalidInput => "INVALID_INPUT", 400;
    MessageNotFound => "10037", 404;
    StreamNotFound => "10059", 404;
    KvRevisionConflict => "10071", 409;
    ListenerNotFound => "LISTENER_NOT_FOUND", 404;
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

pub(super) fn write_json(stream: &mut impl Write, status: u16, body: &[u8]) -> std::io::Result<()> {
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

fn authority(value: &str) -> Option<Url> {
    let url = Url::parse(&format!("http://{value}")).ok()?;
    (url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && url.host().is_some())
    .then_some(url)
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
    let destination_allowed = if bound.ip().is_unspecified() {
        true
    } else {
        match host.host() {
            Some(Host::Ipv4(ip)) => bound.ip() == ip,
            Some(Host::Ipv6(ip)) => bound.ip() == ip,
            Some(Host::Domain(name)) => bound.ip().is_loopback() && name == "localhost",
            None => false,
        }
    };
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
