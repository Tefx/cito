//! OIDC browser authorization and refresh. Only verified identities enter the token cache.
use super::{
    auth::OidcVerifier,
    config::{with_config_lock_cancellable, OidcSettings as Settings},
    http_boundary::{coded_error, ErrorCode},
    http_client::{http_request, HttpDeadline, HttpResponse, HTTP_TLS},
    identity::hash,
};
use crate::support::FileLock;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

pub(super) const LOGIN_TIMEOUT: Duration = Duration::from_secs(45);
pub(super) const HEADLESS_LOGIN_TIMEOUT: Duration = Duration::from_secs(180);
pub(super) const MAX_CALLBACK_URL: usize = 8192;
pub struct Cancellation {
    flag: std::sync::atomic::AtomicBool,
    wake: Result<crate::support::WakePipe, String>,
}
impl Default for Cancellation {
    fn default() -> Self {
        Self {
            flag: std::sync::atomic::AtomicBool::new(false),
            wake: crate::support::WakePipe::new(),
        }
    }
}
impl Cancellation {
    pub fn store(&self, value: bool, order: std::sync::atomic::Ordering) {
        self.flag.store(value, order);
        if value {
            if let Ok(wake) = &self.wake {
                wake.notify();
            }
        }
    }
    pub fn load(&self, order: std::sync::atomic::Ordering) -> bool {
        self.flag.load(order)
    }
    pub fn fd(&self) -> Result<i32, String> {
        self.wake
            .as_ref()
            .map(|w| w.read_fd())
            .map_err(Clone::clone)
    }
}
const MAX_JSON: u64 = 1024 * 1024;
type LoginResult = (String, Value);

struct Deadline<'a> {
    at: Instant,
    cancelled: &'a dyn Fn() -> bool,
    cancellation_fd: Option<i32>,
}
impl Deadline<'_> {
    fn remaining(&self) -> Result<Duration, String> {
        if (self.cancelled)() {
            return Err("OIDC_LOGIN_TIMEOUT: OIDC login cancelled".into());
        }
        self.at
            .checked_duration_since(Instant::now())
            .filter(|remaining| !remaining.is_zero())
            .ok_or_else(|| "OIDC_LOGIN_TIMEOUT: OIDC login deadline exceeded".into())
    }
    fn wait(&self, fds: &mut Vec<libc::pollfd>, until: Instant) -> Result<(), String> {
        self.remaining()?;
        if let Some(fd) = self.cancellation_fd {
            fds.push(libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
        }
        crate::support::poll_until(fds, Some(until.min(self.at)))?;
        self.remaining().map(|_| ())
    }
    fn http_deadline(&self) -> HttpDeadline<'_> {
        HttpDeadline {
            at: self.at,
            connect_at: None,
            cancelled: Some(self.cancelled),
        }
    }
    fn request<'a>(
        &'a self,
        raw: &str,
        form: Option<&[(&str, &str)]>,
    ) -> Result<HttpResponse<impl Read + 'a>, String> {
        self.remaining()?;
        let url = url::Url::parse(raw).map_err(|_| "AUTH_UNAVAILABLE: Invalid OIDC endpoint")?;
        let deadline = HttpDeadline {
            at: self.at.min(Instant::now() + Duration::from_secs(10)),
            ..self.http_deadline()
        };
        let headers = [("Content-Type", "application/x-www-form-urlencoded")];
        let encoded = form.map(|pairs| {
            url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(pairs)
                .finish()
        });
        let (method, headers) = if form.is_some() {
            ("POST", headers.as_slice())
        } else {
            ("GET", &[][..])
        };
        http_request(
            &url,
            method,
            headers,
            encoded.as_deref().map(str::as_bytes),
            deadline,
            &HTTP_TLS,
        )
        .map_err(|e| self.network_error(e))
    }
    fn network_error(&self, error: io::Error) -> String {
        if let Err(error) = self.remaining() {
            return error;
        }
        match error.kind() {
            io::ErrorKind::TimedOut => "OIDC_LOGIN_TIMEOUT: OIDC endpoint timed out",
            io::ErrorKind::FileTooLarge => "AUTH_UNAVAILABLE: OIDC response too large",
            _ => "AUTH_UNAVAILABLE: OIDC endpoint unavailable",
        }
        .into()
    }
    fn lock(&self, path: &Path) -> Result<FileLock, String> {
        self.remaining()?;
        let mut delay = Duration::from_millis(25);
        let result = FileLock::acquire_interruptible(path, &mut || {
            self.wait(&mut Vec::new(), Instant::now() + delay)?;
            delay = (delay * 2).min(Duration::from_secs(1));
            Ok(())
        });
        self.remaining()?;
        result.map_err(|error| format!("AUTH_UNAVAILABLE: OIDC lock: {error}"))
    }
}

pub(super) struct BrowserGuard(Child);
impl BrowserGuard {
    pub(super) fn open(url: &url::Url) -> Result<Self, String> {
        let opener = std::env::var_os("CITO_BROWSER_BIN").unwrap_or_else(|| {
            if cfg!(target_os = "macos") {
                "/usr/bin/open".into()
            } else {
                "xdg-open".into()
            }
        });
        std::process::Command::new(opener)
            .arg(url.as_str())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(Self)
            .map_err(|e| format!("AUTH_UNAVAILABLE: Cannot open browser: {e}"))
    }

