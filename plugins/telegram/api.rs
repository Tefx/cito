use crate::support::str_at;
use serde_json::{json, Value};
use std::io::{self, Read};
use std::sync::mpsc;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FailureKind {
    Rejected,
    ChatUnavailable,
    Retry,
    Deferred,
    Unknown,
}
#[derive(Clone, Debug)]
pub(super) struct ApiFailure {
    pub(super) message: String,
    pub(super) status: Option<u16>,
    pub(super) kind: FailureKind,
    pub(super) retry_after: Option<u64>,
}
impl ApiFailure {
    pub(super) fn retryable(&self) -> bool {
        matches!(self.kind, FailureKind::Retry | FailureKind::Deferred)
    }
    pub(super) fn deferred(message: &str) -> Self {
        Self {
            kind: FailureKind::Deferred,
            ..Self::from(message)
        }
    }
}
impl std::fmt::Display for ApiFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl From<String> for ApiFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            status: None,
            kind: FailureKind::Rejected,
            retry_after: None,
        }
    }
}
impl From<&str> for ApiFailure {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}
pub(super) fn resolve(address: &str, timeout: Duration) -> io::Result<Vec<std::net::SocketAddr>> {
    use std::net::ToSocketAddrs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    if timeout.is_zero() {
        return Err(io::ErrorKind::TimedOut.into());
    }
    if let Ok(socket) = address.parse() {
        return Ok(vec![socket]);
    }
    // getaddrinfo cannot be cancelled. Timed-out lookups retain their own
    // slot until the OS returns, including when all outbound lanes are busy.
    static ACTIVE: AtomicUsize = AtomicUsize::new(0);
    struct Slot;
    impl Drop for Slot {
        fn drop(&mut self) {
            ACTIVE.fetch_sub(1, Ordering::Relaxed);
        }
    }
    ACTIVE
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            (n < 4).then_some(n + 1)
        })
        .map_err(|_| io::Error::other("Resolver busy"))?;
    let slot = Slot;
    let address = address.to_owned();
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("telegram-dns".into())
        .spawn(move || {
            let _slot = slot;
            let _ = tx.send(address.to_socket_addrs().map(Iterator::collect));
        })?;
    rx.recv_timeout(timeout.min(Duration::from_secs(3)))
        .map_err(|_| io::ErrorKind::TimedOut)?
}
const POLL_REQUEST_TIMEOUT: Duration = Duration::from_secs(35);
fn agent(poll: bool, timeout: Duration) -> ureq::Agent {
    static POLL: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    let build = || {
        ureq::AgentBuilder::new()
            .resolver(move |address: &str| {
                resolve(
                    address,
                    if poll {
                        Duration::from_secs(2)
                    } else {
                        timeout
                    },
                )
            })
            .redirects(0)
            .max_idle_connections(if poll { 1 } else { 0 })
            .timeout_connect(timeout)
            .timeout_read(Duration::from_secs(if poll { 35 } else { 25 }))
            .build()
    };
    if poll && timeout == POLL_REQUEST_TIMEOUT {
        POLL.get_or_init(build).clone()
    } else {
        build()
    }
}
fn transport_failure(
    method: &str,
    kind: ureq::ErrorKind,
    io_kind: Option<std::io::ErrorKind>,
) -> ApiFailure {
    use std::io::ErrorKind::{AddrNotAvailable, ConnectionRefused};
    use ureq::ErrorKind::*;
    // Never include the underlying error or URL: Telegram puts the token in the path.
    let (reason, kind) = match kind {
        Dns => ("dns lookup failed", FailureKind::Retry),
        ConnectionFailed => ("connection failed", FailureKind::Retry),
        InvalidUrl | UnknownScheme | InsecureRequestHttpsOnly => {
            ("invalid URL", FailureKind::Rejected)
        }
        TooManyRedirects => ("too many redirects", FailureKind::Rejected),
        Io if matches!(io_kind, Some(ConnectionRefused | AddrNotAvailable)) => {
            ("connection failed", FailureKind::Retry)
        }
        _ => ("network I/O or timeout", incomplete_outcome(method)),
    };
    ApiFailure {
        message: format!("Telegram {method} request failed ({reason})"),
        status: None,
        kind,
        retry_after: None,
    }
}
fn incomplete_outcome(method: &str) -> FailureKind {
    match method {
        "sendMessage" => FailureKind::Unknown,
        "getUpdates" | "editMessageText" | "answerCallbackQuery" => FailureKind::Retry,
        _ => FailureKind::Rejected,
    }
}
pub(super) fn api(
    config: &Value,
    method: &str,
    body: Value,
) -> std::result::Result<Value, ApiFailure> {
    api_with_timeout(
        config,
        method,
        body,
        if method == "getUpdates" {
            POLL_REQUEST_TIMEOUT
        } else {
            Duration::from_secs(25)
        },
    )
}
pub(super) fn api_with_timeout(
    config: &Value,
    method: &str,
    body: Value,
    timeout: Duration,
) -> std::result::Result<Value, ApiFailure> {
    let token = str_at(config, "botToken").ok_or("Bot Token is required")?;
    let base = str_at(config, "apiBaseUrl")
        .unwrap_or("https://api.telegram.org")
        .trim_end_matches('/');
    let response = match agent(method == "getUpdates", timeout)
        .post(&format!("{base}/bot{token}/{method}"))
        .timeout(timeout)
        .send_json(body.clone())
    {
        Ok(r) => r,
        Err(ureq::Error::Status(status, response)) => {
            let mut bytes = Vec::new();
            let read = response.into_reader().take(65_537).read_to_end(&mut bytes);
            let complete = read.is_ok() && bytes.len() <= 65_536;
            let v: Value = if complete {
                serde_json::from_slice(&bytes).unwrap_or(Value::Null)
            } else {
                Value::Null
            };
            if message_not_modified(method, status, &v) {
                return Ok(Value::Null);
            }
            let mut error = rejection(method, "HTTP", status, &v);
            // A gateway error without a matching Telegram rejection must not
            // authorize either a Hub retry or a plain-text fallback POST.
            if method == "sendMessage"
                && (!complete
                    || (matches!(status, 400 | 408 | 500..=599)
                        && !(v["ok"] == false && v["error_code"] == status)))
            {
                error.kind = FailureKind::Unknown;
            }
            return Err(error);
        }
        Err(ureq::Error::Transport(e)) => {
            let io_kind = std::error::Error::source(&e)
                .and_then(|e| e.downcast_ref::<std::io::Error>())
                .map(std::io::Error::kind);
            return Err(transport_failure(method, e.kind(), io_kind));
        }
    };
    let status = Some(response.status());
    let mut bytes = Vec::new();
    // A single oversized update needs a complete bounded JSON envelope, never
    // an update_id scraped from a truncated prefix or nested message.
    const LIMIT: usize = 1_048_576;
    let single = method == "getUpdates" && body["limit"] == 1;
    let limit = if single { 2 * LIMIT } else { LIMIT };
    let read = response
        .into_reader()
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes);
    if read.is_err() {
        return Err(ApiFailure {
            message: format!(
                "Telegram {method} transport read was incomplete (network I/O or timeout)"
            ),
            status,
            kind: incomplete_outcome(method),
            retry_after: None,
        });
    }
    let parsed = if bytes.len() <= limit {
        serde_json::from_slice::<Value>(&bytes).ok()
    } else {
        None
    };
    let result = match parsed {
        Some(value) => api_result(method, value),
        None if method == "getUpdates" => Err(invalid_updates()),
        None => Err(ApiFailure {
            message: format!("Telegram {method} response was incomplete"),
            status,
            kind: incomplete_outcome(method),
            retry_after: None,
        }),
    };
    let mut result = match result {
        Err(error) if method == "getUpdates" && !single && error.status.is_none() => {
            let mut isolated = body;
            isolated["limit"] = json!(1);
            return api_with_timeout(config, method, isolated, timeout);
        }
        result => result.map_err(|mut error| {
            error.status = error.status.or(status);
            error
        })?,
    };
    if single && result.as_array().is_none_or(|batch| batch.len() > 1) {
        return Err(invalid_updates());
    }
    if single && bytes.len() > LIMIT {
        if result.as_array().is_none_or(|batch| batch.len() != 1) {
            return Err(invalid_updates());
        }
        let update = &mut result[0];
        eprintln!(
            "Telegram getUpdates: skipping oversized or malformed single update {}",
            update["update_id"]
        );
        // Preserve the timestamp for rollover detection but do not route an oversized payload.
        *update =
            json!({"update_id":update["update_id"], "message":{"date":update["message"]["date"]}});
    }
    Ok(result)
}

