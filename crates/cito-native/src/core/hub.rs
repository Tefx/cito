//! One persisted HubEngine for embedded and standalone HTTP deployments.
use super::auth::{env_value, principal_ids_equal, principal_matches, HubAuth};
use super::database::{Connection, Database};
use super::hub_plugins::{self, ChannelProcess, CHANNEL_RETRY_DELAY};
use super::identity::{
    alternate_oidc_principal, hash, listener_id, principal, string as s, ReferenceClass,
};
use super::lease::evaluate_node_lease;
use super::plugins::PluginDescriptor as ChannelPlugin;
use crate::core::primitives::LOCAL_HUB_URL;
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde_json::{json, Value};
use std::collections::HashMap;

mod channel_config;
mod channels;
mod cli;
mod delivery;
mod directory;
mod event_push;
mod http;
mod management;
mod mcp;
mod mcp_node;
mod replies;
mod rpc;
mod storage;
mod streams;
mod worker;

pub(super) use channel_config::channel_display_label;
use channel_config::*;
#[cfg(test)]
use channels::*;
#[cfg(test)]
use cli::cli_options;
pub use cli::run_hub_cli;
pub(super) use cli::USAGE;
use delivery::*;
use directory::*;
#[cfg(test)]
use http::sse_wait;
pub use http::HubServer;
pub(in crate::core) use http::PreparedHubServer;
use replies::*;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc, Arc, Mutex,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use storage::*;
use streams::*;

const SIGNALS: &str = "CITO_SIGNALS";
const REPLY_WINDOW_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const MAX_SNAPSHOT_BYTES: usize = 2 * 1024 * 1024;
const MAX_RPC_BYTES: usize = 8 * 1024 * 1024;
const MAX_STREAM_CONFIG_BYTES: usize = 64 * 1024;
const MAX_STREAM_IDENTIFIER_BYTES: usize = 256;
// Includes the RPC envelope and fixed snapshot fields; the cursor is counted separately.
const PAGE_OVERHEAD: usize = 128;
const KV_STREAM: &str = "KV_cito_listeners";
const KV_SELECT: &str =
    "SELECT key,revision,created_ms,CAST(value AS TEXT) AS value,hex(value) AS value_hex,principal_id,scope FROM hub_kv";
