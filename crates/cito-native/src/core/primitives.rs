//! Shared value grammars and release identity. No dependencies on core services.
pub const CITO_VERSION: &str = env!("CARGO_PKG_VERSION");
pub(super) const LOCAL_HUB_URL: &str = "local://";
pub(super) const LOCAL_HUB_REQUIRED: &str = "The local hub must use local://";
pub(super) const REMOTE_HUB_URL_ERROR: &str = "INVALID_INPUT: Hub URL must use local://, http:// or https:// without credentials, query or fragment";

pub(super) fn is_local_hub_url(url: &str) -> bool {
    matches!(url.trim(), "local" | LOCAL_HUB_URL)
}

/// Split at the first separator only. The caller validates the Hub and payload
/// according to its address class, or retains the original bare ID on `None`.
pub(super) fn split_scoped_id(reference: &str) -> Option<(&str, &str)> {
    reference.split_once(':')
}

/// Qualify an ID when required by the route, or to preserve its literal colon.
pub(super) fn scoped_id(hub: &str, id: &str, qualify: bool) -> String {
    if qualify || split_scoped_id(id).is_some() {
        format!("{hub}:{id}")
    } else {
        id.to_owned()
    }
}

// Only the numeric release tuple determines daemon compatibility. Validate SemVer
// suffixes before ignoring them so a malformed health response cannot claim a release.
pub(crate) fn parse_semver(version: &str) -> Option<[(usize, &str); 3]> {
    let identifiers = |text: &str, prerelease: bool| {
        text.split('.').all(|id| {
            !id.is_empty()
                && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && !(prerelease
                    && id.len() > 1
                    && id.starts_with('0')
                    && id.bytes().all(|b| b.is_ascii_digit()))
        })
    };
    let mut core = version;
    if let Some((prefix, build)) = core.split_once('+') {
        identifiers(build, false).then_some(())?;
        core = prefix;
    }
    if let Some((prefix, pre)) = core.split_once('-') {
        identifiers(pre, true).then_some(())?;
        core = prefix;
    }
    let mut parts = core.split('.');
    let mut tuple = [(0, ""); 3];
    for part in &mut tuple {
        let digits = parts.next()?;
        if digits.is_empty()
            || (digits.len() > 1 && digits.starts_with('0'))
            || !digits.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        // Length then lexicographic order compares canonical decimal integers without overflow.
        *part = (digits.len(), digits);
    }
    parts.next().is_none().then_some(tuple)
}

pub fn validate_harness_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 {
        return false;
    }
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return false;
    }
    bytes
        .iter()
        .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

pub fn validate_hub_name(name: &str) -> bool {
    name.len() <= 32 && valid_saved_hub_name(name)
}

// Existing profiles can retain longer identifiers. They must still be safe
// path components; this is not admission for a newly submitted name.
pub(super) fn valid_saved_hub_name(name: &str) -> bool {
    name == "local"
        || (!name.eq_ignore_ascii_case("local")
            && name
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')))
}

pub fn validate_nats_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if is_local_hub_url(trimmed) {
        return Ok(LOCAL_HUB_URL.into());
    }
    parse_remote_hub_url(trimmed)?;
    Ok(trimmed.to_owned())
}

pub(super) const UNRESOLVED_HUB_URL_ERROR: &str = "INVALID_INPUT: Invalid Hub URL:";

fn parse_remote_hub_url(trimmed: &str) -> Result<(), String> {
    validate_remote_base(trimmed)?;
    join_hub_endpoint(trimmed, "/v1/rpc").map_err(|e| format!("{UNRESOLVED_HUB_URL_ERROR} {e}"))?;
    Ok(())
}

// Released profiles validated the base alone but joined requests to the raw spelling.
// Keep that read contract independent of admission for newly submitted URLs.
pub(super) fn saved_hub_url(raw: &str) -> Result<&str, String> {
    let trimmed = raw.trim();
    if is_local_hub_url(trimmed) {
        return Ok(LOCAL_HUB_URL);
    }
    validate_remote_base(trimmed)?;
    Ok(raw)
}

fn validate_remote_base(trimmed: &str) -> Result<(), String> {
    let url = url::Url::parse(trimmed).map_err(|_| REMOTE_HUB_URL_ERROR.to_owned())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.port() == Some(0)
        || trimmed.chars().any(char::is_whitespace)
        || trimmed.contains('\\')
    {
        return Err(REMOTE_HUB_URL_ERROR.into());
    }
    Ok(())
}

/// Destination identity, not the user's saved URL spelling. URL serialization already
/// normalizes the scheme, host, default port and dot segments; keep the base path.
pub fn canonical_hub_endpoint(raw: &str) -> Result<String, String> {
    if is_local_hub_url(raw) {
        return Ok(LOCAL_HUB_URL.into());
    }
    validate_remote_base(raw.trim())?;
    let rpc = join_hub_endpoint(raw, "/v1/rpc")
        .map_err(|error| format!("{UNRESOLVED_HUB_URL_ERROR} {error}"))?;
    let prefix = rpc
        .as_str()
        .strip_suffix("/v1/rpc")
        .ok_or("Invalid Hub RPC path")?;
    // A final dot protects the last empty path segment from the transport's slash trim.
    Ok(if prefix.ends_with('/') {
        format!("{prefix}/.")
    } else {
        prefix.to_owned()
    })
}

