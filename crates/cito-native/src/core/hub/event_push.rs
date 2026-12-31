//! Durable, principal-scoped event subscriptions. Transport acceptance is not an inbox ACK.
use super::*;
use crate::core::{
    http_client::{redacted_egress_url, EgressClient, EgressResponse},
    identity, mcp_protocol as protocol,
};
use std::{collections::HashSet, io, time::Instant};
use url::Url;

const EVENT: &str = "cito.signal";
pub(super) const EXT: &str = "io.modelcontextprotocol/events";
const DAY: i64 = 86_400_000;
const WORKERS: usize = 4;
const PREVIEW: usize = 16 * 1024;
const MESSAGE: usize = 64 * 1024;
const BODY_LIMIT: usize = 256 * 1024;
pub(super) const MAX_ATTEMPTS: i64 = 5;
pub(super) const ROTATION_RETIRED: &str = "credential_rotation_retired_reservation";
const RESERVATION_MS: i64 = 15_000;
const MAX_CONSECUTIVE_FAILURES: i64 = 5;
const SIGNED: &str = "StandardMcpEvent";
const ADMIN_SIGNED: &str = "OperatorStandardMcpEvent";
const BEARER: &str = "BearerJson";
const SELF_BEARER: &str = "SelfBearerJson";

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
    self_service_hosts: HashSet<String>,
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
fn parse_hosts(mode: &str, hosts: &str) -> HashSet<String> {
    if !matches!(mode, "token" | "oidc") {
        return HashSet::new();
    }
    hosts
        .split(',')
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

impl Push {
    pub(super) fn configured(mode: &str) -> Self {
        Self::with_self_service(
            mode,
            &env_value("CITO_PUSH_ALLOWED_HOSTS").unwrap_or_default(),
            &env_value("CITO_PUSH_SELF_SERVICE_HOSTS").unwrap_or_default(),
            EgressClient::default(),
        )
    }
    pub(super) fn new(mode: &str, allowed: &str, client: EgressClient) -> Self {
        Self::with_self_service(mode, allowed, "", client)
    }
    pub(super) fn with_self_service(
        mode: &str,
        allowed: &str,
        self_service: &str,
        client: EgressClient,
    ) -> Self {
        Self {
            hosts: parse_hosts(mode, allowed),
            self_service_hosts: parse_hosts(mode, self_service),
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
    fn permits_self_service(&self, url: &Url) -> bool {
        self.permits(url)
            && url
                .host_str()
                .is_some_and(|h| self.self_service_hosts.contains(h))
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
        let (_, mut reg) =
            mcp_node::read_node(c, self.pid, s(&self.args, "session")).map_err(|e| {
                if e.starts_with("FORBIDDEN:") {
                    Error::Forbidden
                } else {
                    Error::Internal
                }
            })?;
        if reg["binding_generation"].as_i64().is_none_or(|g| g < 1)
            || !mcp_node::available(authoritative_lease(&mut reg, now_ms() as u64))
        {
            return Err(Error::Forbidden);
        }
        let old = one(c, "SELECT delivery_mode,secret_b64,updated_at_ms,status,expires_at_ms FROM hub_event_subscriptions WHERE subscription_id=?", &[json!(self.id)])?;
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
enum DeliverySource<'a> {
    Hosted,
    Operator {
        mode: &'static str,
        bearer: Option<&'a str>,
        no_challenge: bool,
    },
}

struct Delivery {
    mode: &'static str,
    signing: Option<Vec<u8>>,
    no_challenge: bool,
    stored: String,
    ttl: i64,
    truncated: bool,
}
fn validate_delivery(
    push: &Push,
    key: &SubscriptionKey,
    p: &Value,
    source: DeliverySource<'_>,
) -> Result<Delivery, Error> {
    if !push.permits(&key.url) {
        return Err(Error::Forbidden);
    }
    let delivery = p["delivery"].as_object().ok_or(Error::Invalid)?;
    let hosted = matches!(source, DeliverySource::Hosted);
    let (mode, bearer, no_challenge) = match source {
        DeliverySource::Hosted => {
            let mode = match delivery.get("profile") {
                None => SIGNED,
                Some(v) if v == SIGNED => SIGNED,
                Some(v) if v == BEARER => SELF_BEARER,
                _ => return Err(Error::Invalid),
            };
            let no_challenge = match delivery.get("verify") {
                None | Some(Value::Bool(true)) => false,
                Some(Value::Bool(false)) => true,
                _ => return Err(Error::Invalid),
            };
            if (mode == SELF_BEARER || no_challenge) && !push.permits_self_service(&key.url) {
                return Err(Error::Forbidden);
            }
            let bearer = delivery.get("bearerToken");
            if (mode == SIGNED && bearer.is_some())
                || (mode == SELF_BEARER && no_challenge && !p["delivery"]["secret"].is_null())
            {
                return Err(Error::Invalid);
            }
            (mode, bearer.and_then(Value::as_str), no_challenge)
        }
        DeliverySource::Operator {
            mode,
            bearer,
            no_challenge,
        } => (mode, bearer, no_challenge),
    };
    if p["delivery"]["mode"] != "webhook"
        || delivery.keys().any(|k| match k.as_str() {
            "mode" | "url" | "secret" => false,
            "profile" | "bearerToken" | "verify" => !hosted,
            _ => true,
        })
    {
        return Err(Error::Invalid);
    }
    let bearer_mode = matches!(mode, BEARER | SELF_BEARER);
    let signing = (!no_challenge || !bearer_mode)
        .then(|| signing_key(p["delivery"]["secret"].as_str().ok_or(Error::Invalid)?))
        .transpose()?;
    let stored = if bearer_mode {
        let token = bearer
            .filter(|s| !s.is_empty() && s.len() <= 4096 && s.bytes().all(|b| b.is_ascii_graphic()))
            .ok_or(Error::Invalid)?;
        B64.encode(token)
    } else {
        B64.encode(signing.as_deref().ok_or(Error::Invalid)?)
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
        no_challenge,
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
        no_challenge,
        stored,
        ttl,
        truncated,
    } = delivery;
    let generation = reg["binding_generation"].clone();
    #[allow(
        deprecated,
        reason = "Keep compatibility with the pinned Rust toolchain"
    )]
    let admission = push
        .challenges
        .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |n| {
            (n < WORKERS).then_some(n + 1)
        });
    admission.map_err(|_| Error::Limit)?;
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
    if !no_challenge {
        let challenge = random_id("")?;
        let body = json!({"type":"verification","challenge":challenge}).to_string();
        match signed_post(
            signing.as_deref().ok_or(Error::Invalid)?,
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
                        protocol::constant_time_eq(
                            s(&v, "challenge").as_bytes(),
                            challenge.as_bytes(),
                        )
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
        // The database trigger owns epoch changes, streak resets and exhausted reservations.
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
        let Some(row)=one(c,"SELECT subscription_id,node_id,principal_id,binding_generation,delivery_mode FROM hub_event_subscriptions WHERE subscription_id=?", &[json!(id)])? else {
            // Remote IDs are derived from the caller's principal. Do not distinguish
            // another principal's subscription from an absent row.
            return Ok(Err(if owner.is_some() { Error::Forbidden } else { Error::Unknown }));
        };
        if owner.is_some_and(|pid|row["principal_id"]!=pid || !matches!(s(&row, "delivery_mode"), SIGNED | SELF_BEARER)){return Ok(Err(Error::Forbidden));}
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
                json!({"resultType":"complete","events":[{"name":EVENT,"delivery":["webhook"],"inputSchema":{"type":"object","properties":{"session":{"type":"string","default":"default"}},"additionalProperties":false},"payloadSchema":payload_schema()}],"cursor":null}),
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
                    let delivery =
                        validate_delivery(&engine.inner.push, &key, p, DeliverySource::Hosted)?;
                    let db = &engine.inner.db;
                    let (res, frame) = subscribe(
                        || Ok(db.clone()),
                        db.read(|c| Ok(key.admit(c, delivery.mode)))??,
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

fn payload_schema() -> Value {
    json!({
        "type":"object", "additionalProperties":false,
        "required":["hub","to","signal_id","seq","from","message_preview","message_truncated","message","body_truncated","in_reply_to","created_at_ms","trust"],
        "properties":{
            "hub":{"type":"string"}, "signal_id":{"type":"string"}, "seq":{"type":"integer"},
            "to":{
                "type":"object", "additionalProperties":false,
                "required":["listener_id","public_id","display_address","session"],
                "properties":{"listener_id":{"type":"string"},"public_id":{"type":"string"},"display_address":{"type":"string"},"session":{"type":"string"}}
            },
            "from":{
                "type":"object", "additionalProperties":false, "required":["principal_id"],
                "properties":{
                    "principal_id":{"type":["string","null"]}, "user":{"type":"string"},
                    "harness":{"type":"string"}, "listener_id":{"type":"string"}, "title":{"type":"string"},
                    "about":{"type":"string"}, "display_address":{"type":"string"}
                }
            },
            "message_preview":{"type":"string"}, "message_truncated":{"type":"boolean"},
            "message":{"type":"string"}, "body_truncated":{"type":"boolean"},
            "in_reply_to":{"type":["string","null"]}, "created_at_ms":{"type":"integer"},
            "trust":{"const":"untrusted"}
        }
    })
}

const ELIGIBLE: &str = "FROM hub_event_deliveries d
    JOIN hub_event_subscriptions s USING(subscription_id)
    JOIN hub_signals g ON g.signal_id=d.signal_id AND g.subject='cito.signal.'||s.node_id
    WHERE s.status='active' AND s.expires_at_ms>? AND g.created_ms>=?";
// Both the reservation and its timer use precisely the same eligibility predicates.
const DUE: &str = "AND d.status IN ('pending','in_flight')";
const LEASE: &str = "AND d.event_id=? AND d.attempts=?
    AND d.next_retry_ms=? AND s.node_id=? AND s.binding_generation=?";
// Only the original worker can use a rotation-retired lease, and only as proof
// for a pre-send refund. It is neither schedulable nor eligible for a receipt.
fn refundable_lease() -> String {
    format!("{ELIGIBLE} {LEASE} AND (d.status='in_flight' OR (d.status='failed' AND d.last_error='{ROTATION_RETIRED}'))")
}

fn reservation_params(c: &Connection, job: &Value) -> Result<[Value; 7], String> {
    let now = now_ms();
    Ok([
        json!(now),
        json!(signal_cutoff(&stream_config(c, SIGNALS)?, now)),
        job["event_id"].clone(),
        job["attempts"].clone(),
        job["next_retry_ms"].clone(),
        job["node_id"].clone(),
        job["binding_generation"].clone(),
    ])
}

fn reserve(c: &Connection, slots: usize) -> Result<(Vec<Value>, Vec<Value>), String> {
    let now = now_ms();
    let cutoff = signal_cutoff(&stream_config(c, SIGNALS)?, now);
    let rows = c.query(&format!("SELECT s.subscription_id,s.node_id,s.binding_generation,s.principal_id,s.credential_epoch,d.event_id,d.attempts,d.updated_at_ms {ELIGIBLE} {DUE} AND d.next_retry_ms<=? ORDER BY d.next_retry_ms LIMIT ?"), &[json!(now),json!(cutoff),json!(now),json!(slots)])?;
    let mut reserved = Vec::new();
    let mut frames = Vec::new();
    for mut row in rows {
        // A previous row in this batch may have already failed this delivery.
        if n(&row, "attempts") >= MAX_ATTEMPTS {
            let changed = c.execute("UPDATE hub_event_deliveries SET status='failed',updated_at_ms=? WHERE event_id=? AND status IN ('pending','in_flight')", &[json!(now), row["event_id"].clone()])?;
            if changed > 0 && current_node(c, &row)?.is_some() {
                frames.extend(settle_terminal_failure(c, &row, None, now)?);
            }
            continue;
        }
        row["attempts"] = json!(n(&row, "attempts") + 1);
        // Refunding a reservation can reuse its attempt number within the
        // same millisecond. Give its replacement a strictly newer lease.
        let reserved_at = now.max(n(&row, "updated_at_ms") + 1);
        row["next_retry_ms"] = json!(reserved_at + RESERVATION_MS);
        let changed = c.execute("UPDATE hub_event_deliveries SET status='in_flight',attempts=?,updated_at_ms=?,next_retry_ms=? WHERE event_id=? AND status IN ('pending','in_flight')", &[row["attempts"].clone(),json!(reserved_at),row["next_retry_ms"].clone(),row["event_id"].clone()])?;
        if changed > 0 {
            reserved.push(row);
        }
    }
    Ok((reserved, frames))
}

impl Push {
    pub(super) fn deadline(&self, c: &Connection, now: i64) -> Result<Option<i64>, String> {
        if self.hosts.is_empty() || self.busy.load(Ordering::Acquire) >= WORKERS {
            return Ok(None);
        }
        Ok(one(
            c,
            &format!("SELECT MIN(next_retry_ms) AS due {ELIGIBLE} {DUE}"),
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
        let (rows, frames) = hub.inner.db.transaction(|c| {
            let (reserved, frames) = reserve(c, slots)?;
            if !reserved.is_empty() && pool.is_none() {
                *pool = Some(Pool::start(hub)?);
            }
            Ok((reserved, frames))
        })?;
        for frame in frames {
            hub.emit(frame);
        }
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
// None means the reserved credential was rotated before any HTTP bytes were sent.
fn post_event(
    hub: &HubEngine,
    row: &Value,
    job: &Value,
    body: &[u8],
) -> Result<Option<Outcome>, String> {
    let push = &hub.inner.push;
    let message_id = s(job, "event_id");
    let Some(url) = Url::parse(s(row, "callback_url"))
        .ok()
        .filter(|url| push.permits(url))
    else {
        return Ok(Some(Outcome::Failed(None)));
    };
    let secret = B64
        .decode(s(row, "secret_b64"))
        .map_err(|_| "Invalid stored event credential")?;
    if body.len() > BODY_LIMIT {
        return Ok(Some(Outcome::Failed(None)));
    }
    if let Some(delay) = push
        .rate_delay(s(row, "principal_id"), url.host_str().unwrap_or(""))
        .map_err(|_| "Push rate state unavailable")?
    {
        return Ok(Some(Outcome::Throttled(now_ms() + delay)));
    }
    // Check the reservation at transport cancellation points, including a stalled
    // connect or TLS handshake. Unlisten/removal cascades it away even when issued
    // by a different database connection. No DB guard survives the predicate.
    let reader = Connection::open_readonly(&hub.inner.data_dir.join("hub.sqlite"))?;
    let check = format!("SELECT s.credential_epoch {}", refundable_lease());
    let live_reservation =
        || reservation_params(&reader, job).and_then(|args| one(&reader, &check, &args));
    let cancelled =
        || hub.inner.closed.load(Ordering::Acquire) || !matches!(live_reservation(), Ok(Some(_)));
    // Keep a rotation-retired lease visible to this guard: transport checks
    // `cancelled` first, so hiding it there would skip the pre-send observation.
    // After transmission starts, this guard is no longer called and a retired
    // attempt cannot settle a receipt.
    let rotated_before_send = std::cell::Cell::new(false);
    let pre_send_cancelled = || match live_reservation() {
        Ok(Some(active)) if active["credential_epoch"] == job["credential_epoch"] => false,
        Ok(Some(_)) => {
            rotated_before_send.set(true);
            true
        }
        _ => true,
    };
    let post = |headers: &[(&str, &str)]| {
        push.client
            .post_status_with_pre_send(&url, headers, body, &cancelled, &pre_send_cancelled)
    };
    let response = match s(row, "delivery_mode") {
        SIGNED | ADMIN_SIGNED => {
            signed_post(&secret, s(row, "subscription_id"), message_id, body, post)
        }
        BEARER | SELF_BEARER => {
            let token =
                std::str::from_utf8(&secret).map_err(|_| "Invalid stored event credential")?;
            post(&[
                ("Content-Type", "application/json"),
                ("Authorization", &format!("Bearer {token}")),
            ])
        }
        _ => return Ok(Some(Outcome::Failed(None))),
    };
    Ok((!rotated_before_send.get()).then(|| Outcome::from_http(response)))
}
// Measure the encoded contents (excluding the quotes) exactly as serde_json writes them.
fn fit_json_string(raw: &str, max_raw: usize, max_json: usize) -> &str {
    let mut json_left = max_json;
    let mut end = 0;
    for ch in raw[..raw.floor_char_boundary(max_raw.min(raw.len()))].chars() {
        let width = match ch {
            '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
            '\0'..='\u{1f}' => 6,
            _ => ch.len_utf8(),
        };
        let Some(left) = json_left.checked_sub(width) else {
            break;
        };
        json_left = left;
        end += ch.len_utf8();
    }
    &raw[..end]
}

fn sender_projection(
    c: &Connection,
    hub: &str,
    row: &Value,
    sender: &Value,
) -> Result<Value, String> {
    let bounded = |raw: &str, limit: usize| {
        let clean: String = raw
            .chars()
            .filter(|c| !identity::is_single_line_control(*c))
            .scan(limit, |left, ch| {
                *left = left.checked_sub(ch.len_utf8())?;
                Some(ch)
            })
            .collect();
        json!(clean)
    };
    let principal = row["sender_principal_id"].as_str();
    let mut from = json!({"principal_id": principal.map(|pid| bounded(pid, 2048))});
    for (key, limit) in [
        ("user", 256),
        ("harness", 64),
        ("listener_id", 128),
        ("title", 256),
        ("about", 1024),
    ] {
        if let Some(raw) = sender[key].as_str() {
            from[key] = bounded(raw, limit);
        }
    }
    let (Some(pid), Some(id)) = (principal, sender["listener_id"].as_str()) else {
        return Ok(from);
    };
    let Ok(canonical) = identity::canonical_node_id(id) else {
        return Ok(from);
    };
    if let Some(node) =
        kv_row(c, &canonical)?.filter(|kv| principal_ids_equal(s(kv, "principal_id"), pid))
    {
        let reg = parse(&node, "value");
        let public = identity::public_listener_id(s(&reg, "owner_user"), &canonical);
        if id == canonical || id == public {
            from["display_address"] = bounded(&identity::qualify_address(hub, public), 256);
        }
    }
    Ok(from)
}

fn event_body(hub: &str, row: &Value, node: &Value, from: Value, signal: &Value) -> String {
    let reg = parse(node, "value");
    let raw = s(signal, "message");
    let preview = fit_json_string(raw, PREVIEW, usize::MAX);
    // Keep the legacy preview byte-for-byte; strip non-whitespace controls only from the new field.
    let clean: String = raw
        .chars()
        .filter(|c| !c.is_control() || c.is_whitespace())
        // One extra character proves truncation even if all characters are one byte.
        .take(MESSAGE + 1)
        .collect();
    let mut body = json!({
        "name":EVENT,"eventId":row["signal_id"],"timestamp":row["timestamp"],"cursor":null,
        "data":{
            "hub":hub,"to":{"listener_id":node["key"],"public_id":reg["public_id"],
                "display_address":identity::qualify_address(hub,s(&reg,"public_id").into()),"session":reg["session_id"]},
            "signal_id":row["signal_id"],"seq":row["seq"],"created_at_ms":row["signal_created_ms"],"from":from,
            "message_preview":preview,"message_truncated":preview.len()<raw.len(),"message":"","body_truncated":false,
            "in_reply_to":signal["in_reply_to"].as_str(),"trust":"untrusted"
        }
    });
    // The template includes the string's quotes and the longer spelling of the flag.
    let message = fit_json_string(
        &clean,
        MESSAGE,
        BODY_LIMIT.saturating_sub(body.to_string().len()),
    );
    body["data"]["message"] = json!(message);
    body["data"]["body_truncated"] = json!(message.len() < clean.len());
    body.to_string()
}

// Only refund the exact lease we still own and know was not sent.
fn requeue_rotated(db: &Database, job: &Value) -> Result<(), String> {
    db.transaction(|c| {
        let mut args = Vec::from(reservation_params(c, job)?);
        args.push(job["credential_epoch"].clone());
        args.push(json!(now_ms()));
        c.execute(
            &format!(
                "WITH rotated AS (SELECT d.event_id {} AND s.credential_epoch!=?8)
            UPDATE hub_event_deliveries SET status='pending',attempts=attempts-1,next_retry_ms=?9,
                updated_at_ms=MAX(updated_at_ms,?9,?5-{RESERVATION_MS}),
                last_error=CASE WHEN status='failed' THEN NULL ELSE last_error END
            WHERE event_id=(SELECT event_id FROM rotated)",
                refundable_lease()
            ),
            &args,
        )?;
        Ok(())
    })
}

fn deliver(hub: &HubEngine, job: &Value) -> Result<(), String> {
    let db = &hub.inner.db;
    let snap = db.read(|c| {
        let mut args = Vec::from(reservation_params(c, job)?);
        args.push(job["credential_epoch"].clone());
        let Some(row) = one(c,&format!("SELECT s.*,d.signal_id,g.seq,g.sender_principal_id,g.created_ms AS signal_created_ms,CAST(g.data AS TEXT) AS data,strftime('%Y-%m-%dT%H:%M:%fZ',g.created_ms/1000.0,'unixepoch') AS timestamp {ELIGIBLE} {LEASE} AND d.status='in_flight' AND s.credential_epoch=?"), &args)? else { return Ok(None) };
        let Some(node) = current_node(c, &row)? else { return Ok(None) };
        let signal = parse(&row, "data");
        if !mcp_node::matches_generation(&signal, &row) {
            return Ok(None);
        }
        let from = sender_projection(c, &hub.inner.advertised_name, &row, &signal["from"])?;
        Ok(Some((row, node, from, signal)))
    })?;
    let Some((row, node, from, signal)) = snap else {
        return requeue_rotated(db, job);
    };
    let body = event_body(&hub.inner.advertised_name, &row, &node, from, &signal);
    let outcome = post_event(hub, &row, job, body.as_bytes())?;
    if hub.inner.closed.load(Ordering::Acquire) {
        return Ok(());
    }
    let Some(outcome) = outcome else {
        return requeue_rotated(db, job);
    };
    let frame = db.transaction(|c| {
        if current_node(c, &row)?.is_none() { return Ok(None); }
        let now = now_ms();
        // An accepted receipt can still settle the reserved delivery after a
        // rotation, but only the matching credential epoch can change its streak.
        let Some(current) = one(c, "SELECT expires_at_ms,credential_epoch FROM hub_event_subscriptions WHERE subscription_id=? AND node_id=? AND binding_generation=? AND status='active'", &[row["subscription_id"].clone(),row["node_id"].clone(),row["binding_generation"].clone()])? else { return Ok(None); };
        let same_credential = current["credential_epoch"] == job["credential_epoch"];
        if !matches!(outcome, Outcome::Accepted) && !same_credential { return Ok(None); }
        let attempt = n(job,"attempts");
        let (mut status, http, attempts, next) = match outcome {
            Outcome::Accepted => ("delivered", None, attempt, 0),
            Outcome::Failed(code) => ("failed", code, attempt, 0),
            Outcome::Throttled(due) => ("pending", None, attempt - 1, due),
            Outcome::Retry(code, due) => ("pending", code, attempt, due.max(now + 1000 * (1 << (attempt-1)))),
        };
        if status == "pending" {
            let cutoff = signal_cutoff(&stream_config(c,SIGNALS)?, next);
            if attempts >= MAX_ATTEMPTS || next >= n(&current,"expires_at_ms") || n(&row,"signal_created_ms") < cutoff { status="failed"; }
        }
        // Rotation retires exhausted reservations. Other reservations keep their
        // lease, which fences settlement against a later retry.
        let changed = c.execute("UPDATE hub_event_deliveries SET status=?,last_status=?,attempts=?,next_retry_ms=?,updated_at_ms=?
            WHERE event_id=? AND next_retry_ms=? AND attempts=? AND status='in_flight'",
            &[json!(status), json!(http), json!(attempts), json!(next), json!(now), job["event_id"].clone(), job["next_retry_ms"].clone(), job["attempts"].clone()])?;
        if changed > 0 && same_credential {
            if status == "failed" {
                return settle_terminal_failure(c, &row, http, now);
            }
            if status == "delivered" {
                c.execute("UPDATE hub_event_subscriptions SET consecutive_failures=0 WHERE subscription_id=?", std::slice::from_ref(&row["subscription_id"]))?;
            }
        }
        Ok(None)
    })?;
    if let Some(f) = frame {
        hub.emit(f);
    }
    Ok(())
}
// Call within the same transaction as a successful terminal delivery update and
// credential check. A reclaim has no HTTP receipt for the exhausted reservation.
fn settle_terminal_failure(
    c: &Connection,
    row: &Value,
    http: Option<u16>,
    now: i64,
) -> Result<Option<Value>, String> {
    let current = one(
        c,
        "UPDATE hub_event_subscriptions SET consecutive_failures=consecutive_failures+1
        WHERE subscription_id=? AND credential_epoch=? AND status='active'
        RETURNING consecutive_failures",
        &[
            row["subscription_id"].clone(),
            row["credential_epoch"].clone(),
        ],
    )?;
    if current.is_some_and(|r| {
        n(&r, "consecutive_failures") >= MAX_CONSECUTIVE_FAILURES || http == Some(410)
    }) {
        c.execute(
            "UPDATE hub_event_subscriptions SET status='inactive' WHERE subscription_id=?",
            std::slice::from_ref(&row["subscription_id"]),
        )?;
        c.execute(&format!("UPDATE hub_event_deliveries SET status='failed',
            updated_at_ms=CASE WHEN status='failed' THEN updated_at_ms ELSE ? END,
            last_error=CASE WHEN status='failed' THEN NULL ELSE last_error END
            WHERE subscription_id=? AND (status IN ('pending','in_flight') OR (status='failed' AND last_error='{ROTATION_RETIRED}'))"),
            &[json!(now), row["subscription_id"].clone()])?;
        return detach(c, row);
    }
    Ok(None)
}

fn current_node(c: &Connection, row: &Value) -> Result<Option<Value>, String> {
    Ok(kv_row(c, s(row, "node_id"))?.filter(|kv| {
        kv["principal_id"] == row["principal_id"]
            && parse(kv, "value")["binding_generation"] == row["binding_generation"]
    }))
}

fn inspect_subscriptions<T>(
    path: &Path,
    adding: bool,
    action: impl FnOnce(&Connection, bool) -> Result<T, String>,
) -> Result<T, String> {
    Connection::inspect(path, |reader| {
        let columns = reader.query("PRAGMA table_info(hub_event_subscriptions)", &[])?;
        let has = |name: &str| columns.iter().any(|r| r["name"] == name);
        let has_failures = has("consecutive_failures");
        if !has("subscription_id")
            || adding && (!has_failures || !has("credential_epoch") || has("canonical_key"))
        {
            return Err("STATE_ERROR: Hub database schema requires restarting the Hub server before adding push subscriptions".into());
        }
        action(reader, has_failures)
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
    let mut no_challenge = false;
    let mut i = 1;
    while i < args.len() {
        let key = args[i].split('=').next().unwrap();
        if key == "--no-challenge" {
            if action != "add" || args[i] != key || no_challenge {
                return Err("Invalid or repeated push option: --no-challenge".into());
            }
            no_challenge = true;
            i += 1;
            continue;
        }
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
            let mut rows = inspect_subscriptions(&path, false, |c, has_failures| {
                let failures = if has_failures {
                    "consecutive_failures"
                } else {
                    "0 AS consecutive_failures"
                };
                c.query(&format!("SELECT subscription_id,principal_id,node_id,callback_url,delivery_mode,status,expires_at_ms,{failures} FROM hub_event_subscriptions ORDER BY principal_id,node_id,subscription_id"), &[])
            })?;
            for r in &mut rows {
                r["callback_url"] = json!(Url::parse(s(r, "callback_url"))
                    .ok()
                    .map(|u| redacted_egress_url(&u)));
                match s(r, "delivery_mode") {
                    ADMIN_SIGNED => r["delivery_mode"] = json!(SIGNED),
                    SELF_BEARER => r["delivery_mode"] = json!(BEARER),
                    _ => {}
                }
            }
            // Scope even an empty successful result to the database actually queried.
            Ok(json!({"database":path,"subscriptions":rows}))
        }
        "remove" => {
            let id = opts.get("--id").ok_or("--id is required")?;
            if inspect_subscriptions(&path, false, |c, _| {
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
            let url = opts.get("--url").ok_or("--url is required")?;
            let signing = if no_challenge && profile == BEARER {
                None
            } else {
                env("CITO_PUSH_SIGNING_SECRET")?
            };
            let mut p = json!({"name":EVENT,"arguments":{"session":opts.get("--session").copied().unwrap_or("default")},"delivery":{"mode":"webhook","url":url,"secret":signing}});
            if let Some(ttl) = opts.get("--ttl-ms") {
                p["ttlMs"] = json!(ttl.parse::<u64>().map_err(|_| "Invalid --ttl-ms")?);
            }
            let bearer = if profile == BEARER {
                env("CITO_PUSH_BEARER_TOKEN")?
            } else {
                None
            };
            let key = SubscriptionKey::parse(pid, &p).map_err(message)?;
            let delivery = validate_delivery(
                &push,
                &key,
                &p,
                DeliverySource::Operator {
                    mode: profile,
                    bearer: bearer.as_deref(),
                    no_challenge,
                },
            )
            .map_err(message)?;
            let admitted =
                inspect_subscriptions(&path, true, |c, _| key.admit(c, profile).map_err(message))?;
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
    fn json_string_budget_matches_serde_at_utf8_and_escape_boundaries() {
        let raw = "aé\"\\\t\u{8}\u{b}🧪";
        for raw_budget in 0..=raw.len() {
            for json_budget in 0..=json!(raw).to_string().len() {
                let fitted = fit_json_string(raw, raw_budget, json_budget);
                assert!(fitted.len() <= raw_budget);
                assert!(json!(fitted).to_string().len() - 2 <= json_budget);
                if let Some(ch) = raw[fitted.len()..].chars().next() {
                    let longer = &raw[..fitted.len() + ch.len_utf8()];
                    assert!(
                        longer.len() > raw_budget
                            || json!(longer).to_string().len() - 2 > json_budget
                    );
                }
            }
        }
        let text = format!("{}é", "a".repeat(MESSAGE - 1));
        assert_eq!(
            fit_json_string(&text, MESSAGE, BODY_LIMIT),
            &text[..MESSAGE - 1]
        );
    }

    #[test]
    fn rotation_between_reservation_and_dequeue_refunds_the_unsent_attempt() {
        for attempt in [1, MAX_ATTEMPTS] {
            check_rotation_before_post(false, attempt);
        }
    }

    #[test]
    fn rotation_during_tls_refunds_the_unsent_attempt_and_retries_with_new_credentials() {
        check_rotation_before_post(true, 1);
    }

    #[test]
    fn rotation_during_final_tls_attempt_refunds_and_retries_with_new_credentials() {
        check_rotation_before_post(true, MAX_ATTEMPTS);
    }

    fn check_rotation_before_post(during_tls: bool, attempt: i64) {
        use crate::core::http_boundary::{accept_test_client, read_head};
        use std::io::{BufReader, Read, Write};

        let cert = rustls::pki_types::CertificateDer::from(
            include_bytes!("../../../tests/hub/fixtures/localhost-cert.der").to_vec(),
        );
        let pem = include_str!("../../../tests/hub/fixtures/localhost-key.pem")
            .lines()
            .filter(|s| !s.starts_with("---"))
            .collect::<String>();
        let key = rustls::pki_types::PrivatePkcs8KeyDer::from(B64.decode(pem).unwrap());
        let server = Arc::new(
            rustls::ServerConfig::builder()
                .with_no_client_auth()
                .with_single_cert(vec![cert.clone()], key.into())
                .unwrap(),
        );
        let mut trust = rustls::RootCertStore::empty();
        trust.add(cert).unwrap();
        let client = EgressClient::for_loopback_tests(Arc::new(
            rustls::ClientConfig::builder()
                .with_root_certificates(trust)
                .with_no_client_auth(),
        ));

        let dir = TestDirectory(std::env::temp_dir().join(crate::support::random_uuid_v4()));
        let peer = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        peer.set_nonblocking(true).unwrap();
        let url = format!("https://localhost:{}/", peer.local_addr().unwrap().port());
        let auth = HubAuth::new("token", Some("fixture".into()), None, None).unwrap();
        let hub = TestEngine(
            HubEngine::open_configured(
                &dir,
                "token",
                false,
                auth.advertised_name(),
                Push::with_self_service("token", "localhost", "localhost", client),
            )
            .unwrap(),
        );
        hub.pause_worker();
        let alice = principal("alice");
        let tool = |caller: &Value, name, arguments| {
            let response = mcp::dispatch(&hub, &auth, caller,
                json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}})
                    .to_string().as_bytes(), None).unwrap();
            let result = response["result"]["structuredContent"].clone();
            assert_eq!(result["ok"], true, "{response}");
            result
        };
        let node = tool(&alice, "cito_listen", json!({"about":"Receive updates"}));
        let subscribe = |token| {
            let response = dispatch_request(
                &hub,
                &auth,
                &alice,
                json!(1),
                "events/subscribe",
                &json!({
                    "_meta":{"io.modelcontextprotocol/clientCapabilities":{"extensions":{EXT:{}}}},
                    "name":EVENT,"delivery":{"mode":"webhook","url":url,"profile":BEARER,"verify":false,"bearerToken":token}
                }),
            );
            assert!(response["result"]["id"].is_string(), "{response}");
            response["result"]["id"].clone()
        };
        let id = subscribe("old-token");
        let sent = tool(
            &principal("bob"),
            "cito_send",
            json!({"to":node["scoped_id"],"message":"Queued"}),
        );
        assert_eq!(sent["delivery_hint"], "push_queued");
        let db = &hub.inner.db;
        let reserve_one = || db.transaction(|c| Ok(reserve(c, 1)?.0.remove(0))).unwrap();
        let accept = || {
            let socket = accept_test_client(&peer).unwrap();
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            socket
        };
        let receive = |event: &Value, token: &str| {
            let mut stream = rustls::StreamOwned::new(
                rustls::ServerConnection::new(server.clone()).unwrap(),
                accept(),
            );
            let mut reader = BufReader::new(&mut stream);
            let head = read_head(&mut reader, 8192).unwrap();
            assert_eq!(head.method, "POST");
            assert_eq!(head.headers["authorization"], format!("Bearer {token}"));
            let mut body = vec![0; head.length];
            reader.read_exact(&mut body).unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(&body["eventId"], event);
            stream
        };
        let respond = |mut stream: rustls::StreamOwned<_, _>, status: &str| {
            write!(stream, "HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n")?;
            stream.flush()
        };
        let reply = |event: &Value, token: &str, status| {
            respond(receive(event, token), status).unwrap();
        };
        let delivery = |event: &Value| {
            db.query(
                "SELECT status,attempts,last_status FROM hub_event_deliveries WHERE signal_id=?",
                std::slice::from_ref(event),
            )
            .unwrap()
            .remove(0)
        };
        let exhaust_retries = |event: &Value, token: &str| {
            for used in 1..attempt {
                let job = reserve_one();
                assert_eq!(job["attempts"], used);
                thread::scope(|scope| {
                    let worker = scope.spawn(|| deliver(&hub, &job));
                    reply(event, token, "503 Service Unavailable");
                    worker.join().unwrap().unwrap();
                });
                assert_eq!(
                    delivery(event),
                    json!({"status":"pending","attempts":used,"last_status":503})
                );
                // Advance only the retry timer; the attempts came from real POSTs.
                db.execute(
                    "UPDATE hub_event_deliveries SET next_retry_ms=0 WHERE signal_id=?",
                    std::slice::from_ref(event),
                )
                .unwrap();
            }
        };
        exhaust_retries(&sent["signal_id"], "old-token");
        let stale = reserve_one();
        assert_eq!(stale["attempts"], attempt);
        if during_tls {
            thread::scope(|scope| {
                let job = scope.spawn(|| deliver(&hub, &stale));
                let mut socket = accept();
                let mut tls = rustls::ServerConnection::new(server.clone()).unwrap();
                // Read ClientHello without sending any TLS response. The worker
                // already captured the old credential, but cannot have sent HTTP.
                assert!(tls.read_tls(&mut socket).unwrap() > 0);
                tls.process_new_packets().unwrap();
                assert_eq!(subscribe("new-token"), id);
                let mut stream = rustls::Stream::new(&mut tls, &mut socket);
                match stream.read(&mut [0; 1]) {
                    Ok(0) => (),
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::UnexpectedEof
                                | io::ErrorKind::ConnectionReset
                                | io::ErrorKind::BrokenPipe
                        ) => {}
                    result => panic!("Expected connection closure before POST: {result:?}"),
                }
                job.join().unwrap().unwrap();
            });
        } else {
            assert_eq!(subscribe("new-token"), id);
            let rates = hub.inner.push.rates.lock().unwrap().clone();
            deliver(&hub, &stale).unwrap();
            assert_eq!(peer.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
            assert_eq!(
                *hub.inner.push.rates.lock().unwrap(),
                rates,
                "Stale job reached egress"
            );
        }
        let last_status = if attempt == 1 {
            Value::Null
        } else {
            json!(503)
        };
        assert_eq!(
            delivery(&sent["signal_id"]),
            json!({"status":"pending","attempts":attempt-1,"last_status":last_status})
        );
        let fresh = reserve_one();
        assert_eq!(fresh["event_id"], stale["event_id"]);
        assert_eq!(fresh["attempts"], stale["attempts"]);
        assert!(n(&fresh, "next_retry_ms") > n(&stale, "next_retry_ms"));
        assert_eq!(
            n(&fresh, "credential_epoch"),
            n(&stale, "credential_epoch") + 1
        );
        // A stale owner cannot refund the replacement's reservation.
        deliver(&hub, &stale).unwrap();
        assert_eq!(
            delivery(&sent["signal_id"]),
            json!({"status":"in_flight","attempts":attempt,"last_status":last_status})
        );

        thread::scope(|scope| {
            let job = scope.spawn(|| deliver(&hub, &fresh));
            reply(&sent["signal_id"], "new-token", "204 No Content");
            job.join().unwrap().unwrap();
        });
        assert_eq!(
            delivery(&sent["signal_id"]),
            json!({"status":"delivered","attempts":attempt,"last_status":null})
        );

        if during_tls && attempt == MAX_ATTEMPTS {
            for (token, next_token, rotate_after_post) in [
                ("new-token", "third-token", false),
                ("third-token", "fourth-token", true),
            ] {
                let exhausted = tool(
                    &principal("bob"),
                    "cito_send",
                    json!({"to":node["scoped_id"],"message":"Exhaust retries"}),
                )["signal_id"]
                    .clone();
                exhaust_retries(&exhausted, token);
                let final_job = reserve_one();
                assert_eq!(final_job["attempts"], MAX_ATTEMPTS);
                let terminal = json!({"status":"failed","attempts":MAX_ATTEMPTS,"last_status":503});
                thread::scope(|scope| {
                    let worker = scope.spawn(|| deliver(&hub, &final_job));
                    let stream = receive(&exhausted, token);
                    if rotate_after_post {
                        assert_eq!(subscribe(next_token), id);
                        assert_eq!(delivery(&exhausted), terminal);
                        // A stale success must not settle the retired final attempt.
                        let _ = respond(stream, "204 No Content");
                    } else {
                        respond(stream, "503 Service Unavailable").unwrap();
                    }
                    worker.join().unwrap().unwrap();
                });
                assert_eq!(delivery(&exhausted), terminal);
                if !rotate_after_post {
                    assert_eq!(subscribe(next_token), id);
                }
                assert!(db.transaction(|c| Ok(reserve(c, 1)?.0.is_empty())).unwrap());
                assert_eq!(delivery(&exhausted), terminal);
            }
        }
    }

    #[test]
    fn admin_list_distinguishes_an_empty_database_from_a_missing_one() {
        let dir = TestDirectory(std::env::temp_dir().join(crate::support::random_uuid_v4()));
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
