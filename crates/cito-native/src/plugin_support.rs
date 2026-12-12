use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub type Result<T> = std::result::Result<T, String>;

pub const MAX_WAKE_RECEIPTS: usize = 128;
const WAKE_RESERVATION_TTL_MS: u64 = 1_800_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeReceipt {
    InFlight,
    Confirmed,
}

impl WakeReceipt {
    fn from_bool(confirmed: bool) -> Self {
        if confirmed {
            Self::Confirmed
        } else {
            Self::InFlight
        }
    }

    fn from_label(label: &Value) -> Option<Self> {
        match label.as_str()? {
            "in_flight" => Some(Self::InFlight),
            "confirmed" => Some(Self::Confirmed),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::InFlight => "in_flight",
            Self::Confirmed => "confirmed",
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum StoredWakeReceipt {
    // Legacy reservations have no timestamp; their age cannot be inferred.
    InFlight(Option<u64>),
    Confirmed,
}

impl StoredWakeReceipt {
    fn decode(status: WakeReceipt, reserved_at: Option<&Value>) -> Option<Self> {
        match (status, reserved_at) {
            (WakeReceipt::InFlight, Some(at)) => Some(Self::InFlight(Some(at.as_u64()?))),
            (WakeReceipt::InFlight, None) => Some(Self::InFlight(None)),
            (WakeReceipt::Confirmed, None) => Some(Self::Confirmed),
            (WakeReceipt::Confirmed, Some(_)) => None,
        }
    }

    fn status(self) -> WakeReceipt {
        match self {
            Self::InFlight(_) => WakeReceipt::InFlight,
            Self::Confirmed => WakeReceipt::Confirmed,
        }
    }

    fn reserved_at(self) -> Option<u64> {
        match self {
            Self::InFlight(at) => at,
            Self::Confirmed => None,
        }
    }

    fn is_stale(self, now: u64) -> bool {
        self.reserved_at()
            .is_some_and(|at| now.saturating_sub(at) > WAKE_RESERVATION_TTL_MS)
    }
}

// Only confirmed receipts are evicted for rollback. Stale reservations expire
// independently and aren't restored by a rejected submission.
pub type EvictedWakeReceipt = (usize, (String, WakeReceipt));

/// Insertion-ordered receipts. Callers own locking, persistence, and submission.
#[derive(Clone, Debug, Default)]
pub struct WakeReceiptLedger {
    entries: Vec<(String, StoredWakeReceipt)>,
}

impl WakeReceiptLedger {
    pub fn lookup(&self, batch_id: &str) -> Option<WakeReceipt> {
        self.lookup_at(batch_id, now_ms())
    }

    fn lookup_at(&self, batch_id: &str, now: u64) -> Option<WakeReceipt> {
        self.entries
            .iter()
            .find(|(id, receipt)| id == batch_id && !receipt.is_stale(now))
            .map(|(_, receipt)| receipt.status())
    }

    /// Reserve a new ID after reclaiming stale entries. Use `lookup` to handle replays first.
    /// `ledger_name` names the ledger in diagnostics (e.g. "Sample wake receipt ledger").
    pub fn reserve(
        &mut self,
        batch_id: &str,
        ledger_name: &str,
    ) -> Result<Option<EvictedWakeReceipt>> {
        self.reserve_at(batch_id, ledger_name, now_ms())
    }

    fn reserve_at(
        &mut self,
        batch_id: &str,
        ledger_name: &str,
        now: u64,
    ) -> Result<Option<EvictedWakeReceipt>> {
        if self.lookup_at(batch_id, now).is_some() {
            return Err(format!("{ledger_name} already contains this batch"));
        }
        self.entries.retain(|(_, receipt)| !receipt.is_stale(now));
        let evicted = if self.entries.len() == MAX_WAKE_RECEIPTS {
            let index = self
                .entries
                .iter()
                .position(|(_, receipt)| matches!(receipt, StoredWakeReceipt::Confirmed))
                .ok_or_else(|| format!("{ledger_name} is full of unconfirmed sends"))?;
            let (id, receipt) = self.entries.remove(index);
            Some((index, (id, receipt.status())))
        } else {
            None
        };
        self.entries
            .push((batch_id.to_owned(), StoredWakeReceipt::InFlight(Some(now))));
        Ok(evicted)
    }

    /// Return whether the reservation exists; confirming it again is harmless.
    pub fn confirm(&mut self, batch_id: &str) -> bool {
        let Some((_, receipt)) = self.entries.iter_mut().find(|(id, _)| id == batch_id) else {
            return false;
        };
        *receipt = StoredWakeReceipt::Confirmed;
        true
    }

    /// Undo an in-flight reservation only when submission is known not to have happened.
    /// If reloaded before rollback, restore the evicted receipt only if still absent.
    pub fn rollback(&mut self, batch_id: &str, evicted: Option<EvictedWakeReceipt>) -> bool {
        let Some(index) = self
            .entries
            .iter()
            .position(|(id, receipt)| id == batch_id && receipt.status() == WakeReceipt::InFlight)
        else {
            return false;
        };
        self.entries.remove(index);
        if let Some((index, (id, receipt))) = evicted {
            if !self.entries.iter().any(|(existing, _)| *existing == id) {
                let receipt = match receipt {
                    WakeReceipt::Confirmed => StoredWakeReceipt::Confirmed,
                    WakeReceipt::InFlight => StoredWakeReceipt::InFlight(None),
                };
                self.entries
                    .insert(index.min(self.entries.len()), (id, receipt));
            }
        }
        true
    }

    fn from_entries<'a>(
        entries: impl ExactSizeIterator<Item = Option<(&'a str, StoredWakeReceipt)>>,
    ) -> Option<Self> {
        if entries.len() > MAX_WAKE_RECEIPTS {
            return None;
        }
        let mut ledger = Self {
            entries: Vec::with_capacity(entries.len()),
        };
        for entry in entries {
            let (id, receipt) = entry?;
            if ledger.entries.iter().any(|(existing, _)| existing == id) {
                return None;
            }
            ledger.entries.push((id.to_owned(), receipt));
        }
        Some(ledger)
    }

    fn from_rows(value: &Value, decode: impl Fn(&Value) -> Option<WakeReceipt>) -> Option<Self> {
        Self::from_entries(value.as_array()?.iter().map(|row| {
            let (id, status, reserved_at) = match row.as_array()?.as_slice() {
                [id, status] => (id, status, None),
                [id, status, reserved_at] => (id, status, Some(reserved_at)),
                _ => return None,
            };
            Some((
                id.as_str()?,
                StoredWakeReceipt::decode(decode(status)?, reserved_at)?,
            ))
        }))
    }

    fn to_rows(&self, encode: impl Fn(WakeReceipt) -> Value) -> Value {
        self.entries
            .iter()
            .map(|(id, receipt)| {
                let status = encode(receipt.status());
                match receipt.reserved_at() {
                    Some(at) => json!([id, status, at]),
                    None => json!([id, status]),
                }
            })
            .collect()
    }

    /// Decode string-status rows with an optional reservation timestamp in milliseconds.
    /// A missing/null field is empty.
    pub fn from_string_rows(value: &Value) -> Option<Self> {
        if value.is_null() {
            return Some(Self::default());
        }
        Self::from_rows(value, WakeReceipt::from_label)
    }

    pub fn to_string_rows(&self) -> Value {
        self.to_rows(|receipt| json!(receipt.label()))
    }

    /// Decode boolean-status rows with an optional reservation timestamp in milliseconds.
    /// The caller handles a missing file separately.
    pub fn from_bool_rows(value: &Value) -> Option<Self> {
        Self::from_rows(value, |receipt| {
            receipt.as_bool().map(WakeReceipt::from_bool)
        })
    }

    pub fn to_bool_rows(&self) -> Value {
        self.to_rows(|receipt| json!(receipt == WakeReceipt::Confirmed))
    }

    /// Decode a status map paired with its explicit insertion order.
    pub fn from_ordered_object(value: &Value) -> Option<Self> {
        let order = value["batch_order"].as_array()?;
        let receipts = value["batches"].as_object()?;
        if order.len() != receipts.len() {
            return None;
        }
        Self::from_entries(order.iter().map(|id| {
            let id = id.as_str()?;
            let receipt = receipts.get(id)?;
            let (status, reserved_at) = match receipt.as_array() {
                Some(parts) => {
                    let [status, reserved_at] = parts.as_slice() else {
                        return None;
                    };
                    (status, Some(reserved_at))
                }
                None => (receipt, None),
            };
            Some((
                id,
                StoredWakeReceipt::decode(WakeReceipt::from_label(status)?, reserved_at)?,
            ))
        }))
    }

    /// Replace only receipt fields, preserving the surrounding application state.
    pub fn write_ordered_object(&self, object: &mut serde_json::Map<String, Value>) {
        object.insert(
            "batch_order".into(),
            self.entries.iter().map(|(id, _)| json!(id)).collect(),
        );
        object.insert(
            "batches".into(),
            Value::Object(
                self.entries
                    .iter()
                    .map(|(id, receipt)| {
                        let status = receipt.status().label();
                        let value = match receipt.reserved_at() {
                            Some(at) => json!([status, at]),
                            None => json!(status),
                        };
                        (id.clone(), value)
                    })
                    .collect(),
            ),
        );
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
pub const EPOCH_MILLIS_THRESHOLD: u64 = 100_000_000_000;
pub const MILLIS_PER_SECOND: u64 = 1_000;

/// Normalize a provider timestamp whose integer does not carry a unit.
pub fn normalize_epoch_ms(value: u64) -> u64 {
    if value < EPOCH_MILLIS_THRESHOLD {
        value * MILLIS_PER_SECOND
    } else {
        value
    }
}

/// Parse RFC 3339 into nonnegative Unix epoch milliseconds, truncating sub-ms
/// precision. Leap seconds are not supported.
pub fn parse_rfc3339_ms(raw: &str) -> Option<u64> {
    fn decimal(digits: &[u8]) -> Option<i64> {
        digits.iter().try_fold(0, |n, &digit| {
            digit
                .is_ascii_digit()
                .then(|| n * 10 + i64::from(digit - b'0'))
        })
    }

    let (raw, mut zone) = raw.as_bytes().split_at_checked(19)?;
    if raw[4] != b'-'
        || raw[7] != b'-'
        || !matches!(raw[10], b'T' | b't')
        || raw[13] != b':'
        || raw[16] != b':'
    {
        return None;
    }
    let year = decimal(&raw[..4])?;
    let month = usize::try_from(decimal(&raw[5..7])?).ok()?;
    let day = decimal(&raw[8..10])?;
    let hour = decimal(&raw[11..13])?;
    let minute = decimal(&raw[14..16])?;
    let second = decimal(&raw[17..19])?;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let months = [
        31,
        28 + i64::from(leap),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let index = month.checked_sub(1)?;
    if !(1..=*months.get(index)?).contains(&day) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }

    let mut millis = 0;
    if let Some(fraction) = zone.strip_prefix(b".") {
        let len = fraction.iter().take_while(|d| d.is_ascii_digit()).count();
        if len == 0 {
            return None;
        }
        let width = len.min(3);
        millis = decimal(&fraction[..width])? * [100, 10, 1][width - 1];
        zone = &fraction[len..];
    }
    let offset = match zone {
        [b'Z' | b'z'] => 0,
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] => {
            let hours = decimal(&[*h1, *h2])?;
            let minutes = decimal(&[*m1, *m2])?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            (hours * 3600 + minutes * 60) * if *sign == b'+' { 1 } else { -1 }
        }
        _ => return None,
    };
    let days_before_year = |year: i64| {
        let y = year - 1;
        365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400)
    };
    let days =
        days_before_year(year) - days_before_year(1970) + months[..index].iter().sum::<i64>() + day
            - 1;
    let utc_seconds = days * 86_400 + hour * 3600 + minute * 60 + second - offset;
    u64::try_from(utc_seconds * MILLIS_PER_SECOND as i64 + millis).ok()
}

/// Opaque identifiers retain their wire bytes; blank carriers supply no identity.
pub fn raw_str_at<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)?.as_str().filter(|s| !s.trim().is_empty())
}
pub fn str_at<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}
pub fn env_value(req: &Value, key: &str) -> Option<String> {
    req.get("env")
        .and_then(|v| v.get(key))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| std::env::var(key).ok())
}
// Plugin-side process matching uses the current transport profile.
fn transport_plugins() -> Option<crate::plugins::LoadedPlugins> {
    let dir = crate::plugins::state_dir_from_env().ok()?;
    Some(crate::plugins::load_plugins_readonly(&dir))
}

/// Admit only flat, allowlisted non-blank strings; retain opaque value bytes.
pub(crate) fn caller_env_from<'a>(
    keys: impl Iterator<Item = &'a str>,
    get: impl Fn(&str) -> Option<String>,
) -> Value {
    Value::Object(
        keys.filter_map(|key| {
            let value = get(key)?;
            (!value.trim().is_empty()).then(|| (key.into(), Value::String(value)))
        })
        .collect(),
    )
}

pub const DEFAULT_DAEMON_PORT: u16 = 4290;

pub fn resolve_daemon_port(env: Option<&str>, configured: Option<&Value>) -> Result<u16> {
    let configured = configured
        .map(|value| {
            value
                .as_u64()
                .and_then(|p| u16::try_from(p).ok())
                .filter(|p| *p > 0)
                .ok_or("daemonPort must be an integer in 1..65535")
        })
        .transpose()?;
    match env {
        Some(value) => value
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|p| *p > 0)
            .ok_or_else(|| "CITO_DAEMON_PORT must be an integer in 1..65535".into()),
        None => Ok(configured.unwrap_or(DEFAULT_DAEMON_PORT)),
    }
}
/// Native profile entrypoints require a home directory, including for per-user
/// registrations that do not live under the provider's configurable root.
/// Check the effective request-over-process environment before resolving paths.
pub fn admit_plugin_request(req: &Value) -> Result<()> {
    if env_value(req, "HOME").is_none_or(|s| s.trim().is_empty()) {
        return Err("HOME must not be empty".into());
    }
    let path_key = |key: &str| {
        matches!(key, "CITO_CONFIG_PATH" | "CITO_STATE_DIR")
            || (key.starts_with("CITO_") && key.ends_with("_HOME"))
    };
    if let Some(vars) = req["env"].as_object() {
        for (key, value) in vars {
            if path_key(key) && value.as_str().is_none_or(|s| s.trim().is_empty()) {
                return Err(format!("{key} must not be empty"));
            }
        }
    }
    for (key, value) in std::env::vars_os() {
        if let Some(key) = key.to_str().filter(|k| path_key(k)) {
            if req["env"].get(key).is_none() && value.to_string_lossy().trim().is_empty() {
                return Err(format!("{key} must not be empty"));
            }
        }
    }
    if req["state_dir"]
        .as_str()
        .is_some_and(|s| s.trim().is_empty())
    {
        return Err("state_dir must not be empty".into());
    }
    // A hook or a one-shot request can select a different profile from its launcher.
    PROCESS_PLUGINS.get_or_init(|| Some(crate::plugins::load_plugins_readonly(&state(req))));
    Ok(())
}

