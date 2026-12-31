use super::http_boundary::{legacy_hub_error, ErrorCode, OIDC_ROLE_DENIAL};
use super::http_client::{exchange, HttpDeadline, HttpIo, HttpResponse, HTTP_TLS, RPC_BODY_LIMIT};
pub use super::http_client::{redacted_egress_url, EgressClient, EgressResponse};
use super::hub::HubEngine;
use super::identity::{principal, string};
use crate::core::primitives::LOCAL_HUB_URL;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::io::{self, BufRead, BufReader};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(test)]
#[path = "transport_tests.rs"]
mod tests;

// Keep raw timestamps and CAS revisions in the cache, but don't refresh a
// Directory search for a renewal alone. Lease transitions are sampled separately.
fn same_directory_content(a: &Value, b: &Value) -> bool {
    fn fields(a: &Value, b: &Value, skip: &[&str]) -> bool {
        let (Some(a), Some(b)) = (a.as_object(), b.as_object()) else {
            return a == b;
        };
        let filtered = |key: &str| !skip.contains(&key);
        a.iter()
            .filter(|(key, _)| filtered(key))
            .all(|(key, value)| b.get(key) == Some(value))
            && b.keys()
                .filter(|key| filtered(key))
                .all(|key| a.contains_key(key))
    }
    if !fields(
        a,
        b,
        &[
            "updated_at_ms",
            "server_now_ms",
            "directory_kv_revision",
            "channels",
        ],
    ) {
        return false;
    }
    match (a["channels"].as_object(), b["channels"].as_object()) {
        (Some(a), Some(b)) => {
            a.len() == b.len()
                && a.iter().all(|(id, channel)| {
                    b.get(id)
                        .is_some_and(|other| fields(channel, other, &["updated_at_ms"]))
                })
        }
        _ => a["channels"] == b["channels"],
    }
}

fn hub_error(code: &str, message: &str) -> String {
    if message.starts_with(&format!("{code}:")) {
        message.into()
    } else {
        format!("{code}: {message}")
    }
}

fn authorization(bearer: Option<&str>) -> io::Result<Option<String>> {
    bearer
        .map(|token| {
            if super::config::valid_hub_token(token) {
                Ok(format!("Bearer {token}"))
            } else {
                Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Invalid Hub bearer token",
                ))
            }
        })
        .transpose()
}

const DIRECTORY_BUDGET_EXCEEDED: &str = "HUB_UNAVAILABLE: Directory snapshot budget exceeded";

fn charge_directory_page(remaining: &mut usize, bytes: usize) -> Result<(), RpcError> {
    *remaining = remaining
        .checked_sub(bytes)
        .ok_or_else(|| DIRECTORY_BUDGET_EXCEEDED.to_owned())?;
    Ok(())
}

fn redact_credential(text: &mut String, secrets: &[&str]) {
    for secret in secrets {
        if text.contains(secret) {
            *text = text.replace(secret, "[redacted]");
        }
    }
}