    pub(super) fn check(&mut self) -> Result<bool, String> {
        match self.0.try_wait() {
            Ok(Some(status)) if !status.success() => Err(format!(
                "AUTH_UNAVAILABLE: Browser opener exited with {status}"
            )),
            Ok(status) => Ok(status.is_some()),
            Err(error) => Err(format!("AUTH_UNAVAILABLE: Browser opener: {error}")),
        }
    }
}
impl Drop for BrowserGuard {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

pub fn cache_path(dir: &Path, hub: &str) -> Result<PathBuf, String> {
    if !crate::core::primitives::valid_saved_hub_name(hub) {
        return Err("INVALID_INPUT: Invalid hub name".into());
    }
    // Keep lowercase profile paths compatible. A dot cannot appear in a hub
    // name, so an escaped capital cannot alias a literal on case-folding volumes.
    let mut name = String::new();
    for ch in hub.chars() {
        if ch.is_ascii_uppercase() {
            name.push('.');
        }
        name.push(ch);
    }
    Ok(dir.join(format!("oidc-token-{name}.json")))
}

/// Run once under daemon ownership before loading any profiles. Use the actual
/// directory spelling, never a case-insensitive lookup of a requested hub.
pub fn migrate_legacy_cache_names(dir: &Path) -> Result<(), String> {
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        let Some(hub) = name
            .to_str()
            .and_then(|s| s.strip_prefix("oidc-token-"))
            .and_then(|s| s.strip_suffix(".json"))
            .filter(|s| {
                s.bytes().any(|b| b.is_ascii_uppercase())
                    && crate::core::primitives::valid_saved_hub_name(s)
            })
        else {
            continue;
        };
        let target = cache_path(dir, hub)?;
        if !entry.file_type().map_err(|e| e.to_string())?.is_file()
            || target.symlink_metadata().is_ok()
        {
            return Err(format!("Cannot safely migrate OIDC credentials for {hub}"));
        }
        std::fs::rename(entry.path(), target)
            .map_err(|e| format!("Cannot migrate OIDC credentials for {hub}: {e}"))?;
    }
    Ok(())
}

fn read_cache(path: &Path, settings: &Settings, endpoint: &str) -> std::io::Result<Option<Value>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o777 != 0o600 {
        return Ok(None);
    }
    let mut raw = Vec::new();
    file.take(MAX_JSON + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_JSON {
        return Ok(None);
    }
    let cache: Value = match serde_json::from_slice(&raw) {
        Ok(value) => value,
        Err(_) => return Ok(None),
    };
    let Some(token) = cache["id_token"]
        .as_str()
        .filter(|s| super::config::valid_hub_token(s))
    else {
        return Ok(None);
    };
    // The current config cannot prove the origin of pre-binding records.
    if cache["hub_endpoint"] != endpoint
        || cache["issuer"] != settings.issuer
        || cache["client_id"] != settings.client
        || cache["token_sha256"] != hash(token)
        || cache["expires_at"].as_f64().is_none()
        || ["verified_principal_id", "verified_user"]
            .iter()
            .any(|key| cache[*key].as_str().is_none_or(str::is_empty))
        || cache
            .get("refresh_token")
            .is_some_and(|value| !value.is_null() && !value.is_string())
        || cache
            .get("original_nonce")
            .is_some_and(|nonce| !nonce.is_string())
    {
        return Ok(None);
    }
    Ok(Some(cache))
}
fn fresh(cache: &Value, interactive: bool) -> bool {
    // Only background refresh needs a head start. An interactive waiter may
    // reuse any unexpired winner except the explicitly rejected generation.
    let margin = if interactive { 0.0 } else { 60.0 };
    cache["expires_at"]
        .as_f64()
        .is_some_and(|expires| expires > crate::support::now_ms() as f64 / 1000.0 + margin)
}
fn verify_cache(
    cache: &Value,
    settings: &Settings,
    deadline: &Deadline<'_>,
) -> Result<LoginResult, String> {
    deadline.remaining()?;
    let token = cache["id_token"]
        .as_str()
        .ok_or("UNAUTHORIZED: Invalid cache token")?;
    let (identity, _) = OidcVerifier::new(&settings.issuer, &settings.client)?
        .verify_with_deadline(token, deadline.http_deadline())?;
    deadline.remaining()?;
    if identity["token_expires_at"]
        .as_f64()
        .is_none_or(|exp| exp <= crate::support::now_ms() as f64 / 1000.0)
    {
        return Err("AUTHORIZATION_VIOLATION: Cached ID token expired".into());
    }
    Ok((token.to_owned(), identity))
}

pub(super) fn configured_cache(dir: &Path, hub: &str, config: &Value) -> Option<Value> {
    let settings = Settings::new(config).ok()?;
    let endpoint = Settings::cache_endpoint(config).ok()?;
    read_cache(&cache_path(dir, hub).ok()?, &settings, &endpoint).ok()?
}

pub fn offline_identity(dir: &Path, hub: &str, config: &Value) -> Option<Value> {
    let cache = configured_cache(dir, hub, config)?;
    Some(
        json!({"principal_id":cache["verified_principal_id"],"owner_user":cache["verified_user"],"oidc":true}),
    )
}
fn random() -> Result<String, String> {
    let mut bytes = [0; 32];
    getrandom::getrandom(&mut bytes).map_err(|e| e.to_string())?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}
fn endpoint(value: &Value, key: &str) -> Result<String, String> {
    let raw = value[key]
        .as_str()
        .ok_or_else(|| format!("AUTH_UNAVAILABLE: Missing {key}"))?;
    crate::core::primitives::validate_oidc_url(raw, false)
        .map_err(|error| format!("AUTH_UNAVAILABLE: {key}: {error}"))?;
    Ok(raw.into())
}
pub(super) fn unverified_payload(token: &str) -> Result<Value, String> {
    let part = token
        .split('.')
        .nth(1)
        .ok_or("UNAUTHORIZED: Invalid token")?;
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())
}
fn response_json(
    response: HttpResponse<impl Read>,
    deadline: &Deadline<'_>,
) -> Result<Value, String> {
    deadline.remaining()?;
    if response.status >= 400 {
        return Err("AUTH_UNAVAILABLE: OIDC endpoint unavailable".into());
    }
    if response.status != 200 {
        return Err(format!(
            "AUTH_UNAVAILABLE: OIDC endpoint returned HTTP {}",
            response.status
        ));
    }
    read_json(response, deadline)?.map_err(|_| "AUTH_UNAVAILABLE: Invalid OIDC JSON".into())
}

fn read_json(
    response: HttpResponse<impl Read>,
    deadline: &Deadline<'_>,
) -> Result<serde_json::Result<Value>, String> {
    let body = response
        .read_body(MAX_JSON)
        .map_err(|e| deadline.network_error(e))?;
    deadline.remaining()?;
    Ok(serde_json::from_slice(&body))
}

enum TokenResponse {
    Tokens(Value),
    InvalidGrant,
    Rejected(u16),
}

