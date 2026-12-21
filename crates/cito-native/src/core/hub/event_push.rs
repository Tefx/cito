//! Durable, principal-scoped event subscriptions. Transport acceptance is not an inbox ACK.
use super::*;
use crate::core::{
    http_client::{redacted_egress_url, EgressClient, EgressResponse},
    mcp_protocol as protocol,
};
use std::{collections::HashSet, io, time::Instant};
use url::Url;

const EVENT: &str = "cito.signal";
pub(super) const EXT: &str = "io.modelcontextprotocol/events";
const DAY: i64 = 86_400_000;
const WORKERS: usize = 4;
const PREVIEW: usize = 16 * 1024;
const BODY_LIMIT: usize = 256 * 1024;
const SIGNED: &str = "StandardMcpEvent";
const ADMIN_SIGNED: &str = "OperatorStandardMcpEvent";
const BEARER: &str = "BearerJson";

#[derive(Debug)]
enum Error {
    Invalid,
    Unknown,
    Forbidden,
    Limit,
    Callback(&'static str),
    Internal,
}
impl From<String> for Error {
    fn from(_: String) -> Self {
        Self::Internal
    }
}
impl Error {
    fn dto(&self, beta: bool) -> Value {
        let (code, message) = match self {
            Self::Invalid => (-32602, "Invalid event parameters"),
            Self::Unknown => (-32023, "Event or subscription not found"),
            Self::Forbidden => (-32024, "Event subscription not permitted"),
            Self::Limit => (-32025, "Event subscription limit reached"),
            Self::Callback(_) => (
                if beta { -32027 } else { -32015 },
                "Callback verification failed",
            ),
            Self::Internal => (-32603, "Hub internal error"),
        };
        let mut v = json!({"code":code,"message":message});
        if let Self::Callback(reason) = self {
            v["data"] = json!({"reason":reason});
        }
        v
    }
}

pub(super) struct Push {
    hosts: HashSet<String>,
    client: EgressClient,
    rates: Mutex<HashMap<(String, String), (Instant, u32)>>,
    challenges: AtomicUsize,
    busy: AtomicUsize,
    pool: Mutex<Option<Pool>>,
}
struct Pool {
    send: mpsc::SyncSender<Value>,
    threads: Vec<JoinHandle<()>>,
}
impl Push {
    pub(super) fn configured(mode: &str) -> Self {
        Self::new(
            mode,
            &env_value("CITO_PUSH_ALLOWED_HOSTS").unwrap_or_default(),
            EgressClient::default(),
        )
    }
    pub(super) fn new(mode: &str, allowed: &str, client: EgressClient) -> Self {
        Self {
            hosts: allowed
                .split(',')
                .map(str::trim)
                .filter(|h| !h.is_empty() && matches!(mode, "token" | "oidc"))
                .map(str::to_ascii_lowercase)
                .collect(),
            client,
            rates: Mutex::default(),
            challenges: AtomicUsize::new(0),
            busy: AtomicUsize::new(0),
            pool: Mutex::default(),
        }
    }
    fn permits(&self, url: &Url) -> bool {
        url.host_str().is_some_and(|h| self.hosts.contains(h))
    }
    fn rate_delay(&self, pid: &str, host: &str) -> Result<Option<i64>, Error> {
        let mut map = self.rates.lock().map_err(|_| Error::Internal)?;
        map.retain(|_, (start, _)| start.elapsed() < Duration::from_secs(60));
        let key = (pid.to_owned(), host.to_owned());
        if map.len() >= 4096 && !map.contains_key(&key) {
            return Ok(Some(60_000));
        }
        let (start, count) = map.entry(key).or_insert_with(|| (Instant::now(), 0));
        if *count >= 120 {
            return Ok(Some(
                60_000 - start.elapsed().as_millis().min(59_999) as i64,
            ));
        }
        *count += 1;
        Ok(None)
    }
    pub(super) fn shutdown(&self) {
        if let Some(pool) = self.pool.lock().unwrap().take() {
            drop(pool.send);
            for t in pool.threads {
                let _ = t.join();
            }
        }
    }
}

struct SubscriptionKey<'a> {
    pid: &'a str,
    node: String,
    url: Url,
    args: Value,
    id: String,
}
impl<'a> SubscriptionKey<'a> {
    fn parse(pid: &'a str, p: &Value) -> Result<Self, Error> {
        if p["name"] != EVENT {
            return Err(Error::Unknown);
        }
        if p.get("arguments").is_some_and(|v| {
            v.as_object()
                .is_none_or(|m| m.keys().any(|k| k != "session"))
        }) {
            return Err(Error::Invalid);
        }
        let session = match p["arguments"].get("session") {
            None => "default",
            Some(v) => v
                .as_str()
                .filter(|v| protocol::valid_session_id(v))
                .ok_or(Error::Invalid)?,
        };
        let raw = p["delivery"]["url"]
            .as_str()
            .filter(|s| s.len() <= 8192 && !s.chars().any(char::is_control))
            .ok_or(Error::Invalid)?;
        let url = crate::core::http_boundary::strict_url(raw).ok_or(Error::Invalid)?;
        if url.scheme() != "https" || url.port() == Some(0) || url.fragment().is_some() {
            return Err(Error::Invalid);
        }
        let args = json!({"session":session});
        let id = format!(
            "sub_{}",
            hash(&json!([pid, url.as_str(), EVENT, args]).to_string())
        );
        Ok(Self {
            pid,
            node: listener_id(pid, "mcp", session),
            url,
            args,
            id,
        })
    }
    fn admit(&self, c: &Connection, mode: &str) -> Result<(Value, Option<Value>), Error> {
        let (_, mut reg) = mcp::read_node(c, self.pid, s(&self.args, "session")).map_err(|e| {
            if e.starts_with("FORBIDDEN:") {
                Error::Forbidden
            } else {
                Error::Internal
            }
        })?;
        if reg["binding_generation"].as_i64().is_none_or(|g| g < 1)
            || !mcp::available(authoritative_lease(&mut reg, now_ms() as u64))
        {
            return Err(Error::Forbidden);
        }
        let old = one(c, "SELECT delivery_mode,updated_at_ms,status,expires_at_ms FROM hub_event_subscriptions WHERE subscription_id=?", &[json!(self.id)])?;
        if old.as_ref().is_some_and(|r| r["delivery_mode"] != mode) {
            return Err(Error::Forbidden);
        }
        // A 410 detaches delivery but retains its credentials and receipts until removal/expiry.
        let count=one(c,"SELECT COUNT(*) AS total,COUNT(CASE WHEN node_id=? THEN 1 END) AS node FROM hub_event_subscriptions WHERE principal_id=? AND expires_at_ms>? AND subscription_id!=?", &[json!(self.node),json!(self.pid),json!(now_ms()),json!(self.id)])?.ok_or(Error::Internal)?;
        if n(&count, "node") >= 8 || n(&count, "total") >= 32 {
            return Err(Error::Limit);
        }
        Ok((reg, old))
    }
}
fn signing_key(secret: &str) -> Result<Vec<u8>, Error> {
    let bytes = secret
        .strip_prefix("whsec_")
        .filter(|v| v.len() <= 88)
        .and_then(|v| B64.decode(v).ok())
        .filter(|b| (24..=64).contains(&b.len()))
        .ok_or(Error::Invalid)?;
    Ok(bytes)
}
fn signed_post(
    key: &[u8],
    sub: &str,
    id: &str,
    body: &[u8],
    post: impl FnOnce(&[(&str, &str)]) -> io::Result<EgressResponse>,
) -> io::Result<EgressResponse> {
    let ts = (now_ms() / 1000).to_string();
    let mut input = format!("{id}.{ts}.").into_bytes();
    input.extend_from_slice(body);
    let signature = format!("v1,{}", B64.encode(protocol::hmac_sha256(key, &input)));
    post(&[
        ("Content-Type", "application/json"),
        ("webhook-id", id),
        ("webhook-timestamp", &ts),
        ("webhook-signature", &signature),
        ("X-MCP-Subscription-Id", sub),
    ])
}
fn detach(c: &Connection, row: &Value) -> Result<Option<Value>, String> {
    let Some(node) = kv_row(c, s(row, "node_id"))? else {
        return Ok(None);
    };
    let mut reg = parse(&node, "value");
    if reg["binding_generation"] != row["binding_generation"]
        || node["principal_id"] != row["principal_id"]
    {
        return Ok(None);
    }
    let channel = format!("hub:push:{}", s(row, "subscription_id"));
    if reg["channels"]
        .as_object_mut()
        .and_then(|m| m.remove(&channel))
        .is_none()
    {
        return Ok(None);
    }
    save_registration(c, s(row, "node_id"), &mut reg, now_ms()).map(Some)
}
struct Delivery<'a> {
    mode: &'a str,
    signing: Vec<u8>,
    stored: String,
    ttl: i64,
    truncated: bool,
}
fn validate_delivery<'a>(
    push: &Push,
    key: &SubscriptionKey,
    p: &Value,
    mode: &'a str,
    bearer: Option<&str>,
) -> Result<Delivery<'a>, Error> {
    if !push.permits(&key.url) {
        return Err(Error::Forbidden);
    }
    if p["delivery"]["mode"] != "webhook"
        || p["delivery"].as_object().is_none_or(|m| {
            m.keys()
                .any(|k| !matches!(k.as_str(), "mode" | "url" | "secret"))
        })
    {
        return Err(Error::Invalid);
    }
    let secret = p["delivery"]["secret"].as_str().ok_or(Error::Invalid)?;
    let signing = signing_key(secret)?;
    let stored = if mode == BEARER {
        let token = bearer
            .filter(|s| !s.is_empty() && s.len() <= 4096 && s.bytes().all(|b| b.is_ascii_graphic()))
            .ok_or(Error::Invalid)?;
        B64.encode(token)
    } else {
        B64.encode(&signing)
    };
    let ttl = match p.get("ttlMs") {
        None => 7 * DAY,
        Some(Value::Null) => 30 * DAY,
        Some(v) => v
            .as_u64()
            .map(|n| n.clamp(1, (30 * DAY) as u64) as i64)
            .ok_or(Error::Invalid)?,
    };
    if !p["cursor"].is_null() && !p["cursor"].is_string() {
        return Err(Error::Invalid);
    }
    Ok(Delivery {
        mode,
        signing,
        stored,
        ttl,
        truncated: !p["cursor"].is_null(),
    })
}
fn subscribe(
    writer: impl FnOnce() -> Result<Database, String>,
    (reg, prior): (Value, Option<Value>),
    push: &Push,
    key: &SubscriptionKey,
    delivery: Delivery,
    closed: &AtomicBool,
) -> Result<(Value, Value), Error> {
    let Delivery {
        mode,
        signing,
        stored,
        ttl,
        truncated,
    } = delivery;
    let generation = reg["binding_generation"].clone();
    push.challenges
        .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |n| {
            (n < WORKERS).then_some(n + 1)
        })
        .map_err(|_| Error::Limit)?;
    struct Slot<'a>(&'a AtomicUsize);
    impl Drop for Slot<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::Release);
        }
    }
    let _slot = Slot(&push.challenges);
    if closed.load(Ordering::Acquire)
        || push
            .rate_delay(key.pid, key.url.host_str().ok_or(Error::Invalid)?)?
            .is_some()
    {
        return Err(Error::Limit);
    }
    let challenge = random_id("")?;
    let body = json!({"type":"verification","challenge":challenge}).to_string();
    match signed_post(
        &signing,
        &key.id,
        &random_id("msg_verification_")?,
        body.as_bytes(),
        |headers| {
            push.client
                .post_cancellable(&key.url, headers, body.as_bytes(), &|| {
                    closed.load(Ordering::Acquire)
                })
        },
    ) {
        Ok(EgressResponse::Success(bytes))
            if serde_json::from_slice::<Value>(&bytes)
                .ok()
                .is_some_and(|v| {
                    protocol::constant_time_eq(s(&v, "challenge").as_bytes(), challenge.as_bytes())
                }) => {}
        Ok(EgressResponse::Success(_)) => return Err(Error::Callback("challenge_failed")),
        Ok(EgressResponse::Rejected { status, .. }) => {
            return Err(Error::Callback(if status >= 500 {
                "http_5xx"
            } else {
                "http_4xx"
            }))
        }
        Err(e) => {
            return Err(Error::Callback(if e.kind() == io::ErrorKind::TimedOut {
                "timeout"
            } else {
                "connection_refused"
            }))
        }
    }
    writer()?.transaction(|c| {
        let (mut reg, old) = match key.admit(c, mode) {
            Ok(state) => state,
            Err(err) => return Ok(Err(err)),
        };
        if closed.load(Ordering::Acquire) || reg["binding_generation"] != generation || old != prior {
            return Ok(Err(Error::Forbidden));
        }
        let now = now_ms();
        let expires = now + ttl;
        let version = old.as_ref().map_or(now, |r| now.max(n(r, "updated_at_ms") + 1));
        if old.as_ref().is_some_and(|r| n(r, "expires_at_ms") <= now) {
            // With cursor:null, recreation after expiry starts now, even before periodic pruning.
            c.execute("DELETE FROM hub_event_deliveries WHERE subscription_id=?", &[json!(key.id)])?;
        }
        c.execute("INSERT INTO hub_event_subscriptions(subscription_id,principal_id,node_id,binding_generation,callback_url,event_name,arguments_json,secret_b64,delivery_mode,status,expires_at_ms,created_at_ms,updated_at_ms) VALUES(?,?,?,?,?,?,?,?,?,'active',?,?,?) ON CONFLICT(subscription_id) DO UPDATE SET status='active',secret_b64=excluded.secret_b64,expires_at_ms=excluded.expires_at_ms,updated_at_ms=excluded.updated_at_ms", &[json!(key.id),json!(key.pid),json!(key.node),generation.clone(),json!(key.url.as_str()),json!(EVENT),json!(key.args.to_string()),json!(stored),json!(mode),json!(expires),json!(now),json!(version)])?;
        let channel=format!("hub:push:{}",key.id);
        reg["channels"][&channel]=json!({"channel_id":channel,"host_id":"hub","kind":"mcp","display_name":"Event push","state":"ACTIVE","remote_ingress":true,"delivery_mode":"push","lease_until_ms":expires,"updated_at_ms":now,"binding_generation":generation});
        let frame=save_registration(c,&key.node,&mut reg,now)?;
        let date=one(c,"SELECT strftime('%Y-%m-%dT%H:%M:%fZ',?/1000.0,'unixepoch') AS time", &[json!(expires)])?.unwrap();
        Ok(Ok((json!({"resultType":"complete","id":key.id,"refreshBefore":date["time"],"cursor":null,"truncated":truncated}),frame)))
    })?
}
fn remove(db: &Database, id: &str, owner: Option<&str>) -> Result<Option<Value>, Error> {
    db.transaction(|c|{
        let Some(row)=one(c,"SELECT subscription_id,node_id,principal_id,binding_generation,delivery_mode FROM hub_event_subscriptions WHERE subscription_id=?", &[json!(id)])? else{return Ok(Err(Error::Unknown))};
        if owner.is_some_and(|pid|row["principal_id"]!=pid || row["delivery_mode"]!=SIGNED){return Ok(Err(Error::Forbidden));}
        let frame=detach(c,&row)?;
        c.execute("DELETE FROM hub_event_subscriptions WHERE subscription_id=?", &[json!(id)])?; Ok(Ok(frame))
    })?
}

