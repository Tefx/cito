//! HTTP authentication. Only cryptographically verified OIDC principals enter the engine.
use super::http_boundary::{authority, host_matches_ip, strict_url, validate_content_type};
use super::http_client::{http_request, HttpDeadline, HTTP_TLS};
use super::primitives::{valid_client_id, CITO_VERSION};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use jsonwebtoken::{decode, decode_header, jwk::JwkSet, Algorithm, DecodingKey, Validation};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use url::Host;

pub fn env_value(key: &str) -> Option<String> {
    let value = std::env::var(key).ok()?;
    if matches!(key, "CITO_HUB_TOKEN" | "CITO_OIDC_CLIENT_ID") {
        return Some(value);
    }
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

pub use super::identity::principal_ids_equal;
/// `principal` must come from verified authentication or the trusted local boundary.
pub fn principal_matches(stored: &str, principal: &Value) -> bool {
    ["principal_id", "legacy_principal_id"]
        .into_iter()
        .any(|key| {
            principal[key]
                .as_str()
                .is_some_and(|id| principal_ids_equal(stored, id))
        })
}

/// Public account facts for the authenticated caller, independent of channel availability.
/// Do not expose the verifier's token metadata or derive privileges from display names.
pub(super) fn account_status(principal: &Value, can_configure_hub: bool) -> Value {
    json!({"principal_id":principal["principal_id"], "sub":principal["sub"], "can_configure_hub":can_configure_hub})
}

fn validate_oidc_endpoint(value: &str, setting: &str, issuer: bool) -> Result<(), String> {
    crate::core::primitives::validate_oidc_url(value, issuer)
        .map(|_| ())
        .map_err(|error| {
            format!("{setting} must use HTTPS with valid OIDC URL components: {error}")
        })
}

fn signing_key(key: &jsonwebtoken::jwk::Jwk, algorithm: Algorithm) -> Result<(), &'static str> {
    use jsonwebtoken::jwk::{
        AlgorithmParameters as Key, EllipticCurve, KeyOperations, PublicKeyUse,
    };
    if key
        .common
        .public_key_use
        .as_ref()
        .is_some_and(|u| *u != PublicKeyUse::Signature)
        || key
            .common
            .key_operations
            .as_ref()
            .is_some_and(|ops| !ops.contains(&KeyOperations::Verify))
    {
        return Err("AUTHORIZATION_VIOLATION: JWK is not a verification key");
    }
    let compatible = match (&key.algorithm, algorithm) {
        (
            Key::RSA(_),
            Algorithm::RS256 | Algorithm::RS384 | Algorithm::RS512 | Algorithm::PS256,
        ) => true,
        (Key::EllipticCurve(ec), Algorithm::ES256) => ec.curve == EllipticCurve::P256,
        (Key::EllipticCurve(ec), Algorithm::ES384) => ec.curve == EllipticCurve::P384,
        (Key::OctetKeyPair(key), Algorithm::EdDSA) => key.curve == EllipticCurve::Ed25519,
        _ => false,
    };
    if !compatible
        || key
            .common
            .key_algorithm
            .is_some_and(|alg| format!("{alg:?}") != format!("{algorithm:?}"))
    {
        return Err("AUTHORIZATION_VIOLATION: JWT key algorithm mismatch");
    }
    Ok(())
}

#[derive(Default)]
struct KeyCache {
    keys: Option<JwkSet>,
    refresh_at: Option<Instant>,
    loaded_at: Option<Instant>,
    refreshing: bool,
    unavailable: bool,
}

fn validate_token_times(claims: &Value, now: u64) -> Result<(), String> {
    let now = now as f64;
    // jose's baseline is strict exp > now - 30. jsonwebtoken accepts equality,
    // so retain the explicit boundary and numeric-type checks after verification.
    if claims["exp"].as_f64().is_none_or(|exp| exp <= now - 30.0)
        || claims
            .get("nbf")
            .is_some_and(|v| v.as_f64().is_none_or(|nbf| nbf > now + 30.0))
    {
        return Err("AUTHORIZATION_VIOLATION: token is expired or not yet valid".into());
    }
    Ok(())
}

pub struct OidcVerifier {
    issuer: String,
    client_id: String,
    required_roles: Vec<String>,
    mcp_audiences: Vec<String>,
    cache: Mutex<KeyCache>,
    refreshed: Condvar,
    key_lifetime: Duration,
    refresh_cooldown: Duration,
    tls: Arc<rustls::ClientConfig>,
    jwks_uri: Option<String>,
}