fn invalid_updates() -> ApiFailure {
    ApiFailure {
        kind: FailureKind::Retry,
        ..ApiFailure::from(
            "Telegram getUpdates response has no parseable update_id or valid update payload",
        )
    }
}

pub(super) const POLL_LIMIT: usize = 25;
fn valid_update(update: &Value) -> bool {
    // Offsets must fit Telegram's positive signed integer domain after increment.
    if update["update_id"]
        .as_u64()
        .is_none_or(|n| n >= i32::MAX as u64)
    {
        return false;
    }
    if let Some(callback) = update.get("callback_query") {
        return callback.is_object() && update.get("message").is_none();
    }
    let Some(m) = update.get("message") else {
        // A previous allowed_updates setting can leave other updates in the queue.
        return update
            .as_object()
            .is_some_and(|o| o.iter().any(|(k, v)| k != "update_id" && v.is_object()));
    };
    m["chat"]["id"].is_i64()
        && m.get("from").is_none_or(|from| from["id"].is_i64())
        && m["chat"].get("type").is_none_or(Value::is_string)
        && m.get("date").is_none_or(Value::is_u64)
        && ["text", "caption"]
            .iter()
            .all(|key| m.get(*key).is_none_or(Value::is_string))
}

fn message_not_modified(method: &str, status: u16, response: &Value) -> bool {
    method == "editMessageText"
        && status == 400
        && response["ok"] == false
        && response["error_code"] == 400
        && str_at(response, "description")
            .is_some_and(|s| s.starts_with("Bad Request: message is not modified"))
}

