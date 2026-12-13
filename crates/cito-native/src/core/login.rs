//! OIDC browser authorization and refresh. Only verified identities enter the token cache.
use super::{
    auth::OidcVerifier,
    identity::hash,
    transport::{http_request, HttpDeadline, HttpResponse, HTTP_TLS},
};
use crate::oidc_constants::OIDC_DEFAULT_SCOPES;
use crate::support::FileLock;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

const LOGIN_TIMEOUT: Duration = Duration::from_secs(45);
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

struct BrowserGuard(Child);
impl BrowserGuard {
    fn check(&mut self) -> Result<(), String> {
        match self.0.try_wait() {
            Ok(Some(status)) if !status.success() => Err(format!(
                "AUTH_UNAVAILABLE: Browser opener exited with {status}"
            )),
            Ok(_) => Ok(()),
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

pub(super) struct Settings {
    issuer: String,
    client: String,
    port: u16,
    scopes: Option<String>,
}
impl Settings {
    pub(super) fn new(config: &Value) -> Result<Self, String> {
        let mut config = config.clone();
        super::config::canonicalize_hub_aliases(&mut config);
        let issuer = config
            .get("issuer")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or("INVALID_INPUT: issuer required")?;
        crate::plugins::validate_oidc_url(issuer, true)
            .map_err(|error| format!("INVALID_INPUT: {error}"))?;
        let client = config
            .get("clientId")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or("INVALID_INPUT: clientId required")?;
        if !super::auth::valid_client_id(client) {
            return Err("INVALID_INPUT: Invalid clientId".into());
        }
        let port = match super::config::redirect_port(&config)? {
            Some(port) => port,
            None => crate::plugins::parse_redirect_port(
                std::env::var("CITO_OIDC_REDIRECT_PORT").ok().as_deref(),
            )?
            .unwrap_or(0),
        };
        let scopes = config
            .get("scopes")
            .map(|value| {
                let scopes: Vec<_> = value
                    .as_array()
                    .ok_or("INVALID_INPUT: scopes must be an array")?
                    .iter()
                    .map(|scope| {
                        scope
                            .as_str()
                            .filter(|scope| {
                                !scope.is_empty()
                                    && scope
                                        .bytes()
                                        .all(|b| matches!(b, 0x21 | 0x23..=0x5b | 0x5d..=0x7e))
                            })
                            .ok_or("INVALID_INPUT: Invalid OIDC scope")
                    })
                    .collect::<Result<_, _>>()?;
                if !scopes.contains(&"openid") {
                    return Err("INVALID_INPUT: OIDC scopes must include openid");
                }
                Ok(scopes.join(" "))
            })
            .transpose()?;
        Ok(Self {
            issuer: issuer.to_owned(),
            client: client.to_owned(),
            port,
            scopes,
        })
    }
    fn scopes(&self, discovery: &Value) -> Result<String, String> {
        let supported = discovery
            .get("scopes_supported")
            .map(|value| {
                value
                    .as_array()
                    .and_then(|values| values.iter().map(Value::as_str).collect::<Option<Vec<_>>>())
                    .ok_or("AUTH_UNAVAILABLE: Invalid scopes_supported")
            })
            .transpose()?;
        if supported
            .as_ref()
            .is_some_and(|values| !values.contains(&"openid"))
        {
            return Err("AUTH_UNAVAILABLE: OIDC provider does not support openid".into());
        }
        Ok(self.scopes.clone().unwrap_or_else(|| {
            OIDC_DEFAULT_SCOPES
                .into_iter()
                .filter(|scope| {
                    supported
                        .as_ref()
                        .is_none_or(|values| values.contains(scope))
                })
                .collect::<Vec<_>>()
                .join(" ")
        }))
    }
}

fn cache_path(dir: &Path, hub: &str) -> Result<PathBuf, String> {
    if !crate::plugins::validate_hub_name(hub) {
        return Err("INVALID_INPUT: Invalid hub name".into());
    }
    Ok(dir.join(format!("oidc-token-{hub}.json")))
}
fn read_cache(path: &Path, settings: &Settings) -> std::io::Result<Option<Value>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if file.metadata()?.permissions().mode() & 0o777 != 0o600 {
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
    if cache["issuer"] != settings.issuer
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
fn fresh(cache: &Value) -> bool {
    cache["expires_at"]
        .as_f64()
        .is_some_and(|expires| expires > (crate::plugins::now_ms() / 1000 + 60) as f64)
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
    Ok((token.to_owned(), identity))
}

pub fn offline_identity(dir: &Path, hub: &str, config: &Value) -> Option<Value> {
    let settings = Settings::new(config).ok()?;
    let cache = read_cache(&cache_path(dir, hub).ok()?, &settings).ok()??;
    // Presentation only: a decoded payload cannot establish a principal or grant access.
    // Older caches may have stored the subject as the username.
    let principal = cache["verified_principal_id"].as_str()?;
    let token = cache["id_token"].as_str()?;
    let owner = jsonwebtoken::decode_header(token)
        .ok()
        .and_then(|_| unverified_payload(token).ok())
        .and_then(|claims| {
            let sub = claims["sub"].as_str().filter(|s| !s.trim().is_empty())?;
            let canonical = format!("oidc:{}|{sub}", settings.issuer);
            (claims["iss"] == settings.issuer
                && super::auth::principal_ids_equal(principal, &canonical))
            .then(|| super::auth::owner_user(&claims, &canonical))
        });
    Some(
        json!({"principal_id":principal,"owner_user":owner.as_deref().unwrap_or(cache["verified_user"].as_str()?),"oidc":true}),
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
    crate::plugins::validate_oidc_url(raw, false)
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

fn publish(path: &Path, cache: &Value, deadline: &Deadline<'_>) -> Result<(), String> {
    deadline.remaining()?;
    if !cache["id_token"]
        .as_str()
        .is_some_and(super::config::valid_hub_token)
    {
        return Err("UNAUTHORIZED: Invalid OIDC bearer token".into());
    }
    let _publication = ACCOUNT_PUBLICATION
        .lock()
        .map_err(|_| "Login lock poisoned")?;
    write_cache(path, cache, deadline, || {
        if cache["expires_at"]
            .as_f64()
            .is_none_or(|exp| exp <= crate::plugins::now_ms() as f64 / 1000.0)
        {
            return Err("UNAUTHORIZED: OIDC id_token already expired".into());
        }
        Ok(())
    })
}

fn write_cache(
    path: &Path,
    cache: &Value,
    deadline: &Deadline<'_>,
    validate: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let data = cache.to_string();
    if data.len() as u64 > MAX_JSON {
        return Err("AUTH_UNAVAILABLE: OIDC token cache exceeds 1 MiB".into());
    }
    crate::support::atomic_write_checked(path, data.as_bytes(), Some(0o600), || {
        deadline.remaining()?;
        validate()
    })
}

/// Recover a rejected bearer generation even if its JWT has not expired. Callers must pass
/// the hash of the bearer that actually received 401, never the subsequently reloaded cache.
pub fn recover_cancellable(
    dir: &Path,
    hub: &str,
    config: &Value,
    rejected_hash: Option<&str>,
    interactive: bool,
    force_account_select: bool,
    (cancelled, cancellation_fd): (&dyn Fn() -> bool, Option<i32>),
) -> Result<LoginResult, String> {
    let deadline = Deadline {
        at: Instant::now() + LOGIN_TIMEOUT,
        cancelled,
        cancellation_fd,
    };
    recover_inner(
        dir,
        hub,
        &Settings::new(config)?,
        rejected_hash,
        interactive,
        force_account_select,
        &deadline,
    )
}
fn recover_inner(
    dir: &Path,
    hub: &str,
    settings: &Settings,
    rejected: Option<&str>,
    interactive: bool,
    force_account_select: bool,
    deadline: &Deadline<'_>,
) -> Result<LoginResult, String> {
    deadline.remaining()?;
    let path = cache_path(dir, hub)?;
    let lock_path = path.with_extension("json.lock");
    let read = || match read_cache(&path, settings) {
        Ok(cache) => Ok(cache),
        Err(e) if interactive && e.kind() == io::ErrorKind::PermissionDenied => Ok(None),
        Err(e) => Err(format!("AUTH_UNAVAILABLE: Cannot read OIDC cache: {e}")),
    };
    let mut discovery = None;
    let (mut old, discovery, _cache_lock) = loop {
        deadline.remaining()?;
        let old = read()?;
        if let Some(cache) = old.as_ref().filter(|cache| {
            !force_account_select && fresh(cache) && cache["token_sha256"].as_str() != rejected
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
    let refreshed = if let Some(cache) = old.as_mut().filter(|_| !force_account_select) {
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
                TokenResponse::Tokens(body) => Some(body),
                TokenResponse::InvalidGrant => {
                    // Retire only the rejected refresh credential, even if the cached
                    // ID token has expired. The verified offline identity stays intact.
                    cache["refresh_token"] = Value::Null;
                    write_cache(&path, cache, deadline, || Ok(()))?;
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
            // /tmp is host-local and independent of each process's HOME, stateDir and TMPDIR.
            // SAFETY: geteuid has no preconditions and does not access Rust memory.
            let uid = unsafe { libc::geteuid() };
            let lock_path = PathBuf::from(format!(
                "/tmp/cito-oidc-callback-{uid}-{}.lock",
                settings.port
            ));
            _port_lock = Some(deadline.lock(&lock_path)?);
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
        let mut url = url::Url::parse(&authorization).map_err(|e| e.to_string())?;
        if force_account_select {
            let pairs: Vec<_> = url
                .query_pairs()
                .into_owned()
                .filter(|(name, _)| name != "prompt")
                .collect();
            url.query_pairs_mut()
                .clear()
                .extend_pairs(pairs)
                .append_pair("prompt", "select_account");
        }
        url.query_pairs_mut().extend_pairs([
            ("response_type", "code"),
            ("client_id", settings.client.as_str()),
            ("redirect_uri", redirect.as_str()),
            ("scope", scopes.as_str()),
            ("state", state.as_str()),
            ("nonce", request_nonce.as_str()),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
        ]);
        let opener = std::env::var("CITO_BROWSER_BIN").unwrap_or_else(|_| {
            if cfg!(target_os = "macos") {
                "/usr/bin/open".into()
            } else {
                "xdg-open".into()
            }
        });
        deadline.remaining()?;
        let mut browser = BrowserGuard(
            std::process::Command::new(opener)
                .arg(url.as_str())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("AUTH_UNAVAILABLE: Cannot open browser: {e}"))?,
        );
        let mut browser_exit = crate::support::child_exit_fd(browser.0.id()).ok();
        let code = loop {
            deadline.remaining()?;
            browser.check()?;
            match listener.accept() {
                Ok((mut stream, _)) => {
                    if let Some(code) = callback(&mut stream, &state, deadline)? {
                        break code;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    let mut fds = vec![libc::pollfd {
                        fd: listener.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    }];
                    if let Some(exit) = &browser_exit {
                        fds.push(libc::pollfd {
                            fd: exit.as_raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        });
                    }
                    deadline.wait(&mut fds, deadline.at)?;
                    if browser_exit.is_some() && fds[1].revents != 0 {
                        browser.check()?;
                        browser_exit = None;
                    }
                }
                Err(error) => return Err(format!("AUTH_UNAVAILABLE: OIDC callback: {error}")),
            }
        };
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
    let (identity, claims) = verifier.verify_with_deadline(token, deadline.http_deadline())?;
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
                .or(previous["refresh_token"].as_str()),
            carried,
        )
    };
    let mut cache = json!({"issuer":settings.issuer,"client_id":settings.client,"id_token":token,"refresh_token":refresh,"token_sha256":hash(token),"expires_at":claims["exp"],"verified_principal_id":identity["principal_id"],"verified_user":identity["owner_user"]});
    if let Some(nonce) = carried_nonce {
        cache["original_nonce"] = json!(nonce);
    }
    publish(&path, &cache, deadline)?;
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

fn callback(
    stream: &mut TcpStream,
    state: &str,
    deadline: &Deadline<'_>,
) -> Result<Option<String>, String> {
    // Darwin can inherit O_NONBLOCK from the accepting listener; timeouts need blocking I/O.
    stream
        .set_nonblocking(false)
        .map_err(|error| error.to_string())?;
    let mut headers = Vec::new();
    let mut chunk = [0; 1024];
    let line = loop {
        let room = (16 * 1024 - headers.len()).min(chunk.len());
        if room == 0 {
            break None;
        }
        stream
            .set_read_timeout(Some(deadline.remaining()?.min(Duration::from_millis(100))))
            .map_err(|e| e.to_string())?;
        let count = match stream.read(&mut chunk[..room]) {
            Ok(0) | Err(_) if headers.is_empty() => return Ok(None),
            Ok(0) | Err(_) => break None,
            Ok(count) => count,
        };
        let start = headers.len().saturating_sub(3);
        headers.extend_from_slice(&chunk[..count]);
        let tail = &headers[start..];
        if tail.windows(4).any(|w| w == b"\r\n\r\n") || tail.windows(2).any(|w| w == b"\n\n") {
            break headers
                .split_inclusive(|b| *b == b'\n')
                .next()
                .filter(|line| line.len() <= 8192);
        }
    };
    let parsed = line
        .and_then(|line| std::str::from_utf8(line).ok())
        .and_then(|line| {
            let mut words = line.split_whitespace();
            if words.next()? != "GET" {
                return None;
            }
            let target = words.next()?.strip_prefix('/')?;
            url::Url::parse(&format!("http://127.0.0.1/{target}")).ok()
        });
    enum Callback {
        Unrelated,
        Malformed,
        Denied,
        ProviderError,
        Code(String),
    }
    let outcome = parsed.as_ref().map_or(Callback::Unrelated, |url| {
        let values = |name: &str| {
            url.query_pairs()
                .filter(|(key, _)| key == name)
                .map(|(_, value)| value)
                .collect::<Vec<_>>()
        };
        // A stray browser request must not be able to end someone else's login.
        if url.path() != "/callback" || values("state").as_slice() != [state] {
            return Callback::Unrelated;
        }
        match (values("code").as_slice(), values("error").as_slice()) {
            ([code], []) if !code.trim().is_empty() => Callback::Code(code.to_string()),
            ([], [error]) if error == "access_denied" => Callback::Denied,
            ([], [error]) if !error.trim().is_empty() => Callback::ProviderError,
            _ => Callback::Malformed,
        }
    });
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
        Callback::Unrelated | Callback::Malformed => (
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
    stream
        .set_write_timeout(Some(deadline.remaining()?.min(Duration::from_millis(100))))
        .map_err(|e| e.to_string())?;
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.flush();
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let drain_until = Instant::now() + deadline.remaining()?.min(Duration::from_millis(50));
    // Darwin can reject socket-option changes after the half-close. Poll the
    // sole reader against one absolute deadline instead of resetting its timeout.
    let mut socket = [libc::pollfd {
        fd: stream.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    }];
    while Instant::now() < drain_until
        && crate::support::poll_until(&mut socket, Some(drain_until)) == Ok(true)
    {
        if !matches!(stream.read(&mut chunk), Ok(n) if n > 0) {
            break;
        }
    }
    deadline.remaining()?;
    match outcome {
        Callback::Code(code) => Ok(Some(code)),
        Callback::Unrelated => Ok(None),
        Callback::Denied => Err("UNAUTHORIZED: OIDC login cancelled".into()),
        Callback::ProviderError => {
            Err("AUTH_UNAVAILABLE: The identity provider could not complete sign-in".into())
        }
        Callback::Malformed => {
            Err("INVALID_INPUT: Invalid sign-in callback. Start a new sign-in from Cito.".into())
        }
    }
}

#[cfg(test)]
#[path = "../../tests/hub/login_cases.rs"]
mod tests;