impl OidcVerifier {
    pub fn new(issuer: &str, client_id: &str) -> Result<Self, String> {
        let cooldown = env_value("CITO_JWKS_COOLDOWN_MS")
            .and_then(|s| s.parse().ok())
            .map(Duration::from_millis)
            .unwrap_or(Duration::from_secs(60));
        Self::with_cache_policy(issuer, client_id, Duration::from_secs(300), cooldown)
    }

    fn with_cache_policy(
        issuer: &str,
        client_id: &str,
        key_lifetime: Duration,
        refresh_cooldown: Duration,
    ) -> Result<Self, String> {
        validate_oidc_endpoint(issuer, "CITO_OIDC_ISSUER", true)
            .map_err(|e| format!("INVALID_INPUT: {e}"))?;
        if !valid_client_id(client_id) {
            return Err("INVALID_INPUT: Invalid CITO_OIDC_CLIENT_ID".into());
        }
        Ok(Self {
            issuer: issuer.into(),
            client_id: client_id.into(),
            required_roles: Vec::new(),
            mcp_audiences: Vec::new(),
            cache: Mutex::new(KeyCache::default()),
            refreshed: Condvar::new(),
            key_lifetime,
            refresh_cooldown,
            tls: HTTP_TLS.clone(),
            jwks_uri: None,
        })
    }

    pub(super) fn with_jwks_uri(mut self, uri: String) -> Self {
        self.jwks_uri = Some(uri);
        self
    }

    fn check_deadline(deadline: Option<HttpDeadline<'_>>) -> Result<(), String> {
        if let Some(deadline) = deadline {
            if deadline.cancelled.is_some_and(|check| check()) {
                return Err("OIDC_LOGIN_TIMEOUT: OIDC login cancelled".into());
            }
            if Instant::now() >= deadline.at {
                return Err("OIDC_LOGIN_TIMEOUT: OIDC verification deadline exceeded".into());
            }
        }
        Ok(())
    }

    fn get_json(
        &self,
        raw: &str,
        setting: &str,
        endpoint: &str,
        deadline: Option<HttpDeadline<'_>>,
    ) -> Result<Value, String> {
        validate_oidc_endpoint(raw, setting, false)
            .map_err(|e| format!("AUTH_UNAVAILABLE: {e}"))?;
        let at = Instant::now() + Duration::from_secs(5);
        let deadline = match deadline {
            Some(deadline) => HttpDeadline {
                at: at.min(deadline.at),
                ..deadline
            },
            None => HttpDeadline::uncancelled(at),
        };
        let request_failed = || format!("AUTH_UNAVAILABLE: {endpoint} request failed");
        let url = url::Url::parse(raw).map_err(|_| request_failed())?;
        let response = http_request(&url, "GET", &[], None, deadline, &self.tls)
            .map_err(|_| request_failed())?;
        if response.status != 200 {
            return Err(if response.status >= 400 {
                request_failed()
            } else {
                format!("AUTH_UNAVAILABLE: {endpoint} did not return HTTP 200")
            });
        }
        let invalid = || format!("AUTH_UNAVAILABLE: Invalid {endpoint} JSON");
        let bytes = response.read_body(1_048_576).map_err(|_| invalid())?;
        serde_json::from_slice(&bytes).map_err(|_| invalid())
    }

    fn refresh(&self, deadline: Option<HttpDeadline<'_>>) -> Result<JwkSet, String> {
        let discovery;
        let uri = if let Some(uri) = &self.jwks_uri {
            uri
        } else {
            discovery = self.get_json(
                &format!(
                    "{}/.well-known/openid-configuration",
                    self.issuer.trim_end_matches('/')
                ),
                "CITO_OIDC_ISSUER discovery URL",
                "OIDC discovery",
                deadline,
            )?;
            if discovery["issuer"] != self.issuer {
                return Err("AUTH_UNAVAILABLE: discovery issuer mismatch".into());
            }
            discovery["jwks_uri"]
                .as_str()
                .ok_or("AUTH_UNAVAILABLE: missing OIDC jwks_uri")?
        };
        let mut document = self.get_json(uri, "OIDC jwks_uri", "JWKS", deadline)?;
        let keys = document
            .get_mut("keys")
            .and_then(Value::as_array_mut)
            .ok_or("AUTH_UNAVAILABLE: Invalid JWKS JSON")?;
        // An explicitly empty set revokes all keys. A non-empty but unreadable
        // publication is a failed refresh, not a revocation or a new cache epoch.
        let empty = keys.is_empty();
        let keys: Vec<_> = std::mem::take(keys)
            .into_iter()
            .filter_map(|key| serde_json::from_value(key).ok())
            .filter(|key| DecodingKey::from_jwk(key).is_ok())
            .collect();
        if !empty && keys.is_empty() {
            return Err("AUTH_UNAVAILABLE: No parseable keys in JWKS".into());
        }
        Ok(JwkSet { keys })
    }