pub(super) fn dispatch_request(
    engine: &HubEngine,
    auth: &HubAuth,
    principal: &Value,
    id: Value,
    method: &str,
    p: &Value,
) -> Value {
    let caps = &p["_meta"]["io.modelcontextprotocol/clientCapabilities"];
    let beta = caps["extensions"][EXT].is_object();
    let core = caps["events"].is_object() || p["capabilities"]["events"].is_object();
    let result = (|| {
        if method == "server/discover" {
            return Ok(
                json!({"resultType":"complete","serverInfo":{"name":"cito-hub","version":crate::core::primitives::CITO_VERSION},"capabilities":{"events":{},"extensions":{EXT:{}},"tools":{}}}),
            );
        }
        if !beta && !core {
            return Err(json!({"code":-32015,"message":"Events capability required"}));
        }
        if method == "events/list" {
            return Ok(
                json!({"resultType":"complete","events":[{"name":EVENT,"delivery":["webhook"],"inputSchema":{"type":"object","properties":{"session":{"type":"string","default":"default"}},"additionalProperties":false},"payloadSchema":{"type":"object","properties":{"signal_id":{"type":"string"},"message_preview":{"type":"string"},"message_truncated":{"type":"boolean"}}}}],"cursor":null}),
            );
        }
        let run = || -> Result<Value, Error> {
            if auth.mode == "none" || engine.inner.closed.load(Ordering::Acquire) {
                return Err(Error::Forbidden);
            }
            let key = SubscriptionKey::parse(
                principal["principal_id"].as_str().ok_or(Error::Forbidden)?,
                p,
            )?;
            match method {
                "events/subscribe" => {
                    let delivery = validate_delivery(&engine.inner.push, &key, p, SIGNED, None)?;
                    let db = &engine.inner.db;
                    let (res, frame) = subscribe(
                        || Ok(db.clone()),
                        db.read(|c| Ok(key.admit(c, SIGNED)))??,
                        &engine.inner.push,
                        &key,
                        delivery,
                        &engine.inner.closed,
                    )?;
                    engine.emit(frame);
                    Ok(res)
                }
                _ => {
                    if let Some(f) = remove(&engine.inner.db, &key.id, Some(key.pid))? {
                        engine.emit(f);
                    }
                    Ok(json!({"resultType":"complete"}))
                }
            }
        };
        run().map_err(|e| e.dto(beta))
    })();
    match result {
        Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
        Err(error) => json!({"jsonrpc":"2.0","id":id,"error":error}),
    }
}