// Remote descriptions can contain request data, including credentials.
fn rejection(method: &str, source: &str, status: u16, response: &Value) -> ApiFailure {
    let detail = str_at(response, "description")
        .unwrap_or("")
        .to_ascii_lowercase();
    let chat_error = if detail.contains("chat not found") {
        Some("Bad Request: chat not found")
    } else if detail.contains("can't initiate") {
        Some("Bot can't initiate conversation")
    } else if detail.contains("blocked by the user") {
        Some("Bot blocked by the user")
    } else if detail.contains("user is deactivated") {
        Some("The user is deactivated")
    } else {
        None
    };
    ApiFailure {
        message: format!(
            "Telegram {method} {source} {status}: {}",
            chat_error.unwrap_or("Telegram rejected the request")
        ),
        status: Some(status),
        kind: match status {
            408 | 429 | 500..=599 => FailureKind::Retry,
            400 | 403 if chat_error.is_some() => FailureKind::ChatUnavailable,
            _ => FailureKind::Rejected,
        },
        retry_after: (status == 429)
            .then(|| response["parameters"]["retry_after"].as_u64())
            .flatten(),
    }
}

pub(super) fn api_result(method: &str, mut v: Value) -> std::result::Result<Value, ApiFailure> {
    if v["ok"] != true {
        let Some(code) = v["error_code"]
            .as_u64()
            .and_then(|code| u16::try_from(code).ok())
            .filter(|_| v["ok"] == false)
        else {
            return Err(ApiFailure {
                message: format!("Telegram {method} response is missing a valid outcome"),
                status: None,
                kind: incomplete_outcome(method),
                retry_after: None,
            });
        };
        if message_not_modified(method, code, &v) {
            return Ok(Value::Null);
        }
        return Err(rejection(method, "API", code, &v));
    }
    if method == "getUpdates" {
        let batch = v["result"].as_array_mut().ok_or_else(invalid_updates)?;
        if batch.len() > POLL_LIMIT || !batch.iter().all(valid_update) {
            return Err(invalid_updates());
        }
        batch.sort_by_key(|u| u["update_id"].as_u64());
        batch.dedup();
        if batch
            .windows(2)
            .any(|pair| pair[0]["update_id"] == pair[1]["update_id"])
        {
            return Err(invalid_updates());
        }
    }
    if method == "sendMessage" && v["result"]["message_id"].as_u64().is_none_or(|id| id == 0) {
        return Err(ApiFailure {
            message: "Telegram message_id is missing".into(),
            status: None,
            kind: FailureKind::Unknown,
            retry_after: None,
        });
    }
    if method == "answerCallbackQuery" && v["result"] != true {
        return Err(ApiFailure::deferred(
            "Telegram callback answer confirmation is missing",
        ));
    }
    if method == "editMessageText" && v["result"]["message_id"].as_u64().is_none_or(|id| id == 0) {
        return Err(ApiFailure::deferred(
            "Telegram edit confirmation is missing",
        ));
    }
    Ok(v["result"].take())
}

pub(super) fn bot_username(me: &Value, config: &Value) -> Option<String> {
    let username = str_at(me, "username")?;
    (!username.is_empty()
        && username.len() <= 32
        && username
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && str_at(config, "botToken") != Some(username))
    .then(|| username.to_owned())
}

#[cfg(test)]
#[path = "tests/api.rs"]
mod tests;