    fn verification_key(
        &self,
        header: &jsonwebtoken::Header,
        deadline: Option<HttpDeadline<'_>>,
        mut refresh_after: Option<Instant>,
    ) -> Result<(jsonwebtoken::jwk::Jwk, Instant), String> {
        let mut attempted = false;
        loop {
            Self::check_deadline(deadline)?;
            let mut cache = self
                .cache
                .lock()
                .map_err(|_| "AUTH_UNAVAILABLE: key cache poisoned")?;
            let mut rejected = "AUTHORIZATION_VIOLATION: unknown JWT kid";
            if let Some(at) = cache
                .loaded_at
                .filter(|at| Some(*at) > refresh_after && at.elapsed() < self.key_lifetime)
            {
                if let Some(keys) = &cache.keys {
                    let mut selected = None;
                    for key in keys
                        .keys
                        .iter()
                        .filter(|key| header.kid.is_none() || key.common.key_id == header.kid)
                    {
                        match signing_key(key, header.alg) {
                            Ok(()) if selected.is_some() => {
                                rejected = "AUTHORIZATION_VIOLATION: ambiguous JWT signing key";
                                selected = None;
                                break;
                            }
                            Ok(()) => selected = Some(key),
                            Err(reason) if header.kid.is_some() => rejected = reason,
                            Err(_) => {}
                        }
                    }
                    if let Some(key) = selected {
                        return Ok((key.clone(), at));
                    }
                }
            }
            if cache.refreshing {
                let _cache = if let Some(deadline) = deadline {
                    let remaining = deadline.at.saturating_duration_since(Instant::now());
                    self.refreshed
                        .wait_timeout(cache, remaining.min(Duration::from_millis(50)))
                        .map_err(|_| "AUTH_UNAVAILABLE: key cache poisoned")?
                        .0
                } else {
                    self.refreshed
                        .wait(cache)
                        .map_err(|_| "AUTH_UNAVAILABLE: key cache poisoned")?
                };
                continue;
            }
            if attempted
                || cache
                    .refresh_at
                    .is_some_and(|at| at.elapsed() < self.refresh_cooldown)
            {
                return Err(if cache.unavailable
                    || cache
                        .loaded_at
                        .is_none_or(|at| at.elapsed() >= self.key_lifetime)
                {
                    "AUTH_UNAVAILABLE: OIDC keys unavailable; refresh cooldown active"
                } else {
                    rejected
                }
                .into());
            }
            attempted = true;
            cache.refreshing = true;
            cache.refresh_at = Some(Instant::now());
            drop(cache);
            // Network I/O owns no cache lock; cached-key verification stays available.
            let refreshed = self.refresh(deadline);
            let interrupted = Self::check_deadline(deadline);
            cache = self
                .cache
                .lock()
                .map_err(|_| "AUTH_UNAVAILABLE: key cache poisoned")?;
            cache.refreshing = false;
            if let Err(error) = interrupted {
                cache.refresh_at = None;
                self.refreshed.notify_all();
                return Err(error);
            }
            match refreshed {
                Ok(keys) => {
                    cache.keys = Some(keys);
                    cache.loaded_at = Some(Instant::now());
                    refresh_after = None;
                    cache.unavailable = false;
                }
                Err(error) => {
                    cache.unavailable = true;
                    self.refreshed.notify_all();
                    return Err(error);
                }
            }
            self.refreshed.notify_all();
        }
    }

    pub fn verify(&self, token: &str) -> Result<Value, String> {
        self.verify_request(token, false, &super::signals::shutdown_requested)
    }

    /// The audience set comes exclusively from operator configuration.
    pub fn verify_mcp(&self, token: &str) -> Result<Value, String> {
        self.verify_request(token, true, &super::signals::shutdown_requested)
    }

