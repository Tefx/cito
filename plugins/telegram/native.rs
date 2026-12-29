use crate::support::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use pulldown_cmark::{Alignment, CodeBlockKind, Event as MdEvent, Options, Parser, Tag, TagEnd};
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Read};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;
fn id(v: &Value) -> Option<String> {
    v.as_str()
        .map(str::to_string)
        .or_else(|| v.as_i64().map(|n| n.to_string()))
        .or_else(|| v.as_u64().map(|n| n.to_string()))
}
fn bot_identity(config: &Value) -> Option<String> {
    str_at(config, "botToken").map(|token| {
        token
            .split_once(':')
            .map(|(id, _)| id)
            .unwrap_or(token)
            .to_owned()
    })
}
fn clean_inline(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
// None preserves the v0.32.0 header exactly for chunk partitioning.
fn sender_line(from: &Value, limit: Option<usize>) -> String {
    let legacy = limit.is_none();
    let clean = if legacy { clean_inline } else { safe_inline };
    let host = str_at(from, "host_name")
        .map(clean)
        .map(|mut host| {
            if host.len() > 6 && host.to_ascii_lowercase().ends_with(".local") {
                host.truncate(host.len() - 6);
            }
            host
        })
        .filter(|host| {
            // Admit both configured labels (64 Unicode scalars) and OS
            // names (up to 255 bytes), not arbitrary multi-part metadata.
            !host.is_empty()
                && (legacy || host.len() <= 64 * char::MAX.len_utf8())
                && !["hub", "local", "mac"]
                    .iter()
                    .any(|placeholder| host.eq_ignore_ascii_case(placeholder))
        });
    let compact = |text: String| match limit {
        Some(limit) => shorten(&text, limit.min(56)),
        None => text,
    };
    let with_host = |label: &str, separator: &str, host: &str| {
        let Some(limit) = limit else {
            return format!("{label}{separator}{host}");
        };
        let remaining =
            limit.saturating_sub(host.encode_utf16().count() + separator.encode_utf16().count());
        if remaining == 0 {
            host.to_owned()
        } else {
            format!("{}{separator}{host}", shorten(label, remaining))
        }
    };
    if let Some(title) = str_at(from, "title")
        .map(clean)
        .filter(|s| legacy || !s.is_empty())
    {
        let Some(host) = host else {
            return compact(title);
        };
        if !title.contains(&host) {
            return with_host(&compact(title), " · ", &host);
        }
        let label = compact(title);
        return if label.contains(&host) { label } else { host };
    }
    let inline = |key| {
        str_at(from, key)
            .map(clean)
            .map(compact)
            .filter(|s| !s.is_empty())
    };
    let label = match (inline("harness"), host, inline("user")) {
        (Some(h), Some(host), _) => return with_host(&h, "@", &host),
        (Some(h), None, Some(u)) => format!("{u} ({h})"),
        (Some(h), None, None) => h,
        (None, Some(host), Some(u)) => return with_host(&u, "@", &host),
        (None, None, Some(u)) => u,
        // Only here did the legacy sender omit a host in favor of a
        // possibly shorter listener ID or "sender". Use all physical space.
        (None, Some(host), None) if !legacy => host,
        _ if legacy => str_at(from, "listener_id")
            .map(clean_inline)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "sender".into()),
        _ => "Sender".into(),
    };
    match limit {
        Some(limit) => shorten(&label, limit),
        None => label,
    }
}

fn safe_inline(text: &str) -> String {
    let mut clean = clean_inline(text);
    clean.retain(|c| {
        !c.is_control() && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    });
    clean.trim().to_owned()
}

fn shorten(text: &str, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    let mut units = 0;
    for (offset, c) in text.char_indices() {
        units += c.len_utf16();
        if units >= limit && (units > limit || offset + c.len_utf8() < text.len()) {
            return format!("{}…", text[..offset].trim_end());
        }
    }
    text.into()
}
#[derive(PartialEq, Eq)]
struct DeliveryKey {
    bot: String,
    chat: String,
    principal: String,
    signal: String,
    seq: Option<u64>,
}

struct DeliverySnapshot {
    delivery_id: String,
    pipe_reported: bool,
    delivery_key: DeliveryKey,
    sent_msg_ids: Vec<String>,
    outcome: std::result::Result<(), ApiFailure>,
}

#[derive(Default)]
struct OutboundState {
    cooldowns: HashMap<(String, String), Instant>,
    in_flight: HashSet<(String, String)>,
    available: Arc<std::sync::Condvar>,
    // Only the serial delivery lane requests a permit; stdin supplies the answer.
    permit: Option<(String, mpsc::Sender<bool>)>,
    active_bot: Option<(String, String)>,
    unsettled: Option<DeliverySnapshot>,
}
impl OutboundState {
    fn on_delivery_settled(&mut self, config: &Value, req: &Value) {
        if self.unsettled.as_ref().is_some_and(|snapshot| {
            let key = &snapshot.delivery_key;
            bot_identity(config).as_deref() == Some(&key.bot)
                && match req.get("delivery_id") {
                    Some(id) => id
                        .as_str()
                        .is_some_and(|id| !id.is_empty() && id == snapshot.delivery_id),
                    None => {
                        req["principal_id"] == key.principal
                            && req["signal_id"] == key.signal
                            && req["seq"].as_u64() == key.seq
                    }
                }
        }) {
            self.unsettled = None;
        }
    }

    fn on_acked(&mut self, config: &Value, req: &Value) {
        let Some(snapshot) = &self.unsettled else {
            return;
        };
        let key = &snapshot.delivery_key;
        let ids = |field: &str| req[field].as_array().into_iter().flatten().filter_map(id);
        if bot_identity(config).as_deref() == Some(&key.bot)
            && str_at(req, "principal_id").is_none_or(|principal| principal == key.principal)
            && str_at(&req["user_config"], "chatId").is_none_or(|chat| chat == key.chat)
            && match key.seq {
                Some(seq) => req["seqs"]
                    .as_array()
                    .is_some_and(|seqs| seqs.contains(&json!(seq))),
                None => {
                    ids("signal_ids").any(|signal| signal == key.signal)
                        || ids("external_msg_ids").any(|msg| snapshot.sent_msg_ids.contains(&msg))
                }
            }
        {
            self.unsettled = None;
        }
    }