pub(super) fn enqueue(
    c: &Connection,
    node: &str,
    signal: &str,
    generation: &Value,
    now: i64,
) -> Result<(), String> {
    c.execute("INSERT INTO hub_event_deliveries(subscription_id,signal_id,event_id,status,next_retry_ms,created_at_ms,updated_at_ms) SELECT subscription_id,?,'msg_'||lower(hex(randomblob(16))),'pending',?,?,? FROM hub_event_subscriptions WHERE node_id=? AND binding_generation=? AND status='active' AND expires_at_ms>?", &[json!(signal),json!(now),json!(now),json!(now),json!(node),generation.clone(),json!(now)])?;
    Ok(())
}
// Both the reservation and its timer use precisely the same eligibility predicates.
const DUE: &str = "FROM hub_event_deliveries d
    JOIN hub_event_subscriptions s USING(subscription_id)
    JOIN hub_signals g ON g.signal_id=d.signal_id AND g.subject='cito.signal.'||s.node_id
    WHERE d.status IN ('pending','in_flight') AND s.status='active'
    AND s.expires_at_ms>? AND g.created_ms>=?";
impl Push {
    pub(super) fn deadline(&self, c: &Connection, now: i64) -> Result<Option<i64>, String> {
        if self.hosts.is_empty() || self.busy.load(Ordering::Acquire) >= WORKERS {
            return Ok(None);
        }
        Ok(one(
            c,
            &format!("SELECT MIN(next_retry_ms) AS due {DUE}"),
            &[
                json!(now),
                json!(signal_cutoff(&stream_config(c, SIGNALS)?, now)),
            ],
        )?
        .and_then(|v| v["due"].as_i64()))
    }
    pub(super) fn dispatch_due(&self, hub: &HubEngine) -> Result<(), String> {
        if self.hosts.is_empty() || hub.inner.closed.load(Ordering::Acquire) {
            return Ok(());
        }
        let mut pool = self.pool.lock().map_err(|_| "Push worker lock poisoned")?;
        let slots = WORKERS - self.busy.load(Ordering::Acquire);
        if slots == 0 {
            return Ok(());
        }
        let rows=hub.inner.db.transaction(|c|{
            let now=now_ms(); let cutoff=signal_cutoff(&stream_config(c,SIGNALS)?,now);
            let rows=c.query(&format!("SELECT s.subscription_id,s.node_id,s.binding_generation,d.event_id,d.attempts {DUE} AND d.next_retry_ms<=? ORDER BY d.next_retry_ms LIMIT ?"), &[json!(now),json!(cutoff),json!(now),json!(slots)])?;
            if !rows.is_empty() && pool.is_none() {
                *pool = Some(Pool::start(hub)?);
            }
            let mut reserved=Vec::new();
            for mut r in rows {
                if n(&r,"attempts")>=5 {c.execute("UPDATE hub_event_deliveries SET status='failed' WHERE event_id=?", &[r["event_id"].clone()])?;continue;}
                r["attempts"]=json!(n(&r,"attempts")+1);
                c.execute("UPDATE hub_event_deliveries SET status='in_flight',attempts=?,updated_at_ms=?,next_retry_ms=? WHERE event_id=?", &[r["attempts"].clone(),json!(now),json!(now+15_000),r["event_id"].clone()])?;
                reserved.push(r);
            } Ok(reserved)
        })?;
        if rows.is_empty() {
            return Ok(());
        }
        let pool = pool.as_ref().ok_or("Push worker unavailable")?;
        for r in rows {
            self.busy.fetch_add(1, Ordering::AcqRel);
            pool.send.send(r).map_err(|_| {
                self.busy.fetch_sub(1, Ordering::AcqRel);
                "Push worker stopped"
            })?;
        }
        Ok(())
    }
}