fn token_response(
    response: HttpResponse<impl Read>,
    deadline: &Deadline<'_>,
) -> Result<TokenResponse, String> {
    let status = response.status;
    match status {
        200 | 400 | 401 => {
            let json = read_json(response, deadline)?;
            if json
                .as_ref()
                .is_ok_and(|body| body["error"] == "invalid_grant")
            {
                return Ok(TokenResponse::InvalidGrant);
            }
            if status != 200 {
                return Ok(TokenResponse::Rejected(status));
            }
            let body = json.map_err(|_| "AUTH_UNAVAILABLE: Invalid OIDC JSON")?;
            if body.get("error").is_some() {
                return Err("UNAUTHORIZED: OIDC token exchange rejected".into());
            }
            Ok(TokenResponse::Tokens(body))
        }
        402..=499 => Ok(TokenResponse::Rejected(status)),
        500.. => Err("AUTH_UNAVAILABLE: OIDC endpoint unavailable".into()),
        _ => Err(format!(
            "AUTH_UNAVAILABLE: OIDC endpoint returned HTTP {status}"
        )),
    }
}

// A daemon login can publish outside the service mutex. Serialize only the final
// account publication with reviewed joins, never browser or network waits.
pub(super) static ACCOUNT_PUBLICATION: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn publish(
    path: &Path,
    config_path: &Path,
    cache: &Value,
    deadline: &Deadline<'_>,
) -> Result<(), String> {
    deadline.remaining()?;
    if !cache["id_token"]
        .as_str()
        .is_some_and(super::config::valid_hub_token)
    {
        return Err("UNAUTHORIZED: Invalid OIDC bearer token".into());
    }
    write_cache(path, config_path, cache, deadline, || {
        if cache["expires_at"]
            .as_f64()
            .is_none_or(|exp| exp <= crate::support::now_ms() as f64 / 1000.0)
        {
            return Err("UNAUTHORIZED: OIDC id_token already expired".into());
        }
        Ok(())
    })
}

fn write_cache(
    path: &Path,
    config_path: &Path,
    cache: &Value,
    deadline: &Deadline<'_>,
    validate: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let data = cache.to_string();
    if data.len() as u64 > MAX_JSON {
        return Err("AUTH_UNAVAILABLE: OIDC token cache exceeds 1 MiB".into());
    }
    // Match config writers' lock order for every mutation, including refresh-only updates.
    with_config_lock_cancellable(
        config_path,
        || deadline.remaining().map(|_| ()),
        || {
            let _publication = ACCOUNT_PUBLICATION
                .lock()
                .map_err(|_| "Login lock poisoned")?;
            crate::support::atomic_write_checked(path, data.as_bytes(), Some(0o600), || {
                deadline.remaining()?;
                validate()
            })
        },
    )
}

// Retain only the replacement refresh credential, never the unverified ID token.
fn persist_rotation(
    path: &Path,
    config_path: &Path,
    cache: &mut Value,
    response: &Value,
    deadline: &Deadline<'_>,
) -> Result<(), String> {
    if let Some(rotated) = response["refresh_token"]
        .as_str()
        .filter(|token| !token.is_empty() && cache["refresh_token"] != *token)
    {
        cache["refresh_token"] = json!(rotated);
        write_cache(path, config_path, cache, deadline, || Ok(()))?;
    }
    Ok(())
}

/// Recover a rejected bearer generation even if its JWT has not expired. Callers must pass
/// the hash of the bearer that actually received 401, never the subsequently reloaded cache.
pub fn recover_cancellable(
    (dir, config_path): (&Path, &Path),
    hub: &str,
    config: &Value,
    rejected_hash: Option<&str>,
    interactive: bool,
    force_account_select: bool,
    (cancelled, cancellation_fd): (&dyn Fn() -> bool, Option<i32>),
) -> Result<LoginResult, String> {
    recover(
        (dir, config_path),
        hub,
        config,
        rejected_hash,
        if interactive {
            LoginMode::Browser
        } else {
            LoginMode::Background
        },
        force_account_select,
        (cancelled, cancellation_fd),
    )
}