    fn verify_request(
        &self,
        token: &str,
        mcp: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        if mcp && self.mcp_audiences.is_empty() {
            return Err("AUTH_UNAVAILABLE: MCP requires CITO_HUB_PUBLIC_URL in oidc mode".into());
        }
        let deadline = HttpDeadline {
            at: Instant::now() + Duration::from_secs(10),
            connect_at: None,
            cancelled: Some(cancelled),
        };
        let result = self.verify_inner(
            token,
            Some(deadline),
            mcp.then_some(self.mcp_audiences.as_slice()),
        );
        deadline
            .check()
            .map_err(|_| "AUTH_UNAVAILABLE: OIDC verification interrupted")?;
        result.map(|(mut identity, claims)| {
            let is_mcp = |aud: &Value| {
                aud.as_str().is_some_and(|aud| {
                    self.mcp_audiences
                        .iter()
                        .any(|configured| configured == aud)
                })
            };
            if mcp
                || is_mcp(&claims["aud"])
                || claims["aud"]
                    .as_array()
                    .is_some_and(|auds| auds.iter().any(is_mcp))
            {
                identity["management_mcp"] = json!(true);
            }
            identity
        })
    }

    pub(super) fn verify_with_deadline(
        &self,
        token: &str,
        deadline: HttpDeadline<'_>,
    ) -> Result<(Value, Value), String> {
        Self::check_deadline(Some(deadline))?;
        let result = self.verify_inner(token, Some(deadline), None);
        Self::check_deadline(Some(deadline))?;
        result
    }

    fn verify_inner(
        &self,
        token: &str,
        deadline: Option<HttpDeadline<'_>>,
        mcp_audiences: Option<&[String]>,
    ) -> Result<(Value, Value), String> {
        if !super::config::valid_hub_token(token) {
            return Err("AUTHORIZATION_VIOLATION: invalid bearer token".into());
        }
        let invalid = "AUTHORIZATION_VIOLATION: invalid JWT header";
        let header = decode_header(token).map_err(|_| invalid)?;
        // The library header does not expose JOSE critical extensions.
        let (raw_header, _) = token.split_once('.').ok_or(invalid)?;
        let extensions: Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(raw_header).map_err(|_| invalid)?)
                .map_err(|_| invalid)?;
        let unsupported_type = if mcp_audiences.is_some() {
            extensions.get("typ").is_some_and(|typ| {
                !matches!(
                    typ.as_str(),
                    Some("JWT" | "jwt" | "at+jwt" | "application/at+jwt")
                )
            })
        } else {
            header.typ.as_deref().is_some_and(|typ| {
                typ.eq_ignore_ascii_case("at+jwt") || typ.eq_ignore_ascii_case("application/at+jwt")
            })
        };
        if extensions.get("crit").is_some() || unsupported_type {
            return Err("AUTHORIZATION_VIOLATION: unsupported JWT header".into());
        }
        if !matches!(
            header.alg,
            Algorithm::RS256
                | Algorithm::RS384
                | Algorithm::RS512
                | Algorithm::PS256
                | Algorithm::ES256
                | Algorithm::ES384
                | Algorithm::EdDSA
        ) {
            return Err("AUTHORIZATION_VIOLATION: unsupported JWT algorithm".into());
        }
        if header.kid.as_deref() == Some("") {
            return Err("AUTHORIZATION_VIOLATION: empty JWT kid".into());
        }
        let (jwk, loaded_at) = self.verification_key(&header, deadline, None)?;
        let decoding_key = |jwk: &jsonwebtoken::jwk::Jwk| -> Result<DecodingKey, String> {
            DecodingKey::from_jwk(jwk)
                .map_err(|_| "AUTHORIZATION_VIOLATION: invalid verification key".into())
        };
        let key = decoding_key(&jwk)?;
        let mut validation = Validation::new(header.alg);
        validation.set_issuer(&[&self.issuer]);
        validation.set_audience(mcp_audiences.unwrap_or(std::slice::from_ref(&self.client_id)));
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        validation.validate_nbf = true;
        validation.leeway = 30;
        let decoded = decode::<Value>(token, &key, &validation);
        let decoded = if decoded
            .as_ref()
            .is_err_and(|e| matches!(e.kind(), jsonwebtoken::errors::ErrorKind::InvalidSignature))
        {
            let (refreshed, _) = self.verification_key(&header, deadline, Some(loaded_at))?;
            let key = decoding_key(&refreshed)?;
            decode::<Value>(token, &key, &validation)
        } else {
            decoded
        };
        let claims = decoded
            .map_err(|_| "AUTHORIZATION_VIOLATION: invalid JWT signature or claims")?
            .claims;
        if mcp_audiences.is_some() {
            // Even a multi-audience token accepted by the desktop client must not cross over.
            let desktop = |aud: &Value| aud.as_str() == Some(&self.client_id);
            if claims.get("nonce").is_some()
                || desktop(&claims["aud"])
                || claims["aud"]
                    .as_array()
                    .is_some_and(|aud| aud.iter().any(desktop))
            {
                return Err("AUTHORIZATION_VIOLATION: desktop token not accepted for MCP".into());
            }
        } else if (claims["aud"].as_array().is_some_and(|aud| aud.len() > 1)
            || claims.get("azp").is_some())
            && claims["azp"].as_str() != Some(self.client_id.as_str())
        {
            return Err("AUTHORIZATION_VIOLATION: invalid authorized party".into());
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| "AUTH_UNAVAILABLE: invalid system clock")?
            .as_secs();
        validate_token_times(&claims, now)?;
        if claims["iat"]
            .as_f64()
            .is_none_or(|iat| mcp_audiences.is_some() && iat > now as f64 + 30.0)
        {
            return Err("AUTHORIZATION_VIOLATION: missing or invalid JWT iat".into());
        }
        if claims["iss"].as_str() != Some(self.issuer.as_str()) {
            return Err("AUTHORIZATION_VIOLATION: invalid issuer".into());
        }
        let sub = claims["sub"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or("AUTHORIZATION_VIOLATION: missing subject")?;
        if !self.required_roles.is_empty()
            && !claims["roles"].as_array().is_some_and(|roles| {
                roles.iter().any(|role| {
                    let name = match role {
                        Value::String(name) => Some(name.as_str()),
                        Value::Object(obj)
                            if matches!(
                                obj.get("isEnabled"),
                                None | Some(Value::Null | Value::Bool(true))
                            ) =>
                        {
                            obj.get("name").and_then(Value::as_str)
                        }
                        _ => None,
                    };
                    name.map(str::trim)
                        .is_some_and(|name| self.required_roles.iter().any(|role| role == name))
                })
            })
        {
            return Err("FORBIDDEN: Account lacks required OIDC role".into());
        }
        let owner = owner_user(&claims, sub);
        let identity = json!({"principal_id": format!("oidc:{}|{}", self.issuer, sub), "owner_user": owner, "sub": sub, "oidc": true, "token_expires_at":claims["exp"], "legacy_principal_id":format!("{}#{}",self.issuer,sub)});
        Ok((identity, claims))
    }
}