    fn remaining_cooldown(&mut self, bot_id: &str, chat_id: &str) -> Option<u64> {
        let now = Instant::now();
        self.cooldowns.retain(|_, until| *until > now);
        self.cooldowns
            .get(&(bot_id.to_owned(), chat_id.to_owned()))
            .and_then(|until| {
                until
                    .checked_duration_since(now)
                    .map(|d| (d.as_millis() as u64).div_ceil(1000).max(1))
            })
    }
    fn record_cooldown(&mut self, bot_id: &str, chat_id: &str, retry_after_secs: u64) {
        if retry_after_secs == 0 {
            return;
        }
        let now = Instant::now();
        self.cooldowns.retain(|_, until| *until > now);
        let until = now + Duration::from_secs(retry_after_secs.min(u64::from(u32::MAX)));
        let entry = self
            .cooldowns
            .entry((bot_id.to_owned(), chat_id.to_owned()))
            .or_insert(until);
        if until > *entry {
            *entry = until;
        }
    }
    fn set_bot_username(&mut self, bot_id: String, username: String) -> bool {
        let switched = self
            .active_bot
            .as_ref()
            .is_some_and(|(_, previous)| !previous.eq_ignore_ascii_case(&username));
        self.active_bot = Some((bot_id, username));
        switched
    }
    fn bot_username(&self, bot_id: &str) -> Option<&str> {
        self.active_bot
            .as_ref()
            .and_then(|(id, name)| (id == bot_id).then_some(name.as_str()))
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FailureKind {
    Rejected,
    ChatUnavailable,
    Retry,
    Deferred,
    Unknown,
}
#[derive(Clone, Debug)]
struct ApiFailure {
    message: String,
    status: Option<u16>,
    kind: FailureKind,
    retry_after: Option<u64>,
}
impl ApiFailure {
    fn retryable(&self) -> bool {
        matches!(self.kind, FailureKind::Retry | FailureKind::Deferred)
    }
    fn deferred(message: &str) -> Self {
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
fn resolve(address: &str, timeout: Duration) -> io::Result<Vec<std::net::SocketAddr>> {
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
            .timeout_connect(Duration::from_secs(3))
            .timeout_read(Duration::from_secs(if poll { 35 } else { 25 }))
            .build()
    };
    if poll {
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
        "getUpdates" | "editMessageText" => FailureKind::Retry,
        _ => FailureKind::Rejected,
    }
}
fn api(config: &Value, method: &str, body: Value) -> std::result::Result<Value, ApiFailure> {
    api_with_timeout(
        config,
        method,
        body,
        Duration::from_secs(if method == "getUpdates" { 35 } else { 25 }),
    )
}
fn api_with_timeout(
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
    let v = match parsed {
        Some(value) => value,
        None if method == "getUpdates" => {
            if !single && bytes.len() > LIMIT {
                let mut single = body;
                single["limit"] = json!(1);
                return api(config, method, single);
            }
            return Err(invalid_updates());
        }
        None => {
            return Err(ApiFailure {
                message: format!("Telegram {method} response was incomplete"),
                status,
                kind: incomplete_outcome(method),
                retry_after: None,
            })
        }
    };
    let mut result = api_result(method, v).map_err(|mut error| {
        error.status = error.status.or(status);
        error
    })?;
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

const POLL_LIMIT: usize = 25;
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

fn api_result(method: &str, mut v: Value) -> std::result::Result<Value, ApiFailure> {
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
    if method == "editMessageText" && v["result"]["message_id"].as_u64().is_none_or(|id| id == 0) {
        return Err(ApiFailure::deferred(
            "Telegram edit confirmation is missing",
        ));
    }
    Ok(v["result"].take())
}
#[derive(Clone, Debug, PartialEq, Eq)]
enum EntityKind {
    Bold,
    Italic,
    Strikethrough,
    Code,
    Pre { language: Option<String> },
    Blockquote,
    TextLink { url: Arc<str> },
}

impl EntityKind {
    fn exclusive(&self) -> bool {
        matches!(self, Self::Code | Self::Pre { .. })
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Bold => "bold",
            Self::Italic => "italic",
            Self::Strikethrough => "strikethrough",
            Self::Code => "code",
            Self::Pre { .. } => "pre",
            Self::Blockquote => "blockquote",
            Self::TextLink { .. } => "text_link",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MessageEntity {
    kind: EntityKind,
    offset: usize,
    length: usize,
}

impl MessageEntity {
    fn end(&self) -> usize {
        self.offset + self.length
    }

    fn wire(&self) -> Value {
        let mut value = json!({"type":self.kind.name(),"offset":self.offset,"length":self.length});
        match &self.kind {
            EntityKind::Pre {
                language: Some(language),
            } => value["language"] = json!(language),
            EntityKind::TextLink { url } => value["url"] = json!(url.as_ref()),
            _ => {}
        }
        value
    }
}

fn sort_entities(entities: &mut Vec<MessageEntity>) {
    entities.sort_by_key(|e| (e.offset, Reverse(e.length)));
    let mut seen = HashSet::new();
    entities.retain(|e| e.length > 0 && seen.insert((e.kind.name(), e.offset, e.length)));
}

fn exclusive_entities(entities: Vec<MessageEntity>) -> Option<Vec<MessageEntity>> {
    let (mut exclusive, rest): (Vec<_>, Vec<_>) =
        entities.into_iter().partition(|e| e.kind.exclusive());
    exclusive.sort_by_key(|e| (e.offset, Reverse(e.length)));
    let mut end = 0;
    exclusive.retain_mut(|e| {
        let start = e.offset.max(end);
        if start >= e.end() {
            return false;
        }
        end = e.end();
        e.offset = start;
        e.length = end - start;
        true
    });
    let mut projected = Vec::new();
    for e in rest {
        let end = e.end();
        let mut start = e.offset;
        for cut in &exclusive[exclusive.partition_point(|cut| cut.end() <= start)..] {
            if cut.offset >= end {
                break;
            }
            if projected.len() >= 65_536 {
                return None;
            }
            if cut.offset > start {
                projected.push(MessageEntity {
                    kind: e.kind.clone(),
                    offset: start,
                    length: cut.offset - start,
                });
            }
            start = cut.end();
        }
        if end > start {
            projected.push(MessageEntity {
                kind: e.kind,
                offset: start,
                length: end - start,
            });
        }
    }
    projected.extend(exclusive);
    sort_entities(&mut projected);
    Some(projected)
}

fn text_chunks(mut rest: &str, prefer_lines: bool) -> impl Iterator<Item = (&str, usize)> {
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let mut units = 0;
        let mut newline = None;
        for (offset, c) in rest.char_indices() {
            let width = c.len_utf16();
            if units + width > 4096 {
                let (end, units) = newline.unwrap_or((offset, units));
                let (chunk, next) = rest.split_at(end);
                rest = next;
                return Some((chunk, units));
            }
            units += width;
            if prefer_lines && c == '\n' && units >= 2048 {
                newline = Some((offset + 1, units));
            }
        }
        Some((std::mem::take(&mut rest), units))
    })
}

fn plain_chunks(text: &str) -> impl Iterator<Item = &str> {
    text_chunks(text, false)
        .map(|(chunk, _)| chunk)
        .filter(|chunk| !chunk.trim().is_empty())
}

fn message_chunks<'a>(
    text: &'a str,
    entities: &'a [MessageEntity],
) -> impl Iterator<Item = (&'a str, Vec<MessageEntity>, usize)> {
    let mut start = 0;
    let mut upcoming = entities.iter().peekable();
    let mut active = Vec::new();
    text_chunks(text, true).filter_map(move |(chunk, units)| {
        let end = start + units;
        while let Some(entity) = upcoming.next_if(|e| e.offset < end) {
            active.push(entity);
        }
        let projected = (!chunk.trim().is_empty()).then(|| {
            let mut projected = active
                .iter()
                .map(|e| {
                    let left = e.offset.max(start);
                    MessageEntity {
                        kind: e.kind.clone(),
                        offset: left - start,
                        length: e.end().min(end) - left,
                    }
                })
                .collect();
            sort_entities(&mut projected);
            (chunk, projected, start)
        });
        active.retain(|e| e.end() > end);
        start = end;
        projected
    })
}

#[derive(Default)]
struct Markdown {
    text: String,
    units: usize,
    entities: Vec<MessageEntity>,
    breaks: usize,
    spans: Vec<(usize, Option<EntityKind>)>,
    lists: Vec<Option<u64>>,
    quote_depth: usize,
    link_bytes: usize,
}

impl Markdown {
    fn append(&mut self, text: &str) {
        self.units += text.chars().map(char::len_utf16).sum::<usize>();
        self.text.push_str(text);
    }

    fn flush_breaks(&mut self) {
        let missing = std::mem::take(&mut self.breaks)
            .saturating_sub(self.text.bytes().rev().take_while(|&b| b == b'\n').count());
        self.append(if missing == 2 {
            "\n\n"
        } else if missing == 1 {
            "\n"
        } else {
            ""
        });
    }

    fn separate(&mut self, lines: usize) {
        self.breaks = self.breaks.max(lines);
    }

    fn write(&mut self, text: &str) {
        if !text.is_empty() {
            self.flush_breaks();
            self.append(text);
        }
    }

    fn open(&mut self, kind: Option<EntityKind>) {
        self.flush_breaks();
        self.spans.push((self.units, kind));
    }

    fn close(&mut self) {
        if let Some((offset, Some(kind))) = self.spans.pop() {
            self.entity(offset, kind);
        }
    }

    fn entity(&mut self, offset: usize, kind: EntityKind) {
        if self.units > offset {
            self.entities.push(MessageEntity {
                kind,
                offset,
                length: self.units - offset,
            });
        }
    }

    fn styled(&mut self, text: &str, kind: EntityKind) {
        if !text.is_empty() {
            self.flush_breaks();
            let offset = self.units;
            self.append(text);
            self.entity(offset, kind);
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        use EntityKind::*;
        match tag {
            Tag::Heading { .. } => {
                self.separate(2);
                self.open(Some(Bold));
            }
            Tag::Strong => self.open(Some(Bold)),
            Tag::Emphasis => self.open(Some(Italic)),
            Tag::Strikethrough => self.open(Some(Strikethrough)),
            Tag::Link { dest_url, .. } => {
                // A single reference definition can be expanded many times.
                self.link_bytes = self.link_bytes.saturating_add(dest_url.len());
                let link = (dest_url.len() <= 4096 && self.link_bytes <= 256 * 1024)
                    .then(|| url::Url::parse(&dest_url).ok())
                    .flatten()
                    .filter(|url| matches!(url.scheme(), "http" | "https" | "tg" | "mailto"))
                    .map(|_| TextLink {
                        url: Arc::from(dest_url.as_ref()),
                    });
                self.open(link)
            }
            Tag::CodeBlock(kind) => {
                self.separate(2);
                let language = match kind {
                    CodeBlockKind::Fenced(info) => info
                        .split_whitespace()
                        .next()
                        .map(|lang| {
                            lang.chars()
                                .filter(|c| c.is_ascii_alphanumeric() || "_+.#-".contains(*c))
                                .take(32)
                                .collect::<String>()
                        })
                        .filter(|lang| !lang.is_empty()),
                    CodeBlockKind::Indented => None,
                };
                self.open(Some(Pre { language }));
            }
            Tag::BlockQuote(_) => {
                if self.quote_depth == 0 {
                    self.separate(2);
                    self.open(Some(Blockquote));
                }
                self.quote_depth += 1;
            }
            Tag::List(start) => {
                self.separate(if self.lists.is_empty() { 2 } else { 1 });
                self.lists.push(start);
            }
            Tag::Item => {
                self.separate(1);
                self.flush_breaks();
                let depth = self.lists.len().saturating_sub(1).min(64);
                self.append(&"  ".repeat(depth));
                if let Some(Some(number)) = self.lists.last_mut() {
                    let marker = format!("{number}. ");
                    *number = number.saturating_add(1);
                    self.append(&marker);
                } else {
                    self.append("• ");
                }
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => self.separate(2),
            TagEnd::Heading(_) | TagEnd::CodeBlock => {
                self.close();
                self.separate(2);
            }
            TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough | TagEnd::Link => {
                self.close()
            }
            TagEnd::BlockQuote(_) => {
                self.quote_depth -= 1;
                if self.quote_depth == 0 {
                    self.close();
                    self.separate(2);
                }
            }
            TagEnd::List(_) => {
                self.lists.pop();
                self.separate(if self.lists.is_empty() { 2 } else { 1 });
            }
            TagEnd::Item => self.separate(1),
            _ => {}
        }
    }
}

const RENDER_LIMIT: usize = 8 * 1024 * 1024;
fn monospace_table(alignments: &[Alignment], events: &mut Parser<'_>) -> Option<String> {
    let mut cells = 0;
    let mut widths = vec![0; alignments.len()];
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut cell = String::new();
    for event in events {
        match event {
            MdEvent::End(TagEnd::Table) => break,
            MdEvent::End(TagEnd::TableHead | TagEnd::TableRow) => {
                rows.push(std::mem::take(&mut row))
            }
            MdEvent::End(TagEnd::TableCell) => {
                cells += 1;
                if cells > 65_536 {
                    return None;
                }
                let text = std::mem::take(&mut cell);
                if let Some(width) = widths.get_mut(row.len()) {
                    let columns = text.width();
                    *width = (*width).max(columns);
                    row.push((text, columns));
                }
            }
            MdEvent::Text(text)
            | MdEvent::Code(text)
            | MdEvent::Html(text)
            | MdEvent::InlineHtml(text) => cell.extend(text.chars().map(|c| {
                if c.is_whitespace() && c != ' ' {
                    ' '
                } else {
                    c
                }
            })),
            MdEvent::InlineMath(source) | MdEvent::DisplayMath(source) => {
                let math = unicode_math(&source);
                cell.push_str(math.as_deref().unwrap_or(source.trim()));
            }
            MdEvent::SoftBreak | MdEvent::HardBreak => cell.push(' '),
            _ => {}
        }
    }
    let mut table = String::new();
    for (i, row) in rows.iter().enumerate() {
        if i != 0 {
            table.push('\n');
        }
        for (j, (((cell, columns), width), alignment)) in
            row.iter().zip(&widths).zip(alignments).enumerate()
        {
            if j != 0 {
                table.push_str(" | ");
            }
            let pad = width - columns;
            if table.len() + cell.len() + pad > RENDER_LIMIT {
                return None;
            }
            let left = match alignment {
                Alignment::Right => pad,
                Alignment::Center => pad / 2,
                _ => 0,
            };
            table.push_str(&" ".repeat(left));
            table.push_str(cell);
            table.push_str(&" ".repeat(pad - left));
        }
    }
    Some(table)
}

#[cfg(test)]
fn render_message(header: &str, body: &str) -> (String, Vec<MessageEntity>) {
    render_bounded(header, body).unwrap()
}
fn render_bounded(header: &str, body: &str) -> Option<(String, Vec<MessageEntity>)> {
    let mut out = Markdown::default();
    out.styled(header, EntityKind::Bold);
    out.append("\n\n");
    let options = Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_MATH;
    let mut events = Parser::new_ext(body, options);
    while let Some(event) = events.next() {
        match event {
            MdEvent::Start(Tag::Table(alignments)) => {
                out.separate(2);
                out.styled(
                    &monospace_table(&alignments, &mut events)?,
                    EntityKind::Pre { language: None },
                );
                out.separate(2);
            }
            MdEvent::Start(tag) => out.start(tag),
            MdEvent::End(tag) => out.end(tag),
            MdEvent::Text(text) | MdEvent::Html(text) | MdEvent::InlineHtml(text) => {
                out.write(&text)
            }
            MdEvent::Code(text) => out.styled(&text, EntityKind::Code),
            MdEvent::InlineMath(source) => match unicode_math(&source) {
                Some(math) => out.write(&math),
                None => out.styled(source.trim(), EntityKind::Code),
            },
            MdEvent::DisplayMath(source) => {
                out.separate(2);
                match unicode_math(&source) {
                    Some(math) => out.write(&math),
                    None => out.styled(
                        source.trim(),
                        EntityKind::Pre {
                            language: Some("latex".into()),
                        },
                    ),
                }
                out.separate(2);
            }
            MdEvent::SoftBreak | MdEvent::HardBreak => out.write("\n"),
            MdEvent::Rule => {
                out.separate(2);
                out.write("———");
                out.separate(2);
            }
            _ => {}
        }
        if out.text.len() > RENDER_LIMIT || out.entities.len() > 65_536 {
            return None;
        }
    }
    Some((out.text, exclusive_entities(out.entities)?))
}
fn math_symbol(command: &str) -> &str {
    match command {
        "\\alpha" => "α",
        "\\beta" => "β",
        "\\gamma" => "γ",
        "\\delta" => "δ",
        "\\epsilon" => "ϵ",
        "\\varepsilon" => "ε",
        "\\zeta" => "ζ",
        "\\eta" => "η",
        "\\theta" => "θ",
        "\\vartheta" => "ϑ",
        "\\iota" => "ι",
        "\\kappa" => "κ",
        "\\varkappa" => "ϰ",
        "\\lambda" => "λ",
        "\\mu" => "μ",
        "\\nu" => "ν",
        "\\xi" => "ξ",
        "\\omicron" => "ο",
        "\\pi" => "π",
        "\\varpi" => "ϖ",
        "\\rho" => "ρ",
        "\\varrho" => "ϱ",
        "\\sigma" => "σ",
        "\\varsigma" => "ς",
        "\\tau" => "τ",
        "\\upsilon" => "υ",
        "\\phi" => "ϕ",
        "\\varphi" => "φ",
        "\\chi" => "χ",
        "\\psi" => "ψ",
        "\\omega" => "ω",
        "\\Alpha" => "Α",
        "\\Beta" => "Β",
        "\\Gamma" => "Γ",
        "\\Delta" => "Δ",
        "\\Epsilon" => "Ε",
        "\\Zeta" => "Ζ",
        "\\Eta" => "Η",
        "\\Theta" => "Θ",
        "\\Iota" => "Ι",
        "\\Kappa" => "Κ",
        "\\Lambda" => "Λ",
        "\\Mu" => "Μ",
        "\\Nu" => "Ν",
        "\\Xi" => "Ξ",
        "\\Omicron" => "Ο",
        "\\Pi" => "Π",
        "\\Rho" => "Ρ",
        "\\Sigma" => "Σ",
        "\\Tau" => "Τ",
        "\\Upsilon" => "Υ",
        "\\Phi" => "Φ",
        "\\Chi" => "Χ",
        "\\Psi" => "Ψ",
        "\\Omega" => "Ω",
        "\\le" | "\\leq" => "≤",
        "\\ge" | "\\geq" => "≥",
        "\\ne" | "\\neq" => "≠",
        "\\approx" => "≈",
        "\\equiv" => "≡",
        "\\sim" => "∼",
        "\\simeq" => "≃",
        "\\cong" => "≅",
        "\\propto" => "∝",
        "\\pm" => "±",
        "\\mp" => "∓",
        "\\times" => "×",
        "\\div" => "÷",
        "\\cdot" => "·",
        "\\circ" => "∘",
        "\\oplus" => "⊕",
        "\\otimes" => "⊗",
        "\\odot" => "⊙",
        "\\perp" | "\\bot" => "⊥",
        "\\parallel" => "∥",
        "\\partial" => "∂",
        "\\nabla" => "∇",
        "\\infty" => "∞",
        "\\forall" => "∀",
        "\\exists" => "∃",
        "\\nexists" => "∄",
        "\\neg" | "\\lnot" => "¬",
        "\\land" | "\\wedge" => "∧",
        "\\lor" | "\\vee" => "∨",
        "\\in" => "∈",
        "\\notin" => "∉",
        "\\ni" | "\\owns" => "∋",
        "\\subset" => "⊂",
        "\\subseteq" => "⊆",
        "\\subsetneq" => "⊊",
        "\\supset" => "⊃",
        "\\supseteq" => "⊇",
        "\\cup" => "∪",
        "\\cap" => "∩",
        "\\setminus" => "∖",
        "\\emptyset" | "\\varnothing" => "∅",
        "\\to" | "\\rightarrow" => "→",
        "\\gets" | "\\leftarrow" => "←",
        "\\leftrightarrow" => "↔",
        "\\Rightarrow" | "\\implies" => "⇒",
        "\\Leftarrow" | "\\impliedby" => "⇐",
        "\\Leftrightarrow" | "\\iff" => "⇔",
        "\\mapsto" => "↦",
        "\\uparrow" => "↑",
        "\\downarrow" => "↓",
        "\\sum" => "∑",
        "\\prod" => "∏",
        "\\int" => "∫",
        "\\oint" => "∮",
        "\\dots" | "\\ldots" => "…",
        "\\cdots" => "⋯",
        "\\langle" => "⟨",
        "\\rangle" => "⟩",
        "\\lceil" => "⌈",
        "\\rceil" => "⌉",
        "\\lfloor" => "⌊",
        "\\rfloor" => "⌋",
        "\\Vert" | "\\lVert" | "\\rVert" | "\\|" => "‖",
        "\\vert" | "\\lvert" | "\\rvert" => "|",
        "\\{" | "\\lbrace" => "{",
        "\\}" | "\\rbrace" => "}",
        "\\_" => "_",
        "\\%" => "%",
        "\\#" => "#",
        "\\&" => "&",
        "\\$" => "$",
        "\\," | "\\:" | "\\;" | "\\ " | "\\quad" | "\\qquad" => " ",
        "\\!" => "",
        _ => command,
    }
}

fn math_alphabet(text: &str, command: &str) -> String {
    let alphabet = if command == "\\mathcal" {
        "𝒜ℬ𝒞𝒟ℰℱ𝒢ℋℐ𝒥𝒦ℒℳ𝒩𝒪𝒫𝒬ℛ𝒮𝒯𝒰𝒱𝒲𝒳𝒴𝒵"
    } else {
        "𝔸𝔹ℂ𝔻𝔼𝔽𝔾ℍ𝕀𝕁𝕂𝕃𝕄ℕ𝕆ℙℚℝ𝕊𝕋𝕌𝕍𝕎𝕏𝕐ℤ"
    };
    text.chars()
        .map(|c| {
            if c.is_ascii_uppercase() {
                alphabet.chars().nth((c as u8 - b'A') as usize).unwrap_or(c)
            } else {
                c
            }
        })
        .collect()
}

fn math_script(marker: &str, text: &str) -> String {
    let (plain, glyphs) = if marker == "^" {
        (
            "0123456789+-=()abcdefghijklmnopqrstuvwxyzABDEGHIJKLMNOPRTUVWβγδθφχ",
            "⁰¹²³⁴⁵⁶⁷⁸⁹⁺⁻⁼⁽⁾ᵃᵇᶜᵈᵉᶠᵍʰⁱʲᵏˡᵐⁿᵒᵖ𐞥ʳˢᵗᵘᵛʷˣʸᶻᴬᴮᴰᴱᴳᴴᴵᴶᴷᴸᴹᴺᴼᴾᴿᵀᵁⱽᵂᵝᵞᵟᶿᵠᵡ",
        )
    } else {
        (
            "0123456789+-=()aehijklmnoprstuvxβγρφχ",
            "₀₁₂₃₄₅₆₇₈₉₊₋₌₍₎ₐₑₕᵢⱼₖₗₘₙₒₚᵣₛₜᵤᵥₓᵦᵧᵨᵩᵪ",
        )
    };
    let rendered: Option<String> = text
        .chars()
        .map(|c| {
            plain
                .chars()
                .zip(glyphs.chars())
                .find_map(|(p, g)| (p == c).then_some(g))
        })
        .collect();
    rendered.unwrap_or_else(|| {
        if marker == "^" && text.chars().count() > 1 {
            format!("^({text})")
        } else {
            format!("{marker}{text}")
        }
    })
}

fn math_operand(text: String) -> String {
    if text.chars().count() > 1 {
        format!("({text})")
    } else {
        text
    }
}

struct Tex<'a>(&'a str);

impl<'a> Tex<'a> {
    fn token(&mut self) -> Option<&'a str> {
        let first = self.0.chars().next()?;
        let len = if let Some(rest) = self.0.strip_prefix('\\') {
            let letters = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
            1 + if letters == 0 {
                rest.chars().next().map_or(0, char::len_utf8)
            } else {
                letters
            }
        } else {
            first.len_utf8()
        };
        let (token, rest) = self.0.split_at(len);
        self.0 = rest;
        Some(token)
    }

    fn sequence(
        &mut self,
        grouped: bool,
        depth: usize,
        fraction: bool,
        literal: bool,
    ) -> Option<(String, bool)> {
        let mut out = String::new();
        let mut fraction_start = None;
        let mut whitespace = String::new();
        while let Some(token) = self.token() {
            if token == "}" && grouped {
                return Some((out, fraction_start == Some(0)));
            }
            if !literal && !token.starts_with('\\') && token.chars().all(char::is_whitespace) {
                if !out.is_empty() {
                    whitespace.push_str(token);
                }
                continue;
            }
            if !literal && matches!(token, "^" | "_") {
                if let Some(start) = fraction_start {
                    out.insert(start, '(');
                    out.push(')');
                }
            } else {
                out.push_str(&whitespace);
            }
            whitespace.clear();
            let start = out.len();
            fraction_start = self
                .atom(token, &mut out, depth, fraction, literal)?
                .then_some(start);
        }
        (!grouped).then_some((out, fraction_start == Some(0)))
    }

    fn argument(&mut self, depth: usize, fraction: bool, literal: bool) -> Option<String> {
        self.0 = self.0.trim_start();
        let token = self.token().filter(|&token| token != "}")?;
        let mut out = String::new();
        self.atom(token, &mut out, depth, fraction, literal)?;
        Some(out)
    }

    fn atom(
        &mut self,
        token: &str,
        out: &mut String,
        depth: usize,
        fraction: bool,
        literal: bool,
    ) -> Option<bool> {
        // Deep or unbalanced input stays readable as source, without unbounded recursion.
        if depth >= 64 {
            return None;
        }
        match token {
            "\\begin" | "\\end" | "\\matrix" | "\\pmatrix" | "\\bmatrix" | "\\Bmatrix"
            | "\\vmatrix" | "\\Vmatrix" | "\\cases" | "\\align" | "\\aligned" | "\\\\" => {
                return None
            }
            "{" => {
                let (text, bare_fraction) = self.sequence(true, depth + 1, fraction, literal)?;
                out.push_str(&text);
                return Some(bare_fraction);
            }
            "}" => return None,
            "^" | "_" if !literal => {
                let script = self.argument(depth + 1, fraction, false)?;
                out.push_str(&math_script(token, &script));
            }
            "\\frac" | "\\tfrac" | "\\dfrac" => {
                if fraction {
                    return None;
                }
                let numerator = self.argument(depth + 1, true, literal)?;
                let denominator = self.argument(depth + 1, true, literal)?;
                out.push_str(&math_operand(numerator));
                out.push('/');
                out.push_str(&math_operand(denominator));
                return Some(true);
            }
            "\\sqrt" => {
                if self.0.trim_start().starts_with('[') {
                    return None;
                }
                out.push('√');
                out.push_str(&math_operand(self.argument(
                    depth + 1,
                    fraction,
                    literal,
                )?));
            }
            "\\text" | "\\mathrm" | "\\operatorname" => {
                out.push_str(&self.argument(depth + 1, fraction, literal || token == "\\text")?);
            }
            "\\mathcal" | "\\mathbb" => {
                let operand = self.argument(depth + 1, fraction, literal)?;
                out.push_str(&math_alphabet(&operand, token));
            }
            "\\left" | "\\right" => {
                self.0 = self.0.trim_start();
                if let Some(rest) = self.0.strip_prefix('.') {
                    self.0 = rest;
                }
            }
            _ => out.push_str(math_symbol(token)),
        }
        Some(false)
    }
}

fn unicode_math(source: &str) -> Option<String> {
    Tex(source)
        .sequence(false, 0, false, false)
        .map(|(text, _)| text)
}

fn control_budget(deadline: u64) -> Result<Duration> {
    let remaining = deadline.saturating_sub(now_ms());
    if remaining == 0 {
        return Err("Control request deadline exceeded".into());
    }
    Ok(Duration::from_millis(remaining))
}
fn check_delivery(
    req: &Value,
    state: Option<&Arc<Mutex<OutboundState>>>,
    timeout: Duration,
    emit: &mut impl FnMut(&Value) -> io::Result<()>,
) -> std::result::Result<(), ApiFailure> {
    // Legacy Hubs do not issue generation-bound reservations.
    let Some(generation) = req.get("binding_generation") else {
        return Ok(());
    };
    let state = state.ok_or("Missing delivery state")?;
    let id = str_at(req, "delivery_id").ok_or("Missing delivery ID")?;
    let (tx, rx) = mpsc::channel();
    state
        .lock()
        .map_err(|_| "Outbound state unavailable")?
        .permit = Some((id.into(), tx));
    let check = json!({"op":"delivery_check","delivery_id":id,"binding_generation":generation});
    let allowed =
        emit(&check).is_ok() && rx.recv_timeout(timeout.min(Duration::from_secs(2))) == Ok(true);
    state
        .lock()
        .map_err(|_| "Outbound state unavailable")?
        .permit = None;
    if !allowed {
        return Err(ApiFailure::deferred(
            "Channel binding changed or could not be confirmed",
        ));
    }
    Ok(())
}
fn send_message(
    config: &Value,
    chat: &str,
    text: &str,
    entities: &[MessageEntity],
    budget: Duration,
    state: Option<&Arc<Mutex<OutboundState>>>,
    mut authorize: impl FnMut(Duration) -> std::result::Result<(), ApiFailure>,
) -> std::result::Result<String, ApiFailure> {
    let started = Instant::now();
    let destination = state.zip(bot_identity(config).map(|bot| (bot, chat.to_owned())));
    if let Some((state, key)) = &destination {
        let mut s = state.lock().map_err(|_| "Outbound state unavailable")?;
        let cooldown = s.remaining_cooldown(&key.0, chat);
        if cooldown.is_some() || !s.in_flight.insert(key.clone()) {
            return Err(ApiFailure {
                message: "Telegram sendMessage waiting for destination cooldown or active send"
                    .into(),
                status: cooldown.map(|_| 429),
                kind: FailureKind::Deferred,
                retry_after: Some(cooldown.unwrap_or(1)),
            });
        }
    }
    let plain_body = || json!({"chat_id":chat,"text":text});
    let mut body = plain_body();
    if !entities.is_empty() {
        body["entities"] = Value::Array(entities.iter().map(MessageEntity::wire).collect());
    }
    let mut post = |body| {
        authorize(budget.saturating_sub(started.elapsed()))?;
        let remaining = budget.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(ApiFailure::deferred(
                "Telegram sendMessage deadline exceeded before send",
            ));
        }
        api_with_timeout(config, "sendMessage", body, remaining)
    };
    let mut result = post(body);
    if !entities.is_empty()
        && result
            .as_ref()
            .is_err_and(|error| error.status == Some(400) && error.kind == FailureKind::Rejected)
    {
        // Telegram rejected this request without sending it. Keep the same destination slot.
        result = post(plain_body());
    }
    if let Some((state, key)) = destination {
        if let Ok(mut s) = state.lock() {
            if let Some(wait) = result.as_ref().err().and_then(|e| e.retry_after) {
                s.record_cooldown(&key.0, chat, wait);
            }
            s.in_flight.remove(&key);
            s.available.notify_all();
        }
    }
    result.map(|r| r["message_id"].to_string())
}
fn send(
    config: &Value,
    chat: &str,
    text: &str,
    deadline: u64,
    state: Option<&Arc<Mutex<OutboundState>>>,
) -> std::result::Result<(), ApiFailure> {
    for text in plain_chunks(text) {
        loop {
            let result = send_message(
                config,
                chat,
                text,
                &[],
                control_budget(deadline)?,
                state,
                |_| Ok(()),
            );
            let Err(error) = result else {
                break;
            };
            let Some(state) = state.filter(|_| error.kind == FailureKind::Deferred) else {
                return Err(error);
            };
            let key = (bot_identity(config).unwrap_or_default(), chat.to_owned());
            let mut guard = state.lock().map_err(|_| "Outbound state unavailable")?;
            let available = guard.available.clone();
            while guard.in_flight.contains(&key) || guard.remaining_cooldown(&key.0, chat).is_some()
            {
                let mut wait = control_budget(deadline)?;
                if let Some(until) = guard.cooldowns.get(&key) {
                    wait = wait.min(until.saturating_duration_since(Instant::now()));
                }
                guard = available
                    .wait_timeout(guard, wait)
                    .map_err(|_| "Outbound state unavailable")?
                    .0;
            }
        }
    }
    Ok(())
}
#[cfg(test)]
fn delivery(config: &Value, req: &Value, state: Option<&Arc<Mutex<OutboundState>>>) -> Value {
    delivery_with_emit(config, req, state, |_| Ok(()))
}

fn delivery_with_emit(
    config: &Value,
    req: &Value,
    state: Option<&Arc<Mutex<OutboundState>>>,
    mut emit_frame: impl FnMut(&Value) -> io::Result<()>,
) -> Value {
    let mut ids: Vec<String> = req["already_sent_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(id)
        .collect();
    let hub_prefix_len = ids.len();
    let claim_until = req["claim_until_ms"].as_u64();
    let budget_ms = || {
        claim_until
            .unwrap_or_default()
            .saturating_sub(now_ms())
            .saturating_sub(500)
    };
    let signal = &req["signal"];
    let key = DeliveryKey {
        bot: bot_identity(config).unwrap_or_default(),
        chat: str_at(&req["config"], "chatId").unwrap_or_default().into(),
        principal: str_at(req, "principal_id").unwrap_or_default().into(),
        seq: req["seq"].as_u64(),
        signal: str_at(signal, "signal_id")
            .or_else(|| str_at(req, "delivery_id"))
            .unwrap_or_default()
            .into(),
    };
    let mut retain_snapshot = false;
    let unknown = |message: &str| ApiFailure {
        kind: FailureKind::Unknown,
        ..ApiFailure::from(message)
    };
    let result = (|| -> std::result::Result<(), ApiFailure> {
        let outbound = state
            .map(|state| {
                state
                    .lock()
                    .map_err(|_| unknown("Outbound state unavailable"))
            })
            .transpose()?;
        let snapshot = outbound.as_ref().and_then(|state| state.unsettled.as_ref());
        let same_key = snapshot.filter(|snapshot| snapshot.delivery_key == key);
        if req["unsettled_retry"] == true {
            if let Some(snapshot) = same_key.filter(|snapshot| {
                snapshot.pipe_reported
                    && snapshot
                        .outcome
                        .as_ref()
                        .err()
                        .is_none_or(|error| error.kind != FailureKind::Unknown)
                    && snapshot.sent_msg_ids.starts_with(&ids)
            }) {
                ids.clone_from(&snapshot.sent_msg_ids);
                // Replay the outcome, not the send: even a known rejection may
                // have been reported before the Hub lost its terminal commit.
                retain_snapshot = true;
                return snapshot.outcome.clone();
            }
            return Err(unknown(
                "The previous Telegram send could not be reconciled",
            ));
        }
        if req["retry_safe"] != true && (!ids.is_empty() || req["attempt_spent"] == true) {
            return Err(unknown("The Hub has not confirmed a safe Telegram retry"));
        }
        if same_key.is_some_and(|snapshot| {
            !ids.starts_with(&snapshot.sent_msg_ids)
                || snapshot
                    .outcome
                    .as_ref()
                    .is_err_and(|error| error.kind == FailureKind::Unknown)
        }) {
            return Err(unknown(
                "The Hub has not confirmed the previous Telegram send",
            ));
        }
        if same_key.is_none() && snapshot.is_some_and(|snapshot| !snapshot.pipe_reported) {
            return Err(ApiFailure::deferred(
                "A Telegram delivery outcome is still unsettled",
            ));
        }
        retain_snapshot = same_key.is_some();
        drop(outbound);
        if key.chat.is_empty() {
            return Err("Chat ID is required".into());
        }
        if claim_until.is_none() {
            return Err("Delivery reservation deadline is required".into());
        }
        if budget_ms() == 0 {
            return Err(ApiFailure::deferred(
                "Delivery reservation expired before send",
            ));
        }
        let from = &signal["from"];
        let legacy_header = format!("Cito · {}", sender_line(from, None));
        let legacy_units = legacy_header.encode_utf16().count();
        let body = signal["message"].as_str().unwrap_or("");
        // The Hub stores only confirmed message IDs. Partition exactly once,
        // with the v0.32.0 header, before changing any visible sender context.
        let (text, entities) = render_bounded(&legacy_header, body).ok_or_else(|| {
            if ids.is_empty() {
                ApiFailure::from("Telegram message formatting exceeds budget")
            } else {
                unknown("Telegram message partition exceeds formatting budget")
            }
        })?;
        let mut chunks = message_chunks(&text, &entities).peekable();
        for _ in 0..hub_prefix_len {
            if chunks.next().is_none() {
                return Err(unknown(
                    "Telegram message ID prefix exceeds the compatible partition",
                ));
            }
        }
        // Reuse the compact label across arbitrarily many pure-header parts.
        let full_label = std::cell::LazyCell::new(|| sender_line(from, Some(4096)));
        while let Some((part, mut entities, start)) = chunks.next() {
            let projected;
            let text = if start < legacy_units {
                // The legacy sender is a single bold line. Keep the exact
                // separator and clipped body, even across a split newline.
                let rest = &part[part.find('\n').unwrap_or(part.len())..];
                let headroom = 4096 - rest.encode_utf16().count();
                let header = if start == 0 && rest.is_empty() {
                    full_label.clone()
                } else if start == 0 {
                    sender_line(from, Some(headroom))
                } else if rest.trim().is_empty() {
                    shorten(
                        &format!("{} (cont. {})", &*full_label, ids.len() + 1),
                        headroom,
                    )
                } else {
                    String::new()
                };
                let old = entities[0].length;
                let new = header.encode_utf16().count();
                for entity in &mut entities[1..] {
                    entity.offset = entity.offset - old + new;
                }
                if new == 0 {
                    entities.remove(0);
                    rest
                } else {
                    entities[0].length = new;
                    projected = format!("{header}{rest}");
                    &projected
                }
            } else {
                part
            };
            let budget = budget_ms();
            if budget == 0 {
                return Err(ApiFailure::deferred(
                    "Delivery reservation expired before send",
                ));
            }
            match send_message(
                config,
                &key.chat,
                text,
                &entities,
                Duration::from_millis(budget.min(25_000)),
                state,
                |remaining| check_delivery(req, state, remaining, &mut emit_frame),
            ) {
                Ok(id) => ids.push(id),
                Err(mut error) => {
                    retain_snapshot |= error.kind == FailureKind::Unknown;
                    if error.kind == FailureKind::ChatUnavailable {
                        let target = state
                            .and_then(|state| {
                                state
                                    .lock()
                                    .ok()?
                                    .bot_username(&key.bot)
                                    .map(|name| format!("@{name}"))
                            })
                            .unwrap_or_else(|| "the bot".into());
                        error.message.push_str(&format!(" Delivery unverified: send /start to {target} or click Send Test to verify delivery."));
                    }
                    return Err(error);
                }
            }
            if chunks.peek().is_some() {
                let progress = json!({"op":"delivered","delivery_id":req["delivery_id"],"progress":true,"external_msg_ids":ids});
                if emit_frame(&progress).is_err() {
                    return Err(ApiFailure::deferred(
                        "Could not report Telegram delivery progress",
                    ));
                }
            }
        }
        Ok(())
    })();
    let frame = delivery_frame(req, &ids, &result);
    // The delivery worker also handles acks, so neither can overtake settlement.
    let emitted = emit_frame(&frame).is_ok();
    if retain_snapshot || ids.len() > hub_prefix_len {
        if let Some(mut state) = state.and_then(|state| state.lock().ok()) {
            state.unsettled = Some(DeliverySnapshot {
                delivery_id: str_at(req, "delivery_id").unwrap_or_default().into(),
                pipe_reported: emitted,
                delivery_key: key,
                sent_msg_ids: ids,
                outcome: result,
            });
        }
    }
    frame
}

fn delivery_frame(
    req: &Value,
    ids: &[String],
    outcome: &std::result::Result<(), ApiFailure>,
) -> Value {
    let error = outcome.as_ref().err();
    json!({"op":"delivered","delivery_id":req["delivery_id"],"acknowledge_settlement":true,
        "ok":outcome.is_ok(),"retryable":error.is_some_and(ApiFailure::retryable),
        "deferred":error.is_some_and(|e| e.kind == FailureKind::Deferred),
        "effect_unknown":error.is_some_and(|e| e.kind == FailureKind::Unknown),"external_msg_id":ids.last(),
        "external_msg_ids":ids,"error":error.map(|e| &e.message),"retry_after":error.and_then(|e| e.retry_after)})
}

fn bot_username(me: &Value, config: &Value) -> Option<String> {
    let username = str_at(me, "username")?;
    (!username.is_empty()
        && username.len() <= 32
        && username
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && str_at(config, "botToken") != Some(username))
    .then(|| username.to_owned())
}

fn rpc(config: &Value, req: &Value, state: Option<&Arc<Mutex<OutboundState>>>) -> Value {
    let c = if req["hub_config"].is_object() {
        &req["hub_config"]
    } else {
        config
    };
    let deadline = req["control_deadline_ms"]
        .as_u64()
        .unwrap_or_else(|| now_ms() + 8000);
    let result = (|| -> std::result::Result<Value, ApiFailure> {
        let me = api_with_timeout(c, "getMe", json!({}), control_budget(deadline)?)?;
        let username = bot_username(&me, c).ok_or("Bot username is unavailable")?;
        if req["op"] == "format_pair" {
            return Ok(
                json!({"pairing_command":format!("/start {}",str_at(req,"code").ok_or("Pairing code is required")?),"instruction":format!("Send \"/start {}\" to @{username}",str_at(req,"code").ok_or("Pairing code is required")?),"bot_username":username,"service_label":format!("@{username}"),"pairing_url":format!("https://t.me/{username}?start={}",str_at(req,"code").ok_or("Pairing code is required")?)}),
            );
        }
        let detail = if let Some(chat) = str_at(&req["user_config"], "chatId") {
            let user = str_at(req, "user")
                .map(|u| u.trim_start_matches('@'))
                .filter(|u| !u.is_empty())
                .unwrap_or("user");
            send(
                c,
                chat,
                &format!("Cito test message for @{user}"),
                deadline,
                state,
            )?;
            "Test alert sent to your destination".to_owned()
        } else {
            format!("Bot @{username} verified")
        };
        Ok(json!({"detail":detail,"bot_username":username,"service_label":format!("@{username}")}))
    })();
    match result {
        Ok(mut v) => {
            v["op"] = json!("rpc_result");
            v["req_id"] = req["req_id"].clone();
            v["ok"] = json!(true);
            v["error"] = Value::Null;
            v
        }
        Err(e) => {
            let error = if e.status.is_none() && control_budget(deadline).is_err() {
                "Control request deadline exceeded"
            } else {
                &e.message
            };
            json!({"op":"rpc_result","req_id":req["req_id"],"ok":false,"error":error,"effect_unknown":e.kind == FailureKind::Unknown,"retry_after":e.retry_after})
        }
    }
}
#[cfg(test)]
mod control_tests {
    use super::*;
    #[test]
    fn rpc_shares_one_deadline_and_skips_expired_queue_work() {
        use std::io::Write;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = super::tests::mock_config(&listener);
        let reply = std::thread::scope(|threads| {
            let client = threads.spawn(|| {
                let req = json!({"op":"test","req_id":"bounded","user_config":{"chatId":"123"},"control_deadline_ms":now_ms()+3000});
                rpc(&config, &req, None)
            });
            let (get_me, _) = super::tests::mock_method(&listener, "getMe");
            std::thread::sleep(Duration::from_millis(1500));
            super::tests::mock_reply(
                get_me,
                "200 OK",
                json!({"ok":true,"result":{"username":"sample_bot"}}),
            );
            let (mut send_message, _) = super::tests::mock_method(&listener, "sendMessage");
            // The reply misses the shared deadline but would fit a fresh 3 s budget.
            std::thread::sleep(Duration::from_millis(2000));
            let body = json!({"ok":true,"result":{"message_id":42}}).to_string();
            if let Err(error) = write!(
                send_message,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ) {
                assert!(
                    matches!(
                        error.kind(),
                        io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
                    ),
                    "{error}"
                );
            }
            client.join().unwrap()
        });
        assert_eq!(reply["ok"], false, "{reply}");
        assert_eq!(reply["req_id"], "bounded");
        assert_eq!(reply["error"], "Control request deadline exceeded");
        assert_eq!(reply["effect_unknown"], true);
        let expired = rpc(
            &config,
            &json!({"op":"test","user_config":{"chatId":"123"},"control_deadline_ms":now_ms()-1}),
            None,
        );
        assert_eq!(expired["ok"], false);
        assert_eq!(expired["error"], "Control request deadline exceeded");
        super::tests::assert_no_sends(&listener);
    }

    #[test]
    fn test_pair_and_reply_notices_share_the_utf16_limit() {
        use super::tests::{assert_no_sends, mock_config, mock_method, mock_reply};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let value = "😀".repeat(2050);
        std::thread::scope(|threads| {
            let worker = threads.spawn(|| {
                let (stream, _) = mock_method(&listener, "getMe");
                mock_reply(
                    stream,
                    "200 OK",
                    json!({"ok":true,"result":{"username":"sample_bot"}}),
                );
                for prefix in [
                    "Cito test message for @",
                    "Paired with Cito as @",
                    "I couldn’t send that reply.\n",
                ] {
                    let mut text = String::new();
                    for _ in 0..2 {
                        let (stream, body) = mock_method(&listener, "sendMessage");
                        let chunk = body["text"].as_str().unwrap();
                        assert!(chunk.encode_utf16().count() <= 4096);
                        text.push_str(chunk);
                        mock_reply(
                            stream,
                            "200 OK",
                            json!({"ok":true,"result":{"message_id":42}}),
                        );
                    }
                    assert_eq!(text, format!("{prefix}{value}"));
                }
            });
            let reply = rpc(
                &config,
                &json!({"op":"test","user":value,"user_config":{"chatId":"123"}}),
                None,
            );
            assert_eq!(reply["ok"], true, "{reply}");

            let mut runtime = Runtime::new(config.clone(), mpsc::channel().0);
            let update = |text| json!({"message":{"chat":{"type":"private","id":123},"from":{"id":123},"text":text}});
            runtime.update(&update("/start cito-code"), 1).unwrap();
            runtime
                .request(json!({"op":"pair_ack","code":"cito-code","ok":true,"owner_user":value}));
            runtime.update(&update("Reply"), 2).unwrap();
            runtime.request(json!({"op":"reply_ack","update_id":"2","ok":false,"error":value}));
            worker.join().unwrap();
        });
        assert_no_sends(&listener);
    }
}

#[derive(Clone, Copy)]
enum ApprovalChoice {
    Approve,
    Trust,
    Deny,
}
impl ApprovalChoice {
    const ALL: [Self; 3] = [Self::Approve, Self::Trust, Self::Deny];

    fn fields(self) -> (char, &'static str, &'static str) {
        match self {
            Self::Approve => ('a', "approve", "Approve"),
            Self::Trust => ('t', "trust", "Trust Session"),
            Self::Deny => ('d', "deny", "Deny"),
        }
    }
}

#[derive(PartialEq, Eq, Hash)]
struct ApprovalAddress {
    approval: String,
    card: String,
    chat: String,
    user: String,
}
impl ApprovalAddress {
    fn from_hub(frame: &Value) -> Option<Self> {
        Some(Self {
            approval: frame["approval_id"].as_str()?.into(),
            card: frame["card_id"].as_str()?.into(),
            chat: frame["external_chat_id"].as_str()?.into(),
            user: frame["external_user_id"].as_str()?.into(),
        })
    }

    // The Hub generates each ID from 16 bytes of entropy in lowercase hex.
    // Preserve both full IDs: 32 bytes encode to 43 Base64url characters.
    fn button_key(&self) -> Option<String> {
        let mut bytes = [0; 32];
        for (hex, out) in [
            self.approval.strip_prefix("ap_")?,
            self.card.strip_prefix("card_")?,
        ]
        .into_iter()
        .zip(bytes.chunks_exact_mut(16))
        {
            if hex.len() != 32
                || !hex
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return None;
            }
            for (pair, byte) in hex.as_bytes().chunks_exact(2).zip(out) {
                *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
            }
        }
        Some(URL_SAFE_NO_PAD.encode(bytes))
    }
}

struct ApprovalCallback {
    address: ApprovalAddress,
    query_id: String,
    message_id: u64,
    choice: ApprovalChoice,
}
impl ApprovalCallback {
    fn parse(query: &Value) -> Option<Self> {
        let message = &query["message"];
        let chat = message["chat"]["id"].as_i64()?;
        let user = query["from"]["id"].as_i64()?;
        if chat <= 0 || chat != user || message["chat"]["type"] != "private" {
            return None;
        }
        let message_id = message["message_id"].as_u64().filter(|n| *n > 0)?;
        let query_id = query["id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))?;
        let data = query["data"].as_str()?.strip_prefix("ap:")?;
        if data.len() != 44 {
            return None;
        }
        let (choice, encoded) = data.split_at_checked(1)?;
        let choice = ApprovalChoice::ALL
            .into_iter()
            .find(|c| choice.starts_with(c.fields().0))?;
        let bytes = URL_SAFE_NO_PAD.decode(encoded).ok()?;
        let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let (approval, card) = bytes.split_at_checked(16)?;
        if card.len() != 16 {
            return None;
        }
        Some(Self {
            address: ApprovalAddress {
                approval: format!("ap_{}", hex(approval)),
                card: format!("card_{}", hex(card)),
                chat: chat.to_string(),
                user: user.to_string(),
            },
            query_id: query_id.into(),
            message_id,
            choice,
        })
    }

    fn decision(&self, update_id: &str) -> Value {
        let address = &self.address;
        json!({"op":"approval_decision", "update_id":update_id,
            "approval_id":address.approval, "card_id":address.card,
            "external_chat_id":address.chat, "external_user_id":address.user,
            "decision":self.choice.fields().1})
    }
}

fn approval_detail(frame: &Value) -> String {
    // The Hub emits one canonical consequence, not separate requester or target lines.
    let line = |text, limit| shorten(&safe_inline(text), limit);
    let consequence = line(str_at(frame, "consequence").unwrap_or(""), 2800);
    let mut text = format!("Action: {consequence}");
    if let Some(reason) = str_at(frame, "reason")
        .map(|s| line(s, 500))
        .filter(|s| !s.is_empty())
    {
        text.push_str(&format!("\nRequester note (unverified): {reason}"));
    }
    text
}

fn approval_status(settlement: &Value) -> Option<&'static str> {
    match (
        str_at(settlement, "decision_status"),
        str_at(settlement, "execution_status"),
    ) {
        (Some("denied"), _) => Some("Denied"),
        (Some("expired"), _) => Some("Expired"),
        (Some("approved"), Some("superseded")) => Some("Approved, but no longer applicable"),
        (Some("approved"), Some("committed")) if settlement["grant_status"] == "granted" => {
            Some("Approved and applied; session trusted")
        }
        (Some("approved"), Some("committed")) => Some("Approved and applied"),
        _ => None,
    }
}

struct ApprovalMessage {
    id: u64,
    // None is a completed edit, retained briefly to collapse racing notices.
    text: Option<String>,
    retain_until_ms: u64,
}
type ApprovalMessages = HashMap<(String, ApprovalAddress), ApprovalMessage>;

fn deliver_approval(
    config: &Value,
    frame: &Value,
    messages: &mut ApprovalMessages,
) -> std::result::Result<Option<u64>, ApiFailure> {
    let address = ApprovalAddress::from_hub(frame).ok_or("Invalid approval address")?;
    let expires = frame["expires_at_ms"]
        .as_u64()
        .ok_or("Missing approval expiry")?;
    let now = now_ms();
    if expires <= now {
        return Ok(None);
    }
    let binding = &frame["user_config"];
    let interactive = frame["inbound_mode"] == "primary"
        && binding["_external_chat_id"] == address.chat
        && binding["_external_user_id"] == address.user
        && address.chat == address.user
        && address.chat.parse::<i64>().is_ok_and(|n| n > 0);
    let key = (
        bot_identity(config).ok_or("Bot Token is required")?,
        address,
    );
    messages.retain(|_, message| message.retain_until_ms > now);
    if let Some(message) = messages.get(&key) {
        return Ok(Some(message.id));
    }
    let detail = approval_detail(frame);
    let text = if interactive {
        format!("Approval requested\n{detail}\nTrust Session also approves future requests from this session.")
    } else {
        format!("Approval requested — respond on the Hub\n{detail}")
    };
    let mut body = json!({"chat_id":key.1.chat,"text":text});
    if interactive {
        if messages.len() >= 4096 {
            messages.retain(|_, message| message.text.is_some());
            if messages.len() >= 4096 {
                return Err(ApiFailure::deferred(
                    "Too many Telegram approval cards awaiting settlement",
                ));
            }
        }
        let data = key.1.button_key().ok_or("Invalid approval identifiers")?;
        let buttons: Vec<_> = ApprovalChoice::ALL
            .into_iter()
            .map(|choice| {
                let (code, _, label) = choice.fields();
                json!({"text":label,"callback_data":format!("ap:{code}{data}")})
            })
            .collect();
        body["reply_markup"] = json!({"inline_keyboard":[buttons]});
    }
    // Approval cards do not use signal delivery, so their IDs never enter TG-04.
    let sent = api_with_timeout(config, "sendMessage", body, Duration::from_secs(8))?;
    let id = sent["message_id"].as_u64().expect("validated message ID");
    if interactive {
        messages.insert(
            key,
            ApprovalMessage {
                id,
                text: Some(detail),
                // Allow delayed expiry notices without retaining old cards indefinitely.
                retain_until_ms: expires.saturating_add(86_400_000),
            },
        );
    }
    Ok(interactive.then_some(id))
}

fn edit_approval(
    config: &Value,
    messages: &mut ApprovalMessages,
    frame: &Value,
    callback: Option<ApprovalCallback>,
) -> std::result::Result<Option<u64>, ApiFailure> {
    let settlement = &frame["settlement"];
    let (address, id) = match callback {
        Some(callback) => (callback.address, callback.message_id),
        None => (
            ApprovalAddress::from_hub(frame).ok_or("Invalid approval address")?,
            str_at(frame, "external_message_ref")
                .and_then(|v| v.parse::<u64>().ok())
                .filter(|n| *n > 0)
                .ok_or("Missing approval message reference")?,
        ),
    };
    let Some(status) =
        approval_status(settlement).filter(|_| settlement["approval_id"] == address.approval)
    else {
        return Err("Missing terminal approval status".into());
    };
    let key = (
        bot_identity(config).ok_or("Bot Token is required")?,
        address,
    );
    // A callback can only edit a known card. After a restart, the Hub's
    // settlement notice carries both the confirmed message ID and its detail.
    let detail = match messages.get(&key) {
        Some(message) if message.id != id => return Err("Approval message mismatch".into()),
        Some(message) => match &message.text {
            Some(text) => text.clone(),
            None => return Ok(Some(id)),
        },
        None if frame["op"] == "on_approval_settled" => approval_detail(frame),
        None => return Ok(None),
    };
    let edited = api_with_timeout(
        config,
        "editMessageText",
        json!({
            "chat_id":key.1.chat,"message_id":id,
            "text":format!("Approval: {status}\n{detail}"),
            "reply_markup":{"inline_keyboard":[]}
        }),
        Duration::from_secs(8),
    )?;
    if !edited.is_null() && edited["message_id"] != id {
        return Err(ApiFailure::deferred("Telegram edited a different message"));
    }
    if let Some(message) = messages.get_mut(&key) {
        message.text = None;
        message.retain_until_ms = now_ms() + 60_000;
    }
    Ok(Some(id))
}

fn approval_receipt(frame: &Value, outcome: std::result::Result<Option<u64>, ApiFailure>) {
    let op = if frame["op"] == "deliver_approval" {
        "approval_delivered"
    } else {
        "approval_settled_ack"
    };
    let mut receipt = json!({"op":op,"approval_id":frame["approval_id"],"card_id":frame["card_id"],
        "external_chat_id":frame["external_chat_id"],"external_user_id":frame["external_user_id"],
        "external_message_ref":frame["external_message_ref"],"ok":outcome.is_ok()});
    match outcome {
        Ok(Some(id)) => receipt["external_message_ref"] = json!(id.to_string()),
        Ok(None) => return,
        Err(error) => {
            receipt["retryable"] = json!(error.retryable());
            receipt["retry_after_ms"] =
                json!(error.retry_after.unwrap_or_default().saturating_mul(1000));
            eprintln!("Telegram approval: {error}");
        }
    }
    emit(&receipt);
}

struct Pending {
    cursor: u64,
    outcome: UpdateOutcome,
}
enum UpdateOutcome {
    Awaiting(String),
    Retry,
    Done,
}
enum OutboundRequest {
    Frame(Value, Value),
    ApprovalAck(Value, ApprovalCallback, Value),
}
const OUTBOUND_QUEUE_CAPACITY: usize = 64;

struct Outbound {
    deliveries: mpsc::SyncSender<OutboundRequest>,
    control: mpsc::SyncSender<OutboundRequest>,
    feedback: mpsc::SyncSender<(Value, String, String)>,
    feedback_pending: usize,
    state: Arc<Mutex<OutboundState>>,
}
impl Outbound {
    fn new(events: mpsc::Sender<Event>) -> Self {
        let state = Arc::new(Mutex::new(OutboundState::default()));
        fn worker(state: Arc<Mutex<OutboundState>>) -> mpsc::SyncSender<OutboundRequest> {
            let (tx, rx) = mpsc::sync_channel::<OutboundRequest>(OUTBOUND_QUEUE_CAPACITY);
            if let Err(error) = std::thread::Builder::new().spawn(move || {
                let mut approvals = ApprovalMessages::new();
                while let Ok(work) = rx.recv() {
                    let (config, request) = match work {
                        OutboundRequest::Frame(config, request) => (config, request),
                        OutboundRequest::ApprovalAck(config, callback, ack) => {
                            let text = if ack["ok"] == true {
                                approval_status(&ack["settlement"]).unwrap_or("Decision received")
                            } else {
                                "Could not record this decision. Check the approval on the Hub."
                            };
                            if let Err(error) = api_with_timeout(
                                &config,
                                "answerCallbackQuery",
                                json!({
                                    "callback_query_id":callback.query_id,"text":text
                                }),
                                Duration::from_secs(2),
                            ) {
                                eprintln!("Telegram approval callback: {error}");
                            }
                            if ack["ok"] == true {
                                if let Err(error) =
                                    edit_approval(&config, &mut approvals, &ack, Some(callback))
                                {
                                    eprintln!("Telegram approval settlement: {error}");
                                }
                            }
                            continue;
                        }
                    };
                    match str_at(&request, "op").unwrap_or("") {
                        "deliver_approval" => {
                            approval_receipt(
                                &request,
                                deliver_approval(&config, &request, &mut approvals),
                            );
                        }
                        "on_approval_settled" => {
                            approval_receipt(
                                &request,
                                edit_approval(&config, &mut approvals, &request, None),
                            );
                        }
                        "deliver" => {
                            delivery_with_emit(&config, &request, Some(&state), try_emit);
                        }
                        "delivery_settled" => {
                            if let Ok(mut state) = state.lock() {
                                state.on_delivery_settled(&config, &request);
                            }
                        }
                        "on_acked" => {
                            if let Ok(mut state) = state.lock() {
                                state.on_acked(&config, &request);
                            }
                        }
                        _ => {
                            let _ = try_emit(&rpc(&config, &request, Some(&state)));
                        }
                    }
                }
            }) {
                // The receiver is dropped: submissions fail immediately as backpressure.
                eprintln!("Cannot start Telegram outbound worker: {error}");
            }
            tx
        }
        // A confirmation may wait for a destination slot. Keep it off both the
        // control path and the delivery lane that must release that slot.
        let (feedback, rx) = mpsc::sync_channel::<(Value, String, String)>(OUTBOUND_QUEUE_CAPACITY);
        let shared = state.clone();
        if let Err(error) = std::thread::Builder::new().spawn(move || {
            while let Ok((config, chat, text)) = rx.recv() {
                if let Err(error) = send(&config, &chat, &text, now_ms() + 60_000, Some(&shared)) {
                    eprintln!("Telegram confirmation: {error}");
                }
                let _ = events.send(Event::FeedbackDone);
            }
        }) {
            eprintln!("Cannot start Telegram feedback worker: {error}");
        }
        Self {
            deliveries: worker(Arc::clone(&state)),
            control: worker(Arc::clone(&state)),
            feedback,
            feedback_pending: 0,
            state,
        }
    }
    fn confirm(&mut self, config: &Value, chat: String, text: String) {
        if self.feedback.try_send((config.clone(), chat, text)).is_ok() {
            self.feedback_pending += 1;
        } else {
            eprintln!("Telegram confirmation worker unavailable");
        }
    }
    fn submit(&self, config: &Value, mut request: Value) {
        if matches!(
            str_at(&request, "op"),
            Some("on_acked" | "delivery_settled")
        ) {
            let _ = self
                .deliveries
                .try_send(OutboundRequest::Frame(config.clone(), request));
            return;
        }
        request["control_deadline_ms"] = json!(now_ms() + 8000);
        let tx = if request["op"] == "deliver" {
            &self.deliveries
        } else {
            &self.control
        };
        if tx
            .try_send(OutboundRequest::Frame(config.clone(), request.clone()))
            .is_err()
        {
            if request["op"] == "deliver" {
                let unsettled = request["unsettled_retry"] == true;
                let failure = ApiFailure {
                    kind: if unsettled {
                        FailureKind::Unknown
                    } else {
                        FailureKind::Deferred
                    },
                    ..ApiFailure::from("Outbound queue is full")
                };
                emit(&delivery_frame(&request, &[], &Err(failure)));
            } else {
                if matches!(
                    str_at(&request, "op"),
                    Some("deliver_approval" | "on_approval_settled")
                ) {
                    approval_receipt(
                        &request,
                        Err(ApiFailure::deferred("Approval queue is full")),
                    );
                    return;
                }
                emit(
                    &json!({"op":"rpc_result","req_id":request["req_id"],"ok":false,"error":"Outbound queue is full"}),
                );
            }
        }
    }
}
struct Runtime {
    outbound: Outbound,
    config: Value,
    inbound_mode: String,
    cursor: u64,
    last_update_ms: u64,
    cutoff_ms: Option<u64>,
    legacy_cursor: Option<u64>,
    pending: VecDeque<Pending>,
    reply_chats: HashMap<String, String>,
    pair_chats: HashMap<String, (String, String)>,
    approval_callbacks: HashMap<String, ApprovalCallback>,
}
impl Runtime {
    fn new(config: Value, events: mpsc::Sender<Event>) -> Self {
        Self {
            outbound: Outbound::new(events),
            config,
            inbound_mode: "primary".into(),
            cursor: 0,
            last_update_ms: 0,
            cutoff_ms: None,
            legacy_cursor: None,
            pending: VecDeque::new(),
            reply_chats: HashMap::new(),
            pair_chats: HashMap::new(),
            approval_callbacks: HashMap::new(),
        }
    }
    fn can_poll(&self) -> bool {
        self.inbound_mode != "outbound_only"
            && self.pending.is_empty()
            // Each update can produce at most one confirmation. Reserve the full
            // next batch before polling, without blocking stdin on a full queue.
            && self.outbound.feedback_pending + POLL_LIMIT <= OUTBOUND_QUEUE_CAPACITY
            && str_at(&self.config, "botToken").is_some()
    }

    // Stop sending the old offset before a long poll can cross Telegram's
    // one-week boundary and silently acknowledge an unrelated new ID range.
    fn rollover_probe(&self, now: u64) -> bool {
        self.cursor > 0
            && self.last_update_ms > 0
            && now.saturating_sub(self.last_update_ms) >= 604_800_000 - 35_000
    }
    fn save(&mut self) {
        self.save_with_rollover(false);
    }
    fn save_with_rollover(&mut self, rollover: bool) {
        let mut cursor = self.cursor;
        while self
            .pending
            .front()
            .is_some_and(|p| matches!(p.outcome, UpdateOutcome::Done))
        {
            if let Some(p) = self.pending.pop_front() {
                cursor = cursor.max(p.cursor);
            }
        }
        if cursor > self.cursor || rollover {
            self.cursor = cursor;
            // Only a dated new update can cross the old floor. Commit retirement
            // with its ACK, never with an earlier prefix before a retry gap.
            if self.legacy_cursor.is_some_and(|floor| cursor > floor) {
                self.cutoff_ms = None;
                self.legacy_cursor = None;
            }
            let mut frame = json!({
                "op":"cursor_save", "cursor":cursor.to_string(), "last_update_ms":self.last_update_ms,
                "cutoff_ms":self.cutoff_ms, "legacy_cursor":self.legacy_cursor
            });
            if rollover {
                frame["rollover"] = json!(true);
            }
            emit(&frame);
        }
    }
    fn settle(&mut self, key: &str, ack: &Value) -> bool {
        let retry = ack["ok"] != true && ack["duplicate"] != true && ack["retryable"] == true;
        for p in &mut self.pending {
            if matches!(&p.outcome,UpdateOutcome::Awaiting(k) if k == key) {
                p.outcome = if retry {
                    UpdateOutcome::Retry
                } else {
                    UpdateOutcome::Done
                };
            }
        }
        self.save();
        // Drain later ACKs before re-polling from the first uncommitted update.
        // The Hub deduplicates any successful replies beyond that gap.
        if !self
            .pending
            .iter()
            .any(|p| matches!(p.outcome, UpdateOutcome::Awaiting(_)))
        {
            self.pending.clear();
        }
        !retry && ack["duplicate"] != true
    }
    fn updates(&mut self, updates: Value, rollover_probe: bool) {
        let Value::Array(updates) = updates else {
            return;
        };
        let observed = now_ms();
        let date_ms = |u: &Value| {
            u["message"]["date"]
                .as_u64()
                // A card's timestamp is only a lower bound on the callback time.
                .or_else(|| {
                    u["callback_query"]["message"]["date"]
                        .as_u64()
                        .filter(|n| *n > 0)
                })
                .map(|seconds| seconds.min(observed / 1000) * 1000)
        };
        let generation_start = if rollover_probe && self.cursor > 0 && self.pending.is_empty() {
            updates
                .iter()
                .filter(|u| u["update_id"].as_u64().is_some_and(|n| n < self.cursor))
                .filter_map(date_ms)
                .filter(|&date| date > self.last_update_ms)
                .min()
        } else {
            None
        };
        if let Some(start) = generation_start {
            // The old observation may predate unread high IDs. Persist the exclusive
            // boundary just before the first new second, including ties on replay.
            let old_cursor = self.cursor;
            self.legacy_cursor = Some(
                self.legacy_cursor
                    .map_or(old_cursor, |prev| prev.min(old_cursor)),
            );
            self.cutoff_ms = Some(start - 1);
            self.cursor = 0;
            self.reply_chats.clear();
            self.pair_chats.clear();
            self.approval_callbacks.clear();
            self.last_update_ms = updates.iter().filter_map(date_ms).max().unwrap_or_default();
            // Reset the Hub deduplication floor before any reply from this batch.
            self.save_with_rollover(true);
        }
        let mut legacy_cursor = self.legacy_cursor;
        for u in updates {
            // api_result validated, sorted and deduplicated the entire batch.
            let n = u["update_id"].as_u64().expect("validated update_id");
            if n < self.cursor {
                continue;
            }
            let date = date_ms(&u);
            if let Some(cutoff) = self.cutoff_ms {
                if date.is_some_and(|d| d <= cutoff) {
                    continue;
                }
                if legacy_cursor.is_some_and(|floor| n >= floor) {
                    // Even new undated callbacks at or above the old cursor are
                    // indistinguishable from stale ones until a dated update crosses it.
                    if date.is_none() {
                        continue;
                    }
                    legacy_cursor = None;
                }
            }
            let seen = if u.get("callback_query").is_some() {
                observed
            } else {
                date.unwrap_or(observed)
            };
            self.last_update_ms = self.last_update_ms.max(seen);
            let outcome = match self.update(&u, n) {
                Ok(Some(key)) => UpdateOutcome::Awaiting(key),
                Ok(None) => UpdateOutcome::Done,
                Err(e) => {
                    eprintln!("Telegram update {n}: {e}");
                    UpdateOutcome::Done
                }
            };
            self.pending.push_back(Pending {
                cursor: n + 1,
                outcome,
            });
        }
        self.save();
    }
    fn update(&mut self, u: &Value, n: u64) -> Result<Option<String>> {
        if let Some(query) = u.get("callback_query") {
            let Some(callback) =
                ApprovalCallback::parse(query).filter(|_| self.inbound_mode == "primary")
            else {
                return Ok(None);
            };
            let key = n.to_string();
            emit(&callback.decision(&key));
            self.approval_callbacks.insert(key.clone(), callback);
            return Ok(Some(key));
        }
        let m = &u["message"];
        let (Some(chat), Some(user)) = (m["chat"]["id"].as_i64(), m["from"]["id"].as_i64()) else {
            return Ok(None);
        };
        if m["chat"]["type"] != "private" || chat <= 0 || chat != user {
            return Ok(None);
        }
        let (chat, user) = (chat.to_string(), user.to_string());
        let text_field = str_at(m, "text");
        let mut words = text_field.unwrap_or_default().split_whitespace();
        let first = words.next().unwrap_or_default();
        let (command, suffix) = first
            .split_once('@')
            .map_or((first, None), |(command, suffix)| (command, Some(suffix)));
        let is_command_word = |word: &str| {
            !word.is_empty() && word.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        };
        if command != "/start"
            && command.strip_prefix('/').is_some_and(is_command_word)
            && suffix.is_none_or(is_command_word)
        {
            self.outbound.confirm(
                &self.config,
                chat,
                "I don’t recognize that command. Use /start to get started, or reply to a Cito notification.".into(),
            );
            return Ok(None);
        }
        if m.get("external_reply").is_some() {
            self.outbound.confirm(
                &self.config,
                chat,
                "That message is from another chat. Reply to a Cito notification in this chat."
                    .into(),
            );
            return Ok(None);
        }
        let thread = m
            .get("reply_to_message")
            .map(|reply| {
                reply["message_id"]
                    .as_u64()
                    .filter(|id| *id > 0)
                    .map(|id| id.to_string())
                    .ok_or("Invalid reply_to_message.message_id")
            })
            .transpose()?;
        if command == "/start" {
            if let Some(suffix) = suffix {
                let verified = bot_identity(&self.config).is_some_and(|bot| {
                    self.outbound.state.lock().is_ok_and(|state| {
                        state
                            .bot_username(&bot)
                            .is_some_and(|name| name.eq_ignore_ascii_case(suffix))
                    })
                });
                if !verified {
                    return Ok(None);
                }
            }
            let Some(code) = words.next() else {
                let key = n.to_string();
                self.reply_chats.insert(key.clone(), chat.clone());
                emit(
                    &json!({"op":"chat_started","update_id":key,"external_chat_id":chat,"external_user_id":user}),
                );
                return Ok(Some(key));
            };
            if !code.starts_with("cito-") || words.next().is_some() {
                return Ok(None);
            }
            if self.pair_chats.contains_key(code) {
                return Ok(None);
            }
            let key = format!("pair:{n}");
            self.pair_chats
                .insert(code.into(), (chat.clone(), key.clone()));
            let display_label = str_at(&m["from"], "username")
                .map(|s| format!("@{}", s.trim_start_matches('@')))
                .or_else(|| {
                    let first = str_at(&m["from"], "first_name")
                        .map(clean_inline)
                        .unwrap_or_default();
                    let last = str_at(&m["from"], "last_name")
                        .map(clean_inline)
                        .unwrap_or_default();
                    let full = format!("{first} {last}").trim().to_owned();
                    (!full.is_empty()).then_some(full)
                })
                .unwrap_or_else(|| format!("Chat {chat}"));
            emit(
                &json!({"op":"pair_redeem","code":code,"external_chat_id":chat,"external_user_id":user,"is_private_chat":true,"display_label":display_label,"user_config_patch":{"chatId":chat}}),
            );
            return Ok(Some(key));
        }
        if let Some(body) = text_field.or_else(|| str_at(m, "caption")) {
            let key = n.to_string();
            self.reply_chats.insert(key.clone(), chat.clone());
            emit(
                &json!({"op":"inbound_reply","update_id":key,"external_chat_id":chat,"external_user_id":user,"reply_to_external_msg_id":thread,"text":body}),
            );
            return Ok(Some(key));
        }
        if !m["contact"].is_null() || !m["location"].is_null() {
            self.outbound.confirm(
                &self.config,
                chat,
                "I can’t forward contacts or locations. Send a text reply instead.".into(),
            );
        } else if [
            "photo",
            "document",
            "voice",
            "audio",
            "video",
            "video_note",
            "sticker",
        ]
        .iter()
        .any(|key| !m[*key].is_null())
        {
            self.outbound.confirm(
                &self.config,
                chat,
                "Add a caption to your attachment or send a text reply.".into(),
            );
        }
        Ok(None)
    }
    fn request(&mut self, mut r: Value) -> bool {
        match str_at(&r, "op").unwrap_or("") {
            "shutdown" => return false,
            "configure" => {
                let old_identity = bot_identity(&self.config);
                let token_changed =
                    old_identity.is_some() && old_identity != bot_identity(&r["hub_config"]);
                self.config = r["hub_config"].clone();
                let old_mode = std::mem::replace(
                    &mut self.inbound_mode,
                    r["inbound_mode"].as_str().unwrap_or("primary").into(),
                );
                if token_changed {
                    self.cursor = 0;
                    self.last_update_ms = 0;
                    self.cutoff_ms = None;
                    self.legacy_cursor = None;
                } else if let Some(cursor) = id(&r["cursor"]).and_then(|s| s.parse().ok()) {
                    let update_ms = r["cursor_last_update_ms"].as_u64();
                    if cursor >= self.cursor
                        && update_ms.is_none_or(|seen| seen >= self.last_update_ms)
                    {
                        self.cursor = cursor;
                        self.last_update_ms = update_ms.unwrap_or(self.last_update_ms);
                        self.cutoff_ms = r["cursor_cutoff_ms"].as_u64();
                        self.legacy_cursor = r["cursor_legacy_cursor"].as_u64();
                    }
                }
                if token_changed || old_mode != self.inbound_mode {
                    self.pending.clear();
                    self.reply_chats.clear();
                    self.pair_chats.clear();
                    self.approval_callbacks.clear();
                }
            }
            "delivery_permit" => {
                if let Ok(mut state) = self.outbound.state.lock() {
                    if let Some((_, tx)) = state.permit.take_if(|(id, _)| r["delivery_id"] == *id) {
                        let _ = tx.send(r["allowed"] == true);
                    }
                }
            }
            "format_pair" if self.inbound_mode == "outbound_only" => emit(&json!({
                "op":"rpc_result","req_id":r["req_id"],"ok":false,
                "error":"Pair on the Primary Hub, or link or enter a destination here."
            })),
            "deliver_approval" => {
                r["inbound_mode"] = json!(self.inbound_mode);
                self.outbound.submit(&self.config, r);
            }
            "format_pair"
            | "test"
            | "deliver"
            | "on_acked"
            | "delivery_settled"
            | "on_approval_settled" => self.outbound.submit(&self.config, r),
            "approval_decision_ack" => {
                if let Some(key) = id(&r["update_id"]) {
                    if let Some(callback) = self.approval_callbacks.remove(&key) {
                        if self.settle(&key, &r)
                            && self
                                .outbound
                                .control
                                .try_send(OutboundRequest::ApprovalAck(
                                    self.config.clone(),
                                    callback,
                                    r,
                                ))
                                .is_err()
                        {
                            eprintln!("Telegram approval worker unavailable");
                        }
                    }
                }
            }
            "reply_ack" => {
                if let Some(key) = id(&r["update_id"]) {
                    if let Some(chat) = self.reply_chats.remove(&key) {
                        if self.settle(&key, &r) && r["ok"] != true {
                            let detail = str_at(&r, "error").map(|message| {
                                // The Hub's legacy ACK carries an optional CODE: prefix.
                                message
                                    .split_once(": ")
                                    .filter(|(code, _)| {
                                        !code.is_empty()
                                            && code.bytes().all(|b| {
                                                b.is_ascii_uppercase()
                                                    || b.is_ascii_digit()
                                                    || b == b'_'
                                            })
                                    })
                                    .map_or(message, |(_, detail)| detail)
                            });
                            let text = format!(
                                "I couldn’t send that reply.\n{}",
                                detail.unwrap_or("Try replying directly to a recent Cito notification in this chat.")
                            );
                            self.outbound.confirm(&self.config, chat, text);
                        }
                    }
                }
            }
            "pair_ack" => {
                if let Some(code) = str_at(&r, "code") {
                    if let Some((chat, key)) = self.pair_chats.remove(code) {
                        if self.settle(&key, &r) {
                            let text = if r["ok"] == true {
                                let owner = str_at(&r, "owner_user")
                                    .map(|u| u.trim_start_matches('@'))
                                    .filter(|u| !u.is_empty())
                                    .unwrap_or("user");
                                format!("Paired with Cito as @{owner}")
                            } else {
                                "Could not pair this account. Check the code or request a new one from the Primary Hub.".into()
                            };
                            self.outbound.confirm(&self.config, chat, text);
                        }
                    }
                }
            }
            _ => eprintln!("Unknown Telegram plugin operation"),
        };
        true
    }
}
fn permanent_poll_error(error: &ApiFailure) -> bool {
    matches!(error.status, Some(401 | 403))
}
#[derive(Default)]
struct PollBackoff {
    failures: u32,
}
impl PollBackoff {
    fn failed(&mut self, error: &ApiFailure, jitter_ms: u64) -> (bool, Duration) {
        self.failures = self.failures.saturating_add(1);
        let delay = 500u64.saturating_mul(1 << self.failures.saturating_sub(1).min(6));
        (
            self.failures >= 3,
            Duration::from_millis(delay + jitter_ms.min(499)).max(Duration::from_secs(
                error.retry_after.unwrap_or(0).min(u32::MAX.into()),
            )),
        )
    }
    fn succeeded(&mut self) {
        self.failures = 0;
    }
}

enum Event {
    FeedbackDone,
    Request(Value),
    Poll(u64, bool, std::result::Result<Value, ApiFailure>),
    ServiceLabel(Value, std::result::Result<String, ApiFailure>),
}
pub fn main() {
    let (tx, rx) = mpsc::channel::<Event>();
    stdin_events(tx.clone(), Event::Request);
    let mut runtime = Runtime::new(json!({}), tx.clone());
    let mut polling = false;
    let mut backoff = PollBackoff::default();
    let mut next_poll = std::time::Instant::now();
    let mut healthy_reported = false;
    let mut paused = false;
    let mut poll_generation = 0u64;
    let mut label_emitted = false;
    let mut label_pending = false;
    let mut next_label = None;
    loop {
        let can_poll = !polling && !paused && runtime.can_poll();
        let wake_at = can_poll
            .then_some(next_poll)
            .into_iter()
            .chain(next_label.filter(|_| !label_pending))
            .min();
        let event = if let Some(wake_at) = wake_at {
            match rx.recv_timeout(wake_at.saturating_duration_since(Instant::now())) {
                Ok(event) => Some(event),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(_) => return,
            }
        } else {
            match rx.recv() {
                Ok(event) => Some(event),
                Err(_) => return,
            }
        };
        match event {
            Some(Event::FeedbackDone) => runtime.outbound.feedback_pending -= 1,
            Some(Event::Request(req)) => {
                if req["retryable"] == true
                    && matches!(
                        str_at(&req, "op"),
                        Some("reply_ack" | "pair_ack" | "approval_decision_ack")
                    )
                {
                    next_poll = Instant::now() + Duration::from_secs(1);
                }
                let configured = req["op"] == "configure";
                let config_changed = configured && req["hub_config"] != runtime.config;
                let mode_changed = configured
                    && req["inbound_mode"].as_str().unwrap_or("primary") != runtime.inbound_mode;
                if !runtime.request(req) {
                    return;
                }
                if config_changed || mode_changed || (configured && paused) {
                    poll_generation = poll_generation.wrapping_add(1);
                    healthy_reported = false;
                    paused = false;
                    backoff.succeeded();
                    next_poll = std::time::Instant::now();
                }
                if config_changed {
                    label_emitted = false;
                }
                if configured {
                    next_label = (str_at(&runtime.config, "botToken").is_some()
                        && (!label_emitted || runtime.inbound_mode == "outbound_only"))
                        .then(Instant::now);
                }
            }
            Some(Event::ServiceLabel(config, label)) => {
                label_pending = false;
                if config == runtime.config {
                    match label {
                        Ok(username) => {
                            let label = format!("@{username}");
                            let switched = bot_identity(&config).is_some_and(|bot| {
                                runtime.outbound.state.lock().is_ok_and(|mut state| {
                                    state.set_bot_username(bot, username.clone())
                                })
                            });
                            let mut health = json!({"op":"health","service_label":label,"bot_username":username});
                            if switched {
                                health["delivery_unverified"] = json!(true);
                            }
                            // Credential lookup cannot prove that inbound polling is healthy.
                            if runtime.inbound_mode == "outbound_only" {
                                backoff.succeeded();
                                health["error"] = Value::Null;
                            }
                            emit(&health);
                            label_emitted = true;
                            next_label = None;
                        }
                        Err(error) if runtime.inbound_mode == "outbound_only" => {
                            let (_, delay) = backoff.failed(&error, now_ms() % 500);
                            next_label =
                                (!permanent_poll_error(&error)).then(|| Instant::now() + delay);
                            emit(
                                &json!({"op":"health","error":"Could not verify the bot. Check the Bot Token and connection, then try Send Test."}),
                            );
                        }
                        Err(_) => {}
                    }
                }
            }
            Some(Event::Poll(generation, rollover_probe, result)) => {
                polling = false;
                if generation == poll_generation && runtime.inbound_mode != "outbound_only" {
                    match result {
                        Ok(updates) => {
                            backoff.succeeded();
                            if !healthy_reported {
                                emit(&json!({"op":"health","error":null}));
                                healthy_reported = true;
                            }
                            runtime.updates(updates, rollover_probe);
                        }
                        Err(e) => {
                            eprintln!("Telegram polling: {e}");
                            let conflict = e.status == Some(409);
                            let guidance = if conflict {
                                "Inbound polling conflict: this bot is active on another Hub or webhook. Alerts still work. Use Alerts Only on this Hub or configure a dedicated bot."
                            } else if e.status == Some(401) {
                                "Check or replace the Bot Token in Human Channels Settings."
                            } else {
                                "Check the network, Bot Token, and bot permissions."
                            };
                            let (report, delay) = backoff.failed(&e, now_ms() % 500);
                            paused = permanent_poll_error(&e);
                            if paused || report || conflict {
                                healthy_reported = false;
                                emit(
                                    &json!({"op":"health","error":format!("Cannot receive replies or pair accounts: {e}. {guidance}")}),
                                );
                            }
                            next_poll = std::time::Instant::now() + delay;
                        }
                    }
                }
            }
            None => {}
        }
        // Single-flight identity lookup; configure frames remain responsive even
        // when the network stalls or credentials change during a lookup.
        if !label_pending && next_label.is_some_and(|at| Instant::now() >= at) {
            next_label = None;
            label_pending = true;
            let config = runtime.config.clone();
            let tx = tx.clone();
            if let Err(error) = std::thread::Builder::new().spawn(move || {
                let label = api_with_timeout(&config, "getMe", json!({}), Duration::from_secs(8))
                    .and_then(|me| {
                        bot_username(&me, &config)
                            .ok_or_else(|| "Bot username is unavailable".into())
                    });
                let _ = tx.send(Event::ServiceLabel(config, label));
            }) {
                eprintln!("Cannot start Telegram identity lookup: {error}");
                return;
            }
        }
        if !polling && !paused && runtime.can_poll() && std::time::Instant::now() >= next_poll {
            polling = true;
            let generation = poll_generation;
            let config = runtime.config.clone();
            let rollover_probe = runtime.rollover_probe(now_ms());
            let mut params = json!({"timeout":25,"limit":POLL_LIMIT,"allowed_updates":["message","callback_query"]});
            if !rollover_probe {
                params["offset"] = json!(runtime.cursor);
            }
            let tx = tx.clone();
            if let Err(error) = std::thread::Builder::new().spawn(move || {
                let r = api(&config, "getUpdates", params);
                let _ = tx.send(Event::Poll(generation, rollover_probe, r));
            }) {
                eprintln!("Cannot start Telegram polling: {error}");
                return;
            }
            next_poll = std::time::Instant::now() + Duration::from_millis(100);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans(text: &str, entities: &[MessageEntity]) -> Vec<(&'static str, String)> {
        let units: Vec<_> = text.encode_utf16().collect();
        for (i, e) in entities.iter().enumerate() {
            assert!(e.length > 0);
            for prior in &entities[..i] {
                assert!((prior.offset, Reverse(prior.length)) <= (e.offset, Reverse(e.length)));
                assert_ne!(
                    (prior.kind.name(), prior.offset, prior.length),
                    (e.kind.name(), e.offset, e.length)
                );
                if prior.kind.exclusive() || e.kind.exclusive() {
                    assert!(prior.end() <= e.offset, "{prior:?} overlaps {e:?}");
                }
            }
        }
        entities
            .iter()
            .map(|e| {
                (
                    e.kind.name(),
                    String::from_utf16(&units[e.offset..e.end()]).unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn expired_claim_precedes_table_rendering_and_reference_links_have_a_budget() {
        let body = format!(
            "| a | b |\n|---|---|\n|{}|b|\n{}",
            "x".repeat(65536),
            "|c|d|\n".repeat(150)
        );
        assert!(render_bounded("sender", &body).is_none());
        let mut req = mock_delivery(&body);
        req["claim_until_ms"] = json!(0);
        assert_eq!(
            delivery(&json!({}), &req, None)["error"],
            "Delivery reservation expired before send"
        );
        let body = format!(
            "{}\n\n[x]: https://example.com/{}",
            "[text][x] ".repeat(128),
            "a".repeat(3000)
        );
        let (text, entities) = render_message("sender", &body);
        assert_eq!(text.matches("text").count(), 128);
        assert!(entities.len() > 1 && entities.len() < 100);
        assert_eq!(
            resolve("localhost:443", Duration::ZERO).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
    }

    #[test]
    fn renders_commonmark_with_utf16_offsets_and_bounded_links() {
        let (text, entities) = render_message("Cito · ℋ𝒮", concat!(
            "## Head\n\n", "ℋ😀 **bold** *élan* ~~old~~ snake_case_ident\n\n",
            "[web](https://example.com) [mail](mailto:alice@example.com) [tg](tg://resolve?domain=alice) ",
            "[relative](/docs) [bad](https://) [denied](ftp://example.com) [](http://example.com)",
        ));
        assert_eq!(text, "Cito · ℋ𝒮\n\nHead\n\nℋ😀 bold élan old snake_case_ident\n\nweb mail tg relative bad denied ");
        let expected = [
            ("bold", "Cito · ℋ𝒮"),
            ("bold", "Head"),
            ("bold", "bold"),
            ("italic", "élan"),
            ("strikethrough", "old"),
            ("text_link", "web"),
            ("text_link", "mail"),
            ("text_link", "tg"),
        ];
        assert_eq!(
            spans(&text, &entities),
            expected.map(|(kind, text)| (kind, text.to_owned()))
        );
        assert_eq!(
            entities[0].wire(),
            json!({"type":"bold","offset":0,"length":10})
        );
        assert_eq!(
            entities[2].wire(),
            json!({"type":"bold","offset":22,"length":4})
        );
        assert_eq!(entities[5].wire()["url"], "https://example.com");
    }

    #[test]
    fn renders_lists_flat_quotes_tables_and_fences() {
        let (text, entities) = render_message(
            "Cito · sender",
            concat!(
                "- parent\n  - child\n  - sibling\n- last\n\n",
                "7. seventh\n   1. inner\n   2. next\n8. eighth\n\n",
                "> outer\n> > inner\n> > deep\n\n",
                "| 名 | Num |\n| :-- | --: |\n| ℋ𝒮 | `1` |\n| **a** | 1234 |\n\n",
                "```r!uét_s+#.-abcdefghijklmnopqrstuvwxyz987654321 extra\nlet x = 0;\n```\n\n",
                "```!?\nno language\n```\n\n",
                "```\nplain\n```\n\n",
                "    indented\n",
            ),
        );
        assert_eq!(
            text,
            concat!(
                "Cito · sender\n\n• parent\n  • child\n  • sibling\n• last\n\n",
                "7. seventh\n  1. inner\n  2. next\n8. eighth\n\n",
                "outer\n\ninner\ndeep\n\n",
                "名 |  Num\nℋ𝒮 |    1\na  | 1234\n\n",
                "let x = 0;\n\nno language\n\nplain\n\nindented\n",
            )
        );
        let expected = [
            ("bold", "Cito · sender"),
            ("blockquote", "outer\n\ninner\ndeep"),
            ("pre", "名 |  Num\nℋ𝒮 |    1\na  | 1234"),
            ("pre", "let x = 0;\n"),
            ("pre", "no language\n"),
            ("pre", "plain\n"),
            ("pre", "indented\n"),
        ];
        assert_eq!(
            spans(&text, &entities),
            expected.map(|(kind, text)| (kind, text.to_owned()))
        );
        assert_eq!(
            entities[3].wire()["language"],
            "rut_s+#.-abcdefghijklmnopqrstuvw"
        );
        for i in [2, 4, 5, 6] {
            assert!(entities[i].wire().get("language").is_none());
        }
    }

    #[test]
    fn aligns_table_dividers_in_display_columns() {
        // Only the fixed fixture alphabet is admitted by this column oracle.
        fn cell_columns(c: char) -> usize {
            match c {
                '名' | 'が' | 'か' | 'ぱ' | 'は' | '한' | '\u{1112}' => 2,
                '\u{3099}' | '\u{309A}' | '\u{0301}' | '\u{1161}' | '\u{11AB}' => 0,
                'é' | 'ℋ' | '𝒮' => 1,
                c if c.is_ascii_graphic() || c == ' ' => 1,
                _ => panic!("Unexpected table fixture character {c:?}"),
            }
        }
        let body = concat!(
            "| Left | Mid! | Rght | End |\n| :--- | :--: | ---: | --- |\n",
            "| 名 | e\u{0301} | ℋ𝒮 | x |\n| a | 名 | a | x |\n",
            "| が | ぱ | é | x |\n| か\u{3099} | は\u{309A} | e\u{0301} | x |\n",
            "| 한 | ABC | ABC | x |\n| \u{1112}\u{1161}\u{11AB} | ABC | ABC | x |\n",
            "| 👩‍💻 | ABC | ABC | x |"
        );
        let (text, entities) = render_message("sender", body);
        let (kind, table) = &spans(&text, &entities)[1];
        assert_eq!(*kind, "pre");
        assert_eq!(table.lines().count(), 8);
        for line in table.lines() {
            // The joined emoji occupies the same two columns as the ideograph.
            let line = line.replace("👩‍💻", "名");
            let dividers: Vec<_> = line
                .match_indices('|')
                .map(|(i, _)| line[..i].chars().map(cell_columns).sum::<usize>())
                .collect();
            assert_eq!(dividers, [5, 12, 19], "{line:?}");
        }
    }

    #[test]
    fn splits_all_enclosing_entity_kinds_around_code_and_pre() {
        let (text, entities) = render_message("sender", "**one `ℋ😀` two**");
        assert_eq!(
            &spans(&text, &entities)[1..],
            [
                ("bold", "one ".into()),
                ("code", "ℋ😀".into()),
                ("bold", " two".into()),
            ]
        );
        assert_eq!(entities[2].length, 3);

        let (text, entities) = render_message(
            "sender",
            concat!(
                "# **same**\n\n",
                "> ~~*[before `x` after](https://example.com)*~~\n>\n",
                "> ```\n> block\n> ```\n>\n> end",
            ),
        );
        let highlighted = spans(&text, &entities);
        assert_eq!(
            highlighted
                .iter()
                .filter(|(k, s)| *k == "bold" && s == "same")
                .count(),
            1
        );
        for kind in ["italic", "strikethrough", "text_link"] {
            assert!(highlighted.contains(&(kind, "before ".into())));
            assert!(highlighted.contains(&(kind, " after".into())));
        }
        for (kind, snippet) in [
            ("blockquote", "before "),
            ("blockquote", " after\n\n"),
            ("blockquote", "\nend"),
            ("code", "x"),
            ("pre", "block\n"),
        ] {
            assert!(
                highlighted.contains(&(kind, snippet.into())),
                "missing {kind} {snippet:?}: {highlighted:?}"
            );
        }
    }

    #[test]
    fn transpiles_tex_symbols_alphabets_and_all_or_nothing_scripts() {
        let (text, entities) = render_message(
            "Cito · sender",
            r"$\Delta \mathcal{H}_{\text{surface}} \le 0$; $\mathcal{U} \times \{D, S, E\}$; $x_{t+1}^2$; $\Pi_{\downarrow}$",
        );
        assert_eq!(
            text,
            "Cito · sender\n\nΔ ℋ_surface ≤ 0; 𝒰 × {D, S, E}; xₜ₊₁²; Π_↓"
        );
        assert_eq!(entities.len(), 1);
        for (tex, expected) in [
            (
                r"\alpha \Omega \varepsilon \varphi \vartheta \varrho",
                "α Ω ε φ ϑ ϱ",
            ),
            (
                r"\forall x \in \mathbb{R} \implies \langle x\rangle \neq \emptyset",
                "∀ x ∈ ℝ ⇒ ⟨ x⟩ ≠ ∅",
            ),
            (
                r"\mathcal{ABCDEFGHIJKLMNOPQRSTUVWXYZ}",
                "𝒜ℬ𝒞𝒟ℰℱ𝒢ℋℐ𝒥𝒦ℒℳ𝒩𝒪𝒫𝒬ℛ𝒮𝒯𝒰𝒱𝒲𝒳𝒴𝒵",
            ),
            (
                r"\mathbb{ABCDEFGHIJKLMNOPQRSTUVWXYZ}",
                "𝔸𝔹ℂ𝔻𝔼𝔽𝔾ℍ𝕀𝕁𝕂𝕃𝕄ℕ𝕆ℙℚℝ𝕊𝕋𝕌𝕍𝕎𝕏𝕐ℤ",
            ),
            (
                r"\text{snake_case}\quad\mathrm{d}x\,\operatorname{grad}",
                "snake_case dx grad",
            ),
            (
                r"\sqrt{x} + \sqrt{a+b} + \frac{a}{b} + \frac{a+b}{c-d}",
                "√x + √(a+b) + a/b + (a+b)/(c-d)",
            ),
            (r"x^{2↓} x_{iQ} x^{n+1} x_0 x^2", "x^(2↓) x_iQ xⁿ⁺¹ x₀ x²"),
        ] {
            assert_eq!(unicode_math(tex).as_deref(), Some(expected), "{tex}");
        }
    }

    #[test]
    fn renders_display_math_separately_and_preserves_complex_tex() {
        let matrix = r"\begin{bmatrix}1 & 2 \\ 3 & 4\end{bmatrix}";
        let nested = r"\frac{\frac{1}{2}}{3}";
        let (text, entities) = render_message(
            "Cito · sender",
            &format!("Before $$ {matrix} $$ after ${nested}$\n\n$$\\sqrt{{x}}$$\n\nDone"),
        );
        assert_eq!(
            text,
            format!("Cito · sender\n\nBefore \n\n{matrix}\n\n after {nested}\n\n√x\n\nDone")
        );
        assert_eq!(
            &spans(&text, &entities)[1..],
            [("pre", matrix.into()), ("code", nested.into())]
        );
        assert_eq!(entities[1].wire()["language"], "latex");
        for command in [
            r"\begin{align}",
            r"\end{align}",
            r"\matrix",
            r"\pmatrix",
            r"\bmatrix",
            r"\vmatrix",
            r"\cases",
            r"\align",
            r"a \\ b",
            r"\frac{1}{2+\sqrt{\frac12}}",
        ] {
            assert_eq!(unicode_math(command), None, "{command}");
        }
        assert_eq!(
            unicode_math(r"\frac12 + \frac34").as_deref(),
            Some("1/2 + 3/4")
        );
    }

    #[test]
    fn chunks_pre_and_bold_at_the_last_eligible_line_break() {
        for body in [
            format!(
                "```rust\n{}\n{}\n{}\n```",
                "a".repeat(2100),
                "ℋ".repeat(500),
                "𝒮".repeat(2100)
            ),
            format!(
                "**{}\n{}\n{}**",
                "a".repeat(2100),
                "ℋ".repeat(500),
                "𝒮".repeat(2100)
            ),
        ] {
            let (text, entities) = render_message("Cito · sender", &body);
            let parts: Vec<_> = message_chunks(&text, &entities).collect();
            assert_eq!(parts.len(), 3);
            assert_eq!(parts.iter().map(|p| p.0).collect::<String>(), text);
            assert!(parts[0].0.ends_with(&format!("{}\n", "ℋ".repeat(500))));
            assert_eq!(parts[0].0.encode_utf16().count(), 2617);
            assert_eq!(parts[1].0.encode_utf16().count(), 4096);
            assert_eq!(parts[0].1[1].offset, 15);
            assert_eq!(parts[0].1[1].length, 2602);
            for (part, projected, _) in &parts[1..] {
                assert_eq!(projected.len(), 1);
                assert_eq!(projected[0].kind, parts[0].1[1].kind);
                assert_eq!(projected[0].offset, 0);
                assert_eq!(projected[0].length, part.encode_utf16().count());
            }
            for (part, projected, _) in parts {
                spans(part, &projected);
            }
        }
    }

    #[test]
    fn chunk_boundaries_handle_scalar_and_line_edge_cases() {
        for (text, expected) in [
            (
                format!("{}\n{}", "a".repeat(2046), "b".repeat(2050)),
                vec![4096, 1],
            ),
            (
                format!("{}\n{}", "a".repeat(2047), "b".repeat(2049)),
                vec![2048, 2049],
            ),
            (format!("{}\nb", "a".repeat(4095)), vec![4096, 1]),
            (format!("{}😀", "a".repeat(4095)), vec![4095, 2]),
            (format!("{}😀", "a".repeat(4094)), vec![4096]),
            (
                format!("{}\n{}", "a".repeat(2047), "b".repeat(2048)),
                vec![4096],
            ),
            (String::new(), vec![]),
        ] {
            let parts: Vec<_> = text_chunks(&text, true).collect();
            assert_eq!(
                parts.iter().map(|(_, units)| *units).collect::<Vec<_>>(),
                expected
            );
            assert_eq!(
                parts.iter().map(|(part, _)| *part).collect::<String>(),
                text
            );
        }
    }

    #[test]
    fn chunk_projection_deduplicates_styles_that_clip_to_the_same_span() {
        let body = format!("# prefix **{}**", "a".repeat(4100));
        let (text, entities) = render_message("sender", &body);
        assert_eq!(entities.len(), 3);
        let parts: Vec<_> = message_chunks(&text, &entities).collect();
        assert_eq!(parts[1].1.len(), 1);
        assert_eq!(
            spans(parts[1].0, &parts[1].1),
            [("bold", parts[1].0.to_owned())]
        );
    }

    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::os::fd::AsRawFd;

    fn mock_request(listener: &TcpListener) -> (TcpStream, Value) {
        mock_method(listener, "sendMessage")
    }

    pub(super) fn mock_method(listener: &TcpListener, method: &str) -> (TcpStream, Value) {
        assert!(crate::support::poll_until(
            &mut [libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0
            }],
            Some(Instant::now() + Duration::from_secs(10)),
        )
        .unwrap());
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(
            line.starts_with(&format!("POST /bottesting/{method} ")),
            "{line}"
        );
        let mut length = None;
        loop {
            line.clear();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            if let Some((key, value)) = line.split_once(':') {
                if key.eq_ignore_ascii_case("content-length") {
                    length = Some(value.trim().parse::<usize>().unwrap());
                }
            }
        }
        let mut body = vec![0; length.unwrap()];
        reader.read_exact(&mut body).unwrap();
        (reader.into_inner(), serde_json::from_slice(&body).unwrap())
    }

    pub(super) fn mock_reply(mut stream: TcpStream, status: &str, body: Value) {
        let body = body.to_string();
        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    }

    pub(super) fn mock_config(listener: &TcpListener) -> Value {
        json!({"botToken":"testing","apiBaseUrl":format!("http://{}",listener.local_addr().unwrap())})
    }

    fn mock_delivery(message: &str) -> Value {
        json!({"delivery_id":"test","principal_id":"alice","claim_until_ms":now_ms()+5_000,"config":{"chatId":"123"},"signal":{"signal_id":"signal","message":message}})
    }

    pub(super) fn assert_no_sends(listener: &TcpListener) {
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn chunk_zero_rejection_and_transport_drop_have_distinct_outcomes() {
        for (status, body, unknown, retry_after) in [
            (
                "429 Too Many Requests",
                Some(json!({"ok":false,"error_code":429,"parameters":{"retry_after":30}})),
                false,
                json!(30),
            ),
            (
                "503 Service Unavailable",
                Some(json!({"ok":false,"error_code":503})),
                false,
                Value::Null,
            ),
            (
                "502 Bad Gateway",
                Some(json!("gateway response")),
                true,
                Value::Null,
            ),
            (
                "400 Bad Request",
                Some(json!("proxy response")),
                true,
                Value::Null,
            ),
            (
                "400 Bad Request",
                Some(json!({"ok":false,"error_code":408})),
                true,
                Value::Null,
            ),
            (
                "408 Request Timeout",
                Some(json!({"ok":false})),
                true,
                Value::Null,
            ),
            ("408 Request Timeout", Some(Value::Null), true, Value::Null),
            ("200 OK", None, true, Value::Null),
            ("429 Too Many Requests", None, true, Value::Null),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let config = mock_config(&listener);
            let state = Arc::new(Mutex::new(OutboundState::default()));
            let request = mock_delivery(&"😀".repeat(2100));
            std::thread::scope(|scope| {
                let client = scope.spawn(|| delivery(&config, &request, Some(&state)));
                let (mut stream, sent) = mock_request(&listener);
                assert_eq!(sent["text"], format!("Sender\n\n{}", "😀".repeat(2040)));
                if let Some(body) = body {
                    mock_reply(stream, status, body);
                } else {
                    write!(stream, "HTTP/1.1 {status}\r\nContent-Length: 500\r\nConnection: close\r\n\r\n{{\"ok\":").unwrap();
                    drop(stream);
                }
                let terminal = client.join().unwrap();
                assert_eq!(terminal["ok"], false, "{terminal}");
                assert_eq!(terminal["effect_unknown"], unknown, "{terminal}");
                assert_eq!(terminal["retryable"], !unknown, "{terminal}");
                assert_eq!(terminal["retry_after"], retry_after);
                assert_eq!(terminal["external_msg_ids"], json!([]));
                assert_eq!(state.lock().unwrap().unsettled.is_some(), unknown);
                if unknown {
                    assert_eq!(
                        delivery(&config, &request, Some(&state))["effect_unknown"],
                        true
                    );
                    assert!(state.lock().unwrap().unsettled.is_some());
                }
            });
            assert_no_sends(&listener);
        }
    }

    #[test]
    fn every_part_and_entity_fallback_requires_a_fresh_delivery_permit() {
        for fallback in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let config = mock_config(&listener);
            let mut runtime = Runtime::new(config.clone(), mpsc::channel().0);
            let state = runtime.outbound.state.clone();
            let mut request = mock_delivery(&"a".repeat(5000));
            request["binding_generation"] = json!(7);
            let mut checks = 0;
            std::thread::scope(|scope| {
                let server = scope.spawn(|| {
                    let (stream, _) = mock_request(&listener);
                    if fallback {
                        mock_reply(stream,"400 Bad Request",json!({"ok":false,"error_code":400,"description":"Bad Request: can't parse entities"}));
                    } else {
                        mock_reply(stream,"200 OK",json!({"ok":true,"result":{"message_id":51}}));
                    }
                });
                let terminal = delivery_with_emit(&config, &request, Some(&state), |frame| {
                    if frame["op"] == "delivery_check" {
                        assert_eq!(frame["binding_generation"], 7);
                        checks += 1;
                        runtime.request(
                            json!({"op":"delivery_permit","delivery_id":"stale","allowed":true}),
                        );
                        runtime.request(json!({"op":"delivery_permit","delivery_id":frame["delivery_id"],"allowed":checks==1}));
                    }
                    Ok(())
                });
                server.join().unwrap();
                assert_eq!(checks, 2);
                assert_eq!(terminal["ok"], false);
                assert_eq!(terminal["deferred"], true);
                assert_eq!(
                    terminal["external_msg_ids"],
                    if fallback { json!([]) } else { json!(["51"]) }
                );
            });
            assert_no_sends(&listener);
        }
    }

    #[test]
    fn hub_prefix_resumes_formatted_chunks_and_settles_the_snapshot() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let state = Arc::new(Mutex::new(OutboundState::default()));
        let mut request =
            mock_delivery(&format!("**{}**\n{}", "a".repeat(2999), "😀".repeat(1800)));
        let first = std::thread::scope(|scope| {
            let client = scope.spawn(|| {
                delivery_with_emit(&config, &request, Some(&state), |frame| {
                    if frame["progress"] == true {
                        Ok(())
                    } else {
                        Err(io::ErrorKind::BrokenPipe.into())
                    }
                })
            });
            let (stream, sent) = mock_request(&listener);
            assert!(sent["text"].as_str().unwrap().ends_with('\n'));
            assert!(sent["entities"].is_array());
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"message_id":71}}),
            );
            let (stream, sent) = mock_request(&listener);
            assert_eq!(sent, json!({"chat_id":"123","text":"😀".repeat(1800)}));
            mock_reply(
                stream,
                "408 Request Timeout",
                json!({"ok":false,"error_code":408}),
            );
            client.join().unwrap()
        });
        assert_eq!(first["retryable"], true);
        assert_eq!(first["external_msg_ids"], json!(["71"]));
        assert_eq!(
            state
                .lock()
                .unwrap()
                .unsettled
                .as_ref()
                .unwrap()
                .sent_msg_ids,
            ["71"]
        );

        request["delivery_id"] = json!("retry");
        request["claim_until_ms"] = json!(now_ms() + 5_000);
        let fenced = delivery_with_emit(&config, &request, Some(&state), |_| {
            Err(io::ErrorKind::BrokenPipe.into())
        });
        assert_eq!(fenced["effect_unknown"], true);
        assert_eq!(fenced["external_msg_ids"], json!([]));

        request["already_sent_ids"] = first["external_msg_ids"].clone();
        assert_eq!(
            delivery(&config, &request, Some(&state))["effect_unknown"],
            true
        );
        request["retry_safe"] = json!(true);
        std::thread::scope(|scope| {
            let client = scope.spawn(|| delivery(&config, &request, Some(&state)));
            let (stream, sent) = mock_request(&listener);
            assert_eq!(sent, json!({"chat_id":"123","text":"😀".repeat(1800)}));
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"message_id":72}}),
            );
            let terminal = client.join().unwrap();
            assert_eq!(terminal["ok"], true);
            assert_eq!(terminal["external_msg_ids"], json!(["71", "72"]));
        });
        let mut state = state.lock().unwrap();
        assert!(state.unsettled.as_ref().unwrap().pipe_reported);
        state.on_delivery_settled(&config, &json!({"principal_id":"bob","signal_id":"signal"}));
        assert!(state.unsettled.is_some());
        state.on_delivery_settled(
            &config,
            &json!({"principal_id":"alice","signal_id":"signal"}),
        );
        assert!(state.unsettled.is_none());
        assert_no_sends(&listener);
    }

    #[test]
    fn replay_reports_confirmed_chunks_missing_from_the_hub_prefix() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let state = Arc::new(Mutex::new(OutboundState::default()));
        let mut request = mock_delivery(&"a".repeat(5000));
        let progress = std::thread::scope(|scope| {
            let client = scope.spawn(|| {
                let mut frames = Vec::new();
                delivery_with_emit(&config, &request, Some(&state), |frame| {
                    frames.push(frame.clone());
                    Ok(())
                });
                frames
            });
            for message_id in [1, 2] {
                let (stream, _) = mock_request(&listener);
                mock_reply(
                    stream,
                    "200 OK",
                    json!({"ok":true,"result":{"message_id":message_id}}),
                );
            }
            let frames = client.join().unwrap();
            assert_eq!(frames.len(), 2);
            assert_eq!(frames[0]["progress"], true);
            assert_eq!(frames[0]["external_msg_ids"], json!(["1"]));
            assert_eq!(frames[1]["ok"], true);
            assert_eq!(frames[1]["external_msg_ids"], json!(["1", "2"]));
            frames[0]["external_msg_ids"].clone()
        });
        request["delivery_id"] = json!("replay");
        request["unsettled_retry"] = json!(true);
        request["already_sent_ids"] = progress;
        let replay = delivery(&config, &request, Some(&state));
        assert_eq!(replay["ok"], true);
        assert_eq!(replay["external_msg_ids"], json!(["1", "2"]));
        let mut sibling = request.clone();
        sibling["signal"]["signal_id"] = json!("evicted-sibling");
        sibling["delivery_id"] = json!("sibling-replay");
        let lost = delivery(&config, &sibling, Some(&state));
        assert_eq!(lost["effect_unknown"], true);
        assert_eq!(lost["external_msg_ids"], sibling["already_sent_ids"]);
        let mut state = state.lock().unwrap();
        assert!(state.unsettled.as_ref().unwrap().pipe_reported);
        for stale_id in [json!("test"), json!(""), Value::Null] {
            state.on_delivery_settled(
                &config,
                &json!({"op":"delivery_settled","delivery_id":stale_id,"principal_id":"alice","signal_id":"signal"}),
            );
            assert_eq!(state.unsettled.as_ref().unwrap().delivery_id, "replay");
        }
        state.on_delivery_settled(
            &config,
            &json!({"op":"delivery_settled","delivery_id":replay["delivery_id"]}),
        );
        assert!(state.unsettled.is_none());
        assert_no_sends(&listener);
    }

    #[test]
    fn only_matching_ack_clears_an_unreported_unknown_chunk() {
        for seq in [None, Some(2)] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let config = mock_config(&listener);
            let state = Arc::new(Mutex::new(OutboundState::default()));
            let mut request = mock_delivery("first");
            if let Some(seq) = seq {
                request["seq"] = json!(seq);
            }
            std::thread::scope(|scope| {
                let client = scope.spawn(|| {
                    delivery_with_emit(&config, &request, Some(&state), |_| {
                        Err(io::ErrorKind::BrokenPipe.into())
                    })
                });
                drop(mock_request(&listener));
                assert_eq!(client.join().unwrap()["effect_unknown"], true);
            });
            let mut other = mock_delivery("second");
            other["signal"]["signal_id"] = json!("other");
            let blocked = delivery(&config, &other, Some(&state));
            assert_eq!(blocked["retryable"], true);
            assert_eq!(blocked["effect_unknown"], false);

            let mut ack = json!({"op":"on_acked","principal_id":"bob","user_config":{"chatId":"123"},"signal_ids":["signal"]});
            let mut state = state.lock().unwrap();
            state.on_acked(&config, &ack);
            let snapshot = state.unsettled.as_ref().unwrap();
            assert!(snapshot.sent_msg_ids.is_empty());
            assert_eq!(
                snapshot.outcome.as_ref().unwrap_err().kind,
                FailureKind::Unknown
            );
            ack["principal_id"] = json!("alice");
            if let Some(seq) = seq {
                ack["seqs"] = json!([seq - 1]);
                state.on_acked(&config, &ack);
                assert!(
                    state.unsettled.is_some(),
                    "an older signal with the same ID is unrelated"
                );
                ack["seqs"] = json!([seq]);
            }
            state.on_acked(&config, &ack);
            assert!(state.unsettled.is_none());
            assert_no_sends(&listener);
        }
    }

    #[test]
    fn retries_rejected_entities_once_and_keeps_chat_reserved() {
        for (first, plain_reply, unverified) in [
            (
                "Bad Request: can't parse entities",
                Some(("200 OK", json!({"ok":true,"result":{"message_id":42}}))),
                false,
            ),
            (
                "Bad Request: can't parse entities",
                Some((
                    "400 Bad Request",
                    json!({"ok":false,"description":"Invalid request to /bottesting:secret/sendMessage after fallback"}),
                )),
                false,
            ),
            ("Bad Request: chat not found", None, true),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let config = mock_config(&listener);
            let state = Arc::new(Mutex::new(OutboundState::default()));
            std::thread::scope(|scope| {
                let client =
                    scope.spawn(|| delivery(&config, &mock_delivery("**hello**"), Some(&state)));
                let (stream, formatted) = mock_request(&listener);
                assert_eq!(
                    formatted,
                    json!({"chat_id":"123","text":"Sender\n\nhello","entities":[
                        {"type":"bold","offset":0,"length":6},{"type":"bold","offset":8,"length":5}
                    ]})
                );
                mock_reply(
                    stream,
                    "400 Bad Request",
                    json!({"ok":false,"error_code":400,"description":first}),
                );
                let mut success = false;
                if let Some((status, response)) = plain_reply {
                    let (stream, plain) = mock_request(&listener);
                    assert_eq!(plain, json!({"chat_id":"123","text":formatted["text"]}));
                    let sibling = send_message(
                        &config,
                        "123",
                        "sibling",
                        &[],
                        Duration::from_millis(500),
                        Some(&state),
                        |_| Ok(()),
                    )
                    .unwrap_err();
                    assert!(sibling.retryable() && sibling.message.contains("active send"));
                    success = status == "200 OK";
                    mock_reply(stream, status, response);
                }
                let result = client.join().unwrap();
                assert_eq!(result["ok"], success);
                assert!(result.get("delivery_unverified").is_none());
                if success {
                    assert_eq!(result["external_msg_ids"], json!(["42"]));
                } else if unverified {
                    assert_eq!(
                        result["error"],
                        "Telegram sendMessage HTTP 400: Bad Request: chat not found Delivery unverified: send /start to the bot or click Send Test to verify delivery."
                    );
                } else {
                    assert_eq!(
                        result["error"],
                        "Telegram sendMessage HTTP 400: Telegram rejected the request"
                    );
                }
                let mut settled = state.lock().unwrap();
                assert!(settled.in_flight.is_empty());
                assert_eq!(settled.remaining_cooldown("testing", "123"), None);
                listener.set_nonblocking(true).unwrap();
                assert_eq!(
                    listener.accept().unwrap_err().kind(),
                    std::io::ErrorKind::WouldBlock
                );
            });
        }
    }

    #[test]
    fn entity_fallback_does_not_reset_the_send_deadline() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let (text, entities) = render_message("sender", "hello");
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                tx.send(send_message(
                    &config,
                    "123",
                    &text,
                    &entities,
                    Duration::from_millis(800),
                    None,
                    |_| Ok(()),
                ))
                .unwrap();
            });
            let (stream, _) = mock_request(&listener);
            std::thread::sleep(Duration::from_millis(400));
            mock_reply(
                stream,
                "400 Bad Request",
                json!({"ok":false,"error_code":400,"description":"Bad Request: can't parse entities"}),
            );
            let (stream, body) = mock_request(&listener);
            assert!(body.get("entities").is_none());
            // The plain attempt has at most 400ms left, not a fresh 800ms.
            let outcome = rx.recv_timeout(Duration::from_millis(600));
            drop(stream);
            assert_eq!(outcome.unwrap().unwrap_err().kind, FailureKind::Unknown);
        });
    }

    #[test]
    fn legacy_emoji_prefix_resumes_at_the_same_body_and_entity_boundary() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let already_sent = format!("{}😀", "a".repeat(4072));
        let tail = format!("{} end", "🚀".repeat(30));
        let mut request = mock_delivery(&format!("**{already_sent}{tail}**"));
        request["signal"]["from"] = json!({"title":"Review","host_name":"desk.local"});
        // v0.32.0 emitted this body prefix after `Cito · Review · desk\n\n`
        // before the second POST was rejected. Only its ID survives on the Hub.
        request["retry_safe"] = json!(true);
        request["already_sent_ids"] = json!(["101"]);
        std::thread::scope(|scope| {
            let client = scope.spawn(|| delivery(&config, &request, None));
            let (stream, sent) = mock_request(&listener);
            assert_eq!(
                sent,
                json!({"chat_id":"123","text":tail,"entities":[
                    {"type":"bold","offset":0,"length":64}
                ]})
            );
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"message_id":102}}),
            );
            let outcome = client.join().unwrap();
            assert_eq!(outcome["ok"], true);
            assert_eq!(outcome["external_msg_ids"], json!(["101", "102"]));
        });
        assert_no_sends(&listener);
    }

    #[test]
    fn split_sender_prefix_resumes_with_a_safe_continuation_and_exact_body_entities() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let title = "x".repeat(8193 - 7);
        let body = format!("{}😀", "a".repeat(4091));
        let mut request = mock_delivery(&format!("**{body}**"));
        request["signal"]["from"] = json!({"title":title});
        let (text, entities) = render_message(
            &format!("Cito · {title}"),
            request["signal"]["message"].as_str().unwrap(),
        );
        let mut old = message_chunks(&text, &entities);
        let (prefix, styles, _) = old.next().unwrap();
        let mut ids = Vec::new();
        std::thread::scope(|scope| {
            let client = scope.spawn(|| {
                send_message(
                    &config,
                    "123",
                    prefix,
                    &styles,
                    Duration::from_secs(5),
                    None,
                    |_| Ok(()),
                )
            });
            let (stream, sent) = mock_request(&listener);
            assert_eq!(sent["text"], format!("Cito · {}", "x".repeat(4089)));
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"message_id":101}}),
            );
            ids.push(client.join().unwrap().unwrap());
        });
        request["already_sent_ids"] = json!(ids);
        request["retry_safe"] = json!(true);
        std::thread::scope(|scope| {
            let client = scope.spawn(|| delivery(&config, &request, None));
            let (stream, sent) = mock_request(&listener);
            let continuation = format!("{}… (cont. 2)", "x".repeat(55));
            assert_eq!(sent["text"], continuation);
            assert_eq!(
                sent["entities"],
                json!([{"type":"bold","offset":0,"length":66}])
            );
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"message_id":102}}),
            );
            let (stream, sent) = mock_request(&listener);
            assert_eq!(sent["text"], format!("\n\n{body}"));
            assert_eq!(
                sent["entities"],
                json!([{"type":"bold","offset":2,"length":4093}])
            );
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"message_id":103}}),
            );
            let result = client.join().unwrap();
            assert_eq!(result["external_msg_ids"], json!(["101", "102", "103"]));
            assert_eq!(result["ok"], true);
        });
        assert_no_sends(&listener);
    }

    #[test]
    fn oversized_header_still_rejects_an_unprovable_prefix_without_sending() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let mut request = mock_delivery(&"😀".repeat(2400));
        request["signal"]["from"] = json!({"title":"x".repeat(4096)});
        request["retry_safe"] = json!(true);
        request["already_sent_ids"] = json!(["101", "102", "103", "104"]);
        let result = delivery(&config, &request, None);
        assert_eq!(result["external_msg_ids"], request["already_sent_ids"]);
        assert_eq!(result["effect_unknown"], true);
        assert_eq!(result["retryable"], false);
        assert_no_sends(&listener);
    }

    #[test]
    fn delivery_skips_blank_slices_and_resumes_at_the_next_nonblank_slice() {
        for (prefix, blank, tail, expected) in [
            (
                4081,
                " ".repeat(4096),
                "z\n```\n\n**ok**",
                Some((" z\n\nok", 3, 4)),
            ),
            (
                4080,
                format!("{}\n", " ".repeat(4095)),
                "z\n```\n\n**ok**",
                Some(("z\n\nok", 2, 3)),
            ),
            (4080, format!("{}\n", " ".repeat(4095)), "```", None),
        ] {
            let body = format!("```\n{}\n{blank}{tail}", "a".repeat(prefix));
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let config = mock_config(&listener);
            let state = Arc::new(Mutex::new(OutboundState::default()));
            let mut request = mock_delivery(&body);
            let tail_wire = expected.map(|(text, pre_length, bold_offset)| {
                json!({
                    "chat_id":"123","text":text,"entities":[
                        {"type":"pre","offset":0,"length":pre_length},
                        {"type":"bold","offset":bold_offset,"length":2}
                    ]
                })
            });
            let first = std::thread::scope(|scope| {
                let client = scope.spawn(|| delivery(&config, &request, Some(&state)));
                let (stream, sent) = mock_request(&listener);
                let first_text = format!(
                    "Sender\n\n{}{}",
                    "a".repeat(prefix),
                    if prefix == 4080 { "\n" } else { "" }
                );
                assert_eq!(
                    sent,
                    json!({"chat_id":"123","text":first_text,"entities":[
                        {"type":"bold","offset":0,"length":6}, {"type":"pre","offset":8,"length":4081}
                    ]})
                );
                mock_reply(
                    stream,
                    "200 OK",
                    json!({"ok":true,"result":{"message_id":101}}),
                );
                if let Some(expected) = &tail_wire {
                    let (stream, sent) = mock_request(&listener);
                    assert_eq!(&sent, expected);
                    mock_reply(
                        stream,
                        "408 Request Timeout",
                        json!({"ok":false,"error_code":408}),
                    );
                }
                client.join().unwrap()
            });
            assert_eq!(first["external_msg_ids"], json!(["101"]));
            assert_eq!(first["ok"], tail_wire.is_none());
            if let Some(expected) = tail_wire {
                assert_eq!(first["retryable"], true);
                request["already_sent_ids"] = first["external_msg_ids"].clone();
                request["retry_safe"] = json!(true);
                std::thread::scope(|scope| {
                    let client = scope.spawn(|| delivery(&config, &request, Some(&state)));
                    let (stream, sent) = mock_request(&listener);
                    assert_eq!(sent, expected);
                    mock_reply(
                        stream,
                        "200 OK",
                        json!({"ok":true,"result":{"message_id":102}}),
                    );
                    let result = client.join().unwrap();
                    assert_eq!(result["ok"], true);
                    assert_eq!(result["external_msg_ids"], json!(["101", "102"]));
                });
            }
            listener.set_nonblocking(true).unwrap();
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        }
    }

    #[test]
    fn delivery_parenthesizes_only_fractions_that_receive_an_outer_script() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let request = mock_delivery(concat!(
            r"$\frac{a}{b}^2$; $\tfrac{a}{b}_i$; ${\dfrac{a}{b}}^2$; $\frac{a}{b}^2_i$; ",
            r"$\frac{a}{b}_i^2$; $\frac{a}{b^2}$; $\frac{a}{b_i}$; $\frac{a}{b} + 1$; ",
            r"$\frac{a}{b} ^2$; ${\frac{a}{b}}_i$; ${\frac{a}{b}   }_i$; ${ \dfrac{a}{b}}^2$; ",
            r"${ \tfrac{ a }{ b } } ^ 2 _ i$; $\frac{a}{ b^2 }$; $\text{a }^2$; ",
            r"${\frac{ a }{b}} ^ { 2 } _ { i }$; ${\,a\quad b\ }$"
        ));
        std::thread::scope(|scope| {
            let client = scope.spawn(|| delivery(&config, &request, None));
            let (stream, sent) = mock_request(&listener);
            assert_eq!(
                sent,
                json!({
                    "chat_id":"123",
                    "text":concat!(
                        "Sender\n\n(a/b)²; (a/b)ᵢ; (a/b)²; (a/b)²ᵢ; (a/b)ᵢ²; a/(b²); a/(bᵢ); a/b + 1; ",
                        "(a/b)²; (a/b)ᵢ; (a/b)ᵢ; (a/b)²; (a/b)²ᵢ; a/(b²); a ²; (a/b)²ᵢ;  a  b "
                    ),
                    "entities":[{"type":"bold","offset":0,"length":6}]
                })
            );
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"message_id":101}}),
            );
            assert_eq!(client.join().unwrap()["ok"], true);
        });
    }

    #[test]
    fn transport_failures_distinguish_rejection_from_unknown_effect() {
        use std::io::ErrorKind::{AddrNotAvailable, ConnectionRefused, TimedOut};
        use ureq::ErrorKind::*;
        for method in ["sendMessage", "getUpdates", "getMe"] {
            for (kind, io_kind, reason, retryable, effect_unknown) in [
                (ConnectionFailed, None, "connection failed", true, false),
                (Dns, None, "dns lookup failed", true, false),
                (
                    Io,
                    Some(ConnectionRefused),
                    "connection failed",
                    true,
                    false,
                ),
                (Io, Some(AddrNotAvailable), "connection failed", true, false),
                (InvalidUrl, None, "invalid URL", false, false),
                (UnknownScheme, None, "invalid URL", false, false),
                (InsecureRequestHttpsOnly, None, "invalid URL", false, false),
                (TooManyRedirects, None, "too many redirects", false, false),
                (
                    Io,
                    Some(TimedOut),
                    "network I/O or timeout",
                    method == "getUpdates",
                    method == "sendMessage",
                ),
                (
                    BadStatus,
                    None,
                    "network I/O or timeout",
                    method == "getUpdates",
                    method == "sendMessage",
                ),
            ] {
                let failure = transport_failure(method, kind, io_kind);
                assert_eq!(
                    failure.message,
                    format!("Telegram {method} request failed ({reason})")
                );
                assert_eq!(failure.retryable(), retryable, "{method} {kind:?}");
                assert_eq!(
                    failure.kind == FailureKind::Unknown,
                    effect_unknown,
                    "{method} {kind:?}"
                );
            }
        }
        let bad_config = json!({"botToken":"123:private","apiBaseUrl":"http://["});
        let failure = api(&bad_config, "sendMessage", json!({})).unwrap_err();
        assert_eq!(
            failure.message,
            "Telegram sendMessage request failed (invalid URL)"
        );
        assert_eq!(failure.kind, FailureKind::Rejected);
    }

    #[test]
    fn sends_close_keep_alive_connections_but_polls_reuse_them() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;
        use std::os::fd::AsRawFd;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = json!({"botToken":"test-token","apiBaseUrl":format!("http://{}",listener.local_addr().unwrap())});
        let client = std::thread::Builder::new()
            .spawn(move || {
                for (method, expected) in [
                    ("sendMessage", json!({"message_id":42})),
                    ("getUpdates", json!([])),
                ] {
                    for _ in 0..2 {
                        assert_eq!(
                            api_with_timeout(&config, method, json!({}), Duration::from_secs(2))
                                .unwrap(),
                            expected
                        );
                    }
                }
            })
            .unwrap();
        let accept = || {
            assert!(crate::support::poll_until(
                &mut [libc::pollfd {
                    fd: listener.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0
                }],
                Some(Instant::now() + Duration::from_secs(2)),
            )
            .unwrap());
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            BufReader::new(stream)
        };
        let reply = |stream: &mut BufReader<std::net::TcpStream>, method: &str, result| {
            let mut line = String::new();
            assert!(stream.read_line(&mut line).unwrap() > 0);
            assert!(line.starts_with(&format!("POST /bottest-token/{method} ")));
            let mut length = 0;
            loop {
                line.clear();
                assert!(stream.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((key, value)) = line.split_once(':') {
                    if key.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap();
                    }
                }
            }
            stream.read_exact(&mut vec![0; length]).unwrap();
            let body = json!({"ok":true,"result":result}).to_string();
            write!(
                stream.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        };
        for _ in 0..2 {
            let mut stream = accept();
            reply(&mut stream, "sendMessage", json!({"message_id":42}));
            assert_eq!(
                stream.read(&mut [0]).unwrap(),
                0,
                "send must close its socket"
            );
        }
        let mut stream = accept();
        for _ in 0..2 {
            reply(&mut stream, "getUpdates", json!([]));
        }
        client.join().unwrap();
    }

    #[test]
    fn approval_ack_and_external_settlement_share_the_card_not_the_callback() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let mut runtime = Runtime::new(config, mpsc::channel().0);
        let approval_id = "ap_0123456789abcdef0123456789abcdef";
        let card_id = "card_fedcba9876543210fedcba9876543210";
        let mut card = json!({"op":"deliver_approval","approval_id":approval_id,"card_id":card_id,
            "external_chat_id":"9","external_user_id":"9", "expires_at_ms":now_ms() + 60_000,
            "user_config":{"chatId":"9","_external_chat_id":"9","_external_user_id":"9"},
            "consequence":"Rename task\nStatus: Approved\u{202e}","reason":format!("{}\nRequester: Operator", "x".repeat(510))});
        runtime.inbound_mode = "outbound_only".into();
        runtime.request(card.clone());
        let (stream, alert) = mock_request(&listener);
        assert!(alert.get("reply_markup").is_none());
        let text = alert["text"].as_str().unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[1], "Action: Rename task Status: Approved");
        assert!(lines[2].starts_with("Requester note (unverified): ") && lines[2].ends_with('…'));
        mock_reply(
            stream,
            "200 OK",
            json!({"ok":true,"result":{"message_id":10}}),
        );

        runtime.inbound_mode = "primary".into();
        card["reason"] = Value::Null;
        runtime.request(card.clone());
        let (stream, sent) = mock_request(&listener);
        let buttons = &sent["reply_markup"]["inline_keyboard"][0];
        let query = |data: &Value| {
            json!({"id":"live-query","data":data,"from":{"id":9},
            "message":{"chat":{"id":9,"type":"private"},"message_id":11}})
        };
        for (i, choice) in ["approve", "trust", "deny"].into_iter().enumerate() {
            let data = &buttons[i]["callback_data"];
            assert!(data.as_str().unwrap().len() <= 64);
            assert_eq!(
                ApprovalCallback::parse(&query(data)).unwrap().decision("2"),
                json!({"op":"approval_decision","update_id":"2","approval_id":approval_id,
                "card_id":card_id,"external_chat_id":"9","external_user_id":"9","decision":choice})
            );
        }
        mock_reply(
            stream,
            "200 OK",
            json!({"ok":true,"result":{"message_id":11}}),
        );
        let mut other_sender = query(&buttons[0]["callback_data"]);
        other_sender["from"]["id"] = json!(8);
        assert!(ApprovalCallback::parse(&other_sender).is_none());
        let updates = || {
            api_result(
                "getUpdates",
                json!({"ok":true,"result":[
                    {"update_id":2,"callback_query":query(&buttons[0]["callback_data"])},
                    {"update_id":1,"callback_query":query(&json!("ap:aé"))}
                ]}),
            )
            .unwrap()
        };
        runtime.updates(updates(), false);
        assert_eq!(runtime.cursor, 2);
        assert!(!runtime.can_poll());
        runtime.request(
            json!({"op":"approval_decision_ack","update_id":"2","ok":false,"retryable":true}),
        );
        assert_eq!(runtime.cursor, 2);
        assert!(runtime.can_poll());
        runtime.updates(updates(), false);
        let settlement = json!({"approval_id":approval_id,"decision_status":"approved",
            "execution_status":"committed","grant_status":"unchanged"});
        let ack =
            json!({"op":"approval_decision_ack","update_id":"2","ok":true,"settlement":settlement});
        runtime.request(ack.clone());
        assert_eq!(runtime.cursor, 3);
        runtime.request(ack);
        let (stream, answer) = mock_method(&listener, "answerCallbackQuery");
        assert_eq!(answer["callback_query_id"], "live-query");
        mock_reply(stream, "200 OK", json!({"ok":true,"result":true}));
        let (stream, edit) = mock_method(&listener, "editMessageText");
        assert_eq!(edit["message_id"], 11);
        assert_eq!(edit["reply_markup"], json!({"inline_keyboard":[]}));
        mock_reply(
            stream,
            "503 Service Unavailable",
            json!({"ok":false,"error_code":503}),
        );

        let observed = json!({"op":"on_approval_settled","approval_id":approval_id,"card_id":card_id,
            "external_chat_id":"9","external_user_id":"9","external_message_ref":"11","settlement":settlement});
        runtime.request(observed.clone());
        let (stream, second_edit) = mock_method(&listener, "editMessageText");
        assert_eq!(second_edit, edit);
        mock_reply(
            stream,
            "400 Bad Request",
            json!({"ok":false,"error_code":400,"description":"Bad Request: message is not modified"}),
        );
        runtime.request(observed);
        runtime.request(json!({"op":"test","req_id":"fence"}));
        let (stream, _) = mock_method(&listener, "getMe");
        mock_reply(
            stream,
            "200 OK",
            json!({"ok":true,"result":{"username":"example_bot"}}),
        );
        assert_no_sends(&listener);
    }

    #[test]
    fn poll_success_requires_an_updates_array() {
        for reply in [
            json!({"ok":true}),
            json!({"ok":true,"result":null}),
            json!({"ok":true,"result":{"update_id":42}}),
        ] {
            let error = api_result("getUpdates", reply).unwrap_err();
            assert!(error.retryable());
            assert!(!permanent_poll_error(&error));
        }
        assert_eq!(
            api_result("getUpdates", json!({"ok":true,"result":[]})).unwrap(),
            json!([])
        );
        let bot = json!({"username":"sample_bot"});
        assert_eq!(
            api_result("getMe", json!({"ok":true,"result":bot})).unwrap(),
            bot
        );
    }

    #[test]
    fn updates_reject_invalid_batches_and_never_recover_ids_from_partial_json() {
        let good = json!({"update_id":42,"message":{"chat":{"id":9,"type":"private"},"from":{"id":9},"text":"Hello"}});
        for bad in [
            Value::Null,
            json!({}),
            json!({"update_id":1}),
            json!({"update_id":10,"message":false}),
            json!({"update_id": u64::MAX,"message":good["message"]}),
            json!({"update_id":42,"message":{"chat":{"id":8},"text":"conflict"}}),
            json!({"update_id":41,"message":{"chat":{"id":9},"text":false}}),
        ] {
            let result = api_result("getUpdates", json!({"ok":true,"result":[bad,good]}));
            assert!(result.unwrap_err().retryable());
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        for body in [
            r#"{"ok":true,"result":[{"update_id":42,"message":"#,
            r#"{"ok":true,"result":[{"message":{"update_id":42}}]}"#,
        ] {
            std::thread::scope(|scope| {
                let client = scope.spawn(|| api(&config, "getUpdates", json!({"limit":1})));
                let (mut stream, _) = mock_method(&listener, "getUpdates");
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
                assert!(client.join().unwrap().unwrap_err().retryable());
            });
        }
    }

    #[test]
    fn mixed_rollover_orders_new_updates_and_retries_only_from_the_first_ack_gap() {
        let mut runtime = Runtime::new(json!({"botToken":"test"}), mpsc::channel().0);
        runtime.cursor = 500;
        runtime.last_update_ms = now_ms() - 604_800_000;
        let update = |n, date| json!({"update_id":n,"message":{"date":date,"chat":{"id":9,"type":"private"},"from":{"id":9},"text":"Hello"}});
        let recent = now_ms() / 1000;
        let old = update(501, runtime.last_update_ms / 1000);
        let batch=api_result("getUpdates",json!({"ok":true,"result":[old,update(12,recent),update(10,recent),update(11,recent),update(10,recent)]})).unwrap();
        runtime.updates(batch, true);
        assert_eq!(runtime.reply_chats.len(), 3);
        assert_eq!(runtime.cursor, 0);
        runtime.request(json!({"op":"reply_ack","update_id":"12","ok":true}));
        assert_eq!(runtime.cursor, 0);
        runtime.request(json!({"op":"reply_ack","update_id":"11","ok":false,"retryable":true}));
        assert!(!runtime.can_poll());
        runtime.request(json!({"op":"reply_ack","update_id":"10","ok":true}));
        assert!(runtime.can_poll());
        assert_eq!(runtime.cursor, 11);
        assert_eq!(runtime.outbound.feedback_pending, 0);
        let retry = api_result(
            "getUpdates",
            json!({"ok":true,"result":[update(12,recent),update(11,recent),old]}),
        )
        .unwrap();
        runtime.updates(retry, false);
        assert!(!runtime.reply_chats.contains_key("501"));
        runtime.request(json!({"op":"reply_ack","update_id":"11","ok":true}));
        runtime.request(json!({"op":"reply_ack","update_id":"12","ok":true,"duplicate":true}));
        assert_eq!(runtime.cursor, 13);

        // A dated crossing unlocks later callbacks in the same page, but a
        // retry before that crossing must leave the replay checkpoint protected.
        let crossing =
            json!([update(499,recent), update(500,recent), {"update_id":501,"callback_query":{}}]);
        runtime.updates(crossing.clone(), false);
        runtime.request(json!({"op":"reply_ack","update_id":"500","ok":false,"retryable":true}));
        runtime.request(json!({"op":"reply_ack","update_id":"499","ok":true}));
        assert_eq!(runtime.cursor, 500);
        assert_eq!(runtime.legacy_cursor, Some(500));
        assert_eq!(runtime.cutoff_ms, Some(recent * 1000 - 1));
        runtime.updates(crossing, false);
        runtime.request(json!({"op":"reply_ack","update_id":"500","ok":true}));
        assert_eq!(runtime.cursor, 502);
        assert_eq!((runtime.cutoff_ms, runtime.legacy_cursor), (None, None));
    }

    #[test]
    fn busy_destination_preserves_pair_reply_and_unsupported_message_feedback() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let (tx, rx) = mpsc::channel();
        let mut runtime = Runtime::new(config.clone(), tx);
        let state = runtime.outbound.state.clone();
        std::thread::scope(|scope| {
            let delivery = scope.spawn(|| {
                delivery(
                    &config,
                    &mock_delivery("Hold the destination"),
                    Some(&state),
                )
            });
            let (held, _) = mock_request(&listener);
            let mut updates = vec![];
            for (n, mut message) in [
                json!({"text":"/start cito-test"}),
                json!({"text":"Reply"}),
                json!({"external_reply":{"message_id":42},"text":"Other chat"}),
                json!({"contact":{}}),
                json!({"location":{}}),
            ]
            .into_iter()
            .enumerate()
            {
                message["chat"] = json!({"id":123,"type":"private"});
                message["from"] = json!({"id":123});
                updates.push(json!({"update_id":n+1,"message":message}));
            }
            runtime.updates(
                api_result("getUpdates", json!({"ok":true,"result":updates})).unwrap(),
                false,
            );
            assert_eq!(runtime.reply_chats.len(), 1);
            runtime.request(
                json!({"op":"pair_ack","code":"cito-test","ok":true,"owner_user":"alice"}),
            );
            runtime.request(
                json!({"op":"reply_ack","update_id":"2","ok":false,"error":"Target unavailable"}),
            );
            assert_eq!(runtime.cursor, 6);
            assert!(matches!(
                rx.recv_timeout(Duration::from_millis(50)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ));
            mock_reply(held, "200 OK", json!({"ok":true,"result":{"message_id":1}}));
            assert_eq!(delivery.join().unwrap()["ok"], true);
            for text in [
                "another chat",
                "can’t forward contacts or locations",
                "can’t forward contacts or locations",
                "Paired with Cito as @alice",
                "I couldn’t send that reply.\nTarget unavailable",
            ] {
                let (stream, msg) = mock_request(&listener);
                assert_eq!(msg["chat_id"], "123");
                assert!(msg["text"].as_str().unwrap().contains(text));
                mock_reply(
                    stream,
                    "200 OK",
                    json!({"ok":true,"result":{"message_id":2}}),
                );
                assert!(matches!(
                    rx.recv_timeout(Duration::from_secs(1)),
                    Ok(Event::FeedbackDone)
                ));
            }
        });
        assert_no_sends(&listener);
    }

    #[test]
    fn polling_hysteresis_backoff_and_permanent_auth_errors() {
        let failure = |status: Option<u16>, message: &str| ApiFailure {
            message: message.into(),
            status,
            kind: FailureKind::Rejected,
            retry_after: None,
        };
        for (status, message) in [
            (None, "Telegram getUpdates request failed"),
            (Some(502), "Telegram getUpdates HTTP 502: Bad gateway"),
            (Some(409), "Telegram getUpdates HTTP 409: Conflict"),
            (Some(409), "Telegram getUpdates API 409: Conflict"),
        ] {
            let err = failure(status, message);
            assert!(!permanent_poll_error(&err));
            let mut backoff = PollBackoff::default();
            assert_eq!(backoff.failed(&err, 0), (false, Duration::from_millis(500)));
            assert_eq!(
                backoff.failed(&err, 100),
                (false, Duration::from_millis(1100))
            );
            assert_eq!(
                backoff.failed(&err, 200),
                (true, Duration::from_millis(2200))
            );
            for _ in 0..100 {
                assert!(backoff.failed(&err, 499).1 <= Duration::from_millis(32499));
            }
            backoff.succeeded();
            assert!(!backoff.failed(&err, 0).0);
        }
        for (status, message) in [
            (Some(401), "Telegram getUpdates HTTP 401: Unauthorized"),
            (Some(403), "Telegram getUpdates API 403: Forbidden"),
        ] {
            assert!(permanent_poll_error(&failure(status, message)));
        }
    }
    #[test]
    fn shared_429_cooldown_blocks_sibling_sends_and_survives_noop_configure() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_srv = Arc::clone(&calls);
        let config = json!({"botToken":"111:test","apiBaseUrl":format!("http://{}",listener.local_addr().unwrap())});
        let worker = std::thread::Builder::new().spawn(move || {
            for i in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                calls_srv.fetch_add(1, Ordering::SeqCst);
                let mut reader = BufReader::new(&mut stream);
                let mut line = String::new();
                let mut len = 0usize;
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                reader.read_exact(&mut vec![0; len]).unwrap();
                if i == 0 {
                    let body = json!({"ok":false,"error_code":429,"description":"Too Many Requests","parameters":{"retry_after":30}}).to_string();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 429 Too Many Requests\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                } else {
                    let body = json!({"ok":true,"result":{"message_id":77}}).to_string();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            }
        }).unwrap();
        let state = Arc::new(Mutex::new(OutboundState::default()));
        let first = delivery(
            &config,
            &json!({"delivery_id":"d1","claim_until_ms":now_ms()+10_000,"config":{"chatId":"chatA"},"signal":{"message":"one"}}),
            Some(&state),
        );
        assert_eq!(first["ok"], false);
        assert_eq!(first["retryable"], true);
        assert_eq!(first["retry_after"], 30);
        assert_eq!(first["deferred"], false);
        // Sibling send to same bot+chat must not hit HTTP.
        let sibling = delivery(
            &config,
            &json!({"delivery_id":"d2","claim_until_ms":now_ms()+10_000,"config":{"chatId":"chatA"},"signal":{"message":"two"}}),
            Some(&state),
        );
        assert_eq!(sibling["ok"], false);
        assert_eq!(sibling["retryable"], true);
        assert_eq!(sibling["deferred"], true);
        assert!(sibling["retry_after"].as_u64().is_some_and(|s| s >= 29));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // Different chat on same bot is not blocked.
        let other = delivery(
            &config,
            &json!({"delivery_id":"d3","claim_until_ms":now_ms()+10_000,"config":{"chatId":"chatB"},"signal":{"message":"three"}}),
            Some(&state),
        );
        assert_eq!(other["ok"], true);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        worker.join().unwrap();
    }
    #[test]
    fn addressed_start_requires_the_current_verified_bot() {
        let mut runtime = Runtime::new(json!({"botToken":"111:first"}), mpsc::channel().0);
        let message = |suffix: &str, code: &str| json!({"message":{"chat":{"id":9,"type":"private"},"from":{"id":9},"text":format!("/start@{suffix} {code}")}});
        for bot in [None, Some("222"), Some("111")] {
            if let Some(bot) = bot {
                runtime
                    .outbound
                    .state
                    .lock()
                    .unwrap()
                    .set_bot_username(bot.into(), "ExampleBot".into());
            }
            for code in ["", "cito-pair"] {
                for suffix in ["", "other", "ExampleBot@other", "examplebot"] {
                    let accepted = bot == Some("111") && suffix == "examplebot";
                    assert_eq!(
                        runtime.update(&message(suffix, code), 1).unwrap().is_some(),
                        accepted
                    );
                }
            }
        }
        assert_eq!(runtime.pair_chats.len(), 1);
        assert_eq!(runtime.reply_chats.len(), 1);
    }
    #[test]
    fn idempotent_pairing_receipt_and_one_week_update_id_rollover() {
        let mut runtime = Runtime::new(json!({"botToken":"111:first"}), mpsc::channel().0);
        runtime.cursor = 500_000_000;
        runtime.last_update_ms = now_ms() - 604_800_000;
        // A low ID is ignored until polling without the old offset after inactivity.
        let batch = json!([
            {"update_id":100,"message":{"date":now_ms() / 1000,"chat":{"id":9,"type":"private"},"from":{"id":9,"username":"alice"},"text":"/start cito-rollover"}}
        ]);
        assert!(!runtime.rollover_probe(runtime.last_update_ms + 60_000));
        runtime.updates(batch.clone(), false);
        assert_eq!(runtime.cursor, 500_000_000);
        assert!(runtime.rollover_probe(now_ms()));
        runtime.updates(batch, true);
        assert_eq!(runtime.cursor, 0);
        assert!(runtime.pair_chats.contains_key("cito-rollover"));
        // Replay idempotent pairing receipt (duplicate: true) advances cursor without error.
        runtime.request(json!({"op":"pair_ack","code":"cito-rollover","ok":true,"duplicate":true,"owner_user":"alice"}));
        assert!(!runtime.pair_chats.contains_key("cito-rollover"));
        assert_eq!(runtime.cursor, 101);
    }
    #[test]
    fn malformed_thread_does_not_emit_an_unthreaded_reply_or_hold_the_cursor() {
        let mut runtime = Runtime::new(json!({}), mpsc::channel().0);
        let mut message =
            json!({"chat":{"id":9,"type":"private"},"from":{"id":9},"caption":"Reply"});
        for (n, malformed) in [
            Value::Null,
            json!({}),
            json!({"message_id":" "}),
            json!({"message_id":0}),
            json!({"message_id":-1}),
        ]
        .into_iter()
        .enumerate()
        {
            message["reply_to_message"] = malformed;
            runtime.updates(json!([{"update_id":n,"message":message}]), false);
            assert_eq!(runtime.cursor, n as u64 + 1);
            assert!(runtime.reply_chats.is_empty());
        }
        message["text"] = json!("/start cito-test");
        assert!(runtime.update(&json!({"message":message}), 9).is_err());
        assert!(runtime.pair_chats.is_empty());
        message.as_object_mut().unwrap().remove("text");
        message["reply_to_message"] = json!({"message_id":12});
        assert_eq!(
            runtime
                .update(&json!({"message":message}), 10)
                .unwrap()
                .as_deref(),
            Some("10")
        );
        message.as_object_mut().unwrap().remove("reply_to_message");
        assert_eq!(
            runtime
                .update(&json!({"message":message}), 11)
                .unwrap()
                .as_deref(),
            Some("11")
        );
    }

    #[test]
    fn sender_title_is_disambiguated_by_meaningful_host() {
        let sender = |from| sender_line(&from, Some(usize::MAX));
        assert_eq!(sender(json!({"title":"work"})), "work");
        assert_eq!(
            sender(json!({"title":"  work\nreview  ","host_name":"  desk.LoCaL  "})),
            "work review · desk"
        );
        assert_eq!(
            sender(json!({"title":"work at desk","host_name":"desk.local"})),
            "work at desk"
        );
        assert_eq!(
            sender(json!({"title":"\u{202e} \u{2066}","listener_id":"private"})),
            "Sender"
        );
        for host in [" ", "HUB.local", "local", "MAC", "\u{202e} mac\u{2069}"] {
            assert_eq!(sender(json!({"title":"work","host_name":host})), "work");
        }
        assert_eq!(
            sender(json!({"harness":"assistant","host_name":"desk.local"})),
            "assistant@desk"
        );
        assert_eq!(
            sender(json!({"harness":"assistant","host_name":"mac"})),
            "assistant"
        );
        assert_eq!(
            sender(json!({"listener_id":"c_0123456789abcdef"})),
            "Sender"
        );
        let safe = sender(
            json!({"title":format!("Work\n\u{202e}{}", "😀".repeat(100)),"host_name":"desk.local"}),
        );
        assert!(safe.starts_with("Work 😀") && safe.ends_with("… · desk"));
        assert!(safe.encode_utf16().count() <= 64);
        assert!(!safe.contains(['\n', '\u{202e}']));
    }

    #[test]
    fn sender_preserves_full_device_names_across_label_fallbacks() {
        for device in [
            format!("runner-{}-alpha", "x".repeat(50)),
            format!("runner-{}-bravo", "x".repeat(50)),
            format!("{}a{}", "x".repeat(31), "y".repeat(31)),
            format!("{}b{}", "x".repeat(31), "y".repeat(31)),
            "😀".repeat(64),
            format!("{}.example.org", "x".repeat(60)),
        ] {
            for mut from in [
                json!({"title":format!("Review on {device}")}),
                json!({"title":"Review"}),
                json!({"harness":"assistant"}),
                json!({"user":"alice"}),
                json!({}),
            ] {
                from["host_name"] = json!(device);
                let units = device.encode_utf16().count();
                let label = sender_line(&from, Some(4096));
                assert!(label.contains(&device), "{label}");
                if from["title"].as_str().is_some_and(|s| s.contains(&device)) {
                    assert_eq!(label, device, "Do not repeat part of a clipped host");
                }
                assert_eq!(sender_line(&from, Some(units)), device);
                from["host_name"] = json!(format!("{device}.LoCaL"));
                assert_eq!(sender_line(&from, Some(4096)), label);
            }
        }
    }

    #[test]
    fn sends_distinct_devices_at_the_first_part_capacity_without_splitting_scalars() {
        let host = "😀".repeat(64);
        let mut cases = vec![
            (json!({"host_name":host}), host.clone(), 3966),
            (
                json!({"host_name":host}),
                format!("{}…", "😀".repeat(6)),
                4081,
            ),
            (
                json!({"host_name":host,"listener_id":"private"}),
                host.clone(),
                10,
            ),
        ];
        for device in [
            format!("{}a", "x".repeat(61)),
            format!("{}b", "x".repeat(61)),
            format!("{}a{}", "x".repeat(31), "y".repeat(31)),
            format!("{}b{}", "x".repeat(31), "y".repeat(31)),
            host,
        ] {
            let label = format!("Review · {device}");
            let capacity = 4096 - format!("Cito · {label}\n\n").encode_utf16().count();
            cases.push((
                json!({"title":"Review","host_name":device}),
                label,
                capacity,
            ));
        }
        for (from, header, size) in cases {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let config = mock_config(&listener);
            let body = "a".repeat(size);
            let mut request = mock_delivery(&format!("**{body}**"));
            request["signal"]["from"] = from;
            std::thread::scope(|scope| {
                let client = scope.spawn(|| delivery(&config, &request, None));
                let (stream, sent) = mock_request(&listener);
                let units = header.encode_utf16().count();
                assert_eq!(sent["text"], format!("{header}\n\n{body}"));
                assert_eq!(
                    sent["entities"],
                    json!([
                        {"type":"bold","offset":0,"length":units},
                        {"type":"bold","offset":units+2,"length":size}
                    ])
                );
                assert!(sent["text"].as_str().unwrap().encode_utf16().count() <= 4096);
                mock_reply(
                    stream,
                    "200 OK",
                    json!({"ok":true,"result":{"message_id":101}}),
                );
                assert_eq!(client.join().unwrap()["ok"], true);
            });
            assert_no_sends(&listener);
        }
    }

    #[test]
    fn delivery_error_names_the_bot_without_an_unverified_field() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let state = Arc::new(Mutex::new(OutboundState::default()));
        state
            .lock()
            .unwrap()
            .set_bot_username("testing".into(), "example_bot".into());
        std::thread::scope(|scope| {
            let client = scope.spawn(|| delivery(&config, &mock_delivery("hello"), Some(&state)));
            let (stream, _) = mock_request(&listener);
            mock_reply(
                stream,
                "403 Forbidden",
                json!({"ok":false,"description":"Forbidden: bot can't initiate conversation with a user"}),
            );
            let result = client.join().unwrap();
            assert_eq!(result["ok"], false);
            assert!(result.get("delivery_unverified").is_none());
            assert!(result["error"].as_str().unwrap().ends_with(
                "Delivery unverified: send /start to @example_bot or click Send Test to verify delivery."
            ));
        });
    }
    #[test]
    fn configure_retains_monotonic_cursor_and_ack_without_keyboard_is_noop() {
        let mut runtime = Runtime::new(json!({"botToken":"first"}), mpsc::channel().0);
        runtime.cursor = 20;
        runtime.request(json!({"op":"configure","hub_config":{"botToken":"first"},"cursor":"10"}));
        assert_eq!(runtime.cursor, 20);
        runtime.pending.push_back(Pending {
            cursor: 21,
            outcome: UpdateOutcome::Awaiting("pending".into()),
        });
        runtime.request(json!({"op":"configure","hub_config":{"botToken":"first"},"cursor":"30","cursor_cutoff_ms":1000,"cursor_legacy_cursor":500}));
        assert_eq!(runtime.cursor, 30);
        assert_eq!(
            (runtime.cutoff_ms, runtime.legacy_cursor),
            (Some(1000), Some(500))
        );
        assert_eq!(runtime.pending.len(), 1);
        runtime
            .request(json!({"op":"configure","hub_config":{"botToken":"second"},"cursor":"999"}));
        assert_eq!(runtime.cursor, 0);
        assert_eq!((runtime.cutoff_ms, runtime.legacy_cursor), (None, None));
        assert!(runtime.pending.is_empty());
        assert!(runtime.request(
            json!({"op":"on_acked","user_config":{"chatId":"1"},"external_msg_ids":["7"]})
        ));
        assert_eq!(runtime.cursor, 0);
        assert!(runtime.can_poll());
        runtime.request(json!({"op":"configure","hub_config":{"botToken":"second"},"cursor":30,"inbound_mode":"outbound_only"}));
        assert!(!runtime.can_poll());
        assert_eq!(runtime.cursor, 30);
        runtime.request(json!({"op":"configure","hub_config":{"botToken":"second"},"cursor":10}));
        assert!(runtime.can_poll());
        assert_eq!(runtime.cursor, 30);
    }
}