const SIGNAL_SELECT: &str = "SELECT seq,subject,signal_id,created_ms,CAST(data AS TEXT) AS data,hex(data) AS data_hex,acked_at_ms,sender_principal_id,remote_ingress FROM hub_signals";
pub(super) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}
fn n(v: &Value, k: &str) -> i64 {
    v[k].as_i64().unwrap_or(0)
}
fn valid_seq(seq: &Value) -> bool {
    seq.as_i64().is_some_and(|seq| seq > 0)
}
fn authoritative_lease(registration: &mut Value, now: u64) -> &'static str {
    if let Some(fields) = registration.as_object_mut() {
        fields.remove("server_now_ms");
    }
    evaluate_node_lease(registration, now)
}
fn parse(v: &Value, k: &str) -> Value {
    serde_json::from_str(s(v, k)).unwrap_or(Value::Null)
}
fn one(c: &Connection, sql: &str, args: &[Value]) -> Result<Option<Value>, String> {
    Ok(c.query(sql, args)?.into_iter().next())
}
fn required<'a>(p: &'a Value, key: &str) -> Result<&'a str, String> {
    p[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("INVALID_INPUT: {key} is required"))
}
fn decode_payload(p: &Value) -> Result<Vec<u8>, String> {
    if let Some(encoded) = p.get("data_b64").filter(|v| !v.is_null()) {
        return B64
            .decode(
                encoded
                    .as_str()
                    .ok_or("INVALID_INPUT: data_b64 must be a string")?,
            )
            .map_err(|_| "INVALID_INPUT: invalid base64".into());
    }
    let Some(raw) = p.get("data") else {
        return Ok(Vec::new());
    };
    if let Some(text) = raw.as_str() {
        return Ok(text.as_bytes().to_vec());
    }
    let bytes = if raw["type"] == "Buffer" {
        raw.get("data")
    } else {
        Some(raw)
    };
    if let Some(array) = bytes.and_then(Value::as_array) {
        return array
            .iter()
            .map(|v| {
                v.as_u64()
                    .and_then(|n| u8::try_from(n).ok())
                    .ok_or_else(|| "INVALID_INPUT: data must contain bytes in 0..255".into())
            })
            .collect();
    }
    serde_json::to_vec(raw).map_err(|_| "INVALID_INPUT: invalid raw payload".into())
}
fn payload_metadata(raw: &[u8]) -> Value {
    serde_json::from_str::<Value>(&String::from_utf8_lossy(raw))
        .ok()
        .filter(Value::is_object)
        .unwrap_or(Value::Null)
}
fn blob_literal(raw: &[u8]) -> String {
    // Only generated hex digits enter SQL. This preserves arbitrary bytes without
    // requiring changes to the shared Database's JSON/text binding API.
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut literal = String::with_capacity(raw.len() * 2 + 3);
    literal.push_str("X'");
    for b in raw {
        literal.push(HEX[(b >> 4) as usize] as char);
        literal.push(HEX[(b & 15) as usize] as char);
    }
    literal.push('\'');
    literal
}
fn stored_bytes(row: &Value, column: &str) -> Result<Vec<u8>, String> {
    let hex = row[format!("{column}_hex")]
        .as_str()
        .ok_or("INTERNAL_ERROR: missing SQLite blob projection")?;
    if hex.len() % 2 != 0 {
        return Err("INTERNAL_ERROR: invalid SQLite blob projection".into());
    }
    hex.as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            std::str::from_utf8(pair)
                .ok()
                .and_then(|s| u8::from_str_radix(s, 16).ok())
                .ok_or_else(|| "INTERNAL_ERROR: invalid SQLite blob projection".into())
        })
        .collect()
}
fn encoded(v: &Value) -> String {
    B64.encode(v.to_string())
}
fn random_id(prefix: &str) -> Result<String, String> {
    Ok(format!("{prefix}{}", crate::support::try_random_hex(16)?))
}
/// The column is absent on rows from legacy or rollback writers. Never coerce it to local.
fn stored_remote_ingress(row: &Value) -> Option<bool> {
    match row["remote_ingress"].as_i64() {
        Some(0) => Some(false),
        Some(1) => Some(true),
        _ => None,
    }
}
fn merge(base: &mut Value, patch: &Value) {
    if let (Some(a), Some(b)) = (base.as_object_mut(), patch.as_object()) {
        for (k, v) in b {
            a.insert(k.clone(), v.clone());
        }
    }
}
fn audit(
    c: &Connection,
    pid: &str,
    action: &str,
    target: &str,
    detail: &Value,
) -> Result<(), String> {
    c.execute("INSERT INTO hub_audit_log(ts_ms,principal_id,action,target_id,detail_json) VALUES(?,?,?,?,?)",&[json!(now_ms()),json!(pid),json!(action),json!(target),json!(detail.to_string())])?;
    Ok(())
}
fn principal_id(p: Option<&Value>) -> &str {
    p.map(|p| s(p, "principal_id")).unwrap_or("")
}
pub(super) fn configured_auth_mode(config: &Value) -> Option<&str> {
    if config["url"] == LOCAL_HUB_URL {
        return Some("none");
    }
    config["authMode"]
        .as_str()
        .or_else(|| config["auth_mode"].as_str())
}

pub(super) fn default_registration_scope(auth_mode: &str) -> &'static str {
    if auth_mode == "oidc" {
        "self"
    } else {
        "workspace"
    }
}