pub fn home(req: &Value) -> PathBuf {
    PathBuf::from(env_value(req, "HOME").expect("native profile requires HOME"))
}
pub fn random_uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::getrandom(&mut bytes).is_err() {
        let t = now_ms().to_le_bytes();
        let p = std::process::id().to_le_bytes();
        bytes[0..8].copy_from_slice(&t);
        bytes[8..12].copy_from_slice(&p);
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3],
        bytes[4], bytes[5],
        bytes[6], bytes[7],
        bytes[8], bytes[9],
        bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

/// Generates cryptographic tokens without masking an entropy-source failure.
pub fn try_random_hex(bytes_len: usize) -> Result<String> {
    let mut bytes = vec![0u8; bytes_len];
    getrandom::getrandom(&mut bytes).map_err(|e| e.to_string())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Best-effort identifiers for temporary paths; use try_random_hex for secrets.
pub fn random_hex(bytes_len: usize) -> String {
    try_random_hex(bytes_len).unwrap_or_else(|_| {
        (0..bytes_len)
            .map(|i| format!("{:02x}", ((now_ms() as usize).wrapping_add(i * 31)) as u8))
            .collect()
    })
}

pub fn expand_home_path(value: &str, home: &Path) -> PathBuf {
    if value == "~" {
        home.to_path_buf()
    } else if let Some(rest) = value.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(value)
    }
}
pub fn expand(req: &Value, value: &str) -> PathBuf {
    {
        let p = expand_home_path(value, &home(req));
        if p.is_absolute() {
            p
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("/"))
                .join(p)
        }
    }
}
pub fn state(req: &Value) -> PathBuf {
    raw_str_at(req, "state_dir")
        .map(|s| expand(req, s))
        .or_else(|| env_value(req, "CITO_STATE_DIR").map(|s| expand(req, &s)))
        .unwrap_or_else(|| home(req).join(".cito"))
}

pub fn activity_ledger_path(req: &Value, harness: &str, sid: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    state(req)
        .join("activity")
        .join(harness)
        .join(format!("{:x}.json", Sha256::digest(sid.as_bytes())))
}

/// Quote a single literal argument for a POSIX shell.
pub fn shell_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\\''"))
}

/// Resolve even an absent leaf, retaining links and directories needed by `..`.
pub(crate) fn profile_target(path: &Path, mut preserve: impl FnMut(&Path)) -> Result<PathBuf> {
    use std::path::Component;
    let mut remaining = std::path::absolute(path).map_err(|e| e.to_string())?;
    let mut resolved = PathBuf::new();
    for _ in 0..=40 {
        let mut components = remaining.components();
        let mut next = None;
        while let Some(part) = components.next() {
            if part == Component::ParentDir {
                preserve(&resolved);
                resolved.pop();
                continue;
            }
            resolved.push(part);
            match fs::read_link(&resolved) {
                Ok(link) => {
                    preserve(&resolved);
                    resolved.pop();
                    next = Some(link.join(components.as_path()));
                    break;
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::InvalidInput | std::io::ErrorKind::NotFound
                    ) => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        match next {
            Some(path) => remaining = path,
            None => return Ok(resolved),
        }
    }
    Err("Too many symlinks in profile path".into())
}

/// Paths that keep a profile addressable when removing its containing runtime tree.
pub fn profile_keep(config: &Path, root: &Path) -> Result<Vec<PathBuf>> {
    let mut keep = Vec::new();
    let target = profile_target(config, |p| keep.push(p.to_owned()))?;
    if target.starts_with(root) {
        let name = target
            .file_name()
            .ok_or("Missing config filename")?
            .to_string_lossy();
        let prefix = format!("{name}.bak.");
        let parent = target.parent().ok_or("Missing config directory")?;
        if parent.try_exists().map_err(|e| e.to_string())? {
            for entry in fs::read_dir(parent).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                if entry.file_name().to_string_lossy().starts_with(&prefix) {
                    keep.push(entry.path());
                }
            }
        }
        keep.push(target.with_file_name(format!("{name}.cito.lock")));
        keep.push(target.with_file_name(format!("{name}.lock")));
        keep.push(target);
    }
    Ok(keep)
}

// Descend only into ancestors of a protected path; never follow symlinks.
fn remove_dir_all_with_retry(path: &Path) -> std::io::Result<()> {
    use std::io::ErrorKind;
    let mut retries = 7;
    loop {
        match fs::remove_dir_all(path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) if error.kind() == ErrorKind::DirectoryNotEmpty && retries > 0 => {
                retries -= 1;
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(error) => return Err(error),
        }
    }
}

pub fn remove_except(path: &Path, keep: &[PathBuf]) -> std::io::Result<bool> {
    if keep.iter().any(|p| p == path) {
        return Ok(false);
    }
    if !fs::symlink_metadata(path)?.is_dir() {
        fs::remove_file(path)?;
    } else if !keep.iter().any(|p| p.starts_with(path)) {
        // Atomically move the tree aside so a concurrent worker cannot keep
        // repopulating the original path while it is being deleted.
        use std::io::ErrorKind;
        if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
            let name = name.to_string_lossy();
            let tombstone = parent.join(format!(
                ".{name}.removing.{}.{}",
                std::process::id(),
                random_uuid_v4()
            ));
            match fs::rename(path, &tombstone) {
                Ok(()) => remove_dir_all_with_retry(&tombstone)?,
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(true),
                Err(_) => remove_dir_all_with_retry(path)?,
            }
        } else {
            remove_dir_all_with_retry(path)?;
        }
    } else {
        let mut removed = false;
        for entry in fs::read_dir(path)? {
            removed |= remove_except(&entry?.path(), keep)?;
        }
        return Ok(removed);
    }
    Ok(true)
}

pub fn remove_setup_runtime(
    req: &Value,
    directory: &str,
    socket_prefix: Option<&str>,
) -> Result<()> {
    if req["op"] != "setup_remove" || req["dry_run"] == true {
        return Ok(());
    }
    let root = publication_target(&state(req))?;
    let config = env_value(req, "CITO_CONFIG_PATH")
        .map(|s| expand(req, &s))
        .unwrap_or_else(|| root.join("config.json"));
    let keep = profile_keep(&config, &root)?;
    match remove_except(&root.join(directory), &keep) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.to_string()),
    }
    if let Some(prefix) = socket_prefix {
        let entries = match fs::read_dir(root.join("sockets")) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.to_string()),
        };
        for entry in entries {
            let entry = entry.map_err(|e| e.to_string())?;
            if entry.file_name().to_string_lossy().starts_with(prefix)
                && !keep.contains(&entry.path())
            {
                match fs::remove_file(entry.path()) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.to_string()),
                }
            }
        }
    }
    Ok(())
}
pub fn config_home(req: &Value, env: &str, default: &str) -> PathBuf {
    expand(req, &env_value(req, env).unwrap_or_else(|| default.into()))
}
pub fn validate_session(s: &str) -> Result<String> {
    if s.is_empty()
        || s.len() > 128
        || !s.as_bytes()[0].is_ascii_alphanumeric()
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err("Invalid session identifier".into());
    }
    Ok(s.into())
}
pub fn error(code: &str, message: impl ToString) -> Value {
    json!({"ok":false,"error_code":code,"message":message.to_string()})
}
pub fn emit(v: &Value) {
    let out = std::io::stdout();
    let mut lock = out.lock();
    let _ = writeln!(lock, "{v}");
    let _ = lock.flush();
}
pub fn one_shot(handler: fn(&Value) -> Result<Value>) {
    let mut line = String::new();
    let result = std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| e.to_string())
        .and_then(|_| serde_json::from_str(&line).map_err(|e| e.to_string()))
        .and_then(|r| handler(&r));
    emit(&result.unwrap_or_else(|e| error("PLUGIN_EXEC_FAILED", e)));
}

// Unlink only while holding the lock. Waiters retry if the path no longer names
// their locked inode, so cleanup cannot split concurrent read/modify/write owners.
pub struct FileLock {
    _file: File,
}

enum LockMode<'a> {
    Exclusive(Option<&'a mut dyn FnMut() -> Result<()>>),
    TryExclusive,
    Shared,
}

impl FileLock {
    pub fn acquire(path: &Path) -> Result<Self> {
        Self::acquire_exclusive(path, None)
    }