impl Pool {
    fn start(hub: &HubEngine) -> Result<Self, String> {
        let (send, recv) = mpsc::sync_channel::<Value>(WORKERS);
        let recv = Arc::new(Mutex::new(recv));
        let mut threads = Vec::with_capacity(WORKERS);
        for _ in 0..WORKERS {
            let owner = Arc::downgrade(&hub.inner);
            let recv = recv.clone();
            match thread::Builder::new()
                .name("cito-push".into())
                .spawn(move || loop {
                    let item = recv.lock().unwrap().recv();
                    let (Ok(job), Some(inner)) = (item, owner.upgrade()) else {
                        break;
                    };
                    let hub = HubEngine { inner };
                    if !hub.inner.closed.load(Ordering::Acquire) && deliver(&hub, &job).is_err() {
                        eprintln!("cito hub: event delivery settlement failed");
                    }
                    hub.inner.push.busy.fetch_sub(1, Ordering::AcqRel);
                    hub.wake_worker();
                }) {
                Ok(thread) => threads.push(thread),
                Err(error) => {
                    drop(send);
                    for thread in threads {
                        let _ = thread.join();
                    }
                    return Err(format!("Cannot start push worker: {error}"));
                }
            }
        }
        Ok(Self { send, threads })
    }
}

fn retry_after(raw: Option<&str>, now: i64) -> i64 {
    let Some(raw) = raw else { return 0 };
    if let Ok(s) = raw.parse::<u64>() {
        return now.saturating_add((s.min(i64::MAX as u64) as i64).saturating_mul(1000));
    }
    let Ok(raw) = std::ffi::CString::new(raw) else {
        return 0;
    };
    // SAFETY: strptime writes only to the initialized tm and returns a pointer into
    // the live NUL-terminated input; timegm consumes that same initialized value.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        let end = libc::strptime(raw.as_ptr(), c"%a, %d %b %Y %H:%M:%S GMT".as_ptr(), &mut tm);
        if end.is_null() || *end != 0 {
            0
        } else {
            libc::timegm(&mut tm).saturating_mul(1000)
        }
    }
}