fn oidc(p: Option<&Value>) -> bool {
    p.is_some_and(|p| {
        p["oidc"] == true
            || s(p, "principal_id").starts_with("oidc:")
            // Treat even malformed URL-shaped stored identities as restricted callers.
            || s(p, "principal_id").starts_with("https://") || s(p,"principal_id").starts_with("http://")
    })
}
fn owns_principal(stored: &str, p: Option<&Value>) -> bool {
    p.is_some_and(|p| principal_matches(stored, p))
}
fn visible(row: &Value, p: Option<&Value>) -> bool {
    !oidc(p) || s(row, "scope") != "self" || owns_principal(s(row, "principal_id"), p)
}
fn own(c: &Connection, key: &str, p: Option<&Value>) -> Result<(), String> {
    if oidc(p) {
        let r = kv_row(c, key)?.ok_or("FORBIDDEN: target registration not found")?;
        if !owns_principal(s(&r, "principal_id"), p) {
            return Err("FORBIDDEN: node belongs to another principal".into());
        }
    }
    Ok(())
}
fn admin(p: Option<&Value>) -> Result<(), String> {
    if !oidc(p) {
        return Ok(());
    }
    let p = p.ok_or("FORBIDDEN: admin required")?;
    let users = env_value("CITO_OIDC_ADMIN_USERS").unwrap_or_default();
    if users
        .split(',')
        .map(str::trim)
        .any(|u| !u.is_empty() && u == s(p, "sub"))
    {
        Ok(())
    } else {
        Err("FORBIDDEN: Hub administrator required".into())
    }
}
const MAX_SUBSCRIBER_BYTES: usize = 2 * MAX_RPC_BYTES;

#[derive(Debug)]
pub struct EventFrame {
    bytes: Arc<str>,
    queued_bytes: Arc<AtomicUsize>,
    #[cfg(test)]
    decoded: std::sync::OnceLock<Value>,
}
impl std::fmt::Display for EventFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.bytes)
    }
}
impl Drop for EventFrame {
    fn drop(&mut self) {
        self.queued_bytes
            .fetch_sub(self.bytes.len(), Ordering::Relaxed);
    }
}
#[cfg(test)]
impl std::ops::Deref for EventFrame {
    type Target = Value;
    fn deref(&self) -> &Value {
        self.decoded
            .get_or_init(|| serde_json::from_str(&self.bytes).unwrap())
    }
}
#[cfg(test)]
impl PartialEq<Value> for EventFrame {
    fn eq(&self, other: &Value) -> bool {
        &**self == other
    }
}
struct Subscriber {
    principal: Option<Value>,
    tx: mpsc::SyncSender<EventFrame>,
    queued_bytes: Arc<AtomicUsize>,
    wake: Arc<crate::support::WakePipe>,
    identity: Arc<()>,
}
impl Subscriber {
    fn disconnect(self) {
        // A receiver awakened for the last time must observe disconnection after draining.
        drop(self.tx);
        self.wake.notify();
    }
}
pub struct Subscription {
    pub wake: Arc<crate::support::WakePipe>,
    receiver: mpsc::Receiver<EventFrame>,
    owner: std::sync::Weak<Inner>,
    identity: Arc<()>,
}
impl std::ops::Deref for Subscription {
    type Target = mpsc::Receiver<EventFrame>;
    fn deref(&self) -> &Self::Target {
        &self.receiver
    }
}
impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(owner) = self.owner.upgrade() {
            if let Ok(mut subscribers) = owner.subscribers.lock() {
                subscribers.retain(|sub| !Arc::ptr_eq(&sub.identity, &self.identity));
            }
        }
    }
}
#[cfg(test)]
type WorkerWaitHook = Box<dyn FnOnce() + Send>;