/// Join before URL normalization, as in the released RPC and SSE transports.
pub fn hub_endpoint_url(base: &str, path: &str) -> Result<url::Url, String> {
    let trimmed = base.trim();
    if is_local_hub_url(trimmed) {
        return Err("INVALID_INPUT: An embedded Hub has no HTTP endpoint".into());
    }
    validate_remote_base(trimmed)?;
    join_hub_endpoint(base, path).map_err(|error| error.to_string())
}

fn join_hub_endpoint(base: &str, path: &str) -> Result<url::Url, url::ParseError> {
    url::Url::parse(&format!("{}{path}", base.trim_end_matches('/')))
}

pub fn same_canonical_hub_endpoint(a: &str, b: &str) -> bool {
    canonical_hub_endpoint(a).is_ok_and(|a| canonical_hub_endpoint(b).as_ref() == Ok(&a))
}

/// Validate OIDC issuer or resource URLs without changing their canonical bytes.
pub fn validate_oidc_url(raw: &str, issuer: bool) -> Result<url::Url, String> {
    // Only debug integration binaries need a runtime switch. Unit tests and
    // production builds have fixed policies, independent of the environment.
    #[cfg(all(debug_assertions, not(test)))]
    let allow_loopback = {
        const TEST_OPT_IN: &str = "CITO_ALLOW_HTTP_OIDC_LOOPBACK";
        std::env::var(TEST_OPT_IN).as_deref() == Ok("1")
    };
    #[cfg(any(test, not(debug_assertions)))]
    let allow_loopback = cfg!(test);
    oidc_url(raw, issuer, allow_loopback)
}

fn oidc_url(raw: &str, issuer: bool, allow_loopback: bool) -> Result<url::Url, String> {
    let url = url::Url::parse(raw).map_err(|_| "Invalid OIDC URL")?;
    let loopback = allow_loopback && url.host_str() == Some("127.0.0.1");
    if raw != raw.trim()
        || url.host().is_none()
        || !(url.scheme() == "https" || url.scheme() == "http" && loopback)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || issuer && (url.query().is_some() || raw.contains(['#', '|']))
    {
        return Err("OIDC URL must use HTTPS (HTTP 127.0.0.1 is allowed for tests), without credentials or fragment; issuers cannot contain a query or a vertical bar".into());
    }
    Ok(url)
}

pub fn parse_redirect_port(value: Option<&str>) -> Result<Option<u16>, String> {
    value
        .map(|raw| {
            raw.trim()
                .parse::<u16>()
                .ok()
                .filter(|p| *p != 0)
                .ok_or_else(|| {
                    "INVALID_INPUT: CITO_OIDC_REDIRECT_PORT must be an integer in 1..65535".into()
                })
        })
        .transpose()
}

pub(super) fn valid_client_id(id: &str) -> bool {
    !id.is_empty() && id.trim() == id && !id.chars().any(char::is_control)
}

pub fn validate_user(user: &str) -> bool {
    !user.is_empty()
        && !user.eq_ignore_ascii_case("self")
        && user.len() <= 64
        && user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

pub fn validate_title(title: &str) -> Result<(), String> {
    if title.trim().is_empty() || title.chars().count() > 128 {
        return Err("INVALID_INPUT: title must contain 1..128 characters".into());
    }
    Ok(())
}

pub(super) fn clean_host_display(os_name: &str) -> &str {
    os_name.strip_suffix(".local").unwrap_or(os_name)
}

pub(super) fn reserved_cli_flag(flag: &str) -> bool {
    matches!(
        flag,
        "hub"
            | "team"
            | "scope"
            | "only-me"
            | "everyone"
            | "self"
            | "workspace"
            | "tag"
            | "title"
            | "all"
            | "json"
            | "harness"
            | "session"
            | "help"
            | "version"
            | "setup"
            | "to"
            | "message"
            | "reply-to"
            | "reply-to-encoded"
            | "in-reply-to"
            | "idempotency-key"
            | "wake"
            | "user"
            | "host"
            | "repo"
            | "query"
            | "limit"
            | "unread"
            | "peek"
            | "no-ack"
            | "ack-all"
            | "ack"
            | "ack-encoded"
            | "ack-on-delivery"
            | "keep-unread"
            | "about"
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn scoped_ids_preserve_bare_and_opaque_payloads() {
        use super::{scoped_id, split_scoped_id};
        let bare = scoped_id("work", "c_abcdefghijkl", false);
        assert_eq!(bare, "c_abcdefghijkl");
        assert_eq!(split_scoped_id(&bare), None);
        for (id, qualify) in [("c_abcdefghijkl", true), (" vendor:id:part ", false)] {
            assert_eq!(
                split_scoped_id(&scoped_id("work", id, qualify)),
                Some(("work", id))
            );
        }
    }

    #[test]
    fn oidc_http_is_limited_to_opted_in_loopback() {
        for issuer in [true, false] {
            let validate = |raw, allow| super::oidc_url(raw, issuer, allow);
            assert!(validate("http://127.0.0.1:8080", false).is_err());
            assert!(validate("http://127.0.0.1:8080", true).is_ok());
            assert!(validate("http://id.example.com", true).is_err());
            assert!(validate("https://id.example.com", false).is_ok());
        }
    }
}