    pub(crate) fn acquire_interruptible(
        path: &Path,
        wait: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Self> {
        Self::acquire_exclusive(path, Some(wait))
    }

    pub fn try_acquire_exclusive(path: &Path) -> Result<Option<Self>> {
        Self::acquire_inner(path, LockMode::TryExclusive)
    }

    /// Acquire a shared lock without waiting for an exclusive holder.
    pub fn try_acquire_shared(path: &Path) -> Result<Option<Self>> {
        Self::acquire_inner(path, LockMode::Shared)
    }

    fn acquire_exclusive(
        path: &Path,
        wait: Option<&mut dyn FnMut() -> Result<()>>,
    ) -> Result<Self> {
        Self::acquire_inner(path, LockMode::Exclusive(wait))?.ok_or_else(|| "Lock is busy".into())
    }

    fn acquire_inner(path: &Path, mut mode: LockMode<'_>) -> Result<Option<Self>> {
        use std::io::ErrorKind::{Interrupted, NotFound, WouldBlock};
        let flags = match &mode {
            LockMode::Exclusive(None) => libc::LOCK_EX,
            LockMode::Exclusive(Some(_)) | LockMode::TryExclusive => libc::LOCK_EX | libc::LOCK_NB,
            LockMode::Shared => libc::LOCK_SH | libc::LOCK_NB,
        };
        if let Some(p) = path.parent() {
            fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        loop {
            let f = OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(path)
                .map_err(|e| format!("Cannot lock {}: {e}", path.display()))?;
            let held = f.metadata().map_err(|e| e.to_string())?;
            if !held.is_file() {
                return Err("Lock is not a regular file".into());
            }
            // SAFETY: flock borrows this live descriptor; closing it releases the lock.
            if unsafe { libc::flock(f.as_raw_fd(), flags) } != 0 {
                let error = std::io::Error::last_os_error();
                match (&mut mode, error.kind()) {
                    (LockMode::Exclusive(Some(wait)), Interrupted | WouldBlock) => wait()?,
                    (LockMode::Shared | LockMode::TryExclusive, WouldBlock) => return Ok(None),
                    (_, Interrupted) => {}
                    _ => return Err(error.to_string()),
                }
                continue;
            }
            match fs::symlink_metadata(path) {
                Ok(m) if m.is_file() && m.dev() == held.dev() && m.ino() == held.ino() => {
                    return Ok(Some(Self { _file: f }));
                }
                Ok(m) if m.file_type().is_symlink() => return Err("Lock path is a symlink".into()),
                Ok(_) => {}
                Err(e) if e.kind() == NotFound => {}
                Err(e) => return Err(e.to_string()),
            }
            if let LockMode::Exclusive(Some(wait)) = &mut mode {
                wait()?;
            }
        }
    }
}
use std::os::unix::fs::OpenOptionsExt;
fn clean_sidecars(path: &Path) {
    let Some(parent) = path.parent() else { return };
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return;
    };
    let bak_prefix = format!("{name}.bak.");
    let tmp_prefix = format!("{name}.tmp-");
    if let Ok(entries) = fs::read_dir(parent) {
        for entry in entries.flatten() {
            let fname = entry.file_name().to_string_lossy().into_owned();
            if fname.starts_with(&bak_prefix) || fname.starts_with(&tmp_prefix) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}
pub fn publication_target(path: &Path) -> Result<PathBuf> {
    match path.canonicalize() {
        Ok(target) => return Ok(target),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.to_string()),
    }
    let absolute = std::path::absolute(path).map_err(|e| e.to_string())?;
    let parent = absolute.parent().ok_or("Missing publication parent")?;
    let parent = parent.canonicalize().unwrap_or_else(|_| parent.to_owned());
    match fs::read_link(&absolute) {
        Ok(link) => {
            let target = parent.join(link);
            if target.is_symlink() {
                return Err("Cannot publish through multiple dangling symlinks".into());
            }
            Ok(target)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok(parent.join(absolute.file_name().ok_or("Missing publication filename")?))
        }
        Err(e) => Err(e.to_string()),
    }
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    atomic_write_with_mode(path, bytes, None)
}

/// Publish with an explicit final mode, or preserve the target mode when absent.
pub fn atomic_write_with_mode(path: &Path, bytes: &[u8], mode: Option<u32>) -> Result<()> {
    atomic_write_checked(path, bytes, mode, || Ok(()))
}

/// Login publication rechecks its deadline after staging and before the rename.
pub fn atomic_write_checked(
    path: &Path,
    bytes: &[u8],
    mode: Option<u32>,
    before_rename: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let target = publication_target(path)?;
    let path = target.as_path();
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    let mut tmp_name = path.as_os_str().to_os_string();
    static NEXT_TEMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    tmp_name.push(format!(
        ".tmp-{}-{}-{}",
        std::process::id(),
        now_ms(),
        NEXT_TEMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let tmp = PathBuf::from(tmp_name);
    let permissions = mode
        .map(fs::Permissions::from_mode)
        .or_else(|| fs::metadata(path).ok().map(|m| m.permissions()))
        .unwrap_or_else(|| fs::Permissions::from_mode(0o600));
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| e.to_string())?;
    let r = (|| {
        f.write_all(bytes).map_err(|e| e.to_string())?;
        f.set_permissions(permissions).map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())?;
        before_rename()?;
        fs::rename(&tmp, path).map_err(|e| e.to_string())
    })();
    if r.is_err() {
        let _ = fs::remove_file(tmp);
    }
    r
}
pub fn read_optional(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}
pub fn read_optional_bytes(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}
pub fn read_json(path: &Path) -> Result<Value> {
    let Some(s) = read_optional(path)? else {
        return Ok(json!({}));
    };
    let v: Value =
        serde_json::from_str(&s).map_err(|e| format!("Invalid JSON in {}: {e}", path.display()))?;
    if !v.is_object() {
        return Err(format!("Expected JSON object in {}", path.display()));
    }
    Ok(v)
}
/// Match a bare Cito command or, where legacy paths are accepted, its exact suffix.
/// The caller decides whether and how to compare the entry with its configured shim.
pub fn is_cito_mcp_command(command: &str, allow_legacy_paths: bool) -> bool {
    command == "cito-mcp" || (allow_legacy_paths && command.ends_with("/cito-mcp"))
}

const MCP_CONFLICT: &str = "Conflicting MCP command; pass --force to replace";
pub fn check_mcp_command(req: &Value, command: Option<&str>, expected: &str) -> Result<()> {
    if req["op"] != "setup_remove"
        && req["force"] != true
        && command.is_some_and(|c| c != expected && !is_cito_mcp_command(c, true))
    {
        return Err(MCP_CONFLICT.into());
    }
    Ok(())
}
pub fn mutate(
    req: &Value,
    id: &str,
    path: &Path,
    transform: impl FnOnce(Option<&str>) -> Result<Option<String>>,
) -> Result<Value> {
    mutate_with_mode(req, id, path, None, transform)
}
pub fn mutate_with_mode(
    req: &Value,
    id: &str,
    path: &Path,
    mode: Option<u32>,
    transform: impl FnOnce(Option<&str>) -> Result<Option<String>>,
) -> Result<Value> {
    let dry = req["dry_run"] == true;
    let remove = req["op"] == "setup_remove";
    let canonical = publication_target(path)?;
    let path = canonical.as_path();
    if remove && !path.try_exists().map_err(|e| e.to_string())? {
        return Ok(
            json!({"target":id,"path":path,"status":"unchanged","backupPath":null,"detail":"Configuration checked"}),
        );
    }
    let lock_path = {
        let mut s = path.as_os_str().to_os_string();
        s.push(".cito.lock");
        PathBuf::from(s)
    };
    let old = {
        let _lock = if dry {
            None
        } else {
            Some(FileLock::acquire(&lock_path)?)
        };
        let old = read_optional(path)?;
        let next = match transform(old.as_deref()) {
            Err(error) if error == MCP_CONFLICT => {
                return Ok(
                    json!({"target":id,"path":path,"status":"conflict","backupPath":null,"detail":error}),
                )
            }
            result => result?,
        };
        let changed = next.as_deref() != old.as_deref();
        let status = if !changed {
            "unchanged"
        } else if old.is_none() && next.is_some() {
            "created"
        } else {
            "updated"
        };
        let mut backup = None;
        if changed && !dry {
            if !remove {
                if let Some(ref content) = old {
                    let mut backup_name = path.as_os_str().to_os_string();
                    backup_name.push(format!(".bak.{}", random_uuid_v4()));
                    let p = PathBuf::from(backup_name);
                    let mut file = OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(&p)
                        .map_err(|e| e.to_string())?;
                    file.write_all(content.as_bytes())
                        .map_err(|e| e.to_string())?;
                    file.sync_all().map_err(|e| e.to_string())?;
                    backup = Some(p);
                }
            }
            match next {
                Some(ref s) => atomic_write_with_mode(path, s.as_bytes(), mode)?,
                None => {
                    if path.exists() {
                        fs::remove_file(path).map_err(|e| e.to_string())?
                    }
                }
            }
        }
        if !dry && (remove || old.is_none() && !changed) {
            if remove {
                clean_sidecars(path);
            }
            let _ = fs::remove_file(&lock_path);
        }
        (status, backup)
    };
    Ok(
        json!({"target":id,"path":path,"status":old.0,"backupPath":old.1,"detail":if dry{"Planned configuration update"}else{"Configuration checked"}}),
    )
}
/// Remove an obsolete entry, not the target it might point to.
pub fn remove_legacy_file(req: &Value, id: &str, path: &Path) -> Result<Value> {
    let dry = req["dry_run"] == true;
    let result = if dry {
        fs::symlink_metadata(path).and_then(|entry| {
            if entry.is_dir() {
                Err(std::io::Error::from(std::io::ErrorKind::IsADirectory))
            } else {
                Ok(())
            }
        })
    } else {
        fs::remove_file(path)
    };
    let status = match result {
        Ok(()) => "updated",
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "unchanged",
        Err(error) => return Err(error.to_string()),
    };
    Ok(
        json!({"target":id,"path":path,"status":status,"backupPath":null,"detail":if dry{"Planned configuration update"}else{"Configuration checked"}}),
    )
}

pub fn json_mutate(
    req: &Value,
    id: &str,
    path: &Path,
    transform: impl FnOnce(&mut Value) -> Result<()>,
) -> Result<Value> {
    mutate(req, id, path, |old| {
        let mut v = match old {
            Some(s) => serde_json::from_str::<Value>(s)
                .map_err(|e| format!("Invalid JSON in {}: {e}", path.display()))?,
            None => json!({}),
        };
        if !v.is_object() {
            return Err("Expected JSON object".into());
        }
        let original = v.clone();
        transform(&mut v)?;
        if v == original {
            return Ok(old.map(str::to_string));
        }
        Ok(Some(format!(
            "{}\n",
            serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?
        )))
    })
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

/// Share bridge-clear settlement while each plugin supplies its process identity policy.
pub fn update_badge(
    req: &Value,
    path: &Path,
    pid: u32,
    session: &str,
    matches: impl Fn(&str) -> bool,
) -> Result<Value> {
    let clearing = req["badge"].is_null();
    if clearing && !path.exists() {
        return Ok(json!({"ok":true}));
    }
    let mut frame = json!({"op":"status","session_id":session,"badge":req["badge"]});
    if let Some(count) = req.get("unread_count") {
        frame["unread_count"] = count.clone();
    }
    match socket_call(path, &frame) {
        Ok(reply) if clearing && reply["error"] == "SESSION_MISMATCH" => Ok(json!({"ok":true})),
        Err(_) if clearing && !process_command(pid).is_ok_and(|command| matches(&command)) => {
            let _ = fs::remove_file(path);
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

/// Use one timeout budget for connect, write, and reply.
pub fn socket_call_with_timeout(path: &Path, req: &Value, timeout: Duration) -> Result<Value> {
    socket_call_observe_connect_with_timeout(path, req, timeout, |_| {})
}

/// Report connect failures separately from protocol failures or timeouts after connecting.
pub fn socket_call_observe_connect(
    path: &Path,
    req: &Value,
    connect_failed: impl FnMut(std::io::ErrorKind),
) -> Result<Value> {
    socket_call_observe_connect_with_timeout(path, req, Duration::from_millis(750), connect_failed)
}

/// Report connect failures while sharing one budget across connect, write, and reply.
pub fn socket_call_observe_connect_with_timeout(
    path: &Path,
    req: &Value,
    timeout: Duration,
    mut connect_failed: impl FnMut(std::io::ErrorKind),
) -> Result<Value> {
    use std::os::fd::FromRawFd;
    use std::os::unix::ffi::OsStrExt;
    let deadline = Instant::now() + timeout;
    // SAFETY: sockaddr_un contains only integer fields. Reserve the trailing NUL.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let bytes = path.as_os_str().as_bytes();
    if bytes.is_empty() || bytes.contains(&0) || bytes.len() >= addr.sun_path.len() {
        return Err("Invalid Unix socket path".into());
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
        return Err(std::io::Error::last_os_error().to_string());
    }
    let mut s = unsafe { UnixStream::from_raw_fd(fd) };
    // SAFETY: fd is live until s drops. No inherited bridge connection is needed.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    s.set_nonblocking(true).map_err(socket_io_error)?;
    let ready = |events| bridge_ready(fd, events, deadline);
    // SAFETY: addr holds len initialized bytes and a terminated pathname.
    if unsafe { libc::connect(fd, (&addr as *const libc::sockaddr_un).cast(), len) } < 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINPROGRESS) {
            connect_failed(error.kind());
            return Err(socket_io_error(error));
        }
        ready(libc::POLLOUT)?;
        if let Some(error) = s.take_error().map_err(socket_io_error)? {
            connect_failed(error.kind());
            return Err(socket_io_error(error));
        }
    }
    let mut frame = serde_json::to_vec(req).map_err(|e| e.to_string())?;
    frame.push(b'\n');
    let mut rest = frame.as_slice();
    while !rest.is_empty() {
        ready(libc::POLLOUT)?;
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

fn bridge_ready(fd: std::os::fd::RawFd, events: libc::c_short, deadline: Instant) -> Result<()> {
    if Instant::now() < deadline
        && poll_until(
            &mut [libc::pollfd {
                fd,
                events,
                revents: 0,
            }],
            Some(deadline),
        )?
    {
        Ok(())
    } else {
        Err("Socket request timed out".into())
    }
}

/// Read a single newline-terminated JSON frame from a nonblocking bridge stream.
pub fn read_bridge_frame(stream: &mut UnixStream, deadline: Instant) -> Result<Value> {
    const FRAME_LIMIT: usize = 4 * 1024 * 1024;
    let mut frame = Vec::new();
    let mut chunk = [0; 8192];
    while frame.len() < FRAME_LIMIT {
        // A hangup can accompany readable data; let read drain it before declaring EOF.
        bridge_ready(stream.as_raw_fd(), libc::POLLIN, deadline)?;
        let cap = chunk.len().min(FRAME_LIMIT - frame.len());
        match stream.read(&mut chunk[..cap]) {
            Ok(0) => return Err("Socket closed before newline".into()),
            Ok(n) => {
                if let Some(end) = chunk[..n].iter().position(|&b| b == b'\n') {
                    frame.extend_from_slice(&chunk[..end]);
                    return serde_json::from_slice(&frame).map_err(|e| e.to_string());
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
    use std::sync::{atomic::AtomicUsize, atomic::Ordering, mpsc, Arc};
    let deadline = std::time::Instant::now() + Duration::from_millis(1100);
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
    endpoints.sort_by_key(|(pid, _)| *pid);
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
                while std::time::Instant::now() < deadline {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some((pid, path)) = endpoints.get(index) else {
                        break;
                    };
                    if tx.send((*pid, inspect(*pid, path))).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| format!("Cannot start endpoint inspection worker: {e}"))?;
    }
    drop(tx);
    let mut results = Vec::new();
    while let Ok((pid, value)) =
        rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
    {
        if let Some(value) = value {
            results.push((pid, value));
        }
        if std::time::Instant::now() >= deadline {
            break;
        }
    }
    results.sort_by_key(|(pid, _)| *pid);
    Ok(results)
}
/// Walk only the caller's process lineage, stopping at either harness boundary.
pub fn endpoint_pid_walk(
    roots: Vec<u32>,
    depth: usize,
    matches: impl Fn(&str) -> bool,
) -> Vec<u32> {
    let mut found = Vec::new();
    let mut visited = std::collections::HashSet::new();
    let boundary = discovery_root();
    for mut pid in roots {
        for _ in 0..=depth {
            if pid <= 1 || !visited.insert(pid) {
                break;
            }
            let command = process_command(pid).ok();
            if command
                .as_deref()
                .is_some_and(|c| is_agent_harness(c) && !matches(c))
            {
                break;
            }
            found.push(pid);
            if Some(pid) == boundary || command.as_deref().is_some_and(&matches) {
                break;
            }
            let Some(parent) = process_parent(pid) else {
                break;
            };
            pid = parent;
        }
    }
    found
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
fn pid_key(key: &str) -> bool {
    key == "pid" || key.ends_with("_pid") || key.ends_with("Pid") || key.ends_with("PID")
}
fn positive_pid(value: &Value) -> Option<u32> {
    value
        .as_u64()
        .filter(|p| *p > 0 && *p <= i32::MAX as u64)
        .and_then(|p| u32::try_from(p).ok())
}

/// Caller claims take precedence over stdio transport process provenance.
pub fn caller_pid_hint(meta: &Value, include_transport: bool) -> Result<Option<u32>> {
    let mut pending = vec![(meta, 0usize, false)];
    let (mut caller, mut transport) = (None, None);
    let mut visited = 0;
    while let Some((value, depth, stdio)) = pending.pop() {
        visited += 1;
        if visited > 512 {
            return Err("INVALID_INPUT: Caller metadata is too complex".into());
        }
        if depth > 8 {
            continue;
        }
        match value {
            Value::Object(fields) => {
                for (key, value) in fields {
                    // The environment envelope is data, not a source of PID claims.
                    if stdio && key == "caller_env" {
                        continue;
                    }
                    if pid_key(key)
                        && !matches!(key.as_str(), "http_client_pid" | "parent_pid")
                        && !value.is_null()
                    {
                        let next = positive_pid(value)
                            .ok_or("INVALID_INPUT: Caller PID must be a positive process ID")?;
                        let claim = if stdio { &mut transport } else { &mut caller };
                        if claim.is_some_and(|previous| previous != next) {
                            return Err("INVALID_INPUT: Conflicting caller PID claims".into());
                        }
                        *claim = Some(next);
                    }
                    if value.is_object() || value.is_array() {
                        pending.push((value, depth + 1, stdio || key == "_stdio"));
                    }
                }
            }
            Value::Array(values) => {
                for value in values {
                    pending.push((value, depth + 1, stdio));
                }
            }
            _ => {}
        }
    }
    Ok(caller.or(if include_transport { transport } else { None }))
}

fn pid_metadata(req: &Value) -> Value {
    json!({"endpoint_pid":req["endpoint_pid"],"meta":req["meta"],"_meta":req["_meta"],"_stdio":req["_stdio"]})
}
pub fn caller_supplied_pid(req: &Value) -> Result<Option<u32>> {
    caller_pid_hint(&pid_metadata(req), false)
}
pub fn explicit_pid(req: &Value) -> Result<Option<u32>> {
    caller_pid_hint(&pid_metadata(req), true)
}
pub fn caller_pid_roots(req: &Value) -> Result<Vec<u32>> {
    if let Some(p) = explicit_pid(req)? {
        return Ok(vec![p]);
    }
    if let Some(p) = positive_pid(&req["http_client_pid"]).or_else(|| {
        [&req["meta"], &req["_meta"]]
            .iter()
            .find_map(|source| positive_pid(&source["http_client_pid"]))
    }) {
        return Ok(vec![p]);
    }
    if req["http_transport"] == true
        || [&req["meta"], &req["_meta"]]
            .iter()
            .any(|source| source["http_transport"] == true)
    {
        return Ok(vec![]);
    }
    // SAFETY: getppid only reads the current process's parent ID.
    Ok(vec![unsafe { libc::getppid() } as u32])
}
pub fn process_start(pid: u32) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        process_info(pid)
            .ok()
            .map(|info| format!("{}:{}", info.pbi_start_tvsec, info.pbi_start_tvusec))
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()?
            .rsplit_once(')')?
            .1
            .split_whitespace()
            .nth(19)
            .map(str::to_owned)
    }
}
#[cfg(target_os = "macos")]
pub fn process_start_time(started_at: &str) -> Option<SystemTime> {
    let (seconds, micros) = started_at.split_once(':')?;
    let micros = micros.parse::<u32>().ok().filter(|n| *n < 1_000_000)?;
    UNIX_EPOCH.checked_add(Duration::new(seconds.parse().ok()?, micros * 1_000))
}

pub fn process_parent(p: u32) -> Option<u32> {
    #[cfg(target_os = "macos")]
    let parent = process_info(p).ok()?.pbi_ppid;
    #[cfg(not(target_os = "macos"))]
    let parent = std::fs::read_to_string(format!("/proc/{p}/stat"))
        .ok()?
        .rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()?;
    (parent > 0 && parent != p).then_some(parent)
}
pub fn pid(req: &Value) -> Option<u32> {
    explicit_pid(req).ok().flatten().or_else(|| {
        let mut context = req.clone();
        context["http_transport"] = json!(true);
        caller_pid_roots(&context)
            .ok()
            .and_then(|roots| roots.into_iter().next())
    })
}
pub fn verify(caller: &Value, req: &Value, alias: Option<&str>) -> Result<()> {
    let mismatch = |id: &str| caller["session_id"] != id && alias != Some(id);
    for meta in [&req["meta"], &req["_meta"]] {
        if str_at(meta, "expected_harness").is_some_and(|h| caller["harness"] != h)
            || raw_str_at(meta, "expected_session_id").is_some_and(mismatch)
        {
            return Err("Conflicting caller metadata".into());
        }
    }
    if raw_str_at(req, "explicit_session_id").is_some_and(mismatch) {
        return Err("Conflicting caller metadata".into());
    }
    Ok(())
}
#[cfg(target_os = "macos")]
fn process_info(pid: u32) -> Result<libc::proc_bsdinfo> {
    // SAFETY: proc_pidinfo writes exactly the size of this initialized C structure.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&info) as i32;
    if unsafe {
        libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    } != size
    {
        return Err("Cannot inspect endpoint process".into());
    }
    Ok(info)
}
#[cfg(target_os = "macos")]
fn descriptor_path(pid: u32, fd: i32) -> Option<(PathBuf, libc::mode_t)> {
    // Darwin's vnode_fdinfowithpath is proc_fileinfo followed by vnode_info_path.
    #[repr(C)]
    struct VnodeFdPath {
        open_flags: u32,
        status: u32,
        offset: i64,
        kind: i32,
        guard_flags: u32,
        vnode: libc::vnode_info_path,
    }
    // SAFETY: the initialized repr(C) buffer exactly matches sys/proc_info.h.
    let mut info: VnodeFdPath = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&info) as i32;
    // PROC_PIDFDVNODEPATHINFO = 2; libc exposes the function but not this flavor.
    if unsafe {
        libc::proc_pidfdinfo(
            pid as i32,
            fd,
            2,
            (&mut info as *mut VnodeFdPath).cast(),
            size,
        )
    } != size
    {
        return None;
    }
    let bytes: Vec<u8> = info
        .vnode
        .vip_path
        .iter()
        .flatten()
        .map(|c| *c as u8)
        .take_while(|c| *c != 0)
        .collect();
    use std::os::unix::ffi::OsStringExt;
    Some((
        std::ffi::OsString::from_vec(bytes).into(),
        info.vnode.vip_vi.vi_stat.vst_mode,
    ))
}
#[cfg(not(target_os = "macos"))]
fn descriptor_path(pid: u32, fd: i32) -> Option<(PathBuf, libc::mode_t)> {
    use std::os::unix::fs::MetadataExt;
    let link = format!("/proc/{pid}/fd/{fd}");
    Some((
        std::fs::read_link(&link).ok()?,
        std::fs::metadata(link).ok()?.mode() as libc::mode_t,
    ))
}
pub fn process_has_tty(pid: u32) -> bool {
    let terminal = |(path, mode): &(PathBuf, libc::mode_t)| {
        let path = path.to_string_lossy();
        *mode & libc::S_IFMT == libc::S_IFCHR
            && (path.starts_with("/dev/tty") || path.starts_with("/dev/pts/"))
    };
    let Some(stdin) = descriptor_path(pid, 0) else {
        return false;
    };
    if terminal(&stdin) {
        return true;
    }
    // Null, pipes and sockets cannot borrow the inherited stdout terminal.
    if stdin.0 == Path::new("/dev/null")
        || !stdin.0.is_absolute()
        || matches!(stdin.1 & libc::S_IFMT, libc::S_IFIFO | libc::S_IFSOCK)
    {
        return false;
    }
    descriptor_path(pid, 1).as_ref().is_some_and(terminal)
}

fn same_user_process(pid: u32) -> bool {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: geteuid only reads process credentials.
        process_info(pid).is_ok_and(|info| info.pbi_uid == unsafe { libc::geteuid() })
    }
    #[cfg(not(target_os = "macos"))]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(format!("/proc/{pid}"))
            .is_ok_and(|meta| meta.uid() == unsafe { libc::geteuid() })
    }
}

// A launcher may scope discovery to its own descendants. Use the same boundary
// for process enumeration and ancestor walks so an enclosing harness cannot leak in.
fn discovery_root() -> Option<u32> {
    std::env::var("CITO_PROCESS_DISCOVERY_ROOT_PID")
        .ok()
        .and_then(|s| s.parse().ok())
}

/// Same-user ancestry is bounded and stops when process inspection is unavailable.
pub fn has_harness_ancestor(pid: u32, matches: impl Fn(u32, &str) -> bool) -> bool {
    let root = discovery_root();
    let mut current = pid;
    for _ in 0..16 {
        if Some(current) == root {
            break;
        }
        let Some(parent) = process_parent(current).filter(|p| *p > 1 && Some(*p) != root) else {
            break;
        };
        if !same_user_process(parent) {
            break;
        }
        if process_command(parent).is_ok_and(|command| matches(parent, &command)) {
            return true;
        }
        current = parent;
    }
    false
}

pub fn endpoint_identity_changed(
    req: &Value,
    current: &Value,
    matches: impl FnOnce(&str) -> bool,
) -> bool {
    !matches(str_at(current, "command").unwrap_or(""))
        || (req["process_identity"].is_object() && req["process_identity"] != *current)
}

// Process discovery runs in one-shot CLI/plugin invocations or at sidecar startup.
static PROCESS_PLUGINS: std::sync::OnceLock<Option<crate::plugins::LoadedPlugins>> =
    std::sync::OnceLock::new();

pub fn process_match(
    command: &str,
) -> Option<(&'static str, &'static crate::plugins::ProcessMatcher)> {
    process_match_in(
        PROCESS_PLUGINS.get_or_init(transport_plugins).as_ref()?,
        command,
    )
}

pub fn process_match_in<'a>(
    plugins: &'a crate::plugins::LoadedPlugins,
    command: &str,
) -> Option<(&'a str, &'a crate::plugins::ProcessMatcher)> {
    use crate::plugins::EntryPredicate::*;
    let (program, script) = process_entrypoint(command)?;
    let entry = script.unwrap_or(program);
    let name = Path::new(entry).file_name()?.to_str()?;
    plugins.process_matchers().find(|(_, m)| {
        let matches = match &m.entry {
            Name(n) => name == n,
            ProgramName(n) => script.is_none() && name == n,
            ScriptName(n) => script.is_some() && name == n,
            NamePrefix(n) => name.starts_with(n),
            PathSuffix(path) => script.is_none() && entry.ends_with(path),
        };
        matches
            && m.path_contains.as_ref().is_none_or(|s| entry.contains(s))
            && m.command_contains
                .as_ref()
                .is_none_or(|s| command.contains(s))
    })
}

pub fn agent_harness(command: &str) -> Option<&'static str> {
    process_match(command).map(|(harness, _)| harness)
}
pub fn is_agent_harness(command: &str) -> bool {
    agent_harness(command).is_some()
}

/// Resolve a provider CLI even when launched with the minimal LaunchServices PATH.
pub fn resolve_cli_binary(
    req: &Value,
    override_env: &str,
    bin_name: &str,
    extra_candidates: &[PathBuf],
) -> Option<PathBuf> {
    fn executable(path: &Path) -> bool {
        fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }

    if let Some(path) = env_value(req, override_env).filter(|s| !s.trim().is_empty()) {
        let path = expand(req, &path);
        return executable(&path).then_some(path);
    }
    if let Some(harness) = agent_harness(bin_name) {
        for pid in user_processes().unwrap_or_default() {
            let Ok(command) = process_command(pid) else {
                continue;
            };
            if agent_harness(&command) != Some(harness) {
                continue;
            }
            let Some((program, script)) = process_entrypoint(&command) else {
                continue;
            };
            if Path::new(script.unwrap_or(program)).file_name() != Some(bin_name.as_ref()) {
                continue;
            }
            let path = match script {
                Some(script) if Path::new(script).is_absolute() => Some(PathBuf::from(script)),
                Some(script) => process_cwd(pid)
                    .ok()
                    .map(|cwd| Path::new(&cwd).join(script)),
                None => process_executable_path(pid),
            };
            if let Some(path) = path.filter(|p| executable(p)) {
                return Some(path);
            }
        }
    }
    if let Some(path) = extra_candidates.iter().find(|path| executable(path)) {
        return Some(path.clone());
    }
    let path = env_value(req, "PATH");
    let home = home(req);
    path.iter()
        .flat_map(std::env::split_paths)
        .chain([
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
            home.join(".local/bin"),
            home.join(".cargo/bin"),
            home.join(".bun/bin"),
        ])
        .map(|dir| dir.join(bin_name))
        .find(|path| executable(path))
}

pub(crate) fn process_executable_path(pid: u32) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        use std::{ffi::CStr, os::unix::ffi::OsStrExt};
        let mut bytes = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: libproc writes at most the supplied capacity into a live buffer.
        if unsafe { libc::proc_pidpath(pid as i32, bytes.as_mut_ptr().cast(), bytes.len() as u32) }
            <= 0
        {
            return None;
        }
        let path = CStr::from_bytes_until_nul(&bytes).ok()?;
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(path.to_bytes())))
    }
    #[cfg(not(target_os = "macos"))]
    {
        fs::read_link(format!("/proc/{pid}/exe")).ok()
    }
}