enum Outcome {
    Accepted,
    Failed(Option<u16>),
    Retry(Option<u16>, i64),
    Throttled(i64),
}
impl Outcome {
    fn from_http(response: io::Result<EgressResponse>) -> Self {
        match response {
            Ok(EgressResponse::Success(_)) => Self::Accepted,
            Ok(EgressResponse::Rejected {
                status,
                retry_after: raw,
            }) if status == 429 || status >= 500 => {
                Self::Retry(Some(status), retry_after(raw.as_deref(), now_ms()))
            }
            Ok(EgressResponse::Rejected { status, .. }) => Self::Failed(Some(status)),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::InvalidInput
                        | io::ErrorKind::InvalidData
                        | io::ErrorKind::PermissionDenied
                        | io::ErrorKind::FileTooLarge
                ) =>
            {
                Self::Failed(None)
            }
            Err(_) => Self::Retry(None, 0),
        }
    }
}
fn post_event(
    hub: &HubEngine,
    row: &Value,
    message_id: &str,
    body: &[u8],
) -> Result<Outcome, String> {
    let push = &hub.inner.push;
    let Some(url) = Url::parse(s(row, "callback_url"))
        .ok()
        .filter(|url| push.permits(url))
    else {
        return Ok(Outcome::Failed(None));
    };
    let secret = B64
        .decode(s(row, "secret_b64"))
        .map_err(|_| "Invalid stored event credential")?;
    if body.len() > BODY_LIMIT {
        return Ok(Outcome::Failed(None));
    }
    if let Some(delay) = push
        .rate_delay(s(row, "principal_id"), url.host_str().unwrap_or(""))
        .map_err(|_| "Push rate state unavailable")?
    {
        return Ok(Outcome::Throttled(now_ms() + delay));
    }
    // Check the reservation at transport cancellation points, including a stalled
    // connect or TLS handshake. Unlisten/removal cascades it away even when issued
    // by a different database connection. No DB guard survives the predicate.
    let reader = Connection::open_readonly(&hub.inner.data_dir.join("hub.sqlite"))?;
    let check = format!("SELECT 1 {DUE} AND d.event_id=? AND d.status='in_flight' AND d.attempts=? AND s.node_id=? AND s.binding_generation=?");
    let cancelled = || {
        if hub.inner.closed.load(Ordering::Acquire) {
            return true;
        }
        let Ok(config) = stream_config(&reader, SIGNALS) else {
            return true;
        };
        let now = now_ms();
        !matches!(
            one(
                &reader,
                &check,
                &[
                    json!(now),
                    json!(signal_cutoff(&config, now)),
                    json!(message_id),
                    row["attempts"].clone(),
                    row["node_id"].clone(),
                    row["binding_generation"].clone()
                ]
            ),
            Ok(Some(_))
        )
    };
    let response = match s(row, "delivery_mode") {
        SIGNED | ADMIN_SIGNED => signed_post(
            &secret,
            s(row, "subscription_id"),
            message_id,
            body,
            |headers| push.client.post_status(&url, headers, body, &cancelled),
        ),
        BEARER => {
            let token =
                std::str::from_utf8(&secret).map_err(|_| "Invalid stored event credential")?;
            push.client.post_status(
                &url,
                &[
                    ("Content-Type", "application/json"),
                    ("Authorization", &format!("Bearer {token}")),
                ],
                body,
                &cancelled,
            )
        }
        _ => return Ok(Outcome::Failed(None)),
    };
    Ok(Outcome::from_http(response))
}
fn deliver(hub: &HubEngine, job: &Value) -> Result<(), String> {
    let db = &hub.inner.db;
    let snap=db.read(|c|{
        let now=now_ms();let cutoff=signal_cutoff(&stream_config(c,SIGNALS)?,now);
        one(c,&format!("SELECT s.*,d.signal_id,d.attempts,g.created_ms AS signal_created_ms,CAST(g.data AS TEXT) AS data,strftime('%Y-%m-%dT%H:%M:%fZ',g.created_ms/1000.0,'unixepoch') AS timestamp {DUE} AND d.event_id=? AND d.status='in_flight' AND d.attempts=? AND s.node_id=? AND s.binding_generation=?"), &[json!(now),json!(cutoff),job["event_id"].clone(),job["attempts"].clone(),job["node_id"].clone(),job["binding_generation"].clone()]).and_then(|r|match r {
            Some(r) if current_node(c,&r)? => Ok(Some(r)), _=>Ok(None)})
    })?;
    let Some(row) = snap else { return Ok(()) };
    let signal = parse(&row, "data");
    if !mcp::matches_generation(&signal, &row) {
        return Ok(());
    }
    let message = s(&signal, "message");
    let end = message.floor_char_boundary(PREVIEW.min(message.len()));
    let body=json!({"name":EVENT,"eventId":row["signal_id"],"timestamp":row["timestamp"],"cursor":null,"data":{"signal_id":row["signal_id"],"message_preview":&message[..end],"message_truncated":end<message.len()}}).to_string();
    let outcome = post_event(hub, &row, s(job, "event_id"), body.as_bytes())?;
    if hub.inner.closed.load(Ordering::Acquire) {
        return Ok(());
    }
    let frame = db.transaction(|c| {
        if !current_node(c, &row)? { return Ok(None); }
        let now = now_ms();
        // A renewal changes the expiry, not the destination. A credential rotation
        // can inherit a successful receipt but not an old rejection.
        let Some(current) = one(c, "SELECT expires_at_ms,secret_b64,delivery_mode FROM hub_event_subscriptions WHERE subscription_id=? AND node_id=? AND binding_generation=? AND status='active'", &[row["subscription_id"].clone(),row["node_id"].clone(),row["binding_generation"].clone()])? else { return Ok(None); };
        if !matches!(outcome, Outcome::Accepted) && (current["secret_b64"] != row["secret_b64"] || current["delivery_mode"] != row["delivery_mode"]) { return Ok(None); }
        let attempt = n(job,"attempts");
        let (mut status, http, attempts, next) = match outcome {
            Outcome::Accepted => ("delivered", None, attempt, 0),
            Outcome::Failed(code) => ("failed", code, attempt, 0),
            Outcome::Throttled(due) => ("pending", None, attempt - 1, due),
            Outcome::Retry(code, due) => ("pending", code, attempt, due.max(now + 1000 * (1 << (attempt-1)))),
        };
        if status == "pending" {
            let cutoff = signal_cutoff(&stream_config(c,SIGNALS)?, next);
            if attempts >= 5 || next >= n(&current,"expires_at_ms") || n(&row,"signal_created_ms") < cutoff { status="failed"; }
        }
        let changed = c.execute("UPDATE hub_event_deliveries SET status=?,last_status=?,attempts=?,next_retry_ms=?,updated_at_ms=?
            WHERE event_id=? AND attempts=? AND status='in_flight'",
            &[json!(status), json!(http), json!(attempts), json!(next), json!(now), job["event_id"].clone(), job["attempts"].clone()])?;
        if changed>0 && http==Some(410){
            c.execute("UPDATE hub_event_subscriptions SET status='inactive' WHERE subscription_id=?", &[row["subscription_id"].clone()])?;
            c.execute("UPDATE hub_event_deliveries SET status='failed' WHERE subscription_id=? AND status IN ('pending','in_flight')", &[row["subscription_id"].clone()])?;
            return detach(c,&row);
        }Ok(None)
    })?;
    if let Some(f) = frame {
        hub.emit(f);
    }
    Ok(())
}
fn current_node(c: &Connection, row: &Value) -> Result<bool, String> {
    Ok(kv_row(c, s(row, "node_id"))?.is_some_and(|kv| {
        kv["principal_id"] == row["principal_id"]
            && parse(&kv, "value")["binding_generation"] == row["binding_generation"]
    }))
}