// Redact only known presentation fields. IDs, status codes and nested
// records can legitimately contain the same bytes as the bearer.
fn redact_rpc_diagnostics(op: &str, result: &mut Value, secrets: &[&str]) {
    if secrets.is_empty() {
        return;
    }
    let redact_field = |row: &mut Value, key| {
        if let Some(Value::String(text)) = row.get_mut(key) {
            redact_credential(text, secrets);
        }
    };
    for key in ["warning", "maintenance_warning"] {
        redact_field(result, key);
    }
    if let Some(Value::Array(warnings)) = result.get_mut("warnings") {
        for warning in warnings {
            match warning {
                Value::String(text) => redact_credential(text, secrets),
                Value::Object(fields) => {
                    if let Some(Value::String(text)) = fields.get_mut("message") {
                        redact_credential(text, secrets);
                    }
                }
                _ => {}
            }
        }
    }
    match op {
        "human_channels_test" => {
            // The Hub forwards the subprocess result, including failed previews
            // and their optional detail, under an HTTP success envelope.
            redact_field(result, "error");
            redact_field(result, "detail");
        }
        "human_channels_configure"
        | "human_channel_disconnect"
        | "human_channel_pair_cancel"
        | "human_channels_list" => {
            if op != "human_channels_list" {
                redact_field(result, "inventory_warning");
            }
            if let Some(channels) = result.get_mut("channels").and_then(Value::as_array_mut) {
                for channel in channels {
                    // Inventory also contains ordinary labels and status copy.
                    // Only warning rows carry a diagnostic in detail.
                    if channel["warning"] == true {
                        redact_field(channel, "detail");
                    }
                }
            }
        }
        _ => {}
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HubAuthState {
    Valid,
    MissingToken,
    OidcSignInRequired,
    OidcRoleForbidden,
    TokenRejected,
    AnonymousRejected,
}

#[derive(Clone, Copy)]
enum RpcStatus {
    Idle,
    Connected,
    Disconnected,
}

impl RpcStatus {
    fn wire(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Connected => "connected",
            Self::Disconnected => "disconnected",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct HubCapabilities {
    auth: HubAuthState,
    rpc_status: RpcStatus,
    sse_live: bool,
    pub(super) observation_current: bool,
    pub(super) supports_scoped_reply_grant: bool,
}

impl HubCapabilities {
    pub(super) fn auth_valid(self) -> bool {
        self.auth == HubAuthState::Valid
    }

    pub(super) fn role_denied(self) -> bool {
        self.auth == HubAuthState::OidcRoleForbidden
    }

    pub(super) fn status(self) -> &'static str {
        if !self.auth_valid() {
            "auth_required"
        } else if self.sse_live {
            "connected"
        } else {
            match self.rpc_status {
                RpcStatus::Idle => "connecting",
                status => status.wire(),
            }
        }
    }

    pub(super) fn into_json(self) -> Value {
        json!({
            "status": self.status(),
            "auth_valid": self.auth_valid(),
            "auth_reason": match self.auth {
                HubAuthState::Valid => None,
                HubAuthState::MissingToken => Some("token_missing"),
                HubAuthState::OidcSignInRequired => Some("oidc_sign_in"),
                HubAuthState::OidcRoleForbidden => Some("oidc_role_denied"),
                HubAuthState::TokenRejected => Some("token_rejected"),
                HubAuthState::AnonymousRejected => Some("anonymous_rejected"),
            },
            "role_denied": self.role_denied(),
            "rpc_status": self.rpc_status.wire(),
            "sse_live": self.sse_live,
            "observation_current": self.observation_current,
            "supports_scoped_reply_grant": self.supports_scoped_reply_grant,
        })
    }
}

struct RpcError {
    message: String,
    snapshot: Option<Value>,
}

impl From<String> for RpcError {
    fn from(message: String) -> Self {
        Self {
            message,
            snapshot: None,
        }
    }
}

impl RpcError {
    fn from_legacy(message: String) -> Self {
        let (_, snapshot) = legacy_hub_error(&message);
        Self { message, snapshot }
    }
}

fn oidc_role_denied(status: u16, error: &Value) -> bool {
    status == 403
        && error["code"].as_str().and_then(ErrorCode::from_wire) == Some(ErrorCode::Forbidden)
        && error["message"].as_str().is_some_and(|message| {
            super::http_boundary::is_oidc_role_denial(&hub_error(
                ErrorCode::Forbidden.wire(),
                message,
            ))
        })
}

#[derive(Clone)]
pub(super) struct CredentialRejection {
    pub(super) hash: String,
    role_denied: bool,
}

enum RequestRejection {
    Anonymous,
    Token(CredentialRejection),
}

struct ActiveCredential {
    bearer: Option<String>,
    expires_at: u64,
    rejection: Option<RequestRejection>,
}

impl ActiveCredential {
    fn rejected_token(&self) -> Option<&CredentialRejection> {
        match &self.rejection {
            Some(RequestRejection::Token(token)) => Some(token),
            _ => None,
        }
    }

    fn reject_token(&mut self, bearer: &str, role_denied: bool) -> bool {
        let hash = super::identity::hash(bearer);
        if self
            .rejected_token()
            .is_some_and(|r| r.hash == hash && (r.role_denied || !role_denied))
        {
            return false;
        }
        self.rejection = Some(RequestRejection::Token(CredentialRejection {
            hash,
            role_denied,
        }));
        true
    }
}

// Keep the latest proof of each value: a round trip can invalidate a control
// revision even when the final value agrees with the Directory again.
#[derive(Default)]
struct InboxObservations {
    credential_revision: u64,
    paused: u64,
    resumed: u64,
}

#[derive(Clone, Default)]
pub(super) struct ManagementObservation {
    pub(super) ready: Option<u64>,
    pub(super) applied_revision: Option<i64>,
    pub(super) supported: bool,
    pub(super) devices: std::collections::BTreeMap<String, Value>,
    // Naming is independent of the live remote-management binding.
    pub(super) device_names: std::collections::BTreeMap<String, Value>,
    pub(super) approvals: Option<Arc<[Value]>>,
    pub(super) summary: Option<Value>,
    pub(super) projection_revision: u64,
}

#[derive(Clone)]
pub struct HubClient {
    pub name: String,
    pub config: Value,
    endpoint: String,
    binding_url: Arc<Mutex<String>>,
    pub identity: Value,
    pub(super) authority_id: Arc<str>,
    route_trusted: Arc<AtomicBool>,
    directory_cache: Arc<Mutex<(u64, Vec<Value>)>>,
    pub(super) management: Arc<Mutex<ManagementObservation>>,
    observation_sequence: Arc<AtomicU64>,
    inbox_observations: Arc<Mutex<InboxObservations>>,
    directory_revision: Arc<AtomicU64>,
    // Serialize network writers without holding the cache lock used by UI projections.
    directory_updates: Arc<Mutex<()>>,
    server_clock: Arc<Mutex<Option<(u64, Instant)>>>,
    pub local: Option<Arc<HubEngine>>,
    // RPC reachability is independent of the optional event-stream hint.
    rpc_status: Arc<Mutex<RpcStatus>>,
    scoped_reply_capability: Arc<Mutex<Option<(Instant, bool)>>>,
    stream_live: Arc<AtomicBool>,
    reconnect_revision: Arc<AtomicU64>,
    channel_connection_revision: Arc<AtomicU64>,
    credential_revision: Arc<AtomicU64>,
    event_revision: Arc<AtomicU64>,
    event_wait: Arc<(Mutex<()>, std::sync::Condvar)>,
    event_wake: Arc<Mutex<Option<Arc<crate::support::WakePipe>>>>,
    directory_observed_at: Arc<Mutex<Option<Instant>>>,
    human_observed_at: Arc<Mutex<Option<Instant>>>,
    credentials: Arc<Mutex<ActiveCredential>>,
    pub closed: Arc<AtomicBool>,
    pub(super) commit_gate: Arc<Mutex<()>>,
    tls: Arc<rustls::ClientConfig>,
}
// Fence LocalState commits and write-capable embedded RPCs against slot
// retirement without ever draining the network registration lock.
impl HubClient {
    pub(super) fn with_current<T>(
        &self,
        f: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let _guard = self
            .commit_gate
            .lock()
            .map_err(|_| "STATE_ERROR: Local commit lock poisoned")?;
        self.check_current()?;
        f()
    }
    pub(super) fn check_current(&self) -> Result<(), String> {
        if self.closed.load(std::sync::atomic::Ordering::Acquire) {
            Err("STALE_GENERATION: Hub authority replaced".into())
        } else {
            Ok(())
        }
    }
    pub(super) fn close_and_drain(&self) -> Result<(), String> {
        self.close();
        // A writer admitted before close must finish before replacement/purge.
        drop(
            self.commit_gate
                .lock()
                .map_err(|_| "STATE_ERROR: Local commit lock poisoned")?,
        );
        Ok(())
    }
}

impl HubClient {
    pub fn new(name: String, config: Value, user: &str, local: Option<Arc<HubEngine>>) -> Self {
        let bearer = config["token"]
            .as_str()
            .filter(|token| config["authMode"] != "none" && super::config::valid_hub_token(token))
            .map(str::to_owned);
        let rpc_status = if local.is_some() {
            RpcStatus::Connected
        } else {
            RpcStatus::Idle
        };
        let endpoint = super::config::hub_authority_url(&config);
        Self {
            name,
            route_trusted: Arc::new(AtomicBool::new(
                endpoint != LOCAL_HUB_URL && config["trust"] == "trusted",
            )),
            binding_url: Arc::new(Mutex::new(
                super::config::configured_hub_url(&config).to_owned(),
            )),
            config,
            endpoint,
            identity: principal(user),
            authority_id: Arc::from(crate::support::random_uuid_v4()),
            credentials: Arc::new(Mutex::new(ActiveCredential {
                bearer,
                expires_at: u64::MAX,
                rejection: None,
            })),
            directory_cache: Arc::default(),
            management: Arc::default(),
            observation_sequence: Arc::default(),
            inbox_observations: Arc::default(),
            directory_revision: Arc::new(AtomicU64::new(0)),
            directory_updates: Arc::new(Mutex::new(())),
            server_clock: Arc::new(Mutex::new(None)),
            local,
            rpc_status: Arc::new(Mutex::new(rpc_status)),
            scoped_reply_capability: Arc::default(),
            stream_live: Arc::new(AtomicBool::new(false)),
            reconnect_revision: Arc::default(),
            channel_connection_revision: Arc::default(),
            credential_revision: Arc::default(),
            event_revision: Arc::new(AtomicU64::new(1)),
            event_wait: Arc::new((Mutex::new(()), std::sync::Condvar::new())),
            event_wake: Arc::new(Mutex::new(None)),
            directory_observed_at: Arc::new(Mutex::new(None)),
            human_observed_at: Arc::new(Mutex::new(None)),
            closed: Arc::new(AtomicBool::new(false)),
            commit_gate: Arc::default(),
            tls: HTTP_TLS.clone(),
        }
    }
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn binding_url(&self) -> String {
        self.lock_binding_url().clone()
    }
    pub(super) fn lock_binding_url(&self) -> std::sync::MutexGuard<'_, String> {
        self.binding_url.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub(super) fn matches_endpoint(&self, url: &str) -> bool {
        crate::core::primitives::canonical_hub_endpoint(url).as_deref() == Ok(self.endpoint())
    }

    pub fn route_trust(&self) -> crate::core::config::HubTrust {
        if self.route_trusted.load(Ordering::Acquire) {
            crate::core::config::HubTrust::Trusted
        } else {
            crate::core::config::HubTrust::Untrusted
        }
    }
    pub(super) fn set_route_trust(&self, policy: crate::core::config::HubTrust) {
        let trusted = policy == crate::core::config::HubTrust::Trusted;
        if self.route_trusted.load(Ordering::Acquire) != trusted {
            let _guard = self.commit_gate.lock().unwrap_or_else(|e| e.into_inner());
            if self.route_trusted.swap(trusted, Ordering::AcqRel) != trusted {
                self.mutation();
            }
        }
    }
    pub fn rpc(&self, op: &str, params: &Value) -> Result<Value, String> {
        self.rpc_inner(op, params).map_err(|error| error.message)
    }

    /// Only an explicitly advertised Hub may admit a thread-scoped reply.
    pub fn supports_scoped_reply_grant(&self) -> bool {
        !self.closed.load(Ordering::Acquire)
            && (self.local.is_some()
                || self
                    .scoped_reply_capability
                    .lock()
                    .is_ok_and(|capability| capability.is_some_and(|(_, supported)| supported)))
    }

    pub(super) fn observe_scoped_reply_capability(&self, started: Instant, supported: bool) {
        if let Ok(mut capability) = self.scoped_reply_capability.lock() {
            if capability.is_none_or(|(previous, _)| previous <= started) {
                *capability = Some((started, supported));
            }
        }
    }

    /// The Hub resolves and fences the target generation. Never retry without the grant flag.
    pub fn publish_scoped_reply(
        &self,
        target: &str,
        signal: &Value,
        dedup: &str,
    ) -> Result<Value, String> {
        if !self.supports_scoped_reply_grant() {
            return Err(
                "FORBIDDEN_TARGET_SCOPE: Hub does not support thread-scoped replies".into(),
            );
        }
        self.rpc(
            "js_publish",
            &json!({
                "subject": format!("cito.signal.{target}"),
                "data": signal,
                "msg_id": dedup,
                "scoped_reply": true,
            }),
        )
    }

    fn rpc_inner(&self, op: &str, params: &Value) -> Result<Value, RpcError> {
        let started = Instant::now();
        let result = self.rpc_until(op, params, started + Duration::from_secs(10), None)?;
        if op == "account_info" && result.is_object() {
            self.observe_scoped_reply_capability(
                started,
                result["supports_scoped_reply_grant"] == true,
            );
        }
        Ok(result)
    }
    fn rpc_until(
        &self,
        op: &str,
        params: &Value,
        until: Instant,
        directory_remaining: Option<&mut usize>,
    ) -> Result<Value, RpcError> {
        if self.closed.load(Ordering::SeqCst) {
            return Err("HUB_UNAVAILABLE: Hub disconnected".to_owned().into());
        }
        if let Some(local) = &self.local {
            let run = || local.rpc(op, params, Some(&self.identity));
            let result = if HubEngine::is_read_rpc(op, params) {
                run()
            } else {
                self.with_current(run)
            };
            let result = result.map_err(RpcError::from_legacy)?;
            if let Some(remaining) = directory_remaining {
                // Embedded RPC has no wire frame; retain its logical page budget.
                let page = serde_json::to_vec(&result).map_err(|error| error.to_string())?;
                charge_directory_page(remaining, page.len())?;
            }
            return Ok(result);
        }
        let bearer = {
            let credential = self
                .credentials
                .lock()
                .map_err(|_| "STATE_ERROR: Credentials lock poisoned".to_owned())?;
            self.admit_credentials(&credential)?;
            credential.bearer.clone()
        };
        let auth = authorization(bearer.as_deref()).map_err(|e| format!("INVALID_INPUT: {e}"))?;
        let url = crate::core::primitives::hub_endpoint_url(self.endpoint(), "/v1/rpc")
            .map_err(|e| self.disconnected(e))?;
        let mut headers = vec![
            ("Content-Type", "application/json"),
            ("X-Cito-User", string(&self.identity, "owner_user")),
        ];
        if let Some(value) = auth.as_deref() {
            headers.push(("Authorization", value));
        }
        let cancelled = || self.request_cancelled();
        let deadline = HttpDeadline {
            at: until.min(
                Instant::now() + Duration::from_secs(if url.scheme() == "http" { 10 } else { 5 }),
            ),
            connect_at: None,
            cancelled: Some(&cancelled),
        };
        let body = json!({"op":op,"params":params}).to_string();
        let response = exchange(
            &url,
            "POST",
            &headers,
            Some(body.as_bytes()),
            deadline,
            &self.tls,
            Some(&self.event_wait.0),
        )
        .map_err(|e| self.disconnected(e))?;
        let status = response.status;
        if matches!(status, 401 | 403) {
            if status == 401 {
                self.reject_request(bearer.as_deref(), false);
            }
            let bytes = response.read_body(RPC_BODY_LIMIT).unwrap_or_default();
            return self.parse_rpc_response(op, status, &bytes, &bearer);
        }
        deadline.check().map_err(|e| self.disconnected(e))?;
        let limit = directory_remaining
            .as_deref()
            .map_or(RPC_BODY_LIMIT, |remaining| {
                RPC_BODY_LIMIT.min(*remaining as u64)
            });
        let bytes = if status == 202 && url.scheme() == "http" {
            Vec::new()
        } else {
            response.read_body(limit).map_err(|e| {
                if limit < RPC_BODY_LIMIT && e.kind() == io::ErrorKind::FileTooLarge {
                    DIRECTORY_BUDGET_EXCEEDED.to_owned()
                } else {
                    self.disconnected(e)
                }
            })?
        };
        if let Some(remaining) = directory_remaining {
            charge_directory_page(remaining, bytes.len())?;
        }
        deadline.check().map_err(|e| self.disconnected(e))?;
        self.parse_rpc_response(op, status, &bytes, &bearer)
    }
    fn request_cancelled(&self) -> bool {
        crate::core::signals::shutdown_requested() || self.closed.load(Ordering::SeqCst)
    }
    fn disconnected(&self, error: impl std::fmt::Display) -> String {
        if let Ok(mut status) = self.rpc_status.lock() {
            self.set_rpc_status(&mut status, RpcStatus::Disconnected);
        }
        format!("HUB_UNAVAILABLE: {error}")
    }
    fn parse_rpc_response(
        &self,
        op: &str,
        status: u16,
        bytes: &[u8],
        bearer: &Option<String>,
    ) -> Result<Value, RpcError> {
        let mut response = serde_json::from_slice::<Value>(bytes).unwrap_or_default();
        let error = &response["error"];
        let detail = || {
            error["message"]
                .as_str()
                .or_else(|| response["message"].as_str())
                .unwrap_or("Hub rejected request")
        };
        // Use the request's captured bearer, not the credential installed when
        // the reply arrives. Legacy diagnostics may embed another JSON layer.
        let mut secrets = Vec::new();
        let escaped;
        if let Some(secret) = bearer.as_deref().filter(|secret| !secret.is_empty()) {
            if secret.contains(['"', '\\']) {
                escaped = Value::String(secret.to_owned()).to_string();
                secrets.push(&escaped[1..escaped.len() - 1]);
            }
            secrets.push(secret);
        }
        let diagnostic = |code: &str, detail: &str| {
            let mut message = detail
                .strip_prefix(code)
                .and_then(|suffix| suffix.strip_prefix(':'))
                .map_or(detail, str::trim_start)
                .to_owned();
            redact_credential(&mut message, &secrets);
            let mut code = code.to_owned();
            if ErrorCode::from_wire(&code).is_none() {
                redact_credential(&mut code, &secrets);
            }
            hub_error(&code, &message)
        };
        // A rejected request cannot become an outage or a revision conflict via its body.
        if status == 401 {
            let (_, message) = super::http_boundary::coded_error(detail());
            return Err(diagnostic(ErrorCode::Unauthorized.wire(), message.trim_start()).into());
        }
        let wire_code = error["code"].as_str();
        let code = wire_code.and_then(ErrorCode::from_wire);
        let success = status == 200 && response["ok"] == true && error.is_null();
        let valid_error = response.get("ok").is_none_or(|ok| ok == false)
            && response["result"].is_null()
            && (wire_code.is_some() || error["message"].is_string());
        let role_denial = self.config["authMode"] == "oidc" && oidc_role_denied(status, error);
        if role_denial {
            self.reject_request(bearer.as_deref(), true);
        } else if let Ok(mut state) = self.rpc_status.lock() {
            let connected = status < 500
                && code != Some(ErrorCode::AuthUnavailable)
                && ((success && response.get("result").is_some()) || valid_error);
            self.set_rpc_status(
                &mut state,
                if connected {
                    RpcStatus::Connected
                } else {
                    RpcStatus::Disconnected
                },
            );
        }
        if success {
            let mut result = response
                .as_object_mut()
                .and_then(|fields| fields.remove("result"))
                .ok_or_else(|| "HUB_UNAVAILABLE: Missing Hub RPC result".to_owned())?;
            redact_rpc_diagnostics(op, &mut result, &secrets);
            self.accept_static_token(bearer);
            return Ok(result);
        }
        if status == 200 && !valid_error {
            if response["ok"] == false && error.is_null() && response["result"].is_null() {
                return Err(diagnostic(ErrorCode::HubUnavailable.wire(), detail()).into());
            }
            return Err("HUB_UNAVAILABLE: Invalid Hub RPC envelope"
                .to_owned()
                .into());
        }
        // Do not let an outage claim a business outcome such as a settled CAS conflict.
        let code_for_status = match status {
            403 if code.is_none_or(|code| code.status() != 403) => ErrorCode::Forbidden.wire(),
            500..=599 => code
                .filter(|code| code.status() >= 500 || *code == ErrorCode::HubUnavailable)
                .unwrap_or(ErrorCode::HubUnavailable)
                .wire(),
            200 => wire_code.unwrap_or(ErrorCode::HubUnavailable.wire()),
            _ => wire_code.unwrap_or(ErrorCode::InvalidInput.wire()),
        };
        let message = diagnostic(code_for_status, detail());
        let snapshot = if matches!(status, 200 | 409)
            && valid_error
            && code == Some(ErrorCode::ControlRevisionConflict)
        {
            error["snapshot"]
                .as_object()
                .map(|_| error["snapshot"].clone())
                .or_else(|| legacy_hub_error(&hub_error(code_for_status, detail())).1)
        } else {
            None
        };
        Err(RpcError { message, snapshot })
    }
    fn set_rpc_status(&self, current: &mut RpcStatus, next: RpcStatus) {
        match (*current, next) {
            (RpcStatus::Idle | RpcStatus::Connected, RpcStatus::Disconnected) => {
                self.channel_connection_revision
                    .fetch_add(1, Ordering::Release);
                crate::core::signals::wake_daemon();
            }
            (RpcStatus::Disconnected, RpcStatus::Connected) => {
                self.reconnect_revision.fetch_add(1, Ordering::Release);
                crate::core::signals::wake_daemon();
            }
            _ => {}
        }
        *current = next;
    }

    fn reject_request(&self, bearer: Option<&str>, role_denied: bool) {
        // An old in-flight request must not reject a newly verified credential.
        let changed = self.credentials.lock().is_ok_and(|mut credential| {
            if credential.bearer.as_deref() != bearer {
                return false;
            }
            let changed = match bearer {
                Some(token) => credential.reject_token(token, role_denied),
                None if matches!(credential.rejection, Some(RequestRejection::Anonymous)) => false,
                None => {
                    credential.rejection = Some(RequestRejection::Anonymous);
                    true
                }
            };
            if changed {
                self.credential_revision.fetch_add(1, Ordering::Release);
            }
            changed
        });
        if changed {
            self.mutation();
        }
    }
    fn accept_static_token(&self, bearer: &Option<String>) {
        if self.config["authMode"] == "oidc" {
            return;
        }
        let cleared = self.credentials.lock().is_ok_and(|mut credential| {
            credential.bearer == *bearer && credential.rejection.take().is_some()
        });
        if cleared {
            self.mutation();
        }
    }
    pub fn has_bearer(&self) -> bool {
        self.credentials
            .lock()
            .is_ok_and(|credential| credential.bearer.is_some())
    }
    pub fn expires_at(&self) -> u64 {
        self.credentials
            .lock()
            .map(|credential| credential.expires_at)
            .unwrap_or(0)
    }
    pub(super) fn rejection(&self) -> Option<CredentialRejection> {
        self.credentials
            .lock()
            .ok()
            .and_then(|credential| credential.rejected_token().cloned())
    }
    #[cfg(test)]
    pub(crate) fn bearer(&self) -> Option<String> {
        self.credentials
            .lock()
            .ok()
            .and_then(|credential| credential.bearer.clone())
    }
    pub fn set_credentials(&self, bearer: Option<String>, expires_at: u64) {
        if let Ok(mut credential) = self.credentials.lock() {
            if credential.bearer != bearer {
                if self.credential_state(&credential) != HubAuthState::Valid || bearer.is_none() {
                    self.credential_revision.fetch_add(1, Ordering::Release);
                }
                credential.rejection = None;
            }
            credential.bearer = bearer;
            credential.expires_at = expires_at;
        }
    }
    pub(super) fn clear_credentials(
        &self,
        rejection: Option<CredentialRejection>,
    ) -> Result<(), String> {
        let mut credential = self
            .credentials
            .lock()
            .map_err(|_| "STATE_ERROR: Credentials lock poisoned")?;
        self.credential_revision.fetch_add(1, Ordering::Release);
        credential.bearer = None;
        credential.expires_at = 0;
        credential.rejection = rejection.map(RequestRejection::Token);
        Ok(())
    }
    /// Preserve the authority-owned observations and running stream on renewal.
    pub fn inherit_authority(&mut self, old: &Self) {
        let staged = self
            .credentials
            .lock()
            .map(|credential| (credential.bearer.clone(), credential.expires_at))
            .unwrap_or((None, 0));
        self.authority_id = old.authority_id.clone();
        self.binding_url = old.binding_url.clone();
        self.directory_cache = old.directory_cache.clone();
        self.observation_sequence = old.observation_sequence.clone();
        self.inbox_observations = old.inbox_observations.clone();
        self.directory_revision = old.directory_revision.clone();
        self.directory_updates = old.directory_updates.clone();
        self.server_clock = old.server_clock.clone();
        self.rpc_status = old.rpc_status.clone();
        self.scoped_reply_capability = old.scoped_reply_capability.clone();
        self.stream_live = old.stream_live.clone();
        self.reconnect_revision = old.reconnect_revision.clone();
        self.channel_connection_revision = old.channel_connection_revision.clone();
        self.credential_revision = old.credential_revision.clone();
        self.event_revision = old.event_revision.clone();
        self.management = old.management.clone();
        self.event_wait = old.event_wait.clone();
        self.event_wake = old.event_wake.clone();
        self.directory_observed_at = old.directory_observed_at.clone();
        self.human_observed_at = old.human_observed_at.clone();
        self.closed = old.closed.clone();
        self.commit_gate = old.commit_gate.clone();
        let policy = self.route_trust();
        self.route_trusted = old.route_trusted.clone();
        self.set_route_trust(policy);
        self.credentials = old.credentials.clone();
        self.set_credentials(staged.0, staged.1);
        let _guard = self.event_wait.0.lock().unwrap_or_else(|e| e.into_inner());
        self.event_wait.1.notify_all();
    }
    fn observation_recent(&self, now: Instant) -> bool {
        self.directory_observed_at.lock().is_ok_and(|at| {
            // A local Hub is reachable immediately, but absence is not evidence
            // until a complete directory snapshot has been observed.
            at.is_some_and(|at| {
                self.local.is_some() || now.duration_since(at) < Duration::from_secs(60)
            })
        })
    }
    pub(super) fn human_observation_current(&self, now: Instant) -> bool {
        self.auth_valid()
            && (self.local.is_some()
                || self.human_observed_at.lock().is_ok_and(|at| {
                    at.is_some_and(|at| now.duration_since(at) < Duration::from_secs(60))
                }))
    }
    pub(super) fn can_schedule_rpc(&self) -> bool {
        self.rpc_admission().is_ok()
    }

    pub(super) fn rpc_admission(&self) -> Result<(), String> {
        if self.local.is_some() {
            return Ok(());
        }
        let credential = self
            .credentials
            .lock()
            .map_err(|_| "STATE_ERROR: Credentials lock poisoned")?;
        self.admit_credentials(&credential)
    }

    fn admit_credentials(&self, credential: &ActiveCredential) -> Result<(), String> {
        match self.credential_state(credential) {
            HubAuthState::MissingToken => {
                Err("UNAUTHORIZED: Check the Hub access token in Settings → Hubs & Network".into())
            }
            HubAuthState::OidcRoleForbidden => Err(format!("FORBIDDEN: {OIDC_ROLE_DENIAL}")),
            HubAuthState::OidcSignInRequired => {
                Err("UNAUTHORIZED: Sign in to this Hub in Cito".into())
            }
            // Static and anonymous access can recover through validated server success.
            HubAuthState::Valid | HubAuthState::TokenRejected | HubAuthState::AnonymousRejected => {
                Ok(())
            }
        }
    }
    fn credential_state(&self, credential: &ActiveCredential) -> HubAuthState {
        if credential.rejected_token().is_some_and(|r| r.role_denied) {
            HubAuthState::OidcRoleForbidden
        } else if self.config["authMode"] == "token" && credential.bearer.is_none() {
            HubAuthState::MissingToken
        } else if self.config["authMode"] == "oidc"
            && (credential.bearer.is_none()
                || credential.rejection.is_some()
                || credential.expires_at <= crate::support::now_ms() / 1000)
        {
            HubAuthState::OidcSignInRequired
        } else if credential.rejection.is_none() {
            HubAuthState::Valid
        } else if credential.bearer.is_some() {
            HubAuthState::TokenRejected
        } else {
            HubAuthState::AnonymousRejected
        }
    }
    fn auth_state(&self) -> HubAuthState {
        if self.local.is_some() {
            return HubAuthState::Valid;
        }
        match self.credentials.lock() {
            Ok(credential) => self.credential_state(&credential),
            Err(_) => match self.config["authMode"].as_str() {
                Some("oidc") => HubAuthState::OidcSignInRequired,
                Some("token") => HubAuthState::TokenRejected,
                _ => HubAuthState::AnonymousRejected,
            },
        }
    }
    pub(super) fn auth_valid(&self) -> bool {
        self.auth_state() == HubAuthState::Valid
    }
    pub fn capabilities(&self) -> Value {
        self.capability_state().into_json()
    }
    pub(super) fn capability_state(&self) -> HubCapabilities {
        self.capabilities_at(Instant::now())
    }
    pub(super) fn carry_rpc_observation(&mut self, old: &Self) {
        // Copy rather than share: a cancelled old request cannot change the new slot.
        self.rpc_status = Arc::new(Mutex::new(old.rpc_observation()));
    }
    fn rpc_observation(&self) -> RpcStatus {
        self.rpc_status
            .lock()
            .map(|status| *status)
            .unwrap_or(RpcStatus::Disconnected)
    }
    fn capabilities_at(&self, now: Instant) -> HubCapabilities {
        let auth = self.auth_state();
        HubCapabilities {
            auth,
            rpc_status: self.rpc_observation(),
            sse_live: self.stream_live.load(Ordering::SeqCst),
            observation_current: auth == HubAuthState::Valid && self.observation_recent(now),
            supports_scoped_reply_grant: self.supports_scoped_reply_grant(),
        }
    }
    pub fn connection_status(&self) -> String {
        self.capability_state().status().into()
    }
    pub fn cached_directory(&self) -> Vec<Value> {
        self.directory_observation().1
    }

    pub(super) fn directory_observation(&self) -> (u64, Vec<Value>) {
        self.directory_cache
            .lock()
            .map(|cache| {
                let (sequence, rows) = &*cache;
                let mut rows = rows.clone();
                if let Ok(clock) = self.server_clock.lock() {
                    if let Some((now, observed)) = *clock {
                        for row in &mut rows {
                            row["server_now_ms"] = json!(now.saturating_add(
                                observed.elapsed().as_millis().min(u64::MAX as u128) as u64
                            ));
                        }
                    }
                }
                (*sequence, rows)
            })
            .unwrap_or_default()
    }

    /// Authority-local observation order, never a clock comparison across Hubs.
    pub(super) fn observe_channels(&self) -> Result<Value, String> {
        let _update = self
            .directory_updates
            .lock()
            .map_err(|_| "STATE_ERROR: Directory update lock poisoned")?;
        let credential_revision = self.credential_revision.load(Ordering::Acquire);
        let result = self.rpc("human_channels_list", &json!({}))?;
        let rows = result["channels"]
            .as_array()
            .filter(|items| items.iter().all(Value::is_object))
            .ok_or("INVALID_INPUT: Channel inventory must contain an array of objects")?;
        let paused = rows.iter().find_map(|row| row["inbox_paused"].as_bool());
        if let Some(paused) = paused.filter(|_| result["status"] != "error" && self.auth_valid()) {
            let mut policy = self.inbox_observations.lock().map_err(|e| e.to_string())?;
            if policy.credential_revision != credential_revision {
                *policy = InboxObservations {
                    credential_revision,
                    ..Default::default()
                };
            }
            if paused {
                policy.paused = self.next_observation();
            } else {
                policy.resumed = self.next_observation();
            }
        }
        Ok(result)
    }

    pub(super) fn inbox_override(&self, directory: u64, prior: Option<bool>) -> Option<bool> {
        let policy = self.inbox_observations.lock().ok()?;
        if !self.auth_valid()
            || policy.credential_revision != self.credential_revision.load(Ordering::Acquire)
        {
            return None;
        }
        let contradicted = (policy.paused > directory && prior != Some(true))
            || (policy.resumed > directory && prior != Some(false));
        contradicted.then_some(policy.paused > policy.resumed)
    }

    fn next_observation(&self) -> u64 {
        self.observation_sequence.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub(super) fn channel_authority_revision(&self) -> (u64, u64) {
        (
            self.channel_connection_revision.load(Ordering::Acquire),
            self.credential_revision.load(Ordering::Acquire),
        )
    }

    pub(super) fn channel_rpc_current(&self) -> bool {
        !self.closed.load(Ordering::Acquire)
            && self.auth_valid()
            && matches!(self.rpc_observation(), RpcStatus::Connected)
    }

    pub fn server_now(&self) -> u64 {
        self.server_clock
            .lock()
            .ok()
            .and_then(|clock| *clock)
            .map(|(now, observed)| {
                now.saturating_add(observed.elapsed().as_millis().min(u64::MAX as u128) as u64)
            })
            .unwrap_or(0)
    }
    fn observe_server_clock(&self, response: &Value) {
        if let Some(now) = response["server_now_ms"].as_u64() {
            if let Ok(mut clock) = self.server_clock.lock() {
                let previous = clock
                    .map(|(time, observed)| {
                        time.saturating_add(
                            observed.elapsed().as_millis().min(u64::MAX as u128) as u64
                        )
                    })
                    .unwrap_or(0);
                *clock = Some((now.max(previous), Instant::now()));
            }
        }
    }
    pub fn directory_revision(&self) -> u64 {
        self.directory_revision.load(Ordering::Acquire)
    }
    pub(super) fn reconnect_revision(&self) -> u64 {
        self.reconnect_revision.load(Ordering::Acquire)
    }
    pub fn event_revision(&self) -> u64 {
        self.event_revision.load(Ordering::Acquire)
    }
    fn mutation(&self) {
        {
            let _guard = self.event_wait.0.lock().unwrap_or_else(|e| e.into_inner());
            self.event_revision.fetch_add(1, Ordering::Release);
            self.event_wait.1.notify_all();
        }
        crate::core::signals::wake_daemon();
    }
    pub fn wait_for_event(&self, revision: u64, deadline: Instant) {
        let guard = self.event_wait.0.lock().unwrap_or_else(|e| e.into_inner());
        let _ = self
            .event_wait
            .1
            .wait_timeout_while(
                guard,
                deadline.saturating_duration_since(Instant::now()),
                |_| self.event_revision() == revision && !self.closed.load(Ordering::SeqCst),
            )
            .unwrap_or_else(|e| e.into_inner());
    }
    pub fn close(&self) {
        if let Ok(_guard) = self.event_wait.0.lock() {
            self.closed.store(true, Ordering::SeqCst);
            self.event_wait.1.notify_all();
            if let Ok(wake) = self.event_wake.lock() {
                if let Some(wake) = &*wake {
                    wake.notify();
                }
            }
        }
    }
    fn open_events<'a>(
        &'a self,
        url: &url::Url,
        bearer: Option<&str>,
        tls: &Arc<rustls::ClientConfig>,
        cancelled: &'a dyn Fn() -> bool,
        idle_timeout: Duration,
    ) -> io::Result<HttpResponse<Box<dyn HttpIo + 'a>>> {
        let auth = authorization(bearer)?;
        let mut headers = vec![
            ("Accept", "text/event-stream"),
            ("X-Cito-User", string(&self.identity, "owner_user")),
        ];
        if let Some(value) = auth.as_deref() {
            headers.push(("Authorization", value));
        }
        let deadline = HttpDeadline {
            at: Instant::now() + Duration::from_secs(5),
            connect_at: None,
            cancelled: Some(cancelled),
        };
        let mut response = exchange(
            url,
            "GET",
            &headers,
            None,
            deadline,
            tls,
            Some(&self.event_wait.0),
        )?;
        if response.status == 200 {
            deadline.check()?;
            let mut wake = self
                .event_wake
                .lock()
                .map_err(|_| io::Error::other("Event wake lock poisoned"))?;
            if wake.is_none() {
                *wake = Some(Arc::new(
                    crate::support::WakePipe::new().map_err(io::Error::other)?,
                ));
            }
            response.start_event_stream(wake.as_ref().unwrap().clone(), idle_timeout)?;
        }
        Ok(response)
    }
    pub fn start_events(&self) -> Option<thread::JoinHandle<()>> {
        self.start_events_with(Duration::from_secs(90), self.tls.clone())
    }
    fn start_events_with(
        &self,
        idle_timeout: Duration,
        tls: Arc<rustls::ClientConfig>,
    ) -> Option<thread::JoinHandle<()>> {
        if let Some(local) = &self.local {
            let mut subscription = local.subscribe(Some(self.identity.clone())).ok()?;
            let client = self.clone();
            return thread::Builder::new()
                .name("cito-local-events".into())
                .spawn(move || {
                    *client.event_wake.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(subscription.wake.clone());
                    client.stream_live.store(true, Ordering::SeqCst);
                    while !client.closed.load(Ordering::SeqCst) {
                        let mut fds = [libc::pollfd {
                            fd: subscription.wake.read_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        }];
                        let _ = crate::support::poll_until(&mut fds, None);
                        subscription.wake.drain();
                        let mut changed = false;
                        let disconnected = loop {
                            match subscription.try_recv() {
                                Ok(_) => changed = true,
                                Err(std::sync::mpsc::TryRecvError::Empty) => break false,
                                Err(std::sync::mpsc::TryRecvError::Disconnected) => break true,
                            }
                        };
                        if changed {
                            client.mutation();
                        }
                        if disconnected && !client.closed.load(Ordering::SeqCst) {
                            let Some(local) = &client.local else {
                                client.mutation();
                                break;
                            };
                            let Ok(next) = local.subscribe(Some(client.identity.clone())) else {
                                client.mutation();
                                break;
                            };
                            client
                                .channel_connection_revision
                                .fetch_add(1, Ordering::Release);
                            subscription = next;
                            if let Ok(mut wake) = client.event_wake.lock() {
                                *wake = Some(subscription.wake.clone());
                                if client.closed.load(Ordering::SeqCst) {
                                    subscription.wake.notify();
                                }
                            }
                            client.mutation();
                        }
                    }
                    client.stream_live.store(false, Ordering::SeqCst);
                    client
                        .event_wake
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take();
                })
                .map_err(|e| eprintln!("Cannot start local event worker: {e}"))
                .ok();
        }
        let url = crate::core::primitives::hub_endpoint_url(self.endpoint(), "/v1/events").ok()?;
        let client = self.clone();
        thread::Builder::new()
            .name("cito-remote-events".into())
            .spawn(move || {
                let mut backoff = crate::support::RetryBackoff::default();
                let mut reconnect = false;
                let cancelled = || client.request_cancelled();
                while !client.request_cancelled() {
                    let bearer = {
                        let guard = client
                            .event_wait
                            .0
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        let _guard = client
                            .event_wait
                            .1
                            .wait_while(guard, |_| {
                                !cancelled()
                                    && client.credentials.lock().is_ok_and(|credential| {
                                        client.admit_credentials(&credential).is_err()
                                    })
                            })
                            .unwrap_or_else(|e| e.into_inner());
                        if cancelled() {
                            break;
                        }
                        let Ok(credential) = client.credentials.lock() else {
                            break;
                        };
                        if client.admit_credentials(&credential).is_err() {
                            continue;
                        }
                        credential.bearer.clone()
                    };
                    let response =
                        client.open_events(&url, bearer.as_deref(), &tls, &cancelled, idle_timeout);
                    let status = response.as_ref().ok().map(|response| response.status);
                    if status == Some(401) {
                        client.reject_request(bearer.as_deref(), false);
                    }
                    let body = match response {
                        Ok(response) if response.status == 200 => Some(response.body),
                        Ok(response)
                            if response.status == 403 && client.config["authMode"] == "oidc" =>
                        {
                            if response
                                .read_body(64 * 1024)
                                .ok()
                                .and_then(|body| serde_json::from_slice::<Value>(&body).ok())
                                .is_some_and(|value| oidc_role_denied(403, &value["error"]))
                            {
                                client.reject_request(bearer.as_deref(), true);
                                reconnect = true;
                                continue;
                            }
                            None
                        }
                        _ => None,
                    };
                    if let Some(body) = body {
                        client.stream_live.store(true, Ordering::SeqCst);
                        client.accept_static_token(&bearer);
                        if reconnect {
                            client.reconnect_revision.fetch_add(1, Ordering::Release);
                            client
                                .channel_connection_revision
                                .fetch_add(1, Ordering::Release);
                        }
                        // The stream does not replay notifications from before subscription.
                        client.mutation();
                        let mut reader = BufReader::new(body);
                        let connected = Instant::now();
                        let mut last_input = connected;
                        // Hints are payload-agnostic. Track the field name and frame
                        // boundary without retaining large or unterminated payloads.
                        let mut prefix = Vec::with_capacity(5);
                        let mut has_data = false;
                        let mut after_cr = false;
                        while !client.closed.load(Ordering::SeqCst)
                            && last_input.elapsed() < idle_timeout
                        {
                            let bytes = match reader.fill_buf() {
                                Ok([]) => break,
                                Ok(bytes) => bytes,
                                Err(e)
                                    if matches!(
                                        e.kind(),
                                        io::ErrorKind::TimedOut
                                            | io::ErrorKind::WouldBlock
                                            | io::ErrorKind::Interrupted
                                    ) =>
                                {
                                    continue
                                }
                                Err(_) => break,
                            };
                            last_input = Instant::now();
                            if std::mem::take(&mut after_cr) && bytes[0] == b'\n' {
                                reader.consume(1);
                                continue;
                            }
                            let newline = bytes.iter().position(|b| matches!(b, b'\n' | b'\r'));
                            let line = newline.unwrap_or(bytes.len());
                            prefix.extend_from_slice(&bytes[..line.min(5 - prefix.len())]);
                            after_cr = newline.is_some_and(|i| bytes[i] == b'\r');
                            reader.consume(line + usize::from(newline.is_some()));
                            if newline.is_some() {
                                let event = if prefix.is_empty() {
                                    std::mem::take(&mut has_data)
                                } else {
                                    has_data |= prefix == b"data:" || prefix == b"data";
                                    false
                                };
                                if event || connected.elapsed() >= Duration::from_secs(30) {
                                    backoff.reset();
                                }
                                if event {
                                    client.mutation();
                                }
                                prefix.clear();
                            }
                        }
                    }
                    client.stream_live.store(false, Ordering::SeqCst);
                    reconnect = true;
                    if status == Some(401) {
                        let guard = client
                            .event_wait
                            .0
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        let _guard = client
                            .event_wait
                            .1
                            .wait_while(guard, |_| {
                                !client.closed.load(Ordering::SeqCst)
                                    && client.credentials.lock().is_ok_and(|credential| {
                                        credential.bearer == bearer
                                            && credential.rejection.is_some()
                                    })
                            })
                            .unwrap_or_else(|e| e.into_inner());
                        continue;
                    }
                    if client.closed.load(Ordering::SeqCst) {
                        break;
                    }
                    if let Ok(guard) = client.event_wait.0.lock() {
                        let _ =
                            client
                                .event_wait
                                .1
                                .wait_timeout_while(guard, backoff.failed(), |_| {
                                    !client.closed.load(Ordering::SeqCst)
                                });
                    }
                }
            })
            .map_err(|e| eprintln!("Cannot start remote event worker: {e}"))
            .ok()
    }
    pub fn human_request(&self, op: &str, params: &Value) -> Result<Value, String> {
        let _update = self
            .directory_updates
            .lock()
            .map_err(|_| "STATE_ERROR: Directory update lock poisoned")?;
        let result = match self.rpc_inner(op, params) {
            Ok(value) => value,
            Err(error) => {
                if let Some(state) = error.snapshot {
                    self.cache_human(&state);
                }
                return Err(error.message);
            }
        };
        if !result["record"].is_object() || !result["record"]["listener_id"].is_string() {
            return Err("HUB_UNAVAILABLE: Invalid Human response".into());
        }
        self.cache_human(&result);
        Ok(result)
    }
    fn cache_human(&self, result: &Value) {
        if !result["record"]["listener_id"].is_string() {
            return;
        }
        self.observe_server_clock(result);
        if let Ok(mut observed) = self.human_observed_at.lock() {
            *observed = Some(Instant::now());
        }
        if result["record"].is_object() {
            let mut record = result["record"].clone();
            if let Some(fields) = record.as_object_mut() {
                fields.remove("server_now_ms");
            }
            if let Ok(mut cache) = self.directory_cache.lock() {
                cache.0 = self.next_observation();
                let id = string(&record, "listener_id");
                let changed = match cache
                    .1
                    .binary_search_by(|row| string(row, "listener_id").cmp(id))
                {
                    Ok(index) => {
                        let changed = !same_directory_content(&cache.1[index], &record);
                        cache.1[index] = record;
                        changed
                    }
                    Err(index) => {
                        cache.1.insert(index, record);
                        true
                    }
                };
                if changed {
                    self.directory_revision.fetch_add(1, Ordering::Release);
                }
            }
        }
    }
    pub(super) fn sent_sequence(&self, signal_id: &str) -> Result<Option<u64>, String> {
        let row = match self.rpc("sent_receipt", &json!({"signal_id":signal_id})) {
            Ok(row) if !row.is_null() => row,
            Ok(_) => return Ok(None),
            // Older Hubs reject this operation. With no proof of publication,
            // use ordinary target admission and idempotent publish on the same Hub.
            Err(e) if legacy_hub_error(&e).0 == ErrorCode::InvalidInput => return Ok(None),
            Err(e) => return Err(e),
        };
        row["seq"]
            .as_i64()
            .filter(|&n| n > 0 && row["signal_id"] == signal_id)
            .map(|n| Some(n as u64))
            .ok_or_else(|| "HUB_UNAVAILABLE: Invalid sent receipt".into())
    }
    pub fn kv_get(&self, id: &str) -> Result<Option<(Value, u64)>, String> {
        let value = self.rpc("kv_get", &json!({"key":id}))?;
        self.observe_server_clock(&value);
        if value.is_null() {
            return Ok(None);
        }
        if value["forbidden_scope"] == true {
            return Err("FORBIDDEN_TARGET_SCOPE: Target is private".into());
        }
        let bytes = STANDARD
            .decode(string(&value, "value_b64"))
            .map_err(|e| e.to_string())?;
        let record: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        Ok(Some((record, value["revision"].as_u64().unwrap_or(0))))
    }
    pub(super) fn submit_control(
        &self,
        command: &super::ControlCommand,
        key: &str,
        expected_revision: Option<i64>,
        expected_stop: Option<&Value>,
    ) -> Result<super::SettlementStatus, String> {
        let mut params = json!({"command":command,"idempotency_key":key});
        if let Some(review) = expected_stop {
            params["expected_stop"] = review.clone();
        }
        if let Some(expected) = expected_revision {
            params["expected_revision"] = json!(expected);
        }
        let op = match command {
            super::ControlCommand::Node(_) => "node_control",
            super::ControlCommand::Device(_) => "host_control",
        };
        serde_json::from_value(self.rpc(op, &params)?)
            .map_err(|_| "HUB_UNAVAILABLE: Invalid control settlement".into())
    }

    pub(super) fn management_unsupported(error: &str, op: &str) -> bool {
        error == format!("INVALID_INPUT: Unknown hub RPC op: {op}")
    }

    fn device_name_fields(row: &Value, inventory: bool) -> Result<Value, String> {
        let mut names = json!({"supports_device_rename":true});
        for key in [
            "host_name",
            "custom_host_name",
            "reported_host_name",
            "reported_display_host_name",
        ] {
            names[key] = match row.get(key) {
                Some(value)
                    if value.is_string()
                        || ((!inventory || key != "host_name") && value.is_null()) =>
                {
                    value.clone()
                }
                _ => return Err("HUB_UNAVAILABLE: Invalid device name response".into()),
            };
        }
        Ok(names)
    }

    pub(super) fn set_device_host_name(
        &self,
        host_id: &str,
        host_name: &Value,
    ) -> Result<Value, String> {
        let op = "device_set_host_name";
        match self.rpc(op, &json!({"host_id":host_id,"host_name":host_name})) {
            Err(error) if Self::management_unsupported(&error, op) => {
                Err("UNSUPPORTED: Upgrade the Hub to rename devices".into())
            }
            Ok(row) if row["host_id"] == host_id && row["supports_device_rename"] == true => {
                let mut names = Self::device_name_fields(&row, false)?;
                // Publish the committed view directly, even if the follow-up
                // Directory refresh cannot reach the Hub.
                let mut cache = self.management.lock().unwrap_or_else(|e| e.into_inner());
                if cache.device_names.get(host_id) != Some(&names) {
                    cache.device_names.insert(host_id.to_owned(), names.clone());
                    cache.projection_revision = cache.projection_revision.wrapping_add(1);
                }
                names["host_id"] = json!(host_id);
                Ok(names)
            }
            Ok(_) => Err("HUB_UNAVAILABLE: Invalid device name response".into()),
            Err(error) => Err(error),
        }
    }

    // Call under the slot's registration lock, alongside device renames, so a
    // pre-rename observation cannot be installed after a rename receipt.
    pub(super) fn refresh_device_names(&self) -> Result<(), String> {
        let op = "agent_inventory";
        let inventory = match self.rpc(op, &json!({})) {
            Err(error) if Self::management_unsupported(&error, op) => return Ok(()),
            result => result?,
        };
        let mut devices = std::collections::BTreeMap::new();
        for row in inventory["devices"]
            .as_array()
            .ok_or("HUB_UNAVAILABLE: Invalid device inventory")?
        {
            // Older inventories do not carry naming capability. Their Fleet
            // and remote-management projections remain the fallback.
            if row["supports_device_rename"] != true {
                continue;
            }
            let host = row["host_id"]
                .as_str()
                .filter(|id| !id.is_empty() && *id != "hub")
                .ok_or("HUB_UNAVAILABLE: Invalid device ID in inventory")?;
            devices.insert(host.to_owned(), Self::device_name_fields(row, true)?);
        }
        self.check_current()?;
        let mut cache = self.management.lock().unwrap_or_else(|e| e.into_inner());
        if cache.device_names != devices {
            cache.device_names = devices;
            cache.projection_revision = cache.projection_revision.wrapping_add(1);
        }
        Ok(())
    }

    pub(super) fn attachment_control(
        &self,
        host_id: &str,
        harness: &str,
        session_id: &str,
    ) -> Result<Option<Value>, String> {
        let op = "attachment_control_get";
        match self.rpc(
            op,
            &json!({"host_id":host_id,"harness":harness,"session_id":session_id}),
        ) {
            Ok(value)
                if value.is_null()
                    || (value["revision"].as_i64().is_some()
                        && (value["stop_revision"].is_null()
                            || value["stop_revision"].as_i64().is_some())
                        && (value["listen_mode"].is_null()
                            || matches!(
                                value["listen_mode"].as_str(),
                                Some("auto" | "manual")
                            ))) =>
            {
                Ok(Some(value))
            }
            Ok(_) => Err("HUB_UNAVAILABLE: Invalid attachment control response".into()),
            Err(error) if Self::management_unsupported(&error, op) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn kv_save(&self, id: &str, value: &Value, revision: Option<u64>) -> Result<Value, String> {
        self.save_registration(id, value, revision, None)
    }

    pub(super) fn save_registration(
        &self,
        id: &str,
        value: &Value,
        revision: Option<u64>,
        fence: Option<&super::management::ExplicitListenFence>,
    ) -> Result<Value, String> {
        let mut value = value.clone();
        if let Some(fields) = value.as_object_mut() {
            fields.remove("server_now_ms");
            fields.remove("directory_kv_revision");
        }
        let data = STANDARD.encode(serde_json::to_vec(&value).map_err(|e| e.to_string())?);
        let mut params = json!({"key":id,"data_b64":data,"revision":revision.unwrap_or(0)});
        let op = if let Some(fence) = fence {
            params["host_id"] = json!(fence.host_id);
            params["expected_stop_revision"] = json!(fence.expected_stop_revision);
            "attachment_listen_explicit"
        } else if revision.is_some() {
            "kv_update"
        } else {
            "kv_create"
        };
        self.rpc(op, &params)
    }
    pub fn directory(&self) -> Result<Vec<Value>, String> {
        let _update = self
            .directory_updates
            .lock()
            .map_err(|_| "STATE_ERROR: Directory update lock poisoned")?;
        let mut cursor: Option<String> = None;
        let mut rows = Vec::new();
        // Charge the entire wire page, including ignored KV records and advancing empty pages.
        let mut remaining = 32 * 1024 * 1024usize;
        let mut pages = 0;
        let mut records = 32_768usize;
        let until = Instant::now() + Duration::from_secs(30);
        let exhausted = DIRECTORY_BUDGET_EXCEEDED;
        let server_now = loop {
            if pages >= 128 || Instant::now() >= until {
                return Err(exhausted.into());
            }
            let raw = self
                .rpc_until(
                    "kv_snapshot",
                    &json!({"after_key":cursor}),
                    until,
                    Some(&mut remaining),
                )
                .map_err(|error| error.message)?;
            pages += 1;
            if !raw["next_cursor"].is_null() && !raw["next_cursor"].is_string() {
                return Err("HUB_UNAVAILABLE: Invalid snapshot cursor".into());
            }
            let items = raw
                .as_array()
                .or_else(|| raw["entries"].as_array())
                .ok_or("HUB_UNAVAILABLE: Missing directory entries")?;
            records = records.checked_sub(items.len()).ok_or(exhausted)?;
            for item in items {
                if let Some(id) = item["listener_id"].as_str() {
                    if !id.is_empty() {
                        rows.push(item.clone());
                    }
                    continue;
                }
                if raw.is_array() && item.get("value_b64").is_none() {
                    continue;
                }
                let data = STANDARD
                    .decode(
                        item["value_b64"]
                            .as_str()
                            .ok_or("HUB_UNAVAILABLE: Missing directory record")?,
                    )
                    .map_err(|e| e.to_string())?;
                // KV also carries arbitrary bytes and non-registration JSON.
                if let Ok(mut row) = serde_json::from_slice::<Value>(&data) {
                    if row["listener_id"].as_str().is_some_and(|id| !id.is_empty()) {
                        // The revision belongs to the KV envelope, never its payload.
                        if let Some(revision) = item["revision"].as_u64() {
                            row["directory_kv_revision"] = json!(revision);
                        } else if let Some(fields) = row.as_object_mut() {
                            fields.remove("directory_kv_revision");
                        }
                        rows.push(row);
                    }
                }
            }
            let next = raw["next_cursor"].as_str().map(str::to_owned);
            if next.is_some() && next <= cursor {
                return Err("HUB_UNAVAILABLE: Snapshot cursor did not advance".into());
            }
            cursor = next;
            if cursor.is_none() {
                self.observe_server_clock(&raw);
                break raw["server_now_ms"].as_u64();
            }
        };
        if server_now.is_some() {
            for fields in rows.iter_mut().filter_map(Value::as_object_mut) {
                fields.remove("server_now_ms");
            }
        }
        rows.sort_by(|a, b| string(a, "listener_id").cmp(string(b, "listener_id")));
        if let Ok(mut cache) = self.directory_cache.lock() {
            cache.0 = self.next_observation();
            if cache.1.len() != rows.len()
                || !cache
                    .1
                    .iter()
                    .zip(&rows)
                    .all(|(a, b)| same_directory_content(a, b))
            {
                self.directory_revision.fetch_add(1, Ordering::Release);
            }
            // Even a timestamp-only renewal changes lease and write fences.
            cache.1.clone_from(&rows);
        }
        let now = Instant::now();
        if let Ok(mut observed) = self.directory_observed_at.lock() {
            *observed = Some(now);
        }
        if let Ok(mut observed) = self.human_observed_at.lock() {
            *observed = Some(now);
        }
        if let Some(now) = server_now {
            for row in &mut rows {
                row["server_now_ms"] = json!(now);
            }
        }
        Ok(rows)
    }
}