/// Ignore inherited endpoint hints that cross a nearer harness boundary.
pub fn enclosing_endpoint_pid(hint: Option<u32>, parent: u32) -> u32 {
    enclosing_endpoint_pid_with(hint, parent, |pid| {
        process_command(pid).is_ok_and(|cmd| is_agent_harness(&cmd))
    })
}

pub fn enclosing_endpoint_pid_for(
    plugins: &crate::plugins::LoadedPlugins,
    hint: Option<u32>,
    parent: u32,
) -> u32 {
    enclosing_endpoint_pid_with(hint, parent, |pid| {
        process_command(pid).is_ok_and(|cmd| process_match_in(plugins, &cmd).is_some())
    })
}

pub fn enclosing_endpoint_pid_with(
    hint: Option<u32>,
    parent: u32,
    is_endpoint: impl Fn(u32) -> bool,
) -> u32 {
    let root = discovery_root();
    let hint = hint.filter(|p| alive(*p) && same_user_process(*p));
    let mut current = parent;
    for _ in 0..16 {
        if Some(current) == hint {
            return current;
        }
        if Some(current) == root || !same_user_process(current) {
            break;
        }
        if is_endpoint(current) {
            return current;
        }
        let Some(next) = process_parent(current).filter(|p| *p > 1) else {
            break;
        };
        current = next;
    }
    hint.unwrap_or(parent)
}
pub fn process_cwd(pid: u32) -> Result<String> {
    #[cfg(target_os = "macos")]
    {
        let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of_val(&info) as i32;
        // SAFETY: the C structure is writable and path bytes are bounded by its fixed array.
        if unsafe {
            libc::proc_pidinfo(
                pid as i32,
                libc::PROC_PIDVNODEPATHINFO,
                0,
                (&mut info as *mut libc::proc_vnodepathinfo).cast(),
                size,
            )
        } != size
        {
            return Err("Cannot inspect endpoint working directory".into());
        }
        let bytes = info
            .pvi_cdir
            .vip_path
            .iter()
            .flatten()
            .map(|b| *b as u8)
            .take_while(|b| *b != 0)
            .collect::<Vec<_>>();
        String::from_utf8(bytes).map_err(|_| "Invalid endpoint working directory".into())
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::fs::read_link(format!("/proc/{pid}/cwd"))
            .map(|p| p.to_string_lossy().into_owned())
            .map_err(|_| "Cannot inspect endpoint working directory".into())
    }
}
pub fn process_command(pid: u32) -> Result<String> {
    #[cfg(target_os = "macos")]
    {
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as i32];
        let mut bytes = vec![0u8; 1024 * 1024];
        let mut size = bytes.len();
        // SAFETY: sysctl borrows the initialized MIB and bounded writable byte buffer.
        if unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                mib.len() as _,
                bytes.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        } != 0
            || size < 4
        {
            return Err("Cannot inspect endpoint command".into());
        }
        bytes.truncate(size);
        let argc = i32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]).max(0) as usize;
        let args = &bytes[4..];
        let executable_end = args
            .iter()
            .position(|b| *b == 0)
            .ok_or("Invalid endpoint command")?;
        let args = &args[executable_end..];
        let start = args.iter().position(|b| *b != 0).unwrap_or(args.len());
        Ok(args[start..]
            .split(|b| *b == 0)
            .take(argc)
            .map(String::from_utf8_lossy)
            .collect::<Vec<_>>()
            .join("\0")
            + "\0")
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::fs::read(format!("/proc/{pid}/cmdline"))
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .map_err(|_| "Cannot inspect endpoint command".into())
    }
}
/// Enumerate same-user processes without launching one subprocess per endpoint.
pub fn user_processes() -> Result<Vec<u32>> {
    #[cfg(target_os = "macos")]
    let mut pids = {
        // SAFETY: proc_listpids first reports capacity, then fills our bounded PID array.
        // libproc's PROC_ALL_PIDS is defined by sys/proc_info.h, absent from libc.
        const PROC_ALL_PIDS: u32 = 1;
        let bytes = unsafe { libc::proc_listpids(PROC_ALL_PIDS, 0, std::ptr::null_mut(), 0) };
        if bytes <= 0 {
            return Err("Cannot enumerate endpoint processes".into());
        }
        let mut pids = vec![0u32; bytes as usize / 4 + 128];
        let count = unsafe {
            libc::proc_listpids(
                PROC_ALL_PIDS,
                0,
                pids.as_mut_ptr().cast(),
                (pids.len() * 4) as i32,
            )
        };
        if count < 0 {
            return Err("Cannot enumerate endpoint processes".into());
        }
        pids.truncate(count as usize / 4);
        let uid = unsafe { libc::geteuid() };
        pids.retain(|pid| *pid > 0 && process_info(*pid).is_ok_and(|info| info.pbi_uid == uid));
        pids
    };
    #[cfg(not(target_os = "macos"))]
    let mut pids: Vec<u32> = {
        use std::os::unix::fs::MetadataExt;
        let uid = unsafe { libc::geteuid() };
        std::fs::read_dir("/proc")
            .map_err(|_| "Cannot enumerate endpoint processes")?
            .flatten()
            .filter(|entry| entry.metadata().is_ok_and(|m| m.uid() == uid))
            .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
            .collect()
    };
    if let Some(root) = discovery_root() {
        let parents: std::collections::HashMap<_, _> = pids
            .iter()
            .filter_map(|&p| Some((p, process_parent(p)?)))
            .collect();
        pids.retain(|p| {
            let mut next = parents.get(p);
            for _ in 0..16 {
                let Some(parent) = next else { break };
                if *parent == root {
                    return true;
                }
                next = parents.get(parent);
            }
            false
        });
    }
    Ok(pids)
}
pub fn process_identity(pid: u32) -> Result<Value> {
    // The command detects a PID reused by another application; start time also binds
    // a cache entry to one invocation when the replacement runs the same application.
    let started_at = process_start(pid).ok_or("Cannot inspect endpoint process")?;
    let command = process_command(pid)?;
    if process_start(pid).as_deref() != Some(&started_at) {
        return Err("Endpoint process changed during inspection".into());
    }
    Ok(json!({"command":command,"started_at":started_at}))
}
/// A successful bridge exchange alone cannot establish that its PID still owns
/// the endpoint. Preserve the distinction between a closed PID and a live one
/// whose identity could not be sampled.
pub fn probe_process_identity(p: u32) -> std::result::Result<Value, Value> {
    process_identity(p).map_err(|_| if alive(p) {
        json!({"ok":true,"status":"transient_error","reason":"Endpoint process identity is unavailable"})
    } else {
        json!({"ok":true,"status":"closed_definitive","reason":"Endpoint process is closed"})
    })
}
pub fn remember_process(mut caller: Value) -> Value {
    if let Some(pid) = caller["endpoint_pid"]
        .as_u64()
        .and_then(|p| u32::try_from(p).ok())
        .filter(|p| *p > 0)
    {
        if let Ok(identity) = process_identity(pid) {
            caller["process_identity"] = identity;
        }
    }
    caller
}
pub fn has_generic_session_mismatch(req: &Value, actual_sid: &str, alias: Option<&str>) -> bool {
    ["meta", "_meta"]
        .iter()
        .all(|key| str_at(&req[key], "expected_harness").is_none())
        && ["meta", "_meta"].iter().any(|key| {
            raw_str_at(&req[key], "expected_session_id")
                .is_some_and(|id| id != actual_sid && alias != Some(id))
        })
}
// Concrete plugins validate their own session binding after the shared cache and
// process checks, before request metadata fences. The host owns cache storage.
pub fn cached_caller(
    req: &Value,
    harness: &str,
    session_hint: Option<&str>,
    alias: Option<&str>,
    matches_command: impl FnOnce(&str) -> bool,
    check_binding: impl FnOnce(&Value) -> std::result::Result<(), Value>,
) -> std::result::Result<Option<Value>, Value> {
    if req["require_open"] != false || req["cached_caller"].is_null() {
        return Ok(None);
    }
    let cached = &req["cached_caller"];
    if !cached.is_object() || cached["harness"] != harness {
        return Err(error(
            "INVALID_INPUT",
            "Cached caller harness does not match the plugin",
        ));
    }
    let session = raw_str_at(cached, "session_id")
        .ok_or_else(|| error("INVALID_INPUT", "Cached session identity is missing"))?;
    let pid = pid(req)
        .ok_or_else(|| error("BINDING_REQUIRED", "Cached caller requires an endpoint PID"))?;
    if cached["endpoint_pid"].as_u64() != Some(u64::from(pid)) {
        return Err(error(
            "INVALID_INPUT",
            "Cached caller endpoint PID does not match",
        ));
    }
    let current = process_identity(pid).map_err(|e| error("BINDING_REQUIRED", e))?;
    if !matches_command(
        str_at(&current, "command")
            .ok_or_else(|| error("BINDING_REQUIRED", "Endpoint command is unavailable"))?,
    ) {
        return Err(error(
            "BINDING_REQUIRED",
            "Cached endpoint process command does not match the plugin",
        ));
    }
    let previous = &cached["process_identity"];
    if str_at(previous, "command").is_none() || str_at(previous, "started_at").is_none() {
        return Err(error(
            "BINDING_REQUIRED",
            "Cached endpoint process identity is missing; resolve it while available",
        ));
    }
    if previous["command"] != current["command"] || previous["started_at"] != current["started_at"]
    {
        return Err(error(
            "BINDING_REQUIRED",
            "Cached endpoint process command or start time changed",
        ));
    }
    check_binding(cached)?;
    // A generic session fence can name another provider. Stale process bindings
    // and unfenced cache misses must let the host continue provider discovery.
    if session_hint.is_none() && has_generic_session_mismatch(req, session, alias) {
        return Err(error("BINDING_REQUIRED", "Caller session mismatch"));
    }
    verify(cached, req, alias).map_err(|e| error("INVALID_INPUT", e))?;
    if session_hint.map(|s| s != session).unwrap_or(false) {
        return Err(error("INVALID_INPUT", "Conflicting caller metadata"));
    }
    Ok(Some(cached.clone()))
}
// Native process inspection preserves argv with NUL separators. Plain command
// lines are accepted for process-list fixtures; later arguments never identify an app.
pub fn process_arguments(command: &str) -> impl Iterator<Item = &str> {
    let argv = command.contains('\0');
    command
        .split(move |c: char| if argv { c == '\0' } else { c.is_whitespace() })
        .filter(|word| !word.is_empty())
}
pub fn process_entrypoint(command: &str) -> Option<(&str, Option<&str>)> {
    let mut words = process_arguments(command);
    let program = words.next()?.trim_matches(['\'', '"']);
    let basename = Path::new(program).file_name()?.to_str()?;
    if matches!(basename, "node" | "nodejs" | "bun" | "deno") {
        while let Some(word) = words.next() {
            if matches!(word, "-e" | "--eval" | "-p" | "--print")
                || word.starts_with("--eval=")
                || word.starts_with("--print=")
            {
                return None;
            }
            if matches!(
                word,
                "-r" | "--require" | "--import" | "--loader" | "--experimental-loader"
            ) {
                words.next()?;
                continue;
            }
            if matches!(basename, "bun" | "deno") && word == "run" {
                continue;
            }
            if word == "--" {
                return Some((program, Some(words.next()?.trim_matches(['\'', '"']))));
            }
            if !word.starts_with('-') {
                return Some((program, Some(word.trim_matches(['\'', '"']))));
            }
        }
        None
    } else {
        Some((program, None))
    }
}
pub fn normalize_repo(origin: &str) -> Option<String> {
    let remote = origin.trim().trim_end_matches('/').trim_end_matches(".git");
    let path = if let Some((_, rest)) = remote.split_once("://") {
        rest.split_once('/')?.1
    } else if remote.split_once('@').is_some() {
        remote.split_once(':')?.1
    } else {
        return None;
    };
    let path = path.trim_start_matches('/');
    if path.is_empty() {
        None
    } else {
        Some(path.to_string())
    }
}
#[derive(Default)]
pub struct RetryBackoff {
    failures: u32,
}
impl RetryBackoff {
    pub fn reset(&mut self) {
        self.failures = 0;
    }
    pub fn failed(&mut self) -> Duration {
        self.failures = self.failures.saturating_add(1);
        let base = 250u64.saturating_mul(1u64 << self.failures.saturating_sub(1).min(7));
        let mut random = [0u8; 2];
        let _ = getrandom::getrandom(&mut random);
        Duration::from_millis(
            (base + u16::from_ne_bytes(random) as u64 % (base / 4 + 1)).min(30_000),
        )
    }
}