struct Inner {
    db: Database,
    push: event_push::Push,
    advertised_name: String,
    data_dir: PathBuf,
    closed: Arc<AtomicBool>,
    channels_active: AtomicBool,
    subscribers: Mutex<Vec<Subscriber>>,
    plugins: Mutex<Vec<ChannelPlugin>>,
    processes: Mutex<HashMap<String, Arc<ChannelProcess>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    changed: Arc<(Mutex<u64>, std::sync::Condvar)>,
    lifecycle: Mutex<()>,
    #[cfg(test)]
    worker_ticks: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    before_worker_wait: Mutex<Option<WorkerWaitHook>>,
    default_human_scope: &'static str,
    management_default: management::Policy,
}
#[derive(Clone, Copy)]
struct Caller<'a> {
    principal: Option<&'a Value>,
    remote_ingress: Option<bool>,
}

#[derive(Clone)]
pub struct HubEngine {
    inner: Arc<Inner>,
}
impl HubEngine {
    pub fn reset_data(&self) -> Result<(), String> {
        let _lifecycle = self
            .inner
            .lifecycle
            .lock()
            .map_err(|_| "Channel lifecycle lock poisoned")?;
        let ids = self
            .inner
            .processes
            .lock()
            .map_err(|_| "Channel process lock poisoned")?
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        for id in ids {
            self.stop_process(&id)?;
        }
        Self::clear_tables(&self.inner.db)
    }

    pub(super) fn close_database(&self) -> Result<(), String> {
        self.inner.db.close()
    }

    pub fn open(data_dir: &Path) -> Result<Self, String> {
        Self::open_with_auth_mode(data_dir, "none")
    }
    pub fn open_with_auth_mode(data_dir: &Path, auth_mode: &str) -> Result<Self, String> {
        Self::open_with_channels(data_dir, auth_mode, true)
    }

    pub(super) fn open_with_channels(
        data_dir: &Path,
        auth_mode: &str,
        channels_active: bool,
    ) -> Result<Self, String> {
        Self::open_named(data_dir, auth_mode, channels_active, "local")
    }

    fn open_named(
        data_dir: &Path,
        auth_mode: &str,
        channels_active: bool,
        advertised_name: &str,
    ) -> Result<Self, String> {
        Self::open_configured(
            data_dir,
            auth_mode,
            channels_active,
            advertised_name,
            event_push::Push::configured(auth_mode),
        )
    }