fn owner_user(claims: &Value, sub: &str) -> String {
    let owner = claims["preferred_username"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            claims[crate::oidc_constants::OIDC_EMAIL_CLAIM]
                .as_str()
                .and_then(|s| s.split_once('@').map(|x| x.0))
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or(sub);
    let owner: String = owner
        .trim()
        .to_lowercase()
        .chars()
        .take(64)
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    owner
}

#[cfg(test)]
mod owner_tests {
    use super::*;
    #[test]
    fn blank_username_and_email_fall_back_to_nonempty_subject() {
        assert_eq!(
            owner_user(
                &json!({"preferred_username":"  ","email":" @example.com"}),
                " Subject "
            ),
            "subject"
        );
        assert_eq!(
            owner_user(
                &json!({"preferred_username":"  ","email":" Alice @example.com"}),
                "subject"
            ),
            "alice"
        );
        assert_eq!(
            owner_user(&json!({"preferred_username":" Bob "}), "subject"),
            "bob"
        );
    }
}

#[cfg(test)]
mod tests {
    include!("../../tests/hub/auth_cases.rs");

    #[test]
    fn listener_shutdown_interrupts_an_inflight_jwks_fetch() {
        use std::{
            io::{Read, Write},
            net::{TcpListener, TcpStream},
        };
        let keys = TcpListener::bind("127.0.0.1:0").unwrap();
        let issuer = format!("http://{}", keys.local_addr().unwrap());
        let mut auth =
            HubAuth::new("oidc", None, Some(issuer.clone()), Some("client".into())).unwrap();
        auth.verifier = Some(
            auth.verifier
                .take()
                .unwrap()
                .with_jwks_uri(format!("{issuer}/keys")),
        );
        let dir = std::env::temp_dir().join(crate::support::random_uuid_v4());
        let hub = crate::hub::HubEngine::open(&dir).unwrap();
        let server = hub.start_server("127.0.0.1", 0, auth).unwrap();
        let (_, signer) = key_material(Algorithm::RS256);
        let token = encode(
            &Header::new(Algorithm::RS256),
            &json!({"sub":"alice"}),
            &signer,
        )
        .unwrap();
        let mut request = TcpStream::connect(server.address).unwrap();
        write!(
            request,
            "GET /v1/events HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\n\r\n",
            server.address
        )
        .unwrap();
        let mut blocked = crate::core::http_boundary::accept_test_client(&keys).unwrap();
        blocked
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut bytes = [0; 10];
        blocked.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"GET /keys ");
        let start = Instant::now();
        server.shutdown();
        assert!(start.elapsed() < Duration::from_secs(1));
        blocked.read_to_end(&mut Vec::new()).unwrap();
        hub.shutdown();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unreadable_jwks_preserves_verified_cache_and_rotation_recovers() {
        let (key, signer) = key_material(Algorithm::RS256);
        let server = key_server(json!({"keys":[key]}));
        let verifier = OidcVerifier::with_cache_policy(
            &server.issuer,
            "client",
            Duration::from_secs(60),
            Duration::ZERO,
        )
        .unwrap();
        let now = crate::support::now_ms() / 1000;
        let claims =
            json!({"iss":server.issuer,"aud":"client","sub":"alice","iat":now,"exp":now+60});
        let sign = |kid: &str| {
            let mut header = Header::new(Algorithm::RS256);
            header.kid = Some(kid.into());
            encode(&header, &claims, &signer).unwrap()
        };
        let old = sign("test-key");
        let rotated = sign("rotated");
        verifier.verify(&old).unwrap();
        let mut bad = key.clone();
        bad["kid"] = json!("rotated");
        bad["n"] = json!("!");
        for document in [json!({"keys":[{}]}), json!({"keys":[bad]})] {
            *server.keys.lock().unwrap() = document;
            assert!(verifier
                .verify(&rotated)
                .unwrap_err()
                .starts_with("AUTH_UNAVAILABLE:"));
            verifier.verify(&old).unwrap();
        }
        let mut next = key.clone();
        next["kid"] = json!("rotated");
        *server.keys.lock().unwrap() = json!({"keys":[key,bad]});
        assert!(verifier.verify(&rotated).is_err());
        *server.keys.lock().unwrap() = json!({"keys":[next,next]});
        assert!(verifier.verify(&rotated).unwrap_err().contains("ambiguous"));
        *server.keys.lock().unwrap() = json!({"keys":[bad,next]});
        verifier.verify(&rotated).unwrap();
        *server.keys.lock().unwrap() = json!({"keys":[]});
        assert!(verifier.verify(&old).is_err());
        assert!(verifier.verify(&rotated).is_err());
    }
}

pub struct HubAuth {
    pub mode: String,
    name: Option<String>,
    pub redirect_port: Option<u16>,
    token: Option<String>,
    verifier: Option<OidcVerifier>,
    mcp_url: Option<url::Url>,
}
impl HubAuth {
    pub fn new(
        mode: &str,
        token: Option<String>,
        issuer: Option<String>,
        client_id: Option<String>,
    ) -> Result<Self, String> {
        if !matches!(mode, "none" | "token" | "oidc") {
            return Err("INVALID_INPUT: CITO_AUTH_MODE must be none, token, or oidc".into());
        }
        let credential = token.as_deref().filter(|s| !s.is_empty());
        if mode == "token" && credential.is_none() {
            return Err("INVALID_INPUT: CITO_HUB_TOKEN is required in token mode".into());
        }
        if credential.is_some_and(|s| !super::config::valid_hub_token(s)) {
            return Err("INVALID_INPUT: Invalid CITO_HUB_TOKEN".into());
        }
        let verifier = if mode == "oidc" {
            Some(OidcVerifier::new(
                issuer
                    .as_deref()
                    .ok_or("CITO_OIDC_ISSUER is required in oidc mode")?,
                client_id
                    .as_deref()
                    .ok_or("CITO_OIDC_CLIENT_ID is required in oidc mode")?,
            )?)
        } else {
            None
        };
        Ok(Self {
            mode: mode.into(),
            name: None,
            redirect_port: None,
            token,
            verifier,
            mcp_url: None,
        })
    }

    /// Apply operator configuration atomically. Header values are not configuration inputs.
    pub fn set_mcp_config(
        &mut self,
        public_url: Option<&str>,
        audiences: Option<&str>,
    ) -> Result<(), String> {
        let resource = public_url.map(|raw| {
            let mut url = super::http_boundary::strict_url(raw)
                .filter(|url| url.scheme() == "https" && url.port() != Some(0) && url.query().is_none() && url.fragment().is_none())
                .ok_or("INVALID_INPUT: CITO_HUB_PUBLIC_URL must be HTTPS without credentials, query or fragment")?;
            url.set_path(&format!("{}/mcp", url.path().trim_end_matches('/')));
            // The metadata GET line bounds even the longer OPTIONS method on the shorter MCP path.
            if Self::metadata_path(&url).len() + "GET  HTTP/1.1\r\n".len() > 8192 {
                return Err("INVALID_INPUT: CITO_HUB_PUBLIC_URL mount exceeds HTTP request-line limit");
            }
            Ok::<_, &str>(url)
        }).transpose()?;
        let mut extra = Vec::new();
        if let Some(raw) = audiences {
            if self.verifier.is_none() {
                return Err(
                    "INVALID_INPUT: CITO_OIDC_MCP_AUDIENCES requires oidc auth mode".into(),
                );
            }
            for aud in raw.split(',').map(str::trim) {
                if !valid_client_id(aud) {
                    return Err("INVALID_INPUT: Invalid CITO_OIDC_MCP_AUDIENCES".into());
                }
                extra.push(aud.to_owned());
            }
        }
        if let Some(verifier) = &mut self.verifier {
            if let Some(url) = &resource {
                extra.push(url.to_string());
            }
            if extra.contains(&verifier.client_id) {
                return Err(
                    "INVALID_INPUT: MCP audience must differ from CITO_OIDC_CLIENT_ID".into(),
                );
            }
            verifier.mcp_audiences = extra;
        }
        self.mcp_url = resource;
        Ok(())
    }

    /// `local` should be the accepted socket's local address, not a forwarded host.
    /// For wildcard listeners without a resolved local IP, only loopback is trusted.
    pub fn validate_mcp_request(
        &self,
        local: SocketAddr,
        method: &str,
        headers: &HashMap<String, String>,
    ) -> Result<(), (u16, &'static str)> {
        let host = headers
            .get("host")
            .and_then(|s| authority(s))
            .ok_or((403, "Forbidden Host"))?;
        let local_host = host.port_or_known_default() == Some(local.port())
            && match host.host() {
                Some(Host::Ipv4(ip)) if local.ip().is_unspecified() => ip.is_loopback(),
                Some(Host::Ipv6(ip)) if local.ip().is_unspecified() => {
                    std::net::IpAddr::V6(ip).to_canonical().is_loopback()
                }
                _ => host_matches_ip(&host, local),
            };
        if self.mode == "none" && !local_host {
            return Err((403, "Forbidden Host"));
        }
        if let Some(origin) = headers.get("origin") {
            let allowed = strict_url(origin).is_some_and(|url| {
                url.path() == "/"
                    && url.query().is_none()
                    && url.fragment().is_none()
                    && (self
                        .mcp_url()
                        .is_some_and(|public| url.origin() == public.origin())
                        || local_host && url.origin() == host.origin())
            });
            if !allowed {
                return Err((403, "Forbidden Origin"));
            }
        }
        super::mcp_protocol::validate_mcp_protocol_version(
            headers.get("mcp-protocol-version").map(String::as_str),
        )?;
        validate_content_type(method, headers.get("content-type").map(String::as_str))
    }

    pub fn mcp_url(&self) -> Option<&url::Url> {
        self.mcp_url.as_ref()
    }

    fn metadata_path(resource: &url::Url) -> String {
        format!("/.well-known/oauth-protected-resource{}", resource.path())
    }

    pub fn protected_resource_metadata(&self, path: &str) -> Option<Value> {
        let resource = self.mcp_url()?;
        let verifier = self.verifier.as_ref()?;
        (path == Self::metadata_path(resource) || (resource.path() == "/mcp" && path == "/.well-known/oauth-protected-resource"))
            .then(|| json!({"resource":resource.as_str(), "authorization_servers":[verifier.issuer], "bearer_methods_supported":["header"]}))
    }

    pub fn mcp_challenge(&self) -> String {
        match (&self.verifier, self.mcp_url()) {
            (Some(_), Some(resource)) => format!(
                "Bearer resource_metadata=\"{}{}\"",
                resource.origin().ascii_serialization(),
                Self::metadata_path(resource)
            ),
            _ => "Bearer".into(),
        }
    }

    pub fn set_required_roles(&mut self, raw: Option<&str>) -> Result<(), String> {
        let Some(raw) = raw else {
            return Ok(());
        };
        let verifier = self
            .verifier
            .as_mut()
            .filter(|_| self.mode == "oidc")
            .ok_or("INVALID_INPUT: CITO_OIDC_REQUIRED_ROLE requires oidc auth mode")?;
        verifier.required_roles = raw
            .split(',')
            .map(str::trim)
            .map(|role| {
                if role.is_empty() || role.chars().any(char::is_control) {
                    Err("INVALID_INPUT: Invalid CITO_OIDC_REQUIRED_ROLE")
                } else {
                    Ok(role.to_owned())
                }
            })
            .collect::<Result<_, _>>()?;
        Ok(())
    }
    pub(super) fn advertise_name(&mut self, explicit: Option<&str>) -> Result<(), String> {
        self.name = match explicit {
            Some(raw) => Some(
                super::identity::resolve_explicit_hub_name(raw)
                    .filter(|s| super::config::valid_advertised_name(s))
                    .ok_or("INVALID_INPUT: Invalid Hub name (local is reserved)")?,
            ),
            None => self
                .verifier
                .as_ref()
                .and_then(|v| url::Url::parse(&v.issuer).ok())
                .and_then(|url| crate::core::identity::domain_slug(url.domain()?))
                .filter(|s| super::config::valid_advertised_name(s)),
        };
        Ok(())
    }
    pub fn advertised_name(&self) -> &str {
        self.name.as_deref().unwrap_or("local")
    }

    pub fn health(&self) -> Value {
        let mut health = json!({"ok":true,"pid":std::process::id(),"version":CITO_VERSION,"auth_mode":self.mode,"supports_scoped_reply_grant":true});
        health["mcp_enabled"] = json!(self.mode != "oidc" || self.mcp_url.is_some());
        health["mcp_url"] = json!(self.mcp_url().map(url::Url::as_str));
        if let Some(name) = &self.name {
            health["name"] = json!(name);
        }
        if let Some(verifier) = &self.verifier {
            health["oidc"] = json!({"issuer":verifier.issuer,"client_id":verifier.client_id});
            if let Some(port) = self.redirect_port.filter(|port| *port != 0) {
                health["oidc"]["redirect_port"] = json!(port);
            }
        }
        health
    }
    pub fn authenticate(&self, headers: &HashMap<String, String>) -> Result<Value, String> {
        self.authenticate_cancellable(headers, &super::signals::shutdown_requested)
    }
    pub(super) fn authenticate_cancellable(
        &self,
        headers: &HashMap<String, String>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let user = headers
            .get("x-cito-user")
            .filter(|s| crate::core::primitives::validate_user(s))
            .map(String::as_str)
            .unwrap_or("local")
            .to_lowercase();
        if self.mode == "none" {
            return Ok(super::identity::principal(&user));
        }
        let bearer = Self::bearer(headers)
            .or_else(|| headers.get("x-cito-token").map(String::as_str))
            .ok_or("AUTHORIZATION_VIOLATION: bearer token required")?;
        if let Some(verifier) = &self.verifier {
            return verifier.verify_request(bearer, false, cancelled);
        }
        self.verify_static_token(bearer)?;
        let mut principal = super::identity::principal(&user);
        principal["auth_mode"] = json!("token");
        Ok(principal)
    }

    fn bearer(headers: &HashMap<String, String>) -> Option<&str> {
        headers
            .get("authorization")
            .and_then(|s| s.split_once(' '))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
            .map(|(_, token)| token)
    }

    pub fn authenticate_mcp(&self, headers: &HashMap<String, String>) -> Result<Value, String> {
        self.authenticate_mcp_cancellable(headers, &super::signals::shutdown_requested)
    }
    pub(super) fn authenticate_mcp_cancellable(
        &self,
        headers: &HashMap<String, String>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        if self.mode == "none" {
            return Ok(super::identity::principal("local"));
        }
        if let Some(verifier) = &self.verifier {
            if self.mcp_url.is_none() {
                return Err(
                    "AUTH_UNAVAILABLE: MCP requires CITO_HUB_PUBLIC_URL in oidc mode".into(),
                );
            }
            return verifier.verify_request(
                Self::bearer(headers).unwrap_or_default(),
                true,
                cancelled,
            );
        }
        self.verify_static_token(
            Self::bearer(headers).ok_or("AUTHORIZATION_VIOLATION: bearer token required")?,
        )?;
        Ok(json!({"principal_id":"token#hub", "owner_user":"local", "auth_mode":"token"}))
    }

    pub(super) fn authenticate_management_mcp(
        &self,
        headers: &HashMap<String, String>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let mut principal = self.authenticate_mcp_cancellable(headers, cancelled)?;
        principal["management_mcp"] = json!(true);
        Ok(principal)
    }

    fn verify_static_token(&self, bearer: &str) -> Result<(), String> {
        let a = Sha256::digest(self.token.as_deref().unwrap_or("").as_bytes());
        let b = Sha256::digest(bearer.as_bytes());
        if !super::mcp_protocol::constant_time_eq(&a, &b) {
            return Err("AUTHORIZATION_VIOLATION: invalid token".into());
        }
        Ok(())
    }
}