/// Coalescing nonblocking wake pipe. Ownership keeps descriptors valid during poll.
pub struct WakePipe {
    read: std::os::unix::net::UnixStream,
    write: std::os::unix::net::UnixStream,
}
impl WakePipe {
    pub fn new() -> Result<Self> {
        let (read, write) = std::os::unix::net::UnixStream::pair().map_err(|e| e.to_string())?;
        read.set_nonblocking(true).map_err(|e| e.to_string())?;
        write.set_nonblocking(true).map_err(|e| e.to_string())?;
        Ok(Self { read, write })
    }
    pub fn read_fd(&self) -> i32 {
        use std::os::fd::AsRawFd;
        self.read.as_raw_fd()
    }
    pub fn write_fd(&self) -> i32 {
        use std::os::fd::AsRawFd;
        self.write.as_raw_fd()
    }
    pub fn notify(&self) {
        // SAFETY: the owned stream remains valid; a full pipe already represents a wakeup.
        unsafe {
            libc::write(self.write_fd(), [1u8].as_ptr().cast(), 1);
        }
    }
    pub fn drain(&self) {
        let mut bytes = [0u8; 256];
        // SAFETY: read borrows a writable live buffer and never blocks.
        while unsafe { libc::read(self.read_fd(), bytes.as_mut_ptr().cast(), bytes.len()) } > 0 {}
    }
}

#[path = "support/subprocess.rs"]
mod subprocess;
pub use subprocess::{
    child_exit_fd, poll_until, run_command_with_timeout, run_piped_command, wait_child_exit,
};

fn git_value(cwd: &str, args: &[&str]) -> Option<String> {
    use std::process::{Command, Stdio};
    let mut command = Command::new("git");
    command
        .args(["-C", cwd])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
    ] {
        command.env_remove(key);
    }
    let output = run_command_with_timeout(command, Duration::from_secs(1)).ok()??;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (!text.is_empty()).then_some(text)
}
fn git_metadata(req: &Value, cwd: &str) -> (Option<String>, Option<String>) {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::MetadataExt;
    let Some((root, marker)) = Path::new(cwd).ancestors().find_map(|path| {
        let marker = path.join(".git");
        marker.exists().then_some((path, marker))
    }) else {
        return (None, None);
    };
    let git = if marker.is_dir() {
        marker.clone()
    } else {
        let Ok(content) = std::fs::read_to_string(&marker) else {
            return (None, None);
        };
        let Some(path) = content.trim().strip_prefix("gitdir: ") else {
            return (None, None);
        };
        root.join(path)
    };
    let common = std::fs::read_to_string(git.join("commondir"))
        .ok()
        .map(|path| git.join(path.trim()))
        .unwrap_or_else(|| git.clone());
    let metadata = || {
        json!([
            marker.clone(),
            git.join("HEAD"),
            common.join("config"),
            home(req).join(".gitconfig"),
            home(req).join(".config/git/config")
        ]
        .iter()
        .map(|path| path.metadata().ok().map(|m| json!([
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec()
        ])))
        .collect::<Vec<_>>())
    };
    let before = metadata();
    let path = state(req)
        .join("git-cache")
        .join(format!("{:x}.json", Sha256::digest(cwd.as_bytes())));
    let cached = read_json(&path).unwrap_or(Value::Null);
    // A slow reconciliation also observes indirect Git configuration includes.
    if cached["metadata"] == before
        && cached["at_ms"]
            .as_u64()
            .is_some_and(|at| now_ms().saturating_sub(at) < 300_000)
    {
        return (
            cached["repo"].as_str().map(str::to_owned),
            cached["branch"].as_str().map(str::to_owned),
        );
    }
    let repo =
        git_value(cwd, &["remote", "get-url", "origin"]).and_then(|url| normalize_repo(&url));
    let branch = git_value(cwd, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .or_else(|| git_value(cwd, &["rev-parse", "--abbrev-ref", "HEAD"]));
    if before == metadata() && branch.is_some() {
        let _ = atomic_write(
            &path,
            json!({"metadata":before,"at_ms":now_ms(),"repo":repo,"branch":branch})
                .to_string()
                .as_bytes(),
        );
    }
    (repo, branch)
}

/// Cache a file projection by vnode identity, length, and nanosecond modification time.
/// Save only stable observations; a concurrent writer invalidates the next read.
pub fn cached_file_projection(
    req: &Value,
    namespace: &str,
    source: &Path,
    read: impl FnOnce() -> Result<Value>,
) -> Result<Value> {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::MetadataExt;
    let key = || -> Result<Value> {
        let m = source.metadata().map_err(|e| e.to_string())?;
        Ok(json!([
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec()
        ]))
    };
    let before = key()?;
    let path = state(req).join(namespace).join(format!(
        "{:x}.json",
        Sha256::digest(source.as_os_str().as_encoded_bytes())
    ));
    let cached = read_json(&path).unwrap_or(Value::Null);
    if cached["metadata"] == before {
        return Ok(cached["value"].clone());
    }
    let value = read()?;
    if key().is_ok_and(|after| after == before) {
        atomic_write(
            &path,
            json!({"metadata":before,"value":value})
                .to_string()
                .as_bytes(),
        )?;
    }
    Ok(value)
}
pub fn caller(
    req: &Value,
    id: &str,
    sid: &str,
    cwd: &str,
    pid: Option<u32>,
    title: Option<&str>,
) -> Value {
    let fallback_cwd = if cwd.trim().is_empty() {
        std::env::current_dir()
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
    } else {
        None
    };
    let cwd = fallback_cwd.as_deref().unwrap_or(cwd);
    let (repo, branch) = git_metadata(req, cwd);
    remember_process(
        json!({"harness":id,"session_id":sid,"cwd":cwd,"repo":repo,"branch":branch,"title":title.unwrap_or_else(||Path::new(cwd).file_name().and_then(|s|s.to_str()).unwrap_or("session")),"endpoint_pid":pid}),
    )
}
pub fn alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    // SAFETY: signal 0 checks existence without changing the process.
    unsafe {
        libc::kill(pid as i32, 0) == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

// Persistent plugins keep stdin independent of blocking network work. EOF kills all owned threads.
pub fn stdin_events<T: Send + 'static>(tx: std::sync::mpsc::Sender<T>, wrap: fn(Value) -> T) {
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            match line {
                Ok(s) => match serde_json::from_str(&s) {
                    Ok(v) => {
                        if tx.send(wrap(v)).is_err() {
                            break;
                        }
                    }
                    Err(e) => eprintln!("Invalid plugin request: {e}"),
                },
                Err(_) => break,
            }
        }
        std::process::exit(0);
    });
}

