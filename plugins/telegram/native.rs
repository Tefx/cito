use crate::support::*;
use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
use pulldown_cmark::{Alignment, CodeBlockKind, Event as MdEvent, Options, Parser, Tag, TagEnd};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{self, stdout, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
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
#[derive(PartialEq)]
enum SenderLayout {
    Current,
    Legacy,
}

fn format_sender(from: &Value, layout: SenderLayout) -> String {
    let host = str_at(from, "host_name").map(clean_inline);
    let host = match layout {
        SenderLayout::Legacy => host,
        SenderLayout::Current => host
            .map(|mut host| {
                if host.len() > 6 && host.to_ascii_lowercase().ends_with(".local") {
                    host.truncate(host.len() - 6);
                }
                host
            })
            .filter(|host| {
                !host.is_empty()
                    && !["hub", "local", "mac"]
                        .iter()
                        .any(|placeholder| host.eq_ignore_ascii_case(placeholder))
            }),
    };
    if let Some(cleaned) = str_at(from, "title").map(clean_inline) {
        return match host {
            Some(h) if layout == SenderLayout::Current && !cleaned.contains(&h) => {
                format!("{cleaned} · {h}")
            }
            _ => cleaned,
        };
    }
    let harness = str_at(from, "harness")
        .map(clean_inline)
        .filter(|s| !s.is_empty());
    let user = str_at(from, "user")
        .map(clean_inline)
        .filter(|s| !s.is_empty());
    match (harness, host, user) {
        (Some(h), Some(host), _) => format!("{h}@{host}"),
        (Some(h), None, Some(u)) => format!("{u} ({h})"),
        (Some(h), None, None) => h,
        (None, Some(host), Some(u)) => format!("{u}@{host}"),
        (None, None, Some(u)) => u,
        _ => str_at(from, "listener_id")
            .map(clean_inline)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "sender".into()),
    }
}
const MULTIPART_MAX_ACTIVE: usize = 4096;
const MULTIPART_MAX_COMPLETED: usize = 512;
const MULTIPART_MAX_EVICTED: usize = 16_384;
const MULTIPART_MAX_BYTES: usize = 4 * 1024 * 1024;
const MULTIPART_TTL_MS: u64 = 604_800_000;

fn render_fingerprint(
    bot: &str,
    chat: &str,
    signal_id: &str,
    from: &str,
    message: &str,
) -> [u8; 32] {
    let mut hash = Sha256::new();
    for field in [bot, chat, signal_id, from, message] {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field.as_bytes());
    }
    hash.finalize().into()
}

fn render_journal_path() -> Option<PathBuf> {
    ["CITO_HUB_DATA_DIR", "CITO_STATE_DIR", "HOME"]
        .into_iter()
        .find_map(|name| std::env::var_os(name).filter(|value| !value.is_empty()))
        .map(|dir| {
            let dir = dir.to_str().map_or_else(
                || PathBuf::from(&dir),
                |dir| expand_home_path(dir, &home(&Value::Null)),
            );
            dir.join("telegram-rendered-v80.json")
        })
}

struct PendingMultipart {
    fingerprint: [u8; 32],
    bot_id: String,
    chat_id: String,
    signal_id: String,
    sent_ids: Vec<String>,
    completed: bool,
    updated_ms: u64,
    sending_chunk: Option<usize>,
}

impl PendingMultipart {
    fn matches(&self, fingerprint: [u8; 32], ids: &[String]) -> bool {
        self.fingerprint == fingerprint
            && (self.sent_ids.starts_with(ids) || ids.starts_with(&self.sent_ids))
    }
}

#[derive(Default)]
struct RenderJournal {
    evicted: Vec<([u8; 32], u64)>,
    // Once exact provenance is lost, a retry with a missing fingerprint is unsafe to resume.
    overflow: bool,
    entries: Vec<PendingMultipart>,
}

impl RenderJournal {
    fn retain_with_provenance(&mut self, mut keep: impl FnMut(&PendingMultipart) -> bool) {
        self.entries.retain(|entry| {
            if keep(entry) {
                return true;
            }
            if let Some((_, ts)) = self
                .evicted
                .iter_mut()
                .find(|(fp, _)| *fp == entry.fingerprint)
            {
                *ts = (*ts).max(entry.updated_ms);
            } else {
                self.evicted.push((entry.fingerprint, entry.updated_ms));
            }
            false
        });
    }

    fn trim_completed(&mut self, limit: usize) {
        // Completed entries are ordered by completion, independent of admission order.
        let mut excess = self
            .entries
            .iter()
            .filter(|e| e.completed)
            .count()
            .saturating_sub(limit);
        self.retain_with_provenance(|e| {
            if e.completed && excess != 0 {
                excess -= 1;
                false
            } else {
                true
            }
        });
        // Checkpoint rows age out, but their provenance fences replays until capacity is exceeded.
        if self.evicted.len() > MULTIPART_MAX_EVICTED {
            // Stable sort uses insertion order to break timestamp ties.
            self.evicted.sort_by_key(|(_, ts)| *ts);
            self.evicted
                .drain(..self.evicted.len() - MULTIPART_MAX_EVICTED);
            self.overflow = true;
        }
    }
}

enum MultipartStore {
    File(PathBuf),
    Memory(RenderJournal),
    MissingEnv,
}

impl Default for MultipartStore {
    fn default() -> Self {
        Self::Memory(RenderJournal::default())
    }
}

fn read_render_journal(path: &Path) -> Result<RenderJournal> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(RenderJournal::default()),
        Err(e) => return Err(e.to_string()),
    };
    let mut data = Vec::new();
    file.take((MULTIPART_MAX_BYTES + 1) as u64)
        .read_to_end(&mut data)
        .map_err(|e| e.to_string())?;
    if data.len() > MULTIPART_MAX_BYTES {
        return Err("Telegram multipart journal exceeds 4 MiB".into());
    }
    let wire: Value = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
    let mut evicted = Vec::new();
    let mut overflow = false;
    let rows = match wire {
        Value::Array(rows) => rows,
        Value::Object(mut header) => {
            overflow = if let Some(fps) = header.remove("evicted_fps") {
                let fps: Vec<(String, u64)> =
                    serde_json::from_value(fps).map_err(|e| e.to_string())?;
                if fps.len() > MULTIPART_MAX_EVICTED {
                    return Err(
                        "Telegram multipart journal exceeds evicted fingerprint capacity".into(),
                    );
                }
                evicted.reserve(fps.len());
                for (encoded, ts) in fps {
                    let fingerprint = STANDARD_NO_PAD
                        .decode(encoded)
                        .ok()
                        .and_then(|bytes| bytes.try_into().ok())
                        .ok_or("Invalid Telegram multipart evicted fingerprint")?;
                    evicted.push((fingerprint, ts));
                }
                header.get("overflow").and_then(Value::as_bool)
            } else {
                // The old header records loss of history, but not which fingerprints were lost.
                header.get("evicted").and_then(Value::as_bool)
            }
            .ok_or("Invalid Telegram multipart eviction flag")?;
            let Some(Value::Array(rows)) = header.remove("entries") else {
                return Err("Invalid Telegram multipart journal entries".into());
            };
            rows
        }
        _ => return Err("Invalid Telegram multipart journal".into()),
    };
    type LegacyRow = ([u8; 32], Option<String>, u64);
    type Row = (
        [u8; 32],
        String,
        String,
        String,
        Vec<String>,
        bool,
        u64,
        Option<usize>,
    );
    let mut entries = Vec::with_capacity(rows.len());
    for row in rows {
        let Value::Array(mut fields) = row else {
            return Err("Invalid Telegram multipart journal row".into());
        };
        if fields.len() == 3 {
            let (fingerprint, first_id, updated_ms): LegacyRow =
                serde_json::from_value(Value::Array(fields)).map_err(|e| e.to_string())?;
            entries.push(PendingMultipart {
                fingerprint,
                bot_id: String::new(),
                chat_id: String::new(),
                signal_id: String::new(),
                sent_ids: first_id.into_iter().collect(),
                completed: false,
                updated_ms,
                sending_chunk: None,
            });
            continue;
        }
        if fields.len() == 7 {
            fields.push(Value::Null);
        }
        let (
            fingerprint,
            bot_id,
            chat_id,
            signal_id,
            sent_ids,
            completed,
            updated_ms,
            sending_chunk,
        ): Row = serde_json::from_value(Value::Array(fields)).map_err(|e| e.to_string())?;
        entries.push(PendingMultipart {
            fingerprint,
            bot_id,
            chat_id,
            signal_id,
            sent_ids,
            completed,
            updated_ms,
            sending_chunk,
        });
    }
    Ok(RenderJournal {
        evicted,
        overflow,
        entries,
    })
}

fn acquire_lock_before(path: &Path, deadline: Instant) -> Result<File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| format!("Cannot lock {}: {e}", path.display()))?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("Lock is not a regular file".into());
    }
    // Allow an uncontended attempt even with no wait budget (e.g. retirement).
    loop {
        // SAFETY: flock borrows the live descriptor; dropping the File releases the lock.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(file);
        }
        let error = io::Error::last_os_error();
        match error.kind() {
            io::ErrorKind::WouldBlock => std::thread::sleep(
                Duration::from_millis(5).min(deadline.saturating_duration_since(Instant::now())),
            ),
            io::ErrorKind::Interrupted => {}
            _ => return Err(error.to_string()),
        }
        if Instant::now() >= deadline {
            return Err("Telegram multipart lock is busy".into());
        }
    }
}

// Each operation uses exactly one authority. Never hold the outbound mutex
// while waiting for a filesystem lock or doing disk I/O.
fn with_pending_multipart<T>(
    state: &Mutex<OutboundState>,
    lock_deadline: Instant,
    edit: impl FnOnce(&mut RenderJournal) -> Result<(T, bool)>,
) -> Result<T> {
    let path = match &mut state
        .lock()
        .map_err(|_| "Outbound state unavailable")?
        .multipart
    {
        MultipartStore::Memory(journal) => return edit(journal).map(|(value, _)| value),
        MultipartStore::File(path) => path.clone(),
        MultipartStore::MissingEnv => {
            return Err("Telegram multipart journal directory is not configured".into())
        }
    };
    let _lock = acquire_lock_before(&path.with_extension("lock"), lock_deadline)?;
    let mut journal = read_render_journal(&path)?;
    let (value, changed) = edit(&mut journal)?;
    if changed {
        let rows: Vec<_> = journal
            .entries
            .iter()
            .map(|e| {
                (
                    &e.fingerprint,
                    &e.bot_id,
                    &e.chat_id,
                    &e.signal_id,
                    &e.sent_ids,
                    e.completed,
                    e.updated_ms,
                    e.sending_chunk,
                )
            })
            .collect();
        let data = if !journal.evicted.is_empty() || journal.overflow {
            let evicted: Vec<_> = journal
                .evicted
                .iter()
                .map(|(fp, ts)| (STANDARD_NO_PAD.encode(fp), ts))
                .collect();
            serde_json::to_vec(&json!({
                "evicted_fps": evicted,
                "overflow": journal.overflow,
                "entries": rows,
            }))
        } else {
            serde_json::to_vec(&rows)
        }
        .map_err(|e| e.to_string())?;
        if data.len() > MULTIPART_MAX_BYTES {
            return Err("Telegram multipart journal exceeds 4 MiB".into());
        }
        atomic_write(&path, &data)?;
    }
    Ok(value)
}