#[derive(Clone, Copy)]
pub(super) enum LoginMode<'a> {
    Background,
    Browser,
    BrowserHandoff(&'a dyn Fn(&url::Url) -> Result<(), String>),
    Headless(&'a HeadlessCallback),
}

pub(super) fn recover(
    (dir, config_path): (&Path, &Path),
    hub: &str,
    config: &Value,
    rejected_hash: Option<&str>,
    mode: LoginMode<'_>,
    force_account_select: bool,
    (cancelled, cancellation_fd): (&dyn Fn() -> bool, Option<i32>),
) -> Result<LoginResult, String> {
    let deadline = Deadline {
        at: Instant::now()
            + if matches!(mode, LoginMode::Headless(_)) {
                HEADLESS_LOGIN_TIMEOUT
            } else {
                LOGIN_TIMEOUT
            },
        cancelled,
        cancellation_fd,
    };
    recover_inner(
        dir,
        hub,
        (&Settings::new(config)?, &Settings::cache_endpoint(config)?),
        rejected_hash,
        mode,
        force_account_select,
        (&deadline, config_path),
    )
}

fn authorization_url(
    raw: &str,
    params: &[(&str, &str)],
    select_account: bool,
) -> Result<url::Url, String> {
    let mut url = url::Url::parse(raw).map_err(|e| e.to_string())?;
    let retained: Vec<_> = url
        .query_pairs()
        .into_owned()
        .filter(|(key, _)| {
            !(select_account && key == "prompt" || params.iter().any(|(name, _)| key == name))
        })
        .collect();
    {
        let mut query = url.query_pairs_mut();
        query.clear().extend_pairs(retained).extend_pairs(params);
        if select_account {
            query.append_pair("prompt", "select_account");
        }
    }
    Ok(url)
}

fn callback_lock_path(parent: &Path, port: u16) -> PathBuf {
    // SAFETY: geteuid has no preconditions and does not access Rust memory.
    let uid = unsafe { libc::geteuid() };
    parent.join(format!("cito-oidc-callback-{uid}-{port}.lock"))
}

fn recover_inner(
    dir: &Path,
    hub: &str,
    (settings, hub_endpoint): (&Settings, &str),
    rejected: Option<&str>,
    mode: LoginMode<'_>,
    force_account_select: bool,
    (deadline, config_path): (&Deadline<'_>, &Path),
) -> Result<LoginResult, String> {
    deadline.remaining()?;
    let interactive = !matches!(mode, LoginMode::Background);
    let headless = match mode {
        LoginMode::Headless(callback) => Some(callback),
        _ => None,
    };
    let reuse_credentials = !force_account_select && headless.is_none();
    let path = cache_path(dir, hub)?;
    let lock_path = path.with_extension("json.lock");
    let read = || match read_cache(&path, settings, hub_endpoint) {
        Ok(cache) => Ok(cache),
        Err(e) if interactive && e.kind() == io::ErrorKind::PermissionDenied => Ok(None),
        Err(e) => Err(format!("AUTH_UNAVAILABLE: Cannot read OIDC cache: {e}")),
    };
    let mut discovery = None;
    let (mut old, discovery, _cache_lock) = loop {
        deadline.remaining()?;
        let old = read()?;
        if let Some(cache) = old.as_ref().filter(|cache| {
            reuse_credentials
                && fresh(cache, interactive)
                && cache["token_sha256"].as_str() != rejected
        }) {
            match verify_cache(cache, settings, deadline) {
                Err(error)
                    if cache["refresh_token"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())
                        && error.starts_with("AUTHORIZATION_VIOLATION:") => {}
                result if old == read()? => return result,
                _ => continue,
            }
        }
        if discovery.is_none() {
            let discovered = response_json(
                deadline.request(
                    &format!(
                        "{}/.well-known/openid-configuration",
                        settings.issuer.trim_end_matches('/')
                    ),
                    None,
                )?,
                deadline,
            )?;
            if discovered["issuer"] != settings.issuer {
                return Err("AUTH_UNAVAILABLE: Discovery issuer mismatch".into());
            }
            discovery = Some(discovered);
        }
        // Serialize the credential exchange, but discover and verify reusable
        // generations without blocking other users of the cache lock.
        let lock = deadline.lock(&lock_path)?;
        if old == read()? {
            break (
                old,
                discovery
                    .take()
                    .ok_or("AUTH_UNAVAILABLE: Missing OIDC discovery")?,
                lock,
            );
        }
    };
    let token_url = endpoint(&discovery, "token_endpoint")?;
    let verifier = OidcVerifier::new(&settings.issuer, &settings.client)?
        .with_jwks_uri(endpoint(&discovery, "jwks_uri")?);
    let refreshed = if let Some(cache) = old.as_mut().filter(|_| reuse_credentials) {
        if let Some(refresh) = cache["refresh_token"].as_str().filter(|s| !s.is_empty()) {
            let response = deadline.request(
                &token_url,
                Some(&[
                    ("client_id", settings.client.as_str()),
                    ("grant_type", "refresh_token"),
                    ("refresh_token", refresh),
                ]),
            )?;
            match token_response(response, deadline)? {
                TokenResponse::Tokens(body) if body.get("id_token").is_none() => {
                    // OAuth rotation can retire the old credential without issuing
                    // a new ID token. Do not promote or extend the old identity.
                    persist_rotation(&path, config_path, cache, &body, deadline)?;
                    return Err("UNAUTHORIZED: Token exchange omitted id_token".into());
                }
                TokenResponse::Tokens(body) => Some(body),
                TokenResponse::InvalidGrant => {
                    // Retire only the rejected refresh credential, even if the cached
                    // ID token has expired. The verified offline identity stays intact.
                    cache["refresh_token"] = Value::Null;
                    write_cache(&path, config_path, cache, deadline, || Ok(()))?;
                    None
                }
                TokenResponse::Rejected(400 | 401) => None,
                TokenResponse::Rejected(_) => {
                    return Err("AUTH_UNAVAILABLE: OIDC endpoint unavailable".into());
                }
            }
        } else {
            None
        }
    } else {
        None
    };
    let mut nonce = None;
    // Keep the fixed-port lock until verified publication, including token exchange.
    let mut _port_lock = None;
    let body = if let Some(body) = refreshed {
        body
    } else {
        if !interactive {
            return Err("UNAUTHORIZED: OIDC login required".into());
        }
        let scopes = settings.scopes(&discovery)?;
        let authorization = endpoint(&discovery, "authorization_endpoint")?;
        if settings.port != 0 {
            // /tmp is host-local and independent of HOME, stateDir and TMPDIR.
            let parent = Path::new("/tmp");
            #[cfg(debug_assertions)]
            let test_parent =
                std::env::var_os("CITO_TEST_OIDC_LOCK_DIR").filter(|dir| !dir.is_empty());
            #[cfg(debug_assertions)]
            let parent = test_parent.as_deref().map_or(parent, Path::new);
            _port_lock = Some(deadline.lock(&callback_lock_path(parent, settings.port))?);
        }
        deadline.remaining()?;
        let listener = TcpListener::bind(("127.0.0.1", settings.port))
            .map_err(|e| format!("AUTH_UNAVAILABLE: OIDC callback bind: {e}"))?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let redirect = format!(
            "http://127.0.0.1:{}/callback",
            listener.local_addr().map_err(|e| e.to_string())?.port()
        );
        let state = random()?;
        let pkce = random()?;
        let request_nonce = random()?;
        nonce = Some(request_nonce.clone());
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(pkce.as_bytes()));
        let url = authorization_url(
            &authorization,
            &[
                ("response_type", "code"),
                ("client_id", settings.client.as_str()),
                ("redirect_uri", redirect.as_str()),
                ("scope", scopes.as_str()),
                ("state", state.as_str()),
                ("nonce", request_nonce.as_str()),
                ("code_challenge", challenge.as_str()),
                ("code_challenge_method", "S256"),
            ],
            force_account_select,
        )?;
        let redirect_url = url::Url::parse(&redirect).map_err(|e| e.to_string())?;
        let challenge = CallbackTarget {
            redirect: redirect_url,
            state,
        };
        deadline.remaining()?;
        let mut browser = match mode {
            LoginMode::BrowserHandoff(open) => {
                open(&url)?;
                None
            }
            LoginMode::Headless(callback) => {
                callback.start(&url, &challenge)?;
                None
            }
            _ => Some(BrowserGuard::open(&url)?),
        };
        let code = wait_for_callback(&listener, &challenge, headless, browser.as_mut(), deadline)?;
        drop(listener);
        let response = deadline.request(
            &token_url,
            Some(&[
                ("client_id", settings.client.as_str()),
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("redirect_uri", &redirect),
                ("code_verifier", &pkce),
            ]),
        )?;
        match token_response(response, deadline)? {
            TokenResponse::Tokens(body) => body,
            TokenResponse::InvalidGrant => {
                return Err("UNAUTHORIZED: OIDC token exchange rejected".into());
            }
            TokenResponse::Rejected(status) => {
                return Err(format!(
                    "UNAUTHORIZED: OIDC token exchange rejected (HTTP {status})"
                ));
            }
        }
    };
    deadline.remaining()?;
    let token = body["id_token"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("UNAUTHORIZED: Token exchange omitted id_token")?;
    if body
        .get("refresh_token")
        .is_some_and(|value| !value.is_string())
    {
        return Err("UNAUTHORIZED: Invalid refresh_token".into());
    }
    let (identity, claims) = match verifier.verify_with_deadline(token, deadline.http_deadline()) {
        Ok(verified) => verified,
        Err(error) => {
            // A temporary key-fetch failure is not evidence against the refreshed
            // identity. A code exchange, on the other hand, may be a new account.
            if let Some(previous) = old.as_mut().filter(|_| {
                nonce.is_none() && coded_error(&error).0 == ErrorCode::AuthUnavailable.wire()
            }) {
                persist_rotation(&path, config_path, previous, &body, deadline)?;
            }
            return Err(error);
        }
    };
    deadline.remaining()?;
    let (refresh, carried_nonce) = if let Some(nonce) = nonce {
        if claims["nonce"] != nonce {
            return Err("UNAUTHORIZED: OIDC nonce mismatch".into());
        }
        (body["refresh_token"].as_str(), None)
    } else {
        let previous = old.as_ref().ok_or("UNAUTHORIZED: Missing OIDC cache")?;
        let previous_claims = unverified_payload(
            previous["id_token"]
                .as_str()
                .ok_or("UNAUTHORIZED: Invalid cache token")?,
        )
        .map_err(|_| "UNAUTHORIZED: Invalid cache token claims")?;
        if claims["sub"] != previous_claims["sub"] {
            return Err("UNAUTHORIZED: OIDC refresh subject mismatch".into());
        }
        let expected = previous_claims["nonce"]
            .as_str()
            .or_else(|| previous["original_nonce"].as_str());
        // OIDC permits a refresh to omit nonce. Carry the original only when
        // it would otherwise be lost from the newly verified claims.
        let carried = match claims.get("nonce") {
            Some(returned) if expected.is_some() && returned.as_str() == expected => None,
            Some(_) => return Err("UNAUTHORIZED: OIDC nonce mismatch".into()),
            None => expected.map(str::to_owned),
        };
        (
            body["refresh_token"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or(previous["refresh_token"].as_str()),
            carried,
        )
    };
    let mut cache = json!({"hub_endpoint":hub_endpoint,"issuer":settings.issuer,"client_id":settings.client,"id_token":token,"refresh_token":refresh,"token_sha256":hash(token),"expires_at":claims["exp"],"verified_principal_id":identity["principal_id"],"verified_user":identity["owner_user"]});
    if let Some(nonce) = carried_nonce {
        cache["original_nonce"] = json!(nonce);
    }
    publish(&path, config_path, &cache, deadline)?;
    Ok((token.to_owned(), identity))
}

// Shared by the browser callback and the Hub landing page.
pub(super) const CITO_CARD_STYLE: &str = r#"
:root { color-scheme: light dark; --bg:#ECEFF3; --card:#FFFFFF; --ink:#20252B }
@media (prefers-color-scheme: dark) { :root { --bg:#1E2024; --card:#26292E; --ink:#ECEFF3 } }
body { margin:0; padding:20px; box-sizing:border-box; min-height:100vh; display:grid; place-items:center; background:var(--bg); color:var(--ink); font:16px/1.5 system-ui,sans-serif }
main { box-sizing:border-box; width:min(100%,420px); padding:32px; border-radius:14px; text-align:center; background:var(--card) }
h1 { font-size:1.4rem; margin:12px 0 8px } p { margin:0 } p + p { margin-top:12px }
"#;

#[derive(Clone)]
struct CallbackTarget {
    redirect: url::Url,
    state: String,
}

enum Callback {
    Noise,
    Denied,
    ProviderError,
    Code(String),
}

impl Callback {
    fn result(&self) -> Option<Result<String, String>> {
        Some(match self {
            Self::Noise => return None,
            Self::Code(code) => Ok(code.clone()),
            Self::Denied => Err("UNAUTHORIZED: OIDC login cancelled (access denied)".into()),
            Self::ProviderError => {
                Err("AUTH_UNAVAILABLE: The identity provider could not complete sign-in".into())
            }
        })
    }
}

impl CallbackTarget {
    fn parse(&self, raw: &str, relative: bool) -> Callback {
        if raw.len() > MAX_CALLBACK_URL
            || raw
                .bytes()
                .any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || b == b'\\')
            || raw.match_indices('%').any(|(i, _)| {
                !raw.as_bytes()
                    .get(i + 1..i + 3)
                    .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
            })
        {
            return Callback::Noise;
        }
        let parsed = if relative {
            // Only origin-form HTTP targets for the exact callback path.
            if raw.split('?').next() != Some("/callback") {
                return Callback::Noise;
            }
            self.redirect.join(raw)
        } else {
            if raw.split('?').next() != Some(self.redirect.as_str()) {
                return Callback::Noise;
            }
            url::Url::parse(raw)
        };
        let Ok(mut url) = parsed else {
            return Callback::Noise;
        };
        let fields: Vec<_> = url.query_pairs().into_owned().collect();
        url.set_query(None);
        if url != self.redirect {
            return Callback::Noise;
        }
        let values = |name: &str| {
            fields
                .iter()
                .filter(|(key, _)| key == name)
                .map(|(_, v)| v.as_str())
                .collect::<Vec<_>>()
        };
        // A stray request or duplicate/OAuth-ambiguous field cannot settle the race.
        if values("state").as_slice() != [self.state.as_str()] {
            return Callback::Noise;
        }
        let valid = |value: &str| {
            !value.trim().is_empty() && value.bytes().all(|b| b == b' ' || b.is_ascii_graphic())
        };
        match (values("code").as_slice(), values("error").as_slice()) {
            ([code], []) if valid(code) => Callback::Code(code.to_string()),
            ([], ["access_denied"]) => Callback::Denied,
            ([], [error]) if valid(error) => Callback::ProviderError,
            _ => Callback::Noise,
        }
    }
}

enum PasteState {
    Preparing,
    Waiting { url: String, target: CallbackTarget },
    Claimed(Option<Result<String, String>>),
}

pub(super) struct HeadlessCallback {
    state: std::sync::Mutex<PasteState>,
    wake: crate::support::WakePipe,
}

impl HeadlessCallback {
    pub(super) fn new() -> Result<Self, String> {
        Ok(Self {
            state: std::sync::Mutex::new(PasteState::Preparing),
            wake: crate::support::WakePipe::new()?,
        })
    }

    fn start(&self, url: &url::Url, target: &CallbackTarget) -> Result<(), String> {
        *self.state.lock().map_err(|_| "Callback lock poisoned")? = PasteState::Waiting {
            url: url.to_string(),
            target: target.clone(),
        };
        Ok(())
    }

    pub(super) fn status(&self) -> Result<Value, String> {
        let state = self.state.lock().map_err(|_| "Callback lock poisoned")?;
        Ok(match &*state {
            PasteState::Waiting { url, target } => json!({"ok":true,"active":true,
                "authorization_url":url,"redirect_port":target.redirect.port_or_known_default()}),
            _ => json!({"ok":true,"active":true}),
        })
    }

    pub(super) fn paste(&self, raw: &str) -> Result<bool, String> {
        let mut state = self.state.lock().map_err(|_| "Callback lock poisoned")?;
        if let PasteState::Waiting { target, .. } = &*state {
            if let Some(result) = target.parse(raw, false).result() {
                *state = PasteState::Claimed(Some(result));
                self.wake.notify();
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn take(&self) -> Result<Option<Result<String, String>>, String> {
        let mut state = self.state.lock().map_err(|_| "Callback lock poisoned")?;
        Ok(match &mut *state {
            PasteState::Claimed(outcome) => outcome.take(),
            _ => None,
        })
    }

    fn claim_http(&self) -> Result<bool, String> {
        let mut state = self.state.lock().map_err(|_| "Callback lock poisoned")?;
        if matches!(*state, PasteState::Waiting { .. }) {
            *state = PasteState::Claimed(None);
            return Ok(true);
        }
        Ok(false)
    }
}

fn readable(fd: i32) -> libc::pollfd {
    libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    }
}

fn wait_for_callback(
    listener: &TcpListener,
    target: &CallbackTarget,
    headless: Option<&HeadlessCallback>,
    mut browser: Option<&mut BrowserGuard>,
    deadline: &Deadline<'_>,
) -> Result<String, String> {
    let mut browser_exit = browser
        .as_ref()
        .and_then(|browser| crate::support::child_exit_fd(browser.0.id()).ok());
    loop {
        deadline.remaining()?;
        if let Some(browser) = browser.as_mut() {
            browser.check()?;
        }
        if let Some(headless) = headless {
            if let Some(result) = headless.take()? {
                return result;
            }
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                if let Some(code) = callback(&mut stream, target, headless, deadline)? {
                    return Ok(code);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let mut fds = vec![readable(listener.as_raw_fd())];
                if let Some(exit) = &browser_exit {
                    fds.push(readable(exit.as_raw_fd()));
                }
                if let Some(headless) = headless {
                    fds.push(readable(headless.wake.read_fd()));
                }
                deadline.wait(&mut fds, deadline.at)?;
                if browser_exit.is_some() && fds[1].revents != 0 {
                    browser_exit = None;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(format!("AUTH_UNAVAILABLE: OIDC callback: {error}")),
        }
    }
}

fn callback(
    stream: &mut TcpStream,
    target: &CallbackTarget,
    headless: Option<&HeadlessCallback>,
    deadline: &Deadline<'_>,
) -> Result<Option<String>, String> {
    // Poll the paste and cancellation descriptors even during a slow HTTP read.
    if stream.set_nonblocking(true).is_err() {
        return Ok(None);
    }
    let until = Instant::now() + Duration::from_millis(500);
    let mut headers = Vec::new();
    let mut chunk = [0; 1024];
    let line = loop {
        let room = (16 * 1024 - headers.len()).min(chunk.len());
        deadline.remaining()?;
        if room == 0 || Instant::now() >= until {
            break None;
        }
        let count = match stream.read(&mut chunk[..room]) {
            Ok(0) => return Ok(None),
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let mut fds = vec![readable(stream.as_raw_fd())];
                if let Some(headless) = headless {
                    fds.push(readable(headless.wake.read_fd()));
                }
                deadline.wait(&mut fds, until)?;
                if headless.is_some() && fds[1].revents != 0 {
                    return Ok(None);
                }
                continue;
            }
            Err(_) => return Ok(None),
        };
        let start = headers.len().saturating_sub(3);
        headers.extend_from_slice(&chunk[..count]);
        let tail = &headers[start..];
        if tail.windows(4).any(|w| w == b"\r\n\r\n") || tail.windows(2).any(|w| w == b"\n\n") {
            break headers.split(|b| *b == b'\n').next();
        }
    };
    let outcome = line
        .and_then(|line| std::str::from_utf8(line).ok())
        .and_then(|line| {
            let mut words = line.split_ascii_whitespace();
            match (words.next(), words.next(), words.next(), words.next()) {
                (Some("GET"), Some(raw), Some("HTTP/1.1" | "HTTP/1.0"), None) => {
                    Some(target.parse(raw, true))
                }
                _ => None,
            }
        })
        .unwrap_or(Callback::Noise);
    if !matches!(outcome, Callback::Noise) {
        if let Some(headless) = headless {
            if !headless.claim_http()? {
                return Ok(None);
            }
        }
    }
    let (status, title, heading, message, icon, light_accent, dark_accent) = match &outcome {
        Callback::Code(_) => (
            "200 OK",
            "Authorization Code Received",
            "Authorization code received",
            "Return to Cito to see whether sign-in succeeded. You may close this window.",
            "M22 16v7l4 3",
            "#0057BF",
            "#8DC9FF",
        ),
        Callback::Denied => (
            "400 Bad Request",
            "Sign-In Cancelled",
            "Sign-in was cancelled",
            "Return to Cito and choose Sign In… to try again.",
            "M15 15l14 14m0-14L15 29",
            "#9C4200",
            "#FFB340",
        ),
        Callback::ProviderError => (
            "502 Bad Gateway",
            "Sign-In Unavailable",
            "The identity provider could not complete sign-in",
            "Return to Cito and try again later. If the problem continues, contact your Hub administrator.",
            "M22 12v13m0 5v1",
            "#BD1A24",
            "#FF706B",
        ),
        Callback::Noise => (
            "400 Bad Request",
            "Invalid Callback",
            "Sign-in link is no longer valid",
            "Invalid callback. Start a new sign-in from Cito.",
            "M22 12v13m0 5v1",
            "#BD1A24",
            "#FF706B",
        ),
    };
    let body = format!(
        r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Cito — {title}</title><style>{CITO_CARD_STYLE}
:root {{ --accent:{light_accent} }}
@media (prefers-color-scheme: dark) {{ :root {{ --accent:{dark_accent} }} }}
svg {{ color:var(--accent) }}
</style></head><body><main><svg width="44" height="44" viewBox="0 0 44 44" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="3"><circle cx="22" cy="22" r="20"/><path d="{icon}" stroke-linecap="round" stroke-linejoin="round"/></svg><h1>{heading}</h1><p>{message}</p></main></body></html>"#
    );
    deadline.remaining()?;
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    super::http_boundary::finish_http(stream);
    deadline.remaining()?;
    outcome.result().transpose()
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::config::with_config_lock;
    include!("../../tests/hub/login_cases.rs");

    // The included fixtures keep config.json alongside their token cache.
    fn recover_cancellable(
        dir: &Path,
        hub: &str,
        config: &Value,
        rejected: Option<&str>,
        interactive: bool,
        select: bool,
        cancellation: (&dyn Fn() -> bool, Option<i32>),
    ) -> Result<LoginResult, String> {
        super::recover_cancellable(
            (dir, &dir.join("config.json")),
            hub,
            config,
            rejected,
            interactive,
            select,
            cancellation,
        )
    }

    fn recover_inner(
        dir: &Path,
        hub: &str,
        settings: (&Settings, &str),
        rejected: Option<&str>,
        interactive: bool,
        select: bool,
        deadline: &Deadline<'_>,
    ) -> Result<LoginResult, String> {
        super::recover_inner(
            dir,
            hub,
            settings,
            rejected,
            if interactive {
                LoginMode::Browser
            } else {
                LoginMode::Background
            },
            select,
            (deadline, &dir.join("config.json")),
        )
    }

    fn publish(path: &Path, cache: &Value, deadline: &Deadline<'_>) -> Result<(), String> {
        super::publish(path, &path.with_file_name("config.json"), cache, deadline)
    }

    #[test]
    fn case_folded_filesystems_keep_cache_and_lock_names_distinct() {
        let dir = Temp::new();
        fs::write(dir.0.join("oidc-token-Work.json"), "legacy").unwrap();
        migrate_legacy_cache_names(&dir.0).unwrap();
        assert_eq!(
            fs::read_to_string(cache_path(&dir.0, "Work").unwrap()).unwrap(),
            "legacy"
        );
        assert!(!cache_path(&dir.0, "work").unwrap().exists());
        let mut names = std::collections::HashSet::new();
        for hub in ["Work", "work", "WORK", "wOrk", "w_ork"] {
            let cache = cache_path(&dir.0, hub).unwrap();
            for path in [cache.clone(), cache.with_extension("json.lock")] {
                assert!(names.insert(path.to_string_lossy().to_ascii_lowercase()));
            }
            fs::write(&cache, hub).unwrap();
        }
        migrate_legacy_cache_names(&dir.0).unwrap();
        assert_eq!(
            fs::read_to_string(dir.0.join("oidc-token-work.json")).unwrap(),
            "work"
        );
        assert_eq!(
            fs::read_to_string(cache_path(&dir.0, "Work").unwrap()).unwrap(),
            "Work"
        );
    }

    #[test]
    fn interactive_waiter_reuses_a_short_lived_verified_winner() {
        let dir = Temp::new();
        let provider = Provider::new();
        provider.seed(&dir.0, crate::support::now_ms() / 1000 + 30);
        let mut cache = read(&dir.0);
        let token = sign(&provider.issuer, "subject", None, 30, false);
        cache["id_token"] = json!(token);
        cache["token_sha256"] = json!(hash(&token));
        cache["refresh_token"] = Value::Null;
        fs::write(cache_path(&dir.0, "work").unwrap(), cache.to_string()).unwrap();
        let mut config = provider.config();
        config["reuse_fresh"] = json!(true);
        let value = result(&dir.0, worker(&dir.0, &config, None, 3000));
        assert_eq!(value["token"], token);
        assert_eq!(provider.state.lock().unwrap().authorization_requests, 0);
        assert!(!dir.0.join("browser.py.pid").exists());
    }

    #[test]
    fn verified_publication_rechecks_cancellation_under_both_locks() {
        let dir = Temp::new();
        let external = Temp::new();
        let config_path = external.0.join("profile.json");
        let provider = Provider::new();
        provider.seed(&dir.0, 0);
        let before = read(&dir.0);
        let cancelled = || {
            let lock = config_path.with_extension("json.lock");
            lock.exists()
                && FileLock::try_acquire_exclusive(&lock).unwrap().is_none()
                && ACCOUNT_PUBLICATION.try_lock().is_err()
        };
        let error = super::recover_cancellable(
            (&dir.0, &config_path),
            "work",
            &provider.config(),
            None,
            false,
            false,
            (&cancelled, None),
        )
        .unwrap_err();
        assert!(error.contains("login cancelled"), "{error}");
        assert_eq!(read(&dir.0), before);
    }

    #[test]
    fn refresh_only_writes_wait_for_external_config_and_preserve_identity() {
        let dir = Temp::new();
        let external = Temp::new();
        let config_path = external.0.join("profile.json");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let config = json!({"issuer":issuer,"clientId":"client"});
        let mut cache = json!({"hub_endpoint":"local://","issuer":issuer,"client_id":"client","id_token":"previous","refresh_token":"old","token_sha256":hash("previous"),"expires_at":0,"verified_principal_id":"subject","verified_user":"alice"});
        crate::support::atomic_write_with_mode(
            &cache_path(&dir.0, "work").unwrap(),
            cache.to_string().as_bytes(),
            Some(0o600),
        )
        .unwrap();
        let discovery = json!({"issuer":issuer,"jwks_uri":format!("{issuer}/keys"),"token_endpoint":format!("{issuer}/token")});
        for (response, expected, error) in [
            (
                json!({"refresh_token":"new"}),
                json!("new"),
                "omitted id_token",
            ),
            (
                json!({"error":"invalid_grant"}),
                Value::Null,
                "login required",
            ),
        ] {
            let (done, result) = std::sync::mpsc::channel();
            std::thread::scope(|scope| {
                with_config_lock(&config_path, || {
                    scope.spawn(|| {
                        let outcome = super::recover_cancellable(
                            (&dir.0, &config_path),
                            "work",
                            &config,
                            None,
                            false,
                            false,
                            (&|| false, None),
                        );
                        done.send(outcome).unwrap();
                    });
                    for body in [&discovery, &response] {
                        let mut peer = crate::core::http_boundary::accept_test_client(&listener)?;
                        let mut reader = BufReader::new(&peer);
                        let head =
                            crate::core::http_boundary::read_head(&mut reader, 16384).unwrap();
                        let mut request = vec![0; head.length];
                        reader.read_exact(&mut request).unwrap();
                        if head.method == "POST" {
                            let old = cache["refresh_token"].as_str().unwrap();
                            assert!(String::from_utf8(request)
                                .unwrap()
                                .contains(&format!("refresh_token={old}")));
                        }
                        reply(&mut peer, 200, &body.to_string(), None);
                    }
                    assert!(matches!(
                        result.recv_timeout(Duration::from_millis(100)),
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                    ));
                    assert_eq!(read(&dir.0), cache);
                    Ok(())
                })
                .unwrap();
                let actual = result
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap()
                    .unwrap_err();
                assert!(actual.contains(error), "{actual}");
            });
            cache["refresh_token"] = expected;
            assert_eq!(read(&dir.0), cache);
        }
    }

    #[test]
    fn authorization_parameters_replace_discovery_defaults_without_duplicates() {
        let url = authorization_url("https://id.example.com/auth?tenant=work&scope=x&sc%6fpe=y&client_id=stale&state=stale&prompt=none", &[("scope","openid"),("client_id","client"),("state","fresh")],true).unwrap();
        assert_eq!(
            url.query().unwrap(),
            "tenant=work&scope=openid&client_id=client&state=fresh&prompt=select_account"
        );
    }

    #[test]
    fn pasted_callback_interrupts_an_in_progress_http_header_read() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut slow = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut stream, _) = listener.accept().unwrap();
        slow.write_all(b"GET /callback HTTP/1.1\r\nX-Slow: ")
            .unwrap();
        let target = CallbackTarget {
            redirect: url::Url::parse(&format!(
                "http://{}/callback",
                listener.local_addr().unwrap()
            ))
            .unwrap(),
            state: "fresh".into(),
        };
        let headless = HeadlessCallback::new().unwrap();
        headless
            .start(
                &url::Url::parse("https://id.example.com/authorize").unwrap(),
                &target,
            )
            .unwrap();
        let (settled, result) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let deadline = Deadline {
                    at: Instant::now() + Duration::from_secs(2),
                    cancelled: &|| false,
                    cancellation_fd: None,
                };
                settled
                    .send(callback(&mut stream, &target, Some(&headless), &deadline))
                    .unwrap();
            });
            assert!(headless
                .paste(&format!("{}?state=fresh&code=pasted", target.redirect))
                .unwrap());
            // The peer never closes or finishes its headers. The same callback
            // read must finish well before its 500 ms header deadline.
            assert_eq!(
                result
                    .recv_timeout(Duration::from_millis(400))
                    .unwrap()
                    .unwrap(),
                None
            );
            assert_eq!(headless.take().unwrap().unwrap().unwrap(), "pasted");
        });
    }

    #[test]
    fn progressing_callback_headers_cannot_consume_the_login_deadline() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut sender = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        let slow = std::thread::spawn(move || {
            sender
                .write_all(b"GET /callback?state=ok&code=slow HTTP/1.1\r\nX: ")
                .unwrap();
            for _ in 0..40 {
                if sender.write_all(b"x").is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let _ = sender.write_all(b"\r\n\r\n");
        });
        let deadline = Deadline {
            at: Instant::now() + Duration::from_secs(3),
            cancelled: &|| false,
            cancellation_fd: None,
        };
        let target = CallbackTarget {
            redirect: url::Url::parse(&format!(
                "http://{}/callback",
                listener.local_addr().unwrap()
            ))
            .unwrap(),
            state: "ok".into(),
        };
        assert_eq!(callback(&mut peer, &target, None, &deadline).unwrap(), None);
        drop(peer);
        slow.join().unwrap();
        let mut good = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        good.write_all(b"GET /callback?state=ok&code=fast HTTP/1.1\r\n\r\n")
            .unwrap();
        good.shutdown(std::net::Shutdown::Write).unwrap();
        assert_eq!(
            callback(&mut listener.accept().unwrap().0, &target, None, &deadline)
                .unwrap()
                .as_deref(),
            Some("fast")
        );
    }
}