use sqlite::*;
pub(crate) mod sqlite {
    #[link(name = "sqlite3")]
    extern "C" {
        pub(crate) fn sqlite3_open_v2(
            p: *const libc::c_char,
            db: *mut *mut libc::c_void,
            flags: libc::c_int,
            vfs: *const libc::c_char,
        ) -> libc::c_int;
        pub(crate) fn sqlite3_close(db: *mut libc::c_void) -> libc::c_int;
        pub(crate) fn sqlite3_busy_handler(
            db: *mut libc::c_void,
            callback: Option<unsafe extern "C" fn(*mut libc::c_void, libc::c_int) -> libc::c_int>,
            arg: *mut libc::c_void,
        ) -> libc::c_int;
        pub(crate) fn sqlite3_progress_handler(
            db: *mut libc::c_void,
            steps: libc::c_int,
            callback: Option<unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int>,
            arg: *mut libc::c_void,
        );
        pub(crate) fn sqlite3_exec(
            db: *mut libc::c_void,
            sql: *const libc::c_char,
            cb: Option<
                unsafe extern "C" fn(
                    *mut libc::c_void,
                    libc::c_int,
                    *mut *mut libc::c_char,
                    *mut *mut libc::c_char,
                ) -> libc::c_int,
            >,
            arg: *mut libc::c_void,
            err: *mut *mut libc::c_char,
        ) -> libc::c_int;
        pub(crate) fn sqlite3_prepare_v2(
            db: *mut libc::c_void,
            sql: *const libc::c_char,
            n: libc::c_int,
            stmt: *mut *mut libc::c_void,
            tail: *mut *const libc::c_char,
        ) -> libc::c_int;
        pub(crate) fn sqlite3_bind_text(
            stmt: *mut libc::c_void,
            index: libc::c_int,
            text: *const libc::c_char,
            length: libc::c_int,
            destructor: Option<unsafe extern "C" fn(*mut libc::c_void)>,
        ) -> libc::c_int;
        pub(crate) fn sqlite3_step(stmt: *mut libc::c_void) -> libc::c_int;
        pub(crate) fn sqlite3_finalize(stmt: *mut libc::c_void) -> libc::c_int;
        pub(crate) fn sqlite3_column_count(stmt: *mut libc::c_void) -> libc::c_int;
        pub(crate) fn sqlite3_column_name(
            stmt: *mut libc::c_void,
            i: libc::c_int,
        ) -> *const libc::c_char;
        pub(crate) fn sqlite3_column_text(stmt: *mut libc::c_void, i: libc::c_int) -> *const u8;
        pub(crate) fn sqlite3_column_bytes(stmt: *mut libc::c_void, i: libc::c_int) -> libc::c_int;
    }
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

/// One read-only connection and one shared deadline per discovery tick.
/// The handle stays on its creating thread; Drop closes it after all callbacks return.
pub struct ReadOnlySqlite {
    db: std::cell::Cell<*mut libc::c_void>,
    uri: std::ffi::CString,
    wal_fallback_attempted: std::cell::Cell<bool>,
    deadline: std::time::Instant,
}
unsafe extern "C" fn sqlite_deadline(arg: *mut libc::c_void) -> libc::c_int {
    // SAFETY: rows_params supplies an aligned pointer to its borrowed Instant
    // for synchronous SQLite calls and unregisters the callback before returning.
    let deadline = unsafe { &*arg.cast::<Instant>() };
    i32::from(Instant::now() >= *deadline)
}
unsafe extern "C" fn sqlite_busy_deadline(
    arg: *mut libc::c_void,
    count: libc::c_int,
) -> libc::c_int {
    // SAFETY: rows_params supplies an aligned pointer to its borrowed Instant
    // for synchronous SQLite calls and unregisters the callback before returning.
    let deadline = unsafe { &*arg.cast::<Instant>() };
    // SQLite can reset the retry count when it enters a new lock phase.
    // Only the backoff, not the deadline, depends on that count.
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return 0;
    }
    let step_ms = match count {
        0 => 1,
        1 => 2,
        2 => 5,
        3 => 10,
        4 => 15,
        5 => 25,
        _ => 50,
    };
    std::thread::sleep(remaining.min(Duration::from_millis(step_ms)));
    1
}
fn sqlite_diagnostic(rc: i32) -> String {
    match rc & 255 {
        5 | 6 => "Session database is busy",
        9 => "Session database deadline exceeded",
        10 | 14 => "Session database is unavailable; check its location and permissions",
        11 | 26 => "Session database is invalid",
        1 => "Session database schema is unavailable",
        _ => "Session database query failed",
    }
    .into()
}
impl ReadOnlySqlite {
    pub fn open(path: &Path, budget: Duration) -> Result<Self> {
        let deadline = std::time::Instant::now() + budget;
        if !path
            .try_exists()
            .map_err(|_| "Cannot inspect session database")?
        {
            return Err("Session database was not found".into());
        }
        use std::os::unix::ffi::OsStrExt;
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map_err(|_| "Cannot locate session database")?
                .join(path)
        };
        let mut uri = String::from("file:");
        for byte in absolute.as_os_str().as_bytes() {
            if byte.is_ascii_alphanumeric() || matches!(*byte, b'/' | b'-' | b'_' | b'.' | b'~') {
                uri.push(*byte as char);
            } else {
                uri.push_str(&format!("%{byte:02X}"));
            }
        }
        let path = std::ffi::CString::new(uri).map_err(|_| "Invalid session database path")?;
        {
            let mut db = std::ptr::null_mut();
            // SAFETY: path is a live C string, the output pointer is valid, and
            // every failed open is closed before retrying. Flags request read-only.
            let rc = unsafe { sqlite3_open_v2(path.as_ptr(), &mut db, 1 | 0x40, std::ptr::null()) };
            if rc == 0 {
                let reader = Self {
                    db: std::cell::Cell::new(db),
                    wal_fallback_attempted: std::cell::Cell::new(false),
                    uri: path,
                    deadline,
                };
                // Force WAL initialization here as well as at query time.
                reader.rows("PRAGMA schema_version")?;
                return Ok(reader);
            }
            if !db.is_null() {
                unsafe {
                    sqlite3_close(db);
                }
            }
            if rc & 255 == 14 {
                // Some SQLite builds initialize WAL during open; others defer it
                // until the first statement. Both use the same lockful fallback.
                let reader = Self {
                    db: std::cell::Cell::new(std::ptr::null_mut()),
                    wal_fallback_attempted: std::cell::Cell::new(false),
                    uri: path,
                    deadline,
                };
                reader.prepare_wal_reader()?;
                reader.rows("PRAGMA schema_version")?;
                return Ok(reader);
            }
            Err(sqlite_diagnostic(rc))
        }
    }
    pub fn rows(&self, sql: &str) -> Result<Vec<Value>> {
        self.rows_params(sql, &[])
    }
    pub fn rows_params(&self, sql: &str, params: &[&str]) -> Result<Vec<Value>> {
        let sql = std::ffi::CString::new(sql).map_err(|_| "Invalid session query")?;
        if params.iter().any(|text| text.len() > i32::MAX as usize) {
            return Err("Session query parameter is too large".into());
        }
        loop {
            if Instant::now() >= self.deadline {
                return Err("Session database deadline exceeded".into());
            }
            let mut rows: Vec<Value> = Vec::new();
            let deadline = std::ptr::from_ref(&self.deadline).cast_mut().cast();
            // SAFETY: this owns the connection; SQL and statement remain live
            // until finalize. Column bytes are copied before the next step.
            // Both synchronous callbacks only read the aligned, borrowed deadline
            // and are cleared before the connection can be replaced or moved.
            let rc = unsafe {
                sqlite3_busy_handler(self.db.get(), Some(sqlite_busy_deadline), deadline);
                sqlite3_progress_handler(self.db.get(), 1000, Some(sqlite_deadline), deadline);
                let mut stmt = std::ptr::null_mut();
                let mut rc = sqlite3_prepare_v2(
                    self.db.get(),
                    sql.as_ptr(),
                    -1,
                    &mut stmt,
                    std::ptr::null_mut(),
                );
                if rc == 0 && !stmt.is_null() {
                    for (index, text) in params.iter().enumerate() {
                        // SQLITE_STATIC: borrowed parameter bytes stay live until
                        // this statement is finalized, including every step/retry.
                        rc = sqlite3_bind_text(
                            stmt,
                            (index + 1) as i32,
                            text.as_ptr().cast(),
                            text.len() as i32,
                            None,
                        );
                        if rc != 0 {
                            break;
                        }
                    }
                }
                if rc == 0 && !stmt.is_null() {
                    loop {
                        rc = sqlite3_step(stmt);
                        if rc != 100 {
                            break;
                        }
                        let mut row = serde_json::Map::new();
                        for i in 0..sqlite3_column_count(stmt) {
                            let key = std::ffi::CStr::from_ptr(sqlite3_column_name(stmt, i))
                                .to_string_lossy()
                                .into_owned();
                            let p = sqlite3_column_text(stmt, i);
                            let value = if p.is_null() {
                                Value::Null
                            } else {
                                let bytes = std::slice::from_raw_parts(
                                    p,
                                    sqlite3_column_bytes(stmt, i) as usize,
                                );
                                json!(String::from_utf8_lossy(bytes))
                            };
                            row.insert(key, value);
                        }
                        rows.push(Value::Object(row));
                    }
                    if rc == 101 {
                        rc = 0;
                    }
                }
                if !stmt.is_null() {
                    sqlite3_finalize(stmt);
                }
                sqlite3_busy_handler(self.db.get(), None, std::ptr::null_mut());
                sqlite3_progress_handler(self.db.get(), 0, None, std::ptr::null_mut());
                rc
            };
            if rc == 0 {
                return Ok(rows);
            }
            if rc & 255 == 14 {
                self.prepare_wal_reader()?;
            } else {
                return Err(sqlite_diagnostic(rc));
            }
        }
    }
    fn prepare_wal_reader(&self) -> Result<()> {
        if self.wal_fallback_attempted.replace(true) {
            return Err(sqlite_diagnostic(14));
        }
        let mut db = std::ptr::null_mut();
        // SAFETY: the URI and output pointer live through open. No CREATE flag:
        // SQLite may initialize WAL/SHM locking, but must not create a missing DB.
        let rc = unsafe { sqlite3_open_v2(self.uri.as_ptr(), &mut db, 2 | 0x40, std::ptr::null()) };
        if rc != 0 {
            if !db.is_null() {
                unsafe {
                    sqlite3_close(db);
                }
            }
            return Err(sqlite_diagnostic(rc));
        }
        // A read/write-capable handle is needed to initialize a missing SHM.
        // query_only prohibits database changes while retaining SQLite WAL locks;
        // immutable/nolock would incorrectly ignore committed WAL frames.
        let rc = unsafe {
            sqlite3_exec(
                db,
                c"PRAGMA query_only=ON".as_ptr(),
                None,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if rc != 0 {
            unsafe {
                sqlite3_close(db);
            }
            return Err(sqlite_diagnostic(rc));
        }
        let previous = self.db.replace(db);
        // SAFETY: no statements or callbacks from rows_params remain on the old handle.
        if !previous.is_null() {
            unsafe {
                sqlite3_close(previous);
            }
        }
        Ok(())
    }
}
impl Drop for ReadOnlySqlite {
    fn drop(&mut self) {
        // SAFETY: this uniquely owns the handle when present; no statements escape rows().
        if !self.db.get().is_null() {
            unsafe {
                sqlite3_close(self.db.get());
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_receipt_reservation_evicts_oldest_confirmed_and_rollback_restores_order() -> Result<()>
    {
        let name = "Sample wake receipt ledger";
        let mut ledger = WakeReceiptLedger::default();
        for i in 0..MAX_WAKE_RECEIPTS {
            assert_eq!(ledger.reserve(&i.to_string(), name)?, None);
        }
        assert!(ledger.confirm("9"));
        assert!(ledger.confirm("3"));
        assert!(!ledger.confirm("missing"));
        let before = ledger.to_string_rows();
        assert!(ledger.reserve("3", name).is_err());
        assert_eq!(ledger.to_string_rows(), before);

        let evicted = ledger.reserve("new", name)?;
        assert_eq!(evicted, Some((3, ("3".into(), WakeReceipt::Confirmed))));
        assert_eq!(ledger.lookup("0"), Some(WakeReceipt::InFlight));
        assert_eq!(ledger.lookup("3"), None);
        assert_eq!(ledger.lookup("9"), Some(WakeReceipt::Confirmed));
        assert_eq!(ledger.lookup("new"), Some(WakeReceipt::InFlight));
        let mut reloaded = WakeReceiptLedger::from_string_rows(&ledger.to_string_rows()).unwrap();
        assert!(reloaded.rollback("new", evicted));
        assert_eq!(reloaded.to_string_rows(), before);
        assert!(!reloaded.rollback("3", None));
        assert!(!reloaded.rollback("new", None));
        assert_eq!(reloaded.to_string_rows(), before);
        Ok(())
    }

    #[test]
    fn wake_receipt_reservation_fails_closed_with_only_unconfirmed_sends() -> Result<()> {
        let name = "Sample wake receipt ledger";
        let mut ledger = WakeReceiptLedger::default();
        for i in 0..MAX_WAKE_RECEIPTS {
            assert_eq!(ledger.reserve(&i.to_string(), name)?, None);
        }
        let before = ledger.to_bool_rows();
        assert_eq!(before.as_array().unwrap().len(), 128);
        assert_eq!(
            ledger.reserve("new", name).unwrap_err(),
            "Sample wake receipt ledger is full of unconfirmed sends"
        );
        assert_eq!(ledger.to_bool_rows(), before);
        assert!(ledger.rollback("0", None));
        assert_eq!(ledger.reserve("new", name)?, None);
        assert!(ledger.confirm("new"));
        assert!(ledger.confirm("new"));
        assert_eq!(ledger.lookup("new"), Some(WakeReceipt::Confirmed));
        Ok(())
    }

    #[test]
    fn wake_receipt_legacy_formats_round_trip_without_changing_order_ids_or_other_fields() {
        // Fixtures emitted by the pre-timestamp version of the ledger.
        let strings = serde_json::from_str(r#"[[" z ","in_flight"],["a","confirmed"]]"#).unwrap();
        let flags = serde_json::from_str(r#"[[" z ",false],["a",true]]"#).unwrap();
        let mut ordered = json!({"batch_order":[" z ","a"],"batches":{"a":"confirmed"," z ":"in_flight"},"revision":120,"extra":{"nested":true}});
        for ledger in [
            WakeReceiptLedger::from_string_rows(&strings),
            WakeReceiptLedger::from_bool_rows(&flags),
            WakeReceiptLedger::from_ordered_object(&ordered),
        ] {
            let ledger = ledger.unwrap();
            assert_eq!(
                ledger.lookup_at(" z ", u64::MAX),
                Some(WakeReceipt::InFlight)
            );
            assert_eq!(ledger.lookup("a"), Some(WakeReceipt::Confirmed));
            assert_eq!(ledger.to_string_rows(), strings);
            assert_eq!(ledger.to_bool_rows(), flags);
            let mut object = ordered.as_object().unwrap().clone();
            object.remove("batch_order");
            object.remove("batches");
            ledger.write_ordered_object(&mut object);
            assert_eq!(Value::Object(object), ordered);
        }
        let mut ledger = WakeReceiptLedger::from_ordered_object(&ordered).unwrap();
        assert!(ledger.confirm(" z "));
        ledger.write_ordered_object(ordered.as_object_mut().unwrap());
        assert_eq!(ordered["batches"][" z "], "confirmed");
        assert_eq!(ordered["batch_order"], json!([" z ", "a"]));
        assert_eq!(ordered["revision"], 120);
        assert_eq!(ordered["extra"], json!({"nested":true}));
    }

    #[test]
    fn wake_receipt_reservation_reclaims_stale_entries_after_reload() -> Result<()> {
        let name = "Sample wake receipt ledger";
        let now = 2_000_000;
        let cutoff = now - 1_800_000;
        let mut ledger = WakeReceiptLedger::default();
        assert_eq!(ledger.reserve_at("confirmed", name, cutoff - 1)?, None);
        assert!(ledger.confirm("confirmed"));
        assert_eq!(ledger.reserve_at("stale", name, cutoff - 1)?, None);
        assert_eq!(ledger.reserve_at("boundary", name, cutoff)?, None);
        for i in 3..MAX_WAKE_RECEIPTS {
            assert_eq!(ledger.reserve_at(&i.to_string(), name, cutoff + 1)?, None);
        }
        let mut object = serde_json::Map::new();
        ledger.write_ordered_object(&mut object);
        for reloaded in [
            WakeReceiptLedger::from_string_rows(&ledger.to_string_rows()),
            WakeReceiptLedger::from_bool_rows(&ledger.to_bool_rows()),
            WakeReceiptLedger::from_ordered_object(&Value::Object(object)),
        ] {
            let mut reloaded = reloaded.unwrap();
            assert_eq!(reloaded.lookup_at("stale", now), None);
            assert_eq!(reloaded.lookup_at("stale", 0), Some(WakeReceipt::InFlight));
            assert_eq!(
                reloaded.lookup_at("boundary", now),
                Some(WakeReceipt::InFlight)
            );
            assert!(reloaded.reserve_at("boundary", name, now).is_err());
            assert_eq!(reloaded.reserve_at("new", name, now)?, None);
            assert_eq!(
                reloaded.lookup_at("confirmed", now),
                Some(WakeReceipt::Confirmed)
            );
            assert!(reloaded.rollback("new", None));
            assert!(!reloaded.confirm("stale"));
            assert_eq!(reloaded.reserve_at("stale", name, now)?, None);
            assert_eq!(
                reloaded.lookup_at("stale", now),
                Some(WakeReceipt::InFlight)
            );
        }
        assert_eq!(ledger.reserve_at("stale", name, now)?, None);
        assert_eq!(ledger.lookup_at("stale", now), Some(WakeReceipt::InFlight));
        Ok(())
    }

    #[test]
    fn wake_receipt_formats_reject_invalid_or_oversized_ledgers() {
        assert_eq!(
            WakeReceiptLedger::from_string_rows(&Value::Null)
                .unwrap()
                .to_string_rows(),
            json!([])
        );
        assert!(WakeReceiptLedger::from_bool_rows(&Value::Null).is_none());
        assert!(WakeReceiptLedger::from_string_rows(&json!([["a", false]])).is_none());
        assert!(WakeReceiptLedger::from_string_rows(&json!([["a", "unknown"]])).is_none());
        assert!(WakeReceiptLedger::from_bool_rows(&json!([["a", false], ["a", true]])).is_none());
        assert!(WakeReceiptLedger::from_bool_rows(&json!([["a", false, -1]])).is_none());
        assert!(WakeReceiptLedger::from_bool_rows(&json!([["a", true, 1]])).is_none());
        assert!(
            WakeReceiptLedger::from_bool_rows(&json!([["a", false, 0], ["a", true]])).is_none()
        );
        let oversized = (0..=MAX_WAKE_RECEIPTS)
            .map(|id| json!([id.to_string(), false]))
            .collect::<Value>();
        assert!(WakeReceiptLedger::from_bool_rows(&oversized).is_none());
        for object in [
            json!({"batch_order":["b"],"batches":{"a":"in_flight"}}),
            json!({"batch_order":["a","a"],"batches":{"a":"confirmed","b":"in_flight"}}),
            json!({"batch_order":[],"batches":{"a":"in_flight"}}),
            json!({"batch_order":["a"],"batches":{"a":true}}),
        ] {
            assert!(
                WakeReceiptLedger::from_ordered_object(&object).is_none(),
                "{object}"
            );
        }
    }

    #[test]
    fn activity_ledger_paths_hash_raw_ids_and_partition_by_harness() {
        let req = json!({"state_dir":"/state","env":{"CITO_STATE_DIR":"/ignored"}});
        let hash = "13e2b9569d3bd688378c2b71769ea4e9f5ccba4f1290ab89d8de8130626437a0.json";
        for harness in ["sample", "other"] {
            assert_eq!(
                activity_ledger_path(&req, harness, " ../SID "),
                Path::new("/state/activity").join(harness).join(hash)
            );
        }
    }

    #[test]
    fn shell_quote_preserves_one_literal_argument() {
        for raw in ["", "a'b", "two words; $(printf changed)\n*"] {
            let output = std::process::Command::new("/bin/sh")
                .env_clear()
                .args(["-c", &format!("printf '%s' {}", shell_quote(raw))])
                .output()
                .unwrap();
            assert!(output.status.success());
            assert_eq!(output.stdout, raw.as_bytes());
        }
    }

    #[test]
    fn optional_byte_reads_distinguish_absence_from_binary_data_and_errors() {
        let root = std::env::temp_dir().join(random_uuid_v4());
        fs::create_dir(&root).unwrap();
        let path = root.join("bytes");
        let missing = read_optional_bytes(&path);
        fs::write(&path, [0xff, 0x00]).unwrap();
        let bytes = read_optional_bytes(&path);
        let invalid = read_optional_bytes(&root);
        fs::remove_dir_all(root).unwrap();
        assert_eq!(missing, Ok(None));
        assert_eq!(bytes, Ok(Some(vec![0xff, 0x00])));
        assert!(invalid.is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn process_start_time_converts_microseconds_without_overflow() {
        assert_eq!(process_start_time("0:0"), Some(UNIX_EPOCH));
        assert_eq!(
            process_start_time("1:999999"),
            UNIX_EPOCH.checked_add(Duration::new(1, 999_999_000))
        );
        for invalid in [
            "1",
            "1:2:3",
            "1:-1",
            "1:1000000",
            "1:4294967295",
            "18446744073709551615:1",
        ] {
            assert_eq!(process_start_time(invalid), None, "{invalid}");
        }
        let started = process_start(std::process::id()).unwrap();
        assert!(process_start_time(&started).is_some_and(|start| start <= SystemTime::now()));
    }

    #[test]
    fn caller_env_keeps_only_flat_nonblank_allowlisted_strings() {
        let env =
            json!({"A":" value ","B":" ","C":{"id":"nested"},"D":42,"OTHER_TOKEN":"sentinel"});
        assert_eq!(
            caller_env_from(["A", "B", "C", "D", "E"].into_iter(), |k| env[k]
                .as_str()
                .map(str::to_owned)),
            json!({"A":" value "})
        );
    }

    #[test]
    fn cli_binary_explicit_override_is_fail_closed_and_fallbacks_are_ordered() {
        let root = std::env::temp_dir().join(random_uuid_v4());
        let bin = "sample-cli";
        let extra = root.join("extra");
        let path = root.join("path").join(bin);
        let user = root.join(".cargo/bin").join(bin);
        for file in [&extra, &path, &user] {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, b"#!/bin/sh\n").unwrap();
            fs::set_permissions(file, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let mut req =
            json!({"env":{"SAMPLE_OVERRIDE":user,"PATH":path.parent(),"HOME":root.to_path_buf()}});
        let lookup = |req: &Value| {
            resolve_cli_binary(req, "SAMPLE_OVERRIDE", bin, std::slice::from_ref(&extra))
        };
        assert_eq!(lookup(&req), Some(user.clone()));
        req["env"]["SAMPLE_OVERRIDE"] = json!(root.join("missing"));
        assert_eq!(lookup(&req), None);
        fs::set_permissions(&user, fs::Permissions::from_mode(0o600)).unwrap();
        req["env"]["SAMPLE_OVERRIDE"] = json!(user);
        assert_eq!(lookup(&req), None);
        fs::set_permissions(&user, fs::Permissions::from_mode(0o700)).unwrap();
        req["env"]["SAMPLE_OVERRIDE"] = json!(" ");
        assert_eq!(lookup(&req), Some(extra.clone()));
        fs::remove_file(&extra).unwrap();
        assert_eq!(lookup(&req), Some(path.clone()));
        fs::remove_file(path).unwrap();
        assert_eq!(lookup(&req), Some(user));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cli_binary_tilde_override_is_expanded_and_fail_closed() {
        let root = std::env::temp_dir().join(random_uuid_v4());
        fs::create_dir(&root).unwrap();
        let bin = root.join("sample-cli");
        let fallback = root.join("fallback");
        for path in [&bin, &fallback] {
            fs::write(path, b"#!/bin/sh\n").unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let mut req = json!({"env":{"HOME":root,"SAMPLE_OVERRIDE":"~/sample-cli"}});
        let lookup = |req: &Value| {
            resolve_cli_binary(
                req,
                "SAMPLE_OVERRIDE",
                "sample-cli",
                std::slice::from_ref(&fallback),
            )
        };
        assert_eq!(lookup(&req), Some(bin.clone()));
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(lookup(&req), None);
        req["env"]["SAMPLE_OVERRIDE"] = json!("~/missing");
        assert_eq!(lookup(&req), None);
        req["env"]["SAMPLE_OVERRIDE"] = json!("~");
        assert_eq!(lookup(&req), None); // HOME is a directory, not an executable file.
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rfc3339_timestamps_apply_offsets_and_truncate_submilliseconds() {
        for raw in [
            "2024-01-01T00:00:00.123Z",
            "2024-01-01T05:30:00.123456+05:30",
            "2023-12-31T21:00:00.123-03:00",
            "2024-01-01t23:59:00.123+23:59",
        ] {
            assert_eq!(parse_rfc3339_ms(raw), Some(1_704_067_200_123), "{raw}");
        }
        for (raw, expected) in [
            ("1969-12-31T23:59:00-00:01", 0),
            ("1970-01-01T00:00:00.1z", 100),
            ("1970-01-01T00:00:00.01Z", 10),
            ("2000-02-29T00:00:00Z", 951_782_400_000),
            ("2024-02-29T00:00:00Z", 1_709_164_800_000),
        ] {
            assert_eq!(parse_rfc3339_ms(raw), Some(expected), "{raw}");
        }
    }

    #[test]
    fn rfc3339_timestamps_reject_invalid_dates_times_and_zones() {
        for raw in [
            "2025-02-29T00:00:00Z",
            "2100-02-29T00:00:00Z",
            "2024-13-01T00:00:00Z",
            "2024-00-01T00:00:00Z",
            "2024-04-31T00:00:00Z",
            "2024-01-00T00:00:00Z",
            "2024-01-01T24:00:00Z",
            "2024-01-01T00:60:00Z",
            "2024-01-01T00:00:60Z",
            "2024-01-01T00:00:00+24:00",
            "2024-01-01T00:00:00-00:60",
            "2024-01-01T00:00:00++1:00",
            "2024-01-01T00:00:00+01:0",
            "2024-01-01T00:00:00.Z",
            "2024-01-01T00:00:00Zx",
            "2024-01-01T00:00:00",
            "2024-01-01 00:00:00Z",
            "2024-0é-01T00:00:00Z",
            "1970-01-01T00:00:00+00:01",
        ] {
            assert_eq!(parse_rfc3339_ms(raw), None, "{raw}");
        }
    }

    #[test]
    fn normalize_epoch_ms_scales_only_seconds() {
        for (raw, expected) in [
            (0, 0),
            (1_704_067_200, 1_704_067_200_000),
            (99_999_999_999, 99_999_999_999_000),
            (100_000_000_000, 100_000_000_000),
            (1_704_067_200_000, 1_704_067_200_000),
            (u64::MAX, u64::MAX),
        ] {
            assert_eq!(normalize_epoch_ms(raw), expected, "{raw}");
        }
    }

    #[test]
    fn daemon_port_checks_both_sources_and_prefers_environment() {
        let config = json!(4321);
        assert_eq!(resolve_daemon_port(None, None), Ok(4290));
        assert_eq!(resolve_daemon_port(None, Some(&config)), Ok(4321));
        assert_eq!(
            resolve_daemon_port(Some(" 65535 "), Some(&config)),
            Ok(65535)
        );
        assert!(resolve_daemon_port(Some("0"), Some(&config)).is_err());
        assert!(resolve_daemon_port(Some("1234"), Some(&json!(65536))).is_err());
    }

    #[test]
    fn atomic_publication_preserves_link_and_target_mode() {
        let root = std::env::temp_dir().join(format!(
            "cito-publication-{}-{}",
            std::process::id(),
            now_ms()
        ));
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let target = root.join("new/settings");
        let link = root.join("link");
        std::os::unix::fs::symlink("new/settings", &link).unwrap();
        atomic_write(&link, b"created").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"created");
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        atomic_write(&link, b"updated").unwrap();
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o640
        );
        atomic_write_with_mode(&link, b"private", Some(0o600)).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"private");
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        std::os::unix::fs::symlink("cycle", root.join("cycle")).unwrap();
        assert!(atomic_write(&root.join("cycle"), b"bad").is_err());
        std::os::unix::fs::symlink("missing", root.join("dangling")).unwrap();
        std::os::unix::fs::symlink("dangling", root.join("chain")).unwrap();
        assert!(atomic_write(&root.join("chain"), b"bad").is_err());
        assert!(root.join("dangling").is_symlink());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn alive_rejects_process_group_and_out_of_range_ids() {
        assert!(!alive(0));
        assert!(!alive(u32::MAX));
        assert!(alive(std::process::id()));
    }

    #[test]
    fn pid_metadata_separates_transport_and_caller_claims() -> Result<()> {
        let transport = json!({"_meta":{"_stdio":{"endpoint_pid":101}}});
        assert_eq!(explicit_pid(&transport)?, Some(101));
        assert_eq!(caller_supplied_pid(&transport)?, None);
        assert_eq!(caller_pid_roots(&transport)?, vec![101]);
        for envelope in ["meta", "_meta"] {
            let mut request = json!({});
            request[envelope] = json!({"http_transport":true});
            assert!(caller_pid_roots(&request)?.is_empty());
            request[envelope]["http_client_pid"] = json!(202);
            assert_eq!(caller_pid_roots(&request)?, vec![202]);
            request["http_client_pid"] = json!(303);
            assert_eq!(caller_pid_roots(&request)?, vec![303]);
            request["endpoint_pid"] = json!(404);
            assert_eq!(caller_pid_roots(&request)?, vec![404]);
        }
        for key in ["pid", "endpoint_pid", "bridgePid", "bridgePID"] {
            let mut request = transport.clone();
            request["_meta"]["nested"] = json!([{key:202}]);
            assert_eq!(caller_supplied_pid(&request)?, Some(202));
            assert_eq!(caller_pid_roots(&request)?, vec![202]);
        }
        for value in [json!(0), json!(-1), json!("101"), json!(u64::MAX)] {
            assert!(caller_pid_hint(&json!({"nested":[{"pid":value}]}), true).is_err());
        }
        assert!(caller_pid_hint(&json!({"pid":101,"nested":{"bridgePID":202}}), true).is_err());
        Ok(())
    }

    #[test]
    fn native_process_queries_preserve_invocation_parent_and_cwd() -> Result<()> {
        let pid = std::process::id();
        let identity = process_identity(pid)?;
        assert_eq!(
            process_start(pid).as_deref(),
            identity["started_at"].as_str()
        );
        assert_eq!(process_identity(pid)?, identity);
        // SAFETY: getppid has no pointer or ownership requirements.
        assert_eq!(process_parent(pid), Some(unsafe { libc::getppid() } as u32));
        assert_eq!(
            std::fs::canonicalize(process_cwd(pid)?).map_err(|e| e.to_string())?,
            std::env::current_dir().map_err(|e| e.to_string())?
        );
        assert!(user_processes()?.contains(&pid));
        assert!(!str_at(&identity, "command").unwrap_or("").is_empty());
        assert!(process_identity(u32::MAX).is_err());
        Ok(())
    }

    #[test]
    fn file_projection_cache_tracks_metadata_and_skips_unchanged_parse_and_write() -> Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "cito-file-cache-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let result = (|| {
            let source = dir.join("session.jsonl");
            std::fs::write(&source, "first").map_err(|e| e.to_string())?;
            let req = json!({"state_dir":dir});
            let reads = std::cell::Cell::new(0);
            let read = || {
                reads.set(reads.get() + 1);
                Ok(json!(
                    std::fs::read_to_string(&source).map_err(|e| e.to_string())?
                ))
            };
            assert_eq!(
                cached_file_projection(&req, "cache", &source, read)?,
                "first"
            );
            assert_eq!(
                cached_file_projection(&req, "cache", &source, read)?,
                "first"
            );
            assert_eq!(reads.get(), 1);
            let replacement = dir.join("replacement");
            std::fs::write(&replacement, "other").map_err(|e| e.to_string())?;
            std::fs::rename(&replacement, &source).map_err(|e| e.to_string())?;
            assert_eq!(
                cached_file_projection(&req, "cache", &source, read)?,
                "other"
            );
            assert_eq!(
                reads.get(),
                2,
                "Same-size replacement invalidates by vnode identity"
            );
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(dir);
        result
    }

    #[test]
    fn retry_backoff_is_bounded_and_reset_restores_the_initial_interval() {
        let mut backoff = RetryBackoff::default();
        let first = backoff.failed();
        assert!((Duration::from_millis(250)..=Duration::from_millis(312)).contains(&first));
        let second = backoff.failed();
        assert!(second >= Duration::from_millis(500));
        for _ in 0..100 {
            assert!(backoff.failed() <= Duration::from_secs(30));
        }
        backoff.reset();
        assert!(backoff.failed() < Duration::from_millis(500));
    }

    #[test]
    fn wake_pipe_blocks_until_notification_and_coalesces_without_losing_readiness() -> Result<()> {
        let wake = std::sync::Arc::new(WakePipe::new()?);
        let worker = wake.clone();
        let (ready, wait) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            ready.send(()).map_err(|e| e.to_string())?;
            poll_until(
                &mut [libc::pollfd {
                    fd: worker.read_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                }],
                None,
            )
        });
        wait.recv_timeout(Duration::from_secs(1))
            .map_err(|e| e.to_string())?;
        for _ in 0..10 {
            wake.notify();
        }
        assert!(waiter.join().map_err(|_| "Wake waiter panicked")??);
        wake.drain();
        assert!(!poll_until(
            &mut [libc::pollfd {
                fd: wake.read_fd(),
                events: libc::POLLIN,
                revents: 0
            }],
            Some(std::time::Instant::now())
        )?);
        Ok(())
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
    #[test]
    fn mutation_preserves_symlink_target_mode_and_absent_file_cleanliness() {
        let root = std::env::temp_dir().join(format!(
            "cito-mutate-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let target = root.join("settings");
        let link = root.join("alias");
        fs::write(&target, "original").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let mutation = mutate(&json!({"op":"setup_apply"}), "fixture", &link, |old| {
            assert_eq!(old, Some("original"));
            Ok(Some("updated".into()))
        })
        .unwrap();
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_to_string(&target).unwrap(), "updated");
        let backup = PathBuf::from(mutation["backupPath"].as_str().unwrap());
        assert_eq!(
            fs::metadata(&backup).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read_to_string(&backup).unwrap(), "original");
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o640
        );
        mutate(&json!({"op":"setup_remove"}), "fixture", &link, |_| {
            Ok(None)
        })
        .unwrap();
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(!target.exists());
        assert!(!root.join("settings.cito.lock").exists());
        let missing = root.join("missing/parent/settings");
        mutate(&json!({"op":"setup_remove"}), "fixture", &missing, |_| {
            Ok(None)
        })
        .unwrap();
        assert!(!root.join("missing").exists());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        let dangling = root.join("dangling");
        std::os::unix::fs::symlink("new/parent/settings", &dangling).unwrap();
        mutate(&json!({"op":"setup_apply"}), "fixture", &dangling, |old| {
            assert_eq!(old, None);
            Ok(Some("created through link".into()))
        })
        .unwrap();
        assert!(fs::symlink_metadata(&dangling)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            fs::read_to_string(root.join("new/parent/settings")).unwrap(),
            "created through link"
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn remove_sidecar_and_absent_file_creation_share_one_mutation_owner() {
        let root =
            std::env::temp_dir().join(format!("cito-lock-{}-{}", std::process::id(), now_ms()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("settings");
        fs::write(&path, "0").unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(12));
        let workers: Vec<_> = (0..12)
            .map(|_| {
                let (path, barrier) = (path.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    for _ in 0..8 {
                        mutate(&json!({"op":"setup_remove"}), "fixture", &path, |old| {
                            let n: usize = old.unwrap_or("0").parse().unwrap();
                            std::thread::sleep(Duration::from_millis(1));
                            Ok(Some((n + 1).to_string()))
                        })
                        .unwrap();
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), "96");
        assert!(!root.join("settings.cito.lock").exists());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn shared_file_locks_coexist_and_exclude_writers_until_both_drop() {
        let root = std::env::temp_dir().join(format!("cito-shared-lock-{}", random_uuid_v4()));
        fs::create_dir(&root).unwrap();
        let path = root.join("wake.lock");
        let first = FileLock::try_acquire_shared(&path).unwrap().unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let second = FileLock::try_acquire_shared(&path).unwrap().unwrap();
        let try_exclusive = || {
            FileLock::acquire_interruptible(&path, &mut || Err("Exclusive lock contended".into()))
        };
        assert!(matches!(try_exclusive(), Err(error) if error == "Exclusive lock contended"));
        drop(first);
        assert!(matches!(try_exclusive(), Err(error) if error == "Exclusive lock contended"));
        drop(second);

        let exclusive = try_exclusive().unwrap();
        assert!(FileLock::try_acquire_shared(&path).unwrap().is_none());
        drop(exclusive);
        assert!(FileLock::try_acquire_shared(&path).unwrap().is_some());

        let link = root.join("link.lock");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(FileLock::try_acquire_shared(&link).is_err());
        assert!(FileLock::try_acquire_shared(&root).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn interpreter_entrypoint_ignores_loader_values_and_rejects_eval() {
        assert_eq!(process_entrypoint("/Applications/Runtime Tools/node\0--require\0/tmp/preload with spaces.js\0/Users/alice/Agent Tools/example.mjs\0--session\0other\0"), Some(("/Applications/Runtime Tools/node", Some("/Users/alice/Agent Tools/example.mjs"))));
        assert_eq!(
            process_entrypoint("/Applications/Agent Tools/agent\0--flag\0"),
            Some(("/Applications/Agent Tools/agent", None))
        );
        assert_eq!(process_entrypoint("node\0-e\0/tmp/fake script.js\0"), None);
        assert_eq!(process_entrypoint("node --require /tmp/preload.js --experimental-strip-types /tmp/program.js --session other"), Some(("node", Some("/tmp/program.js"))));
        assert_eq!(process_entrypoint("node -e /tmp/program.js"), None);
        assert_eq!(
            process_entrypoint("bun run -- /tmp/program.js"),
            Some(("bun", Some("/tmp/program.js")))
        );
    }

    #[test]
    fn remove_except_atomically_removes_unprotected_tree_and_preserves_kept_paths() {
        let root = std::env::temp_dir().join(format!("cito-remove-except-{}", random_uuid_v4()));
        let keep_dir = root.join("keep");
        let kept_file = keep_dir.join("config.json");
        let drop_sub = keep_dir.join("stale");
        let drop_tree = root.join("runtime");
        fs::create_dir_all(&drop_sub).unwrap();
        fs::create_dir_all(drop_tree.join("nested")).unwrap();
        fs::write(&kept_file, "{}").unwrap();
        fs::write(drop_sub.join("old.txt"), "old").unwrap();
        fs::write(drop_tree.join("nested/item.txt"), "x").unwrap();

        assert!(remove_except(&drop_tree, std::slice::from_ref(&kept_file)).unwrap());
        assert!(!drop_tree.exists());
        assert!(remove_except(&keep_dir, std::slice::from_ref(&kept_file)).unwrap());
        assert!(kept_file.exists());
        assert!(!drop_sub.exists());
        let leftovers: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(leftovers, vec!["keep"]);
        fs::remove_dir_all(root).unwrap();
    }
}