#[derive(Default)]
struct OutboundState {
    cooldowns: HashMap<(String, String), Instant>,
    in_flight: HashSet<(String, String)>,
    active_bot: Option<(String, String)>,
    multipart: MultipartStore,
}
impl OutboundState {
    fn with_render_journal(render_journal: Option<PathBuf>) -> Self {
        Self {
            multipart: render_journal.map(MultipartStore::File).unwrap_or_default(),
            ..Self::default()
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
#[derive(Debug)]
struct ApiFailure {
    message: String,
    status: Option<u16>,
    retryable: bool,
    effect_unknown: bool,
    retry_after: Option<u64>,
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
            retryable: false,
            effect_unknown: false,
            retry_after: None,
        }
    }
}
impl From<&str> for ApiFailure {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}
fn agent(poll: bool) -> &'static ureq::Agent {
    static SEND: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    static POLL: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    (if poll { &POLL } else { &SEND }).get_or_init(|| {
        ureq::AgentBuilder::new()
            .redirects(0)
            .max_idle_connections(if poll { 1 } else { 0 })
            .timeout_connect(Duration::from_secs(3))
            .timeout_read(Duration::from_secs(if poll { 35 } else { 25 }))
            .build()
    })
}
fn transport_failure(
    method: &str,
    kind: ureq::ErrorKind,
    io_kind: Option<std::io::ErrorKind>,
) -> ApiFailure {
    use std::io::ErrorKind::{AddrNotAvailable, ConnectionRefused};
    use ureq::ErrorKind::*;
    // Never include the underlying error or URL: Telegram puts the token in the path.
    let (reason, retryable, effect_unknown) = match kind {
        Dns => ("dns lookup failed", true, false),
        ConnectionFailed => ("connection failed", true, false),
        InvalidUrl | UnknownScheme | InsecureRequestHttpsOnly => ("invalid URL", false, false),
        TooManyRedirects => ("too many redirects", false, false),
        Io if matches!(io_kind, Some(ConnectionRefused | AddrNotAvailable)) => {
            ("connection failed", true, false)
        }
        // The request may have reached the server. Polling can retry, but sends cannot.
        _ => (
            "network I/O or timeout",
            method == "getUpdates",
            method == "sendMessage",
        ),
    };
    ApiFailure {
        message: format!("Telegram {method} request failed ({reason})"),
        status: None,
        retryable,
        effect_unknown,
        retry_after: None,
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
    let token = str_at(config, "botToken").ok_or_else(|| ApiFailure {
        message: "Bot Token is required".into(),
        status: None,
        retryable: false,
        effect_unknown: false,
        retry_after: None,
    })?;
    let base = str_at(config, "apiBaseUrl")
        .unwrap_or("https://api.telegram.org")
        .trim_end_matches('/');
    let response = match agent(method == "getUpdates")
        .post(&format!("{base}/bot{token}/{method}"))
        .timeout(timeout)
        .send_json(body.clone())
    {
        Ok(r) => r,
        Err(ureq::Error::Status(status, response)) => {
            let v: Value =
                serde_json::from_reader(response.into_reader().take(65_536)).unwrap_or(Value::Null);
            let is_5xx = (500..=599).contains(&status);
            return Err(ApiFailure {
                message: format!(
                    "Telegram {method} HTTP {status}: {}",
                    str_at(&v, "description").unwrap_or("Telegram rejected the request")
                ),
                status: Some(status),
                retryable: matches!(status, 408 | 429) || (method != "sendMessage" && is_5xx),
                effect_unknown: method == "sendMessage" && is_5xx,
                retry_after: (status == 429)
                    .then(|| v["parameters"]["retry_after"].as_u64())
                    .flatten(),
            });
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
    let read = response
        .into_reader()
        .take(1_048_577)
        .read_to_end(&mut bytes);
    if read.is_err() && bytes.len() <= 1_048_576 {
        return Err(ApiFailure {
            message: format!(
                "Telegram {method} transport read was incomplete (network I/O or timeout)"
            ),
            status,
            retryable: method == "getUpdates",
            effect_unknown: method == "sendMessage",
            retry_after: None,
        });
    }
    let parsed = if bytes.len() <= 1_048_576 {
        serde_json::from_slice::<Value>(&bytes).ok()
    } else {
        None
    };
    let v = match parsed {
        Some(value) => value,
        None if method == "getUpdates" => {
            if body["limit"].as_u64().unwrap_or(25) > 1 {
                let mut single = body;
                single["limit"] = json!(1);
                return api(config, method, single);
            }
            // The bounded prefix normally contains update_id before the large message.
            let prefix = String::from_utf8_lossy(&bytes);
            let update = prefix
                .split_once("\"update_id\"")
                .and_then(|(_, rest)| rest.split_once(':'))
                .map(|(_, rest)| {
                    rest.trim_start()
                        .chars()
                        .take_while(|c| c.is_ascii_digit())
                        .collect::<String>()
                })
                .and_then(|id| id.parse::<u64>().ok())
                .ok_or_else(|| ApiFailure {
                    message: "Telegram getUpdates response has no parseable update_id".into(),
                    status: None,
                    retryable: true,
                    effect_unknown: false,
                    retry_after: None,
                })?;
            eprintln!(
                "Telegram getUpdates: skipping oversized or malformed single update {update}"
            );
            return Ok(json!([{"update_id":update}]));
        }
        None => {
            return Err(ApiFailure {
                message: format!("Telegram {method} response was incomplete"),
                status,
                retryable: false,
                effect_unknown: method == "sendMessage",
                retry_after: None,
            })
        }
    };
    api_result(method, v).map_err(|mut error| {
        error.status = error.status.or(status);
        error
    })
}

fn api_result(method: &str, mut v: Value) -> std::result::Result<Value, ApiFailure> {
    if v["ok"] != true {
        let Some(code) = v["error_code"].as_u64().filter(|_| v["ok"] == false) else {
            return Err(ApiFailure {
                message: format!("Telegram {method} response is missing a valid outcome"),
                status: None,
                retryable: method == "getUpdates",
                effect_unknown: method == "sendMessage",
                retry_after: None,
            });
        };
        let status = u16::try_from(code).ok();
        let is_5xx = (500..=599).contains(&code);
        return Err(ApiFailure {
            message: format!(
                "Telegram {method} API {code}: {}",
                str_at(&v, "description").unwrap_or("Telegram API returned an error")
            ),
            status,
            retryable: matches!(code, 408 | 429) || (method != "sendMessage" && is_5xx),
            effect_unknown: method == "sendMessage" && is_5xx,
            retry_after: (code == 429)
                .then(|| v["parameters"]["retry_after"].as_u64())
                .flatten(),
        });
    }
    if method == "getUpdates" && !v["result"].is_array() {
        return Err(ApiFailure {
            message: "Telegram getUpdates result must be an array".into(),
            status: None,
            retryable: true,
            effect_unknown: false,
            retry_after: None,
        });
    }
    if method == "sendMessage" && v["result"]["message_id"].as_u64().is_none_or(|id| id == 0) {
        return Err(ApiFailure {
            message: "Telegram message_id is missing".into(),
            status: None,
            retryable: false,
            effect_unknown: true,
            retry_after: None,
        });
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
    TextLink { url: String },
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
            EntityKind::TextLink { url } => value["url"] = json!(url),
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

fn exclusive_entities(entities: Vec<MessageEntity>) -> Vec<MessageEntity> {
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
    projected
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
) -> impl Iterator<Item = (&'a str, Vec<MessageEntity>)> {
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
            (chunk, projected)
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
                self.open(url::Url::parse(&dest_url).ok().and_then(|url| {
                    matches!(url.scheme(), "http" | "https" | "tg" | "mailto").then(|| TextLink {
                        url: dest_url.into_string(),
                    })
                }))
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
                let depth = self.lists.len().saturating_sub(1);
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

fn display_width(s: &str) -> usize {
    // Unicode 17.0 Mn/Me/Cf (except soft hyphen), plus conjoining Hangul
    // vowels/trailing consonants and the two Hangul tone marks.
    #[rustfmt::skip]
    const ZERO_WIDTH: &[(u32, u32)] = &[
        (0x0300, 0x036F), (0x0483, 0x0489), (0x0591, 0x05BD), (0x05BF, 0x05BF),
        (0x05C1, 0x05C2), (0x05C4, 0x05C5), (0x05C7, 0x05C7), (0x0600, 0x0605),
        (0x0610, 0x061A), (0x061C, 0x061C), (0x064B, 0x065F), (0x0670, 0x0670),
        (0x06D6, 0x06DD), (0x06DF, 0x06E4), (0x06E7, 0x06E8), (0x06EA, 0x06ED),
        (0x070F, 0x070F), (0x0711, 0x0711), (0x0730, 0x074A), (0x07A6, 0x07B0),
        (0x07EB, 0x07F3), (0x07FD, 0x07FD), (0x0816, 0x0819), (0x081B, 0x0823),
        (0x0825, 0x0827), (0x0829, 0x082D), (0x0859, 0x085B), (0x0890, 0x0891),
        (0x0897, 0x089F), (0x08CA, 0x0902), (0x093A, 0x093A), (0x093C, 0x093C),
        (0x0941, 0x0948), (0x094D, 0x094D), (0x0951, 0x0957), (0x0962, 0x0963),
        (0x0981, 0x0981), (0x09BC, 0x09BC), (0x09C1, 0x09C4), (0x09CD, 0x09CD),
        (0x09E2, 0x09E3), (0x09FE, 0x09FE), (0x0A01, 0x0A02), (0x0A3C, 0x0A3C),
        (0x0A41, 0x0A42), (0x0A47, 0x0A48), (0x0A4B, 0x0A4D), (0x0A51, 0x0A51),
        (0x0A70, 0x0A71), (0x0A75, 0x0A75), (0x0A81, 0x0A82), (0x0ABC, 0x0ABC),
        (0x0AC1, 0x0AC5), (0x0AC7, 0x0AC8), (0x0ACD, 0x0ACD), (0x0AE2, 0x0AE3),
        (0x0AFA, 0x0AFF), (0x0B01, 0x0B01), (0x0B3C, 0x0B3C), (0x0B3F, 0x0B3F),
        (0x0B41, 0x0B44), (0x0B4D, 0x0B4D), (0x0B55, 0x0B56), (0x0B62, 0x0B63),
        (0x0B82, 0x0B82), (0x0BC0, 0x0BC0), (0x0BCD, 0x0BCD), (0x0C00, 0x0C00),
        (0x0C04, 0x0C04), (0x0C3C, 0x0C3C), (0x0C3E, 0x0C40), (0x0C46, 0x0C48),
        (0x0C4A, 0x0C4D), (0x0C55, 0x0C56), (0x0C62, 0x0C63), (0x0C81, 0x0C81),
        (0x0CBC, 0x0CBC), (0x0CBF, 0x0CBF), (0x0CC6, 0x0CC6), (0x0CCC, 0x0CCD),
        (0x0CE2, 0x0CE3), (0x0D00, 0x0D01), (0x0D3B, 0x0D3C), (0x0D41, 0x0D44),
        (0x0D4D, 0x0D4D), (0x0D62, 0x0D63), (0x0D81, 0x0D81), (0x0DCA, 0x0DCA),
        (0x0DD2, 0x0DD4), (0x0DD6, 0x0DD6), (0x0E31, 0x0E31), (0x0E34, 0x0E3A),
        (0x0E47, 0x0E4E), (0x0EB1, 0x0EB1), (0x0EB4, 0x0EBC), (0x0EC8, 0x0ECE),
        (0x0F18, 0x0F19), (0x0F35, 0x0F35), (0x0F37, 0x0F37), (0x0F39, 0x0F39),
        (0x0F71, 0x0F7E), (0x0F80, 0x0F84), (0x0F86, 0x0F87), (0x0F8D, 0x0F97),
        (0x0F99, 0x0FBC), (0x0FC6, 0x0FC6), (0x102D, 0x1030), (0x1032, 0x1037),
        (0x1039, 0x103A), (0x103D, 0x103E), (0x1058, 0x1059), (0x105E, 0x1060),
        (0x1071, 0x1074), (0x1082, 0x1082), (0x1085, 0x1086), (0x108D, 0x108D),
        (0x109D, 0x109D), (0x1160, 0x11FF), (0x135D, 0x135F), (0x1712, 0x1714),
        (0x1732, 0x1733), (0x1752, 0x1753), (0x1772, 0x1773), (0x17B4, 0x17B5),
        (0x17B7, 0x17BD), (0x17C6, 0x17C6), (0x17C9, 0x17D3), (0x17DD, 0x17DD),
        (0x180B, 0x180F), (0x1885, 0x1886), (0x18A9, 0x18A9), (0x1920, 0x1922),
        (0x1927, 0x1928), (0x1932, 0x1932), (0x1939, 0x193B), (0x1A17, 0x1A18),
        (0x1A1B, 0x1A1B), (0x1A56, 0x1A56), (0x1A58, 0x1A5E), (0x1A60, 0x1A60),
        (0x1A62, 0x1A62), (0x1A65, 0x1A6C), (0x1A73, 0x1A7C), (0x1A7F, 0x1A7F),
        (0x1AB0, 0x1ADD), (0x1AE0, 0x1AEB), (0x1B00, 0x1B03), (0x1B34, 0x1B34),
        (0x1B36, 0x1B3A), (0x1B3C, 0x1B3C), (0x1B42, 0x1B42), (0x1B6B, 0x1B73),
        (0x1B80, 0x1B81), (0x1BA2, 0x1BA5), (0x1BA8, 0x1BA9), (0x1BAB, 0x1BAD),
        (0x1BE6, 0x1BE6), (0x1BE8, 0x1BE9), (0x1BED, 0x1BED), (0x1BEF, 0x1BF1),
        (0x1C2C, 0x1C33), (0x1C36, 0x1C37), (0x1CD0, 0x1CD2), (0x1CD4, 0x1CE0),
        (0x1CE2, 0x1CE8), (0x1CED, 0x1CED), (0x1CF4, 0x1CF4), (0x1CF8, 0x1CF9),
        (0x1DC0, 0x1DFF), (0x200B, 0x200F), (0x202A, 0x202E), (0x2060, 0x2064),
        (0x2066, 0x206F), (0x20D0, 0x20F0), (0x2CEF, 0x2CF1), (0x2D7F, 0x2D7F),
        (0x2DE0, 0x2DFF), (0x302A, 0x302F), (0x3099, 0x309A), (0xA66F, 0xA672),
        (0xA674, 0xA67D), (0xA69E, 0xA69F), (0xA6F0, 0xA6F1), (0xA802, 0xA802),
        (0xA806, 0xA806), (0xA80B, 0xA80B), (0xA825, 0xA826), (0xA82C, 0xA82C),
        (0xA8C4, 0xA8C5), (0xA8E0, 0xA8F1), (0xA8FF, 0xA8FF), (0xA926, 0xA92D),
        (0xA947, 0xA951), (0xA980, 0xA982), (0xA9B3, 0xA9B3), (0xA9B6, 0xA9B9),
        (0xA9BC, 0xA9BD), (0xA9E5, 0xA9E5), (0xAA29, 0xAA2E), (0xAA31, 0xAA32),
        (0xAA35, 0xAA36), (0xAA43, 0xAA43), (0xAA4C, 0xAA4C), (0xAA7C, 0xAA7C),
        (0xAAB0, 0xAAB0), (0xAAB2, 0xAAB4), (0xAAB7, 0xAAB8), (0xAABE, 0xAABF),
        (0xAAC1, 0xAAC1), (0xAAEC, 0xAAED), (0xAAF6, 0xAAF6), (0xABE5, 0xABE5),
        (0xABE8, 0xABE8), (0xABED, 0xABED), (0xD7B0, 0xD7FF), (0xFB1E, 0xFB1E),
        (0xFE00, 0xFE0F), (0xFE20, 0xFE2F), (0xFEFF, 0xFEFF), (0xFFF9, 0xFFFB),
        (0x101FD, 0x101FD), (0x102E0, 0x102E0), (0x10376, 0x1037A), (0x10A01, 0x10A03),
        (0x10A05, 0x10A06), (0x10A0C, 0x10A0F), (0x10A38, 0x10A3A), (0x10A3F, 0x10A3F),
        (0x10AE5, 0x10AE6), (0x10D24, 0x10D27), (0x10D69, 0x10D6D), (0x10EAB, 0x10EAC),
        (0x10EFA, 0x10EFF), (0x10F46, 0x10F50), (0x10F82, 0x10F85), (0x11001, 0x11001),
        (0x11038, 0x11046), (0x11070, 0x11070), (0x11073, 0x11074), (0x1107F, 0x11081),
        (0x110B3, 0x110B6), (0x110B9, 0x110BA), (0x110BD, 0x110BD), (0x110C2, 0x110C2),
        (0x110CD, 0x110CD), (0x11100, 0x11102), (0x11127, 0x1112B), (0x1112D, 0x11134),
        (0x11173, 0x11173), (0x11180, 0x11181), (0x111B6, 0x111BE), (0x111C9, 0x111CC),
        (0x111CF, 0x111CF), (0x1122F, 0x11231), (0x11234, 0x11234), (0x11236, 0x11237),
        (0x1123E, 0x1123E), (0x11241, 0x11241), (0x112DF, 0x112DF), (0x112E3, 0x112EA),
        (0x11300, 0x11301), (0x1133B, 0x1133C), (0x11340, 0x11340), (0x11366, 0x1136C),
        (0x11370, 0x11374), (0x113BB, 0x113C0), (0x113CE, 0x113CE), (0x113D0, 0x113D0),
        (0x113D2, 0x113D2), (0x113E1, 0x113E2), (0x11438, 0x1143F), (0x11442, 0x11444),
        (0x11446, 0x11446), (0x1145E, 0x1145E), (0x114B3, 0x114B8), (0x114BA, 0x114BA),
        (0x114BF, 0x114C0), (0x114C2, 0x114C3), (0x115B2, 0x115B5), (0x115BC, 0x115BD),
        (0x115BF, 0x115C0), (0x115DC, 0x115DD), (0x11633, 0x1163A), (0x1163D, 0x1163D),
        (0x1163F, 0x11640), (0x116AB, 0x116AB), (0x116AD, 0x116AD), (0x116B0, 0x116B5),
        (0x116B7, 0x116B7), (0x1171D, 0x1171D), (0x1171F, 0x1171F), (0x11722, 0x11725),
        (0x11727, 0x1172B), (0x1182F, 0x11837), (0x11839, 0x1183A), (0x1193B, 0x1193C),
        (0x1193E, 0x1193E), (0x11943, 0x11943), (0x119D4, 0x119D7), (0x119DA, 0x119DB),
        (0x119E0, 0x119E0), (0x11A01, 0x11A0A), (0x11A33, 0x11A38), (0x11A3B, 0x11A3E),
        (0x11A47, 0x11A47), (0x11A51, 0x11A56), (0x11A59, 0x11A5B), (0x11A8A, 0x11A96),
        (0x11A98, 0x11A99), (0x11B60, 0x11B60), (0x11B62, 0x11B64), (0x11B66, 0x11B66),
        (0x11C30, 0x11C36), (0x11C38, 0x11C3D), (0x11C3F, 0x11C3F), (0x11C92, 0x11CA7),
        (0x11CAA, 0x11CB0), (0x11CB2, 0x11CB3), (0x11CB5, 0x11CB6), (0x11D31, 0x11D36),
        (0x11D3A, 0x11D3A), (0x11D3C, 0x11D3D), (0x11D3F, 0x11D45), (0x11D47, 0x11D47),
        (0x11D90, 0x11D91), (0x11D95, 0x11D95), (0x11D97, 0x11D97), (0x11EF3, 0x11EF4),
        (0x11F00, 0x11F01), (0x11F36, 0x11F3A), (0x11F40, 0x11F40), (0x11F42, 0x11F42),
        (0x11F5A, 0x11F5A), (0x13430, 0x13440), (0x13447, 0x13455), (0x1611E, 0x16129),
        (0x1612D, 0x1612F), (0x16AF0, 0x16AF4), (0x16B30, 0x16B36), (0x16F4F, 0x16F4F),
        (0x16F8F, 0x16F92), (0x16FE4, 0x16FE4), (0x1BC9D, 0x1BC9E), (0x1BCA0, 0x1BCA3),
        (0x1CF00, 0x1CF2D), (0x1CF30, 0x1CF46), (0x1D167, 0x1D169), (0x1D173, 0x1D182),
        (0x1D185, 0x1D18B), (0x1D1AA, 0x1D1AD), (0x1D242, 0x1D244), (0x1DA00, 0x1DA36),
        (0x1DA3B, 0x1DA6C), (0x1DA75, 0x1DA75), (0x1DA84, 0x1DA84), (0x1DA9B, 0x1DA9F),
        (0x1DAA1, 0x1DAAF), (0x1E000, 0x1E006), (0x1E008, 0x1E018), (0x1E01B, 0x1E021),
        (0x1E023, 0x1E024), (0x1E026, 0x1E02A), (0x1E08F, 0x1E08F), (0x1E130, 0x1E136),
        (0x1E2AE, 0x1E2AE), (0x1E2EC, 0x1E2EF), (0x1E4EC, 0x1E4EF), (0x1E5EE, 0x1E5EF),
        (0x1E6E3, 0x1E6E3), (0x1E6E6, 0x1E6E6), (0x1E6EE, 0x1E6EF), (0x1E6F5, 0x1E6F5),
        (0x1E8D0, 0x1E8D6), (0x1E944, 0x1E94A), (0xE0001, 0xE0001), (0xE0020, 0xE007F),
        (0xE0100, 0xE01EF),
    ];
    // Unicode 17.0 East Asian W/F or Emoji_Presentation, minus ZERO_WIDTH.
    // Adjacent ranges are merged; ambiguous-width symbols stay one column wide.
    #[rustfmt::skip]
    const WIDE: &[(u32, u32)] = &[
        (0x1100, 0x115F), (0x231A, 0x231B), (0x2329, 0x232A), (0x23E9, 0x23EC),
        (0x23F0, 0x23F0), (0x23F3, 0x23F3), (0x25FD, 0x25FE), (0x2614, 0x2615),
        (0x2630, 0x2637), (0x2648, 0x2653), (0x267F, 0x267F), (0x268A, 0x268F),
        (0x2693, 0x2693), (0x26A1, 0x26A1), (0x26AA, 0x26AB), (0x26BD, 0x26BE),
        (0x26C4, 0x26C5), (0x26CE, 0x26CE), (0x26D4, 0x26D4), (0x26EA, 0x26EA),
        (0x26F2, 0x26F3), (0x26F5, 0x26F5), (0x26FA, 0x26FA), (0x26FD, 0x26FD),
        (0x2705, 0x2705), (0x270A, 0x270B), (0x2728, 0x2728), (0x274C, 0x274C),
        (0x274E, 0x274E), (0x2753, 0x2755), (0x2757, 0x2757), (0x2795, 0x2797),
        (0x27B0, 0x27B0), (0x27BF, 0x27BF), (0x2B1B, 0x2B1C), (0x2B50, 0x2B50),
        (0x2B55, 0x2B55), (0x2E80, 0x2E99), (0x2E9B, 0x2EF3), (0x2F00, 0x2FD5),
        (0x2FF0, 0x3029), (0x3030, 0x303E), (0x3041, 0x3096), (0x309B, 0x30FF),
        (0x3105, 0x312F), (0x3131, 0x318E), (0x3190, 0x31E5), (0x31EF, 0x321E),
        (0x3220, 0x3247), (0x3250, 0xA48C), (0xA490, 0xA4C6), (0xA960, 0xA97C),
        (0xAC00, 0xD7A3), (0xF900, 0xFAFF), (0xFE10, 0xFE19), (0xFE30, 0xFE52),
        (0xFE54, 0xFE66), (0xFE68, 0xFE6B), (0xFF01, 0xFF60), (0xFFE0, 0xFFE6),
        (0x16FE0, 0x16FE3), (0x16FF0, 0x16FF6), (0x17000, 0x18CD5), (0x18CFF, 0x18D1E),
        (0x18D80, 0x18DF2), (0x1AFF0, 0x1AFF3), (0x1AFF5, 0x1AFFB), (0x1AFFD, 0x1AFFE),
        (0x1B000, 0x1B122), (0x1B132, 0x1B132), (0x1B150, 0x1B152), (0x1B155, 0x1B155),
        (0x1B164, 0x1B167), (0x1B170, 0x1B2FB), (0x1D300, 0x1D356), (0x1D360, 0x1D376),
        (0x1F004, 0x1F004), (0x1F0CF, 0x1F0CF), (0x1F18E, 0x1F18E), (0x1F191, 0x1F19A),
        (0x1F1E6, 0x1F202), (0x1F210, 0x1F23B), (0x1F240, 0x1F248), (0x1F250, 0x1F251),
        (0x1F260, 0x1F265), (0x1F300, 0x1F320), (0x1F32D, 0x1F335), (0x1F337, 0x1F37C),
        (0x1F37E, 0x1F393), (0x1F3A0, 0x1F3CA), (0x1F3CF, 0x1F3D3), (0x1F3E0, 0x1F3F0),
        (0x1F3F4, 0x1F3F4), (0x1F3F8, 0x1F43E), (0x1F440, 0x1F440), (0x1F442, 0x1F4FC),
        (0x1F4FF, 0x1F53D), (0x1F54B, 0x1F54E), (0x1F550, 0x1F567), (0x1F57A, 0x1F57A),
        (0x1F595, 0x1F596), (0x1F5A4, 0x1F5A4), (0x1F5FB, 0x1F64F), (0x1F680, 0x1F6C5),
        (0x1F6CC, 0x1F6CC), (0x1F6D0, 0x1F6D2), (0x1F6D5, 0x1F6D8), (0x1F6DC, 0x1F6DF),
        (0x1F6EB, 0x1F6EC), (0x1F6F4, 0x1F6FC), (0x1F7E0, 0x1F7EB), (0x1F7F0, 0x1F7F0),
        (0x1F90C, 0x1F93A), (0x1F93C, 0x1F945), (0x1F947, 0x1F9FF), (0x1FA70, 0x1FA7C),
        (0x1FA80, 0x1FA8A), (0x1FA8E, 0x1FAC6), (0x1FAC8, 0x1FAC8), (0x1FACD, 0x1FADC),
        (0x1FADF, 0x1FAEA), (0x1FAEF, 0x1FAF8), (0x20000, 0x2FFFD), (0x30000, 0x3FFFD),
    ];
    let mut joined = false;
    s.chars()
        .map(|c| {
            let follows_joiner = std::mem::replace(&mut joined, c == '\u{200D}');
            let cp = u32::from(c);
            let in_ranges = |ranges: &[(u32, u32)]| {
                let i = ranges.partition_point(|&(_, end)| end < cp);
                ranges.get(i).is_some_and(|&(start, _)| start <= cp)
            };
            if follows_joiner || c.is_control() || in_ranges(ZERO_WIDTH) {
                0
            } else {
                1 + usize::from(in_ranges(WIDE))
            }
        })
        .sum()
}

fn monospace_table(alignments: &[Alignment], events: &mut Parser<'_>) -> String {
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
                let text = std::mem::take(&mut cell);
                if let Some(width) = widths.get_mut(row.len()) {
                    let columns = display_width(&text);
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
    table
}

fn render_message(from: &str, body: &str) -> (String, Vec<MessageEntity>) {
    let mut out = Markdown::default();
    out.styled(&format!("Cito · {from}"), EntityKind::Bold);
    out.append("\n\n");
    let options = Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_MATH;
    let mut events = Parser::new_ext(body, options);
    while let Some(event) = events.next() {
        match event {
            MdEvent::Start(Tag::Table(alignments)) => {
                out.separate(2);
                out.styled(
                    &monospace_table(&alignments, &mut events),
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
    }
    (out.text, exclusive_entities(out.entities))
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
fn send_message(
    config: &Value,
    chat: &str,
    text: &str,
    entities: &[MessageEntity],
    budget: Duration,
    state: Option<&Arc<Mutex<OutboundState>>>,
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
                retryable: true,
                effect_unknown: false,
                retry_after: Some(cooldown.unwrap_or(1)),
            });
        }
    }
    let plain_body = || json!({"chat_id":chat,"text":text});
    let mut body = plain_body();
    if !entities.is_empty() {
        body["entities"] = Value::Array(entities.iter().map(MessageEntity::wire).collect());
    }
    let remaining = budget.saturating_sub(started.elapsed());
    let mut result = if remaining.is_zero() {
        Err(ApiFailure {
            message: "Telegram sendMessage deadline exceeded before send".into(),
            status: None,
            retryable: true,
            effect_unknown: false,
            retry_after: None,
        })
    } else {
        api_with_timeout(config, "sendMessage", body, remaining)
    };
    if !entities.is_empty()
        && result
            .as_ref()
            .is_err_and(|error| error.status == Some(400) && !unstarted_chat_error(error))
    {
        // Telegram rejected this request without sending it. Keep the same destination slot.
        let body = plain_body();
        let remaining = budget.saturating_sub(started.elapsed());
        if !remaining.is_zero() {
            result = api_with_timeout(config, "sendMessage", body, remaining);
        }
    }
    if let Some((state, key)) = destination {
        if let Ok(mut s) = state.lock() {
            if let Some(wait) = result.as_ref().err().and_then(|e| e.retry_after) {
                s.record_cooldown(&key.0, chat, wait);
            }
            s.in_flight.remove(&key);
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
        send_message(config, chat, text, &[], control_budget(deadline)?, state)?;
    }
    Ok(())
}
fn unstarted_chat_error(error: &ApiFailure) -> bool {
    if !matches!(error.status, Some(400 | 403)) {
        return false;
    }
    let lower = error.message.to_ascii_lowercase();
    [
        "chat not found",
        "can't initiate",
        "blocked by the user",
        "user is deactivated",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}
fn try_emit(v: &Value) -> io::Result<()> {
    let out = stdout();
    let mut lock = out.lock();
    writeln!(lock, "{v}")?;
    lock.flush()?;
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
    let attempt_spent = req["attempt_spent"].as_bool() == Some(true);
    let bot_id = bot_identity(config);
    let chat_opt = str_at(&req["config"], "chatId").map(str::to_owned);
    let mut pending = None;
    let claim_until = req["claim_until_ms"].as_u64();
    let budget_ms = || {
        claim_until
            .unwrap_or_default()
            .saturating_sub(now_ms())
            .saturating_sub(500)
    };
    let lock_deadline = || Instant::now() + Duration::from_millis(budget_ms().min(250));
    let result = (|| -> std::result::Result<(), ApiFailure> {
        let chat = chat_opt.as_deref().ok_or("Chat ID is required")?;
        if claim_until.is_none() {
            return Err("Delivery reservation deadline is required".into());
        }
        let signal = &req["signal"];
        let from = format_sender(&signal["from"], SenderLayout::Current);
        let message = signal["message"].as_str().unwrap_or("");
        let signal_id = signal["signal_id"].as_str().unwrap_or("");
        let bot = bot_id.as_deref().unwrap_or("");
        let fingerprint = || render_fingerprint(bot, chat, signal_id, &from, message);
        let unknown = |message: &str| ApiFailure {
            effect_unknown: true,
            ..ApiFailure::from(message)
        };
        let reconcile = |journal: &RenderJournal, fingerprint, ids: &mut Vec<String>| {
            if let Some(index) = journal
                .entries
                .iter()
                .position(|e| e.fingerprint == fingerprint)
            {
                let entry = &journal.entries[index];
                if !entry.matches(fingerprint, ids) {
                    return Err(unknown("Telegram multipart checkpoint IDs do not match"));
                }
                if entry.sent_ids.len() > ids.len() {
                    ids.clone_from(&entry.sent_ids);
                }
                if entry.sending_chunk.is_some_and(|c| c >= ids.len()) {
                    // A replay warning is not settlement; keep the fence until ack.
                    return Err(unknown(
                        "Telegram multipart chunk outcome was not checkpointed",
                    ));
                }
                return Ok(Some(index));
            }
            if journal.evicted.iter().any(|(fp, _)| *fp == fingerprint)
                || (journal.overflow && (attempt_spent || !ids.is_empty()))
            {
                return Err(unknown(
                    "Telegram multipart checkpoint was evicted from completed history",
                ));
            }
            Ok(None)
        };
        if let Some(state) = state.filter(|_| attempt_spent || !ids.is_empty()) {
            let fingerprint = fingerprint();
            let matched = with_pending_multipart(state, lock_deadline(), |journal| {
                Ok((reconcile(journal, fingerprint, &mut ids), false))
            })??;
            if matched.is_some() && !ids.is_empty() {
                pending = Some((state, fingerprint));
            }
        }
        let rendered = ids.is_empty() || pending.is_some();
        let (rendered_text, rendered_entities) = if rendered {
            render_message(&from, message)
        } else {
            // Existing IDs without a pending entry use the pre-rendering header and layout.
            let from = format_sender(&signal["from"], SenderLayout::Legacy);
            (format!("Cito · {from}\n\n{message}"), Vec::new())
        };
        let chunks = if rendered {
            let rendered_chunks: Vec<_> =
                message_chunks(&rendered_text, &rendered_entities).collect();
            if ids.is_empty() && rendered_chunks.len() > 1 {
                let admission_failure = |message: String| ApiFailure {
                    retryable: true,
                    ..ApiFailure::from(message)
                };
                let state = state.ok_or_else(|| {
                    admission_failure("Telegram multipart store unavailable".into())
                })?;
                let fingerprint = fingerprint();
                with_pending_multipart(state, lock_deadline(), |journal| {
                    // Reconcile even aged checkpoints before pruning for a new fingerprint.
                    match reconcile(journal, fingerprint, &mut ids) {
                        Ok(Some(index)) => {
                            let reserve_chunk_zero = ids.is_empty();
                            if reserve_chunk_zero {
                                // The send loop assumes chunk zero is already reserved.
                                let entry = &mut journal.entries[index];
                                entry.updated_ms = now_ms();
                                entry.sending_chunk = Some(0);
                            }
                            return Ok((Ok(()), reserve_chunk_zero));
                        }
                        Err(error) => return Ok((Err(error), false)),
                        Ok(None) => {}
                    }
                    let now = now_ms();
                    let expired = |e: &PendingMultipart| {
                        // An unresolved send is not settled by the passage of time.
                        e.sending_chunk.is_none()
                            && now.saturating_sub(e.updated_ms) > MULTIPART_TTL_MS
                    };
                    // Count the rows that will survive pruning without mutating on rejection.
                    let active = journal
                        .entries
                        .iter()
                        .filter(|e| !e.completed && !expired(e));
                    if active.count() >= MULTIPART_MAX_ACTIVE {
                        return Err("Telegram multipart store is full".into());
                    }
                    journal.retain_with_provenance(|e| !expired(e));
                    journal.trim_completed(MULTIPART_MAX_COMPLETED - 1);
                    journal.entries.push(PendingMultipart {
                        fingerprint,
                        bot_id: bot.to_owned(),
                        chat_id: chat.to_owned(),
                        signal_id: signal_id.to_owned(),
                        sent_ids: Vec::new(),
                        completed: false,
                        updated_ms: now,
                        sending_chunk: Some(0),
                    });
                    Ok((Ok(()), true))
                })
                .map_err(admission_failure)??;
                pending = Some((state, fingerprint));
            }
            rendered_chunks
        } else {
            plain_chunks(&rendered_text)
                .map(|chunk| (chunk, Vec::new()))
                .collect()
        };
        let checkpoint = |ids: &[String], completed, sending_chunk| {
            let Some((state, fingerprint)) = pending else {
                return Ok(());
            };
            with_pending_multipart(state, lock_deadline(), |journal| {
                let entries = &mut journal.entries;
                let index = entries
                    .iter()
                    .position(|e| e.matches(fingerprint, ids))
                    .ok_or("Telegram multipart reservation disappeared before checkpoint")?;
                let entry = &mut entries[index];
                if entry.completed
                    && completed
                    && entry.sent_ids == ids
                    && entry.sending_chunk.is_none()
                    && !entry.chat_id.is_empty()
                {
                    return Ok(((), false));
                }
                if entry.chat_id.is_empty() {
                    // Legacy rows did not store the acknowledgment scope.
                    entry.bot_id = bot.to_owned();
                    entry.chat_id = chat.to_owned();
                    entry.signal_id = signal_id.to_owned();
                }
                entry.sent_ids = ids.to_vec();
                entry.completed = completed;
                entry.updated_ms = now_ms();
                entry.sending_chunk = sending_chunk;
                if completed {
                    entries[index..].rotate_left(1);
                    journal.trim_completed(MULTIPART_MAX_COMPLETED);
                }
                Ok(((), true))
            })
        };
        let total_chunks = chunks.len();
        for (idx, (text, entities)) in chunks.into_iter().enumerate().skip(ids.len()) {
            if budget_ms() == 0 {
                return Err(ApiFailure {
                    message: "Delivery reservation expired before send".into(),
                    status: None,
                    retryable: true,
                    effect_unknown: false,
                    retry_after: None,
                });
            }
            if idx != 0 {
                // Also catches the journal up if the Hub already has a longer prefix.
                checkpoint(&ids, false, Some(idx)).map_err(|message| ApiFailure {
                    retryable: true,
                    ..ApiFailure::from(message)
                })?;
            }
            let r = match send_message(
                config,
                chat,
                text,
                &entities,
                Duration::from_millis(budget_ms().min(25_000)),
                state,
            ) {
                Ok(r) => r,
                Err(mut e) => {
                    if !e.effect_unknown {
                        let _ = checkpoint(&ids, false, None);
                    }
                    if unstarted_chat_error(&e) {
                        let target = state
                            .zip(bot_id.as_deref())
                            .and_then(|(state, bot)| {
                                state
                                    .lock()
                                    .ok()?
                                    .bot_username(bot)
                                    .map(|name| format!("@{name}"))
                            })
                            .unwrap_or_else(|| "the bot".into());
                        e.message.push_str(&format!(" Delivery unverified: send /start to {target} or click Send Test to verify delivery."));
                    }
                    return Err(e);
                }
            };
            ids.push(r);
            if idx + 1 < total_chunks {
                let saved = checkpoint(&ids, false, None);
                // Report the accepted ID even if its local checkpoint failed.
                let progress = json!({"op":"delivered","delivery_id":req["delivery_id"],"progress":true,"external_msg_ids":ids});
                let emitted = emit_frame(&progress);
                saved?;
                emitted.map_err(|e| format!("Telegram multipart progress frame: {e}"))?;
            }
        }
        // Also completes an active checkpoint when the Hub already has all IDs.
        if let Err(err) = checkpoint(&ids, true, None) {
            // Leave the pre-send marker intact even if the terminal error is emitted.
            return Err(ApiFailure {
                message: format!("Telegram multipart completion checkpoint failed: {err}"),
                status: None,
                retryable: false,
                effect_unknown: true,
                retry_after: None,
            });
        }
        Ok(())
    })();
    let (ok, retryable, effect_unknown, error, retry_after) = match result {
        Ok(()) => (true, false, false, None, None),
        Err(e) => (
            false,
            e.retryable,
            e.effect_unknown,
            Some(e.message),
            e.retry_after,
        ),
    };
    let frame = json!({"op":"delivered","delivery_id":req["delivery_id"],"ok":ok,"retryable":retryable,"effect_unknown":effect_unknown,"external_msg_id":ids.last(),"external_msg_ids":ids,"error":error,"retry_after":retry_after});
    if !ok && !effect_unknown && ids.is_empty() {
        if let Some((state, fingerprint)) = pending {
            if let Err(error) = with_pending_multipart(state, lock_deadline(), |journal| {
                let entries = &mut journal.entries;
                let before = entries.len();
                entries.retain(|e| e.fingerprint != fingerprint || !e.sent_ids.is_empty());
                Ok(((), entries.len() != before))
            }) {
                eprintln!("Telegram multipart retirement: {error}");
            }
        }
    }
    // Writing a terminal frame does not confirm that the Hub committed it.
    let _ = emit_frame(&frame);
    frame
}
fn retire_acked(batch: &[OutboundRequest], state: &Mutex<OutboundState>) -> Result<()> {
    let path = match &state
        .lock()
        .map_err(|_| "Outbound state unavailable")?
        .multipart
    {
        MultipartStore::File(path) => Some(path.clone()),
        MultipartStore::Memory(_) => None,
        MultipartStore::MissingEnv => return Ok(()),
    };
    if path.is_some_and(|path| !path.exists()) {
        return Ok(());
    }

    #[derive(Default)]
    struct AckIds {
        signals: HashSet<String>,
        messages: HashSet<String>,
    }

    let mut destinations: HashMap<String, HashMap<Option<&str>, AckIds>> = HashMap::new();
    for (config, req) in batch {
        let Some(bot_id) = bot_identity(config) else {
            continue;
        };
        let chat = str_at(&req["user_config"], "chatId");
        let ids = |key: &str| req[key].as_array().into_iter().flatten().filter_map(id);
        let ack = destinations
            .entry(bot_id)
            .or_default()
            .entry(chat)
            .or_default();
        ack.signals.extend(ids("signal_ids"));
        ack.messages.extend(ids("external_msg_ids"));
    }
    if destinations.is_empty() {
        return Ok(());
    }
    with_pending_multipart(
        state,
        Instant::now() + Duration::from_millis(250),
        |journal| {
            let entries = &mut journal.entries;
            let before = entries.len();
            entries.retain(|e| {
                !destinations.get(&e.bot_id).is_some_and(|chats| {
                    [Some(e.chat_id.as_str()), None]
                        .into_iter()
                        .filter_map(|chat| chats.get(&chat))
                        .any(|ack| {
                            (!e.signal_id.is_empty() && ack.signals.contains(&e.signal_id))
                                || e.sent_ids.iter().any(|id| ack.messages.contains(id))
                        })
                })
            });
            Ok(((), entries.len() != before))
        },
    )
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
        let username = str_at(&me, "username").ok_or("Bot username is unavailable")?;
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
            format!("Sent test message to chat {chat}")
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
            json!({"op":"rpc_result","req_id":req["req_id"],"ok":false,"error":error,"effect_unknown":e.effect_unknown,"retry_after":e.retry_after})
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
    fn rpc_sends_test_message_copy() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let config = super::tests::mock_config(&listener);
        std::thread::scope(|threads| {
            let worker = threads.spawn(|| {
                let (stream, _) = super::tests::mock_method(&listener, "getMe");
                super::tests::mock_reply(
                    stream,
                    "200 OK",
                    json!({"ok":true,"result":{"username":"sample_bot"}}),
                );
                let (stream, body) = super::tests::mock_method(&listener, "sendMessage");
                assert_eq!(body["text"], "Cito test message for @alice");
                super::tests::mock_reply(
                    stream,
                    "200 OK",
                    json!({"ok":true,"result":{"message_id":42}}),
                );
            });
            let reply = rpc(
                &config,
                &json!({"op":"test","user":"@alice","user_config":{"chatId":"123"}}),
                None,
            );
            worker.join().unwrap();
            assert_eq!(reply["ok"], true, "{reply}");
        });
    }
}

struct Pending {
    cursor: u64,
    key: Option<String>,
    done: bool,
}
type OutboundRequest = (Value, Value);
const OUTBOUND_QUEUE_CAPACITY: usize = 64;

fn ack_batch(
    first: OutboundRequest,
    rx: &mpsc::Receiver<OutboundRequest>,
    next: &mut Option<OutboundRequest>,
) -> Vec<OutboundRequest> {
    let mut batch = vec![first];
    while batch.len() < OUTBOUND_QUEUE_CAPACITY {
        let Ok(request) = rx.try_recv() else {
            break;
        };
        if request.1["op"] != "on_acked" {
            // Do not reorder an acknowledgment across a delivery.
            *next = Some(request);
            break;
        }
        batch.push(request);
    }
    batch
}

struct Outbound {
    deliveries: mpsc::SyncSender<OutboundRequest>,
    control: mpsc::SyncSender<OutboundRequest>,
    state: Arc<Mutex<OutboundState>>,
}
impl Outbound {
    fn new(state: OutboundState) -> Self {
        Self::with_emit(state, try_emit)
    }

    fn with_emit(
        state: OutboundState,
        emit_frame: impl FnMut(&Value) -> io::Result<()> + Clone + Send + 'static,
    ) -> Self {
        let state = Arc::new(Mutex::new(state));
        fn worker(
            state: Arc<Mutex<OutboundState>>,
            mut emit_frame: impl FnMut(&Value) -> io::Result<()> + Send + 'static,
        ) -> mpsc::SyncSender<OutboundRequest> {
            let (tx, rx) = mpsc::sync_channel::<OutboundRequest>(OUTBOUND_QUEUE_CAPACITY);
            std::thread::spawn(move || {
                let mut next = None;
                while let Some((config, request)) = next.take().or_else(|| rx.recv().ok()) {
                    match str_at(&request, "op").unwrap_or("") {
                        "deliver" => {
                            delivery_with_emit(&config, &request, Some(&state), &mut emit_frame);
                        }
                        "on_acked" => {
                            let batch = ack_batch((config, request), &rx, &mut next);
                            if let Err(error) = retire_acked(&batch, &state) {
                                eprintln!("Telegram multipart acknowledgment: {error}");
                            }
                        }
                        "_send" => {
                            if let Err(error) = send(
                                &config,
                                str_at(&request, "chat").unwrap_or(""),
                                str_at(&request, "text").unwrap_or(""),
                                request["control_deadline_ms"].as_u64().unwrap_or(0),
                                Some(&state),
                            ) {
                                eprintln!("Telegram confirmation: {error}");
                            }
                        }
                        _ => {
                            let _ = emit_frame(&rpc(&config, &request, Some(&state)));
                        }
                    }
                }
            });
            tx
        }
        Self {
            deliveries: worker(Arc::clone(&state), emit_frame.clone()),
            control: worker(Arc::clone(&state), emit_frame),
            state,
        }
    }
    fn submit(&self, config: &Value, mut request: Value) {
        if request["op"] == "on_acked" {
            let _ = self.deliveries.try_send((config.clone(), request));
            return;
        }
        // Resumes may already be complete; only send_message applies cooldown to them.
        if request["op"] == "deliver"
            && request["attempt_spent"].as_bool() != Some(true)
            && !request["already_sent_ids"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|v| id(v).is_some()))
        {
            if let (Some(bot), Some(chat)) =
                (bot_identity(config), str_at(&request["config"], "chatId"))
            {
                if let Some(wait_secs) = self
                    .state
                    .lock()
                    .ok()
                    .and_then(|mut s| s.remaining_cooldown(&bot, chat))
                {
                    let ids: Vec<String> = request["already_sent_ids"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(id)
                        .collect();
                    emit(&json!({
                        "op":"delivered",
                        "delivery_id":request["delivery_id"],
                        "ok":false,
                        "retryable":true,
                        "effect_unknown":false,
                        "external_msg_id":ids.last(),
                        "external_msg_ids":ids,
                        "error":"Telegram sendMessage rate limited; waiting for retry_after cooldown",
                        "retry_after":wait_secs
                    }));
                    return;
                }
            }
        }
        request["control_deadline_ms"] = json!(now_ms() + 8000);
        let tx = if request["op"] == "deliver" {
            &self.deliveries
        } else {
            &self.control
        };
        if tx.try_send((config.clone(), request.clone())).is_err() {
            if request["op"] == "deliver" {
                emit(
                    &json!({"op":"delivered","delivery_id":request["delivery_id"],"ok":false,"retryable":true,"effect_unknown":false,"error":"Outbound queue is full"}),
                );
            } else if request["op"] != "_send" {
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
    pending: VecDeque<Pending>,
    reply_chats: HashMap<String, String>,
    pair_chats: HashMap<String, (String, String)>,
}
impl Runtime {
    fn can_poll(&self) -> bool {
        self.inbound_mode != "outbound_only"
            && self.pending.is_empty()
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
        while self.pending.front().map(|p| p.done).unwrap_or(false) {
            if let Some(p) = self.pending.pop_front() {
                cursor = cursor.max(p.cursor);
            }
        }
        if cursor > self.cursor || rollover {
            self.cursor = cursor;
            let mut frame = json!({"op":"cursor_save","cursor":cursor.to_string(),"last_update_ms":self.last_update_ms});
            if rollover {
                frame["rollover"] = json!(true);
            }
            emit(&frame);
        }
    }
    fn done(&mut self, key: &str) {
        for p in &mut self.pending {
            if p.key.as_deref() == Some(key) {
                p.done = true;
            }
        }
        self.save();
    }
    fn updates(&mut self, updates: Value, rollover_probe: bool) {
        let Some(mut updates) = updates.as_array().cloned() else {
            return;
        };
        updates.sort_by_key(|u| u["update_id"].as_u64().unwrap_or(0));
        let max_id = updates.iter().filter_map(|u| u["update_id"].as_u64()).max();
        let rollover = rollover_probe
            && self.cursor > 0
            && self.pending.is_empty()
            && max_id.is_some_and(|m| m < self.cursor)
            && updates.iter().any(|u| {
                let date = u["message"]["date"]
                    .as_u64()
                    .unwrap_or(0)
                    .saturating_mul(1000);
                date > self.last_update_ms
            });
        if rollover {
            // Telegram resets update_id after ~1 week of inactivity.
            self.cursor = 0;
            self.reply_chats.clear();
            self.pair_chats.clear();
            self.last_update_ms = updates
                .iter()
                .filter_map(|u| u["message"]["date"].as_u64())
                .map(|date| date.saturating_mul(1000).min(now_ms()))
                .max()
                .unwrap_or_else(now_ms);
            // Reset the Hub deduplication floor before any reply from this batch.
            self.save_with_rollover(true);
        }
        for u in updates {
            let Some(n) = u["update_id"].as_u64() else {
                eprintln!("Ignoring update without update_id");
                continue;
            };
            let Some(next) = n.checked_add(1) else {
                eprintln!("Ignoring update with overflowing update_id");
                continue;
            };
            if n < self.cursor || self.pending.iter().any(|p| p.cursor == next) {
                continue;
            }
            let date = u["message"]["date"]
                .as_u64()
                .unwrap_or(0)
                .saturating_mul(1000);
            self.last_update_ms = self.last_update_ms.max(if date == 0 {
                now_ms()
            } else {
                date.min(now_ms())
            });
            self.pending.push_back(Pending {
                cursor: next,
                key: None,
                done: true,
            });
            let result = self.update(&u, n);
            match result {
                Ok(Some(key)) => {
                    if let Some(p) = self.pending.back_mut() {
                        p.key = Some(key);
                        p.done = false;
                    }
                }
                Ok(None) => {}
                Err(e) => eprintln!("Telegram update {n}: {e}"),
            }
        }
        self.save();
    }
    fn update(&mut self, u: &Value, n: u64) -> Result<Option<String>> {
        let m = &u["message"];
        let (Some(chat), Some(user)) = (id(&m["chat"]["id"]), id(&m["from"]["id"])) else {
            return Ok(None);
        };
        if m["chat"]["type"] != "private" || chat != user {
            return Ok(None);
        }
        let text_field = str_at(m, "text");
        let caption_field = str_at(m, "caption");
        let mut words = text_field.unwrap_or_default().split_whitespace();
        let first = words.next().unwrap_or_default();
        if first.split('@').next() == Some("/start") {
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
        if let Some(body) = text_field.or(caption_field) {
            let key = n.to_string();
            self.reply_chats.insert(key.clone(), chat.clone());
            emit(
                &json!({"op":"inbound_reply","update_id":key,"external_chat_id":chat,"external_user_id":user,"reply_to_external_msg_id":id(&m["reply_to_message"]["message_id"]),"text":body}),
            );
            return Ok(Some(key));
        }
        if [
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
            self.outbound.submit(
                &self.config,
                json!({"op":"_send","chat":chat,"text":"Reply failed: Attachments without text are not supported; send a text message or add a caption."}),
            );
        }
        Ok(None)
    }
    fn request(&mut self, r: Value) -> bool {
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
                } else if let Some(cursor) = id(&r["cursor"]).and_then(|s| s.parse().ok()) {
                    let update_ms = r["cursor_last_update_ms"].as_u64();
                    if cursor >= self.cursor
                        && update_ms.is_none_or(|seen| seen >= self.last_update_ms)
                    {
                        self.cursor = cursor;
                        self.last_update_ms = update_ms.unwrap_or(self.last_update_ms);
                    }
                }
                if token_changed || old_mode != self.inbound_mode {
                    self.pending.clear();
                    self.reply_chats.clear();
                    self.pair_chats.clear();
                }
            }
            "format_pair" | "test" | "deliver" | "on_acked" => {
                self.outbound.submit(&self.config, r)
            }
            "reply_ack" => {
                if let Some(key) = id(&r["update_id"]) {
                    if let Some(chat) = self.reply_chats.remove(&key) {
                        if r["ok"] != true && r["duplicate"] != true {
                            let text = format!(
                                "Reply failed: {}",
                                str_at(&r, "error").unwrap_or("Target unavailable")
                            );
                            self.outbound.submit(
                                &self.config,
                                json!({"op":"_send","chat":chat,"text":text}),
                            );
                        }
                        self.done(&key);
                    }
                }
            }
            "pair_ack" => {
                if let Some(code) = str_at(&r, "code") {
                    if let Some((chat, key)) = self.pair_chats.remove(code) {
                        if r["duplicate"] != true {
                            let text = if r["ok"] == true {
                                let owner = str_at(&r, "owner_user")
                                    .map(|u| u.trim_start_matches('@'))
                                    .filter(|u| !u.is_empty())
                                    .unwrap_or("user");
                                format!("Paired with Cito as @{owner}")
                            } else {
                                format!(
                                    "Pairing failed: {}",
                                    str_at(&r, "error").unwrap_or("Invalid or expired code")
                                )
                            };
                            self.outbound.submit(
                                &self.config,
                                json!({"op":"_send","chat":chat,"text":text}),
                            );
                        }
                        self.done(&key);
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
            Duration::from_millis(delay + jitter_ms.min(499))
                .max(Duration::from_secs(error.retry_after.unwrap_or(0))),
        )
    }
    fn succeeded(&mut self) {
        self.failures = 0;
    }
}

enum Event {
    Request(Value),
    Poll(u64, bool, std::result::Result<Value, ApiFailure>),
    ServiceLabel(Value, Option<String>),
}
pub fn main() {
    let (tx, rx) = mpsc::channel::<Event>();
    stdin_events(tx.clone(), Event::Request);
    let mut runtime = Runtime {
        outbound: Outbound::new(render_journal_path().map_or_else(
            || OutboundState {
                multipart: MultipartStore::MissingEnv,
                ..OutboundState::default()
            },
            |path| OutboundState::with_render_journal(Some(path)),
        )),
        config: json!({}),
        inbound_mode: "primary".into(),
        cursor: 0,
        last_update_ms: 0,
        pending: VecDeque::new(),
        reply_chats: HashMap::new(),
        pair_chats: HashMap::new(),
    };
    let mut polling = false;
    let mut backoff = PollBackoff::default();
    let mut next_poll = std::time::Instant::now();
    let mut healthy_reported = false;
    let mut paused = false;
    let mut poll_generation = 0u64;
    let mut label_emitted = false;
    let mut label_pending = false;
    let mut label_requested = false;
    loop {
        let can_poll = !polling && !paused && runtime.can_poll();
        let event = if can_poll {
            match rx.recv_timeout(next_poll.saturating_duration_since(std::time::Instant::now())) {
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
            Some(Event::Request(req)) => {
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
                    label_requested = str_at(&runtime.config, "botToken").is_some()
                        && (!label_emitted || runtime.inbound_mode == "outbound_only");
                }
            }
            Some(Event::ServiceLabel(config, label)) => {
                label_pending = false;
                if config == runtime.config {
                    if let Some(label) = label {
                        let username = label.trim_start_matches('@').to_owned();
                        let switched = bot_identity(&config).is_some_and(|bot| {
                            runtime.outbound.state.lock().is_ok_and(|mut state| {
                                state.set_bot_username(bot, username.clone())
                            })
                        });
                        let mut health =
                            json!({"op":"health","service_label":label,"bot_username":username});
                        if switched {
                            health["delivery_unverified"] = json!(true);
                        }
                        // Credential lookup cannot prove that inbound polling is healthy.
                        if runtime.inbound_mode == "outbound_only" {
                            health["error"] = Value::Null;
                        }
                        emit(&health);
                        label_emitted = true;
                        label_requested = false;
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
                                "Inbound polling conflict: this bot is active on another Hub or webhook. Outbound alerts still work; switch to Outbound-Only or use a dedicated bot token."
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
        if label_requested && !label_pending {
            label_requested = false;
            label_pending = true;
            let config = runtime.config.clone();
            let tx = tx.clone();
            std::thread::spawn(move || {
                let label = api_with_timeout(&config, "getMe", json!({}), Duration::from_secs(8))
                    .ok()
                    .and_then(|me| str_at(&me, "username").map(|name| format!("@{name}")));
                let _ = tx.send(Event::ServiceLabel(config, label));
            });
        }
        if !polling && !paused && runtime.can_poll() && std::time::Instant::now() >= next_poll {
            polling = true;
            let generation = poll_generation;
            let config = runtime.config.clone();
            let rollover_probe = runtime.rollover_probe(now_ms());
            let mut params = json!({"timeout":25,"limit":25,"allowed_updates":["message"]});
            if !rollover_probe {
                params["offset"] = json!(runtime.cursor);
            }
            let tx = tx.clone();
            std::thread::spawn(move || {
                let r = api(&config, "getUpdates", params);
                let _ = tx.send(Event::Poll(generation, rollover_probe, r));
            });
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
    fn renders_commonmark_with_utf16_offsets_and_bounded_links() {
        let (text, entities) = render_message("ℋ𝒮", concat!(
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
            "sender",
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
            "| 한 | ABC | ABC | x |\n| \u{1112}\u{1161}\u{11AB} | ABC | ABC | x |"
        );
        let (text, entities) = render_message("sender", body);
        let (kind, table) = &spans(&text, &entities)[1];
        assert_eq!(*kind, "pre");
        assert_eq!(table.lines().count(), 7);
        for line in table.lines() {
            let dividers: Vec<_> = line
                .match_indices('|')
                .map(|(i, _)| line[..i].chars().map(cell_columns).sum::<usize>())
                .collect();
            assert_eq!(dividers, [5, 12, 19], "{line:?}");
        }
        assert_eq!(
            display_width("Ａ😀👩\u{200D}💻\u{1100}\u{1161}\u{11A8}ℋ𝒮"),
            10
        );
        assert_eq!(
            display_width(concat!(
                "\u{0300}\u{0488}\u{05B0}\u{1AB0}\u{1DC0}\u{20D0}\u{FE20}\u{FE0F}\u{E0100}",
                "\u{0600}\u{200B}\u{200C}\u{2060}\u{FEFF}\u{D7B0}\u{D7FF}\u{007F}\u{E0020}",
                "\u{302A}\u{302B}\u{302C}\u{302D}\u{302E}\u{302F}\u{16FE4}"
            )),
            0
        );
        assert_eq!(
            display_width("\u{00AD}\u{3029}\u{3030}\u{309B}\u{16FE3}"),
            9
        );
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
            "sender",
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
            "sender",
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
            let (text, entities) = render_message("sender", &body);
            let parts: Vec<_> = message_chunks(&text, &entities).collect();
            assert_eq!(parts.len(), 3);
            assert_eq!(parts.iter().map(|p| p.0).collect::<String>(), text);
            assert!(parts[0].0.ends_with(&format!("{}\n", "ℋ".repeat(500))));
            assert_eq!(parts[0].0.encode_utf16().count(), 2617);
            assert_eq!(parts[1].0.encode_utf16().count(), 4096);
            assert_eq!(parts[0].1[1].offset, 15);
            assert_eq!(parts[0].1[1].length, 2602);
            for (part, projected) in &parts[1..] {
                assert_eq!(projected.len(), 1);
                assert_eq!(projected[0].kind, parts[0].1[1].kind);
                assert_eq!(projected[0].offset, 0);
                assert_eq!(projected[0].length, part.encode_utf16().count());
            }
            for (part, projected) in parts {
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
        json!({"delivery_id":"test","claim_until_ms":now_ms()+5_000,"config":{"chatId":"123"},"signal":{"message":message}})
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
                    json!({"ok":false,"description":"Bad request after fallback"}),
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
                    json!({"chat_id":"123","text":"Cito · sender\n\nhello","entities":[
                        {"type":"bold","offset":0,"length":13},{"type":"bold","offset":15,"length":5}
                    ]})
                );
                mock_reply(
                    stream,
                    "400 Bad Request",
                    json!({"ok":false,"description":first}),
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
                    )
                    .unwrap_err();
                    assert!(sibling.retryable && sibling.message.contains("active send"));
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
                    assert!(result["error"].as_str().unwrap().contains("after fallback"));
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
                ))
                .unwrap();
            });
            let (stream, _) = mock_request(&listener);
            std::thread::sleep(Duration::from_millis(400));
            mock_reply(
                stream,
                "400 Bad Request",
                json!({"ok":false,"description":"Bad Request: can't parse entities"}),
            );
            let (stream, body) = mock_request(&listener);
            assert!(body.get("entities").is_none());
            // The plain attempt has at most 400ms left, not a fresh 800ms.
            let outcome = rx.recv_timeout(Duration::from_millis(600));
            drop(stream);
            assert!(outcome.unwrap().unwrap_err().effect_unknown);
        });
    }

    #[test]
    fn delivery_resumes_at_the_identical_chunk_and_omits_empty_entities() {
        assert_rendered_resume(None, "408 Request Timeout", true);
    }

    struct JournalDir(PathBuf);

    impl JournalDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("cito-telegram-{}", random_hex(16)));
            std::fs::create_dir(&dir).unwrap();
            Self(dir)
        }

        fn journal(&self) -> PathBuf {
            self.0.join("telegram-rendered-v80.json")
        }
    }

    impl Drop for JournalDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub(super) fn assert_no_sends(listener: &TcpListener) {
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        listener.set_nonblocking(false).unwrap();
    }

    fn submit_acks(journal: &Path, config: &Value, acks: impl IntoIterator<Item = Value>) {
        let (tx, rx) = mpsc::channel();
        let mut runtime = Runtime {
            outbound: Outbound::with_emit(
                OutboundState::with_render_journal(Some(journal.to_owned())),
                move |frame| tx.send(frame.clone()).map_err(io::Error::other),
            ),
            config: config.clone(),
            inbound_mode: "outbound_only".into(),
            cursor: 0,
            last_update_ms: 0,
            pending: VecDeque::new(),
            reply_chats: HashMap::new(),
            pair_chats: HashMap::new(),
        };
        for ack in acks {
            assert!(runtime.request(ack));
        }
        // A terminal frame from the same worker is an ordering barrier, without HTTP.
        assert!(runtime.request(json!({"op":"deliver","delivery_id":"after-ack"})));
        let barrier = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(barrier["delivery_id"], "after-ack");
        assert_eq!(barrier["error"], "Chat ID is required");
    }

    #[test]
    fn ack_burst_coalesces_up_to_the_queue_bound_without_crossing_deliveries() {
        let dir = JournalDir::new();
        let journal = dir.journal();
        let state = OutboundState::with_render_journal(Some(journal.clone()));
        let row = |bot: &str, chat: &str, signal: &str, sent: &[&str], completed| {
            json!([
                render_fingerprint(bot, chat, signal, "sender", "body"),
                bot,
                chat,
                signal,
                sent,
                completed,
                now_ms()
            ])
        };
        let rows = [
            row("testing", "123", "active", &[], false),
            row("testing", "456", "completed", &["1", "2"], true),
            row("testing", "123", "unrelated", &["2"], false),
            row("other", "123", "active", &[], false),
        ];
        let evicted = json!([(STANDARD_NO_PAD.encode([7; 32]), now_ms())]);
        std::fs::write(
            &journal,
            json!({"evicted_fps": evicted,"overflow": true,"entries": rows}).to_string(),
        )
        .unwrap();
        let state = Mutex::new(state);
        let config = json!({"botToken":"testing:secret"});
        let active =
            json!({"op":"on_acked","user_config":{"chatId":"123"},"signal_ids":["active"]});
        let completed =
            json!({"op":"on_acked","user_config":{"chatId":"456"},"external_msg_ids":[2]});
        let (tx, rx) = mpsc::channel();
        for _ in 1..OUTBOUND_QUEUE_CAPACITY - 1 {
            tx.send((config.clone(), active.clone())).unwrap();
        }
        for _ in 0..3 {
            tx.send((config.clone(), completed.clone())).unwrap();
        }
        let mut barrier = mock_delivery("barrier");
        barrier["op"] = json!("deliver");
        tx.send((config.clone(), barrier.clone())).unwrap();
        tx.send((config.clone(), active.clone())).unwrap();

        let mut next = None;
        let batch = ack_batch((config, active.clone()), &rx, &mut next);
        assert_eq!(batch.len(), OUTBOUND_QUEUE_CAPACITY);
        assert!(next.is_none());
        retire_acked(&batch, &state).unwrap();
        let signals = || {
            read_render_journal(&journal)
                .unwrap()
                .entries
                .into_iter()
                .map(|row| row.signal_id)
                .collect::<Vec<_>>()
        };
        assert_eq!(signals(), ["unrelated", "active"]);

        let batch = ack_batch(rx.recv().unwrap(), &rx, &mut next);
        assert_eq!(batch.len(), 2);
        assert_eq!(next.unwrap().1, barrier);
        assert_eq!(rx.try_recv().unwrap().1, active);
        retire_acked(&batch, &state).unwrap();
        assert_eq!(signals(), ["unrelated", "active"]);
        let wire: Value = serde_json::from_slice(&std::fs::read(journal).unwrap()).unwrap();
        assert_eq!(wire["evicted_fps"], evicted);
        assert_eq!(wire["overflow"], true);
    }

    fn assert_completed(journal: &Path, ids: &[&str]) {
        let entries = read_render_journal(journal).unwrap().entries;
        assert_eq!(entries.len(), 1);
        assert!(entries[0].completed);
        assert_eq!(entries[0].sent_ids, ids);
        assert_eq!(entries[0].sending_chunk, None);
    }

    fn assert_full_replay(
        journal: &Path,
        config: &Value,
        listener: &TcpListener,
        mut request: Value,
    ) {
        let state = Arc::new(Mutex::new(OutboundState::with_render_journal(Some(
            journal.to_owned(),
        ))));
        for prefix in [json!([]), json!(["1"]), json!(["1", "2"])] {
            request["already_sent_ids"] = prefix;
            // Even an expired reservation cannot require another Telegram send.
            request["claim_until_ms"] = json!(now_ms() - 1);
            let result = delivery(config, &request, Some(&state));
            assert_eq!(result["ok"], true, "{result}");
            assert_eq!(result["external_msg_id"], "2");
            assert_eq!(result["external_msg_ids"], json!(["1", "2"]));
            assert_no_sends(listener);
        }
        assert_completed(journal, &["1", "2"]);
    }

    fn assert_evicted_replay(
        state: &Arc<Mutex<OutboundState>>,
        config: &Value,
        listener: &TcpListener,
        mut request: Value,
    ) {
        request["claim_until_ms"] = json!(now_ms() + 1_000);
        let result = delivery(config, &request, Some(state));
        assert_no_sends(listener);
        assert_eq!(result["ok"], false);
        assert_eq!(result["retryable"], false);
        assert_eq!(result["effect_unknown"], true);
        assert_eq!(
            result["error"],
            "Telegram multipart checkpoint was evicted from completed history"
        );
        assert_eq!(result["external_msg_ids"], request["already_sent_ids"]);
    }

    #[test]
    fn request_timeout_clears_sending_chunk_and_retries_after_reopen() {
        let dir = JournalDir::new();
        let journal = dir.journal();
        assert_rendered_resume(Some(journal.clone()), "408 Request Timeout", true);
        assert_completed(&journal, &["71", "72", "73"]);
    }

    #[test]
    fn forbidden_clears_sending_chunk_and_can_resume_after_reopen() {
        let dir = JournalDir::new();
        let journal = dir.journal();
        assert_rendered_resume(Some(journal.clone()), "403 Forbidden", false);
        assert_completed(&journal, &["71", "72", "73"]);
    }

    #[test]
    fn legacy_first_id_journal_catches_up_to_hub_and_retires_on_ack() {
        let dir = JournalDir::new();
        let journal = dir.journal();
        let state = Arc::new(Mutex::new(OutboundState::with_render_journal(Some(
            journal.clone(),
        ))));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let body = "x".repeat(4_200);
        let mut request = mock_delivery(&body);
        request["signal"]["signal_id"] = json!("legacy");
        let fingerprint = render_fingerprint("testing", "123", "legacy", "sender", &body);
        std::fs::write(
            &journal,
            serde_json::to_vec(&[(fingerprint, Some("1"), now_ms())]).unwrap(),
        )
        .unwrap();
        request["already_sent_ids"] = json!(["1", "2"]);
        assert_eq!(delivery(&config, &request, Some(&state))["ok"], true);
        assert_full_replay(&journal, &config, &listener, request);
        submit_acks(
            &journal,
            &config,
            [json!({"op":"on_acked","user_config":{"chatId":"123"},"signal_ids":["legacy"]})],
        );
        assert_eq!(std::fs::read(&journal).unwrap(), b"[]");
    }

    #[test]
    fn completed_fifo_eviction_refuses_replay_but_preserves_active_and_legacy_resumes() {
        const SINGLE: u64 = 301;
        const MULTI: u64 = 601;
        let dir = JournalDir::new();
        let journal = dir.journal();
        let open = || {
            Arc::new(Mutex::new(OutboundState::with_render_journal(Some(
                journal.clone(),
            ))))
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let tail = "b".repeat(2200);
        let body = format!("**{}**\n{tail}", "a".repeat(2100));
        let mut request = mock_delivery(&body);
        request["signal"]["signal_id"] = json!("pending");
        let published = now_ms() - 1022;
        request["signal"]["created_at_ms"] = json!(published);
        let mut evicted = request.clone();
        evicted["signal"]["signal_id"] = json!("multi-0");
        let legacy_body = format!("{}\n{}", "a".repeat(2100), "b".repeat(4500));
        let mut legacy = mock_delivery(&legacy_body);
        legacy["signal"]["created_at_ms"] = json!(published + 1022);
        legacy["signal"]["signal_id"] = json!("pre-v80");
        // The baseline sent chunk zero without a render journal row.
        legacy["already_sent_ids"] = json!(["101"]);
        let legacy_fp = render_fingerprint("testing", "123", "pre-v80", "sender", &legacy_body);
        let state = open();
        let reply = |stream, message_id| {
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"message_id":message_id}}),
            )
        };
        for (delivery_request, first_id) in [(&request, 1_u64), (&evicted, 3)] {
            std::thread::scope(|scope| {
                let client = scope.spawn(|| delivery(&config, delivery_request, Some(&state)));
                let (stream, sent) = mock_request(&listener);
                assert!(sent["text"].as_str().unwrap().ends_with('\n'));
                let entries = read_render_journal(&journal).unwrap().entries;
                let entry = entries.last().unwrap();
                assert_eq!(delivery_request["signal"]["signal_id"], entry.signal_id);
                assert!(entry.sent_ids.is_empty());
                assert!(!entry.completed);
                assert_eq!(entry.sending_chunk, Some(0));
                reply(stream, first_id);
                let (stream, sent) = mock_request(&listener);
                assert_eq!(sent["text"], tail);
                mock_reply(stream, "408 Request Timeout", json!({"ok":false}));
                let result = client.join().unwrap();
                assert_eq!(result["retryable"], true);
                assert_eq!(result["external_msg_ids"], json!([first_id.to_string()]));
            });
        }
        drop(state);
        let state = open();
        let pending_bytes = std::fs::read(&journal).unwrap();
        let admitted = read_render_journal(&journal).unwrap();
        assert!(pending_bytes.starts_with(b"["));
        assert!(admitted.evicted.is_empty());
        assert!(!admitted.overflow);
        assert_eq!(admitted.entries.len(), 2);
        assert_eq!(admitted.entries[0].sent_ids, ["1"]);
        assert_eq!(admitted.entries[1].sent_ids, ["3"]);
        assert!(admitted.entries.iter().all(|e| e.sending_chunk.is_none()));
        evicted["already_sent_ids"] = json!(["3"]);
        std::thread::scope(|scope| {
            let server = scope.spawn(|| {
                for n in (10_000..10_000 + SINGLE).chain(4..3 + MULTI * 2) {
                    let (stream, _) = mock_request(&listener);
                    reply(stream, n);
                }
            });
            for n in 0..SINGLE {
                let mut single = mock_delivery("Complete");
                single["signal"]["signal_id"] = json!(format!("single-{n}"));
                let result = delivery(&config, &single, Some(&state));
                assert_eq!(result["ok"], true, "{result}");
            }
            assert_eq!(std::fs::read(&journal).unwrap(), pending_bytes);
            for n in 0..MULTI {
                // Same rendered content and destination, different signal identity.
                let mut multi = if n == 0 {
                    evicted.clone()
                } else {
                    mock_delivery(&body)
                };
                multi["signal"]["signal_id"] = json!(format!("multi-{n}"));
                multi["claim_until_ms"] = json!(now_ms() + 5_000);
                let result = delivery(&config, &multi, Some(&state));
                assert_eq!(result["ok"], true, "{result}");
                assert_eq!(
                    result["external_msg_ids"],
                    json!([(2 * n + 3).to_string(), (2 * n + 4).to_string()])
                );
            }
            server.join().unwrap();
        });
        let history = read_render_journal(&journal).unwrap();
        assert!(!history.overflow);
        let expected_evictions: Vec<_> = (0..MULTI as usize - MULTIPART_MAX_COMPLETED)
            .map(|n| render_fingerprint("testing", "123", &format!("multi-{n}"), "sender", &body))
            .collect();
        assert_eq!(
            history
                .evicted
                .iter()
                .map(|(fp, _)| *fp)
                .collect::<Vec<_>>(),
            expected_evictions
        );
        assert!(history.evicted.iter().all(|(fp, _)| *fp != legacy_fp));
        let (completed, active): (Vec<_>, Vec<_>) =
            history.entries.into_iter().partition(|e| e.completed);
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].signal_id, "pending");
        assert_eq!(active[0].sent_ids, ["1"]);
        assert_eq!(completed.len(), MULTIPART_MAX_COMPLETED);
        assert_eq!(
            completed[0].signal_id,
            format!("multi-{}", MULTI as usize - MULTIPART_MAX_COMPLETED)
        );
        assert_eq!(
            completed.last().unwrap().signal_id,
            format!("multi-{}", MULTI - 1)
        );
        let signals = completed
            .into_iter()
            .map(|e| e.signal_id)
            .collect::<Vec<_>>();
        // The same signal IDs in a different bot or chat must not retire anything.
        submit_acks(
            &journal,
            &json!({"botToken":"other"}),
            [json!({"op":"on_acked","signal_ids":signals})],
        );
        submit_acks(
            &journal,
            &config,
            [json!({"op":"on_acked","user_config":{"chatId":"other"},"signal_ids":signals})],
        );
        assert_eq!(
            read_render_journal(&journal).unwrap().entries.len(),
            MULTIPART_MAX_COMPLETED + 1
        );
        drop(state);
        let state = open();
        for created_at_ms in [json!(published - 1), json!(published), Value::Null] {
            evicted["signal"]["created_at_ms"] = created_at_ms;
            assert_evicted_replay(&state, &config, &listener, evicted.clone());
        }
        legacy["claim_until_ms"] = json!(now_ms() + 5_000);
        std::thread::scope(|scope| {
            let client = scope.spawn(|| delivery(&config, &legacy, Some(&state)));
            let (stream, sent) = mock_request(&listener);
            assert_eq!(sent, json!({"chat_id":"123","text":"b".repeat(2520)}));
            reply(stream, 102);
            let result = client.join().unwrap();
            assert_eq!(result["ok"], true);
            assert_eq!(result["external_msg_ids"], json!(["101", "102"]));
        });
        request["claim_until_ms"] = json!(now_ms() + 5_000);
        request["already_sent_ids"] = json!(["1"]);
        std::thread::scope(|scope| {
            let client = scope.spawn(|| delivery(&config, &request, Some(&state)));
            let (stream, sent) = mock_request(&listener);
            assert_eq!(sent, json!({"chat_id":"123","text":tail}));
            reply(stream, 2);
            let result = client.join().unwrap();
            assert_eq!(result["ok"], true);
            assert_eq!(result["external_msg_ids"], json!(["1", "2"]));
        });
        // Completing the surviving active entry trims the oldest completed row again.
        let history = read_render_journal(&journal).unwrap();
        assert_eq!(history.entries.len(), MULTIPART_MAX_COMPLETED);
        assert_eq!(history.entries[0].signal_id, signals[1]);
        assert_eq!(history.entries.last().unwrap().signal_id, "pending");
        submit_acks(
            &journal,
            &config,
            [json!({"op":"on_acked","user_config":{"chatId":"123"},"signal_ids":signals})],
        );
        assert_full_replay(&journal, &config, &listener, request);
        submit_acks(
            &journal,
            &config,
            [json!({"op":"on_acked","signal_ids":["pending"]})],
        );
        let history = read_render_journal(&journal).unwrap();
        assert!(history.entries.is_empty());
        assert!(!history.overflow);
        assert_eq!(history.evicted.len(), expected_evictions.len() + 1);
        assert_eq!(
            history.evicted.last().unwrap().0,
            render_fingerprint("testing", "123", &signals[0], "sender", &body)
        );
        assert_no_sends(&listener);
    }

    fn admit_fresh_multipart(
        state: &Arc<Mutex<OutboundState>>,
        config: &Value,
        listener: &TcpListener,
    ) {
        let mut request = mock_delivery(&"x".repeat(4_200));
        request["signal"]["signal_id"] = json!("fresh");
        std::thread::scope(|scope| {
            let client = scope.spawn(|| delivery(config, &request, Some(state)));
            for message_id in [10, 11] {
                let (stream, _) = mock_request(listener);
                mock_reply(
                    stream,
                    "200 OK",
                    json!({"ok":true,"result":{"message_id":message_id}}),
                );
            }
            let result = client.join().unwrap();
            assert_eq!(result["ok"], true, "{result}");
            assert_eq!(result["external_msg_ids"], json!(["10", "11"]));
        });
        assert_no_sends(listener);
    }

    #[test]
    fn aged_completed_marker_fences_replay_without_blocking_aged_baseline_partials() {
        let dir = JournalDir::new();
        let journal = dir.journal();
        let state = Arc::new(Mutex::new(OutboundState::with_render_journal(Some(
            journal.clone(),
        ))));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let aged = now_ms() - MULTIPART_TTL_MS - 10_000;
        let body = format!("**{}**", "a".repeat(4081));
        let fp = |signal| render_fingerprint("testing", "123", signal, "sender", &body);
        let markers = [(fp("evicted"), aged), (fp("completed"), aged)];
        std::fs::write(
            &journal,
            serde_json::to_vec(&json!({
                "evicted_fps": [(STANDARD_NO_PAD.encode(markers[0].0), aged)],
                "overflow": false,
                "entries": [(markers[1].0, "testing", "123", "completed", ["1", "2"], true, aged)],
            }))
            .unwrap(),
        )
        .unwrap();
        let mut replay = mock_delivery(&body);
        replay["signal"]["created_at_ms"] = json!(aged);
        replay["signal"]["signal_id"] = json!("evicted");
        replay["already_sent_ids"] = json!(["1"]);
        assert_evicted_replay(&state, &config, &listener, replay.clone());

        admit_fresh_multipart(&state, &config, &listener);
        let history = read_render_journal(&journal).unwrap();
        assert!(!history.overflow);
        assert_eq!(history.evicted, markers);
        assert_eq!(history.entries.len(), 1);
        assert_eq!(history.entries[0].signal_id, "fresh");
        assert_evicted_replay(&state, &config, &listener, replay.clone());
        replay["signal"]["signal_id"] = json!("completed");
        assert_evicted_replay(&state, &config, &listener, replay);

        // The pre-rendering plugin left no journal row for either partial.
        for (body, suffix) in [
            (body, "aa**".into()),
            (
                format!("{}\n{}", "a".repeat(2100), "b".repeat(4500)),
                "b".repeat(2520),
            ),
        ] {
            let mut legacy = mock_delivery(&body);
            legacy["signal"]["signal_id"] = json!("pre-v80");
            legacy["signal"]["created_at_ms"] = json!(aged);
            legacy["already_sent_ids"] = json!(["1"]);
            std::thread::scope(|scope| {
                let client = scope.spawn(|| delivery(&config, &legacy, Some(&state)));
                let (stream, sent) = mock_request(&listener);
                assert_eq!(sent, json!({"chat_id":"123","text":suffix}));
                mock_reply(
                    stream,
                    "200 OK",
                    json!({"ok":true,"result":{"message_id":2}}),
                );
                let result = client.join().unwrap();
                assert_eq!(result["ok"], true, "{result}");
                assert_eq!(result["external_msg_ids"], json!(["1", "2"]));
            });
            assert_no_sends(&listener);
        }
    }

    #[test]
    fn aged_active_multipart_resumes_formatted_until_admission_prunes_it() {
        assert_aged_active_multipart_replay(json!(["1"]));
    }

    #[test]
    fn aged_active_multipart_reconciles_empty_prefix_before_admission_prunes_it() {
        assert_aged_active_multipart_replay(json!([]));
    }

    fn assert_aged_active_multipart_replay(prefix: Value) {
        let dir = JournalDir::new();
        let journal = dir.journal();
        let state = Arc::new(Mutex::new(OutboundState::with_render_journal(Some(
            journal.clone(),
        ))));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let aged = now_ms() - MULTIPART_TTL_MS - 10_000;
        let tail = "b".repeat(2200);
        let body = format!("**{}**\n**{tail}**", "a".repeat(2100));
        let fp = render_fingerprint("testing", "123", "active", "sender", &body);
        let aged_active =
            serde_json::to_vec(&[(fp, "testing", "123", "active", ["1"], false, aged)]).unwrap();
        std::fs::write(&journal, &aged_active).unwrap();
        // A Hub configured with max_age = 0 can issue a fresh claim for this old signal.
        let mut replay = mock_delivery(&body);
        replay["signal"]["created_at_ms"] = json!(aged);
        replay["signal"]["signal_id"] = json!("active");
        replay["already_sent_ids"] = prefix;
        std::thread::scope(|scope| {
            let client = scope.spawn(|| delivery(&config, &replay, Some(&state)));
            let (stream, sent) = mock_request(&listener);
            assert_eq!(
                sent,
                json!({"chat_id":"123","text":tail,"entities":[
                    {"type":"bold","offset":0,"length":2200}
                ]})
            );
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"message_id":2}}),
            );
            let result = client.join().unwrap();
            assert_eq!(result["ok"], true, "{result}");
            assert_eq!(result["external_msg_ids"], json!(["1", "2"]));
        });
        assert_no_sends(&listener);
        assert_completed(&journal, &["1", "2"]);

        // Start from the same aged active checkpoint, but admit another delivery first.
        std::fs::write(&journal, &aged_active).unwrap();
        admit_fresh_multipart(&state, &config, &listener);
        let retained = std::fs::read(&journal).unwrap();
        for _ in 0..2 {
            assert_evicted_replay(&state, &config, &listener, replay.clone());
            assert_eq!(std::fs::read(&journal).unwrap(), retained);
        }
        let history = read_render_journal(&journal).unwrap();
        assert!(!history.overflow);
        assert_eq!(history.evicted, [(fp, aged)]);
        assert_eq!(history.entries.len(), 1);
        assert_eq!(history.entries[0].signal_id, "fresh");
    }

    #[test]
    fn empty_prefix_replay_preserves_uncheckpointed_chunk_zero_fence() {
        let dir = JournalDir::new();
        let journal = dir.journal();
        let state = Arc::new(Mutex::new(OutboundState::with_render_journal(Some(
            journal.clone(),
        ))));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let body = "x".repeat(4_200);
        let fp = render_fingerprint("testing", "123", "chunk-zero", "sender", &body);
        let mut replay = mock_delivery(&body);
        replay["signal"]["signal_id"] = json!("chunk-zero");
        replay["already_sent_ids"] = json!([]);
        let checkpoint = |sending_chunk: Option<usize>| {
            serde_json::to_vec(&[(
                fp,
                "testing",
                "123",
                "chunk-zero",
                Vec::<String>::new(),
                false,
                now_ms() - MULTIPART_TTL_MS - 1,
                sending_chunk,
            )])
            .unwrap()
        };
        let retained = checkpoint(Some(0));
        std::fs::write(&journal, &retained).unwrap();
        let result = delivery(&config, &replay, Some(&state));
        assert_no_sends(&listener);
        assert_eq!(result["ok"], false);
        assert_eq!(result["retryable"], false);
        assert_eq!(result["effect_unknown"], true);
        assert_eq!(result["external_msg_ids"], json!([]));
        assert_eq!(
            result["error"],
            "Telegram multipart chunk outcome was not checkpointed"
        );
        assert_eq!(std::fs::read(&journal).unwrap(), retained);

        // Pruning for an unrelated delivery cannot retire an aged, unresolved send.
        admit_fresh_multipart(&state, &config, &listener);
        let history = read_render_journal(&journal).unwrap();
        assert!(history.evicted.is_empty());
        assert!(history
            .entries
            .iter()
            .any(|e| e.fingerprint == fp && e.sending_chunk == Some(0)));
        assert_eq!(
            delivery(&config, &replay, Some(&state))["effect_unknown"],
            true
        );
        assert_no_sends(&listener);
        submit_acks(
            &journal,
            &config,
            [json!({"op":"on_acked","user_config":{"chatId":"123"},"signal_ids":["chunk-zero"]})],
        );
        assert_completed(&journal, &["10", "11"]);

        // An empty checkpoint with no in-flight send must reserve chunk zero before retrying.
        std::fs::write(&journal, checkpoint(None)).unwrap();
        replay["claim_until_ms"] = json!(now_ms() + 5_000);
        std::thread::scope(|scope| {
            let client = scope.spawn(|| delivery(&config, &replay, Some(&state)));
            let (stream, _) = mock_request(&listener);
            let history = read_render_journal(&journal).unwrap();
            assert_eq!(history.entries.len(), 1);
            assert_eq!(history.entries[0].fingerprint, fp);
            assert_eq!(history.entries[0].sending_chunk, Some(0));
            mock_reply(stream, "408 Request Timeout", json!({"ok":false}));
            let result = client.join().unwrap();
            assert_eq!(result["retryable"], true);
            assert_eq!(result["effect_unknown"], false);
        });
        assert_no_sends(&listener);
    }

    #[test]
    fn imported_completed_multipart_replay_is_fenced_after_eviction() {
        let dir = JournalDir::new();
        let journal = dir.journal();
        let open = || {
            Arc::new(Mutex::new(OutboundState::with_render_journal(Some(
                journal.clone(),
            ))))
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let body = "x".repeat(4_200);
        let updated = now_ms();
        let imported_fp = render_fingerprint("testing", "123", "imported", "sender", &body);
        // Round 6 used seven-field rows in a bare array. Seed additional active
        // checkpoints with accepted IDs so they can complete without HTTP.
        let rows: Vec<_> = std::iter::once(("imported".to_owned(), true))
            .chain((0..=MULTIPART_MAX_COMPLETED).map(|n| (format!("multi-{n}"), false)))
            .map(|(signal, completed)| {
                let fp = render_fingerprint("testing", "123", &signal, "sender", &body);
                (fp, "testing", "123", signal, ["1", "2"], completed, updated)
            })
            .collect();
        std::fs::write(&journal, serde_json::to_vec(&rows).unwrap()).unwrap();
        let state = open();
        let mut request = mock_delivery(&body);
        request["already_sent_ids"] = json!(["1"]);
        for row in &rows[1..] {
            request["signal"]["signal_id"] = json!(row.3);
            request["claim_until_ms"] = json!(now_ms() - 1);
            let result = delivery(&config, &request, Some(&state));
            assert_eq!(result["ok"], true, "{result}");
            assert_eq!(result["external_msg_ids"], json!(["1", "2"]));
        }
        assert_no_sends(&listener);
        drop(state);
        let history = read_render_journal(&journal).unwrap();
        assert!(!history.overflow);
        assert_eq!(history.evicted.len(), 2);
        assert_eq!(history.evicted[0], (imported_fp, updated));
        assert_eq!(history.evicted[1].0, rows[1].0);
        assert!(history.entries.iter().all(|e| e.fingerprint != imported_fp));
        request["signal"]["signal_id"] = json!("imported");
        request["signal"]["created_at_ms"] = json!(updated - 1022);
        assert_evicted_replay(&open(), &config, &listener, request);
    }

    #[test]
    fn multipart_eviction_overflow_fences_missing_fingerprints_after_restart() {
        let dir = JournalDir::new();
        let journal = dir.journal();
        let open = || {
            Arc::new(Mutex::new(OutboundState::with_render_journal(Some(
                journal.clone(),
            ))))
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let updated = now_ms();
        let body = "x".repeat(4_200);
        let fp = |signal: &str| render_fingerprint("testing", "123", signal, "sender", &body);
        // Put the oldest timestamp away from the front to distinguish timestamp
        // eviction from discarding the earliest inserted pair.
        let markers: Vec<_> = (0..MULTIPART_MAX_EVICTED)
            .map(|n| {
                (
                    STANDARD_NO_PAD.encode(fp(&format!("evicted-{n}"))),
                    if n == 1 {
                        updated - MULTIPART_TTL_MS - 10_000
                    } else {
                        updated
                    },
                )
            })
            .collect();
        let rows: Vec<_> = (0..MULTIPART_MAX_ACTIVE + MULTIPART_MAX_COMPLETED)
            .map(|n| {
                let signal = format!("sig-{n:032x}");
                let completed = n >= MULTIPART_MAX_ACTIVE;
                (
                    fp(&signal),
                    "testing",
                    "123",
                    signal,
                    ["1234567890", "1234567891"],
                    completed,
                    updated,
                    None::<usize>,
                )
            })
            .collect();
        let full = serde_json::to_vec(
            &json!({"evicted_fps": markers, "overflow": false, "entries": rows}),
        )
        .unwrap();
        assert!(full.len() < MULTIPART_MAX_BYTES);
        std::fs::write(&journal, &full).unwrap();

        let state = open();
        let mut request = mock_delivery(&body);
        request["signal"]["signal_id"] = json!(rows[0].3);
        request["already_sent_ids"] = json!(["1234567890"]);
        request["claim_until_ms"] = json!(now_ms() - 1);
        let result = delivery(&config, &request, Some(&state));
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(
            result["external_msg_ids"],
            json!(["1234567890", "1234567891"])
        );
        assert_no_sends(&listener);
        drop(state);

        assert!(std::fs::metadata(&journal).unwrap().len() < MULTIPART_MAX_BYTES as u64);
        let history = read_render_journal(&journal).unwrap();
        assert!(history.overflow);
        assert_eq!(history.evicted.len(), MULTIPART_MAX_EVICTED);
        assert_eq!(history.evicted[0], (fp("evicted-0"), updated));
        assert_eq!(
            history.evicted.last().copied(),
            Some((rows[MULTIPART_MAX_ACTIVE].0, updated))
        );
        let forgotten = fp("evicted-1");
        assert!(history.evicted.iter().all(|(fp, _)| *fp != forgotten));
        let state = open();
        for signal in ["evicted-1", "untracked"] {
            request["signal"]["signal_id"] = json!(signal);
            assert_evicted_replay(&state, &config, &listener, request.clone());
        }
        request["already_sent_ids"] = json!([]);
        request["attempt_spent"] = json!(true);
        for signal in ["evicted-0", "evicted-1", "untracked"] {
            request["signal"]["signal_id"] = json!(signal);
            assert_evicted_replay(&state, &config, &listener, request.clone());
        }
        for signal in [&rows[0].3, &rows[1].3] {
            request["signal"]["signal_id"] = json!(signal);
            let result = delivery(&config, &request, Some(&state));
            assert_eq!(result["ok"], true, "{result}");
            assert_eq!(
                result["external_msg_ids"],
                json!(["1234567890", "1234567891"])
            );
            assert_no_sends(&listener);
        }
    }

    #[test]
    fn attempt_spent_empty_prefix_checks_eviction_and_preserves_rolling_fallback() {
        let dir = JournalDir::new();
        let journal = dir.journal();
        let state = Arc::new(Mutex::new(OutboundState::with_render_journal(Some(
            journal.clone(),
        ))));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let body = "x".repeat(4_200);
        let fp = render_fingerprint("testing", "123", "evicted", "sender", &body);
        let mut wire = json!({
            "evicted_fps": [(STANDARD_NO_PAD.encode(fp), now_ms())],
            "overflow": false,
            "entries": [],
        });
        std::fs::write(&journal, wire.to_string()).unwrap();
        let mut request = mock_delivery(&body);
        request["signal"]["signal_id"] = json!("evicted");
        request["already_sent_ids"] = json!([]);
        request["attempt_spent"] = json!(true);
        assert_evicted_replay(&state, &config, &listener, request);

        wire["overflow"] = json!(true);
        std::fs::write(&journal, wire.to_string()).unwrap();
        let mut short = mock_delivery("short");
        short["already_sent_ids"] = json!([]);
        short["attempt_spent"] = json!(true);
        assert_evicted_replay(&state, &config, &listener, short.clone());

        // Cooldown must not mask an unknown effect before the worker reconciles the retry.
        let mut outbound_state = OutboundState::with_render_journal(Some(journal.clone()));
        outbound_state.record_cooldown("testing", "123", 30);
        let (tx, rx) = mpsc::channel();
        let outbound = Outbound::with_emit(outbound_state, move |frame| {
            tx.send(frame.clone()).map_err(io::Error::other)
        });
        short["op"] = json!("deliver");
        outbound.submit(&config, short);
        let result = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(result["effect_unknown"], true);
        assert_no_sends(&listener);

        for attempt_spent in [None, Some(false)] {
            let mut fresh = mock_delivery(&body);
            fresh["signal"]["signal_id"] = json!(format!("fresh-{attempt_spent:?}"));
            if let Some(spent) = attempt_spent {
                fresh["attempt_spent"] = json!(spent);
            }
            std::thread::scope(|scope| {
                let client = scope.spawn(|| delivery(&config, &fresh, Some(&state)));
                for message_id in [1, 2] {
                    let (stream, _) = mock_request(&listener);
                    mock_reply(
                        stream,
                        "200 OK",
                        json!({"ok":true,"result":{"message_id":message_id}}),
                    );
                }
                assert_eq!(
                    client.join().unwrap()["external_msg_ids"],
                    json!(["1", "2"])
                );
            });
            assert_no_sends(&listener);
        }
        let history = read_render_journal(&journal).unwrap();
        assert_eq!(history.evicted[0].0, fp);
        assert!(history.overflow);
    }

    #[test]
    fn round_seven_eviction_flag_preserves_conservative_resume_on_rewrite() {
        let dir = JournalDir::new();
        let journal = dir.journal();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let state = Arc::new(Mutex::new(OutboundState::with_render_journal(Some(
            journal.clone(),
        ))));
        let body = "x".repeat(4_200);
        let fingerprint = render_fingerprint("testing", "123", "acked", "sender", &body);
        let mut resume = mock_delivery("short");
        resume["already_sent_ids"] = json!(["1"]);
        resume["signal"]["created_at_ms"] = json!(1);
        for had_evictions in [false, true] {
            std::fs::write(&journal, serde_json::to_vec(&json!({
                "first_v80_ms": 2,
                "evicted": had_evictions,
                "entries": [(fingerprint, "testing", "123", "acked", ["1", "2"], true, now_ms())],
            })).unwrap()).unwrap();
            for after_rewrite in [false, true] {
                let history = read_render_journal(&journal).unwrap();
                assert!(history.evicted.is_empty());
                assert_eq!(history.overflow, had_evictions);
                assert_eq!(history.entries.is_empty(), after_rewrite);
                if had_evictions {
                    assert_evicted_replay(&state, &config, &listener, resume.clone());
                } else {
                    assert_eq!(delivery(&config, &resume, Some(&state))["ok"], true);
                }
                if !after_rewrite {
                    submit_acks(
                        &journal,
                        &config,
                        [json!({"op":"on_acked","signal_ids":["acked"]})],
                    );
                }
            }
            let bytes = std::fs::read(&journal).unwrap();
            if had_evictions {
                assert_eq!(
                    serde_json::from_slice::<Value>(&bytes).unwrap(),
                    json!({"evicted_fps": [], "overflow": true, "entries": []})
                );
                admit_fresh_multipart(&state, &config, &listener);
                assert!(read_render_journal(&journal).unwrap().overflow);
            } else {
                assert_eq!(bytes, b"[]");
            }
        }
        assert_no_sends(&listener);
    }

    #[test]
    fn multipart_store_errors_abort_before_http_and_spare_single_chunks() {
        let dir = JournalDir::new();
        let corrupt = dir.0.join("corrupt.json");
        std::fs::write(&corrupt, b"[").unwrap();
        let locked = dir.0.join("blocked.json");
        std::fs::create_dir(locked.with_extension("lock")).unwrap();
        let oversized = dir.0.join("oversized.json");
        std::fs::write(&oversized, vec![b' '; MULTIPART_MAX_BYTES + 1]).unwrap();
        // The lock and journal basenames fit; atomic_write's temporary basename does not.
        let unwritable = dir.0.join(format!("{}.json", "j".repeat(244)));

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let request = mock_delivery(&"x".repeat(4_200));
        let mut resume = request.clone();
        resume["already_sent_ids"] = json!(["1"]);
        for (path, resume_fails) in [
            (Some(locked), true),
            (Some(corrupt.clone()), true),
            (Some(oversized), true),
            (Some(unwritable.clone()), false),
            (None, true),
        ] {
            let state = Arc::new(Mutex::new(path.map_or_else(
                || OutboundState {
                    multipart: MultipartStore::MissingEnv,
                    ..Default::default()
                },
                |path| OutboundState::with_render_journal(Some(path)),
            )));
            let fresh = delivery(&config, &request, Some(&state));
            assert_eq!(fresh["ok"], false, "{fresh}");
            assert_eq!(fresh["retryable"], true);
            assert_eq!(fresh["effect_unknown"], false);
            assert_eq!(fresh["external_msg_ids"], json!([]));
            assert_no_sends(&listener);
            // A nonexistent file is legitimate legacy state, not a resume error.
            if resume_fails {
                let failed = delivery(&config, &resume, Some(&state));
                assert_eq!(failed["ok"], false, "{failed}");
                assert_eq!(failed["retryable"], false);
                assert_eq!(failed["effect_unknown"], false);
                assert_eq!(failed["external_msg_ids"], json!(["1"]));
                assert_no_sends(&listener);
            }
        }
        assert!(unwritable.with_extension("lock").is_file());
        assert!(!unwritable.exists());

        // A lock error cannot be tolerated by a multipart delivery, so a
        // successful single send with this lock path proves it was bypassed.
        std::fs::remove_file(corrupt.with_extension("lock")).unwrap();
        std::fs::create_dir(corrupt.with_extension("lock")).unwrap();
        let state = Arc::new(Mutex::new(OutboundState::with_render_journal(Some(
            corrupt.clone(),
        ))));
        std::thread::scope(|scope| {
            let client = scope.spawn(|| delivery(&config, &mock_delivery("short"), Some(&state)));
            let (stream, _) = mock_request(&listener);
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"message_id":5}}),
            );
            assert_eq!(client.join().unwrap()["ok"], true);
        });
        assert_eq!(std::fs::read(corrupt).unwrap(), b"[");
        assert_no_sends(&listener);
    }

    #[test]
    fn multipart_lock_contention_bounds_outbound_wait_and_spares_queued_single_chunk() {
        let dir = JournalDir::new();
        let journal = dir.journal();
        // A separate open file description holds a real exclusive advisory lock.
        let lock = FileLock::acquire(&journal.with_extension("lock")).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let (tx, rx) = mpsc::channel();
        let outbound = Outbound::with_emit(OutboundState::with_render_journal(Some(journal)), {
            move |frame| tx.send(frame.clone()).map_err(io::Error::other)
        });
        let limit = Duration::from_millis(400);
        let mut request = mock_delivery(&"x".repeat(4_200));
        request["op"] = json!("deliver");
        request["delivery_id"] = json!("fresh");
        request["claim_until_ms"] = json!(now_ms() + 60_000);
        outbound.submit(&config, request.clone());
        let fresh = rx.recv_timeout(limit).expect("fresh delivery lock timeout");
        assert_eq!(fresh["delivery_id"], "fresh");
        assert_eq!(fresh["ok"], false);
        assert_eq!(fresh["retryable"], true);
        assert_eq!(fresh["effect_unknown"], false);
        assert_eq!(fresh["external_msg_ids"], json!([]));
        assert_eq!(fresh["error"], "Telegram multipart lock is busy");
        assert_no_sends(&listener);

        request["already_sent_ids"] = json!(["1"]);
        request["delivery_id"] = json!("resume");
        request["claim_until_ms"] = json!(now_ms() + 700);
        outbound.submit(&config, request);
        let mut single = mock_delivery("short");
        single["op"] = json!("deliver");
        single["delivery_id"] = json!("single");
        outbound.submit(&config, single);
        let resumed = rx
            .recv_timeout(limit)
            .expect("resume delivery lock timeout");
        assert_eq!(resumed["delivery_id"], "resume");
        assert_eq!(resumed["ok"], false);
        assert_eq!(resumed["retryable"], false);
        assert_eq!(resumed["effect_unknown"], false);
        assert_eq!(resumed["external_msg_ids"], json!(["1"]));
        assert_eq!(resumed["error"], "Telegram multipart lock is busy");

        let started = Instant::now();
        let (stream, sent) = mock_request(&listener);
        assert!(sent["text"].as_str().unwrap().ends_with("short"));
        mock_reply(
            stream,
            "200 OK",
            json!({"ok":true,"result":{"message_id":5}}),
        );
        let sent = rx
            .recv_timeout(limit.saturating_sub(started.elapsed()))
            .unwrap();
        assert_eq!(sent["delivery_id"], "single");
        assert_eq!(sent["ok"], true);
        assert_eq!(sent["external_msg_ids"], json!(["5"]));
        assert_eq!(sent.get("progress"), None);
        drop(lock);
        assert_no_sends(&listener);
    }

    #[test]
    fn multipart_admission_rejects_at_capacity_without_evicting_active_entries() {
        let dir = JournalDir::new();
        let journal = dir.journal();
        let active_ms = now_ms();
        let mut rows: Vec<_> = (0..MULTIPART_MAX_ACTIVE + MULTIPART_MAX_COMPLETED)
            .map(|i| {
                let signal_id = format!("sig-{i:032x}");
                let fingerprint = render_fingerprint(
                    "1234567890",
                    "-1001234567890",
                    &signal_id,
                    "sender",
                    "message",
                );
                let completed = i >= MULTIPART_MAX_ACTIVE;
                (
                    fingerprint,
                    "1234567890",
                    "-1001234567890",
                    signal_id,
                    if completed {
                        vec!["1234567890", "1234567891"]
                    } else {
                        vec!["1234567890"]
                    },
                    completed,
                    active_ms,
                )
            })
            .collect();
        let full = serde_json::to_vec(&rows).unwrap();
        assert!(full.len() < MULTIPART_MAX_BYTES / 2);
        std::fs::write(&journal, &full).unwrap();
        let state = Arc::new(Mutex::new(OutboundState::with_render_journal(Some(
            journal.clone(),
        ))));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let request = mock_delivery(&"x".repeat(4_200));
        let rejected = delivery(&config, &request, Some(&state));
        assert_eq!(rejected["ok"], false);
        assert_eq!(rejected["retryable"], true);
        assert_eq!(rejected["effect_unknown"], false);
        assert_eq!(rejected["external_msg_ids"], json!([]));
        assert_eq!(std::fs::read(&journal).unwrap(), full);
        assert_no_sends(&listener);

        let expired_row = &mut rows[MULTIPART_MAX_ACTIVE - 1];
        let expired_ms = active_ms - MULTIPART_TTL_MS - 1;
        expired_row.6 = expired_ms;
        let expired = expired_row.0;
        let oldest_completed = rows[MULTIPART_MAX_ACTIVE].0;
        let unrelated = render_fingerprint("testing", "123", "unrelated", "sender", "message");
        let expected_evicted = [
            (unrelated, active_ms),
            (expired, expired_ms + 1),
            (oldest_completed, active_ms),
        ];
        std::fs::write(
            &journal,
            serde_json::to_vec(&json!({
                "evicted_fps": [
                    (STANDARD_NO_PAD.encode(unrelated), active_ms),
                    (STANDARD_NO_PAD.encode(expired), expired_ms + 1),
                ],
                "overflow": false,
                "entries": rows,
            }))
            .unwrap(),
        )
        .unwrap();
        std::thread::scope(|scope| {
            let client = scope.spawn(|| delivery(&config, &request, Some(&state)));
            let (stream, _) = mock_request(&listener);
            let history = read_render_journal(&journal).unwrap();
            assert!(!history.overflow);
            assert_eq!(history.evicted, expected_evicted);
            let entries = history.entries;
            assert_eq!(
                entries.iter().filter(|e| !e.completed).count(),
                MULTIPART_MAX_ACTIVE
            );
            assert_eq!(
                entries.iter().filter(|e| e.completed).count(),
                MULTIPART_MAX_COMPLETED - 1
            );
            assert!(!entries
                .iter()
                .any(|e| e.fingerprint == expired || e.fingerprint == oldest_completed));
            assert_eq!(entries.iter().filter(|e| e.sent_ids.is_empty()).count(), 1);
            mock_reply(stream, "408 Request Timeout", json!({"ok":false}));
            let result = client.join().unwrap();
            assert_eq!(result["retryable"], true);
            assert_eq!(result["external_msg_ids"], json!([]));
        });
        rows.retain(|row| row.0 != expired && row.0 != oldest_completed);
        let mut expected = json!(rows);
        for row in expected.as_array_mut().unwrap() {
            row.as_array_mut().unwrap().push(Value::Null);
        }
        assert_eq!(
            serde_json::from_slice::<Value>(&std::fs::read(&journal).unwrap()).unwrap(),
            json!({"evicted_fps": expected_evicted.map(|(fp, ts)| (STANDARD_NO_PAD.encode(fp), ts)), "overflow": false, "entries": expected})
        );
        assert_no_sends(&listener);
    }

    #[test]
    fn partial_multipart_failures_and_checkpoint_errors_report_accepted_ids() {
        let dir = JournalDir::new();
        let journal = dir.journal();
        let state = Arc::new(Mutex::new(OutboundState::with_render_journal(Some(
            journal.clone(),
        ))));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let tail = "b".repeat(2200);
        let request = mock_delivery(&format!("**{}**\n{tail}", "a".repeat(2100)));
        for drop_terminal in [false, true] {
            std::thread::scope(|scope| {
                let client = scope.spawn(|| {
                    let mut terminal = None;
                    let result = delivery_with_emit(&config, &request, Some(&state), |frame| {
                        if frame.get("ok").is_some() {
                            let entries = read_render_journal(&journal).unwrap().entries;
                            assert_eq!(entries.len(), 1);
                            assert_eq!(entries[0].sent_ids, ["1"]);
                            assert!(!entries[0].completed);
                            assert_eq!(entries[0].sending_chunk, Some(1));
                            assert!(terminal.replace(frame.clone()).is_none());
                            if drop_terminal {
                                return Err(io::ErrorKind::BrokenPipe.into());
                            }
                        }
                        Ok(())
                    });
                    assert_eq!(terminal.as_ref(), Some(&result));
                    result
                });
                let (stream, _) = mock_request(&listener);
                mock_reply(
                    stream,
                    "200 OK",
                    json!({"ok":true,"result":{"message_id":1}}),
                );
                let (stream, sent) = mock_request(&listener);
                assert_eq!(sent, json!({"chat_id":"123","text":tail}));
                mock_reply(stream, "500 Internal Server Error", json!({"ok":false}));
                let result = client.join().unwrap();
                assert_eq!(result["ok"], false);
                assert_eq!(result["retryable"], false);
                assert_eq!(result["effect_unknown"], true);
                assert_eq!(result["external_msg_ids"], json!(["1"]));
            });
            let retained = std::fs::read(&journal).unwrap();
            let entries = read_render_journal(&journal).unwrap().entries;
            assert_eq!(entries.len(), 1);
            assert!(!entries[0].completed);
            assert_eq!(entries[0].sent_ids, ["1"]);
            assert_eq!(entries[0].sending_chunk, Some(1));
            let reopened = Arc::new(Mutex::new(OutboundState::with_render_journal(Some(
                journal.clone(),
            ))));
            let result = delivery(&config, &request, Some(&reopened));
            assert_eq!(result["effect_unknown"], true);
            assert_eq!(result["external_msg_ids"], json!(["1"]));
            assert_eq!(std::fs::read(&journal).unwrap(), retained);
            assert_no_sends(&listener);
            submit_acks(
                &journal,
                &config,
                [json!({"op":"on_acked","external_msg_ids":[1]})],
            );
            assert_eq!(std::fs::read(&journal).unwrap(), b"[]");
            assert_no_sends(&listener);
        }
        std::thread::scope(|scope| {
            let client = scope.spawn(|| {
                let mut progress_seen = false;
                let result = delivery_with_emit(&config, &request, Some(&state), |frame| {
                    if frame["progress"] == true {
                        assert_eq!(frame["external_msg_ids"], json!(["2"]));
                        assert!(!journal.exists());
                        progress_seen = true;
                    }
                    Ok(())
                });
                assert!(progress_seen);
                result
            });
            let (stream, _) = mock_request(&listener);
            std::fs::remove_file(&journal).unwrap();
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"message_id":2}}),
            );
            let result = client.join().unwrap();
            assert_eq!(result["ok"], false);
            assert_eq!(result["retryable"], false);
            assert_eq!(result["effect_unknown"], false);
            assert_eq!(result["external_msg_ids"], json!(["2"]));
            assert!(result["error"]
                .as_str()
                .unwrap()
                .contains("before checkpoint"));
        });
        assert_no_sends(&listener);

        std::thread::scope(|scope| {
            let client = scope.spawn(|| delivery(&config, &request, Some(&state)));
            let (stream, _) = mock_request(&listener);
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"message_id":3}}),
            );
            let (stream, _) = mock_request(&listener);
            std::fs::write(&journal, b"[").unwrap();
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"message_id":4}}),
            );
            let result = client.join().unwrap();
            assert_eq!(result["ok"], false);
            assert_eq!(result["retryable"], false);
            assert_eq!(result["effect_unknown"], true);
            assert_eq!(result["external_msg_ids"], json!(["3", "4"]));
            assert!(result["error"]
                .as_str()
                .unwrap()
                .starts_with("Telegram multipart completion checkpoint failed:"));
        });
        assert_eq!(std::fs::read(&journal).unwrap(), b"[");
        assert_no_sends(&listener);
    }

    #[test]
    fn final_http_checkpoint_lock_failure_reports_unknown_and_blocks_replay() {
        let dir = JournalDir::new();
        let journal = dir.journal();
        let open = || {
            Arc::new(Mutex::new(OutboundState::with_render_journal(Some(
                journal.clone(),
            ))))
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let mut request = mock_delivery(&"x".repeat(4_200));
        let state = open();
        let (frames_tx, frames_rx) = mpsc::channel();
        let (unlocked_tx, unlocked_rx) = mpsc::channel();
        std::thread::scope(|scope| {
            let unlocked_rx = unlocked_rx;
            let frames_tx = frames_tx;
            let state = &state;
            let config = &config;
            let request = &request;
            let client = scope.spawn(move || {
                delivery_with_emit(config, request, Some(state), |frame| {
                    frames_tx.send(frame.clone()).unwrap();
                    if frame.get("ok").is_some() {
                        // Let retirement run with a free lock if it is attempted.
                        unlocked_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                    }
                    Ok(())
                })
            });
            let (first, _) = mock_request(&listener);
            mock_reply(
                first,
                "200 OK",
                json!({"ok":true,"result":{"message_id":1}}),
            );
            let progress = frames_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(progress["progress"], true);
            assert_eq!(progress["external_msg_ids"], json!(["1"]));
            let (final_chunk, _) = mock_request(&listener);
            let lock = FileLock::acquire(&journal.with_extension("lock")).unwrap();
            let history = read_render_journal(&journal).unwrap();
            assert_eq!(history.entries[0].sent_ids, ["1"]);
            assert_eq!(history.entries[0].sending_chunk, Some(1));
            mock_reply(
                final_chunk,
                "200 OK",
                json!({"ok":true,"result":{"message_id":2}}),
            );
            let terminal = frames_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            drop(lock);
            unlocked_tx.send(()).unwrap();
            assert_eq!(client.join().unwrap(), terminal);
            assert_eq!(terminal["ok"], false);
            assert_eq!(terminal["retryable"], false);
            assert_eq!(terminal["effect_unknown"], true);
            assert_eq!(terminal["external_msg_ids"], json!(["1", "2"]));
            assert_eq!(
                terminal["error"],
                "Telegram multipart completion checkpoint failed: Telegram multipart lock is busy"
            );
        });
        drop(state);
        let state = open();
        request["already_sent_ids"] = json!(["1"]);
        request["claim_until_ms"] = json!(now_ms() + 5_000);
        let retained = std::fs::read(&journal).unwrap();
        for drop_terminal in [true, false, false] {
            let mut terminal = None;
            let result = delivery_with_emit(&config, &request, Some(&state), |frame| {
                assert!(terminal.replace(frame.clone()).is_none());
                if drop_terminal {
                    Err(io::ErrorKind::BrokenPipe.into())
                } else {
                    Ok(())
                }
            });
            assert_eq!(terminal.as_ref(), Some(&result));
            assert_eq!(result["ok"], false);
            assert_eq!(result["retryable"], false);
            assert_eq!(result["effect_unknown"], true);
            assert_eq!(result["external_msg_ids"], json!(["1"]));
            assert_eq!(
                result["error"],
                "Telegram multipart chunk outcome was not checkpointed"
            );
            assert_eq!(std::fs::read(&journal).unwrap(), retained);
            assert_no_sends(&listener);
        }
        submit_acks(
            &journal,
            &config,
            [json!({"op":"on_acked","user_config":{"chatId":"123"},"external_msg_ids":["1"]})],
        );
        assert_eq!(std::fs::read(&journal).unwrap(), b"[]");
    }

    #[test]
    fn pre_http_checkpoint_lock_failure_leaves_next_chunk_retryable() {
        let dir = JournalDir::new();
        let journal = dir.journal();
        let state = Arc::new(Mutex::new(OutboundState::with_render_journal(Some(
            journal.clone(),
        ))));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let mut request = mock_delivery(&"x".repeat(4_200));
        std::thread::scope(|scope| {
            let client = scope.spawn(|| {
                let mut lock = None;
                delivery_with_emit(&config, &request, Some(&state), |frame| {
                    if frame["progress"] == true {
                        lock = Some(FileLock::acquire(&journal.with_extension("lock")).unwrap());
                    }
                    Ok(())
                })
            });
            let (stream, _) = mock_request(&listener);
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"message_id":1}}),
            );
            let result = client.join().unwrap();
            assert_eq!(result["ok"], false);
            assert_eq!(result["retryable"], true);
            assert_eq!(result["effect_unknown"], false);
            assert_eq!(result["external_msg_ids"], json!(["1"]));
            assert_eq!(result["error"], "Telegram multipart lock is busy");
        });
        assert_no_sends(&listener);
        let history = read_render_journal(&journal).unwrap();
        assert_eq!(history.entries[0].sent_ids, ["1"]);
        assert_eq!(history.entries[0].sending_chunk, None);
        request["already_sent_ids"] = json!(["1"]);
        request["claim_until_ms"] = json!(now_ms() + 5_000);
        std::thread::scope(|scope| {
            let client = scope.spawn(|| delivery(&config, &request, Some(&state)));
            let (stream, _) = mock_request(&listener);
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"message_id":2}}),
            );
            assert_eq!(client.join().unwrap()["ok"], true);
        });
        assert_completed(&journal, &["1", "2"]);
        assert_no_sends(&listener);
    }

    #[test]
    fn emitted_but_uncommitted_terminal_frame_replays_without_sending() {
        assert_terminal_replay(false);
    }

    #[test]
    fn dropped_terminal_frame_replays_without_sending() {
        assert_terminal_replay(true);
    }

    fn assert_terminal_replay(drop_terminal: bool) {
        let dir = JournalDir::new();
        let journal = dir.journal();
        let state = Arc::new(Mutex::new(OutboundState::with_render_journal(Some(
            journal.clone(),
        ))));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let request = mock_delivery(&"x".repeat(4_200));
        let mut frames = Vec::new();
        let (reader, mut broken_pipe) = std::os::unix::net::UnixStream::pair().unwrap();
        drop(reader);
        let result = std::thread::scope(|scope| {
            let client = scope.spawn(|| {
                delivery_with_emit(&config, &request, Some(&state), |frame| {
                    frames.push(frame.clone());
                    if frame["progress"] == true {
                        let entries = read_render_journal(&journal).unwrap().entries;
                        assert_eq!(entries.len(), 1);
                        assert!(!entries[0].completed);
                        assert_eq!(entries[0].sending_chunk, None);
                        assert_eq!(entries[0].sent_ids, ["1"]);
                        Ok(())
                    } else {
                        assert_completed(&journal, &["1", "2"]);
                        if drop_terminal {
                            let error = writeln!(broken_pipe, "{frame}").unwrap_err();
                            assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
                            Err(error)
                        } else {
                            try_emit(frame)
                        }
                    }
                })
            });
            for message_id in [1, 2] {
                let (stream, _) = mock_request(&listener);
                mock_reply(
                    stream,
                    "200 OK",
                    json!({"ok":true,"result":{"message_id":message_id}}),
                );
            }
            client.join().unwrap()
        });
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0]["progress"], true);
        assert_eq!(frames[0]["external_msg_ids"], json!(["1"]));
        assert_eq!(frames[1], result);
        assert_eq!(result["ok"], true);
        assert_eq!(result.get("progress"), None);
        assert_eq!(result["external_msg_ids"], json!(["1", "2"]));
        drop(state);
        assert_full_replay(&journal, &config, &listener, request);
        submit_acks(
            &journal,
            &config,
            [json!({"op":"on_acked","external_msg_ids":["2"]})],
        );
        assert_eq!(std::fs::read(&journal).unwrap(), b"[]");
    }

    #[test]
    fn failed_intermediate_frame_halts_sends_and_preserves_the_entire_prefix() {
        let dir = JournalDir::new();
        let journal = dir.journal();
        let state = Arc::new(Mutex::new(OutboundState::with_render_journal(Some(
            journal.clone(),
        ))));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let body = format!("**{}**\n{}", "a".repeat(2999), "😀".repeat(2100));
        let mut request = mock_delivery(&body);
        let (text, entities) = render_message("sender", &body);
        let parts: Vec<_> = message_chunks(&text, &entities).collect();
        assert_eq!(parts.len(), 3);
        std::thread::scope(|scope| {
            let client = scope.spawn(|| {
                delivery_with_emit(&config, &request, Some(&state), |frame| {
                    if frame["progress"] == true {
                        let entries = read_render_journal(&journal).unwrap().entries;
                        assert_eq!(entries.len(), 1);
                        assert!(!entries[0].completed);
                        assert_eq!(entries[0].sending_chunk, None);
                        assert_eq!(json!(entries[0].sent_ids), frame["external_msg_ids"]);
                        if entries[0].sent_ids.len() == 2 {
                            return Err(io::ErrorKind::BrokenPipe.into());
                        }
                    }
                    Ok(())
                })
            });
            for (i, part) in parts[..2].iter().enumerate() {
                let (stream, sent) = mock_request(&listener);
                assert_eq!(sent["text"], part.0);
                mock_reply(
                    stream,
                    "200 OK",
                    json!({"ok":true,"result":{"message_id":i+1}}),
                );
            }
            let result = client.join().unwrap();
            assert_eq!(result["ok"], false);
            assert_eq!(result["retryable"], false);
            assert_eq!(result["effect_unknown"], false);
            assert_eq!(result["external_msg_ids"], json!(["1", "2"]));
        });
        assert_no_sends(&listener);
        drop(state);
        let state = Arc::new(Mutex::new(OutboundState::with_render_journal(Some(
            journal.clone(),
        ))));
        request["already_sent_ids"] = json!(["1"]);
        request["claim_until_ms"] = json!(now_ms() + 5_000);
        std::thread::scope(|scope| {
            let client = scope.spawn(|| delivery(&config, &request, Some(&state)));
            let (stream, sent) = mock_request(&listener);
            assert_eq!(sent["text"], parts[2].0);
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"message_id":3}}),
            );
            let result = client.join().unwrap();
            assert_eq!(result["ok"], true);
            assert_eq!(result["external_msg_ids"], json!(["1", "2", "3"]));
        });
        assert_completed(&journal, &["1", "2", "3"]);
        assert_no_sends(&listener);
    }

    #[test]
    fn single_chunk_ack_does_not_create_a_journal_or_lock() {
        let dir = JournalDir::new();
        let journal = dir.journal();
        let state = Arc::new(Mutex::new(OutboundState::with_render_journal(Some(
            journal.clone(),
        ))));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let request = mock_delivery("short");
        std::thread::scope(|scope| {
            let client = scope.spawn(|| delivery(&config, &request, Some(&state)));
            let (stream, _) = mock_request(&listener);
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"message_id":7}}),
            );
            let result = client.join().unwrap();
            assert_eq!(result["ok"], true);
            assert_eq!(result["external_msg_ids"], json!(["7"]));
        });
        assert_eq!(dir.0.read_dir().unwrap().count(), 0);
        submit_acks(
            &journal,
            &config,
            [json!({"op":"on_acked","user_config":{"chatId":"123"},"external_msg_ids":["7"]})],
        );
        assert_eq!(dir.0.read_dir().unwrap().count(), 0);
        assert_no_sends(&listener);
    }

    fn assert_rendered_resume(journal: Option<PathBuf>, rejection: &str, retryable: bool) {
        let mut state = Arc::new(Mutex::new(OutboundState::with_render_journal(
            journal.clone(),
        )));
        let body = format!("**{}**\n{}", "a".repeat(2999), "😀".repeat(2100));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let mut request = mock_delivery(&body);
        let (text, entities) = render_message("sender", &body);
        let parts: Vec<_> = message_chunks(&text, &entities).collect();
        assert_eq!(parts.len(), 3);
        assert!(parts[0].0.ends_with('\n'));
        let failed = std::thread::scope(|scope| {
            let client = scope.spawn(|| delivery(&config, &request, Some(&state)));
            let (stream, sent) = mock_request(&listener);
            assert_eq!(sent["text"], parts[0].0);
            assert!(sent["entities"].is_array());
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"message_id":71}}),
            );
            let (stream, sent) = mock_request(&listener);
            assert_eq!(sent, json!({"chat_id":"123","text":parts[1].0}));
            mock_reply(stream, rejection, json!({"ok":false}));
            let failed = client.join().unwrap();
            assert_eq!(failed["ok"], false);
            assert_eq!(failed["external_msg_ids"], json!(["71"]));
            assert_eq!(failed["retryable"], retryable);
            assert_eq!(failed["effect_unknown"], false);
            failed
        });
        request["already_sent_ids"] = failed["external_msg_ids"].clone();
        request["claim_until_ms"] = json!(now_ms() + 5_000);
        if let Some(path) = journal {
            drop(state);
            assert_eq!(
                read_render_journal(&path).unwrap().entries[0].sending_chunk,
                None
            );
            state = Arc::new(Mutex::new(OutboundState::with_render_journal(Some(path))));
        }
        std::thread::scope(|scope| {
            let client = scope.spawn(|| delivery(&config, &request, Some(&state)));
            for (i, part) in parts[1..].iter().enumerate() {
                let (stream, sent) = mock_request(&listener);
                assert_eq!(sent, json!({"chat_id":"123","text":part.0}));
                mock_reply(
                    stream,
                    "200 OK",
                    json!({"ok":true,"result":{"message_id":72+i}}),
                );
            }
            let result = client.join().unwrap();
            assert_eq!(result["ok"], true);
            assert_eq!(result["external_msg_ids"], json!(["71", "72", "73"]));
        });
    }

    #[test]
    fn delivery_resumes_legacy_chunks_without_reformatting_the_sender_or_body() {
        for (body, suffix) in [
            (format!("**{}**", "a".repeat(4081)), "**".into()),
            (
                format!("{}\n{}", "a".repeat(2100), "b".repeat(4500)),
                "b".repeat(2518),
            ),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let config = mock_config(&listener);
            let dir = JournalDir::new();
            let journal = dir.journal();
            let state = Arc::new(Mutex::new(OutboundState::with_render_journal(Some(
                journal.clone(),
            ))));
            let mut request = mock_delivery(&body);
            request["signal"]["from"] = json!({"title":"work","host_name":"desk.local"});
            request["already_sent_ids"] = json!(["101"]);
            std::thread::scope(|scope| {
                let client = scope.spawn(|| delivery(&config, &request, Some(&state)));
                let (stream, sent) = mock_request(&listener);
                assert_eq!(sent, json!({"chat_id":"123","text":suffix}));
                mock_reply(
                    stream,
                    "200 OK",
                    json!({"ok":true,"result":{"message_id":102}}),
                );
                let result = client.join().unwrap();
                assert_eq!(result["ok"], true);
                assert_eq!(result["external_msg_ids"], json!(["101", "102"]));
            });
            assert!(!journal.exists());
            assert_no_sends(&listener);
        }
    }

    #[test]
    fn legacy_resume_and_control_skip_middle_and_trailing_blank_chunks() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let first = format!("Cito · sender\n\n{}", "a".repeat(4081));
        let middle = "😀".repeat(2048);
        let blank = " ".repeat(4096);
        let last = "b".repeat(4096);
        let text = format!("{first}{blank}{middle}{last}{blank}");
        let mut request = mock_delivery(text.strip_prefix("Cito · sender\n\n").unwrap());
        request["already_sent_ids"] = json!(["1"]);
        std::thread::scope(|scope| {
            let client = scope.spawn(|| delivery(&config, &request, None));
            let (stream, sent) = mock_request(&listener);
            assert_eq!(sent, json!({"chat_id":"123","text":middle}));
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"message_id":2}}),
            );
            let (stream, sent) = mock_request(&listener);
            assert_eq!(sent, json!({"chat_id":"123","text":last}));
            mock_reply(stream, "408 Request Timeout", json!({"ok":false}));
            let result = client.join().unwrap();
            assert_eq!(result["retryable"], true);
            assert_eq!(result["external_msg_ids"], json!(["1", "2"]));
        });
        request["already_sent_ids"] = json!(["1", "2"]);
        std::thread::scope(|scope| {
            let client = scope.spawn(|| delivery(&config, &request, None));
            let (stream, sent) = mock_request(&listener);
            assert_eq!(sent, json!({"chat_id":"123","text":last}));
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"message_id":3}}),
            );
            let result = client.join().unwrap();
            assert_eq!(result["ok"], true);
            assert_eq!(result["external_msg_ids"], json!(["1", "2", "3"]));
        });
        std::thread::scope(|scope| {
            let client = scope.spawn(|| send(&config, "123", &text, now_ms() + 5_000, None));
            for expected in [&first, &middle, &last] {
                let (stream, sent) = mock_request(&listener);
                assert_eq!(sent, json!({"chat_id":"123","text":expected}));
                mock_reply(
                    stream,
                    "200 OK",
                    json!({"ok":true,"result":{"message_id":4}}),
                );
            }
            client.join().unwrap().unwrap();
        });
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
                    "Cito · sender\n\n{}{}",
                    "a".repeat(prefix),
                    if prefix == 4080 { "\n" } else { "" }
                );
                assert_eq!(
                    sent,
                    json!({"chat_id":"123","text":first_text,"entities":[
                        {"type":"bold","offset":0,"length":13}, {"type":"pre","offset":15,"length":4081}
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
                    mock_reply(stream, "408 Request Timeout", json!({"ok":false}));
                }
                client.join().unwrap()
            });
            assert_eq!(first["external_msg_ids"], json!(["101"]));
            assert_eq!(first["ok"], tail_wire.is_none());
            if let Some(expected) = tail_wire {
                assert_eq!(first["retryable"], true);
                request["already_sent_ids"] = first["external_msg_ids"].clone();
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
                        "Cito · sender\n\n(a/b)²; (a/b)ᵢ; (a/b)²; (a/b)²ᵢ; (a/b)ᵢ²; a/(b²); a/(bᵢ); a/b + 1; ",
                        "(a/b)²; (a/b)ᵢ; (a/b)ᵢ; (a/b)²; (a/b)²ᵢ; a/(b²); a ²; (a/b)²ᵢ;  a  b "
                    ),
                    "entities":[{"type":"bold","offset":0,"length":13}]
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
                assert_eq!(failure.retryable, retryable, "{method} {kind:?}");
                assert_eq!(failure.effect_unknown, effect_unknown, "{method} {kind:?}");
            }
        }
        let bad_config = json!({"botToken":"123:private","apiBaseUrl":"http://["});
        let failure = api(&bad_config, "sendMessage", json!({})).unwrap_err();
        assert_eq!(
            failure.message,
            "Telegram sendMessage request failed (invalid URL)"
        );
        assert!(!failure.effect_unknown && !failure.retryable);
    }

    #[test]
    fn sends_close_keep_alive_connections_but_polls_reuse_them() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;
        use std::os::fd::AsRawFd;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = json!({"botToken":"test-token","apiBaseUrl":format!("http://{}",listener.local_addr().unwrap())});
        let client = std::thread::spawn(move || {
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
        });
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
    fn poll_success_requires_an_updates_array() {
        for reply in [
            json!({"ok":true}),
            json!({"ok":true,"result":null}),
            json!({"ok":true,"result":{"update_id":42}}),
        ] {
            let error = api_result("getUpdates", reply).unwrap_err();
            assert!(error.retryable);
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
    fn polling_hysteresis_backoff_and_permanent_auth_errors() {
        let failure = |status: Option<u16>, message: &str| ApiFailure {
            message: message.into(),
            status,
            retryable: false,
            effect_unknown: false,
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
    fn send_message_5xx_and_incomplete_classify_as_effect_unknown() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;
        let err_502 = api_result(
            "sendMessage",
            json!({"ok":false,"error_code":502,"description":"Bad gateway"}),
        )
        .unwrap_err();
        assert_eq!(err_502.status, Some(502));
        assert!(err_502.effect_unknown);
        assert!(!err_502.retryable);
        let poll_502 = api_result(
            "getUpdates",
            json!({"ok":false,"error_code":502,"description":"Bad gateway"}),
        )
        .unwrap_err();
        assert_eq!(poll_502.status, Some(502));
        assert!(!poll_502.effect_unknown);
        assert!(poll_502.retryable);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = json!({"botToken":"111:test","apiBaseUrl":format!("http://{}",listener.local_addr().unwrap())});
        let worker = std::thread::spawn(move || {
            for mode in ["500", "incomplete"] {
                let (mut stream, _) = listener.accept().unwrap();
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
                if mode == "500" {
                    let body =
                        json!({"ok":false,"error_code":500,"description":"Internal"}).to_string();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                } else {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: 50\r\nConnection: close\r\n\r\n{{\"ok\":true"
                    );
                }
            }
        });
        for id in ["d1", "d2"] {
            let res = delivery(
                &config,
                &json!({"delivery_id":id,"claim_until_ms":now_ms()+10_000,"config":{"chatId":"9"},"signal":{"message":"hi"}}),
                None,
            );
            assert_eq!(res["ok"], false);
            assert_eq!(res["effect_unknown"], true);
            assert_eq!(res["retryable"], false);
        }
        worker.join().unwrap();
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
        let worker = std::thread::spawn(move || {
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
        });
        let state = Arc::new(Mutex::new(OutboundState::default()));
        let first = delivery(
            &config,
            &json!({"delivery_id":"d1","claim_until_ms":now_ms()+10_000,"config":{"chatId":"chatA"},"signal":{"message":"one"}}),
            Some(&state),
        );
        assert_eq!(first["ok"], false);
        assert_eq!(first["retryable"], true);
        assert_eq!(first["retry_after"], 30);
        // Sibling send to same bot+chat must not hit HTTP.
        let sibling = delivery(
            &config,
            &json!({"delivery_id":"d2","claim_until_ms":now_ms()+10_000,"config":{"chatId":"chatA"},"signal":{"message":"two"}}),
            Some(&state),
        );
        assert_eq!(sibling["ok"], false);
        assert_eq!(sibling["retryable"], true);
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
    fn idempotent_pairing_receipt_and_one_week_update_id_rollover() {
        let mut runtime = Runtime {
            outbound: Outbound::new(OutboundState::default()),
            config: json!({"botToken":"111:first"}),
            inbound_mode: "primary".into(),
            cursor: 500_000_000,
            last_update_ms: now_ms() - 604_800_000,
            pending: VecDeque::new(),
            reply_chats: HashMap::new(),
            pair_chats: HashMap::new(),
        };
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
    fn sender_title_is_disambiguated_by_meaningful_host() {
        let sender = |from| format_sender(&from, SenderLayout::Current);
        assert_eq!(sender(json!({"title":"work"})), "work");
        assert_eq!(
            sender(json!({"title":"  work\nreview  ","host_name":"  desk.LoCaL  "})),
            "work review · desk"
        );
        assert_eq!(
            sender(json!({"title":"work at desk","host_name":"desk.local"})),
            "work at desk"
        );
        for host in [" ", "HUB.local", "local", "MAC"] {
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
        assert_eq!(sender(json!({})), "sender");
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
        let mut runtime = Runtime {
            outbound: Outbound::new(OutboundState::default()),
            config: json!({"botToken":"first"}),
            inbound_mode: "primary".into(),
            cursor: 20,
            last_update_ms: 0,
            pending: VecDeque::new(),
            reply_chats: HashMap::new(),
            pair_chats: HashMap::new(),
        };
        runtime.request(json!({"op":"configure","hub_config":{"botToken":"first"},"cursor":"10"}));
        assert_eq!(runtime.cursor, 20);
        runtime.pending.push_back(Pending {
            cursor: 21,
            key: Some("pending".into()),
            done: false,
        });
        runtime.request(json!({"op":"configure","hub_config":{"botToken":"first"},"cursor":"30"}));
        assert_eq!(runtime.cursor, 30);
        assert_eq!(runtime.pending.len(), 1);
        runtime
            .request(json!({"op":"configure","hub_config":{"botToken":"second"},"cursor":"999"}));
        assert_eq!(runtime.cursor, 0);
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