fn inspect_subscriptions<T>(
    path: &Path,
    action: impl FnOnce(&Connection) -> Result<T, String>,
) -> Result<T, String> {
    Connection::inspect(path, |reader| {
        let columns = reader.query("PRAGMA table_info(hub_event_subscriptions)", &[])?;
        if columns.is_empty() || columns.iter().any(|r| r["name"] == "canonical_key") {
            return Err("STATE_ERROR: Hub database schema requires restarting the Hub server before adding push subscriptions".into());
        }
        action(reader)
    })
}

/// Operate on the Hub database without booting an engine, plugin or HTTP listener.
pub(super) fn admin_cli(
    args: &[String],
    env: impl Fn(&str) -> Result<Option<String>, String>,
    client: EgressClient,
) -> Result<Value, String> {
    let action = args
        .first()
        .map(String::as_str)
        .ok_or("Expected push add, list or remove")?;
    if !matches!(action, "add" | "list" | "remove") {
        return Err("Expected push add, list or remove".into());
    }
    let mut opts = HashMap::new();
    let mut i = 1;
    while i < args.len() {
        let key = args[i].split('=').next().unwrap();
        if !(matches!(key, "--data-dir" | "--auth")
            || action == "add"
                && matches!(
                    key,
                    "--principal" | "--session" | "--url" | "--profile" | "--ttl-ms"
                )
            || action == "remove" && key == "--id")
        {
            return Err("Unknown push option".into());
        }
        let value = crate::core::cli_value::read(args, &mut i, key, true)
            .map_err(|_| "Missing push option value")?;
        if value.trim().is_empty() || opts.insert(key, value).is_some() {
            return Err("Invalid or repeated push option".into());
        }
        i += 1;
    }
    let setting = |flag, key| match opts.get(flag) {
        Some(v) => Ok(Some(v.to_string())),
        None => env(key),
    };
    let raw = setting("--data-dir", "CITO_HUB_DATA_DIR")?.unwrap_or_else(|| "~/.cito/hub".into());
    let dir = crate::plugins::expand_home_dir(&raw, "CITO_HUB_DATA_DIR", None)?;
    let path = dir.join("hub.sqlite");
    let path = match path.canonicalize() {
        Ok(resolved) => resolved,
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                && path
                    .symlink_metadata()
                    .is_err_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            return Err(format!(
                "Hub database not found at {}. Use the running Hub's data directory; registrations were not checked.",
                path.display()
            ));
        }
        Err(e) => return Err(e.to_string()),
    };
    let writer = || Database::open_existing(&path);
    let message = |e: Error| e.dto(true)["message"].as_str().unwrap().to_owned();
    match action {
        "list" => {
            let mut rows = inspect_subscriptions(&path, |c| {
                c.query("SELECT subscription_id,principal_id,node_id,callback_url,delivery_mode,status,expires_at_ms FROM hub_event_subscriptions ORDER BY principal_id,node_id,subscription_id",&[])
            })?;
            for r in &mut rows {
                r["callback_url"] = json!(Url::parse(s(r, "callback_url"))
                    .ok()
                    .map(|u| redacted_egress_url(&u)));
                if r["delivery_mode"] == ADMIN_SIGNED {
                    r["delivery_mode"] = json!(SIGNED);
                }
            }
            // Scope even an empty successful result to the database actually queried.
            Ok(json!({"database":path,"subscriptions":rows}))
        }
        "remove" => {
            let id = opts.get("--id").ok_or("--id is required")?;
            if inspect_subscriptions(&path, |c| {
                one(
                    c,
                    "SELECT subscription_id FROM hub_event_subscriptions WHERE subscription_id=?",
                    &[json!(id)],
                )
            })?
            .is_none()
            {
                return Err(message(Error::Unknown));
            }
            remove(&writer()?, id, None).map_err(message)?;
            Ok(json!({"removed":true}))
        }
        _ => {
            let mode = setting("--auth", "CITO_AUTH_MODE")?.unwrap_or_else(|| "none".into());
            let push = Push::new(
                &mode,
                &env("CITO_PUSH_ALLOWED_HOSTS")?.unwrap_or_default(),
                client,
            );
            let pid = opts.get("--principal").ok_or("--principal is required")?;
            let profile = match opts.get("--profile").copied().unwrap_or(SIGNED) {
                SIGNED => ADMIN_SIGNED,
                BEARER => BEARER,
                _ => return Err("Unknown delivery profile".into()),
            };
            let mut p = json!({"name":EVENT,"arguments":{"session":opts.get("--session").copied().unwrap_or("default")},"delivery":{"mode":"webhook","url":opts.get("--url").ok_or("--url is required")?,"secret":env("CITO_PUSH_SIGNING_SECRET")?}});
            if let Some(ttl) = opts.get("--ttl-ms") {
                p["ttlMs"] = json!(ttl.parse::<u64>().map_err(|_| "Invalid --ttl-ms")?);
            }
            let bearer = if profile == BEARER {
                env("CITO_PUSH_BEARER_TOKEN")?
            } else {
                None
            };
            let key = SubscriptionKey::parse(pid, &p).map_err(message)?;
            let delivery =
                validate_delivery(&push, &key, &p, profile, bearer.as_deref()).map_err(message)?;
            let admitted =
                inspect_subscriptions(&path, |c| key.admit(c, profile).map_err(message))?;
            subscribe(
                writer,
                admitted,
                &push,
                &key,
                delivery,
                &AtomicBool::new(false),
            )
            .map(|(res, _)| res)
            .map_err(message)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admin_list_distinguishes_an_empty_database_from_a_missing_one() {
        let dir = TestDirectory(std::env::temp_dir().join(crate::plugins::random_uuid_v4()));
        let list = |path: &Path| {
            admin_cli(
                &[
                    "list".into(),
                    "--data-dir".into(),
                    path.to_str().unwrap().into(),
                ],
                |_| Ok(None),
                EgressClient::default(),
            )
        };
        let missing = dir.join("wrong");
        let error = list(&missing).unwrap_err();
        assert!(error.contains(missing.to_str().unwrap()));
        assert!(error.contains("registrations were not checked"));
        assert!(!missing.exists());
        let _db = HubEngine::open_database(&dir).unwrap();
        assert_eq!(
            list(&dir).unwrap(),
            json!({
                "database": dir.join("hub.sqlite").canonicalize().unwrap(), "subscriptions": []
            })
        );
    }
}