    fn open_configured(
        data_dir: &Path,
        auth_mode: &str,
        channels_active: bool,
        advertised_name: &str,
        push: event_push::Push,
    ) -> Result<Self, String> {
        if !matches!(auth_mode, "none" | "token" | "oidc") {
            return Err("INVALID_INPUT: Unknown Hub auth mode".into());
        }
        super::plugins::env_path("CITO_PLUGIN_DIR")?;
        let db = Self::open_database(data_dir)?;
        let closed = Arc::new(AtomicBool::new(false));
        db.cancel_busy_on_close(closed.clone())?;
        let engine = Self {
            inner: Arc::new(Inner {
                db,
                push,
                advertised_name: advertised_name.into(),
                data_dir: data_dir.to_owned(),
                closed,
                channels_active: AtomicBool::new(channels_active),
                subscribers: Mutex::new(Vec::new()),
                plugins: Mutex::new(hub_plugins::discover(
                    &super::plugins::plugin_roots_for_executable(
                        data_dir,
                        std::env::current_exe().ok().as_deref(),
                    ),
                    Some(&data_dir.join("plugins")),
                )?),
                processes: Mutex::new(HashMap::new()),
                worker: Mutex::new(None),
                changed: Arc::new((Mutex::new(0), std::sync::Condvar::new())),
                lifecycle: Mutex::new(()),
                #[cfg(test)]
                worker_ticks: std::sync::atomic::AtomicUsize::new(0),
                #[cfg(test)]
                before_worker_wait: Mutex::new(None),
                default_human_scope: default_registration_scope(auth_mode),
                management_default: if auth_mode == "oidc" {
                    management::Policy::Ask
                } else {
                    management::Policy::Allow
                },
            }),
        };
        engine.seed_environment()?;
        engine.restore_attachments()?;
        // Establish the maintenance epoch before publishing the engine or starting workers.
        engine.inner.db.transaction(maintain)?;
        let committed = Arc::downgrade(&engine.inner);
        engine.inner.db.set_commit_notifier(move || {
            if let Some(inner) = committed.upgrade() {
                HubEngine { inner }.wake_worker();
            }
        })?;
        let weak = Arc::downgrade(&engine.inner);
        let changed = engine.inner.changed.clone();
        let worker = thread::Builder::new()
            .name("cito-hub".into())
            .spawn(move || loop {
                let observed = match changed.0.lock() {
                    Ok(v) => *v,
                    Err(_) => break,
                };
                let Some(inner) = weak.upgrade() else { break };
                if inner.closed.load(Ordering::SeqCst) {
                    break;
                }
                let e = HubEngine { inner };
                let failed = e
                    .tick()
                    .map_err(|err| eprintln!("cito hub: {err}"))
                    .is_err();
                if e.inner.closed.load(Ordering::Acquire) {
                    break;
                }
                let delay = e.worker_delay().unwrap_or(CHANNEL_RETRY_DELAY);
                #[cfg(test)]
                if failed {
                    if let Some(hook) = e.inner.before_worker_wait.lock().unwrap().take() {
                        hook();
                    }
                }
                let Ok(version) = changed.0.lock() else { break };
                if e.inner.closed.load(Ordering::SeqCst) {
                    break;
                }
                // Keep work committed during tick pending. Diagnostic-only transactions
                // do not advance this generation, so persistent failures still back off.
                let _ = changed.1.wait_timeout_while(
                    version,
                    if failed { CHANNEL_RETRY_DELAY } else { delay },
                    |v| *v == observed && !e.inner.closed.load(Ordering::SeqCst),
                );
            })
            .map_err(|e| format!("Cannot start Hub worker: {e}"))?;
        *engine
            .inner
            .worker
            .lock()
            .map_err(|_| "Hub worker lock poisoned")? = Some(worker);
        Ok(engine)
    }
    pub fn set_plugin_roots(&self, roots: &[PathBuf]) -> Result<(), String> {
        let roots: Vec<_> = roots.iter().map(|root| (root.clone(), false)).collect();
        let plugins = hub_plugins::discover(&roots, Some(&self.inner.data_dir.join("plugins")))?;
        *self
            .inner
            .plugins
            .lock()
            .map_err(|_| "Plugin registry lock poisoned")? = plugins;
        self.seed_environment()?;
        Ok(())
    }
    pub fn subscribe(&self, principal: Option<Value>) -> Result<Subscription, String> {
        let (tx, receiver) = mpsc::sync_channel(256);
        let wake = Arc::new(crate::support::WakePipe::new()?);
        let identity = Arc::new(());
        let mut subscribers = self
            .inner
            .subscribers
            .lock()
            .map_err(|_| "Subscriber lock poisoned")?;
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err("UNAVAILABLE: Hub is closing".into());
        }
        subscribers.push(Subscriber {
            principal,
            tx,
            queued_bytes: Arc::new(AtomicUsize::new(0)),
            wake: wake.clone(),
            identity: identity.clone(),
        });
        Ok(Subscription {
            wake,
            receiver,
            owner: Arc::downgrade(&self.inner),
            identity,
        })
    }
    pub fn shutdown(&self) {
        self.shutdown_before(|| {});
    }
    pub(in crate::core) fn shutdown_before(&self, join_listener: impl FnOnce()) {
        if self.inner.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.wake_worker();
        if let Ok(mut subs) = self.inner.subscribers.lock() {
            for sub in subs.drain(..) {
                sub.disconnect();
            }
        }
        let processes = self
            .inner
            .processes
            .lock()
            .map(|mut p| p.drain().map(|(_, v)| v).collect::<Vec<_>>())
            .unwrap_or_default();
        for p in &processes {
            p.cancel_requests();
        }
        join_listener();
        for p in processes {
            p.shutdown();
        }
        if let Ok(mut w) = self.inner.worker.lock() {
            if let Some(w) = w.take() {
                let _ = w.join();
            }
        }
        self.inner.push.shutdown();
    }
    #[cfg(test)]
    pub fn pause_worker(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        self.wake_worker();
        if let Some(worker) = self.inner.worker.lock().unwrap().take() {
            worker.join().unwrap();
        }
        self.inner.closed.store(false, Ordering::SeqCst);
    }

    pub fn set_channels_active(&self, active: bool) {
        if self.inner.channels_active.swap(active, Ordering::SeqCst) != active {
            self.wake_worker();
        }
    }

    fn wake_worker(&self) {
        if let Ok(mut version) = self.inner.changed.0.lock() {
            *version = version.wrapping_add(1);
            self.inner.changed.1.notify_all();
        }
    }
    fn emit(&self, frame: Value) {
        self.wake_worker();
        if let Ok(mut subs) = self.inner.subscribers.lock() {
            let mut original_bytes = None;
            let mut projected_bytes = None;
            for sub in subs.extract_if(.., |sub| {
                let permitted = self
                    .inner
                    .db
                    .read(|c| event_allowed(c, &frame, sub.principal.as_ref()))
                    .unwrap_or(false);
                if !permitted {
                    return false;
                }
                let caller = sub.principal.as_ref();
                let owner = s(&frame, "principal_id");
                let project = frame["type"] == "kv"
                    && !s(&frame, "value_b64").is_empty()
                    && !owns_principal(owner, caller);
                let cache = if project {
                    &mut projected_bytes
                } else {
                    &mut original_bytes
                };
                let bytes = match cache {
                    Some(bytes) => bytes,
                    None => {
                        let serialized = if project {
                            let mut projected = frame.clone();
                            if project_kv_read(&mut projected, owner, caller).is_err() {
                                return true; // Disconnect rather than enqueue the raw frame.
                            }
                            projected.to_string()
                        } else {
                            frame.to_string()
                        };
                        cache.insert(Arc::<str>::from(serialized))
                    }
                };
                if sub.queued_bytes.load(Ordering::Relaxed) + bytes.len() > MAX_SUBSCRIBER_BYTES {
                    return true;
                }
                // Emitters serialize under the registry lock; receivers only subtract.
                sub.queued_bytes.fetch_add(bytes.len(), Ordering::Relaxed);
                if sub
                    .tx
                    .try_send(EventFrame {
                        bytes: bytes.clone(),
                        queued_bytes: sub.queued_bytes.clone(),
                        #[cfg(test)]
                        decoded: std::sync::OnceLock::new(),
                    })
                    .is_err()
                {
                    return true;
                }
                sub.wake.notify();
                false
            }) {
                sub.disconnect();
            }
        }
    }
}

#[cfg(test)]
mod regression_tests;

#[cfg(test)]
mod resilience_tests;

#[cfg(test)]
fn save_human(c: &Connection, id: &str, reg: &mut Value) -> Result<Value, String> {
    save_registration(c, id, reg, now_ms())
}

#[cfg(test)]
pub(super) struct TestDirectory(pub PathBuf);
#[cfg(test)]
impl std::ops::Deref for TestDirectory {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.0
    }
}
#[cfg(test)]
impl AsRef<Path> for TestDirectory {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}
#[cfg(test)]
impl Drop for TestDirectory {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            assert!(
                error.kind() == std::io::ErrorKind::NotFound || std::thread::panicking(),
                "Cannot remove fixture directory: {error}"
            );
        }
    }
}

#[cfg(test)]
pub(super) struct TestEngine(pub HubEngine);
#[cfg(test)]
impl std::ops::Deref for TestEngine {
    type Target = HubEngine;
    fn deref(&self) -> &HubEngine {
        &self.0
    }
}
#[cfg(test)]
impl Drop for TestEngine {
    fn drop(&mut self) {
        self.0.shutdown();
    }
}

#[cfg(test)]
#[path = "../../tests/hub/cases.rs"]
mod tests;
